// Client-side Cache API layer for emuserver cores, ROMs, and artwork.
// Gives instant 0ms repeat launches and zero-flicker artwork reloads.

const CORE_CACHE = "emuserver-cores-v1";
const ROM_CACHE = "emuserver-roms-v1";
const ART_CACHE = "emuserver-art-v1";

function canCache() {
  return typeof caches !== "undefined" && typeof caches.open === "function";
}

async function fetchStreamedBytes(url, onProgress) {
  const res = await fetch(url, { credentials: "same-origin" });
  if (!res.ok) throw new Error(`HTTP ${res.status} for ${url}`);
  const total = Number(res.headers.get("content-length")) || 0;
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

async function getCachedOrFetch(bucketName, cacheKey, url, onProgress, contentType) {
  if (canCache()) {
    try {
      const cache = await caches.open(bucketName);
      const hit = await cache.match(cacheKey);
      if (hit) {
        const buf = await hit.arrayBuffer();
        if (onProgress) onProgress(buf.byteLength, buf.byteLength);
        return { buf, cached: true };
      }
      const { buf, headers } = await fetchStreamedBytes(url, onProgress);
      const storeHeaders = new Headers({
        "Content-Type": headers.get("content-type") || contentType,
        "Content-Length": String(buf.byteLength),
      });
      await cache.put(cacheKey, new Response(buf.slice(0), { status: 200, headers: storeHeaders }));
      return { buf, cached: false };
    } catch {
      // Fallback straight to network if cache quota is exceeded or blocked.
    }
  }
  const { buf } = await fetchStreamedBytes(url, onProgress);
  return { buf, cached: false };
}

export function fetchCoreCached(emulatorId, versionTag, onProgress) {
  const url = `/api/cores/${encodeURIComponent(emulatorId)}`;
  const key = `${url}?v=${encodeURIComponent(versionTag || "0")}`;
  return getCachedOrFetch(CORE_CACHE, key, url, onProgress, "application/wasm");
}

export function fetchRomCached(gameId, versionTag, onProgress) {
  const url = `/api/games/${encodeURIComponent(gameId)}/rom`;
  const key = `${url}?v=${encodeURIComponent(versionTag || "0")}`;
  return getCachedOrFetch(ROM_CACHE, key, url, onProgress, "application/octet-stream");
}

export async function fetchArtCached(artKey) {
  const encKey = artKey.split("/").map(encodeURIComponent).join("/");
  const url = `/api/art/${encKey}`;
  try {
    const { buf } = await getCachedOrFetch(ART_CACHE, url, url, null, "image/webp");
    return buf;
  } catch {
    return null;
  }
}

// Browser-side block cache for HTTP Range (206) disc streaming in wasm cores.
export async function fetchRomBlockCached(gameId, versionTag, blockIdx, blockSize, totalSize) {
  const start = blockIdx * blockSize;
  if (totalSize > 0 && start >= totalSize) {
    return { buf: new ArrayBuffer(0), cached: true };
  }
  const end = totalSize > 0 ? Math.min(totalSize - 1, start + blockSize - 1) : start + blockSize - 1;
  const cacheKey = `/api/games/${encodeURIComponent(gameId)}/rom?v=${encodeURIComponent(versionTag)}&b=${blockIdx}&s=${blockSize}`;
  const url = `/api/games/${encodeURIComponent(gameId)}/rom`;
  if (canCache()) {
    try {
      const cache = await caches.open(ROM_CACHE);
      const hit = await cache.match(cacheKey);
      if (hit) {
        return { buf: await hit.arrayBuffer(), cached: true };
      }
      const res = await fetch(url, {
        credentials: "same-origin",
        headers: { Range: `bytes=${start}-${end}` },
      });
      if (res.status !== 206 && res.status !== 200) {
        throw new Error(`HTTP ${res.status} for range ${start}-${end}`);
      }
      const buf = await res.arrayBuffer();
      await cache.put(
        cacheKey,
        new Response(buf.slice(0), {
          status: 200,
          headers: {
            "Content-Type": "application/octet-stream",
            "Content-Length": String(buf.byteLength),
          },
        }),
      );
      return { buf, cached: false };
    } catch {
      // Fall through to uncached fetch on quota errors.
    }
  }
  const res = await fetch(url, {
    credentials: "same-origin",
    headers: { Range: `bytes=${start}-${end}` },
  });
  if (res.status !== 206 && res.status !== 200) {
    throw new Error(`HTTP ${res.status} for range ${start}-${end}`);
  }
  return { buf: await res.arrayBuffer(), cached: false };
}

export async function getCacheStats() {
  if (!canCache()) {
    return { cores: 0, roms: 0, art: 0, entries: 0, bytes: 0, cores_bytes: 0, roms_bytes: 0, art_bytes: 0 };
  }
  let bytes = 0;
  let entries = 0;
  const counts = {};
  const bucketBytes = { cores: 0, roms: 0, art: 0 };
  for (const [label, name] of [["cores", CORE_CACHE], ["roms", ROM_CACHE], ["art", ART_CACHE]]) {
    try {
      const cache = await caches.open(name);
      const keys = await cache.keys();
      counts[label] = keys.length;
      entries += keys.length;
      for (const req of keys) {
        const resp = await cache.match(req);
        if (resp) {
          let sz = Number(resp.headers.get("content-length")) || 0;
          if (!sz) {
            try { sz = (await resp.clone().blob()).size; } catch { sz = 0; }
          }
          bucketBytes[label] += sz;
          bytes += sz;
        }
      }
    } catch {
      counts[label] = 0;
    }
  }
  return {
    ...counts,
    entries,
    bytes,
    cores_bytes: bucketBytes.cores,
    roms_bytes: bucketBytes.roms,
    art_bytes: bucketBytes.art,
  };
}

export async function clearAllCaches() {
  if (!canCache()) return;
  await Promise.all([
    caches.delete(CORE_CACHE),
    caches.delete(ROM_CACHE),
    caches.delete(ART_CACHE),
  ]);
}
