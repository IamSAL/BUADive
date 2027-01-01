//! Where the app is installed and how a downloaded update replaces it.

#[cfg(windows)]
#[path = "package/windows.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "package/macos.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "package/linux.rs"]
mod platform;

pub use platform::*;

/// What a Windows setup leaves next to the program and in the list of installed apps.
#[cfg(any(windows, test))]
mod installed {
    use std::{fs, io, path::Path};

    /// Texts and numbers for the list of installed apps.
    pub fn entry(program: &Path, bytes: u64) -> ([(&'static str, String); 7], [(&'static str, u32); 3]) {
        let path = program.display();
        ([
            ("DisplayName", "BUA Dive".into()),
            ("DisplayVersion", concat!(env!("CARGO_PKG_VERSION"), ".", env!("BUADIVE_BUILD")).into()),
            ("Publisher", "BUA Dive".into()),
            ("DisplayIcon", path.to_string()),
            ("InstallLocation", program.parent().unwrap_or(program).display().to_string()),
            ("UninstallString", format!("\"{path}\" uninstall")),
            ("QuietUninstallString", format!("\"{path}\" uninstall --quiet")),
        ], [("EstimatedSize", (bytes / 1024) as u32), ("NoModify", 1), ("NoRepair", 1)])
    }

    /// Leaves exactly the Android app this build carries, and none when it has none.
    pub fn place_android_app(folder: &Path, app: &[u8], about: &str) -> io::Result<()> {
        let file = folder.join("BUA-Dive.apk");
        let version = file.with_extension("version");
        if app.is_empty() {
            for old in [file, version] {
                if old.exists() { fs::remove_file(old)?; }
            }
            return Ok(());
        }
        if fs::read(&file).is_ok_and(|old| old == app) && fs::read_to_string(&version).is_ok_and(|old| old == about) {
            return Ok(());
        }
        fs::write(file, app)?;
        fs::write(version, about)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn installed_apps_show_version_and_build_and_can_remove_a_path_with_spaces() {
            let program = Path::new("/Local/Programs/BUA Dive/buadive.exe");
            let (texts, numbers) = entry(program, 3 << 20);
            let text = |name| texts.iter().find(|(n, _)| *n == name).unwrap().1.as_str();
            assert_eq!(text("DisplayVersion"), format!("{}.{}", env!("CARGO_PKG_VERSION"), env!("BUADIVE_BUILD")));
            assert_eq!(text("DisplayVersion").split('.').filter(|n| n.parse::<u32>().is_ok()).count(), 4);
            assert_eq!(text("UninstallString"), r#""/Local/Programs/BUA Dive/buadive.exe" uninstall"#);
            assert_eq!(text("QuietUninstallString"), r#""/Local/Programs/BUA Dive/buadive.exe" uninstall --quiet"#);
            assert_eq!(text("InstallLocation"), "/Local/Programs/BUA Dive");
            assert!(numbers.contains(&("EstimatedSize", 3072)));
        }

        #[test]
        fn an_update_brings_its_android_app_or_takes_the_old_one_away() {
            let folder = std::env::temp_dir().join(format!("bua-android-{}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            let files = || (fs::read(folder.join("BUA-Dive.apk")).ok(), fs::read_to_string(folder.join("BUA-Dive.version")).ok());
            place_android_app(&folder, b"", "").unwrap();
            assert_eq!(files(), (None, None));
            for (app, about) in [(b"old", "4.0.0 00638\n"), (b"new", "4.0.0 00639\n"), (b"new", "4.0.0 00639\n")] {
                place_android_app(&folder, app, about).unwrap();
                assert_eq!(files(), (Some(app.to_vec()), Some(about.into())));
            }
            place_android_app(&folder, b"", "").unwrap();
            assert_eq!(files(), (None, None));
            fs::remove_dir_all(folder).unwrap();
        }
    }
}
