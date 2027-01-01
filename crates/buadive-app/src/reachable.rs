//! Keeps this computer reachable while its user is away, and warns about what would cut them off.
use buadive_core::DEVICE;
use chrono::{DateTime, Utc};
use serde_json::Value;
#[cfg(any(windows, test))]
use std::sync::mpsc::{Receiver, RecvTimeoutError};
#[cfg(any(windows, test))]
use std::time::Duration;

#[cfg(target_os = "macos")]
#[path = "reachable/macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "reachable/windows.rs"]
mod platform;
pub use platform::{allow_closed_lid, apply, checks, set_daily_wake};

/// On battery at this charge or less the computer may sleep, so it does not run flat.
const LOW_BATTERY: u8 = 20;
const EXPIRES_SOON_DAYS: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub ok: bool,
    pub text: String,
}

fn good(text: &str) -> Check {
    Check { ok: true, text: text.into() }
}

fn bad(text: impl Into<String>) -> Check {
    Check { ok: false, text: text.into() }
}

/// `start` keeps the computer awake for as long as what it returns exists. The Mac has its own, which
/// also follows the phone.
#[cfg(any(windows, test))]
fn keep_awake<A>(wanted: Receiver<bool>, every: Duration, battery: impl Fn() -> Option<Battery>, start: impl Fn() -> Option<A>) {
    let (mut on, mut awake) = (false, None);
    loop {
        let change = if on { wanted.recv_timeout(every) } else { wanted.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        match change {
            Ok(next) => on = next,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if !on || battery().is_some_and(|b| b.is_low()) {
            awake = None;
        } else if awake.is_none() || cfg!(windows) {
            // Windows ends the request when somebody puts the PC to sleep, so there it is made anew.
            awake = start();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Battery {
    in_use: bool,
    percent: u8,
}

impl Battery {
    fn is_low(self) -> bool {
        self.in_use && self.percent <= LOW_BATTERY
    }
}

fn tailscale(status: Option<&str>, now: DateTime<Utc>) -> Check {
    let Some(status) = status else { return bad(format!("Tailscale isn't installed on this {DEVICE}. Install it and sign in.")) };
    let status: Value = serde_json::from_str(status).unwrap_or_default();
    match status["BackendState"].as_str() {
        Some("Running") => {}
        Some("NeedsLogin") => return bad("Tailscale is signed out. Open it and sign in."),
        Some("NeedsMachineAuth") => return bad(format!("Tailscale is waiting for approval of this {DEVICE}. Approve it in the Tailscale admin console.")),
        _ => return bad("Tailscale isn't connected. Open it and turn it on."),
    }
    // Absent when key expiry is turned off.
    let Some(expiry) = status["Self"]["KeyExpiry"].as_str().and_then(|time| time.parse::<DateTime<Utc>>().ok()) else {
        return good("Tailscale is connected");
    };
    if expiry <= now { return bad("Tailscale is signed out. Open it and sign in."); }
    let when = match (expiry - now).num_days() {
        0 => "within a day".into(),
        1 => "in 1 day".into(),
        days if days < EXPIRES_SOON_DAYS => format!("in {days} days"),
        _ => return good("Tailscale is connected"),
    };
    bad(format!("Tailscale signs out {when}. Turn off key expiry for this {DEVICE} in the Tailscale admin console."))
}

fn power(battery: Battery) -> Check {
    match battery {
        Battery { in_use: false, .. } => good("Plugged in"),
        low if low.is_low() => bad(format!("The battery is at {}%, so this {DEVICE} may sleep. Plug in to stay reachable.", low.percent)),
        // With Modern Standby, Windows ends the request on battery some minutes after the usual time to sleep.
        _ if cfg!(windows) => bad("On battery, so this PC may still fall asleep. Plug in to stay reachable."),
        _ => bad("On battery. Plug in to stay reachable."),
    }
}

/// Reads the fields of `SYSTEM_POWER_STATUS`. `None` on a PC without a battery.
#[cfg(any(windows, test))]
fn windows_battery(line: u8, flag: u8, percent: u8) -> Option<Battery> {
    const NO_BATTERY: u8 = 128;
    // 255 means unknown, and has this bit set too.
    if flag & NO_BATTERY != 0 { return None; }
    Some(Battery { in_use: line == 0, percent: percent.min(100) })
}

/// `idle` is the number of seconds until sleep, 0 for never. `lid` is what closing it does, 0 for
/// nothing, and `None` on a PC without a lid.
#[cfg(any(windows, test))]
fn windows_sleep(keep_awake: bool, idle: Option<u32>, lid: Option<u32>) -> Vec<Check> {
    let mut found = Vec::new();
    if !keep_awake && idle != Some(0) {
        found.push(bad("This PC falls asleep when nobody uses it. Turn on Keep this PC awake."));
    }
    if lid.is_some_and(|action| action != 0) {
        found.push(good("Leave the lid open, or this PC falls asleep."));
    }
    found
}

#[cfg(any(windows, test))]
fn windows_restarts(opens_at_login: bool, update_waits: bool) -> Vec<Check> {
    let mut found = Vec::new();
    if update_waits {
        found.push(bad("Windows wants to restart to finish an update. Restart this PC and sign in before you leave."));
    }
    if !opens_at_login {
        found.push(bad("Dive doesn't open when you sign in. Turn on Start with Windows."));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailscale_warns_before_it_signs_out() {
        let now = "2030-01-01T12:00:00Z".parse().unwrap();
        let running = |expiry: &str| tailscale(Some(&format!(r#"{{"BackendState":"Running","Self":{{"KeyExpiry":"{expiry}"}}}}"#)), now);
        assert!(running("2030-01-08T13:00:00Z").text.starts_with("Tailscale signs out in 7 days."));
        assert!(running("2030-01-02T13:00:00Z").text.contains("in 1 day."));
        assert!(running("2030-01-01T13:00:00Z").text.contains("within a day."));
        assert!(running("2029-12-31T12:00:00Z").text.contains("signed out"));
        assert!(running("2030-03-01T12:00:00Z").ok);
        assert!(tailscale(Some(r#"{"BackendState":"Running","Self":{}}"#), now).ok, "key expiry is off");
        for (status, says) in [(Some(r#"{"BackendState":"NeedsLogin"}"#), "signed out"),
            (Some(r#"{"BackendState":"Stopped"}"#), "isn't connected"), (Some(""), "isn't connected"), (None, "isn't installed")] {
            let check = tailscale(status, now);
            assert!(!check.ok && check.text.contains(says), "{}", check.text);
        }
    }

    #[test]
    fn windows_battery_is_read_and_missing_batteries_are_not_low() {
        assert_eq!(windows_battery(0, 1, 86), Some(Battery { in_use: true, percent: 86 }));
        assert_eq!(windows_battery(1, 8 | 4, 3), Some(Battery { in_use: false, percent: 3 }));
        assert_eq!(windows_battery(1, 128, 255), None);
        assert_eq!(windows_battery(255, 255, 255), None);
        assert!(windows_battery(0, 2, 20).unwrap().is_low() && !windows_battery(0, 2, 21).unwrap().is_low());
        assert!(!windows_battery(0, 0, 255).unwrap().is_low(), "an unknown charge is not a low one");
    }

    #[test]
    fn windows_warns_of_sleep_and_restarts_only_when_they_can_happen() {
        assert!(windows_sleep(true, Some(1800), None).is_empty());
        assert!(windows_sleep(false, Some(0), Some(0)).is_empty());
        for idle in [Some(1800), None] { assert!(!windows_sleep(false, idle, None)[0].ok); }
        assert_eq!(windows_sleep(true, Some(0), Some(1)), [good("Leave the lid open, or this PC falls asleep.")]);
        assert!(windows_restarts(true, false).is_empty());
        assert!(windows_restarts(false, true).iter().all(|check| !check.ok));
        assert_eq!(windows_restarts(false, true).len(), 2);
    }

    #[test]
    fn staying_awake_starts_once_and_ends_with_the_wish_or_a_low_battery() {
        use std::sync::{Arc, atomic::{AtomicU8, AtomicUsize, Ordering::SeqCst}, mpsc::channel};
        let (percent, starts, held) = (Arc::new(AtomicU8::new(80)), Arc::new(AtomicUsize::new(0)), Arc::new(()));
        let (sender, wanted) = channel();
        let (level, count, token) = (Arc::clone(&percent), Arc::clone(&starts), Arc::downgrade(&held));
        let worker = std::thread::spawn(move || keep_awake(wanted, Duration::from_millis(5),
            || Some(Battery { in_use: true, percent: level.load(SeqCst) }),
            || { count.fetch_add(1, SeqCst); token.upgrade() }));
        let becomes = |on: bool| (0..400).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            (Arc::strong_count(&held) > 1) == on
        });
        assert_eq!(starts.load(SeqCst), 0);
        sender.send(true).unwrap();
        assert!(becomes(true));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(starts.load(SeqCst) > 1, cfg!(windows), "only Windows needs a new request");
        percent.store(LOW_BATTERY, SeqCst);
        assert!(becomes(false));
        percent.store(LOW_BATTERY + 1, SeqCst);
        assert!(becomes(true));
        sender.send(false).unwrap();
        assert!(becomes(false));
        sender.send(true).unwrap();
        assert!(becomes(true));
        drop(sender);
        worker.join().unwrap();
        assert_eq!(Arc::strong_count(&held), 1);
    }
}
