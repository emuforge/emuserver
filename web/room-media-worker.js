// A room's socket, and the webcams and voices that go over it, in a worker of their own: the page's
// thread sees the room's texts and nothing of the media. After SealSkin's room (client/src/ui/room/room.ts,
// MPL-2.0). The binary frames are `forge_stream::room`'s, with H.264 (Annex B) and Opus (mono, 48 kHz):
//   to the server:   [kind][flags][payload]
//   from the server: [sender, 4 bytes, big end first][kind][flags][payload]
//
// From the page: `open` (the room's address), `send`, `close`; `camera` (a source of frames: a `readable`,
// a `track` or the page's own `frame`s), `turn`, `key`, `camera-stop`; `mic` (a `readable`, or a `port` with
// its `rate`), `mic-stop`; and of someone else `sink` (where their camera is shown), `voice` (the port of
// their player), `hide`, `mute`, `forget`.
// To the page: `caps`, `open`, `close`, `text`, `camera-runs`, `mic-runs`, `failed` (`what`, `why`),
// `frame-done`, `seen` (someone's first picture is shown) and `speaking`.

const VIDEO = 0x01;
const AUDIO = 0x02;
const FRAME_MAX = 256 * 1024;

// The tile's own size and SealSkin's rate. A camera of another shape covers it.
const TILE = [240, 180];
const FPS = 30;
const VIDEO_BITRATE = 500_000;
// Someone who missed a frame sees the camera again after this at most.
const KEY_EVERY_US = 2_000_000;
// Constrained Baseline, which every decoder takes, the app's openh264 too.
const H264 = "avc1.42E01F";
const VOICE_BITRATE = 64_000;
// With this much waiting for the network, a camera leaves frames out before they are encoded.
const MOST_WAITING = 64 * 1024;
const MOST_QUEUED = 3;

let ws = null;
const say = (msg, transfer) => self.postMessage(msg, transfer || []);
const now = () => performance.now();

say({
  type: "caps",
  processor: typeof MediaStreamTrackProcessor !== "undefined",
  generator: typeof VideoTrackGenerator !== "undefined",
  canvas: typeof OffscreenCanvas !== "undefined",
  videoEncoder: typeof VideoEncoder !== "undefined",
  videoDecoder: typeof VideoDecoder !== "undefined",
  audioEncoder: typeof AudioEncoder !== "undefined",
  audioDecoder: typeof AudioDecoder !== "undefined",
});

function send(kind, flags, chunk) {
  if (ws?.readyState !== 1 || chunk.byteLength + 2 > FRAME_MAX) return;
  const out = new Uint8Array(2 + chunk.byteLength);
  out[0] = kind;
  out[1] = flags;
  chunk.copyTo(out.subarray(2));
  ws.send(out);
}

function shut(codec) {
  try {
    if (codec && codec.state !== "closed") codec.close();
  } catch {
    // It closed itself.
  }
}

// --- Who speaks: the level of a voice, over what its room sounds like, said when it changes. ---

const LEVEL = 0.003; // -50 dBFS: a browser's noise suppression leaves less than that of a quiet room.
const OVER_FLOOR = 3;
const FLOOR_MOST = 0.02;
const FLOOR_DOUBLES_MS = 5000;
const LOUD_FOR_MS = 40; // A click is no voice.
const HOLD_MS = 400;

class Speaking {
  constructor(who) {
    this.who = who;
    this.on = false;
    this.loud = 0;
    this.last = 0;
    this.floor = LEVEL / OVER_FLOOR;
    this.timer = null;
  }

  hear(pcm, rate) {
    let sum = 0;
    for (let i = 0; i < pcm.length; i++) sum += pcm[i] * pcm[i];
    const level = Math.sqrt(sum / (pcm.length || 1));
    const ms = (pcm.length * 1000) / rate;
    this.floor = Math.max(1e-5, Math.min(level, this.floor * 2 ** (ms / FLOOR_DOUBLES_MS), FLOOR_MOST));
    if (level < Math.max(LEVEL, this.floor * OVER_FLOOR)) {
      this.loud = 0;
      return;
    }
    this.loud += ms;
    if (this.loud < LOUD_FOR_MS && !this.on) return;
    this.last = now();
    if (!this.on) {
      this.#say(true);
      this.timer = setTimeout(() => this.#rest(), HOLD_MS);
    }
  }

  #rest() {
    const left = this.last + HOLD_MS - now();
    if (left > 5) this.timer = setTimeout(() => this.#rest(), left);
    else this.stop();
  }

  stop() {
    clearTimeout(this.timer);
    this.loud = 0;
    if (this.on) this.#say(false);
  }

  #say(on) {
    this.on = on;
    say({ type: "speaking", id: this.who, on });
  }
}

// The samples of an AudioData's first channel.
function samples(data) {
  const plane = { planeIndex: 0, format: "f32-planar" };
  const pcm = new Float32Array(data.numberOfFrames);
  data.copyTo(pcm, plane);
  return pcm;
}

// --- This person's camera. ---

let camera = null;
// Counts what the page asked of the camera, as a start waits for the encoder's answer.
let cameraAsk = 0;
// How far an old mobile WebKit's frames, which do not say it, are from upright.
let turn = 0;

class Camera {
  // `scales`: whether the browser's encoder scales a frame to its own size (Chromium's does).
  constructor(scales) {
    this.scales = scales;
    this.size = null;
    this.lastAt = -Infinity;
    this.keyAt = -Infinity;
    this.wantsKey = true;
    this.encoder = new VideoEncoder({
      output: (chunk) => send(VIDEO, chunk.type === "key" ? 1 : 0, chunk),
      error: (e) => this.fail(String(e?.message || e)),
    });
  }

  static config(width, height) {
    return {
      codec: H264,
      width,
      height,
      bitrate: VIDEO_BITRATE,
      framerate: FPS,
      latencyMode: "realtime",
      avc: { format: "annexb" },
    };
  }

  async read({ readable, track }) {
    this.track = track;
    try {
      this.reader = (readable || new MediaStreamTrackProcessor({ track }).readable).getReader();
      for (;;) {
        const { value, done } = await this.reader.read();
        if (done) return;
        if (camera !== this) return value.close();
        this.take(value);
      }
    } catch (e) {
      this.fail(String(e?.message || e));
    }
  }

  // Encodes a frame of the camera, and closes it.
  take(frame) {
    try {
      if (this.encoder.state === "closed") return;
      const at = frame.timestamp;
      // A camera that is faster than asked, and an encoder or a network that is behind: the frame is
      // left out before it is encoded, so what is sent stays whole.
      if (at - this.lastAt < 750_000 / FPS && at >= this.lastAt) return;
      if (this.encoder.encodeQueueSize >= MOST_QUEUED || ws?.bufferedAmount > MOST_WAITING) return;
      const upright = this.#fitted(frame);
      const key = this.wantsKey || at - this.keyAt >= KEY_EVERY_US || at < this.keyAt;
      try {
        this.encoder.encode(upright, { keyFrame: key });
      } finally {
        if (upright !== frame) upright.close();
      }
      this.lastAt = at;
      if (key) [this.wantsKey, this.keyAt] = [false, at];
    } catch (e) {
      this.fail(String(e?.message || e));
    } finally {
      frame.close();
    }
  }

  // The frame at the size that covers a tile, for the encoder. A canvas draws it only where it has to: on
  // the CPU, as one of the GPU's is read back for the encoder, and keeps memory for every frame.
  #fitted(frame) {
    const [w, h] = [frame.displayWidth, frame.displayHeight];
    const sideways = turn % 180 !== 0;
    const [uw, uh] = sideways ? [h, w] : [w, h];
    const scale = Math.min(1, Math.max(TILE[0] / uw, TILE[1] / uh));
    const even = (v) => Math.max(16, Math.round((v * scale) / 2) * 2);
    const [width, height] = [even(uw), even(uh)];
    if (this.size?.[0] !== width || this.size?.[1] !== height) {
      this.size = [width, height];
      this.encoder.configure(Camera.config(width, height));
      this.wantsKey = true;
      this.canvas = null;
    }
    const upright = !turn && !frame.rotation && !frame.flip;
    if (upright && (this.scales || (frame.codedWidth === width && frame.codedHeight === height))) return frame;
    this.canvas ??= new OffscreenCanvas(width, height);
    const ctx = this.canvas.getContext("2d", { alpha: false, willReadFrequently: true });
    ctx.setTransform(1, 0, 0, 1, width / 2, height / 2);
    ctx.rotate((turn * Math.PI) / 180);
    const [dw, dh] = sideways ? [height, width] : [width, height];
    ctx.drawImage(frame, -dw / 2, -dh / 2, dw, dh);
    return new VideoFrame(this.canvas, { timestamp: frame.timestamp });
  }

  fail(why) {
    if (camera !== this) return;
    this.stop();
    say({ type: "failed", what: "camera", why });
  }

  stop() {
    if (camera === this) camera = null;
    this.reader?.cancel().catch(() => {});
    this.track?.stop();
    shut(this.encoder);
  }
}

async function startCamera(source) {
  const ask = ++cameraAsk;
  camera?.stop();
  let supported = false;
  try {
    supported = (await VideoEncoder.isConfigSupported(Camera.config(...TILE))).supported;
  } catch {
    // No encoder at all.
  }
  if (!supported || ask !== cameraAsk) {
    source.readable?.cancel().catch(() => {});
    source.track?.stop();
    if (ask === cameraAsk) say({ type: "failed", what: "camera", why: "This browser cannot encode H.264, so it cannot send a camera" });
    return;
  }
  camera = new Camera(Boolean(source.readable));
  say({ type: "camera-runs" });
  if (source.readable || source.track) camera.read(source);
}

// --- This person's microphone. ---

let mic = null;

class Mic {
  constructor() {
    this.speaking = new Speaking(0);
    this.cursor = 0;
    this.encoder = new AudioEncoder({
      output: (chunk) => send(AUDIO, 0, chunk),
      error: (e) => this.fail(String(e?.message || e)),
    });
  }

  // `data` is an AudioData, which is closed.
  take(data) {
    try {
      if (this.encoder.state === "closed") return;
      if (this.rate !== data.sampleRate) {
        // Opus is 48 kHz inside whatever it is given.
        this.rate = data.sampleRate;
        this.encoder.configure({ codec: "opus", sampleRate: this.rate, numberOfChannels: 1, bitrate: VOICE_BITRATE, opus: { complexity: 5 } });
      }
      const pcm = samples(data);
      this.speaking.hear(pcm, this.rate);
      if (data.numberOfChannels === 1) this.encoder.encode(data);
      else this.#mono(pcm, data.timestamp);
    } catch (e) {
      this.fail(String(e?.message || e));
    } finally {
      data.close();
    }
  }

  #mono(pcm, timestamp) {
    const one = new AudioData({ format: "f32", sampleRate: this.rate, numberOfFrames: pcm.length, numberOfChannels: 1, timestamp, data: pcm });
    this.encoder.encode(one);
    one.close();
  }

  async read(readable) {
    this.reader = readable.getReader();
    try {
      for (;;) {
        const { value, done } = await this.reader.read();
        if (done) return;
        if (mic !== this) return value.close();
        this.take(value);
      }
    } catch (e) {
      this.fail(String(e?.message || e));
    }
  }

  // Samples from the page's capture worklet (`emuforge-mic`), where the browser gives no AudioData.
  listen(port, rate) {
    this.port = port;
    port.onmessage = ({ data }) => {
      if (mic !== this) return;
      const timestamp = Math.round((this.cursor / rate) * 1e6);
      this.cursor += data.length;
      this.take(new AudioData({ format: "f32", sampleRate: rate, numberOfFrames: data.length, numberOfChannels: 1, timestamp, data }));
    };
  }

  fail(why) {
    if (mic !== this) return;
    this.stop();
    say({ type: "failed", what: "mic", why });
  }

  stop() {
    if (mic === this) mic = null;
    this.reader?.cancel().catch(() => {});
    this.port?.close();
    this.speaking.stop();
    shut(this.encoder);
  }
}

function startMic({ readable, port, rate }) {
  mic?.stop();
  if (typeof AudioEncoder === "undefined") {
    readable?.cancel().catch(() => {});
    say({ type: "failed", what: "mic", why: "This browser cannot encode a microphone's sound" });
    return;
  }
  mic = new Mic();
  if (readable) mic.read(readable);
  else mic.listen(port, rate);
  say({ type: "mic-runs" });
}

// --- The others. ---

const others = new Map();

// What a key frame's own parameter set says the stream is, for the decoder.
function codecOf(bytes) {
  for (let i = 0; i + 7 < bytes.length && i < 256; i++) {
    if (bytes[i] === 0 && bytes[i + 1] === 0 && bytes[i + 2] === 1 && (bytes[i + 3] & 31) === 7) {
      return `avc1.${[4, 5, 6].map((n) => bytes[i + n].toString(16).padStart(2, "0")).join("")}`;
    }
  }
  return H264;
}

class Other {
  constructor(id) {
    this.id = id;
    this.hidden = false;
    this.muted = false;
    this.speaking = new Speaking(id);
    this.waitsForKey = true;
  }

  video(key, payload) {
    if (this.hidden || typeof VideoDecoder === "undefined") return;
    if (this.waitsForKey && !key) return;
    try {
      const codec = key ? codecOf(payload) : this.codec;
      if (this.decoder?.state !== "configured" || codec !== this.codec) {
        shut(this.decoder);
        this.codec = codec;
        const decoder = new VideoDecoder({
          output: (frame) => (this.decoder === decoder ? this.show(frame) : frame.close()),
          // The next key frame starts another.
          error: () => this.decoder === decoder && this.lose(),
        });
        this.decoder = decoder;
        decoder.configure({ codec, optimizeForLatency: true });
      }
      this.waitsForKey = false;
      // Far behind, as after the computer slept: on from the next key frame.
      if (!key && this.decoder.decodeQueueSize > FPS) return this.lose();
      this.decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: Math.round(now() * 1000), data: payload }));
    } catch {
      this.lose();
    }
  }

  lose() {
    shut(this.decoder);
    this.decoder = null;
    this.waitsForKey = true;
  }

  // Where the pictures go: a generator's `writable`, one that this worker makes, or a canvas.
  sink({ writable, canvas, generate }) {
    this.unsink();
    if (generate) {
      const generator = new VideoTrackGenerator();
      writable = generator.writable;
      say({ type: "track", id: this.id, track: generator.track }, [generator.track]);
    }
    this.writer = writable?.getWriter();
    this.canvas = canvas;
    this.seen = false;
  }

  unsink() {
    this.writer?.close().catch(() => {});
    this.writer = null;
    this.canvas = null;
  }

  show(frame) {
    if (this.writer) {
      // One that is not taken is let go: a player that stopped pulling would hold them all.
      if (this.writer.desiredSize <= 0) return frame.close();
      this.writer.write(frame).catch(() => frame.close());
    } else if (this.canvas) {
      const { displayWidth: w, displayHeight: h } = frame;
      if (this.canvas.width !== w || this.canvas.height !== h) {
        [this.canvas.width, this.canvas.height] = [w, h];
      }
      this.ctx = this.canvas.getContext("2d", { alpha: false, desynchronized: true });
      this.ctx.drawImage(frame, 0, 0, w, h);
      frame.close();
    } else {
      return frame.close();
    }
    if (!this.seen) {
      this.seen = true;
      say({ type: "seen", id: this.id });
    }
  }

  voice(payload) {
    if (this.muted || !this.player || typeof AudioDecoder === "undefined") return;
    try {
      if (this.ear?.state !== "configured") {
        shut(this.ear);
        const ear = new AudioDecoder({
          output: (data) => {
            const pcm = samples(data);
            const rate = data.sampleRate;
            data.close();
            if (this.ear !== ear || this.muted) return;
            this.speaking.hear(pcm, rate);
            this.player?.postMessage({ audioData: pcm.buffer }, [pcm.buffer]);
          },
          // The next packet starts another.
          error: () => {},
        });
        this.ear = ear;
        ear.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 1 });
      }
      this.ear.decode(new EncodedAudioChunk({ type: "key", timestamp: Math.round(now() * 1000), data: payload }));
    } catch {
      shut(this.ear);
      this.ear = null;
    }
  }

  hush() {
    this.speaking.stop();
    shut(this.ear);
    this.ear = null;
  }

  stop() {
    this.lose();
    this.unsink();
    this.hush();
    this.player?.close();
    this.player = null;
  }
}

function other(id) {
  if (!others.has(id)) others.set(id, new Other(id));
  return others.get(id);
}

function heard(bytes) {
  if (bytes.byteLength < 7 || bytes.byteLength > FRAME_MAX + 4) return;
  const id = new DataView(bytes).getUint32(0);
  const [kind, flags] = new Uint8Array(bytes, 4, 2);
  const payload = new Uint8Array(bytes, 6);
  if (kind === VIDEO) other(id).video((flags & 1) === 1, payload);
  else if (kind === AUDIO) other(id).voice(payload);
}

function open(url) {
  ws = new WebSocket(url);
  ws.binaryType = "arraybuffer";
  ws.onopen = () => say({ type: "open" });
  ws.onmessage = ({ data }) => (typeof data === "string" ? say({ type: "text", text: data }) : heard(data));
  ws.onclose = () => {
    ws = null;
    stopAll();
    say({ type: "close" });
  };
}

function stopCamera() {
  cameraAsk++;
  camera?.stop();
}

function stopAll() {
  stopCamera();
  mic?.stop();
  for (const one of others.values()) one.stop();
  others.clear();
}

self.onmessage = ({ data: msg }) => {
  if (msg.type === "open") open(msg.url);
  else if (msg.type === "send") ws?.readyState === 1 && ws.send(msg.text);
  else if (msg.type === "close") {
    stopAll();
    ws?.close();
  } else if (msg.type === "camera") startCamera(msg);
  else if (msg.type === "frame") {
    if (camera) camera.take(msg.frame);
    else msg.frame.close();
    say({ type: "frame-done" });
  } else if (msg.type === "turn") turn = msg.degrees;
  else if (msg.type === "key") camera && (camera.wantsKey = true);
  else if (msg.type === "camera-stop") stopCamera();
  else if (msg.type === "mic") startMic(msg);
  else if (msg.type === "mic-stop") mic?.stop();
  else if (msg.type === "sink") other(msg.id).sink(msg);
  else if (msg.type === "unsink") {
    others.get(msg.id)?.unsink();
    others.get(msg.id)?.lose();
  } else if (msg.type === "voice") {
    const one = other(msg.id);
    one.player?.close();
    one.player = msg.port;
  } else if (msg.type === "voice-stop") {
    const one = others.get(msg.id);
    one?.hush();
    one?.player?.close();
    if (one) one.player = null;
  } else if (msg.type === "hide") {
    const one = other(msg.id);
    one.hidden = msg.off;
    one.seen = false;
    if (msg.off) one.lose();
  } else if (msg.type === "mute") {
    const one = other(msg.id);
    one.muted = msg.off;
    if (msg.off) one.hush();
  } else if (msg.type === "forget") {
    others.get(msg.id)?.stop();
    others.delete(msg.id);
  }
};
