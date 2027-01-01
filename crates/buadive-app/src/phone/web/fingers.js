// Fingers on the picture: a tap clicks where it lands, holding still picks up.
const MOVED = 10, PINCHED = 24, DOUBLE_CLICK = 500, SAME_SPOT = 30;
/// Two fingers that tap: how late the second may land, how long both may stay, and how far each may roll.
const LATE = 250, TWO_TAP = 500, ROLL = 16;
export const LEFT = 1, RIGHT = 4;
/// How a scroll runs on after the fingers left, in pixels and milliseconds.
const FLING = { from: .25, until: .03, fades: 350, fresh: 60 };

const between = ([a, b]) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, apart: Math.hypot(a.x - b.x, a.y - b.y) });
export const far = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);

export class Fingers {
  holds = 450;

  constructor(screen) {
    this.screen = screen;
    this.down = new Map();
    this.gesture = null;
  }

  touch(e, p) {
    const flung = this.stop();
    this.down.set(e.pointerId, p);
    if (this.down.size === 1) {
      this.gesture = { kind: flung ? 'halt' : 'tap', from: p, at: e.timeStamp };
      if (!flung) this.hold = setTimeout(() => this.held(p), this.holds);
    } else if (this.down.size === 2 && this.gesture?.kind !== 'drag') {
      clearTimeout(this.hold);
      const { apart, ...from } = between([...this.down.values()]);
      // One finger moved something already, so lifting both is not a right click.
      this.gesture = { kind: this.waited(e) ? 'two' : 'spent', from, apart, at: e.timeStamp };
    } else if (this.gesture?.kind !== 'drag') this.gesture = { kind: 'spent' };
  }

  moved(e, p) {
    if (!this.down.has(e.pointerId)) return;
    const before = this.down.get(e.pointerId), g = this.gesture;
    this.down.set(e.pointerId, p);
    if (g.kind === 'tap') {
      if (far(p, g.from) <= this.slack(e)) return;
      clearTimeout(this.hold);
      return this.left(p, e);
    }
    if (g.kind === 'slide') return this.slide(p, before, e);
    if (g.kind === 'drag') return this.down.keys().next().value === e.pointerId && this.drag(p, before, e);
    // The browser reports one finger at a time, and half a pinch looks like half a scroll.
    this.pair ??= requestAnimationFrame(() => this.pairMoved());
  }

  pairMoved() {
    cancelAnimationFrame(this.pair);
    this.pair = null;
    const g = this.gesture, { screen } = this;
    if (this.down.size !== 2 || !g?.from) return;
    const { apart, ...now } = between([...this.down.values()]);
    if (g.kind === 'two' || g.kind === 'spent') {
      const rolls = g.kind === 'two' && performance.now() - g.at < TWO_TAP;
      if (Math.abs(apart - g.apart) > (rolls ? 2 * ROLL : PINCHED)) Object.assign(g, { kind: 'pinch', apart, scale: screen.at.scale, spot: screen.onMac(now) });
      else if (far(now, g.from) > Math.max(rolls ? ROLL : MOVED, Math.abs(apart - g.apart))) {
        g.kind = 'scroll';
        this.scrolls(g.from);
      }
    }
    if (g.kind === 'pinch') screen.pinch(g.scale * apart / g.apart, g.spot, now);
    if (g.kind === 'scroll') {
      const time = performance.now(), dx = now.x - g.from.x, dy = now.y - g.from.y, old = this.run, for_ = Math.max(1, time - (old?.at ?? time - 16));
      const part = Math.min(1, for_ / 40), mix = (was, d) => (was ?? d / for_) * (1 - part) + d / for_ * part;
      this.run = { x: mix(old?.x, dx), y: mix(old?.y, dy), at: time };
      g.from = now;
      screen.scroll(dx, dy);
    }
  }

  lifted(e, cancelled = false) {
    if (!this.down.has(e.pointerId)) return;
    if (this.pair) this.pairMoved();
    const g = this.gesture, first = this.down.keys().next().value === e.pointerId;
    this.down.delete(e.pointerId);
    clearTimeout(this.hold);
    if (g.kind === 'drag' && first) {
      this.screen.release();
      g.kind = 'spent';
    }
    if (g.kind === 'scroll' && !cancelled) this.fling();
    if (cancelled) g.kind = 'spent';
    if (this.down.size) {
      if (g.kind !== 'two' && g.kind !== 'drag') this.gesture = { kind: 'spent' };
      return;
    }
    const tap = g.kind === 'two' ? e.timeStamp - g.at < TWO_TAP && RIGHT : this.stillTap(e) && LEFT;
    if (tap) {
      this.tapped(tap, g.from, e);
      this.screen.keys.focus();
    }
    this.gesture = null;
  }

  fling() {
    const v = this.run;
    this.run = null;
    if (!v || performance.now() - v.at > FLING.fresh || Math.hypot(v.x, v.y) < FLING.from) return;
    let last = performance.now();
    const step = now => {
      const time = Math.max(0, now - last), slower = Math.exp(-time / FLING.fades);
      last = Math.max(last, now);
      v.x *= slower;
      v.y *= slower;
      if (Math.hypot(v.x, v.y) < FLING.until) return void (this.flung = null);
      this.screen.scroll(v.x * time, v.y * time);
      this.flung = requestAnimationFrame(step);
    };
    this.flung = requestAnimationFrame(step);
  }

  /// Whether a scroll was still running on.
  stop() {
    const { flung } = this;
    if (flung) cancelAnimationFrame(flung);
    this.run = this.flung = null;
    return !!flung;
  }

  letGo() {
    clearTimeout(this.hold);
    this.stop();
    if (this.gesture?.kind === 'drag') this.screen.release();
    this.gesture = null;
    this.down.clear();
  }

  /// Whether the first finger only rolled until the second landed.
  waited(e) {
    const g = this.gesture, [first] = this.down.values();
    return g?.kind === 'tap' || g?.kind === 'slide' && e.timeStamp - g.at < LATE && far(first, g.from) < ROLL;
  }

  // ---- what the trackpad does differently ----

  slack() { return MOVED; }
  stillTap() { return this.gesture?.kind === 'tap'; }

  held(p) {
    const at = this.screen.onMac(p);
    if (!this.screen.reaches(at)) return;
    this.gesture = { kind: 'drag' };
    this.screen.ring(p);
    this.screen.aim(at);
    this.screen.push(LEFT);
  }

  left(p) {
    const { from } = this.gesture;
    this.gesture.kind = 'slide';
    this.slide(p, from);
  }

  slide(p, before) { this.screen.pan(p.x - before.x, p.y - before.y); }
  drag(p) { this.screen.aim(this.screen.onMac(p)); }
  scrolls(from) { this.screen.aim(this.screen.onMac(from)); }

  tapped(button, at) {
    const { screen } = this, p = screen.onMac(at), now = performance.now(), last = this.last;
    if (!screen.reaches(p)) return;
    // macOS wants both clicks of a double click on the same spot.
    const again = last?.button === button && now - last.when < DOUBLE_CLICK && far(last.at, at) < SAME_SPOT;
    this.last = { button, at, when: now };
    screen.ring(at);
    screen.click(button, again ? screen.mouse : p);
  }
}
