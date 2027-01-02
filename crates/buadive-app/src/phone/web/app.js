import { I, ARROW, AT_END, AS_SAID, ribbon, clock, esc, many, ago, since, native, ios, android, installed, phoneName } from '/assets/ui.js';
import { api, post, onrefused, ApiError, Link, HOME, at, move, name } from '/assets/net.js';
import { Recorder, Outbox, left, LIMIT } from '/assets/recorder.js';
import { Live, QUIET } from '/assets/talk.js';
import { speak, hush, unlock } from '/assets/speech.js';
import { Zoom } from '/assets/zoom.js';
import { device, windows, runsOn, served } from '/assets/system.js';

const app = document.getElementById('app'), $ = q => app.querySelector(q), still = matchMedia('(prefers-reduced-motion:reduce)');
/** How far the finger goes up to lock, and left to cancel. */
const UP = 86, LEFT = 100, SLACK = 8;

function remembered(key, fallback) { try { return JSON.parse(localStorage.getItem('dive.' + key)) ?? fallback; } catch { return fallback; } }
function remember(key, value) { try { localStorage.setItem('dive.' + key, JSON.stringify(value)); } catch { /* a private window keeps nothing */ } }
const prefs = { text: true, aloud: false, awake: true, swap: false, hide: false, pad: true, land: true, hinted: false, setup: false, mode: 'tailscale', ...remembered('prefs', {}) };
const setPref = (k, v) => { prefs[k] = v; remember('prefs', prefs); };

const s = { screen: 'loading', state: null, off: false, why: null, rec: null, ready: false, aim: null, n: 0, dx: 0, dy: 0, mine: 0, starting: [], gone: new Set(), all: false, edit: false, away: null, say: null, sayNote: '', unread: null, seen: new Map(), saved: null, tidy: false, pair: null, models: null, live: null, draft: { text: '', fix: '' }, shot: null, shotWhy: null, join: null, found: null, order: false, words: null, fixing: null };

/* Control in landscape. An iPhone lets no page turn it, so on an upright phone Control is drawn sideways instead. */
const sideways = () => prefs.land && (ios || android);
/** Upright again for the keyboard and for sheets, which the phone draws its own way up. The narrow column beside the picture has no room for larger text, nor on the smallest phones. */
function turn() { app.classList.toggle('turned', sideways() && s.screen === 'live' && innerWidth < innerHeight && innerWidth >= 360 && measure.probe?.offsetHeight <= 17 && s.live?.kind !== 'signin' && !s.live?.keys && !app.querySelector('dialog[open]')); }
async function grip(on) { try { on ? await screen.orientation.lock('landscape') : screen.orientation.unlock(); } catch { /* refused: turn() draws it sideways */ } }
/** Where a finger is as the screen shows it. Only how far it goes matters. */
const spot = e => app.classList.contains('turned') ? { x: e.clientY, y: -e.clientX } : { x: e.clientX, y: e.clientY };

/** Locked, with no lock screen to show here either. A PC needs a helper for that. */
const shut = state => !!state?.locked && !state.unlockable;
const thread = () => s.state?.thread ?? { id: null, turns: [] }, last = () => thread().turns.at(-1), busy = () => !!(s.state?.running || inLine().length);

/* The computers this phone may use, in the user's order. `news` is what is known of each: the one on show keeps its own in `s`. */
let computers = remembered('computers', []); const news = new Map(), several = () => computers.length > 1, entry = (base = at()) => computers.find(c => c.base === base);
/** In a sentence. With only one there is nothing to tell apart. */
const mac = (base = at()) => several() && entry(base)?.name || `your ${device}`, Mac = base => mac(base).replace(/^your (Mac|PC)$/, 'Your $1'), nameOf = c => c?.name || `Your ${device}`;
name(of => s.join?.base === of ? s.join.name || 'that computer' : mac(of));
/** What only concerns one computer is remembered apart from the others. */
const own = key => at() === HOME ? key : key + ' ' + at();
function save() {
  remember('computers', computers); if (!native?.computers || prefs.mode === 'wifi') return;
  const told = JSON.stringify(computers.map(c => ({ base: c.base, name: nameOf(c), notify: c.notify !== false, current: c.base === at() }))); if (told !== save.told) try { native.computers(told); save.told = told; } catch (e) { console.warn(e); }
}

/* Drawing. A part changes only where its markup did, so typing, taps, focus and scrolling survive updates. */
let parts = {};
function morph(a, b) {
  if (a.nodeName !== b.nodeName || a.dataset?.act !== b.dataset?.act || a.dataset?.i !== b.dataset?.i) { a.replaceWith(b); return b; }
  if (a.nodeType !== 1) { if (a.data !== b.data) a.data = b.data; return a; }
  for (const { name } of [...a.attributes]) if (!b.hasAttribute(name)) a.removeAttribute(name);
  for (const { name, value } of b.attributes) if (a.getAttribute(name) !== value) { a.setAttribute(name, value); if (name === 'value' && a.value !== value) a.value = value; }
  if (a.type === 'checkbox') a.checked = b.checked;
  const old = [...a.childNodes], now = [...b.childNodes]; now.forEach((n, i) => old[i] ? morph(old[i], n) : a.append(n)); old.slice(now.length).forEach(n => n.remove()); return a;
}
function build(html, cls = 'scr') { parts = {}; $('.scr')?.remove(); app.insertAdjacentHTML('afterbegin', `<main class="${cls}">${html}</main>`); }
const slot = name => `<i data-part="${name}" hidden></i>`;
function part(name, html) {
  html ||= slot(name); if (parts[name]?.html === html) return parts[name].node;
  const old = parts[name]?.node ?? $(`[data-part="${name}"]`); if (!old) return null;
  const at = document.activeElement, focus = old.contains(at) && (at.dataset.act ? `[data-act="${at.dataset.act}"]` + (at.dataset.i ? `[data-i="${CSS.escape(at.dataset.i)}"]` : '') : at.name && `[name="${at.name}"]`), caret = focus && at.name ? [at.selectionStart, at.selectionEnd] : null;
  const t = document.createElement('template'); t.innerHTML = html.trim(); const node = morph(old, t.content.firstElementChild); parts[name] = { html, node };
  const to = focus && document.activeElement !== at && ((node.matches(focus) ? node : node.querySelector(focus)) ?? $('.talk')); if (to) { to.focus({ preventScroll: true }); if (caret) to.setSelectionRange?.(...caret); }
  return node;
}

const btn = (act, cls, label, i) => `<button type="button" class="${cls}" data-act="${act}"${i === undefined ? '' : ` data-i="${esc(i)}"`}>${label}</button>`;
const icon = (act, name, label, i, cls = '', more = '') => `<button type="button" class="ib ${cls}" data-act="${act}"${i === undefined ? '' : ` data-i="${esc(i)}"`} aria-label="${esc(label)}" ${more}>${I[name]}</button>`;
const tool = (act, name, glyph, more = '') => `<button type="button" class="tool" data-act="${act}" ${more}>${I[glyph]}${name}</button>`;
const mark_ = ARROW.replace('<svg ', '<svg class="mark" ');
const head = (title, right = '') => `<div class="head">${icon('back', 'back', 'Back', undefined, 'back')}<h1 tabindex="-1">${title}</h1><span class="gap"></span>${right}</div>`;
const fill = box => { if (box.elements.text.value !== s.draft.text) box.elements.text.value = s.draft.text; };
const steps = list => `<ol>${list.map(x => `<li><span>${x}</span></li>`).join('')}</ol>`;
const pad = (to, art, name, small) => `<button type="button" class="pad" data-act="mode" data-i="${to}">${art}<b>${name}</b><small>${small}</small></button>`;
const dock = () => `<div class="dock"><canvas></canvas><div class="pads" role="group" aria-label="How to talk">${pad('lock', AT_END, 'Record', 'Tap to send')}${pad('live', AS_SAID, 'Live', 'As you talk')}</div>
  <div class="sideL when w-idle">${slot('sideL')}</div><div class="sideR when w-idle">${slot('sideR')}</div>
  <div class="sideL when w-hold">${I.back}<span>Cancel</span></div><div class="sideL when w-lock"><button type="button" class="round" data-act="cancel" aria-label="Cancel recording">${I.bin}</button></div><div class="sideL when w-live">${slot('halt')}</div><div class="sideR when w-rec"><span class="time" role="timer" aria-live="off"></span></div>
  <button type="button" class="talk" aria-describedby="lab"><span class="ring"></span>${ARROW}</button><div class="lab" id="lab"></div></div>`;
const row = (act, title, small, i) => `<button type="button" class="li" data-act="${act}"${i === undefined ? '' : ` data-i="${esc(i)}"`}><span>${title}${small ? `<small>${small}</small>` : ''}</span>${I.next}</button>`;
const toggle = (k, title, small, on) => `<label class="set"><span>${title}<small>${small}</small></span><input type="checkbox" role="switch" data-set="${k}" ${on ? 'checked' : ''}></label>`;
const hero = (title, text, more = '', glyph = ARROW) => `<div class="hero">${glyph}<h2 tabindex="-1">${title}</h2><p>${text}</p>${more}</div>`;
const txt = () => `<form class="txt" data-form="text"><input name="text" autocomplete="off" enterkeyhint="send" placeholder="Type a command" aria-label="Type a command"><button class="ib" aria-label="Send">${I.send}</button></form>`;

const again = native ? btn('scan', 'wb', 'Scan the code') : '';
const readd = 'Open Dive in Safari, connect it there, then add it to your home screen again.';
const where = () => `in Dive on your ${device}, under Settings, Phone.`;
const screens = {
  loading: () => `<div class="head">${several() ? who() : `${mark_}<h1 class="app-t">BUA Dive</h1><span class="st" role="status">Connecting</span>`}</div><div class="${prefs.hide ? 'putaway' : 'pic'} sk"></div><div class="log" style="gap:10px"><div class="sk" style="height:16px;width:42%"></div><div class="sk" style="height:26px;width:70%"></div></div>${dock()}`,
  scan: () => hero(native || !installed() ? `Point your camera at the code on your ${device}` : 'Connect this phone', native ? `The code is ${where()}` : ios && installed() ? readd : "Use the phone's normal camera. The code opens Dive.", again, I.phone),
  pairing: () => hero('Connecting', `Asking your ${device} to let this phone in.`, '<p role="status" class="vh">Connecting</p>'),
  pair: () => hero(`Click Allow on your ${device}`, `Your ${device} should show the same number.`, `<div class="num">${esc(s.pair.number)}</div><p role="status">Waiting for your ${device}</p>`),
  denied: () => hero(`Your ${device} said no`, `Someone clicked Don't allow. To try again, scan the new code ${where()}`, again),
  expired: () => hero('This code has expired', ios && installed() ? readd : `Each code works once, for five minutes. Scan the new one ${where()}`, again),
  removed: () => hero('This phone was removed', ios && installed() ? `Someone removed it in Dive on your ${device}. ${readd}` : `Someone removed it in Dive on your ${device}. To connect again, scan the code under Settings, Phone.`, again),
  nopair: () => hero("Couldn't connect", esc(s.pair.error), btn('pair', 'wb', 'Try again')),
  install: () => ios ? `<div class="guide"><h2 tabindex="-1">Connected. Now add Dive to your home screen</h2><p>iPhone needs you to do this part.</p>${steps(['Tap <b>Share</b> in Safari', 'Choose <b>Add to Home Screen</b>', 'Tap <b>Add</b>, then open Dive from there within ten minutes'])}${btn('skip', 'gb', 'Not now')}</div>`
    : s.state?.android_app === false ? hero('Install Dive', 'It opens full screen from your home screen.', btn('webapp', 'wb go', 'Install') + btn('skip', 'quiet', 'Not now'))
      : hero('Install Dive', 'Get notified when Dive finishes or needs your approval.', `<a class="btn wb go" href="/app.apk" download="BUA-Dive.apk" data-act="apk">Install</a>${btn('skip', 'quiet', 'Continue in the browser')}`),
  apk: () => `${prefs.setup ? head('') : ''}<div class="guide"><h2 tabindex="-1">Downloading Dive</h2><p>It comes from your ${device}, not the Play Store, so Android asks you to confirm.</p>${steps(['Open the download when it finishes', 'If asked, allow installs from your browser', 'Tap <b>Install</b>, then come back here'])}<p>Dive opens already connected. You don't need to scan again.</p><div class="two" style="margin-top:20px">${btn('handoff', 'wb', 'Open Dive')}<a class="btn gb" href="/app.apk" download="BUA-Dive.apk">Download again</a></div><p class="note" role="status">${slot('apk')}</p></div>`,
  webapp: () => `<div class="guide"><h2 tabindex="-1">Add Dive to your home screen</h2><p>Your browser needs you to do this part.</p>${steps(["Open the browser's <b>⋮</b> menu", 'Tap <b>Add to Home screen</b>', 'Tap <b>Install</b> or <b>Add</b>'])}${btn('skip', 'gb', 'Done')}</div>`,
  perms: () => slot('perms'),
  main: () => slot('head') + slot('pic') + slot('ask') + slot('log') + slot('txt') + dock(),
  mic: () => slot('head') + slot('mic') + `<p class="note" style="margin:0 2px 10px">You can still type.</p>${txt().replace('class="txt"', 'class="txt" style="margin-bottom:18px"')}`,
  recent: () => head('Recent', btn('new', 'wb', 'New')) + slot('list'),
  thread: () => head('Earlier') + slot('list') + '<p class="note">This one is only for reading. New commands go to the conversation that is open now.</p>',
  saved: () => slot('head') + slot('list'),
  words: () => head('My words') + slot('list'),
  settings: () => head('Settings') + slot('list'),
  model: () => head('Speech model') + slot('list'),
  notif: () => head('Notifications') + slot('list'),
  pc: () => slot('head') + slot('list'),
  add: () => head('Add a computer') + slot('list'),
  join: () => head('Add a computer') + slot('join'),
  live: () => slot('head') + `<div class="view">${slot('over')}${slot('note')}${slot('said')}</div>` + slot('form') + slot('last') + dock(),
};
const CLASS = { loading: 'scr home2', main: 'scr home2', live: 'scr livescr' };
const DEPTH = { mic: 1, recent: 1, saved: 1, settings: 1, live: 1, thread: 2, model: 2, words: 2, notif: 2, apk: 2, webapp: 2, pc: 2, add: 2, join: 3 };
/** Screens that can only be left by doing what they say, so Back must not bring them up again. */
const BARRED = new Set(['loading', 'scan', 'pairing', 'pair', 'denied', 'expired', 'removed', 'nopair']);

function turnsHtml(turns, now) {
  // While Live is on, the words being said are what to look at.
  const n = now && s.rec === 'live' ? -1 : turns.length - 1;
  return turns.map((t, i) => {
    const end = now && i === turns.length - 1, fix = now && s.edit === t.id, text = fix ? '' : t.dive ?? (end && s.state?.running ? s.state.detail : '') ?? '';
    const acts = end && n >= 0 && t.dive && !busy() && !troubles().length && !s.off, kept = s.saved?.includes(t.you);
    return (now && s.away === t.id ? '<div class="away">While you were away</div>' : '') + `<div class="turn${i === n ? ' end' : ''}">${fix
      ? `<form class="fix" data-form="fix"><input name="text" value="${esc(s.draft.fix)}" autocomplete="off" enterkeyhint="send" aria-label="Edit your command"><div class="two"><button class="wb">Send again</button>${btn('edit', 'gb', 'Cancel')}</div></form>`
      : `<span class="q">${esc(t.you)}</span>`}${text ? `<p${text.length > 90 ? ' class="long"' : ''}>${esc(text)}</p>` : ''}${acts && !s.edit
      ? `<div class="acts">${btn('edit', '', I.edit + 'Edit')}<button type="button" data-act="star" aria-pressed="${!!kept}">${I.star}${kept ? 'Saved' : 'Save'}</button><button type="button" data-act="say" aria-pressed="${s.say === t.id}">${I.speak}${s.say === t.id ? 'Stop reading' : 'Read aloud'}</button></div>${s.sayNote ? `<small role="status">${esc(s.sayNote)}</small>` : ''}` : now && s.say === t.id ? `<div class="acts"><button type="button" data-act="say" aria-pressed="true">${I.speak}Stop reading</button></div>` : ''}</div>`;
  }).join('');
}

/* Messages on their way. What this phone still has to send and the Mac's queue are one list, matched by id. */
const STATUS = { sending: 'Sending', offline: 'Not sent yet', full: 'Waiting on this phone', hearing: 'Writing it down', waiting: 'Waiting', starting: 'Starting' };
const long = secs => clock(Math.max(1, Math.round(secs)));
function pending() {
  // The others wait for the first one.
  const [next] = out.ready, queue = (s.state?.queue ?? []).filter(q => !s.gone.has(q.id)), there = new Set(queue.map(q => q.id));
  return [...s.starting, ...queue.map(q => { const m = out.find(q.id); return { id: q.id, you: q.you ?? m?.text, secs: m?.secs, guess: m?.guess, state: q.state, why: q.reason, kept: m }; }),
    ...out.list.filter(m => !there.has(m.id) && !m.running).map(m => ({ id: m.id, you: m.text, secs: m.secs, guess: !s.off && !next?.stuck && m.guess, why: m.why, error: m.error, local: true,
      state: m.state === 'ready' ? next.full ? 'full' : s.off || next.stuck ? 'offline' : 'sending' : m.state !== 'sent' ? m.state : m.text === undefined ? 'hearing' : 'starting' }))];
}
const inLine = () => pending().filter(x => x.state in STATUS), troubles = () => pending().filter(x => !(x.state in STATUS));
const called = x => x.you ? esc(x.you) : x.guess ? esc(x.guess) : 'Voice message' + (x.secs ? ', ' + long(x.secs) : '');
function lineHtml() {
  const list = inLine(); if (!list.length) return ''; const many_ = list.length > 3, open = many_ && s.all;
  return (many_ ? `<button type="button" class="fold" data-act="fold" aria-expanded="${open}">${open ? `${list.length} messages` : `${list.length - 1} more waiting`}${I.fold}</button>` : '')
    + `<ul class="line" aria-label="Messages on their way">${(many_ && !open ? list.slice(-1) : list).map(x => `<li data-i="${esc(x.id)}"><span><b>${called(x)}</b><small>${STATUS[x.state]}</small></span>${x.state === 'starting' ? '' : icon('message', 'dots', `Options for ${x.you ?? 'voice message'}`, x.id)}</li>`).join('')}</ul>`;
}
/** Those that need an answer, together where the cause is the same. */
function groups() {
  const all = new Map(); for (const x of troubles()) { const key = x.state === 'cut' ? x.id : [x.local, x.why, x.error].join(); all.set(key, [...all.get(key) ?? [], x]); } return [...all.values()];
}
const canRetry = x => x.local || x.you || x.kept;
/** One that let this phone go takes nothing until it is added again. */
const lost = () => several() && !!news.get(at())?.gone;
function cards() {
  return groups().map(list => {
    const [x] = list, n = list.length, quote = n === 1 && x.you ? `<br>“${esc(x.you)}”` : '', safe = !list.some(x => x.local || x.kept) ? '' : n > 1 ? ' They are safe on this phone.' : x.you ? '' : ` Your ${long(x.secs)} recording is safe on this phone.`;
    const card = (title, text, yes, no = 'Remove') => `<div class="held" role="status" data-i="${esc(x.id)}"><b>${title}</b><span>${text}</span><div class="two">${yes && !lost() ? btn('resend', 'wb', n > 1 && yes === 'Try again' ? 'Try all again' : yes, x.id) : ''}${btn('drop', 'gb', n > 1 ? 'Remove all' : no, x.id)}</div></div>`;
    if (x.state === 'cut') return card('Recording was interrupted', `${x.why === 'mic' ? 'It stopped' : 'You left Dive'} after ${long(x.secs)}, so this may be only part of what you wanted to say.`, 'Send', 'Discard');
    if (x.why === 'silence') return card(n > 1 ? `Didn't catch ${n} messages` : "Didn't catch that", 'Hold the arrow and try again, a little closer to the phone.');
    if (x.why === 'stopped') return card(n > 1 ? `${n} messages were stopped` : 'Stopped before it started', `Dive has not done ${n > 1 ? 'them' : 'it'}.${quote}`, list.some(canRetry) && 'Try again');
    return card(n > 1 ? `Couldn't send ${n} messages` : "Couldn't send that", `${esc(x.error ?? x.why ?? 'Something went wrong.')}${safe}${quote}`, list.some(canRetry) && 'Try again');
  }).join('');
}
/** What is being said right now. */
const said = () => s.rec === 'live' ? `<p class="said${talking.words ? '' : ' idle'}">${esc(talking.words || 'Listening')}</p>` : '';
const reach = () => prefs.mode === 'wifi' ? `Check that this phone is on the same Wi-Fi as your ${device}. Your ${device} may also be asleep.` : `Check that this phone is online and Tailscale is connected. ${Mac()} may also be asleep.`;
/** The same where the others answer, so the phone itself is fine. */
const asleep = () => !others().some(answers) ? reach() : 'It may be asleep or not on Tailscale.' + (entry().seen ? ` Last seen ${since(entry().seen, true)}.` : '');

const others = () => computers.filter(c => c.base !== at()), answers = c => { const n = news.get(c.base); return !!n?.state && !n.off; };
function doing(c) {
  const mine = c.base === at(), n = news.get(c.base) ?? {}, state = mine ? s.state : n.state;
  if (n.gone) return { text: 'Not connected' }; if (mine ? s.off : n.off) return { text: 'Offline', off: true }; if (!state) return { text: 'Connecting' };
  if (state.approval) return { text: 'Needs your approval', asks: true }; if (state.running || mine && busy()) return { text: state.running ? state.activity : 'Starting', busy: true };
  return { text: state.locked ? 'Locked' : 'Ready' };
}
/** Which computer this is, and the way to another one. */
function who(state, small = true) {
  const c = entry(), d = doing(c), text = esc(state ?? d.text), n = others().filter(c => doing(c).asks).length;
  return `<h1 class="vh">${esc(nameOf(c))}</h1><button type="button" class="whoami" data-act="computers" aria-haspopup="dialog" aria-label="${esc(nameOf(c))}, ${text}. ${s.rec ? "You can't switch while you talk" : 'Switch computer'}${n ? `. ${n} other${n > 1 ? 's need' : ' needs'} you` : ''}" ${s.rec ? 'disabled' : ''}>${small ? mark_ : ''}<span><span class="nm"><i>${esc(nameOf(c))}</i>${s.rec ? '' : I.fold}${n ? `<b class="needs">${n}</b>` : ''}</span><small>${!state && d.busy ? '<i class="spin"></i>' : ''}<i>${text}</i></small></span></button><span class="vh" role="status">${text}</span>`;
}
const thumb = (c, d) => `<span class="th${d?.off ? ' off' : ''}">${c.pic && !prefs.hide ? `<img alt="" src="${esc(c.pic)}">` : I.pc}</span>`;
const pcRow = (c, act, right, more = '') => { const d = doing(c); return `<button type="button" class="pc" data-act="${act}" data-i="${esc(c.base)}" ${more}>${thumb(c, d)}<span class="tx">${esc(nameOf(c))}<small${d.asks ? ' class="y"' : ''}>${d.busy ? '<i class="spin"></i>' : ''}${d.off && c.seen ? 'Offline since ' + since(c.seen) : esc(d.text)}</small></span>${right}</button>`; };
/** The list in Settings. With one computer it only gains the way to add another. */
const group = () => `<div class="grph"><h2 class="grp">Computers</h2>${several() ? btn('order', '', s.order ? 'Done' : 'Edit') : ''}</div>${computers.map((c, i) => s.order && several() ? `<div class="pc">${thumb(c)}<span class="tx">${esc(nameOf(c))}</span>${i ? icon('lift', 'send', `Move ${nameOf(c)} up`, c.base) : ''}</div>` : pcRow(c, 'pc', I.next)).join('')}<button type="button" class="li" data-act="add"><span>Add a computer</span>${I.plus}</button>`;

/** The file comes from where the page does. */
const homeState = () => at() === HOME ? s.state : news.get(HOME)?.state;
/** The Android app: where to get it in a browser, and in the app itself only when the Mac has a newer one. */
function appCard() {
  const { android_app, android_version: apk } = homeState() ?? {}, card = (title, build, text, buttons) => `<section class="appcard" aria-label="${title}"><div class="who">${ARROW}<div><h2>${title}</h2>${build ? `<small>${build}</small>` : ''}</div></div><p>${text}</p>${buttons}</section>`;
  if (native) { const have = native.build?.() ?? 0; return apk && have < apk.build ? card('Update Dive for Android', have ? `You have build ${have}` : `You have version ${esc(native.version())}`, `${esc(Mac(HOME))} has a newer one: version ${esc(apk.version)}, build ${apk.build}.`, btn('update', 'wb', 'Update')) : ''; }
  return android && android_app ? card('Dive for Android', apk && `Version ${esc(apk.version)}, build ${apk.build}`, 'Get notified when Dive finishes or needs your approval.', `<a class="btn wb" href="/app.apk" download="BUA-Dive.apk" data-act="apk">Install the app</a>${btn('openapp', 'quiet', 'Already installed? Open it')}`) : '';
}
/** Which Dive this is, on the Mac and as the Android app, and whether the Mac has a newer app. */
function versions() {
  const app = s.state?.app, apk = homeState()?.android_version, line = (name, about, v) => `<div class="li ver"><span>${name}${about ? `<small>${about}</small>` : ''}</span><span class="val">${v}</span></div>`;
  const of = v => `${esc(v.version)}<small>Build ${v.build || 'unknown'}</small>`; let mine = '';
  if (native) { const build = native.build?.() ?? 0; mine = line('Android app', !apk ? '' : build >= apk.build ? 'Up to date' : 'Not the newest', of({ version: native.version(), build })); }
  else if (android && apk) mine = line('Android app', `Not in use here. This is the one ${esc(mac(HOME))} offers`, of(apk));
  return (app && !several() ? line(`BUA Dive on your ${device}`, native || at() !== HOME ? '' : 'This page comes from there', of(app)) : '') + mine;
}

const views = {
  main() {
    const list = thread().turns; if (s.edit && !list.some(t => t.id === s.edit)) s.edit = false;
    const old = $('.log'), before = parts.log?.html, short = e => e ? e.scrollHeight - e.scrollTop - e.clientHeight : 0, gap = short(old), low = s.rec === 'live' && short($('.scr')) < 40;
    part('head', homeHead());
    const locked = s.state?.locked, pcLocked = shut(s.state) && windows;
    if (!zoomable()) zoom.reset();
    const n = news.get(at()), control = locked ? I.lock + 'Unlock' : I.open + 'Control', named = `aria-label="${locked ? 'Unlock' : 'Control'} ${esc(mac())}"`, corner = (act, name, inner, cls = '') => `<button type="button" class="ctl ${cls}" data-act="${act}" ${name}><span>${inner}</span></button>`;
    const pic = part('pic', s.off ? `<div class="${prefs.hide ? 'putaway' : 'pic'} nopic">${n?.gone && several() ? `<b>This phone was removed</b><span class="why">Someone removed it on ${esc(mac())}. Your other computers still work.</span>` : `<b>Can't reach ${esc(mac())}</b><span class="why">${esc(s.why ?? (several() ? asleep() : reach()))}</span>`}</div>`
      : several() && !s.state ? `<div class="${prefs.hide ? 'putaway' : 'pic'} sk"></div>`
      : prefs.hide ? `<div class="putaway">${btn('unhide', 'unhide', I.show + 'Show screen')}${pcLocked ? '' : `<button type="button" data-act="live" ${named}>${control}</button>`}</div>`
      : `<div class="pic${s.shot ? zoom.on ? ' zoomed' : '' : ' nopic'}"${s.shot ? ` style="--r:${s.ratio}"` : ''}>${s.shot ? `<img class="shot" alt="" style="${zoom.style}" src="${s.shot}">` : `<span class="why">${esc(pcLocked ? `${Mac()} is locked. Unlock it there, or answer Windows if it asks for permission.` : s.shotWhy ?? (locked ? Mac() + ' is locked.' : 'Loading the picture'))}</span>`}${corner('hide', 'aria-label="Hide the screen"', I.hide + 'Hide', 'hide')}${corner('fit', 'aria-label="Show the whole picture"', I.fit + 'Fit', 'full')}${pcLocked ? '' : corner('live', named, control)}</div>`);
    // With large text one finger scrolls the page here, and without this it would take two fingers for that as well.
    pic.ontouchstart = pic.ontouchmove = e => { if (e.touches.length > 1 && e.cancelable) e.preventDefault(); };
    const a = s.state?.approval;
    part('ask', a && !s.off ? `<div class="ask" role="alert" data-i="${esc(a.id)}"><b>Dive needs your approval</b><span tabindex="0">${esc([a.action, a.target].filter(Boolean).join(': ') + (a.detail ? '\n' + a.detail : ''))}</span><div class="two">${btn('allow', 'wb', 'Allow', a.id)}${btn('deny', 'gb', 'Deny', a.id)}</div>${btn('live', 'see', `See it on ${esc(mac())}`)}</div>` : '');
    const asks = s.ask !== (s.ask = a?.id) && a, what = [s.mine, groups().length, s.edit, a?.id, s.rec && s.rec !== 'hold'].join(), after = lineHtml() + cards() + said();
    for (const x of troubles()) if (!s.seen.has(x.id)) s.seen.set(x.id, Date.now());
    const log = part('log', `<div class="log">${list.length || after ? turnsHtml(list, true) + after + (lost() ? again_() : '') : lost() ? again_() : several() && !s.state && s.off ? others().some(answers) ? '<div class="turn end"><p class="long">You can still use your other computers. Tap the name at the top.</p></div>' : '' : several() && !s.state ? '<div class="sk" style="height:16px;width:42%"></div><div class="sk" style="height:26px;width:70%"></div>' : '<div class="turn end"><p>What should Dive do?</p></div>'}</div>`);
    if ((asks || (what !== s.what || low) && !a) && app.classList.contains('big')) $('.scr').scrollTop = asks ? 0 : 1e6;
    const box = part('txt', prefs.text ? txt() : ''); box.hidden = !prefs.text || s.edit || !!(several() && n?.gone); if (prefs.text) fill(box);
    if (what !== s.what || gap < (parts.log.html === before ? 3 : 40)) log.scrollTop = 1e6; s.what = what;
    sides();
  },
  mic() {
    part('head', homeHead('No microphone'));
    const [title, body] = s.mic === 'NotFoundError' ? ["Dive can't find a microphone", `<p>Connect one or use another phone.</p>${btn('mic', 'wb', 'Check again')}`]
      : ["Dive can't use the microphone", native ? `<p>Android is blocking it. Open Dive's settings, tap <b>Permissions</b>, then <b>Microphone</b> and allow it.</p>${btn('phonesettings', 'wb', 'Open settings')}`
        : `<p>It's blocked for this page. To allow it:</p>${steps(ios ? ["Open the iPhone's <b>Settings</b>", 'Go to <b>Apps</b>, <b>Safari</b>, <b>Microphone</b>', 'Choose <b>Allow</b>, then come back'] : ["Open Chrome's <b>⋮</b> menu, then <b>Settings</b>", 'Go to <b>Site settings</b>, <b>Microphone</b>', 'Tap this page and choose <b>Allow</b>'])}${btn('mic', 'wb', 'Check again')}`];
    fill($('.txt')); part('mic', `<div class="guide"><h2 tabindex="-1">${title}</h2>${body.replace('</p><button', '</p><button style="margin-top:20px"')} ${btn('back', 'quiet', 'Back')}</div>`);
  },
  recent() {
    const t = s.threads;
    part('list', s.listError ? problem(s.listError, 'recent') : !t ? skeleton() : `<div class="list">${t.map(x => row(x.open ? 'open' : 'thread', `<b>${esc(x.title)}</b>`, `${many(x.count, 'command')}, ${x.running ? 'working now' : x.open ? 'open now' : ago(x.at)}`, x.id)).join('')}<p class="note">Includes what you said at ${several() ? esc(mac()) : `the ${device}`}. The list empties when Dive restarts.</p></div>`);
  },
  thread() { part('list', s.listError ? problem(s.listError, 'thread') : !s.past ? skeleton() : `<div class="log">${turnsHtml(s.past.turns, false)}</div>`); },
  saved() {
    const list = s.saved;
    part('head', head('Saved', list?.length ? btn('tidy', 'gb', s.tidy ? 'Done' : 'Edit') : ''));
    part('list', s.listError && !list ? problem(s.listError, 'saved') : !list ? skeleton() : !list.length ? '<div class="guide"><h2 tabindex="-1">Nothing saved yet</h2><p>After a command works, tap Save under the answer. It will be here on every phone you use.</p></div>'
      : `<div class="list">${list.map((t, i) => s.tidy ? `<div class="li">${icon('del', 'bin', 'Delete ' + t, i, 'danger')}<input data-name="${i}" value="${esc(t)}" maxlength="500" autocomplete="off" enterkeyhint="done" aria-label="Rename ${esc(t)}">${icon('rise', 'send', `Move ${t} up`, i, '', i ? '' : 'disabled style="opacity:.3"')}</div>`
        : `<button type="button" class="li" data-act="run" data-i="${i}"><span><b>${esc(t)}</b></span>${I.play}</button>`).join('')}${s.tidy ? '' : '<p class="note">Tap one to run it. Dive still asks for approval when it needs to.</p>'}</div>`);
  },
  words() {
    const w = s.words, pair = x => `<b>${esc(x.word ?? x.heard)}</b>${x.word && x.heard ? `<small>Instead of “${esc(x.heard)}”</small>` : ''}`;
    const fix = (x, i) => `<form class="li fix" data-form="word">${x ? `<small>Dive heard “${esc(x.heard)}”</small>` : ''}<input name="text" autocomplete="off" autocapitalize="off" spellcheck="false" enterkeyhint="done" maxlength="60" placeholder="The right spelling" aria-label="${x ? `The right spelling of ${esc(x.heard)}` : 'A word'}">${x ? '' : '<input name="heard" autocomplete="off" autocapitalize="off" spellcheck="false" enterkeyhint="done" maxlength="60" placeholder="Heard as (optional)" aria-label="What Dive hears instead, if anything">'}<div class="two"><button class="wb">Add</button>${btn('fix', 'gb', 'Cancel')}</div></form>`;
    part('list', s.listError && !w ? problem(s.listError, 'words') : !w ? skeleton() : `<div class="list"><p class="note">Names and tools Dive learns to spell your way. They stay on your ${device}.</p>
      ${w.suggestions.length ? `<h2 class="grp">Suggested</h2>${w.suggestions.map((x, i) => s.fixing === i ? fix(x, i) : `<div class="li word"><span>${pair(x)}${x.word ? '' : '<small>Dive heard this. What is it?</small>'}</span>${x.word ? `<button type="button" class="wb" data-act="learn" data-i="${i}" aria-label="Add ${esc(x.word)}">Add</button>` : `<button type="button" class="wb" data-act="fix" data-i="${i}" aria-label="Fix ${esc(x.heard)}">Fix</button>`}<button type="button" class="gb" data-act="pass" data-i="${i}" aria-label="Skip ${esc(x.heard ?? x.word)}">Skip</button></div>`).join('')}` : ''}
      <h2 class="grp">Your words</h2>${w.words.map((x, i) => `<div class="li word"><span><b>${esc(x.word)}</b>${x.heard.length || x.learned ? `<small>${[x.heard.length ? `Heard as ${esc(x.heard.join(', '))}` : '', x.learned ? 'Learned by Dive' : ''].filter(Boolean).join('. ')}</small>` : ''}</span>${icon('unlearn', 'bin', `Remove ${x.word}`, i, 'danger')}</div>`).join('') || '<p class="note">None yet. Dive adds them as it gets to know your words.</p>'}
      ${s.fixing === 'new' ? fix() : `<button type="button" class="li" data-act="fix" data-i="new"><span>Add a word</span>${I.next}</button>`}</div>`);
  },
  settings() {
    const alerts = native && notifying();
    part('list', `<div class="list">${several() ? group() + '<h2 class="grp">This phone</h2>' : ''}${appCard()}${toggle('text', 'Text box', 'Type commands as well as speaking', prefs.text)}${toggle('aloud', 'Read answers aloud', several() ? 'On this phone, never on your computers' : `On this phone, never on your ${device}`, prefs.aloud)}${toggle('awake', 'Keep screen on while Dive works', several() ? 'For the computer you are looking at' : 'So you see when it finishes', prefs.awake)}${ios || android ? toggle('land', 'Control in landscape', 'Turn the phone sideways for a bigger screen', prefs.land) : ''}${windows || s.state?.control && 'VideoDecoder' in window ? '' : toggle('swap', 'Swap ⌘ and ⌥', 'If they are the wrong way round on the live screen', prefs.swap)}${several() ? '' : row('model', 'Speech model', esc(s.state?.speech?.label ?? 'Not connected'))}${row('words', 'My words', several() ? `On ${esc(mac())}` : 'Names and tools, spelled your way')}${native ? row('notif', 'Notifications', native.notifications() !== 'on' ? 'Blocked by Android' : alerts.approvals && alerts.finished ? 'Approvals and finished tasks' : alerts.approvals ? 'Approvals only' : alerts.finished ? 'Finished tasks only' : 'Off') : ''}${!native && !installed() && (ios || android) ? row(ios ? 'install' : 'webapp', 'Add to home screen', 'Opens Dive full screen, like an app') : ''}
      ${several() ? versions() : `<h2 class="grp">Version</h2>${versions()}
      ${prefs.mode !== 'wifi' ? group() : `<h2 class="grp">Connected to</h2><div class="li"><span>${esc(s.phone?.mac || `Your ${device}`)}<small>On this Wi-Fi only</small></span></div><button type="button" class="li" data-act="bye"><span class="danger">Disconnect this phone</span></button>`}`}</div>`);
  },
  pc() {
    const c = entry(here()); if (!c) return; const state = stateOf(c.base), { gone } = news.get(c.base) ?? {};
    part('head', head(esc(nameOf(c))));
    part('list', `<div class="list">${gone ? `<div class="li"><span>Not connected<small>${c.base === HOME ? 'Scan the code there, under Settings, Phone, to add it again' : 'Someone removed this phone there'}</small></span>${c.base !== HOME ? btn('ask', 'wb', 'Add again', c.base) : native?.computers ? btn('scan', 'wb', 'Scan') : ''}</div>` : ''}<label class="field"><b>Name</b><small>Only on this phone</small><input data-called="${esc(c.base)}" value="${esc(nameOf(c))}" maxlength="40" autocomplete="off" enterkeyhint="done"></label>${native?.computers ? toggle('notify', 'Notify me from this computer', 'When it needs approval or finishes', c.notify !== false) : ''}${row('model', 'Speech model', esc(state?.speech?.label ?? 'Not connected'), c.base)}<div class="li"><span>Connection<small>Over Tailscale, from any network</small></span></div>${state?.app ? `<div class="li ver"><span>BUA Dive on it</span><span class="val">${esc(state.app.version)}<small>Build ${state.app.build || 'unknown'}</small></span></div>` : ''}<button type="button" class="li" data-act="bye" data-i="${esc(c.base)}"><span class="danger">Remove from this phone</span></button></div>`);
  },
  add() {
    const list = s.found?.filter(c => !entry(c.base));
    part('list', s.listError ? problem(s.listError, 'add') : !list ? skeleton() : `<div class="list">${list.length ? `<h2 class="grp top">Found on your Tailscale</h2>${list.map(c => `<div class="pc"><span class="th">${I.pc}</span><span class="tx">${esc(c.name)}<small>${c.old ? 'Update Dive there first' : 'Dive is open there'}</small></span>${c.old ? '' : `<button type="button" class="wb" data-act="ask" data-i="${esc(c.base)}" aria-label="Add ${esc(c.name)}">Add</button>`}</div>`).join('')}` : '<p class="note" role="status">No other computers with Dive found on your Tailscale.</p>'}${native?.computers ? row('scan', 'Scan a code', "If the computer isn't listed") : ''}<p class="note">${native && !native.computers ? 'Update the Dive app on this phone first. Yours can only use one computer.' : 'A computer is listed when Dive is open on it and its phone page is on, under Settings, Phone.'}</p></div>`);
  },
  join() {
    const j = s.join; if (!j) return; const the = esc(j.name || 'the computer'), again = btn('ask', 'wb', 'Try again', j.base);
    part('join', j.number && !j.end ? hero(`Click Allow on ${the}`, 'It should show the same number.', `<div class="num">${esc(j.number)}</div><p role="status">Waiting for ${the}</p>`)
      : !j.end ? hero('Connecting', `Asking ${the} to let this phone in.`, '<p role="status" class="vh">Connecting</p>')
      : j.end === 'denied' ? hero(`${the[0].toUpperCase() + the.slice(1)} said no`, "Someone clicked Don't allow.", j.code ? rescan() : again) : j.end === 'code' ? hero('This code has expired', `Each code works once, for five minutes. Scan the new one in Dive on ${the}, under Settings, Phone.`, rescan())
      : j.end === 'expired' ? hero('Nobody clicked Allow', `${the[0].toUpperCase() + the.slice(1)} showed the number for two minutes.`, j.code ? rescan() : again) : j.end === 'old' ? hero(`Update Dive on ${the} first`, "Its version can't be added to this phone yet.", j.code ? '' : again)
      : hero("Couldn't connect", esc(j.end), again));
  },
  model() {
    const sp = stateOf(here())?.speech;
    part('list', s.listError ? problem(s.listError, 'model') : !s.models ? skeleton() : `<div class="list" role="radiogroup" aria-label="Speech model">${s.models.map(m => sp?.download?.id === m.id
      ? `<div class="li"><span>${esc(m.label)}<small>Downloading to ${esc(mac(here()))}, ${Math.round(sp.download.percent)}%</small><div class="bar3" role="progressbar" aria-label="Download" aria-valuenow="${Math.round(sp.download.percent)}"><i style="width:${+sp.download.percent}%"></i></div></span>${btn('stopmodel', 'gb', 'Cancel')}</div>`
      : `<button type="button" class="li" role="radio" aria-checked="${m.active}" data-act="pick" data-i="${esc(m.id)}"><span>${esc(m.label)}<small>${sp?.error?.id === m.id ? `${esc(sp.error.message || 'Download failed.')} Tap to try again.` : esc(m.about) + (m.installed ? '' : ` Downloads ${m.mb} MB first.`)}</small></span><i class="rad"></i></button>`).join('')}<p class="note">This also changes the model Dive uses ${several() ? 'there' : `at the ${device}`}.${sp?.claude ? ` Claude Code dictation only hears ${several() ? esc(mac(here())) : `the ${device}`}, so your phone uses the model marked here.` : ''}</p></div>`);
  },
  notif() {
    const on = native.notifications(), a = notifying();
    part('list', `<div class="list">${on === 'on' ? '' : `<div class="li"><span>Android is blocking notifications<small>Allow them to hear from Dive</small></span>${on === 'blocked' ? btn('phonesettings', 'wb', 'Open settings') : btn('askalerts', 'wb', 'Allow')}</div>`}${toggle('approvals', 'Dive needs approval', 'Allow or deny from the notification', a.approvals)}${toggle('finished', 'Dive finished', "Only when Dive isn't open on this phone", a.finished)}<p class="note">Android also shows a small notice that Dive is connected. It keeps the connection open.</p></div>`);
  },
  perms() {
    const on = native.notifications(), back = native.background(), all = on === 'on' && back;
    part('perms', `<div class="guide"><h2 tabindex="-1">Let Dive reach you</h2><p>So you know when it finishes or needs your approval.</p><div style="margin:14px 0 22px"><div class="li"><span>Notifications<small>When Dive finishes or asks</small></span>${on === 'on' ? I.check : on === 'blocked' ? btn('phonesettings', 'wb', 'Settings') : btn('askalerts', 'wb', 'Allow')}</div><div class="li"><span>Run in the background<small>Keeps the connection to your ${device}. Uses some battery.</small></span>${back ? I.check : btn('askback', 'wb', 'Allow')}</div></div>${btn('skip', all ? 'wb' : 'gb', all ? 'Start using Dive' : 'Skip for now')}</div>`);
  },
  apk() { part('apk', s.apkNote ? `<span>${esc(s.apkNote)}</span>` : ''); },
  live() {
    const l = s.live; if (!l) return; const many_ = (s.state?.monitors?.length ?? 0) > 1, form = l.kind === 'signin', live = l.kind === 'live', main = $('.scr');
    main.classList.toggle('signin', form); main.classList.toggle('keys', !!l.keys);
    const seg = many_ ? `<div class="seg" role="group" aria-label="Monitor">${[['all', 'All', 'All monitors'], ...monitors().map((m, i) => [m.id, i + 1, 'Monitor ' + (i + 1)])].map(([id, n, name]) => `<button type="button" data-act="mon" data-i="${esc(id)}" aria-pressed="${String(l.mon) === String(id)}" aria-label="${name}">${n}</button>`).join('')}</div>` : '';
    const named = several() ? esc(mac()) : '', top = (title, right) => named ? `<div class="head hop">${icon('back', 'back', 'Back', undefined, 'back')}${who(undefined, false)}<span class="gap"></span>${right ?? ''}</div>` : head(title, right);
    part('head', form ? top('Control your Mac') : l.keys ? head(named || `Your ${device}`, btn('keys', 'wb', 'Done')) : top(live && many_ && !s.state?.locked ? `<span class="live-t">Your ${device}</span>` : `Your ${device}`, (live && s.state?.running && s.rec !== 'live' ? '<button type="button" class="ib" data-act="stop" aria-label="Stop"><i class="stopsq"></i></button>' : '') + (live && !s.state?.locked ? seg + icon('lock', 'lock', named ? 'Lock ' + mac() : `Lock ${device}`) : '')));
    const over = (title, text, act, more = '') => `<div class="state" role="status"><b>${title}</b><span>${text}</span>${btn('again', 'wb', act)}${more}</div>`;
    const setting = (title, text, name) => windows ? over(title, `Close Dive on ${esc(mac())}, open it again, then try again.`, 'Try again') : over(title, `On ${esc(mac())}, open System Settings, Privacy &amp; Security, ${name} and turn on BUA Dive. ${text}`, 'Try again', btn('sharing', 'quiet', 'Use Screen Sharing for now'));
    part('over', l.kind === 'connecting' ? `<div class="state" role="status"><i class="spin l"></i><b>Connecting to ${esc(mac())}</b></div>` : l.kind === 'lost' ? over('The live screen stopped', 'The connection dropped. You can still talk to Dive below.', 'Reconnect')
      : l.kind === 'broken' ? over("The live screen didn't open", `It could not be loaded from ${esc(mac(HOME))}.`, 'Try again') : l.kind === 'sharing-off' ? over('Screen Sharing is off', `On ${esc(mac())}, open System Settings, General, Sharing and turn on Screen Sharing.`, 'Try again') : l.kind === 'elsewhere' ? over('Control is open somewhere else', 'It was opened again on this phone, in another tab or in the app.', 'Use it here') : l.kind === 'no-recording' ? setting("Dive can't see your screen", 'Then open Dive again if macOS asks.', 'Screen &amp; System Audio Recording') : l.kind === 'no-access' ? setting("Dive can't use your mouse and keyboard", '', 'Accessibility')
      : l.kind === 'locked' ? over(`${esc(Mac())} is locked`, 'Unlock it there, or answer Windows if it asks for permission. Then you can control it from here.', 'Try again') : l.kind === 'not-allowed' ? over('Control is off for this phone', `Turn on Control for this phone in Dive on ${esc(mac())}, under Settings, Phone.`, 'Try again') : l.kind === 'no-picture' ? over(`${esc(Mac())} can't show its screen`, esc(l.why), 'Try again') : l.kind === 'unplayable' ? over("This phone can't show the live screen", esc(l.why), 'Try again') : l.weak ? '<div class="sent" role="status">Reconnecting</div>' : l.label ? `<div class="sent" role="status">${esc(l.label)}</div>` : l.why && !l.keys ? `<div class="sent why" role="status">Slow picture. ${esc(l.why)}</div>` : '');
    $('.view').hidden = form; part('note', notice() ? `<div class="sent now" role="status">${esc(notice())}</div>` : '');
    part('form', form ? `<form class="form" data-form="signin"><p>${l.locked || s.state?.locked ? esc(Mac()) + ' is locked. ' : ''}Sign in with the name and password you use on ${esc(mac())}.${l.locked || s.state?.locked ? ' Then you can unlock it here.' : 'VideoDecoder' in window && !l.plain ? ' This phone only needs it once.' : ''}</p><label>Name<input name="username" autocomplete="username" autocapitalize="none" autocorrect="off" spellcheck="false" required value="${esc(l.name)}"></label><label>Password<input name="password" type="password" autocomplete="current-password" required ${l.wrong ? 'aria-invalid="true" aria-describedby="bad"' : ''}></label>${l.wrong ? `<p class="bad" id="bad" role="alert">That name or password isn't right. Use the ones you unlock ${esc(mac())} with.</p>` : ''}<button class="wb">Connect</button><small>Dive doesn't save your name or password.</small></form>` : '');
    part('last', form || l.keys ? '' : `<div class="last"><span>${esc(lastLine())}</span></div>`);
    $('.dock').hidden = form || !!l.keys; part('said', s.rec === 'live' && l.kind === 'live' && !l.weak && !l.label ? `<div class="sent said">${esc(talking.words || 'Listening')}</div>` : ''); sides();
    // Without the dock nobody could see that it still listens.
    if (form && s.rec) { const live = s.rec === 'live'; cut(live ? 'left' : 'mic'); if (!live && notice()) tell(notice()); }
  },
};
const homeHead = state => several() ? `<div class="head">${who(state)}<span class="gap"></span>${icon('recent', 'recent', 'Recent')}${icon('settings', 'gear', 'Settings')}</div>` : `<div class="head">${mark_}<h1 class="app-t">BUA Dive</h1>${!state && busy() && !s.off ? `<span class="chip" role="status"><i class="spin"></i>${esc(s.state?.running ? s.state.activity : 'Starting')}</span>` : `<span class="st" role="status">${state ?? (s.off ? 'Offline' : s.state?.locked ? 'Locked' : 'Ready')}</span>`}<span class="gap"></span>${icon('recent', 'recent', 'Recent')}${icon('settings', 'gear', 'Settings')}</div>`;
const skeleton = () => `<div class="list" aria-busy="true">${[60, 45, 70].map(w => `<div class="li"><div class="sk" style="height:18px;width:${w}%"></div></div>`).join('')}</div>`;
const problem = (text, i) => `<div class="guide" role="alert"><h2 tabindex="-1">Couldn't load this</h2><p style="margin-bottom:20px">${esc(text)}</p>${btn('load', 'wb', 'Try again', i)}</div>`;
const notifying = () => { try { return { approvals: true, finished: true, ...JSON.parse(native.alerts()) }; } catch { return { approvals: true, finished: true }; } };
const monitors = () => [...(s.state?.monitors ?? [])].sort((a, b) => b.main - a.main);
function notice() {
  const all = troubles();
  if (all.some(x => x.state === 'cut')) return 'Recording was interrupted. Go back to send or discard it.';
  if (all.some(x => x.why !== 'silence')) return "Couldn't send that. Go back to try again.";
  if (all.length) return "Didn't catch that. Try again, a little closer to the phone.";
  return s.state?.approval ? 'Dive needs your approval. Go back to answer.' : '';
}
function lastLine() {
  if (notice()) return notice();
  if (s.state?.locked && !(windows && shut(s.state))) return (several() ? mac() : device) + ' locked. Tap Keys to type your password.';
  const t = last(), line = inLine(); if (line.length && !s.state?.running) return `${STATUS[line.at(-1).state]}${line.at(-1).you ? ': ' + line.at(-1).you : ''}`;
  return (line.length ? line.length + ' waiting. ' : '') + (t?.dive ?? ((s.state?.running && s.state.detail) || t?.you || ''));
}
function sides() {
  const l = s.live, live = s.screen === 'live' && l?.kind === 'live', off = !live && s.off;
  const stop = `<button type="button" class="round" data-act="stop" aria-label="Stop"><i class="stopsq"></i></button>`;
  part('sideL', live ? `<span style="display:contents">${tool('zoom', l.zoom ? 'Fit' : 'Zoom', 'zoom', `aria-pressed="${!!l.zoom}"`)}${tool('keys', 'Keys', 'keys')}<span class="mode" role="group" aria-label="How your finger works">${[['pad', 'Pad', 'Trackpad', true], ['touch', 'Touch', 'Touch', false]].map(([glyph, text, name, on]) => `<button type="button" data-act="hand" data-i="${glyph}" aria-label="${name}" aria-pressed="${prefs.pad === on}">${I[glyph]}${text}</button>`).join('')}</span></span>` : off ? '' : busy() ? stop : tool('saved', 'Saved', 'star'));
  part('sideR', live ? `<span style="display:contents">${tool('clip', 'Clipboard', 'clip')}${tool('esc', 'Esc', 'esc')}<button type="button" class="space" data-act="space">${I.space}Space</button></span>` : off ? '' : tool('clip', 'Clipboard', 'clip'));
  part('halt', s.rec === 'live' && busy() && !s.off ? '<button type="button" class="tool" data-act="stop"><i class="stopsq"></i>Stop task</button>' : '');
  paint();
}
function update() { turn(); views[s.screen]?.(); if (sheet?.open && sheet.about) fillMessage(); if (sheet?.open && sheet.list) fillComputers(); awake(); }

/* The talk button */
const rec = new Recorder(why => cut(why));
// A long recording on a slow line takes a while, and one that has stopped moving should start over.
// Each computer has its own, so one that can't be reached holds up nobody else's messages.
const boxes = new Map(); let stored = [];
function boxOf(of) {
  let box = boxes.get(of); if (box) return box;
  box = new Outbox(of, () => Mac(of), (m, sound, abort) => sound ? api('/api/voice?id=' + encodeURIComponent(m.id), { of, body: sound, abort, wait: 20000 + sound.byteLength / 25 }) : post('/api/text', { id: m.id, text: m.text }, { of, abort, wait: 20000 }),
    () => { talking.tidy(); settle(); update(); if (out.list.some(m => m.state === 'sent')) setTimeout(() => { settle(); update(); }, 4100); });
  box.paused = true; box.open(stored); boxes.set(of, box); return box;
}
/** The one of the computer on show. */
let out = boxOf(HOME);
const talking = new Live(rec, { waiting: () => [...boxes.values()].flatMap(box => box.ready), onwords: () => update(), onsentence: (m, whole) => { if (!s.edit && m.base === at()) sent(); boxOf(m.base).add(m, whole); update(); }, onend: why => why === 'quiet' ? cut(why) : over(why) });
const ends = () => ({ quiet: 'Live ended after two quiet minutes.', locked: `Live ended because ${mac()} is locked.`, mic: 'Live ended because something else took the microphone.', left: 'Live has ended.' });
/** Live can't go on. What was said is sent all the same, or waits on this phone. After two quiet minutes
 * words can only be left when the page slept in the middle of them, so then `cut` asks. */
function over(why) { tell(ends()[why]); release(true); }
/** Nobody reads what appears while the phone is away. */
function tell(text) { if (document.hidden) s.told = text; else toast(text); }
function paint() {
  const d = $('.dock'); if (!d) return;
  s.rec ? d.dataset.rec = s.rec : delete d.dataset.rec; const off = !s.state && !s.rec, near = s.aim === 'cancel' && s.n > .75; d.classList.toggle('near', near); d.classList.toggle('off', off);
  for (const [k, v] of [['--x', s.dx + 'px'], ['--y', s.dy + 'px'], ['--turn', ({ lock: -62, live: 14, cancel: -118 }[s.aim] ?? 0) * Math.min(1, s.n * 1.6) + 'deg']]) d.style.setProperty(k, v);
  const pads = d.querySelector('.pads'); pads.inert = !s.rec || s.rec === 'hold'; pads.classList.toggle('aim', s.aim === 'lock' || s.aim === 'live');
  for (const p of pads.children) { const mine = s.aim === p.dataset.i, on = String(s.rec === p.dataset.i); p.classList.toggle('hot', mine && s.n > .4); p.style.setProperty('--n', mine ? s.n : 0); if (p.ariaPressed !== on) p.ariaPressed = on; }
  const to = several() ? mac() : '', sec = Math.floor(s.rec === 'live' ? rec.total : rec.secs), left = Math.ceil(QUIET - talking.quiet), l = off ? to && news.get(at())?.gone ? 'Not connected' : to && s.off ? to + ' is offline' : s.off ? 'Reconnecting' : 'Connecting' : !s.rec ? s.off && s.screen === 'live' ? 'Reconnecting' : to ? 'Talk to ' + to : 'Hold or tap to talk' : !s.ready ? 'Starting the microphone' : near ? 'Let go to cancel' : s.rec === 'live' ? left <= 15 ? `Ends in ${many(Math.max(0, left), 'second')}` : 'Tap to finish' + (to && ' with ' + to) : sec >= LIMIT - 15 ? `Sends in ${LIMIT - sec} seconds` : s.rec === 'lock' ? 'Tap to send' + (to && ' to ' + to) : s.aim === 'live' && s.n > .3 ? 'Keep going for Live' : s.aim === 'lock' && s.n > .3 ? 'Keep going to lock' : 'Let go to send' + (to && ' to ' + to);
  for (const [q, text] of [['.time', clock(sec)], ['.lab', l]]) { const e = d.querySelector(q); if (e.textContent !== text) e.textContent = text; }
  const t = d.querySelector('.talk'), name = s.rec === 'lock' ? 'Send' + (to && ' to ' + to) : s.rec === 'live' ? 'Finish' : 'Talk to ' + (to || 'Dive'); t.disabled = off; if (t.ariaLabel !== name) t.ariaLabel = name;
}
function dance() {
  const t0 = performance.now(), mine = s.dance = {};
  (function move(now) {
    if (!s.rec || mine !== s.dance) return;
    const c = $('.dock canvas'); if (c) { if (s.ready && s.rec !== 'live' && rec.secs >= LIMIT - .4) release(true); if (still.matches) ribbon(c, 1.2, .6); else ribbon(c, (now - t0) / 1000, .08 + (s.ready ? rec.level() : 0)); paint(); }
    requestAnimationFrame(move);
  })(t0);
}
let from = null;
const level = () => { s.aim = null; s.n = s.dx = s.dy = 0; };
/** Goes on without the finger, or changes how: `lock` sends all of it at the next tap, `live` each sentence as it ends. */
function lock(to) {
  if (!s.rec || s.rec === to) return; s.rec = to; level(); buzz(to === 'live' ? [15, 60, 15] : 20);
  if (s.ready) to === 'live' ? goLive() : talking.keep(); update();
}
const goLive = () => s.state?.locked ? over('locked') : talking.begin();
async function press(how) {
  if (s.rec || !s.state) return;
  quiet(); explained(); s.rec = how; s.ready = s.late = false; level(); const mine = s.press = {}; update(); dance();
  if (!navigator.mediaDevices?.getUserMedia || !window.AudioWorkletNode) { s.rec = null; paint(); return toast("This browser can't record. Type instead, or use Chrome or Safari."); }
  try { await rec.open(); }
  catch (e) {
    console.warn(e); rec.close(); if (mine !== s.press || !s.rec) return; s.rec = null; from = null; awake(); paint();
    return /NotAllowed|Security|NotFound/.test(e.name) ? (s.mic = e.name, go('mic')) : toast('The microphone is busy. Close other apps that use it, then try again.');
  }
  if (mine !== s.press || document.hidden) { if (mine === s.press) { s.rec = null; paint(); } if (!s.rec) rec.rest(); return; }
  // The finger may be up again after the permission question.
  if (s.late) { rec.rest(); s.rec = null; paint(); awake(); return toast('The microphone is ready. Hold or tap to talk.'); }
  rec.start(); s.ready = true; buzz(20); if (s.rec === 'live') goLive(); else talking.hold(); paint();
}
function release(send) {
  if (!s.rec) return; const was = s.rec;
  from = null; level(); s.rec = null; s.spoke = Date.now();
  if (!s.ready) s.press = null; else if (was === 'live') talking.finish(); else if (send) { const { r, whole } = talking.send(); sent(); out.add(r, whole); announce('Sending'); } else talking.cancel();
  update(); aloud();
}
/** Half a command is never sent by itself: it waits for Send or Discard. */
function cut(why) {
  if (!s.rec) return; const was = s.rec; from = null; s.rec = null; level(); s.spoke = Date.now(); if (!s.ready) { s.press = null; return paint(); }
  if (was !== 'live') talking.leave(); const r = was === 'live' ? talking.broken(why) : rec.cut(why); if (was === 'live') tell(ends()[why]); if (r) out.keep(r); update(); aloud();
}
function sent() { s.mine++; s.away = null; s.edit = false; }
function run(text) { quiet(); sent(); out.write(text); if (s.screen !== 'main') go('main'); else update(); }
/** An explanation that has been read goes away with the next try. */
function explained() { for (const x of troubles()) if (x.why === 'silence' && Date.now() - (s.seen.get(x.id) ?? Date.now()) > 2000) remove(x); }

/** Compares the Mac's news with what this phone knows, so a message is always in one place: here, in the queue, or in the conversation. */
function follow(old, state) {
  const queue = state.queue ?? [], known = new Set(old.thread.turns.map(t => t.id)), stopped = old.running && !state.running;
  // What waited when the task was stopped is dropped with it.
  if (stopped) s.starting = [];
  // A Stop said in Live can come and go in the queue between two news, and no turn follows it.
  if (stopped) for (const m of out.list) if (m.state === 'sent' && /^\W*stop\W*$/i.test(m.guess ?? '')) m.running = true;
  for (const q of old.queue ?? []) if (q.state !== 'failed' && !s.gone.has(q.id) && !queue.some(x => x.id === q.id) && !stopped) {
    const x = { id: q.id, you: q.you, secs: out.find(q.id)?.secs, state: 'starting' }; s.starting.push(x); setTimeout(() => { if (s.starting.includes(x)) { began(x); update(); } }, 3000);
  }
  for (const t of state.thread.turns) if (!known.has(t.id)) {
    const x = s.starting.find(x => x.id === t.id) ?? s.starting.find(x => x.you === t.you) ?? s.starting[0]; if (x) { began(x); continue; }
    // One can come and go in the queue between two news. Then only its place in the order tells which it was.
    const mine = out.list.filter(m => m.tried && !m.running), m = mine.find(m => m.id === t.id || m.text === t.you) ?? mine.find(m => m.state === 'sent' && !m.text && !m.seen && !queue.some(q => q.id === m.id)); if (m) m.running = true;
  }
}
const began = x => s.starting = s.starting.filter(y => y !== x);
/** Lets go of what the Mac has taken over. One without `sentAt` was sent before this page opened. */
function settle() {
  if (!s.state) return; const queue = s.state.queue ?? [];
  // Live also catches coughs and doors. Nothing was said, so there is nothing to say about it.
  for (const q of queue) if (q.reason === 'silence' && out.find(q.id)?.unsure) s.gone.add(q.id);
  for (const q of queue) if (s.gone.has(q.id)) unqueue(q.id);
  for (const m of [...out.list]) {
    const q = queue.find(q => q.id === m.id); if (q) m.seen = true; if (m.state !== 'sent') continue;
    if (q ? q.state === 'waiting' || q.reason === 'silence' : m.running || m.seen || !m.sentAt || Date.now() - m.sentAt > 4000 || m.before && thread().turns.some(t => t.you === m.text && t.at > m.at - 30000)) out.drop(m.id);
  }
}
const asking = new Set();
async function unqueue(id, say, of = at()) {
  if (asking.has(id)) return; asking.add(id);
  try { await post('/api/queue', { id, do: 'remove' }, { of }); } catch (e) { if (say && e.status === 409) toast('Dive already started that.'); else if (say) { s.gone.delete(id); toast(e.message); } }
  asking.delete(id); update();
}
function remove(x, box = out) { const tried = box.find(x.id)?.tried; s.gone.add(x.id); box.drop(x.id); update(); if (!x.local) unqueue(x.id, true, box.base); else if (tried) unqueue(x.id, false, box.base); }

app.addEventListener('pointerdown', e => {
  const b = e.target.closest('.talk'); if (!b || b.disabled || e.button) return;
  if (s.rec && s.rec !== 'hold') { from = { send: true }; return; }
  if (s.rec) return; b.setPointerCapture(e.pointerId); from = { ...spot(e), at: e.timeStamp, id: e.pointerId }; press('hold');
});
app.addEventListener('pointermove', e => {
  if (!from || from.send || e.pointerId !== from.id || s.rec !== 'hold') return;
  const to = spot(e), up = from.y - to.y, side = to.x - from.x; level();
  if (-side > SLACK && up < -side / 2) { s.aim = 'cancel'; s.n = Math.min(1, -side / LEFT); s.dx = -s.n * 34; }
  // Straight up is Record, also from a thumb that leans a little.
  else if (up >= SLACK) { s.aim = side > up * .2 ? 'live' : 'lock'; s.n = Math.min(1, (up - SLACK) / (UP - SLACK)); s.dx = (s.aim === 'live' ? 24 : -24) * s.n; s.dy = -24 * s.n; }
  if (s.n === 1 && s.aim !== 'cancel') lock(s.aim); else paint();
});
app.addEventListener('pointerup', e => {
  s.pointer = Date.now(); const f = from; if (!f || (!f.send && e.pointerId !== f.id)) return; from = null; rec.wake();
  if (f.send) return e.target.closest('.talk') && release(true); if (s.rec !== 'hold') return; if (s.aim === 'cancel' && s.n > .75) return release(false);
  if (e.timeStamp - f.at < 300) return lock('lock');
  if (!s.ready) { s.late = true; return; } release(true);
});
// iPhone forgets between visits that it may speak by itself.
addEventListener('pointerup', () => { if (prefs.aloud) unlock(); }, { once: true });
app.addEventListener('pointercancel', () => { if (!from) return; from = null; if (s.rec !== 'hold') return; if (s.ready) cut('mic'); else s.late = true; });
app.addEventListener('contextmenu', e => { if (e.target.closest('.dock')) e.preventDefault(); });
app.addEventListener('keydown', e => {
  if (e.key === 'Escape' && s.rec) release(false);
  if (e.repeat && e.target.closest('.talk')) e.preventDefault();
  const to = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key]; if (to && e.target.matches('[role=radio]')) { e.preventDefault(); const all = [...app.querySelectorAll('[role=radio]')]; all[(all.indexOf(e.target) + to + all.length) % all.length].focus(); }
});

let lockHeld = null, lockWanted = false, lit = false;
async function awake() {
  const want = !!(s.rec || (prefs.awake && busy() && !s.off)); if (want !== lit) native?.keepAwake(lit = want); if (want === lockWanted) return; lockWanted = want;
  if (!want) { lockHeld?.release(); lockHeld = null; return; }
  try { const l = await navigator.wakeLock.request('screen'); if (lockWanted && !lockHeld) { lockHeld = l; l.onrelease = () => { if (lockHeld === l) { lockHeld = null; lockWanted = false; } }; } else l.release(); } catch { lockWanted = false; /* hidden page or low battery: the next change asks again */ }
}

/* Reading aloud */
function quiet() { hush(); s.say = null; s.sayNote = ''; }
async function read(t) {
  rec.leave(); quiet(); s.say = t.id; update(); const note = await speak(t.dive); if (s.say !== t.id) return; s.say = null; s.sayNote = note ?? ''; update(); aloud();
}
/** Only the newest answer, once nobody is talking. Recordings often follow each other, so it waits a moment after one. */
function aloud() {
  clearTimeout(s.soon); if (s.rec || s.say || !s.unread) return; const wait = (s.spoke ?? 0) + 1500 - Date.now(); if (wait > 0) { s.soon = setTimeout(aloud, wait); return; }
  const t = s.unread; s.unread = null; read(t);
}

/* What the Mac says */
const link = new Link(take, why => { const was = s.off; if (!was && entry()) { entry().seen = s.seenAt ?? entry().seen; save(); } s.off = true; s.why = why; talking.lose(); if (s.screen === 'loading') enter(); else if (!was || s.screen === 'main') update(); });
function take(state) {
  const old = s.state, first = !old, back = s.off; s.state = state; if (state.system) runsOn(state.system); s.off = false; s.seenAt = Date.now(); if (first) greet(state.system); Object.assign(newsOf(at()), { gone: null });
  if (at() === HOME && newer(state.version)) return;
  if (old) follow(old, state); settle(); if (back) talking.hurry(); if (state.locked && talking.on) over('locked');
  if (first) rec.warm()?.catch(() => {}); if (out.paused && !out.stopping) out.paused = false; if (back || first || (old.queue?.length ?? 0) > (state.queue?.length ?? 0)) out.hurry();
  // One that was put aside for another command has words too, but no result.
  const t = last(), done = thread().turns.findLast(x => x.dive != null && (x.ok != null || !state.running));
  if (s.fresh && !document.hidden) { s.fresh = false; s.away = awaySince(remembered(own('seen'), null)); }
  if (!document.hidden && t) remember(own('seen'), { id: t.id, done: t.dive != null, at: t.at });
  if (first) s.doneAt = t ? t.at - (t.dive == null) : 0;
  else if (done && done.at > s.doneAt) { s.doneAt = done.at; if (s.screen === 'main' || s.screen === 'live') announce(done.dive); if (prefs.aloud && !document.hidden) { s.unread = done; aloud(); } }
  if (state.approval && state.approval.id !== old?.approval?.id) { s.asked = Date.now(); buzz([40, 60, 40]); }
  if (s.screen === 'recent' && old && JSON.stringify([old.running, old.thread.id, old.thread.turns.length]) !== JSON.stringify([state.running, state.thread.id, state.thread.turns.length])) load.recent();
  if (s.live?.screen && JSON.stringify(state.monitors) !== JSON.stringify(old?.monitors)) { if (!monitors().some(m => m.id === s.live.mon) && s.live.mon !== 'all') s.live.mon = monitors()[0]?.id ?? 'all'; s.live.screen.setMonitors(state.monitors, s.live.mon); }
  s.live?.screen?.setControl(!!state.control, shut(state));
  if (s.screen === 'model' && here() === at() && old && JSON.stringify([old.speech.id, old.speech.download?.id]) !== JSON.stringify([state.speech.id, state.speech.download?.id])) load.model();
  if (back && s.live?.screen && ['live', 'lost'].includes(s.live.kind) && !s.live.screen.retry()) handlers.again();
  if (s.screen === 'loading') enter(); else update();
  if (first && !s.saved) api('/api/saved').then(got => { s.saved ??= got.items; update(); }, () => {});
}
function awaySince(seen) {
  const turns = thread().turns; if (!seen || !turns.length) return null;
  const i = turns.findIndex(t => t.id === seen.id);
  const from = i < 0 ? turns.find(t => t.at > seen.at) : !seen.done && turns[i].dive != null ? turns[i] : turns[i + 1]; return from?.id ?? null;
}
/** An updated Dive brings its own interface, so an open page starts over once it is idle. */
function newer(version) {
  const known = remembered('version', null); if (known === version) return false;
  if (known && (s.rec || rec.now || s.edit || [...boxes.values()].some(box => box.list.some(m => m.unstored)) || s.join || app.querySelector('dialog') || [...app.querySelectorAll('input:not([type=checkbox])')].some(i => i.value))) return false;
  remember('version', version); if (!known) return false; location.reload(); return true;
}
// Before the first touch the browser refuses, and writes an error each time.
const buzz = pattern => { if (navigator.userActivation?.hasBeenActive) navigator.vibrate?.(pattern); };
let line; function announce(text) { line.textContent = ''; setTimeout(() => line.textContent = text, 50); }

/* The Mac's picture */
const zoomable = () => !!s.shot && !s.off && !s.state?.locked && !prefs.hide;
const zoom = new Zoom(app, { ready: zoomable, open: () => { const b = $('.pic [data-act=live]'); if (b) act(b); }, rest: () => { if (zoom.pixels > 1280 && zoom.pixels > s.pixels) look(); } });
function forget(why = null) { if (s.shot) URL.revokeObjectURL(s.shot); s.shot = s.img = null; s.shotWhy = why; }
let looking, shooting;
/** Each picture costs the Mac one, so none is asked for that nobody would see. */
async function look() {
  clearTimeout(looking); shooting?.abort(); shooting = null; if (document.hidden || s.screen !== 'main' || prefs.hide) return; let wait = s.state?.running ? 1500 : 3000;
  if (!s.off && s.state && (!s.rec || s.rec === 'live') && !app.classList.contains('typing')) {
    const mine = shooting = new AbortController(), px = zoom.pixels, sharp = px > 1280;
    try {
      const blob = await api('/api/screen.jpg' + (sharp ? '?max=' + px : ''), { as: 'blob', wait: sharp ? 20000 : 10000, abort: mine }), img = new Image(); if (mine !== shooting || prefs.hide) return;
      const url = img.src = URL.createObjectURL(blob); await img.decode().catch(() => {}); if (mine !== shooting || prefs.hide) return URL.revokeObjectURL(url);
      // The picture that is ready takes the old one's place, so there is no moment without one.
      const old = s.shot; s.shot = url; s.img = img; s.pixels = px; s.ratio = img.naturalWidth / img.naturalHeight || 1.6; if (s.screen === 'main') { img.className = 'shot'; img.alt = ''; img.setAttribute('style', zoom.style); $('.shot')?.replaceWith(img); views.main(); } if (old) URL.revokeObjectURL(old);
    } catch (e) { if (mine !== shooting || prefs.hide) return; forget(e.status ? e.message : 'No picture right now'); if (s.screen === 'main') update(); }
  } else wait = 500;
  clearTimeout(looking); looking = setTimeout(look, wait);
}

/* Moving between screens. Back on the phone does the same as Back on the screen. */
function show(screen) {
  // Live goes on in the other place that has the button.
  if (s.rec && s.screen !== screen && !(s.rec === 'live' && ['main', 'live'].includes(screen))) cut('left');
  if (screen !== 'join') s.join = null; s.order = false; if (screen === 'settings') snap();
  if (s.screen === 'live' && screen !== 'live') { s.live?.screen?.close(); s.live = null; if (sideways()) grip(false); } if (s.screen === 'install' && ios && location.hash) history.replaceState(history.state, '', '/');
  app.querySelector('dialog')?.close(); zoom.reset(); const moved = s.screen !== screen, first = s.screen === 'loading'; s.screen = screen; s.edit = s.tidy = false; if (screen !== 'main') quiet();
  if (moved && screen === 'live' && sideways()) grip(true);
  build(screens[screen](), CLASS[screen]); screen === 'live' ? openLive() : update(); load[screen]?.();
  if (moved && !first) ($('h2[tabindex]') ?? $('.scr h1[tabindex]') ?? $('.talk'))?.focus({ preventScroll: true });
}
function go(screen) {
  const now = history.state?.depth ?? 0, to = DEPTH[screen] ?? 0;
  if (to > now) history.pushState({ screen, depth: to, ups: [...history.state?.ups ?? [], now] }, ''); else if (to < now) { s.next = screen; s.moving = Date.now(); return history.go(-hops(now, to)); } else history.replaceState({ screen, depth: to, ups: history.state?.ups }, '', location.hash.startsWith('#pair') && ios ? location.href : '/');
  show(screen);
}
/** Going straight from the main screen to a second-level one takes one step, not two. */
const hops = (now, to) => { const ups = history.state?.ups ?? []; return ups.length - Math.max(0, ups.findLastIndex(d => d <= to)) || 1; };
/** One step further, to a screen about one computer. */
function deeper(screen, more) { const { depth = 0, ups = [] } = history.state ?? {}; history.pushState({ screen, depth: depth + 1, ups: [...ups, depth], ...more }, ''); show(screen); }
const here = () => history.state?.base ?? at(), stateOf = base => base === at() ? s.state : news.get(base)?.state;
addEventListener('popstate', e => {
  if (wanted()) return;
  s.moving = 0;
  const open = app.querySelector('dialog'); const next = s.next; s.next = null; const to = next ?? e.state?.screen ?? 'main';
  if (open && !next && to === s.screen) return open.close(); if (BARRED.has(s.screen) && !next) return;
  if (next && (DEPTH[next] ?? 0) === (e.state?.depth ?? 0)) history.replaceState({ ...e.state, screen: next, depth: DEPTH[next] ?? 0 }, ''); show(to === 'join' ? 'add' : to === 'pc' && !entry(here()) ? 'settings' : screens[to] && !BARRED.has(to) || next ? to : 'main');
});

const load = {
  /** Only the newest question counts, so a slow answer never lands on another screen. */
  async list(name, path, keep, how) { const mine = s.loading = {}; s.listError = null; try { const got = await api(path, how); if (mine !== s.loading) return; keep(got); } catch (e) { if (mine !== s.loading) return; s.listError = e.message; } if (s.screen === name) update(); },
  recent: () => load.list('recent', '/api/threads', got => s.threads = got.threads),
  thread: () => { s.past = null; return load.list('thread', '/api/threads/' + encodeURIComponent(history.state.id), got => s.past = got); },
  saved: () => load.list('saved', '/api/saved', got => { if (!s.tidy) s.saved = got.items; }),
  words: () => { s.fixing = null; return load.list('words', '/api/words', got => s.words = got); },
  model: () => { if (s.modelsOf !== here()) s.models = null; s.modelsOf = here(); return load.list('model', '/api/models', got => s.models = got.models, { of: here() }); },
  settings: () => about(),
  add: () => { s.found = null; update(); return load.list('add', '/api/computers', got => s.found = got.computers, { of: asker(), wait: 10000 }); },
  main: () => look(),
  /** iPhone keeps a home screen app apart from Safari, so the address it saves carries its own way in. */
  install: async () => {
    if (!ios) return; document.querySelector('link[rel=manifest]')?.remove();
    try { const { url } = await post('/api/handoff', {}, { of: HOME }); if (s.screen === 'install') history.replaceState(history.state, '', '/#pair=' + encodeURIComponent(new URL(url).searchParams.get('code'))); } catch (e) { toast(e.message); }
  },
};

/* Connecting this phone */
async function pair() {
  show('pairing');
  try {
    const got = await post('/api/pair', { code: s.code, name: await phoneName() });
    if (got.state === 'allowed') return paired();
    s.pair = got; try { sessionStorage.setItem('dive.pair', JSON.stringify(got)); } catch { /* only a reload would miss it */ } waitForMac();
  } catch (e) { if (e.reason === 'expired' || e.status === 410) return show('expired'); s.pair = { error: e.status ? e.message : reach() }; show('nopair'); }
}
async function waitForMac() {
  show('pair'); const { id } = s.pair;
  for (;;) {
    let state; try { ({ state } = await api('/api/pair/' + encodeURIComponent(id), { wait: 8000 })); } catch (e) { if (e.status === 404 || e.status === 410) state = 'expired'; }
    if (state && state !== 'waiting') { try { sessionStorage.removeItem('dive.pair'); } catch { /* nothing to remove */ } return state === 'allowed' ? paired() : show(state); }
    await new Promise(done => setTimeout(done, 1000));
  }
}
async function paired() { s.code = null; s.state = null; s.off = false; s.fresh = true; show('loading'); link.start(); }
/** The first screen after the Mac answered, or didn't. */
function enter() {
  const setup = !prefs.setup && !s.off && (native ? native.notifications() !== 'on' || !native.background() : (ios || android) && !installed());
  history.replaceState({ screen: 'main', depth: 0 }, '', '/'); show(setup ? native ? 'perms' : 'install' : 'main');
}
onrefused((reason, of) => { if (several() || of !== at()) return refuse(reason, of); if (BARRED.has(s.screen) && s.screen !== 'loading') return; if (s.code) return; link.stop(); s.state = null; cut('left'); disown(); computers = []; save(); relocate(HOME, false); history.replaceState({ screen: 'main', depth: 0 }, '', '/'); show(reason === 'removed' ? 'removed' : 'scan'); });

/** What was meant for this Mac must not run by itself on the next one. */
function disown(box = out) { box.paused = true; if (box === out) s.starting = []; box.fail(box.ready, 'This phone was disconnected before it was sent.'); }

/* Several computers */
/** A computer that works belongs in the list, also one from before there was a list. Its name can change there. */
async function about() {
  const of = at();
  try {
    const got = await api('/api/phone', { of }), c = entry(of); if (of === at()) s.phone = got; if (of === HOME) setPref('mode', got.mode);
    if (c && got.mac) { if (!c.name || c.name === c.mac) c.name = got.mac; c.mac = got.mac; } save(); if (['settings', 'pc', 'main'].includes(s.screen)) update();
  } catch { /* the last known answer stays */ }
}
function greet(os) { let c = entry(); if (!c) { c = { base: at(), name: '', os: null, pic: null }; computers.push(c); } if (os) c.os = os; c.seen = Date.now(); save(); if (!c.name) about(); }
function newsOf(base) {
  let n = news.get(base); if (n) return n; news.set(base, n = {});
  n.link = new Link(state => {
    const c = entry(base), old = n.state, back = n.off !== false; if (!c || base === at()) return; Object.assign(n, { state, off: false, gone: null }); c.seen = Date.now();
    if (base === HOME && newer(state.version)) return;
    const box = boxOf(base); if (box.paused && !box.stopping || back) { box.paused = !!box.stopping; box.hurry(); }
    if (s.screen === 'model' && here() === base && old && JSON.stringify([old.speech.id, old.speech.download?.id]) !== JSON.stringify([state.speech.id, state.speech.download?.id])) load.model();
    update();
  }, () => { if (base === at()) return; if (!n.off) save(); n.off = true; update(); }, base, true); return n;
}
/** Keeps an eye on the others while somebody looks. `all` also asks those that had let this phone go. */
function watch(all) {
  for (const c of computers) newsOf(c.base);
  for (const [base, { link, gone }] of news) if (several() && base !== at() && entry(base) && !document.hidden && (all || !gone)) { if (!link.on) link.start(); } else link.stop();
}
/** A small copy of the last picture, for the lists. */
function snap(c = entry()) {
  if (!s.img || !c || prefs.mode === 'wifi') return; const small = document.createElement('canvas'), { naturalWidth: w, naturalHeight: h } = s.img, k = Math.max(164 / w, 104 / h); small.width = 164; small.height = 104;
  small.getContext('2d').drawImage(s.img, (164 - w * k) / 2, (104 - h * k) / 2, w * k, h * k); c.pic = small.toDataURL('image/jpeg', .7); save();
}
const drafts = new Map();
/** Puts another computer on show. Nothing of the one before stays, and answers it still owes find nobody. */
function relocate(base, known = true) {
  const old = at(), n = news.get(base), was = s.screen; if (entry(old) && base !== old) { snap(); Object.assign(newsOf(old), { state: s.state, off: s.off }); entry(old).seen = s.seenAt ?? entry(old).seen; } drafts.set(old, s.draft);
  link.stop(); quiet(); s.live?.screen?.close(); forget(); zoom.reset(); clearTimeout(looking); shooting?.abort(); shooting = null; clearTimeout(s.soon); going.clear(); pasting = false; keeping = Promise.resolve();
  Object.assign(s, { live: null, state: null, off: false, why: null, starting: [], gone: new Set(), all: false, edit: false, away: null, unread: null, seen: new Map(), saved: null, tidy: false, words: null, fixing: null, threads: null, past: null, models: null, listError: null, loading: {}, keeping: {}, phone: null, ask: null, asked: 0, what: null, doneAt: 0, seenAt: null, pixels: 0, fresh: true, draft: drafts.get(base) ?? { text: '', fix: '' } });
  move(base); runsOn(entry()?.os ?? served); link.of = base; out = boxOf(base); if (entry(base)) { remember('at', base); save(); }
  // Nothing may be drawn before the next screen is there.
  s.screen = null; if (known && n?.link.live && n.state && !n.off) take(n.state); else if (known && (n?.off || n?.gone)) s.off = true; s.screen = was; watch();
  if (known && !n?.gone) link.start();
}
function switchTo(base) {
  if (base === at() || !entry(base)) return sheet?.close(); if (s.rec) return toast('Finish talking first, then switch.');
  // A field tells what was typed when it is left, and that is for the computer it was typed for.
  document.activeElement?.blur(); const was = s.screen; relocate(base); sheet?.close();
  if (was === 'loading') s.state || s.off ? enter() : show('loading'); else if (was === 'live' && s.state) show('live'); else go('main');
  $('.whoami')?.focus({ preventScroll: true }); announce(`${mac()}, ${doing(entry()).text}`);
}
/** `#at=` in the address says which computer a notification was from. */
function wanted() { const base = location.hash.match(/^#at=(.+)/)?.[1]; try { return base && decodeURIComponent(base); } catch { return null; } }
addEventListener('hashchange', () => { const base = wanted(); if (!base) return; history.replaceState({ screen: 'main', depth: 0 }, '', '/'); if (!entry(base)) return; if (base !== at()) return switchTo(base); if (!s.rec && !['main', 'live', 'loading'].includes(s.screen)) go('main'); });
function refuse(reason, of) {
  if (!entry(of)) return; const n = newsOf(of); if (!n.gone) disown(boxOf(of)); Object.assign(n, { gone: reason ?? 'unpaired', state: null }); n.link.stop(); if (of !== at()) return update();
  link.stop(); cut('left'); s.state = null; s.off = true; if (s.screen === 'loading') enter(); else if (['main', 'settings', 'pc', 'add', 'join', 'notif'].includes(s.screen)) update(); else go('main');
}
const again_ = () => `<div class="two">${at() !== HOME ? btn('ask', 'wb', 'Add again', at()) : native?.computers ? btn('scan', 'wb', 'Scan the code') : ''}${btn('bye', 'gb', 'Remove from this phone', at())}</div>${at() === HOME ? '<p class="note" style="margin:0">To add it again, scan the code in Dive there, under Settings, Phone.</p>' : ''}`;
const rescan = () => native?.computers ? btn('scan', 'wb', 'Scan the code') : '', net = base => new URL(base).hostname.split('.').slice(1).join('.');
/** Which one can say what other computers there are. */
const asker = () => entry() && !s.off ? at() : others().find(answers)?.base ?? at();
/** Its question is there for two minutes, also when the page is loaded again meanwhile. */
function hold(got) { join.waiting = got; try { got ? sessionStorage.setItem('dive.join', JSON.stringify(got)) : sessionStorage.removeItem('dive.join'); } catch { /* only a reload would miss it */ } }
/** Asks a computer to let this phone in: with its code, or else it shows the question by itself. */
async function join(c) {
  if (s.rec) return toast('Finish talking first, then add it.');
  const j = { ...s.found?.find(x => x.base === c.base), ...entry(c.base) && { name: entry(c.base).name }, ...c }, end = why => { if (s.join === j) { j.end = why; update(); } }, waiting = [join.waiting].find(w => w?.base === c.base && (!c.code || c.code === w.code) && Date.now() - w.at < 110000);
  if (s.screen === 'join') { s.join = j; update(); } else { s.join = j; deeper('join'); }
  try {
    const hello = await api('/api/hello', { of: j.base, wait: 8000 }).catch(e => { if (e.status === 404) throw e; return null; }); if (s.join !== j) return; if (hello) { j.name ||= hello.name; j.os = hello.os; update(); }
    // Its question is still on the screen there, and a second one would only be refused.
    const got = waiting || await post('/api/pair', { ...(j.code ? { code: j.code } : { ask: true }), name: await phoneName() }, { of: j.base }); if (got.state === 'waiting') hold({ ...got, base: j.base, name: j.name, code: j.code, at: waiting?.at ?? Date.now() });
    if (s.join !== j) return; if (got.state === 'allowed') return joined(j); j.number = got.number; update();
    for (;;) {
      let state; try { ({ state } = await api('/api/pair/' + encodeURIComponent(got.id), { of: j.base, wait: 8000 })); } catch (e) { if (e.status === 404 || e.status === 410) state = 'expired'; }
      if (s.join !== j) return; if (state && state !== 'waiting') { hold(null); return state === 'allowed' ? joined(j) : end(state); } await new Promise(done => setTimeout(done, 1000)); if (s.join !== j) return;
    }
  } catch (e) {
    if (e.reason === 'expired' || e.status === 410) return end('code'); if (e.reason === 'busy') return end(`${j.name || 'That computer'} is already showing a number. Answer that one there, or try again in two minutes.`);
// The page can't tell an older Dive from none, but the other computers can.
    const old = !e.status && (await api('/api/computers', { of: asker(), wait: 10000 }).catch(() => null))?.computers.find(x => x.base === j.base && x.old); if (old) j.name ||= old.name;
    end(old || e.status === 404 ? 'old' : e.status ? e.message : `${e.message} Check that it is awake and connected to Tailscale, and that Dive is open and up to date there.`);
  }
}
function joined(j) {
  const c = entry(j.base); if (c) c.os = j.os ?? c.os; else computers.push({ base: j.base, name: j.name || '', mac: j.name || '', os: j.os ?? null, pic: null, seen: Date.now() });
  Object.assign(newsOf(j.base), { gone: null, off: false, state: null }); relocate(j.base); go('main'); toast(`${nameOf(entry())} added`);
}
/** The Android app hands over what it scanned, or a link that was opened in it. */
window.diveAppLink = ({ base, code }) => {
  let url; try { url = new URL(base); } catch { return toast("That isn't a code from Dive."); } base = url.origin;
  if (url.protocol !== location.protocol || url.protocol === 'https:' && url.port !== '8443' || net(base) !== net(HOME)) return toast('That computer is not on your Tailscale.');
  entry(base) && !news.get(base)?.gone ? switchTo(base) : join({ base, code });
};
/** Another tab has changed the list. */
addEventListener('storage', e => { if (e.key !== 'dive.computers') return; computers = remembered('computers', []); if (computers.length && !entry()) return location.reload(); watch(); update(); });

/* The live screen */
async function openLive() {
  s.live?.screen?.close(); const l = s.live = { kind: 'connecting', mon: monitors()[0]?.id ?? 'all' }; update();
  if (sharingOff()) { l.kind = 'sharing-off'; return update(); }
  try {
    const { LiveScreen } = await import('/assets/live.js'); if (s.live !== l) return;
    l.screen = new LiveScreen($('.view'), {
      onstatus: ({ kind, wrong, weak, locked, why }) => { if (s.live !== l) return; const was = l.kind; l.kind = kind; l.wrong = !!wrong; l.weak = !!weak; l.locked = !!locked; l.why = why; if (kind !== 'live') { if (l.keys) keys(false); l.zoom = false; } update(); if (kind === 'live' && was !== 'live' && prefs.pad && !prefs.hinted) { setPref('hinted', true); say('Slide to move, 2-finger tap to right-click', 5000); } if (kind === 'signin' && was !== 'signin') $(wrong ? '.form [type=password]' : '.form input')?.focus(); },
      onzoom: on => { if (s.live === l) { l.zoom = on; update(); } },
      onsent: label => { if (s.live === l) say(label); },
      onrefused: () => toast("Windows doesn't let Dive click or type in the program in front, because it runs as administrator."),
      name: several() ? mac() : undefined,
    });
    l.screen.setSwap(prefs.swap); l.screen.setTrackpad(prefs.pad); l.screen.setControl(!!s.state?.control, shut(s.state)); l.screen.setMonitors(s.state?.monitors ?? [], l.mon); l.screen.connect();
  } catch (e) { console.warn(e); if (s.live === l) { l.kind = 'broken'; update(); } }
}
/** With the fast picture nothing depends on Screen Sharing. */
const sharingOff = () => !windows && s.state?.screen_sharing === false && !(s.state.control && !s.state.locked && 'VideoDecoder' in window);
function say(label, time = 1500) {
  const l = s.live; clearTimeout(l.fading); l.label = label; update(); l.fading = setTimeout(() => { l.label = ''; if (s.live === l) update(); }, time);
}
function keys(on) {
  const l = s.live; l.keys = on; if (on) { const rows = l.screen.keyRows(); l.rows = rows; $('.scr').append(rows); } else { l.screen.hideKeys(); l.rows?.remove(); } update();
}

/* Sheets */
let sheet;
function fillMessage() {
  const x = inLine().find(x => x.id === sheet.about); if (!x || x.state === 'starting') return sheet.close();
  const html = `<h2 id="sheet-t" tabindex="-1" autofocus>${x.you ? STATUS[x.state] : called(x)}</h2><p class="words">${x.you ? esc(x.you) : STATUS[x.state]}</p><div class="two">${!x.local && x.state === 'waiting' ? btn('now', 'wb', 'Do it now', x.id) : ''}${btn('remove', 'gb', 'Remove', x.id)}${btn('shut', 'gb', 'Cancel')}</div>`;
  if (html === sheet.html) return; const inside = sheet.contains(document.activeElement); sheet.innerHTML = sheet.html = html; if (inside) sheet.querySelector('h2').focus();
}
function fillComputers() {
  const html = `<div><h2 id="sheet-t" tabindex="-1" autofocus>Computers</h2><div role="radiogroup" aria-label="Computer to control">${computers.map(c => pcRow(c, 'pick_', c.base === at() ? I.check : '', `role="radio" aria-checked="${c.base === at()}"`)).join('')}</div><div class="two">${btn('add', 'gb', 'Add a computer')}${btn('settings', 'gb', 'Manage')}</div></div>`;
  if (html === sheet.html) return; sheet.html = html; if (!sheet.firstElementChild) return sheet.innerHTML = html; const t = document.createElement('template'); t.innerHTML = html; morph(sheet.firstElementChild, t.content.firstElementChild);
}
function openSheet(kind, note = '', text = null) {
  const to = several() ? esc(mac()) : device;
  sheet?.remove(); sheet = document.createElement('dialog'); sheet.className = 'sheet'; sheet.setAttribute('aria-labelledby', 'sheet-t');
  if (kind === 'message') { sheet.about = text; fillMessage(); } else if (kind === 'computers') { sheet.list = true; fillComputers(); } else sheet.innerHTML = kind === 'bye' && text ? `<h2 id="sheet-t" tabindex="-1" autofocus>Remove ${esc(nameOf(entry(text)))}?</h2><p>${several() ? `This phone can no longer control it. To add it again, ${text === HOME ? 'scan its code' : 'click Allow on it'}. Your other computers stay.` : "To use Dive here again, you'll need to scan a new code there."}</p>${note ? `<p class="bad" role="alert">${esc(note)}</p>` : ''}<div class="two">${btn('disconnect', 'wb', 'Remove', text)}${btn('shut', 'gb', 'Cancel')}</div>`
    : kind === 'bye' ? `<h2 id="sheet-t" tabindex="-1" autofocus>Disconnect this phone?</h2><p>To use Dive here again, you'll need to scan a new code at your ${device}.</p>${note ? `<p class="bad" role="alert">${esc(note)}</p>` : ''}<div class="two">${btn('disconnect', 'wb', 'Disconnect')}${btn('shut', 'gb', 'Cancel')}</div>`
    : `<h2 id="sheet-t" tabindex="-1" autofocus>Clipboard</h2>${note ? `<p class="bad" role="alert">${esc(note)}</p>` : ''}${kind === 'byhand' ? `<form data-form="paste"><textarea name="text" aria-label="Text to paste on ${esc(mac())}" placeholder="Paste the text here"></textarea><div class="two"><button class="wb">Paste to ${to}</button>${btn('shut', 'gb', 'Cancel')}</div></form>`
      : kind === 'take' ? `<div class="two">${btn('copynow', 'wb', 'Copy')}${btn('shut', 'gb', 'Cancel')}</div>`
        : `<button type="button" class="li" data-act="paste"><span>Paste to ${to}<small>Puts the text you copied on this phone where the cursor is</small></span>${I.up}</button><button type="button" class="li" data-act="copy"><span>Copy from ${to}<small>Gets the text you last copied on ${esc(mac())}</small></span>${I.down}</button>`}`;
  sheet.text = text; sheet.onclose = e => { e.target.remove(); turn(); }; sheet.onclick = e => { const b = sheet.getBoundingClientRect(); if (e.target === sheet && (e.clientY < b.top || e.clientX < b.left || e.clientX > b.right)) sheet.close(); }; app.append(sheet); sheet.showModal(); turn();
}
let pasting = false;
async function toMac(text) {
  if (pasting) return; if (!text) return openSheet('clip', "There's no copied text on this phone. Copy some, then try again.");
  pasting = true; try { await post('/api/clipboard', { text }, { wait: 30000 }); sheet?.close(); toast(`Pasted on ${mac()}`); } catch (e) { openSheet('byhand', e.message); sheet.querySelector('textarea').value = text; } finally { pasting = false; }
}
let fading;
function toast(text) { app.querySelector('.toast')?.remove(); clearTimeout(fading); const t = document.createElement('div'); t.className = 'toast'; t.role = 'status'; t.onclick = () => t.remove(); app.append(t); t.textContent = text; fading = setTimeout(() => t.remove(), Math.max(2600, text.length * 70)); }

let keeping = Promise.resolve();
/** Shown at once, then made on the list the Mac has by now: another phone may have changed it. */
function keep(change) {
  const of = at(), old = s.saved, mine = s.keeping = {}; if (old) { s.saved = change(old); update(); }
  keeping = keeping.then(async () => {
    try { const { items } = await post('/api/saved', { items: change((await api('/api/saved', { of })).items) }, { of }); if (mine === s.keeping) s.saved = items; }
    catch (e) { if (mine === s.keeping) s.saved = old; toast(e.message); }
    update();
  });
}
/** The Mac answers with the list as it is then. */
async function change(what) { const of = at(); try { const got = await post('/api/words', what, { of }); if (of === at()) { s.words = got; s.fixing = null; } } catch (e) { toast(e.message); } update(); }
const place = (list, text, i) => list[i] === text ? i : list.indexOf(text);
const handlers = {
  back: () => { if (!history.state?.depth) return go('main'); s.moving = Date.now(); history.back(); },
  recent: () => go('recent'), settings: () => { sheet?.close(); go('settings'); }, saved: () => go('saved'), words: () => go('words'), live: () => go('live'), notif: () => go('notif'), model: base => deeper('model', { base: base ?? at() }), install: () => go('install'), open: () => go('main'),
  thread: id => { deeper('thread', { id }); },
  computers: () => { snap(); openSheet('computers'); }, pick_: switchTo, pc: base => deeper('pc', { base }), add: () => { sheet?.close(); go('add'); }, ask: base => void join({ ...(s.join?.base === base && { name: s.join.name, code: s.join.code }), base }),
  order: () => { s.order = !s.order; update(); },
  lift: base => { const i = computers.findIndex(c => c.base === base); computers.splice(i - 1, 0, ...computers.splice(i, 1)); save(); update(); ($(`[data-act=lift][data-i="${CSS.escape(base)}"]`) ?? $('[data-act=order]')).focus(); },
  load: name => { s.listError = null; update(); load[name](); },
  scan: () => native.scan(), pair,
  skip: () => { setPref('setup', true); go('main'); },
  apk: () => { s.apkNote = ''; go('apk'); },
  webapp: async () => {
    if (!s.prompt) return go('webapp');
    const p = s.prompt; s.prompt = null; p.prompt(); if ((await p.userChoice).outcome === 'accepted') handlers.skip();
  },
  update: async () => {
    // The app can't install itself. The phone's browser fetches the file, and Android asks from there.
    try { const { url } = await post('/api/app', {}, { of: HOME }), a = document.createElement('a'); a.href = url; app.append(a); a.click(); a.remove(); toast('Open the download in your browser to install it.'); } catch (e) { toast(e.message); }
  },
  openapp: async () => {
    try {
      const { url } = await post('/api/handoff', {}, { of: HOME }), a = document.createElement('a'); a.href = url; app.append(a); a.click(); a.remove();
      setTimeout(() => { if (!document.hidden && s.screen === 'settings') toast('Nothing opened? Install the app first.'); }, 2500);
    } catch (e) { toast(e.message); }
  },
  handoff: async () => {
    s.apkNote = '';
    try {
      const { url } = await post('/api/handoff', {}, { of: HOME }), a = document.createElement('a'); a.href = url; app.append(a); a.click(); a.remove(); setPref('setup', true);
      setTimeout(() => { if (!document.hidden && s.screen === 'apk') { s.apkNote = "Nothing happened? Finish installing Dive first, then tap Open Dive again."; update(); } }, 2500);
    } catch (e) { s.apkNote = e.message; }
    update();
  },
  askalerts: () => native.askNotifications(), askback: () => native.askBackground(), phonesettings: () => native.openSettings(),
  mic: async () => { try { await rec.open(); rec.close(); go('main'); toast('The microphone is ready.'); } catch (e) { rec.close(); s.mic = e.name; update(); if (!native) toast('Still blocked. Follow the steps, then try again.'); } },
  mode: to => lock(to),
  stop: async () => {
    // Whatever was said before Stop must not reach the Mac after it.
    quiet(); s.unread = null; const box = out, of = at(), mine = box.ready, there = box.list.filter(m => m.state === 'sent' && !s.state?.queue?.some(q => q.id === m.id && q.state === 'failed')); box.paused = box.stopping = true;
    try {
      const { removed = 0 } = await post('/api/stop', {}, { of }), left = mine.filter(m => m.state === 'ready' && box.find(m.id)), n = removed + left.length; [...left, ...there].forEach(m => { if (box === out) s.gone.add(m.id); box.drop(m.id); }); if (box === out) s.starting = []; if (box === out) s.state &&= { ...s.state, queue: (s.state.queue ?? []).filter(q => q.state === 'failed') };
      if (n && box === out) toast(`Stopped. ${many(n, 'waiting message')} ${n > 1 ? 'were' : 'was'} removed.`);
    } catch (e) { toast(`Couldn't stop Dive. ${e.message}`); }
    box.paused = box.stopping = false; box.go(); update();
  },
  fit: () => { zoom.fit(); $('.hide').focus({ preventScroll: true }); },
  hide: () => { setPref('hide', true); look(); forget(); update(); $('.unhide').focus({ preventScroll: true }); },
  unhide: () => { zoom.calm(); setPref('hide', false); update(); $('.hide').focus({ preventScroll: true }); look(); },
  fold: () => { s.all = !s.all; update(); if (s.all) $('.fold')?.scrollIntoView({ block: 'start' }); else $('.log').scrollTop = 1e6; },
  message: id => openSheet('message', '', id),
  remove: id => { const x = pending().find(x => x.id === id); sheet.close(); if (x) remove(x); $('.talk')?.focus({ preventScroll: true }); },
  now: async id => { sheet.close(); try { await post('/api/queue', { id, do: 'now' }); } catch (e) { toast(e.status === 409 ? 'Dive already started that.' : e.message); } },
  cancel: () => release(false),
  allow: (id, b) => answer(id, true, b), deny: (id, b) => answer(id, false, b),
  edit: () => { s.edit = s.edit ? false : last().id; s.draft.fix = last()?.you ?? ''; quiet(); update(); const i = $('.fix input'); if (i) { i.focus(); i.setSelectionRange(i.value.length, i.value.length); } else $('[data-act=edit]')?.focus(); },
  star: () => { const q = last().you, had = s.saved?.includes(q); keep(list => had ? list.filter(x => x !== q) : list.includes(q) ? list : [q, ...list]); },
  say: () => { if (s.say) { quiet(); s.unread = null; update(); } else read(last()); },
  resend: async id => {
    const box = out, list = groups().find(list => list.some(x => x.id === id)) ?? []; quiet(); s.mine++; out.retry(list.filter(x => x.local).map(x => out.find(x.id)));
    for (const x of list) if (!x.local && canRetry(x)) { if (x.kept && !x.you) try { await box.again(x.kept); } catch (e) { toast(e.message); continue; } else box.write(x.you); remove(x, box); } update();
  },
  drop: id => { for (const x of groups().find(list => list.some(x => x.id === id)) ?? []) remove(x); },
  new: async () => {
    const box = out, of = at(); try {
      // Everything sent so far belongs to the conversation that is open now.
      for (let i = 0; box.ready.length; i++) { if (of !== at()) return; if (s.off || i > 60) throw new ApiError(`Your last messages haven't reached ${mac()} yet. Try again in a moment.`); await new Promise(done => setTimeout(done, 100)); }
      if (of !== at()) return; await post('/api/new'); s.away = null; go('main');
    } catch (e) { toast(e.message); }
  },
  learn: i => { const { heard, word } = s.words.suggestions[i]; change({ do: 'add', word, heard: heard ?? undefined }); },
  pass: i => { const { heard, word } = s.words.suggestions[i]; change({ do: 'skip', word: word ?? undefined, heard: heard ?? undefined }); },
  unlearn: i => change({ do: 'remove', word: s.words.words[i].word }),
  fix: i => { s.fixing = i === undefined ? null : i === 'new' ? i : +i; update(); app.querySelector('.fix input')?.focus(); },
  run: i => run(s.saved[i]), tidy: () => { s.tidy = !s.tidy; update(); },
  del: i => { const t = s.saved[i]; keep(list => list.filter((_, n) => n !== place(list, t, +i))); (app.querySelectorAll('[data-act=del]')[Math.min(i, s.saved.length - 1)] ?? $('.back'))?.focus(); },
  rise: i => { const t = s.saved[i]; keep(list => { const n = place(list, t, +i); return n > 0 ? list.with(n - 1, t).with(n, list[n - 1]) : list; }); app.querySelector(`[data-act=${i > 1 ? 'rise' : 'del'}][data-i="${i - 1}"]`)?.focus(); },
  pick: async id => { try { await post('/api/model', { id }, { of: here() }); } catch (e) { toast(e.message); } load.model(); },
  stopmodel: async () => { try { await post('/api/model/cancel', {}, { of: here() }); } catch (e) { toast(e.message); } load.model(); },
  bye: base => openSheet('bye', '', base), shut: () => sheet.close(),
  disconnect: async base => {
    if (several()) {
      // One that is off or gone must not stay in the list because of that.
      const c = entry(base); news.get(base)?.link.stop(); if (base === at()) link.stop(); post('/api/disconnect', {}, { of: base, wait: 8000 }).catch(() => {});
      computers = computers.filter(x => x !== c); disown(boxOf(base)); if (base === at()) relocate(computers[0].base); news.delete(base); save(); watch(); sheet?.close(); go('settings'); return toast(`${nameOf(c)} removed`);
    }
    try { await post('/api/disconnect'); } catch (e) { if (e.status !== 401) return openSheet('bye', e.message, base); } sheet?.close(); link.stop(); s.state = s.saved = null; disown(); computers = []; save(); relocate(HOME, false); native?.forget(); history.replaceState({ screen: 'main', depth: 0 }, '', '/'); show('scan'); },
  clip: () => openSheet('clip'),
  paste: async () => {
    const of = at(); let text; try { text = native?.clipboard ? native.clipboard() : await navigator.clipboard.readText(); } catch { return openSheet('byhand', "This phone didn't let Dive read what you copied. Paste it here yourself."); }
    return of === at() && toMac(text);
  },
  copy: async () => {
    let failed, got; const text = api('/api/clipboard', { wait: 30000 }).then(r => got = r.text, e => { failed = e; throw e; }); text.catch(() => {});
    // iPhone only lets a page copy during the tap itself, so the promise goes in before the answer is here.
    try { await navigator.clipboard.write([new ClipboardItem({ 'text/plain': text.then(t => new Blob([t], { type: 'text/plain' })) })]); }
    catch { await text.catch(() => {}); return failed ? openSheet('clip', failed.message) : openSheet('take', `Got the text from ${mac()}. Tap Copy to put it on this phone's clipboard.`, got); }
    sheet?.close(); toast('Copied to this phone');
  },
  copynow: async () => { const { text } = sheet; try { await navigator.clipboard.writeText(text); sheet.close(); toast('Copied to this phone'); } catch { openSheet('clip', "This phone didn't let Dive copy. Allow the clipboard for this page in your browser's settings."); } },
  zoom: () => s.live.screen.zoom(!s.live.zoom), keys: () => keys(!s.live.keys), esc: () => s.live.screen.press('Esc'), space: () => s.live.screen.press('Space'),
  hand: id => { const on = id === 'pad'; setPref('pad', on); s.live.screen.setTrackpad(on); say(on ? 'Slide to move, 2-finger tap to right-click' : 'Tap to click, 2-finger tap to right-click', 3000); },
  sharing: () => { const l = s.live; l.plain = true; l.kind = 'connecting'; update(); l.screen.connect(true); },
  mon: id => { const l = s.live; l.mon = id === 'all' ? id : monitors().find(m => String(m.id) === id).id; if (l.zoom) l.screen.zoom(false); l.screen.setMonitors(s.state.monitors, l.mon); update(); },
  lock: async () => { try { await post('/api/lock'); if (s.live?.zoom) s.live.screen.zoom(false); } catch (e) { toast(e.message); } },
  // The browser remembers a script that failed to load for as long as the page is open.
  again: () => { const l = s.live; if (l.kind === 'broken') return location.reload(); if (!l.screen || sharingOff()) return openLive(); l.plain = false; l.kind = 'connecting'; update(); l.screen.connect(); },
};
async function answer(id, allow, b) {
  // Nobody has read a question that appeared under the finger a moment ago.
  if (allow && Date.now() - s.asked < 400) return;
  const both = b.parentElement.querySelectorAll('button'); both.forEach(x => x.disabled = true);
  try { await post('/api/approval', { id, allow }); if (String(s.state?.approval?.id) === id) { s.state = { ...s.state, approval: null }; update(); $('.talk')?.focus({ preventScroll: true }); } }
  catch (e) { both.forEach(x => x.disabled = false); toast(e.status === 409 ? 'That was already answered.' : e.message); if (e.status === 409) link.kick(); }
}
const ONCE = new Set(['run', 'drop', 'del', 'allow', 'deny', 'message', 'resend']), going = new Set(); let tapped = {};
/** A double tap, or a tap while the first is still on its way, does nothing more. */
function act(b) {
  const { act: name, i } = b.dataset, key = name + ' ' + i, again = ONCE.has(name) && name === tapped.name && Date.now() - tapped.at < 400; tapped = { name, at: Date.now() };
  if (again || going.has(key) || Date.now() - s.moving < 500) return;
  const done = handlers[name](i, b); if (done?.then) { going.add(key); done.finally(() => going.delete(key)); }
}
app.addEventListener('click', e => {
  const b = e.target.closest('[data-act]'); if (b && !b.disabled) return act(b);
  // Keyboards and screen readers click without a finger ever touching the button.
  if (e.target.closest('.talk') && !(Date.now() - s.pointer < 700)) s.rec ? release(true) : press('lock');
});
app.addEventListener('submit', e => {
  e.preventDefault(); const f = e.target, text = f.elements.text?.value.trim();
  if (f.dataset.form === 'signin') { const { username, password } = f.elements; s.live.kind = 'connecting'; s.live.wrong = false; s.live.name = username.value.trim(); s.live.screen.signIn(s.live.name, password.value); return update(); }
  if (f.dataset.form === 'paste') return toMac(f.elements.text.value); if (!text) return;
  if (f.dataset.form === 'word') return change({ do: 'add', word: text, heard: s.words.suggestions[s.fixing]?.heard ?? (f.elements.heard?.value.trim() || undefined) });
  s.draft[f.dataset.form] = ''; f.reset(); document.activeElement.blur(); run(text);
});
app.addEventListener('input', e => { const kind = e.target.form?.dataset.form; if (kind in s.draft) s.draft[kind] = e.target.value; });
app.addEventListener('change', e => {
  const { set, name, called } = e.target.dataset, on = e.target.checked;
  if (called) { const c = entry(called); c.name = e.target.value = e.target.value.trim() || c.mac || nameOf(c); save(); update(); }
  if (set === 'notify') { entry(here()).notify = on; save(); return update(); }
  if (name !== undefined) { const v = e.target.value.trim(); if (!v) e.target.value = s.saved[name]; else { const t = s.saved[name]; keep(list => { const n = place(list, t, +name); return n < 0 ? list : list.with(n, v); }); } }
  if (set === 'approvals' || set === 'finished') { const a = { ...notifying(), [set]: on }; native.setAlerts(a.approvals, a.finished); } else if (set) { setPref(set, on); if (set === 'aloud' && on) unlock(); }
  if (set) update();
});

/* The phone around the page */
function measure() {
  turn(); const v = visualViewport, wide = innerWidth > innerHeight, field = document.activeElement?.matches?.('input:not([type=checkbox]),textarea');
  measure.full = measure.wide === wide ? Math.max(measure.full, v.height) : v.height; measure.wide = wide;
  const keyboard = field && v.scale < 1.05 && measure.full - v.height > 120, under = Math.max(0, innerHeight - v.height), set = (k, x) => x == null ? app.style.removeProperty(k) : app.style.setProperty(k, x + 'px');
  set('--h', keyboard ? v.height : null); set('--top', keyboard ? v.offsetTop : null); set('--kb', keyboard ? under : null);
  app.classList.toggle('kb', !!keyboard); app.classList.toggle('typing', !!keyboard && !document.activeElement.closest('.sheet,.livescr'));
  app.classList.toggle('big', measure.probe.offsetHeight > 24);
}
visualViewport.addEventListener('resize', measure); visualViewport.addEventListener('scroll', measure); addEventListener('resize', measure);
// Later, so that a button tapped while the keyboard is open doesn't move away before it gets the click.
for (const moved of ['focusin', 'focusout']) document.addEventListener(moved, () => setTimeout(measure, 60));

document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    quiet(); s.unread = null; if (entry() && s.seenAt && !s.off) entry().seen = Date.now(); snap(); if (computers.length) save(); watch();
    // A browser may let Live go on. The Android app gets no sound while it is hidden.
    if (s.rec === 'live' && s.ready && !native) return void rec.save(); cut('left'); rec.leave(); return;
  }
  if (talking.on) setTimeout(() => { if (talking.on && rec.missed > 1.5) cut('left'); }, 500); if (s.told) { toast(s.told); s.told = null; }
  s.fresh = true; watch(true); if (news.get(at())?.gone) link.start(); else link.kick(); out.hurry(); look(); if (s.live?.kind === 'lost') handlers.again();
});
addEventListener('pagehide', () => cut('left'));
addEventListener('online', () => { link.kick(); for (const { link } of news.values()) link.kick(); for (const box of boxes.values()) box.hurry(true); talking.hurry(); }); addEventListener('offline', () => link.kick());
addEventListener('beforeinstallprompt', e => { e.preventDefault(); s.prompt = e; });
addEventListener('appinstalled', () => setPref('setup', true));
window.diveAppChanged = () => { if (s.screen === 'mic') handlers.mic(); else update(); };

(async function start() {
  const code = location.hash.match(/^#pair=(.+)/)?.[1], open = [wanted(), remembered('at', null), computers[0]?.base].find(base => base && entry(base)) ?? HOME, adding = history.state?.screen === 'join' && !wanted(); history.replaceState({ screen: 'main', depth: 0 }, '', '/');
  measure.probe = document.createElement('div'); measure.probe.className = 'vh'; measure.probe.style.cssText = 'height:auto;font-size:1rem;line-height:1'; measure.probe.textContent = 'A'; measure.probe.ariaHidden = 'true';
  line = document.createElement('div'); line.className = 'vh'; line.role = 'status'; document.body.append(line, measure.probe); measure(); new ResizeObserver(measure).observe(measure.probe);
  move(open); runsOn(entry()?.os ?? served); link.of = open; build(screens.loading(), CLASS.loading); paint(); navigator.serviceWorker?.register('/sw.js').catch(() => { /* a certificate made by the Mac itself is not enough for this */ });
  s.fresh = true; stored = await left(); boxes.clear(); out = boxOf(at()); if (computers.length) save(); watch();
  let waiting; try { waiting = JSON.parse(sessionStorage.getItem('dive.pair')); join.waiting = JSON.parse(sessionStorage.getItem('dive.join')); } catch { /* none */ }
  if (code) {
    s.code = decodeURIComponent(code); let known = false; try { await api('/api/phone', { of: HOME, wait: 8000 }); known = true; } catch { /* not paired, or not reachable: pairing says which */ }
    if (!known && computers.some(c => c.base !== HOME)) { s.code = null; link.start(); show('main'); return join({ base: HOME, code: decodeURIComponent(code) }); }
    if (computers.length && !entry(HOME)) computers.push({ base: HOME, name: '', os: null, pic: null }); if (at() !== HOME) relocate(HOME, false); return known ? paired() : pair();
  }
  if (waiting) { s.pair = waiting; return waitForMac(); }
  if (adding && computers.length && join.waiting && Date.now() - join.waiting.at < 110000) { const { base, name, code } = join.waiting; link.start(); show('main'); return join({ base, name, code }); }
  link.start(); setTimeout(() => { if (s.screen === 'loading') { s.off = true; enter(); } }, 6000);
})();
