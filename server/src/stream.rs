//! Phase 4 remote streaming session coordinator for native-only cores (`ps2emu`, `xbemu`,
//! `n64emu`, etc.) backed by the `selkies` (`MPL-2.0`) media architecture (`pixelflux`,
//! `pcmflux`, `selkies-rtc`).
//!
//! Tracks active streaming leases per profile, exposes server codec & native-core capability
//! discovery, and enforces RBAC/ownership without pulling codec C/sys dependencies into the
//! default `emuserver` binary.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Canonical core IDs that require native streaming instead of browser WebAssembly execution.
const NATIVE_ONLY_CORES: &[&str] = &["ps2emu", "xbemu", "gcemu", "wiiemu", "dsemu", "3dsemu"];

/// Advertised media codecs matching `selkies` (`pixelflux` + `pcmflux`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamCapabilities {
    pub backend: String,
    pub available: bool,
    pub video_codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub native_cores: Vec<String>,
    pub wasm_fallback_blocked: Vec<String>,
    pub has_ice_servers: bool,
}

/// Active remote streaming session lease scoped to a profile.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamSession {
    pub id: String,
    pub profile_id: String,
    pub game_id: String,
    pub emulator_id: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub signaling_path: String,
    pub state: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Request body for `POST /api/stream/sessions`.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateStreamReq {
    pub game_id: String,
    #[serde(default)]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
}

/// In-memory lease registry for remote streaming sessions.
#[derive(Default)]
pub struct StreamManager {
    sessions: Mutex<HashMap<String, StreamSession>>,
}

impl StreamManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn capabilities(
        &self,
        native_cores_dir: Option<&Path>,
        wasm_cores: &HashSet<String>,
        has_ice_servers: bool,
    ) -> StreamCapabilities {
        let native_cores = scan_native_cores(native_cores_dir);
        let available = !native_cores.is_empty();
        let wasm_fallback_blocked: Vec<String> = NATIVE_ONLY_CORES
            .iter()
            .filter(|id| !wasm_cores.contains(**id))
            .map(|id| (*id).to_owned())
            .collect();
        StreamCapabilities {
            backend: "selkies-rtc (pixelflux + pcmflux)".into(),
            available,
            video_codecs: vec!["h264".into(), "vp9".into(), "av1".into()],
            audio_codecs: vec!["opus".into()],
            native_cores,
            wasm_fallback_blocked,
            has_ice_servers,
        }
    }

    pub fn create_session(
        &self,
        profile_id: &str,
        game_id: &str,
        emulator_id: &str,
        req: &CreateStreamReq,
        now: i64,
    ) -> StreamSession {
        let id = random_session_id();
        let video_codec = match req.video_codec.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("vp9") => "vp9",
            Some("av1") => "av1",
            _ => "h264",
        }
        .to_owned();
        let session = StreamSession {
            id: id.clone(),
            profile_id: profile_id.to_owned(),
            game_id: game_id.to_owned(),
            emulator_id: emulator_id.to_owned(),
            video_codec,
            audio_codec: "opus".into(),
            max_width: req.max_width.unwrap_or(1280).clamp(320, 3840),
            max_height: req.max_height.unwrap_or(720).clamp(240, 2160),
            fps: req.fps.unwrap_or(60).clamp(30, 120),
            signaling_path: format!("/ws/stream/{id}"),
            state: "pending_backend".into(),
            created_at: now,
            expires_at: now + 3600,
        };
        let mut guard = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, s| s.expires_at > now);
        guard.insert(id, session.clone());
        session
    }

    pub fn list_sessions(&self, profile_id: &str, is_admin: bool, now: i64) -> Vec<StreamSession> {
        let mut guard = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, s| s.expires_at > now);
        let mut out: Vec<StreamSession> = guard
            .values()
            .filter(|s| is_admin || s.profile_id == profile_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    }

    /// Removes a session if the caller owns it or is an admin. Returns `Ok(true)` if removed,
    /// `Ok(false)` if not found, or `Err(())` if owned by another profile.
    pub fn close_session(
        &self,
        id: &str,
        profile_id: &str,
        is_admin: bool,
    ) -> Result<bool, ()> {
        let mut guard = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(existing) = guard.get(id) else {
            return Ok(false);
        };
        if !is_admin && existing.profile_id != profile_id {
            return Err(());
        }
        guard.remove(id);
        Ok(true)
    }
}

fn scan_native_cores(dir: Option<&Path>) -> Vec<String> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file()
            && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            && stem.ends_with("emu")
        {
            out.push(stem.to_owned());
        }
    }
    out.sort();
    out.dedup();
    out
}

fn random_session_id() -> String {
    let mut buf = [0u8; 12];
    let _ = getrandom::fill(&mut buf);
    let mut out = String::with_capacity(28);
    out.push_str("efs_");
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_enforce_profile_isolation_and_expiry() {
        let mgr = StreamManager::new();
        let req = CreateStreamReq {
            game_id: "g1".into(),
            video_codec: Some("vp9".into()),
            max_width: Some(1920),
            max_height: Some(1080),
            fps: Some(60),
        };
        let s1 = mgr.create_session("alice", "g1", "ps2emu", &req, 1000);
        assert_eq!(s1.video_codec, "vp9");
        assert!(s1.signaling_path.starts_with("/ws/stream/efs_"));

        assert_eq!(mgr.list_sessions("alice", false, 1001).len(), 1);
        assert!(mgr.list_sessions("bob", false, 1001).is_empty());
        assert_eq!(mgr.list_sessions("bob", true, 1001).len(), 1);

        assert!(mgr.close_session(&s1.id, "bob", false).is_err());
        assert_eq!(mgr.close_session(&s1.id, "alice", false), Ok(true));
        assert!(mgr.list_sessions("admin", true, 1002).is_empty());

        let s2 = mgr.create_session("alice", "g2", "xbemu", &req, 1000);
        assert!(mgr.list_sessions("admin", true, s2.expires_at + 1).is_empty());
    }

    #[test]
    fn capabilities_reflect_wasm_fallback_matrix() {
        let mgr = StreamManager::new();
        let mut wasm = HashSet::new();
        wasm.insert("nesemu".into());
        let caps = mgr.capabilities(None, &wasm, false);
        assert!(!caps.available);
        assert!(caps.wasm_fallback_blocked.iter().any(|c| c == "ps2emu"));
        assert!(caps.video_codecs.contains(&"h264".to_owned()));
        assert_eq!(caps.audio_codecs, vec!["opus"]);
    }
}
