// Live: cuts talk into sentences while it goes on, with the Mac listening along when it can.
import { ApiError } from '/assets/net.js';
const RATE = 16000;
/** Seconds of quiet that end a sentence: found by the phone alone, and while the Mac should have said so long before. */
const PAUSE = .9, LATE = 3;
/** Seconds after the last word that still belong to it, before the first one, and without any that are kept. */
const AFTER = .3, BEFORE = 2, KEPT = 10;
/** Quiet seconds that end Live. */
export const QUIET = 120;
/** How many 20 ms pieces with a voice in them make a word. */
const WORD = 5;

/** Where there was a voice, judged by how much louder it is than the quietest moment of the last seconds. */
export class Voice {
  constructor() { this.at = []; this.levels = []; }
  /** `end` is the number of the sample after `part`. */
  add(part, end, rate) {
    const n = Math.round(rate / 50), begin = end - part.length;
    for (let i = 0; i + n <= part.length; i += n) {
      let sum = 0, square = 0; for (let k = i; k < i + n; k++) { const v = part[k] / 32768; sum += v; square += v * v; }
      const level = Math.sqrt(Math.max(0, square / n - (sum / n) ** 2)); this.levels.push(level); if (this.levels.length > 200) this.levels.shift();
      const floor = Math.min(...this.levels);
      // In a loud place a voice can't be three times louder than the rest.
      if (level > Math.max(.004, Math.min(3 * floor, Math.max(.06, 1.6 * floor)))) { this.at.push(begin + i + n); if (this.sure) this.heard = Date.now(); }
    }
    // A knock is not the beginning of a sentence.
    if (!this.sure && end - this.at.at(-1) > rate) this.at = [];
  }
  get sure() { return this.at.length >= WORD; }
  since(from) { this.at = this.at.filter(at => at > from); }
  /** The end of the last word before the longest quiet of at least `min` samples after `from`, up to `end`. */
  gap(from, end, min) {
    let best = null, most = min; const at = [...this.at, end];
    for (let i = WORD; i < at.length; i++) if (at[i - 1] >= from && at[i] - at[i - 1] >= most) { most = at[i] - at[i - 1]; best = at[i - 1] + most / 2; } return best && Math.round(best);
  }
  /** The same for the last such quiet. */
  last(end, min, after) { const at = [...this.at, end]; for (let i = at.length - 1; i >= WORD; i--) if (at[i] - at[i - 1] >= min) return at[i - 1] + after; return null; }
}

/** One connection to `/api/live`. Its samples are numbered from 0, whatever the microphone's own rate is. */
export class Line {
  constructor(rec, { held, onopen, onpause, onwords, onclose }) {
    this.rate = rec.rate; this.step = rec.rate / RATE; this.half = Math.ceil(16 * Math.max(1, this.step)); this.filters = new Map(); this.next = 0; this.asked = new Map();
    const ws = this.ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/live${held ? '?held' : ''}`); ws.binaryType = 'arraybuffer';
    ws.onopen = () => { if (this.gone) return; const r = rec.now; if (!r) return this.close(); this.open = true; this.base = this.begin = r.from; this.kept = new Int16Array(0); r.parts.forEach(p => this.feed(p)); onopen(); };
    ws.onmessage = e => {
      if (this.gone) return; const got = JSON.parse(e.data);
      if (got.t === 'pause') onpause(this.place(got.at)); else if (got.t === 'words') onwords(this.place(got.from), got.text);
      else if (got.t === 'taken' || got.t === 'refused') this.asked.get(got.id)?.(got);
    };
    ws.onclose = e => { if (!this.gone) { this.close(); onclose(e.code); } }; this.onclose = onclose;
  }
  place(number) { return this.base + Math.round(number * this.step); }
  number(place) { return Math.ceil((place - this.base) / this.step); }
  weights(turn) {
    let w = this.filters.get(turn); if (w) return w;
    const { half, step } = this, cut = step > 1 ? .45 / step : .5; let all = 0; w = new Float64Array(2 * half);
    for (let i = 0; i < 2 * half; i++) { const t = i - half + 1 - turn, x = 2 * Math.PI * cut * t; all += w[i] = (Math.abs(x) < 1e-9 ? 1 : Math.sin(x) / x) * Math.cos(Math.PI * t / (2 * half + 2)) ** 2; }
    this.filters.set(turn, w = w.map(v => v / all)); return w;
  }
  feed(part) {
    if (!this.open) return; const all = new Int16Array(this.kept.length + part.length); all.set(this.kept); all.set(part, this.kept.length);
    const { half, begin } = this, out = [], end = begin + all.length;
    for (;; this.next++) {
      const whole = Math.floor(this.next * this.rate / RATE), first = this.base + whole - half + 1 - begin; if (this.base + whole + half >= end) break;
      const w = this.weights(this.next * this.rate % RATE / RATE); let v = 0; for (let i = Math.max(0, -first); i < w.length; i++) v += w[i] * all[first + i]; out.push(Math.max(-32768, Math.min(32767, Math.round(v))));
    }
    const drop = Math.max(0, Math.min(all.length, this.base + Math.floor(this.next * this.step) - half - begin)); this.kept = all.slice(drop); this.begin += drop;
    for (let i = 0, from = this.next - out.length; i < out.length; i += RATE) {
      const some = out.slice(i, i + RATE), view = new DataView(new ArrayBuffer(4 + 2 * some.length)); view.setUint32(0, from + i); some.forEach((v, k) => view.setInt16(4 + 2 * k, v, true)); this.ws.send(view.buffer);
    }
    // A minute behind, the Mac is of no help.
    if (this.ws.bufferedAmount > 120 * RATE) this.fail();
  }
  /** The last samples wait for the ones after them, which never come. */
  flush() { this.feed(new Int16Array(2 * this.half + Math.ceil(this.step))); }
  /** Makes what was said from `from` up to `to` a message. False means it has to be sent in the usual way. */
  async take(id, from, to, abort) {
    const a = this.open ? this.number(from) : -1, b = this.number(to); if (a < 0 || b > this.next || this.next - a > 115 * RATE) return false;
    let late; const got = await new Promise((done, fail) => {
      late = setTimeout(() => this.fail(), 4000); this.asked.set(id, done); this.ws.send(JSON.stringify({ t: 'take', id, from: a, to: b }));
      abort.signal.addEventListener('abort', () => fail(new ApiError('Removed.')));
    }).finally(() => { clearTimeout(late); this.asked.delete(id); });
    if (got?.t === 'taken') return true; if (got?.status === 423 || got?.status === 429) throw new ApiError(got.error, got.status); return false;
  }
  /** Open, but of no use. */
  fail() { if (this.gone) return; this.close(); this.onclose(0); }
  close() { this.gone = true; this.open = false; for (const answer of [...this.asked.values()]) answer(null); this.ws.close(); }
}

/** Runs on top of a recording that goes on: `begin` while the recorder has one. */
export class Live {
  /** `onsentence(message, whole)` gets each one as it ends, `onwords()` hears of a change, `onend(why)` says that it can't go on, `waiting()` lists what was not sent yet. */
  constructor(rec, { onsentence, onwords, onend, waiting }) { Object.assign(this, { rec, onsentence, onwords, onend, waiting, words: '', on: false, held: false, old: new Set() }); rec.onpart = part => this.part(part); }
  get quiet() { return this.on ? (Date.now() - Math.max(this.began, this.rec.voice.heard ?? 0)) / 1000 : 0; }
  begin() {
    const { rec } = this; this.on = true; this.held = false; this.began = Date.now(); this.words = ''; this.tries = 0; this.since = rec.now.from;
    // What was said before the last pause is a message, and what came after it is still being said.
    const at = rec.voice.last(rec.at, .6 * rec.rate, AFTER * rec.rate); if (at) this.cut(at);
    // A connection from while the button was held knows no sentences.
    this.unhook(); this.connect();
  }
  /** Lets the Mac hear a recording that is sent as one while it is made, so that nothing is left to send when it ends. */
  hold() { this.held = true; this.tries = 0; this.connect(); }
  connect() {
    clearTimeout(this.again); if (!this.on && !this.held || this.line) return;
    const line = this.line = new Line(this.rec, {
      held: this.held,
      onopen: () => { this.tries = 0; this.trusted = true; },
      onpause: at => { if (line !== this.line || !this.on) return; this.trusted = true; if (at <= this.rec.at && at - this.rec.now.from >= .4 * this.rec.rate) this.cut(at); },
      onwords: (from, text) => { if (line !== this.line || !this.on || from < this.since - 2) return; if (text) this.rec.voice.heard = Date.now(); this.words = text; this.onwords(); },
      onclose: code => {
        this.old.delete(line); if (line !== this.line) return; this.line = null; if (code === 4004) return this.on && this.onend('locked');
        // 4002: Live was started again in another window, which should keep it.
        if (code !== 4002) this.again = setTimeout(() => this.connect(), Math.min(15000, 500 * 2 ** this.tries++));
      } });
  }
  /** The way to the Mac is a new one. */
  hurry() { this.lose(); this.tries = 0; this.connect(); }
  lose() { this.line?.fail(); }
  part(part) {
    const { rec } = this; this.line?.feed(part); if (!this.on || rec.muted) return;
    if (this.quiet >= QUIET) return this.onend('quiet');
    const { voice, rate, at } = rec, long = (at - rec.now.from) / rate;
    if (!voice.sure && !this.words) { if (long > KEPT + 2) rec.trim(at - KEPT * rate); return; }
    // The longest a message may be is near, so a shorter pause has to do, and in the end any gap between words.
    if (long > 115) return this.cut(voice.gap(at - 30 * rate, at, 0) ?? Math.round(at - .1 * rate));
    // Words that only the Mac heard have no end here.
    const end = voice.at.at(-1), own = end ? (at - end) / rate : (Date.now() - voice.heard) / 1000 - LATE; if (!(own >= (long > 60 ? .4 : this.line?.open && this.trusted ? LATE : PAUSE))) return;
    if (this.line?.open) this.trusted = false; this.cut(end ? end + Math.round(Math.min(AFTER, own / 2) * rate) : at);
  }
  /** Quiet before the first word is no part of the message. */
  first() { const { rec } = this, [at] = rec.voice.at; return at && (rec.voice.sure || !this.words) ? Math.max(rec.now.from, at - BEFORE * rec.rate) : rec.now.from; }
  cut(at) {
    const from = this.first(), m = this.rec.split(from, at); this.mark(m, from, at); this.words = ''; this.since = at; this.onsentence(m);
  }
  mark(m, from, to) {
    // Where nobody saw a word, finding none is no news.
    m.guess = this.words; m.unsure = !this.words; const { line } = this; if (line?.open) m.take = abort => line.take(m.id, from, to, abort);
  }
  /** Sends the last words, or lets the recording go when there are none. */
  finish() {
    const { rec } = this, sure = !!(rec.voice.at.length || this.words); rec.trim(this.first()); this.on = false; const { r, whole } = rec.finish();
    const all = whole.then(() => { this.line?.flush(); this.mark(r, r.from, r.from + r.length); this.leave(); }); if (sure) this.onsentence(r, all); else all.then(() => rec.voice.at.length > 2 ? this.onsentence(r) : rec.drop(r));
  }
  /** Ends a held recording. Once `whole` settles the Mac is asked for it, if it heard all of it. */
  send() {
    const { r, whole } = this.rec.finish();
    return { r, whole: whole.then(() => { const { line } = this; line?.flush(); if (line?.open) r.take = abort => line.take(r.id, r.from, r.from + r.length, abort); this.leave(); }) };
  }
  /** Nothing of a held recording is wanted. The Mac lets go of what it heard at once. */
  cancel() { this.line?.close(); this.line = null; this.leave(); this.rec.cancel(); }
  /** What is left of it when it breaks off, if anything. */
  broken(why) { const { rec } = this; this.on = false; const some = rec.voice.at.length > 2 || this.words; if (some) rec.trim(this.first()); this.leave(); return some ? rec.cut(why) : void rec.cancel(); }
  /** The recording goes on without being sent. */
  keep() { const { rec } = this; if (!this.on) return; rec.trim(this.words ? this.first() : Math.max(rec.now.from, (rec.voice.at[0] ?? rec.at) - BEFORE * rec.rate)); this.leave(); this.hold(); }
  leave() { this.on = this.held = false; this.words = ''; this.unhook(); }
  /** A connection that a message may still need stays open for it. */
  unhook() { clearTimeout(this.again); if (this.line) this.old.add(this.line); this.line = null; this.tidy(); }
  /** Lets go of a connection once no message needs it. */
  tidy() { if (!this.waiting().some(m => m.take || m.taking)) for (const line of this.old) { line.close(); this.old.delete(line); } }
}
