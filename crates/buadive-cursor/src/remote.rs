//! What a phone needs to control this computer: its picture as H.264, and its mouse and keyboard.
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[cfg(any(windows, test))]
mod annex_b;
#[cfg(any(windows, test))]
mod nv12;
mod flow;
mod hands;
#[cfg(any(windows, test))]
mod pc;
mod sps;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

pub use flow::Flow;
pub use hands::{Act, Button, Desk, Event, Flags, Hands, Point};
pub use platform::{RealDesk, clock, displays, locked, unused, watch};
#[cfg(windows)]
pub use platform::{follow_desktops, session_locked, wake_display};

/// What to do with the next picture.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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

/// Why `watch` failed, when the user can do something about it. A context of the error, in words for the user.
#[derive(Debug, Clone, Copy)]
pub struct Unable(pub &'static str);

impl std::fmt::Display for Unable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str(self.0) }
}

/// Dropping it stops the recording.
pub trait Camera: Send {
    /// Encodes the newest picture. `false` when there is nothing to encode, and then no answer comes.
    fn take(&mut self, ask: Ask) -> bool;
}

/// In global points, which are pixels on Windows. The main display starts at 0, 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub id: u32,
    pub main: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Pixels in a point. Always 1 on Windows.
    pub scale: f64,
}

/// The top left corner of all displays together, which is 0, 0 for the phone.
pub fn corner(displays: &[Display]) -> Point {
    let least = |side: fn(&Display) -> f64| displays.iter().map(side).reduce(f64::min).unwrap_or_default();
    (least(|d| d.x), least(|d| d.y))
}

/// What the phone sees: which displays, and where each of them goes in the picture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
