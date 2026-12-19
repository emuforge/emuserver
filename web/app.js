// emuserver browser host: mounts the real Rust emuforge frontend (emuserver_web.wasm)
// onto a full-viewport canvas and launches playable wasm cores inside a Web Worker.

const loginOverlay = document.getElementById("login-overlay");
const loginForm = document.getElementById("login-form");
const keyInput = document.getElementById("key-input");
const loginError = document.getElementById("login-error");

const hudBar = document.getElementById("hud-bar");
const shellSelect = document.getElementById("shell-select");
const layoutSelect = document.getElementById("layout-select");
const themeBtn = document.getElementById("theme-btn");
const rescanBtn = document.getElementById("rescan-btn");
const logoutBtn = document.getElementById("logout-btn");

const feCanvas = document.getElementById("frontend-canvas");
const feCtx = feCanvas.getContext("2d", { alpha: false });

const gameOverlay = document.getElementById("game-overlay");
const gameCanvas = document.getElementById("game-canvas");
const gameCtx = gameCanvas.getContext("2d", { alpha: false });
const gameTitle = document.getElementById("game-title");
const gameStatus = document.getElementById("game-status");
const saveBtn = document.getElementById("save-btn");
const resetBtn = document.getElementById("reset-btn");
const exitBtn = document.getElementById("exit-btn");

const encoder = new TextEncoder();
const decoder = new TextDecoder();

let ui = null;
let uiMemory = null;
let darkMode = true;
let rafId = 0;
let worker = null;
let audioCtx = null;
let audioNode = null;
let activeGame = null;
let buttonsMeta = [];
let keyHeld = new Set();
let lastPadMask = 0;
let lastUiPadMask = 0;
let imageInFlight = new Set();
let started = false;

const BTN = {
  Up: 0, Down: 1, Left: 2, Right: 3,
  South: 4, East: 5, West: 6, North: 7,
  L1: 8, R1: 9, L2: 10, R2: 11,
  Start: 12, Select: 13,
};

function writeUtf8(str) {
  const bytes = encoder.encode(str);
  const ptr = ui.ef_alloc(bytes.length || 1);
  if (bytes.length > 0) {
    new Uint8Array(uiMemory.buffer, ptr, bytes.length).set(bytes);
  }
  return { ptr, len: bytes.length, free: () => ui.ef_dealloc(ptr, bytes.length || 1) };
}

function writeBytes(bytes) {
  const ptr = ui.ef_alloc(bytes.length || 1);
  if (bytes.length > 0) {
    new Uint8Array(uiMemory.buffer, ptr, bytes.length).set(bytes);
  }
  return { ptr, len: bytes.length, free: () => ui.ef_dealloc(ptr, bytes.length || 1) };
}

function readOutJson(len) {
  if (!len) return null;
  const ptr = ui.ef_out_ptr();
  const slice = new Uint8Array(uiMemory.buffer, ptr, len).slice();
  return JSON.parse(decoder.decode(slice));
}

function syncClock() {
  if (ui) {
    ui.ef_set_clock(performance.now(), BigInt(Math.floor(Date.now() / 1000)));
  }
}

async function apiJson(url, opts = {}) {
  const res = await fetch(url, { credentials: "same-origin", ...opts });
  if (res.status === 401) {
    showLogin();
    throw new Error("unauthorized");
  }
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`);
  return res.json();
}

function showLogin() {
  loginOverlay.classList.remove("hidden");
  hudBar.classList.add("hidden");
  keyInput.focus();
}

function hideLogin() {
  loginOverlay.classList.add("hidden");
  hudBar.classList.remove("hidden");
  feCanvas.focus();
}

async function bootFrontend() {
  if (started) {
    await refreshLibrary();
    hideLogin();
    return;
  }
  started = true;
  const res = await fetch("/emuserver_web.wasm", { credentials: "same-origin" });
  if (!res.ok) throw new Error("Failed to load emuserver_web.wasm");
  const bytes = await res.arrayBuffer();
  const { instance } = await WebAssembly.instantiate(bytes, {});
  ui = instance.exports;
  uiMemory = ui.memory;

  syncClock();
  const { w, h, dpr, touch } = viewport();
  feCanvas.width = w;
  feCanvas.height = h;
  ui.ef_init(w, h, dpr, touch ? 1 : 0);

  attachInputListeners();
  await refreshLibrary();
  hideLogin();
  requestDraw();
  loop();
}

function viewport() {
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const w = Math.max(320, Math.round(window.innerWidth * dpr));
  const h = Math.max(240, Math.round(window.innerHeight * dpr));
  const touch = window.matchMedia("(pointer: coarse)").matches;
  return { w, h, dpr, touch };
}

function resizeCanvas() {
  if (!ui) return;
  const { w, h, dpr, touch } = viewport();
  feCanvas.width = w;
  feCanvas.height = h;
  ui.ef_resize(w, h, dpr, touch ? 1 : 0);
  requestDraw();
}

async function refreshLibrary() {
  const [cores, games] = await Promise.all([
    apiJson("/api/cores"),
    apiJson("/api/games"),
  ]);
  const coreIds = cores.map((c) => c.id);
  const cBuf = writeUtf8(JSON.stringify(coreIds));
  ui.ef_set_available_cores(cBuf.ptr, cBuf.len);
  cBuf.free();

  const gBuf = writeUtf8(JSON.stringify(games));
  ui.ef_set_games(gBuf.ptr, gBuf.len);
  gBuf.free();
  requestDraw();
}

function requestDraw() {
  if (!ui) return;
  syncClock();
  const ptr = ui.ef_draw();
  const len = ui.ef_draw_len();
  const pixels = new Uint8ClampedArray(uiMemory.buffer, ptr, len);
  const img = new ImageData(pixels, feCanvas.width, feCanvas.height);
  feCtx.putImageData(img, 0, 0);
  drainWantedImages();
  const launchLen = ui.ef_take_launch();
  if (launchLen > 0) {
    const req = readOutJson(launchLen);
    if (req && req.game_id) {
      startGame(req);
    }
  }
}

async function drainWantedImages() {
  const len = ui.ef_take_wanted_images();
  if (!len) return;
  const keys = readOutJson(len) || [];
  for (const key of keys) {
    if (imageInFlight.has(key)) continue;
    imageInFlight.add(key);
    fetch(`/api/art/${encodeURIComponent(key)}`, { credentials: "same-origin" })
      .then((r) => (r.ok ? r.arrayBuffer() : null))
      .then((buf) => {
        if (!ui) return;
        const kb = writeUtf8(key);
        const db = writeBytes(buf ? new Uint8Array(buf) : new Uint8Array(0));
        ui.ef_set_image(kb.ptr, kb.len, db.ptr, db.len);
        kb.free();
        db.free();
        requestDraw();
      })
      .finally(() => imageInFlight.delete(key));
  }
}

function pollUiGamepad() {
  if (activeGame || !ui) return;
  const pads = navigator.getGamepads ? navigator.getGamepads() : [];
  const pad = pads.find((p) => p && p.connected);
  if (!pad) {
    lastUiPadMask = 0;
    return;
  }
  const b = (i) => Boolean(pad.buttons[i]?.pressed);
  const ax = pad.axes[0] || 0;
  const ay = pad.axes[1] || 0;
  const state = [
    b(12) || ay < -0.5,
    b(13) || ay > 0.5,
    b(14) || ax < -0.5,
    b(15) || ax > 0.5,
    b(0), b(1), b(2), b(3),
    b(4), b(5), b(6), b(7),
    b(9), b(8),
  ];
  let mask = 0;
  for (let i = 0; i < state.length; i++) {
    if (state[i]) mask |= 1 << i;
  }
  const pressed = mask & ~lastUiPadMask;
  lastUiPadMask = mask;
  if (pressed) {
    for (let i = 0; i < 14; i++) {
      if (pressed & (1 << i)) ui.ef_press(i);
    }
    requestDraw();
  }
}

function loop() {
  if (ui && !activeGame) {
    syncClock();
    pollUiGamepad();
    if (ui.ef_changed()) {
      requestDraw();
    }
  } else if (activeGame && worker) {
    sendGameInput();
  }
  rafId = requestAnimationFrame(loop);
}

function mapUiKey(e) {
  switch (e.code) {
    case "ArrowUp": case "KeyW": return BTN.Up;
    case "ArrowDown": case "KeyS": return BTN.Down;
    case "ArrowLeft": case "KeyA": return BTN.Left;
    case "ArrowRight": case "KeyD": return BTN.Right;
    case "Enter": case "KeyZ": return BTN.South;
    case "Escape": case "Backspace": case "KeyX": return BTN.East;
    case "KeyC": return BTN.West;
    case "KeyV": return BTN.North;
    case "Digit1": return BTN.L1;
    case "Digit2": return BTN.R1;
    case "KeyQ": case "PageUp": return BTN.L2;
    case "KeyE": case "PageDown": return BTN.R2;
    case "Space": return BTN.Start;
    case "Tab": return BTN.Select;
    default: return null;
  }
}

function attachInputListeners() {
  window.addEventListener("resize", resizeCanvas);

  window.addEventListener("keydown", (e) => {
    if (!loginOverlay.classList.contains("hidden")) return;
    if (activeGame) {
      if (e.code === "Escape") {
        e.preventDefault();
        exitGame();
        return;
      }
      keyHeld.add(e.code);
      sendGameInput();
      if (["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Space"].includes(e.code)) {
        e.preventDefault();
      }
      return;
    }
    if (!ui) return;
    if ((e.ctrlKey && e.code === "KeyF") || (!ui.ef_typing() && e.key === "/")) {
      e.preventDefault();
      ui.ef_find();
      requestDraw();
      return;
    }
    if (ui.ef_typing()) {
      if (e.key.length === 1 && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        const tb = writeUtf8(e.key);
        ui.ef_text(tb.ptr, tb.len);
        tb.free();
        requestDraw();
        return;
      }
      if (!["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Enter", "Escape", "Backspace", "Tab"].includes(e.code)) {
        return;
      }
    }
    const btn = mapUiKey(e);
    if (btn !== null) {
      e.preventDefault();
      ui.ef_press(btn);
      requestDraw();
    }
  });

  window.addEventListener("keyup", (e) => {
    keyHeld.delete(e.code);
    if (activeGame && worker) sendGameInput();
  });

  feCanvas.addEventListener("pointerdown", (e) => {
    if (!ui || activeGame) return;
    feCanvas.focus();
    const { dpr } = viewport();
    const x = e.clientX * dpr;
    const y = e.clientY * dpr;
    const how = e.button === 2 ? 2 : e.pointerType === "touch" ? 3 : 0;
    ui.ef_point(x, y, how);
    requestDraw();
  });

  feCanvas.addEventListener("dblclick", (e) => {
    if (!ui || activeGame) return;
    const { dpr } = viewport();
    ui.ef_point(e.clientX * dpr, e.clientY * dpr, 1);
    requestDraw();
  });

  feCanvas.addEventListener("contextmenu", (e) => e.preventDefault());

  feCanvas.addEventListener("wheel", (e) => {
    if (!ui || activeGame) return;
    e.preventDefault();
    const { dpr } = viewport();
    if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      ui.ef_scroll_x(e.clientX * dpr, e.clientY * dpr, e.deltaX * dpr);
    } else {
      ui.ef_scroll(e.deltaY * dpr);
    }
    requestDraw();
  }, { passive: false });

  shellSelect.addEventListener("change", () => {
    const sb = writeUtf8(shellSelect.value);
    ui.ef_set_shell(sb.ptr, sb.len);
    sb.free();
    requestDraw();
  });

  layoutSelect.addEventListener("change", () => {
    const lb = writeUtf8(layoutSelect.value);
    ui.ef_set_layout(lb.ptr, lb.len);
    lb.free();
    requestDraw();
  });

  themeBtn.addEventListener("click", () => {
    darkMode = !darkMode;
    themeBtn.textContent = darkMode ? "Light" : "Dark";
    ui.ef_set_dark(darkMode ? 1 : 0);
    requestDraw();
  });

  rescanBtn.addEventListener("click", async () => {
    rescanBtn.disabled = true;
    try {
      await apiJson("/api/library/rescan", { method: "POST" });
      await refreshLibrary();
    } finally {
      rescanBtn.disabled = false;
    }
  });

  logoutBtn.addEventListener("click", async () => {
    await fetch("/api/auth/logout", { method: "POST", credentials: "same-origin" });
    showLogin();
  });

  saveBtn.addEventListener("click", () => {
    if (worker) worker.postMessage({ type: "request_save" });
  });
  resetBtn.addEventListener("click", () => {
    if (worker) worker.postMessage({ type: "reset" });
  });
  exitBtn.addEventListener("click", () => exitGame());
}

// --- In-browser wasm core launcher (Web Worker + AudioWorklet + versioned saves) ---

function computeGameButtons() {
  let mask = 0;
  const byPad = (name) => {
    const idx = buttonsMeta.findIndex((b) => b.pad === name);
    return idx >= 0 ? 1 << idx : 0;
  };
  const set = (cond, padName) => { if (cond) mask |= byPad(padName); };
  const pads = navigator.getGamepads ? navigator.getGamepads() : [];
  const pad = pads.find((p) => p && p.connected);
  const pb = (i) => Boolean(pad && pad.buttons[i]?.pressed);
  const ax = pad ? pad.axes[0] || 0 : 0;
  const ay = pad ? pad.axes[1] || 0 : 0;

  set(keyHeld.has("ArrowUp") || keyHeld.has("KeyW") || pb(12) || ay < -0.5, "up");
  set(keyHeld.has("ArrowDown") || keyHeld.has("KeyS") || pb(13) || ay > 0.5, "down");
  set(keyHeld.has("ArrowLeft") || keyHeld.has("KeyA") || pb(14) || ax < -0.5, "left");
  set(keyHeld.has("ArrowRight") || keyHeld.has("KeyD") || pb(15) || ax > 0.5, "right");
  set(keyHeld.has("KeyZ") || keyHeld.has("KeyK") || pb(0), "south");
  set(keyHeld.has("KeyX") || keyHeld.has("KeyL") || pb(1), "east");
  set(keyHeld.has("KeyA") || keyHeld.has("KeyJ") || pb(2), "west");
  set(keyHeld.has("KeyS") || keyHeld.has("KeyI") || pb(3), "north");
  set(keyHeld.has("KeyQ") || pb(4), "l1");
  set(keyHeld.has("KeyE") || pb(5), "r1");
  set(keyHeld.has("Digit1") || pb(6), "l2");
  set(keyHeld.has("Digit2") || pb(7), "r2");
  set(keyHeld.has("ShiftRight") || keyHeld.has("Tab") || pb(8), "select");
  set(keyHeld.has("Enter") || keyHeld.has("Space") || pb(9), "start");
  return mask;
}

function sendGameInput() {
  const mask = computeGameButtons();
  if (mask !== lastPadMask && worker) {
    lastPadMask = mask;
    worker.postMessage({ type: "input", player: 0, buttons: mask });
  }
}

async function initAudio(sampleRate) {
  try {
    audioCtx = new AudioContext({ sampleRate: Math.round(sampleRate || 48000) });
    await audioCtx.audioWorklet.addModule("/audio-worklet.js");
    audioNode = new AudioWorkletNode(audioCtx, "emuforge-audio", {
      outputChannelCount: [2],
    });
    audioNode.connect(audioCtx.destination);
    if (audioCtx.state === "suspended") {
      await audioCtx.resume();
    }
  } catch (e) {
    console.warn("AudioWorklet unavailable:", e);
  }
}

async function uploadSave(gameId, bytes, note = "auto") {
  if (!bytes || !bytes.byteLength) return;
  try {
    const res = await fetch(
      `/api/games/${encodeURIComponent(gameId)}/saves?kind=battery&note=${encodeURIComponent(note)}`,
      {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/octet-stream" },
        body: bytes,
      },
    );
    if (res.ok) {
      const meta = await res.json();
      gameStatus.textContent = `Saved v${meta.id}`;
    }
  } catch (e) {
    console.warn("Save upload failed:", e);
  }
}

async function startGame(req) {
  activeGame = req;
  buttonsMeta = [];
  lastPadMask = 0;
  keyHeld.clear();
  gameTitle.textContent = req.title;
  gameStatus.textContent = `Loading ${req.emulator_id}...`;
  gameOverlay.classList.remove("hidden");
  hudBar.classList.add("hidden");

  try {
    const [coreRes, romRes, saveRes] = await Promise.all([
      fetch(`/api/cores/${encodeURIComponent(req.emulator_id)}`, { credentials: "same-origin" }),
      fetch(`/api/games/${encodeURIComponent(req.game_id)}/rom`, { credentials: "same-origin" }),
      fetch(`/api/games/${encodeURIComponent(req.game_id)}/saves/latest?kind=battery`, { credentials: "same-origin" }),
    ]);
    if (!coreRes.ok) throw new Error(`Core ${req.emulator_id} unavailable (${coreRes.status})`);
    if (!romRes.ok) throw new Error(`ROM load failed (${romRes.status})`);
    const [coreBytes, romBytes] = await Promise.all([coreRes.arrayBuffer(), romRes.arrayBuffer()]);
    const saveBytes = saveRes.ok ? await saveRes.arrayBuffer() : null;

    worker = new Worker("/core-worker.js", { type: "module" });
    worker.onmessage = async (ev) => {
      const msg = ev.data;
      if (msg.type === "ready") {
        buttonsMeta = msg.hello.buttons || [];
        gameStatus.textContent = `${msg.hello.emulator.name} ${msg.hello.emulator.version}`;
        await initAudio(msg.soundRate);
      } else if (msg.type === "frame") {
        if (gameCanvas.width !== msg.width || gameCanvas.height !== msg.height) {
          gameCanvas.width = msg.width;
          gameCanvas.height = msg.height;
          if (msg.aspect > 0) {
            gameCanvas.style.aspectRatio = String(msg.aspect);
          }
        }
        const rgba = new Uint8ClampedArray(msg.rgba);
        gameCtx.putImageData(new ImageData(rgba, msg.width, msg.height), 0, 0);
        if (msg.pcm && audioNode) {
          audioNode.port.postMessage({ pcm: msg.pcm }, [msg.pcm]);
        }
      } else if (msg.type === "save") {
        await uploadSave(req.game_id, msg.bytes, msg.note || "auto");
      } else if (msg.type === "error") {
        exitGame(msg.message);
      }
    };
    const transfer = [coreBytes, romBytes];
    if (saveBytes) transfer.push(saveBytes);
    worker.postMessage(
      {
        type: "start",
        coreBytes,
        romBytes,
        saveBytes,
        name: req.title,
      },
      transfer,
    );
  } catch (e) {
    exitGame(String(e.message || e));
  }
}

function exitGame(errText = "") {
  if (worker) {
    worker.postMessage({ type: "stop" });
    setTimeout(() => {
      if (worker) {
        worker.terminate();
        worker = null;
      }
    }, 120);
  }
  if (audioCtx) {
    audioCtx.close().catch(() => {});
    audioCtx = null;
    audioNode = null;
  }
  activeGame = null;
  keyHeld.clear();
  gameOverlay.classList.add("hidden");
  hudBar.classList.remove("hidden");
  if (ui) {
    const eb = writeUtf8(errText);
    ui.ef_back_from_game(eb.ptr, eb.len);
    eb.free();
    requestDraw();
  }
  feCanvas.focus();
}

// --- Boot / Auth ---

loginForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  loginError.textContent = "";
  try {
    const res = await fetch("/api/auth/login", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ key: keyInput.value.trim() }),
    });
    if (!res.ok) {
      loginError.textContent = "Invalid root key.";
      return;
    }
    keyInput.value = "";
    await bootFrontend();
  } catch (err) {
    loginError.textContent = String(err.message || err);
  }
});

(async () => {
  try {
    const me = await fetch("/api/me", { credentials: "same-origin" }).then((r) => r.json());
    if (me.authenticated) {
      await bootFrontend();
    } else {
      showLogin();
    }
  } catch {
    showLogin();
  }
})();
