// The fast picture and the trackpad against fake-control.mjs, with a phone's delay and speed.
// Run: PLAYWRIGHT_CORE=/path/to/node_modules/playwright-core node --test --test-timeout=60000 fast.test.mjs
// Set MINUTES to measure for longer, and SHOTS to a folder to keep screenshots. Needs ffmpeg and the
// installed Google Chrome, which can decode H.264.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { after, afterEach, before, test } from 'node:test';
import { FakeMac } from './fake-mac.mjs';
import { FakeControl } from './fake-control.mjs';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE ?? 'playwright-core');
const sleep = ms => new Promise(r => setTimeout(r, ms));
let browser, context, page, touch, mac, fast, problems;

before(async () => { browser = await chromium.launch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true, args: ['--mute-audio'] }); });
after(() => browser.close());
afterEach(async () => { await context.close(); fast.stop(); mac.stop(); assert.deepEqual(problems, []); });

async function open({ size: [width, height] = [393, 852], control = true, locked = false, pad = true, set = {}, start = true, setup, system } = {}) {
  mac = new FakeMac();
  fast = mac.fast = Object.assign(new FakeControl(), { delay: 50, speed: 5e6 }, set);
  // The last port may still be closing.
  for (let port = 18870; ; port++) try { await mac.start(port); break; } catch (e) { if (e.code !== 'EADDRINUSE') throw e; }
  problems = [];
  context = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: 2.6, hasTouch: true, isMobile: true });
  page = await context.newPage();
  page.on('pageerror', e => problems.push(e.message));
  if (setup) await page.addInitScript(setup);
  await page.goto(mac.url);
  await when(() => window.live);
  if (system) await page.evaluate(s => import('/assets/system.js').then(m => m.runsOn(s)), system);
  touch = await context.newCDPSession(page);
  await page.evaluate(([monitors, control, locked, pad]) => { live.setMonitors(monitors, 1); live.setTrackpad(pad); live.setControl(control, locked); }, [fast.monitors, control, locked, pad]);
  if (start) { await call('connect'); await until('live'); await sleep(250); }
}

const when = (check, arg) => page.waitForFunction(check, arg, { polling: 50, timeout: 20_000 });
const until = kind => when(k => window.seen.status.at(-1)?.kind === k, kind);
const status = () => page.evaluate(() => window.seen.status.map(s => s.kind + (s.weak ? ' weak' : '')));
const call = (name, ...args) => page.evaluate(([n, a]) => { window.live[n](...a); }, [name, args]);
const settle = async () => { for (let n = -1; n !== fast.events.length;) { n = fast.events.length; await sleep(150); } };
const acts = async () => { await settle(); const got = fast.acts(); fast.events.length = 0; return got; };
const keys = async () => (await acts()).filter(e => e.t === 'key' || e.t === 'text').map(e => e.t === 'text' ? e.s : (e.down ? '+' : '-') + e.k);
const seen = async (check, what) => { for (let i = 0; i < 200; i++) { if (await check()) return; await sleep(50); } assert.fail('never happened: ' + what); };
const point = (type, ...points) => touch.send('Input.dispatchTouchEvent', { type, touchPoints: points.map((p, id) => ({ x: p.x, y: p.y, id })) });
/** The arrow's tip: on the phone, and which place on the Mac the picture shows there. */
const arrow = () => page.evaluate(() => {
  const a = document.querySelector('.vnc-arrow'), m = new DOMMatrix(getComputedStyle(a).transform), h = document.querySelector('.vnc').getBoundingClientRect(), c = document.querySelector('.vnc-video').getBoundingClientRect(), { video: v } = window.live;
  const x = h.left + m.e, y = h.top + m.f;
  // The main display is the one at 0, 0.
  return { x, y, mac: { x: (x - c.left) / c.width * v.pw + (v.monitor === 1 ? 0 : -1920), y: (y - c.top) / c.height * v.ph + (v.monitor === 1 ? 0 : -98) }, scale: c.width / v.pw, size: m.a };
});
const START = { x: 120, y: 500 };
async function tap(p = START) { await point('touchStart', p); await sleep(40); await point('touchEnd'); }

/** Moves like a person who looks at the arrow: quickly while far, slowly near, with some shake. */
async function steer(to, { from = START, down = false, within = 2 } = {}) {
  let p = { ...from };
  if (!down) await point('touchStart', p);
  for (let i = 0; i < 400; i++) {
    const { mac: at } = await arrow(), dx = to.x - at.x, dy = to.y - at.y, d = Math.hypot(dx, dy);
    if (d <= within) break;
    const step = d > 300 ? 24 : d > 80 ? 12 : d > 20 ? 3 : 1;
    p = { x: p.x + dx / d * step + Math.sin(i * 7) * .3, y: p.y + dy / d * step + Math.cos(i * 5) * .3 };
    if (p.x < 5 || p.x > 385 || p.y < 90 || p.y > 800) {
      assert.ok(!down, 'the finger ran out of phone while dragging');
      await point('touchEnd'); p = { ...START }; await sleep(300); await point('touchStart', p); continue;
    }
    await point('touchMove', p);
    await sleep(14);
  }
  if (!down) await point('touchEnd');
  return p;
}
const near = (a, b, slack, what = '') => assert.ok(Math.hypot(a.x - b.x, a.y - b.y) <= slack, `${what} ${JSON.stringify(a)} is not near ${JSON.stringify(b)}`);

// ---- the line ----

test('goes straight to the fast picture without signing in', async () => {
  await open();
  assert.deepEqual(await status(), ['connecting', 'live']);
  assert.equal(mac.signIns, 0);
  assert.deepEqual(fast.events.map(e => [e.t, e.monitor, e.max]), [['show', 1, 1280]]);
  const colour = await page.evaluate(() => [...document.querySelector('.vnc-video').getContext('2d').getImageData(600, 400, 1, 1).data]);
  assert.ok(colour[0] > 200, 'the window is white: ' + colour);
  assert.ok(fast.acks.length > 0);
});

test('the first sign-in switches by itself, forgets the password and never shows the form again', async () => {
  await open({ control: false, start: false });
  await call('connect');
  await until('signin');
  await call('signIn', mac.user, mac.password);
  await until('live');
  assert.deepEqual(await status(), ['connecting', 'signin', 'connecting', 'live']);
  assert.ok(await page.evaluate(() => live.login === null && live.rfb === null && !!live.video));
  assert.equal(mac.watching(), 0);
  await call('connect');
  await until('live');
  assert.equal(mac.signIns, 1);
});

test('a Mac that has not heard of the sign-in keeps Screen Sharing until it has', async () => {
  await open({ control: false, start: false, set: { refuse: 4003 } });
  await call('connect'); await until('signin'); await call('signIn', mac.user, mac.password);
  await until('live');
  assert.ok(await page.evaluate(() => !live.video && !!live.rfb));
  fast.refuse = null;
  await call('setControl', true, false);
  await when(() => live.video);
  assert.equal((await status()).at(-1), 'live');
  assert.equal(mac.watching(), 0);
});

test('news of the sign-in that comes before Screen Sharing is ready opens one line, not two', async () => {
  await open({ control: false, start: false });
  let lines = 0;
  const { serve } = fast;
  fast.serve = p => { lines++; for (const l of fast.lines) l.pipe.close(4002); serve.call(fast, p); };
  await call('connect'); await until('signin');
  await page.evaluate(() => { const { rfb } = live, told = rfb.dispatchEvent; rfb.dispatchEvent = e => { if (e.type === 'connect') live.setControl(true, false); return told.call(rfb, e); }; });
  await call('signIn', mac.user, mac.password);
  await when(() => live.video);
  await sleep(500);
  assert.equal(lines, 1);
  assert.equal((await status()).at(-1), 'live');
});

test('a Mac that could not record its screen is asked again', async () => {
  await open();
  fast.close(1011);
  await when(() => seen.status.length === 4);
  assert.deepEqual(await status(), ['connecting', 'live', 'live weak', 'live']);
});

test('a removed permission to control asks to sign in again', async () => {
  await open();
  fast.refuse = 4003; fast.close(4003);
  await until('signin');
});

test('locked: signs in through Screen Sharing, and comes back when unlocked without a jump', async () => {
  await open();
  fast.refuse = 4004; fast.close(4004);
  await until('signin');
  assert.equal(await page.evaluate(() => seen.status.at(-1).locked), true);
  await call('setControl', true, true);
  await call('signIn', mac.user, mac.password);
  await until('live');
  await call('zoom', true);
  const look = () => page.evaluate(() => { const { at, region: r, box } = live, k = at.scale * r.w / box.w; return { zoom: k, x: (box.w / 2 - at.x) / at.scale / r.w - r.x / r.w, y: (box.h / 2 - at.y) / at.scale / r.h - r.y / r.h }; });
  // Both pictures have to show the same Mac for this.
  await page.evaluate(() => { live.choice = 'all'; live.laidOut(); live.zoom(true); });
  const before = await look();
  // Every frame is watched for a moment without any picture.
  await page.evaluate(() => { window.gaps = 0; (function each() { const c = document.querySelector('.vnc-stage canvas:not(.vnc-pointer)'); if (!c || !c.width || !c.getBoundingClientRect().width) window.gaps++; if (!window.enough) requestAnimationFrame(each); })(); });
  fast.refuse = null;
  await call('setControl', true, false);
  await when(() => live.video);
  await sleep(300);
  const now = await look();
  assert.ok(Math.abs(now.x - before.x) < .01 && Math.abs(now.y - before.y) < .01, JSON.stringify({ before, now }));
  assert.equal(await page.evaluate(() => { window.enough = true; return window.gaps; }), 0);
  assert.equal(await page.evaluate(() => document.querySelectorAll('.vnc-stage canvas').length), 1);
});

test('each other refusal is told apart, and trying again works', async () => {
  await open();
  for (const [code, kind] of [[4002, 'elsewhere'], [4005, 'no-recording'], [4006, 'no-access']]) {
    fast.refuse = code; fast.close(code);
    await until(kind);
    await call('setControl', true, false);
    assert.equal(mac.watching(), 0);
    fast.refuse = null;
    await call('connect');
    await until('live');
  }
  fast.refuse = 4005; fast.close(4005);
  await until('no-recording');
  await call('connect', true);
  await until('signin');
});

test('a broken line comes back by itself under the last picture', async () => {
  await open();
  await point('touchStart', START); await sleep(450);
  fast.cut();
  await until('live');
  await seen(async () => (await status()).join().endsWith('live,live weak,live'), 'back');
  await point('touchEnd');
  assert.equal(await page.locator('.vnc.pressed').count(), 0);
  assert.equal(mac.signIns, 0);
  await acts();
  await tap();
  assert.deepEqual((await acts()).map(e => e.t), ['down', 'up']);
});

test('a Mac that is gone for long is said to be, and is found when it answers', { timeout: 90_000 }, async () => {
  await open();
  const { serve } = fast;
  fast.serve = p => p.socket.destroy();
  fast.cut();
  await until('lost');
  fast.serve = serve;
  await until('live');
});

test('a line that died without a word is noticed while it is used', { timeout: 90_000 }, async () => {
  await open();
  fast.mute = true;
  for (let i = 0; i < 40 && fast.lines.size < 2; i++) { await tap(); await sleep(400); if (i === 20) fast.mute = false; }
  assert.ok(fast.lines.size >= 1);
  assert.ok((await status()).includes('live weak'), 'it reconnected');
  await until('live');
});

test('damaged pictures and a reclaimed decoder heal with a key frame', async () => {
  await open({ set: { motion: true } });
  await sleep(500);
  fast.corrupt = 4;
  await sleep(1500);
  const n = await page.evaluate(() => live.fast.last);
  await sleep(700);
  assert.ok(await page.evaluate(() => live.fast.last) > n + 3);
  await page.evaluate(() => live.fast.failed(new DOMException('Codec reclaimed', 'QuotaExceededError')));
  await seen(() => fast.events.some(e => e.t === 'key frame'), 'asked');
  await sleep(500);
  const later = await page.evaluate(() => live.fast.last);
  await sleep(500);
  assert.ok(await page.evaluate(() => live.fast.last) > later + 2);
  assert.equal((await status()).at(-1), 'live');
});

test('a phone that cannot play the video uses Screen Sharing', async () => {
  await open({ start: false });
  await page.evaluate(() => { VideoDecoder.prototype.configure = function () { throw new DOMException('no', 'NotSupportedError'); }; });
  await call('connect');
  await until('signin');
  await call('signIn', mac.user, mac.password);
  await until('live');
  assert.ok(await page.evaluate(() => !live.video));
  assert.match(await page.evaluate(() => window.seen.status.at(-1).why), /couldn't play fast video \(no\)/);
});

for (const keeps of [1, 6]) test(`a phone that keeps ${keeps} pictures back still shows the last one at once`, async () => {
  await open({ set: { delay: 5, speed: 40e6 }, setup: `{
    const Real = VideoDecoder, keeps = ${keeps};
    window.VideoDecoder = class {
      constructor(on) { this.kept = []; this.on = on; this.real = new Real({ error: on.error, output: f => { this.kept.push(f); while (this.kept.length > keeps) on.output(this.kept.shift()); } }); }
      static isConfigSupported(c) { return Real.isConfigSupported(c); }
      get state() { return this.real.state; }
      get decodeQueueSize() { return this.real.decodeQueueSize; }
      configure(c) { this.real.configure(c); }
      decode(c) { this.real.decode(c); }
      async flush() { window.flushes = (window.flushes ?? 0) + 1; await this.real.flush(); while (this.kept.length) this.on.output(this.kept.shift()); }
      close() { for (const f of this.kept) f.close(); this.real.close(); }
    };
  }` });
  await sleep(700);
  const before = await page.evaluate(() => window.flushes ?? 0);
  fast.take();
  for (let i = 0; i < 4; i++) {
    const from = fast.sent.length, at = performance.now();
    fast.changed = true;
    await seen(() => fast.sent.length > from && fast.acks.some(a => a.n > from), 'the change was shown');
    assert.ok(fast.acks.find(a => a.n > from).when - at < 100 + keeps * 40, `${fast.acks.find(a => a.n > from).when - at} ms`);
    await sleep(500);
  }
  assert.equal(await page.evaluate(() => window.flushes ?? 0), before, 'nothing had to be forced out');
  assert.deepEqual(fast.events.filter(e => e.t === 'key frame'), []);
});

const hide = on => page.evaluate(on => { Object.defineProperty(document, 'hidden', { value: on, configurable: true }); document.dispatchEvent(new Event('visibilitychange')); }, on);
test('rests while hidden, lets everything go, and continues', async () => {
  await open({ set: { motion: true } });
  await point('touchStart', START); await sleep(450);
  await call('key', '⌘', true);
  await hide(true);
  await settle();
  const got = fast.acts().map(e => e.t);
  assert.ok(got.indexOf('up') > 0 && got.indexOf('up') < got.indexOf('rest'), got.join());
  await point('touchEnd');
  const n = fast.sent.length;
  await sleep(500);
  assert.ok(fast.sent.length <= n + 1, 'nothing is sent to a hidden page');
  await hide(false);
  await sleep(800);
  assert.ok(fast.sent.length > n + 5);
  assert.deepEqual(await status(), ['connecting', 'live']);
});

// ---- the trackpad ----

test('hits a target of 8 points, first try', async () => {
  await open();
  for (const [x, y] of [[1100, 700], [40, 60], [1480, 950]]) {
    fast.target = { x, y, w: 8, h: 8 };
    const hits = fast.desk.hits;
    await steer({ x: x + 4, y: y + 4 });
    await sleep(320);
    await tap();
    const [down, up] = await acts();
    assert.deepEqual([down.t, down.b, down.clicks, up.t], ['down', 'left', 1, 'up']);
    near(down, (await arrow()).mac, .6, 'the click is where the arrow is');
    assert.equal(fast.desk.hits, hits + 1);
    await sleep(300);
  }
});

test('slow is finer than a point, and one swipe crosses the screen', async () => {
  await open();
  const a = await arrow();
  await point('touchStart', START); await sleep(120);
  let p = { ...START };
  for (let i = 0; i < 30; i++) { p = { x: p.x + 1, y: p.y }; await point('touchMove', p); await sleep(30); }
  await point('touchEnd');
  const b = await arrow(), slow = (b.mac.x - a.mac.x) / 30;
  assert.ok(slow > .3 && slow < 1.1, slow + ' points for a pixel');
  await call('aim', { x: 5, y: 400 });
  p = { x: 40, y: 500 };
  await point('touchStart', p); await sleep(10);
  for (let i = 0; i < 12; i++) { p = { x: p.x + 28, y: p.y }; await point('touchMove', p); await sleep(8); }
  await point('touchEnd');
  const c = await arrow();
  assert.ok(c.mac.x > 1300, `a swipe over the phone goes to ${c.mac.x}`);
});

test('a tap that slips a little clicks where the arrow was', async () => {
  await open();
  const { mac: was } = await arrow();
  await point('touchStart', START); await sleep(20);
  await point('touchMove', { x: START.x + 5, y: START.y + 3 }); await sleep(20);
  await point('touchMove', { x: START.x + 7, y: START.y + 4 }); await sleep(20);
  await point('touchEnd');
  const got = await acts();
  assert.deepEqual(got.map(e => e.t), ['down', 'up']);
  near(got[0], was, .6);
});

test('double click, triple click, right click', async () => {
  await open();
  await tap(); await sleep(90); await tap({ x: START.x + 6, y: START.y + 4 });
  assert.deepEqual((await acts()).map(e => [e.t, e.clicks]), [['down', 1], ['up', 1], ['down', 2], ['up', 2]]);
  await sleep(520);
  for (let i = 0; i < 4; i++) { await tap(); await sleep(60); }
  assert.deepEqual((await acts()).filter(e => e.t === 'down').map(e => e.clicks), [1, 2, 3, 1]);
  await sleep(520);
  await point('touchStart', START); await sleep(20); await point('touchStart', START, { x: START.x + 60, y: START.y }); await sleep(60); await point('touchEnd');
  assert.deepEqual((await acts()).map(e => [e.t, e.b]), [['down', 'right'], ['up', 'right']]);
});

/** Two fingers as on glass: one lands first and rolls, both roll, and they leave one after the other. */
async function pair({ gap = 60, early = [0, 0], roll = [0, 0], roll2 = roll, rest = 60, apart = 30, at = START } = {}) {
  const a = { ...at }, b = { x: at.x + 70, y: at.y - 20 }, by = (p, [x, y], part = 1) => ({ x: p.x + x * part, y: p.y + y * part });
  await point('touchStart', a); await sleep(gap / 2);
  const a1 = by(a, early);
  if (early.some(Boolean)) await point('touchMove', a1);
  await sleep(gap / 2);
  await point('touchStart', a1, b);
  for (let i = 1; i <= 4; i++) { await sleep(rest / 4); await point('touchMove', by(a1, roll, i / 4), by(b, roll2, i / 4)); }
  await sleep(20);
  await point('touchEnd', by(a1, roll)); await sleep(apart);
  await point('touchEnd');
}
const ROLLS = {
  'still': {},
  'the first finger rolls before the second lands': { gap: 90, early: [6, 4] },
  'it rolls far, and the second is late': { gap: 150, early: [9, 12] },
  'both roll 12 pixels one way': { roll: [4, 11] },
  'both roll 15 pixels one way': { roll: [0, 15] },
  'they roll apart': { roll: [-13, 0], roll2: [13, 0] },
  'slow: late, rolling, one leaves long before the other': { gap: 150, early: [3, 4], roll: [5, 10], rest: 200, apart: 120 },
};

test('two fingers that tap like real ones right-click, and nothing else', async () => {
  for (const pad of [true, false]) {
    await context?.close(); fast?.stop(); mac?.stop();
    await open({ pad });
    const c = await page.locator('.vnc-video').boundingBox(), at = { x: 150, y: c.y + 130 }, wrong = [];
    for (const [name, how] of Object.entries(ROLLS)) {
      const { mac: was } = await arrow();
      await pair({ at, ...how });
      const got = await acts(), did = got.map(e => e.t + ' ' + (e.b ?? '')).join();
      if (did !== 'down right,up right') { wrong.push(`${name}: ${did || 'nothing'}`); await sleep(1500); await acts(); continue; }
      const [x, y] = how.early ?? [0, 0], { scale } = await arrow();
      if (pad) near(got[0], was, .6, name);
      else near(got[0], { x: (at.x + x / 2 + 35 - c.x) / scale, y: (at.y + y / 2 - 10 - c.y) / scale }, 4, name);
      await sleep(300);
    }
    assert.deepEqual(wrong, [], pad ? 'trackpad' : 'Touch');
  }
});

test('two fingers that stay or go further do not right-click', async () => {
  for (const pad of [true, false]) {
    await context?.close(); fast?.stop(); mac?.stop();
    await open({ pad });
    const at = { x: 150, y: (await page.locator('.vnc-video').boundingBox()).y + 130 };
    await pair({ at, rest: 700 });
    assert.deepEqual(await acts(), [], 'resting');
    await pair({ at, roll: [0, 40] });
    const quick = await acts();
    assert.ok(quick.length && quick.every(e => e.t === 'scroll'), 'a quick short swipe scrolls');
    await sleep(1500); await acts();
    await pair({ at, rest: 900, roll: [0, 14] });
    const slow = await acts();
    assert.ok(slow.length && slow.every(e => e.t === 'scroll'), 'a slow short one too');
    await sleep(600); await acts();
    await pair({ at, gap: 120, early: [30, 0] });
    assert.deepEqual((await acts()).filter(e => e.t !== 'move'), [], 'after one finger moved something');
    await point('touchStart', at); await point('touchStart', at, { x: at.x + 70, y: at.y }); await point('touchCancel');
    assert.deepEqual(await acts(), [], 'cancelled');
  }
});

test('tap then hold and move drags a window', async () => {
  await open();
  await steer({ x: 600, y: 214 });
  await sleep(300); fast.events.length = 0;
  const w = { ...fast.desk.window };
  await tap(); await sleep(80);
  await point('touchStart', START); await sleep(30);
  await point('touchMove', { x: START.x + 12, y: START.y }); await sleep(20);
  assert.equal(await page.locator('.vnc.pressed').count(), 1);
  await steer({ x: 860, y: 334 }, { from: { x: START.x + 12, y: START.y }, down: true });
  await point('touchEnd');
  const got = await acts(), { mac: end } = await arrow();
  assert.deepEqual(got.map(e => [e.t, e.clicks]), [['down', 1], ['up', 1], ['down', 1], ['up', 1]]);
  near(fast.desk.window, { x: w.x + end.x - 600, y: w.y + end.y - 214 }, 3, 'the window followed');
  near(end, { x: 860, y: 334 }, 4);
  if (process.env.SHOTS) { await sleep(500); await page.screenshot({ path: process.env.SHOTS + '/fast-window.png' }); }
});

test('press and hold picks up with a buzz, and selects exactly', async () => {
  await open({ setup: () => { window.buzzed = []; navigator.vibrate = n => window.buzzed.push(n); } });
  await tap(); await sleep(600);
  await steer({ x: 322, y: 248 }); await sleep(300); await acts();
  await point('touchStart', START);
  await sleep(250);
  assert.deepEqual(await acts(), []);
  await sleep(150);
  assert.equal(await page.locator('.vnc.pressed').count(), 1);
  assert.deepEqual(await page.evaluate(() => window.buzzed), [15]);
  await steer({ x: 700, y: 300 }, { from: START, down: true, within: 1.2 });
  if (process.env.SHOTS) { await sleep(500); await page.screenshot({ path: process.env.SHOTS + '/fast-select.png' }); }
  await point('touchEnd');
  const got = await acts();
  near(got[0], { x: 322, y: 248 }, 2.6);
  near(fast.desk.select.to, { x: 700, y: 300 }, 1.8);
  near(fast.desk.select.to, got.at(-1), .1);
});

test('presses and releases keep their order and place behind quick moves', async () => {
  await open();
  await page.evaluate(() => { for (let i = 0; i < 50; i++) { live.aim({ x: 300 + i, y: 300 }); if (i % 10 === 9) { live.push(1); live.aim({ x: 400 + i, y: 310 }); live.release(); } } });
  await settle();
  const got = fast.events.splice(0).filter(e => ['move', 'down', 'up'].includes(e.t));
  const presses = got.filter(e => e.t !== 'move');
  assert.deepEqual(presses.map(e => [e.t, e.x]), [9, 19, 29, 39, 49].flatMap(i => [['down', 300 + i], ['up', 400 + i]]));
  got.forEach((e, i) => { if (e.t !== 'move') assert.equal(got[i - 1].x, e.x, 'the cursor was brought there first'); });
});

test('scrolls with the fingers, runs on, and stops at a touch without a click', async () => {
  await open();
  const pair = y => [{ x: 150, y }, { x: 210, y }];
  const swipe = async () => { await point('touchStart', pair(600)[0]); await point('touchStart', ...pair(600)); for (let y = 590; y >= 420; y -= 12) { await point('touchMove', ...pair(y)); await sleep(12); } };
  await swipe();
  await sleep(150);
  await point('touchEnd');
  const still = await acts();
  assert.ok(still.every(e => e.t === 'scroll' && e.dy <= 0), 'up is negative: what is on the screen goes up');
  const sum = still.reduce((n, e) => n + e.dy, 0);
  assert.ok(sum < -400 && sum > -560, sum + ' points');
  await swipe();
  await point('touchEnd');
  const flung = await acts(), total = flung.reduce((n, e) => n + e.dy, 0);
  assert.ok(total < sum * 1.4, `it ran on to ${total}`);
  await swipe(); await point('touchEnd'); await sleep(80); await tap();
  const n = await acts();
  assert.ok(n.every(e => e.t === 'scroll'));
  assert.ok(n.reduce((a, e) => a + e.dy, 0) > total * .95, 'stopped');
  assert.ok(fast.desk.scrolled > 0);
});

test('pinching zooms around the fingers, and a zoomed picture follows the cursor', async () => {
  await open();
  const fit = (await arrow()).scale, pair = d => [{ x: 196 - d, y: 450 }, { x: 196 + d, y: 450 }];
  await point('touchStart', ...pair(40));
  let last = fit, jump = 0;
  for (let d = 44; d <= 150; d += 4) { await point('touchMove', ...pair(d)); await sleep(16); const { scale } = await arrow(); jump = Math.max(jump, scale / last); last = scale; }
  await point('touchEnd');
  assert.ok(last > fit * 1.8 && jump < 1.2, `${fit} to ${last}, largest step ${jump}`);
  await sleep(700);
  assert.deepEqual(fast.acts(), [], 'the Mac is not touched');
  assert.ok(fast.events.some(e => e.t === 'show' && e.max > 1280), 'a sharper picture');
  const p = await steer({ x: 1500, y: 960 });
  const a = await arrow();
  near(a.mac, { x: 1500, y: 960 }, 3);
  assert.ok(a.x > 200 && a.x <= 393 && a.y < 800, JSON.stringify(a) + p.x);
  await steer({ x: 30, y: 30 });
  const b = await arrow();
  assert.ok(b.x >= 0 && b.y >= 56, JSON.stringify(b));
  await call('zoom', false);
  await sleep(700);
  assert.equal(fast.events.filter(e => e.t === 'show').at(-1).max, 1280);
});

test('the Mac moving its own cursor moves the arrow, but not under a moving finger', async () => {
  await open();
  fast.nudge(200, 300); await sleep(150);
  near((await arrow()).mac, { x: 200, y: 300 }, 1);
  await point('touchStart', START); await sleep(20);
  for (let i = 1; i < 20; i++) { await point('touchMove', { x: START.x + i * 5, y: START.y }); if (i === 10) fast.nudge(900, 900); await sleep(12); }
  const { mac: at } = await arrow();
  assert.ok(at.y < 320, JSON.stringify(at));
  await point('touchEnd');
});

test('another monitor, and no way into the space between two', async () => {
  await open();
  await call('setMonitors', fast.monitors, 2);
  await when(() => live.video.monitor === 2);
  await sleep(300); await acts(); await tap();
  near((await acts())[0], { x: -960, y: 442 }, 2, 'the middle of the other one');
  await call('setMonitors', fast.monitors, 'all');
  await when(() => live.video.monitor === 'all');
  await sleep(300);
  for (const [x, y] of [[3000, -90], [2500, 1079]]) { await call('aim', { x, y: y + 98 }); const { mac: at } = await arrow(); assert.ok(at.y >= -1 && at.y < 983, JSON.stringify(at)); }
});

test('Touch mode taps where the finger is, and drags after holding', async () => {
  await open({ pad: false });
  const { scale } = await arrow(), c = await page.locator('.vnc-video').boundingBox(), on = (x, y) => ({ x: c.x + x * scale, y: c.y + y * scale });
  await tap(on(1000, 500));
  near((await acts())[0], { x: 1000, y: 500 }, 4);
  await tap({ x: 100, y: c.y - 60 });
  assert.deepEqual(await acts(), [], 'beside the picture is nothing');
  await sleep(500);
  await point('touchStart', on(600, 214)); await sleep(550);
  for (let i = 1; i <= 10; i++) { await point('touchMove', on(600 + i * 20, 214 + i * 10)); await sleep(16); }
  await point('touchEnd');
  await acts();
  near(fast.desk.window, { x: 500, y: 300 }, 8);
});

// ---- the keys ----

const key = name => page.getByRole('button', { name, exact: true }).tap();
test('Space, Return and the other keys go by name, with what is held', async () => {
  await open({ size: [320, 568] });
  await call('setSwap', true);
  await page.evaluate(() => window.openKeys());
  await key('Space'); await key('Return');
  assert.deepEqual(await keys(), ['+Space', '-Space', '+Return', '-Return']);
  for (const [mod, glyph] of [['Cmd', '⌘'], ['Option', '⌥']]) {
    await key(mod); await key('Space');
    assert.deepEqual(await keys(), ['+' + glyph, '+Space', '-Space', '-' + glyph]);
  }
  await key('Screenshot').catch(() => call('press', '⇧ ⌘ 5'));
  assert.deepEqual(await keys(), ['+⇧', '+⌘', '+5', '-5', '-⌘', '-⇧']);
  await key('Function keys'); await key('Forward Delete'); await key('Function keys'); await key('Left'); await key('Delete');
  assert.deepEqual(await keys(), ['+Forward Delete', '-Forward Delete', '+←', '-←', '+⌫', '-⌫']);
});

test('a PC has Windows keys, named on the wire as on a Mac', async () => {
  await open({ system: 'windows' });
  await page.evaluate(() => window.openKeys());
  assert.deepEqual(await page.locator('.kr button').evaluateAll(all => all.map(b => b.ariaLabel)), ['Ctrl', 'Win', 'Alt', 'Shift', 'Space', 'Enter', 'Del', 'Esc', 'Tab', 'Left', 'Down', 'Up', 'Right', 'Backspace', 'Function keys', 'Copy', 'Paste', 'Undo', 'Switch app', 'Start', 'Desktop', 'Close window', 'Screenshot']);
  const strokes = async (name, ...expected) => { await page.evaluate(() => { seen.sent.length = 0; }); await key(name); assert.deepEqual([await keys(), await page.evaluate(() => seen.sent.at(-1))], expected, name); };
  await strokes('Copy', ['+⌃', '+c', '-c', '-⌃'], 'Ctrl+C');
  await strokes('Paste', ['+⌃', '+v', '-v', '-⌃'], 'Ctrl+V');
  await strokes('Undo', ['+⌃', '+z', '-z', '-⌃'], 'Ctrl+Z');
  await strokes('Switch app', ['+⌥', '+Tab', '-Tab', '-⌥'], 'Alt+Tab');
  await strokes('Desktop', ['+⌘', '+d', '-d', '-⌘'], 'Win+D');
  await strokes('Close window', ['+⌥', '+F4', '-F4', '-⌥'], 'Alt+F4');
  await strokes('Screenshot', ['+⌘', '+⇧', '+s', '-s', '-⇧', '-⌘'], 'Win+Shift+S');
  await strokes('Del', ['+Forward Delete', '-Forward Delete'], 'Del');
  await strokes('Enter', ['+Return', '-Return'], 'Enter');
  await key('Alt'); await touch.send('Input.insertText', { text: 'f' }); await sleep(20);
  assert.deepEqual(await keys(), ['+⌥', '+f', '-f', '-⌥']);
});

test('a PC tells an iPhone that is too old to update iOS', async () => {
  await open({ system: 'windows', start: false, setup: () => {
    delete window.VideoDecoder;
    Object.defineProperty(navigator, 'userAgent', { get: () => 'Mozilla/5.0 (iPhone; CPU iPhone OS 16_3 like Mac OS X) AppleWebKit/605.1.15' });
  } });
  await call('connect'); await until('unplayable');
  assert.equal(await page.evaluate(() => seen.status.at(-1).why), "This phone can't play fast video. Update iOS.");
});

test('typed text goes as text, shortcuts as keys', async () => {
  await open();
  await page.evaluate(() => window.openKeys());
  const type = text => touch.send('Input.insertText', { text });
  for (const text of ['Hello, World! ', 'Home', 'blåbær 👍🏽 আমার']) { await type(text); assert.deepEqual(await keys(), [text]); }
  await type('one\ntwo');
  assert.deepEqual(await keys(), ['one', '+Return', '-Return', 'two']);
  await key('Cmd'); await type('C'); await sleep(20);
  assert.deepEqual(await keys(), ['+⌘', '+c', '-c', '-⌘']);
  await key('Cmd'); await type('+'); await sleep(20);
  assert.deepEqual(await keys(), ['+⌘', '+⇧', '+=', '-=', '-⇧', '-⌘']);
  await key('Shift'); await type('å'); await sleep(20);
  assert.deepEqual(await keys(), ['+⇧', 'Å', '-⇧']);
  await page.keyboard.press('Backspace');
  assert.deepEqual(await keys(), ['+⌫', '-⌫']);
  await page.evaluate(() => window.shutKeys());
  await page.keyboard.press('Meta+z'); await page.keyboard.type('hi'); await page.keyboard.press('Escape'); await page.keyboard.press('Shift+Tab');
  assert.deepEqual(await keys(), ['+⌘', '+z', '-z', '-⌘', 'h', 'i', '+Esc', '-Esc', '+⇧', '+Tab', '-Tab', '-⇧']);
});

test('what is held says so while nothing moves, and is let go on leaving', async () => {
  await open();
  await page.evaluate(() => window.openKeys());
  await page.evaluate(() => { const b = document.querySelector('[aria-label=Shift]'); b.click(); b.click(); });
  assert.deepEqual(await keys(), ['+⇧']);
  const n = fast.acks.length;
  await sleep(4500);
  assert.ok(fast.acks.length >= n + 3, 'the Mac would let go after five silent seconds');
  await call('close');
  assert.deepEqual(await keys(), ['-⇧']);
});

test('a held modifier is pressed again on a new line', async () => {
  await open();
  await page.evaluate(() => window.openKeys());
  await page.evaluate(() => { const b = document.querySelector('[aria-label=Cmd]'); b.click(); b.click(); });
  assert.deepEqual(await keys(), ['+⌘']);
  fast.cut();
  await seen(async () => (await status()).join().endsWith('live weak,live'), 'back');
  assert.deepEqual(await keys(), ['+⌘']);
  await touch.send('Input.insertText', { text: 'a' });
  assert.deepEqual(await keys(), ['+a', '-a']);
});

// ---- how it feels ----

test('stays quick on a slow phone and a slow line', { timeout: 60_000 * (2 + (+process.env.MINUTES || .2)) }, async () => {
  await open({ set: { motion: true }, setup: () => {
    // From the finger's event to the frame that shows the arrow there.
    window.lag = []; window.jank = []; window.own = [];
    addEventListener('pointermove', e => { const at = e.timeStamp; const from = performance.now(); requestAnimationFrame(() => { const c = new MessageChannel(); c.port1.onmessage = () => { window.lag.push(performance.now() - at); window.own.push(performance.now() - from); }; c.port2.postMessage(0); }); }, true);
    let last = 0; (function each(now) { if (last) window.jank.push(now - last); last = now; requestAnimationFrame(each); })(0);
  } });
  await touch.send('Emulation.setCPUThrottlingRate', { rate: 4 });
  await touch.send('Performance.enable');
  const weigh = async () => { await touch.send('HeapProfiler.collectGarbage'); const { metrics } = await touch.send('Performance.getMetrics'); return metrics.find(m => m.name === 'JSHeapUsedSize').value / 1e6; };
  // Decoded pictures live outside the heap, in Chrome's own processes.
  const chrome = await browser.newBrowserCDPSession(), rss = async () => { const { processInfo } = await chrome.send('SystemInfo.getProcessInfo'); return execFileSync('ps', ['-o', 'rss=', '-p', processInfo.map(p => p.id).join()]).toString().trim().split(/\s+/).reduce((n, k) => n + k / 1024, 0) | 0; };
  await sleep(5000);
  const all = await rss(), heap = await weigh(), first = fast.sent.length, end = Date.now() + 60_000 * (+process.env.MINUTES || .2);
  fast.acks.length = 0; fast.events.length = 0; fast.bytes = 0; await page.evaluate(() => { lag.length = jank.length = own.length = 0; });
  const begun = performance.now();
  await point('touchStart', START);
  for (let i = 0; Date.now() < end; i++) {
    await point('touchMove', { x: 196 + 120 * Math.sin(i / 25), y: 480 + 90 * Math.cos(i / 17) });
    await sleep(8);
  }
  await point('touchEnd');
  const secs = (performance.now() - begun) / 1000, lag = await page.evaluate(() => [window.lag, window.jank, window.own]);
  const mid = (list, part = .5) => +[...list].sort((a, b) => a - b)[Math.floor(list.length * part)]?.toFixed(1);
  const born = new Map(fast.sent.map(s => [s.n, s.at])), acks = fast.acks.filter(a => born.has(a.n));
  const ages = acks.map(a => a.when - fast.delay - born.get(a.n)), sent = fast.sent.length - first, moves = fast.events.filter(e => e.t === 'move');
  const report = { seconds: +secs.toFixed(), 'finger to arrow ms': [mid(lag[0]), mid(lag[0], .95)], 'of that, in the page ms': [mid(lag[2]), mid(lag[2], .95)], 'frame ms': [mid(lag[1]), mid(lag[1], .99)], 'picture age ms': [mid(ages), mid(ages, .95)], 'pictures a second': +(acks.length / secs).toFixed(1), 'not shown': `${sent - acks.length} of ${sent}`, 'moves a second': +(moves.length / secs).toFixed(1), 'Mbit/s': +(fast.bytes * 8 / secs / 1e6).toFixed(2), 'heap MB': [+heap.toFixed(1), +(await weigh()).toFixed(1)], 'Chrome MB': [all, await rss()] };
  console.log(JSON.stringify(report));
  assert.ok(report['of that, in the page ms'][1] < 12 && report['moves a second'] <= 92 && report['picture age ms'][0] < 250);
  assert.ok(report['heap MB'][1] - report['heap MB'][0] < 5);
});
