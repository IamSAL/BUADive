//! The Mac or PC itself: its screens, whether it is locked, and locking it.
use anyhow::{Result, anyhow};
use base64::Engine;
use buadive_core::DEVICE;
use buadive_cursor::screenshot::{ScreenResolution, ScreenshotScope, capture_screen_jpeg, capture_screenshot};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
struct Monitor {
    id: u32,
    main: bool,
    /// Global points, on Windows pixels: `x`, `y`, `w`, `h`. The main display starts at 0, 0.
    bounds: (i32, i32, i32, i32),
}

/// Keeps an answer for a moment, for questions asked several times a second.
struct Recent<T>(parking_lot::Mutex<Option<(Instant, T)>>);

impl<T: Clone> Recent<T> {
    const fn new() -> Self { Self(parking_lot::Mutex::new(None)) }

    fn get(&self, keep: Duration, ask: impl FnOnce() -> T) -> T {
        let mut last = self.0.lock();
        if let Some((_, value)) = last.as_ref().filter(|(at, _)| at.elapsed() < keep) { return value.clone(); }
        let value = ask();
        *last = Some((Instant::now(), value.clone()));
        value
    }
}

pub fn monitors() -> Value {
    static MONITORS: Recent<Value> = Recent::new();
    MONITORS.get(Duration::from_secs(2), || place(displays()))
}

/// Screen Sharing sends one picture around every display, so its corner is 0, 0 there.
fn place(mut displays: Vec<Monitor>) -> Value {
    // A mirrored display shows the same picture.
    let mut seen = Vec::new();
    displays.retain(|m| !seen.contains(&m.bounds) && { seen.push(m.bounds); true });
    let left = displays.iter().map(|m| m.bounds.0).min().unwrap_or(0);
    let top = displays.iter().map(|m| m.bounds.1).min().unwrap_or(0);
    displays.iter().map(|m| {
        let (x, y, w, h) = m.bounds;
        json!({ "id": m.id, "main": m.main, "x": x - left, "y": y - top, "w": w, "h": h })
    }).collect()
}

#[cfg(target_os = "macos")]
fn displays() -> Vec<Monitor> {
    use objc2_core_foundation::CGRect;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(id: u32) -> CGRect;
        fn CGMainDisplayID() -> u32;
    }
    let mut ids = [0u32; 16];
    let mut count = 0;
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 { return Vec::new(); }
    let main = unsafe { CGMainDisplayID() };
    ids.iter().take(count as usize).map(|&id| {
        let r = unsafe { CGDisplayBounds(id) };
        Monitor { id, main: id == main, bounds: (r.origin.x as i32, r.origin.y as i32, r.size.width as i32, r.size.height as i32) }
    }).collect()
}

#[cfg(not(target_os = "macos"))]
fn displays() -> Vec<Monitor> {
    buadive_cursor::remote::displays().into_iter()
        .map(|d| Monitor { id: d.id, main: d.main, bounds: (d.x as i32, d.y as i32, d.w as i32, d.h as i32) }).collect()
}

pub fn screen_sharing() -> bool {
    static SHARING: Recent<bool> = Recent::new();
    SHARING.get(Duration::from_secs(3), || cfg!(target_os = "macos") && listening(5900))
}

/// Reads the list of open ports. Connecting would start a Screen Sharing session every time.
fn listening(port: u16) -> bool {
    std::process::Command::new("/usr/sbin/netstat").args(["-anp", "tcp"]).output()
        .is_ok_and(|out| has_listener(&String::from_utf8_lossy(&out.stdout), port))
}

fn has_listener(table: &str, port: u16) -> bool {
    table.lines().any(|line| {
        let mut columns = line.split_whitespace();
        let local = columns.nth(3).and_then(|address| address.rsplit_once('.'));
        columns.nth(1) == Some("LISTEN") && local.is_some_and(|(host, p)| p.parse() == Ok(port) && ["*", "127.0.0.1"].contains(&host))
    })
}

/// What a phone asks for with `max`, within reason. `None` is the usual picture.
pub fn longest_side(query: &str) -> Option<u32> {
    let max = query.split('&').find_map(|part| part.strip_prefix("max="))?;
    Some(max.parse::<u32>().ok()?.clamp(320, 3840))
}

/// Each size with its last picture, so phones that zoom and phones that don't never get each other's.
type Pictures = Vec<(Option<u32>, Instant, Vec<u8>)>;

async fn recent(kept: &mut Pictures, max: Option<u32>, take: impl Future<Output = Result<Vec<u8>>>) -> Result<Vec<u8>> {
    kept.retain(|(_, at, _)| at.elapsed() < Duration::from_millis(400));
    if let Some((.., picture)) = kept.iter().find(|(size, ..)| *size == max) { return Ok(picture.clone()); }
    let picture = take.await?;
    kept.push((max, Instant::now(), picture.clone()));
    Ok(picture)
}

/// The display with the front window, because that is where Dive works.
pub async fn screen(max: Option<u32>) -> Result<Vec<u8>> {
    if locked() { return Err(anyhow!("Your {DEVICE} is locked.")); }
    static KEPT: tokio::sync::Mutex<Pictures> = tokio::sync::Mutex::const_new(Vec::new());
    let asleep = || anyhow!("Your {DEVICE}'s screen didn't answer. It may be asleep.");
    recent(&mut *KEPT.lock().await, max, async {
        let shot = tokio::task::spawn_blocking(move || match max {
            Some(max) => capture_screen_jpeg(max),
            None => {
                let shot = capture_screenshot(ScreenResolution::P720, ScreenshotScope::Screen, &[])?;
                Ok(base64::engine::general_purpose::STANDARD.decode(shot.base64_data)?)
            }
        });
        let shot = tokio::time::timeout(Duration::from_secs(5), shot).await.map_err(|_| asleep())??;
        // Only the Mac's reasons are written for the user.
        #[cfg(windows)]
        let shot = shot.map_err(|e| {
            tracing::warn!("No picture for a phone: {e:#}");
            asleep()
        });
        shot
    }).await
}

/// Counts as someone using this computer for a moment, so the display is on for the task.
pub fn wake_display() {
    #[cfg(all(target_os = "macos", not(test)))]
    if let Ok(mut child) = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "30"]).spawn() {
        std::thread::spawn(move || child.wait());
    }
    #[cfg(all(windows, not(test)))]
    buadive_cursor::remote::wake_display();
}

/// Locks at once and waits until the system says so.
pub async fn lock() -> Result<()> {
    // `locked` also means that Windows covers the screen or doesn't answer, which must not pass for this.
    #[cfg(windows)]
    let locked = || buadive_cursor::remote::session_locked() == Some(true);
    if locked() { return Ok(()); }
    #[cfg(target_os = "macos")]
    {
        let lock = lock_function().ok_or_else(|| anyhow!("This version of macOS doesn't let Dive lock the screen."))?;
        unsafe { lock() };
    }
    #[cfg(windows)]
    if let Err(e) = unsafe { windows::Win32::System::Shutdown::LockWorkStation() } { tracing::warn!("Windows didn't lock: {e}"); }
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if locked() { return Ok(()); }
    }
    // The live screen can't press Windows+L: Windows takes it from a real keyboard only.
    Err(anyhow!(if cfg!(windows) { "Your PC didn't lock. Its settings may not allow it." } else { "Your Mac didn't lock. Lock it over the live screen instead." }))
}

/// What the Lock Screen item in the Apple menu uses. It needs no permission, unlike pressing ⌃⌘Q,
/// and doesn't depend on the "require password" setting, unlike turning the display off.
#[cfg(target_os = "macos")]
fn lock_function() -> Option<unsafe extern "C" fn() -> i32> {
    use std::ffi::{CStr, c_char, c_int, c_void};
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const LOGIN: &CStr = c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
    const RTLD_LAZY: c_int = 1;
    unsafe {
        let login = dlopen(LOGIN.as_ptr(), RTLD_LAZY);
        if login.is_null() { return None; }
        let lock = dlsym(login, c"SACLockScreenImmediate".as_ptr());
        (!lock.is_null()).then(|| std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(lock))
    }
}

#[cfg(target_os = "macos")]
pub fn locked() -> bool {
    use objc2::{msg_send, runtime::AnyObject};
    use objc2_foundation::{NSDictionary, NSString, ns_string};
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *mut NSDictionary<NSString, AnyObject>;
    }
    objc2::rc::autoreleasepool(|_| unsafe {
        let Some(session) = objc2::rc::Retained::from_raw(CGSessionCopyCurrentDictionary()) else { return true };
        session.objectForKey(ns_string!("CGSSessionScreenIsLocked")).is_some_and(|locked| msg_send![&*locked, boolValue])
    })
}

#[cfg(not(target_os = "macos"))]
pub fn locked() -> bool {
    buadive_cursor::remote::locked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_left_of_and_above_the_main_one_start_at_zero() {
        let monitor = |id, bounds| Monitor { id, main: id == 1, bounds };
        let placed = place(vec![monitor(1, (0, 0, 1440, 900)), monitor(2, (-1920, -180, 1920, 1080)), monitor(3, (0, 0, 1440, 900))]);
        assert_eq!(placed, json!([
            { "id": 1, "main": true, "x": 1920, "y": 180, "w": 1440, "h": 900 },
            { "id": 2, "main": false, "x": 0, "y": 0, "w": 1920, "h": 1080 },
        ]));
        assert_eq!(place(Vec::new()), json!([]));
    }

    #[test]
    fn only_a_listener_this_mac_can_reach_counts_as_screen_sharing() {
        let row = |local: &str, state: &str| format!("Proto Recv-Q Send-Q  Local Address  Foreign Address  (state)\ntcp4  0  0  {local}  *.*  {state}\n");
        assert!(has_listener(&row("*.5900", "LISTEN"), 5900));
        assert!(has_listener(&row("127.0.0.1.5900", "LISTEN"), 5900));
        for (local, state) in [("100.64.0.1.5900", "LISTEN"), ("127.0.0.1.5900", "ESTABLISHED"), ("*.15900", "LISTEN"), ("*.5901", "LISTEN")] {
            assert!(!has_listener(&row(local, state), 5900), "{local} {state}");
        }
        assert!(!has_listener("", 5900));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_answers_without_being_locked() {
        assert!(lock_function().is_some());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listening(port));
        drop(listener);
        assert!(!listening(port));
    }

    #[test]
    fn a_phone_asks_for_a_reasonable_size() {
        for (query, side) in [("", None), ("max=", None), ("max=big", None), ("max=-1", None), ("maximum=900", None),
            ("max=1", Some(320)), ("max=1920", Some(1920)), ("t=1&max=2560", Some(2560)), ("max=4000000000", Some(3840))] {
            assert_eq!(longest_side(query), side, "{query}");
        }
    }

    #[tokio::test]
    async fn pictures_are_kept_for_a_moment_and_for_their_own_size() {
        let mut kept = Pictures::new();
        let picture = |name: &str| std::future::ready(Ok(name.as_bytes().to_vec()));
        assert_eq!(recent(&mut kept, None, picture("small")).await.unwrap(), b"small");
        assert_eq!(recent(&mut kept, Some(2560), picture("large")).await.unwrap(), b"large");
        assert_eq!(recent(&mut kept, None, picture("newer")).await.unwrap(), b"small");
        assert_eq!(recent(&mut kept, Some(2560), picture("newer")).await.unwrap(), b"large");
        assert!(recent(&mut kept, Some(1920), std::future::ready(Err(anyhow!("asleep")))).await.is_err());
        assert_eq!(recent(&mut kept, Some(1920), picture("awake")).await.unwrap(), b"awake", "a failure is not kept");
        tokio::time::sleep(Duration::from_millis(410)).await;
        assert_eq!(recent(&mut kept, None, picture("newer")).await.unwrap(), b"newer");
        assert_eq!(kept.len(), 1, "old pictures are let go");
    }

    #[tokio::test]
    #[ignore = "takes pictures of this computer's screen, which needs Screen Recording permission on a Mac"]
    async fn a_larger_picture_never_has_more_than_the_display() {
        let size = |jpeg: &[u8]| {
            let at = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
            let side = |i: usize| u32::from(u16::from_be_bytes([jpeg[at + i], jpeg[at + i + 1]]));
            (side(7), side(5))
        };
        let most = buadive_cursor::remote::displays().iter().map(|d| (d.w.max(d.h) * d.scale) as u32).max().unwrap();
        for max in [None, Some(320), Some(1920), Some(2560), Some(3840)] {
            let begun = Instant::now();
            let jpeg = screen(max).await.unwrap();
            let (w, h) = size(&jpeg);
            println!("{max:?}: {w}x{h}, {} KB, {} ms", jpeg.len() / 1024, begun.elapsed().as_millis());
            assert!(w.max(h) <= max.unwrap_or(1280).min(most), "{w}x{h} for {max:?}");
        }
    }

    #[test]
    fn answers_are_kept_only_for_a_moment() {
        let recent = Recent::new();
        assert_eq!(recent.get(Duration::from_secs(60), || 1), 1);
        assert_eq!(recent.get(Duration::from_secs(60), || 2), 1);
        assert_eq!(recent.get(Duration::ZERO, || 3), 3);
    }
}
