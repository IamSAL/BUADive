// A stand-in for /api/control in docs/phone.md: a small desktop that reacts to the phone's input, shown as
// real H.264 made by ffmpeg, over a line with a delay and a limited speed.
import { spawn, spawnSync } from 'node:child_process';

const BLACK = [16, 128, 128], WHITE = [235, 128, 128], GREY = [190, 128, 128], INK = [70, 128, 128], RED = [81, 90, 240], BLUE = [120, 200, 90];
const loops = new Map();

/// A second of ffmpeg's moving test picture, as raw frames.
function moving(w, h) {
  const key = `${w}x${h}`;
  if (!loops.has(key)) {
    const { stdout } = spawnSync('ffmpeg', ['-v', 'error', '-f', 'lavfi', '-i', `testsrc2=size=${w}x${h}:rate=30`, '-frames:v', '30', '-pix_fmt', 'yuv420p', '-f', 'rawvideo', '-'], { maxBuffer: 2 ** 30 });
    loops.set(key, stdout);
  }
  return loops.get(key);
}

/// One ffmpeg turning raw frames into Annex B, one picture at a time.
class Encoder {
  constructor(w, h, rate, profile) {
    this.size = w * h * 3 / 2;
    this.child = spawn('ffmpeg', ['-v', 'fatal', '-f', 'rawvideo', '-pix_fmt', 'yuv420p', '-s', `${w}x${h}`, '-r', '60', '-i', '-',
      '-c:v', 'libx264', '-preset', 'ultrafast', '-tune', 'zerolatency', '-profile:v', profile, '-b:v', `${rate}k`, '-maxrate', `${rate}k`, '-bufsize', `${rate / 6 | 0}k`,
      '-x264-params', 'keyint=100000:scenecut=0:bframes=0:repeat-headers=1:aud=1', '-flush_packets', '1', '-f', 'h264', '-'], { stdio: ['pipe', 'pipe', 'inherit'] });
    this.child.stdin.on('error', () => {});
    this.child.stdout.on('data', d => {
      this.got = Buffer.concat([this.got, d]);
      clearTimeout(this.idle);
      this.idle = setTimeout(() => { const all = this.got; this.got = Buffer.alloc(0); this.done?.(all); }, 3);
    });
    this.got = Buffer.alloc(0);
  }
  encode(raw) { return new Promise(done => { this.done = done; this.child.stdin.write(raw); }); }
  close() { this.done = null; this.child.kill('SIGKILL'); }
}

export class FakeControl {
  delay = 0;           // milliseconds each way
  speed = Infinity;    // bits a second towards the phone
  window_ = 5;         // pictures on the way at most
  profile = 'baseline';
  refuse = null;       // a close code
  why = '';            // the reason it closes with
  mute = false;        // sends nothing at all
  motion = false;      // ffmpeg's test picture behind the window
  corrupt = 0;         // how many pictures to damage
  events = [];
  acks = [];
  lines = new Set();
  monitors = [{ id: 1, main: true, x: 0, y: 0, w: 1512, h: 982 }, { id: 2, main: false, x: -1920, y: -98, w: 1920, h: 1080 }];
  desk = { window: { x: 300, y: 200, w: 640, h: 420 }, scrolled: 0, select: null, hits: 0, menu: 0 };
  target = { x: 1100, y: 700, w: 8, h: 8 };

  serve(pipe) {
    if (this.refuse) return pipe.close(this.refuse, this.why);
    const line = new Line(this, pipe);
    this.lines.add(line);
    pipe.socket.on('close', () => { line.stop(); this.lines.delete(line); });
  }

  stop() { for (const l of this.lines) l.pipe.socket.destroy(); }
  close(code) { for (const l of this.lines) l.pipe.close(code, this.why); }
  cut() { for (const l of this.lines) l.pipe.socket.destroy(); }
  /// The phone counts from the top left corner of all displays together.
  get corner() { return { x: Math.min(...this.monitors.map(m => m.x)), y: Math.min(...this.monitors.map(m => m.y)) }; }
  nudge(x, y) { for (const l of this.lines) l.tell({ t: 'cursor', x: x - this.corner.x, y: y - this.corner.y }); }
  refused() { for (const l of this.lines) l.tell({ t: 'refused' }); }
  /// Everything but moves, without the times.
  acts() { return this.events.filter(e => !['move', 'show', 'key frame', 'ack'].includes(e.t)).map(({ when, ...e }) => e); }
  take() { return this.events.splice(0); }

  /// The desktop answers like a Mac: a title bar drags its window, text selects, the window scrolls.
  act(m) {
    const { desk } = this, w = desk.window, on = (r, p) => p.x >= r.x && p.y >= r.y && p.x < r.x + r.w && p.y < r.y + r.h;
    if (m.t === 'down' && m.b === 'left') {
      if (on(this.target, m)) desk.hits++;
      if (on({ ...w, h: 28 }, m)) desk.grip = { x: m.x - w.x, y: m.y - w.y };
      else if (on(w, m)) desk.select = { from: { x: m.x, y: m.y }, to: { x: m.x, y: m.y }, live: true };
      else desk.select = null;
    }
    if (m.t === 'down' && m.b === 'right') desk.menu++;
    if ((m.t === 'move' || m.t === 'up') && desk.grip) Object.assign(w, { x: m.x - desk.grip.x, y: m.y - desk.grip.y });
    if ((m.t === 'move' || m.t === 'up') && desk.select?.live) desk.select.to = { x: m.x, y: m.y };
    if (m.t === 'up') { desk.grip = null; if (desk.select) desk.select.live = false; }
    if (m.t === 'scroll') desk.scrolled -= m.dy;
    this.changed = true;
  }
}

class Line {
  n = 0; got = 0; acked = 0; worth = 0; repeats = 0; free = 0; frame = 0; rate = 3000;

  constructor(mac, pipe) {
    Object.assign(this, { mac, pipe });
    pipe.told = body => { const m = JSON.parse(body); setTimeout(() => this.heard(m), mac.delay); };
    this.clock = setInterval(() => this.turn(), 1000 / 30);
  }

  heard(m) {
    const { mac } = this;
    if (m.t === 'got') { this.got = Math.max(this.got, m.n); return; }
    if (m.t === 'ack') { mac.acks.push({ n: m.n, when: performance.now() }); this.acked = Math.max(this.acked, m.n); return; }
    if ('x' in m) { m.x += mac.corner.x; m.y += mac.corner.y; }
    mac.events.push({ ...m, when: performance.now() });
    if (m.t === 'show') this.show(m);
    else if (m.t === 'key frame') this.restart();
    else if (m.t === 'rest' || m.t === 'go') { this.resting = m.t === 'rest'; if (!this.resting) this.got = this.acked = this.n; }
    else mac.act(m);
  }

  show({ monitor, max }) {
    const all = this.mac.monitors, one = all.find(m => m.id === monitor);
    const x = one?.x ?? Math.min(...all.map(m => m.x)), y = one?.y ?? Math.min(...all.map(m => m.y));
    const pw = one?.w ?? Math.max(...all.map(m => m.x + m.w)) - x, ph = one?.h ?? Math.max(...all.map(m => m.y + m.h)) - y;
    const scale = Math.min(2, max / Math.max(pw, ph)), even = v => Math.round(v * scale / 2) * 2;
    this.video = { t: 'video', codec: this.mac.profile === 'baseline' ? 'avc1.42e033' : 'avc1.640033', w: even(pw), h: even(ph), monitor, x: x - this.mac.corner.x, y: y - this.mac.corner.y, pw, ph };
    this.restart();
    this.tell(this.video);
  }

  restart() {
    if (!this.video || this.over) return;
    this.encoder?.close();
    this.encoder = new Encoder(this.video.w, this.video.h, this.rate, this.mac.profile);
    this.busy = false;
    this.key = this.mac.changed = true;
  }

  /// What the phone said last can still be on its way, and must not start another encoder.
  stop() { this.over = true; clearInterval(this.clock); this.encoder?.close(); }
  tell(message) { const b = Buffer.from(JSON.stringify(message)); this.carry(1, b); }

  /// One thing after another at the line's speed, and then its delay.
  carry(kind, bytes) {
    if (this.mac.mute) return;
    const now = performance.now();
    this.free = Math.max(now, this.free) + bytes.length * 8000 / this.mac.speed;
    this.mac.bytes = (this.mac.bytes ?? 0) + bytes.length;
    setTimeout(() => this.pipe.frame(kind, bytes), this.free - now + this.mac.delay);
  }

  async turn() {
    const { mac, encoder } = this;
    if (!encoder || this.busy || this.resting || this.n - Math.max(this.got, this.acked) >= mac.window_) return;
    // Like the Mac: the same picture follows until the phone has shown it.
    const repeat = !mac.motion && !mac.changed && !this.key;
    if (repeat && (this.acked >= this.worth || this.repeats++ >= 24)) return;
    mac.changed = false;
    this.busy = true;
    const at = performance.timeOrigin + performance.now(), h264 = await encoder.encode(this.paint());
    if (encoder !== this.encoder) return;
    this.busy = false;
    const head = Buffer.alloc(13);
    head[0] = (this.key ? 1 : 0) | (repeat ? 2 : 0);
    head.writeUInt32BE(++this.n, 1);
    if (!repeat) { this.worth = this.n; this.repeats = 0; }
    head.writeBigUInt64BE(BigInt(Math.round(at * 1000)), 5);
    if (mac.corrupt && !this.key) { mac.corrupt--; h264.fill(0xff, 12, Math.min(h264.length, 400)); h264.fill(0x55, 20, 60); }
    this.key = false;
    (mac.sent ??= []).push({ n: this.n, at: at - performance.timeOrigin });
    this.carry(2, Buffer.concat([head, h264]));
  }

  paint() {
    const { mac } = this, v = { ...this.video, x: this.video.x + mac.corner.x, y: this.video.y + mac.corner.y }, { w, h } = v, { desk } = mac, k = w / v.pw, size = w * h * 3 / 2;
    let raw;
    if (mac.motion) raw = Buffer.from(moving(w, h).subarray(this.frame++ % 30 * size, (this.frame - 1) % 30 * size + size));
    else { raw = Buffer.alloc(size, 128); raw.fill(60, 0, w * h); }
    const box = (r, [Y, U, V]) => {
      const x0 = Math.max(0, Math.round((r.x - v.x) * k)), x1 = Math.min(w, Math.round((r.x + r.w - v.x) * k)), y0 = Math.max(0, Math.round((r.y - v.y) * k)), y1 = Math.min(h, Math.round((r.y + r.h - v.y) * k));
      if (x1 <= x0) return;
      for (let y = y0; y < y1; y++) raw.fill(Y, y * w + x0, y * w + x1);
      for (let y = y0 >> 1; y < y1 >> 1; y++) for (const [base, c] of [[w * h, U], [w * h * 5 / 4, V]]) raw.fill(c, base + y * w / 2 + (x0 >> 1), base + y * w / 2 + (x1 >> 1));
    };
    for (const m of mac.monitors) { box({ ...m, h: 24 }, WHITE); box({ x: m.x + m.w * .3, y: m.y + m.h - 60, w: m.w * .4, h: 52 }, GREY); }
    const win = desk.window;
    box(win, WHITE);
    box({ ...win, h: 28 }, GREY);
    [RED, INK, BLUE].forEach((c, i) => box({ x: win.x + 10 + i * 20, y: win.y + 8, w: 12, h: 12 }, c));
    if (desk.select) { const { from: a, to: b } = desk.select; box({ x: Math.min(a.x, b.x), y: Math.min(a.y, b.y), w: Math.abs(a.x - b.x), h: Math.abs(a.y - b.y) }, BLUE); }
    for (let i = 0; i < 60; i++) { const y = win.y + 44 + i * 22 - desk.scrolled; if (y > win.y + 34 && y < win.y + win.h - 14) box({ x: win.x + 20, y, w: win.w * (.5 + (i * 37 % 40) / 100), h: 9 }, INK); }
    box(mac.target, RED);
    box({ x: mac.target.x - 40, y: mac.target.y + 14, w: 90, h: 6 }, BLACK);
    return raw;
  }
}
