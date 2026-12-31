//! Game input, rumble feedback, and `forge_app::control` JSON RPC over `/api/game`, plus live
//! session health and token-table updates.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use forge_app::standalone::{ANALOG, AXES, Input, PLAYERS, Pointer};
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use selkies::stats::resources::ResourceMonitor;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use selkies::ws::WsService;
use selkies::ws::app::{AppCaptureHost, AppEncoderKnobs, AppSupervisor, DynamicTokens};
use selkies::ws::host::TokenEntry;
use forge_stream::game::ToGame;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use forge_app::stream::{Scale, View};

use crate::runner::{SessionCommand, SessionEvent, SessionMeta};

/// Shared state for `/api/game`, `/api/health`, and `/internal/tokens`.
#[derive(Clone)]
pub struct GameWsState {
    pub cmd_tx: mpsc::Sender<SessionCommand>,
    pub event_tx: broadcast::Sender<SessionEvent>,
    pub meta: Arc<Mutex<SessionMeta>>,
    pub tokens: Arc<DynamicTokens>,
    pub supervisor: Arc<AppSupervisor>,
    /// Selkies WebSockets service synced when rate control or CRF changes live.
    pub ws: Arc<WsService>,
    /// The stream's capture, configured through [`AppEncoderKnobs`].
    pub capture: Arc<AppCaptureHost>,
    /// Current application-owned encoder overrides.
    pub knobs: Arc<Mutex<AppEncoderKnobs>>,
    /// What the stream encoded.
    pub counters: Arc<Counters>,
    /// The server's load.
    pub monitor: Arc<ResourceMonitor>,
}

/// What the stream encoded so far: frames, and their bytes.
#[derive(Default)]
pub struct Counters {
    frames: AtomicU64,
    bytes: AtomicU64,
    /// How many players have the stats overlay on.
    watchers: std::sync::atomic::AtomicUsize,
}

impl Counters {
    /// One batch of encoded stripes, which are one frame.
    pub fn count(&self, stripes: &[pixelflux::sink::Frame]) {
        if stripes.is_empty() {
            return;
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
        let bytes: usize = stripes.iter().map(|s| s.data.len()).sum();
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Whether a player has the stats overlay on.
    pub fn watched(&self) -> bool {
        self.watchers.load(Ordering::Relaxed) > 0
    }

    fn now(&self) -> (u64, u64, u64) {
        (
            self.frames.load(Ordering::Relaxed),
            self.bytes.load(Ordering::Relaxed),
            crate::runner::STEPPED.load(Ordering::Relaxed),
        )
    }
}

/// The stream's figures since `before`, `seconds` ago.
fn figures(state: &GameWsState, before: (u64, u64, u64), seconds: f64) -> forge_stream::game::Stats {
    let (frames, bytes, stepped) = state.counters.now();
    let system = state.monitor.system();
    forge_stream::game::Stats {
        game_fps: stepped.saturating_sub(before.2) as f64 / seconds,
        encoded_fps: frames.saturating_sub(before.0) as f64 / seconds,
        video_mbps: bytes.saturating_sub(before.1) as f64 * 8.0 / seconds / 1_000_000.0,
        cpu_percent: system.as_ref().map_or(0.0, |s| s.cpu_percent),
        gpu_percent: state.monitor.gpu().map(|g| g.gpu_percent),
        mem_used: system.as_ref().map_or(0, |s| s.mem_used),
        mem_total: system.as_ref().map_or(0, |s| s.mem_total),
    }
}

/// Apply one of the stream's own settings, by its id in the menu, into [`AppEncoderKnobs`];
/// returns `false` for an unrecognized id or invalid value.
fn stream_setting(knobs: &mut AppEncoderKnobs, id: &str, value: &str) -> bool {
    let on = matches!(value.trim().to_ascii_lowercase().as_str(), "on" | "true" | "1" | "yes");
    match id {
        "stream_encoder" => knobs.codec = Some(crate::codec_from_encoder(value)),
        "stream_fullcolor" => knobs.fullcolor = Some(on),
        "stream_rate_control" => knobs.cbr = Some(!value.trim().eq_ignore_ascii_case("crf")),
        "stream_crf" => match value.trim().parse::<i32>() {
            Ok(crf) => knobs.crf = Some(crf.clamp(10, 51)),
            Err(_) => return false,
        },
        "stream_paint_over" => {
            knobs.paint_over = Some(on);
            knobs.cbr_cleanup = Some(on);
        }
        "stream_turbo" => knobs.streaming_mode = Some(on),
        "stream_use_cpu" => {
            knobs.use_cpu = Some(on);
            knobs.encode_node_index = Some(if on { -1 } else { 0 });
        }
        "stream_cpu_threads" => knobs.cpu_encode_threading = Some(on),
        _ => return false,
    }
    true
}

/// `GET /api/health`: reports live encoder, resolution, aspect ratio, and client presence.
pub async fn health_handler(State(state): State<GameWsState>) -> impl IntoResponse {
    let m = state.meta.lock().clone();
    Json(json!({
        "ok": true,
        "width": m.width,
        "height": m.height,
        "shape": m.shape,
        "encoder": m.encoder,
        "hardware": m.hardware,
        "zero_copy": m.zero_copy,
        "clients_present": state.supervisor.clients_present(),
        "info": m.info,
    }))
}

#[derive(Deserialize)]
pub struct TokensPayload {
    pub tokens: HashMap<String, TokenEntryPayload>,
    #[serde(default)]
    pub active_mk: Option<String>,
}

#[derive(Deserialize)]
pub struct TokenEntryPayload {
    pub role: String,
    #[serde(default)]
    pub slot: Value,
}

/// `POST /internal/tokens`: live token/slot table update from `emuserver`.
pub async fn tokens_handler(
    State(state): State<GameWsState>,
    Json(payload): Json<TokensPayload>,
) -> impl IntoResponse {
    let mapped = payload
        .tokens
        .into_iter()
        .map(|(k, v)| (k, TokenEntry { role: v.role, slot: v.slot }))
        .collect();
    state.tokens.set_tokens(mapped, payload.active_mk);
    Json(json!({ "ok": true }))
}

/// `POST /internal/save`: flush battery/memcard save to disk immediately.
pub async fn save_handler(State(state): State<GameWsState>) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if state.cmd_tx.send(SessionCommand::SaveNow { reply: tx }).await.is_err() {
        return Json(json!({ "ok": false, "error": "session ended" }));
    }
    match rx.await {
        Ok(Ok(())) => Json(json!({ "ok": true })),
        Ok(Err(e)) => Json(json!({ "ok": false, "error": e })),
        Err(_) => Json(json!({ "ok": false, "error": "session closed" })),
    }
}

#[derive(Deserialize)]
pub struct StatePathPayload {
    pub path: String,
}

/// `POST /internal/state/save`: write a savestate directly to `path` on local disk.
pub async fn state_save_handler(
    State(state): State<GameWsState>,
    Json(payload): Json<StatePathPayload>,
) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if state
        .cmd_tx
        .send(SessionCommand::SaveStateFile { path: std::path::PathBuf::from(payload.path), reply: tx })
        .await
        .is_err()
    {
        return Json(json!({ "ok": false, "error": "session ended" }));
    }
    match rx.await {
        Ok(Ok(())) => Json(json!({ "ok": true })),
        Ok(Err(e)) => Json(json!({ "ok": false, "error": e })),
        Err(_) => Json(json!({ "ok": false, "error": "session closed" })),
    }
}

/// `POST /internal/state/load`: load a savestate directly from `path` on local disk.
pub async fn state_load_handler(
    State(state): State<GameWsState>,
    Json(payload): Json<StatePathPayload>,
) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if state
        .cmd_tx
        .send(SessionCommand::LoadStateFile { path: std::path::PathBuf::from(payload.path), reply: tx })
        .await
        .is_err()
    {
        return Json(json!({ "ok": false, "error": "session ended" }));
    }
    match rx.await {
        Ok(Ok(loaded)) => Json(json!({ "ok": true, "loaded": loaded })),
        Ok(Err(e)) => Json(json!({ "ok": false, "error": e })),
        Err(_) => Json(json!({ "ok": false, "error": "session closed" })),
    }
}

/// `GET /api/game`: WebSocket for canonical `forge_app::Input`, rumble, and `Control` JSON RPC.
pub async fn game_ws_handler(
    State(state): State<GameWsState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_game_socket(state, socket))
}

const _: () = assert!(forge_stream::game::AXES == AXES && forge_stream::game::PLAYERS == PLAYERS);

async fn handle_game_socket(state: GameWsState, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(64);

    // Send initial hello + metadata snapshot.
    {
        let m = state.meta.lock().clone();
        let hello = json!({
            "type": "hello",
            "hello": m.hello,
            "info": m.info,
            "width": m.width,
            "height": m.height,
            "base_width": m.base_width,
            "base_height": m.base_height,
            "shape": m.shape,
            "square": m.look.square,
            "preferred": m.look.preferred,
            "controller": m.look.controller,
            "encoder": m.encoder,
            "hardware": m.hardware,
            "zero_copy": m.zero_copy,
            "kbps": m.kbps,
            "note": m.note,
        })
        .to_string();
        let _ = out_tx.send(hello).await;
    }

    // Forward session events (resolution/shape changes, rumble, session end) to client.
    let mut events = state.event_tx.subscribe();
    let event_out = out_tx.clone();
    let event_task = tokio::spawn(async move {
        while let Ok(ev) = events.recv().await {
            let msg = match ev {
                SessionEvent::Shape {
                    width,
                    height,
                    base_width,
                    base_height,
                    shape,
                    look,
                    zero_copy,
                    encoder,
                    kbps,
                    note,
                } => json!({
                    "type": "shape",
                    "kbps": kbps,
                    "note": note,
                    "width": width,
                    "height": height,
                    "base_width": base_width,
                    "base_height": base_height,
                    "shape": shape,
                    "square": look.square,
                    "preferred": look.preferred,
                    "controller": look.controller,
                    "zero_copy": zero_copy,
                    "encoder": encoder,
                }),
                SessionEvent::Rumble { player, low, high } => json!({
                    "type": "rumble",
                    "player": player,
                    "low": low,
                    "high": high,
                }),
                SessionEvent::Ended { reason } => json!({
                    "type": "ended",
                    "reason": reason,
                }),
            };
            if event_out.send(msg.to_string()).await.is_err() {
                break;
            }
        }
    });

    let stats_on = Arc::new(AtomicBool::new(false));
    let stats_task = {
        let (state, out, on) = (state.clone(), out_tx.clone(), Arc::clone(&stats_on));
        tokio::spawn(async move {
            let mut before = state.counters.now();
            let mut at = std::time::Instant::now();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let seconds = at.elapsed().as_secs_f64().max(0.001);
                let figures = figures(&state, before, seconds);
                before = state.counters.now();
                at = std::time::Instant::now();
                if on.load(Ordering::Relaxed) {
                    let text = forge_stream::game::FromGame::Stats(figures).to_text();
                    if out.send(text).await.is_err() {
                        break;
                    }
                }
            }
        })
    };
    let writer_task = tokio::spawn(async move {
        while let Some(text) = out_rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(parsed) = serde_json::from_str::<ToGame>(&text) else {
            continue;
        };
        match parsed {
            ToGame::Input {
                player,
                buttons,
                axes,
                pressure,
                triggers,
            } => {
                let mut p = [0u8; ANALOG];
                let copy = pressure.len().min(ANALOG);
                p[..copy].copy_from_slice(&pressure[..copy]);
                let _ = state
                    .cmd_tx
                    .try_send(SessionCommand::Input {
                        player,
                        triggers,
                        input: Input {
                            buttons,
                            axes,
                            pressure: p,
                        },
                    });
            }
            ToGame::Pointer {
                x,
                y,
                left,
                right,
                on_screen,
            } => {
                let dot = on_screen.then_some((x, y));
                let _ = state.cmd_tx.try_send(SessionCommand::Pointer(Pointer {
                    dot,
                    buttons: [left, right],
                }));
            }
            ToGame::Keys { lo, hi } => {
                let held = u128::from(lo) | (u128::from(hi) << 64);
                let _ = state.cmd_tx.try_send(SessionCommand::Keys(held));
            }
            ToGame::Plug { players } => {
                let _ = state.cmd_tx.try_send(SessionCommand::Plug(players));
            }
            ToGame::Control { id, call } => {
                let (reply_tx, reply_rx) = oneshot::channel();
                if state
                    .cmd_tx
                    .send(SessionCommand::Control {
                        call,
                        reply: reply_tx,
                    })
                    .await
                    .is_ok()
                {
                    let out = out_tx.clone();
                    tokio::spawn(async move {
                        if let Ok(reply) = reply_rx.await {
                            let msg = json!({
                                "type": "control_reply",
                                "id": id,
                                "reply": reply,
                            })
                            .to_string();
                            let _ = out.send(msg).await;
                        }
                    });
                }
            }
            ToGame::Scale { value } => {
                let _ = state.cmd_tx.try_send(SessionCommand::SetScale(Scale::parse(&value)));
            }
            ToGame::View {
                width,
                height,
                pixel_ratio,
            } => {
                let view = View {
                    width,
                    height,
                    pixel_ratio,
                };
                let _ = state.cmd_tx.try_send(SessionCommand::SetView(view));
            }
            ToGame::Bitrate { value } => {
                let kbps = forge_app::stream::chosen_kbps(&value);
                let _ = state.cmd_tx.try_send(SessionCommand::SetBitrate(kbps));
            }
            ToGame::Stats { on } => {
                if stats_on.swap(on, Ordering::Relaxed) != on {
                    if on {
                        state.counters.watchers.fetch_add(1, Ordering::Relaxed);
                    } else {
                        state.counters.watchers.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
            ToGame::Ping { at } => {
                let _ = out_tx.send(forge_stream::game::FromGame::Pong { at }.to_text()).await;
            }
            ToGame::Stream { id, value } => {
                let updated = {
                    let mut knobs = state.knobs.lock();
                    if !stream_setting(&mut knobs, &id, &value) {
                        continue;
                    }
                    knobs.clone()
                };
                state.capture.set_knobs(updated.clone());
                match id.as_str() {
                    "stream_rate_control" => {
                        let mode = if updated.cbr == Some(false) { "crf" } else { "cbr" };
                        state.ws.handle_opcode_rate_control(mode, "primary").await;
                    }
                    "stream_crf" => {
                        if let Some(crf) = updated.crf {
                            state.ws.handle_opcode_crf(i64::from(crf), "primary").await;
                        }
                    }
                    "stream_encoder" => {
                        let _ = state.cmd_tx.try_send(SessionCommand::RecomputeBitrate);
                    }
                    _ => {}
                }
            }
            ToGame::Quit => {
                let _ = state.cmd_tx.send(SessionCommand::Quit).await;
                break;
            }
        }
    }

    event_task.abort();
    stats_task.abort();
    if stats_on.load(Ordering::Relaxed) {
        state.counters.watchers.fetch_sub(1, Ordering::Relaxed);
    }
    writer_task.abort();
}
