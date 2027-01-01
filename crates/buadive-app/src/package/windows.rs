//! Per-user Windows setup. The release asset is the application itself.
use super::installed;
use anyhow::{Context, Result};
use buadive_core::AppConfig;
use std::{
    ffi::OsString,
    fs,
    os::windows::{
        ffi::OsStringExt,
        io::{FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use windows::{
    Win32::{
        System::{
            Com::*,
            ProcessStatus::K32EnumProcesses,
            Registry::{
                HKEY, HKEY_CURRENT_USER, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
                RegCreateKeyW, RegDeleteTreeW, RegSetValueExW,
            },
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
            },
        },
        UI::{
            Shell::{IShellLinkW, ShellLink},
            WindowsAndMessaging::{
                IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
            },
        },
    },
    core::{HSTRING, Interface, PWSTR, w},
};

pub const ASSET: &str = "BUA-Dive-Setup.exe";
const CREATE_NO_WINDOW: u32 = 0x08000000;
const INSTALLED_APPS: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\BUA Dive";
/// The Android app this build carries. Empty without one.
const ANDROID_APP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/BUA-Dive.apk"));
const ANDROID_VERSION: &str = include_str!(concat!(env!("OUT_DIR"), "/BUA-Dive.version"));

pub fn installed_path() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Missing LocalAppData")?)
            .join("Programs")
            .join("BUA Dive")
            .join("buadive.exe"),
    )
}

fn shortcut_path() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("APPDATA").context("Missing AppData")?)
        .join(r"Microsoft\Windows\Start Menu\Programs\BUA Dive.lnk"))
}

pub fn updates_dir() -> Result<PathBuf> {
    Ok(installed_path()?.parent().context("Missing installation folder")?.join("Updates"))
}

/// Retries brief Windows Defender / sharing locks when moving freshly written executables.
pub fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..15 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = err.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(err.raw_os_error(), Some(5 | 32));
                if !retryable || attempt == 14 {
                    return Err(err);
                }
                last_err = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

fn copy_app(source: &Path, target: &Path, shortcut: &Path) -> Result<()> {
    let folder = target.parent().context("Missing installation folder")?;
    fs::create_dir_all(folder).context("Could not create the installation directory")?;
    fs::create_dir_all(shortcut.parent().context("Missing Start menu")?).context("Could not create the Start menu directory")?;
    let temp = target.with_extension(format!("{}.tmp", std::process::id()));
    fs::copy(source, &temp).context("Could not copy the application into the installation directory")?;
    if let Err(err) = rename_with_retry(&temp, target) {
        let _ = fs::remove_file(&temp);
        return Err(err).context("Close BUA Dive and try setup again");
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().context("Could not initialize Windows shortcuts")?;
        let result = (|| -> Result<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(target))?;
            link.SetWorkingDirectory(&HSTRING::from(folder))?;
            link.cast::<IPersistFile>()?
                .Save(&HSTRING::from(shortcut), true)?;
            Ok(())
        })();
        CoUninitialize();
        result.context("Could not save the Start menu shortcut")
    }
}

/// Explorer may give setup a private console that has already been detached.
/// Do not duplicate invalid console handles into the installed GUI process.
pub fn launch_app(target: &Path) -> Result<()> {
    Command::new(target)
        .current_dir(target.parent().context("Missing application directory")?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("Could not launch {}", target.display()))?;
    Ok(())
}

pub fn setup(source: &Path, launch: bool) -> Result<()> {
    let target = installed_path()?;
    copy_app(source, &target, &shortcut_path()?)?;
    place_android_app(&target)?;
    complete(&target)?;
    if launch {
        launch_app(&target)?;
    }
    Ok(())
}

/// An update only replaces the program, so the new one brings the rest up to date when it starts.
/// A release without the Android app leaves the one that is there.
pub fn refresh() -> Result<()> {
    let target = installed_path()?;
    if fs::canonicalize(&target).ok() == Some(fs::canonicalize(std::env::current_exe()?)?) {
        if !ANDROID_APP.is_empty() { place_android_app(&target)?; }
        complete(&target)?;
    }
    Ok(())
}

fn place_android_app(target: &Path) -> Result<()> {
    let folder = target.parent().context("Missing installation folder")?;
    installed::place_android_app(folder, ANDROID_APP, ANDROID_VERSION).context("Could not install the Android app")
}

fn complete(target: &Path) -> Result<()> {
    let bytes = target.metadata()?.len() + ANDROID_APP.len() as u64;
    list(INSTALLED_APPS, target, bytes).context("Could not add BUA Dive to the installed apps")
}

/// Only for this user, so no administrator is needed.
fn list(key: &str, target: &Path, bytes: u64) -> Result<()> {
    let (texts, numbers) = installed::entry(target, bytes);
    unsafe {
        let mut entry = HKEY::default();
        RegCreateKeyW(HKEY_CURRENT_USER, &HSTRING::from(key), &mut entry).ok()?;
        let set = |name: &str, kind: REG_VALUE_TYPE, data: &[u8]| {
            RegSetValueExW(entry, &HSTRING::from(name), 0, kind, Some(data)).ok()
        };
        let result = texts.iter().try_for_each(|(name, text)| {
            let text: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            set(name, REG_SZ, &text)
        }).and_then(|()| numbers.iter().try_for_each(|(name, number)| set(name, REG_DWORD, &number.to_le_bytes())));
        let _ = RegCloseKey(entry);
        Ok(result?)
    }
}

pub fn uninstall(rt: &tokio::runtime::Runtime, quiet: bool) -> Result<()> {
    let target = installed_path()?;
    let folder = target.parent().context("Missing installation folder")?;
    let question = "Remove BUA Dive from this PC?\n\nPhones can no longer use it. Your settings, memory and voice files stay.";
    if !quiet && unsafe { MessageBoxW(None, &HSTRING::from(question), w!("BUA Dive"), MB_YESNO | MB_ICONQUESTION) } != IDYES {
        return Ok(());
    }
    // A running Dive would share itself with phones again.
    let _alone = crate::instance::claim(&AppConfig::config_path())
        .context("BUA Dive is still running. Quit it from its icon next to the clock, then remove it again.")?;
    if crate::phone::lockscreen::installed() { crate::phone::lockscreen::change(false)?; }
    stop_copies(folder);
    rt.block_on(crate::phone::forget());
    crate::startup::set_launch_at_startup(false)?;
    let mut config = AppConfig::load();
    if config.launch_at_startup {
        config.launch_at_startup = false;
        config.save()?;
    }
    let shortcut = shortcut_path()?;
    if shortcut.exists() { fs::remove_file(shortcut)?; }
    remove_folder(folder)?;
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(INSTALLED_APPS)) };
    Ok(())
}

/// Windows keeps the files of running programs, this one included, so another one tries for a minute.
fn remove_folder(folder: &Path) -> Result<Child> {
    // The path only appears as a variable, because cmd would act on some characters in it.
    let command = r#"/d /v:on /s /c "for /l %i in (1,1,60) do @if exist "!DIVE!" (rmdir /s /q "!DIVE!" & %SystemRoot%\System32\ping -n 2 127.0.0.1)""#;
    Command::new("cmd.exe")
        .raw_arg(command)
        .env("DIVE", folder)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("Could not remove the installation folder")
}

/// Ends copies that other programs started, such as the MCP server of a coding agent.
fn stop_copies(folder: &Path) {
    let Ok(folder) = fs::canonicalize(folder) else { return };
    let mut ids = [0u32; 4096];
    let mut used = 0;
    unsafe {
        if !K32EnumProcesses(ids.as_mut_ptr(), size_of_val(&ids) as u32, &mut used).as_bool() { return; }
        for &id in ids[..used as usize / size_of::<u32>()].iter().filter(|id| **id != std::process::id()) {
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, id) else { continue };
            let _close = OwnedHandle::from_raw_handle(process.0);
            let mut name = [0u16; 1024];
            let mut length = name.len() as u32;
            if QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut length).is_err() { continue; }
            let program = PathBuf::from(OsString::from_wide(&name[..length as usize]));
            if program.parent().and_then(|p| fs::canonicalize(p).ok()).as_ref() == Some(&folder) {
                let _ = TerminateProcess(process, 0);
            }
        }
    }
}

pub fn is_setup(path: &Path) -> bool {
    path.file_name().and_then(|f| f.to_str()).is_some_and(|s| {
        s.eq_ignore_ascii_case(ASSET) || s.to_ascii_lowercase().starts_with("bua-dive-setup (")
    })
}

pub fn report_error(error: &anyhow::Error) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(format!("{error:#}")),
            w!("BUA Dive setup"),
            MB_ICONERROR,
        );
    }
}

#[test]
fn removing_the_folder_waits_until_its_program_has_ended() -> Result<()> {
    use std::{os::windows::fs::OpenOptionsExt, time::Duration};
    let folder = std::env::temp_dir().join(format!("bua & 100% remove! ({})", std::process::id()));
    fs::create_dir_all(folder.join("Updates"))?;
    fs::write(folder.join("buadive.exe"), "program")?;
    let running = fs::OpenOptions::new().read(true).share_mode(0).open(folder.join("buadive.exe"))?;
    let mut removing = remove_folder(&folder)?;
    std::thread::sleep(Duration::from_secs(2));
    assert!(folder.join("buadive.exe").exists());
    drop(running);
    removing.wait()?;
    assert!(!folder.exists());
    Ok(())
}

#[test]
fn the_list_of_installed_apps_keeps_version_and_uninstaller() -> Result<()> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    let key = format!(r"Software\BUA Dive test {}", std::process::id());
    list(&key, Path::new(r"C:\BUA Dive\buadive.exe"), 5 << 20)?;
    let key = HSTRING::from(key);
    unsafe {
        let mut text = [0u16; 128];
        let mut size = size_of_val(&text) as u32;
        let uninstall = RegGetValueW(HKEY_CURRENT_USER, &key, w!("UninstallString"), RRF_RT_REG_SZ, None,
            Some(text.as_mut_ptr().cast()), Some(&mut size)).ok();
        let mut number = 0u32;
        let mut size = 4;
        let kilobytes = RegGetValueW(HKEY_CURRENT_USER, &key, w!("EstimatedSize"), RRF_RT_REG_DWORD, None,
            Some((&raw mut number).cast()), Some(&mut size)).ok();
        RegDeleteTreeW(HKEY_CURRENT_USER, &key).ok()?;
        uninstall?;
        kilobytes?;
        assert_eq!(String::from_utf16_lossy(&text).trim_end_matches('\0'), r#""C:\BUA Dive\buadive.exe" uninstall"#);
        assert_eq!(number, 5120);
    }
    Ok(())
}

#[test]
fn install_and_replace_in_isolated_profile() -> Result<()> {
    let folder = std::env::temp_dir().join(format!("bua-package-{}", std::process::id()));
    fs::create_dir(&folder)?;
    let source = folder.join(ASSET);
    let target = folder.join("app").join("buadive.exe");
    let link = folder.join("Start Menu").join("BUA Dive.lnk");
    for data in [b"old", b"new"] {
        fs::write(&source, data)?;
        copy_app(&source, &target, &link)?;
        assert_eq!(fs::read(&target)?, data);
        assert!(link.metadata()?.len() > 0);
    }
    fs::remove_dir_all(folder)?;
    Ok(())
}
