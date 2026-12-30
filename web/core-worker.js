// Web Worker running any of the 20 emuforge forge-wasm cores via emuforge-wasm.mjs.
import { loadCore, FileReader } from "./emuforge-wasm.mjs";

let session = null;
let core = null;
let timer = null;
let immediateChannel = null;
let immediatePending = false;
let running = false;
let paused = false;
let fastForward = false;
let frameMs = 1000 / 60;
let lastSaveAt = 0;
let lastControllerCheckAt = 0;
let lastController = null;

// What each player holds. A busy page can tell of a press and its end at once, and a game may look at
// the buttons only every second frame or so: a press lasts for this many frames at least.
const TAP = 3;
const held = new Map();
let frame = 0;

// The mouse, or a finger on the picture.
const pointer = { dot: null, buttons: [false, false], until: [0, 0] };

function holdTaps() {
  for (const [player, { buttons, axes, until }] of held) {
    let mask = buttons;
    for (const [bit, end] of until) {
      if (frame < end) mask |= bit;
      else until.delete(bit);
    }
    session.setInput(player, mask, axes);
  }
  const { dot, buttons, until } = pointer;
  session.setPointer(dot, buttons.map((down, i) => down || frame < until[i]));
  frame++;
}

// What a disc's core reads its files through.
function readerOf(source) {
  const streamed = Boolean(source.files?.some((f) => Boolean(f.url)));
  return new FileReader(
    source.files || [{ name: source.name, bytes: source.bytes }],
    streamed
      ? {
          onWaitStart: () => self.postMessage({ type: "disc_wait", waiting: true }),
          onWaitEnd: (ms) => self.postMessage({ type: "disc_wait", waiting: false, ms }),
        }
      : {},
  );
}

// A disc is opened from its files. Anything else is in memory whole.
function openSource(core, source, options) {
  if (source.files || source.isDisc) {
    if (core.readsFiles) return core.openFiles(readerOf(source), source.name, options);
    if (source.files) throw new Error("the server's core is too old to read this disc");
  }
  return core.open(source.bytes, options);
}

function stop() {
  held.clear();
  pictureOut = false;
  gpuPacketMode = false;
  gpuInFlight = 0;
  waitingGpuBackpressure = false;
  wakeLoop = null;
  running = false;
  paused = false;
  if (timer !== null) {
    clearTimeout(timer);
    timer = null;
  }
  immediatePending = false;
  if (immediateChannel) {
    immediateChannel.port1.onmessage = null;
    immediateChannel.port1.close();
    immediateChannel.port2.close();
    immediateChannel = null;
  }
  if (session) {
    try {
      const save = session.saveData();
      if (save && save.byteLength > 0) {
        const copy = save.slice();
        self.postMessage({ type: "save", kind: "battery", bytes: copy.buffer, note: "exit" }, [copy.buffer]);
      }
      session.close();
    } catch {
      // ignore close errors
    }
    session = null;
  }
}

// For CPU RGBA cores, the page is given the next picture once it showed the last one so a slower
// page drops frames instead of falling behind. For stateful GPU packet cores (PVR2, PS1G, N64R,
// DS3D), every stepped packet carries incremental VRAM/texture deltas and must never be dropped:
// instead we apply backpressure before stepping when packets are still queued on the main thread.
let pictureOut = false;
let gpuPacketMode = false;
let gpuInFlight = 0;
let waitingGpuBackpressure = false;
let wakeLoop = null;

function emitFrame(force = false) {
  const snd = session.sound();
  let pcm = null;
  if (!fastForward && snd && snd.frames > 0) pcm = new Int16Array(snd.pcm).slice().buffer;
  if (session.supportsGpuPackets) {
    const gp = session.gpuPacket();
    if (gp && gp.bytes && gp.bytes.byteLength > 0) {
      gpuInFlight++;
      const packet = gp.bytes.slice().buffer;
      const { format, width, height } = gp;
      self.postMessage(
        { type: "gpu_frame", format, width, height, aspect: session.aspect(), packet, pcm },
        pcm ? [packet, pcm] : [packet],
      );
      return;
    }
  }
  if (pictureOut && !force) {
    if (pcm) self.postMessage({ type: "sound", pcm }, [pcm]);
    return;
  }
  pictureOut = true;
  const pic = session.picture();
  const rgba = new Uint8Array(pic.rgba).slice().buffer;
  const { width, height } = pic;
  self.postMessage({ type: "frame", width, height, aspect: session.aspect(), rgba, pcm }, pcm ? [rgba, pcm] : [rgba]);
}

function stepLoop() {
  let nextAt = performance.now();
  if (!immediateChannel && typeof MessageChannel !== "undefined") {
    immediateChannel = new MessageChannel();
  }
  const schedule = (delay) => {
    if (delay <= 0 && immediateChannel) {
      if (!immediatePending) {
        immediatePending = true;
        immediateChannel.port2.postMessage(null);
      }
    } else {
      timer = setTimeout(tick, delay);
    }
  };
  const tick = () => {
    timer = null;
    immediatePending = false;
    waitingGpuBackpressure = false;
    if (!running || !session) return;
    if (paused) {
      timer = setTimeout(tick, 50);
      nextAt = performance.now();
      return;
    }
    if (gpuPacketMode && gpuInFlight >= 2) {
      waitingGpuBackpressure = true;
      timer = setTimeout(tick, 16);
      nextAt = performance.now();
      return;
    }
    try {
      const steps = fastForward ? 2 : 1;
      if (gpuPacketMode) {
        for (let i = 0; i < steps; i++) {
          holdTaps();
          session.step();
          emitFrame();
        }
      } else {
        for (let i = 0; i < steps; i++) {
          holdTaps();
          session.step();
        }
        emitFrame();
      }

      const now = performance.now();
      if (now - lastControllerCheckAt >= 1000) {
        lastControllerCheckAt = now;
        try {
          const info = session.call({ call: "info" }) || {};
          const ctrl = info.controller ?? null;
          if (ctrl !== lastController) {
            lastController = ctrl;
            self.postMessage({ type: "controller", controller: ctrl });
          }
        } catch {
          // ignore if core does not report controller dynamically
        }
      }
      if (now - lastSaveAt > 5000 && session.saveDataDirty()) {
        const save = session.saveData();
        if (save && save.byteLength > 0) {
          const copy = save.slice();
          self.postMessage({ type: "save", kind: "battery", bytes: copy.buffer, note: "auto" }, [copy.buffer]);
        }
        lastSaveAt = now;
      }

      nextAt += frameMs;
      const delay = Math.max(0, nextAt - performance.now());
      if (performance.now() - nextAt > frameMs * 4) {
        nextAt = performance.now();
      }
      schedule(delay);
    } catch (e) {
      running = false;
      self.postMessage({ type: "error", message: String(e.message || e) });
    }
  };
  if (immediateChannel) {
    immediateChannel.port1.onmessage = tick;
  }
  wakeLoop = () => {
    if (!running || !session || paused || !waitingGpuBackpressure) return;
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    schedule(0);
  };
  tick();
}

self.onmessage = async (ev) => {
  const msg = ev.data;
  if (msg.type === "load") {
    stop();
    try {
      core = await loadCore(msg.coreBytes);
      self.postMessage({ type: "hello", hello: core.hello });
    } catch (e) {
      self.postMessage({ type: "error", message: String(e.message || e) });
    }
  } else if (msg.type === "start") {
    try {
      const localSec = Math.floor(Date.now() / 1000) - new Date().getTimezoneOffset() * 60;
      core.setTime(localSec);
      session = openSource(core, msg.source, {
        name: msg.name || "game",
        files: msg.files,
        settings: msg.coreSettings,
        gpuFormats: Array.isArray(msg.gpuFormats) ? msg.gpuFormats : undefined,
      });
      session.plug(1);
      if (msg.saveBytes && msg.saveBytes.byteLength > 0) {
        try {
          session.loadSaveData(msg.saveBytes);
        } catch {
          // ignore mismatched save size
        }
      }
      const fps = session.frameRate() || 60;
      frameMs = 1000 / fps;
      const snd = session.sound();
      gpuPacketMode = Boolean(session.supportsGpuPackets && Array.isArray(msg.gpuFormats) && msg.gpuFormats.length > 0);
      gpuInFlight = 0;
      waitingGpuBackpressure = false;
      running = true;
      paused = false;
      fastForward = false;
      lastSaveAt = performance.now();
      lastControllerCheckAt = lastSaveAt;
      const info = session.call({ call: "info" }) || {};
      lastController = info.controller ?? null;
      self.postMessage({
        type: "ready",
        info,
        fps,
        soundRate: snd ? snd.rate : 48000,
      });
      stepLoop();
    } catch (e) {
      self.postMessage({ type: "error", message: String(e.message || e) });
    }
  } else if (msg.type === "input") {
    if (session) {
      const player = msg.player || 0;
      if (!held.has(player) && player > 0) session.plug((1 << (player + 1)) - 1);
      const before = held.get(player) || { buttons: 0, axes: [0, 0, 0, 0], until: new Map() };
      if (msg.triggers) session.setTriggers(player, msg.triggers);
      const buttons = msg.buttons || 0;
      for (let bits = buttons & ~before.buttons; bits; bits &= bits - 1) before.until.set(bits & -bits, frame + TAP);
      held.set(player, { ...before, buttons, axes: msg.axes || [0, 0, 0, 0] });
    }
  } else if (msg.type === "shown") {
    pictureOut = false;
    if (gpuInFlight > 0) gpuInFlight--;
    if (gpuPacketMode && gpuInFlight < 2 && waitingGpuBackpressure && wakeLoop) {
      wakeLoop();
    }
  } else if (msg.type === "gpu_feedback") {
    if (session && msg.format && msg.bytes && typeof session.gpuFeedback === "function") {
      try {
        session.gpuFeedback(msg.format, new Uint8Array(msg.bytes));
      } catch {
        // ignore stale feedback packets after reset or close
      }
    }
  } else if (msg.type === "pointer") {
    if (session) {
      pointer.dot = msg.dot;
      const buttons = msg.buttons || [false, false];
      // However short a click was, the game sees it for a few frames.
      buttons.forEach((down, i) => {
        if (down && !pointer.buttons[i]) pointer.until[i] = frame + TAP;
      });
      pointer.buttons = buttons;
    }
  } else if (msg.type === "pause") {
    paused = Boolean(msg.paused);
  } else if (msg.type === "fast_forward") {
    fastForward = Boolean(msg.on);
  } else if (msg.type === "request_battery_save") {
    if (session) {
      const save = session.saveData();
      if (save && save.byteLength > 0) {
        const copy = save.slice();
        self.postMessage({ type: "save", kind: "battery", bytes: copy.buffer, note: msg.note || "manual" }, [copy.buffer]);
      } else {
        self.postMessage({ type: "toast", text: "No battery RAM for this game" });
      }
    }
  } else if (msg.type === "export_save") {
    const save = session?.saveData();
    if (save?.byteLength) {
      const copy = save.slice();
      self.postMessage({ type: "export", bytes: copy.buffer }, [copy.buffer]);
    }
  } else if (msg.type === "save_state") {
    if (session) {
      try {
        const state = session.saveState();
        if (state && state.byteLength > 0) {
          const copy = state.slice();
          self.postMessage({ type: "save", kind: "state", bytes: copy.buffer, note: msg.note || "" }, [copy.buffer]);
        } else {
          self.postMessage({ type: "state_save_error", error: "Save state is empty or unsupported by this core" });
        }
      } catch (e) {
        self.postMessage({ type: "state_save_error", error: String(e.message || e) });
      }
    } else {
      self.postMessage({ type: "state_save_error", error: "No active game session" });
    }
  } else if (msg.type === "load_state") {
    if (session && msg.bytes) {
      try {
        session.loadState(msg.bytes);
        emitFrame(true);
        self.postMessage({ type: "state_loaded", ok: true });
      } catch (e) {
        self.postMessage({ type: "state_loaded", ok: false, error: String(e.message || e) });
      }
    } else {
      self.postMessage({ type: "state_loaded", ok: false, error: "No active game session" });
    }
  } else if (msg.type === "insert_disc") {
    if (session) {
      try {
        const { source } = msg;
        if (session.readsFiles) session.insertDiscFiles(readerOf(source), source.name);
        else if (source.bytes) session.insertDisc(source.bytes);
        else throw new Error("the server's core is too old to read this disc");
        self.postMessage({ type: "disc" });
      } catch (e) {
        self.postMessage({ type: "disc", error: String(e.message || e) });
      }
    }
  } else if (msg.type === "set_setting") {
    if (session) {
      try {
        session.call({ call: "set", setting: msg.setting, value: msg.value });
      } catch (e) {
        self.postMessage({ type: "toast", text: `Setting failed: ${e.message || e}` });
      }
    }
  } else if (msg.type === "reset") {
    if (session) {
      try {
        session.call({ call: "reset", hard: Boolean(msg.hard) });
      } catch (e) {
        self.postMessage({ type: "toast", text: `Not reset: ${e.message || e}` });
      }
    }
  } else if (msg.type === "stop") {
    stop();
  }
};
