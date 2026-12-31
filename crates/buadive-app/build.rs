use std::path::PathBuf;

fn main() {
    let source = "../../assets/logo.png";
    println!("cargo:rerun-if-changed={source}");
    // `include_dir!` doesn't notice files that are added or removed.
    println!("cargo:rerun-if-changed=src/phone/web");
    println!("cargo:rustc-env=BUADIVE_BUILD={}", build());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let logo = image::open(source).unwrap().thumbnail(256, 256).into_rgba8();
    std::fs::write(out.join("logo.rgba"), logo.as_raw()).unwrap();
    #[cfg(windows)]
    windows_resources(&logo, &out);
}

/// Rises with every commit. 0 without the repository.
fn build() -> String {
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8(done.stdout).ok()?.trim().to_owned())
    };
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) { println!("cargo:rerun-if-changed={log}"); }
    git(&["rev-list", "--count", "HEAD"]).unwrap_or_else(|| "0".into())
}

#[cfg(windows)]
fn windows_resources(logo: &image::RgbaImage, out: &std::path::Path) {
    let ico = out.join("buadive.ico");
    logo.save(&ico).unwrap();
    winresource::WindowsResource::new()
        .set_icon(ico.to_str().unwrap())
        .set("ProductName", "BUA Dive")
        .set("FileDescription", "BUA Dive")
        .compile().unwrap();
}
