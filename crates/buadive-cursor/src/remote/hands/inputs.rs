//! What Windows has to be sent for the phone's mouse and keyboard, in its order for `SendInput`.
use super::{Act, Button, Event, Flags, Point};
use std::time::{Duration, Instant};

const SHIFT: u16 = 0x10;
/// Belongs to no key.
const NOTHING: u16 = 0xE8;
/// A whole step of a mouse wheel, and how far browsers and most programs move for it.
const STEP: f64 = 120.;
const STEP_PIXELS: f64 = 100.;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    /// In 65536ths of all displays together.
    Move { x: i32, y: i32 },
    Press { button: Button, down: bool },
    Wheel { turn: i32, sideways: bool },
    Key { code: u16, down: bool },
    /// Types this UTF-16 unit, whatever the keyboard's layout.
    Unit { unit: u16, down: bool },
}

/// The PC's settings.
#[derive(Debug, Clone, Copy)]
pub struct Pc {
    /// Of all displays together, in pixels.
    pub left: i32,
    pub top: i32,
    pub w: i32,
    pub h: i32,
    /// The display's scale at the cursor.
    pub scale: f64,
    /// For left-handed people. Windows is told about the physical buttons.
    pub swapped: bool,
    /// Two clicks no longer and no farther apart than this are a double click.
    pub double: (Duration, i32),
}

impl Pc {
    fn press(&self, button: Button, down: bool) -> Input {
        let button = match button {
            Button::Left if self.swapped => Button::Right,
            Button::Right if self.swapped => Button::Left,
            button => button,
        };
        Input::Press { button, down }
    }
}

#[derive(Default)]
pub struct Inputs {
    shift: bool,
    /// Parts of the wheel's smallest turn.
    rest: Point,
    clicked: Option<(Button, (i32, i32), Instant)>,
    /// Where the phone pressed last, and where the button went down instead.
    aimed: Option<((i32, i32), (i32, i32))>,
    held: Vec<Input>,
}

impl Inputs {
    /// Everything but text, which is `typed` one character at a time.
    pub fn of(&mut self, event: &Event, pc: &Pc, now: Instant) -> Vec<Input> {
        match *event {
            Event::Mouse { act, button, at, clicks, .. } => {
                // At the far edges it ends in .9 of the last pixel.
                let mut at = (at.0.floor() as i32, at.1.floor() as i32);
                let press = button.filter(|_| act != Act::Move);
                if let Some(button) = press && act == Act::Down {
                    let asked = at;
                    at = self.aim(button, asked, clicks, pc, now);
                    self.aimed = Some((asked, at));
                } else if act == Act::Up && let Some((_, aimed)) = self.aimed.filter(|(asked, _)| *asked == at) {
                    // Or a click would be a small drag, which selects text.
                    at = aimed;
                }
                let to = Input::Move { x: part(at.0 - pc.left, pc.w), y: part(at.1 - pc.top, pc.h) };
                [Some(to), press.map(|button| pc.press(button, act == Act::Down))].into_iter().flatten().collect()
            }
            Event::Scroll { dx, dy, .. } => {
                let step = STEP / (STEP_PIXELS * pc.scale);
                // Turned forward, the content comes down. Turned to the right, it goes left.
                let turn = (self.rest.0 - f64::from(dx) * step, self.rest.1 + f64::from(dy) * step);
                self.rest = (turn.0.fract(), turn.1.fract());
                [(turn.0, true), (turn.1, false)].into_iter()
                    .map(|(turn, sideways)| (turn as i32, sideways)).filter(|(turn, _)| *turn != 0)
                    .map(|(turn, sideways)| Input::Wheel { turn, sideways }).collect()
            }
            Event::Key { code, down, flags, .. } => {
                if code == SHIFT { self.shift = down; }
                let key = Input::Key { code, down };
                // A character that needs Shift, which nobody holds.
                if down && flags.contains(Flags::SHIFT) && !self.shift {
                    vec![Input::Key { code: SHIFT, down: true }, key, Input::Key { code: SHIFT, down: false }]
                } else { vec![key] }
            }
            Event::Text(_) => Vec::new(),
        }
    }

    /// Windows counts clicks by itself, by time and place, and the phone has counted them already.
    fn aim(&mut self, button: Button, at: (i32, i32), clicks: u8, pc: &Pc, now: Instant) -> (i32, i32) {
        let (time, near) = pc.double;
        let last = self.clicked.filter(|(last, spot, _)| *last == button && (spot.0 - at.0).abs().max((spot.1 - at.1).abs()) <= near);
        let at = match last {
            Some((_, spot, _)) if clicks > 1 => spot,
            // A tap and then a drag would be a double click here, which picks up words and enlarges windows.
            Some((_, spot, when)) if now - when <= time => (at.0, if spot.1 - pc.top > pc.h / 2 { spot.1 - near } else { spot.1 + near }),
            _ => at,
        };
        self.clicked = Some((button, at, now));
        at
    }

    /// Hears whether Windows took a press or release. The answer has to be sent again later: Windows
    /// refused the release of something that is down.
    pub fn sent(&mut self, event: &Event, pc: &Pc, taken: bool) -> Option<Input> {
        let (down, release) = match *event {
            Event::Key { code, down, .. } => (down, Input::Key { code, down: false }),
            Event::Mouse { act, button: Some(button), .. } if act != Act::Move => (act == Act::Down, pc.press(button, false)),
            _ => return None,
        };
        let held = self.held.iter().position(|held| *held == release);
        match (down, held) {
            (true, None) if taken => { self.held.push(release); None }
            (false, Some(held)) => Some(self.held.remove(held)).filter(|_| !taken),
            _ => None,
        }
    }
}

/// The Windows key let go alone opens the Start menu, and Alt the program's menu. Not after another key.
pub fn hide(held: Flags) -> Vec<Input> {
    if !held.contains(Flags::COMMAND) && !held.contains(Flags::ALT) { return Vec::new(); }
    [true, false].map(|down| Input::Key { code: NOTHING, down }).into()
}

pub fn typed(c: char) -> Vec<Input> {
    c.encode_utf16(&mut [0; 2]).iter().flat_map(|&unit| [true, false].map(|down| Input::Unit { unit, down })).collect()
}

/// The middle of the pixel, because Windows rounds down to a whole one.
fn part(at: i32, size: i32) -> i32 {
    let size = i64::from(size.max(1));
    ((i64::from(at) * 2 + 1) * 65536 / (size * 2)).clamp(0, 65535) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: u16 = 0x5B;
    const PC: Pc = Pc { left: -1920, top: -180, w: 4480, h: 1620, scale: 1., swapped: false, double: (Duration::from_millis(500), 4) };

    /// The pixel Windows makes of it.
    fn pixel(part: i32, size: i32) -> i32 { (i64::from(part) * i64::from(size) >> 16) as i32 }

    fn mouse(act: Act, button: Option<Button>, at: Point, clicks: u8) -> Event {
        Event::Mouse { act, button, at, by: (0., 0.), clicks, flags: Flags::NONE }
    }

    fn key(code: u16, down: bool, flags: Flags) -> Event { Event::Key { code, down, repeat: false, flags } }

    fn spot(inputs: &[Input]) -> (i32, i32) {
        let Input::Move { x, y } = inputs[0] else { panic!("{inputs:?}") };
        (pixel(x, PC.w) + PC.left, pixel(y, PC.h) + PC.top)
    }

    #[test]
    fn every_pixel_is_hit() {
        for size in [1, 768, 1080, 1366, 3840, 5760, 7681, 11520, 32768] {
            for at in 0..size {
                let to = part(at, size);
                assert_eq!((pixel(to, size), (0..65536).contains(&to)), (at, true), "of {size}");
            }
        }
        for (at, there) in [((-1920., -180.), (-1920, -180)), ((-0.1, -170.), (-1, -170)), ((0., 0.), (0, 0)), ((2559.9, 1439.9), (2559, 1439))] {
            assert_eq!(spot(&Inputs::default().of(&mouse(Act::Move, None, at, 0), &PC, Instant::now())), there);
        }
    }

    #[test]
    fn a_button_goes_down_where_the_cursor_is_brought() {
        let press = |pc: &Pc, act, button| Inputs::default().of(&mouse(act, Some(button), (5., 5.), 1), pc, Instant::now());
        let to = Input::Move { x: part(5 - PC.left, PC.w), y: part(5 - PC.top, PC.h) };
        assert_eq!(press(&PC, Act::Down, Button::Left), [to, Input::Press { button: Button::Left, down: true }]);
        assert_eq!(press(&PC, Act::Up, Button::Right), [to, Input::Press { button: Button::Right, down: false }]);
        assert_eq!(press(&PC, Act::Move, Button::Left), [to], "a drag");
        assert_eq!(press(&Pc { swapped: true, ..PC }, Act::Down, Button::Left)[1], Input::Press { button: Button::Right, down: true });
    }

    #[test]
    fn windows_counts_clicks_as_the_phone_does() {
        let start = Instant::now();
        let mut inputs = Inputs::default();
        let mut down = |ms, button, at, clicks| spot(&inputs.of(&mouse(Act::Down, Some(button), at, clicks), &PC, start + Duration::from_millis(ms)));
        let (left, right) = (Button::Left, Button::Right);
        assert_eq!(down(0, left, (100., 0.), 1), (100, 0));
        assert_eq!(down(200, left, (103., 2.), 2), (100, 0), "close enough for the phone");
        assert_eq!(down(400, left, (100., 0.), 3), (100, 0));
        assert_eq!(down(600, left, (100., 0.), 1), (100, 4), "a new first click");
        assert_eq!(down(700, right, (100., 0.), 1), (100, 0));
        assert_eq!(down(800, right, (100., 50.), 1), (100, 50), "far away");
        assert_eq!(down(1400, right, (100., 50.), 1), (100, 50), "much later");
        assert_eq!(down(1500, left, (9., 1439.), 1), (9, 1439));
        assert_eq!(down(1600, left, (9., 1439.), 1), (9, 1435), "not past the edge");
    }

    #[test]
    fn a_click_that_is_moved_goes_up_where_it_went_down() {
        let mut inputs = Inputs::default();
        let mut at = |act, at, clicks| spot(&inputs.of(&mouse(act, Some(Button::Left), at, clicks), &PC, Instant::now()));
        let (first, second) = ((100., 0.), (103., 2.));
        assert_eq!([at(Act::Down, first, 1), at(Act::Up, first, 1)], [(100, 0); 2]);
        assert_eq!([at(Act::Down, second, 2), at(Act::Up, second, 2)], [(100, 0); 2], "a double click");
        assert_eq!([at(Act::Down, first, 1), at(Act::Up, first, 1)], [(100, 4); 2], "a new first click");
        assert_eq!([at(Act::Down, first, 2), at(Act::Up, (300., 50.), 2)], [(100, 4), (300, 50)], "a drag");
    }

    #[test]
    fn the_wheel_turns_smoothly_and_the_content_follows_the_finger() {
        let mut inputs = Inputs::default();
        let mut scroll = |dx, dy, scale| inputs.of(&Event::Scroll { dx, dy, flags: Flags::NONE }, &Pc { scale, ..PC }, Instant::now());
        let wheel = |turn, sideways| Input::Wheel { turn, sideways };
        assert_eq!(scroll(0, 100, 1.), [wheel(120, false)], "forward, so the content comes down");
        assert_eq!(scroll(100, -100, 1.), [wheel(-120, true), wheel(-120, false)]);
        assert_eq!(scroll(0, 100, 2.), [wheel(60, false)]);
        let small: i32 = (0..50).flat_map(|_| scroll(0, -1, 1.)).map(|i| match i { Input::Wheel { turn, .. } => turn, other => panic!("{other:?}") }).sum();
        assert!((-60..=-59).contains(&small), "{small}");
    }

    #[test]
    fn shift_is_pressed_for_a_character_that_needs_it() {
        let mut inputs = Inputs::default();
        let mut press = |code, down, flags| inputs.of(&key(code, down, flags), &PC, Instant::now());
        let made = |code, down| Input::Key { code, down };
        let slash = 0xBF;
        assert_eq!(press(slash, true, Flags::SHIFT), [made(SHIFT, true), made(slash, true), made(SHIFT, false)]);
        assert_eq!(press(slash, false, Flags::SHIFT), [made(slash, false)]);
        assert_eq!(press(SHIFT, true, Flags::SHIFT), [made(SHIFT, true)]);
        assert_eq!(press(slash, true, Flags::SHIFT), [made(slash, true)], "it is held already");
        assert_eq!(press(SHIFT, false, Flags::NONE), [made(SHIFT, false)]);
        assert_eq!(press(slash, true, Flags::SHIFT).len(), 3);
    }

    #[test]
    fn text_is_typed_in_utf_16() {
        let units = |c| typed(c).into_iter().map(|i| match i { Input::Unit { unit, down } => (unit, down), other => panic!("{other:?}") }).collect::<Vec<_>>();
        assert_eq!(units('é'), [(0xE9, true), (0xE9, false)]);
        assert_eq!(units('🙂'), [(0xD83D, true), (0xD83D, false), (0xDE42, true), (0xDE42, false)]);
    }

    #[test]
    fn letting_go_opens_no_menu() {
        let nothing = [true, false].map(|down| Input::Key { code: NOTHING, down });
        for held in [Flags::COMMAND, Flags::ALT, Flags::ALT | Flags::SHIFT] { assert_eq!(hide(held), nothing); }
        for held in [Flags::NONE, Flags::SHIFT | Flags::CONTROL] { assert_eq!(hide(held), []); }
    }

    #[test]
    fn only_a_refused_release_of_something_held_is_sent_again() {
        let mut inputs = Inputs::default();
        let (down, up) = (key(WIN, true, Flags::COMMAND), key(WIN, false, Flags::NONE));
        let release = Some(Input::Key { code: WIN, down: false });
        assert_eq!([(&down, true), (&down, true), (&up, false), (&up, false)].map(|(e, taken)| inputs.sent(e, &PC, taken)), [None, None, release, None]);
        assert_eq!([(&down, true), (&up, true)].map(|(e, taken)| inputs.sent(e, &PC, taken)), [None, None]);
        assert_eq!([(&down, false), (&up, false)].map(|(e, taken)| inputs.sent(e, &PC, taken)), [None, None], "it never went down");
        let button = |act| mouse(act, Some(Button::Left), (0., 0.), 1);
        assert_eq!(inputs.sent(&button(Act::Down), &PC, true), None);
        assert_eq!(inputs.sent(&button(Act::Move), &PC, false), None);
        assert_eq!(inputs.sent(&button(Act::Up), &PC, false), Some(Input::Press { button: Button::Left, down: false }));
    }
}
