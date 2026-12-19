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
  // Of what is packed on its way, the length says nothing of what comes out.
  const total = size || (res.headers.get("content-encoding") ? 0 : Number(res.headers.get("content-length")) || 0);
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
  const url = `/api/cores/${encodeURIComponent(core.id)}?v=${encodeURIComponent(core.version)}`;
  const { buf } = await fetchStreamedBytes(url, onProgress, core.size, signal);
  return buf;
}

export function fetchRomCached(gameId, versionTag, onProgress, signal) {
  const url = `/api/games/${encodeURIComponent(gameId)}/rom`;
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
