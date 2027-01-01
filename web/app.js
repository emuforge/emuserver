// emuserver browser host: single pane of glass.
// The real Rust emuforge frontend (emuserver_web.wasm) owns ALL screens:
// Home, Settings (including Server admin, Profiles, QR Pairing & Metadata), LoadingScreen, and PauseMenu.

import { GamePicture } from "./game-picture.js";
import { InterfacePicture, realGpu } from "./interface-picture.js";
import { createGpuPresenter, registerGpuRenderer } from "./emuforge-gpu.mjs";
import {
  fetchCore,
  fetchRomCached,
  getCacheStats,
  clearAllCaches,
  localSavePut,
  localSaveLatest,
  localSaveList,
  localSaveListAll,
  localSaveGetById,
  localSaveSetPicture,
  localSaveDeleteById,
} from "./cache.js";
import { StreamWorker } from "./stream-client.js";
import { MangoHud } from "./mango-hud.js";
import { RoomMedia, RoomSocket } from "./room-media.js";
import {
  t,
  applyDom,
  browserLocaleHint,
  syncLocaleFromSettingsText,
} from "./i18n.js";

applyDom();

const mangoHud = new MangoHud(document.getElementById("mango-hud"));

const loginOverlay = document.getElementById("login-overlay");
const loginForm = document.getElementById("login-form");
const loginBoot = document.getElementById("login-boot");
const loginBootStage = document.getElementById("login-boot-stage");
const loginBootDetail = document.getElementById("login-boot-detail");
const loginProgressBar = document.getElementById("login-progress-bar");
const keyInput = document.getElementById("key-input");
const loginSubmit = document.getElementById("login-submit");
const loginStatus = document.getElementById("login-status");
const loginStatusText = document.getElementById("login-status-text");
const loginError = document.getElementById("login-error");
const loginWait = document.getElementById("login-wait");
const oidcSignIn = document.getElementById("oidc-signin");
const keySignIn = document.getElementById("key-signin");
const loginAgain = document.getElementById("login-again");
const keyModalOverlay = document.getElementById("key-modal-overlay");
const keyModalForm = document.getElementById("key-modal-form");
const keyModalCancel = document.getElementById("km-cancel");
const kmName = document.getElementById("km-name");
const kmRole = document.getElementById("km-role");
const kmClient = document.getElementById("km-client");
const kmStream = document.getElementById("km-stream");
const kmDownload = document.getElementById("km-download");
const kmMultiplayer = document.getElementById("km-multiplayer");
const kmSaveSync = document.getElementById("km-save-sync");
const kmCanIssue = document.getElementById("km-can-issue");
const kmSystems = document.getElementById("km-systems");
const kmKidsBox = document.getElementById("km-kids-box");
const kmKidsStates = document.getElementById("km-kids-states");
const kmKidsDelete = document.getElementById("km-kids-delete");
const kmKidsFavs = document.getElementById("km-kids-favs");
const kmKidsSettings = document.getElementById("km-kids-settings");
const kmExpires = document.getElementById("km-expires");
let latestServerInfo = null;

function showBootProgress(stage, percent = null, detail = "") {
  loginOverlay.classList.remove("hidden");
  loginBoot?.classList.remove("hidden");
  keySignIn?.classList.add("hidden");
  oidcSignIn?.classList.add("hidden");
  loginWait?.classList.add("hidden");
  loginAgain?.classList.add("hidden");
  loginStatus?.classList.add("hidden");
  if (loginBootStage) loginBootStage.textContent = stage;
  if (loginBootDetail) loginBootDetail.textContent = detail;
  if (loginProgressBar) {
    if (typeof percent === "number" && Number.isFinite(percent)) {
      const clamped = Math.max(0, Math.min(100, Math.round(percent)));
      loginProgressBar.classList.remove("indeterminate");
      loginProgressBar.style.width = `${clamped}%`;
    } else {
      loginProgressBar.classList.add("indeterminate");
      loginProgressBar.style.width = "";
    }
  }
}

function setLoginBusy(busy, text = t("login.signingIn")) {
  if (busy) {
    showBootProgress(text, null, "");
  } else {
    loginBoot?.classList.add("hidden");
    if (loginStatus) loginStatus.classList.add("hidden");
  }
  if (loginSubmit) loginSubmit.disabled = busy;
  if (keyInput) keyInput.disabled = busy;
}

function askCreateKey(defaults = {}) {
  return new Promise((resolve) => {
    if (!keyModalOverlay || !keyModalForm) {
      resolve(null);
      return;
    }
    kmName.value = defaults.name || "";
    kmRole.value = defaults.role || latestServerInfo?.role || "user";
    kmClient.value = defaults.client || "any";
    kmStream.checked = defaults.allow_stream !== false;
    kmDownload.checked = defaults.allow_download !== false;
    kmMultiplayer.checked = defaults.allow_multiplayer !== false;
    if (kmSaveSync) kmSaveSync.checked = defaults.allow_save_sync !== false;
    if (kmCanIssue) kmCanIssue.checked = Boolean(defaults.can_issue_keys);
    kmSystems.value = Array.isArray(defaults.allowed_systems) ? defaults.allowed_systems.join(", ") : "";
    if (kmKidsStates) kmKidsStates.checked = defaults.kids?.allow_save_states !== false;
    if (kmKidsDelete) kmKidsDelete.checked = Boolean(defaults.kids?.allow_save_delete);
    if (kmKidsFavs) kmKidsFavs.checked = Boolean(defaults.kids?.allow_favorites_edit);
    if (kmKidsSettings) kmKidsSettings.checked = Boolean(defaults.kids?.allow_settings);
    kmExpires.value = defaults.expires_days ? String(defaults.expires_days) : "";
    const syncRoleUi = () => {
      kmKidsBox?.classList.toggle("hidden", kmRole.value !== "kids");
    };
    syncRoleUi();
    keyModalOverlay.classList.remove("hidden");
    kmName.focus();
    const finish = (val) => {
      keyModalOverlay.classList.add("hidden");
      keyModalForm.removeEventListener("submit", onSubmit);
      keyModalCancel.removeEventListener("click", onCancel);
      kmRole.removeEventListener("change", syncRoleUi);
      window.removeEventListener("keydown", onKey);
      resolve(val);
    };
    const onSubmit = (ev) => {
      ev.preventDefault();
      const role = kmRole.value;
      const client = kmClient.value;
      const rawSystems = kmSystems.value
        .split(",")
        .map((s) => s.trim().toLowerCase())
        .filter(Boolean);
      const exp = kmExpires.value && Number(kmExpires.value) > 0 ? Math.round(Number(kmExpires.value)) : null;
      const payload = {
        name: kmName.value.trim() || "App Key",
        role,
        client,
        can_issue_keys: Boolean(kmCanIssue?.checked),
        allow_web: client !== "app",
        allow_app: client !== "web",
        allow_stream: kmStream.checked,
        allow_download: kmDownload.checked,
        allow_multiplayer: kmMultiplayer.checked,
        allow_save_sync: kmSaveSync ? kmSaveSync.checked : true,
        allowed_systems: rawSystems.length > 0 ? rawSystems : null,
        expires_days: exp,
      };
      if (role === "kids") {
        payload.kids = {
          allow_save_states: Boolean(kmKidsStates?.checked),
          allow_save_delete: Boolean(kmKidsDelete?.checked),
          allow_favorites_edit: Boolean(kmKidsFavs?.checked),
          allow_settings: Boolean(kmKidsSettings?.checked),
        };
      }
      finish(payload);
    };
    const onCancel = () => finish(null);
    const onKey = (ev) => {
      if (ev.key === "Escape") finish(null);
    };
    keyModalForm.addEventListener("submit", onSubmit);
    keyModalCancel.addEventListener("click", onCancel);
    kmRole.addEventListener("change", syncRoleUi);
    window.addEventListener("keydown", onKey);
  });
}
const endedOverlay = document.getElementById("ended-overlay");
const endedReason = document.getElementById("ended-reason");
const endedSignIn = document.getElementById("ended-signin");
const endedClose = document.getElementById("ended-close");
const promptOverlay = document.getElementById("prompt-overlay");
const promptForm = document.getElementById("prompt-form");
const promptTitle = document.getElementById("prompt-title");
const promptLabel = document.getElementById("prompt-label");
const promptInput = document.getElementById("prompt-input");
const promptCancel = document.getElementById("prompt-cancel");

function askText(title, label, defaultValue = "", placeholder = "") {
  return new Promise((resolve) => {
    promptTitle.textContent = title;
    promptLabel.textContent = label;
    promptInput.value = defaultValue;
    promptInput.placeholder = placeholder;
    promptOverlay.classList.remove("hidden");
    promptInput.focus();
    promptInput.select();
    const finish = (val) => {
      promptOverlay.classList.add("hidden");
      promptForm.removeEventListener("submit", onSubmit);
      promptCancel.removeEventListener("click", onCancel);
      window.removeEventListener("keydown", onKey, true);
      feCanvas.focus();
      resolve(val);
    };
    const onSubmit = (e) => { e.preventDefault(); finish(promptInput.value); };
    const onCancel = () => finish(null);
    const onKey = (e) => {
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); finish(null); }
    };
    promptForm.addEventListener("submit", onSubmit);
    promptCancel.addEventListener("click", onCancel);
    window.addEventListener("keydown", onKey, true);
  });
}

const feCanvas = document.getElementById("frontend-canvas");
// The interface is drawn on the GPU where there is a real one, and else by the app on the CPU.
let onGpu = null;
let onCpu = null;
const gameCanvas = document.getElementById("game-canvas");
const touchCanvas = document.getElementById("touch-canvas");
const touchCtx = touchCanvas.getContext("2d");
let gamePicture = null;
// Dedicated hardware WebGPU/WebGL2 presenter for GPU-accelerated WASM cores (vexemu, ps1emu, dsemu, n64emu, dcemu).
const GPU_REQUIRED_WASM_CORES = new Set(["n64emu", "dcemu"]);
const loadedGpuModules = new Set();
let hasHardwareGpu = false;
let gpuCanvas = null;
let gpuPresenter = null;
let gpuFrame = null;
let gpuAt = null;
let gpuLayoutKey = "";
let gpuFastLayoutKey = "";
let gpuPendingFrames = [];
let gameCanvasBox = null;
let touchOverlayVisible = false;
const gameToast = document.getElementById("game-toast");
const stateBusyOverlay = document.getElementById("state-busy-overlay");
const stateBusyStage = document.getElementById("state-busy-stage");
const stateBusyDetail = document.getElementById("state-busy-detail");
const stateBusyCancel = document.getElementById("state-busy-cancel");
const discBufferPill = document.getElementById("disc-buffer-pill");
const discBufferStage = document.getElementById("disc-buffer-stage");
const discBufferDetail = document.getElementById("disc-buffer-detail");

let stateBusy = false;
let stateOpSeq = 0;
let stateOpAbort = null;
let pendingWorkerSaveSeq = 0;
let cancelledWorkerSaveSeq = 0;

class StateCancelledError extends Error {
  constructor() {
    super("cancelled");
    this.name = "StateCancelledError";
  }
}

function showStateBusy(stage, detail = "") {
  if (stateBusyStage) stateBusyStage.textContent = stage;
  if (stateBusyDetail) stateBusyDetail.textContent = detail;
  stateBusyOverlay?.classList.remove("hidden");
}
function hideStateBusy() {
  stateBusy = false;
  stateOpAbort = null;
  stateBusyOverlay?.classList.add("hidden");
}

function cancelStateBusy() {
  if (!stateBusy) return;
  const seq = stateOpSeq;
  stateOpSeq++;
  if (pendingWorkerSaveSeq === seq) {
    cancelledWorkerSaveSeq = seq;
    pendingWorkerSaveSeq = 0;
  }
  const ac = stateOpAbort;
  stateOpAbort = null;
  ac?.abort();
  const err = new StateCancelledError();
  if (onStateSaved) onStateSaved(err);
  if (onStateLoaded) onStateLoaded(err);
  hideStateBusy();
  const msg = t("stateBusy.cancelled");
  if (isPaused) menuTold(msg);
  else toast(msg);
  feCanvas?.focus();
}

stateBusyCancel?.addEventListener("click", cancelStateBusy);
window.addEventListener(
  "keydown",
  (ev) => {
    if (stateBusy && ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      cancelStateBusy();
    }
  },
  true,
);

// Debounced disc-streaming stall indicator: only appears when a blocking disc read from
// emuserver actually stalls gameplay (>300 ms) or during initial disc load, never constantly.
const DISC_BUFFER_SHOW_DELAY_MS = 300;
const DISC_BUFFER_MIN_SHOW_MS = 450;
const DISC_BUFFER_QUIET_HIDE_MS = 160;
let discWaitActive = false;
let discBufferVisible = false;
let discBufferShownAt = 0;
let discBufferShowTimer = null;
let discBufferHideTimer = null;

function showDiscBufferPill() {
  if (discBufferVisible || isPaused || isLoading || !activeGame) return;
  discBufferVisible = true;
  discBufferShownAt = performance.now();
  if (discBufferStage) discBufferStage.textContent = t("disc.buffering");
  if (discBufferDetail) discBufferDetail.textContent = t("disc.bufferingDetail");
  discBufferPill?.classList.remove("hidden");
}

function hideDiscBufferPill() {
  discBufferVisible = false;
  discBufferPill?.classList.add("hidden");
}

function resetDiscBuffering() {
  discWaitActive = false;
  if (discBufferShowTimer) {
    clearTimeout(discBufferShowTimer);
    discBufferShowTimer = null;
  }
  if (discBufferHideTimer) {
    clearTimeout(discBufferHideTimer);
    discBufferHideTimer = null;
  }
  hideDiscBufferPill();
}

function onDiscWait(waiting) {
  if (!activeGame || isLoading) return;
  discWaitActive = Boolean(waiting);
  if (discWaitActive) {
    if (discBufferHideTimer) {
      clearTimeout(discBufferHideTimer);
      discBufferHideTimer = null;
    }
    if (!discBufferVisible && !discBufferShowTimer && !isPaused) {
      discBufferShowTimer = setTimeout(() => {
        discBufferShowTimer = null;
        if (discWaitActive && !isPaused && !isLoading && activeGame) {
          showDiscBufferPill();
        }
      }, DISC_BUFFER_SHOW_DELAY_MS);
    }
  } else {
    if (discBufferShowTimer) {
      clearTimeout(discBufferShowTimer);
      discBufferShowTimer = null;
    }
    if (discBufferVisible && !discBufferHideTimer) {
      const shownFor = performance.now() - discBufferShownAt;
      const waitMs = Math.max(DISC_BUFFER_QUIET_HIDE_MS, DISC_BUFFER_MIN_SHOW_MS - shownFor);
      discBufferHideTimer = setTimeout(() => {
        discBufferHideTimer = null;
        if (!discWaitActive) hideDiscBufferPill();
      }, waitMs);
    }
  }
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

let ui = null;
let uiMemory = null;
// `?draw=cpu` and `?draw=gpu` in the page's address choose by hand.
function chooseDrawing() {
  const asked = new URLSearchParams(window.location.search).get("draw");
  const isSoftware = (name) => {
    const text = writeUtf8(name);
    const is = ui.ef_is_software(text.ptr, text.len);
    text.free();
    return Boolean(is);
  };
  const gpu = asked === "cpu" ? null : asked === "gpu" ? "chosen by hand" : realGpu(isSoftware);
  if (gpu) {
    try {
      const shaders = [0, 1].map((which) => decoder.decode(readOutBytes(ui.ef_ui_shader(which))));
      onGpu = new InterfacePicture(feCanvas, shaders, {
        onBack() {
          hasHardwareGpu = true;
          ui.ef_set_gpu(1);
          requestDraw();
        },
        onGone() {
          console.warn("emuforge: the GPU went away, so the CPU draws the interface");
          hasHardwareGpu = false;
          onGpu = null;
          drawOnCpu();
          resizeCanvas();
          if (signedIn && !activeGame) refreshLibrary().catch(() => {});
        },
      });
      hasHardwareGpu = true;
      ui.ef_set_gpu(1);
      startPickerGpu(shaders);
      console.info(`emuforge: the interface is drawn on the GPU (${gpu})`);
      return gpu;
    } catch (e) {
      console.warn(`emuforge: ${e.message}`);
    }
  }
  console.info("emuforge: there is no GPU, so the CPU draws the interface");
  hasHardwareGpu = false;
  drawOnCpu();
  return null;
}

function drawOnCpu() {
  let canvas = feCanvas;
  onCpu = canvas.getContext("2d");
  if (!onCpu) {
    // It was a GPU's, and stays that: another one is over it, which hears nothing.
    canvas = document.createElement("canvas");
    canvas.id = "cpu-canvas";
    feCanvas.after(canvas);
    onCpu = canvas.getContext("2d");
  }
  ui.ef_set_gpu(0);
}

let started = false;
let dragging = false;
let lastPointerType = "mouse";
let lastTouchAt = 0;
let activeGame = null;
let discAnswer = null;
let isLoading = false;
let stopLoading = null;
let isPaused = false;
let fastForward = false;
let ffHoldPad = false;
let ffHoldKey = false;
let activeStateSlot = 0;
// How large the save is that the game keeps by itself.
let saveSize = 0;
let hotkeysSaveTimer = null;
let blockGameInput = false;
let worker = null;
let audioCtx = null;
let audioNode = null;
// A streamed game's sound player (`emuforge-stream-audio`).
let streamPlayer = null;
let gainNode = null;
let coreAspect = 0;
// The shape with dots that are as wide as they are high, where the core says it.
let squareAspect = 0;
let appSettings = {
  fullscreen: false,
  volume: 100,
  show_fps: false,
};
let coreHello = null;
let keyHeld = new Set();
let lastInputs = [];
let playSession = "";
// Since when the gamepad does nothing in the menus until all of it is let go.
let padRests = false;
let lastGuideHeld = false;
let imageInFlight = new Set();
let toastTimer = null;
let settingsSaveTimer = null;
let scrapePollTimer = null;
let lastCreatedKey = null;
let lastCreatedQr = null;
let lastCreatedBrowserUrl = null;
let lastCreatedKeyName = null;
let lastCreatedKeyProfile = null;
let coresById = new Map();
let wasmCoresById = new Map();
let gamesById = new Map();
let lastPadSig = "";
let streamCaps = { streaming_available: false, native_cores: [], native_core_hellos: {}, default_stream_systems: ["xbox", "ps2", "gc", "nx2"], gpu_available: false };
let activeStream = null;

const BTN = {
  Up: 0, Down: 1, Left: 2, Right: 3,
  South: 4, East: 5, West: 6, North: 7,
  L1: 8, R1: 9, L2: 10, R2: 11,
  Start: 12, Select: 13,
};

function writeUtf8(str) {
  const bytes = encoder.encode(str);
  const ptr = ui.ef_alloc(bytes.length || 1);
  if (bytes.length > 0) new Uint8Array(uiMemory.buffer, ptr, bytes.length).set(bytes);
  return { ptr, len: bytes.length, free: () => ui.ef_dealloc(ptr, bytes.length || 1) };
}

function writeBytes(bytes) {
  const ptr = ui.ef_alloc(bytes.length || 1);
  if (bytes.length > 0) new Uint8Array(uiMemory.buffer, ptr, bytes.length).set(bytes);
  return { ptr, len: bytes.length, free: () => ui.ef_dealloc(ptr, bytes.length || 1) };
}

// What stopped the screens is said where somebody can report it.
let toldPanic = false;
addEventListener("error", () => {
  const length = ui?.ef_panic_len();
  if (!length || toldPanic) return;
  toldPanic = true;
  const why = decoder.decode(new Uint8Array(uiMemory.buffer, ui.ef_panic_ptr(), length).slice());
  console.error("[emuserver] the page stopped:", why);
  toast(t("toast.pageStopped"));
});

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
  if (ui) ui.ef_set_clock(performance.now(), BigInt(Math.floor(Date.now() / 1000)));
}

function toast(text, ms = 2200) {
  gameToast.textContent = text;
  gameToast.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => gameToast.classList.add("hidden"), ms);
}

// Every address is from the page's own, which may be in a folder of a site. A worker wants it whole.
const address = (at) => new URL(at, document.baseURI).href;

async function apiJson(url, opts = {}) {
  const res = await fetch(url, { credentials: "same-origin", ...opts });
  if (res.status === 401) {
    // A guest in a room has no profile here: what needs one is refused, and the room goes on.
    if (started && !signedIn) throw new Error("Only people signed in to this server can do that");
    showLogin();
    throw new Error("unauthorized");
  }
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`);
  return res.json();
}

// The ways in that the server offers (`api/auth/config`): the root key, an OpenID Connect provider,
// a proxy that signs people in. `#root` at the end of the address asks for the root key's field where
// a provider would be offered alone.
let signinConfig = null;
let rootAsked = false;
let signinError = "";

const SIGNIN_ERRORS = {
  denied: "The provider did not let you in.",
  bound: "That login belongs to another account of the provider. Ask an admin of this server.",
  disabled: "Your login is switched off. Ask an admin of this server.",
  no_account: "There is no login of yours on this server. Ask its admin for one.",
  flow: "The sign-in took too long, or was started in another tab. Try again.",
  token: "The provider's answer could not be checked. Ask an admin of this server.",
  claim: "The provider did not say who you are. Ask an admin of this server.",
  provider: "The provider could not be reached. Try again later.",
};

async function loadSigninConfig() {
  try {
    signinConfig = await fetch("api/auth/config", { credentials: "same-origin" }).then((r) => r.json());
  } catch {
    signinConfig = null;
  }
  return signinConfig;
}

function showLogin(wait = "") {
  const oidc = signinConfig?.oidc;
  // A browser that is not signed in goes to the provider at once where the server says so, unless it
  // just came back from there with a refusal, or asked for the root key.
  if (!wait && oidc && signinConfig.auto === "oidc" && !rootAsked && !signinError && !lockedOut) {
    window.location.assign("api/auth/oidc/login");
    return;
  }
  loginOverlay.classList.remove("hidden");
  loginBoot?.classList.add("hidden");
  if (loginSubmit) loginSubmit.disabled = false;
  if (keyInput) keyInput.disabled = false;
  loginWait.textContent = wait;
  loginWait.classList.toggle("hidden", !wait);
  loginAgain.classList.toggle("hidden", !wait);
  oidcSignIn.textContent = oidc ? `Sign in with ${oidc.label}` : "Sign in";
  oidcSignIn.classList.toggle("hidden", !oidc || !!wait);
  // With a provider, the key's field is for the root key when it is asked for.
  keySignIn.classList.toggle("hidden", !!wait || (!!oidc && !rootAsked));
  if (signinError) loginError.textContent = signinError;
  (wait ? loginAgain : oidc && !rootAsked ? oidcSignIn : keyInput).focus();
}

oidcSignIn.addEventListener("click", () => window.location.assign("api/auth/oidc/login"));
loginAgain.addEventListener("click", async () => {
  const out = await fetch("api/auth/logout", { method: "POST", credentials: "same-origin" })
    .then((r) => r.json())
    .catch(() => ({}));
  if (out.logout_url) window.location.assign(out.logout_url);
  else window.location.replace(window.location.pathname);
});

// What a login that may not do anything yet is told.
function waitingText(me) {
  if (me.shut_out === "held") return `You are signed in as ${me.user}. An admin of this server has to let you in first.`;
  if (me.shut_out === "disabled") return `Your login, ${me.user}, is switched off. Ask an admin of this server.`;
  return "";
}

// The browser's half of the check of a proxy that signs people in: a request whose sign-in headers
// this page wrote itself. A proxy that sets them replaces them on the way; the server refuses the
// proxy's sign-ins while one arrives as it was sent.
async function sendForgedSignIn() {
  try {
    const seen = await fetch("api/auth/proxy", { credentials: "same-origin", cache: "no-store" }).then((r) => r.json());
    const headers = Object.fromEntries((seen.headers || []).map((name) => [name, "emuserver forged"]));
    if (Object.keys(headers).length) await fetch("api/auth/proxy", { credentials: "same-origin", cache: "no-store", headers });
  } catch {
    // Nothing to learn from a request that did not arrive.
  }
}

function hideLogin() {
  loginOverlay.classList.add("hidden");
  feCanvas.focus();
}

// Whether a guest's room is over, and the page with it.
let lockedOut = false;

// A guest came by a room's link and has no profile here. When the room is over for them, so is the
// page: they are not left in an empty library, but told why, and can sign in or close the tab.
function lockOut(reason) {
  lockedOut = true;
  linkedRoom = null;
  stopRoomMedia();
  endedReason.textContent = reason || t("ended.defaultReason");
  const others = ["cpu-canvas", "bar-canvas", "picker-canvas", "mango-hud"].map((id) => document.getElementById(id));
  for (const el of [feCanvas, gameCanvas, gpuCanvas, touchCanvas, ...others]) el?.classList.add("hidden");
  loginOverlay.classList.add("hidden");
  promptOverlay.classList.add("hidden");
  endedOverlay.classList.remove("hidden");
  endedSignIn.focus();
}

// The page again from the start, without the room's link: the sign-in, or the library of whoever
// is signed in already.
endedSignIn.addEventListener("click", () => window.location.replace(window.location.pathname));
endedClose.addEventListener("click", () => {
  window.close();
  // A tab that a script did not open stays open.
  setTimeout(() => {
    endedClose.textContent = t("ended.canCloseTab");
    endedClose.disabled = true;
  }, 200);
});

const coarsePointer = window.matchMedia("(pointer: coarse)");
coarsePointer.addEventListener("change", resizeCanvas);

function viewport() {
  // The CPU has to paint each pixel, and beyond this nobody sees the difference for the cost.
  const dpr = onGpu ? window.devicePixelRatio || 1 : Math.min(window.devicePixelRatio || 1, 2);
  const rect = feCanvas.getBoundingClientRect();
  const cssW = rect.width || window.innerWidth;
  const cssH = rect.height || window.innerHeight;
  const w = Math.max(320, Math.round(cssW * dpr));
  const h = Math.max(240, Math.round(cssH * dpr));
  const touch = coarsePointer.matches;
  return { w, h, dpr, touch };
}

function safeInsets(dpr) {
  const s = getComputedStyle(document.documentElement);
  const px = (name) => Math.max(0, (parseFloat(s.getPropertyValue(name)) || 0) * dpr);
  return [px("--sal"), px("--sat"), px("--sar"), px("--sab")];
}

function canvasPoint(e) {
  const canvas = onCpu?.canvas ?? feCanvas;
  const rect = feCanvas.getBoundingClientRect();
  if (rect.width > 0 && rect.height > 0) {
    return [
      (e.clientX - rect.left) * (canvas.width / rect.width),
      (e.clientY - rect.top) * (canvas.height / rect.height),
    ];
  }
  const { dpr } = viewport();
  return [e.clientX * dpr, e.clientY * dpr];
}

function gameCanvasPoint(e) {
  const box = gameCanvas.getBoundingClientRect();
  if (box.width > 0 && box.height > 0 && gameCanvas.width > 0 && gameCanvas.height > 0) {
    return [
      (e.clientX - box.left) * (gameCanvas.width / box.width),
      (e.clientY - box.top) * (gameCanvas.height / box.height),
    ];
  }
  const dpr = window.devicePixelRatio || 1;
  return [e.clientX * dpr, e.clientY * dpr];
}

function ensureGameCanvasSize(force = false) {
  if (!force && gameCanvasBox && gameCanvas.width > 0 && gameCanvas.height > 0) {
    return [gameCanvas.width, gameCanvas.height];
  }
  const box = gameCanvas.getBoundingClientRect();
  if (box.width <= 0 || box.height <= 0) return [gameCanvas.width, gameCanvas.height];
  gameCanvasBox = box;
  const dpr = window.devicePixelRatio || 1;
  const approxW = box.width * dpr;
  const approxH = box.height * dpr;
  // Let GamePicture's ResizeObserver own exact devicePixelContentBoxSize; only initialize
  // when the canvas has not yet caught up (e.g. immediately after unhiding or rotating).
  if (
    gameCanvas.width === 0 ||
    gameCanvas.height === 0 ||
    Math.abs(gameCanvas.width - approxW) > 2 ||
    Math.abs(gameCanvas.height - approxH) > 2
  ) {
    gameCanvas.width = Math.max(1, Math.round(approxW));
    gameCanvas.height = Math.max(1, Math.round(approxH));
  }
  return [gameCanvas.width, gameCanvas.height];
}

function redrawActiveGamePicture() {
  gameCanvasBox = null;
  gpuFastLayoutKey = "";
  gamePicture?.draw();
  layoutGpuCanvas(true);
}

function layoutGpuCanvas(reDraw = false) {
  if (!gpuCanvas || !gpuPresenter || !gpuFrame || !ui) return;
  const [cw, ch] = ensureGameCanvasSize(reDraw);
  const box = gameCanvasBox || gameCanvas.getBoundingClientRect();
  if (cw <= 0 || ch <= 0 || box.width <= 0 || box.height <= 0) return;
  gameCanvasBox = box;
  const dots = Math.max(1, gpuFrame.width | 0);
  const lines = Math.max(1, gpuFrame.height | 0);
  const aspect = coreAspect || 4 / 3;
  const square = squareAspect || dots / lines;
  const fastKey = `${box.left.toFixed(1)},${box.top.toFixed(1)},${box.width.toFixed(1)},${box.height.toFixed(1)},${cw},${ch},${dots},${lines},${aspect},${square}`;
  if (!reDraw && fastKey === gpuFastLayoutKey && gpuAt) return;
  gpuFastLayoutKey = fastKey;
  const len = ui.ef_game_place(cw, ch, dots, lines, aspect, square);
  const [x, y, w, h] = len ? new Int32Array(readOutBytes(len).buffer) : [0, 0, cw, ch];
  const topPx = ch - y - h;
  const sx = box.width / cw;
  const sy = box.height / ch;
  const key = `${box.left.toFixed(1)},${box.top.toFixed(1)},${cw},${ch},${x},${topPx},${w},${h}`;
  gpuAt = { x, y: topPx, w, h };
  if (key !== gpuLayoutKey) {
    gpuLayoutKey = key;
    gpuCanvas.style.left = `${box.left + x * sx}px`;
    gpuCanvas.style.top = `${box.top + topPx * sy}px`;
    gpuCanvas.style.width = `${w * sx}px`;
    gpuCanvas.style.height = `${h * sy}px`;
    gpuPresenter.resize(w, h);
    if (reDraw) {
      try {
        gpuPresenter.present(gpuFrame);
      } catch {
        // ignore transient present error during resize
      }
    }
  }
}

function presentPendingGpuFrames() {
  if (gpuPendingFrames.length === 0) return;
  const batch = gpuPendingFrames;
  gpuPendingFrames = [];
  for (let i = 0; i < batch.length; i++) {
    const item = batch[i];
    if (item.aspect > 0) coreAspect = item.aspect;
    if (gpuPresenter && gpuCanvas) {
      if (gamePicture?.last) gamePicture.clear();
      if (gpuCanvas.classList.contains("hidden")) gpuCanvas.classList.remove("hidden");
      gpuFrame = item;
      layoutGpuCanvas(false);
      try {
        gpuPresenter.present(gpuFrame);
      } catch (err) {
        console.error("emuforge-gpu: present failed:", err);
      }
    }
    item.from?.postMessage({ type: "shown" });
  }
  syncTouchOverlay(false);
}

function snapshotGpuIfNeeded() {
  presentPendingGpuFrames();
  if (!gpuPresenter || !gpuFrame) return;
  if (!gpuPresenter._snapshotValid) {
    try {
      gpuPresenter.present(gpuFrame);
      gpuPresenter.snapshot();
    } catch {
      // ignore if context was lost
    }
  }
}

async function ensureCoreGpuModule(core) {
  if (!core?.gpu_script) return;
  const url = `./api/cores/${encodeURIComponent(core.id)}/gpu.mjs?v=${encodeURIComponent(core.gpu_script)}`;
  if (loadedGpuModules.has(url)) return;
  const mod = await import(url);
  if (typeof mod.register === "function") {
    mod.register(registerGpuRenderer);
  }
  loadedGpuModules.add(url);
}

function clearGpuPresenter() {
  if (gpuPresenter) {
    try {
      gpuPresenter.destroy();
    } catch {
      // ignore cleanup errors
    }
    gpuPresenter = null;
  }
  if (gpuCanvas) {
    gpuCanvas.remove();
    gpuCanvas = null;
  }
  gpuFrame = null;
  gpuAt = null;
  gpuLayoutKey = "";
  gpuFastLayoutKey = "";
  gpuPendingFrames = [];
}

function syncTouchOverlay(force = false) {
  if (!ui || !activeGame || isLoading || isPaused) {
    touchOverlayVisible = false;
    touchCanvas.classList.add("hidden");
    return;
  }
  if (!force && !touchOverlayVisible && !coarsePointer.matches) return;
  const [w, h] = ensureGameCanvasSize(force);
  if (!w || !h) return;
  const len = ui.ef_touch_overlay(w, h, coreAspect || 4 / 3, squareAspect || coreAspect || 4 / 3, force ? 1 : 0);
  if (!len) return;
  const upd = readOutJson(len);
  if (!upd) return;
  touchOverlayVisible = Boolean(upd.visible);
  if (!upd.visible) {
    const wasVisible = !touchCanvas.classList.contains("hidden");
    touchCanvas.classList.add("hidden");
    if (wasVisible) redrawActiveGamePicture();
    return;
  }
  const wasHidden = touchCanvas.classList.contains("hidden");
  touchCanvas.classList.remove("hidden");
  const resized = touchCanvas.width !== upd.w || touchCanvas.height !== upd.h;
  if (resized) {
    touchCanvas.width = upd.w;
    touchCanvas.height = upd.h;
    if (!upd.full) {
      // Canvas backing store was cleared by resize; request a clean full redraw.
      if (!force) syncTouchOverlay(true);
      return;
    }
  }
  if (upd.full) {
    const pixels = new Uint8ClampedArray(uiMemory.buffer, upd.ptr >>> 0, upd.len).slice();
    touchCtx.putImageData(new ImageData(pixels, upd.w, upd.h), 0, 0);
  } else if (Array.isArray(upd.regions)) {
    for (const r of upd.regions) {
      const pixels = new Uint8ClampedArray(uiMemory.buffer, r.ptr >>> 0, r.len).slice();
      touchCtx.putImageData(new ImageData(pixels, r.w, r.h), r.x, r.y);
    }
  }
  if (wasHidden) redrawActiveGamePicture();
}

// The theme's Auto is as the person's system is, as in the app.
const lightSystem = window.matchMedia("(prefers-color-scheme: light)");
lightSystem.addEventListener("change", resizeCanvas);

function resizeCanvas() {
  if (!ui) return;
  const { w, h, dpr, touch } = viewport();
  const canvas = onCpu?.canvas ?? feCanvas;
  canvas.width = w;
  canvas.height = h;
  const [l, t, r, b] = safeInsets(dpr);
  ui.ef_set_insets(l, t, r, b);
  ui.ef_resize(w, h, dpr, touch ? 1 : 0, lightSystem.matches ? 0 : 1);
  if (activeGame && !isLoading && !isPaused) {
    ensureGameCanvasSize(true);
    redrawActiveGamePicture();
    syncStreamViewport();
    syncTouchOverlay(true);
  }
  requestDraw();
}

// The game's dot under a point of the page. A streamed picture is drawn at the stream's size, and the game
// counts its own dots.
function gameDotAt(clientX, clientY) {
  if (gpuCanvas && !gpuCanvas.classList.contains("hidden") && gpuAt && gpuFrame) {
    const box = gameCanvas.getBoundingClientRect();
    if (box.width > 0 && box.height > 0 && gameCanvas.width > 0 && gameCanvas.height > 0) {
      const x = ((clientX - box.left) / box.width) * gameCanvas.width - gpuAt.x;
      const y = ((clientY - box.top) / box.height) * gameCanvas.height - gpuAt.y;
      const dot = [
        Math.floor((x / gpuAt.w) * gpuFrame.width),
        Math.floor((y / gpuAt.h) * gpuFrame.height),
      ];
      return dot[0] >= 0 && dot[1] >= 0 && dot[0] < gpuFrame.width && dot[1] < gpuFrame.height ? dot : null;
    }
    return null;
  }
  const dot = gamePicture?.dotAt(clientX, clientY);
  const last = gamePicture?.last;
  if (!dot || !activeStream || !last || !worker?.lastShape) return dot;
  const { baseWidth, baseHeight } = worker.lastShape;
  if (!baseWidth || !baseHeight) return dot;
  return [Math.floor((dot[0] * baseWidth) / last.width), Math.floor((dot[1] * baseHeight) / last.height)];
}

function syncStreamViewport() {
  if (!activeStream || !ui || !worker || typeof worker.setView !== "function") return;
  const { w, h, dpr } = viewport();
  if (!w || !h) return;
  const baseW = worker.lastShape?.baseWidth || worker.lastShape?.width || activeStream.width || 640;
  const baseH = worker.lastShape?.baseHeight || worker.lastShape?.height || activeStream.height || 480;
  const len = ui.ef_game_place(
    w,
    h,
    baseW,
    baseH,
    coreAspect || 4 / 3,
    squareAspect || coreAspect || 4 / 3,
  );
  if (!len) return;
  const view = readOutBytes(len);
  const ints = new Int32Array(view.buffer, view.byteOffset, 4);
  const [, , glW, glH] = ints;
  // The game's rectangle in the screen's own device pixels, which `Auto` stream scaling draws
  // at; `viewport()` may count fewer for the page's own drawing.
  const screenRatio = window.devicePixelRatio || 1;
  worker.setView?.((glW / dpr) * screenRatio, (glH / dpr) * screenRatio, screenRatio);
}

function setLoading(state) {
  isLoading = Boolean(state);
  if (!ui) return;
  if (state) {
    feCanvas.classList.remove("hidden");
    feCanvas.classList.remove("over-game");
    const sb = writeUtf8(JSON.stringify(state));
    ui.ef_set_loading(sb.ptr, sb.len);
    sb.free();
  } else {
    ui.ef_clear_loading();
  }
  requestDraw();
}

function fmtBytes(n) {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${n} B`;
}

async function refreshServerInfo() {
  try {
    const [info, cs] = await Promise.all([apiJson("api/server/info"), getCacheStats()]);
    latestServerInfo = info;
    info.cache_entries = cs.entries || 0;
    info.cache_bytes = cs.bytes || 0;
    info.cache_roms_bytes = cs.roms_bytes || 0;
    if (lastCreatedKey) {
      info.last_created_key = lastCreatedKey;
      info.last_created_qr = lastCreatedQr;
      info.last_created_browser_url = lastCreatedBrowserUrl;
      info.last_created_key_name = lastCreatedKeyName;
      info.last_created_key_profile = lastCreatedKeyProfile;
    }
    const sb = writeUtf8(JSON.stringify(info));
    ui.ef_set_server_info(sb.ptr, sb.len);
    sb.free();
    requestDraw();
    // Who waits to be let in is there when an admin opens the settings. A device's key may not ask.
    if (info.is_admin) await refreshSignin();
  } catch {
    // ignore transient errors
  }
}

// The sign-in settings and logins, for an admin who did not come in with a device's key.
async function refreshSignin(note = null) {
  const view = await apiJson("api/server/signin");
  const sb = writeUtf8(JSON.stringify({ view, note }));
  ui.ef_set_server_signin(sb.ptr, sb.len);
  sb.free();
  requestDraw();
  return view;
}

// Changes one of them, and shows what the server made of it.
async function changeSignin(url, method, body, done) {
  const res = await fetch(url, {
    method,
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const said = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(said.message || said.error || `The server did not take that (${res.status})`);
  await refreshSignin(typeof done === "function" ? done(said) : done);
}

function mergeNativeHello(wasmHello, nativeHello) {
  if (!nativeHello || typeof nativeHello !== "object") return wasmHello;
  if (!wasmHello || typeof wasmHello !== "object") return nativeHello;
  const wasmSettings = Array.isArray(wasmHello.settings) ? wasmHello.settings : [];
  const nativeSettings = Array.isArray(nativeHello.settings) ? nativeHello.settings : [];
  if (nativeSettings.length === 0) return wasmHello;
  const seen = new Set(wasmSettings.map((s) => s && s.id).filter(Boolean));
  const extras = nativeSettings.filter((s) => s && s.id && !seen.has(s.id));
  if (extras.length === 0) return wasmHello;
  return { ...wasmHello, settings: [...wasmSettings, ...extras] };
}

function canSyncSaves() {
  return latestServerInfo?.permissions?.allow_save_sync !== false;
}

function activeProfileId() {
  return latestServerInfo?.current_profile || "default";
}

function browserPlayableSystems(readyCores, caps, info) {
  const playable = new Set();
  for (const core of readyCores || []) {
    if (Array.isArray(core.systems)) {
      for (const sys of core.systems) playable.add(sys);
    }
    if (Array.isArray(core.hello?.systems)) {
      for (const sys of core.hello.systems) {
        if (typeof sys === "string") playable.add(sys);
        else if (sys?.folder) playable.add(sys.folder);
        else if (sys?.id) playable.add(sys.id);
      }
    }
  }
  const allowStream = info?.permissions?.allow_stream !== false;
  if (allowStream && caps?.streaming_available) {
    if (Array.isArray(caps.native_systems)) {
      for (const sys of caps.native_systems) playable.add(sys);
    }
    const nativeHellos = caps.native_core_hellos || {};
    for (const emuId of caps.native_cores || []) {
      const h = nativeHellos[emuId];
      if (Array.isArray(h?.systems)) {
        for (const sys of h.systems) {
          if (typeof sys === "string") playable.add(sys);
          else if (sys?.folder) playable.add(sys.folder);
          else if (sys?.id) playable.add(sys.id);
        }
      }
    }
  }
  return playable;
}

function coreCanPlayLocally(core) {
  if (!core) return false;
  if (core.requires_gpu || GPU_REQUIRED_WASM_CORES.has(core.id)) {
    return hasHardwareGpu;
  }
  return true;
}

async function refreshLibrary() {
  // What is coming is asked first: what came meanwhile is in the list.
  const [coming, ready, games, caps, info] = await Promise.all([
    apiJson("api/cores/coming"),
    apiJson("api/cores"),
    apiJson("api/games"),
    apiJson("api/streams/capabilities").catch(() => null),
    apiJson("api/server/info").catch(() => null),
  ]);
  if (info) latestServerInfo = info;
  if (caps) {
    streamCaps = caps;
    if (caps.webtransport) probeWebTransport("");
    else setWebTransportAvailable(false);
  }
  const playableReady = ready.filter(coreCanPlayLocally);
  const playableComing = coming.filter((id) => hasHardwareGpu || !GPU_REQUIRED_WASM_CORES.has(id));
  wasmCoresById = new Map(playableReady.map((c) => [c.id, c]));
  const allowStream = latestServerInfo?.permissions?.allow_stream !== false;
  const nativeHellos = allowStream ? (streamCaps && streamCaps.native_core_hellos) || {} : {};
  const nativeInfo = allowStream ? (streamCaps && streamCaps.native_core_info) || {} : {};
  const mergedReady = playableReady.map((c) => {
    const ni = nativeInfo[c.id];
    const nh = (ni && ni.hello) || nativeHellos[c.id];
    const next = nh ? { ...c, hello: mergeNativeHello(c.hello, nh) } : { ...c };
    if (ni && typeof ni === "object") {
      next.own = Boolean(next.own || ni.own);
      next.stable = next.stable || ni.stable || null;
      next.nightly = next.nightly || ni.nightly || null;
      next.updating = Boolean(next.updating || ni.updating);
    }
    return next;
  });
  const cores = [...playableComing.map((id) => ({ id, coming: true })), ...mergedReady];
  coresById = new Map(cores.map((c) => [c.id, c]));
  for (const [id, ni] of Object.entries(nativeInfo)) {
    const existing = coresById.get(id);
    if ((!existing || existing.coming) && ni && typeof ni === "object") {
      coresById.set(id, {
        id,
        hello: ni.hello || null,
        tag: ni.tag || "",
        channel: ni.channel || "",
        wanted: ni.wanted || "",
        own: Boolean(ni.own),
        stable: ni.stable || null,
        nightly: ni.nightly || null,
        updating: Boolean(ni.updating || (existing && existing.coming && !ni.hello)),
        error: ni.error || null,
        native_only: true,
      });
    }
  }
  for (const [id, hello] of Object.entries(nativeHellos)) {
    if (!coresById.has(id) && hello && typeof hello === "object") {
      coresById.set(id, { id, hello, native_only: true });
    }
  }
  const playableSystems = browserPlayableSystems(playableReady, streamCaps, latestServerInfo);
  const visibleGames = playableSystems.size > 0 || !playableComing.length
    ? games.filter((g) => playableSystems.has(g.system))
    : games;
  gamesById = new Map(visibleGames.map((g) => [g.id, g]));
  const cBuf = writeUtf8(JSON.stringify([...coresById.values()]));
  ui.ef_set_cores(cBuf.ptr, cBuf.len);
  cBuf.free();
  const gBuf = writeUtf8(JSON.stringify(visibleGames));
  ui.ef_set_games(gBuf.ptr, gBuf.len);
  gBuf.free();
  ui.ef_set_server_streaming(allowStream && streamCaps.streaming_available ? 1 : 0);
  const scBuf = writeUtf8(JSON.stringify(allowStream ? streamCaps.native_cores || [] : []));
  ui.ef_set_server_stream_cores(scBuf.ptr, scBuf.len);
  scBuf.free();
  if (latestServerInfo?.permissions?.allow_multiplayer === false) {
    tellRooms({ rooms: [] });
  }
  await refreshServerInfo();
  requestDraw();
}

// --- The live co-op rooms, which the app draws ---

// `tells`: `{rooms}`, `{line}` (open, connecting or lost), `{waiting}`, `{said}` or `{left}`.
function tellRooms(tells) {
  if (!ui) return;
  if (tells && "rooms" in tells && latestServerInfo?.permissions?.allow_multiplayer === false) {
    tells = { ...tells, rooms: [] };
  }
  const sb = writeUtf8(JSON.stringify(tells));
  ui.ef_rooms_tell(sb.ptr, sb.len);
  sb.free();
  requestDraw();
}

// Asks to come into a room, or comes back to one. The rooms' screen shows the wait.
function askRoom(id, { invite = null, title = "Room", wants = null } = {}) {
  leaveRoom();
  openRoom(id, { req: { game_id: "", title, system: "", emulator_id: "" }, invite, wants, asks: true });
}

async function followRoomLink() {
  const raw = await askText("Join by link", "Paste the link of a room.", "", `${location.origin}${location.pathname}#room=...&invite=...`);
  if (!raw?.trim()) return;
  let link;
  try {
    link = new URL(raw.trim());
  } catch {
    link = null;
  }
  const said = new URLSearchParams(link?.hash.slice(1));
  if (!link || !/^https?:$/.test(link.protocol) || !said.get("room") || !said.get("invite")) {
    tellRooms({ said: "That is not the link of a room" });
  } else if (link.origin === location.origin && link.pathname === location.pathname) {
    tellRooms({ waiting: "Coming in..." });
    askRoom(said.get("room"), { invite: said.get("invite") });
  } else {
    window.location.assign(link);
  }
}

// --- What happens on the server, as it does, and what the frontend asks of its metadata worker ---

let events = null;
let clientNumber = null;
let asksToSend = Promise.resolve();
let libraryTimer = null;

function connectEvents() {
  events?.close();
  clientNumber = null;
  events = new EventSource("api/events");
  events.addEventListener("hello", (e) => {
    const again = clientNumber !== null;
    clientNumber = e.data;
    ui.ef_meta_connected();
    // The list may have changed while nobody was told.
    if (again) refreshLibrary().catch(() => {});
    sendAsks();
  });
  events.addEventListener("meta", (e) => {
    const sb = writeUtf8(e.data);
    if (!ui.ef_meta_tell(sb.ptr, sb.len)) console.warn("[emuserver] not understood:", e.data.slice(0, 200));
    sb.free();
  });
  events.addEventListener("library", () => {
    clearTimeout(libraryTimer);
    libraryTimer = setTimeout(() => refreshLibrary().catch(() => {}), 100);
  });
  events.addEventListener("rooms", (e) => tellRooms({ rooms: JSON.parse(e.data) }));
  events.addEventListener("saves", () => {
    if (activeGame) refreshSlots().catch(() => {});
  });
  events.addEventListener("kids", () => {
    refreshServerInfo();
    refreshLibrary().catch(() => {});
  });
  events.addEventListener("rescan", (ev) => {
    try {
      const data = JSON.parse(ev.data);
      tellRescanStatus(data);
      if (data.status === "complete" || data.status === "error") {
        if (data.message) toast(data.message);
        refreshLibrary().catch(() => {});
        refreshServerInfo();
      }
    } catch {
      // ignore malformed rescan event
    }
  });
  events.onerror = () => {
    tellRooms({ line: "lost" });
    // The browser connects again by itself, unless the server refused.
    if (events?.readyState === EventSource.CLOSED) {
      clientNumber = null;
      fetch("api/me", { credentials: "same-origin" })
        .then((r) => r.json())
        .then((me) => (me.authenticated ? setTimeout(connectEvents, 3000) : showLogin()))
        .catch(() => setTimeout(connectEvents, 3000));
    }
  };
}

// What is asked before there is a connection is asked again by the frontend when there is one.
function sendAsks() {
  if (clientNumber === null) return;
  const len = ui.ef_meta_take_asks();
  if (!len) return;
  const body = readOutBytes(len);
  const client = clientNumber;
  asksToSend = asksToSend.then(async () => {
    try {
      const res = await fetch(`api/meta/ask?client=${client}`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body,
      });
      if (res.status === 401) showLogin();
      else if (res.status === 409 && client === clientNumber) connectEvents();
      else if (!res.ok) toast(`The server did not take that (${res.status})`);
    } catch {
      // Without the server there is no event stream either: it asks again when that is back.
    }
  });
}

function pickOwnArt() {
  const input = document.createElement("input");
  input.type = "file";
  input.accept = "image/png,image/jpeg,image/webp";
  input.addEventListener("change", async () => {
    const file = input.files?.[0];
    if (!file) return;
    const sb = writeBytes(new Uint8Array(await file.arrayBuffer()));
    ui.ef_own_art(sb.ptr, sb.len);
    sb.free();
    requestDraw();
  });
  input.click();
}

function tellRescanStatus(data) {
  if (ui && typeof ui.ef_server_rescan_status === "function") {
    const payload = writeUtf8(JSON.stringify(data));
    ui.ef_server_rescan_status(payload.ptr, payload.len);
    payload.free();
    requestDraw();
  }
}

function tellCoresStatus(data) {
  if (ui && typeof ui.ef_server_cores_status === "function") {
    const payload = writeUtf8(JSON.stringify(data));
    ui.ef_server_cores_status(payload.ptr, payload.len);
    payload.free();
    requestDraw();
  }
}

async function runServerRescan() {
  tellRescanStatus({ status: "scanning", message: "Rescanning server folders..." });
  toast(t("toast.rescanning"));
  try {
    const res = await apiJson("api/server/rescan", { method: "POST" });
    tellRescanStatus({
      status: "complete",
      total: res.total ?? res.games ?? 0,
      added: res.added ?? 0,
      removed: res.removed ?? 0,
      message: res.message || `Rescan complete: ${res.total ?? res.games ?? 0} games`,
    });
    await refreshLibrary();
    await refreshServerInfo();
    if (res.message) toast(res.message);
  } catch (err) {
    const message = `Rescan failed: ${err.message || err}`;
    tellRescanStatus({ status: "error", message });
    toast(message);
  }
}

async function dispatchFrontAction(raw) {
  let msg;
  try {
    msg = JSON.parse(raw);
  } catch {
    return;
  }
  if (msg.action === "server_rescan") {
    await runServerRescan();
  } else if (msg.action === "server_add_folder") {
    const path = await askText(
      "Add ROM Folder",
      "Server-side read-only folder containing console subfolders (e.g. nes/, snes/, gb/).",
      "",
      "/home/user/Roms",
    );
    if (path && path.trim()) {
      await apiJson("api/server/folders", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ path: path.trim() }),
      }).catch((e) => toast(e.message));
      await refreshLibrary();
    }
  } else if (msg.action === "server_remove_folder") {
    await apiJson("api/server/folders", {
      method: "DELETE",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path: msg.path }),
    });
    await refreshLibrary();
  } else if (msg.action === "server_create_key") {
    let payload;
    if (msg.role || msg.permissions || msg.kids || msg.client || msg.can_issue_keys !== undefined) {
      payload = {
        name: (msg.name || "App Key").trim() || "App Key",
        client: msg.client || undefined,
        expires_days: msg.expires_days || null,
        role: msg.role || undefined,
        can_issue_keys: msg.can_issue_keys,
        allow_web: msg.allow_web,
        allow_app: msg.allow_app,
        allow_stream: msg.allow_stream,
        allow_download: msg.allow_download,
        allow_multiplayer: msg.allow_multiplayer,
        allow_save_sync: msg.allow_save_sync,
        allowed_systems: msg.allowed_systems,
        kids: msg.kids,
        permissions: msg.permissions,
      };
    } else {
      payload = await askCreateKey({ name: msg.name || "" });
      if (!payload) return;
    }
    const res = await apiJson("api/server/keys", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    lastCreatedKey = res.key;
    lastCreatedQr = res.pairing_string || res.key;
    lastCreatedBrowserUrl = res.browser_url || `${window.location.origin}/#key=${res.key}`;
    lastCreatedKeyName = res.info?.name || payload.name || "Client Key";
    lastCreatedKeyProfile = res.info?.profile || "Admin";
    await refreshServerInfo();
    if (navigator.clipboard) navigator.clipboard.writeText(lastCreatedQr).catch(() => {});
  } else if (msg.action === "server_kids_add_game") {
    await apiJson("api/kids/games", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        key: msg.key || undefined,
        game_id: msg.game_id || undefined,
        system: msg.system || undefined,
        title: msg.title || undefined,
        profile_id: msg.profile_id || undefined,
      }),
    });
    await refreshServerInfo();
    toast(t("toast.addedKids"));
  } else if (msg.action === "server_kids_remove_game") {
    await apiJson("api/kids/games", {
      method: "DELETE",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        key: msg.key || undefined,
        game_id: msg.game_id || undefined,
        profile_id: msg.profile_id || undefined,
      }),
    });
    await refreshServerInfo();
    toast(t("toast.removedKids"));
  } else if (msg.action === "server_dismiss_key") {
    lastCreatedKey = null;
    lastCreatedQr = null;
    lastCreatedBrowserUrl = null;
    lastCreatedKeyName = null;
    lastCreatedKeyProfile = null;
    await refreshServerInfo();
  } else if (msg.action === "server_refresh_cache") {
    await refreshServerInfo();
  } else if (msg.action === "server_clear_cache") {
    await clearAllCaches();
    await refreshServerInfo();
    toast(t("toast.clearedCache"));
  } else if (msg.action === "cancel_loading") {
    if (activeGame && isLoading) exitGame();
  } else if (msg.action === "server_save_qr") {
    const asked = writeUtf8(JSON.stringify(msg));
    const length = ui.ef_qr_png(asked.ptr, asked.len);
    asked.free();
    if (!length) return toast(t("toast.noPicture"));
    const name = (msg.name || "key").replace(/[^\p{L}\p{N} _-]/gu, "").trim() || "key";
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob([readOutBytes(length).slice()], { type: "image/png" }));
    link.download = `emuforge ${name}.png`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
    toast(t("toast.qrWarning"));
  } else if (msg.action === "server_core_channel") {
    await apiJson(`api/cores/${encodeURIComponent(msg.id)}/channel`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ channel: msg.channel }),
    });
    await refreshLibrary();
  } else if (msg.action === "server_refresh_cores") {
    const manual = Boolean(msg.manual);
    if (!latestServerInfo?.is_admin) {
      await refreshLibrary();
      return;
    }
    try {
      const res = await apiJson("api/cores/refresh", { method: "POST" });
      await refreshLibrary();
      tellCoresStatus({
        kind: "refresh",
        ok: true,
        manual,
        online: true,
        count: res.total_cores ?? coresById.size,
        added: Array.isArray(res.added) ? res.added.length : 0,
        updated: Array.isArray(res.updated) ? res.updated.length : 0,
        removed: Array.isArray(res.removed) ? res.removed.length : 0,
      });
    } catch (err) {
      if (manual) {
        tellCoresStatus({
          kind: "refresh",
          ok: false,
          manual: true,
          error: err?.message || String(err),
        });
      }
    }
  } else if (msg.action === "server_check_cores") {
    try {
      const res = await apiJson("api/cores/check", { method: "POST" });
      await refreshLibrary();
      tellCoresStatus({
        kind: "check",
        ok: true,
        manual: true,
        online: res.online !== false,
        count: res.total_cores ?? coresById.size,
        updated_names: Array.isArray(res.updated) ? res.updated : [],
        error: res.error || null,
      });
    } catch (err) {
      tellCoresStatus({
        kind: "check",
        ok: false,
        manual: true,
        error: err?.message || String(err),
      });
    }
  } else if (msg.action === "open") {
    window.open(msg.url, "_blank", "noopener");
  } else if (msg.action === "docs_fetch") {
    const repo = String(msg.repo || "").trim();
    const docPath = String(msg.path || "").trim();
    const isSummary = Boolean(msg.is_summary);
    const refresh = Boolean(msg.refresh);
    const encodedPath = docPath
      .split("/")
      .filter((seg) => seg.length > 0)
      .map((seg) => encodeURIComponent(seg))
      .join("/");
    const url = `api/docs/${encodeURIComponent(repo)}/${encodedPath}${refresh ? "?refresh=1" : ""}`;
    let resultPayload;
    try {
      const res = await fetch(url, { credentials: "same-origin" });
      const cache = res.headers.get("X-Docs-Cache") || "";
      if (res.ok) {
        const markdown = await res.text();
        resultPayload = { repo, path: docPath, is_summary: isSummary, ok: true, markdown, cache };
      } else {
        const errJson = await res.json().catch(() => ({}));
        const error = errJson.error || `HTTP ${res.status}`;
        resultPayload = { repo, path: docPath, is_summary: isSummary, ok: false, error, cache };
      }
    } catch (err) {
      resultPayload = {
        repo,
        path: docPath,
        is_summary: isSummary,
        ok: false,
        error: err?.message || t("toast.docsFailed"),
        cache: "",
      };
    }
    if (ui && typeof ui.ef_docs_result === "function") {
      const payload = writeUtf8(JSON.stringify(resultPayload));
      ui.ef_docs_result(payload.ptr, payload.len);
      payload.free();
      requestDraw();
    }
  } else if (msg.action === "server_copy") {
    if (msg.text && navigator.clipboard) {
      navigator.clipboard.writeText(msg.text).then(() => toast(msg.message || t("toast.copied"))).catch(() => {});
    }
  } else if (msg.action === "server_create_profile") {
    const { action: _action, ...payload } = msg;
    if (!payload.name || !String(payload.name).trim()) return;
    payload.name = String(payload.name).trim();
    const res = await apiJson("api/server/profiles", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    if (res?.key) {
      lastCreatedKey = res.key;
      lastCreatedQr = res.pairing_string || res.key;
      lastCreatedBrowserUrl = res.browser_url || `${window.location.origin}/#key=${res.key}`;
      lastCreatedKeyName = res.key_info?.name || `${res.profile?.name || payload.name} Profile Key`;
      lastCreatedKeyProfile = res.profile?.name || payload.name;
      if (navigator.clipboard) navigator.clipboard.writeText(lastCreatedQr).catch(() => {});
    }
    await refreshServerInfo();
    toast(t("toast.profileCreated"));
  } else if (msg.action === "server_regenerate_profile_key") {
    const res = await apiJson(`api/server/profiles/${encodeURIComponent(msg.id)}/regenerate-key`, {
      method: "POST",
    });
    if (res?.key) {
      lastCreatedKey = res.key;
      lastCreatedQr = res.pairing_string || res.key;
      lastCreatedBrowserUrl = res.browser_url || `${window.location.origin}/#key=${res.key}`;
      lastCreatedKeyName = res.key_info?.name || `${res.profile?.name || "Profile"} Profile Key`;
      lastCreatedKeyProfile = res.profile?.name || "Profile";
      if (navigator.clipboard) navigator.clipboard.writeText(lastCreatedQr).catch(() => {});
    }
    await refreshServerInfo();
    toast(t("toast.keyRegenerated"));
  } else if (msg.action === "server_revoke_profile_keys") {
    const res = await apiJson(`api/server/profiles/${encodeURIComponent(msg.id)}/keys`, {
      method: "DELETE",
    });
    await refreshServerInfo();
    toast(t("toast.keysRevoked", { count: res.revoked ?? 0 }));
  } else if (msg.action === "server_delete_profile") {
    await apiJson(`api/server/profiles/${encodeURIComponent(msg.id)}`, { method: "DELETE" });
    await refreshServerInfo();
  } else if (msg.action === "server_pair") {
    const raw = await askText(
      "Pair emuserver",
      "Paste a pairing key or a browser link.",
      "",
      "efk_...@https://192.168.1.50:8443",
    );
    if (!raw || !raw.trim()) return;
    const trimmed = raw.trim();
    if (trimmed.includes("#key=") || trimmed.startsWith("emuforge://pair?") || trimmed.includes("@")) {
      let target = trimmed;
      if (trimmed.startsWith("emuforge://pair?")) {
        const params = new URLSearchParams(trimmed.slice("emuforge://pair?".length));
        const u = params.get("url") || "";
        const k = params.get("key") || "";
        if (u && k) target = `${u.replace(/\/$/, "")}/#key=${encodeURIComponent(k)}`;
      } else if (trimmed.includes("@") && !trimmed.includes("#key=")) {
        const [k, host] = trimmed.split("@");
        const base = host.startsWith("http://") || host.startsWith("https://") ? host : `http://${host}`;
        target = `${base.replace(/\/$/, "")}/#key=${encodeURIComponent(k)}`;
      }
      window.location.href = target;
    }
  } else if (msg.action === "rooms_join") {
    askRoom(msg.room, { title: msg.title, wants: msg.wants });
  } else if (msg.action === "rooms_link") {
    await followRoomLink();
  } else if (msg.action === "rooms_cancel") {
    if (activeRoom?.asks) leaveRoom();
  } else if (msg.action === "server_revoke_key") {
    await apiJson(`api/server/keys/${encodeURIComponent(msg.id)}`, { method: "DELETE" });
    await refreshServerInfo();
  } else if (msg.action === "server_refresh_signin") {
    await refreshSignin().catch(() => toast(t("toast.signInRequired")));
  } else if (msg.action === "server_edit_signin") {
    const setting = (await refreshSignin()).settings[msg.key];
    if (!setting) return;
    const now = setting.secret || setting.value === null ? "" : String(setting.value);
    const value = await askText(
      setting.variable,
      setting.secret
        ? "Write the secret. It is not shown again. Empty takes the environment's."
        : "Empty takes the environment's.",
      now,
    );
    if (value === null) return;
    const text = value.trim();
    const sent = text !== "" && typeof setting.value === "number" ? Number(text) : text;
    await changeSignin("api/server/signin", "PUT", { [msg.key]: sent }, "Saved");
  } else if (msg.action === "server_save_signin") {
    await changeSignin("api/server/signin", "PUT", { [msg.key]: msg.value }, "Saved");
  } else if (msg.action === "server_test_signin") {
    toast("The server asks...");
    await changeSignin("api/server/signin/test", "POST", { mode: msg.mode }, (said) =>
      msg.mode === "oidc"
        ? said.ok
          ? "The provider answers as it should"
          : `The provider: ${said.error || "no answer"}`
        : `The proxy: ${said.result?.state || "?"}. ${said.result?.detail || ""}`,
    );
  } else if (msg.action === "server_patch_profile") {
    if (msg.patch && typeof msg.patch === "object") {
      await changeSignin(`api/server/profiles/${encodeURIComponent(msg.id)}`, "PATCH", msg.patch, "Done");
    } else {
      const { action: _action, id, ...body } = msg;
      await apiJson(`api/server/profiles/${encodeURIComponent(id)}`, {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      toast(t("toast.profileUpdated"));
    }
    await refreshServerInfo();
  } else if (msg.action === "server_signout") {
    const out = await fetch("api/auth/logout", { method: "POST", credentials: "same-origin" })
      .then((r) => r.json())
      .catch(() => ({}));
    // A sign-in from elsewhere ends there too, where the server says where.
    if (out.logout_url) {
      window.location.assign(out.logout_url);
      return;
    }
    const none = writeUtf8("[]");
    ui.ef_set_games(none.ptr, none.len);
    none.free();
    lastCreatedKey = null;
    lastCreatedQr = null;
    lastCreatedBrowserUrl = null;
    lastCreatedKeyName = null;
    lastCreatedKeyProfile = null;
    events?.close();
    events = null;
    clientNumber = null;
    tellRooms({ rooms: [] });
    showLogin();
  }
}

// --- Saves: one of a game's own is in use, and savestates are each their own ---

const tellSaves = (came) => {
  const sb = writeUtf8(JSON.stringify(came));
  ui.ef_saves_came(sb.ptr, sb.len);
  sb.free();
  requestDraw();
};

async function askSaves(ask) {
  if (!canSyncSaves()) {
    const pid = activeProfileId();
    const allLocal = async () => {
      try {
        tellSaves({ all: await localSaveListAll(pid, gamesById) });
      } catch (e) {
        tellSaves({ error: e.message });
      }
    };
    if (ask.ask === "all") return allLocal();
    try {
      if (ask.ask === "delete") await localSaveDeleteById(pid, ask.id);
      tellSaves({ file: ask.file, saves: await localSaveList(pid, ask.file) });
    } catch (e) {
      tellSaves({ file: ask.file, error: e.message });
    }
    if (ask.ask !== "of") await allLocal();
    return;
  }
  const all = async () => {
    try {
      tellSaves({ all: await apiJson("api/saves") });
    } catch (e) {
      tellSaves({ error: e.message });
    }
  };
  if (ask.ask === "all") return all();
  try {
    if (ask.ask === "use") await apiJson(`api/saves/${ask.id}/use`, { method: "POST" });
    if (ask.ask === "delete") await apiJson(`api/saves/${ask.id}`, { method: "DELETE" });
    tellSaves({ file: ask.file, saves: await apiJson(`api/games/${encodeURIComponent(ask.file)}/saves`) });
  } catch (e) {
    tellSaves({ file: ask.file, error: e.message });
  }
  if (ask.ask !== "of") await all();
}

// This browser, as a person knows it.
function deviceName() {
  const ua = navigator.userAgent;
  const of = (names) => names.find(([key]) => ua.includes(key))?.[1];
  const browser = of([["Edg/", "Edge"], ["Firefox/", "Firefox"], ["Chrome/", "Chrome"], ["Safari/", "Safari"]]);
  const system = of([["Android", "Android"], ["iPhone", "iPhone"], ["iPad", "iPad"], ["CrOS", "ChromeOS"], ["Windows", "Windows"], ["Mac OS", "Mac"], ["Linux", "Linux"]]);
  return [browser || "Browser", system].filter(Boolean).join(" on ");
}

// The savestates of the game that is played, by their slots, as the apps have them too.
async function stateSlots() {
  const saves = canSyncSaves()
    ? await apiJson(`api/games/${encodeURIComponent(activeGame.game_id)}/saves`)
    : await localSaveList(activeProfileId(), activeGame.game_id);
  return new Map(saves.filter((s) => s.kind === "state").map((s) => [s.note, s]));
}

// Saves in the first free slot. When there is none, the state is kept beside them.
// What the game shows now, for the list of its states.
async function captureGameThumbnail() {
  if (gpuPresenter && gpuFrame && !gpuCanvas?.classList.contains("hidden")) {
    snapshotGpuIfNeeded();
    return await gpuPresenter.captureBlob(480, "image/png");
  }
  if (!gamePicture.last) return null;
  const { width, height } = gamePicture.last;
  const small = document.createElement("canvas");
  small.width = Math.min(480, width);
  small.height = Math.max(1, Math.round(small.width / (coreAspect || width / height)));
  small.getContext("2d").drawImage(gamePicture.alone(), 0, 0, small.width, small.height);
  return await new Promise((done) => small.toBlob(done, "image/png"));
}

async function bringPicture(id) {
  const picture = await captureGameThumbnail();
  if (!picture) return;
  if (!canSyncSaves()) {
    await localSaveSetPicture(activeProfileId(), id, picture);
    return;
  }
  await fetch(`api/saves/${id}/picture`, { method: "PUT", credentials: "same-origin", body: picture });
}

// The states that the server (or local IndexedDB) has in the slots, newest first in each, and their pictures.
let slotStates = [];

async function refreshSlots() {
  // A guest who came by a link has no profile here, and no saves.
  if (!signedIn) return;
  const game = activeGame;
  if (!game) return;
  if (!canSyncSaves() && activeStream) {
    slotStates = [];
    const empty = writeUtf8("[]");
    ui.ef_menu_slots(empty.ptr, empty.len);
    empty.free();
    requestDraw();
    return;
  }
  const saves = canSyncSaves()
    ? await apiJson(`api/games/${encodeURIComponent(game.game_id)}/saves`)
    : await localSaveList(activeProfileId(), game.game_id);
  if (game !== activeGame) return;
  const slots = new Map();
  for (const state of saves) {
    const slot = state.kind === "state" && /^slot-(\d)$/.exec(state.note)?.[1];
    if (slot && !(slots.get(slot)?.at > state.at)) slots.set(slot, { ...state, slot: Number(slot) });
  }
  slotStates = [...slots.values()];
  const told = writeUtf8(JSON.stringify(slotStates.map(({ id, slot, at }) => ({ id, slot, at }))));
  const wanted = readOutJson(ui.ef_menu_slots(told.ptr, told.len)) || [];
  told.free();
  requestDraw();
  const withPic = new Set(slotStates.filter((s) => s.picture).map((s) => s.id));
  await Promise.all(
    wanted.filter((id) => withPic.has(id)).map((id) => bringSlotPicture(game, id).catch(() => {})),
  );
}

async function bringSlotPicture(game, id) {
  let blob = null;
  if (!canSyncSaves()) {
    const rec = await localSaveGetById(activeProfileId(), id);
    blob = rec?.picture || null;
  } else {
    const res = await fetch(`api/saves/${id}/picture`, { credentials: "same-origin" });
    if (!res.ok) return;
    blob = await res.blob();
  }
  if (!blob) return;
  const bitmap = await createImageBitmap(blob);
  if (game !== activeGame) return;
  const canvas = document.createElement("canvas");
  [canvas.width, canvas.height] = [bitmap.width, bitmap.height];
  const context = canvas.getContext("2d");
  context.drawImage(bitmap, 0, 0);
  const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
  const bytes = writeBytes(data);
  ui.ef_menu_slot_picture(id, bytes.ptr, bytes.len, canvas.width, canvas.height);
  bytes.free();
  requestDraw();
}

async function captureStreamThumbnail() {
  try {
    if (!gamePicture?.last) return null;
    const picture = gamePicture.alone();
    const src = { el: picture, w: picture.width, h: picture.height };
    if (!src) return null;
    const small = document.createElement("canvas");
    small.width = Math.min(480, src.w);
    small.height = Math.max(1, Math.round(small.width / (coreAspect || src.w / src.h)));
    small.getContext("2d")?.drawImage(src.el, 0, 0, small.width, small.height);
    return await new Promise((done) => small.toBlob(done, "image/png"));
  } catch {
    return null;
  }
}

async function saveStreamSlot(slot, signal) {
  if (!activeStream) return;
  if (!canSyncSaves()) throw new Error("Save sync is disabled for this account");
  showStateBusy(t("stateBusy.savingSlot", { slot }), t("stateBusy.remoteSavingDetail"));
  await nextPaint();
  if (signal?.aborted) throw new StateCancelledError();
  const existing = slotStates.find((s) => s.slot === slot);
  const res = await fetch(`api/streams/${encodeURIComponent(activeStream.id)}/state/save`, {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ slot, replaces: existing ? existing.id : null }),
    signal,
  });
  if (!res.ok) {
    const err = await res.json().catch(() => ({}));
    throw new Error(err.error || `Save state failed (${res.status})`);
  }
  const saved = await res.json();
  if (signal?.aborted) throw new StateCancelledError();
  showStateBusy(t("stateBusy.savingSlot", { slot }), t("stateBusy.finishingDetail"));
  if (saved?.id) {
    const pic = await captureStreamThumbnail();
    if (pic && !signal?.aborted) {
      await fetch(`api/saves/${saved.id}/picture`, {
        method: "PUT",
        credentials: "same-origin",
        body: pic,
        signal,
      }).catch(() => {});
    }
  }
  if (signal?.aborted) throw new StateCancelledError();
  await refreshSlots();
  const msg = t("toast.savedSlot", { slot });
  if (isPaused) menuTold(msg);
  else toast(msg);
}

async function loadStreamSlot(slot, signal) {
  if (!activeStream) return;
  if (!canSyncSaves()) throw new Error("Save sync is disabled for this account");
  showStateBusy(t("stateBusy.loadingSlot", { slot }), t("stateBusy.remoteLoadingDetail"));
  await nextPaint();
  if (signal?.aborted) throw new StateCancelledError();
  if (!slotStates.length) await refreshSlots();
  if (signal?.aborted) throw new StateCancelledError();
  const state = slotStates.find((s) => s.slot === slot);
  if (!state) throw new Error(`Slot ${slot} is empty`);
  const res = await fetch(`api/streams/${encodeURIComponent(activeStream.id)}/state/load`, {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ save_id: state.id }),
    signal,
  });
  if (!res.ok) {
    const err = await res.json().catch(() => ({}));
    throw new Error(err.error || `Load state failed (${res.status})`);
  }
  const msg = t("toast.loadedSlot", { slot });
  if (isPaused) menuTold(msg);
  else toast(msg);
}

async function saveSlot(slot) {
  if (stateBusy) return;
  stateBusy = true;
  const seq = ++stateOpSeq;
  const ac = new AbortController();
  stateOpAbort = ac;
  try {
    if (activeStream) {
      await saveStreamSlot(slot, ac.signal);
    } else {
      showStateBusy(t("stateBusy.savingSlot", { slot }), t("stateBusy.capturingDetail"));
      await nextPaint();
      if (ac.signal.aborted || seq !== stateOpSeq) return;
      pendingWorkerSaveSeq = seq;
      await stateIsSaved(() => worker?.postMessage({ type: "save_state", note: `slot-${slot}` }));
    }
  } catch (e) {
    if (e instanceof StateCancelledError || e?.name === "AbortError" || seq !== stateOpSeq) return;
    throw e;
  } finally {
    if (seq === stateOpSeq) hideStateBusy();
  }
}

async function loadSlot(slot) {
  if (stateBusy) return false;
  stateBusy = true;
  const seq = ++stateOpSeq;
  const ac = new AbortController();
  stateOpAbort = ac;
  try {
    if (activeStream) {
      await loadStreamSlot(slot, ac.signal);
      return true;
    }
    const state = slotStates.find((s) => s.slot === slot);
    if (!state) throw new Error(`Slot ${slot} is empty`);
    showStateBusy(
      t("stateBusy.loadingSlot", { slot }),
      canSyncSaves() ? t("stateBusy.downloadingDetail") : t("stateBusy.readingLocalDetail"),
    );
    await nextPaint();
    if (ac.signal.aborted || seq !== stateOpSeq) return false;
    let bytes;
    if (!canSyncSaves()) {
      const rec = await localSaveGetById(activeProfileId(), state.id);
      if (ac.signal.aborted || seq !== stateOpSeq) return false;
      if (!rec?.bytes) throw new Error(`Slot ${slot} is empty`);
      bytes = rec.bytes.slice(0);
    } else {
      const res = await fetch(`api/saves/${state.id}`, { credentials: "same-origin", signal: ac.signal });
      if (!res.ok) throw new Error(`the state did not come (${res.status})`);
      bytes = await res.arrayBuffer();
      if (ac.signal.aborted || seq !== stateOpSeq) return false;
    }
    showStateBusy(t("stateBusy.loadingSlot", { slot }), t("stateBusy.restoringDetail"));
    await nextPaint();
    if (ac.signal.aborted || seq !== stateOpSeq) return false;
    await stateIsLoaded(() => worker?.postMessage({ type: "load_state", bytes }, [bytes]));
    if (ac.signal.aborted || seq !== stateOpSeq) return false;
    const msg = t("toast.loadedSlot", { slot });
    if (isPaused) menuTold(msg);
    else toast(msg);
    return true;
  } catch (e) {
    if (e instanceof StateCancelledError || e?.name === "AbortError" || seq !== stateOpSeq) return false;
    throw e;
  } finally {
    if (seq === stateOpSeq) hideStateBusy();
  }
}

function takeScreenshot() {
  const filename = `${(activeGame?.title || "emuforge").replace(/[^\p{L}\p{N} _-]+/gu, "").trim() || "emuforge"}.png`;
  if (activeStream) {
    try {
      if (!gamePicture?.last) return;
      const c = gamePicture.alone();
      const a = document.createElement("a");
      a.download = filename;
      a.href = c.toDataURL("image/png");
      a.click();
    } catch {}
    return;
  }
  if (gpuPresenter && gpuFrame && !gpuCanvas?.classList.contains("hidden")) {
    snapshotGpuIfNeeded();
    gpuPresenter.captureBlob(0, "image/png").then((blob) => {
      if (!blob) return;
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.download = filename;
      a.href = url;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 60000);
    }).catch(() => {});
    return;
  }
  if (!gamePicture.last) return;
  const a = document.createElement("a");
  a.download = filename;
  a.href = gamePicture.alone().toDataURL("image/png");
  a.click();
}

// What the app's own menu did, one after another.
let menuDoes = Promise.resolve();

function isImmediateGestureMenuAction(action) {
  return (
    (action.action === "set" && action.owner === "app" && action.id === "fullscreen")
    || action.action === "open"
    || action.action === "screenshot"
  );
}

function takeMenuActions() {
  const length = ui.ef_menu_take_actions();
  if (!length) return;
  const game = activeGame;
  for (const action of readOutJson(length)) {
    // Fullscreen, popup links, and downloads require live browser user activation, so run them
    // synchronously instead of deferring behind the async menu promise chain.
    if (isImmediateGestureMenuAction(action)) {
      if (game === activeGame) {
        Promise.resolve(doMenuAction(action)).catch((e) => menuTold(String(e.message || e)));
      }
      continue;
    }
    menuDoes = menuDoes
      .then(() => (game === activeGame ? doMenuAction(action) : undefined))
      .catch((e) => menuTold(String(e.message || e)));
  }
}

// Runs fullscreen and other browser-gesture-gated UI actions synchronously inside the originating
// pointer/key handler before transient user activation expires on the next animation frame.
function flushUserGestureActions() {
  if (!ui) return;
  const whole = ui.ef_take_fullscreen();
  if (whole) applyAppSetting("fullscreen", whole === 2);
  if (activeGame) takeMenuActions();
}

async function doMenuAction(msg) {
  switch (msg.action) {
    case "room":
      sendRoom(msg.message);
      if (msg.message?.type === "change_game" && isPaused) setPaused(false);
      break;
    case "copy":
      await navigator.clipboard?.writeText(msg.text).catch(() => {});
      break;
    case "resume":
      if (isPaused) setPaused(false);
      break;
    case "say":
      // The menu says it itself.
      if (!isPaused) toast(msg.text);
      break;
    case "save_slot":
      activeStateSlot = msg.slot;
      await saveSlot(msg.slot);
      break;
    case "load_slot":
      activeStateSlot = msg.slot;
      if (await loadSlot(msg.slot)) {
        if (isPaused) setPaused(false);
      }
      break;
    case "delete_slot": {
      const state = slotStates.find((s) => s.slot === msg.slot);
      if (state) {
        if (!canSyncSaves()) {
          await localSaveDeleteById(activeProfileId(), state.id);
        } else {
          await fetch(`api/saves/${state.id}`, { method: "DELETE", credentials: "same-origin" });
        }
      }
      await refreshSlots();
      break;
    }
    case "disc":
      await insertDisc(msg.game_id, msg.before);
      break;
    case "keep_save":
      worker?.postMessage({ type: "request_battery_save", note: "manual" });
      break;
    case "export_save":
      worker?.postMessage({ type: "export_save" });
      break;
    case "screenshot":
      takeScreenshot();
      break;
    case "open":
      window.open(msg.url, "_blank", "noopener");
      break;
    case "reset":
      worker?.postMessage({ type: "reset", hard: msg.hard });
      break;
    case "set":
      if (msg.owner === "app") applyAppSetting(msg.id, msg.value);
      else worker?.postMessage({ type: "set_setting", setting: msg.id, value: msg.value });
      break;
    case "stream_setting":
      if (msg.id === "stream_stats_overlay") {
        mangoHud.setMode(msg.value);
      }
      worker?.applyStreamSetting?.(msg.id, msg.value);
      break;
    case "touch_changed":
      redrawActiveGamePicture();
      syncTouchOverlay(true);
      break;
    case "quit":
      exitGame();
      break;
  }
}

// Asks for a state, and waits until the server (or local storage) has it.
let onStateSaved = null;
let onStateLoaded = null;

function stateIsSaved(ask) {
  return new Promise((resolve, reject) => {
    const end = setTimeout(() => {
      onStateSaved = null;
      reject(new Error("Save state timed out"));
    }, 120000);
    onStateSaved = (err) => {
      clearTimeout(end);
      onStateSaved = null;
      if (err) reject(err instanceof Error ? err : new Error(String(err)));
      else resolve();
    };
    ask();
  });
}

function stateIsLoaded(ask) {
  return new Promise((resolve, reject) => {
    const end = setTimeout(() => {
      onStateLoaded = null;
      reject(new Error("Load state timed out"));
    }, 60000);
    onStateLoaded = (err) => {
      clearTimeout(end);
      onStateLoaded = null;
      if (err) reject(err instanceof Error ? err : new Error(String(err)));
      else resolve();
    };
    ask();
  });
}

function menuTold(text) {
  if (!ui) return;
  const tb = writeUtf8(text);
  ui.ef_menu_told(tb.ptr, tb.len);
  tb.free();
  requestDraw();
}

// Gets another disc of the game and puts it in. The game is that disc's from then on, as its states are.
async function insertDisc(gameId, before) {
  const game = activeGame;
  const meta = gamesById.get(gameId);
  const name = game.discs?.find((disc) => disc.game_id === gameId)?.name || "The disc";
  try {
    let told = 0;
    const source = await gameSource(meta, gameId, (loaded, total) => {
      if (performance.now() - told < 250) return;
      told = performance.now();
      if (game === activeGame && isPaused) {
        menuTold(`Getting ${name}... ${total ? `${Math.floor((100 * loaded) / total)}%` : fmtBytes(loaded)}`);
      }
    });
    // The player left while it came.
    if (game !== activeGame || !worker) return;
    const error = await new Promise((answer) => {
      discAnswer = answer;
      worker.postMessage({ type: "insert_disc", source }, source.bytes ? [source.bytes] : []);
    });
    if (error) throw new Error(error);
  } catch (e) {
    ui.ef_menu_disc_is(before);
    throw new Error(`${name}: ${e.message}`);
  }
  game.game_id = gameId;
  slotStates = [];
  const id = writeUtf8(gameId);
  ui.ef_played(id.ptr, id.len);
  id.free();
  fetch(`api/plays/${encodeURIComponent(gameId)}`, { method: "POST", credentials: "same-origin" }).catch(() => {});
  toast(t("toast.discLoaded", { name }));
}

async function syncDirtyState() {
  const sLen = ui.ef_take_settings();
  if (sLen > 0) {
    const text = decoder.decode(readOutBytes(sLen));
    syncLocaleFromSettingsText(text);
    clearTimeout(settingsSaveTimer);
    settingsSaveTimer = setTimeout(() => {
      fetch("api/settings", {
        method: "PUT",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ text }),
      }).catch(() => {});
    }, 250);
  }
  const hLen = ui.ef_take_hotkeys();
  if (hLen > 0) {
    const text = decoder.decode(readOutBytes(hLen));
    clearTimeout(hotkeysSaveTimer);
    hotkeysSaveTimer = setTimeout(() => {
      fetch("api/hotkeys", {
        method: "PUT",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ text }),
      }).catch(() => {});
    }, 250);
  }
  if (ui.ef_take_rescan()) {
    runServerRescan();
  }
  sendAsks();
  const savesLen = ui.ef_take_save_asks();
  if (savesLen) for (const ask of readOutJson(savesLen)) askSaves(ask);
  if (ui.ef_take_wants_art_file()) pickOwnArt();
  const whole = ui.ef_take_fullscreen();
  if (whole) applyAppSetting("fullscreen", whole === 2);
  const aLen = ui.ef_take_action();
  if (aLen > 0) {
    const list = readOutJson(aLen) || [];
    for (const raw of list) dispatchFrontAction(raw).catch((e) => toast(e.message));
  }
  if (activeGame) takeMenuActions();
  const changed = ui.ef_take_files();
  if (changed) keepFiles(readOutJson(changed));
}

// The small files that the app keeps on a disk are kept on the server, a moment after they changed.
let filesToKeep = {};
let filesTimer = null;

function keepFiles(changed) {
  Object.assign(filesToKeep, changed);
  clearTimeout(filesTimer);
  filesTimer = setTimeout(async () => {
    const files = filesToKeep;
    filesToKeep = {};
    const res = await fetch("api/files", {
      method: "PUT",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(files),
    }).catch(() => null);
    if (!res?.ok) toast(t("toast.settingsNotSaved"));
  }, 250);
}

// It is drawn once for each picture of the screen, however much happens meanwhile.
let drawWanted = false;

function requestDraw() {
  drawWanted = true;
}

function drawInterface() {
  drawWanted = false;
  if (activeGame && !isLoading && !isPaused) return;
  if (onGpu) {
    // A GPU that went away may come back, and then everything is drawn again.
    if (onGpu.lost) return;
    const list = ui.ef_frame();
    onGpu.draw(uiMemory.buffer, list >>> 0);
    ui.ef_frame_drawn();
  } else {
    const at = ui.ef_draw();
    const pixels = new Uint8ClampedArray(uiMemory.buffer, at, ui.ef_draw_len());
    const { width, height } = onCpu.canvas;
    onCpu.putImageData(new ImageData(pixels, width, height), 0, 0);
  }
  drainWantedImages();
  syncDirtyState();
  const launchLen = ui.ef_take_launch();
  if (launchLen > 0) {
    const req = readOutJson(launchLen);
    if (req && req.game_id) startGame(req);
  }
}

// --- Pictures: the ones that were asked for last come first, are unpacked by a worker, and are given
// to the screen a few at a time, so that scrolling stays smooth. ---

const MOST_COMING = 6;
const MOST_WAITING = 64;
let pictureWorker = null;
let picturesWaiting = [];
let picturesCome = [];

function drainWantedImages() {
  const len = ui.ef_take_wanted_images();
  if (!len) return;
  for (const key of readOutJson(len) || []) {
    if (!imageInFlight.has(key) && !picturesWaiting.includes(key)) picturesWaiting.push(key);
  }
  // What was asked for long ago has scrolled away. It is asked for again when it is shown again.
  for (const key of picturesWaiting.splice(0, Math.max(0, picturesWaiting.length - MOST_WAITING))) {
    const kb = writeUtf8(key);
    ui.ef_image_not_now(kb.ptr, kb.len);
    kb.free();
  }
  bringPictures();
}

function bringPictures() {
  if (!pictureWorker) {
    pictureWorker = new Worker(new URL("picture-worker.js", import.meta.url));
    pictureWorker.onmessage = (ev) => {
      imageInFlight.delete(ev.data.key);
      picturesCome.push(ev.data);
      bringPictures();
    };
  }
  while (picturesWaiting.length && imageInFlight.size < MOST_COMING) {
    const key = picturesWaiting.pop();
    imageInFlight.add(key);
    pictureWorker.postMessage({ key, url: address(`api/art/${key.split("/").map(encodeURIComponent).join("/")}`) });
  }
}

// Gives the screen what came, for a few milliseconds of each frame at most. It draws itself again then.
function showPictures() {
  const until = performance.now() + 6;
  while (picturesCome.length && performance.now() < until) {
    const { key, rgba, bytes, width, height } = picturesCome.shift();
    const kb = writeUtf8(key);
    const db = writeBytes(new Uint8Array(rgba || bytes || 0));
    if (rgba) ui.ef_set_image_rgba(kb.ptr, kb.len, db.ptr, db.len, width, height);
    else ui.ef_set_image(kb.ptr, kb.len, db.ptr, db.len);
    kb.free();
    db.free();
  }
}

function setPaused(next) {
  isPaused = next;
  mangoHud.setPaused(next);
  if (next) {
    padRests = true;
    resetDiscBuffering();
  }
  if (worker) worker.postMessage({ type: "pause", paused: next });
  if (next) {
    snapshotGpuIfNeeded();
    ui?.ef_game_touch_clear();
    touchCanvas.classList.add("hidden");
    sendGameInput();
    feCanvas.classList.remove("hidden");
    feCanvas.classList.add("over-game");
    const fullscreenNow = Boolean(currentFullscreenElement());
    if (appSettings.fullscreen !== fullscreenNow) {
      appSettings.fullscreen = fullscreenNow;
      ui.ef_fullscreen_changed(fullscreenNow ? 1 : 0);
    }
    const opening = writeUtf8(JSON.stringify({
      slot: activeStateSlot,
      save: saveSize,
      size: [
        gpuFrame?.width || gamePicture.last?.width || worker?.lastShape?.baseWidth || worker?.lastShape?.width || activeStream?.width || 0,
        gpuFrame?.height || gamePicture.last?.height || worker?.lastShape?.baseHeight || worker?.lastShape?.height || activeStream?.height || 0,
      ],
    }));
    ui.ef_menu_open(opening.ptr, opening.len);
    opening.free();
    refreshSlots().catch(() => {});
    requestDraw();
  } else {
    ui.ef_menu_close();
    feCanvas.classList.add("hidden");
    feCanvas.classList.remove("over-game");
    redrawActiveGamePicture();
    syncStreamViewport();
    syncTouchOverlay(true);
  }
}

function syncFastForward() {
  worker?.postMessage({ type: "fast_forward", on: fastForward || ffHoldPad || ffHoldKey });
}

async function executeHotkey(action) {
  if (!activeGame) {
    if (action === "menu" && ui) {
      ui.ef_toggle_settings();
      requestDraw();
    } else if (action === "fullscreen") {
      applyAppSetting("fullscreen", !currentFullscreenElement());
    }
    return;
  }
  switch (action) {
    case "menu":
      setPaused(!isPaused);
      break;
    case "quit":
      exitGame();
      break;
    case "save_state":
      saveSlot(activeStateSlot).catch((e) => toast(e.message || String(e)));
      break;
    case "load_state":
      try {
        await refreshSlots();
        if (await loadSlot(activeStateSlot)) {
          if (isPaused) setPaused(false);
        }
      } catch (e) {
        toast(e.message || String(e));
      }
      break;
    case "slot_prev":
      activeStateSlot = (activeStateSlot + 9) % 10;
      toast(`State slot ${activeStateSlot}`);
      break;
    case "slot_next":
      activeStateSlot = (activeStateSlot + 1) % 10;
      toast(`State slot ${activeStateSlot}`);
      break;
    case "reset":
      worker?.postMessage({ type: "reset" });
      if (isPaused) setPaused(false);
      break;
    case "screenshot":
      takeScreenshot();
      toast(t("toast.screenshotSaved"));
      break;
    case "fast_forward_toggle":
      fastForward = !fastForward;
      syncFastForward();
      toast(fastForward ? t("toast.fastForwardOn") : t("toast.fastForwardOff"));
      break;
    case "fullscreen":
      applyAppSetting("fullscreen", !currentFullscreenElement());
      break;
    case "coop_bar":
      if (activeRoom && ui) {
        ui.ef_bar_toggle();
        drawBar();
      }
      break;
    case "stats_overlay":
      if (activeStream && ui) {
        const len = ui.ef_cycle_stream_stats();
        if (len > 0) {
          const next = decoder.decode(readOutBytes(len));
          mangoHud.setMode(next);
          worker?.setStatsActive?.(next !== "Off");
          syncDirtyState();
          toast(t("toast.statsOverlay", { mode: next }));
        }
      }
      break;
  }
}

function buildPadMask(p) {
  const btn = (i) => Boolean(p.buttons[i]?.pressed);
  let mask = 0;
  const map = [
    [12, 0], [13, 1], [14, 2], [15, 3],
    [0, 4], [1, 5], [2, 6], [3, 7],
    [4, 8], [5, 9], [6, 10], [7, 11],
    [9, 12], [8, 13], [10, 14], [11, 15], [16, 16],
  ];
  for (const [src, dst] of map) if (btn(src)) mask |= 1 << dst;
  return mask;
}

function pollGamepad() {
  const pads = navigator.getGamepads ? navigator.getGamepads() : [];
  const connected = pads.filter((p) => p && p.connected);
  // Forward full live PadSnapshot state into Front::pads() (Settings -> Controllers tester & remapping).
  if (ui && (!activeGame || isPaused)) {
    const snaps = connected.map((p) => ({ name: p.id || "Gamepad", ...padState(p) }));
    const sig = JSON.stringify(snaps);
    if (sig !== lastPadSig) {
      lastPadSig = sig;
      const pb = writeUtf8(sig);
      ui.ef_pads(pb.ptr, pb.len);
      pb.free();
    }
  }
  const pad = connected[0];
  if (!pad) {
    lastGuideHeld = false;
    blockGameInput = false;
    if (ffHoldPad) {
      ffHoldPad = false;
      syncFastForward();
    }
    if (ui) ui.ef_poll_game_hotkeys(0, 0);
    return;
  }

  // Evaluate the real shared forge_app::hotkeys::HotkeyTracker (respects user's Settings -> Controllers -> Hotkeys!).
  if (ui && activeGame && !isLoading) {
    let unionMask = 0;
    for (const p of connected) unionMask |= buildPadMask(p);
    const hLen = ui.ef_poll_game_hotkeys(unionMask, connected.length);
    if (hLen > 0) {
      const poll = readOutJson(hLen) || {};
      blockGameInput = Boolean(poll.block_game);
      if (Boolean(poll.fast_forward_held) !== ffHoldPad) {
        ffHoldPad = Boolean(poll.fast_forward_held);
        syncFastForward();
      }
      if (Array.isArray(poll.triggered)) {
        for (const act of poll.triggered) executeHotkey(act);
      }
    }
    if (!isPaused) {
      // While the bar is open, the controller drives it and the game sees nothing held.
      const barHas = barPad(pad);
      const blocked = blockGameInput;
      blockGameInput = blocked || barHas;
      sendGameInput();
      blockGameInput = blocked;
      return;
    }
  } else {
    blockGameInput = false;
    if (ffHoldPad) {
      ffHoldPad = false;
      syncFastForward();
    }
    const b = (i) => Boolean(pad.buttons[i]?.pressed);
    const guide = b(16) || (b(10) && b(11));
    if (guide && !lastGuideHeld && !activeGame && ui) {
      ui.ef_toggle_settings();
      requestDraw();
    }
    lastGuideHeld = guide;
  }

  if (!ui) return;
  const b = (i) => Boolean(pad.buttons[i]?.pressed);
  const ax = pad.axes[0] || 0;
  const ay = pad.axes[1] || 0;
  const state = [
    b(12) || ay < -0.5, b(13) || ay > 0.5, b(14) || ax < -0.5, b(15) || ax > 0.5,
    b(0), b(1), b(2), b(3), b(4), b(5), b(6), b(7), b(9), b(8),
  ];
  let mask = 0;
  for (let i = 0; i < state.length; i++) if (state[i]) mask |= 1 << i;
  if (padRests) {
    padRests = false;
    ui.ef_pad_rest();
  }
  // The same repeats, locks and rests as in the app.
  if (ui.ef_pad_held(mask)) requestDraw();
  if (ui.ef_capturing()) {
    const capMap = [
      [12, "up"], [13, "down"], [14, "left"], [15, "right"],
      [0, "south"], [1, "east"], [2, "west"], [3, "north"],
      [4, "l1"], [5, "r1"], [6, "l2"], [7, "r2"],
      [9, "start"], [8, "select"], [10, "l3"], [11, "r3"], [16, "guide"],
    ];
    for (const [idx, tok] of capMap) {
      if (b(idx)) {
        const tb = writeUtf8(tok);
        ui.ef_captured_pad(tb.ptr, tb.len);
        tb.free();
        requestDraw();
        return;
      }
    }
    return;
  }
}

// --- The browser's Back, also on a mouse, a phone or a touchpad: it goes back in here, as the
// gamepad's button does, and ends a game. Only where there is nothing to go back from does it leave
// the page. For that, there is an entry of the page's own in the history while there is something. ---

let backIsOurs = false;

function goesBack() {
  return Boolean(activeGame) || !promptOverlay.classList.contains("hidden") || Boolean(ui.ef_goes_back());
}

function keepBack() {
  if (backIsOurs || !goesBack()) return;
  history.pushState({ emuserver: true }, "");
  backIsOurs = true;
}

window.addEventListener("popstate", () => {
  if (!backIsOurs) return;
  backIsOurs = false;
  if (!ui || !goesBack()) {
    // What was open was closed another way: this is meant for the page.
    history.back();
    return;
  }
  if (!promptOverlay.classList.contains("hidden")) promptCancel.click();
  else if (activeGame && !isPaused && !isLoading) exitGame();
  else ui.ef_back();
  keepBack();
  requestDraw();
});

// --- The room over a game that several play: drawn by the app's own code (`room_ui`), laid out as
// SealSkin's room. Its bar takes the bottom of the window from the game. ---

const barCanvas = document.getElementById("bar-canvas");
let barShown = false;
let barInset = 0;
let barTimer = 0;
// The stream's own volume in a room, and whether its sound is off.
const roomSound = { volume: 1, muted: false };

function drawBar() {
  if (!ui) return;
  if (!activeRoom || activeRoom.asks) {
    if (barShown) {
      barShown = false;
      barCanvas.classList.add("hidden");
    }
    if (pickerPlace) {
      pickerPlace = "";
      pickerCanvas.classList.add("hidden");
    }
    setBarInset(0);
    return;
  }
  const { w, h, dpr } = viewport();
  const rows = ui.ef_bar_draw(w, h, dpr);
  if (rows) {
    if (barCanvas.width !== w || barCanvas.height !== h) [barCanvas.width, barCanvas.height] = [w, h];
    // Only the rows that changed: someone who starts to speak is a few lines, and the game's part is none.
    const pixels = new Uint8ClampedArray(uiMemory.buffer, ui.ef_bar_pixels() >>> 0, rows * w * 4);
    barCanvas.getContext("2d").putImageData(new ImageData(pixels, w, rows), 0, ui.ef_bar_row());
    if (!barShown) {
      barShown = true;
      barCanvas.classList.remove("hidden");
    }
    setBarInset(ui.ef_bar_inset() / dpr);
    roomMedia?.place(readOutJson(ui.ef_bar_live_tiles()) || [], dpr);
  }
  if (ui.ef_bar_take_nag?.()) chatBeep();
  clearTimeout(barTimer);
  const next = ui.ef_bar_next_ms();
  if (next) barTimer = setTimeout(drawBar, next);
  takeBar();
}

// The game and its touch controls are fitted above the room's bar.
function setBarInset(css) {
  if (css === barInset) return;
  barInset = css;
  for (const canvas of [gameCanvas, touchCanvas]) canvas.style.height = css ? `calc(100% - ${css}px)` : "";
  layoutGpuCanvas(true);
}

function barSay(words) {
  const said = writeUtf8(words);
  ui.ef_bar_say(said.ptr, said.len);
  said.free();
}

// The touch controls become those of the controller that the game reads now.
function followController(controller) {
  if (!ui) return;
  const cb = writeUtf8(controller || "");
  const changed = ui.ef_game_controller(cb.ptr, cb.len);
  cb.free();
  if (changed) {
    redrawActiveGamePicture();
    syncTouchOverlay(true);
  }
}

function applyRoomSound() {
  if (gainNode) gainNode.gain.value = roomSound.muted ? 0 : roomSound.volume;
}

// The games menu's library on the GPU: the front end's own landing, on a canvas of its own over its
// place in the menu, drawn as the interface is when it changes.
const pickerCanvas = document.getElementById("picker-canvas");
let pickerGpu = null;
let pickerPlace = "";

function startPickerGpu(shaders) {
  try {
    pickerGpu = new InterfacePicture(pickerCanvas, shaders, {
      onBack() {
        ui.ef_picker_gpu(1);
        pickerPlace = "";
      },
      onGone() {
        pickerGpu = null;
        ui.ef_picker_gpu(0);
        pickerCanvas.classList.add("hidden");
      },
    });
    ui.ef_picker_gpu(1);
  } catch (e) {
    console.warn("emuforge: the games menu is drawn by the CPU:", e);
    pickerGpu = null;
  }
}

function drawPicker() {
  if (!ui || !pickerGpu) return;
  const len = ui.ef_picker_rect();
  if (!len) {
    if (pickerPlace) {
      pickerPlace = "";
      pickerCanvas.classList.add("hidden");
    }
    return;
  }
  const [x, y, w, h] = readOutJson(len).map((v) => Math.round(v));
  const place = `${x},${y},${w},${h}`;
  const moved = place !== pickerPlace;
  if (!moved && !ui.ef_picker_changed()) return;
  if (moved) {
    const { dpr } = viewport();
    Object.assign(pickerCanvas.style, { left: `${x / dpr}px`, top: `${y / dpr}px`, width: `${w / dpr}px`, height: `${h / dpr}px` });
    if (pickerCanvas.width !== w || pickerCanvas.height !== h) [pickerCanvas.width, pickerCanvas.height] = [w, h];
    pickerPlace = place;
    pickerCanvas.classList.remove("hidden");
  }
  if (pickerGpu.lost) return;
  const list = ui.ef_picker_frame(w, h);
  pickerGpu.draw(uiMemory.buffer, list >>> 0);
  ui.ef_picker_drawn();
}

// What this browser's decoder takes, asked once, as Selkies' web core asks it: the stream's settings
// offer only that, and what was chosen elsewhere falls back (forge-stream's `caps`).
let decodes = null;
let decodedNames = [];

// Tells the room which encoders this browser decodes, once it is in one and knows: the room shows
// who cannot see the stream, and its host chooses. An unanswered codec counts as decoded, as the
// stream's settings count it.
function sayDecodes() {
  if (!decodes) return;
  sendRoom({ type: "decodes", stuck: (activeStream && worker?.stuck) || undefined, plays: decodedNames.filter((_, n) => decodes.codecs[n] !== false) });
}

// Tells the room which media transport this browser is using so the host sees WebSockets fallbacks.
function sayTransport() {
  if (!activeStream || !worker?.transport) return;
  sendRoom({ type: "transport", transport: worker.transport });
}

let wtProbeState = null; // null | "pending" | true | false

function setWebTransportAvailable(ok) {
  wtProbeState = Boolean(ok);
  if (ui?.ef_set_stream_webtransport) {
    ui.ef_set_stream_webtransport(ok ? 1 : 0);
    requestDraw();
  }
}

async function probeWebTransport(query = "") {
  if (wtProbeState === "pending" || typeof wtProbeState === "boolean") return wtProbeState;
  const host = location.hostname;
  const local = host === "localhost" || host.endsWith(".localhost") || host === "127.0.0.1" || host === "::1";
  if (typeof WebTransport === "undefined" || (location.protocol !== "https:" && !local)) {
    setWebTransportAvailable(false);
    return false;
  }
  wtProbeState = "pending";
  let ok = false;
  let transport = null;
  try {
    const offerUrl = new URL(`api/webtransport/probe${query}`, document.baseURI);
    const resp = await fetch(offerUrl, { method: "POST", credentials: "same-origin" });
    if (resp.ok && resp.status !== 204) {
      const offer = await resp.json();
      if (offer?.ticket && Array.isArray(offer.hashes) && offer.hashes.length) {
        const target = new URL(offerUrl);
        target.protocol = "https:";
        if (typeof offer.port === "number" && offer.port > 0) target.port = String(offer.port);
        target.pathname = `/${offer.ticket}`;
        target.search = "";
        const hexToBytes = (hex) => {
          const out = new Uint8Array(hex.length / 2);
          for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
          return out;
        };
        transport = new WebTransport(target.href, {
          serverCertificateHashes: offer.hashes.map((h) => ({ algorithm: "sha-256", value: hexToBytes(h) })),
        });
        const readyTimer = setTimeout(() => { try { transport.close(); } catch {} }, 2000);
        try {
          await transport.ready;
        } finally {
          clearTimeout(readyTimer);
        }
        try {
          transport.datagrams.incomingHighWaterMark = 4096;
        } catch {}
        const writer = transport.datagrams.writable.getWriter();
        const reader = transport.datagrams.readable.getReader();
        const ping = new Uint8Array([0x0b]);
        let replies = 0;
        ok = await new Promise((resolve) => {
          let done = false;
          const finish = (v) => {
            if (done) return;
            done = true;
            clearTimeout(t);
            resolve(v);
          };
          const t = setTimeout(() => finish(false), 1400);
          (async () => {
            try {
              while (!done) {
                const { value, done: ended } = await reader.read();
                if (ended) return finish(false);
                if (value && value.byteLength >= 1 && value[0] === 0x0b && ++replies >= 5) return finish(true);
              }
            } catch {
              finish(false);
            }
          })();
          (async () => {
            try {
              for (let i = 0; i < 8 && !done; i++) {
                await writer.write(ping);
                await new Promise((r) => setTimeout(r, 20));
              }
            } catch {
              finish(false);
            }
          })();
        });
        try { reader.releaseLock(); } catch {}
        try { writer.releaseLock(); } catch {}
      }
    }
  } catch {
    ok = false;
  } finally {
    try { transport?.close(); } catch {}
  }
  setWebTransportAvailable(ok);
  return ok;
}

async function probeDecodes() {
  const probes = readOutJson(ui.ef_stream_probes()) || [];
  decodedNames = probes.map(([name]) => name);
  const ask = async (codec, codedWidth, codedHeight) => {
    if (!codec) return null;
    if (typeof VideoDecoder === "undefined") return false;
    try {
      return Boolean((await VideoDecoder.isConfigSupported({ codec, codedWidth, codedHeight })).supported);
    } catch {
      return null;
    }
  };
  const codecs = [];
  const fullColor = [];
  for (const [, codec, full] of probes) {
    codecs.push(await ask(codec, 1280, 720));
    fullColor.push(await ask(full, 320, 240));
  }
  decodes = { codecs, full_color: fullColor };
  sayDecodes();
  const said = writeUtf8(JSON.stringify(decodes));
  ui.ef_stream_decodes(said.ptr, said.len);
  said.free();
  requestDraw();
}

// Does what the room's UI asked.
function takeBar(asked = readOutJson(ui.ef_bar_take())) {
  for (const does of asked || []) {
    if (does === "reload") {
      if (activeRoom?.game) openRoomGame(activeRoom, activeRoom.game);
    } else if (does === "fullscreen") {
      applyAppSetting("fullscreen", !currentFullscreenElement());
    } else if (does === "menu") {
      if (!isPaused) setPaused(true);
    } else if (does.room) {
      sendRoom(does.room);
      if (does.room.type === "name") {
        localStorage.setItem("emuserver_room_name", does.room.name);
        if (activeRoom) sessionStorage.setItem(`emuserver_room_joined_${activeRoom.id}`, "1");
      }
    } else if (does.copy !== undefined) {
      const copied = navigator.clipboard?.writeText(does.copy) ?? Promise.reject();
      copied.then(
        () => barSay("Link copied"),
        () => barSay("Could not copy the link"),
      );
    } else if (does.volume !== undefined) {
      roomSound.volume = does.volume;
      applyRoomSound();
    } else if (does.mute !== undefined) {
      roomSound.muted = does.mute;
      applyRoomSound();
    } else if (does.mic !== undefined) {
      roomMedia?.set("mic", does.mic);
    } else if (does.camera !== undefined) {
      roomMedia?.set("camera", does.camera);
    } else if (does.mute_member !== undefined) {
      roomMedia?.mute(does.mute_member, does.off);
    } else if (does.hide_member !== undefined) {
      roomMedia?.hide(does.hide_member, does.off);
    } else if (does === "devices") {
      sayDevices();
    } else if (does.mic_device !== undefined) {
      roomMedia?.choose("mic", does.mic_device);
    } else if (does.camera_device !== undefined) {
      roomMedia?.choose("camera", does.camera_device);
    }
  }
}

// A line of chat from someone else: SealSkin's short beep.
// The chime of a chat line has a context of its own until the game's sound has one, so that it is
// heard before the game makes a sound, and in a room whose game is muted.
let chimeCtx = null;

function chimeContext() {
  if (audioCtx && audioCtx.state !== "closed") return audioCtx;
  if (!chimeCtx || chimeCtx.state === "closed") {
    try {
      chimeCtx = new AudioContext();
    } catch {
      return null;
    }
  }
  return chimeCtx;
}

// A browser lets a page sound only after a press or a key: in a room, the first one lets the chime.
for (const type of ["pointerdown", "keydown"]) {
  window.addEventListener(type, () => {
    if (!activeRoom) return;
    const ctx = chimeContext();
    if (ctx?.state === "suspended") ctx.resume().catch(() => {});
  }, true);
}

// Two soft notes, rising, as a chat app's: each fades in and out, so neither clicks.
function chatBeep() {
  const ctx = chimeContext();
  if (!ctx) return;
  if (ctx.state === "suspended") ctx.resume().catch(() => {});
  const start = ctx.currentTime + 0.01;
  for (const [freq, after] of [[880, 0], [1318.51, 0.075]]) {
    const at = start + after;
    const osc = ctx.createOscillator();
    const env = ctx.createGain();
    osc.type = "sine";
    osc.frequency.value = freq;
    env.gain.value = 0;
    env.gain.setValueAtTime(0, at);
    env.gain.linearRampToValueAtTime(0.14, at + 0.008);
    env.gain.exponentialRampToValueAtTime(0.0001, at + 0.18);
    osc.connect(env).connect(ctx.destination);
    osc.start(at);
    osc.stop(at + 0.2);
  }
}

// The pointer on the room's UI is its own: a press there is not the game's.
for (const [type, kind] of [["pointerdown", 0], ["pointermove", 1], ["pointerup", 2]]) {
  window.addEventListener(type, (e) => {
    if (!activeRoom || !ui || isPaused) return;
    const { dpr } = viewport();
    const taken = ui.ef_bar_pointer(e.clientX * dpr, e.clientY * dpr, kind);
    if (taken && kind !== 1) {
      e.stopPropagation();
      e.preventDefault();
    }
    drawBar();
  }, true);
}
// Outside the window the pointer is over nothing of the bar.
document.documentElement.addEventListener("pointerleave", (e) => {
  if (!activeRoom || !ui || isPaused || e.pointerType === "touch") return;
  ui.ef_bar_pointer(-1, -1, 1);
  drawBar();
});
window.addEventListener("wheel", (e) => {
  if (!activeRoom || !ui || isPaused) return;
  const { dpr } = viewport();
  const lines = e.deltaMode === 1 ? e.deltaY : e.deltaY / 40;
  if (ui.ef_bar_wheel(e.clientX * dpr, e.clientY * dpr, lines)) {
    e.stopPropagation();
    e.preventDefault();
    drawBar();
  }
}, { capture: true, passive: false });

// While the room's UI has the keys they are its, and a line being written takes the text typed. Its
// hotkey (`coop_bar`, F8 and Select + Up by default) gives a controller the UI, and the game back.
window.addEventListener("keydown", (e) => {
  if (!activeRoom || !ui || isPaused) return;
  {
    const state = ui.ef_bar_state();
    if (state === 0) return;
    if (state === 2) {
      const typed = e.key === "Enter" ? "\r" : e.key === "Backspace" ? "\b" : e.key === "Escape" ? "\u001b" : e.key.length === 1 ? e.key : "";
      if (!typed) return;
      const tb = writeUtf8(typed);
      ui.ef_bar_text(tb.ptr, tb.len);
      tb.free();
    } else {
      const button = mapUiKey(e);
      if (button === undefined || button === null) return;
      ui.ef_bar_press(button);
    }
  }
  e.stopPropagation();
  e.preventDefault();
  drawBar();
}, true);

// While the bar is open, a controller's buttons are the bar's.
let barPadHeld = [];
function barPad(pad) {
  if (!activeRoom || !ui || isPaused) return false;
  const b = (i) => Boolean(pad.buttons[i]?.pressed);
  const held = [b(12), b(13), b(14), b(15), b(0), b(1), b(9), b(8)];
  const edge = (i) => held[i] && !barPadHeld[i];
  const open = ui.ef_bar_state() !== 0;
  if (open && !b(8)) {
    const buttons = [BTN.Up, BTN.Down, BTN.Left, BTN.Right, BTN.South, BTN.East, BTN.Start];
    buttons.forEach((button, i) => edge(i) && ui.ef_bar_press(button));
    drawBar();
  }
  barPadHeld = held;
  return open;
}

function loop() {
  presentPendingGpuFrames();
  if (ui && !lockedOut) {
    keepBack();
    syncClock();
    pollGamepad();
    // The room's UI is drawn again only when it changed (`ef_bar_draw` gives 0 otherwise).
    if (activeRoom || barShown) drawBar();
    if (pickerGpu && (activeRoom || pickerPlace)) drawPicker();
    if (!activeGame || isPaused) showPictures();
    if (((!activeGame || isPaused || isLoading) && ui.ef_changed()) || drawWanted) drawInterface();
  }
  requestAnimationFrame(loop);
}

function typeText(text) {
  const tb = writeUtf8(text);
  ui.ef_text(tb.ptr, tb.len);
  tb.free();
  requestDraw();
}

function mapUiKey(e) {
  switch (e.code) {
    case "ArrowUp": case "KeyW": return BTN.Up;
    case "ArrowDown": case "KeyS": return BTN.Down;
    case "ArrowLeft": case "KeyA": return BTN.Left;
    case "ArrowRight": case "KeyD": return BTN.Right;
    case "Enter": case "NumpadEnter": case "KeyZ": return BTN.South;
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

// What each player holds, by the mapping of the app's Controls (keyboard, touch, and gamepads).
function computeGameInput() {
  const pads = [...(navigator.getGamepads?.() || [])].filter((p) => p?.connected).map(padState);
  const held = writeUtf8(JSON.stringify({ keys: [...keyHeld], pads }));
  const length = ui.ef_game_input(held.ptr, held.len);
  held.free();
  const players = readOutJson(length) || [];
  if (players[0]) {
    const [lt = 0, rt = 0] = players[0][2] || [0, 0];
    players[0][2] = [keyHeld.has("KeyQ") ? 1 : lt, keyHeld.has("KeyE") ? 1 : rt];
  }
  return players;
}

function padState(p) {
  // Up is above zero, as for the app.
  const [lx = 0, ly = 0, rx = 0, ry = 0] = p.axes;
  return {
    buttons: buildPadMask(p),
    sticks: [lx, -ly, rx, -ry],
    triggers: [p.buttons[6]?.value ?? 0, p.buttons[7]?.value ?? 0],
  };
}

function sendGameInput() {
  if (!worker) return;
  const players = blockGameInput ? lastInputs.map(() => [0, [0, 0, 0, 0], [0, 0]]) : computeGameInput();
  // One whose gamepad is gone holds nothing any more.
  while (players.length < lastInputs.length) players.push([0, [0, 0, 0, 0], [0, 0]]);
  players.forEach(([buttons, axes, triggers = [0, 0]], player) => {
    const tr = blockGameInput ? [0, 0] : triggers;
    const key = `${buttons}:${axes}:${tr}`;
    if (key === lastInputs[player]) return;
    lastInputs[player] = key;
    worker.postMessage({ type: "input", player, buttons, axes, triggers: tr });
  });
  syncTouchOverlay(false);
}

function attachInputListeners() {
  window.addEventListener("resize", resizeCanvas);
  window.visualViewport?.addEventListener("resize", resizeCanvas);

  window.addEventListener("keydown", (e) => {
    if (lockedOut || !loginOverlay.classList.contains("hidden") || !promptOverlay.classList.contains("hidden")) return;
    // The browser's own Back and Forward.
    if (e.altKey && (e.code === "ArrowLeft" || e.code === "ArrowRight")) return;
    if (activeGame && !isLoading && ui) {
      const cb = writeUtf8(e.code);
      const hkLen = ui.ef_hotkey_for_key(cb.ptr, cb.len, e.altKey ? 1 : 0);
      cb.free();
      if (hkLen > 0) {
        const act = decoder.decode(readOutBytes(hkLen));
        if (act === "fast_forward_hold") {
          e.preventDefault();
          if (!ffHoldKey) {
            ffHoldKey = true;
            syncFastForward();
          }
          return;
        }
        if (act === "menu" || !e.repeat) {
          e.preventDefault();
          executeHotkey(act);
          return;
        }
      }
      if (!isPaused) {
        keyHeld.add(e.code);
        sendGameInput();
        if (["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Space", "Tab"].includes(e.code)) {
          e.preventDefault();
        }
        return;
      }
    }
    if (!ui) return;
    if (!isPaused && ui.ef_capturing()) {
      e.preventDefault();
      if (e.code === "Escape") {
        ui.ef_press(BTN.East);
      } else {
        const kb = writeUtf8(e.code);
        ui.ef_captured_key(kb.ptr, kb.len);
        kb.free();
      }
      requestDraw();
      return;
    }
    if (!isPaused && ((e.ctrlKey && e.code === "KeyF") || (!ui.ef_typing() && e.key === "/"))) {
      e.preventDefault();
      ui.ef_find();
      requestDraw();
      return;
    }
    // While text is typed, the keys are the app's own: Backspace deletes, and Ctrl+Backspace or
    // Ctrl+U deletes it all. What is pasted comes as an event of its own.
    if (!isPaused && ui.ef_typing()) {
      const held = e.ctrlKey || e.metaKey;
      if (held && (e.code === "KeyV" || e.code === "Insert")) return;
      if (e.shiftKey && e.code === "Insert") return;
      let text = null;
      if (held && (e.code === "Backspace" || e.code === "KeyU")) text = "\x15";
      else if (e.code === "Backspace") text = "\x08";
      else if (!held && !e.altKey && e.key.length === 1) text = e.key;
      if (text !== null) {
        e.preventDefault();
        typeText(text);
        return;
      }
    }
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const btn = mapUiKey(e);
    if (btn !== null) {
      e.preventDefault();
      if (e.repeat && btn > BTN.Right && (btn < BTN.L1 || btn > BTN.R2)) return;
      ui.ef_press(btn);
      flushUserGestureActions();
      requestDraw();
    }
  });

  window.addEventListener("paste", (e) => {
    const text = e.clipboardData?.getData("text/plain");
    if (!text || !ui || isPaused || e.target === keyInput || e.target === promptInput || !ui.ef_typing()) return;
    e.preventDefault();
    typeText(text);
  });

  document.addEventListener("fullscreenchange", syncBrowserFullscreenState);
  document.addEventListener("webkitfullscreenchange", syncBrowserFullscreenState);

  window.addEventListener("keyup", (e) => {
    keyHeld.delete(e.code);
    if (ui && ffHoldKey) {
      const cb = writeUtf8(e.code);
      const hkLen = ui.ef_hotkey_for_key(cb.ptr, cb.len, 0);
      cb.free();
      if (hkLen > 0 && decoder.decode(readOutBytes(hkLen)) === "fast_forward_hold") {
        ffHoldKey = false;
        syncFastForward();
      }
    }
    if (activeGame && worker && !isPaused) sendGameInput();
  });

  feCanvas.addEventListener("pointermove", (e) => {
    if (!ui || (activeGame && !isPaused && !isLoading)) return;
    const [x, y] = canvasPoint(e);
    if (e.pointerType === "touch") {
      syncClock();
      if (ui.ef_touch(1, e.pointerId, x, y)) requestDraw();
      return;
    }
    if (dragging) {
      ui.ef_drag(1, x, y);
      requestDraw();
      return;
    }
    const interactive = ui.ef_hover(x, y);
    feCanvas.style.cursor = interactive ? "pointer" : "default";
    if (ui.ef_changed()) requestDraw();
  });

  feCanvas.addEventListener("pointerleave", (e) => {
    if (!ui || e.pointerType === "touch") return;
    ui.ef_hover_leave();
    feCanvas.style.cursor = "default";
    if (ui.ef_changed()) requestDraw();
  });

  feCanvas.addEventListener("pointerdown", (e) => {
    if (!ui || (activeGame && !isPaused && !isLoading)) return;
    syncClock();
    lastPointerType = e.pointerType;
    feCanvas.focus({ preventScroll: true });
    const [x, y] = canvasPoint(e);
    if (e.pointerType === "touch") {
      lastTouchAt = performance.now();
      try { feCanvas.setPointerCapture(e.pointerId); } catch {}
      if (ui.ef_touch(0, e.pointerId, x, y)) requestDraw();
      return;
    }
    if (e.button === 0 && ui.ef_drag(0, x, y)) {
      dragging = true;
      try { feCanvas.setPointerCapture(e.pointerId); } catch {}
      requestDraw();
      return;
    }
    const how = e.button === 2 ? 2 : 0;
    ui.ef_point(x, y, how);
    flushUserGestureActions();
    requestDraw();
  });

  feCanvas.addEventListener("pointerup", (e) => {
    if (!ui) return;
    const [x, y] = canvasPoint(e);
    if (e.pointerType === "touch") {
      syncClock();
      lastTouchAt = performance.now();
      if (ui.ef_touch(2, e.pointerId, x, y)) {
        flushUserGestureActions();
        requestDraw();
      }
      return;
    }
    if (dragging) {
      dragging = false;
      ui.ef_drag(2, x, y);
      flushUserGestureActions();
      requestDraw();
    }
  });

  feCanvas.addEventListener("pointercancel", (e) => {
    if (!ui) return;
    const [x, y] = canvasPoint(e);
    if (e.pointerType === "touch") {
      syncClock();
      if (ui.ef_touch(3, e.pointerId, x, y)) requestDraw();
      return;
    }
    if (dragging) {
      dragging = false;
      ui.ef_drag(2, x, y);
      requestDraw();
    }
  });

  feCanvas.addEventListener("dblclick", (e) => {
    if (!ui || (activeGame && !isPaused && !isLoading)) return;
    if (lastPointerType === "touch" || performance.now() - lastTouchAt < 500) return;
    const [x, y] = canvasPoint(e);
    ui.ef_point(x, y, 1);
    flushUserGestureActions();
    requestDraw();
  });

  feCanvas.addEventListener("contextmenu", (e) => e.preventDefault());

  feCanvas.addEventListener("wheel", (e) => {
    if (!ui || (activeGame && !isPaused && !isLoading)) return;
    e.preventDefault();
    const { dpr } = viewport();
    const [x, y] = canvasPoint(e);
    if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      ui.ef_scroll_x(x, y, e.deltaX * dpr);
    } else {
      ui.ef_scroll(e.deltaY * dpr);
    }
    requestDraw();
  }, { passive: false });

  // Pointer / touch forwarding: mouse & disabled-touch go straight to cores (DS touchscreen,
  // light-guns, mice); multi-touch drives the shared per-console virtual touch controller.
  const sendGamePointer = (e, left, right) => {
    if (!activeGame || !worker || isPaused) return;
    worker.postMessage({
      type: "pointer",
      dot: gameDotAt(e.clientX, e.clientY),
      buttons: [Boolean(left), Boolean(right)],
    });
  };
  const handleGameTouch = (phase, e) => {
    if (!ui || !activeGame || !worker || isPaused || isLoading) return false;
    const [w, h] = ensureGameCanvasSize();
    const [x, y] = gameCanvasPoint(e);
    const flags = ui.ef_game_touch(phase, e.pointerId, x, y, w, h, coreAspect || 4 / 3, squareAspect || coreAspect || 4 / 3);
    if (flags & 8) return false; // touch controls disabled for this system: fall through to core pointer
    if (flags & 1) {
      sendGameInput();
      setPaused(true);
      return true;
    }
    if (flags & 4) {
      redrawActiveGamePicture();
      syncTouchOverlay(true);
    }
    if (flags & 2) {
      sendGameInput();
    }
    return true;
  };
  gameCanvas.addEventListener("pointerdown", (e) => {
    if (audioCtx?.state === "suspended") audioCtx.resume().catch(() => {});
    if (e.pointerType === "touch") {
      try { gameCanvas.setPointerCapture(e.pointerId); } catch {}
      if (handleGameTouch(0, e)) return;
    }
    sendGamePointer(e, e.button === 0, e.button === 2);
  });
  gameCanvas.addEventListener("pointermove", (e) => {
    if (e.pointerType === "touch") {
      if (handleGameTouch(1, e)) return;
    }
    sendGamePointer(e, (e.buttons & 1) !== 0, (e.buttons & 2) !== 0);
  });
  gameCanvas.addEventListener("pointerup", (e) => {
    if (e.pointerType === "touch") {
      if (handleGameTouch(2, e)) return;
    }
    sendGamePointer(e, false, false);
  });
  gameCanvas.addEventListener("pointercancel", (e) => {
    if (e.pointerType === "touch") {
      if (handleGameTouch(3, e)) return;
    }
    sendGamePointer(e, false, false);
  });
  gameCanvas.addEventListener("contextmenu", (e) => e.preventDefault());

  const releaseGameTouch = () => {
    if (!ui || !activeGame || isPaused) return;
    ui.ef_game_touch_clear();
    sendGameInput();
  };
  window.addEventListener("blur", releaseGameTouch);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) releaseGameTouch();
  });
}

function currentFullscreenElement() {
  return document.fullscreenElement || document.webkitFullscreenElement || null;
}

function requestBrowserFullscreen() {
  const el = document.documentElement;
  const fn = el.requestFullscreen || el.webkitRequestFullscreen;
  if (typeof fn !== "function") {
    syncBrowserFullscreenState();
    return;
  }
  try {
    const res = fn.call(el);
    if (res && typeof res.then === "function") {
      res.then(syncBrowserFullscreenState, syncBrowserFullscreenState);
    }
  } catch {
    syncBrowserFullscreenState();
  }
}

function exitBrowserFullscreen() {
  const fn = document.exitFullscreen || document.webkitExitFullscreen;
  if (typeof fn !== "function") {
    syncBrowserFullscreenState();
    return;
  }
  try {
    const res = fn.call(document);
    if (res && typeof res.then === "function") {
      res.then(syncBrowserFullscreenState, syncBrowserFullscreenState);
    }
  } catch {
    syncBrowserFullscreenState();
  }
}

function syncBrowserFullscreenState() {
  const active = Boolean(currentFullscreenElement());
  appSettings.fullscreen = active;
  ui?.ef_fullscreen_changed(active ? 1 : 0);
  drawBar();
  resizeCanvas();
  requestDraw();
}

function applyAppSetting(id, value) {
  if (id in appSettings && id !== "fullscreen") appSettings[id] = value;
  if (id === "fullscreen") {
    const want = Boolean(value);
    const active = Boolean(currentFullscreenElement());
    appSettings.fullscreen = active;
    if (want && !active) {
      requestBrowserFullscreen();
    } else if (!want && active) {
      exitBrowserFullscreen();
    } else {
      syncBrowserFullscreenState();
    }
  } else if (id === "aspect" || id === "integer_scale") {
    // The menu's session has them, which says where the picture is.
    redrawActiveGamePicture();
    syncStreamViewport();
  } else if (id === "volume" && gainNode) {
    const v = Math.max(0, Math.min(1, Number(value) / 100));
    gainNode.gain.value = v;
  }
}

// Browsers have worklets only over HTTPS or on this computer. Elsewhere the page itself gives the
// device its samples, with somewhat more delay.
function plainAudioNode(ctx) {
  const node = ctx.createScriptProcessor(1024, 0, 2);
  const queue = [];
  let [at, waiting] = [0, 0];
  const take = ({ pcm }) => {
    const samples = new Int16Array(pcm);
    queue.push(samples);
    waiting += samples.length / 2;
    // It does not fall behind: what is too old is left out.
    while (waiting > ctx.sampleRate / 5 && queue.length > 1) {
      waiting -= queue.shift().length / 2 - at;
      at = 0;
    }
  };
  node.onaudioprocess = ({ outputBuffer }) => {
    const [left, right] = [outputBuffer.getChannelData(0), outputBuffer.getChannelData(1)];
    for (let i = 0; i < left.length; i++) {
      const now = queue[0];
      if (!now) {
        left[i] = right[i] = 0;
        continue;
      }
      left[i] = now[at * 2] / 32768;
      right[i] = now[at * 2 + 1] / 32768;
      at++;
      waiting--;
      if (at * 2 >= now.length) {
        queue.shift();
        at = 0;
      }
    }
  };
  // It is spoken to as a worklet is.
  Object.defineProperty(node, "port", { value: { postMessage: take } });
  return node;
}

async function initAudio(sampleRate) {
  try {
    audioCtx = new AudioContext({ sampleRate: Math.round(sampleRate || 48000) });
    if (audioCtx.audioWorklet) {
      await audioCtx.audioWorklet.addModule("audio-worklet.js");
      audioNode = new AudioWorkletNode(audioCtx, "emuforge-audio", { outputChannelCount: [2] });
    } else {
      audioNode = plainAudioNode(audioCtx);
    }
    gainNode = audioCtx.createGain();
    gainNode.gain.value = Math.max(0, Math.min(1, Number(appSettings.volume) / 100));
    audioNode.connect(gainNode);
    gainNode.connect(audioCtx.destination);
    roomMedia?.soundChanged();
    if (audioCtx.state === "suspended") await audioCtx.resume();
  } catch (e) {
    console.warn("there is no sound:", e);
    toast(t("toast.noSound"));
  }
}

async function uploadSave(gameId, kind, bytes, note = "auto") {
  if (!bytes || !bytes.byteLength) return;
  const isState = kind === "state";
  if (isState && cancelledWorkerSaveSeq > 0 && pendingWorkerSaveSeq === 0) {
    cancelledWorkerSaveSeq = 0;
    return;
  }
  const opSeq = isState ? stateOpSeq : 0;
  const signal = isState ? stateOpAbort?.signal : undefined;
  if (isState) pendingWorkerSaveSeq = 0;
  const slotMatch = /^slot-(\d)$/.exec(note)?.[1];
  try {
    if (!canSyncSaves()) {
      const slot = isState ? (slotMatch ? Number(slotMatch) : note || "state") : 0;
      if (isState && stateBusy && opSeq === stateOpSeq) {
        showStateBusy(
          slotMatch ? t("stateBusy.savingSlot", { slot: slotMatch }) : t("stateBusy.saving"),
          t("stateBusy.savingLocalDetail", { size: fmtBytes(bytes.byteLength) }),
        );
      }
      if (signal?.aborted) return;
      const picture = isState ? await captureGameThumbnail().catch(() => null) : null;
      if (signal?.aborted) return;
      await localSavePut(activeProfileId(), gameId, kind, slot, {
        bytes,
        note,
        core: coreHello?.emulator?.id || activeGame?.emulator_id || "",
        build: coreHello?.emulator?.commit || coreHello?.emulator?.version || "",
        device: deviceName(),
        picture,
      });
      if (signal?.aborted) return;
      const msg =
        isState
          ? slotMatch
            ? t("toast.savedSlot", { slot: slotMatch })
            : t("toast.savedSlot", { slot: 0 })
          : "Game saved locally";
      if (isState) {
        if (isPaused) {
          if (stateBusy && opSeq === stateOpSeq) {
            showStateBusy(
              slotMatch ? t("stateBusy.savingSlot", { slot: slotMatch }) : t("stateBusy.saving"),
              t("stateBusy.finishingDetail"),
            );
          }
          await refreshSlots().catch(() => {});
        }
        onStateSaved?.();
      } else {
        saveSize = bytes.byteLength;
      }
      if (isPaused) menuTold(msg);
      else if (note !== "auto") toast(msg);
      return;
    }
    if (isState && stateBusy && opSeq === stateOpSeq) {
      showStateBusy(
        slotMatch ? t("stateBusy.uploadingSlot", { slot: slotMatch }) : t("stateBusy.uploading"),
        t("stateBusy.uploadingDetail", { size: fmtBytes(bytes.byteLength) }),
      );
    }
    if (signal?.aborted) return;
    // A slot's state is written over, by whoever had it.
    const old = isState && note.startsWith("slot-") ? (await stateSlots()).get(note)?.id : undefined;
    if (signal?.aborted) return;
    const res = await fetch(
      `api/games/${encodeURIComponent(gameId)}/saves?kind=${encodeURIComponent(kind)}&note=${encodeURIComponent(note)}&core=${encodeURIComponent(coreHello?.emulator?.id || activeGame?.emulator_id || "")}&build=${encodeURIComponent(coreHello?.emulator?.commit || coreHello?.emulator?.version || "")}&device=${encodeURIComponent(deviceName())}&session=${playSession}&replaces=${old || 0}`,
      {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/octet-stream" },
        body: bytes,
        signal,
      },
    );
    if (!res.ok) {
      throw new Error(`HTTP ${res.status}`);
    }
    const meta = await res.json();
    if (signal?.aborted) return;
    const msg =
      isState
        ? slotMatch
          ? t("toast.savedSlot", { slot: slotMatch })
          : t("toast.savedSlot", { slot: 0 })
        : "Game saved";
    if (isState) {
      if (stateBusy && opSeq === stateOpSeq) {
        showStateBusy(
          slotMatch ? t("stateBusy.uploadingSlot", { slot: slotMatch }) : t("stateBusy.uploading"),
          t("stateBusy.finishingDetail"),
        );
      }
      await bringPicture(meta.id).catch(() => {});
      if (signal?.aborted) return;
      if (isPaused) await refreshSlots().catch(() => {});
      onStateSaved?.();
    } else {
      saveSize = bytes.byteLength;
    }
    if (isPaused) menuTold(msg);
    else if (note !== "auto") toast(msg);
  } catch (e) {
    if (e?.name === "AbortError" || e instanceof StateCancelledError) return;
    if (isState && onStateSaved) {
      onStateSaved(e);
    }
    const errText = t("toast.saveFailed", { error: e.message || String(e) });
    if (isPaused) menuTold(errText);
    else toast(errText);
  }
}

// The systems with discs. What a disc's core reads is fetched as it is needed (`FileReader`); a disc in
// a ZIP can only be unpacked from its start, so that is fetched whole.
const DISC_SYSTEMS = new Set(["psx", "ps2", "dc", "gc", "md", "pcengine", "neogeo"]);
const isStreamed = (game) => DISC_SYSTEMS.has(game?.system) && /\.(chd|cue|gdi|cdi|iso|m3u)$/i.test(game.file);

// What the worker opens a game from: its files, with where they are read, or its bytes.
async function gameSource(game, id, onProgress, signal) {
  if (isStreamed(game)) {
    const at = `api/games/${encodeURIComponent(id)}/files`;
    const files = await apiJson(at);
    const version = encodeURIComponent(`${game.size}-${game.modified}`);
    return {
      name: files[0].name,
      files: files.map(({ name, size }) => ({
        name,
        size,
        url: address(`${at}/${name.split("/").map(encodeURIComponent).join("/")}?v=${version}`),
      })),
    };
  }
  const { buf } = await fetchRomCached(id, game ? `${game.size}-${game.modified}` : "0", onProgress, signal);
  return { name: game?.file, bytes: buf, isDisc: DISC_SYSTEMS.has(game?.system) && /\.zip$/i.test(game.file) };
}

// The arcade sets of the same parent: a clone's ZIP often has only the chips that differ.
async function setsBeside(game, signal) {
  if (game?.system !== "arcade" || !game.game) return undefined;
  const files = {};
  for (const other of gamesById.values()) {
    if (other.system !== "arcade" || other.file === game.file || other.game?.id !== game.game.id) continue;
    const { buf } = await fetchRomCached(other.id, `${other.size}-${other.modified}`, undefined, signal);
    files[other.file] = new Uint8Array(buf);
  }
  return files;
}

// The core of a game that starts. One that the server is still getting is waited for, as long as the
// player does.
async function coreOf(req) {
  while (activeGame === req) {
    const core = coresById.get(req.emulator_id);
    if (!core) throw new Error(`the server has no ${req.emulator_id} for browsers yet`);
    if (!core.coming) return core;
    setLoading({
      title: req.title,
      system: req.system,
      emulator_id: req.emulator_id,
      phase: "The server gets the emulator...",
      progress: 0,
      detail: "",
    });
    await new Promise((done) => setTimeout(done, 1000));
    await refreshLibrary();
  }
  return null;
}

// The page's title and icon are the game's and its emulator's while one runs.
const pageIcon = document.getElementById("page-icon");
const ownPage = { title: document.title, icon: pageIcon.href };
const iconsOfCores = new Map();

function iconOf(emulator) {
  if (!iconsOfCores.has(emulator)) {
    const id = writeUtf8(emulator);
    const length = ui.ef_emulator_icon(id.ptr, id.len);
    id.free();
    const picture = length ? new Blob([readOutBytes(length).slice()], { type: "image/png" }) : null;
    iconsOfCores.set(emulator, picture ? URL.createObjectURL(picture) : ownPage.icon);
  }
  return iconsOfCores.get(emulator);
}

function showInTab(game) {
  document.title = game?.title || ownPage.title;
  pageIcon.href = game ? iconOf(game.emulator_id) : ownPage.icon;
}

function shouldStreamGame(req) {
  if (!streamCaps.streaming_available) return false;
  const nativeSet = new Set(streamCaps.native_cores || []);
  if (!nativeSet.has(req.emulator_id)) return false;
  if (req.mode === "stream" || req.mode === "multi") return true;
  if (req.mode === "local") return !wasmCoresById.has(req.emulator_id);
  const hasWasm = wasmCoresById.has(req.emulator_id);
  const defaultStream = new Set(streamCaps.default_stream_systems || ["xbox", "ps2", "gc", "nx2"]);
  return !hasWasm || defaultStream.has(req.system);
}

async function startStreamedGame(req) {
  setLoading({
    title: req.title,
    system: req.system,
    emulator_id: req.emulator_id,
    phase: "Starting server stream...",
    progress: 0.25,
    detail: streamCaps.gpu_available ? "Zero-copy GPU pipeline" : "CPU stream pipeline",
  });
  const coming = new AbortController();
  stopLoading = () => coming.abort();
  try {
    const res = await fetch("api/rooms", {
      method: "POST",
      credentials: "same-origin",
      signal: coming.signal,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        game_id: req.game_id,
        stream_settings: req.stream_settings || {},
        listed: req.mode === "multi",
      }),
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({}));
      throw new Error(err.error || `Stream launch failed (${res.status})`);
    }
    const opened = await res.json();
    if (activeGame !== req) {
      fetch(`api/rooms/${encodeURIComponent(opened.room)}`, { method: "DELETE", credentials: "same-origin" }).catch(() => {});
      return;
    }
    fetch(`api/plays/${encodeURIComponent(req.game_id)}`, { method: "POST", credentials: "same-origin" }).catch(() => {});
    openRoom(opened.room, { req, stream: opened.stream });
  } catch (e) {
    if (activeGame !== req) return;
    exitGame(String(e.message || e));
  }
}

// The game of a room that someone else hosts is what is played now.
function openGameOfRoom(req) {
  activeGame = req;
  coreAspect = 0;
  squareAspect = 0;
  coreHello = null;
  lastInputs = [];
  keyHeld.clear();
  isPaused = false;
  fastForward = false;
}

// Comes into a room by its link, as the page opens.
function joinRoom(roomId, invite = null, title = "Room") {
  const req = { game_id: "", title, system: "", emulator_id: "" };
  openGameOfRoom(req);
  setLoading({
    title,
    system: "",
    emulator_id: "",
    phase: "Joining the room...",
    progress: 0.5,
    detail: "",
  });
  openRoom(roomId, { req, invite });
}

// The room of the game: its socket says who is there, the seats, the chat and the game, and the menu shows
// it (`ef_room_heard`). A new game of the room is opened in place of the last.
let activeRoom = null;
let roomMedia = null;

function stopRoomMedia() {
  roomMedia?.stop();
  roomMedia = null;
}

function createRoomMedia(socket) {
  stopRoomMedia();
  roomMedia = new RoomMedia(socket, {
    game: () => audioCtx,
    cameras: document.getElementById("bar-cameras"),
    live(member, on) {
      ui?.ef_bar_live(member, on ? 1 : 0);
    },
    speaking(member, on) {
      ui?.ef_bar_speaking(member, on ? 1 : 0);
    },
    say(words) {
      if (!ui) return;
      barSay(words);
      // The menu covers the bar.
      if (isPaused) menuTold(words);
    },
    state({ camera, mic }) {
      ui?.ef_bar_set_local_media(camera ? 1 : 0, mic ? 1 : 0);
      sendRoom({ type: "media", camera, mic });
    },
  });
}

async function sayDevices() {
  const devices = await roomMedia?.devices();
  if (!devices || !ui) return;
  const said = writeUtf8(JSON.stringify(devices));
  ui.ef_bar_devices(said.ptr, said.len);
  said.free();
  drawBar();
}

const NO_ROOM = "This room has ended, or the invite link is no longer valid.";

function openRoom(id, { req, invite = null, stream = null, wants = null, asks = false }) {
  const url = new URL(`api/rooms/${encodeURIComponent(id)}/ws`, document.baseURI);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.searchParams.set("client", "web");
  if (invite) url.searchParams.set("invite", invite);
  if (wants) url.searchParams.set("wants", wants);
  // Someone signed in goes by their profile's name; a guest by the one they chose.
  const name = localStorage.getItem("emuserver_room_name");
  if (name && !signedIn) url.searchParams.set("name", name);
  // The socket is a worker's, which keeps the webcams and the voices that come over it from this thread.
  const ws = new RoomSocket(url);
  createRoomMedia(ws);
  const room = { id, ws, req, invite, stream, asks, ticket: null, generation: 0, isHost: false, changing: false };
  activeRoom = room;
  ws.onmessage = (ev) => {
    if (activeRoom === room) roomHeard(room, ev.data);
  };
  ws.onclose = () => {
    if (activeRoom !== room) return;
    activeRoom = null;
    stopRoomMedia();
    ui?.ef_room_left();
    if (room.asks) {
      tellRooms({ said: "The room is not there any more, or the connection was lost" });
    } else if (!room.ticket && signedIn) {
      exitGame("");
      toast(NO_ROOM, 6000);
    } else if (activeGame || !signedIn) {
      exitGame(room.ticket ? "You left the room" : NO_ROOM);
    }
  };
}

function leaveRoom() {
  stopRoomMedia();
  const room = activeRoom;
  if (!room) return;
  activeRoom = null;
  ui?.ef_room_left();
  room.ws.onclose = null;
  room.ws.close();
}

function sendRoom(message) {
  if (activeRoom?.ws.readyState === WebSocket.OPEN) activeRoom.ws.send(JSON.stringify(message));
}

// The games that the host can change to, by name.
function roomGames() {
  return [...gamesById.values()]
    .filter((g) => g.game)
    .map((g) => [g.id, (g.file || g.id).replace(/\.[^.]+$/, "")])
    .sort((a, b) => a[1].localeCompare(b[1]));
}

function roomHeard(room, text) {
  let msg;
  try {
    msg = JSON.parse(text);
  } catch {
    return;
  }
  if (room.asks) {
    // Nothing is in the way of the screen yet, which says how it goes.
    if (msg.type === "waiting") return tellRooms({ waiting: msg.text });
    if (msg.type === "ended") {
      leaveRoom();
      return tellRooms({ said: msg.reason });
    }
    if (msg.type !== "welcome") return;
    room.asks = false;
    tellRooms({ left: {} });
    openGameOfRoom(room.req);
  }
  if (ui) {
    const address = `${location.origin}${location.pathname}`;
    const heard = writeUtf8(JSON.stringify({ message: msg, address, games: msg.type === "welcome" ? roomGames() : [] }));
    const len = ui.ef_room_heard(heard.ptr, heard.len);
    heard.free();
    const said = len ? readOutJson(len) : null;
    // The room's UI shows what the room says; the menu says it while it is open.
    if (said?.toast && msg.type !== "ended" && isPaused) menuTold(said.toast);
    if (said?.beep) chatBeep();
    // Someone who came by a link chooses their name once in a tab, as in SealSkin's room.
    if (msg.type === "welcome" && room.invite && !signedIn && !sessionStorage.getItem(`emuserver_room_joined_${room.id}`)) {
      const me = msg.room.members.find((m) => m.id === msg.you);
      const suggested = writeUtf8(localStorage.getItem("emuserver_room_name") || me?.name || "");
      ui.ef_bar_ask_name(suggested.ptr, suggested.len);
      suggested.free();
    }
    if (msg.type === "welcome") ui.ef_bar_utc_offset(-new Date().getTimezoneOffset());
    if (msg.type === "welcome") {
      sayDecodes();
      sayTransport();
      if (msg.room?.webtransport) {
        probeWebTransport(`?room=${encodeURIComponent(room.id)}&ticket=${encodeURIComponent(msg.ticket)}`);
      } else {
        setWebTransportAvailable(false);
      }
    }
    // The host's theme is the room's: its guests see the room as the host does.
    if (msg.type === "welcome" && msg.links) {
      const len = ui.ef_theme_lines();
      if (len) sendRoom({ type: "theme", lines: decoder.decode(readOutBytes(len)) });
    }
    syncDirtyState();
    drawBar();
  }
  if (msg.room) {
    if (msg.type === "welcome") room.you = msg.you;
    roomMedia?.heard(msg.room, room.you);
    room.people = msg.room.members.length;
    room.seats = msg.room.seats;
    room.members = msg.room.members;
    room.speaker = msg.room.speaker ?? null;
  }
  if (msg.type === "chat") (room.chat ||= []).push(msg.text);
  if (msg.type === "waiting") {
    setLoading({
      title: room.req?.title || "Room",
      system: "",
      emulator_id: "",
      phase: msg.text || "Waiting for the host...",
      progress: 0.5,
      detail: "Press Cancel or close to leave",
    });
  } else if (msg.type === "welcome") {
    room.ticket = msg.ticket;
    room.isHost = Boolean(msg.links);
    room.generation = msg.room.game.generation;
    openRoomGame(room, msg.room.game);
  } else if (msg.type === "state") {
    const game = msg.room.game;
    if (msg.room.changing && !room.changing) toast(t("toast.startingNextGame"));
    room.changing = Boolean(msg.room.changing);
    if (game.generation !== room.generation) {
      room.generation = game.generation;
      openRoomGame(room, game);
    }
  } else if (msg.type === "ended") {
    activeRoom = null;
    stopRoomMedia();
    ui?.ef_room_left();
    room.ws.onclose = null;
    room.ws.close();
    if (!room.ticket && signedIn) {
      exitGame("");
      toast(msg.reason || t("toast.requestDenied"));
    } else if (activeGame || !signedIn) {
      exitGame(msg.reason);
    }
  }
}

// Opens the room's game now, in place of the one before.
async function openRoomGame(room, game) {
  room.game = game;
  if (worker) {
    const old = worker;
    worker = null;
    old.detach?.();
  }
  const req = activeGame || room.req;
  Object.assign(req, { game_id: game.id, title: game.title, system: game.system });
  showInTab(req);
  let stream = room.stream;
  if (room.isHost && (!stream || stream.game_id !== game.id)) {
    stream = (await apiJson(`api/rooms/${encodeURIComponent(room.id)}`).catch(() => null))?.stream || stream;
    room.stream = stream;
  }
  if (activeRoom !== room) return;
  req.emulator_id = stream?.emulator_id || req.emulator_id;
  setLoading({ title: game.title, system: game.system, emulator_id: req.emulator_id, phase: "Joining the game...", progress: 0.6, detail: "" });
  attachStreamSession(req, stream || { id: room.id, title: game.title, system: game.system, width: 640, height: 480 }, null, room.isHost);
}

function attachStreamSession(req, summary, invite, isHost) {
  activeStream = { ...summary, isHost, invite };
  mangoHud.setStreamMeta(activeStream);
  const id = encodeURIComponent(summary.id);
  const room = activeRoom;
  const roomId = room && encodeURIComponent(room.id);
  const ticket = room && encodeURIComponent(room.ticket);
  const wantWt = wtProbeState === true
    && String(req?.stream_settings?.stream_transport || "").toLowerCase() === "webtransport";
  const sw = new StreamWorker(summary, {
    paths: room
      ? {
          media: `api/rooms/${roomId}/media?ticket=${ticket}`,
          wtOffer: `api/rooms/${roomId}/webtransport?ticket=${ticket}`,
          wtLine: `api/rooms/${roomId}/webtransport/line`,
          game: `api/rooms/${roomId}/game?ticket=${ticket}`,
          save: isHost ? `api/streams/${id}/save` : null,
          end: isHost ? `api/rooms/${roomId}` : null,
        }
      : {
          media: `api/streams/${id}/ws`,
          wtOffer: `api/streams/${id}/webtransport`,
          wtLine: `api/streams/${id}/webtransport/line`,
          game: `api/streams/${id}/game`,
          save: `api/streams/${id}/save`,
          end: `api/streams/${id}`,
        },
    invite,
    isHost,
    transport: wantWt ? "webtransport" : "websockets",
    onTransport() {
      if (worker === sw) sayTransport();
    },
    onStatus(status) {
      if (status.shape > 0) coreAspect = status.shape;
      if (status.square > 0) squareAspect = status.square;
      followController(status.controller);
      if (ui && status.note) {
        const nb = writeUtf8(status.note);
        ui.ef_stream_note(nb.ptr, nb.len);
        nb.free();
      }
      mangoHud.setStreamMeta(status || activeStream);
      syncStreamViewport();
    },
    onFrame(frame) {
      if (worker !== sw) return frame.close();
      gamePicture.showFrame(frame);
      mangoHud.noteFrame(performance.now());
    },
    onSound(pcm) {
      audioNode?.port.postMessage({ pcm }, [pcm]);
    },
    onVolume(volume) {
      roomSound.volume = volume;
      applyRoomSound();
      ui?.ef_bar_volume(roomSound.volume, roomSound.muted ? 1 : 0);
    },
    alone: () => !activeRoom || activeRoom.people <= 1,
    onStats(data) {
      mangoHud.updateStats(data);
    },
  });
  worker = sw;
  sw.onStuck = () => worker === sw && sayDecodes();
  sw.onmessage = (ev) => {
    const msg = ev.data;
    if (msg.type === "hello") {
      coreHello = msg.hello;
      const comes = writeUtf8(JSON.stringify({ hello: msg.hello, id: req.game_id, title: req.title, system: req.system, streamed: true }));
      const chosen = readOutJson(ui.ef_game_comes(comes.ptr, comes.len)) || {};
      comes.free();
      if (chosen.error) return exitGame(chosen.error);
      for (const [id, value] of Object.entries(chosen.page || {})) if (id !== "fullscreen") applyAppSetting(id, value);
      if (chosen.stream) {
        sw.applyInitialStreamSettings(chosen.stream);
        mangoHud.setMode(chosen.stream.stream_stats_overlay || "Off");
      }
      sw.postMessage({ type: "start", coreSettings: isHost ? chosen.core : {} });
    } else if (msg.type === "ready") {
      const runs = writeUtf8(JSON.stringify({
        id: msg.info.id || req.game_id,
        title: req.title,
        frame_rate: msg.fps,
        changes_discs: Boolean(msg.info.changes_discs),
        info: msg.info,
      }));
      squareAspect = msg.info.square || 0;
      ui.ef_game_runs(runs.ptr, runs.len);
      runs.free();
      setLoading(null);
      gameCanvas.classList.remove("hidden");
      feCanvas.classList.add("hidden");
      ensureGameCanvasSize();
      syncStreamViewport();
      syncTouchOverlay(true);
      initAudio(48000).then(() => {
        if (audioCtx?.audioWorklet && gainNode && worker === sw) {
          // The stream's sound has a player of its own, which keeps its own cushion against late
          // packets, fed by the worker without the page's thread in between.
          const player = new AudioWorkletNode(audioCtx, "emuforge-stream-audio", {
            outputChannelCount: [2],
            processorOptions: { channels: 2 },
          });
          player.connect(gainNode);
          const line = new MessageChannel();
          player.port.postMessage({ type: "pcmPort", port: line.port1 }, [line.port1]);
          sw.soundPort(line.port2);
          streamPlayer = player;
        }
        if (sw.volume !== undefined) roomSound.volume = sw.volume;
        if (activeRoom) applyRoomSound();
        else if (gainNode && sw.volume !== undefined) gainNode.gain.value = sw.volume;
      });
    } else if (msg.type === "toast") {
      if (isPaused) menuTold(msg.text);
      else toast(msg.text);
    } else if (msg.type === "error") {
      // In a room, the game's sockets close when its host changes the game: the room says what comes.
      if (activeRoom && worker === sw) {
        if (!activeRoom.changing) toast(msg.message);
        return;
      }
      if (worker === sw) exitGame(msg.message);
    }
  };
}

async function startGame(req) {
  // What is saved from here on is one save, however often it is written.
  playSession = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, "0")).join("");
  activeGame = req;
  showInTab(req);
  coreAspect = 0;
  squareAspect = 0;
  coreHello = null;
  lastInputs = [];
  keyHeld.clear();
  isPaused = false;
  fastForward = false;

  if (shouldStreamGame(req)) {
    return startStreamedGame(req);
  }

  // The core, the game and its save come at once. How far it is, is how much of them is there.
  const parts = new Map();
  const tell = (part, loaded, total) => {
    parts.set(part, { loaded, total: total || loaded });
    if (activeGame !== req) return;
    const all = [...parts.values()];
    const [there, size] = [all.reduce((n, p) => n + p.loaded, 0), all.reduce((n, p) => n + p.total, 0)];
    setLoading({
      title: req.title,
      system: req.system,
      emulator_id: req.emulator_id,
      phase: there < size || !size ? "Getting the game..." : "Starting...",
      progress: size ? 0.05 + 0.9 * (there / size) : 0.05,
      detail: size ? `${fmtBytes(there)} / ${fmtBytes(size)}` : "",
    });
  };
  tell("core", 0, 0);
  const told = gamesById.get(req.game_id);
  if (told && !isStreamed(told)) tell("game", 0, told.size);
  const coming = new AbortController();
  stopLoading = () => coming.abort();
  const { signal } = coming;

  try {
    const core = await coreOf(req);
    if (!core) return;
    if (!coreCanPlayLocally(core)) {
      return exitGame(t("toast.requiresGpu"));
    }
    const wantsGpuPresenter = hasHardwareGpu && Boolean(core.gpu_script || core.id === "vexemu");
    const gMeta = gamesById.get(req.game_id);
    const [coreBytes, source, files, saveBytes] = await Promise.all([
      fetchCore(core, (loaded, total) => tell("core", loaded, total), signal),
      gameSource(gMeta, req.game_id, (loaded, total) => tell("game", loaded, total), signal),
      setsBeside(gMeta, signal),
      canSyncSaves()
        ? fetch(`api/games/${encodeURIComponent(req.game_id)}/saves/latest?kind=battery`, {
            credentials: "same-origin",
          }).then((res) => (res.status === 200 ? res.arrayBuffer() : null))
        : localSaveLatest(activeProfileId(), req.game_id, "battery")
            .then((rec) => rec?.bytes || null)
            .catch(() => null),
      wantsGpuPresenter ? ensureCoreGpuModule(core) : Promise.resolve(),
    ]);
    // The player left while it came.
    if (activeGame !== req) return;
    clearGpuPresenter();
    if (wantsGpuPresenter) {
      gpuCanvas = document.createElement("canvas");
      gpuCanvas.id = "gpu-game-canvas";
      gpuCanvas.className = "hidden";
      gameCanvas.after(gpuCanvas);
      gpuPresenter = await createGpuPresenter(gpuCanvas, {
        onFeedback(format, bytes) {
          if (!worker || !bytes || !bytes.byteLength) return;
          const copy = bytes.slice();
          worker.postMessage({ type: "gpu_feedback", format, bytes: copy.buffer }, [copy.buffer]);
        },
      });
      if (!gpuPresenter) {
        clearGpuPresenter();
        if (core.requires_gpu || GPU_REQUIRED_WASM_CORES.has(core.id)) {
          return exitGame(t("toast.requiresGpu"));
        }
      }
    }
    if (activeGame !== req) {
      clearGpuPresenter();
      return;
    }
    fetch(`api/plays/${encodeURIComponent(req.game_id)}`, { method: "POST", credentials: "same-origin" }).catch(() => {});
    saveSize = saveBytes?.byteLength || 0;
    worker = new Worker(new URL("core-worker.js", import.meta.url), { type: "module" });
    worker.onmessage = async (ev) => {
      const msg = ev.data;
      if (msg.type === "hello") {
        // The app's own menu says what the player chose for this game.
        coreHello = msg.hello;
        const comes = writeUtf8(JSON.stringify({ hello: msg.hello, id: req.game_id, title: req.title, system: req.system, streamed: false }));
        const chosen = readOutJson(ui.ef_game_comes(comes.ptr, comes.len)) || {};
        comes.free();
        if (chosen.error) return exitGame(chosen.error);
        for (const [id, value] of Object.entries(chosen.page)) if (id !== "fullscreen") applyAppSetting(id, value);
        if (source.files?.some((f) => Boolean(f.url))) {
          setLoading({
            title: req.title,
            system: req.system,
            emulator_id: req.emulator_id,
            phase: t("disc.buffering"),
            progress: 0.96,
            detail: t("disc.bufferingDetail"),
          });
        }
        const transfer = [source.bytes, saveBytes].filter(Boolean);
        worker.postMessage(
          {
            type: "start",
            source,
            saveBytes,
            coreSettings: chosen.core,
            name: gMeta?.file || req.title,
            files,
            gpuFormats: gpuPresenter ? gpuPresenter.supportedFormats : [],
          },
          transfer,
        );
      } else if (msg.type === "ready") {
        const runs = writeUtf8(JSON.stringify({
          id: msg.info.game?.id || req.game_id,
          title: req.title,
          frame_rate: msg.fps,
          changes_discs: Boolean(msg.info.changes_discs),
          info: msg.info,
        }));
        squareAspect = msg.info.square || 0;
        ui.ef_game_runs(runs.ptr, runs.len);
        runs.free();
        setLoading(null);
        gameCanvas.classList.remove("hidden");
        feCanvas.classList.add("hidden");
        ensureGameCanvasSize(true);
        syncTouchOverlay(true);
        await initAudio(msg.soundRate);
      } else if (msg.type === "gpu_frame") {
        if (msg.pcm && audioNode) {
          audioNode.port.postMessage({ pcm: msg.pcm }, [msg.pcm]);
        }
        if (touchOverlayVisible || coarsePointer.matches) {
          const tapLen = ui.ef_game_touch_tap(msg.width, msg.height);
          if (tapLen > 0) {
            const tap = readOutJson(tapLen);
            if (tap) worker?.postMessage({ type: "pointer", dot: tap.dot, buttons: [Boolean(tap.pressed), false] });
          }
        }
        gpuPendingFrames.push({
          format: msg.format,
          width: msg.width,
          height: msg.height,
          aspect: msg.aspect,
          bytes: new Uint8Array(msg.packet),
          from: worker,
        });
      } else if (msg.type === "frame") {
        if (msg.aspect > 0) coreAspect = msg.aspect;
        if (gpuCanvas) gpuCanvas.classList.add("hidden");
        gpuFrame = null;
        gamePicture.show(new Uint8ClampedArray(msg.rgba), msg.width, msg.height);
        syncTouchOverlay(false);
        if (touchOverlayVisible || coarsePointer.matches) {
          const tapLen = ui.ef_game_touch_tap(msg.width, msg.height);
          if (tapLen > 0) {
            const tap = readOutJson(tapLen);
            if (tap) worker?.postMessage({ type: "pointer", dot: tap.dot, buttons: [Boolean(tap.pressed), false] });
          }
        }
        if (msg.pcm && audioNode) {
          audioNode.port.postMessage({ pcm: msg.pcm }, [msg.pcm]);
        }
        const from = worker;
        requestAnimationFrame(() => from?.postMessage({ type: "shown" }));
      } else if (msg.type === "controller") {
        followController(msg.controller);
      } else if (msg.type === "sound") {
        audioNode?.port.postMessage({ pcm: msg.pcm }, [msg.pcm]);
      } else if (msg.type === "save") {
        await uploadSave(req.game_id, msg.kind || "battery", msg.bytes, msg.note || "auto");
      } else if (msg.type === "state_save_error") {
        onStateSaved?.(new Error(msg.error || "Save state failed"));
      } else if (msg.type === "state_loaded") {
        onStateLoaded?.(msg.ok ? null : new Error(msg.error || "Load state failed"));
      } else if (msg.type === "disc_wait") {
        onDiscWait(msg.waiting);
      } else if (msg.type === "disc") {
        discAnswer?.(msg.error);
        discAnswer = null;
      } else if (msg.type === "toast") {
        if (isPaused) menuTold(msg.text);
        else toast(msg.text);
      } else if (msg.type === "export") {
        const link = document.createElement("a");
        link.href = URL.createObjectURL(new Blob([msg.bytes]));
        link.download = `${req.title.replace(/[^\p{L}\p{N} _-]+/gu, "").trim() || "save"}.srm`;
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 60000);
      } else if (msg.type === "error") {
        exitGame(msg.message);
      }
    };
    worker.postMessage({ type: "load", coreBytes }, [coreBytes]);
  } catch (e) {
    // The player left while it came.
    if (activeGame !== req) return;
    exitGame(String(e.message || e));
  }
}

function exitGame(errText = "") {
  leaveRoom();
  // What ended the game is no press on the screen that comes: Start would open its menu.
  padRests = true;
  lastGuideHeld = true;
  stopLoading?.();
  stopLoading = null;
  if (worker) {
    // Another game may have a worker by then.
    const old = worker;
    worker = null;
    old.postMessage({ type: "stop" });
    setTimeout(() => old.terminate(), 150);
  }
  if (audioCtx) {
    audioCtx.close().catch(() => {});
    audioCtx = null;
    audioNode = null;
    gainNode = null;
    streamPlayer = null;
    roomMedia?.soundChanged();
  }
  activeGame = null;
  activeStream = null;
  resetDiscBuffering();
  stateOpSeq++;
  pendingWorkerSaveSeq = 0;
  cancelledWorkerSaveSeq = 0;
  stateOpAbort?.abort();
  if (onStateSaved) onStateSaved(new StateCancelledError());
  if (onStateLoaded) onStateLoaded(new StateCancelledError());
  hideStateBusy();
  mangoHud.reset();
  showInTab(null);
  isPaused = false;
  isLoading = false;
  fastForward = false;
  ffHoldPad = false;
  ffHoldKey = false;
  blockGameInput = false;
  keyHeld.clear();
  clearGpuPresenter();
  gameCanvasBox = null;
  touchOverlayVisible = false;
  gameCanvas.classList.add("hidden");
  touchCanvas.classList.add("hidden");
  gamePicture?.clear();
  // A guest has nothing here but the room: the page ends with it.
  if (started && !signedIn) {
    lockOut(errText);
    return;
  }
  feCanvas.classList.remove("hidden");
  feCanvas.classList.remove("over-game");
  if (ui) {
    const eb = writeUtf8(errText);
    ui.ef_back_from_game(eb.ptr, eb.len);
    eb.free();
    requestDraw();
  }
  feCanvas.focus();
}

// What the server keeps for the person who is signed in: settings, shortcuts and the app's files.
async function bringPersonsFiles() {
  const of = (at) => apiJson(at).catch(() => null);
  const [files, settings, hotkeys] = await Promise.all([of("api/files"), of("api/settings"), of("api/hotkeys")]);
  const give = (text, to) => {
    const bytes = writeUtf8(text);
    to(bytes.ptr, bytes.len);
    bytes.free();
  };
  // The files come first: the shortcuts are written into them.
  if (files) give(JSON.stringify(files), ui.ef_set_files);
  if (settings?.text) {
    give(settings.text, ui.ef_set_settings);
    syncLocaleFromSettingsText(settings.text);
  }
  if (hotkeys?.text) give(hotkeys.text, ui.ef_set_hotkeys);
}

function syncBrowserLocale() {
  applyDom();
  if (!ui || typeof ui.ef_set_locale !== "function") return;
  const bytes = writeUtf8(browserLocaleHint());
  ui.ef_set_locale(bytes.ptr, bytes.len);
  bytes.free();
  requestDraw();
}
window.addEventListener("languagechange", syncBrowserLocale);

// A room's link (`#room=<id>&invite=<token>`) that the page was opened with, for after it starts.
let linkedRoom = null;
// Whether the page has a profile of the server, and not only a room's link.
let signedIn = false;

async function fetchWasmWithProgress(url) {
  showBootProgress(t("boot.downloadingPct", { pct: 0 }), 0, t("boot.connecting"));
  const res = await fetch(url, { credentials: "same-origin" });
  if (!res.ok) throw new Error(`Failed to load ${url} (HTTP ${res.status})`);
  // fetch() yields decompressed bytes when Content-Encoding is set, while Content-Length is
  // the compressed wire size. Prefer X-Uncompressed-Length when compressed; otherwise fall back
  // to indeterminate progress so we never show 100% halfway through.
  const encoded = Boolean(res.headers.get("content-encoding"));
  const total = encoded
    ? Number(res.headers.get("x-uncompressed-length")) || 0
    : Number(res.headers.get("content-length")) || 0;
  if (!res.body || typeof res.body.getReader !== "function") {
    showBootProgress(t("boot.downloading"), null, total ? fmtBytes(total) : "");
    return new Uint8Array(await res.arrayBuffer());
  }
  const reader = res.body.getReader();
  const chunks = [];
  let received = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (value && value.byteLength) {
      chunks.push(value);
      received += value.byteLength;
      if (total > 0 && received <= total) {
        const pct = Math.min(100, Math.round((received / total) * 100));
        showBootProgress(
          t("boot.downloadingPct", { pct }),
          pct,
          `${fmtBytes(received)} / ${fmtBytes(total)}`,
        );
      } else {
        showBootProgress(t("boot.downloading"), null, fmtBytes(received));
      }
    }
  }
  const bytes = new Uint8Array(received);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return bytes;
}

const nextPaint = () => new Promise((resolve) => requestAnimationFrame(() => resolve()));

// Starts the page. A guest who came by a room's link and has no profile here sees only the room.
async function bootFrontend(guest = false) {
  if (started) {
    // A guest who signs in starts again as who they are, with their own files and library.
    if (!signedIn && !guest) {
      window.location.replace(window.location.pathname);
      return;
    }
    showBootProgress(t("boot.syncingLibrary"), null, t("boot.refreshingGames"));
    await refreshLibrary();
    connectEvents();
    hideLogin();
    return;
  }
  started = true;
  try {
    const wasmBytes = await fetchWasmWithProgress("emuserver_web.wasm");
    showBootProgress(t("boot.compiling"), null, t("boot.preparingWasm"));
    await nextPaint();
    const { instance } = await WebAssembly.instantiate(wasmBytes, {});
    ui = instance.exports;
    uiMemory = ui.memory;

    showBootProgress(t("boot.initGraphics"), null, t("boot.setupCanvas"));
    await nextPaint();
    syncClock();
    const { w, h, dpr, touch } = viewport();
    ui.ef_init(w, h, dpr, touch ? 1 : 0);
    appSettings.fullscreen = Boolean(currentFullscreenElement());
    ui.ef_fullscreen_changed(appSettings.fullscreen ? 1 : 0);
    syncBrowserLocale();
    probeDecodes();
    const gpu = chooseDrawing();
    resizeCanvas();

    const shaders = [0, 1].map((which) => decoder.decode(readOutBytes(ui.ef_picture_shader(which))));
    gamePicture = new GamePicture(gameCanvas, gpu && shaders, ([width, height], [dots, lines]) => {
      const square = squareAspect || dots / lines;
      const length = ui.ef_game_place(width, height, dots, lines, coreAspect || 4 / 3, square);
      return length ? new Int32Array(readOutBytes(length).buffer) : [0, 0, width, height];
    });
    attachInputListeners();
    signedIn = !guest;
    if (!guest) {
      showBootProgress(t("boot.loadingProfile"), null, t("boot.restoringSettings"));
      await bringPersonsFiles();
      showBootProgress(t("boot.syncingLibrary"), null, t("boot.loadingGames"));
      await refreshLibrary();
      connectEvents();
    }
    hideLogin();
    requestDraw();
    loop();
    if (linkedRoom) {
      const { room, invite } = linkedRoom;
      linkedRoom = null;
      joinRoom(room, invite);
    }
  } catch (err) {
    started = false;
    throw err;
  }
}

loginForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  loginError.textContent = "";
  const entered = keyInput.value.trim();
  if (!entered) {
    loginError.textContent = t("login.enterKeyError");
    return;
  }
  showBootProgress(t("login.verifyingServerKey"), null, t("login.authenticatingServer"));
  try {
    const res = await fetch("api/auth/login", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ key: entered }),
    });
    if (!res.ok) {
      const said = await res.json().catch(() => ({}));
      showLogin();
      loginError.textContent =
        res.status === 429
          ? "Too many wrong keys. Wait a minute."
          : said.message || said.error || "This key does not sign in here.";
      return;
    }
    keyInput.value = "";
    await bootFrontend();
  } catch (err) {
    showLogin();
    loginError.textContent = String(err.message || err);
  }
});

window.__emuserverCache = { getCacheStats, clearAllCaches };

// For tests: what is on the screen, by name.
window.__emuserver = {
  inspect: () => (ui ? readOutJson(ui.ef_inspect()) : null),
  connected: () => clientNumber !== null,
  playing: () => (activeGame ? { ...activeGame, core: coreHello?.emulator || null } : null),
  // A streamed game: the pictures that came, and the size of the last.
  // The stream's sound player: how much it holds (ms), its target (packets), and the samples it
  // filled with silence because a packet came late.
  sound: () =>
    new Promise((done) => {
      if (!streamPlayer) return done(null);
      streamPlayer.port.onmessage = (ev) => ev.data?.type === "depth" && done(ev.data);
      streamPlayer.port.postMessage({ type: "depth" });
      setTimeout(() => done(null), 500);
    }),
  room: () => (activeRoom ? { id: activeRoom.id, generation: activeRoom.generation, you: activeRoom.you, host: activeRoom.isHost, chat: activeRoom.chat || [], seats: activeRoom.seats || [], members: activeRoom.members || [], speaker: activeRoom.speaker ?? null } : null),
  // The co-op bar's places, in CSS pixels.
  bar: () => {
    if (!ui) return [];
    const { dpr } = viewport();
    return (readOutJson(ui.ef_bar_hits()) || []).map(({ name, rect }) => ({ name, rect: rect.map((v) => v / dpr) }));
  },
  decodes: () => decodes,
  // The room's webcams and voices: what of this person's is on, whose camera shows, and who speaks.
  media: () => roomMedia?.inspect() ?? null,
  // Does what the bar asks, as one of `ef_bar_take`'s.
  ask: (does) => takeBar([does]),
  streamed: () => (activeStream && worker ? { frames: worker.frames || 0, counts: worker.counts || null, server: worker.server || null, rtt: worker.rtt ?? null, picture: gamePicture?.last ? [gamePicture.last.width, gamePicture.last.height] : null } : null),
};

(async () => {
  try {
    // A room's link: the room is opened once the page starts, by a profile here or by a guest.
    const linked = new URLSearchParams(window.location.hash.slice(1));
    if (linked.get("room") && linked.get("invite")) {
      linkedRoom = { room: linked.get("room"), invite: linked.get("invite") };
      history.replaceState(null, "", window.location.pathname + window.location.search);
    }
    // Back from the provider with a refusal, or asked for the root key.
    if (linked.has("signin-error")) {
      signinError = SIGNIN_ERRORS[linked.get("signin-error")] || "The sign-in did not work. Try again.";
      history.replaceState(null, "", window.location.pathname + window.location.search);
    }
    if (window.location.hash === "#root" || window.location.hash === "#server-key") {
      rootAsked = true;
      history.replaceState(null, "", window.location.pathname + window.location.search);
    }
    showBootProgress(t("login.checkingSession"), null, "");
    await loadSigninConfig();
    // Support QR auto-sign-in via URL fragment (#key=efk_...) without sending the secret in HTTP logs.
    if (window.location.hash && window.location.hash.includes("key=")) {
      const m = window.location.hash.match(/key=([^&]+)/);
      if (m) {
        const key = decodeURIComponent(m[1]).trim();
        history.replaceState(null, "", window.location.pathname + window.location.search);
        showBootProgress(t("login.verifyingAccessKey"), null, t("login.authenticatingPairing"));
        const loginRes = await fetch("api/auth/login", {
          method: "POST",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ key }),
        });
        if (loginRes.ok) {
          await bootFrontend();
          return;
        }
        const said = await loginRes.json().catch(() => ({}));
        showLogin();
        loginError.textContent = said.message || said.error || t("login.invalidKeyError");
        return;
      }
    }
    const me = await fetch("api/me", { credentials: "same-origin" }).then((r) => r.json());
    if (me.via === "proxy") sendForgedSignIn();
    if (me.authenticated) await bootFrontend();
    else if (linkedRoom) await bootFrontend(true);
    else showLogin(waitingText(me));
  } catch (err) {
    showLogin();
    if (err && err.message) loginError.textContent = String(err.message);
  }
})();
