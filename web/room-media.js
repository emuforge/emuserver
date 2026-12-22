// Browser webcam and mic capture, WebCodecs H.264/Opus encoding, and remote decoding for co-op
// rooms. Modeled on SealSkin's client/src/ui/room/room.ts (MPL-2.0) using forge_stream::room's
// binary framing:
//   client -> server: [kind: u8][flags: u8][payload]
//   server -> client: [sender_id: u32 BE][kind: u8][flags: u8][payload]

export const MEDIA_VIDEO = 0x01;
export const MEDIA_AUDIO_OPUS = 0x02;
export const MEDIA_VIDEO_CONFIG = 0x03;
export const MEDIA_FRAME_MAX = 256 * 1024;

const PREF_MIC_KEY = "collab_preferredMicId";
const PREF_CAM_KEY = "collab_preferredCamId";

const VIDEO_CODEC = "avc1.42E01F";
const VIDEO_WIDTH = 240;
const VIDEO_HEIGHT = 180;
const VIDEO_FPS = 15;
const VIDEO_BITRATE = 350_000;
const VIDEO_KEY_EVERY = 60;

const AUDIO_RATE = 48_000;
const AUDIO_CHANNELS = 1;
const AUDIO_BITRATE = 32_000;

const SPEAKING_THRESHOLD = 0.025;
const SPEAKING_HOLD_MS = 280;
const MAX_AUDIO_LEAD_S = 0.25;

function encodeClientFrame(kind, flags, payload) {
  if (2 + payload.byteLength > MEDIA_FRAME_MAX) return null;
  const out = new Uint8Array(2 + payload.byteLength);
  out[0] = kind;
  out[1] = flags;
  out.set(payload, 2);
  return out;
}

function decodeServerFrame(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength < 6 || bytes.byteLength > MEDIA_FRAME_MAX + 4) {
    return null;
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const sender = view.getUint32(0, false);
  const kind = bytes[4];
  const flags = bytes[5];
  if (kind !== MEDIA_VIDEO && kind !== MEDIA_AUDIO_OPUS && kind !== MEDIA_VIDEO_CONFIG) {
    return null;
  }
  return { sender, kind, flags, payload: bytes.subarray(6) };
}

export function getPreferredDevices() {
  try {
    return {
      micId: localStorage.getItem(PREF_MIC_KEY) || "",
      camId: localStorage.getItem(PREF_CAM_KEY) || "",
    };
  } catch {
    return { micId: "", camId: "" };
  }
}

export function setPreferredDevices({ micId, camId } = {}) {
  try {
    if (micId !== undefined) {
      if (micId) localStorage.setItem(PREF_MIC_KEY, micId);
      else localStorage.removeItem(PREF_MIC_KEY);
    }
    if (camId !== undefined) {
      if (camId) localStorage.setItem(PREF_CAM_KEY, camId);
      else localStorage.removeItem(PREF_CAM_KEY);
    }
  } catch {
    // Ignore storage failures (private mode or blocked storage).
  }
}

export async function listDevices() {
  if (!navigator.mediaDevices?.enumerateDevices) {
    return { mics: [], cams: [] };
  }
  try {
    const all = await navigator.mediaDevices.enumerateDevices();
    return {
      mics: all.filter((d) => d.kind === "audioinput"),
      cams: all.filter((d) => d.kind === "videoinput"),
    };
  } catch {
    return { mics: [], cams: [] };
  }
}

function hasVideoEncoder() {
  return typeof window !== "undefined" && "VideoEncoder" in window && "VideoFrame" in window;
}

function hasVideoDecoder() {
  return typeof window !== "undefined" && "VideoDecoder" in window && "EncodedVideoChunk" in window;
}

function hasAudioEncoder() {
  return typeof window !== "undefined" && "AudioEncoder" in window;
}

function hasAudioDecoder() {
  return typeof window !== "undefined" && "AudioDecoder" in window && "EncodedAudioChunk" in window;
}

export class RoomMedia {
  constructor({ sendBinary, onFace, onLocalFace, onSpeaking, onStatus } = {}) {
    this.sendBinary = sendBinary || (() => {});
    this.onFace = onFace || (() => {});
    this.onLocalFace = onLocalFace || (() => {});
    this.onSpeaking = onSpeaking || (() => {});
    this.onStatus = onStatus || (() => {});

    this.micEnabled = false;
    this.camEnabled = false;
    this.micStream = null;
    this.camStream = null;
    this.micPump = null;
    this.camTimer = null;
    this.camVideo = null;
    this.camCanvas = null;
    this.camCtx = null;
    this.videoEncoder = null;
    this.audioEncoder = null;
    this.videoFrameIndex = 0;

    this.audioCtx = null;
    this.remotes = new Map();
  }

  ensureAudioContext() {
    if (!this.audioCtx || this.audioCtx.state === "closed") {
      try {
        this.audioCtx = new AudioContext({ sampleRate: AUDIO_RATE });
      } catch {
        return null;
      }
    }
    if (this.audioCtx.state === "suspended") {
      this.audioCtx.resume().catch(() => {});
    }
    return this.audioCtx;
  }

  async setCam(on, deviceId = undefined) {
    if (!on) {
      this.stopCam();
      return false;
    }
    if (!navigator.mediaDevices?.getUserMedia) {
      this.onStatus("Camera unavailable (requires HTTPS or localhost).");
      return false;
    }
    if (!hasVideoEncoder()) {
      this.onStatus("Camera streaming unavailable: this browser lacks WebCodecs VideoEncoder.");
      return false;
    }
    const chosen = deviceId !== undefined ? deviceId : getPreferredDevices().camId;
    const constraints = chosen
      ? { video: { deviceId: { exact: chosen }, width: { ideal: VIDEO_WIDTH }, height: { ideal: VIDEO_HEIGHT }, frameRate: { ideal: VIDEO_FPS, max: VIDEO_FPS } } }
      : { video: { width: { ideal: VIDEO_WIDTH }, height: { ideal: VIDEO_HEIGHT }, frameRate: { ideal: VIDEO_FPS, max: VIDEO_FPS } } };
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia(constraints);
    } catch {
      if (chosen) {
        try {
          stream = await navigator.mediaDevices.getUserMedia({ video: { width: { ideal: VIDEO_WIDTH }, height: { ideal: VIDEO_HEIGHT } } });
        } catch (err) {
          this.onStatus(`Camera permission denied or unavailable: ${err?.message || err}`);
          return false;
        }
      } else {
        this.onStatus("Camera permission denied or no camera found.");
        return false;
      }
    }

    this.stopCam();
    this.camStream = stream;
    this.camEnabled = true;
    this.videoFrameIndex = 0;

    const encoder = new VideoEncoder({
      output: (chunk) => {
        const buf = new Uint8Array(chunk.byteLength);
        chunk.copyTo(buf);
        const flags = chunk.type === "key" ? 1 : 0;
        const frame = encodeClientFrame(MEDIA_VIDEO, flags, buf);
        if (frame) this.sendBinary(frame);
      },
      error: (err) => {
        this.onStatus(`Camera encoder error: ${err?.message || err}`);
        this.stopCam();
      },
    });
    try {
      encoder.configure({
        codec: VIDEO_CODEC,
        width: VIDEO_WIDTH,
        height: VIDEO_HEIGHT,
        bitrate: VIDEO_BITRATE,
        framerate: VIDEO_FPS,
        latencyMode: "realtime",
        avc: { format: "annexb" },
      });
    } catch (err) {
      this.onStatus(`H.264 encoder unsupported: ${err?.message || err}`);
      encoder.close();
      this.stopCam();
      return false;
    }
    this.videoEncoder = encoder;

    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.srcObject = stream;
    video.play().catch(() => {});
    this.camVideo = video;

    const canvas = document.createElement("canvas");
    canvas.width = VIDEO_WIDTH;
    canvas.height = VIDEO_HEIGHT;
    this.camCanvas = canvas;
    this.camCtx = canvas.getContext("2d", { willReadFrequently: true });

    const intervalMs = Math.round(1000 / VIDEO_FPS);
    this.camTimer = setInterval(() => {
      if (!this.camEnabled || !this.videoEncoder || this.videoEncoder.state !== "configured") return;
      if (!this.camVideo || this.camVideo.readyState < 2) return;
      if (this.videoEncoder.encodeQueueSize > 3) return;
      const vw = this.camVideo.videoWidth || VIDEO_WIDTH;
      const vh = this.camVideo.videoHeight || VIDEO_HEIGHT;
      const scale = Math.max(VIDEO_WIDTH / vw, VIDEO_HEIGHT / vh);
      const dw = vw * scale;
      const dh = vh * scale;
      this.camCtx.drawImage(this.camVideo, (VIDEO_WIDTH - dw) / 2, (VIDEO_HEIGHT - dh) / 2, dw, dh);
      const preview = this.camCtx.getImageData(0, 0, VIDEO_WIDTH, VIDEO_HEIGHT);
      this.onLocalFace(new Uint8Array(preview.data.buffer), VIDEO_WIDTH, VIDEO_HEIGHT);
      const frame = new VideoFrame(this.camCanvas, { timestamp: Math.round(performance.now() * 1000) });
      const keyFrame = this.videoFrameIndex % VIDEO_KEY_EVERY === 0;
      this.videoFrameIndex += 1;
      try {
        this.videoEncoder.encode(frame, { keyFrame });
      } catch {
        // Ignore transient encode failures.
      } finally {
        frame.close();
      }
    }, intervalMs);

    return true;
  }

  stopCam() {
    this.camEnabled = false;
    if (this.camTimer) {
      clearInterval(this.camTimer);
      this.camTimer = null;
    }
    if (this.videoEncoder) {
      try {
        if (this.videoEncoder.state !== "closed") this.videoEncoder.close();
      } catch {
        // Ignore close errors.
      }
      this.videoEncoder = null;
    }
    if (this.camVideo) {
      this.camVideo.srcObject = null;
      this.camVideo = null;
    }
    this.camCanvas = null;
    this.camCtx = null;
    if (this.camStream) {
      for (const track of this.camStream.getTracks()) track.stop();
      this.camStream = null;
    }
    this.onLocalFace(null, 0, 0);
  }

  async setMic(on, deviceId = undefined) {
    if (!on) {
      this.stopMic();
      return false;
    }
    if (!navigator.mediaDevices?.getUserMedia) {
      this.onStatus("Microphone unavailable (requires HTTPS or localhost).");
      return false;
    }
    if (!hasAudioEncoder() || typeof MediaStreamTrackProcessor === "undefined") {
      this.onStatus("Microphone streaming unavailable: this browser lacks WebCodecs AudioEncoder or track processor.");
      return false;
    }
    const chosen = deviceId !== undefined ? deviceId : getPreferredDevices().micId;
    const baseAudio = {
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
      channelCount: AUDIO_CHANNELS,
      sampleRate: AUDIO_RATE,
    };
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: chosen ? { ...baseAudio, deviceId: { exact: chosen } } : baseAudio,
      });
    } catch {
      if (chosen) {
        try {
          stream = await navigator.mediaDevices.getUserMedia({ audio: baseAudio });
        } catch (err) {
          this.onStatus(`Microphone permission denied or unavailable: ${err?.message || err}`);
          return false;
        }
      } else {
        this.onStatus("Microphone permission denied or no microphone found.");
        return false;
      }
    }

    this.stopMic();
    this.micStream = stream;
    this.micEnabled = true;

    const encoder = new AudioEncoder({
      output: (chunk) => {
        const buf = new Uint8Array(chunk.byteLength);
        chunk.copyTo(buf);
        const frame = encodeClientFrame(MEDIA_AUDIO_OPUS, 0, buf);
        if (frame) this.sendBinary(frame);
      },
      error: (err) => {
        this.onStatus(`Microphone encoder error: ${err?.message || err}`);
        this.stopMic();
      },
    });
    try {
      encoder.configure({
        codec: "opus",
        sampleRate: AUDIO_RATE,
        numberOfChannels: AUDIO_CHANNELS,
        bitrate: AUDIO_BITRATE,
      });
    } catch (err) {
      this.onStatus(`Opus encoder unsupported: ${err?.message || err}`);
      encoder.close();
      this.stopMic();
      return false;
    }
    this.audioEncoder = encoder;

    const [track] = stream.getAudioTracks();
    if (!track) {
      this.stopMic();
      return false;
    }
    const processor = new MediaStreamTrackProcessor({ track });
    const reader = processor.readable.getReader();
    this.micPump = reader;
    (async () => {
      try {
        while (this.micEnabled && this.audioEncoder && this.audioEncoder.state === "configured") {
          const { value, done } = await reader.read();
          if (done || !value) break;
          try {
            if (this.micEnabled && this.audioEncoder?.state === "configured") {
              this.audioEncoder.encode(value);
            }
          } finally {
            value.close();
          }
        }
      } catch {
        // Track stopped or reader cancelled.
      }
    })();

    return true;
  }

  stopMic() {
    this.micEnabled = false;
    if (this.micPump) {
      this.micPump.cancel().catch(() => {});
      this.micPump = null;
    }
    if (this.audioEncoder) {
      try {
        if (this.audioEncoder.state !== "closed") this.audioEncoder.close();
      } catch {
        // Ignore close errors.
      }
      this.audioEncoder = null;
    }
    if (this.micStream) {
      for (const track of this.micStream.getTracks()) track.stop();
      this.micStream = null;
    }
  }

  remoteOf(sender) {
    let remote = this.remotes.get(sender);
    if (!remote) {
      remote = {
        videoDecoder: null,
        waitingKey: true,
        canvas: null,
        ctx: null,
        audioDecoder: null,
        nextAudioAt: 0,
        speaking: false,
        speakingTimer: null,
      };
      this.remotes.set(sender, remote);
    }
    return remote;
  }

  onBinary(bytes) {
    const parsed = decodeServerFrame(bytes);
    if (!parsed) return;
    if (parsed.kind === MEDIA_VIDEO) {
      this.handleVideo(parsed.sender, parsed.flags, parsed.payload);
    } else if (parsed.kind === MEDIA_AUDIO_OPUS) {
      this.handleAudio(parsed.sender, parsed.payload);
    }
    // MEDIA_VIDEO_CONFIG is ignored safely for Annex-B streams.
  }

  handleVideo(sender, flags, payload) {
    if (!hasVideoDecoder()) return;
    const remote = this.remoteOf(sender);
    const isKey = (flags & 1) !== 0;
    if (!remote.videoDecoder) {
      if (!isKey) return;
      remote.canvas = document.createElement("canvas");
      remote.ctx = remote.canvas.getContext("2d", { willReadFrequently: true });
      const decoder = new VideoDecoder({
        output: (frame) => {
          try {
            const w = frame.displayWidth || frame.codedWidth || VIDEO_WIDTH;
            const h = frame.displayHeight || frame.codedHeight || VIDEO_HEIGHT;
            if (remote.canvas.width !== w || remote.canvas.height !== h) {
              remote.canvas.width = w;
              remote.canvas.height = h;
            }
            remote.ctx.drawImage(frame, 0, 0, w, h);
            const img = remote.ctx.getImageData(0, 0, w, h);
            this.onFace(sender, new Uint8Array(img.data.buffer), w, h);
          } finally {
            frame.close();
          }
        },
        error: () => {
          this.closeVideoDecoder(remote);
        },
      });
      try {
        decoder.configure({ codec: VIDEO_CODEC, optimizeForLatency: true });
      } catch {
        decoder.close();
        return;
      }
      remote.videoDecoder = decoder;
      remote.waitingKey = false;
    }
    if (remote.waitingKey) {
      if (!isKey) return;
      remote.waitingKey = false;
    }
    try {
      const chunk = new EncodedVideoChunk({
        type: isKey ? "key" : "delta",
        timestamp: Math.round(performance.now() * 1000),
        data: payload,
      });
      remote.videoDecoder.decode(chunk);
    } catch {
      remote.waitingKey = true;
    }
  }

  handleAudio(sender, payload) {
    if (!hasAudioDecoder()) return;
    const remote = this.remoteOf(sender);
    if (!remote.audioDecoder) {
      const decoder = new AudioDecoder({
        output: (data) => {
          try {
            this.playDecodedAudio(sender, remote, data);
          } finally {
            data.close();
          }
        },
        error: () => {
          this.closeAudioDecoder(remote);
        },
      });
      try {
        decoder.configure({
          codec: "opus",
          sampleRate: AUDIO_RATE,
          numberOfChannels: AUDIO_CHANNELS,
        });
      } catch {
        decoder.close();
        return;
      }
      remote.audioDecoder = decoder;
    }
    try {
      const chunk = new EncodedAudioChunk({
        type: "key",
        timestamp: Math.round(performance.now() * 1000),
        data: payload,
      });
      remote.audioDecoder.decode(chunk);
    } catch {
      // Drop malformed frame.
    }
  }

  playDecodedAudio(sender, remote, data) {
    const frames = data.numberOfFrames;
    if (!frames) return;
    const samples = new Float32Array(frames);
    data.copyTo(samples, { planeIndex: 0, format: "f32-planar" });

    let sumSq = 0;
    for (let i = 0; i < frames; i += 1) {
      const s = samples[i];
      sumSq += s * s;
    }
    const rms = Math.sqrt(sumSq / frames);
    if (rms >= SPEAKING_THRESHOLD) {
      if (!remote.speaking) {
        remote.speaking = true;
        this.onSpeaking(sender, true);
      }
      clearTimeout(remote.speakingTimer);
      remote.speakingTimer = setTimeout(() => {
        remote.speaking = false;
        this.onSpeaking(sender, false);
      }, SPEAKING_HOLD_MS);
    }

    const ctx = this.ensureAudioContext();
    if (!ctx) return;
    const buf = ctx.createBuffer(1, frames, data.sampleRate || AUDIO_RATE);
    buf.getChannelData(0).set(samples);
    const src = ctx.createBufferSource();
    src.buffer = buf;
    src.connect(ctx.destination);
    const now = ctx.currentTime;
    if (remote.nextAudioAt < now || remote.nextAudioAt > now + MAX_AUDIO_LEAD_S) {
      remote.nextAudioAt = now + 0.02;
    }
    src.start(remote.nextAudioAt);
    remote.nextAudioAt += buf.duration;
  }

  closeVideoDecoder(remote) {
    if (remote.videoDecoder) {
      try {
        if (remote.videoDecoder.state !== "closed") remote.videoDecoder.close();
      } catch {
        // Ignore close errors.
      }
      remote.videoDecoder = null;
    }
    remote.waitingKey = true;
  }

  closeAudioDecoder(remote) {
    if (remote.audioDecoder) {
      try {
        if (remote.audioDecoder.state !== "closed") remote.audioDecoder.close();
      } catch {
        // Ignore close errors.
      }
      remote.audioDecoder = null;
    }
    remote.nextAudioAt = 0;
  }

  removeMember(sender) {
    const remote = this.remotes.get(sender);
    if (!remote) return;
    this.remotes.delete(sender);
    clearTimeout(remote.speakingTimer);
    if (remote.speaking) this.onSpeaking(sender, false);
    this.closeVideoDecoder(remote);
    this.closeAudioDecoder(remote);
    remote.canvas = null;
    remote.ctx = null;
  }

  stop() {
    this.stopCam();
    this.stopMic();
    for (const sender of [...this.remotes.keys()]) {
      this.removeMember(sender);
    }
    if (this.audioCtx) {
      this.audioCtx.close().catch(() => {});
      this.audioCtx = null;
    }
  }
}
