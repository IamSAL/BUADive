// Run: PLAYWRIGHT_CORE=/path/to/node_modules/playwright-core node --test --test-timeout=60000 live.test.mjs
// Set SHOTS to a folder to keep screenshots. Uses the installed Google Chrome, without a window.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { after, before, beforeEach, test } from 'node:test';
import { FakeMac } from './fake-mac.mjs';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE ?? 'playwright-core');
const [CMD, OPT, CTRL, SHIFT] = [0xffeb, 0xffe7, 0xffe3, 0xffe1];
const [TAB, ESC, BACK, ENTER, LEFT] = [0xff09, 0xff1b, 0xff08, 0xff0d, 0xff51];
const DISPLAYS = [{ id: 1, main: true, x: 0, y: 0, w: 1440, h: 900 }, { id: 2, main: false, x: -1920, y: -360, w: 1920, h: 1080 }];

const mac = new FakeMac();
let browser, context, page, touch, problems;
const sleep = ms => new Promise(r => setTimeout(r, ms));
const code = c => c.charCodeAt(0);
const tapOf = k => [['down', k], ['up', k]];
const typed = text => [...text].flatMap(c => tapOf(c.charCodeAt(0) < 256 ? code(c) : 0x01000000 | code(c)));

before(async () => {
  await mac.start(18800 + process.pid % 100);
  browser = await chromium.launch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true, args: ['--mute-audio'] });
});
after(async () => { await browser.close(); mac.stop(); });

beforeEach(async () => {
  await context?.close();
  Object.assign(mac, { mode: 'on', size: [6720, 2520], displays: new FakeMac().displays, signIns: 0 });
  await open(393, 852);
});

async function open(width, height, agent) {
  problems = [];
  context = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: 2, hasTouch: true, isMobile: true, userAgent: agent });
  page = await context.newPage();
  page.on('pageerror', e => problems.push(e.message));
  page.on('console', m => { if (/Content Security|Refused/.test(m.text())) problems.push(m.text()); });
  await page.goto(mac.url);
  await when(() => window.live);
  touch = await context.newCDPSession(page);
}

const status = () => page.evaluate(() => window.seen.status);
// By the clock: Chrome without a window sometimes stops drawing, and with it the default polling.
const when = (check, arg) => page.waitForFunction(check, arg, { polling: 50, timeout: 20_000 });
const until = async kind => { await when(k => window.seen.status.at(-1)?.kind === k, kind); return (await status()).at(-1); };
const sent = () => page.evaluate(() => window.seen.sent.splice(0));
const events = async () => {
  for (let seen = -1; seen !== mac.events.length;) { seen = mac.events.length; await sleep(120); }
  return mac.events.splice(0);
};
const keys = async () => (await events()).filter(e => e[0] !== 'mouse');
const mouse = async () => (await events()).filter(e => e[0] === 'mouse').map(e => e.slice(1));
const call = (name, ...args) => page.evaluate(([n, a]) => { window.live[n](...a); }, [name, args]);

async function live(settle = true) {
  await call('connect');
  await until('signin');
  await call('signIn', mac.user, mac.password);
  await until('live');
  if (settle) await sleep(2700);
  mac.events.length = 0;
}

/// Where a point of the picture is on the phone, by the browser's own reckoning.
const where = (x, y) => page.evaluate(([x, y]) => {
  const c = document.querySelector('.vnc-stage canvas'), r = c.getBoundingClientRect();
  // Drawn sideways, the picture's left edge is the top of its box.
  if (c.closest('.turned')) return { x: r.right - y * r.width / c.height, y: r.top + x * r.height / c.width, scale: r.height / c.width };
  return { x: r.left + x * r.width / c.width, y: r.top + y * r.height / c.height, scale: r.width / c.width };
}, [x, y]);
const point = (type, ...points) => touch.send('Input.dispatchTouchEvent', { type, touchPoints: points.map((p, id) => ({ x: p.x, y: p.y, id })) });
async function tap(p, ...more) { await point('touchStart', p); if (more.length) await point('touchStart', p, ...more); await point('touchEnd'); }
async function drag(from, to, steps = 8) {
  for (let i = 1; i <= steps; i++) await point('touchMove', ...from.map((p, n) => ({ x: p.x + (to[n].x - p.x) * i / steps, y: p.y + (to[n].y - p.y) * i / steps })));
}
const near = (got, want, slack) => assert.ok(Math.abs(got[0] - want[0]) <= slack && Math.abs(got[1] - want[1]) <= slack, `${got} is not near ${want}`);

async function clicksAt(x, y) {
  const p = await where(x, y);
  await tap(p);
  const got = await mouse();
  assert.deepEqual(got.map(e => e[0]), [0, 1, 0]);
  for (const e of got) near(e.slice(1), [x, y], 1 / p.scale + 1);
  await sleep(520);
}

// ---- the connection ----

test('asks for a name and password, signs in and shows the picture', async () => {
  await live();
  assert.deepEqual(await status(), [{ kind: 'connecting' }, { kind: 'signin' }, { kind: 'connecting' }, { kind: 'live', why: "Your Mac hasn't allowed fast video for this phone yet." }]);
  const colour = await page.evaluate(() => [...document.querySelector('.vnc-stage canvas').getContext('2d').getImageData(3000, 1900, 1, 1).data]);
  assert.deepEqual(colour, [0x24, 0x50, 0x6e, 255]);
  assert.deepEqual(problems, []);
});

test('says when the password is wrong and accepts the right one after it', async () => {
  for (const mode of ['on', 'reason']) {
    mac.mode = mode;
    await call('connect');
    await until('signin');
    await call('signIn', mac.user, 'wrong');
    await when(() => window.seen.status.at(-1).wrong);
    await sleep(300);
    assert.deepEqual((await status()).at(-1), { kind: 'signin', wrong: true });
  }
  mac.mode = 'on';
  await call('signIn', mac.user, mac.password);
  await until('live');
  assert.equal((await status()).filter(s => s.kind === 'lost').length, 0);
});

test('signs in again by itself after a drop, but not after close', async () => {
  await live();
  mac.pipe.close(1001);
  await until('lost');
  await call('connect');
  await until('live');
  assert.equal(mac.signIns, 2);
  await call('close');
  assert.equal(await page.evaluate(() => JSON.stringify([window.live.login, window.live.rfb])), '[null,null]');
  assert.equal(await page.locator('.vnc').count(), 0);
});

test('a socket that breaks without goodbye is lost, Screen Sharing off is told apart', async () => {
  await live(false);
  mac.pipe.socket.destroy();
  await until('lost');
  mac.mode = 'off';
  await call('connect');
  assert.deepEqual(await until('sharing-off'), { kind: 'sharing-off' });
});

test('the Mac hanging up during a slow sign-in does not disturb the form', async () => {
  await call('connect');
  await until('signin');
  mac.pipe.close(1000);
  await sleep(200);
  assert.equal((await status()).at(-1).kind, 'signin');
  await call('signIn', mac.user, mac.password);
  await until('live');
});

test('holds input back while macOS would lose it, and keeps its order', async () => {
  await live(false);
  await call('press', '⌘ C');
  await call('press', 'Esc');
  assert.deepEqual(await events(), []);
  await sleep(2700);
  assert.deepEqual(await keys(), [['down', CMD], ...tapOf(code('c')), ['up', CMD], ...tapOf(ESC)]);
});

// ---- fingers ----

test('taps click where the finger is: everything, each display, zoomed, turned', async () => {
  await live();
  await call('setMonitors', DISPLAYS, 'all');
  await clicksAt(1000, 700);
  await clicksAt(5000, 2000);
  for (const [w, h] of [[393, 852], [844, 390], [320, 568]]) {
    await page.setViewportSize({ width: w, height: h });
    await sleep(150);
    await call('setMonitors', DISPLAYS, 1);
    await clicksAt(3900, 760);
    await clicksAt(6700, 2500);
    await call('zoom', true);
    await clicksAt(6500, 2400);
    await call('setMonitors', DISPLAYS, 2);
    await clicksAt(20, 30);
    await clicksAt(3820, 2140);
    await call('zoom', false);
    await clicksAt(2000, 1000);
  }
  assert.deepEqual(problems, []);
});

test('taps click where the finger is when the page draws the view sideways', async () => {
  await page.evaluate(() => { const m = document.querySelector('main'); m.className = 'turned'; Object.assign(m.style, { position: 'fixed', left: 0, top: 0, width: '100vh', height: '100vw', transformOrigin: '0 0', transform: 'translateX(100vw) rotate(90deg)' }); });
  await live();
  await call('setMonitors', DISPLAYS, 'all');
  await clicksAt(1000, 700);
  await clicksAt(5000, 2000);
  await call('setMonitors', DISPLAYS, 1);
  await clicksAt(3900, 760);
  await clicksAt(6700, 2500);
  await call('zoom', true);
  await clicksAt(6500, 2400);
  assert.deepEqual(problems, []);
});

test('the chosen display fills the view and nothing of the other can be clicked', async () => {
  await live();
  await call('setMonitors', DISPLAYS, 1);
  const a = await where(3840, 720), b = await where(6720, 2520), view = await page.locator('#view').boundingBox();
  assert.ok(Math.abs(a.x - view.x) < 1 && Math.abs(b.x - view.x - view.width) < 1);
  await tap({ x: view.x + 100, y: view.y + 60 });
  assert.deepEqual(await mouse(), []);
});

test('displays with other scales and a new arrangement in the middle', async () => {
  await live();
  await call('setMonitors', DISPLAYS, 1);
  await call('zoom', true);
  mac.size = [1440, 900];
  mac.displays = [[0, 0, 1440, 900, 0x5b3a6b]];
  mac.paint(true);
  await when(() => document.querySelector('.vnc-stage canvas').width === 1440);
  await clicksAt(1430, 890);
  await call('setMonitors', [DISPLAYS[0]], 1);
  await clicksAt(10, 10);
  mac.size = [5040, 1890];
  mac.displays = [[0, 0, 2880, 1620, 0x24506e], [2880, 540, 2160, 1350, 0x5b3a6b]];
  mac.paint(true);
  await when(() => document.querySelector('.vnc-stage canvas').width === 5040);
  await call('setMonitors', DISPLAYS, 1);
  await clicksAt(2890, 550);
  await clicksAt(5030, 1880);
});

test('the same monitors again leave the zoom alone, and so does turning the phone', async () => {
  await live();
  await call('setMonitors', DISPLAYS, 1);
  await call('zoom', true);
  const { scale } = await where(0, 0);
  await call('setMonitors', structuredClone(DISPLAYS), 1);
  assert.equal((await where(0, 0)).scale, scale);
  await page.setViewportSize({ width: 844, height: 390 });
  await sleep(150);
  assert.ok((await where(0, 0)).scale >= scale);
  await clicksAt(5300, 1600);
});

test('a double tap is a double click on one spot', async () => {
  await live();
  const p = await where(2000, 1000);
  await tap(p);
  await tap({ x: p.x + 6, y: p.y - 4 });
  const got = await mouse();
  assert.deepEqual(got.map(e => e[0]), [0, 1, 0, 0, 1, 0]);
  assert.equal(new Set(got.map(e => e.slice(1).join())).size, 1);
});

test('two fingers tap for a right click and drag to scroll', async () => {
  await live();
  const p = await where(2000, 1000), q = { x: p.x + 60, y: p.y };
  await tap(p, q);
  assert.deepEqual((await mouse()).map(e => e[0]), [0, 4, 0]);
  await point('touchStart', p);
  await point('touchStart', p, q);
  await drag([p, q], [{ x: p.x, y: p.y + 100 }, { x: q.x, y: q.y + 100 }]);
  await point('touchEnd', { x: p.x, y: p.y + 100 });
  await point('touchEnd');
  const down = (await mouse()).map(e => e[0]);
  assert.ok(down.filter(b => b === 8).length >= 3 && down.every(b => b === 8 || b === 0), down.join());
  // It runs on for a while.
  await sleep(1500);
  await mouse();
  await point('touchStart', p, q);
  await drag([p, q], [{ x: p.x - 100, y: p.y }, { x: q.x - 100, y: q.y }]);
  await point('touchEnd');
  const across = (await mouse()).map(e => e[0]);
  assert.ok(across.filter(b => b === 64).length >= 3 && across.every(b => b === 64 || b === 0), across.join());
});

test('two fingers that roll while they tap still right-click, also sideways', async () => {
  for (const turned of [false, true]) {
    for (const pad of [false, true]) {
      await context.close();
      await open(393, 852);
      if (turned) await page.evaluate(() => { const m = document.querySelector('main'); m.className = 'turned'; Object.assign(m.style, { position: 'fixed', left: 0, top: 0, width: '100vh', height: '100vw', transformOrigin: '0 0', transform: 'translateX(100vw) rotate(90deg)' }); });
      await call('setTrackpad', pad);
      await live();
      const p = await where(2000, 1000), q = { x: p.x + 60, y: p.y };
      await point('touchStart', p); await sleep(40);
      await point('touchMove', { x: p.x + 5, y: p.y + 4 }); await sleep(40);
      await point('touchStart', { x: p.x + 5, y: p.y + 4 }, q); await sleep(30);
      await drag([{ x: p.x + 5, y: p.y + 4 }, q], [{ x: p.x + 8, y: p.y + 16 }, { x: q.x + 3, y: q.y + 13 }], 3); await sleep(40);
      await point('touchEnd', { x: p.x + 8, y: p.y + 16 }); await sleep(50);
      await point('touchEnd');
      const got = (await mouse()).map(e => e[0]);
      assert.deepEqual(got.filter((b, i) => b || got[i - 1]), [4, 0], `${turned ? 'sideways' : 'upright'}, ${pad ? 'trackpad' : 'Touch'}: ${got}`);
    }
  }
});

test('pressing, holding and dragging drags', async () => {
  await live();
  const p = await where(1000, 1000), q = await where(3000, 1500);
  await point('touchStart', p);
  await sleep(550);
  await drag([p], [q]);
  await point('touchEnd');
  const got = await mouse();
  assert.equal(got[0][0], 0);
  assert.ok(got.slice(1, -1).every(e => e[0] === 1));
  assert.equal(got.at(-1)[0], 0);
  near(got[1].slice(1), [1000, 1000], 18);
  near(got.at(-1).slice(1), [3000, 1500], 18);
});

test('a cancelled drag lets the button go', async () => {
  await live();
  await point('touchStart', await where(1000, 1000));
  await sleep(550);
  await point('touchCancel');
  assert.deepEqual((await mouse()).map(e => e[0]), [0, 1, 0]);
});

test('one finger moves a zoomed picture and pinching zooms it, and the Mac hears nothing', async () => {
  await live();
  await call('setMonitors', DISPLAYS, 1);
  await call('zoom', true);
  const start = await where(5000, 1500);
  await point('touchStart', start);
  await drag([start], [{ x: start.x + 80, y: start.y }]);
  await point('touchEnd');
  assert.ok(Math.abs((await where(5000, 1500)).x - start.x - 80) < 2);
  const c = await where(5000, 1500), { scale } = c;
  const pinch = d => [{ x: c.x - d, y: c.y }, { x: c.x + d, y: c.y }];
  await point('touchStart', ...pinch(80));
  await drag(pinch(80), pinch(30));
  await point('touchEnd', pinch(30)[0]);
  // The other finger stays and moves on.
  for (let y = 10; y <= 50; y += 10) await touch.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: c.x + 30, y: c.y + y, id: 1 }] });
  await point('touchEnd');
  assert.ok((await where(0, 0)).scale < scale);
  await point('touchStart', ...pinch(30));
  await drag(pinch(30), pinch(120), 16);
  await point('touchEnd');
  assert.ok((await where(0, 0)).scale > scale);
  assert.deepEqual(await events(), []);
  await call('zoom', false);
  const flat = await where(5000, 1500);
  await point('touchStart', flat);
  await drag([flat], [{ x: flat.x + 80, y: flat.y }]);
  await point('touchEnd');
  assert.deepEqual(await events(), []);
});

// ---- the key rows ----

const key = name => page.getByRole('button', { name, exact: true }).tap();
const openKeys = () => page.evaluate(() => window.openKeys());

test('shortcuts press and release in order', async () => {
  await live();
  await openKeys();
  for (const [name, mods, k, label] of [['Switch app', [CMD], TAB, '⌘ Tab'], ['Spotlight', [CMD], 32, '⌘ Space'], ['Copy', [CMD], code('c'), '⌘ C'], ['Paste', [CMD], code('v'), '⌘ V'], ['Close window', [CMD], code('w'), '⌘ W'], ['Screenshot', [SHIFT, CMD], code('5'), '⇧ ⌘ 5']]) {
    await key(name);
    assert.deepEqual(await keys(), [...mods.map(m => ['down', m]), ...tapOf(k), ...mods.toReversed().map(m => ['up', m])]);
    assert.deepEqual(await sent(), [label]);
  }
  for (const [name, k] of [['Esc', ESC], ['Tab', TAB], ['Left', LEFT], ['Down', 0xff54], ['Up', 0xff52], ['Right', 0xff53], ['Delete', BACK]]) {
    await key(name);
    assert.deepEqual(await keys(), tapOf(k));
  }
});

test('a modifier works once, held after a double tap, off after another', async () => {
  await live();
  await openKeys();
  await key('Cmd');
  assert.equal(await page.getByRole('button', { name: 'Cmd' }).getAttribute('class'), 'once');
  assert.deepEqual(await keys(), []);
  await key('Tab');
  await key('Tab');
  assert.deepEqual(await keys(), [['down', CMD], ...tapOf(TAB), ['up', CMD], ...tapOf(TAB)]);

  await page.evaluate(() => { const b = document.querySelector('[aria-label=Cmd]'); b.click(); b.click(); });
  assert.equal(await page.getByRole('button', { name: 'Cmd' }).getAttribute('class'), 'on');
  await key('Tab');
  await key('Option');
  await key('Left');
  await key('Tab');
  assert.deepEqual(await keys(), [['down', CMD], ...tapOf(TAB), ['down', OPT], ...tapOf(LEFT), ['up', OPT], ...tapOf(TAB)]);
  await key('Cmd');
  assert.deepEqual(await keys(), [['up', CMD]]);

  await key('Shift');
  await sleep(450);
  await key('Shift');
  await key('Tab');
  assert.deepEqual(await keys(), tapOf(TAB));
});

test('a modifier also goes with a click', async () => {
  await live();
  await openKeys();
  await key('Cmd');
  await tap(await where(2000, 1000));
  assert.deepEqual((await events()).map(e => e.slice(0, 2)), [['down', CMD], ['mouse', 0], ['mouse', 1], ['mouse', 0], ['up', CMD]]);
});

test('the function page keeps the modifiers', async () => {
  await live();
  await openKeys();
  await key('Option');
  await key('Cmd');
  assert.equal(await page.getByRole('button', { name: 'F5' }).isVisible(), false);
  await key('Function keys');
  await key('F5');
  assert.deepEqual(await keys(), [['down', CMD], ['down', OPT], ...tapOf(0xffc2), ['up', OPT], ['up', CMD]]);
  assert.deepEqual(await sent(), ['⌘ ⌥ F5']);
  for (const [name, k] of [['F1', 0xffbe], ['F12', 0xffc9], ['Home', 0xff50], ['End', 0xff57], ['Page Up', 0xff55], ['Page Down', 0xff56], ['Forward Delete', 0xffff], ['Space', 32], ['Return', ENTER]]) {
    await key(name);
    assert.deepEqual(await keys(), tapOf(k), name);
  }
  assert.notEqual(await page.evaluate(() => document.activeElement.tagName), 'TEXTAREA');
  await key('Function keys');
  assert.equal(await page.evaluate(() => document.activeElement.tagName), 'TEXTAREA');
});

test('held modifiers are let go on leaving, hiding, closing and after a lost connection', async () => {
  await live();
  await openKeys();
  const hold = async () => {
    await page.evaluate(() => { for (const n of ['Cmd', 'Shift']) { const b = document.querySelector(`[aria-label=${n}]`); b.click(); b.click(); } });
    assert.deepEqual(await keys(), [['down', CMD], ['down', SHIFT]]);
  };
  const gone = async () => {
    assert.deepEqual((await keys()).sort(), [['up', SHIFT], ['up', CMD]]);
    assert.equal(await page.evaluate(() => document.querySelectorAll('.kr .on, .kr .once').length - document.querySelectorAll('.kr.ar .on').length), 0);
  };
  await hold();
  await page.evaluate(() => window.dispatchEvent(new Event('blur')));
  await gone();
  await hold();
  await page.evaluate(() => { Object.defineProperty(document, 'hidden', { value: true, configurable: true }); document.dispatchEvent(new Event('visibilitychange')); delete document.hidden; });
  await gone();
  await hold();
  await page.locator('#other').focus();
  await gone();
  await openKeys();
  await hold();
  await page.evaluate(() => window.shutKeys());
  await gone();
  await openKeys();
  await hold();
  mac.pipe.close(1001);
  await until('lost');
  await call('connect');
  await until('live');
  await sleep(2800);
  await gone();
  await openKeys();
  await hold();
  await call('close');
  assert.deepEqual((await keys()).sort(), [['up', SHIFT], ['up', CMD]]);
});

test('swapping trades Command and Option', async () => {
  await live();
  await call('setSwap', true);
  await call('press', '⌘ C');
  assert.deepEqual(await keys(), [['down', OPT], ...tapOf(code('c')), ['up', OPT]]);
  await call('setSwap', false);
  await call('press', '⌥ ←');
  assert.deepEqual(await keys(), [['down', OPT], ...tapOf(LEFT), ['up', OPT]]);
});

// ---- typing on the phone ----

const compose = (text, cursor = text.length) => touch.send('Input.imeSetComposition', { text, selectionStart: cursor, selectionEnd: cursor });
const commit = text => touch.send('Input.insertText', { text });

test('typed text arrives, whatever the script, and is never shown', async () => {
  await live();
  await openKeys();
  for (const text of ['Hello, World! "x" ~\\', 'blåbærsyltetøy på Ærø', 'আমার সোনার বাংলা', 'Ω≈ €']) {
    await commit(text);
    assert.deepEqual(await keys(), typed(text));
  }
  await commit('👍🏽');
  assert.deepEqual(await keys(), [0x0100d83d, 0x0100dc4d, 0x0100d83c, 0x0100dffd].flatMap(tapOf));
  await commit('e\u0301');
  assert.deepEqual(await keys(), tapOf(0xe9));
  await commit('one\ntwo');
  assert.deepEqual(await keys(), [...typed('one'), ...tapOf(ENTER), ...typed('two')]);
  assert.deepEqual(await sent(), []);
});

test('composing sends only what changed, and corrections take back the wrong part', async () => {
  await live();
  await openKeys();
  for (const part of ['t', 'te', 'teh']) await compose(part);
  assert.deepEqual(await keys(), typed('teh'));
  await commit('the ');
  assert.deepEqual(await keys(), [...tapOf(BACK), ...tapOf(BACK), ...typed('he ')]);
  await compose('swiping');
  await compose('swimming');
  assert.deepEqual(await keys(), [...typed('swiping'), ...Array(4).fill(tapOf(BACK)).flat(), ...typed('mming')]);
  await commit('swimming');
  assert.deepEqual(await keys(), []);
  // One sign at a time in Bangla, one whole emoji at a time elsewhere: as macOS deletes them.
  await compose('কি');
  await compose('কে');
  assert.deepEqual(await keys(), [...typed('কি'), ...tapOf(BACK), ...typed('ে')]);
  await commit('কে');
  await compose('👍🏽');
  await keys();
  await compose('👎');
  assert.deepEqual(await keys(), [BACK, 0x0100d83d, 0x0100dc4e].flatMap(tapOf));
});

test('backspace works with nothing typed, again and again', async () => {
  await live();
  await openKeys();
  for (let i = 0; i < 60; i++) await page.keyboard.press('Backspace');
  assert.deepEqual(await keys(), Array(60).fill(tapOf(BACK)).flat());
  await commit('ab');
  await page.keyboard.press('Backspace');
  await page.keyboard.press('Enter');
  assert.deepEqual(await keys(), [...typed('ab'), ...tapOf(BACK), ...tapOf(ENTER)]);
});

test('text typed before a click cannot be corrected into something else after it', async () => {
  await live();
  await openKeys();
  await commit('word');
  await tap(await where(2000, 1000));
  await keys();
  assert.equal(await page.evaluate(() => document.activeElement.value.trim()), '');
});

test('modifiers with letters from the phone keyboard', async () => {
  await live();
  await openKeys();
  await key('Cmd');
  await compose('c');
  await sleep(20);
  assert.deepEqual(await keys(), [['down', CMD], ...tapOf(code('c')), ['up', CMD]]);
  assert.deepEqual(await sent(), ['⌘ C']);
  await key('Shift');
  await commit('a');
  await sleep(20);
  await key('Option');
  await commit('x');
  await sleep(20);
  await key('Ctrl');
  await commit('a');
  assert.deepEqual(await keys(), [['down', SHIFT], ...typed('A'), ['up', SHIFT], ['down', OPT], ...typed('≈'), ['up', OPT], ['down', CTRL], ...typed('a'), ['up', CTRL]]);
  assert.deepEqual(await sent(), ['⌃ A']);
  await key('Option');
  await page.keyboard.press('Backspace');
  assert.deepEqual(await keys(), [['down', OPT], ...tapOf(BACK), ['up', OPT]]);
});

test('the field asks the phone for no corrections, suggestions or capitals', async () => {
  await openKeys();
  assert.deepEqual(await page.evaluate(() => ['autocomplete', 'autocorrect', 'autocapitalize', 'spellcheck'].map(n => document.activeElement.getAttribute(n))), ['off', 'off', 'off', 'false']);
});

// ---- hardware keyboards ----

for (const [name, agent] of [['Android', 'Mozilla/5.0 (Linux; Android 16) Chrome/140 Mobile'], ['iPhone', 'Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X)']]) {
  test(`a hardware keyboard on ${name}, with and without the key rows`, async () => {
    await context.close();
    await open(393, 852, agent);
    if (name === 'iPhone') await context.addInitScript(() => Object.defineProperty(navigator, 'platform', { get: () => 'iPhone' }));
    else await context.addInitScript(() => Object.defineProperty(navigator, 'platform', { get: () => 'Linux armv8l' }));
    await page.reload();
    await when(() => window.live);
    await live();
    for (const rows of [false, true]) {
      if (rows) await openKeys();
      await page.keyboard.press('Meta+c');
      assert.deepEqual(await keys(), [['down', CMD], ...tapOf(code('c')), ['up', CMD]]);
      await page.keyboard.press('Alt+ArrowLeft');
      assert.deepEqual(await keys(), [['down', OPT], ...tapOf(LEFT), ['up', OPT]]);
      await page.keyboard.press('Control+a');
      assert.deepEqual(await keys(), [['down', CTRL], ...tapOf(code('a')), ['up', CTRL]]);
      await page.keyboard.press('Shift+KeyA');
      assert.deepEqual(await keys(), [['down', SHIFT], ...tapOf(code('A')), ['up', SHIFT]]);
      await page.keyboard.type('hi');
      await page.keyboard.press('Tab');
      await page.keyboard.press('CapsLock');
      assert.deepEqual(await keys(), [...typed('hi'), ...tapOf(TAB)]);
      if (rows) assert.deepEqual(await sent(), []);
    }
    await page.keyboard.down('Meta');
    await page.locator('#other').focus();
    assert.deepEqual(await keys(), [['down', CMD], ['up', CMD]]);
  });
}

test('pictures to look at', { skip: !process.env.SHOTS }, async () => {
  await live();
  for (const [w, h] of [[320, 568], [393, 852], [844, 390]]) {
    await page.setViewportSize({ width: w, height: h });
    const shot = async name => { await sleep(200); await page.screenshot({ path: `${process.env.SHOTS}/${w}x${h}-${name}.png` }); };
    await call('setMonitors', DISPLAYS, 'all');
    await tap(await where(2000, 1000));
    await sleep(700);
    await shot('all');
    await call('setMonitors', DISPLAYS, 1);
    await tap(await where(5000, 1500));
    await sleep(700);
    await shot('one');
    await call('zoom', true);
    await openKeys();
    await page.evaluate(() => { const b = document.querySelector('[aria-label=Cmd]'); b.click(); b.click(); document.querySelector('[aria-label=Shift]').click(); });
    await shot('keys');
    await key('Function keys');
    await shot('fn');
    await page.evaluate(() => window.shutKeys());
    await call('zoom', false);
  }
});
