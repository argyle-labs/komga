//! komga's `served_by` facet on orca's generic [`MediaBackend`] seam. Every
//! library verb komga offers is reached through these trait methods; the
//! plugin registers no tool of its own for them.

use std::collections::{BTreeMap, HashMap};

use plugin_toolkit::media::{
    Capability, Collection, CollectionKind, CollectionQuery, CollectionSet, DedupeRequest,
    LibraryEntry, LibraryState, MaintenanceChange, MaintenanceReport, MediaBackend, MediaError,
    MediaIdentity, MediaMutation, MediaScanRequest, MediaType, MediaUnit, MediaUrl, Metadata,
    MetadataSet, RenumberRequest, RescanTarget, Scope, SeriesAuditRequest, SeriesGapReport,
    SeriesRef, Source, SourceKind,
};
use plugin_toolkit::prelude::*;

use crate::api::{Book, Komga, Library, Series};
use crate::audit::{self, LibraryData};
use crate::readlist::{self, ReadlistEntry, SeriesMatch};
use crate::series_meta::{self, SeriesMetadataView, Wanted};
use crate::tools::{self, endpoint_db, Confirmed};

#[derive(Debug, Clone, Default)]
pub struct KomgaMedia;

impl KomgaMedia {
    async fn connect(&self) -> Result<Komga, MediaError> {
        let rows = endpoint_db::list()
            .map_err(|e| MediaError::Transport(format!("read endpoints: {e}")))?;
        let ep = rows
            .into_iter()
            .filter(|r| r.enabled)
            .min_by(|a, b| a.name.cmp(&b.name))
            .ok_or_else(|| MediaError::NotFound("no enabled komga endpoint".into()))?;
        tools::connect(&ep.name).await.map_err(transport)
    }
}

fn transport(e: plugin_toolkit::anyhow::Error) -> MediaError {
    MediaError::Transport(format!("{e:#}"))
}

#[plugin_toolkit::orca_async]
impl MediaBackend for KomgaMedia {
    fn name(&self) -> &str {
        "komga"
    }
    fn media_type(&self) -> MediaType {
        MediaType::Comics
    }
    fn capabilities(&self) -> Vec<Capability> {
        vec![
            Capability::ServedBy,
            Capability::Url,
            Capability::Units,
            Capability::Rescan,
            Capability::Scan,
            Capability::Collections,
            Capability::Metadata,
            Capability::LibraryState,
            Capability::SeriesAudit,
            Capability::Dedupe,
            Capability::Renumber,
        ]
    }
    fn endpoint(&self) -> String {
        String::new()
    }

    async fn url(&self) -> Result<MediaUrl, MediaError> {
        Ok(MediaUrl {
            primary: self.connect().await?.base_url().to_string(),
            alternates: Vec::new(),
        })
    }
    async fn units(&self) -> Result<Vec<MediaUnit>, MediaError> {
        units(&self.connect().await?).await
    }
    async fn rescan(&self, target: &RescanTarget) -> Result<MediaMutation, MediaError> {
        rescan(&self.connect().await?, target).await
    }
    async fn scan(&self, req: &MediaScanRequest) -> Result<MediaMutation, MediaError> {
        scan(&self.connect().await?, req).await
    }
    async fn collection_get(&self, query: &CollectionQuery) -> Result<Vec<Collection>, MediaError> {
        collection_get(&self.connect().await?, query).await
    }
    async fn collection_set(&self, req: &CollectionSet) -> Result<MediaMutation, MediaError> {
        collection_set(&self.connect().await?, req).await
    }
    async fn metadata_get(&self, identity: &MediaIdentity) -> Result<Metadata, MediaError> {
        metadata_get(&self.connect().await?, identity).await
    }
    async fn metadata_set(&self, req: &MetadataSet) -> Result<MediaMutation, MediaError> {
        metadata_set(&self.connect().await?, req).await
    }
    async fn library_state(&self, scope: &Scope) -> Result<LibraryState, MediaError> {
        library_state(&self.connect().await?, scope).await
    }
    async fn series_audit(
        &self,
        req: &SeriesAuditRequest,
    ) -> Result<Vec<SeriesGapReport>, MediaError> {
        series_audit(&self.connect().await?, req).await
    }
    async fn dedupe(&self, req: &DedupeRequest) -> Result<MaintenanceReport, MediaError> {
        dedupe(&self.connect().await?, req).await
    }
    async fn renumber(&self, req: &RenumberRequest) -> Result<MaintenanceReport, MediaError> {
        renumber(&self.connect().await?, req).await
    }
}

// ── identity ────────────────────────────────────────────────────────────────

pub fn book_identity(series: &Series, book: &Book) -> MediaIdentity {
    let title = match book.metadata.title.trim() {
        "" => book
            .file_name()
            .rsplit_once('.')
            .map_or(book.file_name(), |(stem, _)| stem),
        t => t,
    };
    let identity = MediaIdentity {
        title: title.to_string(),
        year: None,
        external_ids: Vec::new(),
        series: Some(SeriesRef {
            name: series.title().to_string(),
            sequence: Some(book.metadata.number.clone()).filter(|n| !n.trim().is_empty()),
        }),
    };
    match book.metadata.isbn.trim() {
        "" => identity,
        isbn => identity.with_external_id("isbn", isbn, MediaType::Comics),
    }
}

fn series_identity(series: &Series) -> MediaIdentity {
    MediaIdentity {
        title: series.title().to_string(),
        year: None,
        external_ids: Vec::new(),
        series: None,
    }
}

/// The series an identity names: its `series.name` when it is a book, else
/// its title.
fn series_key(identity: &MediaIdentity) -> &str {
    identity
        .series
        .as_ref()
        .map_or(identity.title.as_str(), |s| s.name.as_str())
}

async fn comics_series(k: &Komga) -> Result<Vec<Series>, MediaError> {
    let mut out = Vec::new();
    for lib in tools::libraries_in_scope(k, None)
        .await
        .map_err(transport)?
    {
        out.extend(k.library_series(&lib.id).await.map_err(transport)?);
    }
    Ok(out)
}

async fn find_series(k: &Komga, key: &str) -> Result<Series, MediaError> {
    let all = comics_series(k).await?;
    match readlist::find_series(&all, key) {
        SeriesMatch::One(s) => Ok(s.clone()),
        SeriesMatch::None => Err(MediaError::NotFound(format!("no komga series '{key}'"))),
        SeriesMatch::Many(m) => Err(MediaError::Other(format!(
            "ambiguous: {} komga series named '{key}'",
            m.len()
        ))),
    }
}

/// The library whose root holds `path`; the longest root wins for nested roots.
fn library_for_path<'a>(libs: &'a [Library], path: &str) -> Option<&'a Library> {
    libs.iter()
        .filter(|l| !l.root.trim_end_matches('/').is_empty() && under(path, &l.root))
        .max_by_key(|l| l.root.len())
}

fn under(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Everything in `scope`. `Item` narrows to the identity's series (and to its
/// issue when it carries a sequence); `Path` to the books under that path.
async fn fetch(k: &Komga, scope: &Scope) -> Result<Vec<LibraryData>, MediaError> {
    match scope {
        Scope::All => tools::collect(k, None, None).await.map_err(transport),
        Scope::Library(id) => tools::collect(k, Some(id), None).await.map_err(transport),
        Scope::Item(identity) => {
            let s = find_series(k, series_key(identity)).await?;
            let mut data = tools::collect(k, None, Some(&s.id))
                .await
                .map_err(transport)?;
            if let Some(seq) = identity.series.as_ref().and_then(|s| s.sequence.as_deref()) {
                for d in &mut data {
                    d.books
                        .retain(|b| readlist::same_number(&b.metadata.number, seq));
                }
            }
            Ok(data)
        }
        Scope::Path(path) => {
            let libs = k.libraries().await.map_err(transport)?;
            let lib = library_for_path(&libs, path)
                .ok_or_else(|| MediaError::NotFound(format!("no komga library holds {path}")))?;
            let mut data = tools::collect(k, Some(&lib.id), None)
                .await
                .map_err(transport)?;
            for d in &mut data {
                d.books.retain(|b| under(&b.url, path));
                let held: Vec<&str> = d.books.iter().map(|b| b.series_id.as_str()).collect();
                d.series.retain(|s| held.contains(&s.id.as_str()));
            }
            Ok(data)
        }
    }
}

fn series_by_id(data: &[LibraryData]) -> HashMap<&str, &Series> {
    data.iter()
        .flat_map(|d| &d.series)
        .map(|s| (s.id.as_str(), s))
        .collect()
}

// ── verbs ───────────────────────────────────────────────────────────────────

pub async fn units(k: &Komga) -> Result<Vec<MediaUnit>, MediaError> {
    let data = fetch(k, &Scope::All).await?;
    let series = series_by_id(&data);
    Ok(data
        .iter()
        .flat_map(|d| &d.books)
        .filter(|b| !b.deleted)
        .filter_map(|b| {
            let s = series.get(b.series_id.as_str())?;
            Some(MediaUnit {
                media_type: MediaType::Comics,
                identity: book_identity(s, b),
                variants: Vec::new(),
                sources: vec![Source {
                    method: SourceKind::AppStream,
                    by: "komga".to_string(),
                    url: Some(format!("{}/book/{}", k.base_url(), b.id)),
                }],
                downloaded_by: Vec::new(),
                served_by: vec!["komga".to_string()],
            })
        })
        .collect())
}

/// Libraries a scope's scan touches. Komga scans whole libraries only, so
/// `Item` and `Path` resolve to the library holding them.
async fn scan_targets(k: &Komga, scope: &Scope) -> Result<Vec<Library>, MediaError> {
    match scope {
        Scope::All => tools::libraries_in_scope(k, None).await.map_err(transport),
        Scope::Library(id) => tools::libraries_in_scope(k, Some(id))
            .await
            .map_err(transport),
        Scope::Item(identity) => {
            let s = find_series(k, series_key(identity)).await?;
            Ok(vec![k.library(&s.library_id).await.map_err(transport)?])
        }
        Scope::Path(path) => {
            let libs = k.libraries().await.map_err(transport)?;
            library_for_path(&libs, path)
                .cloned()
                .map(|l| vec![l])
                .ok_or_else(|| MediaError::NotFound(format!("no komga library holds {path}")))
        }
    }
}

/// A non-deep scan: Komga re-reads only files whose modification time moved,
/// which is the closest it gets to a targeted scan.
async fn scan_libraries(
    k: &Komga,
    libs: &[Library],
    dry_run: bool,
) -> Result<MediaMutation, MediaError> {
    let names: Vec<&str> = libs.iter().map(|l| l.name.as_str()).collect();
    if dry_run {
        return Ok(MediaMutation {
            ok: true,
            message: Some(format!("would scan {}", names.join(", "))),
        });
    }
    for lib in libs {
        k.scan(&lib.id, false).await.map_err(transport)?;
    }
    Ok(MediaMutation {
        ok: true,
        message: Some(format!("scan queued for {}", names.join(", "))),
    })
}

pub async fn scan(k: &Komga, req: &MediaScanRequest) -> Result<MediaMutation, MediaError> {
    let libs = scan_targets(k, &req.scope).await?;
    scan_libraries(k, &libs, req.dry_run).await
}

pub async fn rescan(k: &Komga, target: &RescanTarget) -> Result<MediaMutation, MediaError> {
    let path = target
        .new_path
        .as_deref()
        .or(target.old_path.as_deref())
        .ok_or_else(|| MediaError::NotFound("komga locates items by path; none given".into()))?;
    let libs = scan_targets(k, &Scope::Path(path.to_string())).await?;
    scan_libraries(k, &libs, false).await
}

pub async fn collection_get(
    k: &Komga,
    query: &CollectionQuery,
) -> Result<Vec<Collection>, MediaError> {
    if query.kind == Some(CollectionKind::Collection) {
        return Err(MediaError::Other(
            "komga collections are not exposed; use series or readlists".into(),
        ));
    }
    let data = fetch(k, &Scope::All).await?;
    let series = series_by_id(&data);
    let mut books: HashMap<&str, &Book> = data
        .iter()
        .flat_map(|d| &d.books)
        .map(|b| (b.id.as_str(), b))
        .collect();
    let mut out = Vec::new();
    if query.kind != Some(CollectionKind::Readlist) {
        let mut by_series: BTreeMap<&str, Vec<&Book>> = BTreeMap::new();
        for b in books.values().filter(|b| !b.deleted) {
            by_series.entry(b.series_id.as_str()).or_default().push(b);
        }
        for s in data.iter().flat_map(|d| &d.series) {
            let mut members = by_series.remove(s.id.as_str()).unwrap_or_default();
            members.sort_by(|a, b| a.metadata.number_sort.total_cmp(&b.metadata.number_sort));
            out.push(Collection {
                id: s.id.clone(),
                name: s.title().to_string(),
                kind: CollectionKind::Series,
                items: members.iter().map(|b| book_identity(s, b)).collect(),
            });
        }
    }
    if query.kind != Some(CollectionKind::Series) {
        // Readlists can hold books outside the comics libraries; those are
        // fetched one by one.
        let mut outside: Vec<(Book, Series)> = Vec::new();
        let lists = k.readlists().await.map_err(transport)?;
        for rl in &lists {
            for id in &rl.book_ids {
                if !books.contains_key(id.as_str()) && !outside.iter().any(|(b, _)| &b.id == id) {
                    let b = k.book(id).await.map_err(transport)?;
                    let s = k.series(&b.series_id).await.map_err(transport)?;
                    outside.push((b, s));
                }
            }
        }
        let mut series = series;
        for (b, s) in &outside {
            books.insert(b.id.as_str(), b);
            series.insert(s.id.as_str(), s);
        }
        for rl in lists {
            let items = rl
                .book_ids
                .iter()
                .filter_map(|id| {
                    let b = books.get(id.as_str())?;
                    Some(book_identity(series.get(b.series_id.as_str())?, b))
                })
                .collect();
            out.push(Collection {
                id: rl.id,
                name: rl.name,
                kind: CollectionKind::Readlist,
                items,
            });
        }
    }
    if let Some(id) = &query.id {
        out.retain(|c| &c.id == id);
    }
    Ok(out)
}

/// Only readlists are writable: Komga derives series from the folder layout.
pub async fn collection_set(k: &Komga, req: &CollectionSet) -> Result<MediaMutation, MediaError> {
    let c = &req.collection;
    if c.kind != CollectionKind::Readlist {
        return Err(MediaError::Other(format!(
            "komga writes readlists only; {:?} membership follows the folder layout",
            c.kind
        )));
    }
    if c.name.trim().is_empty() {
        return Err(MediaError::Other("readlist name is empty".into()));
    }
    let entries = c
        .items
        .iter()
        .map(|i| match &i.series {
            Some(SeriesRef {
                name,
                sequence: Some(n),
            }) => Ok(ReadlistEntry {
                series: Some(name.clone()),
                number: Some(n.clone()),
                book: None,
            }),
            _ => Err(MediaError::Other(format!(
                "'{}' needs a series and sequence to place in a readlist",
                i.title
            ))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cat = tools::readlist_catalog(k, None, &entries)
        .await
        .map_err(transport)?;
    let (resolved, unresolved) = readlist::resolve(&entries, &cat);
    if !unresolved.is_empty() {
        let why: Vec<String> = unresolved
            .iter()
            .map(|u| format!("{}: {}", u.entry, u.error))
            .collect();
        return Err(MediaError::NotFound(why.join("; ")));
    }
    let book_ids: Vec<String> = resolved.iter().map(|r| r.book.book_id.clone()).collect();
    let all = k.readlists().await.map_err(transport)?;
    let existing = if c.id.is_empty() {
        tools::find_readlist(&all, &c.name).map_err(transport)?
    } else {
        Some(
            all.into_iter()
                .find(|r| r.id == c.id)
                .ok_or_else(|| MediaError::NotFound(format!("no komga readlist {}", c.id)))?,
        )
    };
    let diff = readlist::diff(existing.as_ref(), &book_ids, None);
    let plan = format!(
        "{} readlist '{}': {} books, +{} -{}{}",
        diff.action,
        c.name,
        book_ids.len(),
        diff.added.len(),
        diff.removed.len(),
        if diff.reordered { ", reordered" } else { "" }
    );
    if req.dry_run {
        return Ok(MediaMutation {
            ok: true,
            message: Some(format!("would {plan}")),
        });
    }
    let id = tools::apply_readlist(
        k,
        &c.name,
        None,
        &diff,
        &book_ids,
        0,
        &Confirmed {
            book_ids: &book_ids,
            current: &diff.current,
        },
    )
    .await
    .map_err(transport)?;
    Ok(MediaMutation {
        ok: true,
        message: Some(format!("{plan} (id {})", id.unwrap_or_default())),
    })
}

fn metadata_fields(m: &SeriesMetadataView) -> BTreeMap<String, String> {
    let mut f = BTreeMap::new();
    for (k, v) in [
        ("title", &m.title),
        ("title_sort", &m.title_sort),
        ("status", &m.status),
        ("summary", &m.summary),
        ("publisher", &m.publisher),
        ("reading_direction", &m.reading_direction),
        ("language", &m.language),
    ] {
        f.insert(k.to_string(), v.clone());
    }
    if let Some(n) = m.age_rating {
        f.insert("age_rating".into(), n.to_string());
    }
    if let Some(n) = m.total_book_count {
        f.insert("total_book_count".into(), n.to_string());
    }
    f.insert("genres".into(), m.genres.join(", "));
    f.insert("tags".into(), m.tags.join(", "));
    f.insert("locked".into(), m.locked.join(", "));
    f
}

fn list(v: &str) -> Vec<String> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn wanted(fields: &BTreeMap<String, String>) -> Result<Wanted, MediaError> {
    let int = |k: &str, v: &str| {
        v.trim()
            .parse::<i32>()
            .map_err(|_| MediaError::Other(format!("{k} must be a whole number, got '{v}'")))
    };
    let mut w = Wanted::default();
    for (k, v) in fields {
        match k.as_str() {
            "title" => w.title = Some(v.clone()),
            "title_sort" => w.title_sort = Some(v.clone()),
            "status" => w.status = Some(v.clone()),
            "summary" => w.summary = Some(v.clone()),
            "publisher" => w.publisher = Some(v.clone()),
            "reading_direction" => w.reading_direction = Some(v.clone()),
            "language" => w.language = Some(v.clone()),
            "age_rating" => w.age_rating = Some(int(k, v)?),
            "total_book_count" => w.total_book_count = Some(int(k, v)?),
            "genres" => w.genres = Some(list(v)),
            "tags" => w.tags = Some(list(v)),
            other => {
                return Err(MediaError::Other(format!(
                    "komga has no series field '{other}'; use title, title_sort, status, summary, publisher, reading_direction, language, age_rating, total_book_count, genres or tags"
                )))
            }
        }
    }
    Ok(w)
}

/// Komga metadata is series-level, so the identity must name a series.
fn metadata_series_key(identity: &MediaIdentity) -> Result<&str, MediaError> {
    match &identity.series {
        None => Ok(identity.title.as_str()),
        Some(_) => Err(MediaError::Other(
            "komga metadata is per series; pass the series as the identity title".into(),
        )),
    }
}

pub async fn metadata_get(k: &Komga, identity: &MediaIdentity) -> Result<Metadata, MediaError> {
    let s = find_series(k, metadata_series_key(identity)?).await?;
    let view: SeriesMetadataView = (&k.series_metadata(&s.id).await.map_err(transport)?).into();
    Ok(Metadata {
        identity: series_identity(&s),
        fields: metadata_fields(&view),
    })
}

/// Writes only the fields that differ, each locked so a rescan keeps it, then
/// reads back and fails unless every change took.
pub async fn metadata_set(k: &Komga, req: &MetadataSet) -> Result<MediaMutation, MediaError> {
    let s = find_series(k, metadata_series_key(&req.metadata.identity)?).await?;
    let want = wanted(&req.metadata.fields)?;
    let current: SeriesMetadataView = (&k.series_metadata(&s.id).await.map_err(transport)?).into();
    let (body, changes) =
        series_meta::plan(&current, &want).map_err(|e| MediaError::Other(format!("{e:#}")))?;
    if changes.is_empty() {
        return Ok(MediaMutation {
            ok: true,
            message: Some("no changes".into()),
        });
    }
    if req.dry_run {
        return Ok(MediaMutation {
            ok: true,
            message: Some(format!("would set {}", changes.join("; "))),
        });
    }
    k.update_series_metadata(&s.id, &body)
        .await
        .map_err(transport)?;
    let after: SeriesMetadataView = (&k.series_metadata(&s.id).await.map_err(transport)?).into();
    let (_, left) =
        series_meta::plan(&after, &want).map_err(|e| MediaError::Other(format!("{e:#}")))?;
    if !left.is_empty() {
        return Err(MediaError::Other(format!(
            "komga did not take: {}",
            left.join("; ")
        )));
    }
    Ok(MediaMutation {
        ok: true,
        message: Some(format!("set {}", changes.join("; "))),
    })
}

pub async fn library_state(k: &Komga, scope: &Scope) -> Result<LibraryState, MediaError> {
    let data = fetch(k, scope).await?;
    let series = series_by_id(&data);
    let items: Vec<LibraryEntry> = data
        .iter()
        .flat_map(|d| &d.books)
        .filter(|b| !b.deleted)
        .filter_map(|b| {
            let s = series.get(b.series_id.as_str())?;
            let ext = b
                .file_name()
                .rsplit_once('.')
                .map(|(_, e)| e.to_lowercase());
            Some(LibraryEntry {
                identity: book_identity(s, b),
                id: Some(b.id.clone()),
                editions: ext.into_iter().collect(),
            })
        })
        .collect();
    Ok(LibraryState {
        item_count: items.len() as u64,
        items,
    })
}

pub async fn series_audit(
    k: &Komga,
    req: &SeriesAuditRequest,
) -> Result<Vec<SeriesGapReport>, MediaError> {
    let data = match &req.series {
        Some(name) => {
            let s = find_series(k, name).await?;
            tools::collect(k, None, Some(&s.id))
                .await
                .map_err(transport)?
        }
        None => fetch(k, &Scope::All).await?,
    };
    Ok(audit::gap_reports(&data, None))
}

fn change(
    identities: &HashMap<&str, MediaIdentity>,
    book_id: &str,
    action: &str,
    detail: String,
) -> MaintenanceChange {
    MaintenanceChange {
        identity: identities.get(book_id).cloned(),
        action: action.to_string(),
        detail: Some(detail),
    }
}

fn identities(data: &[LibraryData]) -> HashMap<&str, MediaIdentity> {
    let series = series_by_id(data);
    data.iter()
        .flat_map(|d| &d.books)
        .filter_map(|b| {
            let s = series.get(b.series_id.as_str())?;
            Some((b.id.as_str(), book_identity(s, b)))
        })
        .collect()
}

/// Keeps the best copy per issue and deletes the rest. Never deletes an
/// issue's last file, and never purges generic-named files.
pub async fn dedupe(k: &Komga, req: &DedupeRequest) -> Result<MaintenanceReport, MediaError> {
    let data = fetch(k, &req.scope).await?;
    let groups = audit::dedupe_plan(&data, false);
    let planned: Vec<String> = tools::deletable(&groups, false)
        .map(|(l, _)| l.book_id.clone())
        .collect();
    let libraries: Vec<Library> = data.iter().map(|d| d.library.clone()).collect();
    let applied = tools::apply_dedupe(k, &libraries, &groups, &planned, !req.dry_run, false)
        .await
        .map_err(transport)?;
    let ids = identities(&data);
    let mut changes: Vec<MaintenanceChange> = tools::deletable(&groups, false)
        .map(|(l, _)| {
            change(
                &ids,
                &l.book_id,
                "delete",
                format!("{}: {}", l.file, l.reason),
            )
        })
        .collect();
    changes.extend(
        applied
            .failed
            .iter()
            .map(|f| change(&ids, &f.id, "failed", f.error.clone())),
    );
    changes.extend(applied.scans.iter().map(|t| MaintenanceChange {
        identity: None,
        action: "scan".into(),
        detail: Some(t.library_name.clone()),
    }));
    Ok(MaintenanceReport {
        applied: !req.dry_run,
        changes,
    })
}

/// Writes each mis-numbered book's filename issue number back, locked. The
/// plan skips locked numbers, decimal/suffixed issues, years and numbers that
/// belong to the series name, so those never reach Komga.
pub async fn renumber(k: &Komga, req: &RenumberRequest) -> Result<MaintenanceReport, MediaError> {
    let s = find_series(k, &req.series).await?;
    let data = tools::collect(k, None, Some(&s.id))
        .await
        .map_err(transport)?;
    let (planned, skipped) = audit::renumber_plan(&data, false);
    let ids = identities(&data);
    let mut changes = Vec::new();
    for p in &planned {
        let detail = format!("{}: {} -> {}", p.file, p.current_number, p.number);
        if !req.dry_run {
            if let Err(e) = k.set_number(&p.book_id, &p.number, p.number_sort).await {
                changes.push(change(
                    &ids,
                    &p.book_id,
                    "failed",
                    format!("{detail}: {e:#}"),
                ));
                continue;
            }
        }
        changes.push(change(&ids, &p.book_id, "renumber", detail));
    }
    changes.extend(skipped.iter().map(|sk| {
        change(
            &ids,
            &sk.book_id,
            "skip",
            format!("{}: {}", sk.file, sk.reason),
        )
    }));
    Ok(MaintenanceReport {
        applied: !req.dry_run,
        changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_toolkit::media::{CollectionKind, PathChange};
    use plugin_toolkit::serde_json::{self, json, Value};
    use std::sync::{Arc, Mutex};

    const TS: &str = "2024-01-01T00:00:00Z";

    fn library(id: &str, name: &str, root: &str) -> Value {
        let mut v = json!({
            "id": id, "name": name, "root": root,
            "scanDirectoryExclusions": [], "scanInterval": "DAILY", "seriesCover": "FIRST",
        });
        for f in [
            "analyzeDimensions",
            "convertToCbz",
            "emptyTrashAfterScan",
            "hashFiles",
            "hashKoreader",
            "hashPages",
            "importBarcodeIsbn",
            "importComicInfoBook",
            "importComicInfoCollection",
            "importComicInfoReadList",
            "importComicInfoSeries",
            "importComicInfoSeriesAppendVolume",
            "importEpubBook",
            "importEpubSeries",
            "importLocalArtwork",
            "importMylarSeries",
            "repairExtensions",
            "scanCbx",
            "scanEpub",
            "scanForceModifiedTime",
            "scanOnStartup",
            "scanPdf",
            "unavailable",
        ] {
            v[f] = json!(false);
        }
        v["emptyTrashAfterScan"] = json!(true);
        v
    }

    fn series_metadata(title: &str, publisher: &str) -> Value {
        let mut v = json!({
            "alternateTitles": [], "created": TS, "lastModified": TS, "genres": [],
            "language": "en", "links": [], "publisher": publisher, "readingDirection": "LEFT_TO_RIGHT",
            "sharingLabels": [], "status": "ONGOING", "summary": "", "tags": [],
            "title": title, "titleSort": title,
        });
        for f in [
            "ageRatingLock",
            "alternateTitlesLock",
            "genresLock",
            "languageLock",
            "linksLock",
            "publisherLock",
            "readingDirectionLock",
            "sharingLabelsLock",
            "statusLock",
            "summaryLock",
            "tagsLock",
            "titleLock",
            "titleSortLock",
            "totalBookCountLock",
        ] {
            v[f] = json!(false);
        }
        v
    }

    fn series(id: &str, name: &str, publisher: &str) -> Value {
        json!({
            "id": id, "libraryId": "L1", "name": name, "url": format!("/data/comics/{name}"),
            "booksCount": 0, "booksInProgressCount": 0, "booksReadCount": 0, "booksUnreadCount": 0,
            "booksMetadata": {"authors": [], "created": TS, "lastModified": TS, "summary": "",
                              "summaryNumber": "", "tags": []},
            "created": TS, "deleted": false, "fileLastModified": TS, "lastModified": TS,
            "oneshot": false, "metadata": series_metadata(name, publisher),
        })
    }

    fn book(id: &str, series_id: &str, dir: &str, file: &str, number: &str) -> Value {
        let sort: f64 = number.parse().unwrap();
        json!({
            "id": id, "seriesId": series_id, "libraryId": "L1", "seriesTitle": dir,
            "name": file, "number": 1, "oneshot": false, "size": "1 MiB", "sizeBytes": 100,
            "url": format!("/data/comics/{dir}/{file}"), "fileHash": "",
            "created": TS, "lastModified": TS, "fileLastModified": TS, "deleted": false,
            "media": {"comment": "", "epubDivinaCompatible": false, "epubIsKepub": false,
                      "mediaProfile": "DIVINA", "mediaType": "application/zip", "pagesCount": 20,
                      "status": "READY"},
            "metadata": {"authors": [], "authorsLock": false, "created": TS, "lastModified": TS,
                         "isbn": "", "isbnLock": false, "links": [], "linksLock": false,
                         "number": number, "numberLock": false, "numberSort": sort,
                         "numberSortLock": false, "releaseDateLock": false, "summary": "",
                         "summaryLock": false, "tags": [], "tagsLock": false,
                         "title": "", "titleLock": false},
        })
    }

    fn page(content: Vec<Value>) -> Value {
        let n = content.len();
        json!({"content": content, "last": true, "totalElements": n, "totalPages": 1,
               "number": 0, "size": n, "numberOfElements": n, "first": true, "empty": n == 0})
    }

    /// Saga holds #1, #3 (Komga numbers it 2) and two copies of #4; Avengers
    /// holds `022` with a trailing year Komga sorted as #1.
    fn books() -> Vec<Value> {
        vec![
            book("B1", "S1", "Saga (2012)", "Saga 001 (2012).cbz", "1"),
            book("B2", "S1", "Saga (2012)", "Saga 003 (2012).cbz", "2"),
            book("B3", "S1", "Saga (2012)", "Saga 004 (2012).cbz", "4"),
            book(
                "B4",
                "S1",
                "Saga (2012)",
                "Saga 004 (2012) (Digital) (Zone-Empire).cbz",
                "4",
            ),
            book("B5", "S2", "Avengers (2013)", "Avengers 022 2013.cbz", "1"),
            book("B6", "S2", "Avengers (2013)", "Avengers -1 (2013).cbz", "2"),
        ]
    }

    fn readlist(id: &str, name: &str, ids: &[&str]) -> Value {
        json!({"id": id, "name": name, "bookIds": ids, "summary": "", "ordered": true,
               "filtered": false, "createdDate": TS, "lastModifiedDate": TS})
    }

    fn route(method: &str, path: &str) -> Option<Value> {
        let (path, _) = path.split_once('?').unwrap_or((path, ""));
        let all_series = || {
            vec![
                series("S1", "Saga (2012)", "Image"),
                series("S2", "Avengers (2013)", "Marvel"),
            ]
        };
        let in_series = |sid: &str| {
            books()
                .into_iter()
                .filter(|b| b["seriesId"] == sid)
                .collect::<Vec<_>>()
        };
        Some(match (method, path) {
            ("GET", "/api/v1/libraries") => json!([
                library("L1", "comics", "/data/comics"),
                library("L2", "manga", "/data/manga"),
            ]),
            ("GET", "/api/v1/libraries/L1") => library("L1", "comics", "/data/comics"),
            ("GET", "/api/v1/series") => page(all_series()),
            ("GET", "/api/v1/series/S1") => all_series().remove(0),
            ("GET", "/api/v1/series/S2") => all_series().remove(1),
            ("GET", "/api/v1/series/S1/books") => page(in_series("S1")),
            ("GET", "/api/v1/series/S2/books") => page(in_series("S2")),
            ("GET", "/api/v1/books") => page(books()),
            ("GET", "/api/v1/readlists") => page(vec![readlist("R1", "Event", &["B4", "B1"])]),
            ("POST", "/api/v1/readlists") => readlist("R2", "New", &[]),
            ("PATCH", _) | ("POST", _) | ("DELETE", _) => Value::Null,
            _ => return None,
        })
    }

    type Call = (String, String, Value);

    fn serve<F: FnOnce()>(body: F) -> Vec<Call> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        plugin_toolkit::capsink::with_cap_sink(
            Box::new(move |cap: &str, req: &str| {
                assert_eq!(cap, "http.request");
                let req: plugin_toolkit::abi::HttpRequest = serde_json::from_str(req).unwrap();
                let keyed = req
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("x-api-key") && v == "key");
                assert!(keyed, "missing api key on {}", req.url);
                let path = req.url.trim_start_matches("http://komga.test").to_string();
                let sent = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                log.lock()
                    .unwrap()
                    .push((req.method.clone(), path.clone(), sent));
                let (status, body) = match route(&req.method, &path) {
                    Some(Value::Null) => (204, String::new()),
                    Some(v) => (200, v.to_string()),
                    None => (404, "Not Found".to_string()),
                };
                Ok(serde_json::to_string(&plugin_toolkit::abi::HttpResponse {
                    status,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: body.into_bytes(),
                })
                .unwrap())
            }),
            body,
        );
        let out = seen.lock().unwrap().clone();
        out
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn komga() -> Komga {
        Komga::new("http://komga.test/", "key", false).unwrap()
    }

    fn writes(calls: &[Call]) -> Vec<String> {
        calls
            .iter()
            .filter(|(m, _, _)| m != "GET")
            .map(|(m, p, _)| format!("{m} {p}"))
            .collect()
    }

    fn issue(series: &str, n: &str) -> MediaIdentity {
        MediaIdentity {
            title: String::new(),
            year: None,
            external_ids: Vec::new(),
            series: Some(SeriesRef {
                name: series.into(),
                sequence: Some(n.into()),
            }),
        }
    }

    fn named(title: &str) -> MediaIdentity {
        MediaIdentity {
            title: title.into(),
            year: None,
            external_ids: Vec::new(),
            series: None,
        }
    }

    #[test]
    fn advertises_served_by_comics_verbs() {
        let m = KomgaMedia;
        assert_eq!(m.name(), "komga");
        assert_eq!(m.media_type(), MediaType::Comics);
        for cap in [
            Capability::ServedBy,
            Capability::Url,
            Capability::Units,
            Capability::Rescan,
            Capability::Scan,
            Capability::Collections,
            Capability::Metadata,
            Capability::LibraryState,
            Capability::SeriesAudit,
            Capability::Dedupe,
            Capability::Renumber,
        ] {
            assert!(m.capabilities().contains(&cap), "missing {cap:?}");
        }
    }

    #[test]
    fn units_carry_series_and_sequence_from_the_comics_library_only() {
        let mut got = Vec::new();
        let calls = serve(|| got = block(units(&komga())).unwrap());
        assert!(calls.iter().all(|(_, p, _)| !p.contains("L2")), "{calls:?}");
        assert_eq!(got.len(), 6);
        let u = &got[0];
        assert_eq!(u.identity.title, "Saga 001 (2012)");
        let s = u.identity.series.as_ref().unwrap();
        assert_eq!(
            (s.name.as_str(), s.sequence.as_deref()),
            ("Saga (2012)", Some("1"))
        );
        assert_eq!(
            u.sources[0].url.as_deref(),
            Some("http://komga.test/book/B1")
        );
        assert_eq!(u.served_by, ["komga"]);
    }

    #[test]
    fn series_audit_uses_filename_numbers() {
        let mut got = Vec::new();
        serve(|| {
            got = block(series_audit(
                &komga(),
                &SeriesAuditRequest {
                    series: Some("saga (2012)".into()),
                },
            ))
            .unwrap()
        });
        assert_eq!(got.len(), 1);
        // Komga's own numbers (1, 2, 4) would report #3 missing.
        assert_eq!(
            got[0].missing,
            [plugin_toolkit::media::NumberRange { from: 2, to: 2 }]
        );
        assert_eq!(got[0].missing_count, 1);
        assert!(!got[0].complete);
    }

    #[test]
    fn scan_dry_run_names_libraries_and_execute_scans_shallow() {
        let req = |dry_run| MediaScanRequest {
            scope: Scope::All,
            dry_run,
        };
        let mut msg = None;
        let calls = serve(|| msg = block(scan(&komga(), &req(true))).unwrap().message);
        assert!(writes(&calls).is_empty(), "{calls:?}");
        assert_eq!(msg.as_deref(), Some("would scan comics"));
        let calls = serve(|| {
            block(scan(&komga(), &req(false))).unwrap();
        });
        assert_eq!(
            writes(&calls),
            ["POST /api/v1/libraries/L1/scan?deep=false"]
        );
    }

    #[test]
    fn scan_path_and_rescan_resolve_the_holding_library() {
        let calls = serve(|| {
            let req = MediaScanRequest {
                scope: Scope::Path("/data/manga/Berserk".into()),
                dry_run: false,
            };
            block(scan(&komga(), &req)).unwrap();
            let target = RescanTarget {
                change: PathChange::Replaced,
                external_ids: Vec::new(),
                old_path: Some("/data/comics/Saga (2012)/Saga 001 (2012).cbz".into()),
                new_path: None,
                title: None,
            };
            block(rescan(&komga(), &target)).unwrap();
            let far = MediaScanRequest {
                scope: Scope::Path("/data/comicsx".into()),
                dry_run: false,
            };
            assert!(matches!(
                block(scan(&komga(), &far)),
                Err(MediaError::NotFound(_))
            ));
        });
        assert_eq!(
            writes(&calls),
            [
                "POST /api/v1/libraries/L2/scan?deep=false",
                "POST /api/v1/libraries/L1/scan?deep=false"
            ]
        );
    }

    #[test]
    fn collections_list_series_in_order_and_readlists_by_identity() {
        let mut got = Vec::new();
        serve(|| got = block(collection_get(&komga(), &CollectionQuery::default())).unwrap());
        let saga = got.iter().find(|c| c.id == "S1").unwrap();
        assert_eq!(saga.kind, CollectionKind::Series);
        let seq: Vec<_> = saga
            .items
            .iter()
            .map(|i| i.series.as_ref().unwrap().sequence.clone().unwrap())
            .collect();
        assert_eq!(seq, ["1", "2", "4", "4"]);
        let rl = got.iter().find(|c| c.id == "R1").unwrap();
        assert_eq!(rl.kind, CollectionKind::Readlist);
        assert_eq!(rl.items[0].title, "Saga 004 (2012) (Digital) (Zone-Empire)");
        assert_eq!(rl.items[1].title, "Saga 001 (2012)");
    }

    fn readlist_set(name: &str, items: Vec<MediaIdentity>, dry_run: bool) -> CollectionSet {
        CollectionSet {
            collection: Collection {
                id: String::new(),
                name: name.into(),
                kind: CollectionKind::Readlist,
                items,
            },
            dry_run,
        }
    }

    #[test]
    fn readlist_set_resolves_identities_and_honours_dry_run() {
        let items = || vec![issue("Avengers (2013)", "1"), issue("Saga (2012)", "1")];
        let mut msg = None;
        let calls = serve(|| {
            msg = block(collection_set(
                &komga(),
                &readlist_set("Event", items(), true),
            ))
            .unwrap()
            .message
        });
        assert!(writes(&calls).is_empty(), "{calls:?}");
        assert!(msg.unwrap().starts_with("would update readlist 'Event'"));
        let calls = serve(|| {
            block(collection_set(
                &komga(),
                &readlist_set("Event", items(), false),
            ))
            .unwrap();
            block(collection_set(
                &komga(),
                &readlist_set("New", items(), false),
            ))
            .unwrap();
        });
        let w: Vec<&Call> = calls.iter().filter(|(m, _, _)| m != "GET").collect();
        assert_eq!(w[0].1, "/api/v1/readlists/R1");
        assert_eq!(w[0].2["bookIds"], json!(["B5", "B1"]));
        assert_eq!(
            (w[1].0.as_str(), w[1].1.as_str()),
            ("POST", "/api/v1/readlists")
        );
        assert_eq!(w[1].2["name"], "New");
    }

    #[test]
    fn readlist_set_refuses_unresolved_entries_and_series_writes() {
        serve(|| {
            let e = block(collection_set(
                &komga(),
                &readlist_set("Event", vec![issue("Saga (2012)", "9")], false),
            ))
            .unwrap_err();
            assert!(e.to_string().contains("has no #9"), "{e}");
            let mut req = readlist_set("Saga", vec![], false);
            req.collection.kind = CollectionKind::Series;
            assert!(block(collection_set(&komga(), &req)).is_err());
        });
    }

    #[test]
    fn metadata_reads_series_fields_and_sets_only_changes() {
        let mut got = None;
        serve(|| got = Some(block(metadata_get(&komga(), &named("Saga (2012)"))).unwrap()));
        let got = got.unwrap();
        assert_eq!(got.fields["publisher"], "Image");
        assert_eq!(got.fields["status"], "ONGOING");
        let set = |publisher: &str, dry_run| MetadataSet {
            metadata: Metadata {
                identity: named("Saga (2012)"),
                fields: [("publisher".to_string(), publisher.to_string())].into(),
            },
            dry_run,
        };
        let calls = serve(|| {
            let m = block(metadata_set(&komga(), &set("Image", false))).unwrap();
            assert_eq!(m.message.as_deref(), Some("no changes"));
            let m = block(metadata_set(&komga(), &set("Skybound", true))).unwrap();
            assert!(m.message.unwrap().starts_with("would set publisher"));
        });
        assert!(writes(&calls).is_empty(), "{calls:?}");
        serve(|| {
            // The stub never takes the write, so the read-back must fail it.
            let e = block(metadata_set(&komga(), &set("Skybound", false))).unwrap_err();
            assert!(e.to_string().contains("did not take"), "{e}");
            let bad = MetadataSet {
                metadata: Metadata {
                    identity: named("Saga (2012)"),
                    fields: [("colour".to_string(), "x".to_string())].into(),
                },
                dry_run: true,
            };
            assert!(block(metadata_set(&komga(), &bad)).is_err());
            assert!(block(metadata_get(&komga(), &issue("Saga (2012)", "1"))).is_err());
        });
    }

    #[test]
    fn library_state_reports_books_with_their_format() {
        let mut got = None;
        serve(|| {
            got = Some(
                block(library_state(
                    &komga(),
                    &Scope::Item(issue("Saga (2012)", "4")),
                ))
                .unwrap(),
            )
        });
        let got = got.unwrap();
        assert_eq!(got.item_count, 2);
        assert_eq!(got.items[0].editions, ["cbz"]);
        assert_eq!(got.items[0].id.as_deref(), Some("B3"));
    }

    #[test]
    fn dedupe_keeps_the_release_copy_and_honours_dry_run() {
        let req = |dry_run| DedupeRequest {
            scope: Scope::Item(named("Saga (2012)")),
            dry_run,
        };
        let mut report = None;
        let calls = serve(|| report = Some(block(dedupe(&komga(), &req(true))).unwrap()));
        assert!(writes(&calls).is_empty(), "{calls:?}");
        let report = report.unwrap();
        assert!(!report.applied);
        let deletes: Vec<_> = report
            .changes
            .iter()
            .filter(|c| c.action == "delete")
            .collect();
        assert_eq!(deletes.len(), 1);
        assert_eq!(
            deletes[0].identity.as_ref().unwrap().title,
            "Saga 004 (2012)"
        );
        let calls = serve(|| assert!(block(dedupe(&komga(), &req(false))).unwrap().applied));
        assert_eq!(
            writes(&calls),
            [
                "DELETE /api/v1/books/B3/file",
                "POST /api/v1/libraries/L1/scan?deep=false"
            ]
        );
    }

    #[test]
    fn renumber_writes_filename_numbers_and_never_a_trailing_year() {
        let req = |series: &str, dry_run| RenumberRequest {
            series: series.into(),
            dry_run,
        };
        let calls = serve(|| {
            let r = block(renumber(&komga(), &req("Avengers (2013)", true))).unwrap();
            assert!(r.changes.iter().all(|c| c.action == "skip"), "{r:?}");
            let why: Vec<&str> = r
                .changes
                .iter()
                .filter_map(|c| c.detail.as_deref())
                .collect();
            assert!(why[0].contains("looks like a year"), "{why:?}");
            assert!(why[1].contains("negative issue number"), "{why:?}");
        });
        assert!(writes(&calls).is_empty(), "{calls:?}");
        let calls = serve(|| {
            block(renumber(&komga(), &req("Saga (2012)", false))).unwrap();
        });
        let w: Vec<&Call> = calls.iter().filter(|(m, _, _)| m != "GET").collect();
        assert_eq!(w.len(), 1, "{calls:?}");
        assert_eq!(w[0].1, "/api/v1/books/B2/metadata");
        assert_eq!(w[0].2["number"], "3");
        assert_eq!(w[0].2["numberLock"], true);
    }
}
