//! The web interface built into Dive, and the Android app that ships beside it.
use super::{Answer, Reply, pair::hex};
use include_dir::{Dir, include_dir};
use std::sync::LazyLock;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

static WEB: Dir = include_dir!("$CARGO_MANIFEST_DIR/src/phone/web");

/// `None` when `path` is not part of the interface.
pub(super) fn serve(path: &str, if_none_match: Option<&str>) -> Option<Answer> {
    let name = match path {
        "/" => "index.html",
        "/manifest.webmanifest" | "/sw.js" => &path[1..],
        _ => path.strip_prefix("/assets/")?,
    };
    let body = read(name)?;
    let body = if cfg!(target_os = "macos") { body } else { for_pc(name, body) };
    let etag = format!("\"{}\"", hex(&Sha256::digest(&body)[..16]));
    // The phone asks every time and only downloads what an update changed.
    let headers = format!("ETag: {etag}\r\nCache-Control: no-cache\r\n");
    // Proxies that compress an answer mark its tag as weak.
    let known = if_none_match.is_some_and(|tags| tags.split(',').any(|t| t.trim().trim_start_matches("W/") == etag));
    let reply = if known {
        Reply { status: "304 Not Modified", kind: kind(name), body: Vec::new() }
    } else {
        Reply { status: "200 OK", kind: kind(name), body }
    };
    Some(Answer { reply, headers })
}

/// The page has to say PC before the phone has heard from Dive, as while it is being connected.
fn for_pc(name: &str, body: Vec<u8>) -> Vec<u8> {
    let (mac, pc) = match name {
        "index.html" => ("<html lang=\"en\">", "<html lang=\"en\" data-system=\"windows\">"),
        "manifest.webmanifest" => ("your Mac", "your PC"),
        _ => return body,
    };
    String::from_utf8_lossy(&body).replacen(mac, pc, 1).into_bytes()
}

/// Changes with every change to the interface, so an open page knows to reload.
pub(super) fn version() -> &'static str {
    static VERSION: LazyLock<String> = LazyLock::new(|| {
        let mut files: Vec<_> = WEB.find("**/*").into_iter().flatten().filter_map(|e| e.as_file()).collect();
        files.sort_by_key(|f| f.path());
        let mut all = Sha256::new();
        for file in files {
            all.update(file.path().to_string_lossy().as_bytes());
            all.update(file.contents());
        }
        format!("{}-{}", env!("CARGO_PKG_VERSION"), hex(&all.finalize()[..4]))
    });
    &VERSION
}

fn read(name: &str) -> Option<Vec<u8>> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("BUADIVE_WEB_DIR") {
        let inside = std::path::Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_)));
        return if inside { std::fs::read(PathBuf::from(dir).join(name)).ok() } else { None };
    }
    WEB.get_file(name).map(|f| f.contents().to_vec())
}

fn kind(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The Android app inside the Mac app, or next to the installed one on Windows, if this build has one.
pub(super) fn android_app() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    let file = program.parent()?.parent()?.join("Resources/BUA-Dive.apk");
    #[cfg(not(target_os = "macos"))]
    let file = program.with_file_name("BUA-Dive.apk");
    file.is_file().then_some(file)
}

/// Its version and build, which `package-android.sh` writes down next to it.
pub(crate) fn android_app_version() -> Option<(String, u32)> {
    let about = std::fs::read_to_string(android_app()?.with_extension("version")).ok()?;
    let (version, build) = about.trim().split_once(' ')?;
    Some((version.to_owned(), build.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_is_served_byte_for_byte_under_its_address() {
        let files: Vec<_> = WEB.find("**/*").unwrap().filter_map(|e| e.as_file()).collect();
        assert!(files.iter().any(|f| f.path().components().count() > 2));
        for file in files {
            let name = file.path().to_str().unwrap();
            assert!(!name.contains('\\'), "{name}: the same name on every system, for the version");
            let expected = file.contents().to_vec();
            let expected = if cfg!(target_os = "macos") { expected } else { for_pc(name, expected) };
            assert_eq!(serve(&format!("/assets/{name}"), None).unwrap().reply.body, expected, "{name}");
            let text = ["text/", "application/json", "application/manifest"].iter().any(|k| kind(name).starts_with(k));
            assert!(!text || !file.contents().contains(&b'\r'), "{name}: git changed its line ends");
        }
    }

    #[test]
    fn a_pc_says_what_it_is_in_the_page_itself() {
        let pc = |name| String::from_utf8(for_pc(name, WEB.get_file(name).unwrap().contents().to_vec())).unwrap();
        assert!(pc("index.html").contains("<html lang=\"en\" data-system=\"windows\">"));
        assert!(pc("manifest.webmanifest").contains("on your PC") && !pc("manifest.webmanifest").contains("Mac"));
        assert_eq!(pc("app.js").as_bytes(), WEB.get_file("app.js").unwrap().contents());
    }
}
