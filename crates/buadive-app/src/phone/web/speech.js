// Reads answers aloud with voices that live on this phone, so no words leave it.
const SCRIPTS = [['bn', /[\u0980-\u09ff]/], ['hi', /[\u0900-\u097f]/], ['ta', /[\u0b80-\u0bff]/], ['th', /[\u0e00-\u0e7f]/], ['ar', /[\u0600-\u06ff]/], ['he', /[\u0590-\u05ff]/],
  ['ja', /[\u3040-\u30ff]/], ['ko', /[\uac00-\ud7af]/], ['zh', /[\u4e00-\u9fff]/], ['el', /[\u0370-\u03ff]/], ['uk', /[іїєґ]/i], ['ru', /[\u0400-\u04ff]/]];
const ENGLISH = /\b(the|is|are|was|and|your|you|to|it|of|not|done|open|opened)\b/i;
let turn = 0, ended = null;

export function language(text) {
  const script = SCRIPTS.find(([, letters]) => letters.test(text)); if (script) return script[0];
  const own = navigator.language.slice(0, 2);
  return ENGLISH.test(text) || SCRIPTS.some(([code]) => code === own) ? 'en' : own;
}
async function voices() {
  const now = speechSynthesis.getVoices(); if (now.length) return now;
  await new Promise(done => { speechSynthesis.addEventListener('voiceschanged', done, { once: true }); setTimeout(done, 1500); });
  return speechSynthesis.getVoices();
}
/** Resolves to null once it has finished or was stopped, or to a sentence that says why it can't. */
export async function speak(text) {
  hush(); const mine = turn, code = language(text), name = new Intl.DisplayNames(['en'], { type: 'language' }).of(code);
  // A WebView has no speechSynthesis, so the Android app reads.
  if (window.DiveApp) return new Promise(done => {
    ended = done;
    window.diveAppSpoke = ok => { ended = null; done(mine !== turn || ok ? null : `This phone couldn't read that aloud. It may need this voice: ${name}. Add it in its text-to-speech settings.`); };
    window.DiveApp.speak(text, code);
  });
  if (!window.speechSynthesis) return "This browser can't read aloud.";
  const fits = (await voices()).filter(v => v.localService && v.lang.slice(0, 2).toLowerCase() === code && !/^[a-z]/i.test(v.lang[2] ?? ''));
  if (mine !== turn) return null;
  const voice = fits.find(v => v.lang.replace('_', '-') === navigator.language) ?? fits.find(v => v.default) ?? fits[0];
  if (!voice) return `This phone has no ${name} voice. Add one in the phone's text-to-speech settings.`;
  // Android refuses very long pieces, and Chrome stops in the middle of them.
  for (const part of text.split(/(?<=[.!?।。])\s+|\n+/).filter(Boolean)) {
    const failed = await new Promise(done => {
      const u = new SpeechSynthesisUtterance(part); u.voice = voice; u.lang = voice.lang;
      u.onend = () => done(false); u.onerror = e => done(!/interrupted|canceled/.test(e.error)); speechSynthesis.speak(u);
    });
    if (mine !== turn) return null;
    if (failed) return "The phone couldn't read that aloud. Try again.";
  }
  return null;
}
export function hush() {
  turn++;
  if (ended) { const done = ended; ended = null; try { window.DiveApp.stopSpeaking(); } catch { /* the app has let go of this page */ } done(null); }
  window.speechSynthesis?.cancel();
}
/** iPhone only speaks by itself after it has spoken once from a tap. */
export function unlock() { if (window.speechSynthesis) speechSynthesis.speak(new SpeechSynthesisUtterance('')); }
