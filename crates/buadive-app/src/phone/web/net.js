// Requests to the Mac, and the open line that says what Dive is doing.
import { device } from '/assets/system.js';
export class ApiError extends Error {
  constructor(message, status = 0, reason = null) { super(message); this.status = status; this.reason = reason; }
}
const refused = new Set();
/** Called with "unpaired" or "removed" when the Mac no longer knows this phone. */
export const onrefused = f => refused.add(f);

export async function api(path, { json, body, method = json !== undefined || body ? 'POST' : 'GET', wait = 15000, as = 'json', abort = new AbortController() } = {}) {
  let r, answer; const late = setTimeout(() => abort.abort(), wait);
  try {
    r = await fetch(path, { method, body: json !== undefined ? JSON.stringify(json) : body, signal: abort.signal,
      headers: { ...(method === 'POST' && { 'X-Dive': '1' }), ...(json !== undefined && { 'Content-Type': 'application/json' }) } });
    answer = r.ok && as === 'blob' ? await r.blob() : await r.json().catch(e => { if (e instanceof SyntaxError) return {}; throw e; });
  } catch { throw new ApiError(`Can't reach your ${device}.`); } finally { clearTimeout(late); }
  if (r.ok) return answer;
  if (r.status === 401) refused.forEach(f => f(answer.reason));
  throw new ApiError(answer.error || `Your ${device} didn't answer properly. Try again.`, r.status, answer.reason);
}
export const post = (path, json = {}, more) => api(path, { json, ...more });

const SILENT = 45000;
export class Link {
  constructor(onstate, onoff) { this.onstate = onstate; this.onoff = onoff; this.tries = 0; this.running = false; }
  start() {
    this.on = true; this.kick();
    this.watch ??= setInterval(() => { if (this.on && this.ws && Date.now() - this.last > SILENT) this.drop(this.ws); }, 5000);
  }
  stop() { this.on = false; clearTimeout(this.polling); clearTimeout(this.again); const ws = this.ws; this.ws = null; ws?.close(); }
  /** Starts over right now. A line that slept or changed networks can look open and be dead, so it is never trusted. */
  kick() { if (!this.on) return; this.tries = 0; clearTimeout(this.again); const old = this.ws; this.ws = null; this.live = false; old?.close(); this.open(); this.poll(); }
  open() {
    if (!this.on || document.hidden) return;
    const ws = this.ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/events`);
    this.last = Date.now(); this.live = false;
    ws.onmessage = e => {
      if (ws !== this.ws) return;
      // What was asked before this arrived is older news.
      this.last = Date.now(); this.live = true; this.tries = 0; this.asked = null; const got = JSON.parse(e.data); if (!('ping' in got)) this.take(got);
    };
    ws.onclose = () => this.drop(ws);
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
    try { const got = await api('/api/state', { wait: 8000 }); if (this.on && mine === this.asked) this.take(got); }
    catch (e) { if (!this.on || mine !== this.asked || e.status === 401) return; this.off = true; this.onoff(e.status ? e.message : null); }
    if (!this.live || this.off) this.polling = setTimeout(() => this.poll(), this.off ? 3000 : this.running ? 700 : 1500);
  }
}
