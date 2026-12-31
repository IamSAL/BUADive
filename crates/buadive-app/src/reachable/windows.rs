use super::{Battery, Check, keep_awake, power, tailscale, windows_battery, windows_restarts, windows_sleep};
use anyhow::{Result, bail};
use buadive_core::{AppConfig, PhoneMode};
use chrono::Utc;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree, WIN32_ERROR};
use windows::Win32::System::Power::{
    GetPwrCapabilities, GetSystemPowerStatus, PowerCreateRequest, PowerGetActiveScheme, PowerReadACValueIndex,
    PowerReadDCValueIndex, PowerRequestExecutionRequired, PowerRequestSystemRequired, PowerSetRequest,
    SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Recovery::{
    RESTART_NO_PATCH, RESTART_NO_REBOOT, RegisterApplicationRestart, UnregisterApplicationRestart,
};
use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW};
use windows::Win32::System::SystemServices::{
    GUID_LIDCLOSE_ACTION, GUID_SLEEP_SUBGROUP, GUID_STANDBY_TIMEOUT, GUID_SYSTEM_BUTTON_SUBGROUP,
    POWER_REQUEST_CONTEXT_VERSION,
};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::core::{GUID, PWSTR, w};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Keeps the PC from falling asleep while it exists. The display still turns off and locks.
/// Windows drops it with the process, so quitting or crashing never leaves the PC awake.
struct Awake(#[allow(dead_code)] OwnedHandle);

impl Awake {
    fn start() -> Option<Self> {
        Self::request().inspect_err(|e| tracing::warn!("Could not keep this PC awake: {e}")).ok()
    }

    fn request() -> windows::core::Result<Self> {
        let mut reason: Vec<u16> = "BUA Dive stays reachable from your phone\0".encode_utf16().collect();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(reason.as_mut_ptr()) },
        };
        unsafe {
            let request = OwnedHandle::from_raw_handle(PowerCreateRequest(&context)?.0);
            let handle = HANDLE(request.as_raw_handle());
            PowerSetRequest(handle, PowerRequestSystemRequired)?;
            // Modern Standby can pause programs while the display is off.
            PowerSetRequest(handle, PowerRequestExecutionRequired)?;
            Ok(Self(request))
        }
    }
}

/// Starts or stops keeping the PC awake. Call at launch and after every settings change.
pub fn apply(config: &AppConfig) {
    static WANTED: LazyLock<Sender<bool>> = LazyLock::new(|| {
        let (sender, wanted) = channel();
        std::thread::spawn(move || keep_awake(wanted, Duration::from_secs(60), battery, Awake::start));
        sender
    });
    let _ = WANTED.send(config.phone_page && config.keep_awake);
    let changed = reopen_after_a_crash(config.launch_at_startup);
    if config.launch_at_startup && let Err(e) = changed { tracing::warn!("Could not set reopening after a crash: {e}"); }
}

/// Updates start Dive themselves, and after a reboot the login entry does.
/// Windows may ask the user first, and does nothing for a crash within the first minute.
fn reopen_after_a_crash(on: bool) -> windows::core::Result<()> {
    unsafe {
        if on { RegisterApplicationRestart(w!("gui --background"), RESTART_NO_PATCH | RESTART_NO_REBOOT) } else { UnregisterApplicationRestart() }
    }
}

fn battery() -> Option<Battery> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    windows_battery(status.ACLineStatus, status.BatteryFlag, status.BatteryLifePercent)
}

pub fn set_daily_wake(_time: Option<&str>) -> Result<()> {
    bail!("Waking up every day works on a Mac only.")
}

/// What could cut the user off, worst first. Runs commands, so call it off the main thread.
pub fn checks(config: &AppConfig) -> Vec<Check> {
    let mut found = Vec::new();
    if config.phone_mode == PhoneMode::Tailscale {
        found.push(tailscale(tailscale_status().as_deref(), Utc::now()));
    }
    let battery = battery();
    let on_battery = battery.is_some_and(|b| b.in_use);
    let lid = has_lid().then(|| power_setting(&GUID_SYSTEM_BUTTON_SUBGROUP, &GUID_LIDCLOSE_ACTION, on_battery).unwrap_or(1));
    found.extend(windows_sleep(config.keep_awake, power_setting(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT, on_battery), lid));
    found.extend(battery.map(power));
    found.extend(windows_restarts(crate::startup::is_launch_at_startup_enabled(), update_waits_for_restart()));
    found.sort_by_key(|check| check.ok);
    found
}

/// `None` when Tailscale is not installed.
fn tailscale_status() -> Option<String> {
    let program = PathBuf::from(std::env::var_os("ProgramFiles")?).join(r"Tailscale\tailscale.exe");
    program.is_file().then(|| {
        Command::new(program).args(["status", "--json", "--peers=false"]).creation_flags(CREATE_NO_WINDOW).output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default()
    })
}

fn has_lid() -> bool {
    let mut able = SYSTEM_POWER_CAPABILITIES::default();
    unsafe { GetPwrCapabilities(&mut able) }.as_bool() && able.LidPresent.as_bool()
}

/// A setting of the power plan in use, which has separate values for running on battery.
fn power_setting(group: &GUID, setting: &GUID, on_battery: bool) -> Option<u32> {
    let mut plan = std::ptr::null_mut();
    let mut value = 0;
    unsafe {
        PowerGetActiveScheme(HKEY::default(), &mut plan).ok().ok()?;
        let read = if on_battery {
            WIN32_ERROR(PowerReadDCValueIndex(HKEY::default(), Some(plan), Some(group), Some(setting), &mut value))
        } else {
            PowerReadACValueIndex(HKEY::default(), Some(plan), Some(group), Some(setting), &mut value)
        };
        LocalFree(HLOCAL(plan.cast()));
        read.is_ok().then_some(value)
    }
}

/// Windows keeps this key until the restart.
fn update_waits_for_restart() -> bool {
    let mut key = HKEY::default();
    unsafe {
        let waits = RegOpenKeyExW(HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired"),
            0, KEY_QUERY_VALUE, &mut key).is_ok();
        if waits { let _ = RegCloseKey(key); }
        waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "keeps this PC awake for a moment and prints what is true of it"]
    fn windows_real_power_request_starts_and_ends() {
        let first = Awake::request().unwrap();
        let second = Awake::request().unwrap();
        drop(first);
        drop(second);
        reopen_after_a_crash(true).unwrap();
        reopen_after_a_crash(false).unwrap();
        for mode in [PhoneMode::Tailscale, PhoneMode::Wifi] {
            println!("{mode:?}");
            for check in checks(&AppConfig { phone_mode: mode, ..Default::default() }) { println!("  {} {}", if check.ok { "ok  " } else { "warn" }, check.text); }
        }
    }
}
