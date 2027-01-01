// Requests to the computers, and the open line that says what Dive is doing.
import { device } from '/assets/system.js';
/** Where this page comes from. The others are asked from here too. */
export const HOME = location.origin;
let base = HOME, turn = 0, called = () => `your ${device}`;
/** The computer on show. What doesn't say `of` is for that one. */
export const at = () => base;
export const move = to => { base = to; turn++; };
export const name = f => { called = f; };
export const socket = (path, of = base) => new WebSocket(of.replace(/^http/, 'ws') + path);
const upper = text => text[0].toUpperCase() + text.slice(1);
export class ApiError extends Error {
  constructor(message, status = 0, reason = null) { super(message); this.status = status; this.reason = reason; }
}
const refused = new Set();
/** Called with "unpaired" or "removed", and by whom, when a computer no longer knows this phone. */
export const onrefused = f => refused.add(f);

/** Without `of` the answer is for the computer on show: it never comes once another one is, so nobody can take it for that one's. */
export async function api(path, { of, ...how } = {}) {
  const mine = turn, moved = () => !of && mine !== turn;
  try { const got = await ask(of ?? base, path, how); return moved() ? new Promise(() => {}) : got; } catch (e) { if (moved()) return new Promise(() => {}); throw e; }
}
async function ask(of, path, { json, body, method = json !== undefined || body ? 'POST' : 'GET', wait = 15000, as = 'json', abort = new AbortController() } = {}) {
  let r, answer; const late = setTimeout(() => abort.abort(), wait);
  try {
    r = await fetch(of === HOME ? path : of + path, { method, credentials: 'include', body: json !== undefined ? JSON.stringify(json) : body, signal: abort.signal,
      headers: { ...(method === 'POST' && { 'X-Dive': '1' }), ...(json !== undefined && { 'Content-Type': 'application/json' }) } });
    answer = r.ok && as === 'blob' ? await r.blob() : await r.json().catch(e => { if (e instanceof SyntaxError) return {}; throw e; });
  } catch { throw new ApiError(`Can't reach ${called(of)}.`); } finally { clearTimeout(late); }
  if (r.ok) return answer;
  // 403 is for a phone that is paired there, but not for use from this page.
  const gone = r.status === 401 || r.status === 403 && answer.reason === 'unpaired'; if (gone) refused.forEach(f => f(answer.reason, of));
  throw new ApiError(answer.error || `${upper(called(of))} didn't answer properly. Try again.`, r.status, answer.reason);
}
export const post = (path, json = {}, more) => api(path, { json, ...more });

const SILENT = 45000;
export class Link {
  /** A `light` one is for a computer that isn't on show: it asks once what is wrong when the line breaks, and doesn't count as a phone that is here. */
  constructor(onstate, onoff, of = base, light = false) { this.onstate = onstate; this.onoff = onoff; this.of = of; this.light = light; this.tries = 0; this.running = false; }
  start() {
    this.on = true; this.kick();
    this.watch ??= setInterval(() => { if (this.on && this.ws && Date.now() - this.last > SILENT) this.drop(this.ws); }, 5000);
  }
  stop() { this.on = false; this.asked = null; clearInterval(this.watch); this.watch = null; clearTimeout(this.polling); clearTimeout(this.again); const ws = this.ws; this.ws = null; ws?.close(); }
  /** Starts over right now. A line that slept or changed networks can look open and be dead, so it is never trusted. */
  kick() { if (!this.on) return; this.tries = 0; clearTimeout(this.again); const old = this.ws; this.ws = null; this.live = false; old?.close(); this.open(); if (!this.light) this.poll(); }
  open() {
    if (!this.on || document.hidden) return;
    const ws = this.ws = socket('/api/events' + (this.light ? '?watch' : ''), this.of);
    this.last = Date.now(); this.live = false;
    ws.onmessage = e => {
      if (ws !== this.ws) return;
      // What was asked before this arrived is older news.
      this.last = Date.now(); this.live = true; this.tries = 0; this.asked = null; const got = JSON.parse(e.data); if (!('ping' in got)) this.take(got);
    };
    ws.onclose = () => this.drop(ws);
    if (this.light) setTimeout(() => { if (ws === this.ws && !this.live) this.drop(ws); }, 8000);
  }
  drop(ws) {
    if (ws !== this.ws) return;
    this.ws = null; this.live = false; ws.close(); if (!this.on) return;
    clearTimeout(this.again); this.again = setTimeout(() => this.open(), Math.min(15000, 500 * 2 ** this.tries++) * (.75 + Math.random() / 2));
    this.poll();
  }
  take(state) { this.running = state.running; this.off = false; this.onstate(state); }
  async poll() {
    clearTimeout(this.polling); if (!this.on || document.hidden) return;
    const mine = this.asked = {};
    try { const got = await api('/api/state', { of: this.of, wait: 8000 }); if (this.on && mine === this.asked) this.take(got); }
    catch (e) { if (!this.on || mine !== this.asked || e.status === 401 || e.reason === 'unpaired') return; this.off = true; this.onoff(e.status ? e.message : null); }
    if (!this.light && (!this.live || this.off)) this.polling = setTimeout(() => this.poll(), this.off ? 3000 : this.running ? 700 : 1500);
  }
}
