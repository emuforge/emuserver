// The webcams and voices of a room, on the page's side: this person's devices, where each camera is shown,
// and each voice's player. The room's socket, the codecs and the levels are the worker's
// (`room-media-worker.js`). After SealSkin's room (client/src/ui/room/room.ts, MPL-2.0).
//
// The bar draws none of the cameras: it leaves each tile open (`RoomUi::set_live`), and the camera is an
// element of the page's under the bar's canvas there. No picture is read back from the GPU.

const PREFERRED = { mic: "collab_preferredMicId", camera: "collab_preferredCamId" };
const VIDEO = { width: { ideal: 240 }, height: { ideal: 180 }, frameRate: { ideal: 30 } };
const AUDIO = { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1, sampleRate: 48000 };

function preferred(what) {
  try {
    return localStorage.getItem(PREFERRED[what]) || "";
  } catch {
    return "";
  }
}

function prefer(what, id) {
  try {
    if (id) localStorage.setItem(PREFERRED[what], id);
    else localStorage.removeItem(PREFERRED[what]);
  } catch {
    // It is for this visit then.
  }
}

// **The room's socket**, which the worker has, in a WebSocket's shape.
export class RoomSocket {
  constructor(url) {
    this.readyState = WebSocket.CONNECTING;
    this.onopen = this.onmessage = this.onclose = this.onmedia = null;
    this.worker = new Worker(new URL("./room-media-worker.js", import.meta.url));
    this.caps = new Promise((done) => (this.known = done));
    this.worker.onmessage = ({ data }) => this.#heard(data);
    this.worker.onerror = (e) => {
      console.warn("emuserver: the room's worker failed:", e.message);
      if (this.readyState !== WebSocket.OPEN) this.#closed();
    };
    this.tell({ type: "open", url: String(url) });
  }

  tell(msg, transfer = []) {
    this.worker?.postMessage(msg, transfer);
  }

  send(text) {
    this.tell({ type: "send", text });
  }

  close() {
    this.readyState = WebSocket.CLOSING;
    this.tell({ type: "close" });
    // The worker says so when it is closed; one that never does is not waited for.
    setTimeout(() => this.#end(), 2000);
  }

  #heard(msg) {
    if (msg.type === "text") this.onmessage?.({ data: msg.text });
    else if (msg.type === "caps") this.known(msg);
    else if (msg.type === "open") {
      this.readyState = WebSocket.OPEN;
      this.onopen?.();
    } else if (msg.type === "close") this.#closed();
    else this.onmedia?.(msg);
  }

  #closed() {
    this.#end();
    this.onclose?.();
  }

  #end() {
    this.readyState = WebSocket.CLOSED;
    this.worker?.terminate();
    this.worker = null;
    this.known({});
  }
}

// Why a device was not given, in words for the bar.
function refusal(what, e) {
  const name = what === "camera" ? "camera" : "microphone";
  if (e?.name === "NotAllowedError" || e?.name === "SecurityError") return `This page may not use the ${name}: allow it in the browser's settings for this site`;
  if (e?.name === "NotFoundError" || e?.name === "OverconstrainedError") return `There is no ${name}`;
  if (e?.name === "NotReadableError" || e?.name === "AbortError") return `The ${name} is in use by something else, or does not start`;
  return `The ${name} does not start: ${e?.message || e}`;
}

export class RoomMedia {
  // `cameras` is the element the cameras are shown in. `live(member, on)`: their tile is to be left open.
  // `game()`: the AudioContext of the game's sound, if there is one, which the voices are played in too.
  // `speaking(member, on)`; `say(words)`, for the bar; `state({ camera, mic })`: what is on now.
  constructor(socket, { cameras, live, speaking, say, state, game }) {
    Object.assign(this, { socket, cameras, live, speaking, say, state, game });
    socket.onmedia = (msg) => this.#fromWorker(msg);
    this.you = 0;
    this.camera = null; // { stream, close }
    this.mic = null;
    this.asked = { camera: 0, mic: 0 };
    this.views = new Map(); // by member: { box, el, seen, close }
    this.players = new Map(); // by member: { node }, the voice's player
    this.members = new Set();
    this.hidden = new Set();
    this.speaks = new Set();
    this.voices = null; // the context that plays them
    this.stopped = false;
    // A browser lets a page sound only after a press or a key.
    this.wake = () => this.voices?.state === "suspended" && this.voices.resume().catch(() => {});
    for (const type of ["pointerdown", "keydown"]) window.addEventListener(type, this.wake, true);
  }

  // --- This person's devices. ---

  async #open(what, device) {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("it needs a page over HTTPS");
    const wants = what === "camera" ? VIDEO : AUDIO;
    const ask = (more) => navigator.mediaDevices.getUserMedia(what === "camera" ? { video: { ...wants, ...more } } : { audio: { ...wants, ...more } });
    try {
      return await ask(device ? { deviceId: { exact: device } } : {});
    } catch (e) {
      // The chosen one is not there now: another, and the choice stays for when it is back.
      if (device && ["OverconstrainedError", "NotFoundError"].includes(e?.name)) return ask({});
      throw e;
    }
  }

  // Turns the camera or the microphone on or off. What is on is said by `state`.
  async set(what, on) {
    const ask = ++this.asked[what];
    if (!on) {
      this.#stop(what);
      this.#tellState();
      return;
    }
    let stream;
    try {
      stream = await this.#open(what, preferred(what));
    } catch (e) {
      if (ask !== this.asked[what] || this.stopped) return;
      this.say(refusal(what, e));
      this.#tellState();
      return;
    }
    const caps = await this.socket.caps;
    if (ask !== this.asked[what] || this.stopped) {
      for (const track of stream.getTracks()) track.stop();
      return;
    }
    this.#stop(what, true);
    const [track] = stream.getTracks();
    track.onended = () => {
      if (this[what]?.stream !== stream) return;
      this.say(what === "camera" ? "The camera went away" : "The microphone went away");
      this.set(what, false);
    };
    this[what] = { stream, close: null };
    // The room knows of it before its first frame comes, so that everyone has a place for it.
    this.#tellState();
    try {
      if (what === "camera") this.#sendCamera(track, caps);
      else await this.#sendMic(track, stream);
    } catch (e) {
      if (this[what]?.stream !== stream) return;
      this.say(refusal(what, e));
      this.set(what, false);
    }
  }

  #tellState() {
    this.state({ camera: Boolean(this.camera), mic: Boolean(this.mic) });
  }

  // `again`: another device comes in its place.
  #stop(what, again = false) {
    const had = this[what];
    if (!had) return;
    this[what] = null;
    this.socket.tell({ type: `${what}-stop` });
    had.close?.();
    for (const track of had.stream.getTracks()) track.stop();
    if (what === "camera") this.#unview(this.you);
    else if (!again) this.#speaks(this.you, false);
  }

  // The frames go to the worker without passing this thread where the browser can do so: read from a
  // stream that is the worker's (Chromium), or from a track that is (Safari); else each new frame of a
  // <video> is handed over (Firefox).
  #sendCamera(track, caps) {
    const mine = this.camera;
    const video = this.#video(mine.stream);
    const view = this.#view(this.you, video, () => (video.srcObject = null));
    video.addEventListener("loadeddata", () => this.views.get(this.you) === view && this.#seen(this.you), { once: true });
    if (typeof MediaStreamTrackProcessor !== "undefined") {
      const { readable } = new MediaStreamTrackProcessor({ track });
      this.socket.tell({ type: "camera", readable }, [readable]);
      return;
    }
    if (caps.processor) {
      this.#sayTurn();
      const clone = track.clone();
      try {
        this.socket.tell({ type: "camera", track: clone }, [clone]);
        return;
      } catch {
        clone.stop();
      }
    }
    mine.close = this.#handFrames(mine.stream);
    this.socket.tell({ type: "camera" });
  }

  // A mobile WebKit whose frames do not say which way is up gives them as the sensor has them, which is
  // upright with the device on its side: the window's orientation says how far they are from it.
  #sayTurn() {
    if ("rotation" in VideoFrame.prototype || typeof window.orientation !== "number") return;
    const degrees = () => (((window.orientation + 90) % 360) + 360) % 360;
    const tell = () => this.socket.tell({ type: "turn", degrees: degrees() });
    window.addEventListener("orientationchange", tell);
    this.camera.close = () => window.removeEventListener("orientationchange", tell);
    tell();
  }

  #handFrames(stream) {
    // One that is not in the page, or not shown, may stop.
    const video = this.#video(stream);
    video.className = "camera-source";
    document.body.append(video);
    this.waiting = 0;
    let closed = false;
    const next = () => (video.requestVideoFrameCallback ? video.requestVideoFrameCallback(each) : requestAnimationFrame(each));
    const each = (_, about) => {
      if (closed) return;
      if (this.waiting < 2 && video.readyState >= 2) {
        const frame = new VideoFrame(video, { timestamp: Math.round((about?.mediaTime ?? performance.now() / 1000) * 1e6) });
        this.waiting++;
        this.socket.tell({ type: "frame", frame }, [frame]);
      }
      next();
    };
    next();
    return () => {
      closed = true;
      video.srcObject = null;
      video.remove();
    };
  }

  async #sendMic(track, stream) {
    // iOS captures sound only in a session of this kind.
    if (navigator.audioSession) navigator.audioSession.type = "play-and-record";
    if (typeof MediaStreamTrackProcessor !== "undefined") {
      const { readable } = new MediaStreamTrackProcessor({ track });
      this.socket.tell({ type: "mic", readable }, [readable]);
      return;
    }
    const ctx = new AudioContext();
    const mine = this.mic;
    mine.close = () => ctx.close().catch(() => {});
    await ctx.audioWorklet.addModule("audio-worklet.js");
    if (this.mic !== mine) return;
    const node = new AudioWorkletNode(ctx, "emuforge-mic", { numberOfOutputs: 0 });
    const line = new MessageChannel();
    node.port.postMessage({ port: line.port1 }, [line.port1]);
    ctx.createMediaStreamSource(stream).connect(node);
    this.socket.tell({ type: "mic", port: line.port2, rate: ctx.sampleRate }, [line.port2]);
  }

  // The microphones and cameras of this device, with the chosen ones, for the bar. Browsers name them only
  // to a page that may use them, so it is asked for them first.
  async devices() {
    const all = async () => (await navigator.mediaDevices?.enumerateDevices?.()) || [];
    let found = await all().catch(() => []);
    const nameless = (kind) => found.some((d) => d.kind === kind) && !found.some((d) => d.kind === kind && d.label);
    const [audio, video] = [nameless("audioinput"), nameless("videoinput")];
    if (audio || video) {
      try {
        const stream = await navigator.mediaDevices.getUserMedia({ audio, video });
        for (const track of stream.getTracks()) track.stop();
      } catch (e) {
        this.say(refusal(video ? "camera" : "mic", e));
      }
      found = await all().catch(() => []);
    }
    const those = (kind, word) =>
      found
        .filter((d) => d.kind === kind && d.deviceId && !["default", "communications"].includes(d.deviceId))
        .map((d, n) => ({ id: d.deviceId, name: d.label || `${word} ${n + 1}` }));
    return {
      mics: those("audioinput", "Microphone"),
      mic: preferred("mic"),
      cams: those("videoinput", "Camera"),
      cam: preferred("camera"),
    };
  }

  // A device was chosen: kept for the next time, and used at once where the last one was on.
  choose(what, id) {
    prefer(what, id);
    if (this[what]) this.set(what, true);
  }

  // --- The others. ---

  // The room as it is now, and who this person is in it.
  heard(room, you) {
    if (this.stopped) return;
    this.you = you;
    const members = new Map(room.members.map((m) => [m.id, m]));
    for (const id of this.members) if (!members.has(id)) this.#forget(id);
    // Who comes now waits for a key frame, so the next one is.
    if (this.camera && [...members.keys()].some((id) => !this.members.has(id))) this.socket.tell({ type: "key" });
    this.members = new Set(members.keys());
    for (const [id, m] of members) {
      if (id === you) continue;
      if (m.camera && !this.views.has(id)) this.#watch(id);
      else if (!m.camera && this.views.has(id)) {
        this.socket.tell({ type: "unsink", id });
        this.#unview(id);
      }
      if (m.mic && !this.players.has(id)) this.#listen(id);
      else if (!m.mic && this.players.has(id)) this.#hush(id);
    }
    // The bar closes a tile whose camera the room did not have yet when it was opened.
    for (const [id, view] of this.views) if (view.seen) this.live(id, true);
  }

  // Someone's camera or voice off or on again, for this person only: nothing of it is decoded.
  hide(id, off) {
    if (off) this.hidden.add(id);
    else this.hidden.delete(id);
    this.socket.tell({ type: "hide", id, off });
    const view = this.views.get(id);
    if (!view) return;
    view.seen = false;
    this.live(id, false);
  }

  mute(id, off) {
    this.socket.tell({ type: "mute", id, off });
  }

  #forget(id) {
    this.#hush(id);
    this.#unview(id);
    this.#speaks(id, false);
    this.hidden.delete(id);
    this.socket.tell({ type: "forget", id });
  }

  #watch(id) {
    if (typeof MediaStreamTrackGenerator !== "undefined") {
      const track = new MediaStreamTrackGenerator({ kind: "video" });
      const video = this.#video(new MediaStream([track]));
      this.#view(id, video, () => {
        video.srcObject = null;
        track.stop();
      });
      this.socket.tell({ type: "sink", id, writable: track.writable }, [track.writable]);
      return;
    }
    const canvas = document.createElement("canvas");
    this.#view(id, canvas, () => {});
    const offscreen = canvas.transferControlToOffscreen();
    this.socket.tell({ type: "sink", id, canvas: offscreen }, [offscreen]);
  }

  // The context for the voices. Each one that runs costs as much as a voice does, so it is the game's
  // while that has one at the voices' rate, and their own otherwise.
  #context() {
    const game = this.game();
    const shared = game?.audioWorklet && game.state !== "closed" && game.sampleRate === 48000 ? game : null;
    if (shared ? this.voices !== shared : !this.voices || this.voices !== this.own) {
      this.#leaveContext();
      this.voices = shared || (this.own = new AudioContext({ sampleRate: 48000 }));
      this.ready = this.voices.audioWorklet.addModule("audio-worklet.js");
    }
    return this.voices;
  }

  #leaveContext() {
    if (this.own) this.own.close().catch(() => {});
    this.own = this.voices = null;
  }

  // The game's sound began or ended: the voices move to where they are played now.
  soundChanged() {
    if (this.stopped) return;
    const heard = [...this.players.keys()];
    for (const id of heard) this.#hush(id);
    for (const id of heard) this.#listen(id);
  }

  async #listen(id) {
    const mine = {};
    this.players.set(id, mine);
    try {
      const ctx = this.#context();
      await this.ready;
      this.wake();
      if (this.players.get(id) !== mine || this.voices !== ctx) return;
      const node = new AudioWorkletNode(ctx, "emuforge-stream-audio", { outputChannelCount: [1], processorOptions: { channels: 1 } });
      // Past the game's volume (`gainNode` in app.js), on purpose: people turn the game down, or off, to
      // hear each other.
      node.connect(ctx.destination);
      const line = new MessageChannel();
      node.port.postMessage({ type: "pcmPort", port: line.port1 }, [line.port1]);
      mine.node = node;
      this.socket.tell({ type: "voice", id, port: line.port2 }, [line.port2]);
    } catch (e) {
      console.warn("emuserver: a voice is not played:", e);
    }
  }

  #hush(id) {
    const player = this.players.get(id);
    if (!player) return;
    this.players.delete(id);
    this.socket.tell({ type: "voice-stop", id });
    player.node?.disconnect();
    // It is not run any more, and let go of.
    player.node?.port.postMessage({ type: "end" });
    if (!this.players.size) this.#leaveContext();
  }

  // --- Where the cameras are shown. ---

  #video(stream) {
    const video = document.createElement("video");
    Object.assign(video, { muted: true, autoplay: true, playsInline: true, disableRemotePlayback: true, srcObject: stream });
    video.play().catch(() => {});
    return video;
  }

  #view(id, el, close) {
    this.#unview(id);
    const box = document.createElement("div");
    box.append(el);
    this.cameras.append(box);
    const view = { box, el, close, seen: false, at: "" };
    this.views.set(id, view);
    return view;
  }

  #unview(id) {
    const view = this.views.get(id);
    if (!view) return;
    this.views.delete(id);
    view.close();
    view.box.remove();
    if (view.seen) this.live(id, false);
  }

  #seen(id) {
    const view = this.views.get(id);
    if (!view || view.seen || this.hidden.has(id)) return;
    view.seen = true;
    this.live(id, true);
  }

  // Puts each camera where the bar left its tile open: `[{ member, rect, shown }]`, in the window's pixels.
  place(tiles, dpr) {
    const by = new Map(tiles.map((t) => [t.member, t]));
    for (const [id, view] of this.views) {
      const tile = by.get(id);
      const at = tile ? JSON.stringify([tile, dpr]) : "";
      if (at === view.at) continue;
      view.at = at;
      view.box.style.display = tile ? "block" : "none";
      view.place = tile?.rect.map((v) => v / dpr);
      if (!tile) continue;
      const [[x, y, w, h], [sx, sy, sw, sh]] = [tile.rect, tile.shown].map((r) => r.map((v) => v / dpr));
      Object.assign(view.box.style, { left: `${sx}px`, top: `${sy}px`, width: `${sw}px`, height: `${sh}px` });
      Object.assign(view.el.style, { left: `${x - sx}px`, top: `${y - sy}px`, width: `${w}px`, height: `${h}px` });
    }
  }

  #speaks(id, on) {
    if (this.speaks.has(id) === on) return;
    if (on) this.speaks.add(id);
    else this.speaks.delete(id);
    this.speaking(id, on);
  }

  #fromWorker(msg) {
    if (this.stopped) return;
    if (msg.type === "speaking") {
      const id = msg.id || this.you;
      if (!msg.on || this.members.has(id)) this.#speaks(id, msg.on);
    } else if (msg.type === "seen") this.#seen(msg.id);
    else if (msg.type === "frame-done") this.waiting = Math.max(0, this.waiting - 1);
    else if (msg.type === "failed") {
      if (!this[msg.what]) return;
      this.say(msg.why);
      this.set(msg.what, false);
    }
  }

  // For tests: what is on and what is shown.
  inspect() {
    return {
      camera: Boolean(this.camera),
      mic: Boolean(this.mic),
      seen: [...this.views].filter(([, v]) => v.seen).map(([id]) => id),
      places: Object.fromEntries([...this.views].filter(([, v]) => v.place).map(([id, v]) => [id, v.place])),
      pictures: Object.fromEntries([...this.views].map(([id, v]) => [id, v.el.getVideoPlaybackQuality?.().totalVideoFrames])),
      speaking: [...this.speaks],
      voices: [...this.players].filter(([, { node }]) => node).map(([id]) => id),
      shared: Boolean(this.voices && this.voices !== this.own),
      tracks: [this.camera, this.mic].flatMap((d) => d?.stream.getTracks().map((t) => [t.kind, t.getSettings().deviceId]) || []),
    };
  }

  // The room is over: every device and everyone's media is let go of.
  stop() {
    if (this.stopped) return;
    this.asked.camera++;
    this.asked.mic++;
    const on = this.camera || this.mic;
    this.#stop("camera");
    this.#stop("mic");
    if (on) this.#tellState();
    for (const id of this.members) this.#forget(id);
    this.stopped = true;
    for (const type of ["pointerdown", "keydown"]) window.removeEventListener(type, this.wake, true);
  }
}
