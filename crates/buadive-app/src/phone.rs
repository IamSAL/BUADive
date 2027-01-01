//! Dive on the user's own phone: the listener, who gets past it, and what it serves.
//!
//! `docs/phone.md` describes the whole interface. Over Tailscale it listens on this Mac only and
//! `tailscale serve` publishes it, naming the visitor in a header it sets itself. On the same Wi-Fi it
//! listens on the network the user agreed to, with Dive's own certificate. Either way only paired
//! phones get further than the interface itself. Every connection carries one request.
use anyhow::Result;
use buadive_agent::AgentHarness;
use buadive_core::{AppConfig, DEVICE, SteeringHub};
use buadive_voice::VoiceEngine;
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

mod actions;
pub(crate) mod assets;
mod control;
#[cfg(any(windows, test))]
mod firewall;
mod live;
#[cfg(any(windows, test))]
pub mod lockscreen;
mod net;
mod pair;
#[cfg(windows)]
mod pc;
pub mod setup;
mod socket;
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub(crate) use net::tailscale_program;
use net::{Machine, Route, Via, Wanted};
use pair::{Access, Visitor};

/// Two minutes of 16 kHz 16-bit speech.
const MAX_BODY: usize = 2 * 60 * 16_000 * 2;
/// For requests from phones that aren't paired yet.
const MAX_STRANGER_BODY: usize = 4 * 1024;
const MAX_HEAD: usize = 32 * 1024;
const MAX_CONNECTIONS: usize = 128;
/// One device on the Wi-Fi must not be able to keep the others out. The live screen loads 60 files at once,
/// and each connection may take two seconds to close.
const MAX_CONNECTIONS_EACH: usize = 96;
const HEAD_TIME: Duration = Duration::from_secs(10);
const BODY_TIME: Duration = Duration::from_secs(60);
const REPLY_TIME: Duration = Duration::from_secs(120);
/// For each 64 KB, so a slow phone can still download the Android app.
const SEND_TIME: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct Phone {
    pub harness: AgentHarness,
    pub voice: VoiceEngine,
    pub hub: SteeringHub,
    pub config: Arc<RwLock<AppConfig>>,
    pub new_session: Arc<std::sync::atomic::AtomicBool>,
}

/// What a paired phone talks to. Tests bring their own.
trait App: Clone + Send + Sync + 'static {
    fn state(&self) -> Value;
    /// `from` is the phone's id.
    fn respond(&self, request: Request, from: &str) -> impl Future<Output = Option<Reply>> + Send;
    fn mac(&self) -> Arc<dyn control::Mac>;
    fn ears(&self) -> Arc<dyn live::Ears>;
    /// The phone page is off.
    fn off(&self);
}

impl App for Phone {
    fn state(&self) -> Value {
        actions::state(self)
    }

    async fn respond(&self, request: Request, from: &str) -> Option<Reply> {
        actions::respond(request, self, from).await
    }

    fn mac(&self) -> Arc<dyn control::Mac> {
        Arc::new(control::ThisMac)
    }

    fn ears(&self) -> Arc<dyn live::Ears> {
        Arc::new(self.clone())
    }

    fn off(&self) {
        actions::QUEUE.forget(None);
    }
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

/// A reply with header lines of its own, each ending in `\r\n`.
struct Answer {
    reply: Reply,
    headers: String,
}

impl From<Reply> for Answer {
    fn from(reply: Reply) -> Self {
        Self { reply, headers: "Cache-Control: no-store\r\n".into() }
    }
}

/// Serves phones while the setting is on, and follows the settings and the network as they change.
pub async fn run(phone: Phone) {
    let config = Arc::clone(&phone.config);
    supervise(phone, config, Arc::clone(&setup::ACCESS), Machine::this()).await;
}

/// For the uninstaller: no phone keeps its access, and Tailscale stops sharing Dive.
#[cfg(windows)]
pub async fn forget() {
    forget_on(&Machine::this()).await;
}

#[cfg(any(windows, test))]
async fn forget_on(machine: &Machine) {
    net::withdraw(machine).await;
    // Not while some program reads it.
    for _ in 0..20 {
        match std::fs::remove_file(machine.dir.join("phones.json")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => tokio::time::sleep(Duration::from_millis(100)).await,
            _ => break,
        }
    }
    let _ = std::fs::remove_dir_all(machine.dir.join("phone-certificates"));
}

async fn supervise<A: App>(app: A, config: Arc<RwLock<AppConfig>>, access: Arc<Access>, machine: Machine) {
    let machine = Arc::new(machine);
    let mut listening: Option<(Route, JoinSet<()>)> = None;
    loop {
        let wanted = Wanted::by(&config.read());
        let route = tokio::select! {
            route = net::route(&machine, &wanted) => route,
            () = changed(&config, &wanted) => {
                stop(&mut listening).await;
                access.offline(None);
                if wanted == Wanted::Tailscale { net::withdraw(&machine).await; }
                continue;
            }
        };
        if listening.as_ref().is_some_and(|(old, task)| route.as_ref().ok() != Some(&Some(old.clone())) || task.is_empty()) {
            stop(&mut listening).await;
        }
        match route {
            Ok(None) => {
                app.off();
                access.offline(None);
            }
            Err(problem) => access.offline(Some(problem)),
            Ok(Some(route)) if listening.is_none() => match listen(&app, &access, &machine, &route).await {
                Ok(task) => {
                    access.online(&route.base());
                    listening = Some((route, task));
                }
                Err(e) => {
                    tracing::warn!("The phone page can't start: {e:#}");
                    if matches!(route.via, Via::Tailscale(_)) { net::withdraw(&machine).await; }
                    access.offline(Some(setup::Problem::Failed(format!("Dive can't listen for phones: {e:#}"))));
                }
            },
            Ok(Some(_)) => {}
        }
        let checked = Instant::now();
        let same = async {
            // Leaving the agreed network has to be noticed soon, and so does Tailscale coming back.
            // While it works, Tailscale can wait unless someone is looking.
            let soon = matches!(wanted, Wanted::Wifi(_)) || listening.is_none();
            while checked.elapsed() < Duration::from_secs(if soon || access.watched() { 5 } else { 60 }) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                access.retry();
            }
        };
        tokio::select! {
            () = same => {}
            () = changed(&config, &wanted) => {
                stop(&mut listening).await;
                access.offline(None);
                if wanted == Wanted::Tailscale { net::withdraw(&machine).await; }
            }
        }
    }
}

async fn changed(config: &RwLock<AppConfig>, wanted: &Wanted) {
    while Wanted::by(&config.read()) == *wanted {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn stop(listening: &mut Option<(Route, JoinSet<()>)>) {
    if let Some((_, mut task)) = listening.take() {
        task.shutdown().await;
    }
}

struct Site<A> {
    app: A,
    access: Arc<Access>,
    route: Route,
    /// SHA-256 of Dive's own certificate, on Wi-Fi.
    pin: Option<String>,
    machine: Arc<Machine>,
    turns: socket::Phones,
    talking: socket::Phones,
}

async fn listen<A: App>(app: &A, access: &Arc<Access>, machine: &Arc<Machine>, route: &Route) -> Result<JoinSet<()>> {
    let (tls, pin) = match route.via {
        Via::Tailscale(_) => (None, None),
        Via::Wifi(_) => net::certificate(&machine.dir, route.bind.ip()).map(|(tls, pin)| (Some(tls), Some(pin)))?,
    };
    let listener = net::listen(route.bind).await?;
    let site = Site {
        app: app.clone(), access: Arc::clone(access), route: route.clone(), pin, machine: Arc::clone(machine),
        turns: Default::default(),
        talking: Default::default(),
    };
    let mut task = JoinSet::new();
    task.spawn(accept(listener, tls, Arc::new(site)));
    Ok(task)
}

async fn accept<A: App>(listener: TcpListener, tls: Option<TlsAcceptor>, site: Arc<Site<A>>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut each: HashMap<IpAddr, Arc<()>> = HashMap::new();
    // Ends with this task, so turning the setting off also ends open connections.
    let mut open = JoinSet::new();
    loop {
        let Ok(slot) = Arc::clone(&slots).acquire_owned().await else { return };
        while open.try_join_next().is_some() {}
        let (stream, from) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::debug!("A phone's connection failed: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        each.retain(|_, held| Arc::strong_count(held) > 1);
        let held = Arc::clone(each.entry(from.ip()).or_default());
        // Over Tailscale everyone arrives from `tailscale serve` on this Mac.
        if tls.is_some() && Arc::strong_count(&held) > MAX_CONNECTIONS_EACH + 1 { continue; }
        let (tls, site) = (tls.clone(), Arc::clone(&site));
        open.spawn(async move {
            let _ = stream.set_nodelay(true);
            match tls {
                None => converse(stream, from.ip(), &site).await,
                Some(tls) => if let Ok(Ok(stream)) = timeout(HEAD_TIME, tls.accept(stream)).await {
                    converse(stream, from.ip(), &site).await;
                },
            }
            drop((slot, held));
        });
    }
}

async fn converse<A: App>(mut stream: impl AsyncRead + AsyncWrite + Unpin + Send, from: IpAddr, site: &Site<A>) {
    match answer(&mut stream, from, site).await {
        Err(answer) => { let _ = write(&mut stream, answer, &site.route).await; }
        // A reset makes Windows drop what the other side hasn't read yet, like the reason a WebSocket was closed.
        Ok(()) if cfg!(windows) => { let _ = hang_up(&mut stream).await; }
        Ok(()) => {}
    }
}

/// `Ok` when the connection became a WebSocket and is over. `Err` is what still has to be sent.
async fn answer<A: App>(stream: &mut (impl AsyncRead + AsyncWrite + Unpin + Send), from: IpAddr, site: &Site<A>) -> Result<(), Answer> {
    let slow = |_| Reply::error("408 Request Timeout", "The connection is too slow. Try again.");
    let (request, rest) = timeout(HEAD_TIME, read_head(stream)).await.map_err(slow)??;
    site.gate(&request)?;
    let page = site.sibling(&request).map(str::to_owned);
    serve(stream, request, rest, from, site).await.map_err(|mut answer| {
        // Also on refusals, because the page has to learn why.
        if let Some(page) = page {
            answer.headers += &format!("Access-Control-Allow-Origin: {page}\r\nAccess-Control-Allow-Credentials: true\r\nVary: Origin\r\n");
        }
        answer
    })
}

/// A request that got past the listener.
async fn serve<A: App>(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin + Send), mut request: Request, rest: Vec<u8>, from: IpAddr, site: &Site<A>,
) -> Result<(), Answer> {
    let slow = |_| Reply::error("408 Request Timeout", "The connection is too slow. Try again.");
    if request.method == "OPTIONS" { return Err(site.preflight(&request)); }
    let visitor = site.admit(&request)?;
    if let Some(visitor) = visitor.as_ref().filter(|_| socket::wanted(&request)) {
        return socket::open(stream, &request, rest, visitor, site).await;
    }
    let limit = if visitor.is_some() { MAX_BODY } else { MAX_STRANGER_BODY };
    request.body = timeout(BODY_TIME, read_body(stream, &request, rest, limit)).await.map_err(slow)??;
    // The phone may have been removed while it was sending, and may still be while it waits.
    site.admit(&request)?;
    let phone = visitor.clone();
    let gone = async {
        match &phone {
            Some(phone) => site.access.gone(phone).await,
            None => std::future::pending().await,
        }
    };
    Err(tokio::select! {
        // A phone that disconnects itself still gets its answer.
        biased;
        answer = timeout(REPLY_TIME, site.respond(request, visitor, from)) => answer
            .unwrap_or_else(|_| Reply::error("503 Service Unavailable", format!("Your {DEVICE} took too long to answer. Try again.")).into()),
        () = gone => pair::refused(true),
    })
}

async fn write(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), Answer { reply, headers }: Answer, route: &Route) -> Result<()> {
    let host = &route.host;
    let others = route.tailnet().map(|net| format!(" https://*.{net} wss://*.{net}")).unwrap_or_default();
    // Safari doesn't count wss as 'self'.
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: same-origin\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\nCross-Origin-Opener-Policy: same-origin\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         font-src 'self'; img-src 'self' blob: data:; connect-src 'self' wss://{host}{others}; manifest-src 'self'; \
         worker-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n",
        reply.status, reply.kind, reply.body.len());
    timeout(SEND_TIME, stream.write_all(head.as_bytes())).await??;
    for part in reply.body.chunks(64 * 1024) {
        timeout(SEND_TIME, stream.write_all(part)).await??;
    }
    hang_up(stream).await
}

async fn hang_up(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<()> {
    timeout(SEND_TIME, stream.shutdown()).await??;
    // Closing with unread input would reset the connection and could take the answer with it.
    let _ = timeout(Duration::from_secs(2), tokio::io::copy(&mut stream.take(MAX_BODY as u64), &mut tokio::io::sink())).await;
    Ok(())
}

/// The request without its body, and what was read of that.
async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> Result<(Request, Vec<u8>), Reply> {
    let bad = |message: &str| Reply::error("400 Bad Request", message);
    let mut data = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let end = loop {
        if data.len() > MAX_HEAD { return Err(Reply::error("431 Request Header Fields Too Large", "The request's headers are too long.")); }
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 { return Err(bad("The request was cut off.")); }
        let from = data.len().saturating_sub(3);
        data.extend_from_slice(&chunk[..n]);
        if let Some(at) = data[from..].windows(4).position(|w| w == b"\r\n\r\n") { break from + at; }
    };
    let rest = data.split_off(end + 4);
    let head = std::str::from_utf8(&data[..end]).map_err(|_| bad("The request can't be read."))?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) = (first.next(), first.next(), first.next(), first.next()) else {
        return Err(bad("The request can't be read."));
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut headers = HashMap::new();
    for line in lines {
        // Two of the same header could mean two different visitors.
        match line.split_once(':') {
            Some((name, value)) if !name.is_empty() && !name.contains(char::is_whitespace)
                && headers.insert(name.to_ascii_lowercase(), value.trim().to_owned()).is_none() => {}
            _ => return Err(bad("The request's headers can't be read.")),
        }
    }
    Ok((Request { method: method.into(), path: path.into(), query: query.into(), headers, body: Vec::new() }, rest))
}

async fn read_body(stream: &mut (impl AsyncRead + Unpin), request: &Request, mut body: Vec<u8>, limit: usize) -> Result<Vec<u8>, Reply> {
    if request.headers.contains_key("transfer-encoding") {
        return Err(Reply::error("411 Length Required", "The request doesn't say how long it is."));
    }
    let length = match request.headers.get("content-length").map(|n| n.parse::<usize>()) {
        None => 0,
        Some(Ok(length)) => length,
        Some(Err(_)) => return Err(Reply::error("400 Bad Request", "The request's length can't be read.")),
    };
    if length > limit { return Err(Reply::error("413 Content Too Large", "That is too long to send.")); }
    let missing = length.saturating_sub(body.len());
    let read = stream.take(missing as u64).read_to_end(&mut body).await.unwrap_or(0);
    if read < missing { return Err(Reply::error("400 Bad Request", "The request was cut off.")); }
    body.truncate(length);
    Ok(body)
}

async fn android_app() -> Answer {
    let Some(file) = assets::android_app() else {
        return Reply::error("404 Not Found", "This version of Dive comes without the Android app.").into();
    };
    match tokio::fs::read(file).await {
        Ok(body) => Answer {
            reply: Reply { status: "200 OK", kind: "application/vnd.android.package-archive", body },
            headers: "Content-Disposition: attachment; filename=\"BUA-Dive.apk\"\r\nCache-Control: no-store\r\n".into(),
        },
        Err(e) => Reply::error("503 Service Unavailable", format!("The Android app can't be read: {e}")).into(),
    }
}

impl<A: App> Site<A> {
    fn gate(&self, request: &Request) -> Result<(), Answer> {
        let header = |name: &str| request.headers.get(name).map(String::as_str);
        let refuse = |message: &str| Err(Reply::error("403 Forbidden", message).into());
        // A website that points its own name at this Mac must not get in.
        if !header("host").is_some_and(|host| host.eq_ignore_ascii_case(&self.route.host)) {
            return refuse(&format!("Open Dive with the code on your {DEVICE}, under Settings, Phone."));
        }
        if let Via::Tailscale(owner) = &self.route.via
            && !header("tailscale-user-login").is_some_and(|login| login.eq_ignore_ascii_case(owner)) {
            return refuse(&format!("Open this page through Tailscale, signed in with the same account as this {DEVICE}."));
        }
        Ok(())
    }

    /// The page of another computer in this tailnet, when that sent the request.
    fn sibling<'a>(&self, request: &'a Request) -> Option<&'a str> {
        request.headers.get("origin").map(String::as_str).filter(|origin| self.route.sibling(origin))
    }

    /// What a browser asks before another computer's page may send a request. It carries no cookie.
    fn preflight(&self, request: &Request) -> Answer {
        let meets = request.path == "/api/hello" || request.path == "/api/pair" || request.path.starts_with("/api/pair/");
        if !self.sibling(request).is_some_and(|page| meets || self.access.knows(page)) {
            return Reply::error("403 Forbidden", "Open the page again.").into();
        }
        Answer {
            reply: Reply { status: "204 No Content", kind: "text/plain", body: Vec::new() },
            headers: "Access-Control-Allow-Methods: GET, POST\r\nAccess-Control-Allow-Headers: content-type, x-dive\r\n\
                Access-Control-Max-Age: 600\r\n".into(),
        }
    }

    /// Who is asking, or `None` for what anyone who reaches the listener may see.
    fn admit(&self, request: &Request) -> Result<Option<Visitor>, Answer> {
        let header = |name: &str| request.headers.get(name).map(String::as_str);
        let refuse = |message: &str| Err(Reply::error("403 Forbidden", message).into());
        let (sends, socket) = (request.method != "GET", socket::wanted(request));
        // Another website can send a request here, but not with this header.
        if sends && header("x-dive") != Some("1") { return refuse("Open the page again."); }
        let sibling = self.sibling(request);
        if sibling.is_none() && header("origin").map_or(socket, |origin| !origin.eq_ignore_ascii_case(&self.route.base())) {
            return refuse("Open the page again.");
        }
        let public = match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/" | "/manifest.webmanifest" | "/sw.js") | ("POST", "/api/pair") => true,
            ("GET", "/api/hello") => self.route.tailnet().is_some(),
            ("GET", "/app.apk") => self.access.may_download(&request.query),
            ("GET", path) => path.starts_with("/assets/") || path.starts_with("/api/pair/"),
            _ => false,
        };
        if public {
            // The interface itself is only for this computer's own page.
            if sibling.is_some() && !request.path.starts_with("/api/") { return refuse("Open the page again."); }
            return Ok(None);
        }
        let visitor = self.access.visitor(header("cookie"))?;
        if sibling.is_some_and(|page| !self.access.acts_for(&visitor, page)) {
            return Err(Reply::json("403 Forbidden", json!({
                "error": "This phone has to be allowed here again. Add this computer again.", "reason": "unpaired",
            })).into());
        }
        Ok(Some(visitor))
    }

    /// `State` in docs/phone.md, for the phone that asks.
    fn state(&self, visitor: &Visitor) -> Value {
        let mut state = self.app.state();
        state["control"] = self.access.may_control(visitor).into();
        state
    }

    async fn respond(&self, request: Request, visitor: Option<Visitor>, from: IpAddr) -> Answer {
        let missing = || Reply::error("404 Not Found", "Not found").into();
        let Some(visitor) = visitor else {
            let page = self.sibling(&request);
            return match (request.method.as_str(), request.path.strip_prefix("/api/pair")) {
                ("POST", _) => {
                    // Whoever is let in may act for the phone, so a colleague's computer in the same tailnet may not ask.
                    if let Some(page) = page {
                        match net::own(&self.machine, &self.route, page).await {
                            Ok(true) => {}
                            Ok(false) => return Reply::error("403 Forbidden", "Both computers have to be in Tailscale with your own account.").into(),
                            Err(e) => {
                                tracing::warn!("Tailscale didn't say whose computer asks: {e:#}");
                                return Reply::error("503 Service Unavailable", "Tailscale didn't answer on that computer. Try again.").into();
                            }
                        }
                    }
                    let known = page.and_then(|_| self.access.visitor(request.headers.get("cookie").map(String::as_str)).ok());
                    self.access.pair(&request.body, from, page, known)
                }
                (_, Some(id)) => self.access.poll(id.trim_start_matches('/'), page),
                _ if request.path == "/api/hello" => {
                    let name = tokio::task::spawn_blocking(net::computer_name).await.unwrap_or_default();
                    let os = if cfg!(target_os = "macos") { "mac" } else if cfg!(windows) { "windows" } else { "linux" };
                    Reply::json("200 OK", json!({ "dive": true, "name": name, "os": os, "app": actions::app() })).into()
                }
                _ if request.path == "/app.apk" => android_app().await,
                _ => assets::serve(&request.path, request.headers.get("if-none-match").map(String::as_str)).unwrap_or_else(missing),
            };
        };
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/state") => Reply::json("200 OK", self.state(&visitor)).into(),
            ("GET", "/api/phone") => {
                let mac = tokio::task::spawn_blocking(net::computer_name).await.unwrap_or_default();
                let mode = if self.pin.is_some() { "wifi" } else { "tailscale" };
                Reply::json("200 OK", json!({ "name": visitor.name, "mode": mode, "mac": mac, "pin": self.pin })).into()
            }
            ("GET", "/api/computers") => Reply::json("200 OK", json!({ "computers": net::computers(&self.machine, &self.route).await })).into(),
            ("POST", "/api/handoff") => {
                let base = self.route.base().replace(':', "%3A").replace('/', "%2F");
                let mut url = format!("buadive://open?base={base}&code={}", self.access.handoff(&visitor));
                if let Some(pin) = &self.pin { url += &format!("&pin={pin}"); }
                Reply::json("200 OK", json!({ "url": url })).into()
            }
            ("POST", "/api/disconnect") => {
                self.access.disconnect(&visitor);
                Answer { reply: Reply::json("200 OK", json!({})), headers: pair::cookie("", 0) }
            }
            ("GET", "/app.apk") => android_app().await,
            ("POST", "/api/app") => Reply::json("200 OK", json!({ "url": format!("/app.apk?key={}", self.access.download(&visitor)) })).into(),
            _ => self.app.respond(request, &visitor.id).await.map_or_else(missing, Into::into),
        }
    }
}
