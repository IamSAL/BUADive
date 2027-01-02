// The Mac's side of docs/phone.md, without a Mac. `node mock.mjs [port]` to look at the pages by hand.
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { createHash, randomUUID } from 'node:crypto';

const WEB = process.env.WEB ?? path.join(import.meta.dirname, '../../src/phone/web');
const TYPES = { html: 'text/html; charset=utf-8', css: 'text/css', js: 'text/javascript', png: 'image/png', woff2: 'font/woff2', webmanifest: 'application/manifest+json' };
const CSP = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' blob: data:; connect-src 'self' http://127.0.0.1:* ws://127.0.0.1:*; manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const PICTURE = fs.readFileSync(path.join(WEB, 'icon-512.png'));

export function turn(you, dive = null, at = Date.now(), ok = true) { return { id: randomUUID(), you, dive, ok: dive === null ? null : ok, at }; }

export class Mock {
  constructor() { this.reset(); this.sockets = new Set(); this.server = http.createServer((q, r) => this.answer(q, r)); this.lines = new Set(); this.server.on('connection', s => { this.lines.add(s); s.on('close', () => this.lines.delete(s)); }); this.server.on('upgrade', (q, socket) => this.upgrade(q, socket)); }
  reset() {
    /** How long writing down, the step from the queue to the conversation, and a task take. With a `tick` phones only hear the newest state that often, as from the real Mac. */
    this.hearing = 60; this.gap = 0; this.lag = 0; this.tick = 0; this.work = 300; this.taken = new Set(); clearTimeout(this.finishing); this.slow = null;
    /** Live: whether it is offered, says where pauses are, answers `take` (or with `{ status, error }`), how late it answers, and what it has understood after a number of seconds. */
    this.plain = false; this.live = { open: true, pauses: true, answer: true, late: 0, words: null, takes: [], lines: [] };
    this.paired = true; this.why = 'unpaired'; this.faults = {}; this.log = []; this.pairing = { code: 'good', number: '47', state: 'waiting' }; this.down = this.hang = false; this.sockets_down = false; this.auto = true;
    this.heard = 'Open Chrome'; this.reply = 'Chrome is open.'; this.clipboard = 'From the Mac'; this.words = { words: [{ word: 'Excalidraw', heard: ['excalydro', 'x cali draw'], learned: true }, { word: 'Mahfuzur', heard: [], learned: false }], suggestions: [{ heard: 'Boardive', word: 'BUA Dive' }, { heard: null, word: 'Kubernetes' }, { heard: 'blippy', word: null }] };
    this.saved = ['Open my calendar', 'Mute the sound', 'Show my downloads', 'Close all Finder windows'];
    this.models = [['cohere', 'Cohere Transcribe 2 Nano', '14 languages. Fast.', 300, true], ['whisper', 'Whisper v3', 'English. Slower, hears the whole sentence.', 1500, true], ['gigaam', 'GigaAM v4', 'Russian and English.', 220, false]].map(([id, label, about, mb, installed]) => ({ id, label, about, mb, installed, active: id === 'cohere' }));
    /** Other computers on the same host and another port: same-site and cross-origin, as machines of one tailnet are. `homes` are the pages that may act for this phone, `old` is a Dive from before all this. With `closed` Dive has quit there and `tailscale serve` answers in its place. */
    this.homes = new Set(); this.old = this.closed = false; this.found = []; this.asks = []; this.busy = false; this.watchers = new Set();
    this.phone = { name: 'Test phone', mode: 'tailscale', mac: 'Test Mac', pin: null };
    this.state = { running: false, activity: 'Ready', detail: null, locked: false, thread: { id: 't1', turns: [turn('Open my calendar', 'Your calendar is open.', Date.now() - 60000)] }, approval: null, queue: [], control: false,
      speech: { id: 'cohere', label: 'Cohere Transcribe 2 Nano', claude: false, download: null, error: null }, monitors: [{ id: 1, main: true, x: 0, y: 0, w: 1440, h: 900 }], screen_sharing: true, app: { version: '4.0.0', build: 640 }, android_version: { version: '4.0.0', build: 638 }, android_app: true, version: '1' };
    this.past = [{ id: 'p1', title: 'Rename the photos on my desktop', count: 3, at: Date.now() - 20 * 60000, turns: [turn('Rename the photos on my desktop', 'Renamed 12 photos.')] }, { id: 'p2', title: 'Turn on Do Not Disturb', count: 1, at: Date.now() - 3600000, turns: [turn('Turn on Do Not Disturb', 'Done.')] }];
  }
  /** What it says about itself before anyone is let in, and in every state after that. */
  get os() { return this.state.system ?? 'mac'; }
  set os(system) { this.state.system = system; }
  get device() { return this.state.system === 'windows' ? 'PC' : 'Mac'; }
  /** Takes the first free port from `port` on, and says which. */
  async listen(port) { for (;; port++) try { await new Promise((done, fail) => this.server.once('error', fail).listen(port, '127.0.0.1', done)); return this.port = port; } catch (e) { if (e.code !== 'EADDRINUSE') throw e; } }
  close() { this.lines.forEach(s => s.destroy()); return new Promise(done => this.server.close(done)); }
  /** Changes what the Mac says and tells every open page. */
  set(change) { Object.assign(this.state, change); this.tell(); }
  tell() { if (!this.tick) return this.say(); this.ticking ??= setTimeout(() => { this.ticking = null; this.say(); }, this.tick); }
  say() { const news = JSON.stringify(this.state), send = () => { for (const s of this.sockets) frame(s, news); }; this.lag ? setTimeout(send, this.lag) : send(); }
  /** Lets the page of `mock` use this computer, as after Allow. */
  knows(mock) { this.homes.add(mock.base); return this; }
  get base() { return `http://127.0.0.1:${this.port}`; }
  ping() { for (const s of this.sockets) frame(s, '{"ping":1}'); }
  cutSockets() { this.cutLive(); for (const s of this.sockets) s.destroy(); this.sockets.clear(); }
  /** The Mac is gone: open lines break and new ones are refused. */
  off() { this.down = true; this.cutSockets(); this.server.closeAllConnections(); } on() { this.down = false; }
  /** The Mac fell asleep: nothing breaks, nothing answers. */
  sleep() { this.hang = true; this.cutSockets(); }
  /** Ends every Live connection, as a lost network does, or with a code. */
  cutLive(code) { for (const l of this.live.lines.splice(0)) code ? l.socket.end(Buffer.from([0x88, 2, code >> 8, code & 255])) : l.socket.destroy(); }
  remove() { this.paired = false; this.why = 'removed'; this.cutSockets(); }
  calls(p) { return this.log.filter(x => x.path === p); }
  /** One command after another: the first that waits runs once nothing else does. */
  next() {
    const q = this.state.queue.find(q => q.state !== 'failed'); if (this.state.running || this.starting || q?.state !== 'waiting') return;
    this.state.queue = this.state.queue.filter(x => x !== q); if (!this.gap) return this.command(q.you); this.starting = true; this.tell(); setTimeout(() => { this.starting = false; this.command(q.you); }, this.gap);
  }
  take(q) { this.taken.add(q.id); this.set({ queue: [...this.state.queue, { reason: null, ...q }] }); }
  /** `heard` is what every recording says, or a function of its place, its id and its sound. A failure is `{ reason }`. */
  async write(id, sound) {
    const n = this.recordings = (this.recordings ?? 0) + 1; await (this.writing = Promise.resolve(this.writing).then(() => new Promise(done => setTimeout(done, this.hearing))));
    const said = typeof this.heard === 'function' ? this.heard(n, id, sound) : this.heard; if (!this.state.queue.some(q => q.id === id)) return;
    if (said === 'Stop') { this.stop(); return; }
    this.set({ queue: this.state.queue.map(q => q.id !== id ? q : said.reason ? { ...q, state: 'failed', reason: said.reason } : { ...q, you: said, state: 'waiting' }) }); this.next();
  }
  stop() { const removed = this.state.queue.filter(q => q.state !== 'failed').length; this.state.queue = []; if (this.state.running) this.finish('Stopped.'); else this.tell(); return removed; }
  full(id) { return !this.taken.has(id) && this.state.queue.filter(q => q.state !== 'failed').length >= 50; }
  command(you) {
    clearTimeout(this.finishing); const now = this.state.thread.turns.at(-1); if (now && now.dive === null) Object.assign(now, { dive: 'Changed by your next command.', ok: null });
    this.set({ running: true, activity: 'Acting', detail: 'Opening Chrome', thread: { id: this.state.thread.id ?? randomUUID(), turns: [...this.state.thread.turns, turn(you)] } });
    if (this.auto) this.finishing = setTimeout(() => this.finish(), this.work);
  }
  finish(text = this.reply) { clearTimeout(this.finishing); const turns = this.state.thread.turns; turns[turns.length - 1] = { ...turns.at(-1), dive: text, ok: true }; this.set({ running: false, activity: 'Ready', detail: null, approval: null }); this.next(); }

  upgrade(q, socket) {
    const from = new URL(q.headers.origin ?? 'x:'), foreign = from.host !== q.headers.host, watching = q.url === '/api/events?watch' && !this.old; const held = q.url === '/api/live?held', live = held || q.url === '/api/live'; socket.on('error', () => {}); if (this.hang) return; if (this.closed) return socket.end('HTTP/1.1 502 Bad Gateway\r\n\r\n'); if (this.down || this.sockets_down || !this.paired || q.url !== '/api/events' && !watching && !(live && this.live.open) || foreign && !this.trusts(q)) return socket.end('HTTP/1.1 403 Forbidden\r\n\r\n');
    const key = createHash('sha1').update(q.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${key}\r\n\r\n`); if (live) return this.listen_along(socket, held); this.sockets.add(socket); if (watching) this.watchers.add(socket); socket.on('close', () => { this.sockets.delete(socket); this.watchers.delete(socket); }); socket.on('data', d => { if ((d[0] & 15) === 8) socket.end(Buffer.from([0x88, 0])); }); frame(socket, JSON.stringify(this.state));
  }
  /** A page from elsewhere needs its place in `homes` and the cookie, which browsers only add when asked to. */
  trusts(q) { return !this.old && this.homes.has(q.headers.origin) && /\bdive=1/.test(q.headers.cookie ?? ''); }
  /** `/api/live`. A pause is .6 s in which the sound hardly changes. A `held` recording is only kept. */
  listen_along(socket, held) {
    const l = { socket, held, sound: Buffer.alloc(0), from: 0, voiced: 0, last: 0, looked: 0, told: '' }, tell = what => { const send = () => socket.destroyed || frame(socket, JSON.stringify(what)); this.live.late ? setTimeout(send, this.live.late) : send(); };
    if (this.state.locked) return socket.end(Buffer.from([0x88, 2, 4004 >> 8, 4004 & 255])); this.live.lines.push(l); this.live.last = l; let kept = Buffer.alloc(0);
    socket.on('data', d => {
      kept = Buffer.concat([kept, d]);
      for (;;) {
        if (kept.length < 2) return; let n = kept[1] & 127, at = 2; if (n === 126) { if (kept.length < 4) return; n = kept.readUInt16BE(2); at = 4; } else if (n === 127) { if (kept.length < 10) return; n = Number(kept.readBigUInt64BE(2)); at = 10; }
        if (kept.length < at + 4 + n) return; const mask = kept.subarray(at, at + 4), body = Buffer.from(kept.subarray(at + 4, at + 4 + n)), kind = kept[0] & 15; for (let i = 0; i < n; i++) body[i] ^= mask[i & 3]; kept = kept.subarray(at + 4 + n);
        if (kind === 8) return socket.end(Buffer.from([0x88, 0])); if (kind === 2) this.hears(l, body, tell); if (kind === 1) this.takes(l, JSON.parse(body), tell);
      }
    });
  }
  hears(l, body, tell) {
    const number = body.readUInt32BE(0); if (number !== l.sound.length / 2) { this.live.gap = [number, l.sound.length / 2]; return l.socket.end(Buffer.from([0x88, 2, 1008 >> 8, 1008 & 255])); }
    l.sound = Buffer.concat([l.sound, body.subarray(4)]); if (l.held) return;
    for (; (l.looked + 320) * 2 <= l.sound.length; l.looked += 320) {
      let low = 1e9, high = -1e9; for (let i = 0; i < 320; i++) { const v = l.sound.readInt16LE((l.looked + i) * 2); low = Math.min(low, v); high = Math.max(high, v); } if (high - low > 2000) { l.voiced++; l.last = l.looked + 320; }
      if (this.live.pauses && l.voiced > 5 && l.looked + 320 - l.last >= 9600) { tell({ t: 'pause', at: l.from = l.last + 4800 }); l.voiced = 0; l.told = ''; }
    }
    const text = l.voiced > 5 && this.live.words?.(l.voiced / 50, l); if (text && text !== l.told) tell({ t: 'words', from: l.from, text: l.told = text });
  }
  async takes(l, { t, id, from, to }, tell) {
    this.live.takes.push({ t, id, from, to, line: l }); if (!this.live.answer) return;
    // What keeps a recording from being sent keeps it from being taken.
    const fault = this.faults['/api/voice']; if (fault?.wait) { await new Promise(done => setTimeout(done, fault.wait)); if (l.socket.destroyed) return; } if (fault?.drop) return l.socket.destroy();
    const no = this.live.answer.status ? this.live.answer : fault?.status ? { status: fault.status, error: fault.error } : this.state.locked ? { status: 423, error: `Your ${this.device} is locked. Unlock it, then ask again.` } : this.full(id) ? { status: 429, error: '50 messages are already waiting.' } : from >= to || to * 2 > l.sound.length ? { status: 410, error: `Your ${this.device} no longer has this part.` } : null;
    if (no) return tell({ t: 'refused', id, ...no }); const body = l.sound.subarray(from * 2, to * 2); if (!this.taken.has(id)) { this.log.push({ path: 'take', id, body }); this.take({ id, you: null, state: 'hearing' }); this.write(id, body); } tell({ t: 'taken', id });
  }
  async answer(q, r) {
    const url = new URL(q.url, 'http://x'), p = url.pathname, parts = []; if (this.down) return q.socket.destroy(); if (this.hang) return;
    if (this.closed) { r.writeHead(502); return r.end(); }
    for await (const c of q) parts.push(c); const body = Buffer.concat(parts), json = () => JSON.parse(body.toString() || '{}');
    const from = q.headers.origin, foreign = !!from && from !== `http://${q.headers.host}`, open = p === '/api/hello' || p.startsWith('/api/pair'), cors = foreign && !this.old ? { 'Access-Control-Allow-Origin': from, 'Access-Control-Allow-Credentials': 'true', Vary: 'Origin' } : {};
    const send = (status, value, type = 'application/json', more = {}) => { r.writeHead(status, { 'Content-Type': type, 'Content-Security-Policy': CSP, 'Cache-Control': 'no-cache', 'X-Content-Type-Options': 'nosniff', 'Cross-Origin-Resource-Policy': 'same-origin', ...cors, ...more }); r.end(Buffer.isBuffer(value) ? value : JSON.stringify(value)); return true; };
    const file = f => { try { send(200, fs.readFileSync(path.join(WEB, f)), TYPES[f.split('.').at(-1)]); } catch { send(404, { error: 'Not found.' }); } };
    /** Files whose sending takes a while, by name. */
    const late = this.slow?.[p.split('/').at(-1)]; if (late) await new Promise(done => setTimeout(done, late));
    if (p === '/' && this.device === 'PC' && !this.plain) return send(200, Buffer.from(fs.readFileSync(path.join(WEB, 'index.html'), 'utf8').replace('<html lang="en">', '<html lang="en" data-system="windows">')), TYPES.html);
    if (p === '/') return file('index.html'); if (p === '/sw.js' || p === '/manifest.webmanifest') return file(p.slice(1)); if (/^\/assets\/[\w./-]+$/.test(p)) return file(p.slice(8));
    if (q.method === 'OPTIONS') { const ok = !this.old && (open || this.homes.has(from)); r.writeHead(ok ? 204 : 403, ok ? { ...cors, 'Access-Control-Allow-Methods': 'GET, POST', 'Access-Control-Allow-Headers': 'content-type, x-dive', 'Access-Control-Max-Age': '600' } : {}); return r.end(); }
    this.log.push({ from, path: p, query: url.search, method: q.method, body, id: url.searchParams.get('id'), json: q.headers['content-type'] === 'application/json' ? json() : null });
    if (q.method === 'POST' && q.headers['x-dive'] !== '1') return send(403, { error: 'Missing X-Dive.' });
    const fault = this.faults[p]; if (fault) { if (fault.once) delete this.faults[p]; if (fault.wait) { await new Promise(done => setTimeout(done, fault.wait)); if (q.socket.destroyed) return; } if (fault.drop) return q.socket.destroy(); if (fault.status) return send(fault.status, fault.body ?? { error: fault.error }); }
    if (p === '/api/hello') return this.old ? send(401, { error: 'This phone is not connected.', reason: 'unpaired' }) : send(200, { dive: true, name: this.phone.mac, os: this.os, app: this.state.app }); if (foreign && this.old) return send(403, { error: 'Refused.' });
    if (p === '/api/pair') {
      if (json().ask) { if (!foreign) return send(403, { error: 'Refused.' }); if (this.busy) return send(409, { error: 'Busy.', reason: 'busy' }); this.asks.push(from); this.asker = from; return send(200, { id: 'ask1', number: this.pairing.number, state: 'waiting' }); } if (foreign) this.asker = from;
      const { code } = json(), cookie = { 'Set-Cookie': 'dive=1; HttpOnly; SameSite=Strict; Path=/' }; if (code === 'handoff') { this.paired = true; return send(200, { id: 'h', number: '11', state: 'allowed' }, undefined, cookie); }
      return code === this.pairing.code ? send(200, { id: 'pair1', number: this.pairing.number, state: 'waiting' }) : send(410, { error: 'This code has expired.', reason: 'expired' });
    }
    if (p.startsWith('/api/pair/')) { if (this.pairing.state === 'allowed') { this.paired = true; if (this.asker) this.homes.add(this.asker); return send(200, { state: 'allowed' }, undefined, { 'Set-Cookie': 'dive=1; HttpOnly; SameSite=Strict; Path=/' }); } return send(200, { state: this.pairing.state }); }
    if (this.paired && foreign && !this.homes.has(from) && /\bdive=1/.test(q.headers.cookie ?? '')) return send(403, { error: 'This phone is not connected.', reason: 'unpaired' });
    if (!this.paired || foreign && !this.trusts(q)) return send(401, { error: 'This phone is not connected.', reason: this.why });
    const locked = () => this.state.locked && send(423, { error: `Your ${this.device} is locked. Unlock it, then ask again.` }), full = id => this.full(id) && send(429, { error: '50 messages are already waiting.' });
    switch (`${q.method} ${p}`) {
      case 'GET /api/state': return send(200, this.state);
      case 'GET /api/screen.jpg': return this.state.locked ? send(503, { error: `Your ${this.device} is locked.` }) : send(200, this.picture ?? PICTURE, 'image/jpeg');
      case 'POST /api/text': {
        const { id, text } = json(); if (locked() || full(id)) return; if (this.taken.has(id)) return send(200, { state: this.state.queue.some(q => q.id === id) ? 'waiting' : 'running' });
        this.take({ id, you: text, state: 'waiting' }); this.next(); return send(200, { state: this.state.queue.some(q => q.id === id) ? 'waiting' : 'running' });
      }
      case 'POST /api/voice': { const id = url.searchParams.get('id'); if (locked() || full(id)) return; if (!this.taken.has(id)) { this.take({ id, you: null, state: 'hearing' }); this.write(id, body); } return send(202, { state: 'hearing' }); }
      case 'POST /api/queue': {
        const { id, do: what } = json(), q = this.state.queue.find(q => q.id === id); if (!q || what === 'now' && q.state !== 'waiting') return send(409, { error: 'That is no longer waiting.' });
        this.set({ queue: this.state.queue.filter(x => x !== q) }); if (what === 'now') this.command(q.you); return send(200, {});
      }
      case 'POST /api/stop': return send(200, { removed: this.stop() });
      case 'POST /api/new': this.past.unshift({ id: this.state.thread.id, title: this.state.thread.turns.at(-1)?.you, count: this.state.thread.turns.length, at: Date.now(), turns: this.state.thread.turns }); this.set({ thread: { id: null, turns: [] } }); return send(200, {});
      case 'GET /api/threads': { const t = this.state.thread; return send(200, { threads: [...(t.id ? [{ id: t.id, title: t.turns.at(-1).you, count: t.turns.length, at: Date.now(), open: true, running: this.state.running }] : []), ...this.past.map(({ turns, ...x }) => ({ ...x, open: false, running: false }))] }); }
      case 'POST /api/approval': if (!this.state.approval || this.state.approval.id !== json().id) return send(409, { error: 'Already answered.' }); this.finish(json().allow ? 'The email is sent.' : 'Stopped. Nothing was sent.'); return send(200, {});
      case 'GET /api/words': return send(200, this.words);
      case 'POST /api/words': {
        const { do: act, word, heard } = json(), w = this.words, of = w.words.find(x => x.word === word); w.suggestions = w.suggestions.filter(x => heard ? x.heard !== heard : x.heard || x.word !== word);
        if (act === 'remove') w.words = w.words.filter(x => x !== of); else if (act === 'add') { const to = of ?? { word, heard: [], learned: false }; if (!of) w.words.unshift(to); if (heard) to.heard.push(heard); to.learned = false; } return send(200, w);
      }
      case 'GET /api/saved': return send(200, { items: this.saved });
      case 'POST /api/saved': this.saved = json().items; return send(200, { items: this.saved });
      case 'GET /api/clipboard': return this.clipboard ? send(200, { text: this.clipboard }) : send(404, { error: `There is no copied text on your ${this.device}.` });
      case 'POST /api/clipboard': return locked() || (this.pasted = json().text, send(200, {}));
      case 'GET /api/models': return send(200, { models: this.models });
      case 'POST /api/model': { const m = this.models.find(x => x.id === json().id); if (m.installed) { this.models.forEach(x => x.active = x === m); this.set({ speech: { ...this.state.speech, id: m.id, label: m.label, download: null, error: null } }); } else this.set({ speech: { ...this.state.speech, download: { id: m.id, percent: 40 }, error: null } }); return send(200, {}); }
      case 'POST /api/model/cancel': this.set({ speech: { ...this.state.speech, download: null } }); return send(200, {});
      case 'POST /api/lock': this.set({ locked: true }); return send(200, {});
      case 'GET /api/computers': return send(200, { computers: this.found });
      case 'GET /api/phone': return send(200, this.phone);
      case 'POST /api/disconnect': this.paired = false; this.why = 'unpaired'; send(200, {}); return this.cutSockets();
      case 'POST /api/handoff': return send(200, { url: `buadive://open?base=${encodeURIComponent('http://' + q.headers.host)}&code=handoff` });
      case 'POST /api/app': return send(200, { url: '/app.apk?key=k' });
      case 'GET /app.apk': return this.state.android_app ? send(200, Buffer.from('apk'), 'application/vnd.android.package-archive') : send(404, { error: 'This Dive has no Android app.' });
    }
    if (p.startsWith('/api/threads/')) { const t = this.past.find(x => x.id === p.split('/')[3]) ?? (this.state.thread.id === p.split('/')[3] && this.state.thread); return t ? send(200, { id: t.id, turns: t.turns }) : send(404, { error: 'That conversation is gone.' }); }
    send(404, { error: 'Not found.' });
  }
}
function frame(socket, text) { const b = Buffer.from(text), head = b.length < 126 ? Buffer.from([0x81, b.length]) : Buffer.from([0x81, 126, b.length >> 8, b.length & 255]); socket.write(Buffer.concat([head, b])); }

if (process.argv[1] === import.meta.filename) { const m = new Mock(), port = +(process.argv[2] ?? 18800), at = await m.listen(port); console.log(`http://localhost:${at}/`); }
