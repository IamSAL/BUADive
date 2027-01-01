import RFB from './novnc/core/rfb.js';
import { socket as line } from './net.js';
import { Keys } from './keys.js';
import { Fast, plays } from './fast.js';
import { Fingers, LEFT, RIGHT, far } from './fingers.js';
import { Trackpad } from './trackpad.js';
import { device, windows } from './system.js';
import { ios } from './ui.js';

const SHARING_OFF = 4001;
const ANSWER_WITHIN = 20_000;
/// macOS throws away input for about two seconds after a sign-in.
const DEAF_FOR = 2600;
/// How long the Mac stays watched while the page is hidden.
const UNSEEN_FOR = 30_000;
const WAKING = 5000;

const SCROLL_STEP = 24;
const UP = 8, DOWN = 16, WEST = 32, EAST = 64;
const BUTTON = { [LEFT]: 'left', [RIGHT]: 'right' };
const DOUBLE_CLICK = 500, SAME_SPOT = 4;
/// Milliseconds between two moves: more than this many a second only fill the line.
const PACE = 11;
/// Sizes to ask the Mac's picture in, by its longest side in pixels.
const DETAIL = [1280, 1920, 2560];
const SHARPEN_AFTER = 400;
/// How long a broken line stays a small note on the last picture.
const PATIENT = 15_000;
const ARROW = '<svg viewBox="0 0 14 20" aria-hidden="true"><path d="M1 1v15.2l3.700-3.500 2.400 5.600 2.700-1.200-2.400-5.400H12.500z"/></svg>';

const clamp = (v, low, high) => Math.max(low, Math.min(high, v));

export class LiveScreen {
  constructor(view, { onstatus, onsent, onzoom, onrefused, name }) {
    this.name = name;
    this.onstatus = onstatus;
    this.onrefused = onrefused;
    this.onzoom = onzoom;
    this.host = document.createElement('div');
    this.host.className = 'vnc';
    this.host.tabIndex = -1;
    this.host.setAttribute('aria-label', `${name ?? `Your ${device}`}'s screen`);
    this.stage = document.createElement('div');
    this.stage.className = 'vnc-stage';
    this.pointer = document.createElement('canvas');
    this.pointer.className = 'vnc-pointer';
    this.arrow = document.createElement('div');
    this.arrow.className = 'vnc-arrow';
    this.arrow.innerHTML = ARROW;
    this.host.append(this.stage, this.arrow);
    view.prepend(this.host);

    this.monitors = [];
    this.choice = 'all';
    this.size = { w: 0, h: 0 };
    this.at = { x: 0, y: 0, scale: 1 };
    this.fit = 1;
    this.near = false;
    this.mouse = { x: 0, y: 0 };
    this.box = { w: 0, h: 0 };
    this.region = { x: 0, y: 0, w: 0, h: 0 };
    this.waiting = [];
    this.owed = new Set();

    this.control = this.locked = false;
    this.unit = 1;
    this.wheel = { x: 0, y: 0 };

    this.keys = new Keys(this.host, { send: (key, down) => this.key(key, down), write: text => this.write(text), sent: onsent, name });
    this.fingers = new Fingers(this);
    this.host.addEventListener('pointerdown', e => {
      if (this.state !== 'live' || (e.pointerType === 'mouse' && e.button)) return;
      this.host.setPointerCapture(e.pointerId);
      this.fingers.touch(e, this.point(e));
    });
    this.host.addEventListener('pointermove', e => this.fingers.moved(e, this.point(e)));
    this.host.addEventListener('pointerup', e => this.fingers.lifted(e));
    this.host.addEventListener('pointercancel', e => this.fingers.lifted(e, true));
    // Keeps focus, and with it the phone's keyboard, where it is.
    this.host.addEventListener('mousedown', e => e.preventDefault());
    this.host.addEventListener('contextmenu', e => e.preventDefault());

    this.watch = new ResizeObserver(() => this.resized());
    this.watch.observe(this.host);
    this.turned = () => document.hidden ? this.unseen() : this.seen();
    document.addEventListener('visibilitychange', this.turned);
  }

  // ---- the connection ----

  /// The fast picture when this phone and the Mac can, Screen Sharing otherwise or when `plain`. A PC has only
  /// the fast one, so it is always asked: who may control it can have changed a moment ago.
  connect(plain = false) {
    this.drop();
    this.left = null;
    this.plain = plain;
    if (windows) this.unable = null;
    this.status('connecting');
    if (this.swift(windows)) this.speed(); else this.share();
  }

  swift(ask) { return (ask || this.control && !this.locked) && !this.plain && !this.unable && plays(); }

  /// What the Mac says about this phone and its lock. Only news counts: the fast line can know better.
  setControl(control, locked) {
    if (this.told === `${control} ${locked}`) return;
    this.told = `${control} ${locked}`;
    Object.assign(this, { control, locked });
    if (this.state && !this.fast && !['elsewhere', 'no-recording', 'no-access'].includes(this.state) && this.swift()) windows ? this.connect() : this.speed();
  }

  // ---- the fast picture ----

  speed() {
    clearTimeout(this.patience);
    const fast = this.fast = new Fast({
      // Both at once would share the phone's connection. A picture that is already on show stays until the new one is.
      video: () => { if (this.rfb && this.state === 'connecting') this.unshare(); },
      shown: video => this.shows(video),
      cursor: at => this.nudged(at),
      refused: () => this.onrefused(),
      // The Mac let go of every key when the line broke, and these are still held here.
      opened: () => { if (this.video) for (const { keysym } of this.keys.down.values()) this.fast.input({ t: 'key', k: keysym, down: true }); },
      waiting: () => this.waits(),
      closed: (code, said) => this.slow(code, said),
    });
    fast.holding = () => !!this.pressed || this.keys.down.size > 0;
    this.ask();
    fast.open();
    if (this.state === 'connecting') this.expect();
  }

  expect() {
    clearTimeout(this.patience);
    this.patience = setTimeout(() => this.status('lost'), PATIENT);
  }

  waits() {
    if (this.rfb?._rfbConnectionState === 'connected') return this.state === 'connecting' && this.ready();
    if (this.state !== 'live' || this.weak) return;
    this.letGo();
    this.expect();
    this.status('live', { weak: this.weak = true });
  }

  shows(video) {
    if (this.video !== video) this.reframe(video);
    clearTimeout(this.patience);
    if (this.state === 'live' && !this.weak) return;
    if (this.weak) this.guess = true;
    this.weak = false;
    this.status('live');
  }

  /// Keeps the same part of the Mac in the same place, unless another display is shown.
  reframe(video) {
    const { region: r, mouse, video: old } = this, same = r.w && (old ? old.monitor === video.monitor : this.rfb);
    const part = p => ({ x: (p.x - r.x) / r.w, y: (p.y - r.y) / r.h });
    const kept = same && { near: this.at.scale / this.fit, spot: part(this.middle()), mouse: part(mouse) };
    if (!old) {
      this.letGo();
      this.unshare();
      this.keys.setNamed(true);
      this.login = null;
      this.stage.append(this.fast.canvas);
    }
    this.video = video;
    this.unit = 1;
    this.size = { w: video.pw, h: video.ph };
    this.stage.style.width = this.size.w + 'px';
    this.stage.style.height = this.size.h + 'px';
    const whole = p => ({ x: p.x * video.pw, y: p.y * video.ph });
    this.mouse = this.mac && this.here(this.mac);
    this.guess = !this.mouse;
    this.mouse ??= whole(kept?.mouse ?? { x: .5, y: .5 });
    this.laidOut(() => kept?.near > 1.01 ? this.place(clamp(this.fit * kept.near, this.fit, this.closest()), whole(kept.spot), this.centre()) : this.place(this.fit));
  }

  /// The Mac's cursor moved for another reason. A finger that is moving it now wins.
  nudged(at) {
    if (this.pressed || performance.now() - this.moved < 250) return;
    this.mac = at;
    const p = this.video && this.here(at);
    if (!p) return;
    this.mouse = p;
    this.guess = false;
    this.showPointer();
  }

  /// A place on the Mac's desktop in the picture, or null when it is outside.
  here(at) {
    const p = { x: at.x - this.video.x, y: at.y - this.video.y };
    return far(p, this.within(p)) > 1 ? null : p;
  }

  slow(code, said) {
    const { fast } = this;
    this.letGo();
    this.fast = this.video = null;
    this.weak = false;
    fast.canvas.remove();
    this.keys.setNamed(false);
    const end = { 4002: 'elsewhere', 4005: 'no-recording', 4006: 'no-access' }[code];
    if (end) {
      this.drop();
      return this.status(end);
    }
    if (code === 4003) this.control = false;
    if (code === 4004) this.locked = true;
    if (code === 'unable') this.unable = said || 'no reason given';
    if (windows) return this.barred(code, said);
    if (this.rfb?._rfbConnectionState === 'connected') return this.state === 'connecting' && this.ready();
    if (!this.rfb) this.share();
  }

  /// Asks for the picture no larger than this phone can show it.
  ask() {
    clearTimeout(this.sharpen);
    if (!this.fast) return;
    const one = this.video ?? this.monitors.find(m => m.id === this.choice), w = one?.pw ?? one?.w ?? 1, h = one?.ph ?? one?.h ?? 1;
    const scale = this.video ? this.at.scale : Math.min(this.host.clientWidth / w, this.host.clientHeight / h);
    const need = Math.max(w, h) * scale * devicePixelRatio, now = this.fast.wanted?.max ?? 0;
    const max = one ? DETAIL.find(d => d >= need * .85) ?? DETAIL.at(-1) : DETAIL[1];
    this.fast.want(this.choice, this.zoomed() ? Math.max(max, now) : max);
  }

  /// A PC that doesn't show its screen has no second way, so this says why.
  barred(code, said) {
    this.drop();
    const kind = { 1011: 'no-picture', 4003: 'not-allowed', 4004: 'locked' }[code] ?? 'unplayable';
    this.status(kind, { why: kind === 'unplayable' ? this.why() : said });
  }

  // ---- Screen Sharing ----

  share() {
    if (windows) return this.barred();
    const socket = line('/api/vnc');
    const rfb = this.rfb = new RFB(this.stage, socket, { credentials: { ...this.login } });
    this.asked = !!this.login;
    if (this.state !== 'connecting') this.status('connecting');
    this.hurry();

    rfb._cursor.detach();
    rfb._cursor = this.cursor();
    this.canvas = this.stage.querySelector('canvas:not(.vnc-pointer)');
    new MutationObserver(() => this.measured()).observe(this.canvas, { attributeFilter: ['width', 'height'] });

    // noVNC asks again whenever more of the Mac's greeting arrives.
    rfb.addEventListener('credentialsrequired', () => {
      if (rfb !== this.rfb || this.state === 'signin') return;
      clearTimeout(this.patience);
      this.status('signin', this.locked && { locked: true });
    });
    rfb.addEventListener('connect', () => {
      if (rfb !== this.rfb) return;
      clearTimeout(this.patience);
      this.deaf = setTimeout(() => {
        this.deaf = null;
        for (const keysym of this.owed) rfb.sendKey(keysym, null, false);
        this.owed.clear();
        for (const act of this.waiting.splice(0)) act(rfb);
      }, DEAF_FOR);
      this.measured();
      // The Mac has just learned that this phone may control it, and says so a moment later.
      this.control = true;
      if (!this.swift()) return this.ready();
      // That news can also have come first.
      if (this.fast) this.expect(); else this.speed();
    });
    // The Mac refuses a sign-in without giving the reason that noVNC then waits for.
    socket.addEventListener('message', () => {
      if (rfb === this.rfb && this.asked && rfb._rfbInitState === 'SecurityReason') this.refused();
    });
    rfb.addEventListener('securityfailure', () => {
      if (rfb === this.rfb && this.asked) this.refused();
    });
    socket.addEventListener('close', e => {
      if (rfb !== this.rfb) return;
      const idle = this.state === 'signin';
      this.drop();
      if (e.code === SHARING_OFF) this.status('sharing-off');
      // Phones break connections while the page is away and only say so once it is back.
      else if (!idle && this.login && Date.now() - this.woke < WAKING) { this.woke = 0; this.connect(this.plain); }
      // The form can stay open longer than the Mac waits. Signing in then connects again.
      else if (!idle) this.status('lost');
    });
    // noVNC can also give up by itself, on data it does not understand.
    rfb.addEventListener('disconnect', e => {
      if (rfb === this.rfb && !e.detail.clean && socket.readyState === WebSocket.CLOSING) {
        this.drop();
        this.status('lost');
      }
    });
  }

  /// Why this is Screen Sharing's slower picture.
  why() {
    if (this.locked && !windows) return '';
    if (!plays() && windows && ios) return "This phone can't play fast video. Update iOS.";
    if (!plays()) return "This phone's browser can't play fast video. Update Chrome and Android System WebView.";
    if (this.unable) return `This phone couldn't play fast video (${this.unable}).`;
    return this.plain ? 'You chose Screen Sharing.' : `${this.name ?? 'Your Mac'} hasn't allowed fast video for this phone yet.`;
  }

  ready() {
    clearTimeout(this.patience);
    this.status('live', { why: this.why() });
    if (document.activeElement === document.body) this.keys.focus();
  }

  signIn(name, password) {
    this.login = { username: name, password };
    if (!this.rfb || this.state !== 'signin') return this.connect(this.plain);
    this.asked = true;
    this.status('connecting');
    this.hurry();
    this.rfb.sendCredentials({ ...this.login });
  }

  close() {
    this.login = null;
    this.keys.destroy();
    this.drop();
    this.watch.disconnect();
    clearTimeout(this.rest);
    clearTimeout(this.sharpen);
    cancelAnimationFrame(this.frame);
    document.removeEventListener('visibilitychange', this.turned);
    this.host.remove();
  }

  unseen() {
    this.letGo();
    this.fast?.rest();
    this.left = Date.now();
    this.rest = setTimeout(() => this.leave(), UNSEEN_FOR);
  }

  leave() {
    if (this.video) return this.fast.sleep();
    this.left = null;
    const open = this.state === 'live' || this.state === 'connecting';
    this.drop();
    if (open) this.status('lost');
  }

  /// A page that slept ran no timer, and its connection can look open and be dead.
  seen() {
    clearTimeout(this.rest);
    this.woke = Date.now();
    this.fast?.go(!!this.left && Date.now() - this.left >= UNSEEN_FOR);
    if (this.video) return;
    if (!this.left || Date.now() - this.left < UNSEEN_FOR) return;
    const open = this.state === 'live' || this.state === 'connecting';
    if (open) this.connect(this.plain); else this.leave();
  }

  /// Makes a fast line that may be dead again, under the last picture. False when there is none.
  retry() {
    if (!this.video) return false;
    this.fast.go(true);
    return true;
  }

  refused() {
    this.login = null;
    this.drop();
    this.status('signin', { wrong: true });
  }

  status(kind, more) {
    this.state = kind;
    this.onstatus({ kind, ...more });
  }

  hurry() {
    clearTimeout(this.patience);
    this.patience = setTimeout(() => { this.drop(); this.status('lost'); }, ANSWER_WITHIN);
  }

  drop() {
    clearTimeout(this.patience);
    this.letGo();
    this.keys.release();
    const { fast } = this;
    this.fast = this.video = null;
    this.weak = false;
    fast?.close();
    fast?.canvas.remove();
    this.keys.setNamed(false);
    this.unshare();
  }

  unshare() {
    clearTimeout(this.deaf);
    this.deaf = null;
    this.waiting.length = 0;
    const rfb = this.rfb;
    this.rfb = null;
    if (!rfb) return;
    rfb._rfbCredentials = {};
    if (rfb._rfbConnectionState !== 'disconnected') rfb.disconnect();
    this.stage.replaceChildren();
    this.hot = null;
    this.size = { w: 0, h: 0 };
  }

  /// A key let go after the connection broke is still down for the Mac. It is lifted on the next one.
  key(keysym, down) {
    this.flush();
    if (this.video) return this.fast.input({ t: 'key', k: keysym, down });
    if (!down && this.state === 'live' && this.rfb?._rfbConnectionState !== 'connected') this.owed.add(keysym);
    this.wire(rfb => rfb.sendKey(keysym, null, down));
  }

  write(text) {
    this.flush();
    this.fast?.input({ t: 'text', s: text });
  }

  wire(act) {
    if (!this.rfb || this.state !== 'live') return;
    if (this.deaf) this.waiting.push(act); else act(this.rfb);
  }

  // ---- what is shown ----

  setMonitors(list, choice) {
    this.monitors = list;
    this.choice = choice;
    if (this.fast) this.ask();
    if (this.video) return;
    const now = this.chosen();
    if (Object.keys(now).some(k => now[k] !== this.region[k])) this.laidOut();
  }

  zoom(on) {
    const { w, h } = this.region;
    if (!w) return;
    if (!on) return this.place(this.fit);
    const spot = this.shown(this.mouse) ? this.mouse : this.middle();
    const scale = Math.min(this.closest(), Math.max(this.box.w / w, this.box.h / h, this.fit * 2));
    this.place(scale, spot, this.centre());
  }

  pinch(scale, spot, where) { this.place(clamp(scale, this.fit, this.closest()), spot, where); }

  /// The picture's size in the Mac's pixels, known after signing in and changed with its displays.
  measured() {
    if (!this.rfb || !this.canvas.width) return;
    const first = !this.size.w;
    this.size = { w: this.canvas.width, h: this.canvas.height };
    this.stage.style.width = this.size.w + 'px';
    this.stage.style.height = this.size.h + 'px';
    this.laidOut();
    // Nobody knows where the Mac's cursor is yet, and a trackpad needs to start somewhere.
    if (first && this.pad) {
      this.mouse = this.middle();
      this.guess = true;
      this.showPointer();
    }
  }

  /// The chosen display in the picture. The list is in points around the main display, the picture in
  /// pixels from the top left of them all. While only one of the two has heard of a new arrangement
  /// their shapes differ, and everything is shown.
  chosen() {
    const all = { x: 0, y: 0, ...this.size };
    const one = this.monitors.find(m => m.id === this.choice);
    if (this.video || !this.size.w || !this.monitors.length) return all;
    const left = Math.min(...this.monitors.map(m => m.x)), top = Math.min(...this.monitors.map(m => m.y));
    const across = this.size.w / (Math.max(...this.monitors.map(m => m.x + m.w)) - left);
    const down = this.size.h / (Math.max(...this.monitors.map(m => m.y + m.h)) - top);
    this.unit = across;
    if (!one || Math.abs(across / down - 1) > 0.02) return all;
    return { x: (one.x - left) * across, y: (one.y - top) * down, w: one.w * across, h: one.h * down };
  }

  laidOut(place = () => this.place(this.fit)) {
    const { x, y, w, h } = this.region = this.chosen();
    this.stage.style.clipPath = `inset(${y}px ${this.size.w - x - w}px ${this.size.h - y - h}px ${x}px)`;
    this.box = { w: this.host.clientWidth, h: this.host.clientHeight };
    if (!w || !this.box.w || !this.box.h) return;
    this.fit = Math.min(this.box.w / w, this.box.h / h);
    place();
  }

  /// Turning the phone or opening its keyboard keeps a zoomed picture where it was.
  resized() {
    if (!this.host.clientWidth || !this.host.clientHeight) return;
    if (!this.zoomed()) return this.laidOut();
    const old = this.box;
    const { scale } = this.at;
    const anchor = this.shown(this.mouse) ? this.mouse : this.middle();
    const spot = { x: (this.at.x + anchor.x * scale) / old.w, y: (this.at.y + anchor.y * scale) / old.h };
    this.laidOut(() => this.place(Math.max(scale, this.fit), anchor, { x: spot.x * this.box.w, y: spot.y * this.box.h }));
  }

  zoomed() { return this.at.scale > this.fit * 1.01; }
  closest() { return Math.max(this.fit * 6, 1); }
  centre() { return { x: this.box.w / 2, y: this.box.h / 2 }; }
  middle() { return this.onMac(this.centre()); }

  shown(p) {
    const x = this.at.x + p.x * this.at.scale, y = this.at.y + p.y * this.at.scale;
    return this.inside(p) && x >= 0 && y >= 0 && x <= this.box.w && y <= this.box.h;
  }

  inside({ x, y }) {
    const r = this.region;
    return x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h;
  }

  /// The nearest place the cursor can be. Between displays of different sizes there is nowhere.
  within(p) {
    const v = this.video, least = side => Math.min(...this.monitors.map(m => m[side]));
    const rooms = v?.monitor === 'all' && this.monitors.length ? this.monitors.map(m => ({ ...m, x: m.x - least('x'), y: m.y - least('y') })) : [v ? { x: 0, y: 0, ...this.size } : this.region];
    return rooms.map(r => ({ x: clamp(p.x, r.x, r.x + r.w - 1), y: clamp(p.y, r.y, r.y + r.h - 1) })).reduce((a, b) => far(b, p) < far(a, p) ? b : a);
  }

  reaches(p) { return far(p, this.within(p)) <= 12 / this.at.scale; }

  /// Moves a zoomed picture along with a cursor that comes near its edge.
  follow() {
    if (!this.zoomed()) return;
    const at = this.onView(this.mouse), room = length => Math.min(64, length / 4);
    const to = { x: clamp(at.x, room(this.box.w), this.box.w - room(this.box.w)), y: clamp(at.y, room(this.box.h), this.box.h - room(this.box.h)) };
    if (to.x !== at.x || to.y !== at.y) this.place(this.at.scale, this.mouse, to);
  }

  /// Puts the Mac's point `spot` at `where` in the view, as far as the picture's edges allow.
  place(scale, spot = { x: 0, y: 0 }, where = { x: 0, y: 0 }) {
    const r = this.region;
    if (!r?.w) return;
    const along = (from, length, room, want) => {
      const start = -from * scale, spare = room - length * scale;
      return spare >= 0 ? start + spare / 2 : clamp(want, start + spare, start);
    };
    this.at = {
      scale,
      x: along(r.x, r.w, this.box.w, where.x - spot.x * scale),
      y: along(r.y, r.h, this.box.h, where.y - spot.y * scale),
    };
    this.stage.style.transform = `translate(${this.at.x}px, ${this.at.y}px) scale(${scale})`;
    this.showPointer();
    if (this.fast) {
      clearTimeout(this.sharpen);
      this.sharpen = setTimeout(() => this.ask(), SHARPEN_AFTER);
    }
    if (this.near !== this.zoomed()) this.onzoom(this.near = this.zoomed());
  }

  onMac(p) { return { x: (p.x - this.at.x) / this.at.scale, y: (p.y - this.at.y) / this.at.scale }; }
  onView(p) { return { x: this.at.x + p.x * this.at.scale, y: this.at.y + p.y * this.at.scale }; }

  /// The Mac sends its pointer's shape apart from the picture. noVNC would place it for an unscaled screen.
  cursor() {
    const { pointer } = this;
    return {
      attach() {}, detach() {}, move() {},
      clear() { pointer.width = pointer.height = 0; },
      change: (rgba, hotX, hotY, w, h) => {
        pointer.width = w;
        pointer.height = h;
        if (w && h) pointer.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(rgba), w, h), 0, 0);
        this.hot = { x: hotX, y: hotY };
        this.stage.append(pointer);
        this.showPointer();
      },
    };
  }

  /// Drawn larger than the picture when that is small, or it could not be seen. The arrow stands in for the
  /// Mac's own pointer, which the fast picture leaves out.
  showPointer() {
    const own = !!this.video || (this.pad && !!this.size.w);
    this.host.classList.toggle('arrowed', own);
    if (own) {
      const { x, y } = this.onView(this.mouse);
      this.arrow.style.transform = `translate(${x}px, ${y}px) scale(${Math.max(1, this.at.scale * this.unit / 1.3)})`;
    }
    if (!this.hot) return;
    const grow = Math.max(1, 0.6 / this.at.scale);
    this.pointer.style.transform = `translate(${this.mouse.x - this.hot.x * grow}px, ${this.mouse.y - this.hot.y * grow}px) scale(${grow})`;
  }

  // ---- fingers ----

  point(e) {
    const r = this.host.getBoundingClientRect();
    // Drawn sideways by the page, the view's left edge is the top of its box.
    if (this.host.closest('.turned')) return { x: e.clientY - r.top, y: r.right - e.clientX };
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  setTrackpad(on) {
    this.letGo();
    this.pad = on;
    this.fingers = on ? new Trackpad(this) : new Fingers(this);
    if (this.size.w) this.mouse = this.within(this.mouse);
    this.showPointer();
  }

  /// Puts the cursor at `p` here at once, and there as soon as the line takes it.
  aim(p) {
    this.mouse = this.within(p);
    this.mac = this.video && { x: this.mouse.x + this.video.x, y: this.mouse.y + this.video.y };
    this.moved = performance.now();
    this.showPointer();
    this.guess = false;
    this.unsent = true;
    this.step();
  }

  scroll(dx, dy) {
    const grow = this.video ? clamp(1 / this.at.scale, 1, 3) : 1;
    this.wheel.x += dx * grow;
    this.wheel.y += dy * grow;
    // The Mac scrolls what is under its cursor, which has to be where this phone shows it.
    if (this.guess) this.aim(this.mouse);
    this.step();
  }

  /// Only the newest place goes out, at most once a frame, so it can never queue up behind the finger.
  step() {
    cancelAnimationFrame(this.frame);
    if (performance.now() - this.sentAt < PACE || this.fast?.busy) this.frame = requestAnimationFrame(() => this.step());
    else this.flush();
  }

  flush() {
    cancelAnimationFrame(this.frame);
    const { wheel, unsent } = this;
    if (unsent) {
      this.unsent = false;
      if (this.video) this.fast.input({ t: 'move', ...this.spot() }); else this.sendMouse(this.pressed ?? 0);
    }
    if (this.video) {
      const dx = +wheel.x.toFixed(1), dy = +wheel.y.toFixed(1);
      if (dx || dy) this.fast.input({ t: 'scroll', dx, dy });
      this.wheel = { x: 0, y: 0 };
    } else for (const [axis, back, on] of [['x', WEST, EAST], ['y', UP, DOWN]]) {
      while (Math.abs(wheel[axis]) >= SCROLL_STEP) {
        const way = Math.sign(wheel[axis]);
        wheel[axis] -= way * SCROLL_STEP;
        this.sendMouse(way > 0 ? back : on);
        this.sendMouse(0);
      }
    }
    this.sentAt = performance.now();
  }

  spot() { return { x: +(this.mouse.x + this.video.x).toFixed(1), y: +(this.mouse.y + this.video.y).toFixed(1) }; }

  sendMouse(buttons) {
    const { region: r } = this;
    const x = clamp(Math.floor(this.mouse.x), Math.ceil(r.x), Math.ceil(r.x + r.w) - 1), y = clamp(Math.floor(this.mouse.y), Math.ceil(r.y), Math.ceil(r.y + r.h) - 1);
    this.wire(rfb => rfb._sendMouse(x, y, buttons));
  }

  /// `single` is never the second click of two, so a drag selects letters and not words.
  push(button, single = false) {
    if (this.guess) this.aim(this.mouse);
    this.flush();
    const now = performance.now(), { last, mouse } = this;
    const more = !single && last?.button === button && now - last.when < DOUBLE_CLICK && far(last.mouse, mouse) < SAME_SPOT;
    this.last = { button, when: now, mouse, clicks: more ? last.clicks % 3 + 1 : 1 };
    this.pressed = button;
    if (this.video) this.fast.input({ t: 'down', b: BUTTON[button], ...this.spot(), clicks: this.last.clicks }); else this.sendMouse(button);
    this.host.classList.add('pressed');
  }

  release() {
    this.flush();
    if (this.video) this.fast.input({ t: 'up', b: BUTTON[this.pressed], ...this.spot(), clicks: this.last.clicks }); else this.sendMouse(0);
    this.pressed = null;
    this.host.classList.remove('pressed');
  }

  click(button, p) {
    this.keys.clear();
    this.keys.wrap(() => {
      this.aim(p);
      this.push(button);
      this.release();
    });
  }

  ring(at) {
    const ring = document.createElement('div');
    ring.className = 'vnc-ring';
    ring.style.left = at.x + 'px';
    ring.style.top = at.y + 'px';
    this.host.append(ring);
    setTimeout(() => ring.remove(), 600);
  }

  pan(dx, dy) {
    if (this.zoomed()) this.place(this.at.scale, { x: 0, y: 0 }, { x: this.at.x + dx, y: this.at.y + dy });
  }

  letGo() {
    this.fingers.letGo();
    this.wheel = { x: 0, y: 0 };
  }

  // ---- the keyboard ----

  press(name) { this.keys.press(name); }
  keyRows() { return this.keys.rows(); }
  hideKeys() { this.keys.close(); }
  setSwap(on) { this.keys.swap(on); }
}
