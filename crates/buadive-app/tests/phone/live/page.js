import { LiveScreen } from '/assets/live.js';

window.seen = { status: [], sent: [] };
window.live = new LiveScreen(document.getElementById('view'), {
  onstatus: s => window.seen.status.push(s),
  onzoom: on => { window.seen.zoom = on; },
  onsent: label => window.seen.sent.push(label),
});
window.openKeys = () => document.getElementById('tools').append(window.live.keyRows());
window.shutKeys = () => { window.live.hideKeys(); document.getElementById('tools').replaceChildren(); };
