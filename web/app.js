// emuserver browser host: mounts the FULL Rust emuforge Front view (Home + Settings + all 4
// shells + Controllers + Touch Controls + Core Settings + Saves) onto a full-viewport canvas,
// and launches any of the 20 forge-wasm cores inside a Web Worker with AudioWorklet, pointer/touch,
// analog gamepad axes, live core settings, and immutable versioned battery + state saves.

const loginOverlay = document.getElementById("login-overlay");
const loginForm = document.getElementById("login-form");
const keyInput = document.getElementById("key-input");
const loginError = document.getElementById("login-error");
const cornerChip = document.getElementById("corner-chip");
const logoutBtn = document.getElementById("logout-btn");

const feCanvas = document.getElementById("frontend-canvas");
const feCtx = feCanvas.getContext("2d", { alpha: false });

const gameOverlay = document.getElementById("game-overlay");
const gameCanvas = document.getElementById("game-canvas");
const gameCtx = gameCanvas.getContext("2d", { alpha: false });
const gameMenuBtn = document.getElementById("game-menu-btn");
const gameToast = document.getElementById("game-toast");

const pauseOverlay = document.getElementById("pause-overlay");
const pauseTitle = document.getElementById("pause-title");
const pauseSub = document.getElementById("pause-sub");
const pauseBody = document.getElementById("pause-body");
const resumeBtn = document.getElementById("resume-btn");
const pauseTabBtns = [...document.querySelectorAll(".pause-tabs button")];

const encoder = new TextEncoder();
const decoder = new TextDecoder();

let ui = null;
let uiMemory = null;
let rafId = 0;
let worker = null;
let audioCtx = null;
let audioNode = null;
let activeGame = null;
let coreHello = null;
let coreSettings = [];
let buttonsMeta = [];
let keyHeld = new Set();
let lastInputKey = "";
let lastUiPadMask = 0;
let imageInFlight = new Set();
let started = false;
let dragging = false;
let isPaused = false;
let pauseTab = "main";
let fastForward = false;
let toastTimer = null;
let settingsSaveTimer = null;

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

function readOutBytes(len) {
  if (!len) return null;
  const ptr = ui.ef_out_ptr();
  return new Uint8Array(uiMemory.buffer, ptr, len).slice();
}

function readOutJson(len) {
  const raw = readOutBytes(len);
  return raw ? JSON.parse(decoder.decode(raw)) : null;
}

function syncClock() {
  if (ui) {
    ui.ef_set_clock(performance.now(), BigInt(Math.floor(Date.now() / 1000)));
  }
}

function toast(text) {
  gameToast.textContent = text;
  gameToast.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => gameToast.classList.add("hidden"), 2000);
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
  cornerChip.classList.add("hidden");
  keyInput.focus();
}

function hideLogin() {
  loginOverlay.classList.add("hidden");
  cornerChip.classList.remove("hidden");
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
  try {
    const saved = await apiJson("/api/settings");
    if (saved && saved.text) {
      const sb = writeUtf8(saved.text);
      ui.ef_set_settings(sb.ptr, sb.len);
      sb.free();
    }
  } catch {
    // ignore missing settings
  }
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

function syncDirtyState() {
  const sLen = ui.ef_take_settings();
  if (sLen > 0) {
    const text = decoder.decode(readOutBytes(sLen));
    clearTimeout(settingsSaveTimer);
    settingsSaveTimer = setTimeout(() => {
      fetch("/api/settings", {
        method: "PUT",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ text }),
      }).catch(() => {});
    }, 250);
  }
  if (ui.ef_take_rescan()) {
    apiJson("/api/library/rescan", { method: "POST" })
      .then(() => refreshLibrary())
      .catch(() => {});
  }
}

function requestDraw() {
  if (!ui) return;
  syncClock();
  const ptr = ui.ef_draw();
  const len = ui.ef_draw_len();
  const pixels = new Uint8ClampedArray(uiMemory.buffer, ptr, len);
  feCtx.putImageData(new ImageData(pixels, feCanvas.width, feCanvas.height), 0, 0);
  drainWantedImages();
  syncDirtyState();
  const launchLen = ui.ef_take_launch();
  if (launchLen > 0) {
    const req = readOutJson(launchLen);
    if (req && req.game_id) {
      startGame(req);
    }
  }
}

function drainWantedImages() {
  const len = ui.ef_take_wanted_images();
  if (!len) return;
  const keys = readOutJson(len) || [];
  for (const key of keys) {
    if (imageInFlight.has(key)) continue;
    imageInFlight.add(key);
    const encKey = key.split("/").map(encodeURIComponent).join("/");
    fetch(`/api/art/${encKey}`, { credentials: "same-origin" })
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
  } else if (activeGame && worker && !isPaused) {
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
      if (e.code === "Escape" || e.code === "F1") {
        e.preventDefault();
        setPaused(!isPaused);
        return;
      }
      if (isPaused) return;
      keyHeld.add(e.code);
      sendGameInput();
      if (["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Space", "Tab"].includes(e.code)) {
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
    if (activeGame && worker && !isPaused) sendGameInput();
  });

  feCanvas.addEventListener("pointerdown", (e) => {
    if (!ui || activeGame) return;
    feCanvas.focus();
    const { dpr } = viewport();
    const x = e.clientX * dpr;
    const y = e.clientY * dpr;
    if (ui.ef_drag(0, x, y)) {
      dragging = true;
      feCanvas.setPointerCapture(e.pointerId);
      requestDraw();
      return;
    }
    const how = e.button === 2 ? 2 : e.pointerType === "touch" ? 3 : 0;
    ui.ef_point(x, y, how);
    requestDraw();
  });

  feCanvas.addEventListener("pointermove", (e) => {
    if (!dragging || !ui || activeGame) return;
    const { dpr } = viewport();
    ui.ef_drag(1, e.clientX * dpr, e.clientY * dpr);
    requestDraw();
  });

  feCanvas.addEventListener("pointerup", (e) => {
    if (!dragging || !ui) return;
    dragging = false;
    const { dpr } = viewport();
    ui.ef_drag(2, e.clientX * dpr, e.clientY * dpr);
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

  // Pointer / touchscreen forwarding straight to cores (DS touchscreen, light-guns, mice).
  const sendGamePointer = (e, downLeft, downRight) => {
    if (!activeGame || !worker || isPaused) return;
    const r = gameCanvas.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return;
    const x = Math.round(((e.clientX - r.left) / r.width) * gameCanvas.width);
    const y = Math.round(((e.clientY - r.top) / r.height) * gameCanvas.height);
    const inside = x >= 0 && y >= 0 && x < gameCanvas.width && y < gameCanvas.height;
    worker.postMessage({
      type: "pointer",
      dot: inside ? [x, y] : null,
      buttons: [Boolean(downLeft), Boolean(downRight)],
    });
  };
  gameCanvas.addEventListener("pointerdown", (e) => sendGamePointer(e, e.button === 0, e.button === 2));
  gameCanvas.addEventListener("pointermove", (e) => {
    if (e.buttons) sendGamePointer(e, (e.buttons & 1) !== 0, (e.buttons & 2) !== 0);
  });
  gameCanvas.addEventListener("pointerup", (e) => sendGamePointer(e, false, false));
  gameCanvas.addEventListener("contextmenu", (e) => e.preventDefault());

  logoutBtn.addEventListener("click", async () => {
    await fetch("/api/auth/logout", { method: "POST", credentials: "same-origin" });
    showLogin();
  });

  gameMenuBtn.addEventListener("click", () => setPaused(!isPaused));
  resumeBtn.addEventListener("click", () => setPaused(false));
  for (const btn of pauseTabBtns) {
    btn.addEventListener("click", () => {
      pauseTab = btn.dataset.tab;
      for (const b of pauseTabBtns) b.classList.toggle("active", b === btn);
      renderPauseBody();
    });
  }
}

// --- In-game input (all buttons + analog axes) ---

function computeGameInput() {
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
  const rx = pad ? pad.axes[2] || 0 : 0;
  const ry = pad ? pad.axes[3] || 0 : 0;

  set(keyHeld.has("ArrowUp") || keyHeld.has("KeyW") || pb(12) || ay < -0.5, "up");
  set(keyHeld.has("ArrowDown") || keyHeld.has("KeyS") || pb(13) || ay > 0.5, "down");
  set(keyHeld.has("ArrowLeft") || keyHeld.has("KeyA") || pb(14) || ax < -0.5, "left");
  set(keyHeld.has("ArrowRight") || keyHeld.has("KeyD") || pb(15) || ax > 0.5, "right");
  set(keyHeld.has("KeyZ") || keyHeld.has("KeyK") || pb(0), "south");
  set(keyHeld.has("KeyX") || keyHeld.has("KeyL") || pb(1), "east");
  set(keyHeld.has("KeyC") || keyHeld.has("KeyJ") || pb(2), "west");
  set(keyHeld.has("KeyV") || keyHeld.has("KeyI") || pb(3), "north");
  set(keyHeld.has("KeyQ") || pb(4), "l1");
  set(keyHeld.has("KeyE") || pb(5), "r1");
  set(keyHeld.has("Digit1") || pb(6), "l2");
  set(keyHeld.has("Digit2") || pb(7), "r2");
  set(keyHeld.has("ShiftRight") || keyHeld.has("Tab") || pb(8), "select");
  set(keyHeld.has("Enter") || keyHeld.has("Space") || pb(9), "start");

  const axes = [
    Math.round(Math.max(-1, Math.min(1, ax)) * 32767),
    Math.round(Math.max(-1, Math.min(1, -ay)) * 32767),
    Math.round(Math.max(-1, Math.min(1, rx)) * 32767),
    Math.round(Math.max(-1, Math.min(1, -ry)) * 32767),
  ];
  return { mask, axes };
}

function sendGameInput() {
  const { mask, axes } = computeGameInput();
  const key = `${mask}:${axes.join(",")}`;
  if (key !== lastInputKey && worker) {
    lastInputKey = key;
    worker.postMessage({ type: "input", player: 0, buttons: mask, axes });
  }
}

// --- Pause Menu (Game / Save States / Core Settings) ---

function setPaused(next) {
  isPaused = next;
  if (worker) worker.postMessage({ type: "pause", paused: next });
  pauseOverlay.classList.toggle("hidden", !next);
  if (next) {
    pauseTitle.textContent = activeGame ? activeGame.title : "Paused";
    pauseSub.textContent = coreHello
      ? `${coreHello.emulator.name} ${coreHello.emulator.version}`
      : "";
    renderPauseBody();
  }
}

async function renderPauseBody() {
  pauseBody.innerHTML = "";
  if (pauseTab === "main") {
    const grid = document.createElement("div");
    grid.className = "action-grid";
    const mk = (label, cls, fn) => {
      const b = document.createElement("button");
      b.className = `btn ${cls || ""}`;
      b.textContent = label;
      b.onclick = fn;
      grid.appendChild(b);
    };
    mk("Save State", "primary", () => {
      if (worker) worker.postMessage({ type: "save_state", note: new Date().toLocaleTimeString() });
    });
    mk("Save Battery RAM", "", () => {
      if (worker) worker.postMessage({ type: "request_battery_save", note: "manual" });
    });
    mk(fastForward ? "Speed: 2x" : "Speed: 1x", "", () => {
      fastForward = !fastForward;
      if (worker) worker.postMessage({ type: "fast_forward", on: fastForward });
      renderPauseBody();
    });
    mk("Screenshot", "", () => {
      const a = document.createElement("a");
      a.download = `${(activeGame?.title || "emuforge").replace(/[^\w-]+/g, "_")}.png`;
      a.href = gameCanvas.toDataURL("image/png");
      a.click();
      toast("Screenshot downloaded");
    });
    mk("Reset Console", "", () => {
      if (worker) worker.postMessage({ type: "reset" });
      setPaused(false);
    });
    mk("Exit to Library", "danger", () => exitGame());
    pauseBody.appendChild(grid);
  } else if (pauseTab === "states") {
    const topBtn = document.createElement("button");
    topBtn.className = "btn primary";
    topBtn.textContent = "Create New Save State";
    topBtn.onclick = () => {
      if (worker) worker.postMessage({ type: "save_state", note: new Date().toLocaleTimeString() });
      setTimeout(renderPauseBody, 450);
    };
    pauseBody.appendChild(topBtn);

    try {
      const saves = await apiJson(`/api/games/${encodeURIComponent(activeGame.game_id)}/saves`);
      const states = saves.filter((s) => s.kind === "state");
      if (!states.length) {
        const note = document.createElement("div");
        note.className = "empty-note";
        note.textContent = "No save states on the server for this game yet.";
        pauseBody.appendChild(note);
        return;
      }
      for (const s of states) {
        const row = document.createElement("div");
        row.className = "row";
        const info = document.createElement("div");
        const when = new Date(s.created_at * 1000).toLocaleString();
        info.innerHTML = `<strong>State v${s.id}</strong><small>${s.note || when} - ${(s.size / 1024).toFixed(1)} KB</small>`;
        const actions = document.createElement("div");
        actions.style.display = "flex";
        actions.style.gap = "6px";
        const loadBtn = document.createElement("button");
        loadBtn.className = "btn primary";
        loadBtn.textContent = "Load";
        loadBtn.onclick = async () => {
          const r = await fetch(`/api/games/${encodeURIComponent(activeGame.game_id)}/saves/${s.id}`, {
            credentials: "same-origin",
          });
          if (r.ok && worker) {
            const buf = await r.arrayBuffer();
            worker.postMessage({ type: "load_state", bytes: buf }, [buf]);
            setPaused(false);
          }
        };
        const delBtn = document.createElement("button");
        delBtn.className = "btn danger";
        delBtn.textContent = "Delete";
        delBtn.onclick = async () => {
          await fetch(`/api/games/${encodeURIComponent(activeGame.game_id)}/saves/${s.id}`, {
            method: "DELETE",
            credentials: "same-origin",
          });
          renderPauseBody();
        };
        actions.append(loadBtn, delBtn);
        row.append(info, actions);
        pauseBody.appendChild(row);
      }
    } catch (e) {
      const note = document.createElement("div");
      note.className = "empty-note";
      note.textContent = `Could not load saves: ${e.message}`;
      pauseBody.appendChild(note);
    }
  } else if (pauseTab === "settings") {
    if (!coreSettings.length) {
      const note = document.createElement("div");
      note.className = "empty-note";
      note.textContent = "No runtime settings reported by this core.";
      pauseBody.appendChild(note);
      return;
    }
    for (const s of coreSettings) {
      const row = document.createElement("div");
      row.className = "row";
      const label = document.createElement("div");
      label.innerHTML = `<strong>${s.name || s.id}</strong><small>${s.owner || "core"}${s.at_reset ? " - takes effect on reset" : ""}</small>`;
      let control;
      if (s.kind === "toggle") {
        control = document.createElement("input");
        control.type = "checkbox";
        control.checked = Boolean(s.value ?? s.default);
        control.onchange = () => {
          worker?.postMessage({ type: "set_setting", setting: s.id, value: control.checked });
        };
      } else if (s.kind === "choice" && Array.isArray(s.choices)) {
        control = document.createElement("select");
        for (const ch of s.choices) {
          const opt = document.createElement("option");
          opt.value = ch;
          opt.textContent = ch;
          if (String(s.value ?? s.default) === ch) opt.selected = true;
          control.appendChild(opt);
        }
        control.onchange = () => {
          worker?.postMessage({ type: "set_setting", setting: s.id, value: control.value });
        };
      } else if (s.kind === "range") {
        control = document.createElement("input");
        control.type = "range";
        control.min = String(s.min ?? 0);
        control.max = String(s.max ?? 100);
        control.step = String(s.step ?? 1);
        control.value = String(s.value ?? s.default ?? 0);
        control.oninput = () => {
          worker?.postMessage({ type: "set_setting", setting: s.id, value: Number(control.value) });
        };
      } else {
        control = document.createElement("span");
        control.textContent = String(s.value ?? s.default ?? "");
      }
      row.append(label, control);
      pauseBody.appendChild(row);
    }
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

async function uploadSave(gameId, kind, bytes, note = "auto") {
  if (!bytes || !bytes.byteLength) return;
  try {
    const res = await fetch(
      `/api/games/${encodeURIComponent(gameId)}/saves?kind=${encodeURIComponent(kind)}&note=${encodeURIComponent(note)}`,
      {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/octet-stream" },
        body: bytes,
      },
    );
    if (res.ok) {
      const meta = await res.json();
      toast(`Saved ${kind} v${meta.id}`);
    }
  } catch (e) {
    toast(`Save failed: ${e.message}`);
  }
}

async function startGame(req) {
  activeGame = req;
  coreHello = null;
  coreSettings = [];
  buttonsMeta = [];
  lastInputKey = "";
  keyHeld.clear();
  isPaused = false;
  fastForward = false;
  pauseOverlay.classList.add("hidden");
  gameOverlay.classList.remove("hidden");
  cornerChip.classList.add("hidden");
  toast(`Loading ${req.emulator_id}...`);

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
        coreHello = msg.hello;
        coreSettings = msg.settings || msg.hello.settings || [];
        buttonsMeta = msg.hello.buttons || [];
        toast(`${msg.hello.emulator.name} ${msg.hello.emulator.version}`);
        await initAudio(msg.soundRate);
      } else if (msg.type === "frame") {
        if (gameCanvas.width !== msg.width || gameCanvas.height !== msg.height) {
          gameCanvas.width = msg.width;
          gameCanvas.height = msg.height;
          if (msg.aspect > 0) gameCanvas.style.aspectRatio = String(msg.aspect);
        }
        const rgba = new Uint8ClampedArray(msg.rgba);
        gameCtx.putImageData(new ImageData(rgba, msg.width, msg.height), 0, 0);
        if (msg.pcm && audioNode) {
          audioNode.port.postMessage({ pcm: msg.pcm }, [msg.pcm]);
        }
      } else if (msg.type === "settings") {
        coreSettings = msg.settings || [];
      } else if (msg.type === "save") {
        await uploadSave(req.game_id, msg.kind || "battery", msg.bytes, msg.note || "auto");
      } else if (msg.type === "toast") {
        toast(msg.text);
      } else if (msg.type === "error") {
        exitGame(msg.message);
      }
    };
    const transfer = [coreBytes, romBytes];
    if (saveBytes) transfer.push(saveBytes);
    worker.postMessage(
      { type: "start", coreBytes, romBytes, saveBytes, name: req.title },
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
    }, 150);
  }
  if (audioCtx) {
    audioCtx.close().catch(() => {});
    audioCtx = null;
    audioNode = null;
  }
  activeGame = null;
  isPaused = false;
  keyHeld.clear();
  pauseOverlay.classList.add("hidden");
  gameOverlay.classList.add("hidden");
  cornerChip.classList.remove("hidden");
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
