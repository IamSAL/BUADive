//! What Windows' answers about displays, the lock and the last input mean.
use super::Display;
use std::time::Duration;

/// Main display first, so the order is the same every time.
pub fn arrange(mut displays: Vec<Display>) -> Vec<Display> {
    displays.sort_by_key(|d| (!d.main, d.id));
    let mut all: Vec<Display> = Vec::new();
    for d in displays {
        // A mirrored display shows the same picture.
        if d.w < 1. || d.h < 1. || all.iter().any(|a| (a.x, a.y, a.w, a.h) == (d.x, d.y, d.w, d.h)) { continue; }
        all.push(d);
    }
    all
}

/// The 2 of `\\.\DISPLAY2`. Unlike a monitor's handle, it outlives a change of resolution.
pub fn display_id(device: &[u16]) -> u32 {
    let name = String::from_utf16_lossy(device);
    let name = name.split('\0').next().unwrap_or_default();
    name[name.trim_end_matches(|c: char| c.is_ascii_digit()).len()..].parse().unwrap_or(0)
}

/// `None` when Windows doesn't know. `flags` is right since Windows 8; Windows 7 had the two swapped.
pub fn session_locked(active: bool, flags: i32) -> Option<bool> {
    match flags {
        // Someone else is at the PC, or a remote session was left.
        _ if !active => Some(true),
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// Both are Windows' milliseconds, which start again at 0 after 49 days.
pub fn since(last: u32, now: u32) -> Duration {
    let ms = now.wrapping_sub(last);
    // An input may carry a time slightly ahead of the clock.
    Duration::from_millis(if ms > u32::MAX - 60_000 { 0 } else { ms.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_keep_their_order_and_mirrored_ones_count_once() {
        let display = |id, x, w| Display { id, main: id == 2, x, y: 0., w, h: 1080., scale: 1. };
        let (left, main, copy, off) = (display(1, -1920., 1920.), display(2, 0., 2560.), display(3, 0., 2560.), display(4, 0., 0.));
        let tidy = vec![main.clone(), left.clone()];
        assert_eq!(arrange(vec![copy.clone(), left.clone(), off.clone(), main.clone()]), tidy);
        assert_eq!(arrange(vec![main, off, copy, left]), tidy);
        assert_eq!(arrange(Vec::new()), []);
    }

    #[test]
    fn a_display_is_known_by_its_number() {
        let id = |name: &str| {
            let mut device = [0; 32];
            for (to, from) in device.iter_mut().zip(name.encode_utf16()) { *to = from; }
            display_id(&device)
        };
        assert_eq!(id(r"\\.\DISPLAY1"), 1);
        assert_eq!(id(r"\\.\DISPLAY12"), 12);
        assert_eq!(id("WinDisc"), 0, "what a session without a display has");
        assert_eq!(id(""), 0);
    }

    #[test]
    fn only_a_session_in_use_and_known_to_be_open_is_unlocked() {
        assert_eq!(session_locked(true, 1), Some(false));
        assert_eq!(session_locked(true, 0), Some(true));
        assert_eq!(session_locked(true, -1), None);
        assert_eq!(session_locked(false, 1), Some(true));
    }

    #[test]
    fn the_time_since_the_last_input_survives_the_clock_starting_again() {
        assert_eq!(since(1_000, 4_500), Duration::from_millis(3_500));
        assert_eq!(since(u32::MAX - 999, 500), Duration::from_millis(1_500));
        assert_eq!(since(1_016, 1_000), Duration::ZERO);
        assert_eq!(since(5, 5), Duration::ZERO);
    }
}
