//! The PC's displays, whether it is locked, and how long nobody used it.
use super::{Display, pc};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{BOOL, HANDLE, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::System::Power::{ES_DISPLAY_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SESSION, WTSActive, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, INPUT, INPUT_0, INPUT_MOUSE, LASTINPUTINFO, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::PWSTR;

mod capture;
mod encode;
mod hands;

pub use capture::{clock, watch};
pub use hands::RealDesk;

/// `id` is the number in the name DXGI gives the display too, as in `\\.\DISPLAY1`.
pub fn displays() -> Vec<Display> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, all: LPARAM) -> BOOL {
        let all = unsafe { &mut *(all.0 as *mut Vec<Display>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
            let r = info.monitorInfo.rcMonitor;
            all.push(Display {
                id: pc::display_id(&info.szDevice),
                main: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                x: r.left.into(), y: r.top.into(), w: (r.right - r.left).into(), h: (r.bottom - r.top).into(),
                scale: 1.,
            });
        }
        TRUE
    }
    let mut all = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut all as isize)) };
    pc::arrange(all)
}

/// Since the last input from anyone at the PC, a phone or a program.
pub fn unused() -> Duration {
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut last) }.as_bool() { return Duration::ZERO; }
    pc::since(last.dwTime, unsafe { GetTickCount() })
}

/// Also while another user is at the PC, and while Windows covers the screen with something of its own
/// that Dive can neither show nor use, such as a question for permission or a screen saver with a password.
pub fn locked() -> bool {
    session_locked() != Some(false) || !desktop_open()
}

/// Whether the PC needs its password or PIN again. `None` when Windows doesn't say.
pub fn session_locked() -> Option<bool> {
    let mut answer = PWSTR::null();
    let mut size = 0;
    unsafe {
        WTSQuerySessionInformationW(HANDLE::default(), WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut answer, &mut size).ok()?;
        let info = (size as usize >= size_of::<WTSINFOEXW>()).then(|| answer.0.cast::<WTSINFOEXW>().read_unaligned());
        WTSFreeMemory(answer.0.cast());
        let info = info.filter(|info| info.Level == 1)?.Data.WTSInfoExLevel1;
        pc::session_locked(info.SessionState == WTSActive, info.SessionFlags)
    }
}

struct Desktop(HDESK);

impl Drop for Desktop {
    fn drop(&mut self) { let _ = unsafe { CloseDesktop(self.0) }; }
}

impl Desktop {
    /// The one that has the keyboard and mouse.
    fn shown(access: DESKTOP_ACCESS_FLAGS) -> Option<Self> {
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, access) }.ok().map(Self)
    }

    fn name(&self) -> Option<String> {
        let mut name = [0u16; 32];
        unsafe { GetUserObjectInformationW(HANDLE(self.0.0), UOI_NAME, Some(name.as_mut_ptr().cast()), size_of_val(&name) as u32, None) }.ok()?;
        Some(String::from_utf16_lossy(&name).trim_end_matches('\0').to_owned())
    }
}

/// Whether the keyboard and mouse belong to the desktop with the user's windows.
fn desktop_open() -> bool {
    Desktop::shown(DESKTOP_READOBJECTS).and_then(|desktop| desktop.name()).is_some_and(|name| name.eq_ignore_ascii_case("Default"))
}

static FOLLOWS: AtomicBool = AtomicBool::new(false);

/// From now on this program sees and uses whatever desktop is shown. Only Windows' own may do that.
/// A locked PC has two: its cover is on the user's desktop, and the password is asked for on another.
pub fn follow_desktops() { FOLLOWS.store(true, Ordering::SeqCst); }

/// Windows gives every thread a desktop of its own, so each has to move before it looks or types.
fn follow() {
    const ALL: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x1000_0000);
    thread_local!(static ON: RefCell<Option<(String, Desktop)>> = const { RefCell::new(None) });
    if !FOLLOWS.load(Ordering::SeqCst) { return; }
    let Some((name, desktop)) = Desktop::shown(ALL).and_then(|desktop| Some((desktop.name()?, desktop))) else { return };
    ON.with_borrow_mut(|on| {
        if on.as_ref().is_some_and(|(old, _)| *old == name) { return; }
        match unsafe { SetThreadDesktop(desktop.0) } {
            // The old one may only be closed now that nothing uses it.
            Ok(()) => *on = Some((name, desktop)),
            Err(e) => tracing::warn!("This thread stays on its desktop: {e}"),
        }
    });
}

/// Turns the display on. Asking for it only keeps one on that is on already, so the mouse moves
/// a pixel and back as well.
pub fn wake_display() {
    let step = |dx| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dwFlags: MOUSEEVENTF_MOVE, ..Default::default() } },
    };
    follow();
    unsafe {
        SetThreadExecutionState(ES_DISPLAY_REQUIRED);
        SendInput(&[step(1), step(-1)], size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_pc_answers_the_same_twice() {
        let all = displays();
        assert_eq!(all, displays());
        for d in &all {
            assert_eq!(d.main, (d.x, d.y) == (0., 0.), "{all:?}");
            assert_eq!(all.iter().filter(|other| other.id == d.id).count(), 1, "{all:?}");
        }
        if locked() { return; }
        assert_eq!(session_locked(), Some(false));
        assert!(!all.is_empty());
    }
}
