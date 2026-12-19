//! Admin endpoints for read-only ROM folders, pairing/application keys (`efk_...`), and
//! real server-side metadata scraping powered by `frontend::meta::Meta`.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::auth::{random_hex, sha256_hex};

/// One household/player profile stored on `emuserver`.
#[derive(Clone, Debug, Serialize)]
pub struct ProfileInfo {
    pub id: String,
    pub name: String,
    pub is_admin: bool,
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
             created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS api_keys (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             prefix TEXT NOT NULL,
             secret_hash TEXT NOT NULL,
             profile_id TEXT NOT NULL DEFAULT 'admin',
             client TEXT NOT NULL DEFAULT '',
             expires_at INTEGER,
             created_at INTEGER NOT NULL,
             last_used INTEGER,
             revoked INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|e| format!("init admin tables: {e}"))?;
    // Safe additive column migrations for existing databases.
    for sql in [
        "ALTER TABLE api_keys ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'admin'",
        "ALTER TABLE api_keys ADD COLUMN client TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE api_keys ADD COLUMN expires_at INTEGER",
        "ALTER TABLE sessions ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'admin'",
        "ALTER TABLE sessions ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 1",
        "ALTER TABLE saves ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'admin'",
    ] {
        let _ = conn.execute(sql, []);
    }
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
        "INSERT OR IGNORE INTO profiles (id, name, is_admin, created_at) VALUES ('admin', 'Admin', 1, ?1)",
        params![now_secs],
    );
    Ok(())
}

/// Lists all profiles (`admin` first, then by creation time).
pub fn list_profiles(conn: &Connection) -> Vec<ProfileInfo> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, name, is_admin, created_at FROM profiles ORDER BY is_admin DESC, created_at ASC, name ASC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok(ProfileInfo {
            id: r.get(0)?,
            name: r.get(1)?,
            is_admin: r.get::<_, i64>(2)? != 0,
            created_at: r.get(3)?,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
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

/// Creates a new player profile (non-admin by default).
pub fn create_profile(conn: &Connection, raw_name: &str, now_secs: i64) -> Result<ProfileInfo, String> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err("profile name cannot be empty".into());
    }
    let id = format!("p_{}", random_hex(4)?);
    conn.execute(
        "INSERT INTO profiles (id, name, is_admin, created_at) VALUES (?1, ?2, 0, ?3)",
        params![id, name, now_secs],
    )
    .map_err(|e| format!("insert profile: {e}"))?;
    Ok(ProfileInfo { id, name: name.to_owned(), is_admin: false, created_at: now_secs })
}

/// Deletes a non-admin profile (never deletes `admin`).
pub fn delete_profile(conn: &Connection, id: &str) -> bool {
    if id == "admin" {
        return false;
    }
    let _ = conn.execute("UPDATE api_keys SET revoked = 1 WHERE profile_id = ?1", params![id]);
    conn.execute("DELETE FROM profiles WHERE id = ?1 AND is_admin = 0", params![id])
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

/// Mints a new pairing/application key (`efk_<id>_<secret>`), returning `(info, full_secret_once)`.
pub fn create_key(
    conn: &Connection,
    name: &str,
    profile_id: &str,
    client: &str,
    expires_days: Option<i64>,
    now_secs: i64,
) -> Result<(ApiKeyInfo, String), String> {
    let clean_name = name.trim();
    let label = if clean_name.is_empty() { "Client Key" } else { clean_name };
    let prof_id = if profile_role(conn, profile_id).is_some() { profile_id } else { "admin" };
    let prof_name = profile_name(conn, prof_id);
    let expires_at = expires_days.filter(|&d| d > 0).map(|d| now_secs + d * 86_400);
    let id = random_hex(6)?;
    let secret = random_hex(24)?;
    let hash = sha256_hex(format!("emuserver-key {secret}").as_bytes());
    let prefix = format!("efk_{id}_...");
    conn.execute(
        "INSERT INTO api_keys (id, name, prefix, secret_hash, profile_id, client, expires_at, created_at, revoked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
        params![id, label, prefix, hash, prof_id, client.trim(), expires_at, now_secs],
    )
    .map_err(|e| format!("insert api key: {e}"))?;
    let info = ApiKeyInfo {
        id: id.clone(),
        name: label.to_owned(),
        prefix,
        profile_id: prof_id.to_owned(),
        profile: prof_name,
        client: client.trim().to_owned(),
        created_at: now_secs,
        last_used: None,
        expires_at,
        state: "active".into(),
    };
    Ok((info, format!("efk_{id}_{secret}")))
}

/// Lists all active (unrevoked) pairing/application keys with profile & expiry state.
pub fn list_keys(conn: &Connection, now_secs: i64) -> Vec<ApiKeyInfo> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, name, prefix, COALESCE(profile_id, 'admin'), COALESCE(client, ''),
                created_at, last_used, expires_at
         FROM api_keys WHERE revoked = 0 ORDER BY created_at DESC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let profile_id: String = row.get(3)?;
        let expires_at: Option<i64> = row.get(7)?;
        let state = if expires_at.is_some_and(|e| e <= now_secs) {
            "expired".to_owned()
        } else {
            "active".to_owned()
        };
        Ok(ApiKeyInfo {
            id: row.get(0)?,
            name: row.get(1)?,
            prefix: row.get(2)?,
            profile: String::new(),
            profile_id,
            client: row.get(4)?,
            created_at: row.get(5)?,
            last_used: row.get(6)?,
            expires_at,
            state,
        })
    }) else {
        return Vec::new();
    };
    let mut out: Vec<ApiKeyInfo> = rows.flatten().collect();
    for k in &mut out {
        k.profile = profile_name(conn, &k.profile_id);
    }
    out
}

/// Revokes a pairing/application key by ID.
pub fn revoke_key(conn: &Connection, id: &str) -> bool {
    conn.execute("UPDATE api_keys SET revoked = 1 WHERE id = ?1", params![id])
        .map_or(false, |n| n > 0)
}

/// Verifies an `efk_<id>_<secret>` bearer token, enforcing revocation & expiry, and updates `last_used`.
pub fn verify_api_key(
    conn: &Connection,
    raw_token: &str,
    now_secs: i64,
) -> Option<crate::auth::AuthIdentity> {
    let token = raw_token.split('@').next().unwrap_or(raw_token);
    let rest = token.strip_prefix("efk_")?;
    let (id, secret) = rest.split_once('_')?;
    let (expected, profile_id, expires_at): (String, String, Option<i64>) = conn
        .query_row(
            "SELECT secret_hash, COALESCE(profile_id, 'admin'), expires_at
             FROM api_keys WHERE id = ?1 AND revoked = 0",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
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
    let (prof_name, is_admin) = profile_role(conn, &profile_id).unwrap_or_else(|| ("Admin".into(), profile_id == "admin"));
    Some(crate::auth::AuthIdentity {
        profile_id,
        profile_name: prof_name,
        is_admin,
        key_id: Some(id.to_owned()),
        session_token: None,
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

/// Applies per-profile `plays` and `last_played` values onto a list of games.
pub fn enrich_play_history(conn: &Connection, profile_id: &str, games: &mut [crate::scan::GameRecord]) {
    let Ok(mut stmt) = conn.prepare(
        "SELECT game_id, plays, last_played FROM play_history WHERE profile_id = ?1",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map(params![profile_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u32, r.get::<_, i64>(2)?))
    }) else {
        return;
    };
    let mut by_id = std::collections::HashMap::new();
    for (gid, plays, last) in rows.flatten() {
        by_id.insert(gid, (plays, last));
    }
    for g in games.iter_mut() {
        if let Some(&(plays, last)) = by_id.get(&g.id) {
            g.plays = plays;
            g.played = Some(last);
        }
    }
}

/// Returns all full `meta_records` JSON rows matching `(system, meta_id)` for `/api/games/{id}/meta`.
pub fn load_game_meta_records(data_dir: &Path, system: &str, meta_id: &str) -> Vec<frontend::meta::Record> {
    let db_path = data_dir.join("library.sqlite");
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open(&db_path) else { return Vec::new() };
    let Ok(mut stmt) = conn.prepare(
        "SELECT r.record
         FROM meta_matches m
         JOIN meta_records r ON r.provider = m.provider AND r.key = m.key
         WHERE LOWER(m.system) = LOWER(?1) AND LOWER(m.game) = LOWER(?2) AND m.key IS NOT NULL",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![system, meta_id], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten()
        .filter_map(|raw| serde_json::from_str::<frontend::meta::Record>(&raw).ok())
        .collect()
}

/// Loads cached metadata & artwork from `frontend`'s real `library.sqlite` cache if present.
pub fn enrich_from_meta_db(data_dir: &Path, games: &mut [crate::scan::GameRecord]) {
    let db_path = data_dir.join("library.sqlite");
    if !db_path.is_file() {
        return;
    }
    let Ok(conn) = Connection::open(&db_path) else { return };
    // Map downloaded image URLs -> cached filenames inside <data_dir>/pictures/.
    let mut pic_files: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT url, file FROM meta_pictures WHERE file IS NOT NULL")
        && let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (url, file) in rows.flatten() {
            pic_files.insert(url, file);
        }
    }
    // Load matched records keyed by (system, game).
    let Ok(mut stmt) = conn.prepare(
        "SELECT m.system, m.game, r.record
         FROM meta_matches m
         JOIN meta_records r ON r.provider = m.provider AND r.key = m.key
         WHERE m.key IS NOT NULL",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) else {
        return;
    };
    let mut by_key: std::collections::HashMap<(String, String), Vec<frontend::meta::Record>> =
        std::collections::HashMap::new();
    for (sys, game_id, raw) in rows.flatten() {
        if let Ok(rec) = serde_json::from_str::<frontend::meta::Record>(&raw) {
            by_key.entry((sys.to_ascii_lowercase(), game_id.to_ascii_lowercase())).or_default().push(rec);
        }
    }
    for game in games.iter_mut() {
        let primary_key = (game.system.to_ascii_lowercase(), game.meta_id.to_ascii_lowercase());
        let fallback_key = (game.system.to_ascii_lowercase(), game.id.to_ascii_lowercase());
        let Some(recs) = by_key.get(&primary_key).or_else(|| by_key.get(&fallback_key)) else {
            continue;
        };
        for rec in recs {
            if game.description.is_none() {
                game.description = rec
                    .descriptions
                    .get("en")
                    .or_else(|| rec.descriptions.values().next())
                    .cloned();
            }
            if game.year.is_none() {
                game.year = rec.year.map(|y| y.to_string());
            }
            if game.developer.is_none() {
                game.developer = rec.developer.clone();
            }
            if game.genre.is_none() && !rec.genres.is_empty() {
                game.genre = Some(rec.genres.join(", "));
            }
            for p in &rec.pictures {
                let Some(file) = pic_files.get(&p.url) else { continue };
                match p.kind {
                    frontend::meta::record::Kind::BoxFront | frontend::meta::record::Kind::Grid
                        if game.box_art.is_none() =>
                    {
                        game.box_art = Some(file.clone());
                    }
                    frontend::meta::record::Kind::Hero
                    | frontend::meta::record::Kind::Fanart
                        if game.hero.is_none() =>
                    {
                        game.hero = Some(file.clone());
                    }
                    frontend::meta::record::Kind::Logo
                    | frontend::meta::record::Kind::Wheel
                        if game.logo.is_none() =>
                    {
                        game.logo = Some(file.clone());
                    }
                    _ => {}
                }
            }
        }
    }
}
