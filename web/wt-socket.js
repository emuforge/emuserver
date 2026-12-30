// WebSocket-compatible Selkies WebTransport client for `stream-worker.js`.
// Loaded via `importScripts("./wt-repair.js", "./wt-socket.js")`.
// MPL-2.0 (adapted from Selkies web-core `lib/webtransport-socket.ts`).

const WT_TEXT = 1;
const WT_BINARY = 2;
const WT_PING = 3;
const WT_PONG = 4;
const WT_CLOSE = 5;
const WT_AGAIN = 6;
const WT_QUIET = 7;
const WT_HEADER = 9;
const WT_LANE_HEADER = 9;
const WT_LANE_LOOSE = 1;
const WT_OPCODE_HERE = 0x0b;
const WT_AGAIN_MAX = 1024;
const WT_TRIAL_PINGS = 8;
const WT_TRIAL_ANSWERS = 5;
const WT_ASK_MS = 4;
const WT_QUIET_MS = 1000;
const WT_PING_MS = 250;
const WT_SILENT_MS = 4000;

function wtHexToBytes(hex) {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function wtFrame(kind, mark, payload) {
  const bytes = payload ? new Uint8Array(payload) : new Uint8Array(0);
  const out = new Uint8Array(WT_HEADER + bytes.byteLength);
  const view = new DataView(out.buffer);
  out[0] = kind;
  view.setUint32(1, bytes.byteLength);
  view.setUint32(5, mark >>> 0);
  if (bytes.byteLength) out.set(bytes, WT_HEADER);
  return out;
}

class WtLaneOrder {
  constructor(onTurn) {
    this._onTurn = onTurn;
    this.bulks = 0;
    this.controls = 0;
    this._bulk = new Map();
    this._control = [];
  }

  has(number) {
    return ((number - this.bulks) | 0) < 0 || this._bulk.has(number);
  }

  bulk(number, controls, buffer) {
    if (this.has(number)) return;
    this._bulk.set(number, { controls, buffer });
    this._settle();
  }

  control(kind, mark, data) {
    if (mark === 0) {
      this._onTurn({ type: "control", kind, data });
      this._control.push({ kind, mark, data: null });
    } else {
      this._control.push({ kind, mark, data });
    }
    this._settle();
  }

  flush() {
    for (const c of this._control.splice(0)) {
      if (c.data !== null) this._onTurn({ type: "control", kind: c.kind, data: c.data });
    }
  }

  _settle() {
    for (;;) {
      let moved = false;
      while (this._control.length) {
        const head = this._control[0];
        if (head.data === null || ((this.bulks - head.mark) | 0) >= 0) {
          this._control.shift();
          this.controls = (this.controls + 1) >>> 0;
          if (head.data !== null) this._onTurn({ type: "control", kind: head.kind, data: head.data });
          moved = true;
        } else {
          break;
        }
      }
      const next = this._bulk.get(this.bulks);
      if (next && ((this.controls - next.controls) | 0) >= 0) {
        this._bulk.delete(this.bulks);
        this.bulks = (this.bulks + 1) >>> 0;
        this._onTurn({ type: "bulk", buffer: next.buffer });
        moved = true;
      }
      if (!moved) break;
    }
  }
}

class WebTransportSocket {
  static async open(offerUrl, lineUrl) {
    if (typeof WebTransport === "undefined") {
      throw new Error("WebTransport API unavailable");
    }
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 3000);
    let offer;
    try {
      const resp = await fetch(offerUrl, { method: "POST", credentials: "same-origin", signal: ctrl.signal });
      if (resp.status === 204 || !resp.ok) throw new Error(`WebTransport offer refused (${resp.status})`);
      offer = await resp.json();
    } finally {
      clearTimeout(timer);
    }
    if (!offer?.ticket || !Array.isArray(offer.hashes) || !offer.hashes.length) {
      throw new Error("Invalid WebTransport offer");
    }
    const target = new URL(offerUrl);
    target.protocol = "https:";
    if (typeof offer.port === "number" && offer.port > 0) target.port = String(offer.port);
    target.pathname = `/${offer.ticket}`;
    target.search = "";

    const transport = new WebTransport(target.href, {
      serverCertificateHashes: offer.hashes.map((h) => ({ algorithm: "sha-256", value: wtHexToBytes(h) })),
    });
    const readyTimeout = setTimeout(() => {
      try { transport.close(); } catch {}
    }, 2500);
    try {
      await transport.ready;
    } finally {
      clearTimeout(readyTimeout);
    }

    if (transport.datagrams) {
      try {
        transport.datagrams.incomingHighWaterMark = 4096;
      } catch {}
    }

    // Run UDP datagram echo trial before accepting the session.
    const dgramWriter = transport.datagrams.writable.getWriter();
    const dgramReader = transport.datagrams.readable.getReader();
    const ping = new Uint8Array([WT_OPCODE_HERE]);
    let replies = 0;
    const trialOk = await new Promise((resolve) => {
      let done = false;
      const finish = (ok) => {
        if (done) return;
        done = true;
        clearTimeout(t);
        resolve(ok);
      };
      const t = setTimeout(() => finish(false), 1400);
      (async () => {
        try {
          while (!done) {
            const { value, done: ended } = await dgramReader.read();
            if (ended) return finish(false);
            if (value && value.byteLength >= 1 && value[0] === WT_OPCODE_HERE) {
              if (++replies >= WT_TRIAL_ANSWERS) return finish(true);
            }
          }
        } catch {
          finish(false);
        }
      })();
      (async () => {
        try {
          for (let i = 0; i < WT_TRIAL_PINGS && !done; i++) {
            await dgramWriter.write(ping);
            await new Promise((r) => setTimeout(r, 20));
          }
        } catch {
          finish(false);
        }
      })();
    });
    if (!trialOk) {
      try { dgramReader.releaseLock(); } catch {}
      try { dgramWriter.releaseLock(); } catch {}
      try { transport.close(); } catch {}
      throw new Error(`WebTransport UDP trial failed (${replies}/${WT_TRIAL_PINGS})`);
    }

    const bi = await transport.createBidirectionalStream();
    let line = null;
    if (lineUrl) {
      try {
        const lu = new URL(lineUrl);
        lu.searchParams.set("wt", offer.ticket);
        line = new WebSocket(lu.href);
      } catch {}
    }
    return new WebTransportSocket(transport, dgramReader, dgramWriter, bi, line);
  }

  constructor(transport, dgramReader, dgramWriter, bi, line) {
    this.readyState = 1; // WebSocket.OPEN
    this.onopen = null;
    this.onmessage = null;
    this.onclose = null;
    this._transport = transport;
    this._dgramReader = dgramReader;
    this._dgramWriter = dgramWriter;
    this._ctrlWriter = bi.writable.getWriter();
    this._ctrlReader = bi.readable.getReader();
    this._line = line;
    this._closed = false;
    this._encoder = new TextEncoder();
    this._decoder = new TextDecoder();
    this._lastSeen = performance.now();
    this._ctrlBuf = new Uint8Array(0);
    this._writeQueue = Promise.resolve();

    this._order = new WtLaneOrder((turn) => this._deliver(turn));
    this._joiner = new WtShardJoiner((num, controls, buf) => this._order.bulk(num, controls, buf));

    this._askTimer = setInterval(() => this._askMissing(), WT_ASK_MS);
    this._watchTimer = setInterval(() => this._watchdog(), WT_PING_MS);

    this._readControl();
    this._readDatagrams();
    this._readUniStreams();
    transport.closed.then(() => this._fail(), () => this._fail());
  }

  send(text) {
    if (this._closed || this.readyState !== 1) return;
    const payload = typeof text === "string" ? this._encoder.encode(text) : new Uint8Array(text);
    const kind = typeof text === "string" ? WT_TEXT : WT_BINARY;
    this._writeControl(wtFrame(kind, this._order.bulks, payload));
  }

  close() {
    if (this._closed) return;
    this._closed = true;
    this.readyState = 3;
    clearInterval(this._askTimer);
    clearInterval(this._watchTimer);
    try {
      this._writeControl(wtFrame(WT_CLOSE, this._order.bulks, new Uint8Array([0x03, 0xe8])));
    } catch {}
    try { this._line?.close(); } catch {}
    try { this._transport.close(); } catch {}
  }

  _writeControl(bytes) {
    this._writeQueue = this._writeQueue
      .then(() => this._ctrlWriter.write(bytes))
      .catch(() => this._fail());
  }

  _deliver(turn) {
    if (this._closed) return;
    if (turn.type === "bulk") {
      this.onmessage?.({ data: turn.buffer });
    } else if (turn.kind === WT_TEXT) {
      this.onmessage?.({ data: this._decoder.decode(turn.data) });
    } else if (turn.kind === WT_BINARY) {
      this.onmessage?.({ data: turn.data.buffer.slice(turn.data.byteOffset, turn.data.byteOffset + turn.data.byteLength) });
    } else if (turn.kind === WT_PING) {
      this._writeControl(wtFrame(WT_PONG, this._order.bulks, turn.data));
    } else if (turn.kind === WT_CLOSE) {
      this._fail();
    }
  }

  _askMissing() {
    if (this._closed || !this._joiner.waits()) return;
    const due = this._joiner.missing(performance.now());
    for (const m of due) {
      const places = m.places.length > WT_AGAIN_MAX ? [] : m.places;
      const payload = new Uint8Array(4 + 2 * places.length);
      new DataView(payload.buffer).setUint32(0, m.number);
      for (let i = 0; i < places.length; i++) {
        payload[4 + i * 2] = places[i][0];
        payload[4 + i * 2 + 1] = places[i][1];
      }
      this._writeControl(wtFrame(WT_AGAIN, this._order.bulks, payload));
    }
  }

  _watchdog() {
    if (this._closed) return;
    const idle = performance.now() - this._lastSeen;
    if (idle >= WT_SILENT_MS) return this._fail();
    if (idle >= WT_QUIET_MS) {
      this._dgramWriter.write(new Uint8Array([WT_OPCODE_HERE])).catch(() => {});
    }
  }

  async _readControl() {
    try {
      while (!this._closed) {
        const { value, done } = await this._ctrlReader.read();
        if (done) break;
        this._lastSeen = performance.now();
        const merged = new Uint8Array(this._ctrlBuf.byteLength + value.byteLength);
        merged.set(this._ctrlBuf, 0);
        merged.set(value, this._ctrlBuf.byteLength);
        let off = 0;
        while (merged.byteLength - off >= WT_HEADER) {
          const view = new DataView(merged.buffer, merged.byteOffset + off, WT_HEADER);
          const kind = merged[off];
          const len = view.getUint32(1);
          const mark = view.getUint32(5);
          if (merged.byteLength - off < WT_HEADER + len) break;
          const data = merged.slice(off + WT_HEADER, off + WT_HEADER + len);
          off += WT_HEADER + len;
          if (kind === WT_QUIET) {
            this._joiner.sent(mark, performance.now());
          } else {
            this._order.control(kind, mark, data);
          }
        }
        this._ctrlBuf = merged.subarray(off);
      }
    } catch {}
    this._fail();
  }

  async _readDatagrams() {
    try {
      while (!this._closed) {
        const { value, done } = await this._dgramReader.read();
        if (done) break;
        this._lastSeen = performance.now();
        if (!value || value.byteLength === 0) continue;
        if (value[0] === WT_OPCODE_HERE) continue;
        if (value[0] === WT_SHARD_OPCODE) {
          if (!this._joiner.push(value, performance.now())) break;
        } else {
          // Audio or loose binary datagram: hand straight through.
          const buf = value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength);
          this.onmessage?.({ data: buf });
        }
      }
    } catch {}
    this._fail();
  }

  async _readUniStreams() {
    try {
      const reader = this._transport.incomingUnidirectionalStreams.getReader();
      while (!this._closed) {
        const { value: stream, done } = await reader.read();
        if (done) break;
        this._drainUni(stream);
      }
    } catch {}
  }

  async _drainUni(stream) {
    try {
      const reader = stream.getReader();
      const chunks = [];
      let total = 0;
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        chunks.push(value);
        total += value.byteLength;
      }
      if (total < WT_LANE_HEADER) return;
      this._lastSeen = performance.now();
      const all = new Uint8Array(total);
      let at = 0;
      for (const c of chunks) {
        all.set(c, at);
        at += c.byteLength;
      }
      const view = new DataView(all.buffer);
      const lane = all[0];
      const num = view.getUint32(1);
      const controls = view.getUint32(5);
      const body = all.buffer.slice(WT_LANE_HEADER);
      if (lane === WT_LANE_LOOSE) {
        this.onmessage?.({ data: body });
      } else {
        this._joiner.done(num, performance.now());
        this._order.bulk(num, controls, body);
      }
    } catch {}
  }

  _fail() {
    if (this._closed) return;
    this._closed = true;
    this.readyState = 3;
    clearInterval(this._askTimer);
    clearInterval(this._watchTimer);
    try { this._order.flush(); } catch {}
    try { this._line?.close(); } catch {}
    try { this._transport.close(); } catch {}
    this.onclose?.();
  }
}
