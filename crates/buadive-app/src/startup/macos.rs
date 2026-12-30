//! Opening at login uses a LaunchAgent. A login item from `SMAppService.mainApp` cannot reopen the app
//! after a crash, and `SMAppService.agent` pins the signature it was registered with, so launchd can
//! refuse the app after an update.
//!
//! A copy that was opened by hand is not launchd's own process. The job then waits for that copy and
//! takes its place if it crashes, see `instance::claim`.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::process::Command;

const LABEL: &str = "com.buadive.app.login";

unsafe extern "C" {
    safe fn getuid() -> u32;
}

/// Whether launchd started this process for the login job.
pub fn is_login_job() -> bool {
    std::env::var_os("XPC_SERVICE_NAME").is_some_and(|name| name == LABEL)
}

fn agent_file() -> Result<PathBuf> {
    let home = buadive_core::paths::home_dir().context("Missing home folder")?;
    Ok(home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

fn agent_plist(exe: &Path) -> String {
    let exe = exe.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{LABEL}</string>
    <key>AssociatedBundleIdentifiers</key><string>com.buadive.app</string>
    <key>ProgramArguments</key>
    <array><string>{exe}</string><string>gui</string><string>--background</string></array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
    <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#
    )
}

/// The app inside `bundle`, unless macOS will take that path away again.
fn lasting_exe(bundle: &Path) -> Result<PathBuf> {
    ensure!(
        !bundle.starts_with("/Volumes") && !bundle.components().any(|c| c.as_os_str() == "AppTranslocation"),
        "Move BUA Dive to Applications and open it from there first."
    );
    Ok(bundle.join("Contents/MacOS/buadive"))
}

/// Returns whether the file changed.
fn write_agent(file: &Path, exe: &Path) -> Result<bool> {
    let plist = agent_plist(exe);
    if std::fs::read_to_string(file).is_ok_and(|now| now == plist) { return Ok(false); }
    std::fs::create_dir_all(file.parent().context("Missing LaunchAgents folder")?)?;
    std::fs::write(file, plist)?;
    Ok(true)
}

fn remove_agent(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn launchctl(args: &[&str]) -> bool {
    Command::new("/bin/launchctl").args(args).output().is_ok_and(|out| out.status.success())
}

fn job() -> String {
    format!("gui/{}/{LABEL}", getuid())
}

/// Starts the job, which only waits while a copy runs.
fn start(file: &Path) -> Result<()> {
    let domain = format!("gui/{}", getuid());
    ensure!(
        launchctl(&["kickstart", &job()]) || launchctl(&["bootstrap", &domain, &file.to_string_lossy()]),
        "macOS refused it. Allow BUA Dive in System Settings, General, Login Items."
    );
    Ok(())
}

/// Enables or disables starting BUA Dive at login and reopening it after a crash.
pub fn set_launch_at_startup(enabled: bool) -> Result<()> {
    let file = agent_file()?;
    if !enabled {
        remove_agent(&file)?;
        // Removing the job ends its process, which can be this one.
        if !is_login_job() { launchctl(&["bootout", &job()]); }
        return Ok(());
    }
    let bundle = crate::package::installed_path().context("Move BUA Dive to Applications first.")?;
    let changed = write_agent(&file, &lasting_exe(&bundle)?)?;
    if is_login_job() { return Ok(()); }
    if changed { launchctl(&["bootout", &job()]); }
    start(&file).or_else(|e| remove_agent(&file).and(Err(e)))
}

pub fn is_launch_at_startup_enabled() -> bool {
    agent_file().is_ok_and(|file| file.is_file())
}

/// Whether the agent still opens an app. Another build that runs for a moment must not replace it.
fn opens_an_app(file: &Path) -> bool {
    Command::new("/usr/bin/plutil").args(["-extract", "ProgramArguments.0", "raw", "-o", "-"]).arg(file).output()
        .is_ok_and(|out| out.status.success() && Path::new(String::from_utf8_lossy(&out.stdout).trim_end()).is_file())
}

/// Has the job watch this copy, which may have been opened by hand or by an update.
pub fn resume() {
    if is_login_job() { return; }
    let result = agent_file().and_then(|file| if opens_an_app(&file) { start(&file) } else { set_launch_at_startup(true) });
    if let Err(e) = result { tracing::warn!("Could not keep opening at login: {e:#}"); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plutil(args: &[&str], file: &Path) -> String {
        let out = Command::new("/usr/bin/plutil").args(args).arg(file).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn agent_starts_quietly_reopens_after_a_crash_and_can_be_removed() {
        let root = std::env::temp_dir().join(format!("bua-agent-{}", std::process::id()));
        let file = root.join("LaunchAgents/test.plist");
        let exe = lasting_exe(Path::new("/Applications/R&D <1>/BUA Dive.app")).unwrap();
        assert!(write_agent(&file, &exe).unwrap());
        assert!(!write_agent(&file, &exe).unwrap(), "nothing to reload after an update");

        plutil(&["-lint", "-s"], &file);
        let value = |key: &str| plutil(&["-extract", key, "raw", "-o", "-"], &file);
        assert_eq!(value("ProgramArguments.0"), exe.to_string_lossy());
        assert_eq!((value("ProgramArguments.1"), value("ProgramArguments.2")), ("gui".into(), "--background".into()));
        assert_eq!((value("RunAtLoad"), value("KeepAlive.SuccessfulExit")), ("true".into(), "false".into()));

        assert!(write_agent(&file, Path::new("/Applications/BUA Dive.app/Contents/MacOS/buadive")).unwrap(), "moved");
        assert!(!opens_an_app(&root.join("missing.plist")));
        write_agent(&file, &root.join("gone")).unwrap();
        assert!(!opens_an_app(&file));
        write_agent(&file, &std::env::current_exe().unwrap()).unwrap();
        assert!(opens_an_app(&file));
        remove_agent(&file).unwrap();
        remove_agent(&file).unwrap();
        assert!(!file.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copies_that_will_disappear_are_refused() {
        for bundle in ["/Volumes/BUA Dive/BUA Dive.app", "/private/var/folders/x/T/AppTranslocation/1/d/BUA Dive.app"] {
            assert!(lasting_exe(Path::new(bundle)).is_err());
        }
    }
}
