use std::path::{Path, PathBuf};

fn main() {
    let source = "../../assets/logo.png";
    println!("cargo:rerun-if-changed={source}");
    // `include_dir!` doesn't notice files that are added or removed.
    println!("cargo:rerun-if-changed=src/phone/web");
    let build = build();
    println!("cargo:rustc-env=BUADIVE_BUILD={build}");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let logo = image::open(source).unwrap().thumbnail(256, 256).into_rgba8();
    std::fs::write(out.join("logo.rgba"), logo.as_raw()).unwrap();
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() { android_app(&out); }
    #[cfg(windows)]
    windows_resources(&logo, &out, build);
}

/// Rises with every commit. 0 without the repository. `BUADIVE_BUILD` replaces it.
fn build() -> u32 {
    println!("cargo:rerun-if-env-changed=BUADIVE_BUILD");
    if let Ok(build) = std::env::var("BUADIVE_BUILD") {
        return build.trim().parse().expect("BUADIVE_BUILD has to be a whole number");
    }
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8(done.stdout).ok()?.trim().to_owned())
    };
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) { println!("cargo:rerun-if-changed={log}"); }
    git(&["rev-list", "--count", "HEAD"]).and_then(|count| count.parse().ok()).unwrap_or(0)
}

/// The setup program is a single file, so the Android app travels inside it. Empty files stand for none.
fn android_app(out: &Path) {
    println!("cargo:rerun-if-env-changed=BUADIVE_APK");
    let android = Path::new("../../android");
    let given = std::env::var_os("BUADIVE_APK").filter(|path| !path.is_empty()).map(PathBuf::from);
    let apk = given.clone().unwrap_or_else(|| android.join("dist/BUA-Dive.apk"));
    let (mut app, mut about) = (Vec::new(), Vec::new());
    if given.is_some() || apk.is_file() {
        let version = apk.with_extension("version");
        let read = |file: &Path| {
            println!("cargo:rerun-if-changed={}", file.display());
            std::fs::read(file).unwrap_or_else(|e| panic!("The Android app needs {}: {e}", file.display()))
        };
        (app, about) = (read(&apk), read(&version));
    } else {
        // Naming the missing file would build Dive again every time.
        println!("cargo:rerun-if-changed={}", android.display());
    }
    std::fs::write(out.join("BUA-Dive.apk"), app).unwrap();
    std::fs::write(out.join("BUA-Dive.version"), about).unwrap();
}

/// Without it Windows sees "Setup" in the installer's name and asks for an administrator.
#[cfg(windows)]
const MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
</assembly>"#;

#[cfg(windows)]
fn windows_resources(logo: &image::RgbaImage, out: &Path, build: u32) {
    let ico = out.join("buadive.ico");
    logo.save(&ico).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let mut resource = winresource::WindowsResource::new();
    // Windows keeps each of the four numbers in 16 bits.
    let number = version.split('.').map(|n| n.parse().unwrap()).chain([build.min(0xffff) as u64])
        .fold(0u64, |all, n| all << 16 | n);
    resource
        .set_icon(ico.to_str().unwrap())
        .set_manifest(MANIFEST)
        .set("ProductName", "BUA Dive")
        .set("FileDescription", "BUA Dive")
        .set("FileVersion", &format!("{version}.{build}"))
        .set("ProductVersion", &format!("{version}, build {build}"))
        .set_version_info(winresource::VersionInfo::FILEVERSION, number)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, number)
        .compile().unwrap();
}
