// Web Worker running any emuforge forge-wasm core via emuforge-wasm.mjs.
import { loadCore } from "/emuforge-wasm.mjs";

let session = null;
let timer = null;
let running = false;
let lastSaveAt = 0;

function stop() {
  running = false;
  if (timer !== null) {
    clearTimeout(timer);
    timer = null;
  }
  if (session) {
    try {
      const save = session.saveData();
      if (save && save.byteLength > 0) {
        const copy = save.slice();
        self.postMessage({ type: "save", bytes: copy.buffer, note: "exit" }, [copy.buffer]);
      }
      session.close();
    } catch {
      // ignore close errors
    }
    session = null;
  }
}

function stepLoop(frameMs) {
  let nextAt = performance.now();
  const tick = () => {
    if (!running || !session) return;
    try {
      session.step();
      const pic = session.picture();
      const rgbaCopy = new Uint8Array(pic.rgba).slice();
      const snd = session.sound();
      let pcmBuf = null;
      const transfer = [rgbaCopy.buffer];
      if (snd && snd.frames > 0) {
        const copy = new Int16Array(snd.pcm).slice();
        pcmBuf = copy.buffer;
        transfer.push(pcmBuf);
      }
      self.postMessage(
        {
          type: "frame",
          width: pic.width,
          height: pic.height,
          aspect: session.aspect(),
          rgba: rgbaCopy.buffer,
          pcm: pcmBuf,
        },
        transfer,
      );

      const now = performance.now();
      if (now - lastSaveAt > 5000 && session.saveDataDirty()) {
        const save = session.saveData();
        if (save && save.byteLength > 0) {
          const copy = save.slice();
          self.postMessage({ type: "save", bytes: copy.buffer, note: "auto" }, [copy.buffer]);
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
      const localSec = Math.floor(Date.now() / 1000) - new Date().getTimezoneOffset() * 60;
      core.setTime(localSec);
      session = core.open(msg.romBytes, { name: msg.name || "game" });
      session.plug(1);
      if (msg.saveBytes && msg.saveBytes.byteLength > 0) {
        try {
          session.loadSaveData(msg.saveBytes);
        } catch {
          // ignore mismatched save size
        }
      }
      const fps = session.frameRate() || 60;
      const snd = session.sound();
      running = true;
      lastSaveAt = performance.now();
      self.postMessage({
        type: "ready",
        hello: core.hello,
        fps,
        soundRate: snd ? snd.rate : 48000,
      });
      stepLoop(1000 / fps);
    } catch (e) {
      self.postMessage({ type: "error", message: String(e.message || e) });
    }
  } else if (msg.type === "input") {
    if (session) {
      session.setInput(msg.player || 0, msg.buttons || 0);
    }
  } else if (msg.type === "request_save") {
    if (session) {
      const save = session.saveData();
      if (save && save.byteLength > 0) {
        const copy = save.slice();
        self.postMessage({ type: "save", bytes: copy.buffer, note: "manual" }, [copy.buffer]);
      }
    }
  } else if (msg.type === "reset") {
    if (session) {
      try {
        session.call({ call: "reset" });
      } catch {
        // ignore if unsupported
      }
    }
  } else if (msg.type === "stop") {
    stop();
  }
};
