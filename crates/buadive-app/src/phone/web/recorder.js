// Records speech, and keeps every message on the phone until the Mac has it or it is thrown away.
import { ApiError } from '/assets/net.js';
export const LIMIT = 120;
const RATE = 16000, SHORTEST = .4;
/** Seconds after letting go that still count, and seconds before pressing that do. */
const TAIL = .25, LEAD = .3;
/** A command that could not be sent for this long may no longer be wanted, so it asks first. */
const STALE = 15 * 60000;
let opened;
const db = () => opened ??= new Promise((done, fail) => {
  const q = indexedDB.open('dive', 1);
  q.onupgradeneeded = () => { q.result.createObjectStore('recordings', { keyPath: 'id' }); q.result.createObjectStore('parts'); };
  q.onsuccess = () => done(q.result); q.onerror = () => fail(q.error);
});
async function store(work) {
  // Private windows may refuse storage. The recording then lives only as long as the page.
  try {
    const t = (await db()).transaction(['recordings', 'parts'], 'readwrite'), got = work(t.objectStore('recordings'), t.objectStore('parts'));
    await new Promise((done, fail) => { t.oncomplete = done; t.onerror = t.onabort = () => fail(t.error); });
    return got ? got.result : null;
  } catch (e) { console.warn('Could not store the message', e); }
}
const pieces = id => IDBKeyRange.bound([id, 0], [id, Infinity]);
const about = ({ id, at, since, state, why, error, text, rate, secs }) => ({ id, at, since, state, why, error, text, rate, secs });
const length = r => r.parts.reduce((n, p) => n + p.length, 0) / r.rate;
const mark = (m, state = m.state) => { m.state = state; if (!m.gone) return store(all => all.put(about(m))); };
const forget = m => { m.gone = true; return store((all, parts) => { all.delete(m.id); parts.delete(pieces(m.id)); }); };
const load = async m => m.parts ?? await store((_, parts) => parts.getAll(pieces(m.id))) ?? [];
let latest = 0;
/** Later messages always sort after earlier ones, whatever the phone's clock does. */
const now = () => latest = Math.max(Date.now(), latest + 1);

/** What was still here when the page was closed. A recording cut off in the middle counts as interrupted. */
async function left() {
  const found = [];
  for (const m of await store(all => all.getAll()) ?? []) {
    if (m.text === undefined && (m.state === 'live' || !m.secs)) { m.parts = await load(m); m.secs = length(m); m.parts = null; }
    if (m.state === 'live') { m.state = 'cut'; m.why = 'left'; mark(m); }
    if (m.state === 'cut' && m.secs < SHORTEST) forget(m); else found.push(m);
  }
  found.sort((a, b) => a.at - b.at); latest = found.at(-1)?.at ?? 0; return found;
}
/** 16 kHz mono i16, or null when it is too short to hold a word. */
async function pcm(m) {
  const r = { rate: m.rate, parts: await load(m) }; if (length(r) < SHORTEST) return null;
  const sound = new AudioBuffer({ length: r.parts.reduce((n, p) => n + p.length, 0), sampleRate: r.rate }), wave = sound.getChannelData(0);
  let at = 0; for (const p of r.parts) for (const v of p) wave[at++] = v / 32768;
  const off = new OfflineAudioContext(1, Math.min(LIMIT * RATE, Math.ceil(sound.duration * RATE)), RATE), from = off.createBufferSource();
  from.buffer = sound; from.connect(off.destination); from.start();
  const out = (await off.startRendering()).getChannelData(0), view = new DataView(new ArrayBuffer(out.length * 2));
  out.forEach((v, i) => view.setInt16(i * 2, Math.max(-1, Math.min(1, v)) * 32767, true));
  return view.buffer;
}

/** Messages on their way to the Mac, in the order they were said or typed, one at a time. */
export class Outbox {
  /** `send(message, sound, abort)` hands one to the Mac. `changed()` is called after every step. */
  constructor(send, changed) { this.send = send; this.changed = changed; this.list = []; this.tries = 0; this.paused = false; }
  async open() { this.list = await left(); for (const m of this.list) m.before = true; }
  find(id) { return this.list.find(m => m.id === id); }
  write(text) { const m = { id: crypto.randomUUID(), at: now(), text }; this.add(m); return m; }
  /** `whole` settles once the last of the recording is in. The message keeps its place meanwhile. */
  add(m, whole) { m.since = Date.now(); m.whole = whole; this.list.push(m); mark(m, 'ready'); this.go(); }
  /** Interrupted recordings wait here for an answer. */
  keep(m) { if (m.secs < SHORTEST) forget(m); else this.list.push(m); }
  /** Sends again, or for the first time after an interruption. */
  retry(list) { for (const m of list) { m.since = Date.now(); m.why = m.error = null; mark(m, 'ready'); } this.go(); }
  /** Once more as a new message, for one the Mac took and could not write down. */
  async again(m) {
    const n = { id: crypto.randomUUID(), at: now(), rate: m.rate, secs: m.secs, parts: await load(m) }; this.drop(m.id);
    this.add(n, store((_, parts) => n.parts.forEach((p, i) => parts.put(p, [n.id, i]))).then(done => { if (done !== undefined) n.parts = null; }));
  }
  drop(id) { const m = this.find(id); if (!m) return; this.list = this.list.filter(x => x !== m); forget(m); if (this.now?.m === m) this.now.abort.abort(); }
  fail(list, error, why = null) { for (const m of list) { m.error = error; m.why = why; mark(m, 'failed'); } }
  get ready() { return this.list.filter(m => m.state === 'ready'); }
  /** Tries right away. What was on its way over a connection that is gone starts over. */
  hurry(gone) { this.tries = 0; if (gone && this.now?.sent) { this.now.over = true; this.now.abort.abort(); } else this.go(); }
  async go() {
    clearTimeout(this.again); const m = this.ready[0]; if (!m || this.now || this.paused) return;
    const abort = new AbortController(), mine = this.now = { m, abort }; let wait = 0;
    try {
      await m.whole; const old = this.ready.filter(x => Date.now() - x.since > STALE); let sound = null;
      if (m.text === undefined && !old.includes(m)) try { sound = await pcm(m); } catch (e) { console.warn(e); throw new ApiError('This phone could not prepare it.', 400); }
      if (old.includes(m)) this.fail(old, "Your Mac couldn't be reached for a while.");
      else if (m.text === undefined && !sound) this.fail([m], null, 'silence');
      else if (this.list.includes(m) && !this.paused) {
        mine.sent = m.tried = true; await this.send(m, sound, abort); this.tries = 0; this.renew(); m.full = m.stuck = false; m.sentAt = Date.now();
        // The Mac may still fail to write it down, so the sound stays until it has.
        if (this.list.includes(m)) if (m.text === undefined) mark(m, 'sent'); else { m.state = 'sent'; forget(m); }
      }
    } catch (e) {
      if (!this.list.includes(m) || m.state !== 'ready') { /* removed, or held back, while it was on its way */ }
      else if (!e.status) { m.stuck = !mine.over; wait = mine.over ? 0 : Math.min(8000, 1000 * 2 ** this.tries++); }
      else if (e.status === 429) { m.full = true; m.stuck = false; this.renew(); wait = 3000; }
      // While the Mac is locked the next ones would hear the same, and sent later they would overtake this one.
      else this.fail(e.status === 423 ? this.ready : [m], e.message);
    }
    this.now = null; this.changed(); if (wait) this.again = setTimeout(() => this.go(), wait); else this.go();
  }
  /** The Mac answers, so waiting here is no reason to doubt the others. */
  renew() { for (const m of this.ready) m.since = Date.now(); }
}

export class Recorder {
  /** `oncut(why)` is told when the phone takes the microphone away. */
  constructor(oncut) { this.oncut = oncut; this.heard = []; this.before = []; }
  get secs() { return this.now ? length(this.now) : 0; }
  level() {
    if (!this.meter || !this.now) return 0;
    this.meter.getFloatTimeDomainData(this.wave); let sum = 0; for (const v of this.wave) sum += v * v;
    const loud = Math.min(1, Math.sqrt(sum / this.wave.length) * 7); this.eased += (loud - this.eased) * .3; return this.eased;
  }
  /** One question to the phone at a time: a second microphone would stay on for good. */
  open() { clearTimeout(this.closing); this.hurry?.(); return this.opening ??= this.prepare().finally(() => this.opening = null); }
  /** Loads what it needs while the Mac answers, so the first press is quick and works without a connection. */
  warm() { this.sound ??= new AudioContext(); return this.loaded ??= this.sound.audioWorklet?.addModule('/assets/tap.js').catch(e => { this.loaded = null; throw e; }); }
  async prepare() {
    const loaded = this.warm(); this.sound.resume();
    if (!this.mic) {
      const mic = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: false, noiseSuppression: true, autoGainControl: true } });
      const track = mic.getAudioTracks()[0]; let quiet;
      track.onended = () => this.lost(); track.onmute = () => quiet = setTimeout(() => this.mic === mic && this.lost(), 1500); track.onunmute = () => clearTimeout(quiet);
      this.sound.onstatechange = () => { if (this.sound?.state === 'interrupted') this.lost(); };
      await loaded;
      this.from = this.sound.createMediaStreamSource(mic); this.meter = new AnalyserNode(this.sound, { fftSize: 1024 }); this.wave = new Float32Array(1024);
      this.tap = new AudioWorkletNode(this.sound, 'tap'); this.tap.port.onmessage = e => e.data ? this.take(e.data) : this.heard.shift()?.();
      // Browsers only run what leads to the speaker. The tap itself stays silent.
      this.from.connect(this.meter); this.from.connect(this.tap).connect(this.sound.destination); this.mic = mic;
    }
    // After a phone call iPhone may never start this sound again, so the next try gets a new one.
    await Promise.race([this.sound.resume(), new Promise((_, fail) => setTimeout(() => fail(new DOMException('No sound', 'NotReadableError')), 5000))])
      .catch(e => { this.close(); this.sound.close(); this.sound = this.loaded = null; throw e; });
    await this.ending;
  }
  /** Begins right away, with the moment before: people often speak as they press. `open` comes first. */
  start() {
    clearTimeout(this.closing); this.eased = 0; this.stored = 0; this.now = { id: crypto.randomUUID(), rate: this.sound.sampleRate, at: now(), parts: this.before }; this.before = [];
    mark(this.now, 'live');
  }
  /** iPhone may keep sound off until the finger is lifted. */
  wake() { this.sound?.resume(); }
  take(part) {
    const r = this.now;
    if (!r) { this.before.push(part); let n = this.before.reduce((n, p) => n + p.length, 0); while (n - this.before[0].length > LEAD * this.sound.sampleRate) n -= this.before.shift().length; return; }
    r.parts.push(part); let n = 0; for (let i = this.stored; i < r.parts.length; i++) n += r.parts[i].length;
    if (n >= r.rate) this.save();
  }
  save() {
    const r = this.now, from = this.stored; this.stored = r.parts.length;
    const fresh = r.parts.slice(from); if (r.gone) return Promise.resolve();
    return store((_, parts) => fresh.forEach((p, i) => parts.put(p, [r.id, from + i]))).then(done => { if (done === undefined) r.unstored = true; });
  }
  /** Hands the recording over at once. `whole` settles when its last word is in, or right as the next recording begins, so each sound is in exactly one of them. */
  finish() {
    const r = this.now; r.secs = length(r); this.save();
    const whole = this.ending = (async () => {
      await new Promise(done => { this.hurry = done; setTimeout(done, TAIL * 1000); }); this.hurry = null;
      await new Promise(done => { this.heard.push(done); setTimeout(done, 300); this.tap?.port.postMessage(0); }); this.end(r);
    })();
    whole.finally(() => { if (this.ending === whole) this.ending = null; }); return { r, whole };
  }
  end(r) {
    r.secs = length(r); this.save().then(() => { if (!r.unstored) r.parts = null; }); mark(r); this.now = null; this.rest();
  }
  /** Stops in the middle. */
  cut(why) { const r = this.now; r.state = 'cut'; r.why = why; this.end(r); return r; }
  cancel() { const r = this.now; this.now = null; if (r) forget(r); this.rest(); }
  /** Stays ready for a while, for the next command. */
  rest() { clearTimeout(this.closing); if (document.hidden) this.close(); else this.closing = setTimeout(() => this.close(), 30000); }
  /** Off at once, but not before the last word is in. */
  async leave() { this.hurry?.(); await this.ending; if (!this.now) this.close(); }
  lost() { this.close(); this.oncut('mic'); }
  close() {
    clearTimeout(this.closing); this.mic?.getTracks().forEach(t => { t.onended = t.onmute = null; t.stop(); });
    this.from?.disconnect(); this.tap?.disconnect(); this.mic = this.from = this.tap = this.meter = null; this.before = []; this.heard = []; this.sound?.suspend();
  }
}
