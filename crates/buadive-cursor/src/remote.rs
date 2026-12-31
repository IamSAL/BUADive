//! What a phone needs to control this Mac: its picture as H.264, and its mouse and keyboard.
use objc2_core_foundation::{CFBoolean, CFNumber, CFString, CFType};
use objc2_core_graphics::{CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGEventSource, CGEventSourceStateID, CGEventType, CGGetActiveDisplayList, CGMainDisplayID, CGSessionCopyCurrentDictionary};
use std::sync::Arc;

mod capture;
mod encode;
mod flow;
mod hands;

pub use capture::{clock, watch};
pub use flow::Flow;
pub use hands::{Act, Button, Desk, Event, Hands, Point, ThisMac};

/// What to do with the next picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ask {
    pub key: bool,
    /// Also when nothing changed, for a sharper one.
    pub again: bool,
    /// Bits a second.
    pub rate: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub key: bool,
    /// When it was taken, in microseconds of `clock`.
    pub at: u64,
    /// H.264 in Annex B.
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum Shot {
    /// There is something new to `take`.
    Changed,
    /// The answer to `take`. `None` when it could not be encoded.
    Picture(Option<Picture>),
    Stopped { by_user: bool },
}

pub type Tell = Arc<dyn Fn(Shot) + Send + Sync>;

/// Dropping it stops the recording.
pub trait Camera: Send {
    /// Encodes the newest picture. `false` when there is nothing to encode, and then no answer comes.
    fn take(&mut self, ask: Ask) -> bool;
}

/// In global points. The main display starts at 0, 0.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: u32,
    pub main: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Pixels in a point.
    pub scale: f64,
}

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

/// The top left corner of all displays together, which is 0, 0 for the phone.
pub fn corner(displays: &[Display]) -> Point {
    let least = |side: fn(&Display) -> f64| displays.iter().map(side).reduce(f64::min).unwrap_or_default();
    (least(|d| d.x), least(|d| d.y))
}

/// What the phone sees: which displays, and where each of them goes in the picture.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// `None` for all of them.
    pub monitor: Option<u32>,
    /// Pixels.
    pub w: usize,
    pub h: usize,
    /// Points, from `corner`.
    pub x: f64,
    pub y: f64,
    pub pw: f64,
    pub ph: f64,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part { pub display: u32, pub x: usize, pub y: usize, pub w: usize, pub h: usize }

impl View {
    /// A display that is gone becomes the main one. `None` without any display.
    pub fn of(displays: &[Display], monitor: Option<u32>, max: u32) -> Option<Self> {
        let main = displays.iter().find(|d| d.main).or(displays.first())?;
        let shown: Vec<&Display> = match monitor {
            Some(id) => vec![displays.iter().find(|d| d.id == id).unwrap_or(main)],
            None => displays.iter().collect(),
        };
        let edge = |side: fn(&Display) -> f64, pick: fn(f64, f64) -> f64| shown.iter().map(|d| side(d)).reduce(pick).unwrap_or_default();
        let (left, top) = (edge(|d| d.x, f64::min), edge(|d| d.y, f64::min));
        let (pw, ph) = (edge(|d| d.x + d.w, f64::max) - left, edge(|d| d.y + d.h, f64::max) - top);
        let scale = edge(|d| d.scale, f64::max).min(f64::from(max) / pw.max(ph));
        // H.264 has colour for every second pixel only.
        let even = |points: f64| (points * scale / 2.).round() as usize * 2;
        let size = |points: f64| even(points).max(2);
        let corner = corner(displays);
        let parts = shown.iter()
            .map(|d| Part { display: d.id, x: even(d.x - left), y: even(d.y - top), w: size(d.w), h: size(d.h) }).collect();
        Some(Self { monitor: monitor.map(|_| shown[0].id), w: size(pw), h: size(ph), x: left - corner.0, y: top - corner.1, pw, ph, parts })
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_is_one_display_or_all_of_them() {
        let display = |id, x, y, w, h, scale| Display { id, main: id == 1, x, y, w, h, scale };
        let part = |display, x, y, w, h| Part { display, x, y, w, h };
        let two = [display(1, 0., 0., 1512., 982., 2.), display(2, -1920., -100., 1920., 1080., 1.)];

        let main = View::of(&two, Some(1), 1920).unwrap();
        assert_eq!(main, View { monitor: Some(1), w: 1920, h: 1246, x: 1920., y: 100., pw: 1512., ph: 982., parts: vec![part(1, 0, 0, 1920, 1246)] });
        assert_eq!(View::of(&two, Some(9), 1920), Some(main), "a display that is gone");
        let side = View::of(&two, Some(2), 4096).unwrap();
        assert_eq!((side.w, side.h, side.x, side.y), (1920, 1080, 0., 0.), "never larger than it is");

        let all = View::of(&two, None, 1716).unwrap();
        assert_eq!((all.monitor, all.w, all.h, all.x, all.y, all.pw, all.ph), (None, 1716, 542, 0., 0., 3432., 1082.));
        assert_eq!(all.parts, [part(1, 960, 50, 756, 492), part(2, 0, 0, 960, 540)]);
        assert_eq!(View::of(&[], None, 1920), None);
    }

    /// Records this Mac's screen, so only when asked: `cargo test -p buadive-cursor real -- --ignored --nocapture`.
    /// `OUT` names a file for the video, `SECONDS` says how long.
    #[test]
    #[ignore]
    fn the_real_screen_becomes_video() {
        let seconds = std::env::var("SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(4);
        let all = displays();
        let view = View::of(&all, Some(all[0].id), 1920).unwrap();
        println!("{all:?}\n{view:?}, locked: {}", locked());
        let (tx, rx) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        let mut camera = watch(&view, 4_000_000, Arc::new(move |shot| { let _ = tx.send((clock(), shot)); })).unwrap();
        println!("started after {:?}", started.elapsed());
        let (mut busy, mut key, mut changes, mut quiet) = (false, true, 0, None);
        let (mut file, mut late, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
        while started.elapsed().as_secs() < seconds {
            match rx.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok((_, Shot::Changed)) => { changes += 1; quiet = None; }
                Ok((at, Shot::Picture(Some(picture)))) => {
                    busy = false;
                    key = false;
                    if quiet.is_none() { quiet = Some(at); late.push(at - picture.at as i64); }
                    if picture.key || picture.data.len() > 50_000 { println!("key {} {} bytes at {:?}", picture.key, picture.data.len(), started.elapsed()); }
                    sizes.push(picture.data.len());
                    file.extend(picture.data);
                }
                Ok((_, other)) => panic!("{other:?}"),
                Err(_) => {}
            }
            let again = quiet.is_some_and(|at| at > 0 && clock() - at > 150_000);
            if !busy {
                busy = camera.take(Ask { key, again, rate: 4_000_000 });
                if busy && again { quiet = Some(-1); }
            }
        }
        late.sort();
        println!("{changes} changes, {} pictures, {} kB, largest {:?}, capture to encoded: median {:?} us, 95% {:?}, most {:?}",
            sizes.len(), file.len() / 1000, sizes.iter().max(), late.get(late.len() / 2), late.get(late.len() * 95 / 100), late.last());
        if let Ok(out) = std::env::var("OUT") { std::fs::write(out, file).unwrap(); }
    }
}
