// Web Worker running any of the 20 emuforge forge-wasm cores via emuforge-wasm.mjs.
import { loadCore, FileReader } from "/emuforge-wasm.mjs";

let session = null;
let coreMeta = null;
let timer = null;
let running = false;
let paused = false;
let fastForward = false;
let frameMs = 1000 / 60;
let lastSaveAt = 0;

// What each player holds. A busy page can tell of a press and its end at once, and a game may look at
// the buttons only every second frame or so: a press lasts for this many frames at least.
const TAP = 3;
const held = new Map();
let frame = 0;

function holdTaps() {
  for (const [player, { buttons, axes, until }] of held) {
    let mask = buttons;
    for (const [bit, end] of until) {
      if (frame < end) mask |= bit;
      else until.delete(bit);
    }
    session.setInput(player, mask, axes);
  }
  frame++;
}

// What a disc's core reads its files through.
function readerOf(source) {
  return new FileReader(source.files || [{ name: source.name, bytes: source.bytes }]);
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
  running = false;
  paused = false;
  if (timer !== null) {
    clearTimeout(timer);
    timer = null;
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
  coreMeta = null;
}

// The page is given the next picture once it showed the last one. A page that is slower than the game
// misses pictures then, instead of falling behind. The sound always goes.
let pictureOut = false;

function emitFrame() {
  const snd = session.sound();
  let pcm = null;
  if (!fastForward && snd && snd.frames > 0) pcm = new Int16Array(snd.pcm).slice().buffer;
  if (pictureOut) {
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
  const tick = () => {
    if (!running || !session) return;
    if (paused) {
      timer = setTimeout(tick, 50);
      nextAt = performance.now();
      return;
    }
    try {
      const steps = fastForward ? 2 : 1;
      for (let i = 0; i < steps; i++) {
        holdTaps();
        session.step();
      }
      emitFrame();

      const now = performance.now();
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
      timer = setTimeout(tick, delay);
    } catch (e) {
      running = false;
      self.postMessage({ type: "error", message: String(e.message || e) });
    }
  };
  tick();
}

self.onmessage = async (ev) => {
  const msg = ev.data;
  if (msg.type === "start") {
    stop();
    try {
      const core = await loadCore(msg.coreBytes);
      coreMeta = core.hello;
      const localSec = Math.floor(Date.now() / 1000) - new Date().getTimezoneOffset() * 60;
      core.setTime(localSec);
      session = openSource(core, msg.source, { name: msg.name || "game", files: msg.files });
      session.plug(1);
      if (msg.coreSettings && typeof msg.coreSettings === "object") {
        for (const [setting, value] of Object.entries(msg.coreSettings)) {
          try {
            session.call({ call: "set", setting, value });
          } catch {
            // ignore obsolete or unsupported core option keys
          }
        }
      }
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
      running = true;
      paused = false;
      fastForward = false;
      lastSaveAt = performance.now();
      const liveCore = (() => {
        try {
          const ans = session.call({ call: "settings" });
          return Array.isArray(ans) ? ans : Array.isArray(ans?.settings) ? ans.settings : [];
        } catch {
          return [];
        }
      })();
      const coreById = new Map(liveCore.map((s) => [s.id, s]));
      const helloSettings = core.hello.settings || [];
      const settings = helloSettings.length
        ? helloSettings.map((s) => coreById.get(s.id) || s)
        : liveCore;
      self.postMessage({
        type: "ready",
        hello: core.hello,
        settings,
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
      const before = held.get(player) || { buttons: 0, axes: [0, 0, 0, 0], until: new Map() };
      const buttons = msg.buttons || 0;
      for (let bits = buttons & ~before.buttons; bits; bits &= bits - 1) before.until.set(bits & -bits, frame + TAP);
      held.set(player, { ...before, buttons, axes: msg.axes || [0, 0, 0, 0] });
    }
  } else if (msg.type === "shown") {
    pictureOut = false;
  } else if (msg.type === "pointer") {
    if (session) {
      session.setPointer(msg.dot, msg.buttons || [false, false]);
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
  } else if (msg.type === "save_state") {
    if (session) {
      try {
        const state = session.saveState();
        if (state && state.byteLength > 0) {
          const copy = state.slice();
          self.postMessage({ type: "save", kind: "state", bytes: copy.buffer, note: msg.note || "" }, [copy.buffer]);
        }
      } catch (e) {
        self.postMessage({ type: "toast", text: `Save state failed: ${e.message || e}` });
      }
    }
  } else if (msg.type === "load_state") {
    if (session && msg.bytes) {
      try {
        session.loadState(msg.bytes);
        emitFrame();
        self.postMessage({ type: "toast", text: "State loaded" });
      } catch (e) {
        self.postMessage({ type: "toast", text: `Load state failed: ${e.message || e}` });
      }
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
        const res = session.call({ call: "set", setting: msg.setting, value: msg.value });
        const ans = session.call({ call: "settings" });
        const liveCore = Array.isArray(ans) ? ans : Array.isArray(ans?.settings) ? ans.settings : [];
        const coreById = new Map(liveCore.map((s) => [s.id, s]));
        const helloSettings = coreMeta?.settings || [];
        const merged = helloSettings.length
          ? helloSettings.map((s) => coreById.get(s.id) || s)
          : liveCore;
        self.postMessage({ type: "settings", settings: merged });
        if (res && res.waits) {
          self.postMessage({ type: "toast", text: "Setting saved (takes effect after reset)" });
        }
      } catch (e) {
        self.postMessage({ type: "toast", text: `Setting failed: ${e.message || e}` });
      }
    }
  } else if (msg.type === "reset") {
    if (session) {
      try {
        session.call({ call: "reset" });
        self.postMessage({ type: "toast", text: "Console reset" });
      } catch {
        // ignore if unsupported
      }
    }
  } else if (msg.type === "stop") {
    stop();
  }
};
