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
use selkies::ws::app::{AppSupervisor, DynamicTokens};
use selkies::ws::host::TokenEntry;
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

/// A device pixel ratio a viewer leaves out.
fn one() -> f64 {
    1.0
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Input {
        #[serde(default)]
        player: usize,
        #[serde(default)]
        buttons: u32,
        #[serde(default)]
        axes: [i16; AXES],
        #[serde(default)]
        pressure: Vec<u8>,
    },
    Pointer {
        x: i32,
        y: i32,
        #[serde(default)]
        left: bool,
        #[serde(default)]
        right: bool,
        #[serde(default)]
        on_screen: bool,
    },
    Keys {
        lo: u64,
        hi: u64,
    },
    Plug {
        players: [bool; PLAYERS],
    },
    Control {
        id: Value,
        call: Value,
    },
    /// The stream scaling setting (`Auto`, `Off`, `2x` ... `4x`).
    Scale {
        value: String,
    },
    /// The game's rectangle on the viewer's screen in device pixels, and its device pixel ratio.
    View {
        width: u32,
        height: u32,
        #[serde(default = "one")]
        pixel_ratio: f64,
    },
    /// The bitrate setting (`Auto`, or `<n> Mbps`).
    Bitrate {
        value: String,
    },
    Quit,
}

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
        let Ok(parsed) = serde_json::from_str::<ClientMessage>(&text) else {
            continue;
        };
        match parsed {
            ClientMessage::Input {
                player,
                buttons,
                axes,
                pressure,
            } => {
                let mut p = [0u8; ANALOG];
                let copy = pressure.len().min(ANALOG);
                p[..copy].copy_from_slice(&pressure[..copy]);
                let _ = state
                    .cmd_tx
                    .try_send(SessionCommand::Input {
                        player,
                        input: Input {
                            buttons,
                            axes,
                            pressure: p,
                        },
                    });
            }
            ClientMessage::Pointer {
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
            ClientMessage::Keys { lo, hi } => {
                let held = u128::from(lo) | (u128::from(hi) << 64);
                let _ = state.cmd_tx.try_send(SessionCommand::Keys(held));
            }
            ClientMessage::Plug { players } => {
                let _ = state.cmd_tx.try_send(SessionCommand::Plug(players));
            }
            ClientMessage::Control { id, call } => {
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
            ClientMessage::Scale { value } => {
                let _ = state.cmd_tx.try_send(SessionCommand::SetScale(Scale::parse(&value)));
            }
            ClientMessage::View {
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
            ClientMessage::Bitrate { value } => {
                let kbps = forge_app::stream::chosen_kbps(&value);
                let _ = state.cmd_tx.try_send(SessionCommand::SetBitrate(kbps));
            }
            ClientMessage::Quit => {
                let _ = state.cmd_tx.send(SessionCommand::Quit).await;
                break;
            }
        }
    }

    event_task.abort();
    writer_task.abort();
}
