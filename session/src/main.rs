//! `emuserver-session`: one isolated child process per streamed game.
//!
//! Loads a `forge-c` dynamic core, runs it headlessly (supporting both `Pace::Steps` and
//! `Pace::Own` cores), encodes zero-copy GPU DMA-BUFs (VA-API / NVENC) or CPU frames (`x264`),
//! encodes Opus audio via `pcmflux::PushAudioEncoder`, and serves Selkies' WebSockets stream at
//! `/api/websockets` alongside canonical game input and `Control` RPC at `/api/game`.

mod audio;
mod game_ws;
mod runner;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use axum::Router;
use axum::routing::{get, post};
use parking_lot::Mutex;
use pcmflux::AudioCaptureSettings;
use pixelflux::CaptureSettings;
use pixelflux::encoders::Codec;
use selkies::settings::Settings;
use selkies::stats::StreamSource;
use selkies::ws::app::{
    AppCaptureHost, AppDisplay, AppEncoderKnobs, AppStats, AppSupervisor, DynamicTokens,
    NoopClipboard, NoopInput, NoopWebcam, PushAudioHost, SingleCaptureFactory,
    app_websocket_handler,
};
use selkies::ws::host::{CaptureHandle, WsDeps};
use selkies::ws::WsService;
use serde_json::{Map, Value};
use tokio::sync::{broadcast, mpsc};

use crate::game_ws::{
    GameWsState, game_ws_handler, health_handler, save_handler, state_load_handler,
    state_save_handler, tokens_handler,
};
use forge_app::stream::Scale;

use crate::runner::{RunnerConfig, SessionEvent, SessionMeta, run_session};

/// The bitrate an `Auto` stream starts at, in kbit/s, until its first frame gives it a size.
const FIRST_AUTO_KBPS: u32 = 8_000;

struct Args {
    core: PathBuf,
    game: PathBuf,
    data_dir: PathBuf,
    settings_json: Option<String>,
    encoder: String,
    rate_control: String,
    fullcolor: bool,
    paint_over: bool,
    turbo: bool,
    use_cpu: bool,
    cpu_threads: bool,
    scale: Scale,
    /// The video bitrate in kbit/s, or `None` for `Auto`.
    bitrate_kbps: Option<u32>,
    crf: i32,
    keyframe_interval: f64,
    vbv: f64,
    audio_bitrate: i32,
    fps: f64,
    listen: Option<String>,
    unix: Option<PathBuf>,
    dump_h264: Option<PathBuf>,
    dump_opus: Option<PathBuf>,
    save_in: Option<PathBuf>,
    save_out: Option<PathBuf>,
    frames: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let mut core = None;
    let mut game = None;
    let mut data_dir = None;
    let mut settings_json = None;
    let mut encoder = "h264enc".to_owned();
    let mut rate_control = "cbr".to_owned();
    let mut fullcolor = false;
    let mut paint_over = false;
    let mut turbo = false;
    let mut use_cpu = false;
    let mut cpu_threads = true;
    let mut scale = Scale::Auto;
    let mut bitrate_kbps = None;
    let mut crf = 22;
    let mut keyframe_interval = 4.0;
    let mut vbv = 4.0;
    let mut audio_bitrate = 128_000;
    let mut fps = 60.0;
    let mut listen = None;
    let mut unix = None;
    let mut dump_h264 = None;
    let mut dump_opus = None;
    let mut save_in = None;
    let mut save_out = None;
    let mut frames = None;

    while let Some(arg) = it.next() {
        let mut need = |name: &str| -> Result<String, String> {
            it.next().ok_or_else(|| format!("missing value for {name}"))
        };
        match arg.as_str() {
            "--core" => core = Some(PathBuf::from(need("--core")?)),
            "--game" => game = Some(PathBuf::from(need("--game")?)),
            "--data-dir" => data_dir = Some(PathBuf::from(need("--data-dir")?)),
            "--settings" => settings_json = Some(need("--settings")?),
            "--encoder" => encoder = need("--encoder")?,
            "--rate-control" => rate_control = need("--rate-control")?,
            "--fullcolor" => fullcolor = true,
            "--paint-over" => paint_over = true,
            "--turbo" => turbo = true,
            "--cpu" => use_cpu = true,
            "--cpu-threads" => {
                let raw = need("--cpu-threads")?;
                cpu_threads = !matches!(raw.trim(), "0" | "false" | "off" | "no");
            }
            "--stream-scale" => {
                scale = Scale::parse(&need("--stream-scale")?);
            }
            "--bitrate" => {
                let raw = need("--bitrate")?;
                bitrate_kbps = if raw.trim().eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(raw.trim().parse().map_err(|_| "invalid --bitrate")?)
                };
            }
            "--crf" => {
                crf = need("--crf")?.parse().map_err(|_| "invalid --crf")?;
            }
            "--keyframe-interval" => {
                keyframe_interval = need("--keyframe-interval")?
                    .parse()
                    .map_err(|_| "invalid --keyframe-interval")?;
            }
            "--vbv" => {
                vbv = need("--vbv")?.parse().map_err(|_| "invalid --vbv")?;
            }
            "--audio-bitrate" => {
                audio_bitrate = need("--audio-bitrate")?
                    .parse()
                    .map_err(|_| "invalid --audio-bitrate")?;
            }
            "--fps" => {
                fps = need("--fps")?.parse().map_err(|_| "invalid --fps")?;
            }
            "--listen" => listen = Some(need("--listen")?),
            "--unix" => unix = Some(PathBuf::from(need("--unix")?)),
            "--dump-h264" => dump_h264 = Some(PathBuf::from(need("--dump-h264")?)),
            "--dump-opus" => dump_opus = Some(PathBuf::from(need("--dump-opus")?)),
            "--save-in" => save_in = Some(PathBuf::from(need("--save-in")?)),
            "--save-out" => save_out = Some(PathBuf::from(need("--save-out")?)),
            "--frames" => {
                frames = Some(need("--frames")?.parse().map_err(|_| "invalid --frames")?);
            }
            "-h" | "--help" => {
                return Err(
                    "usage: emuserver-session --core <lib.so> --game <rom> --data-dir <dir> \
                     [--settings <json>] [--encoder <h264enc|h265enc|vp9enc|av1enc>] \
                     [--rate-control <cbr|crf>] [--bitrate <kbps|auto>] \
                     [--stream-scale <auto|off|2x|3x|4x>] [--crf <n>] [--fullcolor] \
                     [--paint-over] [--turbo] [--cpu] [--cpu-threads <bool>] \
                     [--keyframe-interval <secs>] [--vbv <frames>] \
                     [--audio-bitrate <bps>] [--fps <f>] \
                     [--listen <host:port> | --unix <path>] [--dump-h264 <file>] \
                     [--dump-opus <file>] [--frames <N>]"
                        .into(),
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Args {
        core: core.ok_or("--core is required")?,
        game: game.ok_or("--game is required")?,
        data_dir: data_dir.ok_or("--data-dir is required")?,
        settings_json,
        encoder,
        rate_control,
        fullcolor,
        paint_over,
        turbo,
        use_cpu,
        cpu_threads,
        scale,
        bitrate_kbps,
        crf,
        keyframe_interval,
        vbv,
        audio_bitrate,
        fps,
        listen,
        unix,
        dump_h264,
        dump_opus,
        save_in,
        save_out,
        frames,
    })
}

pub(crate) fn codec_from_encoder(name: &str) -> Codec {
    match name.trim().to_ascii_lowercase().replace('.', "").as_str() {
        "h265enc" | "h265" | "hevc" => Codec::H265,
        "vp9enc" | "vp9" => Codec::Vp9,
        "av1enc" | "av1" => Codec::Av1,
        _ => Codec::H264,
    }
}

/// Configure Selkies' global settings table for headless `selkies-web-core` game streaming driven
/// directly by emuforge's own InGame Streaming menu and MangoHud overlay (no Selkies sidebar).
fn install_selkies_settings(args: &Args) {
    let mut env = HashMap::<&str, String>::new();
    let is_cbr = !args.rate_control.eq_ignore_ascii_case("crf");
    let enc_order = match codec_from_encoder(&args.encoder) {
        Codec::H265 => "h265enc,h264enc,vp9enc,av1enc",
        Codec::Vp9 => "vp9enc,h264enc,h265enc,av1enc",
        Codec::Av1 => "av1enc,h264enc,h265enc,vp9enc",
        _ => "h264enc,h265enc,vp9enc,av1enc",
    };
    env.insert("SELKIES_MODE", "websockets".into());
    env.insert("SELKIES_ENCODER", enc_order.into());
    env.insert(
        "SELKIES_VIDEO_BITRATE",
        args.bitrate_kbps.unwrap_or(FIRST_AUTO_KBPS).to_string(),
    );
    env.insert("SELKIES_VIDEO_CRF", args.crf.to_string());
    env.insert(
        "SELKIES_RATE_CONTROL_MODE",
        if is_cbr { "cbr" } else { "crf" }.into(),
    );
    env.insert("SELKIES_CONGESTION_CONTROL", "true".into());
    env.insert("SELKIES_KEYFRAME_INTERVAL", args.keyframe_interval.to_string());
    env.insert("SELKIES_VIDEO_FULLCOLOR", args.fullcolor.to_string());
    env.insert("SELKIES_USE_PAINT_OVER_QUALITY", args.paint_over.to_string());
    env.insert("SELKIES_FRAMERATE", (args.fps.round() as i32).to_string());
    env.insert("SELKIES_VIDEO_STREAMING_MODE", args.turbo.to_string());
    env.insert("SELKIES_USE_CPU", args.use_cpu.to_string());
    env.insert("SELKIES_CPU_ENCODE_THREADING", args.cpu_threads.to_string());
    env.insert("SELKIES_AUDIO_BITRATE", args.audio_bitrate.to_string());
    env.insert("SELKIES_AUDIO_ENABLED", "true".into());
    env.insert("SELKIES_VIDEO_ON_START", "true".into());
    env.insert("SELKIES_AUDIO_ON_START", "true".into());
    env.insert("SELKIES_USE_CSS_SCALING", "true".into());

    // Pure selkies-web-core mode: emuforge's own InGame menu and MangoHud own all UI.
    env.insert("SELKIES_UI_SHOW_LOGO", "false".into());
    env.insert("SELKIES_UI_SHOW_SIDEBAR", "false".into());
    env.insert("SELKIES_UI_SHOW_CORE_BUTTONS", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_VIDEO_SETTINGS", "true".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_AUDIO_SETTINGS", "true".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_STATS", "true".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_FULLSCREEN", "true".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_GAMING_MODE", "true".into());

    // Hide desktop-specific Selkies sidebar panels (emuforge InGame menu and Room Hub own these).
    env.insert("SELKIES_UI_SIDEBAR_SHOW_SCREEN_SETTINGS", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_CLIPBOARD", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_FILES", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_APPS", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_SHARING", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_GAMEPADS", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_SHORTCUTS", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_WEBCAM", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_TRACKPAD", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_KEYBOARD_BUTTON", "false".into());
    env.insert("SELKIES_UI_SIDEBAR_SHOW_SOFT_BUTTONS", "false".into());
    env.insert("SELKIES_MICROPHONE_ENABLED", "false".into());
    env.insert("SELKIES_MICROPHONE_ON_START", "false".into());
    env.insert("SELKIES_GAMEPAD_ENABLED", "false".into());
    env.insert("SELKIES_GAMEPAD_ON_START", "false".into());
    env.insert("SELKIES_WEBCAM_ENABLED", "false".into());
    env.insert("SELKIES_WEBCAM_ON_START", "false".into());
    env.insert("SELKIES_ENABLE_CLIPBOARD", "false".into());
    env.insert("SELKIES_ENABLE_SHARING", "false".into());
    env.insert("SELKIES_ENABLE_RESIZE", "false".into());
    env.insert("SELKIES_ENABLE_CURSORS", "false".into());
    env.insert("SELKIES_USE_BROWSER_CURSORS", "false".into());
    env.insert("SELKIES_FILE_TRANSFERS", "".into());
    env.insert("SELKIES_MEDIA_PLAYER", "false".into());

    let parsed = Settings::parse(&[], &|key| env.get(key).cloned());
    selkies::settings::install(parsed);
}

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

/// Stops the game when the server that started it is gone. One that ends by itself stops its games; one
/// that is killed does not get to it.
fn end_with_server(server: u32, stop: Arc<AtomicBool>) {
    let _ = thread::Builder::new().name("emuserver-watch".into()).spawn(move || {
        while std::os::unix::process::parent_id() == server {
            thread::sleep(std::time::Duration::from_secs(1));
        }
        eprintln!("[emuserver-session] the server is gone");
        stop.store(true, Ordering::Release);
    });
}

#[tokio::main]
async fn main() {
    let server = std::os::unix::process::parent_id();
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Warn);
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };

    install_selkies_settings(&args);

    let settings_map: Map<String, Value> = match &args.settings_json {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map,
            _ => {
                eprintln!("--settings must be a JSON object");
                std::process::exit(2);
            }
        },
        None => Map::new(),
    };

    let prefer_dmabuf = !args.use_cpu;
    let is_cbr = !args.rate_control.eq_ignore_ascii_case("crf");
    let capture = AppCaptureHost::new(prefer_dmabuf);
    let initial_knobs = AppEncoderKnobs {
        codec: Some(codec_from_encoder(&args.encoder)),
        cbr: Some(is_cbr),
        crf: Some(args.crf),
        vbv_multiplier: Some(args.vbv),
        keyframe_interval_s: Some(args.keyframe_interval),
        cbr_cleanup: Some(args.paint_over),
        paint_over: Some(args.paint_over),
        streaming_mode: Some(args.turbo),
        fullcolor: Some(args.fullcolor),
        use_cpu: Some(args.use_cpu),
        cpu_encode_threading: Some(args.cpu_threads),
        encode_node_index: Some(if args.use_cpu { -1 } else { 0 }),
        ..AppEncoderKnobs::continuous_motion()
    };
    let knobs = Arc::new(Mutex::new(initial_knobs.clone()));
    capture.set_knobs(initial_knobs);
    let _ = capture.start(CaptureSettings {
        width: 640,
        height: 480,
        target_fps: args.fps,
        video_bitrate_kbps: args.bitrate_kbps.unwrap_or(FIRST_AUTO_KBPS) as i32,
        video_cbr_mode: is_cbr,
        acknowledge_references: true,
        ..Default::default()
    });

    let audio = match PushAudioHost::new(AudioCaptureSettings {
        sample_rate: audio::TARGET_RATE,
        channels: 2,
        opus_bitrate: args.audio_bitrate.clamp(32_000, 510_000),
        frame_duration_ms: 10.0,
        // A game's music rests on digital silence many times a second: gated, every rest would
        // stop the stream and the player would fill its cushion again at each, late by it.
        use_silence_gate: false,
        omit_audio_header: false,
        ..Default::default()
    }) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("failed to initialize audio encoder: {e}");
            std::process::exit(1);
        }
    };

    let display = AppDisplay::new(640, 480);
    let tokens = DynamicTokens::open();
    let supervisor = AppSupervisor::new();

    let ws_service = WsService::new(WsDeps {
        tokens: tokens.clone(),
        clipboard: Arc::new(NoopClipboard),
        display: display.clone(),
        captures: SingleCaptureFactory::new(Arc::clone(&capture)),
        audio: audio.clone(),
        webcam: Arc::new(NoopWebcam),
        stats: AppStats::new(),
        supervisor: supervisor.clone(),
        metrics: None,
    });
    ws_service.attach_input(Arc::new(NoopInput));
    ws_service.set_app_managed_primary(true);

    let meta = Arc::new(Mutex::new(SessionMeta {
        hello: Value::Null,
        info: Value::Null,
        width: 640,
        height: 480,
        base_width: 640,
        base_height: 480,
        shape: 4.0 / 3.0,
        look: runner::Look::default(),
        encoder: capture
            .stream_info()
            .map_or_else(|| "unknown".into(), |i| i.info.encoder),
        hardware: capture
            .stream_info()
            .is_some_and(|i| i.info.hardware),
        zero_copy: capture.supports_dmabuf(),
        kbps: args.bitrate_kbps.unwrap_or(FIRST_AUTO_KBPS),
        note: String::new(),
    }));

    let capture_for_game = Arc::clone(&capture);
    let counters = Arc::new(game_ws::Counters::default());
    {
        let counters = Arc::clone(&counters);
        let mut encoded = capture.subscribe();
        tokio::spawn(async move {
            loop {
                match encoded.recv().await {
                    Ok(batch) => counters.count(&batch.frames),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }
    let monitor = selkies::stats::resources::ResourceMonitor::new(1.0, 0, "", None);
    {
        // The server's load is sampled only while a player has the stats overlay on.
        let counters = Arc::clone(&counters);
        monitor.set_watched(move || counters.watched());
    }
    monitor.start();
    let (cmd_tx, cmd_rx) = mpsc::channel(256);
    let (event_tx, _) = broadcast::channel::<SessionEvent>(128);
    let stop_flag = Arc::new(AtomicBool::new(false));

    let rt_handle = tokio::runtime::Handle::current();
    let ws_for_resize = Arc::clone(&ws_service);
    let on_resize: Arc<dyn Fn(u32, u32) + Send + Sync> = Arc::new(move |w, h| {
        let ws = Arc::clone(&ws_for_resize);
        rt_handle.spawn(async move {
            ws.set_stream_resolution("primary", w as i32, h as i32)
                .await;
        });
    });
    let bitrate_handle = tokio::runtime::Handle::current();
    let ws_for_bitrate = Arc::clone(&ws_service);
    let on_bitrate: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(move |kbps| {
        let ws = Arc::clone(&ws_for_bitrate);
        bitrate_handle.spawn(async move {
            ws.handle_opcode_video_bitrate(f64::from(kbps), "primary").await;
        });
    });
    let fps_handle = tokio::runtime::Handle::current();
    let ws_for_fps = Arc::clone(&ws_service);
    let on_fps: Arc<dyn Fn(f64) + Send + Sync> = Arc::new(move |fps| {
        let ws = Arc::clone(&ws_for_fps);
        fps_handle.spawn(async move {
            ws.handle_opcode_fps(fps, "primary").await;
        });
    });

    let runner_cfg = RunnerConfig {
        core_path: args.core.clone(),
        game_path: args.game.clone(),
        data_dir: args.data_dir.clone(),
        settings: settings_map,
        use_cpu: args.use_cpu,
        scale: args.scale,
        bitrate_kbps: args.bitrate_kbps,
        dump_h264: args.dump_h264.clone(),
        dump_opus: args.dump_opus.clone(),
        save_in: args.save_in.clone(),
        save_out: args.save_out.clone(),
        max_frames: args.frames,
    };

    // Pure CLI dump/benchmark mode when no network listener is requested.
    if args.listen.is_none() && args.unix.is_none() {
        let res = tokio::task::spawn_blocking(move || {
            run_session(
                runner_cfg,
                capture,
                audio,
                display,
                meta,
                cmd_rx,
                event_tx,
                Some(on_resize),
                Some(on_bitrate),
                Some(on_fps),
                stop_flag,
            )
        })
        .await;
        match res {
            Ok(Ok(summary)) => {
                let secs = summary.elapsed.as_secs_f64().max(0.001);
                let fps = summary.frames_presented as f64 / secs;
                println!(
                    "emuserver-session done: {} frames ({} encoded: {} dmabuf, {} host), \
                     last {}x{}, encoder={}, {:.1}s ({:.1} fps)",
                    summary.frames_presented,
                    summary.frames_encoded,
                    summary.dmabuf_frames,
                    summary.host_frames,
                    summary.last_size.0,
                    summary.last_size.1,
                    summary.encoder,
                    secs,
                    fps
                );
            }
            Ok(Err(e)) => {
                eprintln!("session error: {e}");
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("session task panicked: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    // Live server mode: spawn emulator on a dedicated OS thread and serve HTTP/WS.
    let shutdown_notify = Arc::new(tokio::sync::Notify::new());
    let emu_done = Arc::clone(&shutdown_notify);
    let emu_stop = Arc::clone(&stop_flag);
    let emu_meta = Arc::clone(&meta);
    let emu_event_tx = event_tx.clone();
    let emu_thread = thread::Builder::new()
        .name("emuserver-core".into())
        .spawn(move || {
            let res = run_session(
                runner_cfg,
                capture,
                audio,
                display,
                emu_meta,
                cmd_rx,
                emu_event_tx,
                Some(on_resize),
                Some(on_bitrate),
                Some(on_fps),
                emu_stop,
            );
            if let Err(e) = res {
                eprintln!("[emuserver-session] core stopped with error: {e}");
            }
            emu_done.notify_waiters();
        })
        .expect("spawn emulator thread");

    let game_state = GameWsState {
        cmd_tx: cmd_tx.clone(),
        event_tx,
        meta,
        tokens,
        supervisor,
        ws: Arc::clone(&ws_service),
        capture: capture_for_game,
        knobs,
        counters,
        monitor,
    };

    let selkies_router = Router::new()
        .route("/api/websockets", get(app_websocket_handler))
        .route("/api/websockets/", get(app_websocket_handler))
        .with_state(ws_service);

    let game_router = Router::new()
        .route("/api/game", get(game_ws_handler))
        .route("/api/health", get(health_handler))
        .route("/internal/tokens", post(tokens_handler))
        .route("/internal/save", post(save_handler))
        .route("/internal/state/save", post(state_save_handler))
        .route("/internal/state/load", post(state_load_handler))
        .with_state(game_state);

    let app = selkies_router.merge(game_router);

    let make_shutdown = |stop: Arc<AtomicBool>, done: Arc<tokio::sync::Notify>| async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                stop.store(true, Ordering::Release);
            }
            _ = done.notified() => {}
        }
    };

    if let Some(sock_path) = args.unix {
        let _ = std::fs::remove_file(&sock_path);
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap_or_else(|e| {
            eprintln!("bind {}: {e}", sock_path.display());
            std::process::exit(1);
        });
        eprintln!("[emuserver-session] listening on unix:{}", sock_path.display());
        end_with_server(server, Arc::clone(&stop_flag));
        let shutdown = make_shutdown(Arc::clone(&stop_flag), Arc::clone(&shutdown_notify));
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await;
        let _ = std::fs::remove_file(&sock_path);
    } else if let Some(addr) = args.listen {
        let listener = tokio::net::TcpListener::bind(&addr).await.unwrap_or_else(|e| {
            eprintln!("bind {addr}: {e}");
            std::process::exit(1);
        });
        eprintln!("[emuserver-session] listening on http://{addr}");
        let shutdown = make_shutdown(Arc::clone(&stop_flag), Arc::clone(&shutdown_notify));
        let _ = axum::serve(NoDelayTcpListener(listener), app)
            .with_graceful_shutdown(shutdown)
            .await;
    }

    stop_flag.store(true, Ordering::Release);
    let _ = cmd_tx.send(runner::SessionCommand::Quit).await;
    let _ = emu_thread.join();
}

/// [`axum::serve::Listener`] wrapper that sets `TCP_NODELAY` on every accepted socket so small
/// low-resolution video WebSocket frames flush immediately instead of stalling for Linux's 40 ms
/// Nagle + delayed-ACK timer.
struct NoDelayTcpListener(tokio::net::TcpListener);

impl axum::serve::Listener for NoDelayTcpListener {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;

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
