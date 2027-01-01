// A stand-in for the Mac: serves the page's files under the real content policy and answers
// /api/vnc like macOS Screen Sharing, recording what the phone sends.
import { createServer } from 'node:http';
import { createDecipheriv, createDiffieHellman, createHash, getDiffieHellman } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { dirname, extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const web = join(here, '../../../src/phone/web');
const KINDS = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html' };
const CSP = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob: data:; connect-src 'self'";

const u16 = n => Buffer.from([n >> 8 & 255, n & 255]);
const u32 = n => Buffer.from([n >>> 24, n >> 16 & 255, n >> 8 & 255, n & 255]);

/// WebSocket frames in and out of a socket, as a stream of bytes.
export class Pipe {
  constructor(socket) {
    this.socket = socket;
    this.raw = this.data = Buffer.alloc(0);
    this.ended = false;
    socket.on('data', d => { this.raw = Buffer.concat([this.raw, d]); this.unwrap(); });
    for (const end of ['close', 'error']) socket.on(end, () => { this.ended = true; this.wake?.(); });
  }

  unwrap() {
    for (;;) {
      if (this.raw.length < 6) return;
      let length = this.raw[1] & 127, at = 2;
      if (length === 126) { length = this.raw.readUInt16BE(2); at = 4; }
      if (this.raw.length < at + 4 + length) return;
      const mask = this.raw.subarray(at, at + 4), body = Buffer.from(this.raw.subarray(at + 4, at + 4 + length));
      for (let i = 0; i < length; i++) body[i] ^= mask[i & 3];
      const kind = this.raw[0] & 15;
      this.raw = this.raw.subarray(at + 4 + length);
      if (kind === 8) { this.close(1000); return; }
      if (this.told) { this.told(body); continue; }
      this.data = Buffer.concat([this.data, body]);
      this.wake?.();
    }
  }

  async take(n) {
    while (this.data.length < n) {
      if (this.ended) throw new Error('closed');
      await new Promise(wake => { this.wake = wake; });
    }
    const out = this.data.subarray(0, n);
    this.data = this.data.subarray(n);
    return out;
  }

  frame(kind, body) {
    if (this.ended) return;
    const head = body.length < 126 ? Buffer.from([128 | kind, body.length]) : body.length < 65536 ? Buffer.concat([Buffer.from([128 | kind, 126]), u16(body.length)]) : Buffer.concat([Buffer.from([128 | kind, 127]), u32(0), u32(body.length)]);
    this.socket.write(Buffer.concat([head, body]));
  }

  send(...parts) { this.frame(2, Buffer.concat(parts.map(p => Buffer.from(p)))); }

  close(code, why = '') {
    if (this.ended) return;
    this.frame(8, Buffer.concat([u16(code), Buffer.from(why)]));
    this.socket.end();
    this.ended = true;
    this.wake?.();
  }
}

export class FakeMac {
  events = [];
  pipes = [];
  /// Set to answer every further request for the picture, as a Mac with something moving does.
  frame = null;
  /// A FakeControl, for a phone that may control this Mac.
  fast = null;
  mode = 'on'; // 'on', 'off' (Screen Sharing is off) or 'reason' (refuses with a reason and closes)
  user = 'someone';
  password = 'pæss wørd';
  signIns = 0;
  size = [6720, 2520];
  // Two displays in the picture's pixels: x, y, w, h, colour.
  displays = [[0, 0, 3840, 2160, 0x24506e], [3840, 720, 2880, 1800, 0x5b3a6b]];

  async start(port) {
    this.http = createServer((req, res) => this.file(req, res));
    this.http.on('upgrade', (req, socket) => this.upgrade(req, socket));
    await new Promise((ready, fail) => this.http.once('error', fail).listen(port, '127.0.0.1', ready));
    this.url = `http://127.0.0.1:${port}/`;
  }

  upgrade(req, socket) {
    const accept = createHash('sha1').update(req.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
    if (req.url === '/api/control') return this.fast ? this.fast.serve(new Pipe(socket)) : new Pipe(socket).close(4003);
    const pipe = this.pipe = new Pipe(socket);
    this.pipes.push(pipe);
    if (this.mode === 'off') return pipe.close(4001);
    this.serve(pipe).catch(e => { if (e.message !== 'closed') throw e; });
  }

  /// How many phones are connected right now.
  watching() { return this.pipes.filter(p => !p.ended).length; }

  stop() { this.pipe?.socket.destroy(); this.http.closeAllConnections(); this.http.close(); }

  async file(req, res) {
    const path = normalize(new URL(req.url, 'http://x').pathname);
    const file = path === '/' ? join(here, 'page.html') : path.startsWith('/assets/') ? join(web, path.slice(8)) : join(here, path);
    try {
      const body = await readFile(file);
      res.writeHead(200, { 'Content-Type': KINDS[extname(file)] ?? 'text/plain', 'Content-Security-Policy': CSP }).end(body);
    } catch { res.writeHead(404).end(); }
  }

  async serve(pipe) {
    pipe.send('RFB 003.889\n');
    await pipe.take(12);
    pipe.send([4, 30, 33, 36, 35]);
    const type = (await pipe.take(1))[0];
    if (type !== 30) return pipe.close(1002);
    const prime = getDiffieHellman('modp16').getPrime(), mac = createDiffieHellman(prime, 5);
    mac.generateKeys();
    const pad = b => Buffer.concat([Buffer.alloc(prime.length - b.length), b]);
    pipe.send(u16(5), u16(prime.length));
    pipe.send(prime, pad(mac.getPublicKey()));
    const sealed = Buffer.from(await pipe.take(128)), theirs = Buffer.from(await pipe.take(prime.length));
    const key = createHash('md5').update(pad(mac.computeSecret(theirs))).digest();
    const opened = createDecipheriv('aes-128-ecb', key, null).setAutoPadding(false).update(sealed);
    const text = at => { const part = opened.subarray(at, at + 64); return part.subarray(0, part.indexOf(0)).toString(); };
    this.signIns++;
    if (text(0) !== this.user || text(64) !== this.password) {
      // Like macOS, which gives no reason and keeps the connection.
      if (this.mode === 'reason') { pipe.send(u32(1), u32(6), 'Denied'); return pipe.close(1000); }
      return pipe.send(u32(1));
    }
    pipe.send(u32(0));
    await pipe.take(1);
    pipe.send(...this.size.map(u16), [32, 24, 0, 1], u16(255), u16(255), u16(255), [16, 8, 0, 0, 0, 0], u32(8), 'Test Mac');
    let first = true;
    for (;;) {
      const [message] = await pipe.take(1);
      if (message === 0) await pipe.take(19);
      else if (message === 2) await pipe.take(4 * (await pipe.take(3)).readUInt16BE(1));
      else if (message === 3) { await pipe.take(9); if (first) this.paint(); else this.frame?.(pipe); first = false; }
      else if (message === 4) { const b = await pipe.take(7); this.events.push([b[0] ? 'down' : 'up', b.readUInt32BE(3)]); }
      else if (message === 5) { const b = await pipe.take(5); this.events.push(['mouse', b[0], b.readUInt16BE(1), b.readUInt16BE(3)]); }
      else throw new Error('unexpected message ' + message);
    }
  }

  paint(resized) {
    // RRE: a background and plain rectangles. noVNC asked for blue, green, red, empty.
    const pixel = c => Buffer.from([c >> 16 & 255, c >> 8 & 255, c & 255, 0]);
    const boxes = this.displays.flatMap(([x, y, w, h, c]) => [
      [x, y, w, h, c], [x, y, w, 48, 0xe8e8ec],
      [x + w * .15, y + h * .18, w * .5, h * .55, 0xf6f6f8], [x + w * .15, y + h * .18, w * .5, 60, 0xc9c9d2],
      ...Array.from({ length: 8 }, (_, i) => [x + w * .18, y + h * (.26 + i * .05), w * (.4 - (i % 3) * .07), 18, 0x55555f]),
      [x + w * .3, y + h - 160, w * .4, 130, 0xb8b8c8],
    ]);
    const picture = [...[0, 0].map(u16), ...this.size.map(u16), u32(2), u32(boxes.length), pixel(0), ...boxes.flatMap(([x, y, w, h, c]) => [pixel(c), ...[x, y, w, h].map(n => u16(Math.round(n)))])];
    const arrow = Array.from({ length: 32 * 24 }, (_, i) => (i % 24) * 1.4 < Math.floor(i / 24) ? 0xffffff : 0);
    const mask = Buffer.alloc(32 * 3);
    arrow.forEach((c, i) => { if (c) mask[Math.floor(i / 24) * 3 + (i % 24 >> 3)] |= 128 >> i % 8; });
    const cursor = [u16(2), u16(2), u16(24), u16(32), u32(-239), ...arrow.map(pixel), mask];
    const size = resized ? [u16(0), u16(0), ...this.size.map(u16), u32(-223)] : [];
    this.pipe.send([0, 0], u16(resized ? 3 : 2), ...size, ...picture, ...cursor);
  }
}
