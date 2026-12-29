//! **The saves of each person**: what games keep by themselves, of which one is in use, and
//! savestates. The server's data folder has their files, and the database what is known of them.

use std::collections::BTreeMap;
use std::path::Path;

use frontend::remote::Save;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::auth::{random_hex, sha256_hex};

/// The kinds of saves. Of each but a state, one is in use.
pub const KINDS: [&str; 4] = ["battery", "memcard", "files", "state"];

/// A save that a device brings.
pub struct NewSave<'a> {
    /// Whose it is.
    pub profile: &'a str,
    /// The game's save key.
    pub game: &'a str,
    /// One of [`KINDS`].
    pub kind: &'static str,
    /// What its maker says of it.
    pub note: &'a str,
    /// The device, as a person knows it.
    pub device: &'a str,
    /// The core that wrote it, or nothing.
    pub core: &'a str,
    /// That core's build, or nothing.
    pub build: &'a str,
    /// The time that it was played: what comes again from one is the same save, which went on.
    pub session: &'a str,
    /// When it was written.
    pub at: i64,
    /// Whether it is in use from now on, unless it is a state.
    pub use_it: bool,
    /// The state that this one is written over. Another one in its slot is kept beside the slots.
    pub replaces: Option<i64>,
}

const COLUMNS: &str =
    "id, kind, note, size, sha256, created_at, device, core, build, in_use, picture";

fn read(row: &Row<'_>) -> rusqlite::Result<Save> {
    Ok(Save {
        id: row.get(0)?,
        kind: row.get(1)?,
        note: row.get(2)?,
        size: row.get::<_, i64>(3)? as u64,
        sha256: row.get(4)?,
        at: row.get(5)?,
        device: row.get(6)?,
        core: row.get(7)?,
        build: row.get(8)?,
        in_use: row.get(9)?,
        picture: row.get(10)?,
    })
}

/// Adds what the table of an older server has not, and takes the last save of each game into use
/// where none is.
pub fn init(conn: &Connection) -> rusqlite::Result<()> {
    for column in [
        "core TEXT NOT NULL DEFAULT ''",
        "build TEXT NOT NULL DEFAULT ''",
        "device TEXT NOT NULL DEFAULT ''",
        "session TEXT NOT NULL DEFAULT ''",
        "in_use INTEGER NOT NULL DEFAULT 0",
        "picture INTEGER NOT NULL DEFAULT 0",
    ] {
        let _ = conn.execute(&format!("ALTER TABLE saves ADD COLUMN {column}"), []);
    }
    conn.execute(
        "UPDATE saves SET in_use = 1 WHERE id IN (
             SELECT MAX(id) FROM saves WHERE kind != 'state'
             GROUP BY profile_id, game_id, kind HAVING MAX(in_use) = 0)",
        [],
    )?;
    Ok(())
}

/// Keeps a save. One that is the same as the one in use is that one. One of the same time of play
/// as the last is written over it.
pub fn keep(conn: &Connection, dir: &Path, new: &NewSave<'_>, bytes: &[u8]) -> Result<Save, String> {
    let says = |e: rusqlite::Error| e.to_string();
    let sha256 = sha256_hex(bytes);
    let state = new.kind == "state";
    let change = conn.unchecked_transaction().map_err(says)?;
    if !state
        && let Some(now) = in_use(&change, new.profile, new.game, new.kind)
        && now.sha256 == sha256
    {
        change
            .execute("UPDATE saves SET created_at = MAX(created_at, ?2) WHERE id = ?1", params![now.id, new.at])
            .map_err(says)?;
        change.commit().map_err(says)?;
        return Ok(Save { at: now.at.max(new.at), ..now });
    }
    let mut gone = None;
    if state && frontend::remote::slot_of(new.note).is_some() {
        for old in in_slot(&change, new).map_err(says)? {
            if old.sha256 == sha256 {
                change
                    .execute("UPDATE saves SET created_at = MAX(created_at, ?2) WHERE id = ?1", params![old.id, new.at])
                    .map_err(says)?;
                change.commit().map_err(says)?;
                return Ok(Save { at: old.at.max(new.at), ..old });
            }
            if new.replaces == Some(old.id) {
                gone = file_of(&change, new.profile, old.id);
                change.execute("DELETE FROM saves WHERE id = ?1", params![old.id])
            } else {
                change.execute("UPDATE saves SET note = '' WHERE id = ?1", params![old.id])
            }
            .map_err(says)?;
        }
    }
    let folder = format!("{}/{}", new.profile, new.game);
    std::fs::create_dir_all(dir.join(&folder)).map_err(|e| format!("{folder}: {e}"))?;
    // Each has a file of its own, also when it is the same as another.
    let file = format!("{folder}/{}-{}-{}.bin", new.kind, new.at, random_hex(6)?);
    std::fs::write(dir.join(&file), bytes).map_err(|e| format!("{file}: {e}"))?;
    let before: Option<(i64, String)> = if state || new.session.is_empty() {
        None
    } else {
        change
            .query_row(
                "SELECT id, file FROM saves WHERE profile_id = ?1 AND game_id = ?2 AND kind = ?3
                 AND session = ?4 ORDER BY id DESC LIMIT 1",
                params![new.profile, new.game, new.kind, new.session],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(says)?
    };
    let size = bytes.len() as i64;
    let id = match &before {
        Some((id, _)) => {
            change
                .execute(
                    "UPDATE saves SET file = ?2, size = ?3, sha256 = ?4, created_at = ?5, note = ?6
                     WHERE id = ?1",
                    params![id, file, size, sha256, new.at, new.note],
                )
                .map_err(says)?;
            *id
        }
        None => {
            change
                .execute(
                    "INSERT INTO saves (profile_id, game_id, kind, note, file, size, sha256,
                         created_at, core, build, device, session)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        new.profile, new.game, new.kind, new.note, file, size, sha256, new.at,
                        new.core, new.build, new.device, new.session
                    ],
                )
                .map_err(says)?;
            change.last_insert_rowid()
        }
    };
    if !state && new.use_it {
        take(&change, new.profile, new.game, new.kind, id).map_err(says)?;
    }
    change.commit().map_err(says)?;
    if let Some(old) = before.map(|(_, old)| old).or(gone) {
        remove(dir, &old);
    }
    find(conn, new.profile, id).map(|(_, save)| save).ok_or_else(|| "the save is not there".into())
}

/// The states that are in the slot of a new one. There is one at most, but on an older server.
fn in_slot(conn: &Connection, new: &NewSave<'_>) -> rusqlite::Result<Vec<Save>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM saves WHERE profile_id = ?1 AND game_id = ?2 AND kind = 'state'
         AND note = ?3 ORDER BY created_at DESC, id DESC"
    );
    conn.prepare(&sql)?.query_map(params![new.profile, new.game, new.note], read)?.collect()
}

/// Deletes a save's file and its picture.
fn remove(dir: &Path, file: &str) {
    let _ = std::fs::remove_file(dir.join(file));
    let _ = std::fs::remove_file(dir.join(format!("{file}.picture")));
}

/// Gives a save its picture, and says whether the save is there.
pub fn give_picture(conn: &Connection, dir: &Path, profile: &str, id: i64, picture: &[u8]) -> Result<bool, String> {
    let Some(file) = file_of(conn, profile, id) else { return Ok(false) };
    std::fs::write(dir.join(format!("{file}.picture")), picture).map_err(|e| e.to_string())?;
    conn.execute("UPDATE saves SET picture = 1 WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
    Ok(true)
}

/// A save's picture, if it has one.
pub fn picture(conn: &Connection, dir: &Path, profile: &str, id: i64) -> Option<Vec<u8>> {
    let file = file_of(conn, profile, id)?;
    std::fs::read(dir.join(format!("{file}.picture"))).ok()
}

fn take(conn: &Connection, profile: &str, game: &str, kind: &str, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE saves SET in_use = (id = ?4)
         WHERE profile_id = ?1 AND game_id = ?2 AND kind = ?3",
        params![profile, game, kind, id],
    )?;
    Ok(())
}

/// Takes a save into use, and says whether there is one that can be.
pub fn take_into_use(conn: &Connection, profile: &str, id: i64) -> bool {
    find(conn, profile, id)
        .filter(|(_, save)| !save.is_state())
        .is_some_and(|(game, save)| take(conn, profile, &game, &save.kind, id).is_ok())
}

/// A person's saves of a game: the one in use first, and then the last one first.
pub fn list(conn: &Connection, profile: &str, game: &str) -> Result<Vec<Save>, String> {
    let sql = format!(
        "SELECT {COLUMNS} FROM saves WHERE profile_id = ?1 AND game_id = ?2
         ORDER BY in_use DESC, created_at DESC, id DESC"
    );
    let mut all = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = all.query_map(params![profile, game], read).map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// All of a person's saves, by the games' save keys.
pub fn all(conn: &Connection, profile: &str) -> Result<BTreeMap<String, Vec<Save>>, String> {
    let sql = format!(
        "SELECT {COLUMNS}, game_id FROM saves WHERE profile_id = ?1
         ORDER BY in_use DESC, created_at DESC, id DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![profile], |row| Ok((row.get::<_, String>(11)?, read(row)?)))
        .map_err(|e| e.to_string())?;
    let mut all: BTreeMap<String, Vec<Save>> = BTreeMap::new();
    for row in rows {
        let (game, save) = row.map_err(|e| e.to_string())?;
        all.entry(game).or_default().push(save);
    }
    Ok(all)
}

/// The game save key and kind (`battery`, `memcard`, `files`, or `state`) of a save owned by
/// `profile`.
pub fn meta(conn: &Connection, profile: &str, id: i64) -> Option<(String, String)> {
    conn.query_row(
        "SELECT game_id, kind FROM saves WHERE profile_id = ?1 AND id = ?2",
        params![profile, id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .ok()
}

/// The save of a kind that is in use.
pub fn in_use(conn: &Connection, profile: &str, game: &str, kind: &str) -> Option<Save> {
    let sql = format!(
        "SELECT {COLUMNS} FROM saves
         WHERE profile_id = ?1 AND game_id = ?2 AND kind = ?3 AND in_use = 1"
    );
    conn.query_row(&sql, params![profile, game, kind], read).ok()
}

/// One of a person's saves, with the key of its game.
fn find(conn: &Connection, profile: &str, id: i64) -> Option<(String, Save)> {
    let sql = format!("SELECT {COLUMNS}, game_id FROM saves WHERE profile_id = ?1 AND id = ?2");
    conn.query_row(&sql, params![profile, id], |row| Ok((row.get(11)?, read(row)?))).ok()
}

/// A save's bytes.
pub fn bytes(conn: &Connection, dir: &Path, profile: &str, id: i64) -> Option<Vec<u8>> {
    std::fs::read(dir.join(file_of(conn, profile, id)?)).ok()
}

/// Full on-disk path of one of a person's saved files, if it exists.
pub fn path_of(conn: &Connection, dir: &Path, profile: &str, id: i64) -> Option<std::path::PathBuf> {
    let p = dir.join(file_of(conn, profile, id)?);
    p.is_file().then_some(p)
}

fn file_of(conn: &Connection, profile: &str, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT file FROM saves WHERE profile_id = ?1 AND id = ?2",
        params![profile, id],
        |row| row.get(0),
    )
    .ok()
}

/// Deletes a save, and says whether it was there. When it was in use, the last one of those that
/// are left is.
pub fn delete(conn: &Connection, dir: &Path, profile: &str, id: i64) -> bool {
    let Some(((game, save), file)) = find(conn, profile, id).zip(file_of(conn, profile, id)) else {
        return false;
    };
    if conn.execute("DELETE FROM saves WHERE id = ?1", params![id]).is_err() {
        return false;
    }
    remove(dir, &file);
    if save.in_use {
        let next = list(conn, profile, &game).unwrap_or_default();
        if let Some(next) = next.iter().find(|s| s.kind == save.kind) {
            let _ = take(conn, profile, &game, &save.kind, next.id);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> (Connection, tempfile::TempDir) {
        let conn = Connection::open_in_memory().expect("a database");
        conn.execute_batch(
            "CREATE TABLE saves (id INTEGER PRIMARY KEY AUTOINCREMENT, game_id TEXT NOT NULL,
                 kind TEXT NOT NULL, note TEXT NOT NULL, file TEXT NOT NULL,
                 size INTEGER NOT NULL, sha256 TEXT NOT NULL, created_at INTEGER NOT NULL,
                 profile_id TEXT NOT NULL DEFAULT 'admin');
             INSERT INTO saves (game_id, kind, note, file, size, sha256, created_at) VALUES
                 ('old', 'battery', '', 'x', 1, 'a', 5), ('old', 'battery', '', 'y', 1, 'b', 6),
                 ('old', 'state', '', 'z', 1, 'c', 7);",
        )
        .expect("the tables of an older server");
        init(&conn).expect("the new ones");
        init(&conn).expect("a second start");
        (conn, tempfile::tempdir().expect("a folder"))
    }

    fn save<'a>(device: &'a str, session: &'a str, at: i64) -> NewSave<'a> {
        NewSave {
            profile: "me",
            game: "nes-1",
            kind: "battery",
            note: "",
            device,
            core: "nesemu",
            build: "1",
            session,
            at,
            use_it: true,
            replaces: None,
        }
    }

    #[test]
    fn the_last_save_of_an_older_server_is_in_use() {
        let (conn, _) = server();
        assert_eq!(in_use(&conn, "admin", "old", "battery").map(|s| s.sha256), Some("b".into()));
        assert_eq!(list(&conn, "admin", "old").expect("saves").iter().filter(|s| s.in_use).count(), 1);
    }

    #[test]
    fn one_save_is_in_use_and_the_others_can_be_again() {
        let (conn, dir) = server();
        let keep = |new: &NewSave<'_>, bytes: &[u8]| keep(&conn, dir.path(), new, bytes).expect("kept");
        let used = || in_use(&conn, "me", "nes-1", "battery").expect("one in use");
        // A time of play is one save, however often it is written.
        let first = keep(&save("pc", "one", 10), b"1");
        assert_eq!(keep(&save("pc", "one", 15), b"2").id, first.id);
        assert_eq!(bytes(&conn, dir.path(), "me", first.id).as_deref(), Some(&b"2"[..]));
        // Another one is another save, and is in use.
        let second = keep(&save("phone", "two", 20), b"3");
        assert_ne!(second.id, first.id);
        assert_eq!((used().id, used().device.as_str(), used().at), (second.id, "phone", 20));
        // What is the same as the one in use is that one.
        assert_eq!(keep(&save("pc", "three", 30), b"3").id, second.id);
        assert_eq!(list(&conn, "me", "nes-1").expect("saves").len(), 2);
        assert!(take_into_use(&conn, "me", first.id));
        assert_eq!(used().id, first.id);
        assert!(!take_into_use(&conn, "you", second.id), "only one's own");
        // An older one that comes late is kept, and not taken into use.
        let late = keep(&NewSave { use_it: false, ..save("deck", "four", 5) }, b"4");
        assert!(!late.in_use && used().id == first.id);
        // Without the one in use, the last of the others is.
        assert!(delete(&conn, dir.path(), "me", first.id));
        assert_eq!(used().id, second.id);
        let files = std::fs::read_dir(dir.path().join("me/nes-1")).expect("a folder").count();
        assert_eq!(files, 2, "nothing is left behind");
    }

    #[test]
    fn states_are_each_their_own() {
        let (conn, dir) = server();
        let state = NewSave { kind: "state", ..save("pc", "one", 10) };
        for _ in 0..3 {
            let kept = keep(&conn, dir.path(), &state, b"same").expect("kept");
            assert!(!kept.in_use && !take_into_use(&conn, "me", kept.id));
        }
        assert_eq!(list(&conn, "me", "nes-1").expect("saves").len(), 3);
    }
}
