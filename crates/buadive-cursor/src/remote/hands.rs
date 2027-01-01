//! The phone's mouse and keyboard. It keeps what is held and lets go of all of it when dropped.
use super::{Display, corner};
use crate::input::key_code;
use serde::{Deserialize, Serialize};
use std::ops::BitOr;

#[cfg(any(windows, test))]
pub(super) mod inputs;

pub type Point = (f64, f64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button { Left, Right }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Act { Down, Up, Move }

/// Modifier keys that are down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Flags(u8);

impl Flags {
    pub const NONE: Self = Self(0);
    pub const COMMAND: Self = Self(1);
    pub const SHIFT: Self = Self(2);
    pub const ALT: Self = Self(4);
    pub const CONTROL: Self = Self(8);
    pub const FUNCTION: Self = Self(16);

    /// By their names for `key_code`. Command is the Windows key on Windows.
    pub(super) const NAMES: [(&str, Self); 5] =
        [("cmd", Self::COMMAND), ("shift", Self::SHIFT), ("alt", Self::ALT), ("ctrl", Self::CONTROL), ("fn", Self::FUNCTION)];

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    fn of(code: u16) -> Option<Self> {
        Self::NAMES.into_iter().find(|(name, _)| key_code(name) == Some(code)).map(|(_, flag)| flag)
    }
}

impl BitOr for Flags {
    type Output = Self;
    fn bitor(self, other: Self) -> Self { Self(self.0 | other.0) }
}

/// What the system is told. Positions are its own: the main display starts at 0, 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// A move with a button is a drag.
    Mouse { act: Act, button: Option<Button>, at: Point, by: Point, clicks: u8, flags: Flags },
    /// Pixels.
    Scroll { dx: i32, dy: i32, flags: Flags },
    Key { code: u16, down: bool, repeat: bool, flags: Flags },
    /// At most 20 UTF-16 units.
    Text(String),
}

/// Where the events go. Tests keep them.
pub trait Desk: Send {
    fn post(&mut self, event: Event);
    fn cursor(&self) -> Option<Point>;
    fn displays(&self) -> Vec<Display>;
    /// The modifiers held are let go next, because the phone left and not because someone meant to.
    fn leaving(&mut self, _held: Flags) {}
    /// Whether the system keeps events from the program in front.
    fn refused(&self) -> bool { false }
}

/// Longer text in one event is cut off.
const TEXT_UNITS: usize = 20;
const MAX_CLICKS: u8 = 3;
/// The cursor can't stand on the far edge itself.
const EDGE: f64 = 0.1;

pub struct Hands<D: Desk + ?Sized> {
    keys: Vec<u16>,
    buttons: Vec<(Button, u8)>,
    at: Option<Point>,
    /// Parts of a pixel not scrolled yet.
    rest: Point,
    pub desk: Box<D>,
}

impl<D: Desk + ?Sized> Hands<D> {
    pub fn new(desk: Box<D>) -> Self {
        Self { keys: Vec::new(), buttons: Vec::new(), at: None, rest: (0., 0.), desk }
    }

    /// Positions from the phone count from the top left corner of all displays together.
    fn place(&self, (x, y): Point) -> Option<Point> {
        let displays = self.desk.displays();
        let (left, top) = corner(&displays);
        let (x, y) = (x + left, y + top);
        displays.iter()
            .map(|d| (x.clamp(d.x, d.x + d.w - EDGE), y.clamp(d.y, d.y + d.h - EDGE)))
            .min_by(|a, b| (a.0 - x).hypot(a.1 - y).total_cmp(&(b.0 - x).hypot(b.1 - y)))
    }

    fn flags(&self) -> Flags {
        self.keys.iter().filter_map(|&key| Flags::of(key)).fold(Flags::NONE, |all, flag| all | flag)
    }

    /// Where the cursor went.
    pub fn go(&mut self, to: Point) -> Option<Point> {
        let at = self.place(to)?;
        let from = self.at.or_else(|| self.desk.cursor()).unwrap_or(at);
        self.at = Some(at);
        self.desk.post(Event::Mouse {
            act: Act::Move, button: self.buttons.last().map(|(button, _)| *button), at, by: (at.0 - from.0, at.1 - from.1), clicks: 0, flags: self.flags(),
        });
        Some(at)
    }

    /// Where the cursor is, counted as the phone does, when it isn't where this phone put it.
    pub fn strayed(&mut self) -> Option<Point> {
        let at = self.desk.cursor()?;
        if self.at.is_some_and(|own| (own.0 - at.0).abs().max((own.1 - at.1).abs()) < 1.) { return None; }
        self.at = Some(at);
        let (left, top) = corner(&self.desk.displays());
        Some((at.0 - left, at.1 - top))
    }

    pub fn press(&mut self, button: Button, to: Point, clicks: u8) -> Option<Point> {
        if self.buttons.iter().any(|(held, _)| *held == button) { return self.go(to); }
        // Hover effects, and apps that look at the last move, need one before the button.
        let at = self.go(to)?;
        let clicks = clicks.clamp(1, MAX_CLICKS);
        self.buttons.push((button, clicks));
        self.desk.post(Event::Mouse { act: Act::Down, button: Some(button), at, by: (0., 0.), clicks, flags: self.flags() });
        Some(at)
    }

    pub fn lift(&mut self, button: Button, to: Point) -> Option<Point> {
        let held = self.buttons.iter().position(|(held, _)| *held == button)?;
        let at = self.place(to)?;
        // The last part of a drag counts, also when the phone never sent it as a move.
        if self.at != Some(at) { self.go(to); }
        let (button, clicks) = self.buttons.remove(held);
        self.desk.post(Event::Mouse { act: Act::Up, button: Some(button), at, by: (0., 0.), clicks, flags: self.flags() });
        Some(at)
    }

    /// How far what is on the screen moves, as under a finger: positive to the right and down.
    pub fn scroll(&mut self, dx: f64, dy: f64) {
        self.rest = (self.rest.0 + dx.clamp(-1e4, 1e4), self.rest.1 + dy.clamp(-1e4, 1e4));
        let (x, y) = (self.rest.0.trunc(), self.rest.1.trunc());
        if (x, y) == (0., 0.) { return; }
        self.rest = (self.rest.0 - x, self.rest.1 - y);
        self.desk.post(Event::Scroll { dx: x as i32, dy: y as i32, flags: self.flags() });
    }

    /// `name` is what stands on the phone's key. Unknown ones do nothing.
    pub fn key(&mut self, name: &str, down: bool) {
        let Some((code, shift)) = key(name) else { return };
        let held = self.keys.contains(&code);
        let modifier = Flags::of(code).is_some();
        if if down { held && modifier } else { !held } { return; }
        self.keys.retain(|&key| key != code);
        if down { self.keys.push(code); }
        let flags = self.flags() | if shift { Flags::SHIFT } else { Flags::NONE };
        self.desk.post(Event::Key { code, down, repeat: down && held, flags });
    }

    pub fn text(&mut self, text: &str) {
        let mut part = String::new();
        let mut units = 0;
        for c in text.chars() {
            let key = match c { '\n' => "Return", '\t' => "Tab", _ => "" };
            if !key.is_empty() || units + c.len_utf16() > TEXT_UNITS {
                self.say(&mut part);
                units = 0;
            }
            match key {
                _ if c == '\r' => {}
                "" => { part.push(c); units += c.len_utf16(); }
                key => {
                    let code = self::key(key).map_or(0, |(code, _)| code);
                    for down in [true, false] { self.desk.post(Event::Key { code, down, repeat: false, flags: Flags::NONE }); }
                }
            }
        }
        self.say(&mut part);
    }

    fn say(&mut self, part: &mut String) {
        if !part.is_empty() { self.desk.post(Event::Text(std::mem::take(part))); }
    }

    pub fn holds(&self) -> bool {
        !self.keys.is_empty() || !self.buttons.is_empty()
    }

    pub fn let_go(&mut self) {
        let at = self.desk.cursor().or(self.at).unwrap_or_default();
        while let Some((button, clicks)) = self.buttons.pop() {
            self.desk.post(Event::Mouse { act: Act::Up, button: Some(button), at, by: (0., 0.), clicks, flags: self.flags() });
        }
        if !self.keys.is_empty() { self.desk.leaving(self.flags()); }
        while let Some(code) = self.keys.pop() {
            self.desk.post(Event::Key { code, down: false, repeat: false, flags: self.flags() });
        }
    }
}

impl<D: Desk + ?Sized> Drop for Hands<D> {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// The key on a US keyboard, and whether the character needs Shift there. A capital letter doesn't
/// count as one: phone keyboards make them by themselves.
fn key(name: &str) -> Option<(u16, bool)> {
    const SHIFTED: (&str, &str) = ("!@#$%^&*()_+{}|:\"<>?~", "1234567890-=[]\\;',./`");
    if let Some(at) = SHIFTED.0.find(name).filter(|_| name.len() == 1) {
        return Some((key_code(&SHIFTED.1[at..=at])?, true));
    }
    let name = match name {
        "⌘" => "cmd", "⌥" => "alt", "⌃" => "ctrl", "⇧" => "shift",
        "←" => "left", "→" => "right", "↑" => "up", "↓" => "down",
        "⌫" => "backspace", "⌦" => "forwarddelete", " " => "space",
        other => &other.to_lowercase().replace(' ', ""),
    };
    Some((key_code(name)?, false))
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;

    const NONE: Flags = Flags::NONE;
    const CMD: Flags = Flags::COMMAND;
    const SHIFT: Flags = Flags::SHIFT;

    #[derive(Default)]
    struct Paper { said: Vec<Event>, displays: Vec<Display>, left: Vec<Flags> }

    impl Desk for Paper {
        fn post(&mut self, event: Event) { self.said.push(event); }
        fn cursor(&self) -> Option<Point> { Some((5., 5.)) }
        fn displays(&self) -> Vec<Display> { self.displays.clone() }
        fn leaving(&mut self, held: Flags) { self.left.push(held); }
    }

    fn display(id: u32, x: f64, y: f64, w: f64, h: f64) -> Display {
        Display { id, main: id == 1, x, y, w, h, scale: 2. }
    }

    fn hands(displays: &[Display]) -> Hands<Paper> {
        Hands::new(Box::new(Paper { displays: displays.to_vec(), ..Paper::default() }))
    }

    fn one() -> Hands<Paper> {
        hands(&[display(1, 0., 0., 1512., 982.)])
    }

    fn mouse(act: Act, button: Option<Button>, at: Point, by: Point, clicks: u8, flags: Flags) -> Event {
        Event::Mouse { act, button, at, by, clicks, flags }
    }

    fn said(hands: &mut Hands<Paper>) -> Vec<Event> {
        std::mem::take(&mut hands.desk.said)
    }

    /// What this system calls the key.
    fn code(name: &str) -> u16 { key(name).unwrap().0 }

    #[test]
    fn a_move_with_a_button_down_drags() {
        let mut h = one();
        h.go((10., 20.));
        h.press(Button::Left, (10., 20.), 1);
        h.go((30.5, 20.));
        h.lift(Button::Left, (40., 25.));
        h.go((41., 25.));
        let left = Some(Button::Left);
        assert_eq!(said(&mut h), [
            mouse(Act::Move, None, (10., 20.), (5., 15.), 0, NONE),
            mouse(Act::Move, None, (10., 20.), (0., 0.), 0, NONE),
            mouse(Act::Down, left, (10., 20.), (0., 0.), 1, NONE),
            mouse(Act::Move, left, (30.5, 20.), (20.5, 0.), 0, NONE),
            mouse(Act::Move, left, (40., 25.), (9.5, 5.), 0, NONE),
            mouse(Act::Up, left, (40., 25.), (0., 0.), 1, NONE),
            mouse(Act::Move, None, (41., 25.), (1., 0.), 0, NONE),
        ]);
        h.lift(Button::Left, (41., 25.));
        assert_eq!(said(&mut h), [], "nothing was down");
    }

    #[test]
    fn clicks_are_counted_and_modifiers_apply_to_everything() {
        let mut h = one();
        h.key("⌘", true);
        h.key("⌘", true);
        for clicks in [1, 2, 9] {
            h.press(Button::Right, (1., 1.), clicks);
            h.lift(Button::Right, (1., 1.));
        }
        h.scroll(0., 3.);
        h.key("c", true);
        h.key("c", true);
        h.key("c", false);
        h.key("⌘", false);
        h.key("⌘", false);
        let got = said(&mut h);
        let counts: Vec<_> = got.iter().filter_map(|e| match e {
            Event::Mouse { act: Act::Down | Act::Up, clicks, flags, .. } => { assert_eq!(*flags, CMD); Some(*clicks) }
            _ => None,
        }).collect();
        assert_eq!(counts, [1, 1, 2, 2, 3, 3]);
        let key = |name, down, repeat, flags| Event::Key { code: code(name), down, repeat, flags };
        assert_eq!(got[0], key("⌘", true, false, CMD));
        assert_eq!(got[got.len() - 5..], [
            Event::Scroll { dx: 0, dy: 3, flags: CMD },
            key("c", true, false, CMD), key("c", true, true, CMD), key("c", false, false, CMD),
            key("⌘", false, false, NONE),
        ]);
    }

    #[test]
    fn small_scrolls_add_up() {
        let mut h = one();
        for _ in 0..5 { h.scroll(-0.3, 0.5); }
        let scroll = |dx, dy| Event::Scroll { dx, dy, flags: NONE };
        assert_eq!(said(&mut h), [scroll(0, 1), scroll(-1, 1)]);
    }

    #[test]
    fn positions_stay_on_the_displays() {
        // One to the left and higher, with a gap below it.
        let mut h = hands(&[display(1, 0., 0., 1440., 900.), display(2, -1920., -180., 1920., 1080.)]);
        for (to, at) in [
            ((0., 0.), (-1920., -180.)),
            ((1920., 180.), (0., 0.)),
            ((1919.5, 180.), (-0.5, 0.)),
            ((-50., 5000.), (-1920., 899.9)),
            ((9999., 9999.), (1439.9, 899.9)),
            ((2000., 10.), (-0.1, -170.)),
            ((2000., 170.), (80., 0.)),
            ((1950., 0.), (-0.1, -180.)),
        ] {
            assert_eq!(h.go(to), Some(at), "{to:?}");
        }
        let mut none = hands(&[]);
        assert_eq!((none.go((1., 1.)), none.press(Button::Left, (1., 1.), 1)), (None, None));
        assert!(said(&mut none).is_empty() && !none.holds());
    }

    #[test]
    fn the_phone_hears_when_something_else_moves_the_cursor() {
        let mut h = hands(&[display(1, 0., 0., 100., 100.), display(2, -100., -50., 100., 100.)]);
        assert_eq!(h.strayed(), Some((105., 55.)));
        assert_eq!(h.strayed(), None);
        h.go((105.5, 55.));
        assert_eq!(h.strayed(), None);
        h.go((150., 60.));
        assert_eq!(h.strayed(), Some((105., 55.)));
    }

    #[test]
    fn every_key_on_the_phone_has_a_code() {
        for name in ["⌘", "⌥", "⌃", "⇧", "Esc", "Tab", "Space", "Return", "←", "↓", "↑", "→", "⌫", "Home", "End", "Page Up", "Page Down", "Forward Delete"]
            .map(String::from).into_iter().chain((1..=12).map(|n| format!("F{n}"))).chain((' '..='~').map(String::from)) {
            assert!(key(&name).is_some(), "{name}");
        }
        #[cfg(target_os = "macos")]
        for (name, code) in [("Space", (49, false)), (" ", (49, false)), ("A", (0, false)), ("?", (44, true)), ("+", (24, true)), ("=", (24, false)), ("~", (50, true)), ("Page Down", (121, false)), ("F5", (96, false))] {
            assert_eq!(key(name), Some(code), "{name}");
        }
        #[cfg(windows)]
        for (name, code) in [
            ("⌘", (0x5B, false)), ("⌥", (0x12, false)), ("⌃", (0x11, false)), ("⇧", (0x10, false)), ("Esc", (0x1B, false)), ("Return", (0x0D, false)),
            ("⌫", (0x08, false)), ("Forward Delete", (0x2E, false)), ("←", (0x25, false)), ("Page Down", (0x22, false)), ("F5", (0x74, false)),
            (" ", (0x20, false)), ("A", (0x41, false)), ("?", (0xBF, true)), ("+", (0xBB, true)), ("=", (0xBB, false)), ("~", (0xC0, true)),
        ] {
            assert_eq!(key(name), Some(code), "{name}");
        }
        for name in ["", "é", "!@", "Nope", "F13"] { assert_eq!(key(name), None, "{name}"); }
    }

    #[test]
    fn text_is_typed_whatever_it_is() {
        let mut h = one();
        h.key("⇧", true);
        said(&mut h);
        h.text("aé\r\n🙂");
        let key = |down| Event::Key { code: code("Return"), down, repeat: false, flags: NONE };
        assert_eq!(said(&mut h), [Event::Text("aé".into()), key(true), key(false), Event::Text("🙂".into())]);
        let long = "🙂".repeat(9) + "abবাংলা লেখা এখানে আছে";
        h.text(&long);
        let parts: Vec<_> = said(&mut h).into_iter().map(|e| match e { Event::Text(t) => t, other => panic!("{other:?}") }).collect();
        assert_eq!(parts.concat(), long);
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= 20));
    }

    #[test]
    fn everything_held_is_let_go() {
        let mut h = one();
        h.key("⇧", true);
        h.key("⌘", true);
        h.key("x", true);
        h.press(Button::Left, (9., 9.), 2);
        said(&mut h);
        assert!(h.holds());
        h.let_go();
        let key = |name, flags| Event::Key { code: code(name), down: false, repeat: false, flags };
        assert_eq!(said(&mut h), [
            mouse(Act::Up, Some(Button::Left), (5., 5.), (0., 0.), 2, SHIFT | CMD),
            key("x", SHIFT | CMD), key("⌘", SHIFT), key("⇧", NONE),
        ]);
        assert!(!h.holds());
        h.let_go();
        assert_eq!(said(&mut h), []);
        assert_eq!(h.desk.left, [SHIFT | CMD], "told once, before the keys");
    }
}
