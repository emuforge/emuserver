//! Root-key authentication and hashed session cookies.

use std::path::Path;

use axum::http::{HeaderMap, header};
use rusqlite::{Connection, params};
use serde::Serialize;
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

/// Fine-grained per-profile permissions (extensible groundwork for web-only, app-only,
/// stream-only / no-download, and multiplayer access controls).
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Capabilities {
    pub allow_web: bool,
    pub allow_app: bool,
    pub allow_download: bool,
    pub allow_stream: bool,
    pub allow_multiplayer: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            allow_web: true,
            allow_app: true,
            allow_download: true,
            allow_stream: true,
            allow_multiplayer: true,
        }
    }
}

/// Authenticated caller identity (root key, cookie session, or scoped `efk_` app key).
#[derive(Clone, Debug)]
pub struct AuthIdentity {
    pub profile_id: String,
    pub profile_name: String,
    pub is_admin: bool,
    /// The device key that they came in with, also for a session that one opened.
    pub key_id: Option<String>,
    pub session_token: Option<String>,
    pub capabilities: Capabilities,
}

/// Creates a new session row storing only the SHA-256 hash of the returned token.
pub fn create_session(
    conn: &Connection,
    profile_id: &str,
    is_admin: bool,
    key_id: Option<&str>,
    now_secs: i64,
) -> Result<String, String> {
    let token = random_hex(32)?;
    let hash = sha256_hex(token.as_bytes());
    let expires = now_secs + 60 * 60 * 24 * 30;
    conn.execute(
        "INSERT INTO sessions (token_hash, user_name, profile_id, is_admin, created_at, expires_at, key_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![hash, profile_id, profile_id, i64::from(is_admin), now_secs, expires, key_id],
    )
    .map_err(|e| format!("insert session: {e}"))?;
    Ok(token)
}

/// Updates the active profile bound to a browser session cookie (admin sessions only).
pub fn switch_session_profile(conn: &Connection, token: &str, profile_id: &str) -> bool {
    let hash = sha256_hex(token.as_bytes());
    conn.execute(
        "UPDATE sessions SET profile_id = ?1, user_name = ?1 WHERE token_hash = ?2 AND is_admin = 1",
        params![profile_id, hash],
    )
    .map_or(false, |n| n > 0)
}

/// Deletes a session token hash if present.
pub fn delete_session(conn: &Connection, token: &str) {
    let hash = sha256_hex(token.as_bytes());
    let _ = conn.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash]);
}

/// Resolves a valid session cookie into its [`AuthIdentity`].
pub fn session_identity(conn: &Connection, token: &str, now_secs: i64) -> Option<AuthIdentity> {
    let hash = sha256_hex(token.as_bytes());
    // A session ends with its profile, and with the key that opened it.
    let (profile_id, is_admin, key_id): (String, i64, Option<String>) = conn
        .query_row(
            "SELECT s.profile_id, s.is_admin, s.key_id
             FROM sessions s JOIN profiles p ON p.id = s.profile_id
             LEFT JOIN api_keys k ON k.id = s.key_id
             WHERE s.token_hash = ?1 AND s.expires_at > ?2
               AND (s.key_id IS NULL
                    OR (k.revoked = 0 AND (k.expires_at IS NULL OR k.expires_at > ?2)))",
            params![hash, now_secs],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    let profile_name = crate::admin::profile_name(conn, &profile_id);
    Some(AuthIdentity {
        profile_id,
        profile_name,
        is_admin: is_admin != 0,
        key_id,
        session_token: Some(token.to_owned()),
        capabilities: Capabilities::default(),
    })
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

/// Resolves incoming headers into an [`AuthIdentity`] (root key, `efk_` app key, or session).
pub fn auth_identity(
    conn: &Connection,
    root_key_hash: &str,
    headers: &HeaderMap,
    now_secs: i64,
) -> Option<AuthIdentity> {
    let raw_token = extract_token(headers)?;
    let token = raw_token.split('@').next().unwrap_or(&raw_token).trim();
    let hash = sha256_hex(token.as_bytes());
    if constant_time_eq(hash.as_bytes(), root_key_hash.as_bytes()) {
        return Some(AuthIdentity {
            profile_id: "admin".into(),
            profile_name: crate::admin::profile_name(conn, "admin"),
            is_admin: true,
            key_id: None,
            session_token: None,
            capabilities: Capabilities::default(),
        });
    }
    if token.starts_with("efk_") {
        return crate::admin::verify_api_key(conn, token, now_secs);
    }
    session_identity(conn, token, now_secs)
}

/// Returns a `Set-Cookie` header value for a session token.
pub fn session_cookie_header(token: &str) -> String {
    format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000")
}

/// Returns a `Set-Cookie` header value clearing the session cookie.
pub fn clear_cookie_header() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}
