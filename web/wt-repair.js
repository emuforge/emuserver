// Selkies WebTransport Reed-Solomon GF(2^8) shard reassembler (`crates/selkies-wt/src/repair.rs`
// and `join.rs`). Loaded by `stream-worker.js` via `importScripts("./wt-repair.js")`.
// MPL-2.0 (adapted from Selkies web-core `lib/webtransport-repair.ts`).

const WT_SHARD_OPCODE = 0x0a;
const WT_SHARD_HEADER_BYTES = 19;
const WT_SHARD_PARITY_X = 160;
const WT_SHARD_REORDER_MS = 4;
const WT_SHARD_MESSAGE_MAX = 32 * 1024 * 1024;
const WT_SHARD_MESSAGES_MAX = 512;

const WT_EXP = new Uint8Array(512);
const WT_LOG = new Uint8Array(256);
for (let i = 0, x = 1; i < 255; i++) {
  WT_EXP[i] = WT_EXP[i + 255] = x;
  WT_LOG[x] = i;
  x <<= 1;
  if (x & 0x100) x ^= 0x11d;
}

function wtShardInverse(a) {
  return WT_EXP[255 - WT_LOG[a]];
}

function wtShardCoefficient(parity, data) {
  return wtShardInverse((WT_SHARD_PARITY_X + parity) ^ data);
}

function wtShardAdd(to, from, factor) {
  if (!factor) return;
  const by = WT_LOG[factor];
  for (let i = 0; i < from.length; i++) {
    if (from[i]) to[i] ^= WT_EXP[by + WT_LOG[from[i]]];
  }
}

function wtRebuildShards(data, parity, size) {
  const gone = [];
  for (let i = 0; i < data.length; i++) {
    if (!data[i]) gone.push(i);
  }
  if (gone.length === 0) return true;
  if (parity.length < gone.length) return false;
  const rows = parity.slice(0, gone.length).map(({ number, bytes }) => {
    const sum = new Uint8Array(size);
    sum.set(bytes);
    for (let place = 0; place < data.length; place++) {
      if (data[place]) wtShardAdd(sum, data[place], wtShardCoefficient(number, place));
    }
    return { of: Uint8Array.from(gone, (place) => wtShardCoefficient(number, place)), sum };
  });
  for (let i = 0; i < gone.length; i++) {
    const pivot = rows.findIndex((row, at) => at >= i && row.of[i] !== 0);
    if (pivot < 0) return false;
    [rows[i], rows[pivot]] = [rows[pivot], rows[i]];
    const by = WT_LOG[wtShardInverse(rows[i].of[i])];
    for (const part of [rows[i].of, rows[i].sum]) {
      for (let j = 0; j < part.length; j++) {
        if (part[j]) part[j] = WT_EXP[by + WT_LOG[part[j]]];
      }
    }
    for (let at = 0; at < rows.length; at++) {
      const factor = rows[at].of[i];
      if (at === i || !factor) continue;
      wtShardAdd(rows[at].of, rows[i].of, factor);
      wtShardAdd(rows[at].sum, rows[i].sum, factor);
    }
  }
  for (let i = 0; i < gone.length; i++) data[gone[i]] = rows[i].sum;
  return true;
}

class WtShardJoiner {
  constructor(onMessage) {
    this._onMessage = onMessage;
    this._messages = new Map();
    this._next = 0;
    this._sent = 0;
    this.roundTrip = 100;
    this.rebuilt = 0;
    this.again = 0;
  }

  waits() {
    return this._messages.size > 0;
  }

  push(bytes, now) {
    if (bytes.byteLength < WT_SHARD_HEADER_BYTES || bytes[0] !== WT_SHARD_OPCODE) return true;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const number = view.getUint32(1);
    const controls = view.getUint32(5);
    const length = view.getUint32(9);
    const blockIdx = bytes[13];
    const place = bytes[14];
    const dataCount = bytes[15];
    const extraCount = bytes[16];
    const rtt = view.getUint16(17);
    if (rtt > 0) this.roundTrip = rtt;
    if (length === 0 || length > WT_SHARD_MESSAGE_MAX || dataCount === 0 || dataCount > WT_SHARD_PARITY_X) {
      return true;
    }
    if (place >= dataCount + extraCount) return true;
    if (((number - this._next) | 0) >= 0) {
      if (!this._upTo(number, now)) return false;
    }
    const message = this._messages.get(number);
    if (!message) return true;
    if (message.length < 0) {
      message.controls = controls;
      message.length = length;
    }
    message.at = now;
    let block = message.blocks[blockIdx];
    if (!block) {
      block = {
        data: new Array(dataCount).fill(null),
        parity: [],
        came: 0,
        extra: extraCount,
        last: 0,
        whole: false,
      };
      message.blocks[blockIdx] = block;
    }
    if (block.whole) return true;
    if (place > block.last) block.last = place;
    const payload = bytes.subarray(WT_SHARD_HEADER_BYTES);
    if (place < block.data.length) {
      if (!block.data[place]) {
        block.data[place] = payload.slice();
        block.came++;
      }
    } else {
      const pNum = place - block.data.length;
      if (!block.parity.some((p) => p.number === pNum)) {
        block.parity.push({ number: pNum, bytes: payload.slice() });
      }
    }
    if (block.came + block.parity.length < block.data.length) return true;
    let size = 0;
    for (const s of block.data) if (s && s.byteLength > size) size = s.byteLength;
    for (const p of block.parity) if (p.bytes.byteLength > size) size = p.bytes.byteLength;
    if (block.came < block.data.length) {
      const lost = block.data.length - block.came;
      if (!wtRebuildShards(block.data, block.parity, size)) return true;
      this.rebuilt += lost;
    }
    block.whole = true;
    this._finish(message, size);
    return true;
  }

  done(number, now) {
    this._upTo(number, now);
    this._messages.delete(number);
  }

  sent(mark, now) {
    if (((mark - this._sent) | 0) <= 0) return true;
    this._sent = mark;
    return this._upTo((mark - 1) >>> 0, now);
  }

  _upTo(number, now) {
    if (((number - this._next) | 0) > WT_SHARD_MESSAGES_MAX) return false;
    for (; ((number - this._next) | 0) >= 0; this._next = (this._next + 1) >>> 0) {
      this._messages.set(this._next, {
        number: this._next,
        controls: 0,
        length: -1,
        blocks: [],
        at: now,
        asked: 0,
        asks: 0,
      });
    }
    return true;
  }

  _finish(message, size) {
    let have = 0;
    for (let i = 0; i < message.blocks.length; i++) {
      const block = message.blocks[i];
      if (!block || !block.whole) return;
      have += block.data.length;
    }
    if (have * size < message.length) return;
    const whole = new Uint8Array(message.length);
    let at = 0;
    for (const block of message.blocks) {
      for (const shard of block.data) {
        if (!shard) return;
        const take = Math.min(shard.byteLength, message.length - at);
        whole.set(shard.subarray(0, take), at);
        at += Math.min(size, message.length - at);
      }
    }
    this._messages.delete(message.number);
    this._onMessage(message.number, message.controls, whole.buffer);
  }

  missing(now) {
    const due = [];
    const newest = (this._next - 1) >>> 0;
    for (const message of this._messages.values()) {
      if (now - message.at < WT_SHARD_REORDER_MS) continue;
      if (message.asks && now - message.asked < 1.5 * this.roundTrip + 10) continue;
      const passed = message.number !== newest || ((this._sent - message.number) | 0) > 0;
      const places = [];
      message.blocks.forEach((block, i) => {
        if (!block || block.whole) return;
        const sent = passed || i < message.blocks.length - 1 ? block.data.length + block.extra : block.last + 1;
        const late = block.data.length + block.extra - sent;
        const short = block.data.length - block.came - block.parity.length - late;
        if (short <= 0) return;
        const came = new Set(block.parity.map((p) => block.data.length + p.number));
        for (let place = 0, left = message.asks > 1 ? sent : short * (message.asks + 1) + 1; place < sent && left > 0; place++) {
          if (block.data[place] || came.has(place)) continue;
          places.push([i, place]);
          left--;
        }
      });
      const blank = passed && (message.length < 0 || places.length === 0);
      if (!places.length && !blank) {
        if (passed || now - message.at < this.roundTrip / 2 + 30) continue;
      }
      message.asks++;
      message.asked = now;
      this.again += places.length;
      due.push({ number: message.number, places: blank ? [] : places });
    }
    return due;
  }
}
