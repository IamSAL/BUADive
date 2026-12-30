//! A page for talking to BUA Dive from the user's own phone.
//!
//! It listens on this Mac only. `tailscale serve` publishes it to the tailnet over HTTPS and names the
//! visitor in a header it sets itself, so only the login this Mac uses gets in. Everything is plain
//! request and response over TCP.
use anyhow::{Context, Result, ensure};
use buadive_agent::AgentHarness;
use buadive_core::{AppConfig, SteeringHub};
use buadive_voice::VoiceEngine;
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

mod actions;
pub mod setup;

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
    pub new_session: Arc<std::sync::atomic::AtomicBool>,
}

struct Request {
    method: String,
    path: String,
    query: String,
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
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let (path, query) = (path.to_owned(), query.to_owned());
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
    Ok(Request { method, path, query, headers, body })
}

fn refusal(request: &Request, owner: &str) -> Option<&'static str> {
    if !request.headers.get("tailscale-user-login").is_some_and(|login| login.eq_ignore_ascii_case(owner)) {
        return Some("Open this page through Tailscale, signed in with the same account as this Mac.");
    }
    // Another website can send a request here, but not with this header.
    (request.method != "GET" && !request.headers.contains_key("x-dive")).then_some("Open the page again.")
}

async fn respond(request: Request, phone: Phone) -> Reply {
    if (request.method.as_str(), request.path.as_str()) == ("GET", "/") {
        return Reply { status: "200 OK", kind: "text/html; charset=utf-8", body: PAGE.into() };
    }
    actions::respond(request, &phone).await.unwrap_or_else(|| Reply::error("404 Not Found", "Not found"))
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
