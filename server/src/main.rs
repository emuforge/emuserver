//! `emuserver`: self-hosted server for emuforge games, wasm cores, versioned saves, and the
//! browser-compiled emuforge frontend.

mod admin;
mod auth;
mod saves;
mod scan;
mod stream;

use std::collections::HashSet;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

struct AppState {
    db: Mutex<Connection>,
    root_key_hash: String,
    data_dir: PathBuf,
    cores_dir: PathBuf,
    saves_dir: PathBuf,
    art_dir: PathBuf,
    extra_art_dirs: Vec<PathBuf>,
    web_dir: PathBuf,
    native_cores_dir: Option<PathBuf>,
    has_ice_servers: bool,
    stream_mgr: stream::StreamManager,
    meta: Mutex<Option<frontend::meta::Meta>>,
    scrape_status: Mutex<Option<String>>,
}

#[derive(Deserialize)]
struct CatalogFile {
    #[serde(default)]
    games: Vec<CatalogGame>,
}

#[derive(Deserialize)]
struct CatalogGame {
    system: String,
    rom: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    year: Option<u32>,
    #[serde(default)]
    developer: Option<String>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    cover: Option<String>,
    #[serde(default)]
    hero: Option<String>,
    #[serde(default)]
    logo: Option<String>,
}

fn canonical_catalog_sys(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "pce" | "tg16" | "turbografx16" | "pcecd" => "pcengine".into(),
        "gg" | "gamegear" | "mastersystem" | "ms" => "sms".into(),
        "ws" | "wsc" | "wonderswancolor" => "wonderswan".into(),
        "sg" | "sc3000" => "sg1000".into(),
        other => other.to_owned(),
    }
}

fn enrich_from_catalogs(roms_dirs: &[PathBuf], games: &mut [scan::GameRecord]) {
    let mut by_key: std::collections::HashMap<(String, String), CatalogGame> =
        std::collections::HashMap::new();
    for root in roms_dirs {
        let Some(parent) = root.parent() else { continue };
        let cat_path = parent.join("catalog.json");
        let Ok(raw) = std::fs::read_to_string(&cat_path) else { continue };
        let Ok(parsed) = serde_json::from_str::<CatalogFile>(&raw) else { continue };
        for g in parsed.games {
            let fname = Path::new(&g.rom)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            by_key.insert((canonical_catalog_sys(&g.system), fname), g);
        }
    }
    for game in games.iter_mut() {
        let key = (canonical_catalog_sys(&game.system), game.filename.to_ascii_lowercase());
        if let Some(cat) = by_key.get(&key) {
            // Only fill fields not already provided by the user's real scraped `library.sqlite`.
            if game.description.is_none() {
                if let Some(t) = &cat.title {
                    game.title = t.clone();
                }
                game.description = cat.description.clone();
            }
            if game.year.is_none() {
                game.year = cat.year.map(|y| y.to_string());
            }
            if game.developer.is_none() {
                game.developer = cat.developer.clone();
            }
            if game.genre.is_none() && !cat.genres.is_empty() {
                game.genre = Some(cat.genres.join(", "));
            }
            if game.box_art.is_none() {
                game.box_art = cat.cover.as_deref().map(|p| p.trim_start_matches("art/").to_owned());
            }
            if game.hero.is_none() {
                game.hero = cat.hero.as_deref().map(|p| p.trim_start_matches("art/").to_owned());
            }
            if game.logo.is_none() {
                game.logo = cat.logo.as_deref().map(|p| p.trim_start_matches("art/").to_owned());
            }
        }
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn init_db(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| format!("open db {}: {e}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS sessions (
             token_hash TEXT PRIMARY KEY,
             user_name TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             expires_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS games (
             id TEXT PRIMARY KEY,
             system TEXT NOT NULL,
             emulator_id TEXT NOT NULL,
             title TEXT NOT NULL,
             tags TEXT NOT NULL,
             path TEXT NOT NULL,
             size INTEGER NOT NULL,
             modified INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS saves (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             game_id TEXT NOT NULL,
             kind TEXT NOT NULL,
             note TEXT NOT NULL,
             file TEXT NOT NULL,
             size INTEGER NOT NULL,
             sha256 TEXT NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_saves_game ON saves(game_id);
         CREATE TABLE IF NOT EXISTS kv (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )
    .map_err(|e| format!("init schema: {e}"))?;
    Ok(conn)
}

fn check_auth(state: &AppState, headers: &HeaderMap) -> Result<auth::AuthIdentity, Response> {
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    auth::auth_identity(&db, &state.root_key_hash, headers, now_secs()).ok_or_else(|| {
        (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "unauthorized" })))
            .into_response()
    })
}

fn check_admin(state: &AppState, headers: &HeaderMap) -> Result<auth::AuthIdentity, Response> {
    let ident = check_auth(state, headers)?;
    if ident.is_admin {
        Ok(ident)
    } else {
        Err((StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "admin required" })))
            .into_response())
    }
}

fn public_url_for(headers: &HeaderMap) -> String {
    if let Ok(env_url) = std::env::var("EMUSERVER_PUBLIC_URL") {
        let trimmed = env_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:8080");
    format!("{proto}://{host}")
}

fn settings_kv_key(profile_id: &str) -> String {
    if profile_id == "admin" || profile_id.is_empty() {
        "settings".into()
    } else {
        format!("settings:{profile_id}")
    }
}

fn core_settings_kv_key(profile_id: &str, emulator_id: &str) -> Option<String> {
    let clean: String = emulator_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if clean.is_empty() || clean != emulator_id {
        return None;
    }
    let prof = if profile_id.is_empty() { "admin" } else { profile_id };
    Some(format!("core_settings:{prof}:{clean}"))
}

fn core_ids(cores_dir: &Path) -> HashSet<String> {
    scan::scan_wasm_cores(cores_dir).into_iter().map(|(id, _, _)| id).collect()
}

fn with_isolation_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(
        header::HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        header::HeaderName::from_static("cross-origin-embedder-policy"),
        HeaderValue::from_static("require-corp"),
    );
    resp
}

#[derive(Deserialize)]
struct LoginReq {
    key: String,
}

async fn api_me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        auth::auth_identity(&db, &state.root_key_hash, &headers, now_secs())
    };
    match ident {
        Some(i) => Json(serde_json::json!({
            "authenticated": true,
            "user": i.profile_name,
            "profile_id": i.profile_id,
            "is_admin": i.is_admin,
        }))
        .into_response(),
        None => Json(serde_json::json!({
            "authenticated": false,
            "user": None::<&str>,
            "profile_id": None::<&str>,
            "is_admin": false,
        }))
        .into_response(),
    }
}

async fn api_login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LoginReq>,
) -> Response {
    let raw = req.key.trim();
    let cleaned = raw.split('@').next().unwrap_or(raw).trim();
    let candidate_hash = auth::sha256_hex(cleaned.as_bytes());
    let (profile_id, profile_name, is_admin) = if auth::constant_time_eq(candidate_hash.as_bytes(), state.root_key_hash.as_bytes()) {
        let name = {
            let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            admin::profile_name(&db, "admin")
        };
        ("admin".to_owned(), name, true)
    } else if cleaned.starts_with("efk_") {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ident) = admin::verify_api_key(&db, cleaned, now_secs()) else {
            return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "invalid or expired key" })))
                .into_response();
        };
        (ident.profile_id, ident.profile_name, ident.is_admin)
    } else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "invalid key" })))
            .into_response();
    };
    let token = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match auth::create_session(&db, &profile_id, is_admin, now_secs()) {
            Ok(t) => t,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }
        }
    };
    let mut resp = Json(serde_json::json!({
        "ok": true,
        "user": profile_name,
        "profile_id": profile_id,
        "is_admin": is_admin,
    }))
    .into_response();
    if let Ok(val) = HeaderValue::from_str(&auth::session_cookie_header(&token)) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn api_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = auth::extract_token(&headers) {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        auth::delete_session(&db, &token);
    }
    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&auth::clear_cookie_header()) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn api_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let cores = scan::scan_wasm_cores(&state.cores_dir);
    let (game_count, roms_dirs): (usize, Vec<PathBuf>) = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = db.query_row("SELECT COUNT(*) FROM games", [], |r| r.get::<_, i64>(0))
            .map_or(0, |n| n as usize);
        (n, admin::list_folders(&db))
    };
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "games": game_count,
        "cores": cores.len(),
        "roms_dirs": roms_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()
    }))
    .into_response()
}

#[derive(Serialize)]
struct CoreInfo {
    id: String,
    url: String,
    size: u64,
}

async fn api_cores(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let list: Vec<CoreInfo> = scan::scan_wasm_cores(&state.cores_dir)
        .into_iter()
        .map(|(id, _, size)| CoreInfo { url: format!("/api/cores/{id}"), id, size })
        .collect();
    Json(list).into_response()
}

fn file_etag(path: &Path, size: u64) -> String {
    let mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    format!("\"{size:x}-{mtime:x}\"")
}

fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| raw.split(',').any(|p| p.trim() == etag || p.trim() == "*"))
}

fn dir_size(dir: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else { return (0, 0) };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let (f, b) = dir_size(&p);
            files += f;
            bytes += b;
        } else if let Ok(m) = entry.metadata() {
            files += 1;
            bytes += m.len();
        }
    }
    (files, bytes)
}

async fn api_core_wasm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let found = scan::scan_wasm_cores(&state.cores_dir)
        .into_iter()
        .find(|(cid, _, _)| cid == &id);
    let Some((_, path, size)) = found else {
        return (StatusCode::NOT_FOUND, "core not found").into_response();
    };
    let etag = file_etag(&path, size);
    if if_none_match(&headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, v);
        }
        return with_isolation_headers(resp);
    }
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return (StatusCode::NOT_FOUND, "core unreadable").into_response();
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/wasm"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=604800"));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(len) = HeaderValue::from_str(&size.to_string()) {
        h.insert(header::CONTENT_LENGTH, len);
    }
    with_isolation_headers(resp)
}

async fn api_games(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let cores = core_ids(&state.cores_dir);
    let games = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        scan::list_games(&db, &cores)
    };
    match games {
        Ok(mut list) => {
            let roms_dirs = {
                let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                admin::enrich_play_history(&db, &ident.profile_id, &mut list);
                admin::list_folders(&db)
            };
            admin::enrich_from_meta_db(&state.data_dir, &mut list);
            enrich_from_catalogs(&roms_dirs, &mut list);
            Json(list).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_game_meta(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let game = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        scan::list_games(&db, &cores).ok().and_then(|l| l.into_iter().find(|g| g.id == id))
    };
    let Some(g) = game else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "game not found" })))
            .into_response();
    };
    let records = admin::load_game_meta_records(&state.data_dir, &g.system, &g.meta_id);
    Json(serde_json::json!({
        "id": g.id,
        "meta_id": g.meta_id,
        "system": g.system,
        "title": g.title,
        "records": records,
    }))
    .into_response()
}

async fn api_record_play(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let (plays, last_played) = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::record_play(&db, &ident.profile_id, &id, now_secs())
    };
    Json(serde_json::json!({ "ok": true, "plays": plays, "played": last_played })).into_response()
}

async fn api_cache_manifest(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let (core_files, core_bytes) = dir_size(&state.cores_dir);
    let (art_files, art_bytes) = dir_size(&state.art_dir);
    let (save_files, save_bytes) = dir_size(&state.saves_dir);
    let games = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row("SELECT COUNT(*) FROM games", [], |r| r.get::<_, i64>(0)).unwrap_or(0)
    };
    let meta_db_bytes = std::fs::metadata(state.data_dir.join("library.sqlite"))
        .map_or(0, |m| m.len());
    Json(serde_json::json!({
        "cores": { "files": core_files, "bytes": core_bytes },
        "art": { "files": art_files, "bytes": art_bytes },
        "saves": { "files": save_files, "bytes": save_bytes },
        "meta_db_bytes": meta_db_bytes,
        "games": games,
    }))
    .into_response()
}

async fn api_rescan(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let result = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let roms_dirs = admin::list_folders(&db);
        scan::rescan_into_db(&db, &roms_dirs, &cores)
    };
    match result {
        Ok(count) => Json(serde_json::json!({ "ok": true, "games": count })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

const MAX_RANGE_CHUNK: u64 = 16 * 1024 * 1024;

fn parse_byte_range(raw: &str, total: u64) -> Option<(u64, u64)> {
    let spec = raw.strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    let end: u64 = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    if start > end || start >= total {
        return None;
    }
    let clamped_end = end.min(start.saturating_add(MAX_RANGE_CHUNK - 1));
    Some((start, clamped_end))
}

async fn api_game_rom(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let entry = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        scan::game_path(&db, &id)
    };
    let Some((path, size)) = entry else {
        return (StatusCode::NOT_FOUND, "game not found").into_response();
    };
    let etag = file_etag(&path, size);
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    if range_hdr.is_none() && if_none_match(&headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, v);
        }
        return with_isolation_headers(resp);
    }
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return (StatusCode::NOT_FOUND, "game file missing").into_response();
    };
    if let Some(raw_range) = range_hdr {
        let Some((start, end)) = parse_byte_range(raw_range, size) else {
            let mut resp = (StatusCode::RANGE_NOT_SATISFIABLE, "invalid range").into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                resp.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return resp;
        };
        let len = end - start + 1;
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, "seek failed").into_response();
        }
        let mut buf = vec![0u8; len as usize];
        if file.read_exact(&mut buf).await.is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
        }
        let mut resp = (StatusCode::PARTIAL_CONTENT, buf).into_response();
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            h.insert(header::CONTENT_LENGTH, v);
        }
        return with_isolation_headers(resp);
    }

    let mut buf = Vec::with_capacity(size as usize);
    if file.read_to_end(&mut buf).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
    }
    let mut resp = (StatusCode::OK, buf).into_response();
    let h = resp.headers_mut();
    let etag = file_etag(&path, size);
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=604800"));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&size.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    with_isolation_headers(resp)
}

#[derive(Deserialize)]
struct SaveQuery {
    kind: Option<String>,
    note: Option<String>,
}

async fn api_list_saves(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::list_versions(&db, &ident.profile_id, &id)
    };
    match res {
        Ok(list) => Json(list).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_save_latest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<SaveQuery>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let kind = q.kind.as_deref().unwrap_or("battery");
    let found = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::read_latest(&db, &state.saves_dir, &ident.profile_id, &id, kind)
    };
    let Some((meta, bytes)) = found else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(v) = HeaderValue::from_str(&meta.id.to_string()) {
        h.insert(header::HeaderName::from_static("x-save-version"), v);
    }
    resp
}

async fn api_save_version(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((id, version_id)): AxumPath<(String, i64)>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let found = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::read_version(&db, &state.saves_dir, &ident.profile_id, &id, version_id)
    };
    let Some((_, bytes)) = found else {
        return (StatusCode::NOT_FOUND, "save version not found").into_response();
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    resp
}

async fn api_upload_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<SaveQuery>,
    body: Bytes,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let kind = q.kind.as_deref().unwrap_or("battery");
    let note = q.note.as_deref().unwrap_or("");
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::store_version(&db, &state.saves_dir, &ident.profile_id, &id, kind, note, &body, now_secs())
    };
    match res {
        Ok(ver) => (StatusCode::CREATED, Json(ver)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_delete_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((id, version_id)): AxumPath<(String, i64)>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let ok = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::delete_version(&db, &state.saves_dir, &ident.profile_id, &id, version_id)
    };
    if ok {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "not found" }))).into_response()
    }
}

fn safe_join(base: &Path, req_path: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for comp in Path::new(req_path).components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

async fn api_server_info(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let cores = scan::scan_wasm_cores(&state.cores_dir).len();
    let now = now_secs();
    let (games, folders, keys, profiles) = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = db.query_row("SELECT COUNT(*) FROM games", [], |r| r.get::<_, i64>(0))
            .map_or(0, |n| n as usize);
        let folders = if ident.is_admin { admin::list_folders(&db) } else { Vec::new() };
        let keys = if ident.is_admin { admin::list_keys(&db, now) } else { Vec::new() };
        let profiles = admin::list_profiles(&db);
        (n, folders, keys, profiles)
    };
    let creds = frontend::meta::creds::Credentials::read(&state.data_dir);
    let scrape_status = state.scrape_status.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "public_url": public_url_for(&headers),
        "current_profile": ident.profile_id,
        "current_profile_name": ident.profile_name,
        "is_admin": ident.is_admin,
        "games": games,
        "cores": cores,
        "folders": folders.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "profiles": profiles,
        "keys": keys,
        "has_igdb": !creds.igdb_client_id.is_empty() && !creds.igdb_client_secret.is_empty(),
        "has_sgdb": !creds.steamgriddb_api_key.is_empty(),
        "scrape_status": scrape_status,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ProfileCreateReq {
    name: String,
}

#[derive(Deserialize)]
struct ProfileSwitchReq {
    id: String,
}

async fn api_server_list_profiles(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Json(admin::list_profiles(&db)).into_response()
}

async fn api_server_create_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ProfileCreateReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::create_profile(&db, &req.name, now_secs())
    };
    match res {
        Ok(p) => (StatusCode::CREATED, Json(p)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn api_server_delete_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let ok = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::delete_profile(&db, &id)
    };
    Json(serde_json::json!({ "ok": ok })).into_response()
}

async fn api_server_switch_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ProfileSwitchReq>,
) -> Response {
    let ident = match check_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some((name, _)) = admin::profile_role(&db, &req.id) else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "profile not found" })))
            .into_response();
    };
    if let Some(tok) = ident.session_token {
        let ok = auth::switch_session_profile(&db, &tok, &req.id);
        return Json(serde_json::json!({ "ok": ok, "profile_id": req.id, "name": name })).into_response();
    }
    Json(serde_json::json!({ "ok": false, "error": "profile switching requires a browser session" }))
        .into_response()
}

#[derive(Deserialize)]
struct FolderReq {
    path: String,
}

async fn api_server_add_folder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FolderReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::add_folder(&db, &req.path, now_secs()).and_then(|p| {
            let dirs = admin::list_folders(&db);
            let count = scan::rescan_into_db(&db, &dirs, &cores)?;
            Ok((p, count))
        })
    };
    match res {
        Ok((path, games)) => Json(serde_json::json!({ "ok": true, "path": path.display().to_string(), "games": games })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn api_server_remove_folder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FolderReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let (ok, games) = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ok = admin::remove_folder(&db, &req.path);
        let dirs = admin::list_folders(&db);
        let count = scan::rescan_into_db(&db, &dirs, &cores).unwrap_or(0);
        (ok, count)
    };
    Json(serde_json::json!({ "ok": ok, "games": games })).into_response()
}

#[derive(Deserialize)]
struct CreateKeyReq {
    name: String,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    expires_days: Option<i64>,
}

async fn api_server_create_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateKeyReq>,
) -> Response {
    let ident = match check_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let target_profile = req.profile_id.unwrap_or(ident.profile_id);
    let client = req.client.unwrap_or_default();
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::create_key(&db, &req.name, &target_profile, &client, req.expires_days, now_secs())
    };
    let public_url = public_url_for(&headers);
    match res {
        Ok((info, key)) => {
            let pairing_string = frontend::qr::build_sealskin_pairing(&key, &public_url);
            let browser_url = frontend::qr::build_browser_link(&public_url, &key);
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "info": info,
                    "key": key,
                    "pairing_string": pairing_string,
                    "browser_url": browser_url,
                    "public_url": public_url,
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn api_server_revoke_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let ok = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::revoke_key(&db, &id)
    };
    Json(serde_json::json!({ "ok": ok })).into_response()
}

#[derive(Deserialize)]
struct CredsReq {
    igdb_id: Option<String>,
    igdb_secret: Option<String>,
    sgdb_key: Option<String>,
}

async fn api_meta_creds(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CredsReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let mut creds = frontend::meta::creds::Credentials::read(&state.data_dir);
    if let Some(v) = req.igdb_id {
        creds.igdb_client_id = v.trim().to_owned();
    }
    if let Some(v) = req.igdb_secret {
        creds.igdb_client_secret = v.trim().to_owned();
    }
    if let Some(v) = req.sgdb_key {
        creds.steamgriddb_api_key = v.trim().to_owned();
    }
    if let Err(e) = creds.write(&state.data_dir) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }
    if let Some(meta) = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
        meta.reload_credentials();
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct ScrapeReq {
    system: Option<String>,
    #[serde(default)]
    missing_only: Option<bool>,
}

async fn api_meta_scrape(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ScrapeReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let (games, saved_settings_text) = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let txt: String = db
            .query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get(0))
            .unwrap_or_default();
        (scan::list_games(&db, &cores).unwrap_or_default(), txt)
    };
    let parsed_settings = frontend::settings::Settings::parse(&saved_settings_text);
    let provider = parsed_settings.provider;
    let sgdb_opts = parsed_settings.sgdb_options();

    let mut hashed_count = 0usize;
    let meta_games: Vec<frontend::meta::Game> = games
        .into_iter()
        .filter(|g| req.system.as_deref().is_none_or(|s| s.eq_ignore_ascii_case(&g.system)))
        .filter_map(|g| {
            let sys_idx = frontend::system(&g.system)?;
            let identity = g
                .identity_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<frontend::identify::Identity>(s).ok())
                .unwrap_or_else(|| frontend::identify::Identity {
                    id: g.meta_id.clone(),
                    ..Default::default()
                });
            if identity.file.is_some() || identity.data.is_some() || identity.serial.is_some() {
                hashed_count += 1;
            }
            Some(frontend::meta::Game {
                versions: vec![frontend::meta::Version {
                    system: sys_idx,
                    name: g.title,
                    tags: g.tags,
                    identity,
                    title: None,
                    disc: matches!(g.system.as_str(), "psx" | "ps2" | "xbox" | "segacd"),
                }],
            })
        })
        .collect();
    let count = meta_games.len();
    eprintln!(
        "emuserver: scraping {count} games ({hashed_count} with full ROM hashes) via {}",
        provider.name()
    );
    let missing_only = req.missing_only.unwrap_or(true);
    {
        let mut guard = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(meta) = guard.as_mut() {
            meta.set_sgdb_options(sgdb_opts);
            let label = req.system.clone().unwrap_or_else(|| "All Systems".into());
            meta.scrape(meta_games, provider, missing_only, label);
        } else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "ok": false, "error": "metadata worker unavailable" })),
            )
                .into_response();
        }
    }
    *state.scrape_status.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(format!("Queued {count} games ({hashed_count} hashed) via {}...", provider.name()));
    Json(serde_json::json!({
        "ok": true,
        "queued": count,
        "hashed": hashed_count,
        "provider": provider.name(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct TestIgdbReq {
    client_id: String,
    client_secret: String,
}

#[derive(Deserialize)]
struct TestSgdbReq {
    api_key: String,
}

async fn api_meta_test_igdb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<TestIgdbReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    {
        let mut guard = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(meta) = guard.as_mut() else {
            return Json(serde_json::json!({ "ok": false, "message": "Metadata worker unavailable" }))
                .into_response();
        };
        meta.test_igdb(req.client_id, req.client_secret);
    }
    for _ in 0..120 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let res = {
            let mut guard = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_mut().and_then(|m| m.take_igdb_test())
        };
        if let Some(outcome) = res {
            return match outcome {
                Ok(msg) => Json(serde_json::json!({ "ok": true, "message": msg })).into_response(),
                Err(msg) => Json(serde_json::json!({ "ok": false, "message": msg })).into_response(),
            };
        }
    }
    Json(serde_json::json!({ "ok": false, "message": "Timed out testing IGDB credentials" }))
        .into_response()
}

async fn api_meta_test_sgdb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<TestSgdbReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    {
        let mut guard = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(meta) = guard.as_mut() else {
            return Json(serde_json::json!({ "ok": false, "message": "Metadata worker unavailable" }))
                .into_response();
        };
        meta.test_steamgriddb(req.api_key);
    }
    for _ in 0..120 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let res = {
            let mut guard = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_mut().and_then(|m| m.take_sgdb_test())
        };
        if let Some(outcome) = res {
            return match outcome {
                Ok(msg) => Json(serde_json::json!({ "ok": true, "message": msg })).into_response(),
                Err(msg) => Json(serde_json::json!({ "ok": false, "message": msg })).into_response(),
            };
        }
    }
    Json(serde_json::json!({ "ok": false, "message": "Timed out testing SteamGridDB API key" }))
        .into_response()
}

async fn api_meta_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let (status, today, limit) = {
        let mut guard = state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(meta) = guard.as_mut() {
            let _ = meta.take_found();
            let p = meta.progress().map(|p| {
                serde_json::json!({
                    "active": p.active,
                    "done": p.done,
                    "total": p.total,
                    "matched": p.matched,
                    "missed": p.missed,
                    "label": p.label,
                    "now": p.now,
                    "note": p.note,
                })
            });
            if let Some(prog) = meta.progress() {
                *state.scrape_status.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    if prog.active {
                        Some(format!("Scraping {}/{}: {}", prog.done, prog.total, prog.now))
                    } else if let Some(note) = &prog.note {
                        Some(note.clone())
                    } else {
                        Some(format!("Done: {} matched of {}", prog.matched, prog.total))
                    };
            }
            (p, meta.regvault_today(), meta.regvault_limit())
        } else {
            (None, 0, 1000)
        }
    };
    Json(serde_json::json!({
        "progress": status,
        "regvault_today": today,
        "regvault_limit": limit,
    }))
    .into_response()
}

fn hotkeys_kv_key(profile_id: &str) -> String {
    if profile_id == "admin" || profile_id.is_empty() {
        "hotkeys".into()
    } else {
        format!("hotkeys:{profile_id}")
    }
}

async fn api_get_hotkeys(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let kv_key = hotkeys_kv_key(&ident.profile_id);
    let text: String = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row("SELECT value FROM kv WHERE key = ?1", rusqlite::params![kv_key], |r| r.get(0))
            .unwrap_or_default()
    };
    Json(serde_json::json!({ "text": text })).into_response()
}

async fn api_put_hotkeys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SettingsReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let kv_key = hotkeys_kv_key(&ident.profile_id);
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = db.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        rusqlite::params![kv_key, req.text],
    );
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_get_settings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let kv_key = settings_kv_key(&ident.profile_id);
    let text: String = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row("SELECT value FROM kv WHERE key = ?1", rusqlite::params![kv_key], |r| r.get(0))
            .unwrap_or_default()
    };
    Json(serde_json::json!({ "text": text })).into_response()
}

#[derive(Deserialize)]
struct SettingsReq {
    text: String,
}

async fn api_put_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SettingsReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let kv_key = settings_kv_key(&ident.profile_id);
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = db.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        rusqlite::params![kv_key, req.text],
    );
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_get_core_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(emulator_id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let Some(kv_key) = core_settings_kv_key(&ident.profile_id, &emulator_id) else {
        return (StatusCode::BAD_REQUEST, "invalid emulator id").into_response();
    };
    let raw: String = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row("SELECT value FROM kv WHERE key = ?1", rusqlite::params![kv_key], |r| r.get(0))
            .unwrap_or_else(|_| "{}".into())
    };
    let values: serde_json::Value =
        serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}));
    Json(serde_json::json!({ "emulator_id": emulator_id, "values": values })).into_response()
}

#[derive(Deserialize)]
struct CoreSettingsReq {
    values: serde_json::Value,
}

async fn api_put_core_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(emulator_id): AxumPath<String>,
    Json(req): Json<CoreSettingsReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let Some(kv_key) = core_settings_kv_key(&ident.profile_id, &emulator_id) else {
        return (StatusCode::BAD_REQUEST, "invalid emulator id").into_response();
    };
    if !req.values.is_object() {
        return (StatusCode::BAD_REQUEST, "values must be a JSON object").into_response();
    }
    let raw = serde_json::to_string(&req.values).unwrap_or_else(|_| "{}".into());
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = db.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        rusqlite::params![kv_key, raw],
    );
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_stream_capabilities(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let wasm = core_ids(&state.cores_dir);
    let caps = state.stream_mgr.capabilities(
        state.native_cores_dir.as_deref(),
        &wasm,
        state.has_ice_servers,
    );
    Json(caps).into_response()
}

async fn api_stream_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let sessions = state.stream_mgr.list_sessions(&ident.profile_id, ident.is_admin, now_secs());
    Json(sessions).into_response()
}

async fn api_stream_create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<stream::CreateStreamReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let emu_id: Option<String> = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row(
            "SELECT emulator_id FROM games WHERE id = ?1",
            rusqlite::params![req.game_id],
            |r| r.get(0),
        )
        .ok()
    };
    let Some(emulator_id) = emu_id else {
        return (StatusCode::NOT_FOUND, "game not found").into_response();
    };
    let session = state.stream_mgr.create_session(
        &ident.profile_id,
        &req.game_id,
        &emulator_id,
        &req,
        now_secs(),
    );
    (StatusCode::CREATED, Json(session)).into_response()
}

async fn api_stream_close(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    match state.stream_mgr.close_session(&id, &ident.profile_id, ident.is_admin) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "session not found").into_response(),
        Err(()) => (StatusCode::FORBIDDEN, "session belongs to another profile").into_response(),
    }
}

async fn api_art(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let mut dynamic_dirs: Vec<PathBuf> = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::list_folders(&db)
            .into_iter()
            .filter_map(|p| p.parent().map(|par| par.join("art")))
            .filter(|p| p.is_dir())
            .collect()
    };
    dynamic_dirs.extend(state.extra_art_dirs.iter().cloned());
    let mut found = None;
    for dir in std::iter::once(&state.art_dir).chain(dynamic_dirs.iter()) {
        if let Some(path) = safe_join(dir, &key)
            && path.is_file()
        {
            found = Some(path);
            break;
        }
    }
    let Some(path) = found else {
        return (StatusCode::NOT_FOUND, "art not found").into_response();
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return (StatusCode::NOT_FOUND, "art not found").into_response();
    };
    let etag = file_etag(&path, bytes.len() as u64);
    if if_none_match(&headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, v);
        }
        return with_isolation_headers(resp);
    }
    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime_for(&path)));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=604800"));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    with_isolation_headers(resp)
}

async fn serve_index(State(state): State<Arc<AppState>>) -> Response {
    serve_web_file(&state.web_dir, "index.html").await
}

async fn serve_static(
    State(state): State<Arc<AppState>>,
    AxumPath(path): AxumPath<String>,
) -> Response {
    serve_web_file(&state.web_dir, &path).await
}

async fn serve_web_file(web_dir: &Path, req_path: &str) -> Response {
    let target = if req_path.is_empty() { "index.html" } else { req_path };
    let Some(path) = safe_join(web_dir, target) else {
        return (StatusCode::BAD_REQUEST, "invalid path").into_response();
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime_for(&path)));
    with_isolation_headers(resp)
}

fn env_path(name: &str, default: &str) -> PathBuf {
    std::env::var_os(name).map_or_else(|| PathBuf::from(default), PathBuf::from)
}

fn parse_roms_dirs() -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("EMUSERVER_ROMS_DIR") {
        let dirs: Vec<PathBuf> = raw
            .split(':')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        if !dirs.is_empty() {
            return dirs;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return vec![PathBuf::from(home).join("Roms")];
    }
    vec![PathBuf::from("./roms")]
}

#[tokio::main]
async fn main() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
    let bind: SocketAddr = std::env::var("EMUSERVER_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .expect("invalid EMUSERVER_BIND");
    let data_dir = env_path("EMUSERVER_DATA_DIR", "./data");
    let cores_dir = env_path("EMUSERVER_CORES_DIR", "./cores");
    let native_cores_dir = std::env::var_os("EMUSERVER_NATIVE_CORES_DIR").map(PathBuf::from);
    let has_ice_servers = std::env::var("EMUSERVER_ICE_SERVERS").is_ok_and(|s| !s.trim().is_empty());
    let web_dir = env_path("EMUSERVER_WEB_DIR", "./web");
    let roms_dirs = parse_roms_dirs();

    let (root_key, created) =
        auth::load_or_create_root_key(&data_dir).expect("root key initialization failed");
    let root_key_hash = auth::sha256_hex(root_key.as_bytes());
    let saves_dir = data_dir.join("saves");
    let art_dir = data_dir.join("pictures");
    let _ = std::fs::create_dir_all(&saves_dir);
    let _ = std::fs::create_dir_all(&art_dir);
    let mut extra_art_dirs = Vec::new();
    if let Some(env_art) = std::env::var_os("EMUSERVER_ART_DIR") {
        extra_art_dirs.push(PathBuf::from(env_art));
    }

    let db_path = data_dir.join("emuserver.sqlite");
    let conn = init_db(&db_path).expect("database initialization failed");
    admin::init_tables(&conn, now_secs()).expect("admin table initialization failed");
    admin::seed_folders_if_empty(&conn, &roms_dirs, now_secs());
    let active_roms_dirs = admin::list_folders(&conn);
    for root in &active_roms_dirs {
        if let Some(parent) = root.parent() {
            let sibling_art = parent.join("art");
            if sibling_art.is_dir() {
                extra_art_dirs.push(sibling_art);
            }
        }
    }
    let available = core_ids(&cores_dir);
    let game_count = scan::rescan_into_db(&conn, &active_roms_dirs, &available).unwrap_or(0);
    let meta = frontend::meta::Meta::open(&data_dir, &data_dir.join("library.sqlite"), true).ok();

    eprintln!("emuserver {}", env!("CARGO_PKG_VERSION"));
    eprintln!("  bind:      http://{bind}");
    eprintln!("  data dir:  {}", data_dir.display());
    eprintln!("  cores dir: {} ({} wasm cores)", cores_dir.display(), available.len());
    eprintln!("  web dir:   {}", web_dir.display());
    eprintln!(
        "  roms dirs: {} ({} games found, read-only)",
        active_roms_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
        game_count
    );
    if created {
        eprintln!("  root key (generated, saved to {}/root_key): {root_key}", data_dir.display());
    } else {
        eprintln!("  root key:  loaded from {}/root_key", data_dir.display());
    }

    let state = Arc::new(AppState {
        db: Mutex::new(conn),
        root_key_hash,
        data_dir,
        cores_dir,
        saves_dir,
        art_dir,
        extra_art_dirs,
        web_dir,
        native_cores_dir,
        has_ice_servers,
        stream_mgr: stream::StreamManager::new(),
        meta: Mutex::new(meta),
        scrape_status: Mutex::new(None),
    });

    // Background pump draining `frontend::meta::Meta` results even while no browser polls.
    let pump_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut last_logged = String::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let next_msg = {
                let mut guard = pump_state.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(meta) = guard.as_mut() {
                    let _ = meta.take_found();
                    meta.progress().map(|prog| {
                        if prog.active {
                            format!("Scraping {}/{}: {}", prog.done, prog.total, prog.now)
                        } else if let Some(note) = &prog.note {
                            note.clone()
                        } else if prog.unreached > 0 {
                            format!(
                                "Done: {} matched, {} missed, {} unreachable",
                                prog.matched, prog.missed, prog.unreached
                            )
                        } else {
                            format!("Done: {} matched, {} missed", prog.matched, prog.total.saturating_sub(prog.matched))
                        }
                    })
                } else {
                    None
                }
            };
            if let Some(msg) = next_msg {
                if msg != last_logged {
                    eprintln!("emuserver [meta]: {msg}");
                    last_logged = msg.clone();
                }
                *pump_state.scrape_status.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(msg);
            }
        }
    });

    let app = Router::new()
        .route("/api/me", get(api_me))
        .route("/api/auth/login", post(api_login))
        .route("/api/auth/logout", post(api_logout))
        .route("/api/status", get(api_status))
        .route("/api/cache/manifest", get(api_cache_manifest))
        .route("/api/cores", get(api_cores))
        .route("/api/cores/{id}", get(api_core_wasm))
        .route("/api/games", get(api_games))
        .route("/api/games/{id}/meta", get(api_game_meta))
        .route("/api/games/{id}/rom", get(api_game_rom))
        .route("/api/plays/{id}", post(api_record_play))
        .route("/api/games/{id}/saves", get(api_list_saves).post(api_upload_save))
        .route("/api/games/{id}/saves/latest", get(api_save_latest))
        .route("/api/games/{id}/saves/{version_id}", get(api_save_version).delete(api_delete_save))
        .route("/api/library/rescan", post(api_rescan))
        .route("/api/server/info", get(api_server_info))
        .route("/api/server/profiles", get(api_server_list_profiles).post(api_server_create_profile))
        .route("/api/server/profiles/switch", post(api_server_switch_profile))
        .route("/api/server/profiles/{id}", axum::routing::delete(api_server_delete_profile))
        .route("/api/server/folders", post(api_server_add_folder).delete(api_server_remove_folder))
        .route("/api/server/keys", post(api_server_create_key))
        .route("/api/server/keys/{id}", axum::routing::delete(api_server_revoke_key))
        .route("/api/meta/creds", post(api_meta_creds))
        .route("/api/meta/test-igdb", post(api_meta_test_igdb))
        .route("/api/meta/test-sgdb", post(api_meta_test_sgdb))
        .route("/api/meta/scrape", post(api_meta_scrape))
        .route("/api/meta/status", get(api_meta_status))
        .route("/api/settings", get(api_get_settings).put(api_put_settings))
        .route("/api/core-settings/{emulator_id}", get(api_get_core_settings).put(api_put_core_settings))
        .route("/api/hotkeys", get(api_get_hotkeys).put(api_put_hotkeys))
        .route("/api/stream/capabilities", get(api_stream_capabilities))
        .route("/api/stream/sessions", get(api_stream_list).post(api_stream_create))
        .route("/api/stream/sessions/{id}", axum::routing::delete(api_stream_close))
        .route("/api/art/{*key}", get(api_art))
        .route("/", get(serve_index))
        .route("/{*path}", get(serve_static))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(bind).await.expect("failed to bind");
    axum::serve(listener, app).await.expect("server error");
}

#[cfg(test)]
mod range_tests {
    use super::*;

    #[test]
    fn parse_byte_range_handles_bounds_suffix_zero_and_chunk_cap() {
        assert_eq!(parse_byte_range("bytes=0-3", 10), Some((0, 3)));
        assert_eq!(parse_byte_range("bytes=5-", 10), Some((5, 9)));
        assert_eq!(parse_byte_range("bytes=-4", 10), Some((6, 9)));
        assert_eq!(parse_byte_range("bytes=-0", 10), None);
        assert_eq!(parse_byte_range("bytes=10-12", 10), None);
        assert_eq!(parse_byte_range("bytes=5-2", 10), None);
        assert_eq!(parse_byte_range("bytes=0-1", 0), None);
        // Huge open-ended range on a 4 GiB disc caps safely at MAX_RANGE_CHUNK.
        let four_gib = 4 * 1024 * 1024 * 1024;
        assert_eq!(
            parse_byte_range("bytes=0-", four_gib),
            Some((0, MAX_RANGE_CHUNK - 1))
        );
    }
}
