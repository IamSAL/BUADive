//! Everything here goes through real sockets, on ports and folders of its own.
use super::net::Network;
use super::setup::{Problem, Status};
use super::*;
use buadive_core::PhoneMode;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

const LOGIN: &str = "me@example.com";
const HOST: &str = "mac.example.ts.net:8443";

#[derive(Clone, Default)]
struct Fake {
    says: Arc<Mutex<String>>,
}

impl App for Fake {
    fn state(&self) -> Value {
        json!({ "says": *self.says.lock() })
    }

    async fn respond(&self, request: Request) -> Option<Reply> {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/state") => Some(Reply::json("200 OK", self.state())),
            ("POST", "/api/text") => {
                tokio::time::sleep(Duration::from_secs(2)).await;
                *self.says.lock() = "ran".into();
                Some(Reply::json("200 OK", json!({})))
            }
            ("POST", "/api/voice") => Some(Reply::json("200 OK", json!({ "query": request.query, "bytes": request.body.len() }))),
            _ => None,
        }
    }
}

struct Mac {
    app: Fake,
    access: Arc<Access>,
    config: Arc<RwLock<AppConfig>>,
    network: Arc<Mutex<Option<Network>>>,
    dir: PathBuf,
    port: u16,
    wifi: u16,
    _task: JoinSet<()>,
}

fn port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(18_800);
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(port < 19_000, "no free test port");
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() { return port; }
    }
}

fn home(id: &str) -> Network {
    Network { id: id.into(), address: [127, 0, 0, 1].into() }
}

impl Mac {
    /// With a stand-in for the `tailscale` command that keeps its answers in files.
    fn new(mode: PhoneMode) -> Self {
        static FOLDERS: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("buadive-phone-{}-{}", std::process::id(), FOLDERS.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (port, wifi) = (port(), port());
        std::fs::write(dir.join("status"), json!({
            "BackendState": "Running", "CertDomains": ["mac.example.ts.net"],
            "Self": { "UserID": 7, "DNSName": "Mac.example.ts.net." }, "User": { "7": { "LoginName": LOGIN } },
        }).to_string()).unwrap();
        std::fs::write(dir.join("serve"), "{}").unwrap();
        std::fs::write(dir.join("served"), served(HOST, port).to_string()).unwrap();
        let program = dir.join("tailscale");
        std::fs::write(&program, "#!/bin/sh\n[ \"$TAILSCALE_BE_CLI\" = true ] || exit 1\ncd \"$(dirname \"$0\")\"\ncase \"$*\" in\n'status --json') cat status;;\n\
            'serve status --json') cat serve;;\n*' off') echo \"$*\" >> calls; echo '{}' > serve;;\n*) echo \"$*\" >> calls; [ -f broken ] && exit 1; cp served serve;;\nesac\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = AppConfig { phone_page: true, phone_mode: mode, phone_wifi_network: Some("home".into()), ..Default::default() };
        let mut mac = Self {
            app: Fake::default(), access: Arc::new(Access::load(&dir)), config: Arc::new(RwLock::new(config)),
            network: Arc::new(Mutex::new(Some(home("home")))), dir, port, wifi, _task: JoinSet::new(),
        };
        mac.start(SocketAddr::from(([127, 0, 0, 1], 18_999)));
        mac
    }

    fn start(&mut self, screen_sharing: SocketAddr) {
        self._task = JoinSet::new();
        let network = Arc::clone(&self.network);
        self._task.spawn(supervise(self.app.clone(), Arc::clone(&self.config), Arc::clone(&self.access), Machine {
            dir: self.dir.clone(), tailscale: vec![self.dir.join("tailscale")], tailscale_port: self.port, wifi_port: self.wifi,
            screen_sharing, network: Arc::new(move || network.lock().clone()), published: Mutex::new(None),
        }));
    }

    async fn until(&self, what: impl Fn(&Status) -> bool) -> Status {
        for _ in 0..100 {
            let status = self.access.status();
            if what(&status) { return status; }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("still {:?}", self.access.status());
    }

    async fn code(&self) -> String {
        self.until(|s| s.code.is_some()).await.code.unwrap().url.split_once("/#pair=").unwrap().1.to_owned()
    }

    async fn connect(&self) -> TcpStream {
        TcpStream::connect(("127.0.0.1", self.port)).await.unwrap()
    }

    async fn call(&self, method: &str, path: &str, cookie: &str, body: &[u8]) -> Got {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: {LOGIN}\r\nX-Dive: 1\r\n\
            Cookie: other=1; dive={cookie}\r\nContent-Length: {}\r\n\r\n", body.len());
        send(self.connect().await, &[raw.as_bytes(), body].concat()).await
    }

    async fn ask(&self, code: &str, name: &str) -> Got {
        self.call("POST", "/api/pair", "", json!({ "code": code, "name": name }).to_string().as_bytes()).await
    }

    /// The new phone's cookie.
    async fn pair(&self, name: &str) -> String {
        let asked = self.ask(&self.code().await, name).await.json();
        let id = asked["id"].as_str().unwrap();
        self.access.answer(id, true);
        self.call("GET", &format!("/api/pair/{id}"), "", b"").await.cookie()
    }

    async fn socket(&self, path: &str, cookie: &str) -> WebSocketStream<TcpStream> {
        tokio_tungstenite::client_async(upgrade(path, HOST, cookie), self.connect().await).await.unwrap().0
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn served(host: &str, port: u16) -> Value {
    json!({ "TCP": { "8443": { "HTTPS": true } }, "Web": { host: { "Handlers": { "/": { "Proxy": format!("http://127.0.0.1:{port}") } } } } })
}

fn upgrade(path: &str, host: &str, cookie: &str) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut request = format!("ws://{host}{path}").into_client_request().unwrap();
    for (name, value) in [("Origin", format!("https://{host}")), ("Cookie", format!("dive={cookie}")), ("Tailscale-User-Login", LOGIN.into())] {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    request
}

#[derive(Debug)]
struct Got {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn cookie(&self) -> String {
        let cookie = self.head.split_once("Set-Cookie: dive=").expect("no cookie").1.lines().next().unwrap();
        assert!(cookie.ends_with("; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=31536000"), "{cookie}");
        cookie.split_once(';').unwrap().0.to_owned()
    }
}

async fn send(mut stream: impl AsyncRead + AsyncWrite + Unpin, raw: &[u8]) -> Got {
    let _ = stream.write_all(raw).await;
    let mut all = Vec::new();
    let _ = stream.read_to_end(&mut all).await;
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").expect("no answer");
    let head = String::from_utf8(all[..end].to_vec()).unwrap();
    Got { status: head[9..12].parse().unwrap(), head, body: all[end + 4..].to_vec() }
}

#[tokio::test]
async fn a_phone_is_let_in_once_and_can_be_removed() {
    let mut mac = Mac::new(PhoneMode::Tailscale);
    let code = mac.code().await;
    assert_eq!(mac.call("GET", "/api/state", "", b"").await.json()["reason"], "unpaired");
    let asked = mac.ask(&code, "One\u{202e}Plus  <b>12</b>").await;
    assert_eq!(asked.status, 200);
    let (asked, status) = (asked.json(), mac.access.status());
    let asking = status.asking.unwrap();
    assert_eq!((asked["state"].as_str(), asked["number"].as_u64()), (Some("waiting"), Some(asking.number.into())));
    assert!((10..100).contains(&asking.number));
    assert_eq!(asking.name, "OnePlus b12b");
    assert_eq!(status.code, None, "one question at a time");
    let used = mac.ask(&code, "Other").await;
    assert_eq!((used.status, used.json()["reason"].as_str()), (410, Some("expired")), "a code works once");

    let poll = format!("/api/pair/{}", asked["id"].as_str().unwrap());
    assert_eq!(mac.call("GET", &poll, "", b"").await.json()["state"], "waiting");
    mac.access.answer(&asking.id, true);
    let allowed = mac.call("GET", &poll, "", b"").await;
    assert_eq!(allowed.json()["state"], "allowed");
    let cookie = allowed.cookie();
    assert_eq!(mac.call("GET", &poll, "", b"").await.json()["state"], "expired", "allowed is answered once");
    assert_eq!(mac.call("GET", "/api/state", &cookie, b"").await.status, 200);
    assert_eq!(mac.call("GET", "/api/state", &cookie[1..], b"").await.status, 401);

    let file = mac.dir.join("phones.json");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(&cookie));

    mac.access = Arc::new(Access::load(&mac.dir));
    mac.start(SocketAddr::from(([127, 0, 0, 1], 1)));
    mac.code().await;
    assert_eq!(mac.call("GET", "/api/state", &cookie, b"").await.status, 200, "still paired after a restart");
    let phone = mac.access.status().devices.remove(0);
    assert!(phone.last_used.unwrap() >= phone.added);
    mac.access.remove(&phone.id);
    let gone = mac.call("GET", "/api/state", &cookie, b"").await;
    assert_eq!((gone.status, gone.json()["reason"].as_str()), (401, Some("removed")));
    let book = Access::load(&mac.dir);
    assert!(book.status().devices.is_empty());

    let asked = mac.ask(&mac.code().await, "").await.json();
    let id = asked["id"].as_str().unwrap();
    assert_eq!(mac.access.status().asking.unwrap().name, "Phone");
    mac.access.answer(id, false);
    mac.access.answer(id, true);
    assert_eq!(mac.call("GET", &format!("/api/pair/{id}"), "", b"").await.json()["state"], "denied");
}

#[tokio::test]
async fn only_one_of_many_phones_gets_a_code() {
    let mac = Arc::new(Mac::new(PhoneMode::Tailscale));
    let code = mac.code().await;
    let mut asks = JoinSet::new();
    for n in 0..9 {
        let (mac, code) = (Arc::clone(&mac), code.clone());
        asks.spawn(async move { mac.ask(&code, &format!("Phone {n}")).await.status });
    }
    let mut got = asks.join_all().await;
    got.sort();
    assert_eq!(got, [200, 410, 410, 410, 410, 410, 410, 410, 410]);

    let id = mac.access.status().asking.unwrap().id;
    mac.access.answer(&id, true);
    let mut polls = JoinSet::new();
    for _ in 0..10 {
        let (mac, id) = (Arc::clone(&mac), id.clone());
        polls.spawn(async move { mac.call("GET", &format!("/api/pair/{id}"), "", b"").await.head.contains("Set-Cookie") });
    }
    assert_eq!(polls.join_all().await.into_iter().filter(|got| *got).count(), 1);
    assert_eq!(mac.access.status().devices.len(), 1);
}

#[tokio::test]
async fn codes_run_out_and_guessing_is_stopped() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let code = mac.code().await;
    mac.access.age(Duration::from_secs(5 * 60));
    assert_eq!(mac.ask(&code, "Late").await.status, 410);
    let code = mac.code().await;
    mac.access.look_away();
    assert_eq!(mac.ask(&code, "Window closed").await.status, 410);
    let next = mac.code().await;
    assert_ne!(next, code, "a code isn't shown again after the window was closed");

    let asked = mac.ask(&next, "Slow").await.json();
    mac.access.age(Duration::from_secs(2 * 60));
    mac.access.answer(asked["id"].as_str().unwrap(), true);
    assert_eq!(mac.call("GET", &format!("/api/pair/{}", asked["id"].as_str().unwrap()), "", b"").await.json()["state"], "expired");
    assert_eq!(mac.access.status().asking, None);

    for _ in 0..10 { assert_eq!(mac.ask("guess", "Thief").await.status, 410); }
    let code = mac.code().await;
    assert_eq!(mac.ask(&code, "Thief").await.status, 429, "even with the right code");
    mac.access.age(Duration::from_secs(60));
    assert_eq!(mac.ask(&code, "Owner").await.status, 200);
    for junk in ["", "[]", "{\"code\":7}", "nonsense"] {
        assert!([400, 410].contains(&mac.call("POST", "/api/pair", "", junk.as_bytes()).await.status), "{junk}");
    }
}

#[tokio::test]
async fn an_app_joins_its_phone_and_leaves_with_it() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let browser = mac.pair("OnePlus").await;
    let url = mac.call("POST", "/api/handoff", &browser, b"").await.json()["url"].as_str().unwrap().to_owned();
    let code = url.strip_prefix("buadive://open?base=https%3A%2F%2Fmac.example.ts.net%3A8443&code=").unwrap();
    let joined = mac.ask(code, "App").await;
    assert_eq!(joined.json()["state"], "allowed");
    let app = joined.cookie();
    assert_eq!(mac.ask(code, "App").await.status, 410);
    assert_eq!(mac.call("GET", "/api/phone", &app, b"").await.json()["name"], "OnePlus");
    assert_eq!(mac.access.status().devices.len(), 1);

    let url = mac.call("POST", "/api/handoff", &browser, b"").await.json()["url"].as_str().unwrap().to_owned();
    mac.access.age(Duration::from_secs(10 * 60));
    assert_eq!(mac.ask(url.rsplit('=').next().unwrap(), "App").await.status, 410);

    let left = mac.call("POST", "/api/disconnect", &browser, b"").await;
    assert!(left.head.contains("Set-Cookie: dive=; ") && left.head.contains("Max-Age=0"));
    assert_eq!(mac.call("GET", "/api/state", &browser, b"").await.json()["reason"], "unpaired");
    assert_eq!(mac.call("GET", "/api/state", &app, b"").await.json()["reason"], "removed");
}

#[tokio::test]
async fn a_removed_phone_cannot_finish_what_it_started() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let head = |cookie: &str, path: &str| format!("POST {path} HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: {LOGIN}\r\nX-Dive: 1\r\n\
        Cookie: dive={cookie}\r\nContent-Length: 4\r\n\r\n");
    for (path, before, after) in [("/api/voice", "ab", "cd"), ("/api/text", "abcd", "")] {
        let cookie = mac.pair("Stolen").await;
        let mut stream = mac.connect().await;
        stream.write_all(format!("{}{before}", head(&cookie, path)).as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        mac.access.remove(&mac.access.status().devices[0].id);
        let got = send(stream, after.as_bytes()).await;
        assert_eq!((got.status, got.json()["reason"].as_str()), (401, Some("removed")), "{path}");
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(*mac.app.says.lock(), "");
}

#[tokio::test]
async fn a_removed_phone_stays_out_when_the_disk_is_full() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("Stolen").await;
    std::fs::create_dir_all(mac.dir.join("phones.part/in the way")).unwrap();
    mac.access.remove(&mac.access.status().devices[0].id);
    let restarted = Access::load(&mac.dir);
    assert!(restarted.visitor(Some(&format!("dive={cookie}"))).is_err());
}

#[tokio::test]
async fn codes_and_questions_run_out_while_the_mac_sleeps() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("OnePlus").await;
    let url = mac.call("POST", "/api/handoff", &cookie, b"").await.json()["url"].as_str().unwrap().to_owned();
    let code = mac.code().await;
    mac.access.sleep(Duration::from_secs(10 * 60));
    assert_eq!(mac.ask(&code, "Late").await.status, 410);
    assert_eq!(mac.ask(url.rsplit('=').next().unwrap(), "Late").await.status, 410);
    mac.ask(&mac.code().await, "Late").await;
    assert!(mac.access.status().asking.is_some());
    mac.access.sleep(Duration::from_secs(2 * 60));
    assert_eq!(mac.access.status().asking, None);
}

#[tokio::test]
async fn an_answer_in_the_last_second_still_reaches_the_phone() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let id = mac.ask(&mac.code().await, "OnePlus").await.json()["id"].as_str().unwrap().to_owned();
    mac.access.age(Duration::from_secs(119));
    mac.access.answer(&id, true);
    mac.access.age(Duration::from_secs(5));
    assert_eq!(mac.call("GET", &format!("/api/pair/{id}"), "", b"").await.json()["state"], "allowed");
}

#[tokio::test]
async fn phones_get_in_soon_after_tailscale_comes_back() {
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac._task = JoinSet::new();
    let running = std::fs::read(mac.dir.join("status")).unwrap();
    std::fs::write(mac.dir.join("status"), json!({ "BackendState": "Starting" }).to_string()).unwrap();
    mac.start(SocketAddr::from(([127, 0, 0, 1], 1)));
    mac.until(|s| s.problem == Some(Problem::TailscaleOff)).await;
    mac.access.look_away();
    std::fs::write(mac.dir.join("status"), running).unwrap();
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(TcpStream::connect(("127.0.0.1", mac.port)).await.is_ok());
}

#[tokio::test]
async fn one_slow_answer_from_tailscale_disconnects_nobody() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("First").await;
    let mut events = mac.socket("/api/events", &cookie).await;
    assert!(events.next().await.unwrap().unwrap().is_text());
    let asked = mac.ask(&mac.code().await, "Second").await.json();
    let (program, slow) = (mac.dir.join("tailscale"), mac.dir.join("slow"));
    let script = std::fs::read_to_string(&program).unwrap();
    std::fs::write(&slow, "").unwrap();
    std::fs::write(&program, script.replace("case ", "[ -f slow ] && rm slow && exec sleep 9\ncase ")).unwrap();
    while slow.exists() {
        mac.access.status();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(timeout(Duration::from_secs(10), events.next()).await.is_err(), "the page stays connected");
    assert_eq!(mac.access.status().asking.unwrap().id, asked["id"].as_str().unwrap());
}

#[tokio::test]
async fn only_the_owner_gets_in_and_only_the_page_can_send() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("OnePlus").await;
    let (host, login, x) = (format!("Host: {HOST}\r\n"), format!("Tailscale-User-Login: {LOGIN}\r\n"), "X-Dive: 1\r\n");
    let origin = |o: &str| format!("Origin: {o}\r\n");
    let own = origin(&format!("https://{HOST}"));
    let socket = "Upgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    for (path, headers, status) in [
        ("GET /api/state", format!("{host}{login}"), 200),
        ("GET /api/state", format!("{}{}", host.to_uppercase(), login.to_uppercase()), 200),
        ("GET /api/state", format!("Host: evil.example\r\n{login}"), 403),
        ("GET /api/state", format!("Host: 127.0.0.1:{}\r\n{login}", mac.port), 403),
        ("GET /", format!("Host: localhost:{}\r\n{login}", mac.port), 403),
        ("GET /", login.clone(), 403),
        ("GET /", host.clone(), 403),
        ("GET /", format!("{host}Tailscale-User-Login: other@example.com\r\n"), 403),
        ("GET /", format!("{host}Tailscale-User-Login: {LOGIN}.evil.com\r\n"), 403),
        ("GET /", format!("{host}{login}Tailscale-User-Login: other@example.com\r\n"), 400),
        ("GET /", format!("{host}{login}Tailscale-User-Login : other@example.com\r\n"), 400),
        ("GET /", format!("{host}{login}"), 200),
        ("POST /api/voice", format!("{host}{login}"), 403),
        ("POST /api/voice", format!("{host}{login}X-Dive: 0\r\n"), 403),
        ("POST /api/voice", format!("{host}{login}{x}"), 200),
        ("POST /api/voice", format!("{host}{login}{x}{own}"), 200),
        ("POST /api/voice", format!("{host}{login}{x}{}", origin("https://evil.example")), 403),
        ("POST /api/voice", format!("{host}{login}{x}{}", origin("null")), 403),
        ("POST /api/voice", format!("{host}{login}{x}Transfer-Encoding: chunked\r\n"), 411),
        ("DELETE /api/state", format!("{host}{login}"), 403),
        ("GET /api/nothing", format!("{host}{login}"), 404),
        ("GET /app.apk", format!("{host}{login}"), 404),
        ("GET /api/events", format!("{host}{login}{own}"), 426),
        ("GET /api/events", format!("{host}{login}{socket}"), 403),
        ("GET /api/events", format!("{host}{login}{socket}{}", origin("https://evil.example")), 403),
        ("GET /api/events", format!("{host}{login}{socket}{}", origin(&format!("http://{HOST}"))), 403),
        ("GET /api/vnc", format!("{host}{login}{socket}{own}"), 101),
    ] {
        let raw = format!("{path} HTTP/1.1\r\n{headers}Cookie: dive={cookie}\r\n\r\n");
        assert_eq!(send(mac.connect().await, raw.as_bytes()).await.status, status, "{raw}");
    }
    for path in ["/api/state", "/api/events", "/api/vnc", "/api/phone", "/app.apk", "/api/nothing", "/favicon.ico"] {
        let raw = format!("GET {path} HTTP/1.1\r\n{host}{login}{socket}{own}\r\n");
        assert_eq!(send(mac.connect().await, raw.as_bytes()).await.status, 401, "{path}");
    }
}

#[tokio::test]
async fn the_interface_is_never_stale() {
    let mac = Mac::new(PhoneMode::Tailscale);
    mac.code().await;
    let page = mac.call("GET", "/", "", b"").await;
    assert_eq!(page.status, 200);
    assert!(page.head.contains("text/html") && page.head.contains("Cache-Control: no-cache") && page.head.contains("script-src 'self';"));
    let etag = page.head.split_once("ETag: ").unwrap().1.lines().next().unwrap();
    for (tag, status) in [(etag.to_owned(), 304), (format!("\"old\", W/{etag}"), 304), ("\"old\"".into(), 200)] {
        let raw = format!("GET / HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: {LOGIN}\r\nIf-None-Match: {tag}\r\n\r\n");
        let got = send(mac.connect().await, raw.as_bytes()).await;
        assert_eq!((got.status, got.body.is_empty()), (status, status == 304));
    }
    assert_eq!(mac.call("GET", "/assets/index.html?v=1", "", b"").await.body, page.body);
    for path in ["/assets/", "/assets/nothing.js", "/assets/../actions.rs", "/assets//etc/passwd", "/assets/%2e%2e/actions.rs"] {
        assert_eq!(mac.call("GET", path, "", b"").await.status, 404, "{path}");
    }
}

#[tokio::test]
async fn long_slow_and_cut_off_requests_are_refused() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("OnePlus").await;
    let voice = mac.call("POST", "/api/voice?id=a1", &cookie, &vec![0; MAX_BODY]).await;
    assert_eq!(voice.json(), json!({ "query": "id=a1", "bytes": MAX_BODY }));
    let long = mac.call("POST", "/api/voice", &cookie, &vec![0; MAX_BODY + 1]).await;
    assert_eq!((long.status, long.json()["error"].as_str()), (413, Some("That is too long to send.")));
    assert_eq!(mac.call("POST", "/api/pair", "", &vec![b' '; MAX_STRANGER_BODY + 1]).await.status, 413);
    assert_eq!(mac.call("POST", "/api/voice", "", &vec![0; MAX_BODY]).await.status, 401);

    let head = format!("POST /api/voice HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: {LOGIN}\r\nX-Dive: 1\r\nCookie: dive={cookie}\r\n");
    for (raw, status) in [
        (format!("{head}Content-Length: -1\r\n\r\n"), 400),
        (format!("{head}Content-Length: 99999999999999999999999\r\n\r\n"), 400),
        (format!("{head}{}", "X".repeat(MAX_HEAD * 2)), 431),
        ("nonsense\r\n\r\n".into(), 400),
    ] {
        assert_eq!(send(mac.connect().await, raw.as_bytes()).await.status, status);
    }
    let mut cut = mac.connect().await;
    cut.write_all(format!("{head}Content-Length: 10\r\n\r\nabc").as_bytes()).await.unwrap();
    cut.shutdown().await.unwrap();
    assert_eq!(send(cut, b"").await.status, 400);

    let started = Instant::now();
    let mut slow = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        let mut stream = mac.connect().await;
        stream.write_all(b"GET / HT").await.unwrap();
        slow.push(stream);
    }
    assert_eq!(mac.call("GET", "/api/state", &cookie, b"").await.status, 200, "others wait until the slow ones are dropped");
    assert!((9..16).contains(&started.elapsed().as_secs()), "{:?}", started.elapsed());
    assert_eq!(send(slow.remove(0), b"").await.status, 408);
}

#[tokio::test]
async fn events_follow_the_state_and_end_with_the_phone() {
    let mac = Mac::new(PhoneMode::Tailscale);
    *mac.app.says.lock() = "one".into();
    let (first, second) = (mac.pair("First").await, mac.pair("Second").await);
    let (mut a, mut b) = (mac.socket("/api/events", &first).await, mac.socket("/api/events", &second).await);
    for text in ["one", "two"] {
        *mac.app.says.lock() = text.into();
        for socket in [&mut a, &mut b] {
            let state = timeout(Duration::from_secs(1), socket.next()).await.unwrap().unwrap().unwrap();
            assert_eq!(state.into_text().unwrap(), json!({ "says": text }).to_string());
        }
    }
    let id = mac.access.status().devices.iter().find(|d| d.name == "First").unwrap().id.clone();
    mac.access.remove(&id);
    let end = timeout(Duration::from_secs(2), a.next()).await.unwrap();
    assert!(matches!(end, Some(Ok(Message::Close(_)))), "{end:?}");
    assert!(timeout(Duration::from_millis(600), b.next()).await.is_err(), "the other phone stays");
    let ping = timeout(Duration::from_secs(22), b.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(ping.into_text().unwrap(), "{\"ping\":1}");
    assert!(matches!(b.next().await, Some(Ok(Message::Ping(_)))));

    mac.config.write().phone_page = false;
    let end = timeout(Duration::from_secs(2), b.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(Message::Text(_)))), "{end:?}");
    mac.until(|s| s.code.is_none() && s.devices.len() == 1).await;
    assert!(TcpStream::connect(("127.0.0.1", mac.port)).await.is_err());
}

#[tokio::test]
async fn the_live_screen_says_when_screen_sharing_is_off() {
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac.start(([127, 0, 0, 1], port()).into());
    let cookie = mac.pair("OnePlus").await;
    let mut phone = mac.socket("/api/vnc", &cookie).await;
    match phone.next().await.unwrap().unwrap() {
        Message::Close(Some(why)) => assert_eq!(u16::from(why.code), 4001),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_live_screen_passes_through_unchanged() {
    let screen = TcpListener::bind(("127.0.0.1", port())).await.unwrap();
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac.start(screen.local_addr().unwrap());
    let cookie = mac.pair("OnePlus").await;
    let mut phone = mac.socket("/api/vnc", &cookie).await;
    let (mut sharing, _) = screen.accept().await.unwrap();
    let sent: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    let picture = sent.clone();
    let writer = tokio::spawn(async move {
        sharing.write_all(&picture).await.unwrap();
        let mut typed = [0; 5];
        sharing.read_exact(&mut typed).await.unwrap();
        (typed, sharing)
    });
    let mut got = Vec::new();
    while got.len() < sent.len() {
        match phone.next().await.unwrap().unwrap() {
            Message::Binary(part) => got.extend_from_slice(&part),
            Message::Ping(_) => {}
            other => panic!("{other:?}"),
        }
    }
    assert!(got == sent);
    phone.send(Message::binary(b"hello".to_vec())).await.unwrap();
    let (typed, mut sharing) = writer.await.unwrap();
    assert_eq!(&typed, b"hello");
    mac.access.remove(&mac.access.status().devices[0].id);
    let mut rest = Vec::new();
    timeout(Duration::from_secs(2), sharing.read_to_end(&mut rest)).await.unwrap().unwrap();
}

#[tokio::test]
async fn wifi_uses_its_own_certificate_on_the_agreed_network_only() {
    let mac = Mac::new(PhoneMode::Wifi);
    let status = mac.until(|s| s.code.is_some()).await;
    let host = format!("127.0.0.1:{}", mac.wifi);
    let code = status.code.unwrap().url.strip_prefix(&format!("https://{host}/#pair=")).unwrap().to_owned();
    let pem = mac.dir.join("phone-certificates/127.0.0.1.pem");
    assert_eq!(std::fs::metadata(&pem).unwrap().permissions().mode() & 0o777, 0o600);

    let curl = |args: &[&str]| {
        let mut command = tokio::process::Command::new("/usr/bin/curl");
        command.args(["-sS", "-m", "10", "--cacert"]).arg(&pem).args(args);
        async move {
            let output = command.output().await.unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap()
        }
    };
    let url = |path: &str| format!("https://{host}{path}");
    assert!(curl(&[&url("/")]).await.contains("BUA Dive"));
    assert_eq!(curl(&["-o", "/dev/null", "-w", "%{http_code}", &url("/api/state")]).await, "401");
    let body = json!({ "code": code, "name": "Pixel" }).to_string();
    let asked: Value = serde_json::from_str(&curl(&["-H", "X-Dive: 1", "-d", &body, &url("/api/pair")]).await).unwrap();
    let id = asked["id"].as_str().unwrap();
    mac.access.answer(id, true);
    let jar = mac.dir.join("jar");
    let jar = jar.to_str().unwrap();
    assert!(curl(&["-c", jar, &url(&format!("/api/pair/{id}"))]).await.contains("allowed"));
    let phone: Value = serde_json::from_str(&curl(&["-b", jar, &url("/api/phone")]).await).unwrap();
    let certificate = CertificateDer::from_pem_file(&pem).unwrap();
    let pin = pair::hex(&<sha2::Sha256 as sha2::Digest>::digest(&certificate));
    assert_eq!((&phone["name"], &phone["mode"], &phone["pin"]), (&json!("Pixel"), &json!("wifi"), &json!(pin)));
    let handoff = curl(&["-b", jar, "-H", "X-Dive: 1", "-X", "POST", &url("/api/handoff")]).await;
    assert!(handoff.contains(&format!("&pin={pin}")));

    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.add(certificate).unwrap();
    #[expect(deprecated, reason = "the server uses it too")]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let trust = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let stream = TcpStream::connect(&host).await.unwrap();
    let stream = tokio_rustls::TlsConnector::from(Arc::new(trust)).connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    let cookie = std::fs::read_to_string(jar).unwrap().split_whitespace().last().unwrap().to_owned();
    let (mut events, _) = tokio_tungstenite::client_async(upgrade("/api/events", &host, &cookie), stream).await.unwrap();
    assert!(events.next().await.unwrap().unwrap().is_text());

    let mut hold = Vec::new();
    for _ in 0..40 { hold.push(TcpStream::connect(&host).await.unwrap()); }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut dropped = 0;
    for stream in &hold {
        let mut byte = [0];
        if matches!(timeout(Duration::from_millis(20), stream.readable()).await, Ok(Ok(()))) && stream.try_read(&mut byte).is_ok_and(|n| n == 0) { dropped += 1; }
    }
    assert_eq!(dropped, 40 - (MAX_CONNECTIONS_EACH - 1), "the open events count too");
    drop(hold);

    *mac.network.lock() = Some(home("café"));
    mac.until(|s| s.problem == Some(Problem::OtherNetwork) && s.code.is_none()).await;
    let end = timeout(Duration::from_secs(2), events.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(Message::Text(_)))));
    assert!(TcpStream::connect(&host).await.is_err());
    *mac.network.lock() = None;
    mac.until(|s| s.problem == Some(Problem::NoNetwork)).await;
    *mac.network.lock() = Some(home("home"));
    mac.until(|s| s.code.is_some()).await;
    assert!(curl(&["-b", jar, &url("/api/phone")]).await.contains(&pin), "the certificate stays the same");

    mac.config.write().phone_wifi_network = None;
    mac.until(|s| s.problem == Some(Problem::WifiNotAgreed)).await;
    mac.config.write().phone_mode = PhoneMode::Tailscale;
    let status = mac.until(|s| s.code.is_some()).await;
    assert!(status.code.unwrap().url.starts_with(&format!("https://{HOST}/#pair=")));
    assert!(TcpStream::connect(&host).await.is_err(), "one mode at a time");
    assert_eq!(mac.call("GET", "/api/phone", &cookie, b"").await.json()["pin"], Value::Null);
}

#[tokio::test]
async fn phones_never_reach_another_program_on_dives_port() {
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac.code().await;
    let added = format!("serve --bg --https=8443 http://127.0.0.1:{}\n", mac.port);
    let removed = "serve --https=8443 off\n";
    mac.config.write().phone_page = false;
    for _ in 0..50 {
        if mac.calls() != added { break; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(mac.calls(), format!("{added}{removed}"));

    let taken = TcpListener::bind(("127.0.0.1", mac.port)).await.unwrap();
    mac.config.write().phone_page = true;
    mac.until(|s| matches!(s.problem, Some(Problem::Failed(_)))).await;
    assert_eq!(mac.calls(), format!("{added}{removed}"), "nothing is shared while the port is taken");

    // An entry left from a crash, with the port taken meanwhile.
    std::fs::write(mac.dir.join("serve"), served(HOST, mac.port).to_string()).unwrap();
    mac._task = JoinSet::new();
    mac.access.offline(None);
    mac.start(SocketAddr::from(([127, 0, 0, 1], 1)));
    mac.until(|s| matches!(s.problem, Some(Problem::Failed(_)))).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(mac.calls(), format!("{added}{removed}{removed}"));
    drop(taken);
    mac.code().await;
}

#[tokio::test]
async fn tailscale_is_only_changed_when_dives_entry_is_missing() {
    let mut mac = Mac::new(PhoneMode::Tailscale);
    let restart = |mac: &mut Mac| {
        mac._task = JoinSet::new();
        mac.access.offline(None);
        mac.start(SocketAddr::from(([127, 0, 0, 1], 1)));
    };
    let failed = |s: &Status| matches!(s.problem, Some(Problem::Failed(_)));
    mac.code().await;
    let call = format!("serve --bg --https=8443 http://127.0.0.1:{}\n", mac.port);
    assert_eq!(mac.calls(), call);
    restart(&mut mac);
    mac.code().await;
    assert_eq!(mac.calls(), call, "the entry is there already");

    let other = served(HOST, 3000).to_string();
    std::fs::write(mac.dir.join("serve"), &other).unwrap();
    restart(&mut mac);
    mac.until(failed).await;
    std::fs::write(mac.dir.join("serve"), json!({ "TCP": { "8443": { "TCPForward": "127.0.0.1:22" } } }).to_string()).unwrap();
    restart(&mut mac);
    mac.until(failed).await;
    assert_eq!(mac.calls(), call, "someone else's entry is left alone");

    std::fs::write(mac.dir.join("serve"), served("old-name.example.ts.net:8443", mac.port).to_string()).unwrap();
    restart(&mut mac);
    mac.code().await;
    assert_eq!(mac.calls(), call.repeat(2));

    std::fs::write(mac.dir.join("serve"), "{}").unwrap();
    std::fs::write(mac.dir.join("broken"), "").unwrap();
    restart(&mut mac);
    mac.until(failed).await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    mac.access.status();
    assert_eq!(mac.calls(), call.repeat(3), "a failing command isn't repeated at once");

    std::fs::write(mac.dir.join("status"), json!({ "BackendState": "Stopped" }).to_string()).unwrap();
    restart(&mut mac);
    mac.until(|s| s.problem == Some(Problem::TailscaleOff)).await;
    std::fs::remove_file(mac.dir.join("tailscale")).unwrap();
    restart(&mut mac);
    mac.until(|s| s.problem == Some(Problem::NoTailscale)).await;
}
