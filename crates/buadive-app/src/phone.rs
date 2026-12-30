//! A page for talking to BUA Dive from the user's own phone.
//!
//! It listens on this Mac only. `tailscale serve` publishes it to the tailnet over HTTPS and names the
//! visitor in a header it sets itself, so only the login this Mac uses gets in. Everything is plain
//! request and response over TCP.
use anyhow::{Context, Result, anyhow, ensure};
use base64::Engine;
use buadive_agent::{AgentHarness, harness::Activity};
use buadive_core::{AppConfig, SpeechModel, SteerEvent, SteerSignal, SteeringHub};
use buadive_cursor::screenshot::{ScreenResolution, ScreenshotScope, capture_screenshot};
use buadive_voice::{VoiceEngine, classify_speech_signal, next_session};
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const ADDRESS: &str = "127.0.0.1:8788";
const PAGE: &str = include_str!("phone/page.html");
/// Two minutes of 16 kHz 16-bit speech.
const MAX_BODY: usize = 2 * 60 * 16_000 * 2;
const MAX_HEAD: usize = 32 * 1024;
/// Tells the page two equal answers apart.
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

#[derive(Clone)]
pub struct Phone {
    pub harness: AgentHarness,
    pub voice: VoiceEngine,
    pub hub: SteeringHub,
    pub config: Arc<RwLock<AppConfig>>,
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Reply {
    status: &'static str,
    kind: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn json(status: &'static str, value: Value) -> Self {
        Self { status, kind: "application/json", body: value.to_string().into_bytes() }
    }

    fn error(status: &'static str, message: impl Into<String>) -> Self {
        Self::json(status, json!({ "error": message.into() }))
    }
}

/// Serves the page while its setting is on.
pub async fn run(phone: Phone) {
    LazyLock::force(&STARTED);
    loop {
        if phone.config.read().phone_page && let Err(e) = serve(&phone).await {
            tracing::warn!("The phone page stopped: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn serve(phone: &Phone) -> Result<()> {
    let owner = Arc::new(tailscale_login().await?);
    let listener = TcpListener::bind(ADDRESS).await?;
    while phone.config.read().phone_page {
        let Ok(accepted) = tokio::time::timeout(Duration::from_secs(1), listener.accept()).await else { continue };
        let (stream, _) = accepted?;
        let (phone, owner) = (phone.clone(), Arc::clone(&owner));
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(90), answer(stream, phone, &owner)).await;
        });
    }
    Ok(())
}

async fn tailscale_login() -> Result<String> {
    let path = ["/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
        .into_iter().find(|p| std::path::Path::new(p).is_file()).context("Tailscale is not installed")?;
    let output = tokio::process::Command::new(path).args(["status", "--json"]).output().await?;
    let status: Value = serde_json::from_slice(&output.stdout).context("Tailscale is not running")?;
    let user = status["Self"]["UserID"].to_string();
    let login = status["User"][user.as_str()]["LoginName"].as_str().context("Tailscale is signed out")?;
    ensure!(login.contains('@'), "this Mac has no personal Tailscale login");
    Ok(login.to_owned())
}

async fn answer(mut stream: TcpStream, phone: Phone, owner: &str) -> Result<()> {
    let reply = match read_request(&mut stream).await {
        Ok(request) => match refusal(&request, owner) {
            Some(reason) => Reply::error("403 Forbidden", reason),
            None => respond(request, phone).await,
        },
        Err(e) => Reply::error("400 Bad Request", format!("{e:#}")),
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: default-src 'none'; \
         style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'\r\n\r\n",
        reply.status, reply.kind, reply.body.len());
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&reply.body).await?;
    stream.shutdown().await?;
    Ok(())
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Result<Request> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") { break at; }
        ensure!(data.len() < MAX_HEAD, "headers too long");
        let n = stream.read(&mut chunk).await?;
        ensure!(n > 0, "incomplete request");
        data.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&data[..end])?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (first.next().unwrap_or_default().to_owned(), first.next().context("no path")?);
    let path = path.split('?').next().unwrap_or_default().to_owned();
    let mut headers = HashMap::new();
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        // Two of the same header could mean two different visitors.
        ensure!(headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned()).is_none(), "repeated header");
    }
    let length: usize = headers.get("content-length").map_or(Ok(0), |n| n.parse())?;
    ensure!(length <= MAX_BODY, "too long");
    let mut body = data.split_off(end + 4);
    while body.len() < length {
        let n = stream.read(&mut chunk).await?;
        ensure!(n > 0, "incomplete request");
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Ok(Request { method, path, headers, body })
}

fn refusal(request: &Request, owner: &str) -> Option<&'static str> {
    if !request.headers.get("tailscale-user-login").is_some_and(|login| login.eq_ignore_ascii_case(owner)) {
        return Some("Open this page through Tailscale, signed in with the same account as this Mac.");
    }
    // Another website can send a request here, but not with this header.
    (request.method != "GET" && !request.headers.contains_key("x-dive")).then_some("Open the page again.")
}

async fn respond(request: Request, phone: Phone) -> Reply {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => Reply { status: "200 OK", kind: "text/html; charset=utf-8", body: PAGE.into() },
        ("GET", "/state") => Reply::json("200 OK", state(&phone)),
        ("GET", "/screen.jpg") => match tokio::task::spawn_blocking(screen).await {
            Ok(Ok(body)) => Reply { status: "200 OK", kind: "image/jpeg", body },
            Ok(Err(e)) => Reply::error("503 Service Unavailable", format!("{e:#}")),
            Err(e) => Reply::error("503 Service Unavailable", e.to_string()),
        },
        ("POST", "/text") => match String::from_utf8(request.body) {
            Ok(text) if !text.trim().is_empty() => sent(&phone, text.trim()),
            _ => Reply::error("400 Bad Request", "Nothing to send."),
        },
        ("POST", "/voice") => {
            let pcm: Vec<f32> = request.body.chunks_exact(2)
                .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.).collect();
            let words = phone.voice.transcribe(pcm);
            match tokio::task::spawn_blocking(move || words.recv_timeout(Duration::from_secs(60))).await {
                Ok(Ok(Ok(text))) if text.is_empty() => Reply::error("422 Unprocessable Content", "Didn't catch that. Try again."),
                Ok(Ok(Ok(text))) => sent(&phone, &phone.voice.corrector().correct(&text).corrected),
                Ok(Ok(Err(e))) => Reply::error("503 Service Unavailable", format!("{e:#}")),
                _ => Reply::error("503 Service Unavailable", "The speech model didn't answer."),
            }
        }
        ("POST", "/stop") => {
            phone.hub.request_cancel();
            Reply::json("200 OK", json!({ "stopped": true }))
        }
        _ => Reply::error("404 Not Found", "Not found"),
    }
}

fn sent(phone: &Phone, text: &str) -> Reply {
    if screen_locked() {
        return Reply::json("423 Locked", json!({ "heard": text, "error": "Your Mac is locked. Unlock it over screen sharing, then send this again." }));
    }
    wake_display();
    if let Some(commands) = buadive_core::app_command::parse(text) {
        phone.hub.send_app_commands(&commands);
    } else if classify_speech_signal(text) == SteerSignal::Stop {
        phone.hub.request_cancel();
    } else {
        phone.hub.send(SteerEvent::text_final(text, text.split_whitespace().count()).in_session(next_session()));
    }
    Reply::json("200 OK", json!({ "heard": text }))
}

fn state(phone: &Phone) -> Value {
    let s = phone.harness.status();
    let voice = phone.config.read().voice.clone();
    let activity = match s.activity {
        Activity::Idle => "Ready",
        Activity::StartingCli => "Starting",
        Activity::Reading => "Reading",
        Activity::Thinking => "Thinking",
        Activity::Acting => "Acting",
        Activity::Watching => "Watching",
        Activity::Verifying => "Verifying",
    };
    json!({
        "running": s.running,
        "activity": if s.running && s.activity == Activity::Idle { "Working" } else { activity },
        "detail": s.network_prompt.or_else(|| [s.tool_text, s.thinking_text].into_iter().find(|t| s.running && !t.is_empty())),
        "reply": if s.output_text.is_empty() { s.status_text } else { s.output_text },
        "replied": s.output_updated_at.map(|at| at.saturating_duration_since(*STARTED).as_millis() as u64),
        "model": SpeechModel::from_path(&voice.stt_model_path).label(),
        "claude": voice.claude_dictation,
        "locked": screen_locked(),
        "asking": crate::confirm::waiting(),
    })
}

fn screen() -> Result<Vec<u8>> {
    if screen_locked() { return Err(anyhow!("Your Mac is locked.")); }
    let shot = capture_screenshot(ScreenResolution::P720, ScreenshotScope::Screen, &[])?;
    Ok(base64::engine::general_purpose::STANDARD.decode(shot.base64_data)?)
}

/// Counts as someone using the Mac for a moment, so the display is on for the task.
fn wake_display() {
    #[cfg(target_os = "macos")]
    if let Ok(mut child) = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "30"]).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(target_os = "macos")]
fn screen_locked() -> bool {
    use objc2::{msg_send, runtime::AnyObject};
    use objc2_foundation::{NSDictionary, NSString, ns_string};
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *mut NSDictionary<NSString, AnyObject>;
    }
    objc2::rc::autoreleasepool(|_| unsafe {
        let Some(session) = objc2::rc::Retained::from_raw(CGSessionCopyCurrentDictionary()) else { return true };
        session.objectForKey(ns_string!("CGSSessionScreenIsLocked")).is_some_and(|locked| msg_send![&*locked, boolValue])
    })
}

#[cfg(not(target_os = "macos"))]
fn screen_locked() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read(raw: &[u8]) -> Result<Request> {
        read_request(&mut std::io::Cursor::new(raw.to_vec())).await
    }

    #[tokio::test]
    async fn only_the_owner_gets_in_and_only_the_page_can_send() {
        let owner = "me@example.com";
        let get = |login: &str| format!("GET /state?x=1 HTTP/1.1\r\nHost: mac\r\n{login}\r\n");
        for (login, allowed) in [
            ("Tailscale-User-Login: me@example.com\r\n", true),
            ("tailscale-user-login: ME@example.com\r\n", true),
            ("Tailscale-User-Login: other@example.com\r\n", false),
            ("Tailscale-User-Login: me@example.com.evil.com\r\n", false),
            ("Tailscale-User-Login:\r\n", false),
            ("", false),
        ] {
            let request = read(get(login).as_bytes()).await.unwrap();
            assert_eq!(request.path, "/state");
            assert_eq!(refusal(&request, owner).is_none(), allowed, "{login}");
        }
        let twice = get("Tailscale-User-Login: me@example.com\r\nTailscale-User-Login: other@example.com\r\n");
        assert!(read(twice.as_bytes()).await.is_err());

        let post = |extra: &str| format!("POST /text HTTP/1.1\r\nTailscale-User-Login: me@example.com\r\n{extra}Content-Length: 5\r\n\r\nhello");
        let request = read(post("X-Dive: 1\r\n").as_bytes()).await.unwrap();
        assert_eq!(request.body, b"hello");
        assert!(refusal(&request, owner).is_none());
        assert!(refusal(&read(post("").as_bytes()).await.unwrap(), owner).is_some());
    }

    #[tokio::test]
    async fn oversized_and_cut_off_requests_are_refused() {
        assert!(read(format!("POST /voice HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1).as_bytes()).await.is_err());
        assert!(read(b"POST /voice HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc").await.is_err());
        assert!(read(b"GET / HTTP/1.1\r\nHost: mac").await.is_err());
        assert!(read(&vec![b'a'; MAX_HEAD * 2]).await.is_err());
    }
}
