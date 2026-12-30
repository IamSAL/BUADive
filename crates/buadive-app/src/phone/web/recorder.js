// Records speech and keeps every second of it on the phone until it is sent or thrown away.
const RATE = 16000, LIMIT = 120, SHORTEST = .4;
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
    return got?.result;
  } catch (e) { console.warn('Could not store the recording', e); }
}
const pieces = id => IDBKeyRange.bound([id, 0], [id, Infinity]);
const about = ({ id, rate, at, state, why }) => ({ id, rate, at, state, why });
export const seconds = r => r.parts.reduce((n, p) => n + p.length, 0) / r.rate;
export const mark = (r, state, why = null) => { r.state = state; r.why = why; return store(all => all.put(about(r))); };
export const forget = r => store((all, parts) => { all.delete(r.id); parts.delete(pieces(r.id)); });

/** What was still here when the page was closed. One cut off in the middle counts as interrupted. */
export async function left() {
  const found = [];
  for (const r of await store(all => all.getAll()) ?? []) {
    r.parts = await store((_, parts) => parts.getAll(pieces(r.id))) ?? [];
    if (r.state === 'live') { r.state = 'cut'; r.why = 'left'; }
    if (seconds(r) < SHORTEST) await forget(r); else found.push(r);
  }
  return found.sort((a, b) => a.at - b.at);
}
/** 16 kHz mono i16, or null when it is too short to hold a word. */
export async function pcm(r) {
  if (seconds(r) < SHORTEST) return null;
  const sound = new AudioBuffer({ length: r.parts.reduce((n, p) => n + p.length, 0), sampleRate: r.rate }), wave = sound.getChannelData(0);
  let at = 0; for (const p of r.parts) for (const v of p) wave[at++] = v / 32768;
  const off = new OfflineAudioContext(1, Math.min(LIMIT * RATE, Math.ceil(sound.duration * RATE)), RATE), from = off.createBufferSource();
  from.buffer = sound; from.connect(off.destination); from.start();
  const out = (await off.startRendering()).getChannelData(0), view = new DataView(new ArrayBuffer(out.length * 2));
  out.forEach((v, i) => view.setInt16(i * 2, Math.max(-1, Math.min(1, v)) * 32767, true));
  return view.buffer;
}

export class Recorder {
  /** `oncut(why)` is told when the phone takes the microphone away. */
  constructor(oncut) { this.oncut = oncut; }
  get secs() { return this.now ? seconds(this.now) : 0; }
  level() {
    if (!this.meter || !this.now) return 0;
    this.meter.getFloatTimeDomainData(this.wave); let sum = 0; for (const v of this.wave) sum += v * v;
    const loud = Math.min(1, Math.sqrt(sum / this.wave.length) * 7); this.eased += (loud - this.eased) * .3; return this.eased;
  }
  /** One question to the phone at a time: a second microphone would stay on for good. */
  open() { clearTimeout(this.closing); return this.opening ??= this.prepare().finally(() => this.opening = null); }
  async prepare() {
    this.sound ??= new AudioContext(); this.sound.resume();
    if (!this.mic) {
      const mic = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: false, noiseSuppression: true, autoGainControl: true } });
      const track = mic.getAudioTracks()[0]; let quiet;
      track.onended = () => this.lost(); track.onmute = () => quiet = setTimeout(() => this.mic === mic && this.lost(), 1500); track.onunmute = () => clearTimeout(quiet);
      this.sound.onstatechange = () => { if (this.sound?.state === 'interrupted') this.lost(); };
      await (this.loaded ??= this.sound.audioWorklet.addModule('/assets/tap.js').catch(e => { this.loaded = null; throw e; }));
      this.from = this.sound.createMediaStreamSource(mic); this.meter = new AnalyserNode(this.sound, { fftSize: 1024 }); this.wave = new Float32Array(1024);
      this.tap = new AudioWorkletNode(this.sound, 'tap'); this.tap.port.onmessage = e => e.data ? this.take(e.data) : this.flushed?.();
      // Browsers only run what leads to the speaker. The tap itself stays silent.
      this.from.connect(this.meter); this.from.connect(this.tap).connect(this.sound.destination); this.mic = mic;
    }
    // After a phone call iPhone may never start this sound again, so the next try gets a new one.
    await Promise.race([this.sound.resume(), new Promise((_, fail) => setTimeout(() => fail(new DOMException('No sound', 'NotReadableError')), 5000))])
      .catch(e => { this.close(); this.sound.close(); this.sound = this.loaded = null; throw e; });
  }
  /** Begins right away. `open` comes first. */
  start() {
    this.eased = 0; this.stored = 0; this.now = { id: crypto.randomUUID(), rate: this.sound.sampleRate, at: Date.now(), parts: [] };
    mark(this.now, 'live');
  }
  /** iPhone may keep sound off until the finger is lifted. */
  wake() { this.sound?.resume(); }
  take(part) {
    const r = this.now; if (!r) return;
    r.parts.push(part); let n = 0; for (let i = this.stored; i < r.parts.length; i++) n += r.parts[i].length;
    if (n >= r.rate) this.save();
  }
  save() {
    const r = this.now, from = this.stored; this.stored = r.parts.length; if (from === this.stored) return;
    const fresh = r.parts.slice(from); return store((_, parts) => fresh.forEach((p, i) => parts.put(p, [r.id, from + i])));
  }
  /** Ends the recording and hands it over, stored as not sent yet. */
  async finish() {
    // The last word is often still being said as the finger lifts.
    await new Promise(done => setTimeout(done, 250));
    const done = new Promise(ok => { this.flushed = ok; setTimeout(ok, 300); }); this.tap?.port.postMessage(0); await done;
    return this.end('failed');
  }
  end(state, why) {
    const r = this.now; if (!r) return null;
    this.save(); this.now = null; mark(r, state, why); this.rest(); return r;
  }
  cancel() { const r = this.now; this.now = null; if (r) forget(r); this.rest(); }
  /** Stays ready for a while, for the next command. */
  rest() { clearTimeout(this.closing); if (document.hidden) this.close(); else this.closing = setTimeout(() => this.close(), 30000); }
  lost() { this.close(); this.oncut('mic'); }
  close() {
    clearTimeout(this.closing); this.mic?.getTracks().forEach(t => { t.onended = t.onmute = null; t.stop(); });
    this.from?.disconnect(); this.tap?.disconnect(); this.mic = this.from = this.tap = this.meter = null; this.sound?.suspend();
  }
}
