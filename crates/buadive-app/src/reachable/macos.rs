use super::Check;
use crate::phone::setup;
use anyhow::{Context, Result, bail, ensure};
use buadive_core::{AppConfig, PhoneMode};
use chrono::{DateTime, Utc};
use objc2_core_foundation::CFString;
use serde_json::Value;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{LazyLock, Once};
use std::time::{Duration, Instant};

/// On battery at this charge or less the Mac may sleep, so it does not run flat.
const LOW_BATTERY: u8 = 20;
const EXPIRES_SOON_DAYS: i64 = 30;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(kind: &CFString, level: u32, name: &CFString, id: &mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

/// Keeps the Mac or its display from falling asleep while it exists.
/// macOS drops it with the process, so quitting or crashing never leaves the Mac awake.
struct Awake(u32);

impl Awake {
    /// The display still turns off and locks.
    fn start() -> Option<Self> {
        Self::holding("PreventUserIdleSystemSleep", "BUA Dive stays reachable from your phone")
    }

    /// The display stays on, and a Mac whose display is on doesn't lock by itself.
    fn display() -> Option<Self> {
        // It may just have turned off, and then locks soon.
        if let Ok(mut child) = Command::new("/usr/bin/caffeinate").args(["-u", "-t", "2"]).spawn() {
            std::thread::spawn(move || child.wait());
        }
        Self::holding("PreventUserIdleDisplaySleep", "BUA Dive is in use from your phone")
    }

    fn holding(kind: &'static str, name: &'static str) -> Option<Self> {
        const LEVEL_ON: u32 = 255;
        let (kind, name) = (CFString::from_static_str(kind), CFString::from_static_str(name));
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

/// Lets this user switch sleeping with a closed lid off and on, and nothing else, without a password.
const LID_RULE: &str = "/etc/sudoers.d/buadive-lid";

/// Keeps the Mac from sleeping with its lid closed while it exists. macOS keeps this setting when Dive
/// crashes, unlike an assertion, so a shell waits for Dive to end and undoes it. The file is for a Mac
/// that lost its power before that.
struct Lid(Child);

impl Lid {
    fn start() -> Option<Self> {
        const HOLD: &str = r#"trap '' HUP INT TERM
            : > "$1" && /usr/bin/sudo -n /usr/bin/pmset disablesleep 1 || { rm -f "$1"; exit 1; }
            echo on; read -r _
            /usr/bin/sudo -n /usr/bin/pmset disablesleep 0 && rm -f "$1""#;
        Self::run(HOLD, &lid_note()?)
    }

    fn run(script: &str, note: &Path) -> Option<Self> {
        // In a group of its own, because launchd ends Dive's whole group with Dive.
        let mut child = Command::new("/bin/sh").args(["-c", script, "sh"]).arg(note).process_group(0)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let mut on = [0; 3];
        let started = child.stdout.as_mut().is_some_and(|out| out.read_exact(&mut on).is_ok());
        let lid = Self(child);
        if !started { tracing::warn!("Could not keep this Mac awake with its lid closed"); }
        started.then_some(lid)
    }
}

impl Drop for Lid {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

fn lid_note() -> Option<PathBuf> {
    Some(AppConfig::config_path().parent()?.join("lid-sleep-off"))
}

fn undo_lid() {
    let Some(note) = lid_note().filter(|note| note.exists()) else { return };
    if Command::new("/usr/bin/sudo").args(["-n", "/usr/bin/pmset", "disablesleep", "0"]).status().is_ok_and(|s| s.success()) {
        let _ = std::fs::remove_file(note);
    }
}

fn sleep_is_off() -> bool {
    setting(&output("/usr/bin/pmset", &["-g"]), "SleepDisabled") == Some("1")
}

/// Asks for the administrator password once, so call it off the main thread. Not on a Mac without a lid.
pub fn allow_closed_lid() -> Result<()> {
    unsafe extern "C" {
        safe fn getuid() -> u32;
    }
    let lid = output("/usr/sbin/ioreg", &["-r", "-k", "AppleClamshellState", "-d", "1"]);
    if !lid.contains("AppleClamshellState") || Path::new(LID_RULE).exists() { return Ok(()); }
    as_administrator(&rule_command(getuid()),
        "BUA Dive wants to keep this Mac on with its lid closed while your phone is connected. It may then change only this setting, without asking again.")
}

fn lid_rule(user: u32) -> String {
    format!("#{user} ALL=(root) NOPASSWD: /usr/bin/pmset disablesleep 0, /usr/bin/pmset disablesleep 1")
}

/// This runs as root. A rule with a mistake would break `sudo`, so it is checked before it counts.
fn rule_command(user: u32) -> String {
    format!("f=$(/usr/bin/mktemp) && /usr/bin/printf '%s\\n' '{}' > \"$f\" && /usr/sbin/visudo -cqf \"$f\" \
             && /usr/bin/install -o root -g wheel -m 0440 \"$f\" {LID_RULE}; r=$?; /bin/rm -f \"$f\"; exit $r", lid_rule(user))
}

/// What the user wants.
#[derive(Debug, Clone, Copy, Default)]
struct Wanted {
    awake: bool,
    /// Also unlocked, while a phone is connected.
    unlocked: bool,
    lid_on_battery: bool,
}

/// What has to be held for that right now.
#[derive(Debug, Default, PartialEq)]
struct Needed {
    awake: bool,
    display: bool,
    lid: bool,
}

impl Wanted {
    fn now(self, battery: Option<Battery>, phone: bool, locked: bool) -> Needed {
        if battery.is_some_and(Battery::is_low) { return Needed::default(); }
        let phone = self.unlocked && phone;
        Needed {
            awake: self.awake || phone,
            display: phone && !locked,
            lid: phone && (self.lid_on_battery || battery.is_none_or(|b| !b.in_use)),
        }
    }
}

/// Starts or stops keeping the Mac awake. Call at launch and after every settings change.
pub fn apply(config: &AppConfig) {
    static WANTED: LazyLock<Sender<Wanted>> = LazyLock::new(|| {
        let (sender, wanted) = channel();
        std::thread::spawn(move || {
            undo_lid();
            keep_awake(wanted, Duration::from_secs(60), || battery(&output("/usr/bin/pmset", &["-g", "batt"])),
                setup::stays_unlocked);
        });
        sender
    });
    static LAUNCH: Once = Once::new();
    let unlocked = config.phone_page && config.stay_unlocked;
    setup::stay_unlocked(unlocked);
    let _ = WANTED.send(Wanted { awake: config.phone_page && config.keep_awake, unlocked, lid_on_battery: config.closed_lid_on_battery });
    LAUNCH.call_once(|| {
        if config.launch_at_startup { std::thread::spawn(crate::startup::resume); }
    });
}

fn keep_awake(wanted: Receiver<Wanted>, every: Duration, battery: impl Fn() -> Option<Battery>, phone: impl Fn() -> bool) {
    let mut want = Wanted::default();
    let (mut awake, mut display, mut lid) = (None, None, None);
    let (mut power, mut looked, mut last) = (None, None::<Instant>, Needed::default());
    loop {
        // Phones come and go between two looks at the battery.
        let wait = if want.unlocked { every.min(Duration::from_secs(1)) } else { every };
        let change = if want.awake || want.unlocked { wanted.recv_timeout(wait) } else { wanted.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        let changed = match change {
            Ok(next) => { want = next; true }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let look = changed || looked.is_none_or(|at| at.elapsed() >= every);
        if look {
            power = battery();
            looked = Some(Instant::now());
        }
        let need = want.now(power, phone(), want.unlocked && buadive_cursor::remote::locked());
        hold(&mut awake, need.awake, look, Awake::start);
        hold(&mut display, need.display, look || !last.display, Awake::display);
        if !need.lid {
            lid = None;
        } else if (look || !last.lid) && Path::new(LID_RULE).exists() && !sleep_is_off() {
            // When something else turned sleeping on again, the old one has nothing left to undo.
            drop(lid.take());
            lid = Lid::start();
        }
        last = need;
    }
}

fn hold<T>(held: &mut Option<T>, needed: bool, try_now: bool, start: impl Fn() -> Option<T>) {
    if !needed {
        *held = None;
    } else if held.is_none() && try_now {
        *held = start();
    }
}

/// What the program printed. Empty when it could not run.
fn output(program: &str, args: &[&str]) -> String {
    Command::new(program).args(args).env("TAILSCALE_BE_CLI", "true").output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default()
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
    as_administrator(&command, &wake_prompt(time, existing.as_deref()))
}

/// Runs a command as root once the user gave the administrator password.
fn as_administrator(command: &str, prompt: &str) -> Result<()> {
    let script = "on run argv\ndo shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges\nend run";
    let out = Command::new("/usr/bin/osascript").args(["-e", script])
        .args([command, prompt]).output()?;
    if out.status.success() { return Ok(()); }
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(!error.contains("-128"), "Cancelled, so nothing changed.");
    bail!("macOS refused: {}", error.trim())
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
    let charge = battery(&output("/usr/bin/pmset", &["-g", "batt"]));
    let lid_may_close = config.stay_unlocked && Path::new(LID_RULE).exists()
        && Wanted { unlocked: true, lid_on_battery: config.closed_lid_on_battery, ..Default::default() }.now(charge, true, false).lid;
    found.extend(sleep(config.keep_awake, lid_may_close, &output("/usr/bin/pmset", &["-g"]),
        &output("/usr/sbin/ioreg", &["-r", "-k", "AppleClamshellState", "-d", "1"])));
    found.extend(charge.map(power));
    found.push(screen_sharing(&output("/usr/sbin/netstat", &["-an", "-p", "tcp"])));
    found.extend(updates(&output("/usr/bin/defaults",
        &["read", "/Library/Preferences/com.apple.SoftwareUpdate", "AutomaticallyInstallMacOSUpdates"])));
    found.extend(file_vault(&output("/usr/bin/fdesetup", &["status"])));
    found.sort_by_key(|check| check.ok);
    found
}

fn good(text: &str) -> Check {
    Check { ok: true, text: text.into() }
}

fn bad(text: impl Into<String>) -> Check {
    Check { ok: false, text: text.into() }
}

/// `None` when Tailscale is not installed.
fn tailscale_status() -> Option<String> {
    ["/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
        .into_iter().find(|path| std::path::Path::new(path).is_file())
        .map(|path| output(path, &["status", "--json", "--peers=false"]))
}

fn tailscale(status: Option<&str>, now: DateTime<Utc>) -> Check {
    let Some(status) = status else { return bad("Tailscale isn't installed on this Mac. Install it and sign in.") };
    let status: Value = serde_json::from_str(status).unwrap_or_default();
    match status["BackendState"].as_str() {
        Some("Running") => {}
        Some("NeedsLogin") => return bad("Tailscale is signed out. Open it and sign in."),
        Some("NeedsMachineAuth") => return bad("Tailscale is waiting for approval of this Mac. Approve it in the Tailscale admin console."),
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
    bad(format!("Tailscale signs out {when}. Turn off key expiry for this Mac in the Tailscale admin console."))
}

fn permissions(control: bool, screen: bool) -> Vec<Check> {
    let mut found = Vec::new();
    if !control { found.push(bad("Dive can't control this Mac. Allow it in System Settings, Privacy & Security, Accessibility.")); }
    if !screen { found.push(bad("Dive can't see the screen. Allow it in System Settings, Privacy & Security, Screen Recording.")); }
    if found.is_empty() { found.push(good("Dive can see and control this Mac")); }
    found
}

/// A line of `pmset -g`.
fn setting<'a>(settings: &'a str, name: &str) -> Option<&'a str> {
    settings.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some(name)).then(|| words.next()).flatten()
    })
}

/// Reads `pmset -g` and the lid state, which only laptops have.
fn sleep(keep_awake: bool, lid_may_close: bool, settings: &str, lid: &str) -> Vec<Check> {
    let setting = |name: &str| setting(settings, name);
    // `pmset disablesleep 1` also keeps a Mac with a closed lid awake.
    if setting("SleepDisabled") == Some("1") { return vec![good("Sleep is turned off on this Mac")]; }
    let mut found = Vec::new();
    if lid_may_close && lid.contains("AppleClamshellState") {
        found.push(good("The lid can be closed while a phone is connected"));
    } else if lid.contains("\"AppleClamshellState\" = Yes") {
        found.push(bad("The lid is closed, so this Mac can fall asleep. Open it before you leave."));
    } else if lid.contains("\"AppleClamshellState\" = No") {
        found.push(good("The lid is open. Leave it open, or this Mac falls asleep."));
    }
    if !keep_awake && setting("sleep") != Some("0") {
        found.push(bad("This Mac falls asleep when nobody uses it. Turn on Keep this Mac awake."));
    }
    found
}

fn power(battery: Battery) -> Check {
    match battery {
        Battery { in_use: false, .. } => good("Plugged in"),
        low if low.is_low() => bad(format!("The battery is at {}%, so this Mac may sleep. Plug in to stay reachable.", low.percent)),
        _ => bad("On battery. Plug in to stay reachable."),
    }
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
            || Some(Battery { in_use: true, percent: level.load(Ordering::SeqCst) }), || false));
        assert!(!held());
        sender.send(Wanted { awake: true, ..Default::default() }).unwrap();
        assert!(becomes(true));
        percent.store(20, Ordering::SeqCst);
        assert!(becomes(false), "a low battery lets the Mac sleep");
        percent.store(50, Ordering::SeqCst);
        assert!(becomes(true), "charged again");
        sender.send(Wanted::default()).unwrap();
        assert!(becomes(false));
        drop(sender);
        worker.join().unwrap();
    }

    #[test]
    fn a_connected_phone_keeps_the_mac_unlocked_and_the_lid_follows_the_preference() {
        let at = |in_use, percent| Some(Battery { in_use, percent });
        let need = |awake, display, lid| Needed { awake, display, lid };
        let want = Wanted { unlocked: true, ..Default::default() };
        let always = Wanted { lid_on_battery: true, ..want };
        assert_eq!(want.now(at(false, 90), true, false), need(true, true, true));
        assert_eq!(want.now(at(true, 90), true, false), need(true, true, false), "on battery a closed lid still sleeps");
        assert_eq!(always.now(at(true, 90), true, false), need(true, true, true));
        assert_eq!(always.now(at(true, 20), true, false), need(false, false, false), "it never runs flat");
        assert_eq!(want.now(None, true, false), need(true, true, true), "no battery");
        assert_eq!(want.now(at(false, 90), true, true), need(true, false, true), "a locked display may turn off");
        assert_eq!(always.now(at(false, 90), false, false), need(false, false, false), "no phone");
        assert_eq!(Wanted { awake: true, lid_on_battery: true, unlocked: false }.now(at(false, 90), true, false), need(true, false, false));
    }

    /// A shell stands in for the real commands, which would change this Mac.
    #[test]
    fn the_lid_setting_is_undone_when_dive_lets_go_or_dies() {
        let note = std::env::temp_dir().join(format!("buadive-lid-{}", std::process::id()));
        let script = r#"trap '' HUP INT TERM; : > "$1"; echo on; read -r _; rm -f "$1""#;
        let lid = Lid::run(script, &note).unwrap();
        assert!(note.exists());
        drop(lid);
        assert!(!note.exists(), "done before it returns");

        // A crash closes the pipe without running anything of Dive's.
        let mut lid = Lid::run(script, &note).unwrap();
        drop(lid.0.stdin.take());
        assert!((0..100).any(|_| { std::thread::sleep(Duration::from_millis(20)); !note.exists() }));
        assert!(Lid::run("exit 1", &note).is_none());
    }

    #[test]
    fn the_rule_for_the_lid_is_valid_and_allows_nothing_else() {
        let file = std::env::temp_dir().join(format!("buadive-rule-{}", std::process::id()));
        std::fs::write(&file, lid_rule(501) + "\n").unwrap();
        let valid = Command::new("/usr/sbin/visudo").arg("-cqf").arg(&file).status().unwrap().success();
        std::fs::remove_file(&file).unwrap();
        assert!(valid);
        assert_eq!(lid_rule(501), "#501 ALL=(root) NOPASSWD: /usr/bin/pmset disablesleep 0, /usr/bin/pmset disablesleep 1");
        assert!(Command::new("/bin/sh").args(["-n", "-c", &rule_command(501)]).status().unwrap().success());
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
    fn sleep_lid_and_screen_sharing_are_read_from_the_system() {
        let (open, closed) = ("      \"AppleClamshellState\" = No\n", "      \"AppleClamshellState\" = Yes\n");
        let settings = " SleepDisabled\t\t0\nCurrently in use:\n sleep                1 (sleep prevented by powerd)\n displaysleep         2\n";
        assert!(sleep(true, false, settings, open).iter().all(|c| c.ok));
        assert!(sleep(false, false, settings, open).iter().any(|c| !c.ok));
        assert!(sleep(true, false, settings, closed).iter().any(|c| !c.ok));
        assert!(sleep(true, false, settings, "").is_empty(), "a desktop Mac has no lid");
        assert!(sleep(false, false, &settings.replace("sleep                1", "sleep                0"), "").is_empty());
        assert!(sleep(false, false, &settings.replace("\t\t0", "\t\t1"), closed).iter().all(|c| c.ok));
        assert!(sleep(true, true, settings, closed).iter().all(|c| c.ok), "a phone keeps it on");
        assert!(sleep(true, true, settings, "").is_empty());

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
