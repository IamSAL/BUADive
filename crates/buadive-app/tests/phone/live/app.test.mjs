// The whole interface with the live screen in it, used as a person would: mock.mjs answers the
// requests, fake-mac.mjs is the Mac's screen.
// Run: PLAYWRIGHT_CORE=/path/to/node_modules/playwright-core node --test --test-timeout=90000 app.test.mjs
// Set SHOTS to a folder to keep screenshots.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { after, afterEach, before, test } from 'node:test';
import { Mock, turn } from '../mock.mjs';
import { FakeMac } from './fake-mac.mjs';
import { FakeControl } from './fake-control.mjs';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE ?? 'playwright-core');
const ANDROID = 'Mozilla/5.0 (Linux; Android 16; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36';
const [CMD, SHIFT, ESC, TAB, F5] = [0xffeb, 0xffe1, 0xff1b, 0xff09, 0xffc2];
const TWO = [{ id: 1, main: true, x: 0, y: 0, w: 1440, h: 900 }, { id: 2, main: false, x: -1920, y: -360, w: 1920, h: 1080 }];
const sleep = ms => new Promise(r => setTimeout(r, ms));
const tapOf = k => [['down', k], ['up', k]];

let browser, context, page, touch, mac, mock, problems;

before(async () => {
  browser = await chromium.launch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true, args: ['--mute-audio', '--autoplay-policy=no-user-gesture-required', '--js-flags=--expose-gc'] });
});
after(() => browser.close());
afterEach(async () => { await context.close(); mac.fast?.stop(); mac.pipes.forEach(p => p.socket.destroy()); await mock.close(); assert.deepEqual(problems, []); });

/** Runs in the page first: a microphone that hums, a clipboard, and a note of what gave the text field its focus. */
function phone(land) {
  localStorage.setItem('dive.prefs', JSON.stringify({ setup: true, pad: false, land }));
  navigator.mediaDevices.getUserMedia = async () => { const c = new AudioContext(), o = c.createOscillator(), out = c.createMediaStreamDestination(); o.connect(out); o.start(); return out.stream; };
  Object.defineProperty(navigator, 'clipboard', { value: { readText: async () => 'from the phone' } });
  window.focused = [];
  const focus = HTMLTextAreaElement.prototype.focus;
  HTMLTextAreaElement.prototype.focus = function (o) { window.focused.push(window.event?.type); focus.call(this, o); };
}

async function open({ size: [width, height] = [393, 852], scale = 2, monitors = TWO, clock = false, fast = false, land = false, state = {} } = {}) {
  mac = new FakeMac(); mock = new Mock(); problems = [];
  if (fast) { mac.fast = new FakeControl(); monitors = mac.fast.monitors; }
  Object.assign(mock.state, state);
  mock.state.monitors = monitors;
  const others = mock.upgrade.bind(mock);
  mock.upgrade = (q, socket) => !['/api/vnc', '/api/control'].includes(q.url) ? others(q, socket) : mock.down || !mock.paired ? socket.destroy() : mac.upgrade(q, socket);
  const port = await mock.listen(18850);
  context = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: scale, hasTouch: true, isMobile: true, userAgent: ANDROID, serviceWorkers: 'block' });
  await context.addInitScript(phone, land);
  page = await context.newPage(); page.setDefaultTimeout(8000);
  if (clock) await page.clock.install();
  page.on('pageerror', e => problems.push(e.message));
  page.on('console', m => { if (m.type() === 'error' && !/Failed to load resource|WebSocket|ERR_|Connection closed|Disconnected|security/i.test(m.text())) problems.push(m.text()); });
  await page.goto(`http://127.0.0.1:${port}/`);
  touch = await context.newCDPSession(page);
  await see('Your calendar is open.');
}

const see = text => page.getByText(text).filter({ visible: true }).first().waitFor();
const button = name => page.getByRole('button', { name, exact: true });
const tap = name => button(name).tap();
const when = (check, arg) => page.waitForFunction(check, arg, { polling: 50 });
const until = async (check, what) => { for (let i = 0; i < 160; i++) { if (await check()) return; await sleep(50); } assert.fail('never happened: ' + what); };
const quiet = async () => { for (let seen = -1; seen !== mac.events.length;) { seen = mac.events.length; await sleep(150); } return mac.events.splice(0); };
const keys = async () => (await quiet()).filter(e => e[0] !== 'mouse');
const mouse = async () => (await quiet()).filter(e => e[0] === 'mouse').map(e => e.slice(1));
const point = (type, ...points) => touch.send('Input.dispatchTouchEvent', { type, touchPoints: points.map(([x, y], id) => ({ x, y, id })) });
const middle = async q => { const b = await page.locator(q).boundingBox(); return [b.x + b.width / 2, b.y + b.height / 2]; };
const hide = on => page.evaluate(on => { Object.defineProperty(document, 'hidden', { value: on, configurable: true }); document.dispatchEvent(new Event('visibilitychange')); }, on);
const size = (width, height) => page.setViewportSize({ width, height }).then(() => sleep(250));
const label = () => page.locator('[data-act=zoom]').textContent();
/** Where a pixel of the Mac is on the phone. */
const where = (x, y) => page.evaluate(([x, y]) => { const c = document.querySelector('.vnc-stage canvas'), r = c.getBoundingClientRect(); if (c.closest('.turned')) return [r.right - y * r.width / c.height, r.top + x * r.height / c.width, r.height / c.width]; return [r.left + x * r.width / c.width, r.top + y * r.height / c.height, r.width / c.width]; }, [x, y]);

async function signIn(password = mac.password) {
  await page.getByLabel('Name', { exact: true }).fill(mac.user);
  await page.getByLabel('Password').fill(password);
  await tap('Connect');
}
async function live(settle = true) {
  await tap('Control your Mac');
  await see('Sign in with the name');
  await signIn();
  await tapable();
  if (settle) { await sleep(2700); mac.events.length = 0; }
}
const tapable = () => page.locator('.dock [data-act=esc]').waitFor();
async function pinch(from, to) {
  const [x, y] = await middle('.view'), at = d => [[x - d, y], [x + d, y]];
  await point('touchStart', ...at(from));
  for (let i = 1; i <= 8; i++) await point('touchMove', ...at(from + (to - from) * i / 8));
  await point('touchEnd');
}

test('opens from the picture, refuses a wrong password, accepts the right one, forgets it on leaving', async () => {
  await open();
  await tap('Control your Mac');
  await see('Sign in with the name');
  assert.equal(await page.evaluate(() => document.activeElement.name), 'username');
  await signIn('wrong');
  await see("isn't right");
  assert.deepEqual(await page.evaluate(() => [document.activeElement.name, document.activeElement.value]), ['password', '']);
  assert.equal(await page.getByLabel('Name', { exact: true }).inputValue(), mac.user);
  await signIn();
  await tapable();
  assert.equal(await page.locator('.vnc').count(), 1);
  assert.equal(mac.watching(), 1);
  await tap('Back');
  await see('Your calendar is open.');
  await until(() => mac.watching() === 0, 'the Mac is no longer watched');
  assert.equal(await page.locator('.vnc, .vnc-input, body > canvas').count(), 0);
  await tap('Control your Mac');
  await see('Sign in with the name');
  assert.equal(await page.getByLabel('Name', { exact: true }).inputValue(), '');
  await page.goBack();
  await until(() => mac.watching() === 0, 'gone from the form too');
});

test('updates four times a second leave the form, the picture and the keys alone', async () => {
  await open();
  await tap('Control your Mac');
  await see('Sign in with the name');
  await page.getByLabel('Name', { exact: true }).fill('some');
  const canvas = () => page.evaluate(() => { window.kept ??= document.querySelector('.vnc-stage canvas'); return window.kept.isConnected; });
  const busy = n => mock.set({ running: true, activity: 'Acting', detail: 'Step ' + n });
  for (let i = 0; i < 6; i++) { busy(i); await sleep(100); }
  assert.deepEqual(await page.evaluate(() => [document.activeElement.name, document.activeElement.value]), ['username', 'some']);
  await signIn();
  await tapable();
  await canvas();
  await tap('Keys');
  await page.evaluate(() => { window.rows = document.querySelector('.keyrows'); });
  for (let i = 0; i < 6; i++) { busy(i); await sleep(100); }
  assert.ok(await canvas());
  assert.ok(await page.evaluate(() => window.rows.isConnected && document.activeElement.className === 'vnc-input'));
});

test('Screen Sharing off: 4001, then on again; and off after a drop leaves nothing behind', async () => {
  await open();
  mac.mode = 'off';
  await tap('Control your Mac');
  await see('Screen Sharing is off');
  mac.mode = 'on';
  await tap('Try again');
  await see('Sign in with the name');
  await signIn();
  await tapable();
  mock.set({ screen_sharing: false });
  mac.pipe.socket.destroy();
  await see('The live screen stopped');
  await tap('Reconnect');
  await see('Screen Sharing is off');
  assert.equal(await page.locator('.vnc').count(), 0);
  mock.set({ screen_sharing: true });
  await sleep(100);
  await tap('Try again');
  await see('Sign in with the name');
  assert.equal(await page.locator('.vnc').count(), 1);
});

test('drops and reconnects without asking again', async () => {
  await open();
  await live();
  await tap('Zoom');
  await tap('Fit');
  await tap('Zoom');
  mac.pipe.socket.destroy();
  await see('The live screen stopped');
  await tap('Reconnect');
  await tapable();
  assert.equal(mac.signIns, 2);
  assert.equal(await label(), 'Zoom');
  // The Mac went away for a while: once it answers again, so does its screen.
  mock.off();
  mac.pipe.socket.destroy();
  await see('The live screen stopped');
  await until(() => page.evaluate(() => document.querySelector('.lab').textContent === 'Reconnecting'), 'the page noticed');
  mock.on();
  await until(() => mac.signIns === 3, 'signed in again');
  await tapable();
});

test('monitors: only with more than one, each fills the view, clicks land on it', async () => {
  await open();
  await live();
  assert.equal(await button('Monitor 1').getAttribute('aria-pressed'), 'true');
  const right = async (x, y) => {
    const [px, py, scale] = await where(x, y);
    await point('touchStart', [px, py]); await point('touchEnd');
    const got = await mouse();
    assert.deepEqual(got.map(e => e[0]), [0, 1, 0]);
    assert.ok(Math.abs(got[1][1] - x) <= 1 + 1 / scale && Math.abs(got[1][2] - y) <= 1 + 1 / scale, `${got[1]} for ${x},${y}`);
    await sleep(520);
  };
  await right(5000, 1500);
  await tap('Monitor 2');
  await right(1000, 700);
  await tap('All monitors');
  await right(6000, 2000);
  mock.set({ monitors: [TWO[0]] });
  mac.size = [2880, 1800]; mac.displays = [[0, 0, 2880, 1800, 0x5b3a6b]]; mac.paint(true);
  await when(() => document.querySelector('.vnc-stage canvas').width === 2880);
  assert.equal(await page.locator('.seg').count(), 0);
  await right(2800, 1700);
});

test('the zoom button says what it will do, also after a pinch and a new monitor', async () => {
  await open();
  await live();
  assert.equal(await label(), 'Zoom');
  await tap('Zoom');
  assert.equal(await label(), 'Fit');
  await tap('Fit');
  await pinch(40, 120);
  assert.equal(await label(), 'Fit');
  const [,, scale] = await where(0, 0);
  await tap('Fit');
  assert.ok((await where(0, 0))[2] < scale);
  assert.equal(await label(), 'Zoom');
  await tap('Zoom');
  await pinch(150, 20);
  assert.equal(await label(), 'Zoom');
  await tap('Zoom');
  await tap('Monitor 2');
  assert.equal(await label(), 'Zoom');
  await tap('Zoom');
  mock.set({ monitors: TWO.map(m => ({ ...m, w: m.w + 1 })) });
  await sleep(200);
  const fits = await page.evaluate(() => { const v = document.querySelector('.view').getBoundingClientRect(), c = document.querySelector('.vnc-stage canvas').getBoundingClientRect(); return c.width * 3840 / 6720 <= v.width * 1.03; });
  assert.equal(await label(), fits ? 'Zoom' : 'Fit');
  assert.deepEqual(await quiet(), []);
});

test('Keys: the field gets focus inside the tap, combinations, shortcuts, the Fn page, letting go', async () => {
  await open();
  await live();
  await page.evaluate(() => { window.focused.length = 0; });
  await tap('Keys');
  assert.deepEqual(await page.evaluate(() => [window.focused[0], document.activeElement.className]), ['click', 'vnc-input']);
  await tap('Cmd');
  await tap('Tab');
  assert.deepEqual(await keys(), [['down', CMD], ...tapOf(TAB), ['up', CMD]]);
  await see('⌘ Tab');
  await tap('Copy');
  assert.deepEqual(await keys(), [['down', CMD], ...tapOf(99), ['up', CMD]]);
  await tap('Screenshot');
  assert.deepEqual(await keys(), [['down', SHIFT], ['down', CMD], ...tapOf(53), ['up', CMD], ['up', SHIFT]]);
  await tap('Function keys');
  await tap('F5');
  assert.deepEqual(await keys(), tapOf(F5));
  await tap('Function keys');
  assert.equal(await page.evaluate(() => document.activeElement.className), 'vnc-input');
  await page.evaluate(() => { const b = document.querySelector('[aria-label=Cmd]'); b.click(); b.click(); });
  assert.deepEqual(await keys(), [['down', CMD]]);
  await tap('Done');
  assert.deepEqual(await keys(), [['up', CMD]]);
  assert.equal(await page.locator('.keyrows').count(), 0);
  assert.notEqual(await page.evaluate(() => document.activeElement.className), 'vnc-input');
  await tap('Esc');
  assert.deepEqual(await keys(), tapOf(ESC));
  await tap('Keys');
  await page.evaluate(() => { const b = document.querySelector('[aria-label=Shift]'); b.click(); b.click(); });
  await keys();
  await page.goBack();
  await see('Your calendar is open.');
  assert.deepEqual(await keys(), [['up', SHIFT]]);
});

test('the phone keyboard opening and closing keeps the picture in view', async () => {
  await open();
  await live();
  await tap('Keys');
  await size(393, 520);
  const b = await page.locator('.vnc-stage canvas:not(.vnc-pointer)').boundingBox(), v = await page.locator('.view').boundingBox();
  assert.ok(v.height > 100, `the view is only ${v.height}`);
  assert.ok(b.y + b.height > v.y && b.y < v.y + v.height);
  await size(393, 852);
  await tap('Done');
  const w = await page.locator('.view').boundingBox(), [x] = await where(3840, 720), [x2] = await where(6720, 720);
  assert.ok(Math.abs(x2 - x - w.width) < 1.5);
});

test('clipboard, lock and the locked Mac', async () => {
  await open();
  await live();
  await tap('Clipboard');
  await page.getByText('Paste to Mac').tap();
  await see('Pasted on your Mac');
  assert.equal(mock.pasted, 'from the phone');
  await until(async () => await page.locator('dialog').count() === 0, 'the sheet is gone');
  assert.deepEqual(await quiet(), []);
  await tap('Lock Mac');
  await see('Mac locked. Tap Keys to type your password.');
  assert.equal(await button('Lock Mac').count(), 0);
  await tap('Keys');
  await touch.send('Input.insertText', { text: 'pw' });
  await page.keyboard.press('Enter');
  assert.deepEqual(await keys(), [112, 119, 0xff0d].flatMap(tapOf));
  assert.equal(await page.locator('.sent').count(), 0);
});

async function talk() {
  const p = await middle('.talk');
  await point('touchStart', p);
  await when(() => document.querySelector('.lab').textContent === 'Let go to send');
  await sleep(700);
  await point('touchEnd');
}

test('talking to Dive while the live screen is open', async () => {
  await open();
  await live();
  await talk();
  await see('Chrome is open.');
  assert.equal(await page.locator('.last').textContent(), 'Chrome is open.');
  assert.equal(mock.calls('take').length + mock.calls('/api/voice').length, 1);
  assert.equal(mac.watching(), 1);
  assert.deepEqual(await quiet(), []);
});

for (const [name, dimensions, withKeys] of [['upright', [393, 852], false], ['with the keys', [393, 852], true], ['sideways', [844, 390], false], ['sideways with the keys', [844, 390], true]]) {
  test(`an approval arriving on the live screen is seen: ${name}`, async () => {
    await open({ size: dimensions });
    await live();
    if (withKeys) await tap('Keys');
    mock.auto = false;
    mock.set({ running: true, activity: 'Waiting', approval: { id: 'q', action: 'Send the email', target: 'Mail', detail: '' }, thread: { id: 't1', turns: [...mock.state.thread.turns, turn('Send it')] } });
    await see('Dive needs your approval');
    await page.goBack();
    // Allow ignores taps until the question has been there long enough to read.
    await page.waitForTimeout(450);
    await tap('Allow');
    await see('The email is sent.');
  });
}

test('a page hidden for a minute stops watching the Mac and comes back by itself', async () => {
  await open({ clock: true });
  await live(false);
  await page.clock.runFor(2700);
  mac.events.length = 0;
  await hide(true);
  await page.clock.runFor(5000);
  await hide(false);
  assert.equal(mac.signIns, 1, 'a short look elsewhere changes nothing');
  await tap('Keys');
  await page.evaluate(() => { const b = document.querySelector('[aria-label=Cmd]'); b.click(); b.click(); });
  await keys();
  await hide(true);
  assert.deepEqual(await keys(), [['up', CMD]]);
  await page.clock.runFor(60_000);
  await until(() => mac.watching() === 0, 'no longer watched');
  await hide(false);
  await tapable();
  assert.equal(mac.signIns, 2);
});

test('a page that slept through the minute does not trust its old line', async () => {
  await open({ clock: true });
  await live(false);
  await hide(true);
  // A frozen page runs no timers, so only the clock has moved when it wakes.
  await page.evaluate(() => { const now = Date.now; Date.now = () => now() + 60_000; });
  await hide(false);
  await until(() => mac.signIns === 2, 'signed in again');
  await tapable();
  assert.equal(mac.watching(), 1);
});

test('a line that broke while the page was away comes back by itself, once', async () => {
  await open();
  await live(false);
  await hide(true);
  await hide(false);
  mac.pipe.socket.destroy();
  await until(() => mac.signIns === 2, 'signed in again');
  await tapable();
  mac.pipe.socket.destroy();
  await see('The live screen stopped');
});

test('three monitors, a running task and a narrow phone still fit in the bar', async () => {
  await open({ size: [320, 568], monitors: [...TWO, { id: 3, main: false, x: 1440, y: 0, w: 1920, h: 1080 }] });
  await live(false);
  mock.set({ running: true, activity: 'Acting' });
  await button('Stop').waitFor();
  const { x, width } = await button('Lock Mac').boundingBox();
  assert.ok(x + width <= 320, `the lock ends at ${x + width}`);
});

test('leaving and coming back ten times leaves nothing behind', { timeout: 200_000 }, async () => {
  await open();
  const cdp = await context.newCDPSession(page); await cdp.send('Performance.enable');
  const weigh = async () => {
    await cdp.send('HeapProfiler.collectGarbage'); await sleep(300); await cdp.send('HeapProfiler.collectGarbage');
    const { metrics } = await cdp.send('Performance.getMetrics'), of = n => metrics.find(m => m.name === n).value;
    return { heap: of('JSHeapUsedSize') / 1e6, listeners: of('JSEventListeners'), nodes: of('Nodes'), canvases: (await cdp.send('Runtime.evaluate', { expression: 'HTMLCanvasElement.prototype' }).then(({ result }) => cdp.send('Runtime.queryObjects', { prototypeObjectId: result.objectId })).then(({ objects }) => cdp.send('Runtime.callFunctionOn', { objectId: objects.objectId, functionDeclaration: 'function () { return this.reduce((n, c) => n + c.width * c.height, 0) / 1e6; }' }))).result.value };
  };
  const round = async () => { await live(false); await tap('Keys'); await tap('Done'); await tap('Back'); await see('Your calendar is open.'); };
  await round(); await round();
  const before = await weigh();
  for (let i = 0; i < 10; i++) await round();
  const now = await weigh();
  console.log('memory', JSON.stringify({ before, now }));
  assert.equal(mac.watching(), 0);
  assert.ok(now.heap - before.heap < 3, 'heap');
  assert.ok(now.listeners - before.listeners < 15, 'listeners');
  assert.ok(now.canvases - before.canvases < 1, 'megapixels of canvas');
});

for (const [scale, land] of [[2], [2.6], [3], [2.6, true]]) test(`clicks are exact at ${scale} pixels to the point, also with the page zoomed${land ? ', in landscape' : ''}`, async () => {
  await open({ scale, land });
  await live();
  assert.equal(await page.locator('.turned').count(), +!!land);
  for (const zoomed of [1, 1.7]) {
    await touch.send('Emulation.setPageScaleFactor', { pageScaleFactor: zoomed });
    await sleep(200);
    const [x, y, s] = await where(4500, 1000);
    await point('touchStart', [x, y]); await point('touchEnd');
    const got = await mouse();
    assert.deepEqual(got.map(e => e[0]), [0, 1, 0]);
    assert.ok(Math.abs(got[1][1] - 4500) <= 1 + 1 / s && Math.abs(got[1][2] - 1000) <= 1 + 1 / s, `${got[1]} at ${zoomed}`);
    await sleep(520);
  }
});

test('nothing stays pressed when the page hides or the live screen is left mid-drag', async () => {
  await open();
  await live();
  const [x, y] = await where(5000, 1500);
  await point('touchStart', [x, y]); await sleep(550); await point('touchMove', [x + 20, y]);
  await hide(true);
  assert.equal((await mouse()).at(-1)[0], 0);
  await point('touchMove', [x + 40, y]); await point('touchEnd');
  assert.deepEqual(await quiet(), []);
  await hide(false);
  await point('touchStart', [x, y]); await sleep(550);
  await page.goBack();
  await see('Your calendar is open.');
  assert.equal((await mouse()).at(-1)[0], 0);
  await point('touchEnd');
});

test('turning the phone keeps the live screen, its zoom and its keys', async () => {
  await open();
  await live();
  await tap('Zoom');
  await size(844, 390);
  assert.equal(await label(), 'Fit');
  await tap('Keys');
  await size(393, 852);
  assert.equal(await page.locator('.keyrows').count(), 1);
  await tap('Done');
  const zoomed = await label();
  const fits = (await where(6720, 0))[0] - (await where(3840, 0))[0] <= 394;
  assert.equal(zoomed, fits ? 'Zoom' : 'Fit');
});

test('the fast picture: signs in once, on this phone', async () => {
  await open({ fast: true, state: { control: false } });
  await tap('Control your Mac');
  await see('This phone only needs it once.');
  await see("Dive doesn't save your name or password.");
  await signIn();
  await page.locator('.vnc-video').waitFor();
  await tapable();
  mock.set({ control: true });
  assert.equal(await page.evaluate(() => Object.values(localStorage).join().includes('someone') || document.body.innerHTML.includes('someone')), false);
  await tap('Back'); await see('Your calendar is open.');
  await tap('Control your Mac'); await page.locator('.vnc-video').waitFor(); await tapable();
  assert.equal(mac.signIns, 1);
  await tap('Space');
  await until(() => mac.fast.events.some(e => e.k === 'Space'), 'Space');
  await tap('Back'); await tap('Settings'); await see('Text box');
  assert.equal(await page.getByRole('switch', { name: /Swap/ }).count(), 0);
});

test('the fast picture needs no Screen Sharing until the Mac is locked', async () => {
  await open({ fast: true, state: { control: true, screen_sharing: false } });
  await tap('Control your Mac'); await tapable();
  mac.mode = 'off'; mac.fast.refuse = 4004; mac.fast.close(4004); mock.set({ locked: true });
  await see('Screen Sharing is off');
  mac.mode = 'on'; mock.set({ screen_sharing: true });
  await tap('Try again');
  await see('Your Mac is locked. Sign in');
  await signIn(); await tapable();
  await see('Mac locked. Tap Keys to type your password.');
  await tap('Keys');
  mac.fast.refuse = null; mock.set({ locked: false });
  await page.locator('.vnc-video').waitFor();
  assert.equal(await page.locator('.keyrows').count(), 1);
  assert.equal(mac.watching(), 0);
});

test('a program that Windows keeps from Dive is said so', async () => {
  await open({ fast: true, state: { control: true } });
  await tap('Control your Mac'); await tapable();
  mac.fast.refused();
  await see('because it runs as administrator');
});

test('every reason not to show the Mac says what to do', async () => {
  await open({ fast: true, state: { control: true } });
  await tap('Control your Mac'); await tapable();
  for (const [code, title, text] of [[4005, "Dive can't see your screen", /Audio Recording and turn on BUA Dive/], [4006, "Dive can't use your mouse and keyboard", /Accessibility and turn on BUA Dive/], [4002, 'Control is open somewhere else', /opened again/]]) {
    mac.fast.refuse = code; mac.fast.close(code);
    await see(title); await page.getByText(text).waitFor();
    mac.fast.refuse = null;
    await tap(code === 4002 ? 'Use it here' : 'Try again'); await tapable();
  }
  mac.fast.refuse = 4005; mac.fast.close(4005);
  await tap('Use Screen Sharing for now');
  await see('Sign in with the name'); await signIn(); await tapable();
  assert.equal(await page.locator('.vnc-video').count(), 0);
});

const PC = { system: 'windows', screen_sharing: false };
test('a PC: Control is switched on there, and then opens by itself or when asked', async () => {
  await open({ fast: true, state: { ...PC, control: false } });
  mac.fast.refuse = 4003;
  await tap('Control your PC');
  await see('Control is off for this phone');
  await see('Turn on Control for this phone in Dive on your PC, under Settings, Phone.');
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/pc-not-allowed.png` });
  await tap('Try again'); await see('Control is off for this phone');
  mac.fast.refuse = null; mock.set({ control: true });
  await tapable(); await page.locator('.vnc-video').waitFor();
  // The phone can ask before it has heard of the switch.
  mock.state.control = false; mac.fast.refuse = 4003; mac.fast.close(4003);
  await see('Control is off for this phone');
  mac.fast.refuse = null; await tap('Try again'); await tapable();
  assert.equal(mac.pipes.length, 0, 'never asks for Screen Sharing');
});

test('a PC: locked says to unlock it there, and the picture comes back by itself', async () => {
  await open({ fast: true, state: { ...PC, control: true } });
  await tap('Control your PC'); await tapable();
  await tap('Lock PC');
  mac.fast.refuse = 4004; mac.fast.close(4004);
  await see('Your PC is locked'); await see('Unlock it there, or answer Windows');
  assert.equal(await page.locator('.form').count(), 0);
  await tap('Try again'); await see('Your PC is locked');
  mac.fast.refuse = null; mock.set({ locked: false });
  await tapable(); await page.locator('.vnc-video').waitFor();
  assert.equal(mac.pipes.length, 0);
});

test('a PC: each other reason is told, without a slower way', async () => {
  await open({ fast: true, state: { ...PC, control: true } });
  await tap('Control your PC'); await tapable();
  for (const [code, title] of [[4005, "Dive can't see your screen"], [4006, "Dive can't use your mouse and keyboard"], [4002, 'Control is open somewhere else']]) {
    mac.fast.refuse = code; mac.fast.close(code);
    await see(title);
    assert.doesNotMatch(await page.locator('.view').innerText(), /Mac|Screen Sharing|System Settings/);
    mac.fast.refuse = null;
    await tap(code === 4002 ? 'Use it here' : 'Try again'); await tapable();
  }
  mac.fast.why = 'Check that a monitor is connected and switched on.'; mac.fast.refuse = 1011; mac.fast.close(1011);
  await see("Your PC can't show its screen"); await see(mac.fast.why);
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/pc-no-picture.png` });
  mac.fast.refuse = null; await tap('Try again'); await tapable();
  await tap('Back'); await see('Your calendar is open.');
  await page.evaluate(() => { window.configure = VideoDecoder.prototype.configure; VideoDecoder.prototype.configure = function () { throw new DOMException('no', 'NotSupportedError'); }; });
  await tap('Control your PC');
  await see("This phone can't show the live screen"); await see("couldn't play fast video (no)");
  await page.evaluate(() => { VideoDecoder.prototype.configure = window.configure; });
  await tap('Try again'); await tapable();
  assert.equal(mac.pipes.length, 0);
});

test('trackpad or Touch: says how, and this phone remembers', async () => {
  await open({ fast: true, state: { control: true } });
  await tap('Control your Mac'); await tapable();
  assert.equal(await button('Touch').getAttribute('aria-pressed'), 'true');
  await tap('Trackpad');
  await see('Slide to move, 2-finger tap to right-click');
  await tap('Back'); await see('Your calendar is open.'); await tap('Control your Mac'); await tapable();
  assert.equal(await button('Trackpad').getAttribute('aria-pressed'), 'true');
  mac.fast.events.length = 0;
  await point('touchStart', [60, 200]); await sleep(40); await point('touchEnd');
  await until(() => mac.fast.events.some(e => e.t === 'up'), 'a click');
  const { x, y } = mac.fast.events.find(e => e.t === 'down');
  assert.deepEqual([x, y], [756, 491], 'where the cursor is, not the finger');
});

for (const [w, h] of [[320, 568], [393, 852], [844, 390], [768, 1024]]) for (const device of ['Mac', 'PC']) test(`the tools and keys of a ${device} fit ${w}x${h}`, async () => {
  await open({ size: [w, h], fast: true, state: { ...device === 'PC' && PC, control: true } });
  await tap('Control your ' + device); await tapable();
  const check = async (q, least) => {
    const boxes = await page.locator(q).evaluateAll(all => all.filter(b => b.offsetWidth).map(b => { const r = b.getBoundingClientRect(), t = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2); return { name: b.ariaLabel ?? b.textContent, x: r.x, y: r.y, r: r.right, b: r.bottom, mine: b.contains(t) }; }));
    assert.ok(boxes.length > 5);
    for (const b of boxes) assert.ok(b.x >= 0 && b.r <= w && b.b <= h && b.mine && b.r - b.x >= least && b.b - b.y >= 34, JSON.stringify(b));
  };
  await check('.dock button', 35);
  await tap('Keys');
  await check('.kr:not(.sc) button', 32);
  assert.deepEqual(await page.locator('.kr button').evaluateAll(all => all.filter(b => b.scrollWidth > b.clientWidth).map(b => b.textContent)), []);
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/keys-${device}-${w}x${h}.png` });
});

test('no class is styled by both style sheets', async () => {
  await open();
  const both = await page.evaluate(async () => {
    const own = async f => { const sheet = new CSSStyleSheet(); await sheet.replace(await (await fetch('/assets/' + f)).text()); const names = new Set(), walk = rules => { for (const r of rules) { if (r.selectorText && !r.selectorText.includes(':has')) for (const one of r.selectorText.split(',')) { const m = one.trim().split(/[\s>]+/).at(-1).match(/\.[\w-]+/g); m?.forEach(n => names.add(n)); } if (r.cssRules) walk(r.cssRules); } }; walk(sheet.cssRules); return names; };
    const a = await own('app.css'), b = await own('live.css'); return [...b].filter(n => a.has(n));
  });
  // `.kb` is the open keyboard in one and the Fn page's `.kb.more` in the other.
  assert.deepEqual(both.filter(n => n !== '.kb'), []);
});

test('pictures to look at', { skip: !process.env.SHOTS, timeout: 200_000 }, async () => {
  for (const [w, h] of [[320, 568], [393, 852], [844, 390]]) {
    await context?.close(); await mock?.close();
    await open({ size: [w, h] });
    const shot = async name => { await sleep(350); await page.screenshot({ path: `${process.env.SHOTS}/app-${w}x${h}-${name}.png` }); };
    await tap('Control your Mac'); await see('Sign in with the name'); await signIn('wrong'); await see("isn't right"); await shot('signin');
    await signIn(); await tapable(); await shot('live');
    await tap('All monitors'); await tap('Esc'); await shot('all');
    await tap('Monitor 1'); await tap('Zoom'); await shot('zoom');
    mock.auto = false;
    mock.set({ running: true, activity: 'Waiting', approval: { id: 'q', action: 'Send the email', target: 'Mail', detail: '' } }); await see('Dive needs your approval'); await shot('approval');
    await tap('Keys'); await shot('approval-keys');
    mock.set({ running: false, activity: 'Ready', approval: null });
    await page.evaluate(() => { const b = document.querySelector('[aria-label=Cmd]'); b.click(); b.click(); document.querySelector('[aria-label=Shift]').click(); }); await shot('keys');
    await tap('Function keys'); await shot('fn');
    await tap('Function keys'); await size(w, h - (h > w ? 260 : 170)); await shot('typing'); await size(w, h);
    await tap('Done'); await tap('Clipboard'); await shot('clipboard'); await page.keyboard.press('Escape');
    await tap('Lock Mac'); await shot('locked');
    const p = await middle('.talk'); await point('touchStart', p); await sleep(700); await shot('talking'); await point('touchCancel'); await sleep(300);
    mac.pipe.socket.destroy(); await see('The live screen stopped'); await shot('lost');
    mock.state.locked = false; mac.mode = 'off'; await tap('Reconnect'); await see('Screen Sharing is off'); await shot('off');
  }
});

test('Control hops from a Mac to a PC, and nothing typed goes to the one before', async () => {
  await open({ fast: true, state: { control: true } });
  const other = new Mock(), office = new FakeMac(), rest = other.upgrade.bind(other);
  office.fast = new FakeControl(); other.phone.mac = 'Office PC'; other.state.control = true; Object.assign(other.state, PC); other.state.monitors = office.fast.monitors;
  other.upgrade = (q, socket) => ['/api/vnc', '/api/control'].includes(q.url) ? office.upgrade(q, socket) : rest(q, socket);
  await other.listen(18880); other.knows(mock);
  try {
    await context.addCookies([{ name: 'dive', value: '1', domain: '127.0.0.1', path: '/', httpOnly: true, sameSite: 'Strict' }]);
    await context.addInitScript(all => localStorage.setItem('dive.computers', JSON.stringify(all)), [{ base: mock.base, name: 'Mac mini' }, { base: other.base, name: 'Office PC' }]);
    await page.reload(); await tap('Control Mac mini'); await page.locator('.vnc-video').waitFor(); await tapable();
    await tap('Space'); await until(() => mac.fast.events.some(e => e.k === 'Space'), 'Space on the first');
    await page.locator('.whoami').tap(); await page.locator('.sheet .pc').filter({ hasText: 'Office PC' }).tap();
    await page.locator('.whoami', { hasText: 'Office PC' }).waitFor(); await page.locator('.vnc-video').waitFor(); await tapable();
    const before = mac.fast.events.length; await tap('Esc'); await until(() => office.fast.events.some(e => e.k === 'Esc'), 'Esc on the second');
    assert.ok(!office.fast.events.some(e => e.k === 'Space')); assert.ok(!mac.fast.events.slice(before).some(e => e.k === 'Esc'));
    await tap('Keys'); await button('Ctrl').waitFor(); assert.equal(await page.getByText('⌘').count(), 0, 'the keys of a PC'); await tap('Done');
    assert.equal(await page.locator('.vnc').count(), 1); assert.equal(await page.locator('.lab').textContent(), 'Talk to Office PC');
    await tap('Lock Office PC'); await until(() => other.state.locked, 'locked'); assert.equal(mock.state.locked, false);
    await tap('Back'); await page.locator('.home2 .whoami', { hasText: 'Office PC' }).waitFor(); await see('Office PC is locked. Unlock it there');
  } finally { office.fast.stop(); office.pipes.forEach(p => p.socket.destroy()); await other.close(); }
});
