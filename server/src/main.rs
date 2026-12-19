//! `emuserver`: self-hosted server for emuforge games, wasm cores, versioned saves, and the
//! browser-compiled emuforge frontend.

mod auth;
mod saves;
mod scan;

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

struct AppState {
    db: Mutex<Connection>,
    root_key_hash: String,
    roms_dirs: Vec<PathBuf>,
    cores_dir: PathBuf,
    saves_dir: PathBuf,
    art_dir: PathBuf,
    extra_art_dirs: Vec<PathBuf>,
    web_dir: PathBuf,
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
            by_key.insert((g.system.to_ascii_lowercase(), fname), g);
        }
    }
    for game in games.iter_mut() {
        let key = (game.system.to_ascii_lowercase(), game.filename.to_ascii_lowercase());
        if let Some(cat) = by_key.get(&key) {
            if let Some(t) = &cat.title {
                game.title = t.clone();
            }
            game.description = cat.description.clone();
            game.year = cat.year.map(|y| y.to_string());
            game.developer = cat.developer.clone();
            if !cat.genres.is_empty() {
                game.genre = Some(cat.genres.join(", "));
            }
            game.box_art = cat.cover.as_deref().map(|p| p.trim_start_matches("art/").to_owned());
            game.hero = cat.hero.as_deref().map(|p| p.trim_start_matches("art/").to_owned());
            game.logo = cat.logo.as_deref().map(|p| p.trim_start_matches("art/").to_owned());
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

fn check_auth(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if auth::is_authorized(&db, &state.root_key_hash, headers, now_secs()) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "unauthorized" })))
            .into_response())
    }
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
    let ok = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        auth::is_authorized(&db, &state.root_key_hash, &headers, now_secs())
    };
    Json(serde_json::json!({
        "authenticated": ok,
        "user": if ok { Some("admin") } else { None::<&str> }
    }))
    .into_response()
}

async fn api_login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LoginReq>,
) -> Response {
    let candidate_hash = auth::sha256_hex(req.key.trim().as_bytes());
    if !auth::constant_time_eq(candidate_hash.as_bytes(), state.root_key_hash.as_bytes()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "invalid key" })))
            .into_response();
    }
    let token = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match auth::create_session(&db, now_secs()) {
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
    let mut resp = Json(serde_json::json!({ "ok": true, "user": "admin" })).into_response();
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
    let game_count: usize = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row("SELECT COUNT(*) FROM games", [], |r| r.get::<_, i64>(0))
            .map_or(0, |n| n as usize)
    };
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "games": game_count,
        "cores": cores.len(),
        "roms_dirs": state.roms_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()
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
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return (StatusCode::NOT_FOUND, "core unreadable").into_response();
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/wasm"));
    if let Ok(len) = HeaderValue::from_str(&size.to_string()) {
        h.insert(header::CONTENT_LENGTH, len);
    }
    with_isolation_headers(resp)
}

async fn api_games(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let games = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        scan::list_games(&db, &cores)
    };
    match games {
        Ok(mut list) => {
            enrich_from_catalogs(&state.roms_dirs, &mut list);
            Json(list).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_rescan(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let cores = core_ids(&state.cores_dir);
    let result = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        scan::rescan_into_db(&db, &state.roms_dirs, &cores)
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

fn parse_byte_range(raw: &str, total: u64) -> Option<(u64, u64)> {
    let spec = raw.strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    let end: u64 = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end && start < total).then_some((start, end))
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
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return (StatusCode::NOT_FOUND, "game file missing").into_response();
    };
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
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
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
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
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::list_versions(&db, &id)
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
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let kind = q.kind.as_deref().unwrap_or("battery");
    let found = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::read_latest(&db, &state.saves_dir, &id, kind)
    };
    let Some((meta, bytes)) = found else {
        return (StatusCode::NOT_FOUND, "no save found").into_response();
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
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let found = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::read_version(&db, &state.saves_dir, &id, version_id)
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
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let kind = q.kind.as_deref().unwrap_or("battery");
    let note = q.note.as_deref().unwrap_or("");
    let res = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::store_version(&db, &state.saves_dir, &id, kind, note, &body, now_secs())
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
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let ok = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves::delete_version(&db, &state.saves_dir, &id, version_id)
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

async fn api_get_settings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let text: String = {
        let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get(0))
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
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let db = state.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = db.execute(
        "INSERT INTO kv (key, value) VALUES ('settings', ?1)
         ON CONFLICT(key) DO UPDATE SET value = ?1",
        rusqlite::params![req.text],
    );
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_art(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let mut found = None;
    for dir in std::iter::once(&state.art_dir).chain(state.extra_art_dirs.iter()) {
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
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime_for(&path)));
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
    let bind: SocketAddr = std::env::var("EMUSERVER_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .expect("invalid EMUSERVER_BIND");
    let data_dir = env_path("EMUSERVER_DATA_DIR", "./data");
    let cores_dir = env_path("EMUSERVER_CORES_DIR", "./cores");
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
    for root in &roms_dirs {
        if let Some(parent) = root.parent() {
            let sibling_art = parent.join("art");
            if sibling_art.is_dir() {
                extra_art_dirs.push(sibling_art);
            }
        }
    }

    let db_path = data_dir.join("emuserver.sqlite");
    let conn = init_db(&db_path).expect("database initialization failed");
    let available = core_ids(&cores_dir);
    let game_count = scan::rescan_into_db(&conn, &roms_dirs, &available).unwrap_or(0);

    eprintln!("emuserver {}", env!("CARGO_PKG_VERSION"));
    eprintln!("  bind:      http://{bind}");
    eprintln!("  data dir:  {}", data_dir.display());
    eprintln!("  cores dir: {} ({} wasm cores)", cores_dir.display(), available.len());
    eprintln!("  web dir:   {}", web_dir.display());
    eprintln!(
        "  roms dirs: {} ({} games found, read-only)",
        roms_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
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
        roms_dirs,
        cores_dir,
        saves_dir,
        art_dir,
        extra_art_dirs,
        web_dir,
    });

    let app = Router::new()
        .route("/api/me", get(api_me))
        .route("/api/auth/login", post(api_login))
        .route("/api/auth/logout", post(api_logout))
        .route("/api/status", get(api_status))
        .route("/api/cores", get(api_cores))
        .route("/api/cores/{id}", get(api_core_wasm))
        .route("/api/games", get(api_games))
        .route("/api/games/{id}/rom", get(api_game_rom))
        .route("/api/games/{id}/saves", get(api_list_saves).post(api_upload_save))
        .route("/api/games/{id}/saves/latest", get(api_save_latest))
        .route("/api/games/{id}/saves/{version_id}", get(api_save_version).delete(api_delete_save))
        .route("/api/library/rescan", post(api_rescan))
        .route("/api/settings", get(api_get_settings).put(api_put_settings))
        .route("/api/art/{*key}", get(api_art))
        .route("/", get(serve_index))
        .route("/{*path}", get(serve_static))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(bind).await.expect("failed to bind");
    axum::serve(listener, app).await.expect("server error");
}
