//! Server-key authentication, scoped key permissions, and hashed session cookies.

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
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    // Nobody else on the machine reads it, from its first moment.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(&path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, format!("{key}\n").as_bytes()))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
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

/// Authenticated caller identity (server key, cookie session, or scoped `efk_` access key).
#[derive(Clone, Debug)]
pub struct AuthIdentity {
    pub profile_id: String,
    pub profile_name: String,
    pub is_admin: bool,
    pub role: crate::access::Role,
    pub can_issue_keys: bool,
    pub permissions: crate::access::KeyPermissions,
    /// The device key that they came in with, also for a session that one opened.
    pub key_id: Option<String>,
    pub key_name: Option<String>,
    pub session_token: Option<String>,
    /// The profile that signed in. An admin's session may look at another one (`profile_id`), and
    /// goes on being judged by this one.
    pub owner: String,
    pub capabilities: Capabilities,
    /// How they came in: `root`, `key`, `session` (a cookie of the server key or a key), `oidc` (a
    /// cookie of a provider's sign-in) or `proxy` (a reverse proxy's header).
    pub via: &'static str,
    /// Why they may do nothing but wait, where they may not: `held` (an admin has not let the login
    /// in yet), `disabled` (an admin switched it off), `dormant` (a key whose login's sign-in
    /// ended; it wakes when they sign in again), `app_disabled` (web-only key used as bearer), or
    /// `web_disabled` (app-only key used in a browser session).
    pub shut_out: Option<&'static str>,
}

/// Creates a new session row storing only the SHA-256 hash of the returned token.
pub fn create_session(
    conn: &Connection,
    profile_id: &str,
    is_admin: bool,
    key_id: Option<&str>,
    now_secs: i64,
) -> Result<String, String> {
    create_session_via(conn, profile_id, is_admin, key_id, "", now_secs + SESSION_SECONDS, now_secs)
}

/// How long a browser stays signed in with the root key or a key.
pub const SESSION_SECONDS: i64 = 60 * 60 * 24 * 30;

/// Creates a session that ends at `expires`, of a sign-in `via` (`""` for the root key or a key,
/// `oidc` for a provider's).
pub fn create_session_via(
    conn: &Connection,
    profile_id: &str,
    is_admin: bool,
    key_id: Option<&str>,
    via: &str,
    expires: i64,
    now_secs: i64,
) -> Result<String, String> {
    let token = random_hex(32)?;
    let hash = sha256_hex(token.as_bytes());
    conn.execute(
        "INSERT INTO sessions (token_hash, user_name, profile_id, is_admin, created_at, expires_at, key_id, via, owner)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?2)",
        params![hash, profile_id, profile_id, i64::from(is_admin), now_secs, expires, key_id, via],
    )
    .map_err(|e| format!("insert session: {e}"))?;
    Ok(token)
}

/// Ends every browser session that a profile signed in to, as when its login is switched off.
pub fn delete_sessions_of(conn: &Connection, profile_id: &str) {
    let _ = conn.execute("DELETE FROM sessions WHERE owner = ?1", params![profile_id]);
}

/// Shows an admin's browser session another profile. Whose session it is stays.
pub fn switch_session_profile(conn: &Connection, token: &str, profile_id: &str) -> bool {
    let hash = sha256_hex(token.as_bytes());
    conn.execute("UPDATE sessions SET profile_id = ?1 WHERE token_hash = ?2", params![profile_id, hash])
        .map_or(false, |n| n > 0)
}

/// The `kv` key of a fingerprint of the root key that the sessions were opened with.
const ROOT_MARK: &str = "root_key_mark";

/// Clears the sessions that cannot sign in any more: those that ended a week ago, and where the
/// root key is another one than at the last start, those that the old one opened.
pub fn tidy_sessions(conn: &Connection, root_key_hash: &str, now_secs: i64) {
    let _ = conn.execute("DELETE FROM sessions WHERE expires_at < ?1", params![now_secs - 7 * 86_400]);
    let mark = sha256_hex(format!("emuserver-root-mark {root_key_hash}").as_bytes());
    let known: Option<String> =
        conn.query_row("SELECT value FROM kv WHERE key = ?1", params![ROOT_MARK], |r| r.get(0)).ok();
    if known.as_deref() == Some(mark.as_str()) {
        return;
    }
    if known.is_some() {
        let _ = conn.execute("DELETE FROM sessions WHERE key_id IS NULL AND via = ''", []);
    }
    let _ = conn.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![ROOT_MARK, mark],
    );
}

/// Whether a way in that was good when a socket was opened still is: its key is not revoked and has
/// not ended, its browser did not sign out, its login may come in, and where it was an admin's, it
/// still is one. The time that a sign-in lasts is not looked at: it ends the next request, and not
/// a game that is being played.
pub fn still_good(conn: &Connection, who: &AuthIdentity, now_secs: i64) -> bool {
    if let Some(id) = &who.key_id {
        let Some(current) = crate::admin::active_key_permissions(conn, id, now_secs) else {
            return false;
        };
        if (who.via == "key" && !current.allow_app) || (who.via == "session" && !current.allow_web) {
            return false;
        }
        if !current.same_policy(&who.permissions) {
            return false;
        }
    }
    if let Some(token) = &who.session_token {
        let hash = sha256_hex(token.as_bytes());
        let there = conn
            .query_row("SELECT 1 FROM sessions WHERE token_hash = ?1", params![hash], |_| Ok(()))
            .is_ok();
        if !there {
            return false;
        }
    }
    let root = who.via == "root" || (who.via == "session" && who.key_id.is_none());
    if root {
        return true;
    }
    if who.key_id.is_none() {
        let Some(current) = crate::admin::profile_policy(conn, &who.owner) else {
            return false;
        };
        if !current.same_policy(&who.permissions) {
            return false;
        }
    }
    crate::admin::profile_role(conn, &who.owner).is_some()
        && crate::signin::shut_out(conn, &who.owner).is_none()
        && !crate::signin::signed_out(conn, &who.owner)
        && (!who.is_admin || crate::admin::is_admin(conn, &who.owner))
}

/// Deletes a session token hash if present.
pub fn delete_session(conn: &Connection, token: &str) {
    let hash = sha256_hex(token.as_bytes());
    let _ = conn.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash]);
}

struct SessionRow {
    profile_id: String,
    is_admin_col: i64,
    key_id: Option<String>,
    via: String,
    owner: String,
    key_name: Option<String>,
    key_role: Option<String>,
    key_perms: Option<String>,
}

/// Resolves a valid session cookie into its [`AuthIdentity`].
pub fn session_identity(conn: &Connection, token: &str, now_secs: i64) -> Option<AuthIdentity> {
    let hash = sha256_hex(token.as_bytes());
    // A session ends with its profile, and with the key that opened it.
    let row = conn
        .query_row(
            "SELECT s.profile_id, s.is_admin, s.key_id, COALESCE(s.via, ''), s.owner,
                    k.name, k.role, k.permissions
             FROM sessions s JOIN profiles p ON p.id = s.profile_id
             JOIN profiles o ON o.id = s.owner
             LEFT JOIN api_keys k ON k.id = s.key_id
             WHERE s.token_hash = ?1 AND s.expires_at > ?2
               AND (s.key_id IS NULL
                    OR (k.revoked = 0 AND (k.expires_at IS NULL OR k.expires_at > ?2)))",
            params![hash, now_secs],
            |r| {
                Ok(SessionRow {
                    profile_id: r.get(0)?,
                    is_admin_col: r.get(1)?,
                    key_id: r.get(2)?,
                    via: r.get(3)?,
                    owner: r.get(4)?,
                    key_name: r.get(5)?,
                    key_role: r.get(6)?,
                    key_perms: r.get(7)?,
                })
            },
        )
        .ok()?;
    let SessionRow {
        profile_id,
        is_admin_col,
        key_id,
        via,
        owner,
        key_name,
        key_role,
        key_perms,
    } = row;
    let profile_name = crate::admin::profile_name(conn, &profile_id);
    let via = if via == "oidc" { "oidc" } else { "session" };
    // The server key's session is the admin's. One that a key or a provider opened is what the
    // profile that signed in is now, also while it looks at another: a login that is held or
    // switched off waits, whatever its cookie, and a browser that a login's key signed in sleeps
    // with the key.
    let root = key_id.is_none() && via == "session";
    let owner_is_admin = if root { is_admin_col != 0 } else { crate::admin::is_admin(conn, &owner) };
    let passkey_configured = crate::access::passkey_configured(conn);
    let permissions = if root {
        crate::access::KeyPermissions::for_profile(owner_is_admin)
    } else if key_id.is_some() {
        let prof_policy = crate::admin::profile_policy(conn, &owner)?;
        let stored = crate::access::parse_stored_permissions(
            key_role.as_deref().unwrap_or(""),
            key_perms.as_deref().unwrap_or(""),
            owner_is_admin,
            passkey_configured,
        );
        prof_policy.intersect(&stored, passkey_configured)
    } else {
        crate::admin::profile_policy(conn, &owner)?
    };
    let shut_out = if root {
        None
    } else {
        crate::signin::shut_out(conn, &owner)
            .or_else(|| {
                (key_id.is_some() && !crate::signin::keys_awake(conn, &owner, now_secs))
                    .then_some("dormant")
            })
            .or_else(|| (key_id.is_some() && !permissions.allow_web).then_some("web_disabled"))
    };
    let capabilities = permissions.capabilities();
    let role = permissions.role;
    let is_admin =
        shut_out.is_none() && owner_is_admin && (root || role == crate::access::Role::Admin);
    let can_issue_keys = shut_out.is_none()
        && ((key_id.is_none() && is_admin) || permissions.can_issue_keys);
    Some(AuthIdentity {
        profile_id,
        profile_name,
        is_admin,
        role,
        can_issue_keys,
        permissions,
        key_id,
        key_name,
        session_token: Some(token.to_owned()),
        owner,
        capabilities,
        via,
        shut_out,
    })
}

/// What a request has after `Bearer` in `Authorization`, which no page of another site can send.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let text = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (word, token) = text.split_once(' ').unwrap_or((text, ""));
    word.eq_ignore_ascii_case("bearer").then_some(token.trim())
}

/// Extracts the session cookie or bearer token from HTTP request headers.
pub fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(token) = bearer(headers).filter(|token| !token.is_empty()) {
        return Some(token.to_owned());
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
/// `root_sign_in` off refuses the root key, and the browsers that it signed in. A reverse proxy's header is the server's to add
/// ([`crate::proxy_auth`]), where none of these signs the request in.
pub fn auth_identity(
    conn: &Connection,
    root_key_hash: &str,
    root_sign_in: bool,
    headers: &HeaderMap,
    now_secs: i64,
) -> Option<AuthIdentity> {
    let raw_token = extract_token(headers)?;
    let token = raw_token.split('@').next().unwrap_or(&raw_token).trim();
    let hash = sha256_hex(token.as_bytes());
    if constant_time_eq(hash.as_bytes(), root_key_hash.as_bytes()) {
        if !root_sign_in {
            return None;
        }
        let permissions = crate::access::KeyPermissions::full_admin();
        return Some(AuthIdentity {
            profile_id: "admin".into(),
            profile_name: crate::admin::profile_name(conn, "admin"),
            is_admin: true,
            role: permissions.role,
            can_issue_keys: true,
            capabilities: permissions.capabilities(),
            permissions,
            key_id: None,
            key_name: None,
            session_token: None,
            owner: "admin".into(),
            via: "root",
            shut_out: None,
        });
    }
    if token.starts_with("efk_") {
        return crate::admin::verify_api_key(conn, token, now_secs);
    }
    session_identity(conn, token, now_secs)
        .filter(|who| root_sign_in || who.via != "session" || who.key_id.is_some())
}

/// A `Set-Cookie` header value for a session token that the browser keeps `seconds`, only over
/// HTTPS where the browser came over HTTPS.
pub fn session_cookie(token: &str, seconds: i64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{secure}")
}

/// Returns a `Set-Cookie` header value clearing the session cookie.
pub fn clear_cookie_header() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}
