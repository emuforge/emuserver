//! Admin endpoints for read-only ROM folders, pairing/application keys (`efk_...`), and
//! real server-side metadata scraping powered by `frontend::meta::Meta`.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::auth::{random_hex, sha256_hex};

/// One non-secret pairing key summary returned to Settings -> Server.
#[derive(Clone, Debug, Serialize)]
pub struct ApiKeyInfo {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub last_used: Option<i64>,
}

/// Ensures admin tables exist (`rom_folders`, `api_keys`).
pub fn init_tables(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS rom_folders (
             path TEXT PRIMARY KEY,
             added_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS api_keys (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             prefix TEXT NOT NULL,
             secret_hash TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             last_used INTEGER,
             revoked INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|e| format!("init admin tables: {e}"))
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
    now_secs: i64,
) -> Result<(ApiKeyInfo, String), String> {
    let clean_name = name.trim();
    let label = if clean_name.is_empty() { "Client Key" } else { clean_name };
    let id = random_hex(6)?;
    let secret = random_hex(24)?;
    let hash = sha256_hex(format!("emuserver-key {secret}").as_bytes());
    let prefix = format!("efk_{id}_...");
    conn.execute(
        "INSERT INTO api_keys (id, name, prefix, secret_hash, created_at, revoked)
         VALUES (?1, ?2, ?3, ?4, ?5, 0)",
        params![id, label, prefix, hash, now_secs],
    )
    .map_err(|e| format!("insert api key: {e}"))?;
    let info = ApiKeyInfo {
        id: id.clone(),
        name: label.to_owned(),
        prefix,
        created_at: now_secs,
        last_used: None,
    };
    Ok((info, format!("efk_{id}_{secret}")))
}

/// Lists all active (unrevoked) pairing/application keys.
pub fn list_keys(conn: &Connection) -> Vec<ApiKeyInfo> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, name, prefix, created_at, last_used
         FROM api_keys WHERE revoked = 0 ORDER BY created_at DESC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok(ApiKeyInfo {
            id: row.get(0)?,
            name: row.get(1)?,
            prefix: row.get(2)?,
            created_at: row.get(3)?,
            last_used: row.get(4)?,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

/// Revokes a pairing/application key by ID.
pub fn revoke_key(conn: &Connection, id: &str) -> bool {
    conn.execute("UPDATE api_keys SET revoked = 1 WHERE id = ?1", params![id])
        .map_or(false, |n| n > 0)
}

/// Verifies an `efk_<id>_<secret>` bearer token and updates `last_used`.
pub fn verify_api_key(conn: &Connection, raw_token: &str, now_secs: i64) -> bool {
    let token = raw_token.split('@').next().unwrap_or(raw_token);
    let Some(rest) = token.strip_prefix("efk_") else {
        return false;
    };
    let Some((id, secret)) = rest.split_once('_') else {
        return false;
    };
    let stored: Result<String, _> = conn.query_row(
        "SELECT secret_hash FROM api_keys WHERE id = ?1 AND revoked = 0",
        params![id],
        |r| r.get(0),
    );
    let Ok(expected) = stored else { return false };
    let actual = sha256_hex(format!("emuserver-key {secret}").as_bytes());
    if crate::auth::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        let _ = conn.execute(
            "UPDATE api_keys SET last_used = ?1 WHERE id = ?2",
            params![now_secs, id],
        );
        return true;
    }
    false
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
        let key = (game.system.to_ascii_lowercase(), game.id.to_ascii_lowercase());
        let Some(recs) = by_key.get(&key) else { continue };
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
                    frontend::meta::record::Kind::Hero if game.hero.is_none() => {
                        game.hero = Some(file.clone());
                    }
                    frontend::meta::record::Kind::Logo if game.logo.is_none() => {
                        game.logo = Some(file.clone());
                    }
                    _ => {}
                }
            }
        }
    }
}
