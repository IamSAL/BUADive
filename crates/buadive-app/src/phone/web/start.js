// On a slow line sw.js may hand out some files from before an update and some from after, which don't fit
// together. The right ones are on their way, so the page tries again until it starts.
addEventListener('error', e => {
  const app = document.getElementById('app'); if (app.childElementCount || e.target !== window && e.target.type !== 'module') return;
  app.textContent = 'Loading Dive'; app.style.padding = '24px'; setTimeout(() => location.reload(), 3000);
}, true);
