// MangoHud-style streaming performance overlay (Off / Compact / Detailed).
//
// Detailed mirrors MangoHud's iconic high-contrast top-left HUD: color-coded GPU (green),
// CPU (blue), Codec + FPS/ms (coral-red), NET (amber), Capture->Sent, Frametime, and a live
// neon-green frametime sparkline graph. Compact uses the same high-contrast style in a small,
// unobtrusive single-row bar showing FPS, latency, and video rate.

const MAX_SAMPLES = 120;

export class MangoHud {
  constructor(el) {
    this.el = el;
    this.mode = "Off"; // "Off" | "Compact" | "Detailed"
    this.paused = false;
    this.frametimes = [];
    this.lastFrameTs = 0;
    this.rafVideo = null;
    this.vfcHandle = null;
    this.vfcReceiving = false;
    this.latest = null;
    this.info = null;
    this.clientFps = 0;
    this.encoderName = "H.264";
    this.zeroCopy = false;
    this.hardware = false;
    this.canvas = null;
    this.ctx = null;
    this.#buildDom();
  }

  #buildDom() {
    this.el.innerHTML = "";

    // Compact bar
    this.compactEl = document.createElement("div");
    this.compactEl.className = "mh-compact hidden";
    this.compactEl.innerHTML = `
      <span class="mh-c-val" data-k="fps">--</span><span class="mh-c-unit mh-red">FPS</span>
      <span class="mh-c-sep"></span>
      <span class="mh-c-val" data-k="rtt">--</span><span class="mh-c-unit mh-amber">ms</span>
      <span class="mh-c-sep"></span>
      <span class="mh-c-val" data-k="mbps">--</span><span class="mh-c-unit mh-green">Mbps</span>
    `;

    // Detailed MangoHud block
    this.detailEl = document.createElement("div");
    this.detailEl.className = "mh-detail hidden";
    this.detailEl.innerHTML = `
      <div class="mh-grid">
        <span class="mh-lbl mh-green">GPU</span>
        <span class="mh-val" data-k="gpu">--%</span>
        <span class="mh-val mh-dim" data-k="gpu_tag">VAAPI</span>

        <span class="mh-lbl mh-blue">CPU</span>
        <span class="mh-val" data-k="cpu">--%</span>
        <span class="mh-val" data-k="ram">--G</span>

        <span class="mh-lbl mh-red" data-k="codec_lbl">H264</span>
        <span class="mh-val"><span data-k="fps">--</span><sup class="mh-sup">FPS</sup></span>
        <span class="mh-val"><span data-k="ft">--</span><sup class="mh-sup">ms</sup></span>

        <span class="mh-lbl mh-amber">NET</span>
        <span class="mh-val"><span data-k="mbps">--</span><sup class="mh-sup">Mbps</sup></span>
        <span class="mh-val"><span data-k="rtt">--</span><sup class="mh-sup">ms</sup></span>
      </div>
      <div class="mh-subrow">
        <span class="mh-sublbl mh-red">Capture-Sent</span>
        <span class="mh-subval" data-k="send">-- ms</span>
      </div>
      <div class="mh-subrow">
        <span class="mh-sublbl mh-red">Frametime</span>
        <span class="mh-subval" data-k="ft_small">-- ms</span>
      </div>
      <canvas class="mh-graph" width="248" height="38"></canvas>
    `;

    this.el.append(this.compactEl, this.detailEl);
    this.canvas = this.detailEl.querySelector(".mh-graph");
    this.ctx = this.canvas.getContext("2d");
  }

  #syncVisibility() {
    const show = this.mode !== "Off" && !this.paused;
    this.el.classList.toggle("hidden", !show);
    this.compactEl.classList.toggle("hidden", !show || this.mode !== "Compact");
    this.detailEl.classList.toggle("hidden", !show || this.mode !== "Detailed");
  }

  setMode(mode) {
    const norm = mode === "Compact" || mode === "Detailed" ? mode : "Off";
    this.mode = norm;
    if (norm === "Off") {
      this.detachVideo();
    }
    this.#syncVisibility();
    if (norm !== "Off" && !this.paused) this.#render();
  }

  setPaused(paused) {
    this.paused = Boolean(paused);
    this.#syncVisibility();
    if (!this.paused && this.mode !== "Off") this.#render();
  }

  getMode() {
    return this.mode;
  }

  setStreamMeta({ encoder, hardware, zero_copy } = {}) {
    if (encoder) this.encoderName = encoder;
    if (typeof hardware === "boolean") this.hardware = hardware;
    if (typeof zero_copy === "boolean") this.zeroCopy = zero_copy;
    if (this.mode !== "Off") this.#render();
  }

  attachVideo(videoEl) {
    if (!videoEl || this.rafVideo === videoEl) return;
    this.detachVideo();
    this.rafVideo = videoEl;
    this.lastFrameTs = 0;
    this.vfcReceiving = false;
    if (typeof videoEl.requestVideoFrameCallback === "function") {
      const tick = (now) => {
        if (this.rafVideo !== videoEl) return;
        if (this.lastFrameTs > 0) {
          const dt = now - this.lastFrameTs;
          if (dt > 0.5 && dt < 250) {
            this.vfcReceiving = true;
            this.frametimes.push(dt);
            if (this.frametimes.length > MAX_SAMPLES) this.frametimes.shift();
            if (this.mode === "Detailed" && !this.paused) this.#drawGraph();
          }
        }
        this.lastFrameTs = now;
        this.vfcHandle = videoEl.requestVideoFrameCallback(tick);
      };
      this.vfcHandle = videoEl.requestVideoFrameCallback(tick);
    }
  }

  // A streamed picture was shown, at `now` (performance.now()): the frame times come from these when no
  // video element is there to count them.
  noteFrame(now) {
    if (this.lastFrameTs > 0) {
      const dt = now - this.lastFrameTs;
      if (dt > 0.5 && dt < 250) {
        this.vfcReceiving = true;
        this.frametimes.push(dt);
        if (this.frametimes.length > MAX_SAMPLES) this.frametimes.shift();
        if (this.mode === "Detailed" && !this.paused) this.#drawGraph();
      }
    }
    this.lastFrameTs = now;
  }

  detachVideo() {
    if (this.rafVideo && this.vfcHandle !== null && typeof this.rafVideo.cancelVideoFrameCallback === "function") {
      try {
        this.rafVideo.cancelVideoFrameCallback(this.vfcHandle);
      } catch {}
    }
    this.rafVideo = null;
    this.vfcHandle = null;
    this.lastFrameTs = 0;
    this.vfcReceiving = false;
  }

  updateStats(data) {
    if (!data) return;
    if (data.latest) this.latest = data.latest;
    if (data.info) this.info = data.info;
    if (typeof data.clientFps === "number") this.clientFps = data.clientFps;
    if (data.encoderName) this.encoderName = data.encoderName;
    // Fallback frametime sample when requestVideoFrameCallback is unavailable or canvas sink is active.
    if (!this.vfcReceiving && this.mode === "Detailed") {
      const fps = this.clientFps || this.latest?.encoded_fps || 0;
      if (fps > 1) {
        this.frametimes.push(1000 / fps);
        if (this.frametimes.length > MAX_SAMPLES) this.frametimes.shift();
      }
    }
    if (this.mode !== "Off" && !this.paused) this.#render();
  }

  reset() {
    this.detachVideo();
    this.paused = false;
    this.frametimes = [];
    this.latest = null;
    this.info = null;
    this.clientFps = 0;
    this.setMode("Off");
  }

  #shortCodec() {
    const raw = String(this.info?.codec || this.encoderName || "H264").toLowerCase();
    if (raw.includes("265") || raw.includes("hevc")) return "H265";
    if (raw.includes("vp9")) return "VP9";
    if (raw.includes("av1")) return "AV1";
    return "H264";
  }

  #gpuTag() {
    const hw = this.info?.hardware ?? this.hardware;
    const zc = this.info?.zero_copy ?? this.zeroCopy;
    if (!hw) return "CPU";
    const enc = String(this.info?.encoder || "GPU").toUpperCase();
    const short = enc.includes("VAAPI") ? "VAAPI" : enc.includes("NVENC") ? "NVENC" : "GPU";
    return zc ? `${short} 0C` : short;
  }

  #render() {
    const l = this.latest || {};
    const fps = this.clientFps > 0 ? this.clientFps : (typeof l.encoded_fps === "number" ? Math.round(l.encoded_fps) : 0);
    const recentFt = this.frametimes.length
      ? this.frametimes[this.frametimes.length - 1]
      : (fps > 0 ? 1000 / fps : 0);
    const mbps = typeof l.video_mbps === "number" ? l.video_mbps : null;
    const rtt = typeof l.rtt_ms === "number" ? l.rtt_ms : null;
    const sendMs = typeof l.send_ms === "number" ? l.send_ms : null;
    const encMs = typeof l.encode_ms === "number" ? l.encode_ms : null;
    const gpuPct = typeof l.gpu_percent === "number" ? Math.round(l.gpu_percent) : null;
    const cpuPct = typeof l.cpu_percent === "number" ? Math.round(l.cpu_percent) : null;
    const memUsedGb = typeof l.mem_used === "number" && l.mem_used > 0 ? (l.mem_used / (1024 ** 3)).toFixed(1) : null;

    const setAll = (root, key, val) => {
      const el = root.querySelector(`[data-k="${key}"]`);
      if (el) el.textContent = val;
    };

    if (this.mode === "Compact") {
      setAll(this.compactEl, "fps", fps > 0 ? String(Math.round(fps)) : "--");
      setAll(this.compactEl, "rtt", rtt !== null ? rtt.toFixed(1) : "--");
      setAll(this.compactEl, "mbps", mbps !== null ? mbps.toFixed(1) : "--");
      return;
    }

    setAll(this.detailEl, "gpu", gpuPct !== null ? `${gpuPct}%` : "--%");
    setAll(this.detailEl, "gpu_tag", this.#gpuTag());
    setAll(this.detailEl, "cpu", cpuPct !== null ? `${cpuPct}%` : "--%");
    setAll(this.detailEl, "ram", memUsedGb !== null ? `${memUsedGb}G` : "--G");
    setAll(this.detailEl, "codec_lbl", this.#shortCodec());
    setAll(this.detailEl, "fps", fps > 0 ? String(Math.round(fps)) : "--");
    setAll(this.detailEl, "ft", recentFt > 0 ? recentFt.toFixed(1) : "--");
    setAll(this.detailEl, "mbps", mbps !== null ? mbps.toFixed(2) : "--");
    setAll(this.detailEl, "rtt", rtt !== null ? rtt.toFixed(1) : "--");
    setAll(
      this.detailEl,
      "send",
      sendMs !== null
        ? (encMs !== null ? `${sendMs.toFixed(2)} ms (enc ${encMs.toFixed(2)})` : `${sendMs.toFixed(2)} ms`)
        : "-- ms",
    );
    setAll(this.detailEl, "ft_small", recentFt > 0 ? `${recentFt.toFixed(1)} ms` : "-- ms");
    this.#drawGraph();
  }

  #drawGraph() {
    const ctx = this.ctx;
    const w = this.canvas.width;
    const h = this.canvas.height;
    ctx.clearRect(0, 0, w, h);
    if (this.frametimes.length < 2) return;

    // Subtle 16.7ms / 33.3ms reference guides
    ctx.strokeStyle = "rgba(255, 255, 255, 0.14)";
    ctx.lineWidth = 1;
    ctx.beginPath();
    const y16 = h - (16.67 / 40.0) * h;
    ctx.moveTo(0, y16);
    ctx.lineTo(w, y16);
    ctx.stroke();

    // Neon green MangoHud frametime trace
    ctx.strokeStyle = "#00ff41";
    ctx.lineWidth = 1.8;
    ctx.lineJoin = "round";
    ctx.beginPath();
    const n = this.frametimes.length;
    const step = w / (MAX_SAMPLES - 1);
    const startX = w - (n - 1) * step;
    for (let i = 0; i < n; i++) {
      const ft = Math.max(0, Math.min(40, this.frametimes[i]));
      const x = startX + i * step;
      const y = h - 2 - (ft / 40.0) * (h - 4);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.stroke();
  }
}
