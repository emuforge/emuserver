// StreamWorker: a game that runs on the server, in place of a core's worker (`core-worker.js`), with the
// same `postMessage`/`onmessage` contract. `stream-worker.js` has the sockets and the browser's decoders and
// runs forge-stream, the app's own code for it; the pictures go to the page's game picture (`onFrame`) and
// the sound to its player (`onSound`), as a local game's do.

// forge-stream's module, which the worker loads.
const MODULE = "forge_stream.wasm";

// The stream's own settings, which start it again: the session applies them, and a launch passes them.
const RESTARTS = new Set([
  "stream_encoder",
  "stream_fullcolor",
  "stream_rate_control",
  "stream_crf",
  "stream_paint_over",
  "stream_turbo",
  "stream_use_cpu",
  "stream_cpu_threads",
]);

function parseBool(v) {
  if (typeof v === "boolean") return v;
  const s = String(v ?? "").trim().toLowerCase();
  return s === "1" || s === "on" || s === "true" || s === "yes";
}

export class StreamWorker {
  // `paths` are the addresses of the stream's socket and the game's, under the page.
  // `alone()` says whether nobody else is with the player: only then does the menu hold the game.
  constructor(stream, { paths, onStatus, onStats, onFrame, onSound, onVolume, onTransport, alone = () => true, invite = null, isHost = true, transport = "websockets" }) {
    this.alone = alone;
    this.stream = stream;
    this.paths = paths;
    this.onStatus = onStatus;
    this.onStats = onStats;
    this.onFrame = onFrame;
    this.onSound = onSound;
    this.onVolume = onVolume;
    this.onTransport = onTransport;
    this.invite = invite;
    this.isHost = isHost;
    this.requestedTransport = transport === "webtransport" ? "webtransport" : "websockets";
    this.transport = this.requestedTransport;
    this.onmessage = null;
    this.closed = false;
    this.nextRpcId = 1;
    this.pendingRpc = new Map();
    this.readyPayload = null;
    this.antiAliasing = false;
    this.lastShape = {
      width: stream.width || 640,
      height: stream.height || 480,
      baseWidth: stream.width || 640,
      baseHeight: stream.height || 480,
      shape: 4 / 3,
    };
    this.frames = 0;
    this.statsActive = false;
    this.worker = new Worker(new URL("./stream-worker.js", import.meta.url));
    this.worker.onmessage = (ev) => this.#fromWorker(ev.data);
    this.worker.postMessage({
      type: "connect",
      wasm: new URL(MODULE, document.baseURI).href,
      media: this.#wsUrl(paths.media),
      wtOffer: paths.wtOffer ? this.#httpUrl(paths.wtOffer) : null,
      wtLine: paths.wtLine ? this.#wsUrl(paths.wtLine) : null,
      transport: this.requestedTransport,
      game: this.#wsUrl(paths.game),
    });
  }

  // Gives the worker a line straight to the stream's sound player.
  soundPort(port) {
    this.worker.postMessage({ type: "pcmPort", port }, [port]);
  }

  #httpUrl(path) {
    const url = new URL(path, document.baseURI);
    if (this.invite) url.searchParams.set("invite", this.invite);
    return url.href;
  }

  #wsUrl(path) {
    const url = new URL(path, document.baseURI);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    if (this.invite) url.searchParams.set("invite", this.invite);
    return url.href;
  }

  #emit(data) {
    if (!this.closed && typeof this.onmessage === "function") this.onmessage({ data });
  }

  #fromWorker(msg) {
    if (this.closed) {
      msg.frame?.close();
      return;
    }
    if (msg.type === "video") {
      this.frames++;
      this.onFrame?.(msg.frame);
    } else if (msg.type === "counts") {
      this.#figures(msg.counts);
      this.counts = msg.counts;
    } else if (msg.type === "stuck") {
      this.stuck = msg.format;
      this.onStuck?.();
    } else if (msg.type === "transport") {
      this.transport = msg.transport;
      this.onTransport?.(msg.transport);
    } else if (msg.type === "sound") {
      this.onSound?.(msg.pcm);
    } else if (msg.type === "game") {
      let parsed;
      try {
        parsed = JSON.parse(msg.text);
      } catch {
        return;
      }
      this.#fromGame(parsed);
    } else if (msg.type === "closed") {
      this.#emit({ type: "error", message: msg.reason || "Stream session ended" });
    }
  }

  #status(msg) {
    this.lastShape = {
      width: msg.width || this.lastShape.width,
      height: msg.height || this.lastShape.height,
      baseWidth: msg.base_width || msg.width || this.lastShape.baseWidth,
      baseHeight: msg.base_height || msg.height || this.lastShape.baseHeight,
      shape: msg.shape || this.lastShape.shape,
      note: msg.note || this.lastShape.note || "",
      square: msg.square || this.lastShape.square,
      controller: msg.controller ?? this.lastShape.controller ?? null,
    };
    this.onStatus?.({
      ...this.lastShape,
      encoder: msg.encoder || this.stream.encoder,
      hardware: msg.hardware ?? this.stream.hardware,
      zero_copy: Boolean(msg.zero_copy),
    });
  }

  #fromGame(msg) {
    if (msg.type === "hello") {
      this.#status(msg);
      this.readyPayload = { type: "ready", info: msg.info || {}, fps: msg.info?.frame_rate || 60, soundRate: 48000 };
      if (this._view) this.#send(this._view);
      this.#emit({ type: "hello", hello: msg.hello });
    } else if (msg.type === "shape") {
      this.#status(msg);
    } else if (msg.type === "stats") {
      this.server = msg;
    } else if (msg.type === "pong") {
      this.rtt = performance.now() - msg.at;
    } else if (msg.type === "rumble") {
      this.#applyRumble(msg.player | 0, msg.low || 0, msg.high || 0);
    } else if (msg.type === "control_reply") {
      const resolve = this.pendingRpc.get(msg.id);
      if (resolve) {
        this.pendingRpc.delete(msg.id);
        resolve(msg.reply);
      }
    } else if (msg.type === "ended") {
      this.#emit({ type: "error", message: msg.reason || "Stream session ended" });
    }
  }

  // Tells the session the game's rectangle on this screen, in device pixels, so `Auto` stream scaling
  // draws the game at that size. Bursts while a window is dragged are folded into one message.
  setView(width, height, pixelRatio) {
    const w = Math.round(width);
    const h = Math.round(height);
    if (!(w > 0 && h > 0)) return;
    const key = `${w}x${h}@${pixelRatio}`;
    if (key === this._viewKey) return;
    this._viewKey = key;
    clearTimeout(this._viewTimer);
    this._view = { type: "view", width: w, height: h, pixel_ratio: pixelRatio || 1 };
    this._viewTimer = setTimeout(() => this.#send(this._view), this._viewSent ? 250 : 0);
    this._viewSent = true;
  }

  // The picture is drawn by the page's own game picture, so there is nothing to place.
  setViewportRect() {}

  getVideoElement() {
    return null;
  }

  setStatsActive(active) {
    this.statsActive = Boolean(active);
    this.#send({ type: "stats", on: this.statsActive });
  }

  // Once a second: what the server says of the stream, and what this page measured of it.
  #figures(counts) {
    if (!this.statsActive) return;
    const before = this.counts;
    const now = performance.now();
    const seconds = this.countedAt ? (now - this.countedAt) / 1000 : 1;
    this.countedAt = now;
    const shown = before ? (counts.decoded - before.decoded) / seconds : 0;
    const mbps = before ? ((counts.bytes - before.bytes) * 8) / seconds / 1e6 : null;
    this.#send({ type: "ping", at: now });
    this.onStats?.({
      codec: counts.codec,
      transport: this.transport,
      clientFps: Math.round(shown),
      latest: {
        ...(this.server || {}),
        video_mbps: mbps ?? this.server?.video_mbps,
        rtt_ms: this.rtt ?? null,
        decode_ms: counts.decodeMs,
      },
    });
  }

  // The initial `stream_*` settings that the menu resolved. Those that start the stream again were
  // given to the session when it started.
  applyInitialStreamSettings(map) {
    if (!map || typeof map !== "object") return;
    for (const [id, value] of Object.entries(map)) if (!RESTARTS.has(id)) this.applyStreamSetting(id, value);
  }

  // One `stream_*` setting from the menu's Streaming page.
  applyStreamSetting(id, value) {
    if (id === "stream_volume") {
      this.volume = Math.max(0, Math.min(100, Number(value) || 0)) / 100;
      this.onVolume?.(this.volume);
    } else if (id === "stream_transport") {
      const want = String(value || "").toLowerCase() === "webtransport" ? "webtransport" : "websockets";
      if (want !== this.requestedTransport) {
        this.requestedTransport = want;
        this.worker.postMessage({ type: "switch_transport", transport: want });
      }
    }
    else if (id === "stream_stats_overlay") this.setStatsActive(value !== "Off");
    else if (id === "stream_antialiasing") this.antiAliasing = parseBool(value);
    else if (id === "stream_scale") this.#send({ type: "scale", value: String(value || "Auto") });
    else if (id === "stream_bitrate") this.#send({ type: "bitrate", value: String(value || "Auto") });
    else if (RESTARTS.has(id)) this.#send({ type: "stream", id, value: String(value) });
  }

  #applyRumble(player, low, high) {
    const pads = [...(navigator.getGamepads?.() || [])].filter((p) => p?.connected);
    const act = pads[player]?.vibrationActuator;
    if (!act?.playEffect) return;
    const weak = Math.max(0, Math.min(1, Number(high) || 0));
    const strong = Math.max(0, Math.min(1, Number(low) || 0));
    act
      .playEffect("dual-rumble", {
        startDelay: 0,
        duration: weak > 0 || strong > 0 ? 180 : 0,
        weakMagnitude: weak,
        strongMagnitude: strong,
      })
      .catch(() => {});
  }

  #send(message) {
    if (!this.closed) this.worker.postMessage({ type: "game", message });
  }

  #control(call) {
    const id = this.nextRpcId++;
    return new Promise((resolve) => {
      this.pendingRpc.set(id, resolve);
      this.#send({ type: "control", id, call });
      setTimeout(() => {
        if (this.pendingRpc.delete(id)) resolve({ error: { text: "timeout" } });
      }, 5000);
    });
  }

  postMessage(msg) {
    if (this.closed || !msg) return;
    switch (msg.type) {
      case "start": {
        const entries = Object.entries(msg.coreSettings || {});
        (async () => {
          for (const [setting, value] of entries) await this.#control({ call: "set", setting, value });
        })()
          .catch(() => {})
          .finally(() => this.readyPayload && this.#emit(this.readyPayload));
        break;
      }
      case "input":
        this.worker.postMessage({
          type: "input",
          player: msg.player | 0,
          buttons: msg.buttons >>> 0,
          axes: msg.axes || [0, 0, 0, 0],
          triggers: msg.triggers || [0, 0],
        });
        break;
      case "pointer": {
        const onScreen = Array.isArray(msg.dot);
        this.#send({
          type: "pointer",
          x: onScreen ? msg.dot[0] | 0 : 0,
          y: onScreen ? msg.dot[1] | 0 : 0,
          left: Boolean(msg.buttons?.[0]),
          right: Boolean(msg.buttons?.[1]),
          on_screen: onScreen,
        });
        break;
      }
      case "pause":
        if (!this.isHost) break;
        if (msg.paused && !this.alone()) break;
        if (msg.paused) this.held = true;
        else if (!this.held) break;
        else this.held = false;
        this.#control({ call: msg.paused ? "pause" : "resume" });
        break;
      case "reset":
        if (this.isHost) this.#control({ call: "reset", hard: Boolean(msg.hard) });
        break;
      case "set_setting":
        if (!this.isHost) break;
        this.#control({ call: "set", setting: msg.setting, value: msg.value }).then((reply) => {
          if (reply?.error?.text) this.#emit({ type: "toast", text: reply.error.text });
        });
        break;
      case "request_battery_save":
        if (!this.isHost || !this.paths.save) break;
        fetch(this.paths.save, { method: "POST", credentials: "same-origin" })
          .then((r) => r.ok && this.#emit({ type: "toast", text: "Saved to server" }))
          .catch(() => {});
        break;
      case "save_state":
      case "load_state": {
        if (!this.isHost) break;
        const slot = Number(String(msg.note || "").match(/slot-(\d+)/)?.[1] || 0);
        const call = msg.type === "save_state" ? "save_state" : "load_state";
        this.#control({ call, slot }).then((reply) => {
          if (reply?.error?.text) this.#emit({ type: "toast", text: reply.error.text });
          else this.#emit({ type: "toast", text: call === "save_state" ? `Saved slot ${slot} on server` : `Loaded slot ${slot}` });
        });
        break;
      }
      case "stop":
        this.terminate();
        break;
      default:
        break;
    }
  }

  // Lets go of this game without ending it, for the room's next one.
  detach() {
    if (this.closed) return;
    this.closed = true;
    this.worker.postMessage({ type: "stop" });
    setTimeout(() => this.worker.terminate(), 500);
  }

  // Leaves the game. A host's leaving ends it (`paths.end`); a guest's leaves it running for the others.
  terminate() {
    if (this.closed) return;
    if (this.isHost) {
      this.#send({ type: "quit" });
      if (this.paths.end) fetch(this.paths.end, { method: "DELETE", credentials: "same-origin" }).catch(() => {});
    }
    this.closed = true;
    this.worker.postMessage({ type: "stop" });
    setTimeout(() => this.worker.terminate(), 500);
  }
}
