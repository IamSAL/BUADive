import Keyboard from './novnc/core/input/keyboard.js';
import KeyTable from './novnc/core/input/keysym.js';
import { device, windows } from './system.js';

const MODS = [['⌘', 'Cmd'], ['⌥', 'Option'], ['⌃', 'Ctrl'], ['⇧', 'Shift']];
/// Keys go by the Mac's names on both, so these are the Windows key and Alt.
const PC_MODS = [['⌃', 'Ctrl'], ['⌘', 'Win'], ['⌥', 'Alt'], ['⇧', 'Shift']];
const TYPED = [['Space'], ['↩', 'Return']];
const MOVES = [['Esc'], ['Tab'], ['←', 'Left'], ['↓', 'Down'], ['↑', 'Up'], ['→', 'Right'], ['⌫', 'Delete']];
const SHORTCUTS = [['Switch app', '⌘ Tab'], ['Spotlight', '⌘ Space'], ['Copy', '⌘ C'], ['Paste', '⌘ V'], ['Close window', '⌘ W'], ['Screenshot', '⇧ ⌘ 5']];
const PC_SHORTCUTS = [['Copy', '⌃ C'], ['Paste', '⌃ V'], ['Undo', '⌃ Z'], ['Switch app', '⌥ Tab'], ['Start', '⌃ Esc'], ['Desktop', '⌘ D'], ['Close window', '⌥ F4'], ['Screenshot', '⌘ ⇧ S'], ['Task Manager', '⌃ ⇧ Esc']];
const PC_NAMES = { ...Object.fromEntries(PC_MODS), Return: 'Enter', '⌫': 'Backspace', 'Forward Delete': 'Del' };
const MORE = [['F1', 'F2', 'F3', 'F4', 'F5', 'F6'], ['F7', 'F8', 'F9', 'F10', 'F11', 'F12'], ['Home', 'End', 'Page Up', 'Page Down'], ['Forward Delete']];

// macOS Screen Sharing takes Super and Alt as Command and Meta as Option. It ignores Mode_switch
// and ISO_Level3_Shift, which noVNC and TigerVNC send for a Mac or iPhone keyboard's Option.
const MOD_KEYS = { '⌘': KeyTable.XK_Super_L, '⌥': KeyTable.XK_Meta_L, '⌃': KeyTable.XK_Control_L, '⇧': KeyTable.XK_Shift_L };
const MOD_CODES = {
  MetaLeft: '⌘', MetaRight: '⌘', AltLeft: '⌥', AltRight: '⌥',
  ControlLeft: '⌃', ControlRight: '⌃', ShiftLeft: '⇧', ShiftRight: '⇧',
};
const NAMED = {
  Esc: KeyTable.XK_Escape, Tab: KeyTable.XK_Tab, '←': KeyTable.XK_Left, '↓': KeyTable.XK_Down,
  '↑': KeyTable.XK_Up, '→': KeyTable.XK_Right, '⌫': KeyTable.XK_BackSpace, Home: KeyTable.XK_Home,
  End: KeyTable.XK_End, 'Page Up': KeyTable.XK_Page_Up, 'Page Down': KeyTable.XK_Page_Down,
  'Forward Delete': KeyTable.XK_Delete, Space: KeyTable.XK_space, Return: KeyTable.XK_Return,
};
for (let i = 1; i <= 12; i++) NAMED['F' + i] = KeyTable.XK_F1 + i - 1;
const NAME_OF = new Map([...Object.entries(NAMED).map(([name, keysym]) => [keysym, name]), [KeyTable.XK_KP_Enter, 'Return']]);

// Without Command, macOS drops a held Option or Shift from a character and uses only what that
// character itself needs. So Option-X has to be sent as the character it types on a US keyboard.
const pairs = (from, to) => new Map([...from].map((c, i) => [c, [...to][i]]));
const OPTION = pairs("abcdfghjklmopqrstvwxyz123457890-=[]\\;',./", 'å∫ç∂ƒ©˙∆˚¬µøπœ®ß†√∑≈¥Ω¡™£¢∞¶•ªº–≠“‘«…æ≤≥÷');
const SHIFT = pairs("1234567890-=[]\\;',./`", '!@#$%^&*()_+{}|:"<>?~');

const UNSHIFT = new Map([...SHIFT].map(([plain, shifted]) => [shifted, plain]));

const DOUBLE_TAP = 400;
// Something to delete, so a phone keyboard reports every backspace. Line breaks also keep it from
// taking the first word for part of another one.
const PAD = '\n'.repeat(40);

/// macOS drops keysyms above U+FFFF and types such a character from its two surrogates.
function keysyms(text) {
  const out = [];
  for (let i = 0; i < text.length; i++) {
    const unit = text.charCodeAt(i);
    if (unit >= 0x20 && unit !== 0x7f) out.push(unit < 0x100 ? unit : 0x01000000 | unit);
  }
  return out;
}

function shaped(char, mods) {
  if (mods.has('⌘')) return mods.has('⇧') && /^\p{Ll}$/u.test(char) ? char.toUpperCase() : char;
  if (mods.has('⌥') && !mods.has('⇧')) return OPTION.get(char) ?? char;
  if (mods.has('⇧')) return SHIFT.get(char) ?? (char.toUpperCase().length === char.length ? char.toUpperCase() : char);
  return char;
}

/// What one backspace removes on macOS: a whole emoji or accented letter, but one sign at a time
/// in Bangla and its relatives.
const clusters = new Intl.Segmenter(undefined, { granularity: 'grapheme' });
const strokes = text => [...clusters.segment(text)].flatMap(({ segment }) => /[\u0900-\u0dff]/.test(segment) ? [...segment] : segment);

export class Keys {
  /// `host` gets focus for a hardware keyboard. The rest belongs to the live screen: `send(key, down)` with a
  /// keysym, or a name from the rows once `setNamed`, `write(text)` for names only, and `sent(label)`.
  constructor(host, { send, write, sent }) {
    Object.assign(this, { host, send, write, sent });
    this.sticky = new Map();
    this.down = new Map();
    this.named = this.swapped = this.more = this.open = false;

    this.input = document.createElement('textarea');
    this.input.className = 'vnc-input';
    this.input.setAttribute('aria-label', `Type on your ${device}`);
    for (const [name, value] of Object.entries({ autocomplete: 'off', autocorrect: 'off', autocapitalize: 'off', spellcheck: 'false', enterkeyhint: 'enter' })) this.input.setAttribute(name, value);
    this.clear();
    this.input.addEventListener('input', () => this.typed());
    this.input.addEventListener('compositionend', () => this.typed());
    host.append(this.input);
    host.addEventListener('focusout', e => { if (!host.contains(e.relatedTarget)) this.release(); });

    // Runs before noVNC's own listener on the host. Text goes to the field, where autocorrect,
    // swiping and dead keys work; noVNC would cancel it.
    host.addEventListener('keydown', e => {
      // Fast key repeats can keep the timer from ever running.
      if (this.stale && !e.isComposing) this.clear();
      this.char = [...(e.key ?? '')].length === 1 ? e.key : null;
      if (e.target === this.input && this.isText(e)) e.stopImmediatePropagation();
    });
    this.keyboard = new Keyboard(host);
    this.keyboard.onkeyevent = (keysym, code, down) => this.hardware(keysym, code, down);
    this.keyboard.grab();

    this.away = () => { if (document.hidden) this.release(); };
    this.left = () => this.release();
    document.addEventListener('visibilitychange', this.away);
    window.addEventListener('blur', this.left);
    window.addEventListener('pagehide', this.left);
  }

  destroy() {
    this.close();
    this.keyboard.ungrab();
    document.removeEventListener('visibilitychange', this.away);
    window.removeEventListener('blur', this.left);
    window.removeEventListener('pagehide', this.left);
  }

  // ---- the key rows ----

  rows() {
    this.panel ??= this.build();
    this.open = true;
    this.draw();
    this.focus();
    return this.panel;
  }

  close() {
    this.open = this.more = false;
    this.release();
    this.clear();
    if (document.activeElement === this.input) this.host.focus({ preventScroll: true });
  }

  /// The phone only shows its keyboard for a focus made during a tap.
  focus() {
    if (this.open && !this.more) {
      this.input.focus({ preventScroll: true });
      navigator.virtualKeyboard?.show();
    } else this.host.focus({ preventScroll: true });
  }

  build() {
    const button = (text, press, label = text) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.textContent = text;
      b.setAttribute('aria-label', label);
      b.addEventListener('click', press);
      return b;
    };
    const row = (kind, buttons) => {
      const r = document.createElement('div');
      r.className = kind;
      r.append(...buttons);
      return r;
    };
    const labelled = (glyph, name, press) => {
      const b = button(glyph, press, name), small = document.createElement('small');
      small.textContent = name;
      b.append(small);
      return b;
    };
    this.modButtons = new Map(windows ? PC_MODS.map(([glyph, name]) => [glyph, button(name, () => this.tapMod(glyph))]) : MODS.map(([glyph, name]) => [glyph, labelled(glyph, name, () => this.tapMod(glyph))]));
    this.fn = button('Fn', () => {
      this.more = !this.more;
      this.focus();
      this.draw();
    }, 'Function keys');
    this.extra = row('kb more', (windows ? MORE.slice(0, -1) : MORE).map(keys => row('', keys.map(k => button(k, () => this.press(k))))));
    const panel = row('keyrows', [
      row('kr', [...this.modButtons.values(), ...windows ? [button('Space', () => this.press('Space')), button('Enter', () => this.press('Return')), button('Del', () => this.press('Forward Delete'))]
        : TYPED.map(([key, name]) => name ? labelled(key, name, () => this.press(name)) : button(key, () => this.press(key)))]),
      row('kr ar', [...MOVES.map(([k, name]) => button(k, () => this.press(k), windows && k === '⌫' ? 'Backspace' : name)), this.fn]),
      row('kr sc', (windows ? PC_SHORTCUTS : SHORTCUTS).map(([name, keys]) => button(name, () => this.press(keys)))),
      this.extra,
    ]);
    // A tap on a key must not take focus from the text field, or the phone's keyboard closes.
    panel.addEventListener('mousedown', e => e.preventDefault());
    return panel;
  }

  draw() {
    if (!this.panel) return;
    for (const [glyph, b] of this.modButtons) {
      b.className = this.sticky.get(glyph)?.held ? 'on' : this.sticky.has(glyph) ? 'once' : '';
      b.setAttribute('aria-pressed', this.sticky.has(glyph));
    }
    this.extra.hidden = !this.more;
    this.fn.textContent = this.more ? 'ABC' : 'Fn';
    this.fn.className = this.more ? 'on' : '';
    this.fn.setAttribute('aria-pressed', this.more);
  }

  tapMod(glyph) {
    const set = this.sticky.get(glyph), now = performance.now();
    this.clear();
    if (!set) this.sticky.set(glyph, { held: false, at: now });
    else if (!set.held && now - set.at < DOUBLE_TAP) {
      set.held = true;
      this.pressMod(glyph, glyph);
    } else this.dropMod(glyph);
    this.draw();
  }

  dropMod(glyph) {
    this.sticky.delete(glyph);
    this.lift(glyph);
  }

  // ---- sending ----

  pressMod(id, glyph) {
    const other = { '⌘': '⌥', '⌥': '⌘' };
    const keysym = this.named ? glyph : MOD_KEYS[this.swapped ? other[glyph] ?? glyph : glyph];
    this.down.set(id, { keysym, glyph });
    this.send(keysym, true);
  }

  lift(id) {
    const key = this.down.get(id);
    if (!key) return;
    this.down.delete(id);
    // The same modifier can be down both here and on a hardware keyboard.
    if (![...this.down.values()].some(k => k.keysym === key.keysym)) this.send(key.keysym, false);
  }

  /// Runs `act` with the modifiers tapped once, and those in `extra`, held down around it.
  wrap(act, extra = []) {
    const once = [...this.sticky].filter(([, s]) => !s.held).map(([glyph]) => glyph);
    const around = [...new Set([...extra, ...MODS.map(([g]) => g).filter(g => once.includes(g))])].filter(g => !this.down.has(g));
    for (const glyph of around) this.pressMod(glyph, glyph);
    act(this.glyphs());
    for (const glyph of around.reverse()) this.lift(glyph);
    for (const glyph of once) this.sticky.delete(glyph);
    if (once.length) this.draw();
  }

  glyphs() { return new Set([...this.down.values()].map(k => k.glyph).filter(Boolean)); }

  stroke(key, extra = [], quiet = false) {
    this.wrap(mods => {
      if (this.named && !NAMED[key]) this.character(key, mods);
      else for (const keysym of this.named ? [key] : NAMED[key] ? [NAMED[key]] : keysyms(shaped(key, mods))) {
        this.send(keysym, true);
        this.send(keysym, false);
      }
      // Typed text is never shown: it can be a password.
      if (quiet && !mods.has('⌘') && !mods.has('⌃')) return;
      const held = (windows ? PC_MODS : MODS).map(([g]) => g).filter(g => mods.has(g) && !extra.includes(g));
      const all = [...extra, ...held, key.length === 1 ? key.toUpperCase() : key];
      this.sent(windows ? all.map(k => PC_NAMES[k] ?? k).join('+') : all.join(' '));
    }, extra);
  }

  /// Text goes as it is, whatever the Mac's layout. Only a shortcut needs the key itself.
  character(char, mods) {
    const key = this.shortcut(char, mods);
    if (!key) return this.write(shaped(char, mods));
    const shift = UNSHIFT.has(char) && !mods.has('⇧');
    if (shift) this.send('⇧', true);
    this.send(key, true);
    this.send(key, false);
    if (shift) this.send('⇧', false);
  }

  shortcut(char, mods) {
    if (!/^[ -~]$/.test(char) || !['⌘', '⌃', '⌥'].some(g => mods.has(g))) return null;
    return char === ' ' ? 'Space' : UNSHIFT.get(char) ?? char.toLowerCase();
  }

  /// A key as the rows name it, alone or after modifiers: `Esc`, `F5`, `⇧ ⌘ 5`.
  press(name) {
    const extra = [];
    while (MOD_KEYS[name[0]] && name[1] === ' ') {
      extra.push(name[0]);
      name = name.slice(2);
    }
    this.clear();
    this.stroke(name.length === 1 ? name.toLowerCase() : name, extra);
  }

  swap(on) {
    if (on === this.swapped) return;
    this.release();
    this.swapped = on;
  }

  setNamed(on) {
    if (on === this.named) return;
    this.release();
    this.named = on;
  }

  /// Lets go of every key and switches the modifiers off.
  release() {
    this.sticky.clear();
    this.keyboard._allKeysUp();
    for (const id of [...this.down.keys()]) this.lift(id);
    this.draw();
  }

  // ---- hardware keyboards ----

  isText(e) {
    if (e.isComposing || e.keyCode === 229) return true;
    if (e.ctrlKey || e.metaKey) return false;
    // Option types characters on an iPhone's keyboard, so the field gets those too.
    if (e.altKey && !/iP(hone|ad|od)|Mac/.test(navigator.platform)) return false;
    return this.char !== null || ['Dead', 'Process', 'Unidentified'].includes(e.key) || (e.key === 'Backspace' && !e.altKey);
  }

  hardware(keysym, code, down) {
    // The characters already have their case, and a lock left on would outlast the visit.
    if (code === 'CapsLock') return;
    if (!down) return this.lift(code);
    const glyph = MOD_CODES[code];
    if (glyph) return void (this.down.has(code) || this.pressMod(code, glyph));
    this.clear();
    this.wrap(mods => {
      const key = this.named ? this.char ? this.shortcut(this.char, mods) : NAME_OF.get(keysym) : this.char ? keysyms(shaped(this.char, mods))[0] : keysym;
      if (this.named && !key) return this.char && this.write(shaped(this.char, mods));
      this.down.set(code, { keysym: key });
      this.send(key, true);
      if (this.sticky.size) this.lift(code);
    });
  }

  // ---- the phone's keyboard ----

  /// Forgets the typed text once the Mac's cursor may have moved, so later corrections cannot
  /// delete something else there.
  clear() {
    clearTimeout(this.stale);
    this.stale = null;
    this.input.value = this.before = PAD;
    this.input.setSelectionRange(PAD.length, PAD.length);
  }

  typed() {
    const now = this.input.value, before = this.before;
    if (now === before) return;
    this.before = now;
    const mods = this.sticky.size;
    let gone = 0, added;
    if (now.startsWith(before)) added = now.slice(before.length);
    else {
      const a = strokes(before), b = strokes(now);
      let same = 0;
      while (same < a.length && a[same] === b[same]) same++;
      gone = a.length - same;
      added = b.slice(same).join('');
    }
    for (let i = 0; i < gone; i++) this.stroke('⌫', [], true);
    // macOS types a separate accent as a key of its own.
    added = added.replace(/\p{L}[\u0300-\u036f]+/gu, s => s.normalize('NFC'));
    const plain = this.named && !mods && !this.down.size;
    for (const part of plain ? added.split(/([\n\t])/).filter(Boolean) : strokes(added)) {
      const key = { '\n': 'Return', '\t': 'Tab' }[part];
      if (plain && !key) this.write(part); else this.stroke(key ?? part, [], true);
    }
    // Changing the field during its own event confuses some keyboards.
    if (mods || added.includes('\n') || now.length < PAD.length / 2) this.stale ??= setTimeout(() => this.clear());
  }
}
