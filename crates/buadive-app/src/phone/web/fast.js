// The Mac's screen as video, and the line that carries input to it: /api/control in docs/phone.md.
import { windows } from './system.js';

const HEAD = 13;
/// Tried in turn. Some phones refuse the first although they can decode.
const DECODERS = [{ hardwareAcceleration: 'prefer-hardware' }, {}];
const TRIES = 3;
const STUCK = 250, ASK_AGAIN = 500;
const ANSWER_WITHIN = 6000, QUIET = 4000, SLOWEST = 8000;

export const plays = () => 'VideoDecoder' in window;

export class Fast {
  /// `on` has `video(v)` when the Mac describes its picture, `shown(v)` after each one drawn,
  /// `cursor(at)`, `refused()` when the program in front gets nothing from this phone, `opened()` on
  /// each new line, `waiting()` when the line broke and is being made again, and `closed(code)` when
  /// it will not be: a code from the contract, or "unable" when this phone can't play the video, with
  /// what was said about it.
  constructor(on) {
    this.on = on;
    this.canvas = document.createElement('canvas');
    this.canvas.className = 'vnc-video';
    this.pen = this.canvas.getContext('2d', { alpha: false });
    this.due = new Map();
    this.last = this.worth = this.way = this.fails = this.tries = this.heard = this.spoke = this.waits = 0;
    this.holding = () => false;
    this.watch = setInterval(() => this.check(), 1000);
  }

  // ---- the line ----

  open() {
    clearTimeout(this.again);
    const ws = this.ws = new WebSocket(`${location.protocol === 'http:' ? 'ws' : 'wss'}://${location.host}/api/control`);
    ws.binaryType = 'arraybuffer';
    this.last = this.worth = 0;
    this.waits = performance.now();
    ws.onopen = () => {
      if (ws !== this.ws) return;
      this.say({ t: 'show', ...this.wanted });
      this.on.opened();
    };
    ws.onmessage = e => {
      if (ws !== this.ws) return;
      this.heard = performance.now();
      this.waits = 0;
      if (typeof e.data !== 'string') return this.take(e.data);
      const told = JSON.parse(e.data);
      if (told.t === 'cursor') this.on.cursor(told);
      if (told.t === 'refused') this.on.refused();
      if (told.t !== 'video') return;
      this.video = told;
      this.on.video(told);
      this.prepare();
    };
    ws.onclose = e => { if (ws === this.ws) this.lost(e.code, e.reason); };
  }

  lost(code, said) {
    this.hangUp();
    // A PC that can't record its screen has nothing else to offer, so the user has to hear why.
    if (code >= 4002 && code <= 4006 || windows && code === 1011) { this.close(); return this.on.closed(code, said); }
    if (this.resting) return;
    this.again = setTimeout(() => this.open(), Math.min(SLOWEST, 250 * 2 ** this.tries++) * (.75 + Math.random() / 2));
    this.on.waiting();
  }

  hangUp() {
    clearTimeout(this.again);
    this.waits = 0;
    const ws = this.ws;
    this.ws = null;
    ws?.close();
    this.forget();
  }

  close() {
    clearInterval(this.watch);
    this.hangUp();
    cancelAnimationFrame(this.painting);
    this.fresh?.frame.close();
    this.fresh = null;
  }

  say(message) { if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify(message)); }

  input(message) {
    this.spoke = performance.now();
    this.say(message);
  }

  /// True while what was said last has not left the phone.
  get busy() { return this.ws?.bufferedAmount > 0; }

  want(monitor, max) {
    if (this.wanted?.monitor === monitor && this.wanted.max === max) return;
    this.wanted = { monitor, max };
    // Asking wakes a line that rests.
    if (!this.resting) this.say({ t: 'show', ...this.wanted });
  }

  check() {
    const now = performance.now();
    if (this.resting || !this.ws) return;
    if (this.waits && now - this.waits > ANSWER_WITHIN) return this.lost();
    // A line can be dead without saying so. A still screen is silent too, so only doubt it while it is used.
    if (!this.waits && this.spoke > this.heard && now - this.heard > QUIET) {
      this.waits = now;
      this.say({ t: 'key frame' });
    }
    // The Mac lets go of everything after five silent seconds.
    if (this.holding()) this.say({ t: 'ack', n: this.last });
  }

  rest() {
    this.resting = true;
    this.waits = 0;
    this.say({ t: 'rest' });
  }

  sleep() { this.hangUp(); }

  /// `doubtful` when the line may have died unseen.
  go(doubtful) {
    this.resting = false;
    if (doubtful || !this.ws) {
      this.hangUp();
      this.tries = 0;
      this.on.waiting();
      return this.open();
    }
    this.waits = performance.now();
    this.say({ t: 'go' });
    this.say({ t: 'show', ...this.wanted });
    this.say({ t: 'key frame' });
    if (!this.decoder && this.video) this.prepare();
  }

  // ---- the picture ----

  prepare() {
    this.blind = true;
    const decoder = this.decoder ??= new VideoDecoder({
      output: frame => decoder === this.decoder ? this.decoded(frame) : frame.close(),
      error: e => { if (decoder === this.decoder) this.failed(e); },
    });
    const { codec, w, h } = this.video;
    try { decoder.configure({ codec, codedWidth: w, codedHeight: h, optimizeForLatency: true, ...DECODERS[this.way] }); }
    catch (e) { this.failed(e); }
  }

  forget() {
    clearTimeout(this.stuck);
    const { decoder } = this;
    this.decoder = null;
    this.due.clear();
    if (decoder && decoder.state !== 'closed') decoder.close();
  }

  failed(e) {
    console.warn(e);
    this.forget();
    // Phones take the decoder from a page in the background. It is made again on return.
    if (this.resting) return;
    if (e.name === 'NotSupportedError' || ++this.fails % TRIES === 0) this.way++;
    if (this.way === DECODERS.length) { this.close(); return this.on.closed('unable', e.message); }
    this.prepare();
    this.ask();
  }

  ask() {
    const now = performance.now();
    if (now - this.asked < ASK_AGAIN) return;
    this.asked = now;
    this.say({ t: 'key frame' });
  }

  take(data) {
    const head = new DataView(data), key = !!(head.getUint8(0) & 1), n = head.getUint32(1);
    this.say({ t: 'got', n });
    // The Mac sends the same picture again to push out one the decoder keeps. Only the others have to be seen.
    if (!(head.getUint8(0) & 2)) this.worth = n;
    if (!this.decoder) return;
    if (key) this.blind = false;
    else if (this.blind) return this.ask();
    this.due.set(n, this.video);
    try { this.decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: n * 1000, data: new Uint8Array(data, HEAD) })); }
    catch (e) { return this.failed(e); }
    clearTimeout(this.stuck);
    this.stuck = setTimeout(() => this.push(), STUCK);
  }

  /// Some decoders keep the newest pictures until more arrive, and a screen that stopped changing sends none.
  push() {
    if (this.last >= this.worth || !this.due.size || !this.decoder || this.decoder.decodeQueueSize) return;
    this.blind = true;
    this.decoder.flush().catch(() => { /* its error callback says it */ });
  }

  decoded(frame) {
    const n = frame.timestamp / 1000, video = this.due.get(n);
    for (const known of this.due.keys()) if (known <= n) this.due.delete(known);
    this.fails = 0;
    this.fresh?.frame.close();
    this.fresh = { frame, n, video };
    this.painting ??= requestAnimationFrame(() => this.show());
  }

  show() {
    this.painting = null;
    const { frame, n, video } = this.fresh, { canvas } = this;
    this.fresh = null;
    if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
      canvas.width = frame.displayWidth;
      canvas.height = frame.displayHeight;
    }
    this.pen.drawImage(frame, 0, 0);
    frame.close();
    this.last = n;
    this.tries = 0;
    this.say({ t: 'ack', n });
    this.on.shown(video);
  }
}
