// The whole picture as a trackpad: one finger moves the cursor from where it is.
import { Fingers, LEFT, far } from './fingers.js';

const TAP_AGAIN = 250, TAP = 180, WOBBLE = 10;
/// Finger speed in pixels per millisecond: up to the first the cursor creeps, from the second it flies.
const CREEP = .05, FLY = 1, BEND = 1.15;
/// Points for each pixel while creeping, and the part of the pad that crosses the screen while flying.
const FINE = .7, SWIPE = .5;

export class Trackpad extends Fingers {
  holds = 350;

  touch(e, p) {
    super.touch(e, p);
    if (this.down.size === 1) this.gesture.again = e.timeStamp - this.tap < TAP_AGAIN;
  }

  /// A finger that just landed still rolls, and the second tap of two is never quite still.
  slack(e) {
    const age = e.timeStamp - this.gesture.at;
    return this.gesture.again && age < TAP ? WOBBLE : age < 100 ? 4 : 3;
  }

  /// A quick tap that slipped a little is still a tap.
  stillTap(e) {
    const g = this.gesture;
    if (g?.kind === 'slide' && e.timeStamp - g.at < TAP && g.far < WOBBLE) {
      this.screen.aim(g.start);
      return true;
    }
    return super.stillTap();
  }

  waited(e) {
    const waited = super.waited(e), { start } = this.gesture;
    if (waited && start) this.screen.aim(start);
    return waited;
  }

  held() { this.pickUp(); }

  pickUp() {
    this.gesture.kind = 'drag';
    if (navigator.userActivation?.hasBeenActive) navigator.vibrate?.(15);
    this.screen.push(LEFT, true);
  }

  left(p, e) {
    const g = this.gesture;
    Object.assign(g, { start: { ...this.screen.mouse }, far: far(p, g.from) });
    this.when = e.timeStamp;
    this.speed = 0;
    if (g.again) this.pickUp(); else g.kind = 'slide';
  }

  slide(p, before, e) {
    const { screen } = this, g = this.gesture;
    if (g.from) g.far = Math.max(g.far ?? 0, far(p, g.from));
    const time = Math.max(1, e.timeStamp - (this.when ?? 0));
    this.when = e.timeStamp;
    this.speed = (this.speed ?? 0) + (far(p, before) / time - (this.speed ?? 0)) * Math.min(1, time / 25);
    const fine = FINE * screen.unit, fast = Math.max(fine, screen.region.w / (screen.box.w * SWIPE));
    const gain = fine + (fast - fine) * Math.min(1, Math.max(0, (this.speed - CREEP) / (FLY - CREEP))) ** BEND;
    screen.aim({ x: screen.mouse.x + (p.x - before.x) * gain, y: screen.mouse.y + (p.y - before.y) * gain });
    screen.follow();
  }

  drag(p, before, e) { this.slide(p, before, e); }
  scrolls() { /* where the cursor is */ }

  tapped(button, at, e) {
    const { screen } = this;
    if (button === LEFT) this.tap = e.timeStamp;
    screen.ring(screen.onView(screen.mouse));
    screen.click(button, screen.mouse);
  }
}
