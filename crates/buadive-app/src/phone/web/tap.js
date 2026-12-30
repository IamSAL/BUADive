// Hands the microphone's samples to the page, a tenth of a second at a time.
registerProcessor('tap', class extends AudioWorkletProcessor {
  constructor() {
    super(); this.kept = new Int16Array(4096); this.n = 0;
    this.port.onmessage = () => { this.hand(); this.port.postMessage(null); };
  }
  hand() { if (this.n) this.port.postMessage(this.kept.slice(0, this.n)); this.n = 0; }
  process([[sound]]) {
    for (const v of sound ?? []) { this.kept[this.n++] = Math.max(-1, Math.min(1, v)) * 32767; if (this.n === 4096) this.hand(); }
    return true;
  }
});
