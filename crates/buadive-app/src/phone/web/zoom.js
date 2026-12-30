// The Mac's picture under the fingers: two zoom it around themselves, one moves it while it is zoomed.
const MOST = 5, SLOP = 10, TWICE = 300, FIT = 'transform .3s var(--out)';

export class Zoom {
  /** `ready` says whether there is a picture to zoom, `open` follows a tap on it, and `rest` the end of a movement. */
  constructor(app, { ready, open, rest }) {
    Object.assign(this, { app, ready, open, rest, fingers: new Map(), ended: -1e3, calmed: -1e3 }); this.reset();
    app.addEventListener('pointerdown', e => this.down(e)); app.addEventListener('pointermove', e => this.move(e));
    for (const t of ['pointerup', 'pointercancel']) app.addEventListener(t, e => this.up(e));
    app.addEventListener('click', e => this.click(e), true); app.addEventListener('wheel', e => this.wheel(e), { passive: false });
    // iPhone zooms the page by these, whatever happens to the touches.
    for (const t of ['gesturestart', 'gesturechange']) app.addEventListener(t, e => { if (e.target.closest('.pic')) e.preventDefault(); });
    addEventListener('resize', () => { if (this.on && this.pic) this.to(this.z); });
  }
  get on() { return this.z > 1; }
  get pic() { return this.app.querySelector('.pic'); }
  /** Part of the markup, so a new picture appears exactly where the last one was. */
  get style() { return `transform:translate(${this.x}%,${this.y}%) scale(${this.z});${this.smooth ? `transition:${FIT}` : ''}`; }
  /** How many pixels the zoomed picture can show. Whole steps, so small changes don't ask for another size. */
  get pixels() { return this.on ? Math.min(2560, Math.ceil(this.pic.clientWidth * this.z * devicePixelRatio / 640) * 640) : 0; }
  reset() { clearTimeout(this.opening); clearTimeout(this.resting); this.fingers.clear(); this.z = 1; this.x = this.y = this.tapped = 0; this.moved = this.smooth = false; }
  /** What was just tapped has something else under it now, which a double tap must not reach. */
  calm() { this.calmed = performance.now(); }
  fit() { if (!this.on) return; this.reset(); this.calm(); this.smooth = true; this.draw(); }

  /** Zooms to `z` with what was at `from` now at `at`, both on the screen. */
  to(z, from = { x: 0, y: 0 }, at = from) {
    const pic = this.pic, img = pic.querySelector('.shot'), was = this.z; if (!img || !pic.clientWidth) return;
    this.z = Math.max(1, Math.min(MOST, z)); this.smooth = false; pic.classList.toggle('zoomed', this.on);
    const box = pic.getBoundingClientRect(), css = getComputedStyle(img);
    const place = (side, start, k) => {
      // The picture lies centred on its box. A larger one always fills it, a smaller one stays inside.
      const size = parseFloat(css[side]), over = (size - box[side]) / 2, low = box[side] + over - size * this.z, zero = box[start] - over;
      const to = at[k] - zero - (from[k] - zero - this[k] / 100 * size) * this.z / was; return Math.max(Math.min(low, over), Math.min(Math.max(low, over), to)) / size * 100;
    };
    [this.x, this.y] = [place('width', 'left', 'x'), place('height', 'top', 'y')]; this.draw();
  }
  draw() { const pic = this.pic; pic?.classList.toggle('zoomed', this.on); pic?.querySelector('.shot')?.setAttribute('style', this.style); }

  middle() { const [a, b] = this.fingers.values(); return b ? { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, apart: Math.hypot(a.x - b.x, a.y - b.y) } : { x: a.x, y: a.y, apart: 0 }; }
  down(e) {
    // The first finger. A lost one must not count for the next touch.
    if (e.isPrimary) { this.fingers.clear(); this.moved = false; this.ended = -1e3; }
    if (e.button || !e.target.closest('.pic') || !this.ready()) return;
    clearTimeout(this.opening); clearTimeout(this.resting); this.fingers.set(e.pointerId, { x: e.clientX, y: e.clientY }); if (this.fingers.size > 1) this.moved = true;
  }
  move(e) {
    const f = this.fingers.get(e.pointerId); if (!f || this.fingers.size < 2 && !this.on) return;
    const next = { x: e.clientX, y: e.clientY }; if (!this.moved) { if (Math.hypot(next.x - f.x, next.y - f.y) > SLOP) { this.moved = true; Object.assign(f, next); } return; }
    const from = this.middle(); Object.assign(f, next); const at = this.middle(); this.to(from.apart && at.apart ? this.z * at.apart / from.apart : this.z, from, at);
  }
  up(e) {
    if (!this.fingers.delete(e.pointerId) || !this.moved) return; this.ended = e.timeStamp; this.tapped = 0; if (this.fingers.size) return;
    if (this.on && this.z < 1.08) this.fit(); this.rest();
  }
  click(e) {
    if (!e.target.closest('.pic')) return;
    // `detail` is 0 for keyboards and screen readers.
    if (e.detail && (e.timeStamp - this.ended < 400 || e.timeStamp - this.calmed < 400)) { e.stopPropagation(); e.preventDefault(); return; }
    if (e.target.closest('button')) return; if (!this.on) return this.open();
    if (e.timeStamp - this.tapped < TWICE * 2) this.fit(); else { this.tapped = e.timeStamp; this.opening = setTimeout(this.open, TWICE); }
  }
  /** A trackpad: pinching arrives as a wheel with Control held. */
  wheel(e) {
    if (!e.target.closest('.pic') || !this.ready() || !e.ctrlKey && !this.on) return; e.preventDefault(); clearTimeout(this.resting);
    const at = { x: e.clientX, y: e.clientY }; e.ctrlKey ? this.to(this.z * Math.exp(-e.deltaY * .012), at) : this.to(this.z, at, { x: at.x - e.deltaX, y: at.y - e.deltaY }); this.resting = setTimeout(this.rest, 200);
  }
}
