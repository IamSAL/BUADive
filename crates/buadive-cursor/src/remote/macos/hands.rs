//! The phone's mouse and keyboard on this Mac.
use crate::input::{key_code, modifier_flag};
use crate::remote::{Act, Button, Desk, Display, Event, Flags, Point};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType, CGMouseButton,
    CGScrollEventUnit,
};

/// This Mac itself.
#[derive(Default)]
pub struct RealDesk;

fn cg_flags(flags: Flags) -> CGEventFlags {
    Flags::NAMES.into_iter()
        .filter(|(_, flag)| flags.contains(*flag))
        .filter_map(|(name, _)| modifier_flag(key_code(name)?))
        .fold(CGEventFlags(0), |all, flag| all | flag)
}

/// What macOS makes of it: one event, or a press and a release for text.
fn events(event: &Event) -> Vec<CFRetained<CGEvent>> {
    use CGEventType as T;
    // A private source keeps keys held on the Mac's own keyboard out of these events.
    let source = CGEventSource::new(CGEventSourceStateID::Private);
    let source = source.as_deref();
    let (made, flags) = match event {
        Event::Mouse { act, button, at, by, clicks, flags } => {
            let (kind, button) = match (act, button) {
                (Act::Move, None) => (T::MouseMoved, CGMouseButton::Left),
                (Act::Move, Some(Button::Left)) => (T::LeftMouseDragged, CGMouseButton::Left),
                (Act::Move, Some(Button::Right)) => (T::RightMouseDragged, CGMouseButton::Right),
                (Act::Down, Some(Button::Right)) => (T::RightMouseDown, CGMouseButton::Right),
                (Act::Up, Some(Button::Right)) => (T::RightMouseUp, CGMouseButton::Right),
                (Act::Down, _) => (T::LeftMouseDown, CGMouseButton::Left),
                (Act::Up, _) => (T::LeftMouseUp, CGMouseButton::Left),
            };
            let event = CGEvent::new_mouse_event(source, kind, CGPoint { x: at.0, y: at.1 }, button);
            let fields = if *act == Act::Move {
                // 3D views read these, not the position.
                vec![(CGEventField::MouseEventDeltaX, by.0.round() as i64), (CGEventField::MouseEventDeltaY, by.1.round() as i64)]
            } else {
                vec![(CGEventField::MouseEventClickState, (*clicks).into())]
            };
            for (field, value) in fields { CGEvent::set_integer_value_field(event.as_deref(), field, value); }
            (vec![event], *flags)
        }
        Event::Scroll { dx, dy, flags } => (vec![CGEvent::new_scroll_wheel_event2(source, CGScrollEventUnit::Pixel, 2, *dy, *dx, 0)], *flags),
        Event::Key { code, down, repeat, flags } => {
            let event = CGEvent::new_keyboard_event(source, *code, *down);
            CGEvent::set_integer_value_field(event.as_deref(), CGEventField::KeyboardEventAutorepeat, (*repeat).into());
            (vec![event], *flags)
        }
        Event::Text(text) => {
            let units: Vec<u16> = text.encode_utf16().collect();
            let made = [true, false].map(|down| {
                let event = CGEvent::new_keyboard_event(source, 0, down);
                unsafe { CGEvent::keyboard_set_unicode_string(event.as_deref(), units.len() as _, units.as_ptr()) };
                event
            });
            (made.into(), Flags::NONE)
        }
    };
    let flags = cg_flags(flags);
    let made: Vec<_> = made.into_iter().flatten().collect();
    // Keep built-in flags such as the function flag on arrow keys.
    for event in &made { CGEvent::set_flags(Some(event), CGEvent::flags(Some(event)) | flags); }
    made
}

impl Desk for RealDesk {
    fn post(&mut self, event: Event) {
        for event in events(&event) { CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event)); }
    }

    fn cursor(&self) -> Option<Point> {
        let at = CGEvent::location(Some(&*CGEvent::new(None)?));
        Some((at.x, at.y))
    }

    fn displays(&self) -> Vec<Display> {
        crate::remote::displays()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made, but never posted.
    #[test]
    fn macos_gets_the_right_events() {
        use {CGEventField as F, CGEventType as T};
        const NONE: Flags = Flags::NONE;
        const CMD: Flags = Flags::COMMAND;
        const SHIFT: Flags = Flags::SHIFT;
        let one = |event| { let mut made = events(&event); assert_eq!(made.len(), 1); made.remove(0) };
        let field = |event: &CGEvent, field| CGEvent::integer_value_field(Some(event), field);
        let has = |event: &CGEvent, flags| CGEvent::flags(Some(event)).contains(cg_flags(flags));
        let mouse = |act, button, at, by, clicks, flags| Event::Mouse { act, button, at, by, clicks, flags };

        let left = Some(Button::Left);
        let drag = one(mouse(Act::Move, left, (-20.5, 7.), (-3., 4.4), 0, SHIFT));
        let at = CGEvent::location(Some(&drag));
        assert_eq!((CGEvent::r#type(Some(&drag)), at.x, at.y), (T::LeftMouseDragged, -20.5, 7.));
        assert_eq!((field(&drag, F::MouseEventDeltaX), field(&drag, F::MouseEventDeltaY)), (-3, 4));
        assert!(has(&drag, SHIFT) && !has(&drag, CMD));
        let click = one(mouse(Act::Down, Some(Button::Right), (1., 1.), (0., 0.), 2, NONE));
        assert_eq!((CGEvent::r#type(Some(&click)), field(&click, F::MouseEventClickState)), (T::RightMouseDown, 2));

        let scroll = one(Event::Scroll { dx: 5, dy: -7, flags: CMD });
        assert_eq!((field(&scroll, F::ScrollWheelEventPointDeltaAxis1), field(&scroll, F::ScrollWheelEventPointDeltaAxis2)), (-7, 5));
        assert!(field(&scroll, F::ScrollWheelEventIsContinuous) == 1 && has(&scroll, CMD));

        let key = |code, down, repeat, flags| one(Event::Key { code, down, repeat, flags });
        assert_eq!(CGEvent::r#type(Some(&key(55, true, false, CMD))), T::FlagsChanged);
        let c = key(8, true, true, CMD);
        assert_eq!((CGEvent::r#type(Some(&c)), field(&c, F::KeyboardEventKeycode), field(&c, F::KeyboardEventAutorepeat)), (T::KeyDown, 8, 1));
        assert!(has(&c, CMD) && has(&key(123, true, false, NONE), Flags::FUNCTION));

        let made = events(&Event::Text("é🙂".into()));
        assert_eq!(made.iter().map(|e| CGEvent::r#type(Some(e))).collect::<Vec<_>>(), [T::KeyDown, T::KeyUp]);
        let (mut units, mut len) = ([0; 20], 0);
        unsafe { CGEvent::keyboard_get_unicode_string(Some(&made[0]), 20, &mut len, units.as_mut_ptr()) };
        assert_eq!(String::from_utf16(&units[..len as usize]).unwrap(), "é🙂");
    }

    #[test]
    fn every_modifier_is_the_one_macos_knows() {
        use CGEventFlags as C;
        for (ours, theirs) in [
            (Flags::COMMAND, C::MaskCommand), (Flags::SHIFT, C::MaskShift), (Flags::ALT, C::MaskAlternate),
            (Flags::CONTROL, C::MaskControl), (Flags::FUNCTION, C::MaskSecondaryFn),
            (Flags::NONE, C(0)), (Flags::SHIFT | Flags::ALT, C::MaskShift | C::MaskAlternate),
        ] {
            assert_eq!(cg_flags(ours), theirs, "{ours:?}");
        }
    }
}
