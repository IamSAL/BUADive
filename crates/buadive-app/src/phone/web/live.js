import RFB from './novnc/core/rfb.js';
import { Keys } from './keys.js';

const SHARING_OFF = 4001;
const ANSWER_WITHIN = 20_000;
/// macOS throws away input for about two seconds after a sign-in.
const DEAF_FOR = 2600;
/// How long the Mac stays watched while the page is hidden.
const UNSEEN_FOR = 30_000;
const WAKING = 5000;

const HOLD = 450, MOVED = 10, PINCHED = 24, SCROLL_STEP = 24;
const DOUBLE_CLICK = 500, SAME_SPOT = 30;
const LEFT = 1, RIGHT = 4, UP = 8, DOWN = 16, WEST = 32, EAST = 64;

const clamp = (v, low, high) => Math.max(low, Math.min(high, v));
const between = ([a, b]) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, apart: Math.hypot(a.x - b.x, a.y - b.y) });

export class LiveScreen {
  constructor(view, { onstatus, onsent, onzoom }) {
    this.onstatus = onstatus;
    this.onzoom = onzoom;
    this.host = document.createElement('div');
    this.host.className = 'vnc';
    this.host.tabIndex = -1;
    this.host.setAttribute('aria-label', 'Your Mac\'s screen');
    this.stage = document.createElement('div');
    this.stage.className = 'vnc-stage';
    this.pointer = document.createElement('canvas');
    this.pointer.className = 'vnc-pointer';
    this.host.append(this.stage);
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

    this.keys = new Keys(this.host, (keysym, down) => this.key(keysym, down), onsent);
    this.fingers = new Map();
    this.gesture = null;
    this.host.addEventListener('pointerdown', e => this.touch(e));
    this.host.addEventListener('pointermove', e => this.moved(e));
    this.host.addEventListener('pointerup', e => this.lifted(e));
    this.host.addEventListener('pointercancel', e => this.lifted(e, true));
    // Keeps focus, and with it the phone's keyboard, where it is.
    this.host.addEventListener('mousedown', e => e.preventDefault());
    this.host.addEventListener('contextmenu', e => e.preventDefault());

    this.watch = new ResizeObserver(() => this.resized());
    this.watch.observe(this.host);
    this.turned = () => document.hidden ? this.unseen() : this.seen();
    document.addEventListener('visibilitychange', this.turned);
  }

  // ---- the connection ----

  connect() {
    this.drop();
    this.left = null;
    const socket = new WebSocket(`${location.protocol === 'http:' ? 'ws' : 'wss'}://${location.host}/api/vnc`);
    const rfb = this.rfb = new RFB(this.stage, socket, { credentials: { ...this.login } });
    this.asked = !!this.login;
    this.state = null;
    this.status('connecting');
    this.hurry();

    rfb._cursor.detach();
    rfb._cursor = this.cursor();
    this.canvas = this.stage.querySelector('canvas:not(.vnc-pointer)');
    new MutationObserver(() => this.measured()).observe(this.canvas, { attributeFilter: ['width', 'height'] });

    // noVNC asks again whenever more of the Mac's greeting arrives.
    rfb.addEventListener('credentialsrequired', () => {
      if (rfb !== this.rfb || this.state === 'signin') return;
      clearTimeout(this.patience);
      this.status('signin');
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
      this.status('live');
      if (document.activeElement === document.body) this.keys.focus();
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
      else if (!idle && this.login && Date.now() - this.woke < WAKING) { this.woke = 0; this.connect(); }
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

  signIn(name, password) {
    this.login = { username: name, password };
    if (!this.rfb || this.state !== 'signin') return this.connect();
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
    document.removeEventListener('visibilitychange', this.turned);
    this.host.remove();
  }

  unseen() {
    this.letGo();
    this.left = Date.now();
    this.rest = setTimeout(() => this.leave(), UNSEEN_FOR);
  }

  leave() {
    this.left = null;
    const open = this.state === 'live' || this.state === 'connecting';
    this.drop();
    if (open) this.status('lost');
  }

  /// A page that slept ran no timer, and its connection can look open and be dead.
  seen() {
    clearTimeout(this.rest);
    this.woke = Date.now();
    if (!this.left || Date.now() - this.left < UNSEEN_FOR) return;
    const open = this.state === 'live' || this.state === 'connecting';
    if (open) this.connect(); else this.leave();
  }

  refused() {
    this.login = null;
    this.drop();
    this.status('signin', true);
  }

  status(kind, wrong = false) {
    this.state = kind;
    this.onstatus(wrong ? { kind, wrong } : { kind });
  }

  hurry() {
    clearTimeout(this.patience);
    this.patience = setTimeout(() => { this.drop(); this.status('lost'); }, ANSWER_WITHIN);
  }

  drop() {
    clearTimeout(this.patience);
    this.letGo();
    this.keys.release();
    clearTimeout(this.deaf);
    this.deaf = null;
    this.waiting.length = 0;
    const rfb = this.rfb;
    this.rfb = null;
    if (!rfb) return;
    rfb._rfbCredentials = {};
    if (rfb._rfbConnectionState !== 'disconnected') rfb.disconnect();
    this.stage.replaceChildren();
    this.size = { w: 0, h: 0 };
  }

  /// A key let go after the connection broke is still down for the Mac. It is lifted on the next one.
  key(keysym, down) {
    if (!down && this.state === 'live' && this.rfb?._rfbConnectionState !== 'connected') this.owed.add(keysym);
    this.wire(rfb => rfb.sendKey(keysym, null, down));
  }

  wire(act) {
    if (!this.rfb || this.state !== 'live') return;
    if (this.deaf) this.waiting.push(act); else act(this.rfb);
  }

  // ---- what is shown ----

  setMonitors(list, choice) {
    this.monitors = list;
    this.choice = choice;
    const now = this.chosen();
    if (Object.keys(now).some(k => now[k] !== this.region[k])) this.laidOut();
  }

  zoom(on) {
    const { w, h } = this.region;
    if (!w) return;
    if (!on) return this.place(this.fit);
    const spot = this.shown(this.mouse) ? this.mouse : this.middle();
    const scale = Math.min(this.closest(), Math.max(this.box.w / w, this.box.h / h, this.fit * 2));
    this.place(scale, spot, { x: this.box.w / 2, y: this.box.h / 2 });
  }

  /// The picture's size in the Mac's pixels, known after signing in and changed with its displays.
  measured() {
    if (!this.rfb || !this.canvas.width) return;
    this.size = { w: this.canvas.width, h: this.canvas.height };
    this.stage.style.width = this.size.w + 'px';
    this.stage.style.height = this.size.h + 'px';
    this.laidOut();
  }

  /// The chosen display in the picture. The list is in points around the main display, the picture in
  /// pixels from the top left of them all. While only one of the two has heard of a new arrangement
  /// their shapes differ, and everything is shown.
  chosen() {
    const all = { x: 0, y: 0, ...this.size };
    const one = this.monitors.find(m => m.id === this.choice);
    if (!one || !this.size.w) return all;
    const left = Math.min(...this.monitors.map(m => m.x)), top = Math.min(...this.monitors.map(m => m.y));
    const across = this.size.w / (Math.max(...this.monitors.map(m => m.x + m.w)) - left);
    const down = this.size.h / (Math.max(...this.monitors.map(m => m.y + m.h)) - top);
    if (Math.abs(across / down - 1) > 0.02) return all;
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
  middle() { return this.onMac({ x: this.box.w / 2, y: this.box.h / 2 }); }

  shown(p) {
    const x = this.at.x + p.x * this.at.scale, y = this.at.y + p.y * this.at.scale;
    return this.inside(p) && x >= 0 && y >= 0 && x <= this.box.w && y <= this.box.h;
  }

  inside({ x, y }, slack = 0) {
    const r = this.region;
    return x >= r.x - slack && y >= r.y - slack && x < r.x + r.w + slack && y < r.y + r.h + slack;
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
    if (this.near !== this.zoomed()) this.onzoom(this.near = this.zoomed());
  }

  onMac(p) { return { x: (p.x - this.at.x) / this.at.scale, y: (p.y - this.at.y) / this.at.scale }; }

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

  /// Drawn larger than the picture when that is small, or it could not be seen.
  showPointer() {
    if (!this.hot) return;
    const grow = Math.max(1, 0.6 / this.at.scale);
    this.pointer.style.transform = `translate(${this.mouse.x - this.hot.x * grow}px, ${this.mouse.y - this.hot.y * grow}px) scale(${grow})`;
  }

  // ---- fingers ----

  point(e) {
    const r = this.host.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  send(buttons, p) {
    if (p) {
      const { region: r } = this;
      this.mouse = { x: clamp(Math.floor(p.x), Math.ceil(r.x), Math.ceil(r.x + r.w) - 1), y: clamp(Math.floor(p.y), Math.ceil(r.y), Math.ceil(r.y + r.h) - 1) };
      this.showPointer();
    }
    const { x, y } = this.mouse;
    this.wire(rfb => rfb._sendMouse(x, y, buttons));
  }

  click(button, at) {
    const p = this.onMac(at), now = performance.now(), last = this.last;
    if (!this.inside(p, 12 / this.at.scale)) return;
    this.ring(at);
    // macOS wants both clicks of a double click on the same spot.
    const again = last && last.button === button && now - last.when < DOUBLE_CLICK && Math.hypot(last.at.x - at.x, last.at.y - at.y) < SAME_SPOT;
    this.last = { button, at, when: now };
    this.keys.clear();
    this.keys.wrap(() => {
      this.send(0, again ? undefined : p);
      this.send(button);
      this.send(0);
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

  touch(e) {
    if (this.state !== 'live' || (e.pointerType === 'mouse' && e.button)) return;
    this.host.setPointerCapture(e.pointerId);
    const p = this.point(e);
    this.fingers.set(e.pointerId, p);
    if (this.fingers.size === 1) {
      this.gesture = { kind: 'tap', from: p };
      this.hold = setTimeout(() => {
        const at = this.onMac(p);
        if (!this.inside(at, 12 / this.at.scale)) return;
        this.gesture = { kind: 'drag' };
        this.ring(p);
        this.send(0, at);
        this.send(LEFT);
      }, HOLD);
    } else if (this.fingers.size === 2 && this.gesture?.kind !== 'drag') {
      clearTimeout(this.hold);
      const { apart, ...from } = between([...this.fingers.values()]);
      // One finger moved the picture already, so lifting both is not a right click.
      this.gesture = { kind: this.gesture?.kind === 'tap' ? 'two' : 'spent', from, apart };
    } else if (this.gesture?.kind !== 'drag') this.gesture = { kind: 'spent' };
  }

  moved(e) {
    if (!this.fingers.has(e.pointerId)) return;
    const p = this.point(e), before = this.fingers.get(e.pointerId), g = this.gesture;
    this.fingers.set(e.pointerId, p);
    if (g.kind === 'tap' && Math.hypot(p.x - g.from.x, p.y - g.from.y) > MOVED) {
      clearTimeout(this.hold);
      g.kind = 'pan';
      return this.pan(p.x - g.from.x, p.y - g.from.y);
    }
    if (g.kind === 'pan') return this.pan(p.x - before.x, p.y - before.y);
    if (g.kind === 'drag') return this.fingers.keys().next().value === e.pointerId && this.send(LEFT, this.onMac(p));
    // The browser reports one finger at a time, and half a pinch looks like half a scroll.
    this.pair ??= requestAnimationFrame(() => this.pairMoved());
  }

  pairMoved() {
    cancelAnimationFrame(this.pair);
    this.pair = null;
    const g = this.gesture;
    if (this.fingers.size !== 2 || !g?.from) return;
    const { apart, ...now } = between([...this.fingers.values()]);
    if (g.kind === 'two' || g.kind === 'spent') {
      if (Math.abs(apart - g.apart) > PINCHED) Object.assign(g, { kind: 'pinch', apart, scale: this.at.scale, spot: this.onMac(now) });
      else if (Math.hypot(now.x - g.from.x, now.y - g.from.y) > Math.max(MOVED, Math.abs(apart - g.apart))) {
        g.kind = 'scroll';
        this.send(0, this.onMac(g.from));
      }
    }
    if (g.kind === 'pinch') this.place(clamp(g.scale * apart / g.apart, this.fit, this.closest()), g.spot, now);
    if (g.kind === 'scroll') {
      for (const [axis, back, on] of [['x', WEST, EAST], ['y', UP, DOWN]]) {
        while (Math.abs(now[axis] - g.from[axis]) >= SCROLL_STEP) {
          const way = Math.sign(now[axis] - g.from[axis]);
          g.from[axis] += way * SCROLL_STEP;
          this.send(way > 0 ? back : on);
          this.send(0);
        }
      }
    }
  }

  lifted(e, cancelled = false) {
    if (!this.fingers.has(e.pointerId)) return;
    if (this.pair) this.pairMoved();
    const g = this.gesture, first = this.fingers.keys().next().value === e.pointerId;
    this.fingers.delete(e.pointerId);
    clearTimeout(this.hold);
    if (g.kind === 'drag' && first) {
      this.send(0);
      g.kind = 'spent';
    }
    if (cancelled) g.kind = 'spent';
    if (this.fingers.size) {
      if (g.kind !== 'two' && g.kind !== 'drag') this.gesture = { kind: 'spent' };
      return;
    }
    this.gesture = null;
    if (g.kind === 'tap') this.click(LEFT, g.from);
    if (g.kind === 'two') this.click(RIGHT, g.from);
    if (g.kind === 'tap' || g.kind === 'two') this.keys.focus();
  }

  pan(dx, dy) {
    if (this.zoomed()) this.place(this.at.scale, { x: 0, y: 0 }, { x: this.at.x + dx, y: this.at.y + dy });
  }

  letGo() {
    clearTimeout(this.hold);
    if (this.gesture?.kind === 'drag') this.send(0);
    this.gesture = null;
    this.fingers.clear();
  }

  // ---- the keyboard ----

  press(name) { this.keys.press(name); }
  keyRows() { return this.keys.rows(); }
  hideKeys() { this.keys.close(); }
  setSwap(on) { this.keys.swap(on); }
}
