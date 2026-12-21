// StreamWorker: drop-in adapter matching `core-worker.js`'s `postMessage`/`onmessage` contract
// for server-side streamed games driven by headless `selkies-web-core` over its `window.postMessage`
// API bus (no Selkies dashboard/sidebar).
//
// Socket 1 (video + Opus audio): pure `selkies-web-core` mounted in `#stream-frame` at
//   `api/streams/<id>/view/`. Controlled exclusively via `window.postMessage`.
// Socket 2 (canonical `forge_app::Input`, pointer, rumble, `Control` RPC):
//   `api/streams/<id>/game`.

const ENCODER_WIRE = {
  "H.264": "h264enc",
  "H.265": "h265enc",
  "VP9": "vp9enc",
  "AV1": "av1enc",
};

function parseBool(v) {
  if (typeof v === "boolean") return v;
  const s = String(v ?? "").trim().toLowerCase();
  return s === "1" || s === "on" || s === "true" || s === "yes";
}

function parseAudioBps(v) {
  const n = parseInt(String(v ?? "").trim(), 10);
  if (!Number.isFinite(n) || n <= 0) return null;
  return n < 2000 ? n * 1000 : n;
}

export class StreamWorker {
  constructor(stream, { frameEl, onStatus, onStats, onKeyBridge, invite = null, isHost = true }) {
    this.stream = stream;
    this.frameEl = frameEl;
    this.onStatus = onStatus;
    this.onStats = onStats;
    this.onKeyBridge = onKeyBridge;
    this.invite = invite;
    this.isHost = isHost;
    this.onmessage = null;
    this.ws = null;
    this.closed = false;
    this.nextRpcId = 1;
    this.pendingRpc = new Map();
    this.readyPayload = null;
    this.lastShape = {
      width: stream.width || 640,
      height: stream.height || 480,
      baseWidth: stream.width || 640,
      baseHeight: stream.height || 480,
      shape: 4 / 3,
    };
    this._bridgeCleanup = null;
    this._msgCleanup = null;
    this._statsTimer = null;
    this._statsKickTimer = null;
    this._statsActive = false;
    this._coreReady = false;
    this._pendingStreamSettings = {};
    this._pendingVolume = null;
    this._antiAliasing = false;
    this._viewportRect = null;

    this.#connect();
  }

  #wsUrl(path) {
    const base = new URL(path, document.baseURI);
    base.protocol = base.protocol === "https:" ? "wss:" : "ws:";
    if (this.invite) base.searchParams.set("invite", this.invite);
    return base.href;
  }

  #viewUrl() {
    const base = new URL(`api/streams/${encodeURIComponent(this.stream.id)}/view/`, document.baseURI);
    if (this.invite) base.searchParams.set("invite", this.invite);
    return base.href;
  }

  #emit(data) {
    if (!this.closed && typeof this.onmessage === "function") {
      this.onmessage({ data });
    }
  }

  #postCore(msg) {
    if (this.closed) return;
    try {
      this.frameEl?.contentWindow?.postMessage(msg, window.location.origin);
    } catch {}
  }

  #applyAntiAliasing(enabled) {
    this._antiAliasing = Boolean(enabled);
    if (this._coreReady) {
      this.#postCore({ type: "setAntiAliasing", value: this._antiAliasing });
    }
    try {
      const doc = this.frameEl?.contentDocument;
      if (!doc || !doc.head) return;
      let style = doc.getElementById("ef-aa-style");
      if (!style) {
        style = doc.createElement("style");
        style.id = "ef-aa-style";
        doc.head.appendChild(style);
      }
      style.textContent = this._antiAliasing
        ? "video, canvas { image-rendering: auto !important; }"
        : "video, canvas { image-rendering: pixelated !important; }";
    } catch {}
  }

  /**
   * Tell the session the game's rectangle on this screen, in device pixels, so `Auto` stream
   * scaling draws the game at that size. Repeats and bursts while a window is dragged are
   * folded into one message once the size has held for a moment.
   */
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

  setViewportRect(rect) {
    this._viewportRect = rect || null;
    this.#applyViewportRect();
  }

  #applyViewportRect() {
    const rect = this._viewportRect;
    if (!rect || rect.width <= 0 || rect.height <= 0) return;
    try {
      const doc = this.frameEl?.contentDocument;
      if (!doc || !doc.head) return;
      let style = doc.getElementById("ef-vp-style");
      if (!style) {
        style = doc.createElement("style");
        style.id = "ef-vp-style";
        doc.head.appendChild(style);
      }
      style.textContent = `
        html, body, #app, #video-container {
          margin: 0 !important; padding: 0 !important;
          width: 100vw !important; height: 100vh !important;
          overflow: hidden !important; background: #000 !important;
          position: relative !important;
        }
        video, canvas {
          position: fixed !important;
          left: ${rect.left.toFixed(2)}px !important;
          top: ${rect.top.toFixed(2)}px !important;
          width: ${rect.width.toFixed(2)}px !important;
          height: ${rect.height.toFixed(2)}px !important;
          max-width: none !important;
          max-height: none !important;
          transform: none !important;
          object-fit: fill !important;
        }
      `;
    } catch {}
  }

  #flushPendingCore() {
    if (!this._coreReady) return;
    if (this._pendingVolume !== null) {
      this.#postCore({ type: "setVolume", value: this._pendingVolume });
    }
    this.#applyAntiAliasing(this._antiAliasing);
    this.#applyViewportRect();
    if (Object.keys(this._pendingStreamSettings).length > 0) {
      this.#postCore({ type: "settings", settings: { ...this._pendingStreamSettings } });
      this._pendingStreamSettings = {};
    }
    this.#syncStatsSubscription();
  }

  #syncStatsSubscription() {
    if (!this._coreReady) return;
    this.#postCore({ type: "statsOpen", open: this._statsActive });
    if (this._statsActive) {
      if (!this._statsTimer) {
        this.#postCore({ type: "getStats" });
        this._statsKickTimer = setTimeout(() => {
          this._statsKickTimer = null;
          if (!this.closed && this._statsActive) {
            this.#postCore({ type: "getStats" });
          }
        }, 650);
        this._statsTimer = setInterval(() => {
          if (!this.closed && this._statsActive) {
            this.#postCore({ type: "getStats" });
          }
        }, 1000);
      }
    } else {
      if (this._statsKickTimer) {
        clearTimeout(this._statsKickTimer);
        this._statsKickTimer = null;
      }
      if (this._statsTimer) {
        clearInterval(this._statsTimer);
        this._statsTimer = null;
      }
    }
  }

  setStatsActive(active) {
    this._statsActive = Boolean(active);
    this.#syncStatsSubscription();
  }

  getVideoElement() {
    try {
      return this.frameEl?.contentDocument?.querySelector("video") || null;
    } catch {
      return null;
    }
  }

  /** Apply an initial resolved map of `stream_*` settings once `selkies-web-core` is up. */
  applyInitialStreamSettings(map) {
    if (!map || typeof map !== "object") return;
    if ("stream_volume" in map) {
      const pct = Math.max(0, Math.min(100, Number(map.stream_volume) || 0));
      this._pendingVolume = pct / 100;
    }
    if ("stream_stats_overlay" in map) {
      this._statsActive = map.stream_stats_overlay !== "Off";
    }
    if ("stream_scale" in map) {
      this.#send({ type: "scale", value: String(map.stream_scale || "Auto") });
    }
    this._antiAliasing = "stream_antialiasing" in map ? parseBool(map.stream_antialiasing) : false;
    this.#applyAntiAliasing(this._antiAliasing);
    this.#flushPendingCore();
  }

  /** Apply one live `stream_*` setting change from `InGame -> Streaming`. */
  applyStreamSetting(id, value) {
    if (id === "stream_volume") {
      const pct = Math.max(0, Math.min(100, Number(value) || 0));
      this._pendingVolume = pct / 100;
      this.#postCore({ type: "setVolume", value: this._pendingVolume });
      return;
    }
    if (id === "stream_stats_overlay") {
      this.setStatsActive(value !== "Off");
      return;
    }
    if (id === "stream_antialiasing") {
      this.#applyAntiAliasing(parseBool(value));
      return;
    }
    if (id === "stream_scale") {
      this.#send({ type: "scale", value: String(value || "Auto") });
      return;
    }
    if (id === "stream_bitrate") {
      // The session owns the bitrate: it works out `Auto` from the stream's size and hands
      // selkies either that or the fixed rate chosen here.
      this.#send({ type: "bitrate", value: String(value || "Auto") });
      return;
    }

    const patch = {};
    switch (id) {
      case "stream_encoder":
        patch.encoder = ENCODER_WIRE[value] || "h264enc";
        break;
      case "stream_fullcolor":
        patch.video_fullcolor = parseBool(value);
        break;
      case "stream_rate_control":
        patch.rate_control_mode = String(value).toLowerCase() === "crf" ? "crf" : "cbr";
        break;
      case "stream_crf": {
        const crf = parseInt(String(value), 10);
        if (Number.isFinite(crf)) patch.video_crf = Math.max(10, Math.min(51, crf));
        break;
      }
      case "stream_paint_over":
        patch.use_paint_over_quality = parseBool(value);
        break;
      case "stream_turbo":
        patch.video_streaming_mode = parseBool(value);
        break;
      case "stream_use_cpu":
        patch.use_cpu = parseBool(value);
        break;
      case "stream_cpu_threads":
        patch.cpu_encode_threading = parseBool(value);
        break;
      case "stream_audio_bitrate": {
        const bps = parseAudioBps(value);
        if (bps) patch.audio_bitrate = bps;
        break;
      }
      default:
        return;
    }
    if (Object.keys(patch).length === 0) return;
    if (this._coreReady) {
      this.#postCore({ type: "settings", settings: patch });
    } else {
      Object.assign(this._pendingStreamSettings, patch);
    }
  }

  #connect() {
    // Listen to `selkies-web-core` postMessage events (`stats`, `serverSettings`, `pipelineStatusUpdate`).
    const onMessage = (ev) => {
      if (this.closed || ev.origin !== window.location.origin) return;
      if (this.frameEl?.contentWindow && ev.source !== this.frameEl.contentWindow) return;
      const data = ev.data;
      if (!data || typeof data !== "object") return;
      if (data.type === "serverSettings" || data.type === "pipelineStatusUpdate") {
        if (!this._coreReady) {
          this._coreReady = true;
          this.#flushPendingCore();
        }
      } else if (data.type === "stats") {
        this.onStats?.(data.data, this.getVideoElement());
      }
    };
    window.addEventListener("message", onMessage);
    this._msgCleanup = () => window.removeEventListener("message", onMessage);

    // Mount headless `selkies-web-core` (video + Opus audio only, zero dashboard chrome).
    this.frameEl.onload = () => {
      this.#attachIframeBridge();
      this.#applyAntiAliasing(this._antiAliasing);
      this.#applyViewportRect();
      // Give selkies-web-core a moment to attach its WS/message listener if serverSettings hasn't fired yet.
      setTimeout(() => {
        if (!this.closed && !this._coreReady) {
          this._coreReady = true;
          this.#flushPendingCore();
        }
      }, 600);
    };
    this.frameEl.src = this.#viewUrl();
    this.frameEl.classList.remove("hidden");

    const ws = new WebSocket(this.#wsUrl(`api/streams/${encodeURIComponent(this.stream.id)}/game`));
    this.ws = ws;

    ws.onmessage = (ev) => {
      if (this.closed || typeof ev.data !== "string") return;
      let msg;
      try {
        msg = JSON.parse(ev.data);
      } catch {
        return;
      }
      if (msg.type === "hello") {
        this.lastShape = {
          width: msg.width || this.stream.width || 640,
          height: msg.height || this.stream.height || 480,
          baseWidth: msg.base_width || msg.width || this.stream.width || 640,
          baseHeight: msg.base_height || msg.height || this.stream.height || 480,
          shape: msg.shape || 4 / 3,
          note: msg.note || "",
        };
        this.readyPayload = {
          type: "ready",
          info: msg.info || {},
          fps: msg.info?.frame_rate || 60,
          soundRate: 48000,
        };
        this.onStatus?.({
          width: this.lastShape.width,
          height: this.lastShape.height,
          baseWidth: this.lastShape.baseWidth,
          baseHeight: this.lastShape.baseHeight,
          encoder: msg.encoder || this.stream.encoder,
          hardware: Boolean(msg.hardware),
          zero_copy: Boolean(msg.zero_copy),
          shape: this.lastShape.shape,
          note: this.lastShape.note,
        });
        if (this._view) this.#send(this._view);
        this.#emit({ type: "hello", hello: msg.hello });
      } else if (msg.type === "shape") {
        this.lastShape = {
          width: msg.width || this.lastShape.width,
          height: msg.height || this.lastShape.height,
          baseWidth: msg.base_width || msg.width || this.lastShape.baseWidth,
          baseHeight: msg.base_height || msg.height || this.lastShape.baseHeight,
          shape: msg.shape || this.lastShape.shape,
          note: msg.note || this.lastShape.note || "",
        };
        this.onStatus?.({
          width: this.lastShape.width,
          height: this.lastShape.height,
          baseWidth: this.lastShape.baseWidth,
          baseHeight: this.lastShape.baseHeight,
          encoder: msg.encoder || this.stream.encoder,
          hardware: this.stream.hardware,
          zero_copy: Boolean(msg.zero_copy),
          shape: this.lastShape.shape,
          note: this.lastShape.note,
        });
      } else if (msg.type === "rumble") {
        this.#applyRumble(msg.player | 0, msg.low || 0, msg.high || 0);
      } else if (msg.type === "control_reply") {
        const resolver = this.pendingRpc.get(msg.id);
        if (resolver) {
          this.pendingRpc.delete(msg.id);
          resolver(msg.reply);
        }
      } else if (msg.type === "ended") {
        this.#emit({ type: "error", message: msg.reason || "Stream session ended" });
      }
    };

    ws.onerror = () => {
      if (!this.closed) {
        this.#emit({ type: "error", message: "Lost connection to stream session" });
      }
    };

    ws.onclose = () => {
      if (!this.closed) {
        this.#emit({ type: "error", message: "Stream session closed" });
      }
    };
  }

  #attachIframeBridge() {
    this._bridgeCleanup?.();
    this._bridgeCleanup = null;
    try {
      const win = this.frameEl.contentWindow;
      if (!win) return;
      const forward = (kind) => (e) => {
        // Pure selkies-web-core has no editable UI forms (only its hidden #overlayInput IME sink),
        // so forward every key directly to emuserver and stop selkies-web-core from capturing it.
        e.preventDefault();
        e.stopImmediatePropagation();
        this.onKeyBridge?.(kind, e);
      };
      const onDown = forward("keydown");
      const onUp = forward("keyup");
      win.addEventListener("keydown", onDown, true);
      win.addEventListener("keyup", onUp, true);
      this._bridgeCleanup = () => {
        try {
          win.removeEventListener("keydown", onDown, true);
          win.removeEventListener("keyup", onUp, true);
        } catch {}
      };
    } catch {
      // Cross-origin fallback (not expected on same-origin emuserver).
    }
  }

  #applyRumble(player, low, high) {
    const pads = [...(navigator.getGamepads?.() || [])].filter((p) => p?.connected);
    const pad = pads[player];
    const act = pad?.vibrationActuator;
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

  #send(obj) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(obj));
    }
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
        const applyAll = async () => {
          for (const [setting, value] of entries) {
            await this.#control({ call: "set", setting, value });
          }
          if (this.readyPayload) this.#emit(this.readyPayload);
        };
        applyAll().catch(() => {
          if (this.readyPayload) this.#emit(this.readyPayload);
        });
        break;
      }
      case "input": {
        const buttons = (msg.buttons >>> 0) || 0;
        const axes = Array.isArray(msg.axes)
          ? [msg.axes[0] | 0, msg.axes[1] | 0, msg.axes[2] | 0, msg.axes[3] | 0]
          : [0, 0, 0, 0];
        const [lt = 0, rt = 0] = msg.triggers || [0, 0];
        const ltByte = Math.round(Math.max(0, Math.min(1, lt)) * 255);
        const rtByte = Math.round(Math.max(0, Math.min(1, rt)) * 255);
        // Core button bits 0..8 map 1:1 to analog pressure slots 0..8 (e.g. Xbox A/B/X/Y/Black/White/LT/RT).
        const pressure = [
          (buttons & (1 << 0)) ? 255 : 0,
          (buttons & (1 << 1)) ? 255 : 0,
          (buttons & (1 << 2)) ? 255 : 0,
          (buttons & (1 << 3)) ? 255 : 0,
          (buttons & (1 << 4)) ? 255 : 0,
          (buttons & (1 << 5)) ? 255 : 0,
          ltByte > 0 ? ltByte : ((buttons & (1 << 6)) ? 255 : 0),
          rtByte > 0 ? rtByte : ((buttons & (1 << 7)) ? 255 : 0),
        ];
        this.#send({
          type: "input",
          player: msg.player | 0,
          buttons,
          axes,
          pressure,
        });
        break;
      }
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
        this.#control({ call: msg.paused ? "pause" : "resume" });
        break;
      case "reset":
        this.#control({ call: "reset", hard: Boolean(msg.hard) });
        break;
      case "set_setting":
        this.#control({ call: "set", setting: msg.setting, value: msg.value }).then((reply) => {
          if (reply?.error?.text) this.#emit({ type: "toast", text: reply.error.text });
        });
        break;
      case "request_battery_save":
        fetch(`api/streams/${encodeURIComponent(this.stream.id)}/save`, {
          method: "POST",
          credentials: "same-origin",
        })
          .then((r) => {
            if (r.ok) this.#emit({ type: "toast", text: "Saved to server" });
          })
          .catch(() => {});
        break;
      case "save_state":
      case "load_state": {
        const slotMatch = String(msg.note || "").match(/slot-(\d+)/);
        const slot = slotMatch ? Number(slotMatch[1]) : 0;
        if (msg.type === "save_state") {
          this.#control({ call: "save_state", slot }).then((reply) => {
            if (reply?.error?.text) this.#emit({ type: "toast", text: reply.error.text });
            else this.#emit({ type: "toast", text: `Saved slot ${slot} on server` });
          });
        } else {
          this.#control({ call: "load_state", slot }).then((reply) => {
            if (reply?.error?.text) this.#emit({ type: "toast", text: reply.error.text });
            else this.#emit({ type: "toast", text: `Loaded slot ${slot}` });
          });
        }
        break;
      }
      case "stop":
        this.terminate();
        break;
      default:
        break;
    }
  }

  terminate() {
    if (this.closed) return;
    this.closed = true;
    if (this._statsKickTimer) {
      clearTimeout(this._statsKickTimer);
      this._statsKickTimer = null;
    }
    if (this._statsTimer) {
      clearInterval(this._statsTimer);
      this._statsTimer = null;
    }
    this._bridgeCleanup?.();
    this._bridgeCleanup = null;
    this._msgCleanup?.();
    this._msgCleanup = null;
    if (this.isHost) {
      this.#send({ type: "quit" });
      fetch(`api/streams/${encodeURIComponent(this.stream.id)}`, {
        method: "DELETE",
        credentials: "same-origin",
      }).catch(() => {});
    }
    try {
      this.ws?.close();
    } catch {}
    this.ws = null;
    this.frameEl.onload = null;
    this.frameEl.src = "about:blank";
    this.frameEl.classList.add("hidden");
  }
}
