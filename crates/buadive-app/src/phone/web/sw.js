// The Mac's own files always win. The copies kept here only open Dive when the Mac can't be reached.
const KEPT = 'dive', PATIENCE = 4000;
let stuck = 0;
const FILES = ['/', '/manifest.webmanifest', ...['app.css', 'start.js', 'app.js', 'system.js', 'ui.js', 'net.js', 'recorder.js', 'talk.js', 'speech.js', 'zoom.js', 'tap.js', 'live.css', 'live.js', 'keys.js', 'fast.js', 'trackpad.js', 'fingers.js', 'favicon.png', 'icon-192.png', 'inter-regular.woff2', 'inter-semibold.woff2'].map(f => '/assets/' + f)];
// Control needs these too, for another computer while this one is off.
for (const [folder, files] of [
  ['core', 'base64 deflator display encodings inflator ra2 rfb websock'],
  ['core/crypto', 'aes bigint crypto des dh md5 rsa'],
  ['core/decoders', 'copyrect h264 hextile jpeg raw rre tight tightpng zlib zrle'],
  ['core/input', 'domkeytable fixedkeys gesturehandler keyboard keysym keysymdef util vkeys xtscancodes'],
  ['core/util', 'browser cursor element events eventtarget int logging strings'],
  ['vendor/pako/lib/utils', 'common'],
  ['vendor/pako/lib/zlib', 'adler32 crc32 deflate inffast inflate inftrees messages trees zstream'],
]) FILES.push(...files.split(' ').map(f => `/assets/novnc/${folder}/${f}.js`));

self.addEventListener('install', e => {
  self.skipWaiting(); e.waitUntil(caches.open(KEPT).then(c => Promise.all(FILES.map(f => fresh(f, c)))));
});
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));

async function fresh(path, cache) {
  const r = await fetch(path, { cache: 'no-cache' }); if (r.ok) await cache.put(path, r.clone()); return r;
}
self.addEventListener('fetch', e => {
  const url = new URL(e.request.url), path = e.request.mode === 'navigate' && url.pathname === '/' ? '/' : url.pathname;
  if (e.request.method !== 'GET' || url.origin !== location.origin || !(path === '/' || path === '/manifest.webmanifest' || path.startsWith('/assets/'))) return;
  e.respondWith((async () => {
    const cache = await caches.open(KEPT), kept = await cache.match(path), net = fresh(path, cache);
    if (!kept) return net;
    // A phone without a way to the Mac can wait a minute for an answer, so an opening app doesn't, and waits only once.
    e.waitUntil(net.catch(() => {}));
    return Promise.race([net.then(r => { stuck = 0; return r.ok ? r : kept; }, () => kept), new Promise(done => setTimeout(() => { stuck = Date.now(); done(kept); }, Date.now() - stuck < 15000 ? 0 : PATIENCE))]).then(r => r.clone());
  })());
});
