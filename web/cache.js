// Client-side Cache API layer for emuserver cores, ROMs, and artwork.
// Gives instant 0ms repeat launches and zero-flicker artwork reloads.

const ROM_CACHE = "emuserver-roms-v1";

// Cores and pictures were kept here once.
if (typeof caches !== "undefined") {
  for (const old of ["emuserver-cores-v1", "emuserver-art-v1"]) caches.delete(old).catch(() => {});
}

function canCache() {
  return typeof caches !== "undefined" && typeof caches.open === "function";
}

async function fetchStreamedBytes(url, onProgress, size, signal) {
  const res = await fetch(url, { credentials: "same-origin", signal });
  if (!res.ok) throw new Error(`HTTP ${res.status} for ${url}`);
  // Of what is packed on its way, Content-Length is the wire size while getReader() yields
  // decompressed bytes; prefer X-Uncompressed-Length when compressed.
  const encoded = Boolean(res.headers.get("content-encoding"));
  const total =
    size ||
    (encoded
      ? Number(res.headers.get("x-uncompressed-length")) || 0
      : Number(res.headers.get("content-length")) || 0);
  if (!res.body) {
    const buf = await res.arrayBuffer();
    if (onProgress) onProgress(buf.byteLength, total || buf.byteLength);
    return { buf, headers: res.headers };
  }
  const reader = res.body.getReader();
  const chunks = [];
  let loaded = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    loaded += value.byteLength;
    if (onProgress) onProgress(loaded, total);
  }
  const out = new Uint8Array(loaded);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.byteLength;
  }
  return { buf: out.buffer, headers: res.headers };
}

async function getCachedOrFetch(bucketName, cacheKey, url, onProgress, contentType, signal) {
  if (canCache()) {
    try {
      const cache = await caches.open(bucketName);
      const hit = await cache.match(cacheKey);
      if (hit) {
        const buf = await hit.arrayBuffer();
        if (onProgress) onProgress(buf.byteLength, buf.byteLength);
        return { buf, cached: true };
      }
      const { buf, headers } = await fetchStreamedBytes(url, onProgress, 0, signal);
      const storeHeaders = new Headers({
        "Content-Type": headers.get("content-type") || contentType,
        "Content-Length": String(buf.byteLength),
      });
      await cache.put(cacheKey, new Response(buf.slice(0), { status: 200, headers: storeHeaders }));
      return { buf, cached: false };
    } catch (e) {
      if (signal?.aborted) throw e;
      // Fallback straight to network if cache quota is exceeded or blocked.
    }
  }
  const { buf } = await fetchStreamedBytes(url, onProgress, 0, signal);
  return { buf, cached: false };
}

// A core's address has its version in it, so the browser's own cache keeps it, packed, for good.
export async function fetchCore(core, onProgress, signal) {
  const url = `api/cores/${encodeURIComponent(core.id)}?v=${encodeURIComponent(core.version)}`;
  const { buf } = await fetchStreamedBytes(url, onProgress, core.size, signal);
  return buf;
}

export function fetchRomCached(gameId, versionTag, onProgress, signal) {
  const url = `api/games/${encodeURIComponent(gameId)}/rom`;
  const key = `${url}?v=${encodeURIComponent(versionTag || "0")}`;
  return getCachedOrFetch(ROM_CACHE, key, url, onProgress, "application/octet-stream", signal);
}

// The games that are kept whole here. Cores, pictures and discs are in the browser's own cache.
export async function getCacheStats() {
  const stats = { entries: 0, roms_bytes: 0 };
  if (!canCache()) return stats;
  try {
    const cache = await caches.open(ROM_CACHE);
    for (const key of await cache.keys()) {
      const kept = await cache.match(key);
      stats.entries++;
      stats.roms_bytes += Number(kept?.headers.get("content-length")) || 0;
    }
  } catch {
    // Without them there is nothing to show.
  }
  return stats;
}

export async function clearAllCaches() {
  if (canCache()) await caches.delete(ROM_CACHE);
}

// --- Local-only IndexedDB saves & savestates (used when allow_save_sync == false) ---
// Kept separate from Cache API ROM cache so clearing cache never wipes a player's local saves.

const LOCAL_SAVES_DB = "emuserver-local-saves-v1";
const LOCAL_SAVES_STORE = "local-saves";
let localSavesDbPromise = null;

function openLocalSavesDb() {
  if (typeof indexedDB === "undefined") {
    return Promise.reject(new Error("IndexedDB is not available in this browser"));
  }
  if (!localSavesDbPromise) {
    localSavesDbPromise = new Promise((resolve, reject) => {
      const req = indexedDB.open(LOCAL_SAVES_DB, 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(LOCAL_SAVES_STORE)) {
          const store = db.createObjectStore(LOCAL_SAVES_STORE, { keyPath: "key" });
          store.createIndex("by_profile", "profileId", { unique: false });
          store.createIndex("by_profile_game", ["profileId", "saveKey"], { unique: false });
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error || new Error("Failed to open local saves database"));
    });
  }
  return localSavesDbPromise;
}

function txDone(tx) {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onabort = () => reject(tx.error || new Error("IndexedDB transaction aborted"));
    tx.onerror = () => reject(tx.error || new Error("IndexedDB transaction failed"));
  });
}

function reqDone(req) {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error || new Error("IndexedDB request failed"));
  });
}

function localSaveRecordKey(profileId, saveKey, kind, slot) {
  return `${profileId}:${saveKey}:${kind}:${slot}`;
}

function toArrayBuffer(bytes) {
  if (!bytes) return new ArrayBuffer(0);
  if (bytes instanceof ArrayBuffer) return bytes.slice(0);
  if (ArrayBuffer.isView(bytes)) {
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  }
  return new ArrayBuffer(0);
}

function toSaveMeta(rec) {
  return {
    id: rec.id,
    kind: rec.kind,
    note: rec.note || "",
    at: rec.at || 0,
    size: rec.size || 0,
    in_use: Boolean(rec.in_use),
    picture: Boolean(rec.picture),
    device: rec.device || "Local browser",
    core: rec.core || "",
    build: rec.build || "",
  };
}

export async function localSavePut(
  profileId,
  saveKey,
  kind,
  slot,
  { bytes, note = "", core = "", build = "", device = "Local browser", picture = null } = {},
) {
  const db = await openLocalSavesDb();
  const key = localSaveRecordKey(profileId, saveKey, kind, slot);
  const buf = toArrayBuffer(bytes);
  const now = Math.floor(Date.now() / 1000);
  const tx = db.transaction(LOCAL_SAVES_STORE, "readwrite");
  const store = tx.objectStore(LOCAL_SAVES_STORE);
  const existing = await reqDone(store.get(key));
  const id = existing?.id || Date.now() * 1000 + Math.floor(Math.random() * 1000);
  const rec = {
    key,
    id,
    profileId,
    saveKey,
    kind,
    slot,
    note,
    at: now,
    size: buf.byteLength,
    in_use: kind !== "state",
    bytes: buf,
    picture: picture !== null ? picture : existing?.picture || null,
    core,
    build,
    device,
  };
  store.put(rec);
  await txDone(tx);
  return toSaveMeta(rec);
}

export async function localSaveLatest(profileId, saveKey, kind = "battery") {
  const db = await openLocalSavesDb();
  const tx = db.transaction(LOCAL_SAVES_STORE, "readonly");
  const idx = tx.objectStore(LOCAL_SAVES_STORE).index("by_profile_game");
  const rows = (await reqDone(idx.getAll([profileId, saveKey]))) || [];
  let best = null;
  for (const r of rows) {
    if (r.kind !== kind) continue;
    if (!best || (r.at || 0) >= (best.at || 0)) best = r;
  }
  if (!best || !best.bytes) return null;
  return { bytes: toArrayBuffer(best.bytes), meta: toSaveMeta(best) };
}

export async function localSaveList(profileId, saveKey) {
  const db = await openLocalSavesDb();
  const tx = db.transaction(LOCAL_SAVES_STORE, "readonly");
  const idx = tx.objectStore(LOCAL_SAVES_STORE).index("by_profile_game");
  const rows = (await reqDone(idx.getAll([profileId, saveKey]))) || [];
  rows.sort((a, b) => (b.at || 0) - (a.at || 0));
  return rows.map(toSaveMeta);
}

export async function localSaveListAll(profileId, gamesById) {
  const db = await openLocalSavesDb();
  const tx = db.transaction(LOCAL_SAVES_STORE, "readonly");
  const idx = tx.objectStore(LOCAL_SAVES_STORE).index("by_profile");
  const rows = (await reqDone(idx.getAll(profileId))) || [];
  const grouped = new Map();
  for (const r of rows) {
    const list = grouped.get(r.saveKey) || [];
    list.push(r);
    grouped.set(r.saveKey, list);
  }
  const out = [];
  for (const [saveKey, list] of grouped.entries()) {
    list.sort((a, b) => (b.at || 0) - (a.at || 0));
    const g = gamesById?.get(saveKey);
    out.push({
      file: saveKey,
      system: g?.system || "",
      name: g?.game?.title || g?.file || saveKey,
      saves: list.map(toSaveMeta),
    });
  }
  out.sort((a, b) => {
    const am = Math.max(0, ...a.saves.map((s) => s.at || 0));
    const bm = Math.max(0, ...b.saves.map((s) => s.at || 0));
    return bm - am;
  });
  return out;
}

export async function localSaveGetById(profileId, id) {
  const db = await openLocalSavesDb();
  const tx = db.transaction(LOCAL_SAVES_STORE, "readonly");
  const idx = tx.objectStore(LOCAL_SAVES_STORE).index("by_profile");
  const rows = (await reqDone(idx.getAll(profileId))) || [];
  return rows.find((r) => r.id === id) || null;
}

export async function localSaveSetPicture(profileId, id, blob) {
  if (!blob) return false;
  const db = await openLocalSavesDb();
  const tx = db.transaction(LOCAL_SAVES_STORE, "readwrite");
  const store = tx.objectStore(LOCAL_SAVES_STORE);
  const rows = (await reqDone(store.index("by_profile").getAll(profileId))) || [];
  const target = rows.find((r) => r.id === id);
  if (!target) return false;
  target.picture = blob;
  store.put(target);
  await txDone(tx);
  return true;
}

export async function localSaveDeleteById(profileId, id) {
  const db = await openLocalSavesDb();
  const tx = db.transaction(LOCAL_SAVES_STORE, "readwrite");
  const store = tx.objectStore(LOCAL_SAVES_STORE);
  const rows = (await reqDone(store.index("by_profile").getAll(profileId))) || [];
  const target = rows.find((r) => r.id === id);
  if (!target) return false;
  store.delete(target.key);
  await txDone(tx);
  return true;
}
