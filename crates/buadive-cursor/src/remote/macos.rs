//! The Mac's displays, whether it is locked, and how long nobody used it.
use super::Display;
use objc2_core_foundation::{CFBoolean, CFNumber, CFString, CFType};
use objc2_core_graphics::{CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGEventSource, CGEventSourceStateID, CGEventType, CGGetActiveDisplayList, CGMainDisplayID, CGSessionCopyCurrentDictionary};

mod capture;
mod encode;
mod hands;

pub use capture::{clock, watch};
pub use hands::RealDesk;

pub fn displays() -> Vec<Display> {
    let mut ids = [0; 16];
    let mut count = 0;
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    let mut all: Vec<Display> = Vec::new();
    for &id in &ids[..count as usize] {
        let at = CGDisplayBounds(id);
        let (x, y, w, h) = (at.origin.x, at.origin.y, at.size.width, at.size.height);
        // A mirrored display shows the same picture.
        if w < 1. || h < 1. || all.iter().any(|d| (d.x, d.y, d.w, d.h) == (x, y, w, h)) { continue; }
        let scale = CGDisplayMode::pixel_width(CGDisplayCopyDisplayMode(id).as_deref()) as f64 / w;
        all.push(Display { id, main: id == CGMainDisplayID(), x, y, w, h, scale: scale.max(1.) });
    }
    all
}

/// Since the last input from anyone at the Mac, a phone or a program.
pub fn unused() -> std::time::Duration {
    // kCGAnyInputEventType
    let seconds = CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::CombinedSessionState, CGEventType(u32::MAX));
    std::time::Duration::try_from_secs_f64(seconds).unwrap_or_default()
}

/// Also while another user is at the Mac.
pub fn locked() -> bool {
    let Some(session) = CGSessionCopyCurrentDictionary() else { return true };
    let session = unsafe { session.cast_unchecked::<CFString, CFType>() };
    session.get(&CFString::from_static_str("CGSSessionScreenIsLocked")).is_some_and(|locked| {
        locked.downcast_ref::<CFBoolean>().map_or_else(|| locked.downcast_ref::<CFNumber>().and_then(CFNumber::as_i32) != Some(0), CFBoolean::as_bool)
    })
}
