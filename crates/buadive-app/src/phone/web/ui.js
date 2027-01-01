// Icons, the ribbon and small text helpers.
const svg = d => `<svg class="i" viewBox="0 0 24 24" aria-hidden="true">${d}</svg>`;
export const I = {
  gear: svg('<path d="M4 7h9M19 7h1M4 17h1M11 17h9"/><circle cx="16" cy="7" r="2.6"/><circle cx="8" cy="17" r="2.6"/>'), back: svg('<path d="M15 5l-7 7 7 7"/>'),
  open: svg('<path d="M14 4h6v6M20 4l-7 7M10 20H4v-6M4 20l7-7"/>'), lock: svg('<rect x="5" y="11" width="14" height="9" rx="2.5"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>'), bin: svg('<path d="M5 7h14M10 7V4.500h4V7M7 7l.8 12.500h8.400L17 7M10.500 11v5M13.500 11v5"/>'),
  zoom: svg('<circle cx="11" cy="11" r="6.500"/><path d="M16 16l4.500 4.500M8.500 11h5M11 8.500v5"/>'), keys: svg('<rect x="3" y="6" width="18" height="12" rx="2.500"/><path d="M7 10h.01M10.300 10h.01M13.700 10h.01M17 10h.01M8 14h8"/>'),
  fit: svg('<circle cx="11" cy="11" r="6.500"/><path d="M16 16l4.500 4.500M8.500 11h5"/>'), hide: svg('<path d="M4 4l16 16M9.900 5.700A9.500 9.500 0 0 1 12 5.500c5 0 8 4 9 6.500a13 13 0 0 1-2.600 3.700M6.300 7.300A13 13 0 0 0 3 12c1 2.500 4 6.500 9 6.500a9.300 9.300 0 0 0 4-.9M10 10a2.900 2.900 0 0 0 4 4"/>'), show: svg('<path d="M3 12c1-2.500 4-6.500 9-6.500s8 4 9 6.500c-1 2.500-4 6.500-9 6.500S4 14.500 3 12z"/><circle cx="12" cy="12" r="2.900"/>'),
  pad: svg('<path d="M6 4l12.500 7.200-5.600 1.500-2.700 5.300z"/>'), touch: svg('<path d="M9.500 12.500V5.700a1.700 1.700 0 0 1 3.400 0v5l4.300.9a2.300 2.300 0 0 1 1.800 2.500l-.5 3.900a3 3 0 0 1-3 2.600h-3.200a3.500 3.500 0 0 1-2.900-1.500l-3-4.400a1.500 1.500 0 0 1 2.300-1.900z"/>'), space: svg('<path d="M4 10v4.500h16V10"/>'),
  esc: svg('<path d="M9 5H5v4M5 5l7 7"/><path d="M12 5.200A7 7 0 1 1 5.200 13"/>'), cmd: svg('<path d="M9 9h6v6H9zM9 9H6.500A2.500 2.500 0 1 1 9 6.500zM15 9V6.500A2.500 2.500 0 1 1 17.500 9zM15 15h2.500a2.500 2.500 0 1 1-2.500 2.500zM9 15v2.500A2.500 2.500 0 1 1 6.500 15z"/>'), send: svg('<path d="M12 19V5M6 11l6-6 6 6"/>'),
  play: svg('<path d="M8 5.500v13l10.500-6.500z"/>'), recent: svg('<path d="M4 6v4.500h4.500"/><path d="M4.500 10.500a8 8 0 1 1-.3 4"/><path d="M12 8v4.500l3 1.800"/>'), star: svg('<path d="M12 4l2.500 5.100 5.600.8-4 3.900.9 5.600-5-2.600-5 2.600.9-5.600-4-3.900 5.600-.8z"/>'), clip: svg('<path d="M9 5H7a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2"/><rect x="9" y="3.500" width="6" height="3.500" rx="1.200"/>'),
  pc: svg('<rect x="3" y="5" width="18" height="12" rx="2"/><path d="M9 20.500h6"/>'), plus: svg('<path d="M12 5v14M5 12h14"/>'),
  dots: svg('<path d="M12 5.500v.1M12 12v.1M12 18.500v.1" stroke-width="2.600"/>'), fold: svg('<path d="M6 9l6 6 6-6"/>'),
  edit: svg('<path d="M5 19l.8-3.800L16 5l3 3L8.800 18.200z"/>'), speak: svg('<path d="M5 9.500v5h3l4.500 4v-13L8 9.500zM16 9a4.200 4.200 0 0 1 0 6"/>'), next: svg('<path d="M9 5l7 7-7 7"/>'), up: svg('<path d="M12 15V4M8 8l4-4 4 4M5 14v5h14v-5"/>'), down: svg('<path d="M12 4v11M8 11l4 4 4-4M5 14v5h14v-5"/>'), phone: svg('<rect x="7" y="3" width="10" height="18" rx="2.500"/><path d="M11 18h2"/>'), check: svg('<path d="M5 12.500l4.500 4.500L19 7.500"/>'), warn: svg('<path d="M12 4l9 15.500H3zM12 10v4M12 16.800v.1"/>'), lines: svg('<path d="M5 7h14M5 12h10M5 17h12"/>') };
export const ARROW = '<svg viewBox="58 40 340 420" aria-hidden="true"><path fill="url(#dive)" d="M334 65C356 50 381 66 379 92 372 211 353 322 328 424 321 452 287 453 276 429L234 331C229 319 219 312 206 313L105 321C75 323 61 293 82 273 160 196 243 127 334 65Z"/><g class="eyes" fill="#09090b"><rect x="257" y="125" width="39" height="64" rx="19.500"/><rect x="312" y="125" width="39" height="64" rx="19.500"/></g></svg>';
/* When sound is sent: once at the end, or again and again. */
const rise = (x, i) => `<g class="u" style="--i:${i}"><path d="M${x} 13V1M${x - 5} 6l5-5 5 5"/></g>`, bars = (d, ...x) => `<svg viewBox="0 0 112 26" aria-hidden="true"><path class="bar" d="${d}"/>${x.map(rise).join('')}</svg>`;
export const AT_END = bars('M3 22H105', 105), AS_SAID = bars('M3 22H25M43 22H65M83 22H105', 25, 65, 105);

/* Dive's welcome-screen ribbon, moved by the voice. */
export function ribbon(c, t, level) {
  const w = c.clientWidth, h = c.clientHeight, d = 2; if (c.width !== w * d || c.height !== h * d) { c.width = w * d; c.height = h * d; }
  const g = c.getContext('2d'); g.setTransform(d * w / 1400, 0, 0, d * h / 400, 0, 0); g.clearRect(0, 0, 1400, 400); g.lineWidth = 3;
  const a = .35 + level * 1.1, y = v => 190 + (v - 200) * a, s = k => Math.sin(t * 1.9 + k) * 60 * level;
  for (let i = 0; i < 34; i++) { const u = i / 33, o = (.12 + .6 * Math.sin(u * Math.PI) ** 3).toFixed(3), l = g.createLinearGradient(0, 0, 1400, 0);
    for (const [p, r, k] of [[0, '201,127,253', 0], [.2, '169,115,251', o], [.42, '255,157,197', o], [.54, '255,205,146', o], [.7, '241,140,193', o], [.84, '120,231,206', o], [1, '120,234,212', 0]]) l.addColorStop(p, `rgba(${r},${k})`);
    g.strokeStyle = l; g.beginPath(); g.moveTo(0, y(220)); g.bezierCurveTo(280, y(130 + 175 * u + s(u * 3)), 415, y(490 - 510 * u + s(2 + u)), 667, y(224 - 45 * u)); g.bezierCurveTo(970, y(-105 + 478 * u + s(4 + u * 2)), 1050, y(337 - 144 * u + s(1)), 1400, y(182)); g.stroke(); }
}
export const clock = n => Math.floor(n / 60) + ':' + String(n % 60).padStart(2, '0');
export const esc = t => String(t ?? '').replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
export const many = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
export function ago(at) {
  const min = Math.floor((Date.now() - at) / 60000);
  if (min < 1) return 'just now';
  if (min < 60) return `${min} min ago`;
  if (min < 24 * 60) return `${many(Math.floor(min / 60), 'hour')} ago`;
  return new Date(at).toLocaleDateString('en-GB', { day: 'numeric', month: 'long' });
}
/** The day, or the time when that is today. `whole` gives both. */
export function since(at, whole) {
  const d = new Date(at), days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(at).setHours(0, 0, 0, 0)) / 864e5), time = d.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
  const day = days < 1 ? 'today' : days === 1 ? 'yesterday' : d.toLocaleDateString('en-GB', { day: 'numeric', month: 'long' }); return whole ? `${day}, ${time}` : days < 1 ? time : day;
}

const ua = navigator.userAgent;
export const native = window.DiveApp ?? null;
// An iPad calls itself a Mac.
export const ios = /iPhone|iPad|iPod/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1);
export const android = /Android/.test(ua);
export const installed = () => matchMedia('(display-mode: standalone)').matches || navigator.standalone === true;
export async function phoneName() {
  const model = await navigator.userAgentData?.getHighEntropyValues?.(['model']).then(v => v.model, () => '');
  return model || ua.match(/iPhone|iPad/)?.[0] || (ios ? 'iPad' : android ? 'Android phone' : 'Browser');
}
