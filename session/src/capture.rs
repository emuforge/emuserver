//! **The session's capture, as Selkies sees it**: Selkies' [`AppCaptureHost`], into which the
//! runner pushes the game's pictures, with the encode settings the session chose kept.
//!
//! Selkies starts a display's capture again with its own settings' seeds whenever a client joins or
//! a reconfigure asks it to, and its seeds know nothing of what the game's menu chose (the codec, its
//! quality, the encoder). [`KeptCapture`] stands for the host with Selkies ([`KeptFactory`]): a start
//! it asks for takes the size and the rates from Selkies, and the rest from what the session chose
//! last ([`KeptCapture::choose`]). Everything else is the host's own.

use std::sync::Arc;

use parking_lot::Mutex;
use pixelflux::sink::CursorSink;
use pixelflux::{CaptureSettings, StreamInfo, StreamStats};
use selkies::capture::FrameBatch;
use selkies::stats::StreamSource;
use selkies::ws::app::AppCaptureHost;
use selkies::ws::host::{CaptureFactory, CaptureHandle};
use tokio::sync::broadcast;

/// Selkies' [`AppCaptureHost`] with the encode settings the session chose ([module docs](self)).
pub struct KeptCapture {
    host: Arc<AppCaptureHost>,
    chosen: Mutex<Option<CaptureSettings>>,
}

impl KeptCapture {
    /// The host, with nothing chosen yet.
    #[must_use]
    pub fn new(host: Arc<AppCaptureHost>) -> Arc<Self> {
        Arc::new(Self { host, chosen: Mutex::new(None) })
    }

    /// The session chooses what it encodes with: the pipeline takes it before its next frame, and a
    /// start Selkies asks for later keeps it.
    pub fn choose(&self, settings: CaptureSettings) {
        *self.chosen.lock() = Some(settings.clone());
        let _ = self.host.start(settings);
    }
}

impl StreamSource for KeptCapture {
    fn stream_info(&self) -> Option<StreamInfo> {
        self.host.stream_info()
    }

    fn stream_stats(&self) -> Option<StreamStats> {
        self.host.stream_stats()
    }
}

impl CaptureHandle for KeptCapture {
    /// Starts with Selkies' size and rates, and the session's choice of everything else.
    fn start(&self, settings: CaptureSettings) -> Result<(), String> {
        let settings = match self.chosen.lock().as_ref() {
            Some(chosen) => CaptureSettings {
                width: settings.width,
                height: settings.height,
                target_fps: settings.target_fps,
                video_bitrate_kbps: settings.video_bitrate_kbps,
                ..chosen.clone()
            },
            None => settings,
        };
        self.host.start(settings)
    }

    fn stop(&self) -> Result<(), String> {
        self.host.stop()
    }

    fn subscribe(&self) -> broadcast::Receiver<Arc<FrameBatch>> {
        self.host.subscribe()
    }

    fn is_capturing(&self) -> bool {
        self.host.is_capturing()
    }

    fn request_idr_frame(&self) {
        self.host.request_idr_frame();
    }

    fn request_still(&self) {
        self.host.request_still();
    }

    fn invalidate_reference(&self, frame_id: u16, withheld: bool) {
        self.host.invalidate_reference(frame_id, withheld);
    }

    fn acknowledge_reference(&self, frame_id: u16, held: bool) {
        self.host.acknowledge_reference(frame_id, held);
    }

    fn update_video_bitrate(&self, kbps: i32) -> Result<(), String> {
        self.host.update_video_bitrate(kbps)
    }

    fn update_link_rate(&self, kbps: i32) -> Result<(), String> {
        self.host.update_link_rate(kbps)
    }

    fn update_framerate(&self, fps: f64) -> Result<(), String> {
        self.host.update_framerate(fps)
    }

    fn update_display_rate(&self, fps: f64) -> Result<(), String> {
        self.host.update_display_rate(fps)
    }

    fn update_tunables(&self, settings: &CaptureSettings) -> Result<(), String> {
        self.host.update_tunables(settings)
    }

    fn update_capture_region(&self, x: i32, y: i32, w: i32, h: i32) -> Result<(), String> {
        self.host.update_capture_region(x, y, w, h)
    }

    fn video_to_native_scale(&self) -> Option<(f64, f64)> {
        self.host.video_to_native_scale()
    }

    fn active_codec(&self) -> Option<String> {
        self.host.active_codec()
    }

    fn set_cursor_sink(&self, sink: Option<Arc<dyn CursorSink>>) {
        self.host.set_cursor_sink(sink);
    }

    fn realized_geometry(&self, output: u32) -> Result<Option<(i32, i32, f64)>, String> {
        self.host.realized_geometry(output)
    }

    fn capture_state(&self, output: u32) -> (String, Option<String>) {
        self.host.capture_state(output)
    }
}

/// Hands Selkies the [`KeptCapture`] for every display: the session has one.
pub struct KeptFactory(pub Arc<KeptCapture>);

impl CaptureFactory for KeptFactory {
    fn capture(&self, _display_id: &str) -> Arc<dyn CaptureHandle> {
        Arc::clone(&self.0) as Arc<dyn CaptureHandle>
    }
}
