use std::collections::{BTreeMap, BTreeSet};

use plugin_toolkit::prelude::*;

use crate::api::{check_id, Komga, Library, ReadList};
use crate::audit::{DedupeGroup, DedupeLoser, LibraryData};
use crate::execute;
use crate::readlist::{self, Catalog, ReadlistDiff, ReadlistEntry, SeriesMatch};

pub(crate) fn is_comics(l: &Library) -> bool {
    matches!(l.name.trim().to_lowercase().as_str(), "comics" | "comic")
}

pub(crate) async fn libraries_in_scope(
    k: &Komga,
    library_id: Option<&str>,
) -> Result<Vec<Library>> {
    if let Some(lid) = library_id {
        return Ok(vec![k.library(lid).await?]);
    }
    let libs: Vec<Library> = k.libraries().await?.into_iter().filter(is_comics).collect();
    if libs.is_empty() {
        bail!("no library is named \"comics\"; pass a library id");
    }
    Ok(libs)
}

pub(crate) async fn collect(
    k: &Komga,
    library_id: Option<&str>,
    series_id: Option<&str>,
) -> Result<Vec<LibraryData>> {
    match (library_id, series_id) {
        (Some(_), Some(_)) => bail!("pass a library id or a series id, not both"),
        (_, Some(sid)) => {
            let series = k.series(sid).await?;
            Ok(vec![LibraryData {
                library: k.library(&series.library_id).await?,
                books: k.series_books(sid).await?,
                series: vec![series],
            }])
        }
        (lid, None) => {
            let mut out = Vec::new();
            for library in libraries_in_scope(k, lid).await? {
                out.push(LibraryData {
                    series: k.library_series(&library.id).await?,
                    books: k.library_books(&library.id).await?,
                    library,
                });
            }
            Ok(out)
        }
    }
}

#[orca::object(eq)]
pub struct Failure {
    pub id: String,
    pub error: String,
}

#[orca::object(eq)]
pub struct Dropped {
    pub id: String,
    pub reason: String,
}

pub(crate) trait DedupeOps {
    async fn delete_book_file(&self, book_id: &str) -> Result<()>;
    async fn enable_empty_trash_after_scan(&self, library_id: &str) -> Result<()>;
    async fn scan(&self, library_id: &str, deep: bool) -> Result<()>;
}

impl DedupeOps for Komga {
    async fn delete_book_file(&self, book_id: &str) -> Result<()> {
        Komga::delete_book_file(self, book_id).await
    }
    async fn enable_empty_trash_after_scan(&self, library_id: &str) -> Result<()> {
        Komga::enable_empty_trash_after_scan(self, library_id).await
    }
    async fn scan(&self, library_id: &str, deep: bool) -> Result<()> {
        Komga::scan(self, library_id, deep).await
    }
}

#[derive(Debug, Default)]
pub(crate) struct DedupeApplied {
    pub scans: Vec<ScanTarget>,
    pub deleted: Vec<String>,
    pub dropped: Vec<Dropped>,
    pub failed: Vec<Failure>,
}

pub(crate) fn deletable(
    groups: &[DedupeGroup],
    allow_orphan: bool,
) -> impl Iterator<Item = (&DedupeLoser, &str)> {
    groups.iter().flat_map(move |g| {
        g.delete
            .iter()
            .filter(move |l| allow_orphan || !l.last_copy)
            .map(move |l| (l, g.library_id.as_str()))
    })
}

pub(crate) async fn apply_dedupe<O: DedupeOps>(
    ops: &O,
    libraries: &[Library],
    groups: &[DedupeGroup],
    confirmed: &[String],
    execute: bool,
    allow_orphan: bool,
) -> Result<DedupeApplied> {
    const TOOL: &str = "komga dedupe";
    let planned: Vec<(&str, &str)> = deletable(groups, allow_orphan)
        .map(|(l, lib)| (l.book_id.as_str(), lib))
        .collect();
    let last_copies: BTreeSet<&str> = groups
        .iter()
        .flat_map(|g| &g.delete)
        .filter(|l| l.last_copy && !allow_orphan)
        .map(|l| l.book_id.as_str())
        .collect();
    let planned_ids: Vec<String> = planned.iter().map(|(id, _)| id.to_string()).collect();
    let mut out = DedupeApplied::default();
    let mut touched: BTreeSet<&str> = planned.iter().map(|(_, lib)| *lib).collect();
    if execute {
        if confirmed.is_empty() && !planned_ids.is_empty() {
            bail!("{TOOL}: execute needs `books` from the dry run's delete_book_ids");
        }
        let (act, dropped) = execute::intersect(confirmed, &planned_ids);
        out.dropped = dropped
            .into_iter()
            .map(|id| Dropped {
                reason: if last_copies.contains(id.as_str()) {
                    "last copy; pass allow_orphan".into()
                } else {
                    "not in the current plan".into()
                },
                id,
            })
            .collect();
        touched.clear();
        for id in act {
            match ops.delete_book_file(&id).await {
                Ok(()) => {
                    if let Some((_, lib)) = planned.iter().find(|(b, _)| *b == id) {
                        touched.insert(lib);
                    }
                    out.deleted.push(id);
                }
                Err(e) => out.failed.push(Failure {
                    id,
                    error: format!("{e:#}"),
                }),
            }
        }
    }
    for lib in libraries.iter().filter(|l| touched.contains(l.id.as_str())) {
        let mut t = ScanTarget {
            library_id: lib.id.clone(),
            library_name: lib.name.clone(),
            deep: false,
            enable_empty_trash_after_scan: !lib.empty_trash_after_scan,
            triggered: false,
        };
        if execute {
            let step = async {
                if t.enable_empty_trash_after_scan {
                    ops.enable_empty_trash_after_scan(&lib.id).await?;
                }
                ops.scan(&lib.id, false).await
            };
            match step.await {
                Ok(()) => t.triggered = true,
                Err(e) => out.failed.push(Failure {
                    id: lib.id.clone(),
                    error: format!("{e:#}"),
                }),
            }
        }
        out.scans.push(t);
    }
    Ok(out)
}

#[orca::object(eq)]
pub struct ScanTarget {
    pub library_id: String,
    pub library_name: String,
    pub deep: bool,
    pub enable_empty_trash_after_scan: bool,
    pub triggered: bool,
}

pub(crate) async fn readlist_catalog(
    k: &Komga,
    library_id: Option<&str>,
    entries: &[ReadlistEntry],
) -> Result<Catalog> {
    let mut series = Vec::new();
    let mut names = Vec::new();
    for lib in libraries_in_scope(k, library_id).await? {
        series.extend(k.library_series(&lib.id).await?);
        names.push(lib.name);
    }
    let mut foreign = BTreeSet::new();
    let mut books = BTreeMap::new();
    let mut direct = BTreeMap::new();
    for e in entries {
        if let Some(id) = &e.book {
            if !direct.contains_key(id) {
                let found = match check_id(id) {
                    Ok(id) => k.book(id).await,
                    Err(e) => Err(e),
                };
                direct.insert(id.clone(), found.map_err(|e| format!("{e:#}")));
            }
        }
        if let Some(key) = &e.series {
            match readlist::find_series(&series, key) {
                SeriesMatch::One(s) => {
                    if !books.contains_key(&s.id) {
                        books.insert(s.id.clone(), k.series_books(&s.id).await?);
                    }
                }
                SeriesMatch::None => {
                    let key = key.trim();
                    if check_id(key).is_ok()
                        && !foreign.contains(key)
                        && k.series(key).await.is_ok()
                    {
                        foreign.insert(key.to_string());
                    }
                }
                SeriesMatch::Many(_) => {}
            }
        }
    }
    Ok(Catalog {
        scope: names.join(", "),
        foreign,
        series,
        books,
        direct,
    })
}

pub(crate) fn find_readlist(all: &[ReadList], name: &str) -> Result<Option<ReadList>> {
    let hits: Vec<&ReadList> = all
        .iter()
        .filter(|r| r.name.trim().to_lowercase() == name.trim().to_lowercase())
        .collect();
    match hits.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some((*one).clone())),
        many => bail!(
            "{} readlists are named '{name}': {}",
            many.len(),
            many.iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub(crate) trait ReadlistOps {
    async fn create_readlist(
        &self,
        name: &str,
        summary: &str,
        book_ids: &[String],
    ) -> Result<String>;
    async fn update_readlist(
        &self,
        id: &str,
        book_ids: &[String],
        summary: Option<&str>,
    ) -> Result<()>;
}

impl ReadlistOps for Komga {
    async fn create_readlist(
        &self,
        name: &str,
        summary: &str,
        book_ids: &[String],
    ) -> Result<String> {
        Komga::create_readlist(self, name, summary, book_ids).await
    }
    async fn update_readlist(
        &self,
        id: &str,
        book_ids: &[String],
        summary: Option<&str>,
    ) -> Result<()> {
        Komga::update_readlist(self, id, book_ids, summary).await
    }
}

pub(crate) struct Confirmed<'a> {
    pub book_ids: &'a [String],
    pub current: &'a [String],
}

pub(crate) async fn apply_readlist<O: ReadlistOps>(
    ops: &O,
    name: &str,
    summary: Option<&str>,
    diff: &ReadlistDiff,
    want: &[String],
    unresolved: usize,
    confirmed: &Confirmed<'_>,
) -> Result<Option<String>> {
    const TOOL: &str = "komga readlist";
    if unresolved > 0 {
        bail!("{TOOL}: {unresolved} entries are unresolved; nothing was written");
    }
    if want.is_empty() {
        bail!("{TOOL}: no books to write");
    }
    if confirmed.book_ids != want {
        bail!(
            "{TOOL}: execute needs `book_ids` equal to the dry run's, in order; the plan differs"
        );
    }
    match diff.readlist_id {
        None if !confirmed.current.is_empty() => bail!(
            "{TOOL}: readlist '{name}' no longer exists; re-run the dry run; nothing was written"
        ),
        Some(_) if confirmed.current != diff.current.as_slice() => {
            let what = if confirmed.current.is_empty() {
                "now exists"
            } else {
                "changed since the dry run"
            };
            bail!("{TOOL}: readlist '{name}' {what}; re-run the dry run; nothing was written")
        }
        _ => {}
    }
    match (diff.action.as_str(), &diff.readlist_id) {
        ("none", id) => Ok(id.clone()),
        ("create", _) => ops
            .create_readlist(name, summary.unwrap_or(""), want)
            .await
            .map(Some),
        ("update", Some(id)) => ops
            .update_readlist(id, want, summary)
            .await
            .map(|()| Some(id.clone())),
        (action, _) => bail!("{TOOL}: unexpected plan action '{action}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    #[derive(Default)]
    struct Mock {
        calls: Mutex<Vec<String>>,
        fail_delete: Option<&'static str>,
    }

    impl DedupeOps for Mock {
        async fn delete_book_file(&self, book_id: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("delete {book_id}"));
            if self.fail_delete == Some(book_id) {
                bail!("boom");
            }
            Ok(())
        }
        async fn enable_empty_trash_after_scan(&self, library_id: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("trash {library_id}"));
            Ok(())
        }
        async fn scan(&self, library_id: &str, deep: bool) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("scan {library_id} deep={deep}"));
            Ok(())
        }
    }

    fn library(id: &str, empty_trash: bool) -> Library {
        Library {
            id: id.into(),
            name: id.into(),
            root: format!("/{id}"),
            empty_trash_after_scan: empty_trash,
        }
    }

    fn group(lib: &str, delete: &[&str]) -> DedupeGroup {
        DedupeGroup {
            library_id: lib.into(),
            series_id: "S".into(),
            series_name: "S (2000)".into(),
            number: "1".into(),
            keep: None,
            kept_elsewhere: None,
            delete: delete
                .iter()
                .map(|id| DedupeLoser {
                    book_id: (*id).into(),
                    file: format!("{id}.cbz"),
                    size_bytes: 1,
                    reason: "r".into(),
                    last_copy: false,
                })
                .collect(),
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[tokio::test]
    async fn dry_run_touches_nothing_and_lists_scans() {
        let m = Mock::default();
        let libs = [library("L1", true), library("L2", false)];
        let out = apply_dedupe(&m, &libs, &[group("L1", &["a"])], &[], false, false)
            .await
            .unwrap();
        assert!(m.calls.lock().unwrap().is_empty());
        assert_eq!(out.scans.len(), 1);
        assert_eq!(out.scans[0].library_id, "L1");
        assert!(!out.scans[0].deep);
    }

    #[tokio::test]
    async fn execute_deletes_confirmed_planned_ids_and_scans_touched_libraries() {
        let m = Mock {
            fail_delete: Some("c"),
            ..Default::default()
        };
        let libs = [
            library("L1", true),
            library("L2", false),
            library("L3", false),
        ];
        let groups = [
            group("L1", &["a"]),
            group("L2", &["c"]),
            group("L3", &["d"]),
        ];
        let out = apply_dedupe(
            &m,
            &libs,
            &groups,
            &strs(&["a", "c", "zz", "a"]),
            true,
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.deleted, vec!["a"]);
        assert_eq!(
            out.dropped,
            vec![Dropped {
                id: "zz".into(),
                reason: "not in the current plan".into(),
            }]
        );
        assert_eq!(out.failed.len(), 1);
        assert_eq!(out.failed[0].id, "c");
        assert_eq!(
            *m.calls.lock().unwrap(),
            strs(&["delete a", "delete c", "scan L1 deep=false"])
        );
        assert_eq!(out.scans.len(), 1);
        assert!(out.scans[0].triggered);
    }

    #[tokio::test]
    async fn execute_turns_on_empty_trash_before_scanning() {
        let m = Mock::default();
        let libs = [library("L2", false)];
        apply_dedupe(
            &m,
            &libs,
            &[group("L2", &["b"])],
            &strs(&["b"]),
            true,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            *m.calls.lock().unwrap(),
            strs(&["delete b", "trash L2", "scan L2 deep=false"])
        );
    }

    #[tokio::test]
    async fn execute_without_confirmed_ids_is_refused() {
        let m = Mock::default();
        let libs = [library("L1", true)];
        assert!(
            apply_dedupe(&m, &libs, &[group("L1", &["a"])], &[], true, false)
                .await
                .is_err()
        );
        assert!(m.calls.lock().unwrap().is_empty());
    }

    fn last_copy(lib: &str, id: &str) -> DedupeGroup {
        let mut g = group(lib, &[id]);
        g.delete[0].last_copy = true;
        g
    }

    #[tokio::test]
    async fn last_copies_need_allow_orphan() {
        let libs = [library("L1", true)];
        let groups = [group("L1", &["a"]), last_copy("L1", "o")];
        let m = Mock::default();
        let out = apply_dedupe(&m, &libs, &groups, &strs(&["a", "o"]), true, false)
            .await
            .unwrap();
        assert_eq!(out.deleted, vec!["a"]);
        assert_eq!(
            out.dropped,
            vec![Dropped {
                id: "o".into(),
                reason: "last copy; pass allow_orphan".into(),
            }]
        );
        assert_eq!(
            deletable(&groups, false)
                .map(|(l, _)| l.book_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );

        let m = Mock::default();
        let out = apply_dedupe(&m, &libs, &groups, &strs(&["a", "o"]), true, true)
            .await
            .unwrap();
        assert_eq!(out.deleted, vec!["a", "o"]);
        assert!(out.dropped.is_empty());
    }

    #[tokio::test]
    async fn a_library_with_only_last_copies_is_not_scanned_without_allow_orphan() {
        let m = Mock::default();
        let libs = [library("L1", true)];
        let out = apply_dedupe(&m, &libs, &[last_copy("L1", "o")], &[], false, false)
            .await
            .unwrap();
        assert!(out.scans.is_empty());
    }

    #[test]
    fn only_a_library_named_comics_is_auto_selected() {
        assert!(is_comics(&library("Comics", true)));
        assert!(is_comics(&library(" comic ", true)));
        assert!(!is_comics(&library("Comics & Manga", true)));
        assert!(!is_comics(&library("manga", true)));
    }

    impl ReadlistOps for Mock {
        async fn create_readlist(
            &self,
            name: &str,
            summary: &str,
            book_ids: &[String],
        ) -> Result<String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("create {name} [{summary}] {}", book_ids.join(",")));
            Ok("NEW".into())
        }
        async fn update_readlist(
            &self,
            id: &str,
            book_ids: &[String],
            summary: Option<&str>,
        ) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("update {id} {summary:?} {}", book_ids.join(",")));
            Ok(())
        }
    }

    fn plan(action: &str, id: Option<&str>) -> ReadlistDiff {
        ReadlistDiff {
            action: action.into(),
            readlist_id: id.map(Into::into),
            added: Vec::new(),
            removed: Vec::new(),
            reordered: false,
            summary_changed: false,
            ordered_changed: false,
            current: if id.is_some() {
                strs(&["a"])
            } else {
                Vec::new()
            },
        }
    }

    fn ok<'a>(want: &'a [String], current: &'a [String]) -> Confirmed<'a> {
        Confirmed {
            book_ids: want,
            current,
        }
    }

    #[tokio::test]
    async fn readlist_creates_or_updates_the_confirmed_order() {
        let m = Mock::default();
        let want = strs(&["b", "a"]);
        let cur = strs(&["a"]);
        let id = apply_readlist(
            &m,
            "SW",
            None,
            &plan("create", None),
            &want,
            0,
            &ok(&want, &[]),
        )
        .await
        .unwrap();
        assert_eq!(id.as_deref(), Some("NEW"));
        let p = plan("update", Some("R"));
        apply_readlist(&m, "SW", Some("s"), &p, &want, 0, &ok(&want, &cur))
            .await
            .unwrap();
        let p = plan("none", Some("R"));
        apply_readlist(&m, "SW", None, &p, &want, 0, &ok(&want, &cur))
            .await
            .unwrap();
        assert_eq!(
            *m.calls.lock().unwrap(),
            strs(&["create SW [] b,a", "update R Some(\"s\") b,a"])
        );
    }

    #[tokio::test]
    async fn readlist_refuses_unresolved_or_unconfirmed_plans() {
        let m = Mock::default();
        let want = strs(&["a", "b"]);
        let cur = strs(&["a"]);
        let p = plan("update", Some("R"));
        assert!(
            apply_readlist(&m, "SW", None, &p, &want, 1, &ok(&want, &cur))
                .await
                .is_err()
        );
        assert!(apply_readlist(&m, "SW", None, &p, &want, 0, &ok(&[], &cur))
            .await
            .is_err());
        let reversed = strs(&["b", "a"]);
        assert!(
            apply_readlist(&m, "SW", None, &p, &want, 0, &ok(&reversed, &cur))
                .await
                .is_err()
        );
        assert!(apply_readlist(&m, "SW", None, &p, &[], 0, &ok(&[], &cur))
            .await
            .is_err());
        assert!(m.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn readlist_refuses_a_list_changed_since_the_dry_run() {
        let m = Mock::default();
        let want = strs(&["a", "b"]);
        let err = |r: Result<Option<String>>| r.unwrap_err().to_string();
        let p = plan("update", Some("R"));
        let e = err(apply_readlist(&m, "SW", None, &p, &want, 0, &ok(&want, &[])).await);
        assert!(e.contains("now exists"), "{e}");
        let seen = strs(&["z"]);
        let e = err(apply_readlist(&m, "SW", None, &p, &want, 0, &ok(&want, &seen)).await);
        assert!(e.contains("changed since the dry run"), "{e}");
        let p = plan("create", None);
        let e = err(apply_readlist(&m, "SW", None, &p, &want, 0, &ok(&want, &seen)).await);
        assert!(e.contains("no longer exists"), "{e}");
        assert!(m.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn readlist_name_matches_regardless_of_case() {
        let r = |id: &str, name: &str| ReadList {
            id: id.into(),
            name: name.into(),
            summary: String::new(),
            ordered: true,
            book_ids: Vec::new(),
        };
        let all = [r("R1", "Secret Wars"), r("R2", "Other")];
        assert_eq!(
            find_readlist(&all, " secret wars").unwrap().unwrap().id,
            "R1"
        );
        assert!(find_readlist(&all, "Nope").unwrap().is_none());
        assert!(find_readlist(&[r("R1", "x"), r("R2", "X")], "x").is_err());
    }
}
