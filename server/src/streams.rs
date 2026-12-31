//! **Server-side game streaming registry and WebSocket proxy.**
//!
//! Each streamed game runs in its own isolated `emuserver-session` child process listening on a
//! private Unix domain socket (`<data_dir>/run/stream-<id>.sock`). `emuserver` authenticates every
//! HTTP and WebSocket request, stages and syncs versioned battery saves back into SQLite, tracks
//! live session visibility (`multiplayer` sessions appear on the landing for other profiles, who come
//! in through their rooms), and proxies `/api/websockets` (Selkies' video and sound) and `/api/game` (canonical `forge_app::Input` + `Control` RPC).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message as AxumMsg, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::auth::{random_hex, sha256_hex};

/// Who may be let onto a session's sockets directly: its host and an admin. Whoever is on them runs
/// the game for everybody, so anyone else comes through its room (`/api/rooms/{id}/ws`), with the
/// ticket and the rights that the room gives them.
fn may_attach(summary: &StreamSummary, profile_id: &str, is_admin: bool) -> bool {
    is_admin || profile_id == summary.host_profile_id
}

/// Systems that default to server-side streaming in the browser (no WASM build).
pub const DEFAULT_STREAM_SYSTEMS: &[&str] = &["xbox", "ps2", "gc", "nx2"];

/// Systems whose saves live exclusively on console memory cards (`cards/port{1,2}.sav`),
/// matching `frontend::server_saves`.
pub fn is_memcard_only_system(folder: &str) -> bool {
    matches!(folder, "psx" | "ps2" | "dc" | "gc")
}

/// Systems that attach memory card slots (`cards/port{1,2}.sav`) to streaming sessions.
pub fn uses_memcards(folder: &str) -> bool {
    matches!(folder, "psx" | "ps2" | "dc" | "gc" | "n64")
}

/// Systems that use cartridge/console battery RAM (`battery_in.sav` / `battery_out.sav`).
pub fn has_battery_save(folder: &str) -> bool {
    !matches!(folder, "psx" | "ps2" | "dc" | "gc" | "xbox" | "nx2")
}

/// Public summary of a running stream session.
#[derive(Clone, Debug, Serialize)]
pub struct StreamSummary {
    pub id: String,
    pub game_id: String,
    pub title: String,
    pub system: String,
    pub emulator_id: String,
    pub host_profile_id: String,
    pub host_profile_name: String,
    pub multiplayer: bool,
    pub use_cpu: bool,
    pub started_at: i64,
    pub width: u32,
    pub height: u32,
    pub encoder: String,
    pub hardware: bool,
    pub zero_copy: bool,
}

/// Callback invoked when a session produces an updated save (`battery`, `memcard`, or `files`).
/// Arguments: `(profile_id, save_key, kind, emulator_id, play_session, bytes)`.
pub type SaveCallback = Arc<dyn Fn(&str, &str, &'static str, &str, &str, &[u8]) + Send + Sync>;

/// Callback invoked whenever the set of visible sessions changes (start, stop, multiplayer toggle).
pub type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// One staged memory card slot (`cards/port{slot}.sav`) attached to a streaming session.
#[derive(Clone)]
pub struct StagedCard {
    /// 1-based memory card slot (1 or 2).
    pub slot: u32,
    /// Server save key (for example `ps2-card1`, `psx-card1`, `n64-card1`).
    pub save_key: String,
    /// Existing card bytes from SQLite to pre-populate into `<session_dir>/cards/port{slot}.sav`.
    pub initial: Option<Vec<u8>>,
}

/// Staged directory-backed saves for a streaming session (`hdd/Partition1/{UDATA,TDATA}/<id>` on
/// Xbox, or `saves/` on Switch 2).
#[derive(Clone)]
pub enum StagedFiles {
    /// Xbox title HDD folders (`hdd/Partition1/{UDATA,TDATA}/<title_id>`).
    XboxTitle {
        /// 8-hex-digit title ID (for example `4d530002`).
        title_id: String,
        /// Existing ustar `tar` archive from SQLite to extract into `<session_dir>/hdd/Partition1/`.
        initial: Option<Vec<u8>>,
    },
    /// Directory tree under `<session_dir>/<subdir>` (for example `saves` for `nx2emu`).
    Directory {
        /// Relative subdirectory name inside `<session_dir>`.
        subdir: String,
        /// Existing ustar `tar` archive from SQLite to extract into `<session_dir>/<subdir>/`.
        initial: Option<Vec<u8>>,
    },
}

struct CardTrack {
    slot: u32,
    save_key: String,
    last_sha: Option<String>,
    last_meta: Option<(u64, SystemTime)>,
}

enum FilesKind {
    XboxTitle(String),
    Directory(String),
}

struct FilesTrack {
    kind: FilesKind,
    last_sha: Option<String>,
}

/// Tracks staged saves for one streaming session and persists changed saves back to SQLite.
struct SessionSaves {
    session_dir: PathBuf,
    save_out: PathBuf,
    profile_id: String,
    save_key: String,
    emulator_id: String,
    play_session: String,
    persist_saves: bool,
    last_battery_sha: Option<String>,
    cards: Vec<CardTrack>,
    files: Option<FilesTrack>,
}

impl SessionSaves {
    /// Stages initial saves into `session_dir` before spawning `emuserver-session`.
    /// When `persist_saves` is `false`, nothing is staged from the DB and `persist()` is a no-op
    /// (ephemeral session-only storage).
    #[allow(clippy::too_many_arguments)]
    fn stage(
        session_dir: PathBuf,
        save_out: PathBuf,
        profile_id: String,
        save_key: String,
        emulator_id: String,
        play_session: String,
        persist_saves: bool,
        initial_save: Option<&[u8]>,
        initial_cards: &[StagedCard],
        initial_files: Option<&StagedFiles>,
    ) -> Self {
        if !persist_saves {
            return Self {
                session_dir,
                save_out,
                profile_id,
                save_key,
                emulator_id,
                play_session,
                persist_saves: false,
                last_battery_sha: None,
                cards: Vec::new(),
                files: None,
            };
        }
        let last_battery_sha = initial_save.filter(|b| !b.is_empty()).map(sha256_hex);

        let mut cards = Vec::with_capacity(initial_cards.len());
        for card in initial_cards {
            let mut last_sha = None;
            let mut last_meta = None;
            if let Some(bytes) = card.initial.as_deref().filter(|b| !b.is_empty()) {
                let path = session_dir
                    .join("cards")
                    .join(format!("port{}.sav", card.slot));
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if std::fs::write(&path, bytes).is_ok() {
                    last_sha = Some(sha256_hex(bytes));
                    last_meta = file_meta(&path);
                }
            }
            cards.push(CardTrack {
                slot: card.slot,
                save_key: card.save_key.clone(),
                last_sha,
                last_meta,
            });
        }

        let files = initial_files.map(|staged| match staged {
            StagedFiles::XboxTitle { title_id, initial } => {
                let mut last_sha = None;
                if let Some(bytes) = initial.as_deref().filter(|b| !b.is_empty()) {
                    let root = session_dir.join("hdd/Partition1");
                    if unpack_title_folders(&root, title_id, bytes).is_ok() {
                        last_sha = Some(sha256_hex(bytes));
                    }
                }
                FilesTrack {
                    kind: FilesKind::XboxTitle(title_id.clone()),
                    last_sha,
                }
            }
            StagedFiles::Directory { subdir, initial } => {
                let mut last_sha = None;
                if let Some(bytes) = initial.as_deref().filter(|b| !b.is_empty()) {
                    let root = session_dir.join(subdir);
                    if unpack_dir_files(&root, bytes).is_ok() {
                        last_sha = Some(sha256_hex(bytes));
                    }
                }
                FilesTrack {
                    kind: FilesKind::Directory(subdir.clone()),
                    last_sha,
                }
            }
        });

        Self {
            session_dir,
            save_out,
            profile_id,
            save_key,
            emulator_id,
            play_session,
            persist_saves: true,
            last_battery_sha,
            cards,
            files,
        }
    }

    /// Reads any modified saves (battery, memory cards, Xbox HDD title folders) from `session_dir`
    /// and invokes `on_save` for each changed save. When `force_check` is false (periodic tick),
    /// large memory cards are only hashed when their file size or mtime changed.
    fn persist(&mut self, on_save: &SaveCallback, force_check: bool) {
        if !self.persist_saves {
            return;
        }
        if let Ok(bytes) = std::fs::read(&self.save_out)
            && !bytes.is_empty()
        {
            let sha = sha256_hex(&bytes);
            if self.last_battery_sha.as_deref() != Some(sha.as_str()) {
                on_save(
                    &self.profile_id,
                    &self.save_key,
                    "battery",
                    &self.emulator_id,
                    &self.play_session,
                    &bytes,
                );
                self.last_battery_sha = Some(sha);
            }
        }

        for card in &mut self.cards {
            let path = self
                .session_dir
                .join("cards")
                .join(format!("port{}.sav", card.slot));
            let meta = file_meta(&path);
            let Some(meta) = meta else { continue };
            if !force_check && card.last_meta == Some(meta) {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path)
                && !bytes.is_empty()
            {
                let sha = sha256_hex(&bytes);
                card.last_meta = Some(meta);
                if card.last_sha.as_deref() != Some(sha.as_str()) {
                    on_save(
                        &self.profile_id,
                        &card.save_key,
                        "memcard",
                        &self.emulator_id,
                        &self.play_session,
                        &bytes,
                    );
                    card.last_sha = Some(sha);
                }
            }
        }

        if let Some(files) = &mut self.files {
            let packed = match &files.kind {
                FilesKind::XboxTitle(title_id) => {
                    let root = self.session_dir.join("hdd/Partition1");
                    pack_title_folders(&root, title_id)
                }
                FilesKind::Directory(subdir) => {
                    let root = self.session_dir.join(subdir);
                    pack_dir_files(&root)
                }
            };
            if let Ok(Some(bytes)) = packed
                && !bytes.is_empty()
            {
                let sha = sha256_hex(&bytes);
                if files.last_sha.as_deref() != Some(sha.as_str()) {
                    on_save(
                        &self.profile_id,
                        &self.save_key,
                        "files",
                        &self.emulator_id,
                        &self.play_session,
                        &bytes,
                    );
                    files.last_sha = Some(sha);
                }
            }
        }
    }
}

fn file_meta(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

struct StreamEntry {
    summary: StreamSummary,
    save_key: String,
    play_session: String,
    socket_path: PathBuf,
    session_dir: PathBuf,
    saves: Arc<Mutex<SessionSaves>>,
    stop_tx: Option<oneshot::Sender<()>>,
}

/// Thread-safe registry of active `emuserver-session` child processes.
pub struct Streams {
    data_dir: PathBuf,
    own_cores_dir: PathBuf,
    channels: Arc<std::sync::RwLock<BTreeMap<String, frontend::cores::Channel>>>,
    run_dir: PathBuf,
    entries: Mutex<HashMap<String, StreamEntry>>,
    on_save: SaveCallback,
    on_change: ChangeCallback,
}

/// Parameters for starting a new streamed game session.
pub struct LaunchParams {
    pub game_id: String,
    pub save_key: String,
    pub game_path: PathBuf,
    pub title: String,
    pub system: String,
    pub emulator_id: String,
    pub host_profile_id: String,
    pub host_profile_name: String,
    pub multiplayer: bool,
    pub for_room: bool,
    pub use_cpu: Option<bool>,
    pub settings: Map<String, Value>,
    pub stream_settings: Map<String, Value>,
    pub persist_saves: bool,
    pub initial_save: Option<Vec<u8>>,
    pub initial_cards: Vec<StagedCard>,
    pub initial_files: Option<StagedFiles>,
    pub now_secs: i64,
}

impl Streams {
    #[allow(dead_code)]
    pub fn new(data_dir: PathBuf, on_save: SaveCallback, on_change: ChangeCallback) -> Arc<Self> {
        let own_cores_dir = frontend::cores::own_cores_dir(&data_dir);
        let channels = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        Self::with_core_config(data_dir, own_cores_dir, channels, on_save, on_change)
    }

    pub fn with_core_config(
        data_dir: PathBuf,
        own_cores_dir: PathBuf,
        channels: Arc<std::sync::RwLock<BTreeMap<String, frontend::cores::Channel>>>,
        on_save: SaveCallback,
        on_change: ChangeCallback,
    ) -> Arc<Self> {
        let run_dir = data_dir.join("run");
        let _ = std::fs::create_dir_all(&run_dir);
        Arc::new(Self {
            data_dir,
            own_cores_dir,
            channels,
            run_dir,
            entries: Mutex::new(HashMap::new()),
            on_save,
            on_change,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, StreamEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Lists sessions visible to `profile_id` (or all sessions if `is_admin` is true):
    /// multiplayer sessions are visible to every logged-in profile; solo sessions are visible
    /// only to their host (and admins).
    pub fn list_visible(&self, profile_id: &str, is_admin: bool) -> Vec<StreamSummary> {
        let mut list: Vec<StreamSummary> = self
            .lock()
            .values()
            .filter(|e| {
                e.summary.multiplayer || e.summary.host_profile_id == profile_id || is_admin
            })
            .map(|e| e.summary.clone())
            .collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.started_at));
        list
    }

    /// The Unix socket of a session, where the caller may connect to it directly ([`may_attach`]).
    pub fn socket_for(&self, id: &str, profile_id: &str, is_admin: bool) -> Option<PathBuf> {
        let map = self.lock();
        let entry = map.get(id)?;
        may_attach(&entry.summary, profile_id, is_admin).then(|| entry.socket_path.clone())
    }

    /// The socket of a session that runs, for a room that plays it.
    pub fn socket_of(&self, id: &str) -> Option<PathBuf> {
        self.lock().get(id).map(|e| e.socket_path.clone())
    }

    /// Toggles `multiplayer` visibility on an active session (host or admin only).
    pub fn set_multiplayer(
        &self,
        id: &str,
        profile_id: &str,
        is_admin: bool,
        multiplayer: bool,
    ) -> Result<StreamSummary, (u16, String)> {
        let summary = {
            let mut map = self.lock();
            let Some(entry) = map.get_mut(id) else {
                return Err((404, "stream session not found".into()));
            };
            if entry.summary.host_profile_id != profile_id && !is_admin {
                return Err((
                    403,
                    "only the session host can change multiplayer visibility".into(),
                ));
            }
            entry.summary.multiplayer = multiplayer;
            entry.summary.clone()
        };
        (self.on_change)();
        Ok(summary)
    }

    /// Spawns a new `emuserver-session` child process and waits until its `/api/health` is ready.
    pub async fn launch(self: &Arc<Self>, params: LaunchParams) -> Result<StreamSummary, String> {
        let session_bin = find_session_bin().ok_or_else(|| {
            "emuserver-session binary not found (set EMUSERVER_SESSION_BIN or build session/)"
                .to_owned()
        })?;
        let channel_override = self
            .channels
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&params.emulator_id)
            .copied();
        let core_path = find_native_core_with_config(
            &self.data_dir,
            &self.own_cores_dir,
            &params.emulator_id,
            channel_override,
        )
        .ok_or_else(|| {
            format!(
                "no native forge-c core found for {} (install via hub, place in own-cores/, or set EMUSERVER_NATIVE_CORES_DIR)",
                params.emulator_id
            )
        })?;

        let id = random_hex(8)?;
        let play_session = format!("stream-{id}");
        let socket_path = self.run_dir.join(format!("stream-{id}.sock"));
        let session_dir = self.run_dir.join(format!("session-{id}"));
        std::fs::create_dir_all(&session_dir).map_err(|e| format!("create session dir: {e}"))?;

        // Persist core shader/JIT/program caches (such as n64emu's `shaders/` and `hot/`, and
        // nx2emu's `programs/`) across ephemeral streaming sessions so games do not recompile
        // pipelines on every launch.
        #[cfg(unix)]
        {
            let cache_dir = self.data_dir.join("cache").join(&params.emulator_id);
            for sub in ["shaders", "hot", "programs"] {
                let target = cache_dir.join(sub);
                if std::fs::create_dir_all(&target).is_ok() {
                    let _ = std::os::unix::fs::symlink(&target, session_dir.join(sub));
                }
            }
        }

        let save_in = session_dir.join("battery_in.sav");
        let save_out = session_dir.join("battery_out.sav");
        if params.persist_saves
            && let Some(bytes) = &params.initial_save
            && !bytes.is_empty()
        {
            let _ = std::fs::write(&save_in, bytes);
        }
        let saves = Arc::new(Mutex::new(SessionSaves::stage(
            session_dir.clone(),
            save_out.clone(),
            params.host_profile_id.clone(),
            params.save_key.clone(),
            params.emulator_id.clone(),
            play_session.clone(),
            params.persist_saves,
            params.initial_save.as_deref(),
            &params.initial_cards,
            params.initial_files.as_ref(),
        )));

        let ss = &params.stream_settings;
        let ss_str = |k: &str| ss.get(k).and_then(Value::as_str).map(str::trim);
        let ss_bool = |k: &str| {
            ss.get(k).and_then(|v| {
                v.as_bool().or_else(|| {
                    v.as_str()
                        .map(|s| matches!(s.trim(), "1" | "on" | "On" | "true" | "True"))
                })
            })
        };

        let env_force_cpu = std::env::var("EMUSERVER_STREAM_CPU")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        let use_cpu = params
            .use_cpu
            .or_else(|| ss_bool("stream_use_cpu"))
            .unwrap_or(env_force_cpu || !gpu_available());

        let mut cmd = Command::new(&session_bin);
        cmd.arg("--core")
            .arg(&core_path)
            .arg("--game")
            .arg(&params.game_path)
            .arg("--data-dir")
            .arg(&session_dir)
            .arg("--unix")
            .arg(&socket_path)
            .arg("--save-out")
            .arg(&save_out);
        if save_in.is_file() {
            cmd.arg("--save-in").arg(&save_in);
        }
        if use_cpu {
            cmd.arg("--cpu");
        }
        if let Some(enc) = ss_str("stream_encoder") {
            let mapped = match enc.to_ascii_lowercase().as_str() {
                "h.265" | "h265" | "h265enc" | "hevc" => "h265enc",
                "vp9" | "vp9enc" => "vp9enc",
                "av1" | "av1enc" => "av1enc",
                _ => "h264enc",
            };
            cmd.arg("--encoder").arg(mapped);
        }
        if let Some(rc) = ss_str("stream_rate_control") {
            let mapped = if rc.eq_ignore_ascii_case("crf") {
                "crf"
            } else {
                "cbr"
            };
            cmd.arg("--rate-control").arg(mapped);
        }
        if let Some(raw) = ss_str("stream_bitrate") {
            match forge_app::stream::chosen_kbps(raw) {
                Some(kbps) => cmd.arg("--bitrate").arg(kbps.to_string()),
                None => cmd.arg("--bitrate").arg("auto"),
            };
        }
        if let Some(crf) = ss.get("stream_crf").and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        }) {
            cmd.arg("--crf").arg(crf.clamp(10, 51).to_string());
        }
        if ss_bool("stream_fullcolor") == Some(true) {
            cmd.arg("--fullcolor");
        }
        if ss_bool("stream_paint_over") == Some(true) {
            cmd.arg("--paint-over");
        }
        if ss_bool("stream_turbo") == Some(true) {
            cmd.arg("--turbo");
        }
        if let Some(mt) = ss_bool("stream_cpu_threads") {
            cmd.arg("--cpu-threads")
                .arg(if mt { "true" } else { "false" });
        }
        if let Some(scale) = ss_str("stream_scale") {
            cmd.arg("--stream-scale").arg(scale);
        }
        if let Some(raw) = ss_str("stream_audio_bitrate") {
            let num: Option<i32> = raw
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<i32>().ok());
            if let Some(kbps) = num.filter(|&v| v > 0) {
                let bps = if kbps < 2000 { kbps * 1000 } else { kbps };
                cmd.arg("--audio-bitrate").arg(bps.to_string());
            }
        }
        if !params.settings.is_empty()
            && let Ok(text) = serde_json::to_string(&Value::Object(params.settings.clone()))
        {
            cmd.arg("--settings").arg(text);
        }
        cmd.kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", session_bin.display()))?;

        // Wait until `/api/health` responds on the Unix socket (up to 30s for cold 3D shader warmup).
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut health: Option<Value> = None;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let _ = std::fs::remove_file(&socket_path);
                let _ = std::fs::remove_dir_all(&session_dir);
                return Err(format!("stream session exited early ({status})"));
            }
            if let Ok((200, body)) = unix_http_request(&socket_path, "GET", "/api/health").await
                && let Ok(val) = serde_json::from_slice::<Value>(&body)
                && val.get("ok").and_then(Value::as_bool) == Some(true)
                && val.get("info").is_some_and(Value::is_object)
            {
                health = Some(val);
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        let Some(health) = health else {
            let _ = child.kill().await;
            let _ = std::fs::remove_file(&socket_path);
            let _ = std::fs::remove_dir_all(&session_dir);
            return Err("stream session timed out starting".into());
        };

        let summary = StreamSummary {
            id: id.clone(),
            game_id: params.game_id,
            title: params.title,
            system: params.system,
            emulator_id: params.emulator_id.clone(),
            host_profile_id: params.host_profile_id.clone(),
            host_profile_name: params.host_profile_name,
            multiplayer: params.multiplayer && !params.for_room,
            use_cpu,
            started_at: params.now_secs,
            width: health["width"].as_u64().unwrap_or(640) as u32,
            height: health["height"].as_u64().unwrap_or(480) as u32,
            encoder: health["encoder"].as_str().unwrap_or("unknown").to_owned(),
            hardware: health["hardware"].as_bool().unwrap_or(false),
            zero_copy: health["zero_copy"].as_bool().unwrap_or(false),
        };

        let (stop_tx, mut stop_rx) = oneshot::channel();
        {
            let mut map = self.lock();
            map.insert(
                id.clone(),
                StreamEntry {
                    summary: summary.clone(),
                    save_key: params.save_key.clone(),
                    play_session: play_session.clone(),
                    socket_path: socket_path.clone(),
                    session_dir: session_dir.clone(),
                    saves: Arc::clone(&saves),
                    stop_tx: Some(stop_tx),
                },
            );
        }
        (self.on_change)();

        // Supervise child process: periodically sync autosaves, flush on stop or exit, then clean up.
        let this = Arc::clone(self);
        let sup_id = id.clone();
        let sup_sock = socket_path;
        let sup_dir = session_dir;
        let sup_saves = saves;
        tokio::spawn(async move {
            let mut autosave = tokio::time::interval(Duration::from_secs(15));
            autosave.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            autosave.tick().await;
            loop {
                tokio::select! {
                    _ = child.wait() => break,
                    _ = &mut stop_rx => {
                        let flushed = matches!(
                            unix_http_request(&sup_sock, "POST", "/internal/save").await,
                            Ok((200, _))
                        );
                        if !flushed {
                            // The session may already be finishing its own shutdown save after
                            // receiving a WebSocket `quit` message; let it flush before killing.
                            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
                        }
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        break;
                    }
                    _ = autosave.tick() => {
                        let mut guard = sup_saves
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.persist(&this.on_save, false);
                    }
                }
            }
            {
                let mut guard = sup_saves
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.persist(&this.on_save, true);
            }
            let _ = std::fs::remove_file(&sup_sock);
            let _ = std::fs::remove_dir_all(&sup_dir);
            this.lock().remove(&sup_id);
            (this.on_change)();
        });

        Ok(summary)
    }

    /// Requests an immediate save flush (battery, memory cards, and HDD files) on a running
    /// session and persists any changes into SQLite.
    pub async fn flush_save(
        &self,
        id: &str,
        profile_id: &str,
        is_admin: bool,
    ) -> Result<(), (u16, String)> {
        let (sock, saves) = {
            let map = self.lock();
            let Some(entry) = map.get(id) else {
                return Err((404, "stream session not found".into()));
            };
            if entry.summary.host_profile_id != profile_id && !is_admin {
                return Err((403, "only the session host can flush saves".into()));
            }
            (entry.socket_path.clone(), Arc::clone(&entry.saves))
        };
        let (status, _) = unix_http_request(&sock, "POST", "/internal/save")
            .await
            .map_err(|e| (502, e))?;
        if status != 200 {
            return Err((502, format!("session save returned HTTP {status}")));
        }
        let mut guard = saves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.persist(&self.on_save, true);
        Ok(())
    }

    /// Captures a savestate directly from a running `emuserver-session` via local disk and
    /// returns `(host_profile, save_key, emulator_id, play_session, state_bytes)`.
    pub async fn save_state_bytes(
        &self,
        id: &str,
        profile_id: &str,
        is_admin: bool,
        slot: usize,
    ) -> Result<(String, String, String, String, Vec<u8>), (u16, String)> {
        let (sock, session_dir, host_profile, save_key, emu, play_session) = {
            let map = self.lock();
            let Some(entry) = map.get(id) else {
                return Err((404, "stream session not found".into()));
            };
            if entry.summary.host_profile_id != profile_id && !is_admin {
                return Err((403, "only the session host can save state".into()));
            }
            (
                entry.socket_path.clone(),
                entry.session_dir.clone(),
                entry.summary.host_profile_id.clone(),
                entry.save_key.clone(),
                entry.summary.emulator_id.clone(),
                entry.play_session.clone(),
            )
        };
        let nonce = random_hex(4).unwrap_or_else(|_| "tmp".into());
        let tmp_path = session_dir.join(format!("state_slot_{slot}_{nonce}.state"));
        let body = serde_json::json!({ "path": tmp_path.to_string_lossy() });
        let (status, resp_body) = unix_http_post_json(&sock, "/internal/state/save", &body)
            .await
            .map_err(|e| (502, e))?;
        if status != 200 {
            let _ = std::fs::remove_file(&tmp_path);
            return Err((502, format!("session state save returned HTTP {status}")));
        }
        let parsed: Value = serde_json::from_slice(&resp_body).unwrap_or_default();
        if parsed["ok"] != true {
            let _ = std::fs::remove_file(&tmp_path);
            let err = parsed["error"]
                .as_str()
                .unwrap_or("failed to save state")
                .to_owned();
            return Err((500, err));
        }
        let bytes = std::fs::read(&tmp_path).map_err(|e| (500, format!("read state file: {e}")))?;
        let _ = std::fs::remove_file(&tmp_path);
        if bytes.is_empty() {
            return Err((500, "core produced an empty save state".into()));
        }
        Ok((host_profile, save_key, emu, play_session, bytes))
    }

    /// Loads an on-disk savestate file directly into a running `emuserver-session`.
    pub async fn load_state_file(
        &self,
        id: &str,
        profile_id: &str,
        is_admin: bool,
        state_path: &Path,
    ) -> Result<bool, (u16, String)> {
        let sock = {
            let map = self.lock();
            let Some(entry) = map.get(id) else {
                return Err((404, "stream session not found".into()));
            };
            if entry.summary.host_profile_id != profile_id && !is_admin {
                return Err((403, "only the session host can load state".into()));
            }
            entry.socket_path.clone()
        };
        let body = serde_json::json!({ "path": state_path.to_string_lossy() });
        let (status, resp_body) = unix_http_post_json(&sock, "/internal/state/load", &body)
            .await
            .map_err(|e| (502, e))?;
        if status != 200 {
            return Err((502, format!("session state load returned HTTP {status}")));
        }
        let parsed: Value = serde_json::from_slice(&resp_body).unwrap_or_default();
        if parsed["ok"] != true {
            let err = parsed["error"]
                .as_str()
                .unwrap_or("failed to load state")
                .to_owned();
            return Err((500, err));
        }
        Ok(parsed["loaded"].as_bool().unwrap_or(true))
    }

    /// Stops a running session (host or admin only).
    pub fn stop(&self, id: &str, profile_id: &str, is_admin: bool) -> Result<(), (u16, String)> {
        let stop_tx = {
            let mut map = self.lock();
            let Some(entry) = map.get_mut(id) else {
                return Err((404, "stream session not found".into()));
            };
            if entry.summary.host_profile_id != profile_id && !is_admin {
                return Err((403, "only the session host can stop this stream".into()));
            }
            entry.stop_tx.take()
        };
        if let Some(tx) = stop_tx {
            let _ = tx.send(());
        }
        Ok(())
    }

    /// Stops every session that a profile started.
    pub fn stop_of(&self, profile_id: &str) {
        let theirs: Vec<String> = self
            .lock()
            .values()
            .filter(|e| e.summary.host_profile_id == profile_id)
            .map(|e| e.summary.id.clone())
            .collect();
        for id in theirs {
            let _ = self.stop(&id, profile_id, false);
        }
    }

    /// Stops every active session cleanly during server shutdown.
    pub fn stop_all(&self) {
        let senders: Vec<oneshot::Sender<()>> = {
            let mut map = self.lock();
            map.values_mut().filter_map(|e| e.stop_tx.take()).collect()
        };
        for tx in senders {
            let _ = tx.send(());
        }
    }
}

/// Locates the `emuserver-session` executable.
pub fn find_session_bin() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os("EMUSERVER_SESSION_BIN") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("emuserver-session");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    for candidate in [
        "session/target/release/emuserver-session",
        "session/target/debug/emuserver-session",
        "/usr/local/bin/emuserver-session",
    ] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("emuserver-session");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Locates a native `forge-c` shared library for `emulator_id` using default `own-cores/` and
/// no explicit channel override.
#[allow(dead_code)]
pub fn find_native_core(data_dir: &Path, emulator_id: &str) -> Option<PathBuf> {
    let own = frontend::cores::own_cores_dir(data_dir);
    find_native_core_with_config(data_dir, &own, emulator_id, None)
}

/// Canonical native core locator honoring `own-cores/` (and `--cores`), `EMUFORGE_CORES_DIR`,
/// `EMUSERVER_NATIVE_CORES_DIR`, `<data_dir>/cores/<id>/installed.json` (`"library"`), and the
/// active per-core channel override, with a local sibling dev-build fallback.
pub fn find_native_core_with_config(
    data_dir: &Path,
    own_cores_dir: &Path,
    emulator_id: &str,
    channel_override: Option<frontend::cores::Channel>,
) -> Option<PathBuf> {
    let extra = [own_cores_dir.to_path_buf()];
    if let Some(path) =
        frontend::cores::active_native_library(data_dir, &extra, emulator_id, channel_override)
    {
        return Some(path);
    }

    // Convenient local sibling repo builds during development (`../<emu>/target/release/`).
    let ext = std::env::consts::DLL_EXTENSION;
    let exact_names = [
        format!("lib{emulator_id}_core.{ext}"),
        format!("lib{emulator_id}_libretro.{ext}"),
        format!("{emulator_id}_core.{ext}"),
        format!("{emulator_id}_libretro.{ext}"),
    ];
    for prefix in ["..", "../.."] {
        let rel = PathBuf::from(prefix)
            .join(emulator_id)
            .join("target")
            .join("release");
        for name in &exact_names {
            let p = rel.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

/// Returns all emulator ids from the official catalog that currently have a native core on disk.
pub fn list_available_native_cores_with_config(
    data_dir: &Path,
    own_cores_dir: &Path,
    channels: &BTreeMap<String, frontend::cores::Channel>,
) -> Vec<String> {
    frontend::cores::CATALOG
        .iter()
        .filter(|entry| {
            find_native_core_with_config(
                data_dir,
                own_cores_dir,
                entry.emulator_id,
                channels.get(entry.emulator_id).copied(),
            )
            .is_some()
        })
        .map(|entry| entry.emulator_id.to_owned())
        .collect()
}

/// Probes and caches `emuforge_hello` JSON metadata for every available native core on disk.
///
/// Uses [`frontend::cores::probe_path`] so replacing a `.so` file at the same path on Unix never
/// returns a stale `dlopen` handle.
pub fn native_core_hellos_with_config(
    data_dir: &Path,
    own_cores_dir: &Path,
    channels: &BTreeMap<String, frontend::cores::Channel>,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for entry in frontend::cores::CATALOG {
        let Some(path) = find_native_core_with_config(
            data_dir,
            own_cores_dir,
            entry.emulator_id,
            channels.get(entry.emulator_id).copied(),
        ) else {
            continue;
        };
        if let Ok(found) = frontend::cores::probe_path(&path) {
            out.insert(entry.emulator_id.to_owned(), found.hello.clone());
        }
    }
    out
}

/// Builds complete browser-UI core descriptors for native cores (installed, own, updating, or
/// errored) so native streaming cores expose the same version, channel switcher, own-build toggle,
/// progress indicator, and error reporting as browser `.wasm` cores.
pub fn native_core_info_with_config(
    data_dir: &Path,
    own_cores_dir: &Path,
    channels: &BTreeMap<String, frontend::cores::Channel>,
    updater: Option<&frontend::cores::CoreUpdater>,
    allow: impl Fn(&str) -> bool,
) -> BTreeMap<String, Value> {
    let extra = [own_cores_dir.to_path_buf()];
    let own_map = frontend::cores::own_native_cores(data_dir, &extra);
    let snap = updater.map(frontend::cores::CoreUpdater::snapshot);
    let mut out = BTreeMap::new();

    for entry in frontend::cores::CATALOG {
        let id = entry.emulator_id;
        if !allow(id) {
            continue;
        }
        let override_ch = channels.get(id).copied();
        let has_own = own_map.contains_key(id);
        let path = find_native_core_with_config(data_dir, own_cores_dir, id, override_ch);
        let found = path
            .as_deref()
            .and_then(|p| frontend::cores::probe_path(p).ok());
        let cs = snap.as_ref().and_then(|s| s.cores.get(id));
        let installed_meta = frontend::cores::read_installed_meta(data_dir, id);
        let updating = cs.is_some_and(|c| c.updating);
        let error = cs.and_then(|c| c.error.clone());

        if found.is_none() && !updating && error.is_none() && !has_own {
            continue;
        }

        let active_is_own = has_own
            && path
                .as_deref()
                .is_some_and(|p| own_map.get(id).is_some_and(|op| op == p));
        let channel = if active_is_own {
            crate::webcores::OWN
        } else if let Some(meta) = &installed_meta {
            meta.channel.as_str()
        } else if found.is_some() {
            override_ch.map_or("stable", frontend::cores::Channel::as_str)
        } else {
            ""
        };
        let wanted = match override_ch {
            Some(ch) => ch.as_str(),
            None if has_own => crate::webcores::OWN,
            None => "stable",
        };
        let tag = if active_is_own {
            String::new()
        } else if let Some(meta) = &installed_meta {
            meta.tag.clone()
        } else {
            String::new()
        };
        let stable = cs.and_then(|c| c.latest_stable.clone()).or_else(|| {
            installed_meta
                .as_ref()
                .filter(|m| m.channel == frontend::cores::Channel::Stable)
                .map(|m| m.tag.clone())
        });
        let nightly = cs.and_then(|c| c.latest_nightly.clone()).or_else(|| {
            installed_meta
                .as_ref()
                .filter(|m| m.channel == frontend::cores::Channel::Nightly)
                .map(|m| m.tag.clone())
        });

        out.insert(
            id.to_owned(),
            serde_json::json!({
                "id": id,
                "hello": found.map(|f| f.hello.clone()).unwrap_or(Value::Null),
                "tag": tag,
                "channel": channel,
                "wanted": wanted,
                "own": has_own,
                "stable": stable,
                "nightly": nightly,
                "updating": updating,
                "error": error,
                "native_only": !frontend::cores::plays_in_browsers(id),
            }),
        );
    }

    out
}

/// Returns `true` if a DRM render node (`/dev/dri/renderD*`) is accessible for GPU encoding.
pub fn gpu_available() -> bool {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("renderD"))
    })
}

/// Lightweight HTTP/1.1 request over a local Unix domain socket.
async fn unix_http_request(
    sock_path: &Path,
    method: &str,
    path: &str,
) -> Result<(u16, Vec<u8>), String> {
    unix_http_send(sock_path, method, path, None).await
}

/// Lightweight HTTP/1.1 POST with JSON body over a local Unix domain socket.
async fn unix_http_post_json(
    sock_path: &Path,
    path: &str,
    body: &Value,
) -> Result<(u16, Vec<u8>), String> {
    let bytes = serde_json::to_vec(body).map_err(|e| format!("encode JSON: {e}"))?;
    unix_http_send(sock_path, "POST", path, Some(&bytes)).await
}

async fn unix_http_send(
    sock_path: &Path,
    method: &str,
    path: &str,
    json_body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), String> {
    let mut stream = UnixStream::connect(sock_path)
        .await
        .map_err(|e| format!("connect {}: {e}", sock_path.display()))?;
    let payload = json_body.unwrap_or(&[]);
    let content_type = if json_body.is_some() {
        "Content-Type: application/json\r\n"
    } else {
        ""
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{content_type}Content-Length: {}\r\n\r\n",
        payload.len()
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("write request: {e}"))?;
    if !payload.is_empty() {
        stream
            .write_all(payload)
            .await
            .map_err(|e| format!("write body: {e}"))?;
    }
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .await
        .map_err(|e| format!("read response: {e}"))?;
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("malformed HTTP response".into());
    };
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "invalid UTF-8 headers")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "missing HTTP status".to_owned())?;
    Ok((status, raw[split + 4..].to_vec()))
}

/// Whether the stream takes a message from a player. To Selkies everybody on the socket runs the
/// session and may change it for all, so what gets there is only what a player's own client says:
/// that it is there, what it got, and what it is missing. The stream's settings go through the game's
/// socket, which knows who may change them.
pub(crate) fn of_a_player(message: &str) -> bool {
    let word = message.split([',', ' ']).next().unwrap_or("");
    matches!(
        word,
        "_ping"
            | "_pong"
            | "_pad"
            | "_frag"
            | "START_VIDEO"
            | "START_AUDIO"
            | "LOST_FRAME"
            | "REQUEST_KEYFRAME"
            | "CLIENT_FRAME_ACK"
    ) && message.len() <= 200
}

/// Proxies an authenticated browser WebSocket bidirectionally to an `emuserver-session` Unix
/// socket endpoint (`/api/websockets` or `/api/game`).
pub async fn proxy_unix_ws(
    client_ws: WebSocket,
    sock_path: PathBuf,
    upstream_path: String,
    protocol: Option<String>,
) {
    let Ok(unix) = UnixStream::connect(&sock_path).await else {
        return;
    };
    let url = format!("ws://localhost{upstream_path}");
    let mut req =
        match tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url) {
            Ok(r) => r,
            Err(_) => return,
        };
    if let Some(proto) = protocol
        && let Ok(val) = http::HeaderValue::from_str(&proto)
    {
        req.headers_mut()
            .insert(http::header::SEC_WEBSOCKET_PROTOCOL, val);
    }
    let Ok((upstream_ws, _)) = tokio_tungstenite::client_async(req, unix).await else {
        return;
    };

    let (mut c_sink, mut c_stream) = client_ws.split();
    let (mut u_sink, mut u_stream) = upstream_ws.split();
    let stream = upstream_path.starts_with("/api/websockets");

    let c_to_u = async {
        while let Some(Ok(msg)) = c_stream.next().await {
            let mapped = match msg {
                AxumMsg::Text(t) if stream && !of_a_player(&t) => continue,
                AxumMsg::Binary(_) if stream => continue,
                AxumMsg::Text(t) => TungMsg::Text(t.to_string().into()),
                AxumMsg::Binary(b) => TungMsg::Binary(b),
                AxumMsg::Ping(p) => TungMsg::Ping(p),
                AxumMsg::Pong(p) => TungMsg::Pong(p),
                AxumMsg::Close(_) => {
                    let _ = u_sink.send(TungMsg::Close(None)).await;
                    break;
                }
            };
            if u_sink.send(mapped).await.is_err() {
                break;
            }
        }
    };

    let u_to_c = async {
        loop {
            let msg = match tokio::time::timeout(crate::rooms::KEEP_OPEN, u_stream.next()).await {
                Ok(Some(Ok(msg))) => msg,
                Ok(_) => break,
                Err(_) => TungMsg::Ping(Vec::new().into()),
            };
            let mapped = match msg {
                TungMsg::Text(t) => AxumMsg::Text(t.to_string().into()),
                TungMsg::Binary(b) => AxumMsg::Binary(b),
                TungMsg::Ping(p) => AxumMsg::Ping(p),
                TungMsg::Pong(p) => AxumMsg::Pong(p),
                TungMsg::Close(_) => {
                    let _ = c_sink.send(AxumMsg::Close(None)).await;
                    break;
                }
                TungMsg::Frame(_) => continue,
            };
            if c_sink.send(mapped).await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        _ = c_to_u => {}
        _ = u_to_c => {}
    }
}

/// Simple sliding-window rate limiter keyed by client bucket (for auth and stream launch).
#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn allow(&self, key: &str, max_hits: usize, window: Duration) -> bool {
        let now = Instant::now();
        let mut map = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= 4096 && !map.contains_key(key) {
            map.retain(|_, hits| {
                hits.back()
                    .is_some_and(|t| now.duration_since(*t) <= window)
            });
        }
        let queue = map.entry(key.to_owned()).or_default();
        while queue
            .front()
            .is_some_and(|t| now.duration_since(*t) > window)
        {
            queue.pop_front();
        }
        if queue.len() >= max_hits {
            return false;
        }
        queue.push_back(now);
        true
    }
}

/// Packs `UDATA/<title_id>` and `TDATA/<title_id>` under `root` (`hdd/Partition1`) into the same
/// ustar `tar` archive format used by `frontend::server_saves` so streamed Xbox saves sync
/// seamlessly with desktop and mobile clients.
fn pack_title_folders(root: &Path, title_id: &str) -> io::Result<Option<Vec<u8>>> {
    let mut files = Vec::new();
    for part in ["UDATA", "TDATA"] {
        let part_dir = root.join(part);
        let Ok(entries) = std::fs::read_dir(&part_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().eq_ignore_ascii_case(title_id)
                && entry.metadata().is_ok_and(|m| m.is_dir())
            {
                let rel_prefix = Path::new(part).join(title_id);
                walk_title_dir(&entry.path(), &rel_prefix, &mut files)?;
            }
        }
    }
    if files.is_empty() {
        return Ok(None);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut all = Vec::new();
    for (tar_path, disk_path, at) in files {
        tar_put(&mut all, &tar_path, at, &std::fs::read(&disk_path)?)?;
    }
    all.resize(all.len() + 1024, 0);
    Ok(Some(all))
}

fn walk_title_dir(
    dir: &Path,
    rel_prefix: &Path,
    files: &mut Vec<(String, PathBuf, i64)>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let disk_path = entry.path();
        let rel = rel_prefix.join(entry.file_name());
        let meta = entry.metadata()?;
        if meta.is_dir() {
            walk_title_dir(&disk_path, &rel, files)?;
        } else if meta.is_file() {
            let at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            files.push((rel.to_string_lossy().replace('\\', "/"), disk_path, at));
        }
    }
    Ok(())
}

/// Packs all files inside `root` into a deterministic ustar `tar` archive.
fn pack_dir_files(root: &Path) -> io::Result<Option<Vec<u8>>> {
    if !root.is_dir() {
        return Ok(None);
    }
    let mut files = Vec::new();
    walk_title_dir(root, Path::new(""), &mut files)?;
    if files.is_empty() {
        return Ok(None);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut all = Vec::new();
    for (tar_path, disk_path, at) in files {
        tar_put(&mut all, &tar_path, at, &std::fs::read(&disk_path)?)?;
    }
    all.resize(all.len() + 1024, 0);
    Ok(Some(all))
}

/// Extracts a ustar `tar` archive safely into `root`, rejecting absolute or traversal paths.
fn unpack_dir_files(root: &Path, bytes: &[u8]) -> io::Result<()> {
    for (path, at, data) in tar_read(bytes)? {
        let rel = Path::new(&path);
        let safe = !path.is_empty()
            && !rel.is_absolute()
            && rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !safe {
            return Err(io::Error::other("save archive contains an unsafe path"));
        }
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, data)?;
        let when = UNIX_EPOCH + Duration::from_secs(at.max(0) as u64);
        let _ = std::fs::File::options()
            .write(true)
            .open(&dest)
            .and_then(|f| f.set_modified(when));
    }
    Ok(())
}

/// Extracts a ustar `tar` archive of `UDATA/<title_id>` and `TDATA/<title_id>` into `root`.
fn unpack_title_folders(root: &Path, title_id: &str, bytes: &[u8]) -> io::Result<()> {
    let prefixes = [format!("UDATA/{title_id}/"), format!("TDATA/{title_id}/")];
    for (path, at, data) in tar_read(bytes)? {
        let allowed = prefixes
            .iter()
            .any(|p| path.len() > p.len() && path[..p.len()].eq_ignore_ascii_case(p));
        if !allowed {
            return Err(io::Error::other("save archive contains an unexpected path"));
        }
        let dest = root.join(&path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, data)?;
        let when = UNIX_EPOCH + Duration::from_secs(at.max(0) as u64);
        let _ = std::fs::File::options()
            .write(true)
            .open(&dest)
            .and_then(|f| f.set_modified(when));
    }
    Ok(())
}

const TAR_BLOCK: usize = 512;

fn tar_put(all: &mut Vec<u8>, path: &str, at: i64, bytes: &[u8]) -> io::Result<()> {
    let mut head = [0u8; TAR_BLOCK];
    let split = if path.len() <= 100 {
        0
    } else {
        let long = || io::Error::other(format!("{path}: path too long for tar header"));
        let from = path.len() - 101;
        from + path[from..]
            .find('/')
            .filter(|at| from + at <= 155)
            .ok_or_else(long)?
    };
    let name = if split == 0 { path } else { &path[split + 1..] };
    let mut field = |at: usize, text: &[u8]| head[at..at + text.len()].copy_from_slice(text);
    field(0, name.as_bytes());
    field(100, b"0000644\0");
    field(108, b"0000000\0");
    field(116, b"0000000\0");
    field(124, format!("{:011o}\0", bytes.len()).as_bytes());
    field(136, format!("{:011o}\0", at.max(0)).as_bytes());
    field(148, b"        ");
    field(156, b"0");
    field(257, b"ustar\x0000");
    field(345, &path.as_bytes()[..split]);
    let sum: u32 = head.iter().map(|&b| u32::from(b)).sum();
    head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    all.extend(head);
    all.extend(bytes);
    all.resize(all.len().next_multiple_of(TAR_BLOCK), 0);
    Ok(())
}

fn tar_read(mut all: &[u8]) -> io::Result<Vec<(String, i64, &[u8])>> {
    let wrong = || io::Error::new(io::ErrorKind::InvalidData, "damaged save archive");
    let mut files = Vec::new();
    while let Some((head, rest)) = all.split_at_checked(TAR_BLOCK) {
        if head.iter().all(|&b| b == 0) {
            return Ok(files);
        }
        let text = |from: usize, to: usize| {
            let field = head[from..to].split(|&b| b == 0).next().unwrap_or_default();
            std::str::from_utf8(field)
                .map(str::trim)
                .map_err(|_| wrong())
        };
        let number = |from, to| i64::from_str_radix(text(from, to)?, 8).map_err(|_| wrong());
        let (name, before) = (text(0, 100)?, text(345, 500)?);
        let path = if before.is_empty() {
            name.into()
        } else {
            format!("{before}/{name}")
        };
        let safe = !path.is_empty()
            && !path.contains('\\')
            && path.split('/').all(|part| !["", ".", ".."].contains(&part));
        let size = usize::try_from(number(124, 135)?).map_err(|_| wrong())?;
        if !safe || head[156] != b'0' || size > rest.len() {
            return Err(wrong());
        }
        files.push((path, number(136, 147)?, &rest[..size]));
        all = rest
            .get(size.next_multiple_of(TAR_BLOCK)..)
            .unwrap_or_default();
    }
    Err(wrong())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_says_what_it_got_and_changes_nothing_of_the_stream() {
        for fine in [
            "_pad,1",
            "_frag,1",
            "START_VIDEO",
            "LOST_FRAME 7",
            "REQUEST_KEYFRAME",
            "CLIENT_FRAME_ACK 4 0 1.0 99",
        ] {
            assert!(of_a_player(fine), "{fine}");
        }
        for not in [
            "SETTINGS,{\"video_bitrate\":1}",
            "STOP_VIDEO",
            "STOP_AUDIO",
            "cmd,id",
            "r,8x8",
            "vb,1",
            "",
        ] {
            assert!(!of_a_player(not), "{not}");
        }
    }

    fn summary(multiplayer: bool) -> StreamSummary {
        StreamSummary {
            id: "s".into(),
            game_id: "g".into(),
            title: "t".into(),
            system: "nes".into(),
            emulator_id: "e".into(),
            host_profile_id: "host".into(),
            host_profile_name: "Host".into(),
            multiplayer,
            use_cpu: true,
            started_at: 0,
            width: 640,
            height: 480,
            encoder: "x264".into(),
            hardware: false,
            zero_copy: false,
        }
    }

    #[test]
    fn only_its_host_and_an_admin_reach_a_session_without_its_room() {
        for listed in [true, false] {
            let session = summary(listed);
            assert!(may_attach(&session, "host", false));
            assert!(may_attach(&session, "other", true), "an admin");
            assert!(
                !may_attach(&session, "other", false),
                "a profile of the server"
            );
            assert!(!may_attach(&session, "", false), "nobody");
        }
    }

    #[test]
    fn session_saves_stage_and_persist_memcards_and_xbox_files() {
        type SavedLog = Arc<Mutex<Vec<(String, &'static str, Vec<u8>)>>>;
        let dir = tempfile::tempdir().expect("tempdir");
        let saved: SavedLog = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&saved);
        let on_save: SaveCallback = Arc::new(move |_profile, game, kind, _emu, _sess, bytes| {
            sink.lock()
                .unwrap()
                .push((game.to_owned(), kind, bytes.to_vec()));
        });

        let card1_init = vec![0xAA; 64];
        let mut tracker = SessionSaves::stage(
            dir.path().to_path_buf(),
            dir.path().join("battery_out.sav"),
            "p1".into(),
            "ps2-sc2".into(),
            "ps2emu".into(),
            "stream-1".into(),
            true,
            None,
            &[
                StagedCard {
                    slot: 1,
                    save_key: "ps2-card1".into(),
                    initial: Some(card1_init.clone()),
                },
                StagedCard {
                    slot: 2,
                    save_key: "ps2-card2".into(),
                    initial: None,
                },
            ],
            None,
        );

        // Pre-staged card1 exists on disk before the core starts; card2 is absent.
        assert_eq!(
            std::fs::read(dir.path().join("cards/port1.sav")).unwrap(),
            card1_init
        );
        assert!(!dir.path().join("cards/port2.sav").exists());

        // Unchanged card does not trigger a redundant save.
        tracker.persist(&on_save, true);
        assert!(saved.lock().unwrap().is_empty());

        // Modifying card1 and creating card2 persists both under kind = "memcard".
        let card1_updated = vec![0xBB; 64];
        let card2_created = vec![0xCC; 64];
        std::fs::write(dir.path().join("cards/port1.sav"), &card1_updated).unwrap();
        std::fs::write(dir.path().join("cards/port2.sav"), &card2_created).unwrap();
        tracker.persist(&on_save, true);
        {
            let list = saved.lock().unwrap();
            assert_eq!(list.len(), 2);
            assert_eq!(list[0], ("ps2-card1".into(), "memcard", card1_updated));
            assert_eq!(list[1], ("ps2-card2".into(), "memcard", card2_created));
        }
        // Second persist without further edits is a no-op.
        tracker.persist(&on_save, true);
        assert_eq!(saved.lock().unwrap().len(), 2);

        // Xbox HDD title folders round-trip cleanly via ustar tar.
        let xb_dir = tempfile::tempdir().expect("xb tempdir");
        let xb_saved: SavedLog = Arc::new(Mutex::new(Vec::new()));
        let xb_sink = Arc::clone(&xb_saved);
        let xb_cb: SaveCallback = Arc::new(move |_p, game, kind, _e, _s, bytes| {
            xb_sink
                .lock()
                .unwrap()
                .push((game.to_owned(), kind, bytes.to_vec()));
        });
        let mut xb_tracker = SessionSaves::stage(
            xb_dir.path().to_path_buf(),
            xb_dir.path().join("battery_out.sav"),
            "p1".into(),
            "xbox-4d530002".into(),
            "xbemu".into(),
            "stream-2".into(),
            true,
            None,
            &[],
            Some(&StagedFiles::XboxTitle {
                title_id: "4d530002".into(),
                initial: None,
            }),
        );
        let udata_file = xb_dir
            .path()
            .join("hdd/Partition1/UDATA/4d530002/0001/save.bin");
        std::fs::create_dir_all(udata_file.parent().unwrap()).unwrap();
        std::fs::write(&udata_file, b"halo-save").unwrap();
        xb_tracker.persist(&xb_cb, true);
        let archive = {
            let list = xb_saved.lock().unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].0, "xbox-4d530002");
            assert_eq!(list[0].1, "files");
            list[0].2.clone()
        };

        // Re-staging the archive into a fresh session restores the exact file.
        let xb_dir2 = tempfile::tempdir().expect("xb tempdir 2");
        let _xb_tracker2 = SessionSaves::stage(
            xb_dir2.path().to_path_buf(),
            xb_dir2.path().join("battery_out.sav"),
            "p1".into(),
            "xbox-4d530002".into(),
            "xbemu".into(),
            "stream-3".into(),
            true,
            None,
            &[],
            Some(&StagedFiles::XboxTitle {
                title_id: "4d530002".into(),
                initial: Some(archive),
            }),
        );
        assert_eq!(
            std::fs::read(
                xb_dir2
                    .path()
                    .join("hdd/Partition1/UDATA/4d530002/0001/save.bin")
            )
            .unwrap(),
            b"halo-save"
        );

        // Directory-backed saves (nx2emu `saves/`) round-trip cleanly via ustar tar.
        let nx_dir = tempfile::tempdir().expect("nx tempdir");
        let nx_saved: SavedLog = Arc::new(Mutex::new(Vec::new()));
        let nx_sink = Arc::clone(&nx_saved);
        let nx_cb: SaveCallback = Arc::new(move |_p, game, kind, _e, _s, bytes| {
            nx_sink
                .lock()
                .unwrap()
                .push((game.to_owned(), kind, bytes.to_vec()));
        });
        let mut nx_tracker = SessionSaves::stage(
            nx_dir.path().to_path_buf(),
            nx_dir.path().join("battery_out.sav"),
            "p1".into(),
            "nx2-0100000000010000".into(),
            "nx2emu".into(),
            "stream-4".into(),
            true,
            None,
            &[],
            Some(&StagedFiles::Directory {
                subdir: "saves".into(),
                initial: None,
            }),
        );
        let nx_file = nx_dir.path().join("saves/0100000000010000/slot0.dat");
        std::fs::create_dir_all(nx_file.parent().unwrap()).unwrap();
        std::fs::write(&nx_file, b"nx2-save-data").unwrap();
        nx_tracker.persist(&nx_cb, true);
        let nx_archive = {
            let list = nx_saved.lock().unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].0, "nx2-0100000000010000");
            assert_eq!(list[0].1, "files");
            list[0].2.clone()
        };
        let nx_dir2 = tempfile::tempdir().expect("nx tempdir 2");
        let _nx_tracker2 = SessionSaves::stage(
            nx_dir2.path().to_path_buf(),
            nx_dir2.path().join("battery_out.sav"),
            "p1".into(),
            "nx2-0100000000010000".into(),
            "nx2emu".into(),
            "stream-5".into(),
            true,
            None,
            &[],
            Some(&StagedFiles::Directory {
                subdir: "saves".into(),
                initial: Some(nx_archive),
            }),
        );
        assert_eq!(
            std::fs::read(nx_dir2.path().join("saves/0100000000010000/slot0.dat")).unwrap(),
            b"nx2-save-data"
        );
    }

    #[test]
    fn default_stream_systems_match_all_non_browser_frontend_emulators() {
        for entry in frontend::cores::CATALOG {
            let expected_stream = !frontend::cores::plays_in_browsers(entry.emulator_id);
            assert_eq!(
                DEFAULT_STREAM_SYSTEMS.contains(&entry.folder),
                expected_stream,
                "mismatch for {} ({})",
                entry.folder,
                entry.emulator_id
            );
        }
        for folder in ["psx", "ps2", "dc", "gc"] {
            assert!(is_memcard_only_system(folder));
            assert!(uses_memcards(folder));
            assert!(!has_battery_save(folder));
        }
        assert!(!is_memcard_only_system("n64"));
        assert!(uses_memcards("n64"));
        assert!(has_battery_save("n64"));
        assert!(!has_battery_save("xbox"));
        assert!(!has_battery_save("nx2"));
        assert!(has_battery_save("nes"));
    }

    #[test]
    fn unpack_dir_files_rejects_traversal_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut bad = Vec::new();
        tar_put(&mut bad, "../escape.bin", 0, b"nope").unwrap();
        bad.resize(bad.len() + 1024, 0);
        assert!(unpack_dir_files(dir.path(), &bad).is_err());
    }

    #[test]
    fn ephemeral_session_saves_never_stage_or_persist_when_disabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let saved = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&saved);
        let on_save: SaveCallback = Arc::new(move |_profile, game, _kind, _emu, _sess, _bytes| {
            sink.lock().unwrap().push(game.to_owned());
        });

        let mut tracker = SessionSaves::stage(
            dir.path().to_path_buf(),
            dir.path().join("battery_out.sav"),
            "p1".into(),
            "ps2-sc2".into(),
            "ps2emu".into(),
            "stream-ephemeral".into(),
            false,
            Some(b"untrusted"),
            &[StagedCard {
                slot: 1,
                save_key: "ps2-card1".into(),
                initial: Some(vec![0xAA; 64]),
            }],
            None,
        );
        assert!(!dir.path().join("cards/port1.sav").exists());

        std::fs::write(dir.path().join("battery_out.sav"), b"local-only").unwrap();
        std::fs::create_dir_all(dir.path().join("cards")).unwrap();
        std::fs::write(dir.path().join("cards/port1.sav"), vec![0xBB; 64]).unwrap();
        tracker.persist(&on_save, true);
        assert!(saved.lock().unwrap().is_empty());
    }

    #[test]
    fn find_native_core_reads_installed_json_library_key() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let own = data.join("own-cores");
        let dir = frontend::cores::cores_dir(data).join("gcemu");
        std::fs::create_dir_all(&dir).unwrap();
        let ext = std::env::consts::DLL_EXTENSION;
        let older = dir.join(format!("gcemu_nightly_0000000.{ext}"));
        let active = dir.join(format!("gcemu_nightly_c4e5d76.{ext}"));
        std::fs::write(&older, b"old").unwrap();
        std::fs::write(&active, b"active").unwrap();
        let meta = frontend::cores::InstalledMeta {
            emulator: "gcemu".into(),
            channel: frontend::cores::Channel::Nightly,
            tag: "c4e5d76".into(),
            date: "2026-12-30".into(),
            sha256: None,
            library: format!("gcemu_nightly_c4e5d76.{ext}"),
        };
        std::fs::write(
            dir.join("installed.json"),
            serde_json::to_string_pretty(&meta).unwrap(),
        )
        .unwrap();

        let found = find_native_core_with_config(data, &own, "gcemu", None);
        assert_eq!(found, Some(active));
    }

    #[test]
    fn find_native_core_swaps_between_own_and_managed_and_falls_back_when_own_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let own = data.join("own-cores");
        let managed_dir = frontend::cores::cores_dir(data).join("ps2emu");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&managed_dir).unwrap();
        let ext = std::env::consts::DLL_EXTENSION;
        let own_path = own.join(format!("libps2emu_core.{ext}"));
        let managed_path = managed_dir.join(format!("ps2emu_stable_0.2.0.{ext}"));
        std::fs::write(&own_path, b"own").unwrap();
        std::fs::write(&managed_path, b"managed").unwrap();
        let meta = frontend::cores::InstalledMeta {
            emulator: "ps2emu".into(),
            channel: frontend::cores::Channel::Stable,
            tag: "0.2.0".into(),
            date: "2026-12-30".into(),
            sha256: None,
            library: format!("ps2emu_stable_0.2.0.{ext}"),
        };
        std::fs::write(
            managed_dir.join("installed.json"),
            serde_json::to_string_pretty(&meta).unwrap(),
        )
        .unwrap();

        // Default (no override) prefers own build on disk.
        assert_eq!(
            find_native_core_with_config(data, &own, "ps2emu", None),
            Some(own_path.clone())
        );
        // Explicit Stable/Nightly override prefers managed hub library.
        assert_eq!(
            find_native_core_with_config(
                data,
                &own,
                "ps2emu",
                Some(frontend::cores::Channel::Stable)
            ),
            Some(managed_path.clone())
        );
        // Switching back to Own activates own build again.
        assert_eq!(
            find_native_core_with_config(data, &own, "ps2emu", None),
            Some(own_path.clone())
        );
        // Removing own build from disk seamlessly falls back to managed hub library.
        std::fs::remove_file(&own_path).unwrap();
        assert_eq!(
            find_native_core_with_config(data, &own, "ps2emu", None),
            Some(managed_path)
        );
    }
}
