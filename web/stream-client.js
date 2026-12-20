// StreamWorker: drop-in adapter matching `core-worker.js`'s `postMessage`/`onmessage` contract
// for server-side streamed games.
//
// Socket 1 (video, Opus audio, limited Selkies sidebar): stock `selkies-dashboard` +
// `selkies-web-core` mounted in `#stream-frame` at `api/streams/<id>/view/`.
// Socket 2 (canonical `forge_app::Input`, pointer, rumble, `Control` RPC): `api/streams/<id>/game`.

export class StreamWorker {
  constructor(stream, { frameEl, onStatus, onKeyBridge, invite = null, isHost = true }) {
    this.stream = stream;
    this.frameEl = frameEl;
    this.onStatus = onStatus;
    this.onKeyBridge = onKeyBridge;
    this.invite = invite;
    this.isHost = isHost;
    this.onmessage = null;
    this.ws = null;
    this.closed = false;
    this.nextRpcId = 1;
    this.pendingRpc = new Map();
    this.readyPayload = null;
    this.lastShape = { width: stream.width || 640, height: stream.height || 480, shape: 4 / 3 };
    this._bridgeCleanup = null;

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

  #connect() {
    // Mount stock Selkies web client (video/audio + limited stream-tuning sidebar).
    this.frameEl.onload = () => this.#attachIframeBridge();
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
          shape: msg.shape || 4 / 3,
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
          encoder: msg.encoder || this.stream.encoder,
          hardware: Boolean(msg.hardware),
          zero_copy: Boolean(msg.zero_copy),
          shape: this.lastShape.shape,
        });
        this.#emit({ type: "hello", hello: msg.hello });
      } else if (msg.type === "shape") {
        this.lastShape = {
          width: msg.width || this.lastShape.width,
          height: msg.height || this.lastShape.height,
          shape: msg.shape || this.lastShape.shape,
        };
        this.onStatus?.({
          width: this.lastShape.width,
          height: this.lastShape.height,
          encoder: msg.encoder || this.stream.encoder,
          hardware: this.stream.hardware,
          zero_copy: Boolean(msg.zero_copy),
          shape: this.lastShape.shape,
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
        const tag = e.target?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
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
        // Apply any core settings the player customized in their profile before signaling ready.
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
    this._bridgeCleanup?.();
    this._bridgeCleanup = null;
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
