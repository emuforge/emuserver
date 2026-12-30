// Plays a game that runs on the server, in a worker of its own: it has the stream's socket and the game's,
// and the browser's decoders. What is sent and what is made of what comes is forge-stream's, the same
// code as the app's (`forge_stream::wasm`): each message goes in, and what it says to do comes out.
//
// From the page: `connect` (the sockets' addresses and the module's), `input`, `game` (any other message
// for the game, as an object), `stop`. To the page: `video` (a VideoFrame, which the page closes),
// `sound` (16-bit pairs at 48 kHz), `game` (the game's own messages, as text), `closed`.

importScripts("./wt-repair.js", "./wt-socket.js");

const ITEM = { none: 0, mediaText: 1, video: 2, audio: 3, reset: 4, gameText: 5, quiet: 6 };
const POLL_MS = 25;
// A decoder further behind than this many frames skips to the next key frame: late frames are not shown.
const MOST_QUEUED = 4;

let fs = null;
let media = null;
let mediaEpoch = 0;
let mediaUrls = null;
let activeTransport = "websockets";
let game = null;
let video = null;
let audio = null;
let audioAt = 0;
let timer = null;
let closed = false;
// The stream's sound player's own line (`emuforge-stream-audio`), once the page gives it.
let pcmPort = null;
// What came and what was made of it, for the page's checks and the stats overlay.
const counts = { messages: 0, video: 0, keys: 0, decoded: 0, errors: 0, audio: 0, bytes: 0, decodeMs: 0, texts: [] };
// When each frame went to the decoder, by its timestamp, for how long decoding takes.
const decoding = new Map();
const decoder = new TextDecoder();
const encoder = new TextEncoder();

const now = () => performance.timeOrigin + performance.now();

function bytesAt(ptr, len) {
  return new Uint8Array(fs.memory.buffer, ptr, len);
}

// Writes a message where the module takes it; the view is made after the allocation, which can grow
// the memory.
function put(bytes) {
  const ptr = fs.fs_alloc(bytes.length);
  bytesAt(ptr, bytes.length).set(bytes);
  return bytes.length;
}

function send(socket, text) {
  if (socket?.readyState === WebSocket.OPEN) socket.send(text);
}

// The stream's format as the room says it (forge-stream's `caps::format_named`), from its codec string.
function formatOf(codec) {
  const [name, full] = {
    avc1: ["H.264", /^avc1\.F4/i], hev1: ["H.265", /^hev1\.4\./], vp09: ["VP9", /^vp09\.01/], av01: ["AV1", /^av01\.1/],
  }[codec.slice(0, 4)] || ["H.264", /^$/];
  return full.test(codec) ? `${name} full color` : name;
}

// The format that the page was told gives no picture (null when the stream does), and the errors since
// the last picture.
let stuck;
let failures = 0;

function saysStuck(format) {
  if (stuck === format) return;
  stuck = format;
  self.postMessage({ type: "stuck", format });
}

function newVideo() {
  video?.state !== "closed" && video?.close();
  video = new VideoDecoder({
    output: (frame) => {
      counts.decoded++;
      failures = 0;
      saysStuck(null);
      const started = decoding.get(frame.timestamp);
      if (started !== undefined) {
        decoding.delete(frame.timestamp);
        counts.decodeMs = counts.decodeMs * 0.9 + (performance.now() - started) * 0.1;
      }
      self.postMessage({ type: "video", frame }, [frame]);
    },
    error: (e) => {
      counts.errors++;
      counts.lastError = String(e?.message || e);
      if (++failures >= 2 && video?.codec) saysStuck(formatOf(video.codec));
      video = null;
      fs.fs_need_key(now());
      drain();
    },
  });
  video.codec = null;
}

function newAudio() {
  if (typeof AudioDecoder === "undefined") return;
  audio = new AudioDecoder({
    output: (data) => {
      const frames = data.numberOfFrames;
      counts.soundFrames = (counts.soundFrames || 0) + frames;
      const planes = [0, 1].map((plane) => {
        const out = new Float32Array(frames);
        data.copyTo(out, { planeIndex: Math.min(plane, data.numberOfChannels - 1), format: "f32-planar" });
        return out;
      });
      data.close();
      if (pcmPort) {
        const out = new Float32Array(frames * 2);
        for (let i = 0; i < frames; i++) {
          out[i * 2] = planes[0][i];
          out[i * 2 + 1] = planes[1][i];
        }
        pcmPort.postMessage({ audioData: out.buffer }, [out.buffer]);
        return;
      }
      const pcm = new Int16Array(frames * 2);
      for (let i = 0; i < frames; i++) {
        pcm[i * 2] = Math.max(-1, Math.min(1, planes[0][i])) * 32767;
        pcm[i * 2 + 1] = Math.max(-1, Math.min(1, planes[1][i])) * 32767;
      }
      self.postMessage({ type: "sound", pcm: pcm.buffer }, [pcm.buffer]);
    },
    error: (e) => {
      counts.audioErrors = (counts.audioErrors || 0) + 1;
      counts.lastAudioError = String(e?.message || e);
      audio = null;
    },
  });
  audio.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 2 });
}

function decodeVideo() {
  const key = fs.fs_video_key() === 1;
  counts.video++;
  if (key) counts.keys++;
  const size = fs.fs_video_size();
  const [width, height] = [size >>> 16, size & 0xffff];
  const codecLen = fs.fs_codec_len();
  const codec = codecLen ? decoder.decode(bytesAt(fs.fs_codec_ptr(), codecLen)) : null;
  if (!video || video.state === "closed") newVideo();
  if (key && codec && (video.codec !== codec || video.width !== width || video.height !== height)) {
    if (video.state === "configured") newVideo();
    video.configure({ codec, codedWidth: width, codedHeight: height, optimizeForLatency: true });
    Object.assign(video, { codec, width, height });
    counts.codec = formatOf(codec);
  }
  if (video.state !== "configured") {
    fs.fs_need_key(now());
    return;
  }
  if (!key && video.decodeQueueSize > MOST_QUEUED) {
    fs.fs_need_key(now());
    return;
  }
  const data = bytesAt(fs.fs_data_ptr(), fs.fs_data_len()).slice();
  try {
    const timestamp = fs.fs_video_id() * 1000;
    if (decoding.size > 64) decoding.clear();
    decoding.set(timestamp, performance.now());
    video.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp, data }));
  } catch {
    fs.fs_lost(fs.fs_video_id());
  }
}

function decodeAudio() {
  if (!audio || audio.state !== "configured") return;
  counts.audio++;
  const data = bytesAt(fs.fs_data_ptr(), fs.fs_data_len()).slice();
  audio.decode(new EncodedAudioChunk({ type: "key", timestamp: audioAt, data }));
  audioAt += 20000;
}

// Does what the last call left to do.
function drain() {
  for (let kind = fs.fs_next(); kind !== ITEM.none; kind = fs.fs_next()) {
    if (kind === ITEM.mediaText) send(media, decoder.decode(bytesAt(fs.fs_data_ptr(), fs.fs_data_len())));
    else if (kind === ITEM.gameText) send(game, decoder.decode(bytesAt(fs.fs_data_ptr(), fs.fs_data_len())));
    else if (kind === ITEM.video) decodeVideo();
    else if (kind === ITEM.audio) decodeAudio();
    else if (kind === ITEM.reset) newVideo();
    else if (kind === ITEM.quiet) {
      counts.quietItems = (counts.quietItems || 0) + 1;
      pcmPort?.postMessage({ quiet: true });
    }
  }
}

function lost(which, why) {
  if (closed) return;
  closed = true;
  self.postMessage({ type: "closed", which, reason: why });
}

function wireMedia(sock, epoch, kind) {
  if (closed || epoch !== mediaEpoch) {
    sock.onclose = null;
    sock.close();
    return;
  }
  media = sock;
  activeTransport = kind;
  self.postMessage({ type: "transport", transport: kind });
  const opened = () => {
    if (closed || epoch !== mediaEpoch) return;
    // Advertise page-level RTT pings ahead of START_VIDEO so reverse proxies terminating
    // WebSocket protocol pings do not distort Selkies' congestion control RTT floor.
    send(media, "_ping,1");
    fs.fs_opened();
    drain();
  };
  sock.onmessage = (ev) => {
    if (closed || epoch !== mediaEpoch) return;
    counts.messages++;
    if (typeof ev.data === "string" && ev.data.startsWith("_ping,")) {
      send(media, `_pong,${ev.data.slice(6)}`);
      return;
    }
    if (typeof ev.data !== "string") {
      counts.bytes += ev.data.byteLength;
      const head = new Uint8Array(ev.data, 0, Math.min(2, ev.data.byteLength));
      if (head[0] === 0x01) {
        counts.audioIn = (counts.audioIn || 0) + 1;
        if (head[1] & 0x80) counts.audioQuiet = (counts.audioQuiet || 0) + 1;
        if (head[1] & 0x7f) counts.audioRed = (counts.audioRed || 0) + 1;
      }
    }
    if (typeof ev.data === "string" && counts.texts.length < 12) counts.texts.push(ev.data.slice(0, 60));
    if (typeof ev.data === "string") fs.fs_text(put(encoder.encode(ev.data)));
    else fs.fs_binary(put(new Uint8Array(ev.data)), now());
    drain();
  };
  sock.onclose = () => {
    if (epoch !== mediaEpoch) return;
    lost("media", "The stream closed");
  };
  if (sock.readyState === 1) opened();
  else sock.onopen = opened;
}

async function openMedia(wantTransport) {
  const epoch = ++mediaEpoch;
  if (media) {
    media.onclose = null;
    media.close();
    media = null;
  }
  if (wantTransport === "webtransport" && mediaUrls?.wtOffer && typeof WebTransport !== "undefined") {
    try {
      const wt = await WebTransportSocket.open(mediaUrls.wtOffer, mediaUrls.wtLine);
      wireMedia(wt, epoch, "webtransport");
      return;
    } catch (e) {
      if (closed || epoch !== mediaEpoch) return;
      counts.wtFallback = String(e?.message || e);
    }
  }
  if (closed || epoch !== mediaEpoch) return;
  const ws = new WebSocket(mediaUrls.media);
  ws.binaryType = "arraybuffer";
  wireMedia(ws, epoch, "websockets");
}

async function connect(msg) {
  const { instance } = await WebAssembly.instantiateStreaming(fetch(msg.wasm), {});
  fs = instance.exports;
  newVideo();
  newAudio();

  mediaUrls = { media: msg.media, wtOffer: msg.wtOffer || null, wtLine: msg.wtLine || null };
  openMedia(msg.transport === "webtransport" ? "webtransport" : "websockets");

  game = new WebSocket(msg.game);
  game.onmessage = (ev) => typeof ev.data === "string" && self.postMessage({ type: "game", text: ev.data });
  game.onclose = () => lost("game", "The game's connection closed");

  timer = setInterval(() => {
    fs.fs_poll(now());
    drain();
  }, POLL_MS);
  setInterval(() => self.postMessage({ type: "counts", counts }), 1000);
}

function stop() {
  closed = true;
  clearInterval(timer);
  for (const socket of [media, game]) {
    if (!socket) continue;
    socket.onclose = null;
    socket.close();
  }
  if (video && video.state !== "closed") video.close();
  if (audio && audio.state !== "closed") audio.close();
}

self.onmessage = (ev) => {
  const msg = ev.data;
  if (msg.type === "connect") {
    connect(msg).catch((e) => lost("media", String(e.message || e)));
  } else if (msg.type === "input" && fs) {
    const [a0 = 0, a1 = 0, a2 = 0, a3 = 0] = msg.axes || [];
    const [left = 0, right = 0] = msg.triggers || [];
    fs.fs_input(msg.player | 0, msg.buttons >>> 0, a0 | 0, a1 | 0, a2 | 0, a3 | 0, left, right);
    drain();
  } else if (msg.type === "game") {
    send(game, JSON.stringify(msg.message));
  } else if (msg.type === "switch_transport" && fs && mediaUrls) {
    const want = msg.transport === "webtransport" ? "webtransport" : "websockets";
    if (want !== activeTransport) {
      newVideo();
      openMedia(want);
    }
  } else if (msg.type === "pcmPort") {
    pcmPort = msg.port;
  } else if (msg.type === "stop") {
    stop();
  }
};
