// Low-latency ring-buffer AudioWorkletProcessor for interleaved stereo i16 PCM.

class EmuforgeAudio extends AudioWorkletProcessor {
  constructor() {
    super();
    this.cap = 32768;
    this.bufL = new Float32Array(this.cap);
    this.bufR = new Float32Array(this.cap);
    this.read = 0;
    this.write = 0;
    this.port.onmessage = (ev) => {
      if (!ev.data || !ev.data.pcm) return;
      const samples = new Int16Array(ev.data.pcm);
      const frames = samples.length >> 1;
      for (let i = 0; i < frames; i++) {
        const next = (this.write + 1) % this.cap;
        if (next === this.read) {
          this.read = (this.read + 1) % this.cap;
        }
        this.bufL[this.write] = samples[i * 2] / 32768;
        this.bufR[this.write] = samples[i * 2 + 1] / 32768;
        this.write = next;
      }
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0];
    if (!out || out.length === 0) return true;
    const left = out[0];
    const right = out.length > 1 ? out[1] : null;
    for (let i = 0; i < left.length; i++) {
      if (this.read !== this.write) {
        const l = this.bufL[this.read];
        const r = this.bufR[this.read];
        this.read = (this.read + 1) % this.cap;
        left[i] = l;
        if (right) right[i] = r;
      } else {
        left[i] = 0;
        if (right) right[i] = 0;
      }
    }
    return true;
  }
}

registerProcessor("emuforge-audio", EmuforgeAudio);

// A streamed game's sound, as Selkies' own player plays it (its `AudioFrameProcessor`, MPL-2.0): packets
// queue until a target depth, which an underrun from a late delivery deepens and a clean stretch decays
// back; depth standing above the target is trimmed a packet at a time, and a drop-oldest ceiling bounds
// it. Every seam fades over 2 ms. Decoded packets (interleaved stereo f32) come from the stream's worker
// on a port of their own, so they reach this processor whatever the page's thread is doing; `quiet`
// says the sender went silent, so running dry then is not a late delivery.
class StreamAudio extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.channels = options?.processorOptions?.channels || 2;
    this.queue = [];
    this.current = null;
    this.offset = 0;
    this.frameSamples = 0;
    this.learnFrame(960);
    this.target = this.TARGET_MIN;
    this.priming = true;
    this.overCount = 0;
    this.cleanCount = 0;
    this.shiftSlackMin = Infinity;
    this.drainSlackMin = Infinity;
    this.senderQuiet = false;
    this.underrunPending = false;
    this.pendingUnderrunSamples = 0;
    this.underrunSamples = 0;
    this.droppedOldest = 0;
    this.FADE = Math.round(sampleRate * 0.002);
    this.fadeIn = 0;
    this.fadeOut = 0;
    this.lastOut = new Float32Array(8);
    const receive = (data) => {
      if (!data) return;
      if (data.audioData) this.enqueue(data.audioData, Boolean(data.quiet));
      else if (data.quiet) {
        this.senderQuiet = true;
        this.underrunPending = false;
        this.pendingUnderrunSamples = 0;
      }
    };
    this.port.onmessage = (ev) => {
      const d = ev.data;
      if (d?.type === "pcmPort" && d.port) d.port.onmessage = (m) => receive(m.data);
      else if (d?.type === "end") this.ended = true;
      else if (d?.type === "depth") {
        const ms = this.queue.reduce((t, b) => t + (b.length / this.channels / sampleRate) * 1000, 0);
        this.port.postMessage({ type: "depth", ms, target: this.target, underrunSamples: this.underrunSamples, dropped: this.droppedOldest });
      } else receive(d);
    };
  }

  // Sizes the depths for packets of `frames` samples per channel: a floor of two packets, steps of
  // 5 ms, a target of at most 50 ms of slack, and a drop-oldest ceiling 20 ms above it.
  learnFrame(frames) {
    if (!(frames > 0) || frames === this.frameSamples) return;
    this.frameSamples = frames;
    const ms = (frames * 1000) / sampleRate;
    const packets = (d) => Math.max(1, Math.ceil(d / ms - 1e-9));
    this.TARGET_MIN = 2;
    this.TARGET_MAX = 1 + packets(50);
    this.STEP = packets(5);
    this.MAX_BUFFER_PACKETS = this.TARGET_MAX + packets(20);
    if (this.target !== undefined) this.target = Math.min(Math.max(this.target, this.TARGET_MIN), this.TARGET_MAX);
  }

  enqueue(buffer, ending) {
    const pcm = new Float32Array(buffer);
    this.learnFrame(pcm.length / this.channels);
    if (ending) {
      this.underrunPending = false;
      this.pendingUnderrunSamples = 0;
      this.senderQuiet = true;
    } else {
      if (this.underrunPending) {
        this.underrunPending = false;
        this.target = Math.min(this.target + this.STEP, this.TARGET_MAX);
        this.underrunSamples += this.pendingUnderrunSamples;
        this.pendingUnderrunSamples = 0;
        this.cleanCount = 0;
        this.shiftSlackMin = Infinity;
        this.drainSlackMin = Infinity;
      }
      if (this.senderQuiet) this.senderQuiet = false;
      else if (this.drainSlackMin < this.shiftSlackMin) this.shiftSlackMin = this.drainSlackMin;
    }
    this.drainSlackMin = Infinity;
    if (this.queue.length >= this.MAX_BUFFER_PACKETS) this.dropHead();
    this.queue.push(pcm);
  }

  // Priming again after the queue ran dry; what ends it says whether the target deepens.
  reprime(samples) {
    this.priming = true;
    this.overCount = 0;
    if (this.senderQuiet) return;
    this.underrunPending = true;
    this.pendingUnderrunSamples += samples;
  }

  process(_inputs, outputs) {
    if (this.ended) return false;
    const output = outputs[0];
    if (!output || !output[0]) return true;
    const chans = output.length;
    const n = output[0].length;
    if (this.priming) {
      const held = this.queue.length;
      if (held < this.target && !(this.senderQuiet && held > 0)) {
        this.silence(output, 0);
        return true;
      }
      this.priming = false;
      this.fadeIn = this.FADE;
      this.fadeOut = 0;
    }
    if (this.queue.length === 0 && this.current === null) {
      this.fadeOut = this.FADE;
      this.silence(output, 0);
      this.reprime(n);
      return true;
    }
    // The server's clock and this device's are not the same: played at a step a little over or under
    // one, as forge-app's player plays a local game, the depth holds at its target instead of running
    // dry now and then. The step is within half a percent, which is not heard.
    const ch = this.channels;
    const depth = this.queue.reduce((t, b) => t + b.length / ch, 0) + (this.current ? this.current.length / ch - this.offset : 0);
    const want = this.target * this.frameSamples;
    const step = 1 + Math.max(-1, Math.min(1, (depth - want) / want)) * 0.005;
    for (let i = 0; i < n; i++) {
      if (!this.current || this.offset >= this.current.length / ch) {
        if (this.current) this.offset -= this.current.length / ch;
        if (this.queue.length > 0) {
          const slack = this.queue.length - 1;
          if (slack < this.drainSlackMin) this.drainSlackMin = slack;
          this.current = this.queue.shift();
        } else {
          this.current = null;
          this.offset = 0;
          this.fadeOut = this.FADE;
          this.silence(output, i);
          this.reprime(n - i);
          return true;
        }
      }
      const data = this.current;
      const frames = data.length / ch;
      const at = Math.floor(this.offset);
      const frac = this.offset - at;
      const next = at + 1 < frames ? data : this.queue[0];
      const nextAt = at + 1 < frames ? at + 1 : 0;
      const gain = this.fadeIn > 0 ? (this.FADE - this.fadeIn-- + 1) / (this.FADE + 1) : 1;
      for (let c = 0; c < chans; c++) {
        const k = Math.min(c, ch - 1);
        const a0 = data[at * ch + k];
        const a1 = next ? next[nextAt * ch + k] : a0;
        const v = (a0 + (a1 - a0) * frac) * gain;
        output[c][i] = v;
        this.lastOut[c] = v;
      }
      this.offset += step;
    }
    if (this.queue.length > this.target) {
      if (++this.overCount >= 250) {
        this.dropHead();
        this.overCount = 0;
      }
    } else {
      this.overCount = 0;
    }
    if (++this.cleanCount >= 2000) {
      this.cleanCount = 0;
      if (this.target > this.TARGET_MIN && this.shiftSlackMin >= 2 * this.STEP) {
        this.target = Math.max(this.TARGET_MIN, this.target - this.STEP);
      }
      this.shiftSlackMin = Infinity;
    }
    return true;
  }

  // Silence from `from` on, after the rest of a fade-out of the last sample.
  silence(output, from) {
    const n = output[0].length;
    let k = from;
    for (; k < n && this.fadeOut > 0; k++, this.fadeOut--) {
      const g = this.fadeOut / (this.FADE + 1);
      for (let c = 0; c < output.length; c++) output[c][k] = this.lastOut[c] * g;
    }
    for (let c = 0; c < output.length; c++) output[c].fill(0, k);
  }

  // Drops the oldest packet, blending its head into the next one's so that the seam does not click.
  dropHead() {
    const gone = this.queue.shift();
    this.droppedOldest++;
    const next = this.queue[0];
    if (!gone || !next) return;
    const ch = this.channels;
    const frames = Math.min(this.FADE, gone.length / ch, next.length / ch);
    for (let f = 0; f < frames; f++) {
      const w = (f + 1) / (frames + 1);
      for (let c = 0; c < ch; c++) {
        const i = f * ch + c;
        next[i] = gone[i] + (next[i] - gone[i]) * w;
      }
    }
  }
}

registerProcessor("emuforge-stream-audio", StreamAudio);

// A room's microphone where the browser gives a worker no sound (Firefox, Safari): its samples go down a
// port, 1024 at a time.
class Microphone extends AudioWorkletProcessor {
  constructor() {
    super();
    this.port.onmessage = (ev) => (this.line = ev.data.port);
    this.held = new Float32Array(1024);
    this.at = 0;
  }

  process([input]) {
    const from = input?.[0];
    if (!from || !this.line) return true;
    this.held.set(from, this.at);
    this.at += from.length;
    if (this.at === this.held.length) {
      this.line.postMessage(this.held, [this.held.buffer]);
      this.held = new Float32Array(1024);
      this.at = 0;
    }
    return true;
  }
}

registerProcessor("emuforge-mic", Microphone);
