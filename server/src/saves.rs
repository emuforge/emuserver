//! Versioned immutable save storage (battery saves and savestates).

use std::path::Path;

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::auth::sha256_hex;

/// The kinds of saves.
pub const KINDS: [&str; 3] = ["battery", "state", "memcard"];

/// A save that is to be kept.
pub struct NewSave<'a> {
    /// Whose it is.
    pub profile_id: &'a str,
    /// The game's save key.
    pub game_id: &'a str,
    /// One of [`KINDS`].
    pub kind: &'static str,
    /// What its maker says of it.
    pub note: &'a str,
    /// The core that wrote it, or nothing.
    pub core: &'a str,
    /// That core's build, or nothing.
    pub build: &'a str,
}

/// One immutable save version returned by the API.
#[derive(Clone, Debug, Serialize)]
pub struct SaveVersion {
    pub id: i64,
    pub game_id: String,
    pub kind: String,
    pub note: String,
    pub size: u64,
    pub sha256: String,
    pub created_at: i64,
    pub core: String,
    pub build: String,
}

/// Stores a new immutable save version on disk and records it in SQLite scoped to `profile_id`.
pub fn store_version(
    conn: &Connection,
    saves_dir: &Path,
    new: &NewSave<'_>,
    bytes: &[u8],
    now_secs: i64,
) -> Result<SaveVersion, String> {
    let NewSave { profile_id, game_id, kind, note, core, build } = *new;
    let digest = sha256_hex(bytes);
    let game_dir = saves_dir.join(profile_id).join(game_id);
    std::fs::create_dir_all(&game_dir)
        .map_err(|e| format!("create saves dir {}: {e}", game_dir.display()))?;
    // Each version has a file of its own, also when it is the same as another.
    let rel_file =
        format!("{profile_id}/{game_id}/{kind}-{now_secs}-{}.bin", crate::auth::random_hex(6)?);
    let abs_file = saves_dir.join(&rel_file);
    std::fs::write(&abs_file, bytes)
        .map_err(|e| format!("write save {}: {e}", abs_file.display()))?;
    conn.execute(
        "INSERT INTO saves (profile_id, game_id, kind, note, file, size, sha256, created_at, core, build)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            profile_id, game_id, kind, note, rel_file, bytes.len() as i64, digest, now_secs, core, build
        ],
    )
    .map_err(|e| format!("insert save: {e}"))?;
    let id = conn.last_insert_rowid();
    Ok(SaveVersion {
        id,
        game_id: game_id.to_owned(),
        kind: kind.to_owned(),
        note: note.to_owned(),
        size: bytes.len() as u64,
        sha256: digest,
        created_at: now_secs,
        core: core.to_owned(),
        build: build.to_owned(),
    })
}

/// Lists all save versions for a game belonging to `profile_id` (newest first).
pub fn list_versions(
    conn: &Connection,
    profile_id: &str,
    game_id: &str,
) -> Result<Vec<SaveVersion>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, game_id, kind, note, size, sha256, created_at, core, build
             FROM saves WHERE COALESCE(profile_id, 'admin') = ?1 AND game_id = ?2 ORDER BY id DESC",
        )
        .map_err(|e| format!("prepare list saves: {e}"))?;
    let rows = stmt
        .query_map(params![profile_id, game_id], |row| {
            Ok(SaveVersion {
                id: row.get(0)?,
                game_id: row.get(1)?,
                kind: row.get(2)?,
                note: row.get(3)?,
                size: row.get::<_, i64>(4)? as u64,
                sha256: row.get(5)?,
                created_at: row.get(6)?,
                core: row.get(7)?,
                build: row.get(8)?,
            })
        })
        .map_err(|e| format!("query saves: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("row save: {e}"))?);
    }
    Ok(out)
}

/// Reads the bytes of the latest save version of `kind` for `game_id` and `profile_id`.
pub fn read_latest(
    conn: &Connection,
    saves_dir: &Path,
    profile_id: &str,
    game_id: &str,
    kind: &str,
) -> Option<(SaveVersion, Vec<u8>)> {
    let (meta, rel): (SaveVersion, String) = conn
        .query_row(
            "SELECT id, game_id, kind, note, size, sha256, created_at, core, build, file
             FROM saves WHERE COALESCE(profile_id, 'admin') = ?1 AND game_id = ?2 AND kind = ?3
             ORDER BY id DESC LIMIT 1",
            params![profile_id, game_id, kind],
            |row| {
                Ok((
                    SaveVersion {
                        id: row.get(0)?,
                        game_id: row.get(1)?,
                        kind: row.get(2)?,
                        note: row.get(3)?,
                        size: row.get::<_, i64>(4)? as u64,
                        sha256: row.get(5)?,
                        created_at: row.get(6)?,
                        core: row.get(7)?,
                        build: row.get(8)?,
                    },
                    row.get(9)?,
                ))
            },
        )
        .ok()?;
    let bytes = std::fs::read(saves_dir.join(rel)).ok()?;
    Some((meta, bytes))
}

/// Reads the bytes of a specific save version ID for `game_id` and `profile_id`.
pub fn read_version(
    conn: &Connection,
    saves_dir: &Path,
    profile_id: &str,
    game_id: &str,
    version_id: i64,
) -> Option<(SaveVersion, Vec<u8>)> {
    let (meta, rel): (SaveVersion, String) = conn
        .query_row(
            "SELECT id, game_id, kind, note, size, sha256, created_at, core, build, file
             FROM saves WHERE COALESCE(profile_id, 'admin') = ?1 AND game_id = ?2 AND id = ?3",
            params![profile_id, game_id, version_id],
            |row| {
                Ok((
                    SaveVersion {
                        id: row.get(0)?,
                        game_id: row.get(1)?,
                        kind: row.get(2)?,
                        note: row.get(3)?,
                        size: row.get::<_, i64>(4)? as u64,
                        sha256: row.get(5)?,
                        created_at: row.get(6)?,
                        core: row.get(7)?,
                        build: row.get(8)?,
                    },
                    row.get(9)?,
                ))
            },
        )
        .ok()?;
    let bytes = std::fs::read(saves_dir.join(rel)).ok()?;
    Some((meta, bytes))
}

/// Deletes a single save version row and its file belonging to `profile_id`.
pub fn delete_version(
    conn: &Connection,
    saves_dir: &Path,
    profile_id: &str,
    game_id: &str,
    version_id: i64,
) -> bool {
    let rel: Option<String> = conn
        .query_row(
            "SELECT file FROM saves WHERE COALESCE(profile_id, 'admin') = ?1 AND game_id = ?2 AND id = ?3",
            params![profile_id, game_id, version_id],
            |row| row.get(0),
        )
        .ok();
    let Some(rel) = rel else { return false };
    let _ = conn.execute(
        "DELETE FROM saves WHERE COALESCE(profile_id, 'admin') = ?1 AND game_id = ?2 AND id = ?3",
        params![profile_id, game_id, version_id],
    );
    let _ = std::fs::remove_file(saves_dir.join(rel));
    true
}
