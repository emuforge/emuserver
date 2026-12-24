//! **Server-side game streaming registry and WebSocket proxy.**
//!
//! Each streamed game runs in its own isolated `emuserver-session` child process listening on a
//! private Unix domain socket (`<data_dir>/run/stream-<id>.sock`). `emuserver` authenticates every
//! HTTP and WebSocket request, stages and syncs versioned battery saves back into SQLite, tracks
//! live session visibility (`multiplayer` sessions appear on the landing for other profiles, who come
//! in through their rooms), and proxies `/api/websockets` (Selkies' video and sound) and `/api/game` (canonical `forge_app::Input` + `Control` RPC).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::extract::ws::{Message as AxumMsg, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::auth::random_hex;

/// Who may be let onto a session's sockets directly: its host and an admin. Whoever is on them runs
/// the game for everybody, so anyone else comes through its room (`/api/rooms/{id}/ws`), with the
/// ticket and the rights that the room gives them.
fn may_attach(summary: &StreamSummary, profile_id: &str, is_admin: bool) -> bool {
    is_admin || profile_id == summary.host_profile_id
}

/// Systems that default to server-side streaming in the browser (no WASM build or heavy 3D).
pub const DEFAULT_STREAM_SYSTEMS: &[&str] = &["xbox", "n64", "ps2"];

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

/// Callback invoked when a session produces an updated battery save or terminates.
pub type SaveCallback = Arc<dyn Fn(&str, &str, &str, &str, &[u8]) + Send + Sync>;

/// Callback invoked whenever the set of visible sessions changes (start, stop, multiplayer toggle).
pub type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

struct StreamEntry {
    summary: StreamSummary,
    save_key: String,
    play_session: String,
    socket_path: PathBuf,
    session_dir: PathBuf,
    save_out: PathBuf,
    stop_tx: Option<oneshot::Sender<()>>,
}

/// Thread-safe registry of active `emuserver-session` child processes.
pub struct Streams {
    data_dir: PathBuf,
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
    pub initial_save: Option<Vec<u8>>,
    pub now_secs: i64,
}

impl Streams {
    pub fn new(data_dir: PathBuf, on_save: SaveCallback, on_change: ChangeCallback) -> Arc<Self> {
        let run_dir = data_dir.join("run");
        let _ = std::fs::create_dir_all(&run_dir);
        Arc::new(Self {
            data_dir,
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
                return Err((403, "only the session host can change multiplayer visibility".into()));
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
        let core_path = find_native_core(&self.data_dir, &params.emulator_id).ok_or_else(|| {
            format!(
                "no native forge-c core found for {} (install via hub or set EMUSERVER_NATIVE_CORES_DIR)",
                params.emulator_id
            )
        })?;

        let id = random_hex(8)?;
        let play_session = format!("stream-{id}");
        let socket_path = self.run_dir.join(format!("stream-{id}.sock"));
        let session_dir = self.run_dir.join(format!("session-{id}"));
        std::fs::create_dir_all(&session_dir)
            .map_err(|e| format!("create session dir: {e}"))?;

        // Persist core shader/JIT caches (such as n64emu's `shaders/` and `hot/`) across
        // ephemeral streaming sessions so games do not recompile pipelines on every launch.
        #[cfg(unix)]
        {
            let cache_dir = self.data_dir.join("cache").join(&params.emulator_id);
            for sub in ["shaders", "hot"] {
                let target = cache_dir.join(sub);
                if std::fs::create_dir_all(&target).is_ok() {
                    let _ = std::os::unix::fs::symlink(&target, session_dir.join(sub));
                }
            }
        }

        let save_in = session_dir.join("battery_in.sav");
        let save_out = session_dir.join("battery_out.sav");
        if let Some(bytes) = &params.initial_save
            && !bytes.is_empty()
        {
            let _ = std::fs::write(&save_in, bytes);
        }

        let ss = &params.stream_settings;
        let ss_str = |k: &str| ss.get(k).and_then(Value::as_str).map(str::trim);
        let ss_bool = |k: &str| {
            ss.get(k).and_then(|v| {
                v.as_bool().or_else(|| {
                    v.as_str().map(|s| matches!(s.trim(), "1" | "on" | "On" | "true" | "True"))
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
            let mapped = if rc.eq_ignore_ascii_case("crf") { "crf" } else { "cbr" };
            cmd.arg("--rate-control").arg(mapped);
        }
        if let Some(raw) = ss_str("stream_bitrate") {
            match forge_app::stream::chosen_kbps(&raw) {
                Some(kbps) => cmd.arg("--bitrate").arg(kbps.to_string()),
                None => cmd.arg("--bitrate").arg("auto"),
            };
        }
        if let Some(crf) = ss
            .get("stream_crf")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        {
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
            cmd.arg("--cpu-threads").arg(if mt { "true" } else { "false" });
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

        let (stop_tx, stop_rx) = oneshot::channel();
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
                    save_out: save_out.clone(),
                    stop_tx: Some(stop_tx),
                },
            );
        }
        (self.on_change)();

        // Supervise child process: flush saves on stop request or natural exit, then clean up.
        let this = Arc::clone(self);
        let sup_id = id.clone();
        let sup_sock = socket_path;
        let sup_dir = session_dir;
        let sup_save_out = save_out;
        let sup_profile = params.host_profile_id;
        let sup_save_key = params.save_key;
        let sup_emu = params.emulator_id;
        let sup_play_session = play_session;
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {}
                _ = stop_rx => {
                    let _ = unix_http_request(&sup_sock, "POST", "/internal/save").await;
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            }
            if let Ok(bytes) = std::fs::read(&sup_save_out)
                && !bytes.is_empty()
            {
                (this.on_save)(&sup_profile, &sup_save_key, &sup_emu, &sup_play_session, &bytes);
            }
            let _ = std::fs::remove_file(&sup_sock);
            let _ = std::fs::remove_dir_all(&sup_dir);
            this.lock().remove(&sup_id);
            (this.on_change)();
        });

        Ok(summary)
    }

    /// Requests an immediate battery save flush on a running session and persists it into SQLite.
    pub async fn flush_save(
        &self,
        id: &str,
        profile_id: &str,
        is_admin: bool,
    ) -> Result<(), (u16, String)> {
        let (sock, save_out, host_profile, save_key, emu, play_session) = {
            let map = self.lock();
            let Some(entry) = map.get(id) else {
                return Err((404, "stream session not found".into()));
            };
            if entry.summary.host_profile_id != profile_id && !is_admin {
                return Err((403, "only the session host can flush saves".into()));
            }
            (
                entry.socket_path.clone(),
                entry.save_out.clone(),
                entry.summary.host_profile_id.clone(),
                entry.save_key.clone(),
                entry.summary.emulator_id.clone(),
                entry.play_session.clone(),
            )
        };
        let (status, _) = unix_http_request(&sock, "POST", "/internal/save")
            .await
            .map_err(|e| (502, e))?;
        if status != 200 {
            return Err((502, format!("session save returned HTTP {status}")));
        }
        if let Ok(bytes) = std::fs::read(&save_out)
            && !bytes.is_empty()
        {
            (self.on_save)(&host_profile, &save_key, &emu, &play_session, &bytes);
        }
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
            let err = parsed["error"].as_str().unwrap_or("failed to save state").to_owned();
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
            let err = parsed["error"].as_str().unwrap_or("failed to load state").to_owned();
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
        let theirs: Vec<String> =
            self.lock().values().filter(|e| e.summary.host_profile_id == profile_id).map(|e| e.summary.id.clone()).collect();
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

/// Locates a native `forge-c` shared library for `emulator_id`.
pub fn find_native_core(data_dir: &Path, emulator_id: &str) -> Option<PathBuf> {
    let ext = std::env::consts::DLL_EXTENSION;
    let exact_names = [
        format!("lib{emulator_id}_core.{ext}"),
        format!("lib{emulator_id}_libretro.{ext}"),
        format!("{emulator_id}_core.{ext}"),
        format!("{emulator_id}_libretro.{ext}"),
    ];

    if let Ok(raw) = std::env::var("EMUSERVER_NATIVE_CORES_DIR") {
        for dir in raw.split(':').map(str::trim).filter(|s| !s.is_empty()) {
            let base = Path::new(dir);
            for name in &exact_names {
                let p = base.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
            let sub = base.join(emulator_id);
            if let Some(found) = first_so_in(&sub, ext) {
                return Some(found);
            }
        }
    }

    // Standard `frontend::cores::CoreUpdater` install directory: `<data_dir>/cores/<emulator_id>/`.
    let installed_dir = frontend::cores::cores_dir(data_dir).join(emulator_id);
    let meta_path = installed_dir.join("installed.json");
    if let Ok(text) = std::fs::read_to_string(&meta_path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && let Some(file) = val["file"].as_str()
    {
        let p = installed_dir.join(file);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(found) = first_so_in(&installed_dir, ext) {
        return Some(found);
    }

    // Convenient local sibling repo builds during development (`../<emu>/target/release/`).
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

fn first_so_in(dir: &Path, ext: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            return Some(p);
        }
    }
    None
}

/// Returns all emulator ids from the official catalog that currently have a native core on disk.
pub fn list_available_native_cores(data_dir: &Path) -> Vec<String> {
    frontend::cores::CATALOG
        .iter()
        .filter(|entry| find_native_core(data_dir, entry.emulator_id).is_some())
        .map(|entry| entry.emulator_id.to_owned())
        .collect()
}

/// Probes and caches `emuforge_hello` JSON metadata for every available native core on disk.
///
/// Used by `/api/streams/capabilities` so pre-launch Core Settings in the browser UI expose
/// native-only cores (`n64emu`, `xbemu`, `ps2emu`) and native-only Vulkan settings on dual
/// WASM+native cores (`ps1emu`).
pub fn native_core_hellos(data_dir: &Path) -> BTreeMap<String, Value> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, u128, Value)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut out = BTreeMap::new();
    for entry in frontend::cores::CATALOG {
        let Some(path) = find_native_core(data_dir, entry.emulator_id) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let len = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis());
        if let Some((c_len, c_mtime, hello)) = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&path)
            && *c_len == len
            && *c_mtime == mtime
        {
            out.insert(entry.emulator_id.to_owned(), hello.clone());
            continue;
        }
        if let Ok(found) = forge_c::host::Found::probe(&path) {
            cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(path, (len, mtime, found.hello.clone()));
            out.insert(entry.emulator_id.to_owned(), found.hello);
        }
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
    let content_type =
        if json_body.is_some() { "Content-Type: application/json\r\n" } else { "" };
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
fn of_a_player(message: &str) -> bool {
    let word = message.split([',', ' ']).next().unwrap_or("");
    matches!(
        word,
        "_pad" | "_frag" | "START_VIDEO" | "START_AUDIO" | "LOST_FRAME" | "REQUEST_KEYFRAME" | "CLIENT_FRAME_ACK"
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
    let mut req = match tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url) {
        Ok(r) => r,
        Err(_) => return,
    };
    if let Some(proto) = protocol
        && let Ok(val) = http::HeaderValue::from_str(&proto)
    {
        req.headers_mut().insert(http::header::SEC_WEBSOCKET_PROTOCOL, val);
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
            map.retain(|_, hits| hits.back().is_some_and(|t| now.duration_since(*t) <= window));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_says_what_it_got_and_changes_nothing_of_the_stream() {
        for fine in ["_pad,1", "_frag,1", "START_VIDEO", "LOST_FRAME 7", "REQUEST_KEYFRAME", "CLIENT_FRAME_ACK 4 0 1.0 99"] {
            assert!(of_a_player(fine), "{fine}");
        }
        for not in ["SETTINGS,{\"video_bitrate\":1}", "STOP_VIDEO", "STOP_AUDIO", "cmd,id", "r,8x8", "vb,1", ""] {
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
            assert!(!may_attach(&session, "other", false), "a profile of the server");
            assert!(!may_attach(&session, "", false), "nobody");
        }
    }
}
