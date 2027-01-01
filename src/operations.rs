
pub const OPERATIONS: &[(&str, &str)] = &[
    ("get", "/api/v1/libraries"),
    ("get", "/api/v1/libraries/{libraryId}"),
    ("patch", "/api/v1/libraries/{libraryId}"),
    ("post", "/api/v1/libraries/{libraryId}/scan"),
    ("get", "/api/v1/series"),
    ("get", "/api/v1/series/{seriesId}"),
    ("get", "/api/v1/series/{seriesId}/books"),
    ("patch", "/api/v1/series/{seriesId}/metadata"),
    ("get", "/api/v1/books"),
    ("get", "/api/v1/books/{bookId}"),
    ("patch", "/api/v1/books/{bookId}/metadata"),
    ("delete", "/api/v1/books/{bookId}/file"),
    ("get", "/api/v1/readlists"),
    ("post", "/api/v1/readlists"),
    ("patch", "/api/v1/readlists/{id}"),
];

pub fn paths() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (_, path) in OPERATIONS {
        if !out.contains(path) {
            out.push(path);
        }
    }
    out
}
