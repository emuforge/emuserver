//! `emuserver`: self-hosted server for emuforge games, wasm cores, versioned saves, and the
//! browser-compiled emuforge frontend.

mod access;
mod accounts;
mod admin;
mod auth;
mod gate;
mod live;
mod lockout;
mod net;
mod oidc;
mod proxy_auth;
mod rooms;
mod saves;
mod shelf;
mod signin;
mod streams;
mod web;
mod webcores;
mod wt;

use std::collections::HashMap;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use rusqlite::Connection;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use forge_stream::room::{Member, Role};
use frontend::library::{Entry, IdKind};
use frontend::meta::link::{Ask, Audience, Desk};
use frontend::remote::{RemoteGame, SavedGame};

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

/// Its version: a release's, or the commit of another build.
const VERSION: &str = match option_env!("EMUSERVER_BUILD") {
    Some(build) => build,
    None => env!("CARGO_PKG_VERSION"),
};

struct AppState {
    db: Arc<Mutex<Connection>>,
    root_key_hash: String,
    data_dir: PathBuf,
    own_cores_dir: PathBuf,
    web_cores: Arc<webcores::WebCores>,
    native_cores: Option<Arc<frontend::cores::CoreUpdater>>,
    pages: web::Pages,
    saves_dir: PathBuf,
    art_dir: PathBuf,
    web_dir: PathBuf,
    shelf: shelf::Shelf,
    desk: Arc<Desk>,
    live: Arc<live::Live>,
    streams: Arc<streams::Streams>,
    rooms: Arc<rooms::Rooms>,
    wt: Option<Arc<wt::WebTransport>>,
    rate_limiter: Arc<streams::RateLimiter>,
    lockout: lockout::Lockout,
    /// `EMUSERVER_TRUSTED_PROXIES`.
    proxies: net::Proxies,
    /// The sign-in settings of the environment, under what an admin wrote ([`signin::load`]).
    signin_env: signin::Settings,
    oidc: Arc<oidc::Oidc>,
    proxy_check: Arc<proxy_auth::Check>,
}

impl AppState {
    /// Tells each front end the live rooms that its person sees, where they changed.
    fn tell_rooms(&self) {
        self.live.rooms_changed(|who| rooms_for(self, who));
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn kids_keys_for(
    state: &AppState,
    ident: &auth::AuthIdentity,
) -> std::collections::HashSet<String> {
    if ident.role != access::Role::Kids {
        return std::collections::HashSet::new();
    }
    access::kids_key_set(&state.db(), &ident.profile_id)
}

fn check_game_access(
    state: &AppState,
    ident: &auth::AuthIdentity,
    game_id: &str,
) -> Result<Entry, Response> {
    let entry = state
        .shelf
        .list()
        .file(game_id)
        .cloned()
        .ok_or_else(|| not_found("game not found"))?;
    let kids_keys = kids_keys_for(state, ident);
    if let Err(msg) = ident.permissions.check_game(game_id, &entry, &kids_keys) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response());
    }
    Ok(entry)
}

fn save_key_allowed(
    state: &AppState,
    ident: &auth::AuthIdentity,
    save_key: &str,
    kids_keys: &std::collections::HashSet<String>,
) -> bool {
    let system = save_key.split('-').next().unwrap_or_default();
    if !ident.permissions.allows_system(system) {
        return false;
    }
    if ident.role != access::Role::Kids {
        return true;
    }
    let list = state.shelf.list();
    if save_key.contains("-card") {
        return list.games.iter().any(|(id, entry)| {
            frontend::SYSTEMS[entry.system].folder == system
                && ident.permissions.check_game(id, entry, kids_keys).is_ok()
        });
    }
    list.games.iter().any(|(id, entry)| {
        shelf::save_key(id, entry) == save_key
            && ident.permissions.check_game(id, entry, kids_keys).is_ok()
    })
}

fn check_save_id_access(
    state: &AppState,
    ident: &auth::AuthIdentity,
    save_id: i64,
) -> Result<(), Response> {
    let meta = saves::meta(&state.db(), &ident.profile_id, save_id);
    let Some((game_key, kind)) = meta else {
        return Ok(());
    };
    if kind == "state" && !ident.permissions.can_use_save_states() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response());
    }
    let kids_keys = kids_keys_for(state, ident);
    if !save_key_allowed(state, ident, &game_key, &kids_keys) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save not permitted for this key" })),
        )
            .into_response());
    }
    Ok(())
}

fn rooms_for(state: &AppState, who: &auth::AuthIdentity) -> Vec<rooms::Listed> {
    let mut rooms = state.rooms.seen_by(who);
    if who.permissions.allowed_systems.is_none() && who.role != access::Role::Kids {
        return rooms;
    }
    let list = state.shelf.list();
    let kids_keys = kids_keys_for(state, who);
    rooms.retain(|room| {
        if room.yours == Some(Role::Host) {
            return true;
        }
        if !who.permissions.allows_system(&room.system) {
            return false;
        }
        if who.role == access::Role::Kids {
            return list.file(&room.game_id).is_some_and(|entry| {
                who.permissions
                    .check_game(&room.game_id, entry, &kids_keys)
                    .is_ok()
            });
        }
        true
    });
    rooms
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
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
         );
         CREATE TABLE IF NOT EXISTS files (
             profile TEXT NOT NULL,
             name TEXT NOT NULL,
             text TEXT NOT NULL,
             PRIMARY KEY (profile, name)
         );",
    )
    .map_err(|e| format!("init schema: {e}"))?;
    Ok(conn)
}

fn check_auth(state: &AppState, headers: &HeaderMap) -> Result<auth::AuthIdentity, Response> {
    let ident = accounts::identify_any(state, headers).ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response()
    })?;
    match ident.shut_out {
        None => Ok(ident),
        Some(why) => Err(accounts::shut_out_answer(why)),
    }
}

fn check_admin(state: &AppState, headers: &HeaderMap) -> Result<auth::AuthIdentity, Response> {
    let ident = check_auth(state, headers)?;
    if ident.is_admin {
        Ok(ident)
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "admin required" })),
        )
            .into_response())
    }
}

/// Who may make and revoke keys globally: an admin who did not come in with a device key.
fn check_key_admin(state: &AppState, headers: &HeaderMap) -> Result<auth::AuthIdentity, Response> {
    let ident = check_admin(state, headers)?;
    if ident.key_id.is_none() {
        return Ok(ident);
    }
    let error = "A device's key cannot perform this action: sign in with the server key";
    Err((
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": error })),
    )
        .into_response())
}

/// Who may create/list/patch/revoke keys:
/// - Global key-admin (`is_global == true`): admin without a device key (can manage any profile).
/// - Profile key-issuer (`is_global == false`): any profile/key with `can_issue_keys == true`
///   (strictly scoped to its own `profile_id` and capped by its effective permissions).
fn check_key_manager(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(auth::AuthIdentity, bool), Response> {
    let ident = check_auth(state, headers)?;
    let is_global = ident.is_admin && ident.key_id.is_none();
    if is_global || ident.can_issue_keys {
        return Ok((ident, is_global));
    }
    let error = "This key is not permitted to manage keys";
    Err((
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": error })),
    )
        .into_response())
}

/// The address the browser opened: `EMUSERVER_PUBLIC_URL`, or what a trusted proxy forwards, or
/// the request's own ([`net::public_url`]).
fn public_url_for(state: &AppState, headers: &HeaderMap) -> String {
    net::public_url(&state.proxies, headers)
}

fn settings_kv_key(profile_id: &str) -> String {
    if profile_id == "admin" || profile_id.is_empty() {
        "settings".into()
    } else {
        format!("settings:{profile_id}")
    }
}

/// The `.wasm` cores of the cores folder: each one's id, file and size.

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
    h.insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    resp
}

#[derive(Deserialize)]
struct LoginReq {
    key: String,
}

async fn api_me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // The page asks this first: a proxy that signs people in is checked before it is answered.
    accounts::settle_proxy(&state, &headers).await;
    let ident = accounts::identify_any(&state, &headers);
    match ident {
        Some(i) => Json(serde_json::json!({
            "authenticated": i.shut_out.is_none(),
            "user": i.profile_name,
            "profile_id": i.profile_id,
            "is_admin": i.is_admin,
            "role": i.role,
            "can_issue_keys": i.can_issue_keys,
            "key_id": i.key_id,
            "key_name": i.key_name,
            "capabilities": i.capabilities,
            "permissions": i.permissions,
            "via": i.via,
            "shut_out": i.shut_out,
            "message": i.shut_out.map(accounts::shut_out_message),
        }))
        .into_response(),
        None => Json(serde_json::json!({
            "authenticated": false,
            "user": None::<&str>,
            "profile_id": None::<&str>,
            "is_admin": false,
            "role": None::<&str>,
            "can_issue_keys": false,
            "permissions": None::<&access::KeyPermissions>,
        }))
        .into_response(),
    }
}

async fn api_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> Response {
    // By the browser's address, which a client cannot make up: `X-Forwarded-For` counts only from
    // a trusted proxy. Behind one that is not trusted everybody has its address, and a stranger's
    // wrong keys do not keep the right one out.
    let source = net::source(&state.proxies, &headers);
    let shared = net::behind_a_stranger(&state.proxies, &headers);
    let locked = |left: u64| {
        let error = format!("too many wrong keys: try again in {left} seconds");
        let mut answer = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": error, "message": error })),
        )
            .into_response();
        answer
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(left));
        answer
    };
    if !shared && let Some(left) = state.lockout.left(&source) {
        return locked(left);
    }
    let raw = req.key.trim();
    let cleaned = raw.split('@').next().unwrap_or(raw).trim();
    let candidate_hash = auth::sha256_hex(cleaned.as_bytes());
    let root_sign_in = state.signin_env.root_sign_in;
    let (profile_id, profile_name, is_admin, key_id, permissions) = if auth::constant_time_eq(
        candidate_hash.as_bytes(),
        state.root_key_hash.as_bytes(),
    ) {
        if !root_sign_in {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "server_key_disabled",
                    "message": "the server key does not sign in here (EMUSERVER_ROOT_SIGN_IN=false)",
                })),
            )
                .into_response();
        }
        (
            "admin".to_owned(),
            admin::profile_name(&state.db(), "admin"),
            true,
            None,
            access::KeyPermissions::full_admin(),
        )
    } else if cleaned.starts_with("efk_") {
        let Some(ident) = admin::verify_api_key_for_channel(&state.db(), cleaned, now_secs(), true)
        else {
            log::warn!("A device key that is not known, or ended, was refused from {source}");
            let made_up = admin::made_up(&state.db(), cleaned);
            if made_up {
                accounts::count_guess(&state, &headers, cleaned);
            }
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "invalid or expired key", "message": "This key is invalid or has expired." })),
            )
                .into_response();
        };
        if let Some(why) = ident.shut_out {
            return accounts::shut_out_answer(why);
        }
        (
            ident.profile_id,
            ident.profile_name,
            ident.is_admin,
            ident.key_id,
            ident.permissions,
        )
    } else {
        if let Some(left) = state.lockout.left(&source) {
            return locked(left);
        }
        state.lockout.count(&source);
        log::warn!("A wrong key was refused from {source}");
        accounts::count_guess(&state, &headers, cleaned);
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid key", "message": "This key does not sign in here." })),
        )
            .into_response();
    };
    log::info!(
        "{} signed in from {source} with {}",
        net::printable(&profile_name),
        key_id
            .as_deref()
            .map_or_else(|| "the server key".to_owned(), |id| format!("the key {id}")),
    );
    let token = {
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match auth::create_session(&db, &profile_id, is_admin, key_id.as_deref(), now_secs()) {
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
    let capabilities = permissions.capabilities();
    let role = permissions.role;
    let can_issue_keys = key_id.is_none() && is_admin || permissions.can_issue_keys;
    let mut resp = Json(serde_json::json!({
        "ok": true,
        "user": profile_name,
        "profile_id": profile_id,
        "is_admin": is_admin,
        "role": role,
        "can_issue_keys": can_issue_keys,
        "capabilities": capabilities,
        "permissions": permissions,
    }))
    .into_response();
    let secure = net::is_https(&state.proxies, &headers);
    if let Ok(val) =
        HeaderValue::from_str(&auth::session_cookie(&token, auth::SESSION_SECONDS, secure))
    {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn api_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // Where the sign-in came from elsewhere, the page is told where it ends there too.
    let logout_url = accounts::sign_out(&state, &headers);
    if let Some(token) = auth::extract_token(&headers) {
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        auth::delete_session(&db, &token);
    }
    gate::cut(&state);
    let mut resp =
        Json(serde_json::json!({ "ok": true, "logout_url": logout_url })).into_response();
    if let Ok(val) = HeaderValue::from_str(&auth::clear_cookie_header()) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

/// `GET /api/cores`: the cores that play in a browser, and are ready.
async fn api_cores(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let (channels, own) = (state.web_cores.channels(), state.web_cores.own());
    let all = state
        .web_cores
        .list()
        .into_iter()
        .filter(|core| ident.permissions.allows_emulator(&core.id))
        .map(|core| {
            let has_own = own.contains(&core.id);
            let wanted = match channels.get(&core.id) {
                Some(channel) => channel.as_str(),
                None if has_own => webcores::OWN,
                None => "stable",
            };
            let systems: Vec<&str> = frontend::SYSTEMS
                .iter()
                .filter(|s| s.emulator_id() == Some(core.id.as_str()))
                .map(|s| s.folder)
                .collect();
            let mut told = serde_json::to_value(&core).unwrap_or_default();
            told["wanted"] = wanted.into();
            told["own"] = has_own.into();
            told["systems"] = serde_json::json!(systems);
            told
        });
    Json(all.collect::<Vec<_>>()).into_response()
}

/// `PUT /api/cores/{id}/channel`: switches an emulator's browser `.wasm` and/or native streaming
/// `.so` core between `own`, `stable`, and `nightly`.
async fn api_core_channel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(asked): Json<serde_json::Value>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let in_catalog =
        frontend::cores::by_emulator(&id).is_some() || state.web_cores.get(&id).is_some();
    if !in_catalog {
        return (StatusCode::BAD_REQUEST, "no such core or channel").into_response();
    }
    let has_own_web = state.web_cores.own().contains(&id);
    let own_dirs = [state.own_cores_dir.clone()];
    let has_own_native =
        frontend::cores::own_native_cores(&state.data_dir, &own_dirs).contains_key(&id);
    let has_any_own = has_own_web || has_own_native;

    let asked = asked["channel"].as_str().unwrap_or_default();
    let channel = frontend::cores::Channel::parse(asked);
    let known = channel.is_some() || (asked == webcores::OWN && has_any_own);
    if !known {
        return (StatusCode::BAD_REQUEST, "no such core or channel").into_response();
    }
    if channel.is_some() && !state.web_cores.online() {
        return (StatusCode::CONFLICT, "this server does not download cores").into_response();
    }

    state.web_cores.set_channel(&id, channel, has_any_own);
    let channels_bt = state.web_cores.channels();
    let channels_map: HashMap<String, frontend::cores::Channel> =
        channels_bt.iter().map(|(k, &v)| (k.clone(), v)).collect();
    let channels_json = serde_json::to_string(&channels_bt).unwrap_or_default();
    let kept = state.db().execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
        rusqlite::params![CORE_CHANNELS, channels_json],
    );
    if let Err(e) = kept {
        return failed(e.to_string());
    }

    // Apply immediately to native cores too (instant swap for Own / already-on-disk, background
    // download when switching to a hub channel).
    if let Some(updater) = &state.native_cores {
        let updater = Arc::clone(updater);
        let emu_id = id.clone();
        let map = channels_map.clone();
        let _ = tokio::task::spawn_blocking(move || match channel {
            None => {
                let _ = updater.set_channels(map);
            }
            Some(ch) => {
                let _ = updater.set_channels(map);
                updater.switch_channel_or_own_async(emu_id, Some(ch));
            }
        })
        .await;
    } else {
        let data_dir = state.data_dir.clone();
        let own_dir = state.own_cores_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            frontend::cores::reload_from_disk_with_channels(&data_dir, &[own_dir], &channels_map)
        })
        .await;
    }
    state.live.library_changed();
    Json(serde_json::json!({ "ok": true })).into_response()
}

/// `POST /api/cores/refresh`: reconciles browser (`own-cores/`, `web-cores/`) and native
/// (`cores/`, `own-cores/`) cores against disk without contacting the release hub.
async fn api_cores_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let web = state.web_cores.refresh_from_disk().await;
    let channels_bt = state.web_cores.channels();
    let channels_map: HashMap<String, frontend::cores::Channel> =
        channels_bt.iter().map(|(k, &v)| (k.clone(), v)).collect();
    let native_scan = if let Some(updater) = &state.native_cores {
        let updater = Arc::clone(updater);
        tokio::task::spawn_blocking(move || updater.set_channels(channels_map))
            .await
            .unwrap_or_default()
    } else {
        let data_dir = state.data_dir.clone();
        let own_dir = state.own_cores_dir.clone();
        tokio::task::spawn_blocking(move || {
            frontend::cores::reload_from_disk_with_channels(&data_dir, &[own_dir], &channels_map)
        })
        .await
        .unwrap_or_default()
    };
    let native_cores = streams::list_available_native_cores_with_config(
        &state.data_dir,
        &state.own_cores_dir,
        &channels_bt,
    );
    let mut ready_ids: std::collections::BTreeSet<String> =
        state.web_cores.list().into_iter().map(|c| c.id).collect();
    ready_ids.extend(native_cores.iter().cloned());

    let merge = |a: &[String], b: &[String]| -> Vec<String> {
        let mut set: std::collections::BTreeSet<String> = a.iter().cloned().collect();
        set.extend(b.iter().cloned());
        set.into_iter().collect()
    };
    let added = merge(&web.added, &native_scan.added);
    let updated = merge(&web.updated, &native_scan.updated);
    let removed = merge(&web.removed, &native_scan.removed);
    let changed = !added.is_empty() || !updated.is_empty() || !removed.is_empty();
    if changed {
        state.live.library_changed();
    }
    Json(serde_json::json!({
        "ok": true,
        "browser_cores": web.browser_cores,
        "native_cores": native_cores.len(),
        "own_cores": web.own_cores + native_scan.own_count,
        "total_cores": ready_ids.len(),
        "added": added,
        "updated": updated,
        "removed": removed,
        "changed": changed,
    }))
    .into_response()
}

/// `POST /api/cores/check`: reconciles disk and checks the release hub for newer browser and
/// native cores now.
async fn api_cores_check(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    state.shelf.check_cores();
    let check = state.web_cores.check_now().await;
    let channels_bt = state.web_cores.channels();
    let native_cores = streams::list_available_native_cores_with_config(
        &state.data_dir,
        &state.own_cores_dir,
        &channels_bt,
    );
    let mut ready_ids: std::collections::BTreeSet<String> =
        state.web_cores.list().into_iter().map(|c| c.id).collect();
    ready_ids.extend(native_cores.iter().cloned());
    Json(serde_json::json!({
        "ok": true,
        "online": check.online,
        "browser_cores": check.browser_cores,
        "native_cores": native_cores.len(),
        "total_cores": ready_ids.len(),
        "updated": check.updated,
        "error": check.error,
    }))
    .into_response()
}

/// Where the channels of the cores are kept.
const CORE_CHANNELS: &str = "core_channels";

/// The emulators whose core the server is still getting.
async fn api_cores_coming(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    Json(state.web_cores.coming()).into_response()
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

/// `GET /api/cores/{id}?v={version}`: a core, packed. With its version in the address, it is kept for
/// good, as another one has another address.
async fn api_core_wasm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<VersionQuery>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allows_emulator(&id) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "system not permitted for this key" })),
        )
            .into_response();
    }
    let Some((core, path)) = state.web_cores.get(&id) else {
        return not_found("there is no such core");
    };
    let etag = format!("\"{}\"", core.version);
    let cache = if q.v.as_deref() == Some(&core.version) {
        FOR_GOOD
    } else {
        "no-cache"
    };
    if if_none_match(&headers, &etag) {
        return web::not_modified(&etag, cache);
    }
    let Ok(packed) = tokio::fs::read(&path).await else {
        return not_found("the core cannot be read");
    };
    let (body, is_packed) = if web::takes_gzip(&headers) {
        (packed, true)
    } else {
        match tokio::task::spawn_blocking(move || webcores::unpack(&packed)).await {
            Ok(Ok(wasm)) => (wasm, false),
            _ => return failed("the core cannot be unpacked".into()),
        }
    };
    web::answer(body, is_packed, "application/wasm", &etag, cache)
}

/// `GET /api/cores/{id}/gpu.mjs?v={gpu_script}`: optional sidecar WebGPU/WebGL2 renderer module
/// for a browser core.
async fn api_core_gpu_mjs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<VersionQuery>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allows_emulator(&id) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "system not permitted for this key" })),
        )
            .into_response();
    }
    let Some((version, path)) = state.web_cores.get_gpu_script(&id) else {
        return not_found("there is no GPU renderer for this core");
    };
    let etag = format!("\"{version}\"");
    let cache = if q.v.as_deref() == Some(&version) {
        FOR_GOOD
    } else {
        "no-cache"
    };
    if if_none_match(&headers, &etag) {
        return web::not_modified(&etag, cache);
    }
    let Ok(packed) = tokio::fs::read(&path).await else {
        return not_found("the GPU renderer cannot be read");
    };
    let (body, is_packed) = if web::takes_gzip(&headers) {
        (packed, true)
    } else {
        match tokio::task::spawn_blocking(move || webcores::unpack(&packed)).await {
            Ok(Ok(js)) => (js, false),
            _ => return failed("the GPU renderer cannot be unpacked".into()),
        }
    };
    web::answer(
        body,
        is_packed,
        "text/javascript; charset=utf-8",
        &etag,
        cache,
    )
}

/// What an address with what it is in it is kept as.
const FOR_GOOD: &str = "private, max-age=31536000, immutable";

#[derive(Deserialize)]
struct VersionQuery {
    v: Option<String>,
}

fn save_sync_disabled() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": "Save sync disabled for this account" })),
    )
        .into_response()
}

/// For strictly web-only non-streaming accounts, returns the set of installed `.wasm` core IDs so
/// `/api/games` and `/api/server/info` never advertise unplayable native-only systems.
fn web_only_core_filter(
    state: &AppState,
    ident: &auth::AuthIdentity,
) -> Option<std::collections::HashSet<String>> {
    if ident.permissions.allow_web
        && !ident.permissions.allow_app
        && !ident.permissions.allow_stream
    {
        Some(state.web_cores.list().into_iter().map(|c| c.id).collect())
    } else {
        None
    }
}

fn game_visible_to(
    ident: &auth::AuthIdentity,
    id: &str,
    entry: &Entry,
    kids_keys: &std::collections::HashSet<String>,
    web_only_cores: Option<&std::collections::HashSet<String>>,
) -> bool {
    if ident.permissions.check_game(id, entry, kids_keys).is_err() {
        return false;
    }
    if let Some(cores) = web_only_cores {
        return frontend::SYSTEMS[entry.system]
            .emulator_id()
            .is_some_and(|emu| cores.contains(emu));
    }
    true
}

async fn api_games(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let (played, kids_keys) = {
        let db = state.db();
        let played = admin::play_history(&db, &ident.profile_id);
        let kids_keys = if ident.role == access::Role::Kids {
            access::kids_key_set(&db, &ident.profile_id)
        } else {
            std::collections::HashSet::new()
        };
        (played, kids_keys)
    };
    let web_only_cores = web_only_core_filter(&state, &ident);
    let list = state.shelf.list();
    let games: Vec<RemoteGame> = list
        .games
        .iter()
        .filter(|(id, entry)| {
            game_visible_to(&ident, id, entry, &kids_keys, web_only_cores.as_ref())
        })
        .map(|(id, entry)| {
            let (plays, last) = played
                .get(&shelf::save_key(id, entry))
                .map_or((0, None), |&(plays, last)| (plays, Some(last)));
            RemoteGame::of(id.clone(), entry, plays, last)
        })
        .collect();
    web::json(&games, &headers)
}

fn not_found(what: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": what })),
    )
        .into_response()
}

/// What a person's saves of the game in a file are kept by. A game that is not identified yet is
/// identified now, as what is saved before would not be found after. Its name alone does not count.
async fn save_key(state: &AppState, file: &str) -> Result<String, Response> {
    let missing = || not_found("game not found");
    let mut entry: Entry = state.shelf.list().file(file).cloned().ok_or_else(missing)?;
    let unread = entry.identity.is_none() || entry.id_kind == IdKind::Name;
    if unread && entry.failed.is_none() {
        let (kind, path) = (frontend::SYSTEMS[entry.system].kind, entry.path.clone());
        entry.identity =
            tokio::task::spawn_blocking(move || frontend::identify::identify(kind, &path).ok())
                .await
                .ok()
                .flatten();
        entry.id_kind = if entry.identity.is_some() {
            IdKind::Hash
        } else {
            IdKind::None
        };
    }
    Ok(shelf::save_key(file, &entry))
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
    if let Err(resp) = check_game_access(&state, &ident, &id) {
        return resp;
    }
    let key = match save_key(&state, &id).await {
        Ok(key) => key,
        Err(resp) => return resp,
    };
    let (plays, last_played) = admin::record_play(&state.db(), &ident.profile_id, &key, now_secs());
    Json(serde_json::json!({ "ok": true, "plays": plays, "played": last_played })).into_response()
}

async fn api_rescan(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    rescan(&state).await
}

/// Lists the folders of games again, broadcasts live rescan SSE updates, and returns total/added/removed counts.
async fn rescan(state: &AppState) -> Response {
    let before: std::collections::HashSet<String> = state
        .shelf
        .list()
        .games
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    state.live.rescan_status(&serde_json::json!({
        "status": "scanning",
        "message": "Rescanning server folders...",
    }));
    let roots = admin::list_folders(&state.db());
    match state.shelf.scan(roots).await {
        Ok(games) => {
            let after: std::collections::HashSet<String> = state
                .shelf
                .list()
                .games
                .iter()
                .map(|(id, _)| id.clone())
                .collect();
            let total = after.len().max(games);
            let added = after.difference(&before).count();
            let removed = before.difference(&after).count();
            let message = if added == 0 && removed == 0 {
                format!("Rescan complete: {total} games (no changes)")
            } else {
                format!("Rescan complete: {total} games ({added} added, {removed} removed)")
            };
            state.live.rescan_status(&serde_json::json!({
                "status": "complete",
                "total": total,
                "added": added,
                "removed": removed,
                "message": message,
            }));
            Json(serde_json::json!({
                "ok": true,
                "games": total,
                "total": total,
                "added": added,
                "removed": removed,
                "message": message,
            }))
            .into_response()
        }
        Err(e) => {
            let message = format!("Rescan failed: {e}");
            state.live.rescan_status(&serde_json::json!({
                "status": "error",
                "message": message,
            }));
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": e, "message": message })),
            )
                .into_response()
        }
    }
}

/// `GET /api/events`: what happens, as it does. See [`live`].
async fn api_events(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    use axum::response::sse::{KeepAlive, Sse};
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let events = state.live.connect(ident, state.desk.clone());
    state.tell_rooms();
    let mut resp = Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response();
    // A proxy that gathers an answer would hold the events back.
    resp.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

#[derive(Deserialize)]
struct AskQuery {
    client: u64,
}

/// `POST /api/meta/ask`: what a front end asks of the metadata worker. The answers are events.
async fn api_meta_ask(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<AskQuery>,
    Json(asks): Json<Vec<Ask>>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !state.live.is_theirs(q.client, &ident) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "not connected" })),
        )
            .into_response();
    }
    let list = state.shelf.list();
    for ask in asks {
        let why = if ask.manages() && !ident.is_admin {
            "Only an admin of this server can change what is known of its games"
        } else {
            let refused = ask.refused("The server does not have this game any more");
            if state.desk.ask(q.client, ask, &|game| list.find(game)) {
                continue;
            }
            if let Some(tell) = refused {
                state.live.tell(Audience::One(q.client), &tell);
            }
            continue;
        };
        if let Some(tell) = ask.refused(why) {
            state.live.tell(Audience::One(q.client), &tell);
        }
    }
    StatusCode::ACCEPTED.into_response()
}

/// How much of a file is read at once as it is sent.
const CHUNK: usize = 256 << 10;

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
    Some((start, end))
}

async fn api_game_rom(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let entry = match check_game_access(&state, &ident, &id) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    send_file(&entry.path, &headers).await
}

/// Resolves all files needed to stream a disc game (the primary file, `.cue`/`.m3u`/`.sbi`
/// companions via `frontend::games::files_of`, plus Dreamcast `.gdi` track files beside it).
fn game_stream_files(path: &Path) -> Vec<PathBuf> {
    let mut all = frontend::games::files_of(path);
    let mut idx = 0;
    while let Some(cur) = all.get(idx).cloned() {
        idx += 1;
        if cur
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gdi"))
        {
            for track in gdi_tracks(&cur) {
                if !all.contains(&track) {
                    all.push(track);
                }
            }
        }
    }
    all
}

/// Parses companion track file paths referenced by a Dreamcast `.gdi` sheet beside `path`.
fn gdi_tracks(path: &Path) -> Vec<PathBuf> {
    let Some(folder) = path.parent() else {
        return Vec::new();
    };
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    // First non-empty line is the track count.
    if lines.next().and_then(|l| l.parse::<usize>().ok()).is_none() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in lines {
        let mut rest = line;
        let mut ok = true;
        for _ in 0..4 {
            match rest.split_once(char::is_whitespace) {
                Some((_, after)) => rest = after.trim_start(),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok || rest.is_empty() {
            continue;
        }
        let raw_name = if let Some(after_quote) = rest.strip_prefix('"') {
            match after_quote.split_once('"') {
                Some((quoted, _)) => quoted,
                None => continue,
            }
        } else {
            rest.split_once(char::is_whitespace)
                .map_or(rest, |(name, _)| name)
        };
        let clean = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
        if clean.is_empty() || clean == "." || clean == ".." {
            continue;
        }
        let candidate = forge_disc::opened::beside(folder, clean);
        if candidate.is_file() && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// `GET /api/games/{id}/files`: the files that a game is in, its own first: a disc's tracks, and a
/// playlist's discs. Each has its path from the game's folder, and its size.
async fn api_game_files(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let entry = match check_game_access(&state, &ident, &id) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let path = entry.path;
    let found = tokio::task::spawn_blocking(move || {
        let folder = path.parent().unwrap_or(Path::new(""));
        (game_stream_files(&path).iter())
            .filter_map(|file| {
                let name = file
                    .strip_prefix(folder)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/");
                Some(serde_json::json!({ "name": name, "size": file.metadata().ok()?.len() }))
            })
            .collect::<Vec<_>>()
    });
    match found.await {
        Ok(files) => Json(files).into_response(),
        Err(e) => failed(e.to_string()),
    }
}

/// `GET /api/games/{id}/files/{name}`: a file beside a game, such as a track that its cue sheet
/// names, or the game's own.
async fn api_game_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((id, name)): AxumPath<(String, String)>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let entry = match check_game_access(&state, &ident, &id) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let folder = entry.path.parent();
    let beside = |path: PathBuf| match (path.parent(), path.file_name().and_then(|n| n.to_str())) {
        (Some(folder), Some(name)) => forge_disc::opened::beside(folder, name),
        _ => path,
    };
    let path = folder
        .and_then(|folder| safe_join(folder, &name))
        .map(beside);
    match path.filter(|path| path.is_file()) {
        Some(path) => send_file(&path, &headers).await,
        None => not_found("there is no such file beside the game"),
    }
}

/// Sends a file of a game folder, or the part of it that is asked for.
async fn send_file(path: &Path, headers: &HeaderMap) -> Response {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return not_found("game file missing");
    };
    let Ok(size) = file.metadata().await.map(|m| m.len()) else {
        return not_found("game file missing");
    };
    let etag = file_etag(path, size);
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    if range_hdr.is_none() && if_none_match(headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, v);
        }
        return with_isolation_headers(resp);
    }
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
        let body = Body::from_stream(ReaderStream::with_capacity(file.take(len), CHUNK));
        let mut resp = (StatusCode::PARTIAL_CONTENT, body).into_response();
        let h = resp.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        // The browser keeps the parts of a disc that were read, for the next time.
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=604800"),
        );
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            h.insert(header::CONTENT_LENGTH, v);
        }
        return with_isolation_headers(resp);
    }

    let body = Body::from_stream(ReaderStream::with_capacity(file, CHUNK));
    let mut resp = (StatusCode::OK, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=604800"),
    );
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
    /// Which memory card: 1 or 2.
    slot: Option<u32>,
    note: Option<String>,
    /// The device that it is from, by its own name. Without one, it is the name of its key.
    device: Option<String>,
    /// The core that wrote it, and its build.
    core: Option<String>,
    build: Option<String>,
    /// The time of play that it is from.
    session: Option<String>,
    /// When it was written, if that was not now.
    at: Option<i64>,
    /// `false`: it is kept, and the one in use stays.
    use_it: Option<bool>,
    /// The savestate that this one is written over.
    replaces: Option<i64>,
}

impl SaveQuery {
    fn kind(&self) -> Result<&'static str, Response> {
        let named = self.kind.as_deref().unwrap_or("battery");
        saves::KINDS
            .into_iter()
            .find(|kind| *kind == named)
            .ok_or_else(|| {
                let error = format!("unknown kind of save: {named}");
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": error })),
                )
                    .into_response()
            })
    }

    /// The kind of save that is meant, and what it is kept by: the game's key, or a memory
    /// card's. A PlayStation's game keeps nothing by itself, so what it keeps is on its card.
    async fn kind_and_key(
        &self,
        state: &AppState,
        file: &str,
    ) -> Result<(&'static str, String), Response> {
        let kind = self.kind()?;
        let list = state.shelf.list();
        let entry = list.file(file).ok_or_else(|| not_found("game not found"))?;
        let on_card = streams::is_memcard_only_system(frontend::SYSTEMS[entry.system].folder)
            && kind == "battery";
        if kind == "memcard" || on_card {
            return Ok((
                "memcard",
                shelf::card_key(entry, self.slot.unwrap_or(1).clamp(1, 8)),
            ));
        }
        Ok((kind, save_key(state, file).await?))
    }
}

fn failed(error: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": error })),
    )
        .into_response()
}

/// `GET /api/saves`: all of a person's saves, by game.
async fn api_all_saves(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return Json(Vec::<SavedGame>::new()).into_response();
    }
    let all = match saves::all(&state.db(), &ident.profile_id) {
        Ok(all) => all,
        Err(e) => return failed(e),
    };
    let list = state.shelf.list();
    let kids_keys = kids_keys_for(&state, &ident);
    let allow_states = ident.permissions.can_use_save_states();
    let games: std::collections::HashMap<String, (&String, &Entry)> = list
        .games
        .iter()
        .map(|(id, entry)| (shelf::save_key(id, entry), (id, entry)))
        .collect();
    let mut found: Vec<SavedGame> = all
        .into_iter()
        .filter(|(key, _)| save_key_allowed(&state, &ident, key, &kids_keys))
        .filter_map(|(key, mut saves)| {
            if !allow_states {
                saves.retain(|s| s.kind != "state");
            }
            if saves.is_empty() {
                return None;
            }
            let system = key.split('-').next().unwrap_or_default().to_owned();
            let label = frontend::system(&system).map_or("", |at| frontend::SYSTEMS[at].label);
            let card = key
                .split_once("-card")
                .and_then(|(_, slot)| slot.parse::<u32>().ok());
            let game = games.get(&key);
            let name = match (game, card) {
                (Some((_, entry)), _) => entry.name(),
                (None, Some(slot)) => format!("{label}: memory card {slot}"),
                (None, None) => "A game that is not here any more".into(),
            };
            // A card is seen through any game of its system.
            let file = game.map(|(id, _)| (*id).clone()).or_else(|| {
                card?;
                let of = |e: &Entry| frontend::SYSTEMS[e.system].folder == system;
                list.games
                    .iter()
                    .find(|(_, e)| of(e))
                    .map(|(id, _)| id.clone())
            });
            Some(SavedGame {
                file,
                system,
                name,
                saves,
            })
        })
        .collect();
    found.sort_by_key(|game| std::cmp::Reverse(game.saves.iter().map(|s| s.at).max()));
    Json(found).into_response()
}

/// `GET /api/games/{id}/saves`: a person's saves of a game, and of its system's memory cards.
async fn api_list_saves(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_game_access(&state, &ident, &id) {
        return resp;
    }
    if !ident.permissions.allow_save_sync {
        return Json(Vec::<serde_json::Value>::new()).into_response();
    }
    let key = match save_key(&state, &id).await {
        Ok(key) => key,
        Err(resp) => return resp,
    };
    let games = state.shelf.list();
    let cards = games
        .file(&id)
        .map(|entry| [1, 2].map(|slot| shelf::card_key(entry, slot)));
    let db = state.db();
    let allow_states = ident.permissions.can_use_save_states();
    let mut all = Vec::new();
    for key in std::iter::once(key).chain(cards.into_iter().flatten()) {
        match saves::list(&db, &ident.profile_id, &key) {
            Ok(mut list) => {
                if !allow_states {
                    list.retain(|s| s.kind != "state");
                }
                all.extend(list);
            }
            Err(e) => return failed(e),
        }
    }
    Json(all).into_response()
}

/// `GET /api/games/{id}/saves/latest`: the save in use, and what is known of it in a header. With
/// `HEAD`, only that.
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
    if let Err(resp) = check_game_access(&state, &ident, &id) {
        return resp;
    }
    if !ident.permissions.allow_save_sync {
        return not_found("save not found");
    }
    let (kind, key) = match q.kind_and_key(&state, &id).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    if kind == "state" && !ident.permissions.can_use_save_states() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response();
    }
    let db = state.db();
    let Some((save, bytes)) = saves::in_use(&db, &ident.profile_id, &key, kind).and_then(|save| {
        let bytes = saves::bytes(&db, &state.saves_dir, &ident.profile_id, save.id)?;
        Some((save, bytes))
    }) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    let about = serde_json::to_string(&save).unwrap_or_default();
    // A header is ASCII, and JSON can say any letter in it.
    let about: String = about
        .chars()
        .flat_map(|c| {
            let mut units = [0; 2];
            if c.is_ascii() {
                vec![c.to_string()]
            } else {
                c.encode_utf16(&mut units)
                    .iter()
                    .map(|u| format!("\\u{u:04x}"))
                    .collect()
            }
        })
        .collect();
    if let Ok(v) = HeaderValue::from_str(&about) {
        h.insert(header::HeaderName::from_static("x-save"), v);
    }
    resp
}

/// `GET /api/saves/{id}`: a save's bytes.
async fn api_save_version(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return not_found("save not found");
    }
    if let Err(resp) = check_save_id_access(&state, &ident, id) {
        return resp;
    }
    let found = saves::bytes(&state.db(), &state.saves_dir, &ident.profile_id, id);
    let Some(bytes) = found else {
        return not_found("there is no such save");
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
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
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if let Err(resp) = check_game_access(&state, &ident, &id) {
        return resp;
    }
    let (kind, key) = match q.kind_and_key(&state, &id).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    if kind == "state" && !ident.permissions.can_use_save_states() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response();
    }
    let db = state.db();
    let named = ident
        .key_id
        .as_deref()
        .and_then(|key| admin::key_name(&db, key));
    let device: String = q
        .device
        .clone()
        .filter(|device| !device.trim().is_empty())
        .or(named)
        .unwrap_or_else(|| "Browser".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    let now = now_secs();
    let new = saves::NewSave {
        profile: &ident.profile_id,
        game: &key,
        kind,
        note: q.note.as_deref().unwrap_or(""),
        device: &device,
        core: q.core.as_deref().unwrap_or(""),
        build: q.build.as_deref().unwrap_or(""),
        session: q.session.as_deref().unwrap_or(""),
        // A device whose clock is ahead does not have the last word for ever.
        at: q.at.unwrap_or(now).min(now),
        use_it: q.use_it.unwrap_or(true),
        replaces: q.replaces,
    };
    match saves::keep(&db, &state.saves_dir, &new, &body) {
        Ok(save) => {
            state.live.saves_changed(&ident.profile_id, &key);
            (StatusCode::CREATED, Json(save)).into_response()
        }
        Err(e) => failed(e),
    }
}

/// The largest picture of a savestate, in bytes.
const MOST_PICTURE: usize = 8 << 20;

/// `GET /api/saves/{id}/picture`: what the game showed when it was saved.
async fn api_save_picture(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return not_found("picture not found");
    }
    if let Err(resp) = check_save_id_access(&state, &ident, id) {
        return resp;
    }
    let Some(picture) = saves::picture(&state.db(), &state.saves_dir, &ident.profile_id, id) else {
        return not_found("it has no picture");
    };
    let kind = picture_kind(&picture).unwrap_or("application/octet-stream");
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        picture,
    )
        .into_response()
}

/// What a picture is, by its first bytes.
fn picture_kind(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

/// `PUT /api/saves/{id}/picture`: a PNG, a JPEG or a WebP.
async fn api_give_save_picture(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    body: Bytes,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if let Err(resp) = check_save_id_access(&state, &ident, id) {
        return resp;
    }
    if body.len() > MOST_PICTURE || picture_kind(&body).is_none() {
        let error = serde_json::json!({ "error": "this is no picture that is taken" });
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    }
    match saves::give_picture(&state.db(), &state.saves_dir, &ident.profile_id, id, &body) {
        Ok(true) => {
            state.live.saves_changed(&ident.profile_id, "");
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        Ok(false) => not_found("there is no such save"),
        Err(e) => failed(e),
    }
}

/// `POST /api/saves/{id}/use`: every device plays on with this save.
async fn api_use_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if let Err(resp) = check_save_id_access(&state, &ident, id) {
        return resp;
    }
    if saves::take_into_use(&state.db(), &ident.profile_id, id) {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        not_found("there is no such save")
    }
}

/// `DELETE /api/saves/{id}`.
async fn api_delete_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if !ident.permissions.can_delete_saves() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "deleting saves is disabled for this key" })),
        )
            .into_response();
    }
    if saves::delete(&state.db(), &state.saves_dir, &ident.profile_id, id) {
        state.live.saves_changed(&ident.profile_id, "");
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        not_found("there is no such save")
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
        "webmanifest" => "application/manifest+json",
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
    let cores = state
        .web_cores
        .list()
        .into_iter()
        .filter(|core| ident.permissions.allows_emulator(&core.id))
        .count();
    let now = now_secs();
    let list = state.shelf.list();
    let (folders, keys, profiles, kids_entries, kids_key_set) = {
        let db = state.db();
        let folders = if ident.is_admin {
            admin::list_folders(&db)
        } else {
            Vec::new()
        };
        let keys = if ident.is_admin {
            admin::list_keys(&db, now)
        } else if ident.can_issue_keys {
            admin::list_app_keys_for_profile(&db, &ident.profile_id, now)
        } else {
            Vec::new()
        };
        let kids_entries = access::list_kids_games(&db, Some(&ident.profile_id));
        let kids_set = if ident.role == access::Role::Kids {
            access::kids_key_set(&db, &ident.profile_id)
        } else {
            std::collections::HashSet::new()
        };
        (
            folders,
            keys,
            profiles_for(&db, &ident),
            kids_entries,
            kids_set,
        )
    };
    let web_only_cores = web_only_core_filter(&state, &ident);
    let visible_games = list
        .games
        .iter()
        .filter(|(id, entry)| {
            game_visible_to(&ident, id, entry, &kids_key_set, web_only_cores.as_ref())
        })
        .count();
    let kids_games: Vec<String> = kids_entries.into_iter().map(|g| g.key).collect();
    let creds = frontend::meta::creds::Credentials::read(&state.data_dir);
    Json(serde_json::json!({
        "version": VERSION,
        "public_url": public_url_for(&state, &headers),
        "current_profile": ident.profile_id,
        "current_profile_name": ident.profile_name,
        "is_admin": ident.is_admin,
        "role": ident.role,
        "can_issue_keys": ident.can_issue_keys,
        "permissions": ident.permissions,
        "games": visible_games,
        "identifying": list.working.0 - list.working.1.min(list.working.0),
        "cores": cores,
        "folders": folders.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "profiles": profiles,
        "keys": keys,
        "kids_games": kids_games,
        "has_igdb": !creds.igdb_client_id.is_empty() && !creds.igdb_client_secret.is_empty(),
        "has_sgdb": !creds.steamgriddb_api_key.is_empty(),
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct ProfileCreateReq {
    name: String,
    #[serde(default)]
    is_admin: Option<bool>,
    #[serde(default)]
    role: Option<access::Role>,
    #[serde(default)]
    can_issue_keys: Option<bool>,
    #[serde(default)]
    allow_web: Option<bool>,
    #[serde(default)]
    allow_app: Option<bool>,
    #[serde(default)]
    allow_stream: Option<bool>,
    #[serde(default)]
    allow_download: Option<bool>,
    #[serde(default)]
    allow_multiplayer: Option<bool>,
    #[serde(default)]
    allow_save_sync: Option<bool>,
    #[serde(default)]
    allowed_systems: Option<Vec<String>>,
    #[serde(default)]
    kids: Option<access::KidsPolicy>,
    #[serde(default)]
    permissions: Option<access::KeyPermissions>,
}

fn build_profile_policy(req: &ProfileCreateReq) -> Result<access::KeyPermissions, &'static str> {
    let wants_kids = req.kids.is_some();
    if let Some(explicit) = req.role
        && wants_kids
        && explicit != access::Role::Kids
    {
        return Err("kids policy requires role 'kids'");
    }
    let mut policy = req.permissions.clone().unwrap_or_default();
    if let Some(role) = req.role {
        policy.role = role;
    } else if req.is_admin == Some(true) {
        policy.role = access::Role::Admin;
    } else if req.permissions.is_none() && wants_kids {
        policy.role = access::Role::Kids;
    }
    if let Some(v) = req.can_issue_keys {
        policy.can_issue_keys = v;
    }
    if let Some(v) = req.allow_web {
        policy.allow_web = v;
    }
    if let Some(v) = req.allow_app {
        policy.allow_app = v;
    }
    if let Some(v) = req.allow_stream {
        policy.allow_stream = v;
    }
    if let Some(v) = req.allow_download {
        policy.allow_download = v;
    }
    if let Some(v) = req.allow_multiplayer {
        policy.allow_multiplayer = v;
    }
    if let Some(v) = req.allow_save_sync {
        policy.allow_save_sync = v;
    }
    if let Some(systems) = &req.allowed_systems {
        policy.allowed_systems = Some(systems.clone());
    }
    if let Some(kids) = &req.kids {
        policy.kids = Some(kids.clone());
    }
    Ok(policy)
}

/// The profiles that somebody is told of: all of them an admin, and anybody else their own.
fn profiles_for(db: &Connection, who: &auth::AuthIdentity) -> Vec<admin::ProfileInfo> {
    let mut all = admin::list_profiles(db);
    all.retain(|p| who.is_admin || p.id == who.profile_id);
    all
}

async fn api_server_list_profiles(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    Json(profiles_for(&state.db(), &ident)).into_response()
}

async fn api_server_create_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ProfileCreateReq>,
) -> Response {
    let ident = match check_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let policy = match build_profile_policy(&req) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    };
    let now = now_secs();
    let res = {
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::create_profile_with_policy(&db, &req.name, policy, now)
            .and_then(|created| admin::mint_profile_key(&db, &created.id, now))
    };
    let public_url = public_url_for(&state, &headers);
    match res {
        Ok((profile, key_info, key)) => {
            log::info!(
                "{} created profile {} ({}) and minted primary profile key {}",
                net::printable(&ident.profile_name),
                net::printable(&profile.name),
                profile.role.as_str(),
                key_info.id,
            );
            let pairing_string = if public_url.is_empty() {
                key.clone()
            } else {
                format!("{key}@{public_url}")
            };
            let browser_url = if public_url.is_empty() {
                format!("/#key={key}")
            } else {
                format!("{public_url}/#key={key}")
            };
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "id": profile.id,
                    "name": profile.name,
                    "is_admin": profile.is_admin,
                    "role": profile.role,
                    "can_issue_keys": profile.can_issue_keys,
                    "permissions": profile.permissions,
                    "key_count": profile.key_count,
                    "created_at": profile.created_at,
                    "profile": profile,
                    "key": key,
                    "pairing_string": pairing_string,
                    "browser_url": browser_url,
                    "public_url": public_url,
                    "key_info": key_info,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_server_regenerate_profile_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_key_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let res = {
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        admin::mint_profile_key(&db, &id, now_secs())
    };
    let public_url = public_url_for(&state, &headers);
    match res {
        Ok((profile, key_info, key)) => {
            log::info!(
                "{} regenerated primary profile key for {} (new key {})",
                net::printable(&ident.profile_name),
                net::printable(&profile.name),
                key_info.id,
            );
            gate::cut(&state);
            let pairing_string = if public_url.is_empty() {
                key.clone()
            } else {
                format!("{key}@{public_url}")
            };
            let browser_url = if public_url.is_empty() {
                format!("/#key={key}")
            } else {
                format!("{public_url}/#key={key}")
            };
            Json(serde_json::json!({
                "profile": profile,
                "key": key,
                "pairing_string": pairing_string,
                "browser_url": browser_url,
                "public_url": public_url,
                "key_info": key_info,
            }))
            .into_response()
        }
        Err(e) => {
            let status = if e.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(serde_json::json!({ "error": e }))).into_response()
        }
    }
}

async fn api_server_revoke_profile_keys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let (ident, is_global) = match check_key_manager(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !is_global && id != ident.profile_id {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "you can only revoke keys for your own profile" })),
        )
            .into_response();
    }
    let revoked = {
        let db = state.db();
        if admin::profile_role(&db, &id).is_none() {
            return not_found("profile not found");
        }
        if is_global {
            admin::revoke_profile_keys(&db, &id)
        } else {
            admin::revoke_profile_app_keys(&db, &id)
        }
    };
    if revoked > 0 {
        log::info!(
            "{} revoked {revoked} key(s) under profile {}",
            net::printable(&ident.profile_name),
            net::printable(&id),
        );
        gate::cut(&state);
    }
    Json(serde_json::json!({ "ok": true, "revoked": revoked })).into_response()
}

async fn api_server_delete_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if id == ident.owner {
        let error = "an admin does not delete their own profile";
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response();
    }
    let ok = admin::delete_profile(&state.db(), &id);
    if ok {
        log::info!(
            "{} deleted the profile {}",
            net::printable(&ident.profile_name),
            net::printable(&id)
        );
        gate::end_all_of(&state, &id, "The host is not on this server any more");
    }
    Json(serde_json::json!({ "ok": ok })).into_response()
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
    if let Err(e) = admin::add_folder(&state.db(), &req.path, now_secs()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }
    rescan(&state).await
}

async fn api_server_remove_folder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FolderReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    if !admin::remove_folder(&state.db(), &req.path) {
        return not_found("the server has no such folder");
    }
    rescan(&state).await
}

#[derive(Deserialize, Default)]
struct CreateKeyReq {
    name: String,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    expires_days: Option<i64>,
    #[serde(default)]
    role: Option<access::Role>,
    #[serde(default)]
    can_issue_keys: Option<bool>,
    #[serde(default)]
    allow_web: Option<bool>,
    #[serde(default)]
    allow_app: Option<bool>,
    #[serde(default)]
    allow_stream: Option<bool>,
    #[serde(default)]
    allow_download: Option<bool>,
    #[serde(default)]
    allow_multiplayer: Option<bool>,
    #[serde(default)]
    allow_save_sync: Option<bool>,
    #[serde(default)]
    allowed_systems: Option<Vec<String>>,
    #[serde(default)]
    kids: Option<access::KidsPolicy>,
    #[serde(default)]
    permissions: Option<access::KeyPermissions>,
}

fn build_key_permissions(
    req: &CreateKeyReq,
    client: &str,
    default_can_issue_keys: bool,
) -> (access::KeyPermissions, bool) {
    let explicit_role = req.role.is_some() || req.permissions.is_some() || req.kids.is_some();
    let mut perms = if let Some(base) = &req.permissions {
        base.clone()
    } else {
        let mut p = access::KeyPermissions::full_admin();
        p.can_issue_keys = default_can_issue_keys;
        if client.eq_ignore_ascii_case("app") {
            p.allow_web = false;
            p.allow_app = true;
        } else if client.eq_ignore_ascii_case("web") {
            p.allow_web = true;
            p.allow_app = false;
        }
        p
    };
    if let Some(role) = req.role {
        perms.role = role;
    } else if req.permissions.is_none() && req.kids.is_some() {
        perms.role = access::Role::Kids;
    }
    if let Some(v) = req.can_issue_keys {
        perms.can_issue_keys = v;
    } else if req.permissions.is_none() {
        perms.can_issue_keys = default_can_issue_keys;
    }
    if let Some(v) = req.allow_web {
        perms.allow_web = v;
    }
    if let Some(v) = req.allow_app {
        perms.allow_app = v;
    }
    if let Some(v) = req.allow_stream {
        perms.allow_stream = v;
    }
    if let Some(v) = req.allow_download {
        perms.allow_download = v;
    }
    if let Some(v) = req.allow_multiplayer {
        perms.allow_multiplayer = v;
    }
    if let Some(v) = req.allow_save_sync {
        perms.allow_save_sync = v;
    }
    if let Some(systems) = &req.allowed_systems {
        perms.allowed_systems = Some(systems.clone());
    }
    if let Some(kids) = &req.kids {
        perms.kids = Some(kids.clone());
    }
    (perms, explicit_role)
}

async fn api_server_list_keys(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let now = now_secs();
    if ident.is_admin {
        let keys = admin::list_keys(&state.db(), now);
        return Json(keys).into_response();
    }
    if ident.can_issue_keys {
        let keys = admin::list_app_keys_for_profile(&state.db(), &ident.profile_id, now);
        return Json(keys).into_response();
    }
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": "admin required" })),
    )
        .into_response()
}

async fn api_server_create_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateKeyReq>,
) -> Response {
    let (ident, is_global) = match check_key_manager(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let target_profile = req
        .profile_id
        .clone()
        .unwrap_or_else(|| ident.profile_id.clone());
    if !is_global && target_profile != ident.profile_id {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "you can only create keys for your own profile" })),
        )
            .into_response();
    }
    let client = req.client.clone().unwrap_or_default();
    let res = {
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(prof_policy) = admin::profile_policy(&db, &target_profile) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "there is no such profile" })),
            )
                .into_response();
        };
        let default_can_issue = if is_global && target_profile != "admin" {
            prof_policy.can_issue_keys
        } else {
            false
        };
        let (mut perms, explicit_role) = build_key_permissions(&req, &client, default_can_issue);
        if !is_global {
            perms = ident.permissions.intersect(&perms);
        }
        admin::create_key_with_permissions(
            &db,
            admin::NewKey {
                name: &req.name,
                profile_id: &target_profile,
                client: &client,
                expires_days: req.expires_days,
                permissions: perms,
                explicit_role,
                is_profile_key: false,
            },
            now_secs(),
        )
    };
    let public_url = public_url_for(&state, &headers);
    match res {
        Ok((info, key)) => {
            log::info!(
                "{} made the {} key {} for {}",
                net::printable(&ident.profile_name),
                info.role.as_str(),
                info.id,
                net::printable(&info.profile),
            );
            let pairing_string = frontend::qr::pairing_text(&key, &public_url);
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
        Err(e) => {
            let status = if e.contains("no such profile") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, Json(serde_json::json!({ "error": e }))).into_response()
        }
    }
}

#[derive(Deserialize, Default)]
struct PatchKeyReq {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    expires_days: Option<i64>,
    #[serde(default)]
    role: Option<access::Role>,
    #[serde(default)]
    can_issue_keys: Option<bool>,
    #[serde(default)]
    allow_web: Option<bool>,
    #[serde(default)]
    allow_app: Option<bool>,
    #[serde(default)]
    allow_stream: Option<bool>,
    #[serde(default)]
    allow_download: Option<bool>,
    #[serde(default)]
    allow_multiplayer: Option<bool>,
    #[serde(default)]
    allow_save_sync: Option<bool>,
    #[serde(default, deserialize_with = "some_or_null_vec")]
    allowed_systems: Option<Option<Vec<String>>>,
    #[serde(default)]
    kids: Option<access::KidsPolicy>,
    #[serde(default)]
    permissions: Option<access::KeyPermissions>,
}

fn some_or_null_vec<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<Vec<String>>>, D::Error> {
    Ok(Some(Option::<Vec<String>>::deserialize(d)?))
}

async fn api_server_patch_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchKeyReq>,
) -> Response {
    let (ident, is_global) = match check_key_manager(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let now = now_secs();
    let wants_kids = req.kids.is_some();
    if let Some(explicit) = req.role
        && wants_kids
        && explicit != access::Role::Kids
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "kids policy requires role 'kids'" })),
        )
            .into_response();
    }
    let updated = {
        let db = state.db();
        let Some(existing) = admin::get_key(&db, &id, now) else {
            return not_found("key not found");
        };
        if !is_global && existing.profile_id != ident.profile_id {
            return (
                StatusCode::FORBIDDEN,
                Json(
                    serde_json::json!({ "error": "you can only manage keys for your own profile" }),
                ),
            )
                .into_response();
        }
        if !is_global && existing.is_profile_key {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "only an admin can regenerate or modify a profile key" })),
            )
                .into_response();
        }
        let pin_role = req.role.is_some() || req.permissions.is_some() || wants_kids;
        let mut perms = req.permissions.unwrap_or(existing.permissions);
        if let Some(role) = req.role {
            perms.role = role;
        } else if wants_kids {
            perms.role = access::Role::Kids;
        }
        if let Some(v) = req.can_issue_keys {
            perms.can_issue_keys = v;
        }
        if let Some(v) = req.allow_web {
            perms.allow_web = v;
        }
        if let Some(v) = req.allow_app {
            perms.allow_app = v;
        }
        if let Some(v) = req.allow_stream {
            perms.allow_stream = v;
        }
        if let Some(v) = req.allow_download {
            perms.allow_download = v;
        }
        if let Some(v) = req.allow_multiplayer {
            perms.allow_multiplayer = v;
        }
        if let Some(v) = req.allow_save_sync {
            perms.allow_save_sync = v;
        }
        if let Some(systems) = req.allowed_systems {
            perms.allowed_systems = systems;
        }
        if let Some(kids) = req.kids {
            perms.kids = Some(kids);
        }
        if !is_global {
            perms = ident.permissions.intersect(&perms);
        }
        let expires_at = req
            .expires_days
            .map(|days| (days > 0).then_some(now + days * 86_400));
        admin::update_key(
            &db,
            &id,
            admin::KeyUpdate {
                name: req.name.as_deref(),
                client: req.client.as_deref(),
                expires_at,
                permissions: perms,
                pin_role,
            },
            now,
        )
    };
    match updated {
        Ok(info) => {
            log::info!(
                "{} updated key {} (role={})",
                net::printable(&ident.profile_name),
                info.id,
                info.role.as_str(),
            );
            gate::cut(&state);
            state.live.library_changed();
            Json(serde_json::json!({ "info": info })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_server_revoke_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let (ident, is_global) = match check_key_manager(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let ok = {
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !is_global {
            let Some(existing) = admin::get_key(&db, &id, now_secs()) else {
                return Json(serde_json::json!({ "ok": false })).into_response();
            };
            if existing.profile_id != ident.profile_id {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "you can only revoke keys for your own profile" })),
                )
                    .into_response();
            }
            if existing.is_profile_key {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "only an admin can regenerate or revoke a profile key" })),
                )
                    .into_response();
            }
        }
        admin::revoke_key(&db, &id)
    };
    if ok {
        log::info!(
            "{} revoked the key {}",
            net::printable(&ident.profile_name),
            net::printable(&id)
        );
        gate::cut(&state);
    }
    Json(serde_json::json!({ "ok": ok })).into_response()
}

// --- Kids catalog ("Add to kids") endpoints ---

#[derive(Deserialize, Default)]
struct KidsGamesQuery {
    #[serde(default)]
    profile_id: Option<String>,
}

#[derive(Deserialize, Default)]
struct KidsGameMutateReq {
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    game_id: Option<String>,
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
}

#[derive(Deserialize, Default)]
struct KidsGamesReplaceReq {
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    profile_id: Option<String>,
}

async fn api_kids_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let db = state.db();
    let games: Vec<String> = access::list_kids_games(&db, Some(&ident.profile_id))
        .into_iter()
        .map(|g| g.key)
        .collect();
    Json(serde_json::json!({
        "kids_mode_enforced": ident.role == access::Role::Kids,
        "can_manage": ident.is_admin,
        "games": games,
    }))
    .into_response()
}

async fn api_kids_list_games(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<KidsGamesQuery>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let scope = if ident.is_admin {
        q.profile_id.as_deref()
    } else {
        Some(ident.profile_id.as_str())
    };
    let games = access::list_kids_games(&state.db(), scope);
    let keys: Vec<String> = games.iter().map(|g| g.key.clone()).collect();
    Json(serde_json::json!({ "games": games, "keys": keys })).into_response()
}

fn resolve_kids_game_fields(
    state: &AppState,
    key: Option<&str>,
    game_id: Option<&str>,
    system: Option<&str>,
    title: Option<&str>,
) -> Result<(String, String, String, String), String> {
    let list = state.shelf.list();
    if let Some(gid) = game_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(entry) = list.file(gid)
    {
        let canonical = key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(access::normalize_game_key)
            .unwrap_or_else(|| access::canonical_game_key(entry));
        let sys = system
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| frontend::SYSTEMS[entry.system].folder.to_owned());
        let name = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| entry.name());
        return Ok((canonical, gid.to_owned(), sys, name));
    }
    let raw_key = key
        .or(game_id)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "key or game_id is required".to_owned())?;
    let norm = access::normalize_game_key(raw_key);
    let mut gid = game_id.unwrap_or("").trim().to_owned();
    let mut sys = system.unwrap_or("").trim().to_ascii_lowercase();
    let mut name = title.unwrap_or("").trim().to_owned();
    if let Some((found_id, entry)) = list.games.iter().find(|(id, e)| {
        id.eq_ignore_ascii_case(&norm)
            || access::canonical_game_key(e) == norm
            || shelf::save_key(id, e).eq_ignore_ascii_case(&norm)
    }) {
        if gid.is_empty() {
            gid = found_id.clone();
        }
        if sys.is_empty() {
            sys = frontend::SYSTEMS[entry.system].folder.to_owned();
        }
        if name.is_empty() {
            name = entry.name();
        }
    } else if sys.is_empty()
        && let Some((prefix, rest)) = norm.split_once(':')
    {
        sys = prefix.to_owned();
        if name.is_empty() {
            name = rest.to_owned();
        }
    }
    Ok((norm, gid, sys, name))
}

async fn api_kids_add_game(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<KidsGameMutateReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let scope = req
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(access::SHARED_KIDS_SCOPE);
    let (key, game_id, system, title) = match resolve_kids_game_fields(
        &state,
        req.key.as_deref(),
        req.game_id.as_deref(),
        req.system.as_deref(),
        req.title.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    };
    let stored = {
        let db = state.db();
        match access::add_kids_game(&db, scope, &key, &game_id, &system, &title, now_secs()) {
            Ok(k) => {
                let keys: Vec<String> = access::list_kids_games(&db, Some(scope))
                    .into_iter()
                    .map(|g| g.key)
                    .collect();
                Ok((k, keys))
            }
            Err(e) => Err(e),
        }
    };
    match stored {
        Ok((stored_key, keys)) => {
            state.live.kids_changed();
            state.live.library_changed();
            (
                StatusCode::CREATED,
                Json(serde_json::json!({ "ok": true, "key": stored_key, "keys": keys })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_kids_remove_game(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<KidsGameMutateReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let scope = req
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(access::SHARED_KIDS_SCOPE);
    let resolved_key = req.key.clone().or_else(|| {
        let gid = req.game_id.as_deref()?;
        state.shelf.list().file(gid).map(access::canonical_game_key)
    });
    let (removed, keys) = {
        let db = state.db();
        let removed =
            access::remove_kids_game(&db, scope, resolved_key.as_deref(), req.game_id.as_deref());
        let keys: Vec<String> = access::list_kids_games(&db, Some(scope))
            .into_iter()
            .map(|g| g.key)
            .collect();
        (removed, keys)
    };
    state.live.kids_changed();
    state.live.library_changed();
    Json(serde_json::json!({ "ok": true, "removed": removed, "keys": keys })).into_response()
}

async fn api_kids_replace_games(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<KidsGamesReplaceReq>,
) -> Response {
    if let Err(resp) = check_admin(&state, &headers) {
        return resp;
    }
    let scope = req
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(access::SHARED_KIDS_SCOPE);
    let mut entries = Vec::with_capacity(req.keys.len());
    for raw in &req.keys {
        if let Ok(resolved) = resolve_kids_game_fields(&state, Some(raw), None, None, None) {
            entries.push(resolved);
        }
    }
    let res = {
        let db = state.db();
        access::replace_kids_games(&db, scope, &entries, now_secs()).map(|()| {
            access::list_kids_games(&db, Some(scope))
                .into_iter()
                .map(|g| g.key)
                .collect::<Vec<_>>()
        })
    };
    match res {
        Ok(keys) => {
            state.live.kids_changed();
            state.live.library_changed();
            Json(serde_json::json!({ "ok": true, "keys": keys })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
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
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row(
            "SELECT value FROM kv WHERE key = ?1",
            rusqlite::params![kv_key],
            |r| r.get(0),
        )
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
    if !ident.permissions.can_edit_settings() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "editing settings is disabled for this key" })),
        )
            .into_response();
    }
    let kv_key = hotkeys_kv_key(&ident.profile_id);
    let db = state
        .db
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let db = state
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row(
            "SELECT value FROM kv WHERE key = ?1",
            rusqlite::params![kv_key],
            |r| r.get(0),
        )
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
    if !ident.permissions.can_edit_settings() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "editing settings is disabled for this key" })),
        )
            .into_response();
    }
    let kv_key = settings_kv_key(&ident.profile_id);
    let db = state
        .db
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = db.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        rusqlite::params![kv_key, req.text],
    );
    Json(serde_json::json!({ "ok": true })).into_response()
}

/// The small files that the app keeps on a disk and a page keeps here: a person's profiles of the
/// cores, controls and layouts. The largest one, and how many there can be.
const LARGEST_FILE: usize = 1 << 20;
const MOST_FILES: i64 = 2000;

async fn api_get_files(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let db = state
        .db
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let files = db
        .prepare("SELECT name, text FROM files WHERE profile = ?1")
        .and_then(|mut all| {
            all.query_map([&ident.profile_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<std::collections::BTreeMap<String, String>, _>>()
        });
    match files {
        Ok(files) => Json(files).into_response(),
        Err(e) => failed(e.to_string()),
    }
}

/// Takes those that changed, with nothing for one that is gone.
async fn api_put_files(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(changed): Json<std::collections::BTreeMap<String, Option<String>>>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.can_edit_settings() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "editing settings is disabled for this key" })),
        )
            .into_response();
    }
    let fits = |(name, text): (&String, &Option<String>)| {
        name.len() <= 300 && text.as_ref().is_none_or(|text| text.len() <= LARGEST_FILE)
    };
    if !changed.iter().all(fits) {
        return (StatusCode::PAYLOAD_TOO_LARGE, "a file is too large").into_response();
    }
    let mut db = state
        .db
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let kept = db.transaction().and_then(|all| {
        for (name, text) in &changed {
            match text {
                Some(text) => all.execute(
                    "INSERT INTO files (profile, name, text) VALUES (?1, ?2, ?3)
                     ON CONFLICT(profile, name) DO UPDATE SET text = ?3",
                    rusqlite::params![ident.profile_id, name, text],
                )?,
                None => all.execute(
                    "DELETE FROM files WHERE profile = ?1 AND name = ?2",
                    rusqlite::params![ident.profile_id, name],
                )?,
            };
        }
        let count: i64 = all.query_row(
            "SELECT count(*) FROM files WHERE profile = ?1",
            [&ident.profile_id],
            |row| row.get(0),
        )?;
        if count <= MOST_FILES {
            all.commit().map(|()| true)
        } else {
            Ok(false)
        }
    });
    match kept {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::PAYLOAD_TOO_LARGE, "there are too many files").into_response(),
        Err(e) => failed(e.to_string()),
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
    let Some(path) = safe_join(&state.art_dir, &key).filter(|path| path.is_file()) else {
        return not_found("art not found");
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
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_for(&path)),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(FOR_GOOD));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    with_isolation_headers(resp)
}

#[derive(Deserialize, Default)]
struct DocsQuery {
    #[serde(default)]
    refresh: Option<String>,
}

const DOCS_CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const DOCS_MAX_BYTES: usize = 1 << 20;

fn doc_repo_allowed(repo: &str) -> bool {
    repo == "emuserver"
        || frontend::docs_viewer::doc_repos()
            .iter()
            .any(|entry| entry.repo == repo)
}

fn docs_upstream_url(repo: &str, clean_path: &str) -> String {
    if let Ok(base) = std::env::var("EMUSERVER_DOCS_BASE_URL") {
        let trimmed = base.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return format!("{trimmed}/{repo}/main/docs/{clean_path}");
        }
    }
    frontend::docs_viewer::raw_doc_url(repo, clean_path)
}

fn read_cached_doc(path: &Path) -> Option<(String, bool)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let body = std::fs::read_to_string(path).ok()?;
    let fresh = meta
        .modified()
        .ok()
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
        .is_some_and(|age| age.as_secs() < DOCS_CACHE_TTL_SECS);
    Some((body, fresh))
}

fn write_cached_doc(path: &Path, body: &str) {
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let tmp = path.with_extension(format!("md.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, body.as_bytes()).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn docs_markdown_response(body: String, cache_status: &'static str) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/markdown; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    h.insert(
        header::HeaderName::from_static("x-docs-cache"),
        HeaderValue::from_static(cache_status),
    );
    with_isolation_headers(resp)
}

enum DocsFetchOutcome {
    Ok(String),
    NotFound,
    Failed(String),
}

fn fetch_doc_upstream(url: &str) -> DocsFetchOutcome {
    use std::io::Read;

    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let response = match agent.get(url).header("User-Agent", "emuserver").call() {
        Ok(resp) => resp,
        Err(e) => return DocsFetchOutcome::Failed(format!("upstream request failed: {e}")),
    };
    let status = response.status().as_u16();
    if status == 404 {
        return DocsFetchOutcome::NotFound;
    }
    if !(200..300).contains(&status) {
        return DocsFetchOutcome::Failed(format!("upstream returned HTTP {status}"));
    }
    let mut bytes = Vec::new();
    let limit = (DOCS_MAX_BYTES as u64) + 1;
    if let Err(e) = response
        .into_body()
        .into_reader()
        .take(limit)
        .read_to_end(&mut bytes)
    {
        return DocsFetchOutcome::Failed(format!("failed reading upstream doc: {e}"));
    }
    if bytes.len() > DOCS_MAX_BYTES {
        return DocsFetchOutcome::Failed("documentation file exceeds 1 MiB limit".into());
    }
    match String::from_utf8(bytes) {
        Ok(text) => DocsFetchOutcome::Ok(text),
        Err(_) => DocsFetchOutcome::Failed("documentation file is not valid UTF-8".into()),
    }
}

async fn api_docs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((repo, raw_path)): AxumPath<(String, String)>,
    Query(query): Query<DocsQuery>,
) -> Response {
    if let Err(resp) = check_auth(&state, &headers) {
        return resp;
    }
    if !doc_repo_allowed(&repo) {
        return not_found("unknown documentation repository");
    }
    let Some(clean_path) = frontend::docs_viewer::sanitize_doc_path(&raw_path) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid documentation path" })),
        )
            .into_response();
    };
    let refresh = query
        .refresh
        .as_deref()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let cache_path = state
        .data_dir
        .join("docs_cache")
        .join(&repo)
        .join(&clean_path);
    let url = docs_upstream_url(&repo, &clean_path);
    let result = tokio::task::spawn_blocking(move || {
        let cached = read_cached_doc(&cache_path);
        if !refresh && let Some((body, true)) = cached {
            return Ok((body, "hit"));
        }
        match fetch_doc_upstream(&url) {
            DocsFetchOutcome::Ok(body) => {
                write_cached_doc(&cache_path, &body);
                Ok((body, "miss"))
            }
            DocsFetchOutcome::NotFound => Err((
                StatusCode::NOT_FOUND,
                "documentation page not found".to_owned(),
            )),
            DocsFetchOutcome::Failed(err) => {
                if let Some((stale, _)) = cached {
                    Ok((stale, "stale"))
                } else {
                    Err((StatusCode::BAD_GATEWAY, err))
                }
            }
        }
    })
    .await;
    match result {
        Ok(Ok((body, status))) => docs_markdown_response(body, status),
        Ok(Err((code, msg))) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "documentation fetch task failed" })),
        )
            .into_response(),
    }
}

async fn serve_index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_web_file(&state, "index.html", &headers).await
}

async fn serve_static(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(path): AxumPath<String>,
) -> Response {
    serve_web_file(&state, &path, &headers).await
}

async fn serve_web_file(state: &AppState, req_path: &str, headers: &HeaderMap) -> Response {
    let target = if req_path.is_empty() {
        "index.html"
    } else {
        req_path
    };
    let Some(path) = safe_join(&state.web_dir, target) else {
        return (StatusCode::BAD_REQUEST, "invalid path").into_response();
    };
    state.pages.file(&path, mime_for(&path), headers).await
}

// --- Server-side game streaming (Selkies + native forge-c cores) ---

#[derive(Deserialize)]
struct StreamLaunchReq {
    game_id: String,
    #[serde(default)]
    settings: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    stream_settings: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    multiplayer: bool,
    #[serde(default)]
    use_cpu: Option<bool>,
}

#[derive(Deserialize)]
struct StreamPatchReq {
    multiplayer: bool,
}

async fn api_stream_capabilities(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.capabilities.allow_stream {
        return Json(serde_json::json!({
            "streaming_available": false,
            "session_bin": false,
            "gpu_available": false,
            "webtransport": false,
            "native_cores": Vec::<String>::new(),
            "native_systems": Vec::<&str>::new(),
            "native_core_hellos": serde_json::Map::new(),
            "native_core_info": serde_json::Map::new(),
            "default_stream_systems": Vec::<&str>::new(),
        }))
        .into_response();
    }
    let session_bin = streams::find_session_bin().is_some();
    let channels_bt = state.web_cores.channels();
    let native_cores: Vec<String> = streams::list_available_native_cores_with_config(
        &state.data_dir,
        &state.own_cores_dir,
        &channels_bt,
    )
    .into_iter()
    .filter(|emu| ident.permissions.allows_emulator(emu))
    .collect();
    let native_systems: Vec<&str> = frontend::SYSTEMS
        .iter()
        .filter(|s| {
            ident.permissions.allows_system(s.folder)
                && s.emulator_id()
                    .is_some_and(|emu| native_cores.iter().any(|c| c == emu))
        })
        .map(|s| s.folder)
        .collect();
    let mut native_core_hellos = streams::native_core_hellos_with_config(
        &state.data_dir,
        &state.own_cores_dir,
        &channels_bt,
    );
    native_core_hellos.retain(|emu, _| ident.permissions.allows_emulator(emu));
    let native_core_info = streams::native_core_info_with_config(
        &state.data_dir,
        &state.own_cores_dir,
        &channels_bt,
        state.native_cores.as_deref(),
        |emu| ident.permissions.allows_emulator(emu),
    );
    let default_stream_systems: Vec<&str> = streams::DEFAULT_STREAM_SYSTEMS
        .iter()
        .copied()
        .filter(|sys| ident.permissions.allows_system(sys))
        .collect();
    let gpu = streams::gpu_available();
    Json(serde_json::json!({
        "streaming_available": session_bin && !native_cores.is_empty(),
        "session_bin": session_bin,
        "gpu_available": gpu,
        "webtransport": state.wt.is_some(),
        "native_cores": native_cores,
        "native_systems": native_systems,
        "native_core_hellos": native_core_hellos,
        "native_core_info": native_core_info,
        "default_stream_systems": default_stream_systems,
    }))
    .into_response()
}

async fn api_list_streams(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.capabilities.allow_stream {
        return Json(Vec::<streams::StreamSummary>::new()).into_response();
    }
    let mut visible = state
        .streams
        .list_visible(&ident.profile_id, ident.is_admin);
    let list = state.shelf.list();
    let kids_keys = kids_keys_for(&state, &ident);
    visible.retain(|s| {
        let is_own = s.host_profile_id == ident.profile_id;
        if !is_own && !ident.capabilities.allow_multiplayer {
            return false;
        }
        if !ident.permissions.allows_system(&s.system) {
            return false;
        }
        if ident.role == access::Role::Kids {
            return list.file(&s.game_id).is_some_and(|e| {
                ident
                    .permissions
                    .check_game(&s.game_id, e, &kids_keys)
                    .is_ok()
            });
        }
        true
    });
    Json(visible).into_response()
}

async fn api_launch_stream(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<StreamLaunchReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.capabilities.allow_stream {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "streaming disabled for this key" })),
        )
            .into_response();
    }
    if req.multiplayer && !ident.capabilities.allow_multiplayer {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "multiplayer disabled for this key" })),
        )
            .into_response();
    }
    if let Err(resp) = check_game_access(&state, &ident, &req.game_id) {
        return resp;
    }
    if !state.rate_limiter.allow(
        &format!("stream:{}", ident.profile_id),
        10,
        std::time::Duration::from_secs(60),
    ) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "too many stream launches, try again shortly" })),
        )
            .into_response();
    }
    let host = rooms::Host {
        profile_id: ident.profile_id,
        name: ident.profile_name,
        stream_settings: req.stream_settings,
        persist_saves: ident.permissions.allow_save_sync,
    };
    match start_stream(
        &state,
        &host,
        &req.game_id,
        req.settings,
        req.use_cpu,
        req.multiplayer,
        false,
    )
    .await
    {
        Ok(summary) => (StatusCode::CREATED, Json(summary)).into_response(),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct RoomOpenReq {
    game_id: String,
    #[serde(default)]
    settings: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    stream_settings: serde_json::Map<String, serde_json::Value>,
    /// Whether every profile of the server sees it in the list of live rooms.
    #[serde(default)]
    listed: bool,
    /// Whether signed-in profiles enter immediately without waiting for host approval.
    #[serde(default)]
    open: bool,
    #[serde(default)]
    use_cpu: Option<bool>,
}

/// What a room's host is told of it: the room, the stream that it plays now, and its links' tokens.
fn room_reply(room: &rooms::Room) -> serde_json::Value {
    let links = if room.solo_only {
        serde_json::json!({ "play": "", "watch": "", "disabled": true })
    } else {
        serde_json::to_value(room.links()).unwrap_or_default()
    };
    serde_json::json!({ "room": room.id, "stream": room.stream(), "links": links })
}

/// `POST /api/rooms`: starts a game on the server, in a room that the caller hosts.
async fn api_open_room(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RoomOpenReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.capabilities.allow_stream {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "streaming disabled for this key" })),
        )
            .into_response();
    }
    if (req.listed || req.open) && !ident.capabilities.allow_multiplayer {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "multiplayer disabled for this key" })),
        )
            .into_response();
    }
    if let Err(resp) = check_game_access(&state, &ident, &req.game_id) {
        return resp;
    }
    if !state.rate_limiter.allow(
        &format!("stream:{}", ident.profile_id),
        10,
        std::time::Duration::from_secs(60),
    ) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "too many stream launches, try again shortly" })),
        )
            .into_response();
    }
    let solo_only = !ident.capabilities.allow_multiplayer;
    let host = rooms::Host {
        profile_id: ident.profile_id,
        name: ident.profile_name,
        stream_settings: req.stream_settings,
        persist_saves: ident.permissions.allow_save_sync,
    };
    let stream = match start_stream(
        &state,
        &host,
        &req.game_id,
        req.settings,
        req.use_cpu,
        req.listed,
        true,
    )
    .await
    {
        Ok(summary) => summary,
        Err(resp) => return resp,
    };
    match state
        .rooms
        .open(stream, host, req.listed, req.open, &req.game_id, solo_only)
    {
        Ok(room) => (StatusCode::CREATED, Json(room_reply(&room))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

/// `GET /api/rooms`: the live rooms that the caller sees.
async fn api_list_rooms(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match check_auth(&state, &headers) {
        Ok(ident) => Json(rooms_for(&state, &ident)).into_response(),
        Err(resp) => resp,
    }
}

/// The room that a host's request is for.
fn hosted_room(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<Arc<rooms::Room>, Response> {
    let ident = check_auth(state, headers)?;
    let room = state
        .rooms
        .get(id)
        .ok_or_else(|| not_found("room not found"))?;
    if room.host.profile_id != ident.profile_id && !ident.is_admin {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "only the room's host may" })),
        )
            .into_response());
    }
    Ok(room)
}

/// `GET /api/rooms/{id}`: the room and its stream, for its host.
async fn api_room(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match hosted_room(&state, &headers, &id) {
        Ok(room) => Json(room_reply(&room)).into_response(),
        Err(resp) => resp,
    }
}

/// `DELETE /api/rooms/{id}`: its host ends it, and its game.
async fn api_end_room(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match hosted_room(&state, &headers, &id) {
        Ok(room) => {
            state.rooms.end(&room);
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        Err(resp) => resp,
    }
}

/// `GET /api/rooms/{id}/state`: the state of the room's game as it is now, for its host, as bytes.
async fn api_room_state(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if !ident.permissions.can_use_save_states() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response();
    }
    let room = match hosted_room(&state, &headers, &id) {
        Ok(room) => room,
        Err(resp) => return resp,
    };
    let stream = room.stream();
    match state
        .streams
        .save_state_bytes(&stream.id, &stream.host_profile_id, true, 0)
        .await
    {
        Ok((.., bytes)) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

/// `PUT /api/rooms/{id}/state`: the room's game goes on from these bytes of a state, for its host.
async fn api_room_load_state(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if !ident.permissions.can_use_save_states() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response();
    }
    let room = match hosted_room(&state, &headers, &id) {
        Ok(room) => room,
        Err(resp) => return resp,
    };
    let stream = room.stream();
    let name = auth::random_hex(8).unwrap_or_else(|_| "state".into());
    let path = state
        .data_dir
        .join("run")
        .join(format!("state-in-{name}.state"));
    if let Err(e) = std::fs::write(&path, &body) {
        return failed(e.to_string());
    }
    let loaded = state
        .streams
        .load_state_file(&stream.id, &stream.host_profile_id, true, &path)
        .await;
    let _ = std::fs::remove_file(&path);
    match loaded {
        Ok(_) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct RoomJoinQuery {
    invite: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    client: String,
    #[serde(default)]
    wants: String,
}

/// `GET /api/rooms/{id}/ws`: someone's room socket. The host comes with their profile, anyone with
/// one of its links, and a profile that sees the room asks its host (`wants`: `player`, or to
/// watch), unless the room is open or let them in before: without `wants` they are again what they were.
async fn api_room_ws(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<RoomJoinQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(room) = state.rooms.get(&id) else {
        return not_found("room not found or access denied");
    };
    let ident = accounts::identify(&state, &headers);
    let invited = q.invite.as_deref().and_then(|token| room.invited(token));
    let rooms = Arc::clone(&state.rooms);
    let ws = ws.max_message_size(rooms::MESSAGE_MAX);
    // An invite says what its holder is in the room, whoever they are signed in as; someone signed
    // in goes by their profile's name.
    let Some(ident) = ident else {
        let Some(coming) = invited else {
            return not_found("room not found or access denied");
        };
        let who = rooms::Comer {
            profile: None,
            name: q.name,
            client: q.client,
            by_link: true,
        };
        return ws.on_upgrade(move |socket| rooms::room_socket(rooms, room, socket, who, coming));
    };
    let profile = &ident.profile_id;
    let wants = match q.wants.as_str() {
        "player" => Role::Player,
        "" => room.let_in_as(profile).unwrap_or(Role::Viewer),
        _ => Role::Viewer,
    };
    let shut = |ws: WebSocketUpgrade, why: String| {
        ws.on_upgrade(move |socket| rooms::shut_socket(socket, why))
    };
    let by_link = invited.is_some();
    // How they come in at once; none when the host is asked.
    let coming = if let Some(coming) = invited {
        if let Some(why) = room.refusal(profile) {
            return shut(ws, why);
        }
        Some(coming)
    } else if *profile == room.host.profile_id {
        if !ident.capabilities.allow_stream {
            return not_found("room not found or access denied");
        }
        Some(rooms::Coming::Host)
    } else if !ident.capabilities.allow_multiplayer
        || !ident.capabilities.allow_stream
        || check_game_access(&state, &ident, &room.stream().game_id).is_err()
    {
        return not_found("room not found or access denied");
    } else {
        match room.door(profile, wants) {
            rooms::Door::Open if wants == Role::Player => Some(rooms::Coming::Player),
            rooms::Door::Open => Some(rooms::Coming::Viewer),
            rooms::Door::Knock if rooms.may_ask(profile) => None,
            rooms::Door::Knock => {
                return shut(ws, "You asked many times. Try again in a minute.".into());
            }
            rooms::Door::Shut(why) => return shut(ws, why),
            rooms::Door::Unseen => return not_found("room not found or access denied"),
        }
    };
    let who = rooms::Comer {
        profile: Some(profile.clone()),
        name: ident.profile_name.clone(),
        client: q.client,
        by_link,
    };
    ws.on_upgrade(move |socket| {
        gate::while_good(state, Some(ident), async move {
            match coming {
                Some(coming) => rooms::room_socket(rooms, room, socket, who, coming).await,
                None => rooms::knock_socket(rooms, room, socket, who, wants).await,
            }
        })
    })
}

#[derive(Deserialize)]
struct TicketQuery {
    ticket: String,
}

/// Someone in a room, what says when they no longer are, and the socket of the game that it plays.
struct Ticketed {
    room: Arc<rooms::Room>,
    member: Member,
    here: tokio::sync::watch::Receiver<()>,
    socket: PathBuf,
}

/// Someone in a room, by their ticket.
fn ticketed(state: &AppState, id: &str, ticket: &str) -> Result<Ticketed, Response> {
    let refused = || not_found("room not found or access denied");
    let room = state.rooms.get(id).ok_or_else(refused)?;
    let (member, here) = room.ticketed(ticket).ok_or_else(refused)?;
    let socket = room.socket(&state.streams).ok_or_else(refused)?;
    Ok(Ticketed {
        room,
        member,
        here,
        socket,
    })
}

/// `GET /api/rooms/{id}/media`: the stream of the room's game, for anyone in it.
async fn api_room_media(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TicketQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    match ticketed(&state, &id, &q.ticket) {
        Ok(who) => ws.max_message_size(rooms::MESSAGE_MAX).on_upgrade(move |client| async move {
            tokio::select! {
                () = streams::proxy_unix_ws(client, who.socket, "/api/websockets".into(), None) => {}
                () = rooms::gone(who.here) => {}
            }
        }),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct WtProbeQuery {
    #[serde(default)]
    invite: String,
    #[serde(default)]
    room: String,
    #[serde(default)]
    ticket: String,
}

#[derive(Deserialize)]
struct WtLineQuery {
    #[serde(default)]
    wt: String,
}

/// `POST /api/webtransport/probe`: issues a short-lived WebTransport offer for the client UDP
/// smoke test. Returns `204 No Content` when WebTransport is disabled on this server.
async fn api_wt_probe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<WtProbeQuery>,
) -> Response {
    let allowed = accounts::identify(&state, &headers).is_some()
        || (!q.invite.is_empty() && state.rooms.has_invite(&q.invite))
        || (!q.room.is_empty()
            && !q.ticket.is_empty()
            && ticketed(&state, &q.room, &q.ticket).is_ok());
    if !allowed {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    let Some(wt) = &state.wt else {
        return StatusCode::NO_CONTENT.into_response();
    };
    match wt.offer(wt::TicketKind::Probe) {
        Ok(offer) => Json(offer).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

/// `POST /api/rooms/{id}/webtransport`: issues a one-time WebTransport offer for a room member's
/// media stream. Returns `204 No Content` when WebTransport is disabled on this server.
async fn api_room_wt(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TicketQuery>,
) -> Response {
    let who = match ticketed(&state, &id, &q.ticket) {
        Ok(who) => who,
        Err(resp) => return resp,
    };
    let Some(wt) = &state.wt else {
        return StatusCode::NO_CONTENT.into_response();
    };
    match wt.offer(wt::TicketKind::Session {
        socket: who.socket,
        here: Some(who.here),
    }) {
        Ok(offer) => Json(offer).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

/// `GET /api/rooms/{id}/webtransport/line`: companion liveness WebSocket for a room WebTransport
/// session.
async fn api_room_wt_line(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WtLineQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(wt) = state.wt.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !wt.has_line(&q.wt) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let ticket = q.wt;
    ws.on_upgrade(move |socket| async move { wt.watch_line(&ticket, socket).await })
}

/// `POST /api/streams/{id}/webtransport`: issues a one-time WebTransport offer for a direct stream.
async fn api_stream_wt(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let (_who, sock) = match resolve_stream_socket(&state, &headers, &id) {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let Some(wt) = &state.wt else {
        return StatusCode::NO_CONTENT.into_response();
    };
    match wt.offer(wt::TicketKind::Session {
        socket: sock,
        here: None,
    }) {
        Ok(offer) => Json(offer).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

/// `GET /api/streams/{id}/webtransport/line`: companion liveness WebSocket for a stream
/// WebTransport session.
async fn api_stream_wt_line(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<WtLineQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(resp) = resolve_stream_socket(&state, &headers, &id) {
        return resp;
    }
    let Some(wt) = state.wt.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !wt.has_line(&q.wt) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let ticket = q.wt;
    ws.on_upgrade(move |socket| async move { wt.watch_line(&ticket, socket).await })
}

/// `GET /api/rooms/{id}/game`: the room's game, as its holder may drive it (`rooms::game_socket`).
async fn api_room_game(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TicketQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    match ticketed(&state, &id, &q.ticket) {
        Ok(who) => ws
            .max_message_size(rooms::MESSAGE_MAX)
            .on_upgrade(move |client| {
                rooms::game_socket(who.room, who.member, who.here, client, who.socket)
            }),
        Err(resp) => resp,
    }
}

/// Starts a game on the server for a profile, with the save that the profile uses for it.
async fn start_stream(
    state: &AppState,
    host: &rooms::Host,
    game_id: &str,
    settings: serde_json::Map<String, serde_json::Value>,
    use_cpu: Option<bool>,
    multiplayer: bool,
    for_room: bool,
) -> Result<streams::StreamSummary, Response> {
    let entry = match state.shelf.list().file(game_id).cloned() {
        Some(e) => e,
        None => return Err(not_found("game not found")),
    };
    let sys = &frontend::SYSTEMS[entry.system];
    let Some(cat) = frontend::cores::by_folder(sys.folder) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "unknown system" })),
        )
            .into_response());
    };
    let key = save_key(state, game_id).await?;
    let (initial_save, initial_cards, initial_files) = if !host.persist_saves {
        (None, Vec::new(), None)
    } else {
        let db = state.db();
        let read_in_use = |save_key: &str, kind: &str| {
            saves::in_use(&db, &host.profile_id, save_key, kind)
                .and_then(|s| saves::bytes(&db, &state.saves_dir, &host.profile_id, s.id))
        };
        let battery = if streams::has_battery_save(sys.folder) {
            read_in_use(&key, "battery")
        } else {
            None
        };
        let cards = if streams::uses_memcards(sys.folder) {
            [1u32, 2]
                .into_iter()
                .map(|slot| {
                    let card_key = shelf::card_key(&entry, slot);
                    let initial = read_in_use(&card_key, "memcard");
                    streams::StagedCard {
                        slot,
                        save_key: card_key,
                        initial,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let files = if sys.folder == "xbox" {
            key.strip_prefix("xbox-")
                .filter(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|title_id| streams::StagedFiles::XboxTitle {
                    title_id: title_id.to_owned(),
                    initial: read_in_use(&key, "files"),
                })
        } else if sys.folder == "nx2" {
            Some(streams::StagedFiles::Directory {
                subdir: "saves".into(),
                initial: read_in_use(&key, "files"),
            })
        } else {
            None
        };
        (battery, cards, files)
    };
    let params = streams::LaunchParams {
        game_id: game_id.to_owned(),
        save_key: key,
        game_path: entry.path.clone(),
        title: entry.name(),
        system: sys.folder.to_owned(),
        emulator_id: cat.emulator_id.to_owned(),
        host_profile_id: host.profile_id.clone(),
        host_profile_name: host.name.clone(),
        multiplayer,
        for_room,
        use_cpu,
        settings,
        stream_settings: host.stream_settings.clone(),
        persist_saves: host.persist_saves,
        initial_save,
        initial_cards,
        initial_files,
        now_secs: now_secs(),
    };
    state.streams.launch(params).await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response()
    })
}

async fn api_patch_stream(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<StreamPatchReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if req.multiplayer && !ident.capabilities.allow_multiplayer {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "multiplayer disabled for this key" })),
        )
            .into_response();
    }
    match state
        .streams
        .set_multiplayer(&id, &ident.profile_id, ident.is_admin, req.multiplayer)
    {
        Ok(summary) => Json(summary).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

async fn api_stream_flush_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    match state
        .streams
        .flush_save(&id, &ident.profile_id, ident.is_admin)
        .await
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct StreamSaveStateReq {
    slot: usize,
    #[serde(default)]
    replaces: Option<i64>,
}

async fn api_stream_save_state(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<StreamSaveStateReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if !ident.permissions.can_use_save_states() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response();
    }
    let (host_profile, save_key, emu, play_session, bytes) = match state
        .streams
        .save_state_bytes(&id, &ident.profile_id, ident.is_admin, req.slot)
        .await
    {
        Ok(v) => v,
        Err((code, msg)) => {
            return (
                StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response();
        }
    };
    let note = format!("slot-{}", req.slot);
    let new = saves::NewSave {
        profile: &host_profile,
        game: &save_key,
        kind: "state",
        note: &note,
        device: "stream",
        core: &emu,
        build: "",
        session: &play_session,
        at: now_secs(),
        use_it: false,
        replaces: req.replaces,
    };
    let saved = {
        let db = state.db();
        saves::keep(&db, &state.saves_dir, &new, &bytes)
    };
    match saved {
        Ok(save) => {
            state.live.saves_changed(&host_profile, &save_key);
            (StatusCode::CREATED, Json(save)).into_response()
        }
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
struct StreamLoadStateReq {
    save_id: i64,
}

async fn api_stream_load_state(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<StreamLoadStateReq>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if !ident.permissions.allow_save_sync {
        return save_sync_disabled();
    }
    if !ident.permissions.can_use_save_states() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "save states disabled for this key" })),
        )
            .into_response();
    }
    if let Err(resp) = check_save_id_access(&state, &ident, req.save_id) {
        return resp;
    }
    let path = {
        let db = state.db();
        saves::path_of(&db, &state.saves_dir, &ident.profile_id, req.save_id)
    };
    let Some(path) = path else {
        return not_found("save state not found");
    };
    match state
        .streams
        .load_state_file(&id, &ident.profile_id, ident.is_admin, &path)
        .await
    {
        Ok(loaded) => Json(serde_json::json!({ "ok": true, "loaded": loaded })).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

async fn api_delete_stream(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let ident = match check_auth(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    match state.streams.stop(&id, &ident.profile_id, ident.is_admin) {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

/// Who opens a stream's own socket, and where it is.
fn resolve_stream_socket(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<(auth::AuthIdentity, PathBuf), Response> {
    let ident = check_auth(state, headers)?;
    if !ident.capabilities.allow_stream {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "streaming disabled for this key" })),
        )
            .into_response());
    }
    let socket = state
        .streams
        .socket_for(id, &ident.profile_id, ident.is_admin)
        .ok_or_else(|| not_found("stream session not found or access denied"))?;
    Ok((ident, socket))
}

async fn api_stream_ws(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let (who, sock) = match resolve_stream_socket(&state, &headers, &id) {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let proto = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let ws = if let Some(p) = &proto {
        ws.protocols([p.clone()])
    } else {
        ws
    };
    ws.on_upgrade(move |socket| {
        gate::while_good(
            state,
            Some(who),
            streams::proxy_unix_ws(socket, sock, "/api/websockets".into(), proto),
        )
    })
}

async fn api_stream_game_ws(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let (who, sock) = match resolve_stream_socket(&state, &headers, &id) {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    ws.on_upgrade(move |socket| {
        gate::while_good(
            state,
            Some(who),
            streams::proxy_unix_ws(socket, sock, "/api/game".into(), None),
        )
    })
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

/// Where everything is kept: keys, people and saves. By default that is the person's own folder for
/// the data of programs, and never the one that it was started in, which may be shared or published.
fn data_dir() -> PathBuf {
    let set = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    set("EMUSERVER_DATA_DIR")
        .or_else(|| {
            Some(
                set("XDG_DATA_HOME")
                    .or_else(|| set("LOCALAPPDATA"))?
                    .join("emuserver"),
            )
        })
        .or_else(|| Some(set("HOME")?.join(".local/share/emuserver")))
        .expect("set EMUSERVER_DATA_DIR to the folder for its data")
}

fn run_key_cli(args: &[String]) -> i32 {
    let data_dir = data_dir();
    let db_path = data_dir.join("emuserver.sqlite");
    let conn = match init_db(&db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let now = now_secs();
    if let Err(e) = admin::init_tables(&conn, now) {
        eprintln!("error: {e}");
        return 1;
    }
    let sub = args.first().map(String::as_str).unwrap_or("help");
    match sub {
        "list" => {
            let as_json = args.iter().any(|a| a == "--json");
            let keys = admin::list_keys(&conn, now);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&keys).unwrap_or_else(|_| "[]".into())
                );
            } else if keys.is_empty() {
                println!("No active keys.");
            } else {
                for k in keys {
                    let systems = k
                        .permissions
                        .allowed_systems
                        .as_ref()
                        .map_or_else(|| "all".into(), |s| s.join(","));
                    let kind = if k.is_profile_key { "profile" } else { "app" };
                    println!(
                        "{}\t{}\tkind={}\trole={}\tprofile={}\tweb={}\tapp={}\tstream={}\tdownload={}\tsave_sync={}\tsystems={}\tstate={}",
                        k.id,
                        k.name,
                        kind,
                        k.role.as_str(),
                        k.profile_id,
                        k.permissions.allow_web,
                        k.permissions.allow_app,
                        k.permissions.allow_stream,
                        k.permissions.allow_download,
                        k.permissions.allow_save_sync,
                        systems,
                        k.state
                    );
                }
            }
            0
        }
        "revoke" => {
            let Some(id) = args.get(1) else {
                eprintln!("usage: emuserver key revoke <key-id>");
                return 2;
            };
            if admin::revoke_key(&conn, id) {
                println!("Revoked key {id}");
                0
            } else {
                eprintln!("error: key not found: {id}");
                1
            }
        }
        "create" => {
            let mut req = CreateKeyReq::default();
            let mut as_json = false;
            let mut i = 1;
            let parse_bool = |raw: &str| -> Result<bool, String> {
                match raw.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" => Ok(true),
                    "false" | "0" | "no" | "off" => Ok(false),
                    _ => Err(format!("invalid boolean value: {raw}")),
                }
            };
            while i < args.len() {
                let flag = args[i].as_str();
                if flag == "--json" {
                    as_json = true;
                    i += 1;
                    continue;
                }
                let next = |idx: usize| -> Result<&str, String> {
                    args.get(idx + 1)
                        .map(String::as_str)
                        .ok_or_else(|| format!("missing value for {flag}"))
                };
                let parsed: Result<(), String> = match flag {
                    "--name" => next(i).map(|v| req.name = v.to_owned()),
                    "--profile" => next(i).map(|v| req.profile_id = Some(v.to_owned())),
                    "--client" => next(i).map(|v| req.client = Some(v.to_owned())),
                    "--role" => next(i).and_then(|v| {
                        access::Role::parse(v)
                            .map(|r| req.role = Some(r))
                            .ok_or_else(|| format!("invalid role: {v} (expected admin|user|kids)"))
                    }),
                    "--can-issue-keys" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.can_issue_keys = Some(v)),
                    "--web" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.allow_web = Some(v)),
                    "--app" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.allow_app = Some(v)),
                    "--stream" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.allow_stream = Some(v)),
                    "--download" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.allow_download = Some(v)),
                    "--multiplayer" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.allow_multiplayer = Some(v)),
                    "--save-sync" => next(i)
                        .and_then(parse_bool)
                        .map(|v| req.allow_save_sync = Some(v)),
                    "--systems" => next(i).map(|v| {
                        let list = v
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect();
                        req.allowed_systems = Some(list);
                    }),
                    "--expires-days" => next(i).and_then(|v| {
                        v.parse::<i64>()
                            .map(|d| req.expires_days = Some(d))
                            .map_err(|_| format!("invalid expires-days: {v}"))
                    }),
                    other => Err(format!("unknown flag: {other}")),
                };
                if let Err(e) = parsed {
                    eprintln!("error: {e}");
                    return 2;
                }
                i += 2;
            }
            if req.name.trim().is_empty() {
                req.name = "CLI Key".into();
            }
            let target_profile = req.profile_id.clone().unwrap_or_else(|| "admin".into());
            let client = req.client.clone().unwrap_or_default();
            let Some(prof_policy) = admin::profile_policy(&conn, &target_profile) else {
                eprintln!("error: there is no such profile: {target_profile}");
                return 1;
            };
            let default_can_issue = if target_profile != "admin" {
                prof_policy.can_issue_keys
            } else {
                false
            };
            let (perms, explicit_role) = build_key_permissions(&req, &client, default_can_issue);
            match admin::create_key_with_permissions(
                &conn,
                admin::NewKey {
                    name: &req.name,
                    profile_id: &target_profile,
                    client: &client,
                    expires_days: req.expires_days,
                    permissions: perms,
                    explicit_role,
                    is_profile_key: false,
                },
                now,
            ) {
                Ok((info, key)) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "info": info,
                                "key": key,
                            }))
                            .unwrap_or_default()
                        );
                    } else {
                        println!("id: {}", info.id);
                        println!("role: {}", info.role.as_str());
                        println!("profile: {}", info.profile_id);
                        println!("key: {key}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            }
        }
        _ => {
            eprintln!("Usage:");
            eprintln!("  emuserver key list [--json]");
            eprintln!("  emuserver key revoke <key-id>");
            eprintln!(
                "  emuserver key create --name <label> [--profile <id>] [--role admin|user|kids]"
            );
            eprintln!(
                "    [--can-issue-keys true|false] [--client app|web|any] [--web true|false] [--app true|false]"
            );
            eprintln!(
                "    [--stream true|false] [--download true|false] [--multiplayer true|false] [--save-sync true|false]"
            );
            eprintln!("    [--systems nes,snes] [--expires-days N] [--json]");
            0
        }
    }
}

#[tokio::main]
async fn main() {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = cli_args.first().map(String::as_str) {
        match cmd {
            "key" | "keys" => std::process::exit(run_key_cli(&cli_args[1..])),
            "-h" | "--help" | "help" => {
                eprintln!("emuserver {}", VERSION);
                eprintln!("Run with no arguments to start the server, or use:");
                eprintln!("  emuserver key <create|list|revoke> [options]");
                return;
            }
            _ => {}
        }
    }
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
    let bind: SocketAddr = std::env::var("EMUSERVER_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8000".into())
        .parse()
        .expect("invalid EMUSERVER_BIND");
    let data_dir = data_dir();
    let secure = std::env::var("EMUSERVER_HTTPS_BIND")
        .ok()
        .filter(|bind| !bind.is_empty())
        .map(|bind| {
            let bind: SocketAddr = bind.parse().expect("invalid EMUSERVER_HTTPS_BIND");
            let file = |set: &str, name: &str| {
                let own = std::env::var_os(set).filter(|path| !path.is_empty());
                own.map_or_else(|| data_dir.join("ssl").join(name), PathBuf::from)
            };
            (
                bind,
                file("EMUSERVER_CERT", "cert.pem"),
                file("EMUSERVER_KEY", "cert.key"),
            )
        });
    let cores_dir = env_path("EMUSERVER_CORES_DIR", "./cores");
    let web_dir = env_path("EMUSERVER_WEB_DIR", "./web");
    let roms_dirs = parse_roms_dirs();

    let (root_key, created) =
        auth::load_or_create_root_key(&data_dir).expect("root key initialization failed");
    let proxies = net::Proxies::from_env();
    tokio::spawn(proxies.clone().follow());
    let signin_env = signin::Settings::from_env();
    let root_key_hash = auth::sha256_hex(root_key.as_bytes());
    let saves_dir = data_dir.join("saves");
    let art_dir = data_dir.join("pictures");
    let _ = std::fs::create_dir_all(&saves_dir);
    let _ = std::fs::create_dir_all(&art_dir);
    let db_path = data_dir.join("emuserver.sqlite");
    let conn = init_db(&db_path).expect("database initialization failed");
    admin::init_tables(&conn, now_secs()).expect("admin table initialization failed");
    auth::tidy_sessions(&conn, &root_key_hash, now_secs());
    admin::seed_folders_if_empty(&conn, &roms_dirs, now_secs());
    let active_roms_dirs = admin::list_folders(&conn);
    let live = Arc::new(live::Live::default());
    let library = data_dir.join("library.sqlite");
    let (told, listed) = (live.clone(), live.clone());
    let desk = Desk::open(&data_dir, &library, move |to, tell| told.tell(to, &tell))
        .expect("the metadata cannot be opened");
    let channels: webcores::Channels = conn
        .query_row(
            "SELECT value FROM kv WHERE key = ?1",
            [CORE_CHANNELS],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let channels_map: HashMap<String, frontend::cores::Channel> =
        channels.iter().map(|(k, &v)| (k.clone(), v)).collect();
    // The native cores say what a disc is and power server-side streaming. Honor both `own-cores/`
    // and persisted channel overrides right from startup.
    let loaded = frontend::cores::reload_from_disk_with_channels(
        &data_dir,
        &[cores_dir.clone()],
        &channels_map,
    )
    .total;
    let online = std::env::var("EMUSERVER_CORE_DOWNLOADS").map_or(true, |v| v.trim() != "off");
    let native_cores = online.then(|| {
        Arc::new(frontend::cores::CoreUpdater::with_own_dirs(
            data_dir.clone(),
            vec![cores_dir.clone()],
            channels_map,
        ))
    });
    let came = live.clone();
    let web_cores = Arc::new(webcores::WebCores::open(
        &data_dir,
        &cores_dir,
        online,
        channels,
        move || {
            came.library_changed();
        },
    ));
    let wants = web_cores.clone();
    let stream_native_cores = streams::find_session_bin().is_some();
    let shelf = shelf::Shelf::open(
        &library,
        active_roms_dirs.clone(),
        native_cores.clone(),
        web_cores.channels_handle(),
        stream_native_cores,
        move |list| {
            wants.want(list.emulators());
            listed.library_changed();
        },
    )
    .expect("the library cannot be opened");

    eprintln!("emuserver {}", VERSION);
    eprintln!("  bind:      http://{bind}");
    if let Some((bind, ..)) = &secure {
        eprintln!("             https://{bind}");
    }
    eprintln!("  data dir:  {}", data_dir.display());
    eprintln!("  own cores: {}", cores_dir.display());
    eprintln!(
        "  native cores: {loaded} (downloads {})",
        if online { "on" } else { "off" }
    );
    eprintln!("  web dir:   {}", web_dir.display());
    eprintln!(
        "  roms dirs: {} (read-only)",
        active_roms_dirs
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
    );
    if created {
        eprintln!("  server key: made, and in {}/root_key", data_dir.display());
    } else {
        eprintln!("  server key: loaded from {}/root_key", data_dir.display());
    }
    if !signin_env.root_sign_in {
        eprintln!("  server key: does not sign in (EMUSERVER_ROOT_SIGN_IN=false)");
    }
    if !proxies.is_empty() {
        eprintln!("  trusted proxies: {}", proxies.text());
    }
    if signin_env.proxy_enabled()
        && net::set_public_url().is_none()
        && !signin_env.proxy_auth_unchecked
    {
        eprintln!("  proxy sign-in: off until EMUSERVER_PUBLIC_URL is set");
    }

    let db = Arc::new(Mutex::new(conn));
    let save_db = Arc::clone(&db);
    let save_dir_cb = saves_dir.clone();
    let save_live = Arc::clone(&live);
    let on_stream_save: streams::SaveCallback =
        Arc::new(move |profile, game, kind, emu, session, bytes| {
            let conn = save_db
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if admin::profile_role(&conn, profile).is_none() {
                return;
            }
            let new = saves::NewSave {
                profile,
                game,
                kind,
                note: "stream",
                device: "Stream",
                core: emu,
                build: VERSION,
                session,
                at: now_secs(),
                use_it: true,
                replaces: None,
            };
            match saves::keep(&conn, &save_dir_cb, &new, bytes) {
                Ok(_) => save_live.saves_changed(profile, game),
                Err(e) => {
                    eprintln!("[emuserver] failed to persist stream {kind} save for {game}: {e}")
                }
            }
        });
    let rooms_slot: Arc<std::sync::OnceLock<std::sync::Weak<rooms::Rooms>>> =
        Arc::new(std::sync::OnceLock::new());
    let rooms_for_streams = Arc::clone(&rooms_slot);
    let on_stream_change: streams::ChangeCallback = Arc::new(move || {
        if let Some(rooms) = rooms_for_streams.get().and_then(std::sync::Weak::upgrade) {
            rooms.sweep();
        }
    });
    let streams_reg = streams::Streams::with_core_config(
        data_dir.clone(),
        cores_dir.clone(),
        web_cores.channels_handle(),
        on_stream_save,
        on_stream_change,
    );

    eprintln!(
        "  streaming: session_bin={}, gpu={}",
        streams::find_session_bin().map_or_else(|| "missing".into(), |p| p.display().to_string()),
        streams::gpu_available(),
    );

    let app_slot: Arc<std::sync::OnceLock<std::sync::Weak<AppState>>> =
        Arc::new(std::sync::OnceLock::new());
    let app_for_rooms = Arc::clone(&app_slot);
    let launcher: rooms::Launcher = Arc::new(move |game_id, host| {
        let app = app_for_rooms.get().and_then(std::sync::Weak::upgrade);
        Box::pin(async move {
            let Some(app) = app else {
                return Err("the server is stopping".to_owned());
            };
            start_stream(
                &app,
                &host,
                &game_id,
                serde_json::Map::new(),
                None,
                false,
                true,
            )
            .await
            .map_err(|_| "it could not be started on the server".to_owned())
        })
    });
    let rooms_reg = rooms::Rooms::new(Arc::clone(&streams_reg), launcher, rooms::Times::from_env());
    let wt_enabled_env = std::env::var("EMUSERVER_WEBTRANSPORT")
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "yes"
            )
        });
    let wt_port_env = std::env::var("EMUSERVER_WEBTRANSPORT_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p != 0);
    let wt_server = if wt_enabled_env || wt_port_env.is_some() {
        let base_addr = secure.as_ref().map_or(bind, |(b, _, _)| *b);
        let wt_bind = SocketAddr::new(base_addr.ip(), wt_port_env.unwrap_or(base_addr.port()));
        match wt::WebTransport::bind(wt_bind, wt_port_env) {
            Ok(wt) => {
                eprintln!(
                    "  webtransport: udp://{wt_bind}{}",
                    wt_port_env.map_or_else(String::new, |p| format!(" (advertised port {p})"))
                );
                rooms_reg.set_webtransport(true);
                Some(wt)
            }
            Err(e) => {
                eprintln!("  webtransport: failed to bind udp://{wt_bind}: {e} (disabled)");
                None
            }
        }
    } else {
        None
    };
    let _ = rooms_slot.set(Arc::downgrade(&rooms_reg));
    let state = Arc::new(AppState {
        db,
        root_key_hash,
        data_dir,
        own_cores_dir: cores_dir,
        web_cores,
        native_cores,
        pages: web::Pages::default(),
        saves_dir,
        art_dir,
        web_dir,
        shelf,
        desk: Arc::new(desk),
        live,
        streams: Arc::clone(&streams_reg),
        rooms: rooms_reg,
        wt: wt_server,
        rate_limiter: Arc::new(streams::RateLimiter::default()),
        lockout: lockout::Lockout::from_env(),
        proxies,
        signin_env,
        oidc: Arc::new(oidc::Oidc::default()),
        proxy_check: Arc::new(proxy_auth::Check::new(net::set_public_url())),
    });

    let _ = app_slot.set(Arc::downgrade(&state));
    let teller = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            teller.rooms.changed().await;
            // One change often comes with others: they are told once.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            teller.tell_rooms();
        }
    });
    let app = Router::new()
        .route("/api/me", get(api_me))
        .route(
            "/api/auth/login",
            post(api_login).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/api/auth/logout", post(api_logout))
        .route("/api/auth/config", get(accounts::api_auth_config))
        .route(proxy_auth::CHECK_PATHS[0], get(accounts::api_proxy_check))
        .route(proxy_auth::CHECK_PATHS[1], get(accounts::api_proxy_check))
        .route("/api/auth/oidc/login", get(accounts::api_oidc_login))
        .route("/api/auth/oidc/callback", get(accounts::api_oidc_callback))
        .route(
            "/api/server/signin",
            get(accounts::api_signin_get).put(accounts::api_signin_put),
        )
        .route("/api/server/signin/test", post(accounts::api_signin_test))
        .route("/api/cores", get(api_cores))
        .route("/api/cores/coming", get(api_cores_coming))
        .route("/api/cores/refresh", post(api_cores_refresh))
        .route("/api/cores/check", post(api_cores_check))
        .route(
            "/api/cores/{id}/channel",
            axum::routing::put(api_core_channel),
        )
        .route("/api/cores/{id}/gpu.mjs", get(api_core_gpu_mjs))
        .route("/api/cores/{id}", get(api_core_wasm))
        .route("/api/games", get(api_games))
        .route("/api/games/{id}/rom", get(api_game_rom))
        .route("/api/games/{id}/files", get(api_game_files))
        .route("/api/games/{id}/files/{*name}", get(api_game_file))
        .route("/api/plays/{id}", post(api_record_play))
        .route(
            "/api/games/{id}/saves",
            get(api_list_saves).post(api_upload_save),
        )
        .route("/api/games/{id}/saves/latest", get(api_save_latest))
        .route("/api/saves", get(api_all_saves))
        .route(
            "/api/saves/{id}",
            get(api_save_version).delete(api_delete_save),
        )
        .route("/api/saves/{id}/use", post(api_use_save))
        .route(
            "/api/saves/{id}/picture",
            get(api_save_picture).put(api_give_save_picture),
        )
        .route("/api/library/rescan", post(api_rescan))
        .route("/api/server/rescan", post(api_rescan))
        .route("/api/server/info", get(api_server_info))
        .route(
            "/api/server/profiles",
            get(api_server_list_profiles).post(api_server_create_profile),
        )
        .route(
            "/api/server/profiles/{id}",
            axum::routing::delete(api_server_delete_profile).patch(accounts::api_profile_patch),
        )
        .route(
            "/api/server/profiles/{id}/keys",
            axum::routing::delete(api_server_revoke_profile_keys),
        )
        .route(
            "/api/server/profiles/{id}/regenerate-key",
            post(api_server_regenerate_profile_key),
        )
        .route(
            "/api/server/folders",
            post(api_server_add_folder).delete(api_server_remove_folder),
        )
        .route(
            "/api/server/keys",
            get(api_server_list_keys).post(api_server_create_key),
        )
        .route(
            "/api/server/keys/{id}",
            patch(api_server_patch_key).delete(api_server_revoke_key),
        )
        .route("/api/kids/config", get(api_kids_config))
        .route(
            "/api/kids/games",
            get(api_kids_list_games)
                .post(api_kids_add_game)
                .put(api_kids_replace_games)
                .delete(api_kids_remove_game),
        )
        .route("/api/events", get(api_events))
        .route("/api/meta/ask", post(api_meta_ask))
        .route("/api/streams/capabilities", get(api_stream_capabilities))
        .route("/api/webtransport/probe", post(api_wt_probe))
        .route(
            "/api/streams",
            get(api_list_streams).post(api_launch_stream),
        )
        .route(
            "/api/streams/{id}",
            patch(api_patch_stream).delete(api_delete_stream),
        )
        .route("/api/streams/{id}/save", post(api_stream_flush_save))
        .route("/api/streams/{id}/state/save", post(api_stream_save_state))
        .route("/api/streams/{id}/state/load", post(api_stream_load_state))
        .route("/api/streams/{id}/ws", get(api_stream_ws))
        .route("/api/streams/{id}/webtransport", post(api_stream_wt))
        .route(
            "/api/streams/{id}/webtransport/line",
            get(api_stream_wt_line),
        )
        .route("/api/streams/{id}/game", get(api_stream_game_ws))
        .route("/api/rooms", get(api_list_rooms).post(api_open_room))
        .route("/api/rooms/{id}", get(api_room).delete(api_end_room))
        .route("/api/rooms/{id}/ws", get(api_room_ws))
        .route(
            "/api/rooms/{id}/state",
            get(api_room_state).put(api_room_load_state),
        )
        .route("/api/rooms/{id}/media", get(api_room_media))
        .route("/api/rooms/{id}/webtransport", post(api_room_wt))
        .route("/api/rooms/{id}/webtransport/line", get(api_room_wt_line))
        .route("/api/rooms/{id}/game", get(api_room_game))
        .route("/api/settings", get(api_get_settings).put(api_put_settings))
        .route("/api/files", get(api_get_files).put(api_put_files))
        .route("/api/hotkeys", get(api_get_hotkeys).put(api_put_hotkeys))
        .route("/api/art/{*key}", get(api_art))
        .route("/api/docs/{repo}/{*path}", get(api_docs))
        .route("/", get(serve_index))
        .route("/{*path}", get(serve_static))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            gate::gate,
        ))
        // Every request carries the address it came from, which a client cannot make up.
        .layer(axum::middleware::from_fn(net::stamp_peer))
        .with_state(Arc::clone(&state));

    tokio::spawn(gate::look(state));
    if let Some((bind, cert, key)) = secure {
        tokio::spawn(serve_secure(app.clone(), bind, cert, key));
    }
    // What says that a request came over this server's own HTTPS is never taken from a client.
    let plain = app.layer(axum::middleware::from_fn(net::mark_plain));
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .expect("failed to bind");
    tokio::select! {
        done = async {
            axum::serve(NoDelayTcpListener(listener), plain.into_make_service_with_connect_info::<net::Peer>()).await
        } => done.expect("server error"),
        () = told_to_stop() => {
            eprintln!("emuserver stops");
            streams_reg.stop_all();
        }
    }
}

/// [`axum::serve::Listener`] wrapper that enables `TCP_NODELAY` on every accepted connection so
/// low-resolution game stream WebSocket frames flush immediately without hitting Linux's 40 ms
/// Nagle + delayed-ACK stall.
struct NoDelayTcpListener(tokio::net::TcpListener);

impl axum::serve::Listener for NoDelayTcpListener {
    type Io = tokio::net::TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    return (stream, addr);
                }
                Err(err) => {
                    log::warn!("tcp accept error: {err}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// What the plain listener gives [`net::stamp_peer`]: the address of the other end.
impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, NoDelayTcpListener>>
    for net::Peer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, NoDelayTcpListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

/// Waits until this program is asked to end, as a container's is when it is stopped.
async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut end) = signal(SignalKind::terminate()) else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = end.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

/// HTTPS with a certificate and its key. Any certificate that fits the key will do, also one of X.509
/// version 1, which the library itself would not take.
fn certificate(cert: &Path, key: &Path) -> Result<Arc<rustls::ServerConfig>, String> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    #[expect(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let chain = CertificateDer::pem_file_iter(cert)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| e.to_string())?;
    if chain.is_empty() {
        return Err("there is no certificate".into());
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| e.to_string())?;
    let key = provider
        .key_provider
        .load_private_key(key)
        .map_err(|e| e.to_string())?;
    let pair = rustls::sign::CertifiedKey::new(chain, key);
    if let Err(e @ rustls::Error::InconsistentKeys(rustls::InconsistentKeys::KeyMismatch)) =
        pair.keys_match()
    {
        return Err(e.to_string());
    }
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(pair)));
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// **The same over HTTPS**, which browsers want for gamepads, low-delay sound and streamed video. A
/// certificate that is replaced is taken within a minute.
async fn serve_secure(app: Router, bind: SocketAddr, cert: PathBuf, key: PathBuf) {
    let config = match certificate(&cert, &key) {
        Ok(config) => axum_server::tls_rustls::RustlsConfig::from_config(config),
        Err(e) => {
            eprintln!("no HTTPS: {} and {}: {e}", cert.display(), key.display());
            return;
        }
    };
    let files = (cert.clone(), key.clone());
    let (current, changed) = (config.clone(), move || {
        let time = |path: &PathBuf| path.metadata().and_then(|m| m.modified()).ok();
        (time(&cert), time(&key))
    });
    let mut known = changed();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let now = changed();
            if now == known {
                continue;
            }
            match certificate(&files.0, &files.1) {
                Ok(config) => {
                    current.reload_from_config(config);
                    known = now;
                }
                Err(e) => eprintln!("the certificate of before is kept: {e}"),
            }
        }
    });
    let app = app.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            // HTTP/2 has the host in the address.
            let host = request
                .uri()
                .authority()
                .map(|host| HeaderValue::from_str(host.as_str()));
            let headers = request.headers_mut();
            if let Some(Ok(host)) = host {
                headers.entry(header::HOST).or_insert(host);
            }
            headers.insert(net::HTTPS_HEADER, HeaderValue::from_static("1"));
            next.run(request)
        },
    ));
    // As the plain listener ([`NoDelayTcpListener`]): a stream's small messages leave at once,
    // not after Nagle's wait for the delayed ACK.
    let acceptor = axum_server::tls_rustls::RustlsAcceptor::new(config)
        .acceptor(axum_server::accept::NoDelayAcceptor::new());
    if let Err(e) = axum_server::bind(bind)
        .acceptor(acceptor)
        .serve(app.into_make_service_with_connect_info::<net::Peer>())
        .await
    {
        eprintln!("no HTTPS: {e}");
    }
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
        let four_gib = 4 * 1024 * 1024 * 1024;
        assert_eq!(
            parse_byte_range("bytes=0-", four_gib),
            Some((0, four_gib - 1))
        );
    }

    #[test]
    fn game_stream_files_includes_gdi_companion_tracks_and_quoted_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gdi = dir.path().join("Game (USA).gdi");
        let t1 = dir.path().join("track01.bin");
        let t2 = dir.path().join("track 02.raw");
        let t3 = dir.path().join("track03.bin");
        std::fs::write(&t1, b"t1").unwrap();
        std::fs::write(&t2, b"t2").unwrap();
        std::fs::write(&t3, b"t3").unwrap();
        std::fs::write(
            &gdi,
            "3\n1 0 4 2352 track01.bin 0\n2 450 0 2352 \"track 02.raw\" 0\n3 45000 4 2352 C:\\rip\\track03.bin 0\n",
        )
        .unwrap();

        let files = game_stream_files(&gdi);
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["Game (USA).gdi", "track01.bin", "track 02.raw", "track03.bin"]
        );
    }
}
