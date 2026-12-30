//! **What a browser gets**: the page's own files and lists, packed where the client takes that, and
//! sent again only when they changed.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Serialize;

use crate::auth::sha256_hex;

/// What is smaller is not worth packing.
const SMALL: usize = 1024;

/// Whether the client takes what is packed.
pub fn takes_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|all| all.split(',').any(|one| one.trim().starts_with("gzip")))
}

fn pack(bytes: &[u8], level: u32) -> Option<Vec<u8>> {
    let mut packer = GzEncoder::new(Vec::new(), Compression::new(level));
    packer.write_all(bytes).ok()?;
    packer
        .finish()
        .ok()
        .filter(|packed| packed.len() < bytes.len())
}

/// Reads the uncompressed byte count from a gzip trailer (RFC 1952 ISIZE, exact for files < 4 GiB).
fn gzip_isize(packed: &[u8]) -> Option<usize> {
    if packed.len() < 18 || packed[0] != 0x1f || packed[1] != 0x8b {
        return None;
    }
    let tail: [u8; 4] = packed[packed.len() - 4..].try_into().ok()?;
    let n = u32::from_le_bytes(tail);
    (n > 0).then_some(n as usize)
}

/// An answer with everything that says how long it is good for.
pub fn answer(
    body: Vec<u8>,
    packed: bool,
    kind: &'static str,
    etag: &str,
    cache: &'static str,
) -> Response {
    let raw_len = packed.then(|| gzip_isize(&body)).flatten();
    answer_sized(body, packed, raw_len, kind, etag, cache)
}

/// Like [`answer`], also advertising `x-uncompressed-length` when `packed` is true so browser
/// `fetch()` progress bars (which read decompressed chunks) can compute an accurate percentage.
pub fn answer_sized(
    body: Vec<u8>,
    packed: bool,
    uncompressed_len: Option<usize>,
    kind: &'static str,
    etag: &str,
    cache: &'static str,
) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    if packed {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        if let Some(len) = uncompressed_len
            && let Ok(val) = HeaderValue::from_str(&len.to_string())
        {
            headers.insert("x-uncompressed-length", val);
        }
    }
    label(headers, etag, cache);
    crate::with_isolation_headers(resp)
}

/// The client has it already.
pub fn not_modified(etag: &str, cache: &'static str) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    label(resp.headers_mut(), etag, cache);
    crate::with_isolation_headers(resp)
}

fn label(headers: &mut HeaderMap, etag: &str, cache: &'static str) {
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if let Ok(etag) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, etag);
    }
}

/// A list, which the client asks for again and again: it is sent when it is another one.
pub fn json(value: &impl Serialize, headers: &HeaderMap) -> Response {
    let Ok(body) = serde_json::to_vec(value) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let etag = format!("\"{}\"", &sha256_hex(&body)[..16]);
    if crate::if_none_match(headers, &etag) {
        return not_modified(&etag, "private, no-cache");
    }
    let packed = (takes_gzip(headers) && body.len() > SMALL)
        .then(|| pack(&body, 4))
        .flatten();
    let is_packed = packed.is_some();
    answer(
        packed.unwrap_or(body),
        is_packed,
        "application/json",
        &etag,
        "private, no-cache",
    )
}

struct Page {
    modified: SystemTime,
    etag: String,
    body: Vec<u8>,
    packed: Option<Vec<u8>>,
}

/// The page's own files, which are packed once and kept in memory.
#[derive(Default)]
pub struct Pages(Mutex<HashMap<PathBuf, Arc<Page>>>);

impl Pages {
    pub async fn file(&self, path: &Path, kind: &'static str, headers: &HeaderMap) -> Response {
        let Ok(page) = self.page(path, kind).await else {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        };
        if crate::if_none_match(headers, &page.etag) {
            return not_modified(&page.etag, "no-cache");
        }
        match page.packed.as_ref().filter(|_| takes_gzip(headers)) {
            Some(packed) => answer_sized(
                packed.clone(),
                true,
                Some(page.body.len()),
                kind,
                &page.etag,
                "no-cache",
            ),
            None => answer(page.body.clone(), false, kind, &page.etag, "no-cache"),
        }
    }

    async fn page(&self, path: &Path, kind: &str) -> std::io::Result<Arc<Page>> {
        let modified = tokio::fs::metadata(path).await?.modified()?;
        let known = self
            .lock()
            .get(path)
            .filter(|page| page.modified == modified)
            .cloned();
        if let Some(page) = known {
            return Ok(page);
        }
        let body = tokio::fs::read(path).await?;
        let worth = body.len() > SMALL && !kind.starts_with("image/");
        let page = tokio::task::spawn_blocking(move || Page {
            modified,
            etag: format!("\"{}\"", &sha256_hex(&body)[..16]),
            packed: worth.then(|| pack(&body, 6)).flatten(),
            body,
        })
        .await
        .map_err(std::io::Error::other)?;
        let page = Arc::new(page);
        self.lock().insert(path.to_owned(), page.clone());
        Ok(page)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Arc<Page>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzipped_answer_reports_uncompressed_length() {
        let raw = vec![b'A'; 4096];
        let packed = pack(&raw, 6).expect("compressible bytes should gzip");
        assert!(packed.len() < raw.len());

        let resp = answer(packed, true, "application/wasm", "\"abc\"", "no-cache");
        assert_eq!(
            resp.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            resp.headers().get("x-uncompressed-length").unwrap(),
            &raw.len().to_string()
        );
    }

    #[test]
    fn uncompressed_answer_omits_uncompressed_length() {
        let resp = answer(
            vec![1, 2, 3],
            false,
            "application/wasm",
            "\"abc\"",
            "no-cache",
        );
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        assert!(resp.headers().get("x-uncompressed-length").is_none());
    }
}
