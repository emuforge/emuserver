//! Admin endpoints for read-only ROM folders, pairing/application keys (`efk_...`), and
//! real server-side metadata scraping powered by `frontend::meta::Meta`.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::access::{KeyPermissions, Role};
use crate::auth::{random_hex, sha256_hex};

/// One household/player profile (virtual user) stored on `emuserver`.
#[derive(Clone, Debug, Serialize)]
pub struct ProfileInfo {
    pub id: String,
    pub name: String,
    pub is_admin: bool,
    pub role: Role,
    pub can_issue_keys: bool,
    pub permissions: KeyPermissions,
    pub key_count: usize,
    pub created_at: i64,
}

/// One non-secret pairing key summary returned to Settings -> Server.
#[derive(Clone, Debug, Serialize)]
pub struct ApiKeyInfo {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub profile_id: String,
    pub profile: String,
    pub client: String,
    pub role: Role,
    pub can_issue_keys: bool,
    pub is_profile_key: bool,
    pub permissions: KeyPermissions,
    pub created_at: i64,
    pub last_used: Option<i64>,
    pub expires_at: Option<i64>,
    pub state: String,
}

/// Ensures admin tables exist (`rom_folders`, `profiles`, `api_keys`) and runs safe migrations.
pub fn init_tables(conn: &Connection, now_secs: i64) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS rom_folders (
             path TEXT PRIMARY KEY,
             added_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS profiles (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             is_admin INTEGER NOT NULL DEFAULT 0,
             role TEXT NOT NULL DEFAULT '',
             permissions TEXT NOT NULL DEFAULT '',
             can_issue_keys INTEGER NOT NULL DEFAULT 0,
             created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS api_keys (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             prefix TEXT NOT NULL,
             secret_hash TEXT NOT NULL,
             profile_id TEXT NOT NULL DEFAULT 'admin',
             client TEXT NOT NULL DEFAULT '',
             role TEXT NOT NULL DEFAULT '',
             permissions TEXT NOT NULL DEFAULT '',
             is_profile_key INTEGER NOT NULL DEFAULT 0,
             expires_at INTEGER,
             created_at INTEGER NOT NULL,
             last_used INTEGER,
             revoked INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|e| format!("init admin tables: {e}"))?;
    // Safe additive column migrations for existing databases.
    for sql in [
        "ALTER TABLE profiles ADD COLUMN role TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE profiles ADD COLUMN permissions TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE profiles ADD COLUMN can_issue_keys INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE api_keys ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'admin'",
        "ALTER TABLE api_keys ADD COLUMN client TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE api_keys ADD COLUMN role TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE api_keys ADD COLUMN permissions TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE api_keys ADD COLUMN is_profile_key INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE api_keys ADD COLUMN expires_at INTEGER",
        "ALTER TABLE sessions ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'admin'",
        "ALTER TABLE sessions ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 1",
        "ALTER TABLE sessions ADD COLUMN key_id TEXT",
        "ALTER TABLE saves ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'admin'",
        "ALTER TABLE sessions ADD COLUMN via TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE sessions ADD COLUMN owner TEXT NOT NULL DEFAULT ''",
    ] {
        let _ = conn.execute(sql, []);
    }
    let _ = conn.execute("UPDATE profiles SET can_issue_keys = 1 WHERE id = 'admin'", []);
    // The root key's sessions are the admin's, whichever profile they look at.
    let _ = conn.execute(
        "UPDATE sessions SET owner = CASE WHEN key_id IS NULL AND via = '' THEN 'admin' ELSE profile_id END
         WHERE owner = ''",
        [],
    );
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS play_history (
             profile_id TEXT NOT NULL,
             game_id TEXT NOT NULL,
             plays INTEGER NOT NULL DEFAULT 0,
             last_played INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (profile_id, game_id)
         );",
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO profiles (id, name, is_admin, role, permissions, can_issue_keys, created_at)
         VALUES ('admin', 'Admin', 1, 'admin', '', 1, ?1)",
        params![now_secs],
    );
    crate::signin::init(conn)?;
    crate::access::init_tables(conn)?;
    keep_by_game(conn)
        .and_then(|()| crate::saves::init(conn))
        .map_err(|e| format!("the saves of an older version: {e}"))
}

/// Whether a profile is an admin: by its own switch, or because the provider put its login in the
/// admins' group at its last sign-in. A held or switched-off login is no admin.
pub fn is_admin(conn: &Connection, id: &str) -> bool {
    if crate::signin::shut_out(conn, id).is_some() {
        return false;
    }
    profile_role(conn, id).is_some_and(|(_, admin)| admin) || crate::signin::provider_admin(conn, id)
}

/// Makes a profile an admin or not (never the root's, which always is).
pub fn set_admin(conn: &Connection, id: &str, admin: bool) -> Result<(), String> {
    if id == "admin" {
        return Err("the root's profile is always the admin".into());
    }
    let changed = conn
        .execute("UPDATE profiles SET is_admin = ?2 WHERE id = ?1", params![id, i64::from(admin)])
        .map_err(|e| format!("change the profile: {e}"))?;
    if changed == 0 {
        return Err("there is no such profile".into());
    }
    Ok(())
}

/// Returns the baseline access policy for a profile (virtual user).
pub fn profile_policy(conn: &Connection, id: &str) -> Option<KeyPermissions> {
    let (role_col, perms_json, can_issue): (String, String, i64) = conn
        .query_row(
            "SELECT COALESCE(role, ''), COALESCE(permissions, ''), COALESCE(can_issue_keys, 0)
             FROM profiles WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    let prof_is_admin = is_admin(conn, id);
    Some(crate::access::parse_profile_policy(
        id,
        &role_col,
        &perms_json,
        prof_is_admin,
        can_issue != 0,
    ))
}

fn active_key_count(conn: &Connection, profile_id: &str) -> usize {
    conn.query_row(
        "SELECT COUNT(*) FROM api_keys WHERE profile_id = ?1 AND revoked = 0",
        params![profile_id],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0) as usize
}

/// Fetches a single profile summary by ID.
pub fn get_profile(conn: &Connection, id: &str) -> Option<ProfileInfo> {
    let (id, name, is_admin_col, role_col, perms_json, can_issue, created_at): (
        String,
        String,
        i64,
        String,
        String,
        i64,
        i64,
    ) = conn
        .query_row(
            "SELECT id, name, is_admin, COALESCE(role, ''), COALESCE(permissions, ''),
                    COALESCE(can_issue_keys, 0), created_at
             FROM profiles WHERE id = ?1",
            params![id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .ok()?;
    let prof_is_admin = is_admin_col != 0 || crate::signin::provider_admin(conn, &id);
    let permissions = crate::access::parse_profile_policy(
        &id,
        &role_col,
        &perms_json,
        prof_is_admin,
        can_issue != 0,
    );
    let key_count = active_key_count(conn, &id);
    Some(ProfileInfo {
        id,
        name,
        is_admin: prof_is_admin,
        role: permissions.role,
        can_issue_keys: permissions.can_issue_keys,
        permissions,
        key_count,
        created_at,
    })
}

/// Lists all profiles (`admin` first, then by creation time).
pub fn list_profiles(conn: &Connection) -> Vec<ProfileInfo> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id FROM profiles ORDER BY is_admin DESC, created_at ASC, name ASC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    let ids: Vec<String> = rows.flatten().collect();
    ids.into_iter().filter_map(|id| get_profile(conn, &id)).collect()
}

/// Returns the display name for a profile ID.
pub fn profile_name(conn: &Connection, id: &str) -> String {
    conn.query_row("SELECT name FROM profiles WHERE id = ?1", params![id], |r| r.get(0))
        .unwrap_or_else(|_| if id == "admin" { "Admin".into() } else { id.to_owned() })
}

/// Returns whether a profile ID exists and whether it is an admin.
pub fn profile_role(conn: &Connection, id: &str) -> Option<(String, bool)> {
    conn.query_row(
        "SELECT name, is_admin FROM profiles WHERE id = ?1",
        params![id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)),
    )
    .ok()
}

/// Creates a new player profile (virtual user) with default `user` baseline policy.
pub fn create_profile(
    conn: &Connection,
    raw_name: &str,
    now_secs: i64,
) -> Result<ProfileInfo, String> {
    create_profile_with_policy(conn, raw_name, KeyPermissions::default(), now_secs)
}

/// Creates a new player profile (virtual user) with a baseline access policy.
pub fn create_profile_with_policy(
    conn: &Connection,
    raw_name: &str,
    mut policy: KeyPermissions,
    now_secs: i64,
) -> Result<ProfileInfo, String> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err("profile name cannot be empty".into());
    }
    let is_admin_flag = policy.role == Role::Admin;
    policy.normalize(is_admin_flag);
    let perms_json = serde_json::to_string(&policy)
        .map_err(|e| format!("serialize profile permissions: {e}"))?;
    let id = format!("p_{}", random_hex(4)?);
    conn.execute(
        "INSERT INTO profiles (id, name, is_admin, role, permissions, can_issue_keys, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            name,
            i64::from(is_admin_flag),
            policy.role.as_str(),
            perms_json,
            i64::from(policy.can_issue_keys),
            now_secs
        ],
    )
    .map_err(|e| format!("insert profile: {e}"))?;
    get_profile(conn, &id).ok_or_else(|| "insert profile failed".into())
}

/// Updates an existing profile's display name, admin flag, and baseline access policy.
pub fn update_profile_policy(
    conn: &Connection,
    id: &str,
    name: Option<&str>,
    mut policy: KeyPermissions,
) -> Result<ProfileInfo, String> {
    let Some(existing) = get_profile(conn, id) else {
        return Err("there is no such profile".into());
    };
    if id == "admin" {
        if let Some(new_name) = name.map(str::trim).filter(|s| !s.is_empty()) {
            conn.execute("UPDATE profiles SET name = ?2 WHERE id = ?1", params![id, new_name])
                .map_err(|e| format!("rename profile: {e}"))?;
        }
        return get_profile(conn, id).ok_or_else(|| "there is no such profile".into());
    }
    let is_admin_flag = policy.role == Role::Admin;
    policy.normalize(is_admin_flag);
    let perms_json = serde_json::to_string(&policy)
        .map_err(|e| format!("serialize profile permissions: {e}"))?;
    let next_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.name);
    conn.execute(
        "UPDATE profiles
         SET name = ?2, is_admin = ?3, role = ?4, permissions = ?5, can_issue_keys = ?6
         WHERE id = ?1",
        params![
            id,
            next_name,
            i64::from(is_admin_flag),
            policy.role.as_str(),
            perms_json,
            i64::from(policy.can_issue_keys),
        ],
    )
    .map_err(|e| format!("update profile policy: {e}"))?;
    get_profile(conn, id).ok_or_else(|| "there is no such profile".into())
}

/// Revokes all active access keys (both primary Profile Key and child App Keys) under `profile_id`.
pub fn revoke_profile_keys(conn: &Connection, profile_id: &str) -> usize {
    conn.execute(
        "UPDATE api_keys SET revoked = 1 WHERE profile_id = ?1 AND revoked = 0",
        params![profile_id],
    )
    .unwrap_or(0)
}

/// Revokes all active Level-2 child App Keys (`is_profile_key = 0`) under `profile_id`, leaving
/// the profile's primary Profile Key intact.
pub fn revoke_profile_app_keys(conn: &Connection, profile_id: &str) -> usize {
    conn.execute(
        "UPDATE api_keys SET revoked = 1 WHERE profile_id = ?1 AND COALESCE(is_profile_key, 0) = 0 AND revoked = 0",
        params![profile_id],
    )
    .unwrap_or(0)
}

/// Revokes any existing primary Profile Key for `profile_id` and mints a fresh Level-1 primary
/// Profile Key (`is_profile_key = 1`) that dynamically inherits the profile's policy.
pub fn mint_profile_key(
    conn: &Connection,
    profile_id: &str,
    now_secs: i64,
) -> Result<(ProfileInfo, ApiKeyInfo, String), String> {
    if profile_id == "admin" {
        return Err("the root admin profile uses the server key".into());
    }
    let Some(prof) = get_profile(conn, profile_id) else {
        return Err("profile not found".into());
    };
    let _ = conn.execute(
        "UPDATE api_keys SET revoked = 1 WHERE profile_id = ?1 AND COALESCE(is_profile_key, 0) = 1 AND revoked = 0",
        params![profile_id],
    );
    let label = format!("{} Profile Key", prof.name);
    let mut mask = KeyPermissions::full_admin();
    mask.can_issue_keys = true;
    let (key_info, secret) = create_key_with_permissions(
        conn,
        NewKey {
            name: &label,
            profile_id,
            client: "",
            expires_days: None,
            permissions: mask,
            explicit_role: false,
            is_profile_key: true,
        },
        now_secs,
    )?;
    let updated_profile =
        get_profile(conn, profile_id).ok_or_else(|| "profile not found".to_owned())?;
    Ok((updated_profile, key_info, secret))
}

/// Deletes a profile (never `admin`), with its ways in and what it kept here. Its saves stay in the
/// data folder, where nobody reaches them any more but whoever runs the server.
pub fn delete_profile(conn: &Connection, id: &str) -> bool {
    if id == "admin" {
        return false;
    }
    let _ = conn.execute("UPDATE api_keys SET revoked = 1 WHERE profile_id = ?1", params![id]);
    crate::auth::delete_sessions_of(conn, id);
    let _ = conn.execute("DELETE FROM files WHERE profile = ?1", params![id]);
    let _ = conn.execute("DELETE FROM play_history WHERE profile_id = ?1", params![id]);
    let _ = conn.execute(
        "DELETE FROM kv WHERE key IN ('settings:' || ?1, 'hotkeys:' || ?1)",
        params![id],
    );
    crate::signin::forget(conn, id);
    crate::access::delete_profile_kids_games(conn, id);
    conn.execute("DELETE FROM profiles WHERE id = ?1", params![id])
        .map_or(false, |n| n > 0)
}

/// Seeds `rom_folders` from env defaults on first boot (never overwrites user-edited list).
pub fn seed_folders_if_empty(conn: &Connection, defaults: &[PathBuf], now_secs: i64) {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM rom_folders", [], |r| r.get(0))
        .unwrap_or(0);
    if count > 0 {
        return;
    }
    for dir in defaults {
        let s = dir.to_string_lossy();
        let _ = conn.execute(
            "INSERT OR IGNORE INTO rom_folders (path, added_at) VALUES (?1, ?2)",
            params![s, now_secs],
        );
    }
}

/// Lists configured read-only ROM folders.
pub fn list_folders(conn: &Connection) -> Vec<PathBuf> {
    let Ok(mut stmt) = conn.prepare("SELECT path FROM rom_folders ORDER BY added_at ASC, path ASC")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten().map(PathBuf::from).collect()
}

/// Adds a read-only ROM folder path.
pub fn add_folder(conn: &Connection, raw: &str, now_secs: i64) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("folder path cannot be empty".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return Err(format!("folder does not exist or is not readable: {trimmed}"));
    }
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    conn.execute(
        "INSERT OR IGNORE INTO rom_folders (path, added_at) VALUES (?1, ?2)",
        params![canonical.to_string_lossy(), now_secs],
    )
    .map_err(|e| format!("insert folder: {e}"))?;
    Ok(canonical)
}

/// Removes a configured ROM folder path (never touches any files on disk!).
pub fn remove_folder(conn: &Connection, raw: &str) -> bool {
    conn.execute("DELETE FROM rom_folders WHERE path = ?1", params![raw.trim()])
        .map_or(false, |n| n > 0)
}

/// Parameters for creating a new access key via [`create_key_with_permissions`].
pub struct NewKey<'a> {
    pub name: &'a str,
    pub profile_id: &'a str,
    pub client: &'a str,
    pub expires_days: Option<i64>,
    pub permissions: KeyPermissions,
    pub explicit_role: bool,
    pub is_profile_key: bool,
}

/// Parameters for updating an existing access key via [`update_key`].
pub struct KeyUpdate<'a> {
    pub name: Option<&'a str>,
    pub client: Option<&'a str>,
    pub expires_at: Option<Option<i64>>,
    pub permissions: KeyPermissions,
    pub pin_role: bool,
}

/// Mints a new pairing/application key (`efk_<id>_<secret>`) with explicit fine-grained
/// permissions, returning `(info, full_secret_once)`.
/// When `explicit_role` is `false`, the key inherits its profile's `admin`/`user` role dynamically.
pub fn create_key_with_permissions(
    conn: &Connection,
    spec: NewKey<'_>,
    now_secs: i64,
) -> Result<(ApiKeyInfo, String), String> {
    let NewKey {
        name,
        profile_id,
        client,
        expires_days,
        mut permissions,
        explicit_role,
        is_profile_key,
    } = spec;
    let clean_name = name.trim();
    let label = if clean_name.is_empty() { "Client Key" } else { clean_name };
    let Some((prof_name, _)) = profile_role(conn, profile_id) else {
        return Err("there is no such profile".into());
    };
    let prof_policy = profile_policy(conn, profile_id)
        .ok_or_else(|| "there is no such profile".to_owned())?;
    let prof_is_admin = is_admin(conn, profile_id);
    permissions.normalize(prof_is_admin);
    let effective = prof_policy.intersect(&permissions);
    let perms_json = serde_json::to_string(&permissions)
        .map_err(|e| format!("serialize key permissions: {e}"))?;
    let stored_role = if explicit_role { permissions.role.as_str() } else { "" };
    let prof_id = profile_id;
    let expires_at = expires_days.filter(|&d| d > 0).map(|d| now_secs + d * 86_400);
    let id = random_hex(6)?;
    let secret = random_hex(24)?;
    let hash = sha256_hex(format!("emuserver-key {secret}").as_bytes());
    let prefix = format!("efk_{id}_...");
    conn.execute(
        "INSERT INTO api_keys (id, name, prefix, secret_hash, profile_id, client, role, permissions, is_profile_key, expires_at, created_at, revoked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)",
        params![
            id,
            label,
            prefix,
            hash,
            prof_id,
            client.trim(),
            stored_role,
            perms_json,
            i64::from(is_profile_key),
            expires_at,
            now_secs
        ],
    )
    .map_err(|e| format!("insert api key: {e}"))?;
    let info = ApiKeyInfo {
        id: id.clone(),
        name: label.to_owned(),
        prefix,
        profile_id: prof_id.to_owned(),
        profile: prof_name,
        client: client.trim().to_owned(),
        role: effective.role,
        can_issue_keys: effective.can_issue_keys,
        is_profile_key,
        permissions: effective,
        created_at: now_secs,
        last_used: None,
        expires_at,
        state: "active".into(),
    };
    Ok((info, format!("efk_{id}_{secret}")))
}

fn effective_key_permissions(
    conn: &Connection,
    profile_id: &str,
    role_col: &str,
    perms_json: &str,
) -> Option<KeyPermissions> {
    let prof_policy = profile_policy(conn, profile_id)?;
    let prof_is_admin = prof_policy.role == Role::Admin;
    let stored = crate::access::parse_stored_permissions(role_col, perms_json, prof_is_admin);
    Some(prof_policy.intersect(&stored))
}

/// Fetches one unrevoked key summary by ID.
pub fn get_key(conn: &Connection, id: &str, now_secs: i64) -> Option<ApiKeyInfo> {
    let row = conn
        .query_row(
            "SELECT id, name, prefix, COALESCE(profile_id, 'admin'), COALESCE(client, ''),
                    COALESCE(role, ''), COALESCE(permissions, ''),
                    COALESCE(is_profile_key, 0),
                    created_at, last_used, expires_at
             FROM api_keys WHERE id = ?1 AND revoked = 0",
            params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, i64>(7)? != 0,
                    row.get::<_, i64>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, Option<i64>>(10)?,
                ))
            },
        )
        .ok()?;
    let (
        id,
        name,
        prefix,
        profile_id,
        client,
        role_col,
        perms_json,
        is_profile_key,
        created_at,
        last_used,
        expires_at,
    ) = row;
    let permissions = effective_key_permissions(conn, &profile_id, &role_col, &perms_json)?;
    let state = if expires_at.is_some_and(|e| e <= now_secs) {
        "expired".to_owned()
    } else {
        "active".to_owned()
    };
    Some(ApiKeyInfo {
        id,
        name,
        prefix,
        profile: profile_name(conn, &profile_id),
        profile_id,
        client,
        role: permissions.role,
        can_issue_keys: permissions.can_issue_keys,
        is_profile_key,
        permissions,
        created_at,
        last_used,
        expires_at,
        state,
    })
}

/// Updates an existing unrevoked key's label, client scope, permissions, or expiry in place.
pub fn update_key(
    conn: &Connection,
    id: &str,
    patch: KeyUpdate<'_>,
    now_secs: i64,
) -> Result<ApiKeyInfo, String> {
    let KeyUpdate { name, client, expires_at, mut permissions, pin_role } = patch;
    let Some(existing) = get_key(conn, id, now_secs) else {
        return Err("key not found".into());
    };
    let existing_role_col: String = conn
        .query_row("SELECT COALESCE(role, '') FROM api_keys WHERE id = ?1", params![id], |r| r.get(0))
        .unwrap_or_default();
    let prof_policy = profile_policy(conn, &existing.profile_id)
        .ok_or_else(|| "profile not found".to_owned())?;
    let prof_is_admin = is_admin(conn, &existing.profile_id);
    permissions.normalize(prof_is_admin);
    let effective = prof_policy.intersect(&permissions);
    let perms_json = serde_json::to_string(&effective)
        .map_err(|e| format!("serialize key permissions: {e}"))?;
    let stored_role = if pin_role || !existing_role_col.trim().is_empty() {
        effective.role.as_str()
    } else {
        ""
    };
    let next_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.name);
    let next_client = client.map(str::trim).unwrap_or(&existing.client);
    let next_expires = match expires_at {
        Some(v) => v,
        None => existing.expires_at,
    };
    conn.execute(
        "UPDATE api_keys
         SET name = ?2, client = ?3, role = ?4, permissions = ?5, expires_at = ?6
         WHERE id = ?1 AND revoked = 0",
        params![
            id,
            next_name,
            next_client,
            stored_role,
            perms_json,
            next_expires
        ],
    )
    .map_err(|e| format!("update api key: {e}"))?;
    get_key(conn, id, now_secs).ok_or_else(|| "key not found".into())
}

/// Lists all active (unrevoked) pairing/application keys with profile, role, permissions & expiry state.
pub fn list_keys(conn: &Connection, now_secs: i64) -> Vec<ApiKeyInfo> {
    list_keys_filtered(conn, None, true, now_secs)
}

/// Lists active (unrevoked) Level-2 child App Keys (`is_profile_key = 0`) belonging to `profile_id`.
pub fn list_app_keys_for_profile(
    conn: &Connection,
    profile_id: &str,
    now_secs: i64,
) -> Vec<ApiKeyInfo> {
    list_keys_filtered(conn, Some(profile_id), false, now_secs)
}

fn list_keys_filtered(
    conn: &Connection,
    only_profile: Option<&str>,
    include_profile_keys: bool,
    now_secs: i64,
) -> Vec<ApiKeyInfo> {
    let raw_rows: Vec<_> = if let Some(pid) = only_profile {
        let sql = if include_profile_keys {
            "SELECT id, name, prefix, COALESCE(profile_id, 'admin'), COALESCE(client, ''),
                    COALESCE(role, ''), COALESCE(permissions, ''), COALESCE(is_profile_key, 0),
                    created_at, last_used, expires_at
             FROM api_keys WHERE revoked = 0 AND profile_id = ?1 ORDER BY created_at DESC"
        } else {
            "SELECT id, name, prefix, COALESCE(profile_id, 'admin'), COALESCE(client, ''),
                    COALESCE(role, ''), COALESCE(permissions, ''), COALESCE(is_profile_key, 0),
                    created_at, last_used, expires_at
             FROM api_keys WHERE revoked = 0 AND profile_id = ?1 AND COALESCE(is_profile_key, 0) = 0
             ORDER BY created_at DESC"
        };
        let Ok(mut stmt) = conn.prepare(sql) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![pid], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)? != 0,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Option<i64>>(10)?,
            ))
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    } else {
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, name, prefix, COALESCE(profile_id, 'admin'), COALESCE(client, ''),
                    COALESCE(role, ''), COALESCE(permissions, ''), COALESCE(is_profile_key, 0),
                    created_at, last_used, expires_at
             FROM api_keys WHERE revoked = 0 ORDER BY created_at DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)? != 0,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Option<i64>>(10)?,
            ))
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    };
    let mut out = Vec::with_capacity(raw_rows.len());
    for (
        id,
        name,
        prefix,
        profile_id,
        client,
        role_col,
        perms_json,
        is_profile_key,
        created_at,
        last_used,
        expires_at,
    ) in raw_rows
    {
        let Some(permissions) =
            effective_key_permissions(conn, &profile_id, &role_col, &perms_json)
        else {
            continue;
        };
        let state = if expires_at.is_some_and(|e| e <= now_secs) {
            "expired".to_owned()
        } else {
            "active".to_owned()
        };
        out.push(ApiKeyInfo {
            id,
            name,
            prefix,
            profile: profile_name(conn, &profile_id),
            profile_id,
            client,
            role: permissions.role,
            can_issue_keys: permissions.can_issue_keys,
            is_profile_key,
            permissions,
            created_at,
            last_used,
            expires_at,
            state,
        });
    }
    out
}

/// Revokes a pairing/application key by ID.
pub fn revoke_key(conn: &Connection, id: &str) -> bool {
    conn.execute("UPDATE api_keys SET revoked = 1 WHERE id = ?1", params![id])
        .map_or(false, |n| n > 0)
}

/// Returns effective permissions (intersected with its owning profile policy) for an unrevoked,
/// non-expired key.
pub fn active_key_permissions(
    conn: &Connection,
    id: &str,
    now_secs: i64,
) -> Option<KeyPermissions> {
    let (profile_id, role_col, perms_json): (String, String, String) = conn
        .query_row(
            "SELECT COALESCE(profile_id, 'admin'), COALESCE(role, ''), COALESCE(permissions, '')
             FROM api_keys
             WHERE id = ?1 AND revoked = 0 AND (expires_at IS NULL OR expires_at > ?2)",
            params![id, now_secs],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    effective_key_permissions(conn, &profile_id, &role_col, &perms_json)
}

/// The name that a key was given, such as of the device that has it.
pub fn key_name(conn: &Connection, id: &str) -> Option<String> {
    conn.query_row("SELECT name FROM api_keys WHERE id = ?1", params![id], |r| r.get(0)).ok()
}

/// Whether a device key was never one of this server's: its id is nobody's, or its secret is wrong.
/// One that was revoked or ended is known.
pub fn made_up(conn: &Connection, raw_token: &str) -> bool {
    let token = raw_token.split('@').next().unwrap_or(raw_token);
    let Some((id, secret)) = token.strip_prefix("efk_").and_then(|rest| rest.split_once('_')) else { return true };
    let known: Option<String> =
        conn.query_row("SELECT secret_hash FROM api_keys WHERE id = ?1", params![id], |r| r.get(0)).ok();
    let actual = sha256_hex(format!("emuserver-key {secret}").as_bytes());
    known.is_none_or(|known| !crate::auth::constant_time_eq(actual.as_bytes(), known.as_bytes()))
}

/// Verifies an `efk_<id>_<secret>` bearer token, enforcing revocation & expiry, and updates `last_used`.
pub fn verify_api_key(
    conn: &Connection,
    raw_token: &str,
    now_secs: i64,
) -> Option<crate::auth::AuthIdentity> {
    verify_api_key_for_channel(conn, raw_token, now_secs, false)
}

/// Verifies an `efk_<id>_<secret>` token. When `for_web_login` is `true`, `allow_web` is checked
/// instead of `allow_app` (used by `POST /api/auth/login`).
pub fn verify_api_key_for_channel(
    conn: &Connection,
    raw_token: &str,
    now_secs: i64,
    for_web_login: bool,
) -> Option<crate::auth::AuthIdentity> {
    let token = raw_token.split('@').next().unwrap_or(raw_token);
    let rest = token.strip_prefix("efk_")?;
    let (id, secret) = rest.split_once('_')?;
    let (expected, key_name, profile_id, role_col, perms_json, expires_at): (
        String,
        String,
        String,
        String,
        String,
        Option<i64>,
    ) = conn
        .query_row(
            "SELECT secret_hash, name, COALESCE(profile_id, 'admin'),
                    COALESCE(role, ''), COALESCE(permissions, ''), expires_at
             FROM api_keys WHERE id = ?1 AND revoked = 0",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .ok()?;
    if expires_at.is_some_and(|e| e <= now_secs) {
        return None;
    }
    let actual = sha256_hex(format!("emuserver-key {secret}").as_bytes());
    if !crate::auth::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        return None;
    }
    let _ = conn.execute(
        "UPDATE api_keys SET last_used = ?1 WHERE id = ?2",
        params![now_secs, id],
    );
    let (prof_name, _) = profile_role(conn, &profile_id)?;
    let prof_is_admin = is_admin(conn, &profile_id);
    let permissions = effective_key_permissions(conn, &profile_id, &role_col, &perms_json)?;
    // A login's keys sleep while it has no sign-in, and wake at its next one.
    let shut_out = crate::signin::shut_out(conn, &profile_id)
        .or_else(|| (!crate::signin::keys_awake(conn, &profile_id, now_secs)).then_some("dormant"))
        .or_else(|| {
            if for_web_login {
                (!permissions.allow_web).then_some("web_disabled")
            } else {
                (!permissions.allow_app).then_some("app_disabled")
            }
        });
    let capabilities = permissions.capabilities();
    let role = permissions.role;
    let can_issue_keys = shut_out.is_none() && permissions.can_issue_keys;
    Some(crate::auth::AuthIdentity {
        is_admin: shut_out.is_none() && prof_is_admin && role == Role::Admin,
        role,
        can_issue_keys,
        permissions,
        owner: profile_id.clone(),
        profile_id,
        profile_name: prof_name,
        key_id: Some(id.to_owned()),
        key_name: Some(key_name),
        session_token: None,
        capabilities,
        via: "key",
        shut_out,
    })
}

/// Increments per-profile play count and records `last_played`.
pub fn record_play(conn: &Connection, profile_id: &str, game_id: &str, now_secs: i64) -> (u32, i64) {
    let _ = conn.execute(
        "INSERT INTO play_history (profile_id, game_id, plays, last_played) VALUES (?1, ?2, 1, ?3)
         ON CONFLICT(profile_id, game_id) DO UPDATE SET plays = plays + 1, last_played = ?3",
        params![profile_id, game_id, now_secs],
    );
    conn.query_row(
        "SELECT plays, last_played FROM play_history WHERE profile_id = ?1 AND game_id = ?2",
        params![profile_id, game_id],
        |r| Ok((r.get::<_, i64>(0)? as u32, r.get::<_, i64>(1)?)),
    )
    .unwrap_or((1, now_secs))
}

/// How often a person played each game, and when they last did, by the games' save keys.
pub fn play_history(conn: &Connection, profile_id: &str) -> HashMap<String, (u32, i64)> {
    let mut all = HashMap::new();
    let Ok(mut stmt) = conn
        .prepare("SELECT game_id, plays, last_played FROM play_history WHERE profile_id = ?1")
    else {
        return all;
    };
    if let Ok(rows) = stmt.query_map(params![profile_id], |r| {
        Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)? as u32, r.get::<_, i64>(2)?)))
    }) {
        all.extend(rows.flatten());
    }
    all
}

/// Saves and plays were kept by the place of a game's file. They go on by what the game is, which
/// the table of games of that time still knows.
fn keep_by_game(conn: &Connection) -> rusqlite::Result<()> {
    let old = conn.prepare("SELECT id, system, meta_id FROM games");
    let Ok(mut old) = old else { return Ok(()) };
    let games: Vec<(String, String)> = old
        .query_map([], |r| {
            let (id, system, game): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            Ok((id, format!("{system}-{game}")))
        })?
        .flatten()
        .collect();
    drop(old);
    let change = conn.unchecked_transaction()?;
    for (id, key) in games {
        change.execute("UPDATE saves SET game_id = ?2 WHERE game_id = ?1", params![id, key])?;
        change.execute(
            "INSERT INTO play_history (profile_id, game_id, plays, last_played)
             SELECT profile_id, ?2, plays, last_played FROM play_history WHERE game_id = ?1
             ON CONFLICT(profile_id, game_id) DO UPDATE
                 SET plays = plays + excluded.plays,
                     last_played = MAX(last_played, excluded.last_played)",
            params![id, key],
        )?;
        change.execute("DELETE FROM play_history WHERE game_id = ?1", params![id])?;
    }
    change.execute("DROP TABLE games", [])?;
    change.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_that_were_kept_by_place_go_on_by_game() {
        let conn = Connection::open_in_memory().expect("a database");
        conn.execute_batch(
            "CREATE TABLE sessions (token_hash TEXT PRIMARY KEY, user_name TEXT NOT NULL,
                 created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL);
             CREATE TABLE games (id TEXT PRIMARY KEY, system TEXT, meta_id TEXT);
             CREATE TABLE saves (id INTEGER PRIMARY KEY, game_id TEXT NOT NULL,
                 kind TEXT NOT NULL DEFAULT 'battery');
             INSERT INTO games VALUES ('one', 'nes', 'abc'), ('two', 'nes', 'abc');
             INSERT INTO saves (game_id) VALUES ('one'), ('two'), ('other');
             CREATE TABLE play_history (profile_id TEXT NOT NULL, game_id TEXT NOT NULL,
                 plays INTEGER NOT NULL DEFAULT 0, last_played INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (profile_id, game_id));
             INSERT INTO play_history VALUES ('admin', 'one', 2, 10), ('admin', 'two', 3, 7);",
        )
        .expect("the old tables");
        init_tables(&conn, 1).expect("the new ones");
        init_tables(&conn, 2).expect("a second start");
        let mut kept = conn.prepare("SELECT game_id FROM saves ORDER BY id").expect("saves");
        let kept: Vec<String> =
            kept.query_map([], |r| r.get(0)).expect("saves").flatten().collect();
        assert_eq!(kept, ["nes-abc", "nes-abc", "other"]);
        let played = play_history(&conn, "admin");
        assert_eq!(played.len(), 1);
        assert_eq!(played["nes-abc"], (5, 10));
    }
}
