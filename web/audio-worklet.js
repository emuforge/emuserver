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
