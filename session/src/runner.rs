//! Headless emulator runner driving a `forge-c` core into Selkies' `AppCaptureHost` (zero-copy
//! DMA-BUF on GPU cores with CPU fallback) and `PushAudioHost`.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::thread;
use std::time::{Duration, Instant};

use forge_app::control::{Control, Target, answer};
use forge_app::library::settings_by_name;
use forge_app::screen::{DmabufPicture, Screen, ScreenHost};
use forge_app::session::{ResetHow, Session};
use forge_app::standalone::{Input, PLAYERS, Pace, Pointer, Waker};
use forge_c::host::Found;
use parking_lot::Mutex;
use pcmflux::{AudioCaptureSettings, PushAudioEncoder};
use pixelflux::encoders::dmabuf::DmabufDesc;
use pixelflux::pipeline::Damage;
use selkies::stats::StreamSource;
use selkies::ws::app::{AppCaptureHost, AppDisplay, PushAudioHost};
use selkies::ws::host::CaptureHandle;
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::audio::{PacedSoundSink, StereoResampler, TARGET_RATE};

/// Server-side integer prescaling mode applied before encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrescaleMode {
    #[default]
    Off,
    Auto,
    X2,
    X3,
    X4,
}

impl PrescaleMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "auto (720p+)" => Self::Auto,
            "2x" | "2" => Self::X2,
            "3x" | "3" => Self::X3,
            "4x" | "4" => Self::X4,
            _ => Self::Off,
        }
    }

    pub fn apply(self, base_w: u32, base_h: u32) -> (u32, u32) {
        if base_w == 0 || base_h == 0 {
            return (base_w, base_h);
        }
        const MAX_DIM: u32 = 4096;
        let desired = match self {
            Self::Off => 1,
            Self::Auto => {
                if base_h < 720 {
                    720u32.div_ceil(base_h).clamp(1, 4)
                } else {
                    1
                }
            }
            Self::X2 => 2,
            Self::X3 => 3,
            Self::X4 => 4,
        };
        let mut factor = desired;
        while factor > 1
            && (base_w.saturating_mul(factor) > MAX_DIM || base_h.saturating_mul(factor) > MAX_DIM)
        {
            factor -= 1;
        }
        let even = |v: u32| (v.max(2)) & !1;
        (even(base_w.saturating_mul(factor)), even(base_h.saturating_mul(factor)))
    }
}

/// Commands sent from WebSocket handlers to the emulator thread.
pub enum SessionCommand {
    Input {
        player: usize,
        input: Input,
    },
    Pointer(Pointer),
    Keys(u128),
    Plug([bool; PLAYERS]),
    Control {
        call: Value,
        reply: oneshot::Sender<Value>,
    },
    SetPrescale(PrescaleMode),
    SaveNow {
        reply: oneshot::Sender<Result<(), String>>,
    },
    SaveStateFile {
        path: PathBuf,
        reply: oneshot::Sender<Result<(), String>>,
    },
    LoadStateFile {
        path: PathBuf,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    Quit,
}

/// Out-of-band notifications broadcast to connected game WebSocket clients.
#[derive(Clone, Debug)]
pub enum SessionEvent {
    Shape {
        width: u32,
        height: u32,
        base_width: u32,
        base_height: u32,
        shape: f64,
        zero_copy: bool,
        encoder: String,
    },
    Rumble {
        player: usize,
        low: f32,
        high: f32,
    },
    Ended {
        reason: String,
    },
}

/// Snapshot of live session metadata shared with HTTP/WS handlers.
#[derive(Clone, Debug)]
pub struct SessionMeta {
    pub hello: Value,
    pub info: Value,
    pub width: u32,
    pub height: u32,
    pub base_width: u32,
    pub base_height: u32,
    pub shape: f64,
    pub encoder: String,
    pub hardware: bool,
    pub zero_copy: bool,
}

/// Configuration for running one emulator session.
pub struct RunnerConfig {
    pub core_path: PathBuf,
    pub game_path: PathBuf,
    pub data_dir: PathBuf,
    pub settings: Map<String, Value>,
    pub use_cpu: bool,
    pub prescale: PrescaleMode,
    pub dump_h264: Option<PathBuf>,
    pub dump_opus: Option<PathBuf>,
    pub save_in: Option<PathBuf>,
    pub save_out: Option<PathBuf>,
    pub max_frames: Option<u64>,
}

/// Compute square-pixel encoding dimensions `(enc_w, enc_h)` from a console's raw pixel buffer
/// `(raw_w, raw_h)` and its target display aspect ratio `display_aspect`.
///
/// Always scales the shorter axis up (never downsampling) and rounds to even dimensions so 4:2:0
/// video encoders and WebCodecs display non-square retro framebuffers (such as N64's `570x213` /
/// `2280x852` VI output or NES's `256x240`) at their exact TV aspect ratio instead of a stretched
/// bar. Leaves already square-pixel outputs within 4% untouched.
fn square_pixel_size(raw_w: u32, raw_h: u32, display_aspect: f64) -> (u32, u32) {
    if raw_w == 0
        || raw_h == 0
        || !display_aspect.is_finite()
        || !(0.2..=5.0).contains(&display_aspect)
    {
        return (raw_w, raw_h);
    }
    let raw_aspect = f64::from(raw_w) / f64::from(raw_h);
    if ((raw_aspect / display_aspect) - 1.0).abs() <= 0.04 {
        return (raw_w, raw_h);
    }
    let round_even = |v: f64| -> u32 {
        let n = (v.round().max(2.0)) as u32;
        if n.is_multiple_of(2) { n } else { n + 1 }
    };
    if raw_aspect > display_aspect {
        // Non-square tall pixels (e.g. N64 570x213 @ 4:3 -> 570x428, 2280x852 -> 2280x1710).
        (
            round_even(f64::from(raw_w)),
            round_even(f64::from(raw_w) / display_aspect),
        )
    } else {
        // Non-square wide pixels (e.g. NES 256x240 @ 4:3 -> 320x240, Xbox 16:9 640x480 -> 854x480).
        (
            round_even(f64::from(raw_h) * display_aspect),
            round_even(f64::from(raw_h)),
        )
    }
}

/// Bridge implementing [`ScreenHost`] so GPU cores deliver zero-copy DMA-BUFs straight into
/// `AppCaptureHost::push_dmabuf_scaled` while CPU cores write directly into a reusable pixel
/// buffer.
struct StreamScreenHost {
    capture: Arc<AppCaptureHost>,
    use_cpu: bool,
    prescale: PrescaleMode,
    display_shape: f64,
    cpu_pixels: Vec<u8>,
    last_cpu_size: Option<(u32, u32)>,
    last_base_size: Option<(u32, u32)>,
    last_encoded_size: Option<(u32, u32)>,
    used_dmabuf: bool,
    encoded_frames: u64,
    dmabuf_frames: u64,
    host_frames: u64,
}

impl StreamScreenHost {
    fn new(capture: Arc<AppCaptureHost>, use_cpu: bool, prescale: PrescaleMode) -> Self {
        Self {
            capture,
            use_cpu,
            prescale,
            display_shape: 4.0 / 3.0,
            cpu_pixels: Vec::new(),
            last_cpu_size: None,
            last_base_size: None,
            last_encoded_size: None,
            used_dmabuf: false,
            encoded_frames: 0,
            dmabuf_frames: 0,
            host_frames: 0,
        }
    }

    fn reset_frame(&mut self, display_shape: f64) {
        self.display_shape = display_shape;
        self.last_cpu_size = None;
        self.last_base_size = None;
        self.last_encoded_size = None;
    }

    /// Encode CPU pixels if the core wrote into `map_pixels` during `present()`.
    fn flush_cpu(&mut self) -> Option<(u32, u32)> {
        let (w, h) = self.last_cpu_size?;
        // Skip tiny blank-VI placeholders (e.g. N64's 4x3 black frame while VI is off during boot)
        // so hardware encoders (VA-API minimum 32x32) are not torn down or downgraded to CPU.
        if w < 32 || h < 32 {
            self.last_cpu_size = None;
            return None;
        }
        self.used_dmabuf = false;
        let stride = w as usize * 4;
        let (base_w, base_h) = square_pixel_size(w, h, self.display_shape);
        let (enc_w, enc_h) = self.prescale.apply(base_w, base_h);
        if self.capture.push_host_scaled(
            &self.cpu_pixels,
            stride,
            w,
            h,
            enc_w,
            enc_h,
            true,
            Damage::Area(1.0),
        ) {
            self.encoded_frames += 1;
            self.host_frames += 1;
        }
        self.last_base_size = Some((base_w, base_h));
        self.last_encoded_size = Some((enc_w, enc_h));
        Some((enc_w, enc_h))
    }

    fn presented_size(&self) -> Option<(u32, u32)> {
        self.last_encoded_size
    }

    fn presented_base_size(&self) -> Option<(u32, u32)> {
        self.last_base_size
    }
}

impl ScreenHost for StreamScreenHost {
    fn map_pixels(&mut self, width: u32, height: u32) -> &mut [u8] {
        let bytes = width as usize * height as usize * 4;
        self.cpu_pixels.resize(bytes, 0);
        self.last_cpu_size = Some((width, height));
        &mut self.cpu_pixels[..]
    }

    fn accepts_dmabuf(&self) -> bool {
        !self.use_cpu && self.capture.supports_dmabuf()
    }

    fn dmabuf(&mut self, picture: DmabufPicture) -> Result<(), String> {
        let desc = DmabufDesc::single_plane(
            picture.size.0,
            picture.size.1,
            picture.drm_format,
            picture.modifier,
            picture.fd,
            picture.offset as u32,
            picture.stride,
        );
        let (base_w, base_h) = square_pixel_size(picture.size.0, picture.size.1, self.display_shape);
        let (enc_w, enc_h) = self.prescale.apply(base_w, base_h);
        let emitted =
            self.capture
                .push_dmabuf_scaled(&desc, enc_w, enc_h, Damage::Area(1.0))?;
        self.last_base_size = Some((base_w, base_h));
        self.last_encoded_size = Some((enc_w, enc_h));
        self.used_dmabuf = true;
        if emitted {
            self.encoded_frames += 1;
            self.dmabuf_frames += 1;
        }
        Ok(())
    }
}

/// [`Control`] adapter around the headless [`Session`] so `forge_app::control::answer` handles
/// live settings (`render_scale` 1x->4x), savestates, reset, pause, and quit.
struct HeadlessControl<'a> {
    session: &'a mut Session,
    paused: &'a mut bool,
    quit: &'a mut bool,
    frame: u64,
    slot: usize,
    last_size: (u32, u32),
    last_pixels: &'a [u8],
}

impl Control for HeadlessControl<'_> {
    fn session(&self) -> &Session {
        self.session
    }

    fn session_mut(&mut self) -> &mut Session {
        self.session
    }

    fn has_app_settings(&self) -> bool {
        false
    }

    fn paused(&self) -> bool {
        *self.paused
    }

    fn frame(&self) -> u64 {
        self.frame
    }

    fn slot(&self) -> usize {
        self.slot
    }

    fn pause(&mut self, paused: bool) {
        *self.paused = paused;
        if self.session.pace() == Pace::Own {
            self.session.console().run(!paused);
        }
    }

    fn set(&mut self, setting: usize, value: i32) {
        self.session.set(setting, value);
    }

    fn save_state(&mut self, to: &Target) -> Result<(), String> {
        let (size, pic) = self.picture();
        match to {
            Target::Slot(s) => {
                self.slot = *s;
                self.session.save_slot(*s, (size, &pic))
            }
            Target::Path(path) => self.session.save_file(path),
        }
    }

    fn load_state(&mut self, from: &Target) -> Result<bool, String> {
        match from {
            Target::Slot(s) => {
                self.slot = *s;
                self.session.load_slot(*s)
            }
            Target::Path(path) => self.session.load_file(path),
        }
    }

    fn reset(&mut self, hard: bool) -> Result<ResetHow, String> {
        if !hard && self.session.reset_button() {
            Ok(ResetHow::Button)
        } else {
            self.session.power_cycle()?;
            Ok(ResetHow::Power)
        }
    }

    fn picture(&self) -> ((u32, u32), Vec<u8>) {
        if !self.last_pixels.is_empty() && self.last_size.0 > 0 && self.last_size.1 > 0 {
            (self.last_size, self.last_pixels.to_vec())
        } else {
            ((4, 3), vec![0; 4 * 3 * 4])
        }
    }

    fn quit(&mut self) {
        *self.quit = true;
    }
}

/// Summary returned when CLI dump mode finishes.
#[derive(Debug)]
pub struct RunSummary {
    pub frames_presented: u64,
    pub frames_encoded: u64,
    pub dmabuf_frames: u64,
    pub host_frames: u64,
    pub last_size: (u32, u32),
    pub encoder: String,
    pub elapsed: Duration,
}

/// Run the emulator session on the current thread (intended for a dedicated OS thread).
pub fn run_session(
    cfg: RunnerConfig,
    capture: Arc<AppCaptureHost>,
    audio: Arc<PushAudioHost>,
    display: Arc<AppDisplay>,
    meta: Arc<Mutex<SessionMeta>>,
    mut cmd_rx: mpsc::Receiver<SessionCommand>,
    event_tx: broadcast::Sender<SessionEvent>,
    on_resize: Option<Arc<dyn Fn(u32, u32) + Send + Sync>>,
    stop_flag: Arc<AtomicBool>,
) -> Result<RunSummary, String> {
    let found = Found::probe(&cfg.core_path)?;
    let core = found.core()?;
    let given = settings_by_name(core, &cfg.settings).map_err(|e| e.text)?;

    // Waker for `Pace::Own` cores (`xbemu`).
    let wake_pair = Arc::new((StdMutex::new(false), Condvar::new()));
    let wake_clone = Arc::clone(&wake_pair);
    let waker = Waker::from_fn(move || {
        let (lock, cv) = &*wake_clone;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_one();
    });

    std::fs::create_dir_all(&cfg.data_dir)
        .map_err(|e| format!("create data_dir {}: {e}", cfg.data_dir.display()))?;

    let mut session = Session::open(
        core,
        &cfg.game_path,
        &cfg.data_dir,
        false,
        &given,
        waker,
    )?;

    if let Some(save_in) = &cfg.save_in
        && let Ok(bytes) = std::fs::read(save_in)
        && !bytes.is_empty()
    {
        if !session.console().load_battery(&bytes) {
            log::warn!("core did not load staged battery save {}", save_in.display());
        }
    }

    // Optional raw H.264 dump subscriber (strips Selkies' 12-byte 0x04 wire header to write raw
    // Annex-B H.264 playable directly by ffplay/mpv/ffmpeg).
    let mut dump_rx = cfg.dump_h264.as_ref().map(|_| capture.subscribe());
    let mut dump_h264_file = match &cfg.dump_h264 {
        Some(path) => Some(
            File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?,
        ),
        None => None,
    };

    // Optional raw Opus dump encoder (writes length-prefixed Opus packets or raw Ogg via pcmflux).
    let dump_opus_enc = match &cfg.dump_opus {
        Some(path) => {
            let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
            let enc = PushAudioEncoder::new(AudioCaptureSettings {
                sample_rate: TARGET_RATE,
                channels: 2,
                opus_bitrate: 128_000,
                frame_duration_ms: 20.0,
                omit_audio_header: true,
                ..Default::default()
            })
            .map_err(|e| format!("dump opus encoder: {e}"))?;
            Some(Arc::new(Mutex::new((enc, file))))
        }
        None => None,
    };

    let dump_audio_cb: Option<Arc<dyn Fn(&[i16]) + Send + Sync>> = dump_opus_enc.as_ref().map(|s| {
        let shared = Arc::clone(s);
        Arc::new(move |pcm: &[i16]| {
            let mut g = shared.lock();
            let (enc, file) = &mut *g;
            enc.push_i16(pcm, |frame| {
                let len = (frame.len() as u32).to_le_bytes();
                let _ = file.write_all(&len);
                let _ = file.write_all(frame.as_bytes());
            });
        }) as Arc<dyn Fn(&[i16]) + Send + Sync>
    });

    // Attach real-time paced audio sink for `Pace::Own` cores (`xbemu`).
    let _paced_audio = if session.pace() == Pace::Own {
        let (_sink, feed, guard) = PacedSoundSink::start(Arc::clone(&audio), dump_audio_cb.clone());
        session.console().sound_feed(feed);
        session.console().run(true);
        Some(guard)
    } else {
        None
    };

    let display_shape_of = |s: &Session| -> f64 {
        let c = s.console_ref();
        c.preferred_shape().unwrap_or_else(|| {
            let sq = c.square();
            if sq.is_finite() && (0.2..=5.0).contains(&sq) {
                sq
            } else {
                4.0 / 3.0
            }
        })
    };

    // Populate initial metadata snapshot.
    {
        let c = session.console_ref();
        let initial_shape = display_shape_of(&session);
        let info = json!({
            "title": session.title(),
            "id": session.id(),
            "pace": match session.pace() { Pace::Steps => "steps", Pace::Own => "own" },
            "rumbles": session.rumbles(),
            "uses_mouse": c.uses_mouse(),
            "changes_discs": c.changes_discs(),
            "frame_rate": c.frame_rate(),
            "square": c.square(),
            "preferred_shape": c.preferred_shape(),
        });
        let mut m = meta.lock();
        m.hello = found.hello.clone();
        m.info = info;
        m.shape = initial_shape;
    }

    let mut host = StreamScreenHost::new(Arc::clone(&capture), cfg.use_cpu, cfg.prescale);
    let mut mem_scratch = Vec::new();
    let mut aux_scratch = Vec::new();
    let mut resampler = StereoResampler::default();

    let mut inputs = [Input::default(); PLAYERS];
    let mut plugged = [true, false, false, false];
    session.plug(plugged, true);

    let mut paused = false;
    let mut quit = false;
    let mut frames_presented = 0u64;
    let mut last_size = (0u32, 0u32);
    let mut last_base_size = (0u32, 0u32);
    let mut last_shape = display_shape_of(&session);
    let mut last_motors = [[0.0f32; 2]; PLAYERS];
    let pace = session.pace();
    let frame_rate = session.console_ref().frame_rate().clamp(15.0, 240.0);
    let frame_period = Duration::from_secs_f64(1.0 / frame_rate);
    let mut next_tick = Instant::now();
    let started = Instant::now();
    let slot = 0usize;

    while !quit && !stop_flag.load(Ordering::Acquire) {
        // Drain pending commands from game WebSocket.
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                SessionCommand::Input { player, input } => {
                    if player < PLAYERS {
                        inputs[player] = input;
                    }
                }
                SessionCommand::Pointer(p) => session.console().set_pointer(p),
                SessionCommand::Keys(k) => session.console().set_keys(k),
                SessionCommand::Plug(mask) => {
                    plugged = mask;
                    session.plug(plugged, true);
                }
                SessionCommand::Control { call, reply } => {
                    let mut ctl = HeadlessControl {
                        session: &mut session,
                        paused: &mut paused,
                        quit: &mut quit,
                        frame: frames_presented,
                        slot,
                        last_size: host.last_cpu_size.unwrap_or(last_size),
                        last_pixels: &host.cpu_pixels,
                    };
                    let resp = match call.as_object() {
                        Some(map) => match answer(&mut ctl, map) {
                            Ok(ok) => json!({ "ok": ok }),
                            Err(e) => {
                                json!({ "error": { "code": e.code.name(), "text": e.text } })
                            }
                        },
                        None => json!({ "error": { "code": "bad_request", "text": "call must be an object" } }),
                    };
                    let _ = reply.send(resp);
                }
                SessionCommand::SetPrescale(mode) => {
                    host.prescale = mode;
                }
                SessionCommand::SaveNow { reply } => {
                    session.keep_saves();
                    if let Some(save_out) = &cfg.save_out
                        && let Some(bytes) = session.console_ref().battery()
                        && !bytes.is_empty()
                    {
                        let _ = std::fs::write(save_out, bytes);
                    }
                    let _ = reply.send(Ok(()));
                }
                SessionCommand::SaveStateFile { path, reply } => {
                    // Store raw unwrapped core state bytes matching `forge-wasm` and desktop
                    // `server_states.rs` so saves are unified across browser, desktop, and stream.
                    let res = session.console().save().and_then(|bytes| {
                        if bytes.is_empty() {
                            return Err("the console gave no state".into());
                        }
                        std::fs::write(&path, &bytes)
                            .map_err(|e| format!("write state {}: {e}", path.display()))
                    });
                    let _ = reply.send(res);
                }
                SessionCommand::LoadStateFile { path, reply } => {
                    let res = std::fs::read(&path)
                        .map_err(|e| format!("read state {}: {e}", path.display()))
                        .and_then(|bytes| {
                            if bytes.starts_with(b"EMUFORG\x01") {
                                let emu = session.emulator().name.to_owned();
                                let gid = session.id().to_owned();
                                let raw = forge_state::unpack(&bytes, &emu, &gid)?;
                                session.load_raw_state(raw, None)
                            } else {
                                session.load_raw_state(&bytes, None)
                            }
                        });
                    let _ = reply.send(res);
                }
                SessionCommand::Quit => {
                    quit = true;
                }
            }
        }
        if quit {
            break;
        }

        if paused {
            thread::sleep(Duration::from_millis(16));
            next_tick = Instant::now() + frame_period;
            continue;
        }

        // Step core (delivers inputs for both Pace::Steps and Pace::Own).
        if let Err(why) = session.step(&inputs) {
            let _ = event_tx.send(SessionEvent::Ended { reason: why.clone() });
            return Err(why);
        }

        // Present frame (zero-copy DMA-BUF on GPU cores, or CPU pixels).
        let display_shape = display_shape_of(&session);
        host.reset_frame(display_shape);
        let present_res = {
            let mut screen = Screen::with_host(&mut host, &mut mem_scratch, &mut aux_scratch);
            session.console().present(&mut screen)
        };
        if let Err(why) = present_res {
            log::warn!("present error: {why}");
        } else {
            host.flush_cpu();
            if let Some((w, h)) = host.presented_size() {
                frames_presented += 1;
                let (bw, bh) = host.presented_base_size().unwrap_or((w, h));
                let shape = display_shape;
                if (w, h) != last_size
                    || (bw, bh) != last_base_size
                    || (shape - last_shape).abs() > 0.01
                {
                    last_size = (w, h);
                    last_base_size = (bw, bh);
                    last_shape = shape;
                    display.set_size(w, h);
                    if let Some(cb) = &on_resize {
                        cb(w, h);
                    }
                    let info = capture.stream_info();
                    let encoder = info
                        .as_ref()
                        .map_or_else(|| "unknown".into(), |i| i.info.encoder.clone());
                    let hardware = info.as_ref().is_some_and(|i| i.info.hardware);
                    let zero_copy = host.used_dmabuf;
                    {
                        let mut m = meta.lock();
                        m.width = w;
                        m.height = h;
                        m.base_width = bw;
                        m.base_height = bh;
                        m.shape = shape;
                        m.encoder = encoder.clone();
                        m.hardware = hardware;
                        m.zero_copy = zero_copy;
                    }
                    let _ = event_tx.send(SessionEvent::Shape {
                        width: w,
                        height: h,
                        base_width: bw,
                        base_height: bh,
                        shape,
                        zero_copy,
                        encoder,
                    });
                }
            }
        }

        // Stepped audio capture.
        if pace == Pace::Steps {
            let rate = session.console_ref().sound_rate();
            let raw = session.console_ref().sound();
            if !raw.is_empty() {
                let pcm = resampler.process(raw, rate);
                audio.push_i16(pcm);
                if let Some(cb) = &dump_audio_cb {
                    cb(pcm);
                }
            }
        }

        // Drain H.264 dump receiver if enabled.
        if let (Some(rx), Some(file)) = (dump_rx.as_mut(), dump_h264_file.as_mut()) {
            while let Ok(batch) = rx.try_recv() {
                for frame in &batch.frames {
                    // Strip Selkies' 12-byte 0x04 video wire header to write raw Annex-B bitstream.
                    if frame.data.len() > 12 && frame.data[0] == 0x04 {
                        let _ = file.write_all(&frame.data[12..]);
                    }
                }
            }
        }

        // Broadcast rumble motor updates on change.
        for (player, last) in last_motors.iter_mut().enumerate() {
            let motors = session.console_ref().motors(player);
            if (motors[0] - last[0]).abs() > 0.02 || (motors[1] - last[1]).abs() > 0.02 {
                *last = motors;
                let _ = event_tx.send(SessionEvent::Rumble {
                    player,
                    low: motors[0],
                    high: motors[1],
                });
            }
        }

        if let Some(limit) = cfg.max_frames
            && frames_presented >= limit
        {
            break;
        }

        // Pace loop.
        match pace {
            Pace::Steps => {
                // In CLI dump mode with max_frames, run at full speed to benchmark encoding.
                if cfg.max_frames.is_none() {
                    next_tick += frame_period;
                    let now = Instant::now();
                    if next_tick > now {
                        thread::sleep(next_tick - now);
                    } else if now.duration_since(next_tick) > frame_period * 4 {
                        next_tick = now;
                    }
                }
            }
            Pace::Own => {
                let (lock, cv) = &*wake_pair;
                let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !*ready {
                    let (guard, _) = cv
                        .wait_timeout(ready, Duration::from_millis(8))
                        .unwrap_or_else(|e| e.into_inner());
                    ready = guard;
                }
                *ready = false;
            }
        }
    }

    // Flush battery/memcard saves cleanly before exit.
    if pace == Pace::Own {
        session.console().run(false);
    }
    let _ = session.keep_saves();
    if let Some(save_out) = &cfg.save_out
        && let Some(bytes) = session.console_ref().battery()
        && !bytes.is_empty()
    {
        let _ = std::fs::write(save_out, bytes);
    }
    audio.flush_quiet();

    // Drain any final H.264 packets.
    if let (Some(rx), Some(file)) = (dump_rx.as_mut(), dump_h264_file.as_mut()) {
        while let Ok(batch) = rx.try_recv() {
            for frame in &batch.frames {
                if frame.data.len() > 12 && frame.data[0] == 0x04 {
                    let _ = file.write_all(&frame.data[12..]);
                }
            }
        }
        let _ = file.flush();
    }
    if let Some(dump) = &dump_opus_enc {
        let _ = dump.lock().1.flush();
    }

    let encoder = capture
        .stream_info()
        .map_or_else(|| "unknown".into(), |i| i.info.encoder);
    let _ = event_tx.send(SessionEvent::Ended {
        reason: "session closed".into(),
    });
    let _ = Path::new(&cfg.game_path);
    Ok(RunSummary {
        frames_presented,
        frames_encoded: host.encoded_frames,
        dmabuf_frames: host.dmabuf_frames,
        host_frames: host.host_frames,
        last_size,
        encoder,
        elapsed: started.elapsed(),
    })
}
