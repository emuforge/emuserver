//! Root-key authentication and hashed session cookies.

use std::path::Path;

use axum::http::{HeaderMap, header};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

/// Cookie name holding the browser's opaque session token.
pub const SESSION_COOKIE: &str = "ef_session";

/// Returns a lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Generates a random hex token with `num_bytes` of entropy.
pub fn random_hex(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("random generation failed: {e}"))?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

/// Constant-time comparison of two equal- or variable-length byte slices.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    let mut diff = len_diff;
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ba ^ bb);
    }
    diff == 0
}

/// Loads `<data_dir>/root_key` or creates a new cryptographically random one on first boot.
pub fn load_or_create_root_key(data_dir: &Path) -> Result<(String, bool), String> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("create data dir {}: {e}", data_dir.display()))?;
    let path = data_dir.join("root_key");
    if path.exists() {
        let key = std::fs::read_to_string(&path)
            .map_err(|e| format!("read {}: {e}", path.display()))?
            .trim()
            .to_owned();
        if !key.is_empty() {
            return Ok((key, false));
        }
    }
    let key = format!("efr_{}", random_hex(24)?);
    std::fs::write(&path, format!("{key}\n"))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok((key, true))
}

/// Creates a new session row storing only the SHA-256 hash of the returned token.
pub fn create_session(conn: &Connection, now_secs: i64) -> Result<String, String> {
    let token = random_hex(32)?;
    let hash = sha256_hex(token.as_bytes());
    let expires = now_secs + 60 * 60 * 24 * 30;
    conn.execute(
        "INSERT INTO sessions (token_hash, user_name, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![hash, "admin", now_secs, expires],
    )
    .map_err(|e| format!("insert session: {e}"))?;
    Ok(token)
}

/// Deletes a session token hash if present.
pub fn delete_session(conn: &Connection, token: &str) {
    let hash = sha256_hex(token.as_bytes());
    let _ = conn.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash]);
}

/// Checks whether a session token exists and is unexpired.
pub fn valid_session(conn: &Connection, token: &str, now_secs: i64) -> bool {
    let hash = sha256_hex(token.as_bytes());
    conn.query_row(
        "SELECT 1 FROM sessions WHERE token_hash = ?1 AND expires_at > ?2",
        params![hash, now_secs],
        |_| Ok(()),
    )
    .is_ok()
}

/// Extracts the session cookie or bearer token from HTTP request headers.
pub fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ")
    {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some(value) = trimmed.strip_prefix(&format!("{SESSION_COOKIE}="))
                && !value.is_empty()
            {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// Checks if incoming headers carry the root key, an active `efk_` app key, or a valid session.
pub fn is_authorized(conn: &Connection, root_key_hash: &str, headers: &HeaderMap, now_secs: i64) -> bool {
    let Some(token) = extract_token(headers) else {
        return false;
    };
    let hash = sha256_hex(token.as_bytes());
    if constant_time_eq(hash.as_bytes(), root_key_hash.as_bytes()) {
        return true;
    }
    if token.starts_with("efk_") {
        return crate::admin::verify_api_key(conn, &token, now_secs);
    }
    valid_session(conn, &token, now_secs)
}

/// Returns a `Set-Cookie` header value for a session token.
pub fn session_cookie_header(token: &str) -> String {
    format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000")
}

/// Returns a `Set-Cookie` header value clearing the session cookie.
pub fn clear_cookie_header() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}
