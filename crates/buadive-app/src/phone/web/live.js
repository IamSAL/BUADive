// Stands in for the live screen until the real one is merged.
export class LiveScreen {
  constructor(view, { onstatus }) { this.view = view; this.onstatus = onstatus; }
  connect() { this.onstatus({ kind: 'connecting' }); setTimeout(() => this.onstatus({ kind: 'signin' })); }
  signIn() { this.onstatus({ kind: 'live' }); }
  close() {}
  setMonitors() {}
  zoom() {}
  press() {}
  keyRows() { return document.createElement('div'); }
  hideKeys() {}
  setSwap() {}
}
