//! Read-only game folder scanner mapping console folders to emuforge catalog IDs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, params};
use serde::Serialize;
use sha1::{Digest, Sha1};

/// One emuforge system folder mapping (matches `frontend/src/cores.rs` `CATALOG`).
#[derive(Clone, Copy, Debug)]
pub struct SystemSpec {
    pub folder: &'static str,
    pub emulator_id: &'static str,
    pub aliases: &'static [&'static str],
    pub extensions: &'static [&'static str],
}

pub const SYSTEMS: &[SystemSpec] = &[
    SystemSpec { folder: "nes", emulator_id: "nesemu", aliases: &["nes", "famicom", "fds", "fc"], extensions: &["nes", "unf", "fds", "zip"] },
    SystemSpec { folder: "snes", emulator_id: "snesemu", aliases: &["snes", "sfc", "supernintendo"], extensions: &["sfc", "smc", "fig", "swc", "bs", "zip"] },
    SystemSpec { folder: "md", emulator_id: "mdemu", aliases: &["md", "genesis", "megadrive", "segacd", "megacd", "32x"], extensions: &["md", "gen", "smd", "bin", "chd", "cue", "iso", "zip"] },
    SystemSpec { folder: "n64", emulator_id: "n64emu", aliases: &["n64", "nintendo64"], extensions: &["n64", "z64", "v64", "zip"] },
    SystemSpec { folder: "gb", emulator_id: "gbemu", aliases: &["gb", "gbc", "gameboy", "gameboycolor"], extensions: &["gb", "gbc", "zip"] },
    SystemSpec { folder: "gba", emulator_id: "gbaemu", aliases: &["gba", "gameboyadvance"], extensions: &["gba", "zip"] },
    SystemSpec { folder: "nds", emulator_id: "dsemu", aliases: &["nds", "ds", "nintendods"], extensions: &["nds", "zip"] },
    SystemSpec { folder: "sms", emulator_id: "msemu", aliases: &["sms", "mastersystem", "ms", "gg", "gamegear"], extensions: &["sms", "gg", "zip"] },
    SystemSpec { folder: "sg1000", emulator_id: "sgemu", aliases: &["sg1000", "sg", "sc3000"], extensions: &["sg", "sc", "zip"] },
    SystemSpec { folder: "psx", emulator_id: "ps1emu", aliases: &["psx", "ps1", "playstation"], extensions: &["chd", "cue", "iso", "pbp", "m3u", "zip"] },
    SystemSpec { folder: "ps2", emulator_id: "ps2emu", aliases: &["ps2", "playstation2"], extensions: &["chd", "iso", "cso"] },
    SystemSpec { folder: "xbox", emulator_id: "xbemu", aliases: &["xbox", "ogxbox"], extensions: &["iso", "xiso", "xbe"] },
    SystemSpec { folder: "pcengine", emulator_id: "pcemu", aliases: &["pcengine", "pce", "tg16", "turbografx16", "pcecd"], extensions: &["pce", "sgx", "chd", "cue", "m3u", "zip"] },
    SystemSpec { folder: "neogeo", emulator_id: "ngemu", aliases: &["neogeo", "ng"], extensions: &["neo", "cue", "chd", "zip"] },
    SystemSpec { folder: "ngp", emulator_id: "ngpemu", aliases: &["ngp", "ngpc", "neogeopocket"], extensions: &["ngp", "ngc", "zip"] },
    SystemSpec { folder: "wonderswan", emulator_id: "wsemu", aliases: &["wonderswan", "ws", "wsc", "wonderswancolor"], extensions: &["ws", "wsc", "zip"] },
    SystemSpec { folder: "lynx", emulator_id: "lynxemu", aliases: &["lynx", "atarilynx"], extensions: &["lnx", "lyx", "zip"] },
    SystemSpec { folder: "atari2600", emulator_id: "at00emu", aliases: &["atari2600", "2600", "atari"], extensions: &["a26", "bin", "zip"] },
    SystemSpec { folder: "colecovision", emulator_id: "cvemu", aliases: &["colecovision", "coleco", "cv"], extensions: &["col", "rom", "bin", "zip"] },
    SystemSpec { folder: "intellivision", emulator_id: "ivemu", aliases: &["intellivision", "intv", "iv"], extensions: &["int", "rom", "bin", "zip"] },
    SystemSpec { folder: "odyssey2", emulator_id: "odemu", aliases: &["odyssey2", "videopac", "o2"], extensions: &["bin", "zip"] },
    SystemSpec { folder: "vectrex", emulator_id: "vexemu", aliases: &["vectrex", "vec"], extensions: &["vec", "bin", "zip"] },
    SystemSpec { folder: "arcade", emulator_id: "cabemu", aliases: &["arcade", "mame", "fbneo"], extensions: &["zip"] },
];

/// API record returned for one scanned game.
#[derive(Clone, Debug, Serialize)]
pub struct GameRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub meta_id: String,
    #[serde(skip_serializing)]
    pub identity_json: Option<String>,
    pub system: String,
    pub emulator_id: String,
    pub title: String,
    pub tags: String,
    pub filename: String,
    pub size: u64,
    pub modified: i64,
    pub has_core: bool,
    pub rom_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub developer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_art: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hero: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(default)]
    pub plays: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played: Option<i64>,
}

/// Splits `"Super Mario Bros. (USA) [!].nes"` into `("Super Mario Bros.", "(USA) [!]")`.
pub fn name_parts(stem: &str) -> (String, String) {
    let mut at = stem.find(['(', '[']).unwrap_or(stem.len());
    if at == 0 {
        let after = stem.find([')', ']']).map_or(stem.len(), |end| end + 1);
        let rest = &stem[after..];
        let rel = rest.find(['(', '[']).unwrap_or(rest.len());
        at = after + rel;
    }
    let name = stem[..at].trim().to_owned();
    let tags = stem[at..].trim().to_owned();
    if name.is_empty() { (stem.trim().to_owned(), String::new()) } else { (name, tags) }
}

fn match_system_folder(name: &str) -> Option<&'static SystemSpec> {
    let lower = name.to_ascii_lowercase();
    SYSTEMS.iter().find(|s| s.aliases.iter().any(|a| *a == lower))
}

fn has_extension(path: &Path, spec: &SystemSpec) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return false };
    spec.extensions.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed))
}

fn stable_game_id(system: &str, rel_path: &str, size: u64) -> String {
    let mut hasher = Sha1::new();
    hasher.update(system.as_bytes());
    hasher.update(b":");
    hasher.update(rel_path.as_bytes());
    hasher.update(b":");
    hasher.update(size.to_le_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn walk_dir_readonly(root: &Path, dir: &Path, spec: &SystemSpec, depth: usize, out: &mut Vec<(PathBuf, String, u64, i64)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_dir() {
            walk_dir_readonly(root, &path, spec, depth + 1, out);
        } else if file_type.is_file() && has_extension(&path, spec) {
            let Ok(meta) = entry.metadata() else { continue };
            let size = meta.len();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((path, rel, size, modified));
        }
    }
}

/// Scans all configured read-only ROM root folders and updates the `games` SQLite table with
/// real `frontend::identify::identify` hashes (`meta_id`, `identity_json`) so server-side metadata
/// scraping matches REG-Vault / Hasheous / IGDB by exact ROM hash.
pub fn rescan_into_db(
    conn: &Connection,
    roots: &[PathBuf],
    available_cores: &HashSet<String>,
) -> Result<usize, String> {
    // Safe additive column migrations for existing DBs.
    let _ = conn.execute("ALTER TABLE games ADD COLUMN meta_id TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE games ADD COLUMN identity_json TEXT", []);

    let mut found: Vec<(String, String, Option<String>, String, String, String, String, String, u64, i64)> = Vec::new();
    let mut seen_ids = HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(children) = std::fs::read_dir(root) else { continue };
        for child in children.flatten() {
            let child_path = child.path();
            let Ok(ft) = child.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let dir_name = child.file_name().to_string_lossy().into_owned();
            let Some(spec) = match_system_folder(&dir_name) else { continue };
            let sys_kind = frontend::system(spec.folder)
                .and_then(|i| frontend::SYSTEMS.get(i))
                .map(|s| s.kind)
                .unwrap_or(frontend::identify::Kind::Other);
            let mut files = Vec::new();
            walk_dir_readonly(&child_path, &child_path, spec, 0, &mut files);
            files.sort_by(|a, b| a.1.cmp(&b.1));
            for (abs, rel, size, modified) in files {
                let id = stable_game_id(spec.folder, &rel, size);
                if !seen_ids.insert(id.clone()) {
                    continue;
                }
                let stem = abs.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let (title, tags) = name_parts(&stem);
                // Compute real emuforge content identity (CRC32/MD5/SHA1/header/serial).
                let ident = frontend::identify::identify(sys_kind, &abs).ok();
                let meta_id = ident.as_ref().map_or_else(|| id.clone(), |i| i.id.clone());
                let ident_json = ident.as_ref().and_then(|i| serde_json::to_string(i).ok());
                found.push((
                    id,
                    meta_id,
                    ident_json,
                    spec.folder.to_owned(),
                    spec.emulator_id.to_owned(),
                    title,
                    tags,
                    abs.to_string_lossy().into_owned(),
                    size,
                    modified,
                ));
            }
        }
    }

    conn.execute("DELETE FROM games", [])
        .map_err(|e| format!("clear games: {e}"))?;
    {
        let mut stmt = conn
            .prepare(
                "INSERT INTO games (id, meta_id, identity_json, system, emulator_id, title, tags, path, size, modified)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(|e| format!("prepare insert game: {e}"))?;
        for (id, meta_id, ident_json, system, emulator_id, title, tags, path, size, modified) in &found {
            stmt.execute(params![
                id,
                meta_id,
                ident_json,
                system,
                emulator_id,
                title,
                tags,
                path,
                *size as i64,
                *modified
            ])
            .map_err(|e| format!("insert game: {e}"))?;
        }
    }
    let _ = available_cores;
    Ok(found.len())
}

/// Lists all scanned games from SQLite.
pub fn list_games(conn: &Connection, available_cores: &HashSet<String>) -> Result<Vec<GameRecord>, String> {
    let _ = conn.execute("ALTER TABLE games ADD COLUMN meta_id TEXT NOT NULL DEFAULT ''", []);
    let _ = conn.execute("ALTER TABLE games ADD COLUMN identity_json TEXT", []);
    let mut stmt = conn
        .prepare(
            "SELECT id, COALESCE(meta_id, ''), identity_json, system, emulator_id, title, tags, path, size, modified
             FROM games ORDER BY system ASC, title ASC, tags ASC",
        )
        .map_err(|e| format!("prepare list games: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let meta_id: String = row.get(1)?;
            let identity_json: Option<String> = row.get(2)?;
            let system: String = row.get(3)?;
            let emulator_id: String = row.get(4)?;
            let title: String = row.get(5)?;
            let tags: String = row.get(6)?;
            let path: String = row.get(7)?;
            let size = row.get::<_, i64>(8)? as u64;
            let modified: i64 = row.get(9)?;
            let filename = Path::new(&path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let has_core = available_cores.contains(&emulator_id);
            let rom_url = format!("/api/games/{id}/rom");
            Ok(GameRecord {
                meta_id: if meta_id.is_empty() { id.clone() } else { meta_id },
                identity_json,
                id,
                system,
                emulator_id,
                title,
                tags,
                filename,
                size,
                modified,
                has_core,
                rom_url,
                description: None,
                year: None,
                developer: None,
                genre: None,
                box_art: None,
                hero: None,
                logo: None,
                plays: 0,
                played: None,
            })
        })
        .map_err(|e| format!("query games: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("row game: {e}"))?);
    }
    Ok(out)
}

/// Resolves a game's read-only absolute path on disk by its stable ID.
pub fn game_path(conn: &Connection, id: &str) -> Option<(PathBuf, u64)> {
    conn.query_row(
        "SELECT path, size FROM games WHERE id = ?1",
        params![id],
        |row| Ok((PathBuf::from(row.get::<_, String>(0)?), row.get::<_, i64>(1)? as u64)),
    )
    .ok()
}

/// Scans `<cores_dir>` for `<emulator_id>.wasm` binaries.
pub fn scan_wasm_cores(cores_dir: &Path) -> Vec<(String, PathBuf, u64)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(cores_dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("wasm") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let id = stem.strip_suffix("_wasm").unwrap_or(stem).replace('-', "_");
        let id = id.strip_suffix("_core").unwrap_or(&id).to_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() {
            out.push((id, path, meta.len()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
