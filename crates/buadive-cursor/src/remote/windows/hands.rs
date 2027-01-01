//! The phone's mouse and keyboard on this PC.
use crate::input::{send_inputs_raw, vk_input};
use crate::remote::hands::inputs::{Input, Inputs, Pc, hide, typed};
use crate::remote::{Act, Button, Desk, Display, Event, Flags, Point};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, POINT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CXDOUBLECLK, SM_CXVIRTUALSCREEN, SM_CYDOUBLECLK, SM_CYVIRTUALSCREEN,
    SM_SWAPBUTTON, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::Owned;

/// Notepad on Windows 11 loses or repeats characters that come faster. On a slow PC 8 ms failed in half
/// of the tries and 16 in none.
const PACE: Duration = Duration::from_millis(16);
/// How often a release that Windows refused is tried again.
const AGAIN: Duration = Duration::from_millis(500);

/// This PC itself.
#[derive(Default)]
pub struct RealDesk(Inputs);

impl Desk for RealDesk {
    fn post(&mut self, event: Event) {
        if let Event::Text(text) = &event {
            for c in text.chars() {
                send(&typed(c));
                std::thread::sleep(PACE);
            }
            return;
        }
        let pc = pc();
        let refused = matches!(event, Event::Key { .. } | Event::Mouse { act: Act::Down | Act::Up, .. }) && self.refused();
        let taken = send(&self.0.of(&event, &pc, Instant::now())) && !refused;
        // A locked screen or a program with more rights would leave it down for whatever comes after.
        if let Some(release) = self.0.sent(&event, &pc, taken) {
            std::thread::spawn(move || loop {
                std::thread::sleep(AGAIN);
                if !refused_in_front() && send(&[release]) { break; }
            });
        }
    }

    fn leaving(&mut self, held: Flags) {
        send(&hide(held));
    }

    fn refused(&self) -> bool {
        refused_in_front()
    }

    fn cursor(&self) -> Option<Point> {
        crate::input::cursor_pos().map(|(x, y)| (x.into(), y.into()))
    }

    fn displays(&self) -> Vec<Display> {
        crate::remote::displays()
    }
}

fn pc() -> Pc {
    let (x, y) = crate::input::cursor_pos().unwrap_or_default();
    let (mut dpi, mut same) = (96, 96);
    unsafe {
        let _ = GetDpiForMonitor(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        Pc {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            scale: f64::from(dpi) / 96.,
            swapped: GetSystemMetrics(SM_SWAPBUTTON) != 0,
            double: (Duration::from_millis(GetDoubleClickTime().into()), GetSystemMetrics(SM_CXDOUBLECLK).max(GetSystemMetrics(SM_CYDOUBLECLK))),
        }
    }
}

/// `false` while another desktop, such as the locked screen, has the mouse and keyboard.
fn send(inputs: &[Input]) -> bool {
    send_inputs_raw(&inputs.iter().map(made).collect::<Vec<_>>()).is_ok()
}

fn made(input: &Input) -> INPUT {
    let mouse = |dx, dy, turn: i32, flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: turn as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    match *input {
        Input::Move { x, y } => mouse(x, y, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        Input::Press { button, down } => mouse(0, 0, 0, match (button, down) {
            (Button::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (Button::Left, false) => MOUSEEVENTF_LEFTUP,
            (Button::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (Button::Right, false) => MOUSEEVENTF_RIGHTUP,
        }),
        Input::Wheel { turn, sideways } => mouse(0, 0, turn, if sideways { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL }),
        Input::Key { code, down } => vk_input(VIRTUAL_KEY(code), !down),
        Input::Unit { unit, down } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    }
}

/// Windows drops what Dive sends to a program with more rights, such as one that runs as administrator.
/// It says nothing about it.
fn refused_in_front() -> bool {
    static OWN: OnceLock<Option<u32>> = OnceLock::new();
    let Some(own) = *OWN.get_or_init(|| level(unsafe { GetCurrentProcess() }).ok()) else { return false };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    if pid == 0 { return false; }
    let front = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map(|process| Owned::new(process)) };
    match front.and_then(|process| level(*process)) {
        Ok(front) => front > own,
        // Only a program with more rights hides them.
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

/// How much Windows trusts the process.
fn level(process: HANDLE) -> windows::core::Result<u32> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
        let token = Owned::new(token);
        // The label and its SID behind it, which has at most 68 bytes.
        let mut label = [0u64; 16];
        GetTokenInformation(*token, TokenIntegrityLevel, Some(label.as_mut_ptr().cast()), size_of_val(&label) as u32, &mut 0)?;
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        Ok(*GetSidSubAuthority(sid, u32::from(*GetSidSubAuthorityCount(sid)).saturating_sub(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::key_code;
    use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_EXTENDEDKEY;

    /// Made, but never sent.
    #[test]
    fn windows_gets_the_right_inputs() {
        let mouse = |input| { let made = made(&input); assert_eq!(made.r#type, INPUT_MOUSE); unsafe { made.Anonymous.mi } };
        let to = mouse(Input::Move { x: 7, y: 65535 });
        assert_eq!((to.dx, to.dy, to.dwFlags), (7, 65535, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK));
        let wheel = mouse(Input::Wheel { turn: -7, sideways: true });
        assert_eq!((wheel.mouseData as i32, wheel.dwFlags), (-7, MOUSEEVENTF_HWHEEL));
        assert_eq!(mouse(Input::Press { button: Button::Right, down: false }).dwFlags, MOUSEEVENTF_RIGHTUP);

        let key = |input| { let made = made(&input); assert_eq!(made.r#type, INPUT_KEYBOARD); unsafe { made.Anonymous.ki } };
        let unit = key(Input::Unit { unit: 0xD83D, down: false });
        assert_eq!((unit.wVk.0, unit.wScan, unit.dwFlags), (0, 0xD83D, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        for (name, scan, extended) in [("ctrl", 0x1D, false), ("shift", 0x2A, false), ("alt", 0x38, false), ("cmd", 0x5B, true), ("left", 0x4B, true), ("forwarddelete", 0x53, true), ("return", 0x1C, false), ("esc", 0x01, false)] {
            let made = key(Input::Key { code: key_code(name).unwrap(), down: true });
            assert_eq!((made.wScan, made.dwFlags), (scan, if extended { KEYEVENTF_EXTENDEDKEY } else { Default::default() }), "{name}");
        }
    }

    #[test]
    fn the_level_of_a_process_can_be_read_with_the_least_access() {
        let own = level(unsafe { GetCurrentProcess() }).unwrap();
        assert!(own >= 0x1000);
        let opened = unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, std::process::id()).unwrap()) };
        assert_eq!(level(*opened).unwrap(), own);
    }
}
