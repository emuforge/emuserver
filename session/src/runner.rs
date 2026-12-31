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
use forge_app::standalone::{Button, Input, PLAYERS, Pace, Pointer, Waker};
use forge_app::stream::{self, Scale, Sizing, View};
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

use crate::audio::{DumpSink, PacedSoundSink, StereoResampler, TARGET_RATE};

/// Commands sent from WebSocket handlers to the emulator thread.
pub enum SessionCommand {
    Input {
        player: usize,
        input: Input,
        /// How far the gamepad's triggers are pressed, from a player that does not know the core's
        /// analog buttons.
        triggers: Option<[u8; 2]>,
    },
    Pointer(Pointer),
    Keys(u128),
    Plug([bool; PLAYERS]),
    Control {
        call: Value,
        reply: oneshot::Sender<Value>,
    },
    SetScale(Scale),
    /// The game's rectangle on the viewer's screen, which `Auto` scaling draws at.
    SetView(View),
    /// A bitrate in kbit/s, or `None` for `Auto`.
    SetBitrate(Option<u32>),
    /// Recompute `Auto` bitrate and shape metadata after a live encoder/codec switch.
    RecomputeBitrate,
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
        look: Look,
        zero_copy: bool,
        encoder: String,
        kbps: u32,
        /// What the stream runs at, in words ([`stream::describe`]).
        note: String,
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

/// What a player's app needs to place the picture by its own Aspect setting, and to show the touch
/// controls that the game is played with. A game can change both while it runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub square: f64,
    pub preferred: Option<f64>,
    pub controller: Option<String>,
}

impl Look {
    fn of(session: &Session) -> Self {
        let c = session.console_ref();
        Self { square: c.square(), preferred: c.preferred_shape(), controller: c.controller() }
    }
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
    pub look: Look,
    pub encoder: String,
    pub hardware: bool,
    pub zero_copy: bool,
    pub kbps: u32,
    pub note: String,
}

/// Configuration for running one emulator session.
pub struct RunnerConfig {
    pub core_path: PathBuf,
    pub game_path: PathBuf,
    pub data_dir: PathBuf,
    pub settings: Map<String, Value>,
    pub use_cpu: bool,
    pub scale: Scale,
    /// The bitrate in kbit/s, or `None` for [`stream::auto_kbps`] at the stream's size.
    pub bitrate_kbps: Option<u32>,
    pub dump_h264: Option<PathBuf>,
    pub dump_opus: Option<PathBuf>,
    pub save_in: Option<PathBuf>,
    pub save_out: Option<PathBuf>,
    pub max_frames: Option<u64>,
}

/// Placeholder slot id used for legacy ABI 0.4 synchronous `ScreenHost::dmabuf` calls.
const LEGACY_SYNC_DMABUF_ID: u64 = u64::MAX;

/// Maximum reusable host pixel buffers kept between `emuserver-core` and `emuserver-encode`.
const HOST_RING_SLOTS: usize = 3;

enum EncodeJob {
    Host {
        pixels: Vec<u8>,
        width: u32,
        height: u32,
        target_width: u32,
        target_height: u32,
    },
    RepeatHost {
        width: u32,
        height: u32,
        target_width: u32,
        target_height: u32,
    },
    Dmabuf {
        id: u64,
        desc: DmabufDesc,
        target_width: u32,
        target_height: u32,
    },
}

struct EncodeShared {
    pending: Option<EncodeJob>,
    active_dmabuf: u64,
    active_busy: bool,
    free_host: Vec<Vec<u8>>,
    dmabuf_error: Option<String>,
    closed: bool,
    encoded_frames: u64,
    dmabuf_frames: u64,
    host_frames: u64,
}

/// Ensures `dmabuf_wait` / `wait_idle` can never deadlock if the encoder thread unwinds.
struct EncodeExitGuard(Arc<(StdMutex<EncodeShared>, Condvar)>);

impl Drop for EncodeExitGuard {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        s.closed = true;
        s.active_dmabuf = 0;
        s.active_busy = false;
        s.pending = None;
        cv.notify_all();
    }
}

/// Dedicated encoder thread decoupling VA-API / NVENC / x264 encodes from the emulator's
/// step/present loop.
///
/// - CPU cores cycle a 3-slot reusable host pixel ring through a 1-deep latest-frame mailbox.
/// - Ring-aware GPU cores (ABI 0.5) hand completed DMA-BUF slot ids via `submit_dmabuf_async` and
///   only synchronize via `wait_dmabuf(id)` before overwriting or `wait_dmabuf(0)` before
///   reallocating/closing buffers.
/// - Legacy ABI 0.4 GPU cores fall back to `submit_dmabuf_sync`, which waits for completion before
///   returning.
struct EncodeWorker {
    shared: Arc<(StdMutex<EncodeShared>, Condvar)>,
    /// When `true` (CLI dump/benchmark mode), apply backpressure instead of dropping stale frames.
    lossless: bool,
    thread: Option<thread::JoinHandle<()>>,
}

impl EncodeWorker {
    fn start(capture: Arc<AppCaptureHost>, lossless: bool) -> Self {
        let shared = Arc::new((
            StdMutex::new(EncodeShared {
                pending: None,
                active_dmabuf: 0,
                active_busy: false,
                free_host: Vec::with_capacity(HOST_RING_SLOTS),
                dmabuf_error: None,
                closed: false,
                encoded_frames: 0,
                dmabuf_frames: 0,
                host_frames: 0,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("emuserver-encode".into())
            .spawn(move || {
                let _guard = EncodeExitGuard(Arc::clone(&worker_shared));
                let mut previous_pixels = Vec::<u8>::new();
                let mut last_host_dims = (0u32, 0u32);
                let (lock, cv) = &*worker_shared;
                loop {
                    let job = {
                        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while s.pending.is_none() && !s.closed {
                            s = cv.wait(s).unwrap_or_else(|e| e.into_inner());
                        }
                        let Some(job) = s.pending.take() else {
                            break;
                        };
                        s.active_busy = true;
                        s.active_dmabuf = match &job {
                            EncodeJob::Dmabuf { id, .. } => *id,
                            _ => 0,
                        };
                        cv.notify_all();
                        job
                    };

                    match job {
                        EncodeJob::Host {
                            mut pixels,
                            width,
                            height,
                            target_width,
                            target_height,
                        } => {
                            let row = width as usize * 4;
                            let damage = if last_host_dims == (width, height) {
                                changed_rows(&previous_pixels, &pixels, row)
                            } else {
                                Damage::Area(1.0)
                            };
                            std::mem::swap(&mut previous_pixels, &mut pixels);
                            last_host_dims = (width, height);
                            let emitted = capture.push_host_scaled(
                                &previous_pixels,
                                row,
                                width,
                                height,
                                target_width,
                                target_height,
                                true,
                                damage,
                            );
                            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if emitted {
                                s.encoded_frames += 1;
                                s.host_frames += 1;
                            }
                            if s.free_host.len() < HOST_RING_SLOTS {
                                s.free_host.push(pixels);
                            }
                            s.active_busy = false;
                            cv.notify_all();
                        }
                        EncodeJob::RepeatHost {
                            width,
                            height,
                            target_width,
                            target_height,
                        } => {
                            if last_host_dims == (width, height) && !previous_pixels.is_empty() {
                                capture.push_host_scaled(
                                    &previous_pixels,
                                    width as usize * 4,
                                    width,
                                    height,
                                    target_width,
                                    target_height,
                                    true,
                                    Damage::None,
                                );
                            }
                            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                            s.active_busy = false;
                            cv.notify_all();
                        }
                        EncodeJob::Dmabuf {
                            desc,
                            target_width,
                            target_height,
                            ..
                        } => {
                            let res = capture.push_dmabuf_scaled(
                                &desc,
                                target_width,
                                target_height,
                                Damage::Unknown,
                            );
                            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
                            match res {
                                Ok(emitted) => {
                                    if emitted {
                                        s.encoded_frames += 1;
                                        s.dmabuf_frames += 1;
                                    }
                                }
                                Err(err) => {
                                    s.dmabuf_error = Some(err);
                                }
                            }
                            s.active_dmabuf = 0;
                            s.active_busy = false;
                            cv.notify_all();
                        }
                    }
                }
            })
            .expect("spawn emuserver-encode thread");
        Self { shared, lossless, thread: Some(thread) }
    }

    fn take_host_buf(&self, bytes: usize) -> Vec<u8> {
        let (lock, _) = &*self.shared;
        let mut buf = lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .free_host
            .pop()
            .unwrap_or_default();
        buf.resize(bytes, 0);
        buf
    }

    fn recycle_job(s: &mut EncodeShared, old: EncodeJob) {
        if let EncodeJob::Host { pixels, .. } = old
            && s.free_host.len() < HOST_RING_SLOTS
        {
            s.free_host.push(pixels);
        }
    }

    fn submit_host(
        &self,
        pixels: Vec<u8>,
        width: u32,
        height: u32,
        target_width: u32,
        target_height: u32,
    ) {
        let (lock, cv) = &*self.shared;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.lossless {
            while !s.closed && s.pending.is_some() {
                s = cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }
        if let Some(old) = s.pending.replace(EncodeJob::Host {
            pixels,
            width,
            height,
            target_width,
            target_height,
        }) {
            Self::recycle_job(&mut s, old);
        }
        cv.notify_all();
    }

    fn submit_repeat_host(&self, width: u32, height: u32, target_width: u32, target_height: u32) {
        let (lock, cv) = &*self.shared;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if s.pending.is_none() && !s.closed {
            s.pending = Some(EncodeJob::RepeatHost {
                width,
                height,
                target_width,
                target_height,
            });
            cv.notify_all();
        }
    }

    fn submit_dmabuf_async(
        &self,
        id: u64,
        desc: DmabufDesc,
        target_width: u32,
        target_height: u32,
    ) -> Result<(), String> {
        let (lock, cv) = &*self.shared;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = s.dmabuf_error.take() {
            return Err(err);
        }
        if s.closed {
            return Err("encoder thread stopped".into());
        }
        if self.lossless {
            while !s.closed && s.pending.is_some() {
                s = cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if let Some(err) = s.dmabuf_error.take() {
                return Err(err);
            }
        }
        if let Some(old) = s.pending.replace(EncodeJob::Dmabuf {
            id,
            desc,
            target_width,
            target_height,
        }) {
            Self::recycle_job(&mut s, old);
        }
        cv.notify_all();
        Ok(())
    }

    fn submit_dmabuf_sync(
        &self,
        desc: DmabufDesc,
        target_width: u32,
        target_height: u32,
    ) -> Result<(), String> {
        self.submit_dmabuf_async(LEGACY_SYNC_DMABUF_ID, desc, target_width, target_height)?;
        self.wait_dmabuf(LEGACY_SYNC_DMABUF_ID);
        let (lock, _) = &*self.shared;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = s.dmabuf_error.take() {
            return Err(err);
        }
        Ok(())
    }

    fn wait_dmabuf(&self, id: u64) {
        let (lock, cv) = &*self.shared;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        let in_use = |st: &EncodeShared| {
            if id == 0 {
                st.active_dmabuf != 0 || matches!(st.pending, Some(EncodeJob::Dmabuf { .. }))
            } else {
                st.active_dmabuf == id
                    || matches!(st.pending, Some(EncodeJob::Dmabuf { id: pid, .. }) if pid == id)
            }
        };
        while !s.closed && in_use(&s) {
            s = cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn wait_idle(&self) {
        let (lock, cv) = &*self.shared;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !s.closed && (s.active_busy || s.pending.is_some()) {
            s = cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn counts(&self) -> (u64, u64, u64) {
        let (lock, _) = &*self.shared;
        let s = lock.lock().unwrap_or_else(|e| e.into_inner());
        (s.encoded_frames, s.dmabuf_frames, s.host_frames)
    }

    fn finish(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            s.closed = true;
            cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EncodeWorker {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Bridge implementing [`ScreenHost`] so GPU cores deliver zero-copy DMA-BUFs straight into
/// `AppCaptureHost::push_dmabuf_scaled` (asynchronously on `emuserver-encode` for ring-capable
/// cores) while CPU cores write into a reusable 3-slot pixel ring encoded off-thread; either way
/// the frame is encoded at the size [`forge_app::stream::size`] gives.
struct StreamScreenHost {
    capture: Arc<AppCaptureHost>,
    encoder: EncodeWorker,
    use_cpu: bool,
    scale: Scale,
    /// The game's rectangle on the viewer's screen, once the viewer has reported it.
    view: Option<View>,
    cpu_pixels: Vec<u8>,
    last_cpu_size: Option<(u32, u32)>,
    /// The size of the last CPU picture that was pushed, which [`StreamScreenHost::repeat`] pushes again.
    kept: Option<(u32, u32)>,
    /// The frame the core drew last (after its own overscan crop) and the size it was encoded at.
    presented: Option<((u32, u32), Sizing)>,
    used_dmabuf: bool,
}

impl StreamScreenHost {
    fn new(capture: Arc<AppCaptureHost>, use_cpu: bool, scale: Scale, lossless: bool) -> Self {
        let encoder = EncodeWorker::start(Arc::clone(&capture), lossless);
        Self {
            capture,
            encoder,
            use_cpu,
            scale,
            view: None,
            cpu_pixels: Vec::new(),
            last_cpu_size: None,
            kept: None,
            presented: None,
            used_dmabuf: false,
        }
    }

    fn reset_frame(&mut self) {
        self.last_cpu_size = None;
        self.presented = None;
    }

    /// Hand CPU pixels to `emuserver-encode` if the core wrote into `map_pixels` during `present()`.
    fn flush_cpu(&mut self) {
        let Some((w, h)) = self.last_cpu_size else {
            return;
        };
        // Skip tiny blank-VI placeholders (e.g. N64's 4x3 black frame while VI is off during boot)
        // so hardware encoders (VA-API minimum 32x32) are not torn down or downgraded to CPU.
        if w < 32 || h < 32 {
            self.last_cpu_size = None;
            return;
        }
        self.used_dmabuf = false;
        let sizing = stream::size((w, h), self.scale, self.view);
        let pixels = std::mem::take(&mut self.cpu_pixels);
        self.encoder
            .submit_host(pixels, w, h, sizing.width, sizing.height);
        self.presented = Some(((w, h), sizing));
        self.kept = Some((w, h));
    }

    /// While the game is held: re-encode the last CPU picture as unchanged, so the encoder still
    /// has a frame to make a key frame of for someone who joins.
    fn repeat(&mut self) {
        let Some((w, h)) = self.kept.filter(|_| !self.used_dmabuf) else { return };
        let sizing = stream::size((w, h), self.scale, self.view);
        self.encoder
            .submit_repeat_host(w, h, sizing.width, sizing.height);
    }

    fn wait_idle(&self) {
        self.encoder.wait_idle();
    }

    fn finish(&mut self) {
        self.encoder.finish();
    }

    fn counts(&self) -> (u64, u64, u64) {
        self.encoder.counts()
    }
}

/// How far the core's analog buttons are pressed, where the player did not say: a trigger as far as
/// the gamepad's, and any other button that is held, all the way.
fn press(input: &mut Input, triggers: Option<[u8; 2]>, analog: &[usize], buttons: &[Button]) {
    for (far, &at) in input.pressure.iter_mut().zip(analog) {
        if let Some([left, right]) = triggers {
            *far = match buttons.get(at).map(|button| button.pad) {
                Some("l2") => left,
                Some("r2") => right,
                _ => 0,
            };
        }
        if *far == 0 && input.buttons >> at & 1 != 0 {
            *far = u8::MAX;
        }
    }
}

/// How much of a frame changed since `before` (rows `row` bytes long), as the fraction of its
/// rows that differ: [`Damage::None`] for a frame drawn the same, the whole frame where there is
/// no frame before of its size.
fn changed_rows(before: &[u8], now: &[u8], row: usize) -> Damage {
    if before.len() != now.len() || row == 0 {
        return Damage::Area(1.0);
    }
    let rows = now.len() / row;
    let changed = before
        .chunks_exact(row)
        .zip(now.chunks_exact(row))
        .filter(|(a, b)| a != b)
        .count();
    if changed == 0 {
        Damage::None
    } else {
        Damage::Area(changed as f32 / rows.max(1) as f32)
    }
}

impl ScreenHost for StreamScreenHost {
    fn map_pixels(&mut self, width: u32, height: u32) -> &mut [u8] {
        let bytes = width as usize * height as usize * 4;
        if self.cpu_pixels.is_empty() {
            self.cpu_pixels = self.encoder.take_host_buf(bytes);
        } else {
            self.cpu_pixels.resize(bytes, 0);
        }
        self.last_cpu_size = Some((width, height));
        &mut self.cpu_pixels[..]
    }

    /// The size the stream is encoded at under Auto, once the viewer said how large the game is
    /// on their screen: a core that draws at any size (vectors) draws at it, and it is sent as
    /// drawn. Under a fixed scale there is none, as the stream follows the core's own size there.
    fn viewport(&self) -> Option<(u32, u32)> {
        let view = self.view.filter(|_| self.scale == Scale::Auto)?;
        let sizing = stream::size((2, 2), Scale::Auto, Some(view));
        (sizing.why == stream::Why::View).then_some((sizing.width, sizing.height))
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
        let sizing = stream::size(picture.size, self.scale, self.view);
        self.encoder
            .submit_dmabuf_sync(desc, sizing.width, sizing.height)?;
        self.presented = Some((picture.size, sizing));
        self.used_dmabuf = true;
        Ok(())
    }

    fn accepts_dmabuf_ring(&self) -> bool {
        self.accepts_dmabuf()
    }

    fn dmabuf_push(&mut self, id: u64, picture: DmabufPicture) -> Result<(), String> {
        let desc = DmabufDesc::single_plane(
            picture.size.0,
            picture.size.1,
            picture.drm_format,
            picture.modifier,
            picture.fd,
            picture.offset as u32,
            picture.stride,
        );
        let sizing = stream::size(picture.size, self.scale, self.view);
        if id == 0 {
            self.encoder
                .submit_dmabuf_sync(desc, sizing.width, sizing.height)?;
        } else {
            self.encoder
                .submit_dmabuf_async(id, desc, sizing.width, sizing.height)?;
        }
        self.presented = Some((picture.size, sizing));
        self.used_dmabuf = true;
        Ok(())
    }

    fn dmabuf_wait(&mut self, id: u64) {
        self.encoder.wait_dmabuf(id);
    }
}

/// How often the last picture is pushed again while the game is held.
/// With `EMUSERVER_SESSION_TIMING` set, a line a second on how the loop kept time: frames behind
/// their tick, the worst, and the time the core's step and the picture's present took.
#[derive(Default)]
struct Timing {
    frames: u32,
    late: u32,
    worst: Duration,
    step: Duration,
    present: Duration,
    /// Frames of sound pushed, at 48 kHz.
    sound: usize,
    since: Option<Instant>,
}

impl Timing {
    fn note(&mut self, behind: Duration) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("EMUSERVER_SESSION_TIMING").is_some()) {
            return;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        self.frames += 1;
        if behind > Duration::from_millis(4) {
            self.late += 1;
        }
        self.worst = self.worst.max(behind);
        if since.elapsed() >= Duration::from_secs(1) {
            eprintln!(
                "[timing] {} frames, {} sound frames in {:.3} s, {} behind by over 4 ms, worst {:.1} ms; step {:.2} ms, present {:.2} ms a frame",
                self.frames,
                self.sound,
                since.elapsed().as_secs_f64(),
                self.late,
                self.worst.as_secs_f64() * 1000.0,
                self.step.as_secs_f64() * 1000.0 / f64::from(self.frames),
                self.present.as_secs_f64() * 1000.0 / f64::from(self.frames),
            );
            *self = Self { since: Some(Instant::now()), ..Self::default() };
        }
    }
}

/// Measures the actual presentation cadence of `Pace::Own` cores over 1-second windows so
/// 30 fps (or 20 fps) 3D games do not get starved by a 60 fps CBR bit-budget divider.
///
/// Snaps measured rates to standard game cadences and requires two consecutive agreeing windows
/// before reporting a change, avoiding encoder rate-control churn on transient frame drops.
struct PresentFpsTracker {
    console_fps: f64,
    active_fps: f64,
    candidate: Option<f64>,
    window_start: Instant,
    frames: u32,
}

impl PresentFpsTracker {
    fn new(console_fps: f64) -> Self {
        Self {
            console_fps,
            active_fps: console_fps,
            candidate: None,
            window_start: Instant::now(),
            frames: 0,
        }
    }

    fn reset(&mut self) {
        self.candidate = None;
        self.window_start = Instant::now();
        self.frames = 0;
    }

    fn snap(measured: f64, ceiling: f64) -> f64 {
        let candidates = [20.0, 24.0, 30.0, 40.0, 50.0, 60.0, ceiling];
        for c in candidates {
            if c <= ceiling + 1.0 && (measured - c).abs() <= (c * 0.12).max(2.5) {
                return c.min(ceiling);
            }
        }
        measured.round().clamp(15.0, ceiling)
    }

    fn record(&mut self, now: Instant) -> Option<f64> {
        self.frames += 1;
        let elapsed = now.saturating_duration_since(self.window_start).as_secs_f64();
        if elapsed < 1.0 {
            return None;
        }
        let measured = f64::from(self.frames) / elapsed;
        self.window_start = now;
        self.frames = 0;
        if measured < 12.0 {
            // Loading screen or stall; keep the previous cadence.
            self.candidate = None;
            return None;
        }
        let snapped = Self::snap(measured, self.console_fps);
        if (snapped - self.active_fps).abs() < 2.0 {
            self.candidate = None;
            return None;
        }
        if self.candidate.is_some_and(|prev| (prev - snapped).abs() < 2.0) {
            self.active_fps = snapped;
            self.candidate = None;
            Some(snapped)
        } else {
            self.candidate = Some(snapped);
            None
        }
    }
}

/// Frames the game ran, for the stats' rate of the game itself.
pub static STEPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const HELD_REPEAT: Duration = Duration::from_millis(100);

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
#[allow(clippy::too_many_arguments)]
pub fn run_session(
    cfg: RunnerConfig,
    capture: Arc<AppCaptureHost>,
    audio: Arc<PushAudioHost>,
    display: Arc<AppDisplay>,
    meta: Arc<Mutex<SessionMeta>>,
    mut cmd_rx: mpsc::Receiver<SessionCommand>,
    event_tx: broadcast::Sender<SessionEvent>,
    on_resize: Option<Arc<dyn Fn(u32, u32) + Send + Sync>>,
    on_bitrate: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    on_fps: Option<Arc<dyn Fn(f64) + Send + Sync>>,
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
        && !session.console().load_battery(&bytes)
    {
        log::warn!("core did not load staged battery save {}", save_in.display());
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

    let dump_audio_cb: Option<DumpSink> = dump_opus_enc.as_ref().map(|s| {
        let shared = Arc::clone(s);
        Arc::new(move |pcm: &[i16]| {
            let mut g = shared.lock();
            let (enc, file) = &mut *g;
            enc.push_i16(pcm, |frame| {
                let len = (frame.len() as u32).to_le_bytes();
                let _ = file.write_all(&len);
                let _ = file.write_all(frame.as_bytes());
            });
        }) as DumpSink
    });

    // Attach real-time paced audio sink for `Pace::Own` cores (`xbemu`, `ps2emu`, `gcemu`, `dcemu`).
    let _paced_audio = if session.pace() == Pace::Own {
        let sound_rate = session.console_ref().sound_rate();
        let (_sink, feed, guard) =
            PacedSoundSink::start(Arc::clone(&audio), sound_rate, dump_audio_cb.clone());
        session.console().sound_feed(feed);
        session.console().run(true);
        Some(guard)
    } else {
        None
    };

    // The shape the page places the picture at before the player's Aspect setting: the
    // emulator's default Aspect applied to the console, as a local or browser game is placed.
    let display_shape_of = |s: &Session| -> f64 {
        let c = s.console_ref();
        s.emulator().first_shape_for(c.square(), c.preferred_shape())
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
            // A front end's controls are the buttons and the sticks' directions.
            "axes": c.axes().iter()
                .map(|axis| json!({"names": axis.names, "pad": axis.pad, "keys": axis.keys}))
                .collect::<Vec<_>>(),
            "analog": c.analog(),
            "controller": c.controller(),
        });
        let mut m = meta.lock();
        m.hello = found.hello.clone();
        m.info = info;
        m.shape = initial_shape;
        m.look = Look::of(&session);
    }

    let lossless = cfg.max_frames.is_some() || cfg.dump_h264.is_some();
    let mut host = StreamScreenHost::new(Arc::clone(&capture), cfg.use_cpu, cfg.scale, lossless);
    let mut bitrate = cfg.bitrate_kbps;
    let mut sent_kbps = 0u32;
    let mut mem_scratch = Vec::new();
    let mut aux_scratch = Vec::new();
    let mut resampler = StereoResampler::default();

    let mut inputs = [Input::default(); PLAYERS];
    let mut plugged = [true, false, false, false];
    session.plug(plugged, true);

    let mut paused = false;
    let mut held_since = Instant::now();
    let mut quit = false;
    let mut frames_presented = 0u64;
    let mut last_presented: Option<((u32, u32), Sizing)> = None;
    let mut last_shape = display_shape_of(&session);
    let mut last_look = Look::of(&session);
    let mut last_motors = [[0.0f32; 2]; PLAYERS];
    let mut last_autosave = Instant::now();
    let pace = session.pace();
    let frame_rate = session.console_ref().frame_rate().clamp(15.0, 240.0);
    let mut fps_tracker = PresentFpsTracker::new(frame_rate);
    if let Some(cb) = &on_fps {
        cb(frame_rate);
    }
    let frame_period = Duration::from_secs_f64(1.0 / frame_rate);
    let mut next_tick = Instant::now();
    let started = Instant::now();
    let mut timing = Timing::default();
    let slot = 0usize;

    while !quit && !stop_flag.load(Ordering::Acquire) {
        // Drain pending commands from game WebSocket.
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                SessionCommand::Input { player, mut input, triggers } => {
                    if player < PLAYERS {
                        let buttons = session.emulator().buttons;
                        press(&mut input, triggers, session.console_ref().analog(), buttons);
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
                    // Drain any in-flight async DMA-BUF reads before control RPCs that may
                    // reconfigure, reset, or drop the core's Vulkan backend (e.g. `gpu` mode).
                    host.dmabuf_wait(0);
                    let mut ctl = HeadlessControl {
                        session: &mut session,
                        paused: &mut paused,
                        quit: &mut quit,
                        frame: frames_presented,
                        slot,
                        last_size: host
                            .last_cpu_size
                            .or(last_presented.map(|(frame, _)| frame))
                            .unwrap_or((0, 0)),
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
                SessionCommand::SetScale(scale) => {
                    host.scale = scale;
                }
                SessionCommand::SetView(view) => {
                    host.view = Some(view);
                }
                SessionCommand::SetBitrate(kbps) => {
                    bitrate = kbps;
                    last_presented = None;
                }
                SessionCommand::RecomputeBitrate => {
                    last_presented = None;
                }
                SessionCommand::SaveNow { reply } => {
                    if pace == Pace::Own && !paused {
                        session.console().run(false);
                    }
                    session.keep_saves();
                    if pace == Pace::Own && !paused {
                        session.console().run(true);
                    }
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
                    host.dmabuf_wait(0);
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
            if held_since.elapsed() >= HELD_REPEAT {
                held_since = Instant::now();
                host.repeat();
            }
            fps_tracker.reset();
            next_tick = Instant::now() + frame_period;
            continue;
        }

        STEPPED.fetch_add(1, Ordering::Relaxed);
        let t_step = Instant::now();
        // Step core (delivers inputs for both Pace::Steps and Pace::Own).
        if let Err(why) = session.step(&inputs) {
            let _ = event_tx.send(SessionEvent::Ended { reason: why.clone() });
            return Err(why);
        }

        timing.step += t_step.elapsed();
        let t_present = Instant::now();
        // Present frame (zero-copy DMA-BUF on GPU cores, or CPU pixels).
        let display_shape = display_shape_of(&session);
        host.reset_frame();
        let present_res = {
            let mut screen = Screen::with_host(&mut host, &mut mem_scratch, &mut aux_scratch);
            session.console().present(&mut screen)
        };
        if let Err(why) = present_res {
            log::warn!("present error: {why}");
        } else {
            host.flush_cpu();
            if let Some((frame, sizing)) = host.presented {
                frames_presented += 1;
                if pace == Pace::Own
                    && let Some(new_fps) = fps_tracker.record(Instant::now())
                    && let Some(cb) = &on_fps
                {
                    cb(new_fps);
                }
                let shape = display_shape;
                let look = Look::of(&session);
                if last_presented != Some((frame, sizing))
                    || (shape - last_shape).abs() > 0.01
                    || look != last_look
                {
                    let prev_out = last_presented.map(|(_, s)| (s.width, s.height));
                    last_presented = Some((frame, sizing));
                    last_shape = shape;
                    last_look.clone_from(&look);
                    let (w, h) = (sizing.width, sizing.height);
                    if frames_presented == 1 && capture.stream_info().is_none() {
                        host.wait_idle();
                    }
                    if prev_out != Some((w, h)) {
                        display.set_size(w, h);
                        if let Some(cb) = &on_resize {
                            cb(w, h);
                        }
                    }
                    let info = capture.stream_info();
                    let encoder = info
                        .as_ref()
                        .map_or_else(|| "unknown".into(), |i| i.info.encoder.clone());
                    let hardware = info.as_ref().is_some_and(|i| i.info.hardware);
                    let zero_copy = host.used_dmabuf;
                    let codec = capture.active_codec().unwrap_or_else(|| encoder.clone());
                    let kbps =
                        bitrate.unwrap_or_else(|| stream::auto_kbps((w, h), frame_rate, &codec));
                    if kbps != sent_kbps {
                        sent_kbps = kbps;
                        if let Some(cb) = &on_bitrate {
                            cb(kbps);
                        }
                    }
                    let note = stream::describe(frame, sizing, kbps);
                    println!(
                        "[emuserver-session] Stream {note} ({encoder}{}{})",
                        if bitrate.is_none() { ", auto bitrate" } else { "" },
                        if zero_copy { ", zero-copy" } else { "" },
                    );
                    {
                        let mut m = meta.lock();
                        m.width = w;
                        m.height = h;
                        m.base_width = frame.0;
                        m.base_height = frame.1;
                        m.shape = shape;
                        m.look.clone_from(&look);
                        m.encoder = encoder.clone();
                        m.hardware = hardware;
                        m.zero_copy = zero_copy;
                        m.kbps = kbps;
                        m.note = note.clone();
                    }
                    let _ = event_tx.send(SessionEvent::Shape {
                        width: w,
                        height: h,
                        base_width: frame.0,
                        base_height: frame.1,
                        shape,
                        look,
                        zero_copy,
                        encoder,
                        kbps,
                        note,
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
                timing.sound += pcm.len() / 2;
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

        timing.present += t_present.elapsed();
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

        // Periodically flush modified battery/memcard saves on a background thread so in-game
        // saves are written to `<session_dir>` well before exit without stalling gameplay.
        if last_autosave.elapsed() >= Duration::from_secs(5) {
            last_autosave = Instant::now();
            session.keep_saves_async();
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
                    timing.note(now.saturating_duration_since(next_tick));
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

    // Drain and join the encoder thread BEFORE closing the core session so no DMA-BUF fd
    // remains in use when the core destroys its Vulkan buffers.
    host.finish();

    // Flush battery/memcard saves cleanly before exit.
    if pace == Pace::Own {
        session.console().run(false);
    }
    session.keep_saves();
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
    let (frames_encoded, dmabuf_frames, host_frames) = host.counts();
    Ok(RunSummary {
        frames_presented,
        frames_encoded,
        dmabuf_frames,
        host_frames,
        last_size: last_presented.map_or((0, 0), |(_, s)| (s.width, s.height)),
        encoder,
        elapsed: started.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_fps_tracker_snaps_30fps_games_after_two_stable_windows() {
        let mut tracker = PresentFpsTracker::new(60.0);
        let t0 = Instant::now();
        tracker.window_start = t0;
        // 30 frames over 1.0 s: first window arms candidate, does not switch yet.
        let mut switched = None;
        for i in 1..=30 {
            switched = tracker.record(t0 + Duration::from_millis(i * 34));
        }
        assert_eq!(switched, None);
        // Second 1.0 s window at 30 fps confirms and switches encoder fps to 30.0.
        let t1 = tracker.window_start;
        for i in 1..=30 {
            switched = tracker.record(t1 + Duration::from_millis(i * 34));
        }
        assert_eq!(switched, Some(30.0));
    }

    const BUTTONS: [Button; 4] = [
        Button { name: "a", pad: "south" },
        Button { name: "b", pad: "east" },
        Button { name: "brake", pad: "l2" },
        Button { name: "gas", pad: "r2" },
    ];

    type Triggers = Option<[u8; 2]>;

    fn pressed(buttons: u32, far: &[u8], triggers: Triggers, analog: &[usize]) -> [u8; 4] {
        let mut input = Input { buttons, ..Input::default() };
        input.pressure[..far.len()].copy_from_slice(far);
        press(&mut input, triggers, analog, &BUTTONS);
        input.pressure[..4].try_into().unwrap()
    }

    #[test]
    fn a_player_that_does_not_know_the_core_still_presses_its_analog_buttons() {
        let all = &[0, 1, 2, 3][..];
        assert_eq!(pressed(0b0001, &[], None, all), [255, 0, 0, 0], "a button that is held");
        assert_eq!(pressed(0b0001, &[], Some([0, 64]), all), [255, 0, 0, 64], "a trigger, a little");
        assert_eq!(pressed(0b1000, &[], Some([0, 0]), all), [0, 0, 0, 255], "a key for a trigger");
        assert_eq!(pressed(0b0011, &[], Some([9, 0]), &[2, 3]), [9, 0, 0, 0], "a game with pedals");
        assert_eq!(pressed(0b0001, &[200, 0, 30, 0], None, all), [200, 0, 30, 0], "one that knows");
    }
}
