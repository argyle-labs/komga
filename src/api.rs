//! Komga REST client (`/api/v1`), authenticated with an `X-API-Key` header.
//! Requests ride orca's `http.request` capability (`delegated-http`).

use plugin_toolkit::prelude::*;
use plugin_toolkit::reqwest::{Client, RequestBuilder};
use plugin_toolkit::serde_json;

const PAGE_SIZE: usize = 500;

pub struct Komga {
    http: Client,
    base: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
pub struct Library {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub empty_trash_after_scan: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
pub struct Series {
    pub id: String,
    pub library_id: String,
    /// Folder name; the title can differ when ComicInfo sets one.
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
pub struct BookMetadata {
    pub number: String,
    pub number_sort: f64,
    #[serde(default)]
    pub number_lock: bool,
    #[serde(default)]
    pub number_sort_lock: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
pub struct Book {
    pub id: String,
    pub series_id: String,
    /// Absolute file path inside Komga's container.
    pub url: String,
    #[serde(default)]
    pub size_bytes: i64,
    pub metadata: BookMetadata,
}

impl Book {
    pub fn file_name(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or(&self.url)
    }
}

#[derive(Deserialize)]
#[serde(crate = "plugin_toolkit::serde")]
struct Page<T> {
    content: Vec<T>,
    last: bool,
}

#[derive(Serialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
struct NumberPatch<'a> {
    number: &'a str,
    number_sort: f64,
    number_lock: bool,
    number_sort_lock: bool,
}

#[derive(Serialize)]
#[serde(crate = "plugin_toolkit::serde", rename_all = "camelCase")]
struct EmptyTrashPatch {
    empty_trash_after_scan: bool,
}

/// Komga ids are alphanumeric; anything else would reshape the request path.
pub fn check_id(id: &str) -> Result<&str> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("'{id}' is not a Komga id");
    }
    Ok(id)
}

impl Komga {
    pub fn new(base_url: &str, api_key: &str, insecure: bool) -> Result<Self> {
        let http = plugin_toolkit::api_client::ApiClientBuilder::new()
            .header("X-API-Key", api_key)?
            .insecure(insecure)
            .build()?;
        Ok(Self {
            http,
            base: base_url.trim_end_matches('/').to_string(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.base)
    }

    async fn send(&self, req: RequestBuilder, what: &str) -> Result<Vec<u8>> {
        let resp = req.send().await.map_err(|e| anyhow!("komga {what}: {e}"))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|e| anyhow!("komga {what}: {e}"))?;
        if !status.is_success() {
            bail!(
                "komga {what}: http {}: {}",
                status.as_u16(),
                clip(&String::from_utf8_lossy(&body))
            );
        }
        Ok(body)
    }

    async fn get<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T> {
        let body = self.send(self.http.get(self.url(path)), path).await?;
        serde_json::from_slice(&body).map_err(|e| anyhow!("decode komga {path}: {e}"))
    }

    async fn paged<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<Vec<T>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut out = Vec::new();
        for page in 0.. {
            let p: Page<T> = self
                .get(&format!("{path}{sep}size={PAGE_SIZE}&page={page}"))
                .await?;
            out.extend(p.content);
            if p.last {
                break;
            }
        }
        Ok(out)
    }

    pub async fn libraries(&self) -> Result<Vec<Library>> {
        self.get("libraries").await
    }

    pub async fn library(&self, id: &str) -> Result<Library> {
        self.get(&format!("libraries/{}", check_id(id)?)).await
    }

    pub async fn series(&self, id: &str) -> Result<Series> {
        self.get(&format!("series/{}", check_id(id)?)).await
    }

    pub async fn library_series(&self, library_id: &str) -> Result<Vec<Series>> {
        self.paged(&format!("series?library_id={}", check_id(library_id)?))
            .await
    }

    pub async fn library_books(&self, library_id: &str) -> Result<Vec<Book>> {
        self.paged(&format!("books?library_id={}", check_id(library_id)?))
            .await
    }

    pub async fn series_books(&self, series_id: &str) -> Result<Vec<Book>> {
        self.paged(&format!("series/{}/books", check_id(series_id)?))
            .await
    }

    /// Set number and sort number with both locks, so rescans keep them.
    pub async fn set_number(&self, book_id: &str, number: &str, number_sort: f64) -> Result<()> {
        let path = format!("books/{}/metadata", check_id(book_id)?);
        let body = NumberPatch {
            number,
            number_sort,
            number_lock: true,
            number_sort_lock: true,
        };
        self.send(self.http.patch(self.url(&path)).json(&body), &path)
            .await
            .map(drop)
    }

    /// Delete the book's file from disk through Komga, which drops the book.
    pub async fn delete_book_file(&self, book_id: &str) -> Result<()> {
        let path = format!("books/{}/file", check_id(book_id)?);
        self.send(self.http.delete(self.url(&path)), &path)
            .await
            .map(drop)
    }

    pub async fn enable_empty_trash_after_scan(&self, library_id: &str) -> Result<()> {
        let path = format!("libraries/{}", check_id(library_id)?);
        let body = EmptyTrashPatch {
            empty_trash_after_scan: true,
        };
        self.send(self.http.patch(self.url(&path)).json(&body), &path)
            .await
            .map(drop)
    }

    pub async fn scan(&self, library_id: &str, deep: bool) -> Result<()> {
        let path = format!("libraries/{}/scan?deep={deep}", check_id(library_id)?);
        self.send(self.http.post(self.url(&path)), &path)
            .await
            .map(drop)
    }
}

fn clip(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(200) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_must_be_alphanumeric() {
        assert!(check_id("0PS084DCHJ1HH").is_ok());
        assert!(check_id("").is_err());
        assert!(check_id("../libraries").is_err());
        assert!(check_id("a?b").is_err());
    }

    #[test]
    fn book_metadata_decodes_from_komga_json() {
        let b: Book = serde_json::from_value(json!({
            "id": "B1", "seriesId": "S1", "libraryId": "L1",
            "url": "/data/media/comics/Saga (2012)/Saga 03 (2012).cbz",
            "sizeBytes": 42,
            "metadata": {"number": "1", "numberSort": 1.0, "numberLock": false, "numberSortLock": true}
        }))
        .unwrap();
        assert_eq!(b.file_name(), "Saga 03 (2012).cbz");
        assert_eq!(b.metadata.number_sort, 1.0);
        assert!(b.metadata.number_sort_lock);
    }
}
