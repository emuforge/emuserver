//! Audio resampling and real-time pacing for both stepped (`Pace::Steps`) and live (`Pace::Own`)
//! emuforge cores into Selkies' `PushAudioHost` (or a file dump in CLI mode).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use forge_app::standalone::{SoundFeed, SoundSink};
use parking_lot::Mutex;
use selkies::ws::app::PushAudioHost;

/// Target sample rate for Selkies Opus audio.
pub const TARGET_RATE: u32 = 48_000;

/// Linear stereo resampler converting arbitrary console sample rates (for example 32000 Hz or
/// 44100 Hz) to 48000 Hz interleaved stereo `i16`.
pub struct StereoResampler {
    phase: f64,
    prev: [f32; 2],
    has_prev: bool,
    out: Vec<i16>,
}

impl Default for StereoResampler {
    fn default() -> Self {
        Self {
            phase: 0.0,
            prev: [0.0, 0.0],
            has_prev: false,
            out: Vec::new(),
        }
    }
}

impl StereoResampler {
    /// Resample interleaved stereo `samples` from `in_rate` Hz to `TARGET_RATE` Hz.
    pub fn process(&mut self, samples: &[i16], in_rate: f64) -> &[i16] {
        self.out.clear();
        let frames = samples.len() / 2;
        if frames == 0 || in_rate <= 1.0 {
            return &self.out;
        }
        if (in_rate - f64::from(TARGET_RATE)).abs() < 1.0 {
            self.out.extend_from_slice(&samples[..frames * 2]);
            return &self.out;
        }
        let step = in_rate / f64::from(TARGET_RATE);
        if !self.has_prev {
            self.prev = [f32::from(samples[0]), f32::from(samples[1])];
            self.has_prev = true;
        }
        let prev = self.prev;
        let sample_at = |idx: isize| -> [f32; 2] {
            if idx < 0 {
                prev
            } else {
                let i = (idx as usize).min(frames - 1) * 2;
                [f32::from(samples[i]), f32::from(samples[i + 1])]
            }
        };
        while self.phase < frames as f64 {
            let idx = self.phase.floor() as isize;
            let frac = (self.phase - idx as f64) as f32;
            let a = sample_at(idx - 1);
            let b = sample_at(idx);
            let l = (a[0] + (b[0] - a[0]) * frac).round().clamp(-32768.0, 32767.0) as i16;
            let r = (a[1] + (b[1] - a[1]) * frac).round().clamp(-32768.0, 32767.0) as i16;
            self.out.push(l);
            self.out.push(r);
            self.phase += step;
        }
        self.phase -= frames as f64;
        self.prev = [
            f32::from(samples[(frames - 1) * 2]),
            f32::from(samples[(frames - 1) * 2 + 1]),
        ];
        &self.out
    }
}

/// Real-time paced [`SoundSink`] for `Pace::Own` cores (such as `xbemu`).
///
/// Live cores pace their APU against `SoundSink::queued()` and the `on_drained` callback. A
/// dedicated 10 ms real-time drain thread pulls 480 stereo frames per tick from the ring, fires
/// `on_drained`, and hands the PCM to `PushAudioHost` (and optional Opus dump consumer).
pub struct PacedSoundSink {
    ring: Mutex<VecDeque<i16>>,
    capacity_frames: usize,
    period_frames: usize,
    on_drained: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    stop: AtomicBool,
}

/// Optional PCM sink callback invoked for each drained chunk (used by `--dump-opus`).
pub type DumpSink = Arc<dyn Fn(&[i16]) + Send + Sync>;

impl PacedSoundSink {
    /// Create a paced sink and start its 10 ms real-time drain thread.
    pub fn start(
        audio: Arc<PushAudioHost>,
        dump_sink: Option<DumpSink>,
    ) -> (Arc<Self>, SoundFeed, PacedAudioGuard) {
        let sink = Arc::new(Self {
            ring: Mutex::new(VecDeque::with_capacity(16384 * 2)),
            capacity_frames: 16384,
            period_frames: 512,
            on_drained: Mutex::new(None),
            stop: AtomicBool::new(false),
        });
        let feed = SoundFeed::from_sink(sink.clone());
        let worker_sink = Arc::clone(&sink);
        let handle = thread::Builder::new()
            .name("session-audio-pace".into())
            .spawn(move || {
                let tick = Duration::from_millis(10);
                // 480 stereo frames = 960 i16 samples per 10 ms at 48 kHz.
                const CHUNK_SAMPLES: usize = 480 * 2;
                let mut buf = vec![0i16; CHUNK_SAMPLES];
                let mut next = Instant::now() + tick;
                while !worker_sink.stop.load(Ordering::Acquire) {
                    let now = Instant::now();
                    if next > now {
                        thread::sleep(next - now);
                    }
                    next += tick;
                    if next + tick * 4 < Instant::now() {
                        next = Instant::now() + tick;
                    }
                    let drained = {
                        let mut q = worker_sink.ring.lock();
                        let take = q.len().min(CHUNK_SAMPLES);
                        let aligned = take - (take % 2);
                        for dst in &mut buf[..aligned] {
                            *dst = q.pop_front().unwrap_or(0);
                        }
                        aligned
                    };
                    if drained > 0 {
                        audio.push_i16(&buf[..drained]);
                        if let Some(dump) = &dump_sink {
                            dump(&buf[..drained]);
                        }
                        if let Some(cb) = worker_sink.on_drained.lock().clone() {
                            cb();
                        }
                    }
                }
            })
            .expect("spawn audio pacing thread");
        (sink.clone(), feed, PacedAudioGuard { sink, handle: Some(handle) })
    }
}

impl SoundSink for PacedSoundSink {
    fn push(&self, samples: &[i16]) {
        let max_samples = self.capacity_frames * 2;
        let mut q = self.ring.lock();
        let avail = max_samples.saturating_sub(q.len());
        let take = samples.len().min(avail);
        let aligned = take - (take % 2);
        q.extend(samples[..aligned].iter().copied());
    }

    fn queued(&self) -> usize {
        self.ring.lock().len() / 2
    }

    fn period(&self) -> usize {
        self.period_frames
    }

    fn capacity(&self) -> usize {
        self.capacity_frames
    }

    fn on_drained(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.on_drained.lock() = Some(cb);
    }
}

/// Stops and joins the `PacedSoundSink` drain thread on drop.
pub struct PacedAudioGuard {
    sink: Arc<PacedSoundSink>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for PacedAudioGuard {
    fn drop(&mut self) {
        self.sink.stop.store(true, Ordering::Release);
        *self.sink.on_drained.lock() = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
