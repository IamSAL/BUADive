use super::{Battery, Check, bad, good, keep_awake, power, tailscale};
use anyhow::{Context, Result, bail, ensure};
use buadive_core::{AppConfig, PhoneMode};
use chrono::Utc;
use objc2_core_foundation::CFString;
use std::process::Command;
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Once};
use std::time::Duration;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(kind: &CFString, level: u32, name: &CFString, id: &mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

/// Keeps the Mac from falling asleep while it exists. The display still turns off and locks.
/// macOS drops it with the process, so quitting or crashing never leaves the Mac awake.
struct Awake(u32);

impl Awake {
    fn start() -> Option<Self> {
        const LEVEL_ON: u32 = 255;
        let (kind, name) = (CFString::from_static_str("PreventUserIdleSystemSleep"),
            CFString::from_static_str("BUA Dive stays reachable from your phone"));
        let mut id = 0;
        let error = unsafe { IOPMAssertionCreateWithName(&kind, LEVEL_ON, &name, &mut id) };
        if error != 0 { tracing::warn!("Could not keep this Mac awake ({error:#x})"); }
        (error == 0).then_some(Self(id))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

/// Starts or stops keeping the Mac awake. Call at launch and after every settings change.
pub fn apply(config: &AppConfig) {
    static WANTED: LazyLock<Sender<bool>> = LazyLock::new(|| {
        let (sender, wanted) = channel();
        std::thread::spawn(move || keep_awake(wanted, Duration::from_secs(60), || battery(&output("/usr/bin/pmset", &["-g", "batt"])), Awake::start));
        sender
    });
    static LAUNCH: Once = Once::new();
    let _ = WANTED.send(config.phone_page && config.keep_awake);
    LAUNCH.call_once(|| {
        if config.launch_at_startup { std::thread::spawn(crate::startup::resume); }
    });
}

/// What the program printed. Empty when it could not run.
fn output(program: &str, args: &[&str]) -> String {
    Command::new(program).args(args).env("TAILSCALE_BE_CLI", "true").output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default()
}

/// Reads `pmset -g batt`. `None` on a Mac without a battery.
fn battery(report: &str) -> Option<Battery> {
    let before = report.lines().find(|line| line.contains("InternalBattery"))?.split_once('%')?.0;
    let percent = before.rsplit(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    Some(Battery { in_use: report.contains("'Battery Power'"), percent })
}

/// `None` turns it off. Asks for the administrator password, so call it off the main thread.
pub fn set_daily_wake(time: Option<&str>) -> Result<()> {
    let command = wake_command(time)?;
    let existing = repeating_events(&output("/usr/bin/pmset", &["-g", "sched"]));
    if time.is_none() && existing.is_none() { return Ok(()); }
    let script = "on run argv\ndo shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges\nend run";
    let out = Command::new("/usr/bin/osascript").args(["-e", script])
        .args([command, wake_prompt(time, existing.as_deref())]).output()?;
    if out.status.success() { return Ok(()); }
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(!error.contains("-128"), "Cancelled, so nothing changed.");
    bail!("macOS could not change the wake time: {}", error.trim())
}

/// This runs as root, so nothing of the text itself gets in.
fn wake_command(time: Option<&str>) -> Result<String> {
    let Some(time) = time else { return Ok("/usr/bin/pmset repeat cancel".into()) };
    let digits = |text: &str| (text.len() == 2 && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse::<u8>().ok()).flatten();
    let (hour, minute) = time.split_once(':').and_then(|(h, m)| Some((digits(h)?, digits(m)?)))
        .filter(|&(h, m)| h < 24 && m < 60).context("Choose a time between 00:00 and 23:59.")?;
    Ok(format!("/usr/bin/pmset repeat wakeorpoweron MTWRFSU {hour:02}:{minute:02}:00"))
}

/// macOS keeps a single repeating schedule, so the user has to know what they give up.
fn wake_prompt(time: Option<&str>, existing: Option<&str>) -> String {
    match (time, existing) {
        (Some(time), None) => format!("BUA Dive wants to wake this Mac every day at {time}."),
        (Some(time), Some(existing)) => format!(
            "BUA Dive wants to wake this Mac every day at {time}. This replaces the schedule it has now: {existing}."),
        (None, existing) => format!("BUA Dive wants to remove this Mac's daily schedule: {}.", existing.unwrap_or_default()),
    }
}

/// The repeating part of `pmset -g sched`.
fn repeating_events(report: &str) -> Option<String> {
    let events: Vec<_> = report.lines().skip_while(|line| !line.starts_with("Repeating power events")).skip(1)
        .take_while(|line| line.starts_with(char::is_whitespace)).map(str::trim).filter(|line| !line.is_empty()).collect();
    (!events.is_empty()).then(|| events.join(", "))
}

/// What could cut the user off, worst first. Runs commands, so call it off the main thread.
pub fn checks(config: &AppConfig) -> Vec<Check> {
    let mut found = Vec::new();
    if config.phone_mode == PhoneMode::Tailscale {
        found.push(tailscale(tailscale_status().as_deref(), Utc::now()));
    }
    found.extend(permissions(buadive_uia::ax::trusted(), buadive_cursor::screenshot::can_record_screen()));
    found.extend(sleep(config.keep_awake, &output("/usr/bin/pmset", &["-g"]),
        &output("/usr/sbin/ioreg", &["-r", "-k", "AppleClamshellState", "-d", "1"])));
    found.extend(battery(&output("/usr/bin/pmset", &["-g", "batt"])).map(power));
    found.push(screen_sharing(&output("/usr/sbin/netstat", &["-an", "-p", "tcp"])));
    found.extend(updates(&output("/usr/bin/defaults",
        &["read", "/Library/Preferences/com.apple.SoftwareUpdate", "AutomaticallyInstallMacOSUpdates"])));
    found.extend(file_vault(&output("/usr/bin/fdesetup", &["status"])));
    found.sort_by_key(|check| check.ok);
    found
}

/// `None` when Tailscale is not installed.
fn tailscale_status() -> Option<String> {
    ["/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
        .into_iter().find(|path| std::path::Path::new(path).is_file())
        .map(|path| output(path, &["status", "--json", "--peers=false"]))
}

fn permissions(control: bool, screen: bool) -> Vec<Check> {
    let mut found = Vec::new();
    if !control { found.push(bad("Dive can't control this Mac. Allow it in System Settings, Privacy & Security, Accessibility.")); }
    if !screen { found.push(bad("Dive can't see the screen. Allow it in System Settings, Privacy & Security, Screen Recording.")); }
    if found.is_empty() { found.push(good("Dive can see and control this Mac")); }
    found
}

/// Reads `pmset -g` and the lid state, which only laptops have.
fn sleep(keep_awake: bool, settings: &str, lid: &str) -> Vec<Check> {
    let setting = |name: &str| settings.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some(name)).then(|| words.next()).flatten()
    });
    // `pmset disablesleep 1` also keeps a Mac with a closed lid awake.
    if setting("SleepDisabled") == Some("1") { return vec![good("Sleep is turned off on this Mac")]; }
    let mut found = Vec::new();
    if lid.contains("\"AppleClamshellState\" = Yes") {
        found.push(bad("The lid is closed, so this Mac can fall asleep. Open it before you leave."));
    } else if lid.contains("\"AppleClamshellState\" = No") {
        found.push(good("The lid is open. Leave it open, or this Mac falls asleep."));
    }
    if !keep_awake && setting("sleep") != Some("0") {
        found.push(bad("This Mac falls asleep when nobody uses it. Turn on Keep this Mac awake."));
    }
    found
}

/// Reads `netstat -an`. Connecting would start Screen Sharing just to ask.
fn screen_sharing(sockets: &str) -> Check {
    let on = sockets.lines().any(|line| line.contains("LISTEN") && line.split_whitespace().nth(3).is_some_and(|at| at.ends_with(".5900")));
    if on { good("Screen Sharing is on") } else {
        bad("Screen Sharing is off, so you can't control this Mac yourself. Turn it on in System Settings, General, Sharing.")
    }
}

fn updates(automatic: &str) -> Option<Check> {
    (automatic.trim() == "1").then(|| bad(
        "macOS can restart by itself to install an update. Turn off Install macOS updates in System Settings, General, Software Update."))
}

fn file_vault(status: &str) -> Option<Check> {
    status.contains("FileVault is On").then(|| bad(
        "After a restart someone has to unlock this Mac in person, because FileVault is on. Don't restart it while you're away."))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON_BATTERY: &str = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1234567)\t86%; discharging; 9:46 remaining present: true\n";
    const PLUGGED_IN: &str = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1234567)\t9%; charging; 1:10 remaining present: true\n";

    #[test]
    fn battery_report_is_read_and_missing_batteries_are_not_low() {
        assert_eq!(battery(ON_BATTERY), Some(Battery { in_use: true, percent: 86 }));
        assert_eq!(battery(PLUGGED_IN), Some(Battery { in_use: false, percent: 9 }));
        assert_eq!(battery("Now drawing from 'AC Power'\n"), None);
        assert_eq!(battery(""), None);
        assert!(battery(&ON_BATTERY.replace("86%", "20%")).unwrap().is_low());
        assert!(!battery(&ON_BATTERY.replace("86%", "21%")).unwrap().is_low());
        assert!(!battery(PLUGGED_IN).unwrap().is_low());
    }

    #[test]
    fn mac_stays_awake_only_while_wanted_and_charged() {
        use std::sync::{Arc, atomic::{AtomicU8, Ordering}};
        let held = || {
            let own = format!("pid {}(", std::process::id());
            output("/usr/bin/pmset", &["-g", "assertions"]).lines()
                .any(|line| line.contains(&own) && line.contains("PreventUserIdleSystemSleep") && line.contains("BUA Dive stays reachable"))
        };
        let becomes = |expected: bool| (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            held() == expected
        });
        let percent = Arc::new(AtomicU8::new(80));
        let (sender, wanted) = channel();
        let level = Arc::clone(&percent);
        let worker = std::thread::spawn(move || keep_awake(wanted, Duration::from_millis(20),
            || Some(Battery { in_use: true, percent: level.load(Ordering::SeqCst) }), Awake::start));
        assert!(!held());
        sender.send(true).unwrap();
        assert!(becomes(true));
        percent.store(20, Ordering::SeqCst);
        assert!(becomes(false), "a low battery lets the Mac sleep");
        percent.store(50, Ordering::SeqCst);
        assert!(becomes(true), "charged again");
        sender.send(false).unwrap();
        assert!(becomes(false));
        drop(sender);
        worker.join().unwrap();
    }

    #[test]
    fn only_a_plain_time_reaches_the_root_shell() {
        assert_eq!(wake_command(Some("08:05")).unwrap(), "/usr/bin/pmset repeat wakeorpoweron MTWRFSU 08:05:00");
        assert_eq!(wake_command(None).unwrap(), "/usr/bin/pmset repeat cancel");
        for bad in ["", "8:00", "24:00", "12:60", "08:00:00", "08:00; id", "$(id):00", "+8:00", " 8:00", "08:00\n", "٠٨:٠٠", "0800"] {
            assert!(wake_command(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn replacing_somebodys_schedule_is_announced() {
        let report = "Repeating power events:\n  wakepoweron at 7:30AM weekdays only\n  shutdown at 11:00PM every day\n\
                      Scheduled power events:\n [0]  wake at 12/31/2026 11:00:00 by 'pmset'\n";
        let existing = repeating_events(report).unwrap();
        assert_eq!(existing, "wakepoweron at 7:30AM weekdays only, shutdown at 11:00PM every day");
        assert!(wake_prompt(Some("08:00"), Some(&existing)).contains(&existing));
        assert!(wake_prompt(None, Some(&existing)).contains(&existing));
        assert_eq!(repeating_events("Scheduled power events:\n [0]  wake at 12/31/2026 11:00:00 by 'pmset'\n"), None);
        assert_eq!(repeating_events(""), None);
    }

    #[test]
    fn sleep_lid_and_screen_sharing_are_read_from_the_system() {
        let (open, closed) = ("      \"AppleClamshellState\" = No\n", "      \"AppleClamshellState\" = Yes\n");
        let settings = " SleepDisabled\t\t0\nCurrently in use:\n sleep                1 (sleep prevented by powerd)\n displaysleep         2\n";
        assert!(sleep(true, settings, open).iter().all(|c| c.ok));
        assert!(sleep(false, settings, open).iter().any(|c| !c.ok));
        assert!(sleep(true, settings, closed).iter().any(|c| !c.ok));
        assert!(sleep(true, settings, "").is_empty(), "a desktop Mac has no lid");
        assert!(sleep(false, &settings.replace("sleep                1", "sleep                0"), "").is_empty());
        assert!(sleep(false, &settings.replace("\t\t0", "\t\t1"), closed).iter().all(|c| c.ok));

        assert!(screen_sharing("tcp4       0      0  *.5900                 *.*                    LISTEN\n").ok);
        assert!(!screen_sharing("tcp4       0      0  10.0.0.2.51000         10.0.0.3.5900          ESTABLISHED\n").ok);
        assert!(!screen_sharing("tcp4       0      0  *.59000                *.*                    LISTEN\n").ok);
        assert!(updates("1\n").is_some() && updates("0\n").is_none() && updates("").is_none());
        assert!(file_vault("FileVault is On.\n").is_some() && file_vault("FileVault is Off.\n").is_none());
    }

    #[test]
    #[ignore = "prints what is true of this Mac"]
    fn checks_on_this_mac() {
        for mode in [PhoneMode::Tailscale, PhoneMode::Wifi] {
            println!("{mode:?}");
            for check in checks(&AppConfig { phone_mode: mode, ..Default::default() }) { println!("  {} {}", if check.ok { "ok  " } else { "warn" }, check.text); }
        }
    }
}
