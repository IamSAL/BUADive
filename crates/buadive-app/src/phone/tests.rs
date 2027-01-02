//! Everything here goes through real sockets, on ports and folders of its own.
use super::net::Network;
use super::setup::{Problem, Status};
use super::*;
use buadive_core::PhoneMode;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

const LOGIN: &str = "me@example.com";
const HOST: &str = "mac.example.ts.net:8443";
/// Another computer of the same tailnet, whose page the phone has open.
const HOME: &str = "https://mini.example.ts.net:8443";
const OFFICE: &str = "https://office.example.ts.net:8443";

#[derive(Clone, Default)]
struct Fake {
    says: Arc<Mutex<String>>,
    mac: fast::FakeMac,
    ears: talk::FakeEars,
    offs: Arc<AtomicUsize>,
}

/// What other computers answer to `/api/hello`, after so many milliseconds.
type Hellos = Arc<Mutex<HashMap<String, (u64, Value)>>>;

impl App for Fake {
    fn state(&self) -> Value {
        json!({ "says": *self.says.lock() })
    }

    async fn respond(&self, request: Request, _: &str) -> Option<Reply> {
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

    fn mac(&self) -> Arc<dyn control::Mac> {
        Arc::new(self.mac.clone())
    }

    fn ears(&self) -> Arc<dyn super::live::Ears> {
        Arc::new(self.ears.clone())
    }

    fn off(&self) {
        self.offs.fetch_add(1, Ordering::SeqCst);
    }
}

/// What the stand-in for Tailscale is called, and what it does. The files next to it are its memory:
/// `slow` makes it hang once, and `broken` makes it fail to share anything.
#[cfg(unix)]
const TAILSCALE: (&str, &str) = ("tailscale", r#"#!/bin/sh
[ "$TAILSCALE_BE_CLI" = true ] || exit 1
cd "$(dirname "$0")"
[ -f slow ] && rm slow && exec sleep 9
case "$*" in
'status --json') cat status;;
'serve status --json') cat serve;;
*' off') echo "$*" >> calls; echo '{}' > serve;;
*) echo "$*" >> calls; [ -f broken ] && exit 1; cp served serve;;
esac
"#);
#[cfg(windows)]
const TAILSCALE: (&str, &str) = ("tailscale.cmd", r#"@echo off
cd /d "%~dp0"
if exist slow (del slow & ping -n 10 127.0.0.1 >nul)
if "%~1"=="status" (type status & exit 0)
if "%~2"=="status" (type serve & exit 0)
if "%~3"=="off" (>>calls echo %~1 %~2 %~3& >serve echo {}& exit 0)
>>calls echo %~1 %~2 %~3 %~4
if exist broken exit 1
copy /y served serve >nul
"#);
const CURL: &str = if cfg!(windows) { r"C:\Windows\System32\curl.exe" } else { "/usr/bin/curl" };

/// On Windows the folder keeps other users out.
fn assert_private(_file: &std::path::Path) {
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(_file).unwrap().permissions()) & 0o777, 0o600);
}

struct Mac {
    app: Fake,
    access: Arc<Access>,
    config: Arc<RwLock<AppConfig>>,
    network: Arc<Mutex<Option<Network>>>,
    hellos: Hellos,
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
            "Peer": { "mini": { "UserID": 7, "DNSName": "mini.example.ts.net." }, "office": { "UserID": 7, "DNSName": "office.example.ts.net.", "Online": true } },
        }).to_string()).unwrap();
        std::fs::write(dir.join("serve"), "{}").unwrap();
        std::fs::write(dir.join("served"), served(HOST, port).to_string()).unwrap();
        let program = dir.join(TAILSCALE.0);
        std::fs::write(&program, TAILSCALE.1.replace('\n', if cfg!(windows) { "\r\n" } else { "\n" })).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let config = AppConfig { phone_page: true, phone_mode: mode, phone_wifi_network: Some("home".into()), ..Default::default() };
        let mut mac = Self {
            app: Fake::default(), access: Arc::new(Access::load(&dir)), config: Arc::new(RwLock::new(config)),
            network: Arc::new(Mutex::new(Some(home("home")))), hellos: Hellos::default(), dir, port, wifi, _task: JoinSet::new(),
        };
        mac.start(SocketAddr::from(([127, 0, 0, 1], 18_999)));
        mac
    }

    fn start(&mut self, screen_sharing: SocketAddr) {
        self.serve(Some(screen_sharing));
    }

    /// A PC has no Screen Sharing.
    fn serve(&mut self, screen_sharing: Option<SocketAddr>) {
        self._task = JoinSet::new();
        let (network, hellos) = (Arc::clone(&self.network), Arc::clone(&self.hellos));
        self._task.spawn(supervise(self.app.clone(), Arc::clone(&self.config), Arc::clone(&self.access), Machine {
            dir: self.dir.clone(), tailscale: vec![self.dir.join(TAILSCALE.0)], tailscale_port: self.port, wifi_port: self.wifi,
            screen_sharing, network: Arc::new(move || network.lock().clone()), published: Mutex::new(None),
            hello: Arc::new(move |base, _| {
                let known = hellos.lock().get(&base).cloned();
                Box::pin(async move {
                    let (wait, about) = known?;
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    Some(about)
                })
            }),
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

    /// As the page at `origin` would, without `X-Dive` for a GET and a preflight.
    async fn from(&self, origin: &str, method: &str, path: &str, cookie: &str, body: Value) -> Got {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let x = if method == "POST" { "X-Dive: 1\r\n" } else { "" };
        send(self.connect().await, format!("{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: {LOGIN}\r\n{x}\
            Origin: {origin}\r\nCookie: dive={cookie}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await
    }

    /// Lets the page at `origin` in, with the phone's cookie here if it has one.
    async fn join(&self, origin: &str, cookie: &str) -> String {
        let asked = self.from(origin, "POST", "/api/pair", cookie, json!({ "ask": true, "name": "Pixel" })).await.json();
        let id = asked["id"].as_str().unwrap();
        self.access.answer(id, true);
        self.from(origin, "GET", &format!("/api/pair/{id}"), cookie, Value::Null).await.cookie()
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
        std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default().replace("\r\n", "\n")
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

    /// Whether the page at `origin` may read this.
    fn open_to(&self, origin: &str) -> bool {
        let yes = self.head.contains(&format!("\r\nAccess-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true\r\nVary: Origin"));
        assert_eq!(yes, self.head.contains("Access-Control-Allow-Origin"), "{}", self.head);
        yes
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
    assert_private(&file);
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
async fn a_removed_phone_stays_out_although_its_file_was_in_use() {
    let mac = Mac::new(PhoneMode::Tailscale);
    mac.pair("Stolen").await;
    let known = || Access::load(&mac.dir).status().devices.len();
    // A backup that reads the file. Elsewhere only the folder can keep a file from being deleted.
    #[cfg(windows)]
    let reader = std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::OpenOptions::new().read(true), 1)
        .open(mac.dir.join("phones.json")).unwrap();
    #[cfg(unix)]
    let folder = |mode| std::fs::set_permissions(&mac.dir, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    #[cfg(unix)]
    folder(0o500);
    mac.access.remove(&mac.access.status().devices[0].id);
    assert_eq!(known(), 1, "the file was in use");
    #[cfg(windows)]
    drop(reader);
    #[cfg(unix)]
    folder(0o700);
    for _ in 0..50 {
        if known() == 0 { return; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the file still lets the phone in");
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
    let slow = mac.dir.join("slow");
    std::fs::write(&slow, "").unwrap();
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
        if cfg!(windows) && path == "GET /api/vnc" { continue; }
        let raw = format!("{path} HTTP/1.1\r\n{headers}Cookie: dive={cookie}\r\n\r\n");
        assert_eq!(send(mac.connect().await, raw.as_bytes()).await.status, status, "{raw}");
    }
    for path in ["/api/state", "/api/events", "/api/vnc", "/api/control", "/api/live", "/api/phone", "/app.apk", "/api/nothing", "/favicon.ico"] {
        let raw = format!("GET {path} HTTP/1.1\r\n{host}{login}{socket}{own}\r\n");
        assert_eq!(send(mac.connect().await, raw.as_bytes()).await.status, 401, "{path}");
    }
}

#[tokio::test]
async fn a_key_fetches_the_android_app_and_nothing_else() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("OnePlus").await;
    assert_eq!(mac.call("POST", "/api/app", "", b"").await.status, 401);
    let ask = async || mac.call("POST", "/api/app", &cookie, b"").await.json()["url"].as_str().unwrap().to_owned();
    let get = async |path: &str| mac.call("GET", path, "", b"").await.status;
    let url = ask().await;
    // This build has no app to give, which only someone who was let in learns.
    assert_eq!((get(&url).await, get(&url).await), (404, 404), "a browser may ask twice");
    let key = url.strip_prefix("/app.apk").unwrap();
    for path in ["/app.apk", "/app.apk?key=", "/app.apk?key=x", &format!("{url}x"), &format!("/api/state{key}"), &format!("/api/phone{key}")] {
        assert_eq!(get(path).await, 401, "{path}");
    }
    let newer = ask().await;
    assert_eq!((get(&url).await, get(&newer).await), (401, 404), "only the newest");
    mac.access.remove(&mac.access.status().devices[0].id);
    assert_eq!(get(&newer).await, 401, "removed");
}

#[tokio::test]
async fn the_interface_is_never_stale() {
    let mac = Mac::new(PhoneMode::Tailscale);
    mac.code().await;
    let page = mac.call("GET", "/", "", b"").await;
    assert_eq!(page.status, 200);
    assert!(page.head.contains("text/html") && page.head.contains("Cache-Control: no-cache") && page.head.contains("script-src 'self';"));
    assert!(page.head.contains("connect-src 'self' wss://mac.example.ts.net:8443 https://*.example.ts.net:8443 wss://*.example.ts.net:8443; "));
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
            assert_eq!(serde_json::from_str::<Value>(&state.into_text().unwrap()).unwrap(), json!({ "says": text, "control": false }));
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

    assert_eq!(mac.app.offs.load(Ordering::SeqCst), 0);
    mac.config.write().phone_page = false;
    let end = timeout(Duration::from_secs(2), b.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(Message::Text(_)))), "{end:?}");
    mac.until(|s| s.code.is_none() && s.devices.len() == 1).await;
    assert!(TcpStream::connect(("127.0.0.1", mac.port)).await.is_err());
    for _ in 0..100 {
        if mac.app.offs.load(Ordering::SeqCst) > 0 { return; }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("what phones still wanted is not dropped");
}

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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
    assert_private(&pem);

    let curl = |args: &[&str]| {
        let mut command = tokio::process::Command::new(CURL);
        command.args(["-sS", "-m", "10"]);
        // Windows' own check wants a certificate authority. Below, rustls checks the certificate on both.
        if cfg!(windows) { command.arg("-k"); } else { command.arg("--cacert").arg(&pem); }
        command.args(args);
        async move {
            let output = command.output().await.unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap()
        }
    };
    let url = |path: &str| format!("https://{host}{path}");
    assert!(curl(&[&url("/")]).await.contains("BUA Dive"));
    assert!(curl(&["-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-D", "-", &url("/")]).await.contains(&format!("connect-src 'self' wss://{host}; ")), "only itself");
    for args in [
        vec!["-X", "OPTIONS"], vec!["-H", "X-Dive: 1", "-d", r#"{"ask":true}"#],
    ] {
        for page in [HOME, "https://127.0.0.2:8443", "https://127.0.0.1:8443"] {
            let origin = format!("Origin: {page}");
            let got = curl(&[&args[..], &["-i", "-H", &origin, &url("/api/pair")]].concat()).await;
            assert!(got.starts_with("HTTP/1.1 403") && !got.contains("Access-Control"), "{got}");
        }
    }
    assert!(curl(&["-i", "-H", "X-Dive: 1", "-d", r#"{"ask":true}"#, &url("/api/pair")]).await.starts_with("HTTP/1.1 403"));
    assert_eq!(curl(&["-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{http_code}", &url("/api/hello")]).await, "401");
    assert_eq!(curl(&["-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{http_code}", &url("/api/state")]).await, "401");
    let body = json!({ "code": code, "name": "Pixel" }).to_string();
    let asked: Value = serde_json::from_str(&curl(&["-H", "X-Dive: 1", "-d", &body, &url("/api/pair")]).await).unwrap();
    let id = asked["id"].as_str().unwrap();
    mac.access.answer(id, true);
    let jar = mac.dir.join("jar");
    let jar = jar.to_str().unwrap();
    assert!(curl(&["-c", jar, &url(&format!("/api/pair/{id}"))]).await.contains("allowed"));
    let phone: Value = serde_json::from_str(&curl(&["-b", jar, &url("/api/phone")]).await).unwrap();
    assert_eq!(curl(&["-b", jar, &url("/api/computers")]).await, r#"{"computers":[]}"#);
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
    for _ in 0..MAX_CONNECTIONS_EACH + 16 { hold.push(TcpStream::connect(&host).await.unwrap()); }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut dropped = 0;
    for stream in &hold {
        let mut byte = [0];
        if matches!(timeout(Duration::from_millis(20), stream.readable()).await, Ok(Ok(()))) && stream.try_read(&mut byte).is_ok_and(|n| n == 0) { dropped += 1; }
    }
    assert_eq!(dropped, 17, "the open events count too");
    drop(hold);

    *mac.network.lock() = Some(home("café"));
    mac.until(|s| s.problem == Some(Problem::OtherNetwork) && s.code.is_none()).await;
    let end = timeout(Duration::from_secs(2), events.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(Message::Text(_)))));
    // Windows gives the port to Dive again only once every connection to it is closed.
    drop(events);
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

/// One that is refused keeps the live screen from opening.
#[test]
fn a_phone_may_load_every_script_of_the_page_at_once() {
    fn scripts(folder: &std::path::Path) -> usize {
        std::fs::read_dir(folder).unwrap().map(|file| file.unwrap().path())
            .map(|path| if path.is_dir() { scripts(&path) } else { path.extension().is_some_and(|e| e == "js").into() }).sum()
    }
    let all = scripts(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/phone/web"));
    assert!((20..MAX_CONNECTIONS_EACH - 10).contains(&all), "{all}");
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
async fn uninstalling_takes_every_phones_access_and_only_dives_tailscale_entry() {
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac._task = JoinSet::new();
    let machine = Machine {
        dir: mac.dir.clone(), tailscale: ["tailscale", "tailscale.cmd"].map(|name| mac.dir.join(name)).to_vec(),
        tailscale_port: mac.port, ..Machine::this()
    };
    let other = served(HOST, 3000).to_string();
    std::fs::write(mac.dir.join("serve"), &other).unwrap();
    std::fs::write(mac.dir.join("config.json"), "{}").unwrap();
    std::fs::write(mac.dir.join("phones.json"), "{}").unwrap();
    std::fs::create_dir_all(mac.dir.join("phone-certificates")).unwrap();
    std::fs::write(mac.dir.join("phone-certificates/127.0.0.1.pem"), "key").unwrap();
    forget_on(&machine).await;
    assert!(!mac.dir.join("phones.json").exists() && !mac.dir.join("phone-certificates").exists());
    assert!(mac.dir.join("config.json").exists(), "settings stay");
    assert_eq!(mac.calls(), "", "another program's entry stays");

    std::fs::write(mac.dir.join("serve"), served(HOST, mac.port).to_string()).unwrap();
    forget_on(&machine).await;
    assert_eq!(mac.calls(), "serve --https=8443 off\n");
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
    std::fs::remove_file(mac.dir.join(TAILSCALE.0)).unwrap();
    restart(&mut mac);
    mac.until(|s| s.problem == Some(Problem::NoTailscale)).await;
}

/// What Screen Sharing and a phone say while signing in. `answer` is the Mac's last word.
#[cfg(target_os = "macos")]
fn sign_in(version: &[u8], kinds: &[u8], kind: u8, answer: u32) -> Vec<(bool, Vec<u8>)> {
    const KEY: usize = 128;
    let (mac, phone) = (true, false);
    vec![
        (mac, b"RFB 003.889\n".to_vec()),
        (phone, version.to_vec()),
        (mac, [&[kinds.len() as u8], kinds].concat()),
        (phone, vec![kind]),
        (mac, [&[0, 2, 0, KEY as u8], &[0x5a; KEY][..], &[0x5b; KEY]].concat()),
        (phone, [&b"secret".repeat(22)[..128], &[0x5c; KEY]].concat()),
        (mac, answer.to_be_bytes().to_vec()),
    ]
}

/// macOS locks a Mac again when the connection that unlocked it closes.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_mac_unlocked_from_a_phone_stays_unlocked() {
    let screen = TcpListener::bind(("127.0.0.1", port())).await.unwrap();
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac.start(screen.local_addr().unwrap());
    let fake = mac.app.mac.clone();
    for (what, locked, accepted, unlocks, stays) in [
        ("was never locked", false, true, false, false),
        ("refused", true, false, true, false),
        ("still locked", true, true, false, false),
        ("locks again", true, true, true, true),
        ("phone removed", true, true, true, true),
        ("nobody uses it", true, true, true, true),
        ("macOS closes it", true, true, true, true),
        ("locks while the phone watches", false, true, true, true),
        ("a phone is still connected", true, true, true, true),
    ] {
        let cookie = mac.pair(what).await;
        fake.locked.store(locked, Ordering::SeqCst);
        let mut phone = mac.socket("/api/vnc", &cookie).await;
        let (mut sharing, _) = screen.accept().await.unwrap();
        for (from_mac, bytes) in sign_in(b"RFB 003.008\n", &[30], 30, u32::from(!accepted)) {
            if from_mac {
                sharing.write_all(&bytes).await.unwrap();
                let mut got = 0;
                while got < bytes.len() { if let Message::Binary(part) = phone.next().await.unwrap().unwrap() { got += part.len(); } }
            } else {
                phone.send(Message::binary(bytes.clone())).await.unwrap();
                sharing.read_exact(&mut vec![0; bytes.len()]).await.unwrap();
            }
        }
        if what == "locks while the phone watches" {
            fake.locked.store(true, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        let other = what == "a phone is still connected";
        mac.access.stay_unlocked(other);
        let mut line = None;
        if other { line = Some(mac.socket("/api/events", &cookie).await); }
        if unlocks { fake.locked.store(false, Ordering::SeqCst); }
        phone.close(None).await.unwrap();
        let mut rest = [0; 16];
        let closed = timeout(Duration::from_millis(700), sharing.read(&mut rest)).await;
        assert_eq!(closed.is_err(), stays, "{what}");
        if stays {
            // What the Mac still says is taken and dropped.
            sharing.write_all(&vec![7; 300_000]).await.unwrap();
            match what {
                "locks again" => fake.locked.store(true, Ordering::SeqCst),
                "phone removed" => mac.access.remove(&mac.access.status().devices.last().unwrap().id),
                "nobody uses it" | "locks while the phone watches" => fake.abandoned.store(true, Ordering::SeqCst),
                "a phone is still connected" => {
                    fake.abandoned.store(true, Ordering::SeqCst);
                    let waited = timeout(Duration::from_millis(1800), sharing.read(&mut rest)).await;
                    assert!(waited.is_err(), "unused, but a phone is connected");
                    drop(line.take());
                }
                _ => { sharing.shutdown().await.unwrap(); }
            }
            assert_eq!(timeout(Duration::from_secs(3), sharing.read(&mut rest)).await.expect(what).unwrap_or(0), 0, "{what}");
        }
        fake.locked.store(false, Ordering::SeqCst);
        fake.abandoned.store(false, Ordering::SeqCst);
    }
}

/// A lost network must not count as leaving at once.
#[tokio::test]
async fn a_short_drop_still_counts_as_connected() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let access = &mac.access;
    access.stay_unlocked(true);
    assert!(!access.stays_unlocked(), "no phone yet");
    let (first, second) = (access.here(), access.here());
    drop(first);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(access.stays_unlocked(), "one is still open");
    drop(second);
    assert!(access.stays_unlocked(), "it just dropped");
    let back = access.here();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(access.stays_unlocked(), "it came back in time");
    access.stay_unlocked(false);
    assert!(!access.stays_unlocked(), "the setting is off");
    access.stay_unlocked(true);
    drop(back);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!access.stays_unlocked(), "gone for good");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn signing_in_to_the_mac_once_allows_control() {
    let screen = TcpListener::bind(("127.0.0.1", port())).await.unwrap();
    let mut mac = Mac::new(PhoneMode::Tailscale);
    mac.start(screen.local_addr().unwrap());
    let good = || sign_in(b"RFB 003.008\n", &[30, 33, 36, 35], 30, 0);
    let mut swapped = good();
    swapped.swap(5, 6);
    // Sizes of the parts everything arrives in.
    for (what, script, parts, allowed) in [
        ("refused", sign_in(b"RFB 003.008\n", &[30, 33], 30, 1), usize::MAX, false),
        ("refused, last byte", sign_in(b"RFB 003.008\n", &[30], 30, 1), 1, false),
        ("another kind", sign_in(b"RFB 003.008\n", &[2, 30], 2, 0), usize::MAX, false),
        ("not offered", sign_in(b"RFB 003.008\n", &[2, 35], 30, 0), usize::MAX, false),
        ("no kinds", sign_in(b"RFB 003.008\n", &[], 30, 0), usize::MAX, false),
        ("an old phone", sign_in(b"RFB 003.003\n", &[30], 30, 0), usize::MAX, false),
        ("not RFB", good().into_iter().map(|(m, b)| (m, b.iter().map(|b| b ^ 1).collect())).collect(), usize::MAX, false),
        ("accepted before the name came", swapped, usize::MAX, false),
        ("cut off", good()[..6].to_vec(), usize::MAX, false),
        ("accepted", good(), usize::MAX, true),
        ("accepted in single bytes", good(), 1, true),
        ("accepted in odd parts", good(), 7, true),
    ] {
        let cookie = mac.pair(what).await;
        let mut phone = mac.socket("/api/vnc", &cookie).await;
        let (mut sharing, _) = screen.accept().await.unwrap();
        sharing.set_nodelay(true).unwrap();
        for (from_mac, bytes) in script {
            let mut got = Vec::new();
            for part in bytes.chunks(parts.min(bytes.len())) {
                if from_mac { sharing.write_all(part).await.unwrap(); } else { phone.send(Message::binary(part.to_vec())).await.unwrap(); }
            }
            while got.len() < bytes.len() {
                if from_mac {
                    if let Message::Binary(part) = timeout(Duration::from_secs(5), phone.next()).await.expect(what).unwrap().unwrap() { got.extend(part); }
                } else {
                    let mut part = vec![0; bytes.len() - got.len()];
                    let n = timeout(Duration::from_secs(5), sharing.read(&mut part)).await.expect(what).unwrap();
                    got.extend(&part[..n]);
                }
            }
            assert_eq!(got, bytes, "{what}: passed on unchanged");
        }
        assert_eq!(mac.call("GET", "/api/state", &cookie, b"").await.json()["control"], allowed, "{what}");
        let mut events = mac.socket("/api/events", &cookie).await;
        let state: Value = serde_json::from_str(&events.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(state["control"], allowed, "{what}");

        let file = std::fs::read_to_string(mac.dir.join("phones.json")).unwrap();
        assert!(!file.contains("secret") && file.contains("\"control\": true") == allowed, "{what}: {file}");
        let again = Access::load(&mac.dir);
        let visitor = again.visitor(Some(&format!("dive={cookie}"))).ok().unwrap();
        assert_eq!(again.may_control(&visitor), allowed, "{what}, after a restart");
        mac.access.remove(&mac.access.status().devices[0].id);
        assert!(!mac.access.may_control(&visitor), "{what}: removed");
    }
}

#[tokio::test]
async fn phones_from_before_stay_paired() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("OnePlus").await;
    let file = mac.dir.join("phones.json");
    let mut book: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(book["phones"][0].as_object_mut().unwrap().remove("control"), Some(json!(false)));
    std::fs::write(&file, book.to_string()).unwrap();
    let access = Access::load(&mac.dir);
    let visitor = access.visitor(Some(&format!("dive={cookie}"))).ok().unwrap();
    assert!(!access.may_control(&visitor));

    assert_eq!(book["phones"][0].as_object_mut().unwrap().remove("homes"), Some(json!([])));
    std::fs::write(&file, book.to_string()).unwrap();
    let access = Access::load(&mac.dir);
    let visitor = access.visitor(Some(&format!("dive={cookie}"))).ok().unwrap();
    assert!(!access.acts_for(&visitor, HOME) && !access.knows(HOME));
}

#[tokio::test]
async fn only_a_page_that_was_let_in_may_act_for_a_phone() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let plain = mac.pair("Own page").await;
    let cookie = mac.join(HOME, "").await;
    let socket = async |path: &str, origin: &str, cookie: &str| {
        let mut request = upgrade(path, HOST, cookie);
        request.headers_mut().insert("Origin", origin.parse().unwrap());
        match tokio_tungstenite::client_async(request, mac.connect().await).await {
            Ok(_) => 101,
            Err(tokio_tungstenite::tungstenite::Error::Http(answer)) => answer.status().as_u16(),
            Err(e) => panic!("{e}"),
        }
    };
    let mut sockets = vec!["/api/events", "/api/events?watch", "/api/vnc", "/api/live"];
    if cfg!(target_os = "macos") { sockets.push("/api/control"); }

    for (origin, cookie, status, reason, readable) in [
        (HOME, &*cookie, 200, None, true),
        (HOME, &plain, 403, Some("unpaired"), true),
        (HOME, "", 401, Some("unpaired"), true),
        (OFFICE, &cookie, 403, Some("unpaired"), true),
        ("https://mini.other.ts.net:8443", &cookie, 403, None, false),
        ("https://mini.example.ts.net", &cookie, 403, None, false),
        ("https://mini.example.ts.net:443", &cookie, 403, None, false),
        ("http://mini.example.ts.net:8443", &cookie, 403, None, false),
        ("https://a.mini.example.ts.net:8443", &cookie, 403, None, false),
        ("https://example.ts.net:8443", &cookie, 403, None, false),
        ("https://.example.ts.net:8443", &cookie, 403, None, false),
        ("https://mini.example.ts.net:8443.evil.example", &cookie, 403, None, false),
        ("https://evil.example/mini.example.ts.net:8443", &cookie, 403, None, false),
        ("https://x@mini.example.ts.net:8443", &cookie, 403, None, false),
        ("https://mini\nX-Evil: 1.example.ts.net:8443", &cookie, 403, None, false),
        ("https://MINI.example.ts.net:8443", &cookie, 403, None, false),
        ("https://evil.example", &cookie, 403, None, false),
        ("null", &cookie, 403, None, false),
        ("", &cookie, 403, None, false),
    ] {
        for (method, path) in [("GET", "/api/state"), ("POST", "/api/voice")] {
            let got = mac.from(origin, method, path, cookie, Value::Null).await;
            assert_eq!((got.status, got.json()["reason"].as_str()), (status, reason), "{method} {origin}");
            assert_eq!(readable, got.open_to(origin), "{method} {origin}");
        }
        for path in &sockets {
            if origin.contains('\n') { continue; }
            assert_eq!(socket(path, origin, cookie).await, if status == 200 { 101 } else { status }, "{path} {origin}");
        }
    }
    let own = format!("https://{HOST}");
    for cookie in [&plain, &cookie] {
        let got = mac.from(&own, "GET", "/api/state", cookie, Value::Null).await;
        assert!(got.status == 200 && !got.open_to(&own));
    }
    for path in ["/", "/sw.js", "/assets/app.js", "/app.apk"] {
        assert_eq!(mac.from(HOME, "GET", path, "", Value::Null).await.status, if path == "/app.apk" { 401 } else { 403 }, "{path}");
    }
    // Other refusals have to be readable too, and the listener's own never are.
    let long = mac.from(HOME, "POST", "/api/nothing", &cookie, Value::Null).await;
    assert!(long.status == 404 && long.open_to(HOME));
    for (host, login, x, status) in [("evil.example", LOGIN, "1", 403), (HOST, "other@example.com", "1", 403), (HOST, LOGIN, "0", 403)] {
        let raw = format!("POST /api/voice HTTP/1.1\r\nHost: {host}\r\nTailscale-User-Login: {login}\r\nX-Dive: {x}\r\nOrigin: {HOME}\r\nCookie: dive={cookie}\r\n\r\n");
        let got = send(mac.connect().await, raw.as_bytes()).await;
        assert_eq!((got.status, got.open_to(HOME)), (status, x == "0"));
    }

    let restarted = Access::load(&mac.dir);
    let visitor = restarted.visitor(Some(&format!("dive={cookie}"))).ok().unwrap();
    assert!(restarted.acts_for(&visitor, HOME) && !restarted.acts_for(&visitor, OFFICE));
    mac.access.remove(&visitor.id);
    let gone = mac.from(HOME, "GET", "/api/state", &cookie, Value::Null).await;
    assert!(gone.status == 401 && gone.json()["reason"] == "removed" && gone.open_to(HOME));
    assert_eq!(mac.call("GET", "/api/state", &plain, b"").await.status, 200, "other phones stay");
}

#[tokio::test]
async fn a_browser_is_told_first_what_another_page_may_send() {
    let mac = Mac::new(PhoneMode::Tailscale);
    mac.code().await;
    let may = async |origin: &str, path: &str| {
        let got = mac.from(origin, "OPTIONS", path, "", Value::Null).await;
        if got.status == 204 {
            assert!(got.open_to(origin) && got.body.is_empty());
            for line in ["Access-Control-Allow-Methods: GET, POST", "Access-Control-Allow-Headers: content-type, x-dive", "Access-Control-Max-Age: 600"] {
                assert!(got.head.contains(line), "{}", got.head);
            }
        } else {
            assert!(got.status == 403 && !got.head.contains("Allow-Methods"));
        }
        got.status == 204
    };
    for path in ["/api/hello", "/api/pair", "/api/pair/abc"] {
        assert!(may(HOME, path).await, "{path}");
        for origin in ["https://evil.example", "null", "https://mini.other.ts.net:8443", &format!("https://{HOST}")] {
            assert!(!may(origin, path).await, "{path} {origin}");
        }
    }
    for path in ["/api/text", "/api/pairs", "/"] { assert!(!may(HOME, path).await, "{path}"); }
    mac.join(HOME, "").await;
    assert!(may(HOME, "/api/text").await && !may(OFFICE, "/api/text").await);
    mac.access.remove(&mac.access.status().devices[0].id);
    assert!(!may(HOME, "/api/text").await);
}

#[tokio::test]
async fn another_computers_page_asks_without_a_code() {
    let mac = Mac::new(PhoneMode::Tailscale);
    mac.code().await;
    let ask = async |origin: &str| mac.from(origin, "POST", "/api/pair", "", json!({ "ask": true, "name": "Pixel" })).await;
    for origin in ["https://evil.example", "https://mini.other.ts.net:8443", "null", &format!("https://{HOST}")] {
        let got = ask(origin).await;
        assert!(got.status == 403 && !got.open_to(origin), "{origin}");
    }
    assert_eq!(mac.call("POST", "/api/pair", "", b"{\"ask\":true}").await.status, 403, "without an origin");
    let raw = format!("POST /api/pair HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: {LOGIN}\r\nOrigin: {HOME}\r\nContent-Length: 12\r\n\r\n{{\"ask\":true}}");
    assert_eq!(send(mac.connect().await, raw.as_bytes()).await.status, 403, "without X-Dive");
    assert!(!mac.access.asking());

    mac.access.look_away();
    let asked = ask(HOME).await;
    assert!(asked.status == 200 && asked.open_to(HOME) && mac.access.asking(), "also while the window is closed");
    let (asked, shown) = (asked.json(), mac.access.status().asking.unwrap());
    assert_eq!((asked["number"].as_u64(), asked["state"].as_str()), (Some(shown.number.into()), Some("waiting")));
    assert_eq!((&*shown.name, shown.page.as_deref()), ("Pixel", Some(HOME)));
    let busy = ask(OFFICE).await;
    assert!(busy.status == 409 && busy.json()["reason"] == "busy" && busy.open_to(OFFICE));

    let poll = format!("/api/pair/{}", shown.id);
    mac.access.answer(&shown.id, true);
    assert!(!mac.access.asking());
    for origin in [OFFICE, &format!("https://{HOST}")] {
        assert_eq!(mac.from(origin, "GET", &poll, "", Value::Null).await.json()["state"], "expired", "{origin}");
    }
    assert_eq!(mac.from("https://evil.example", "GET", &poll, "", Value::Null).await.status, 403);
    assert_eq!(mac.call("GET", &poll, "", b"").await.json()["state"], "expired");
    let allowed = mac.from(HOME, "GET", &poll, "", Value::Null).await;
    assert!(allowed.json()["state"] == "allowed" && allowed.open_to(HOME));
    assert_eq!(mac.from(HOME, "GET", "/api/state", &allowed.cookie(), Value::Null).await.status, 200);

    for _ in 0..4 {
        let id = ask(HOME).await.json()["id"].as_str().unwrap().to_owned();
        mac.access.answer(&id, false);
        assert_eq!(mac.from(HOME, "GET", &format!("/api/pair/{id}"), "", Value::Null).await.json()["state"], "denied");
    }
    let often = ask(OFFICE).await;
    assert!(often.status == 429 && often.open_to(OFFICE) && !mac.access.asking());
    let coded = mac.from(OFFICE, "POST", "/api/pair", "", json!({ "code": mac.code().await, "name": "Pixel" })).await;
    assert_eq!(coded.status, 200, "a code still works");
    mac.access.answer(coded.json()["id"].as_str().unwrap(), false);
    mac.access.age(Duration::from_secs(10 * 60));
    assert_eq!(ask(HOME).await.status, 200);
}

#[tokio::test]
async fn only_a_computer_of_the_same_user_may_ask() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let (cookie, code) = (mac.pair("Pixel").await, mac.code().await);
    let file = mac.dir.join("status");
    let right: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let ask = async |body: Value| mac.from(HOME, "POST", "/api/pair", &cookie, body).await;
    let (mut theirs, mut shared, mut unknown) = (right.clone(), right.clone(), right.clone());
    theirs["Peer"]["mini"]["UserID"] = 8.into();
    shared["Peer"]["mini"]["ShareeNode"] = true.into();
    unknown["Peer"].as_object_mut().unwrap().remove("mini");
    for (status, answer) in [(theirs.to_string(), 403), (shared.to_string(), 403), (unknown.to_string(), 403), (String::new(), 503)] {
        std::fs::write(&file, status).unwrap();
        for body in [json!({ "ask": true }), json!({ "code": code })] {
            let got = ask(body).await;
            assert!(got.status == answer && got.open_to(HOME) && !mac.access.asking(), "{got:?}");
        }
    }
    std::fs::write(&file, right.to_string()).unwrap();
    assert_eq!(ask(json!({ "code": code })).await.status, 200, "the code is still good, also while that computer is off");
}

#[tokio::test]
async fn a_phone_that_is_here_already_gets_its_other_page_too() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let (own, other) = (mac.pair("OnePlus").await, mac.pair("Other").await);
    let from_home = mac.join(HOME, &own).await;
    assert_eq!(mac.access.status().devices.iter().map(|d| &*d.name).collect::<Vec<_>>(), ["OnePlus", "Other"]);
    for cookie in [&own, &from_home] {
        assert_eq!(mac.from(HOME, "GET", "/api/state", cookie, Value::Null).await.status, 200);
        assert_eq!(mac.call("GET", "/api/phone", cookie, b"").await.json()["name"], "OnePlus");
    }
    assert_eq!(mac.from(HOME, "GET", "/api/state", &other, Value::Null).await.status, 403, "another phone isn't touched");

    // With a code it is the same, and asking again never pushes out the phone's other cookies.
    let asked = mac.from(OFFICE, "POST", "/api/pair", &from_home, json!({ "code": mac.code().await, "name": "x" })).await.json();
    let id = asked["id"].as_str().unwrap();
    mac.access.answer(id, true);
    let mut cookie = mac.from(OFFICE, "GET", &format!("/api/pair/{id}"), "", Value::Null).await.cookie();
    for _ in 0..3 { cookie = mac.join(HOME, &cookie).await; }
    for cookie in [&own, &from_home, &cookie] { assert_eq!(mac.call("GET", "/api/state", cookie, b"").await.status, 200); }
    assert_eq!(mac.access.status().devices.len(), 2);

    // The link that moves a phone into the app works from there as well.
    let url = mac.call("POST", "/api/handoff", &other, b"").await.json()["url"].as_str().unwrap().to_owned();
    let joined = mac.from(HOME, "POST", "/api/pair", "", json!({ "code": url.rsplit('=').next().unwrap() })).await;
    assert!(joined.json()["state"] == "allowed" && joined.open_to(HOME));
    assert_eq!(mac.from(HOME, "GET", "/api/state", &joined.cookie(), Value::Null).await.status, 200);

    // Removed while its question was open: an answer must not bring it back.
    mac.access.age(Duration::from_secs(10 * 60));
    let id = mac.from(HOME, "POST", "/api/pair", &own, json!({ "ask": true })).await.json()["id"].as_str().unwrap().to_owned();
    mac.access.answer(&id, true);
    let phone = mac.access.status().devices.into_iter().find(|d| d.name == "OnePlus").unwrap();
    mac.access.remove(&phone.id);
    assert_eq!(mac.from(HOME, "GET", &format!("/api/pair/{id}"), &own, Value::Null).await.json()["state"], "expired");
}

#[tokio::test]
async fn computers_of_the_same_user_are_found() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("Pixel").await;
    let hello = mac.from(HOME, "GET", "/api/hello", "", Value::Null).await;
    assert!(hello.status == 200 && hello.open_to(HOME));
    let about = hello.json();
    assert!(about["dive"] == true && about["name"].as_str().is_some_and(|n| !n.is_empty()) && about["app"]["version"].is_string());
    assert_eq!(about["os"], if cfg!(target_os = "macos") { "mac" } else if cfg!(windows) { "windows" } else { "linux" });
    assert_eq!(mac.from("https://evil.example", "GET", "/api/hello", "", Value::Null).await.status, 403);
    assert_eq!(mac.call("GET", "/api/computers", "", b"").await.status, 401);
    assert_eq!(mac.call("GET", "/api/computers", &cookie, b"").await.json(), json!({ "computers": [] }));

    let good = |name: &str| json!({ "dive": true, "name": name, "os": "windows" });
    let base = |name: &str| format!("https://{name}.example.ts.net:8443");
    let mut status: Value = serde_json::from_slice(&std::fs::read(mac.dir.join("status")).unwrap()).unwrap();
    for (name, user, online, wait, about) in [
        ("office", 7, true, 0, good("Office PC")),
        ("Attic", 7, true, 1000, good("Attic PC")),
        ("colleague", 8, true, 0, good("Colleague")),
        ("off", 7, false, 0, good("Off")),
        ("mac", 7, true, 0, good("This one")),
        ("slow", 7, true, 20_000, good("Slow")),
        ("slower", 7, true, 20_000, good("Slower")),
        ("other", 7, true, 0, json!({ "name": "No Dive", "os": "mac" })),
        ("strange", 7, true, 0, json!({ "dive": true, "name": "Strange", "os": "<b>" })),
        ("wrong", 7, true, 0, json!(["dive"])),
        ("nameless", 7, true, 0, good(" ")),
        ("before", 7, true, 0, json!({ "old": true })),
    ] {
        status["Peer"][name] = json!({ "UserID": user, "DNSName": format!("{name}.example.ts.net."), "Online": online });
        mac.hellos.lock().insert(base(&name.to_lowercase()), (wait, about));
    }
    status["Peer"]["shared"] = json!({ "UserID": 7, "DNSName": "shared.other.ts.net.", "Online": true });
    mac.hellos.lock().insert("https://shared.other.ts.net:8443".into(), (0, good("Shared")));
    status["Peer"]["sharee"] = json!({ "UserID": 7, "DNSName": "sharee.example.ts.net.", "Online": true, "ShareeNode": true });
    mac.hellos.lock().insert(base("sharee"), (0, good("Sharee")));
    status["Peer"]["before"]["HostName"] = "Basement".into();
    status["Peer"]["silent"] = json!({ "UserID": 7, "DNSName": "silent.example.ts.net.", "Online": true });
    std::fs::write(mac.dir.join("status"), status.to_string()).unwrap();
    let started = Instant::now();
    assert_eq!(mac.call("GET", "/api/computers", &cookie, b"").await.json(), json!({ "computers": [
        { "base": base("attic"), "name": "Attic PC", "os": "windows" }, { "base": base("before"), "name": "Basement", "os": null, "old": true }, { "base": base("office"), "name": "Office PC", "os": "windows" },
    ] }));
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

#[tokio::test]
async fn only_a_short_direct_answer_is_a_hello() {
    let good = r#"{"dive":true}"#;
    let long = format!(r#"{{"dive":true,"name":"{}"}}"#, "x".repeat(net::MAX_HELLO));
    for (status, extra, body, right) in [
        ("200 OK", "", good, true),
        ("401 Unauthorized", "", r#"{"error":"","reason":"unpaired"}"#, true),
        ("401 Unauthorized", "", good, false),
        ("404 Not Found", "", good, false),
        ("302 Found", "Location: /api/hello\r\n", good, false),
        ("200 OK", "", &*long, false),
        ("200 OK", "", "<html>", false),
    ] {
        let server = TcpListener::bind(("127.0.0.1", port())).await.unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let answer = format!("HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let serve = tokio::spawn(async move {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = [0; 1024];
            let n = stream.read(&mut request).await.unwrap();
            assert!(request[..n].starts_with(b"GET /api/hello HTTP/1.1\r\n"));
            let _ = stream.write_all(answer.as_bytes()).await;
            assert!(timeout(Duration::from_millis(200), server.accept()).await.is_err(), "one request only");
        });
        assert_eq!(net::hello(base, Vec::new()).await.is_some(), right, "{status} {}", body.len());
        serve.await.unwrap();
    }
}

#[tokio::test]
async fn a_computer_is_found_without_tailscales_names() {
    let server = TcpListener::bind(("127.0.0.1", port())).await.unwrap();
    // Nobody knows this name.
    let base = format!("http://office.example.invalid:{}", server.local_addr().unwrap().port());
    let serve = tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.unwrap();
        let _ = stream.read(&mut [0; 1024]).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
    });
    assert_eq!(net::hello(base.clone(), Vec::new()).await, None);
    assert_eq!(net::hello(base, vec![[127, 0, 0, 1].into()]).await, Some(json!({})));
    serve.await.unwrap();
}

#[tokio::test]
async fn watching_beside_another_computer_does_not_keep_this_one_unlocked() {
    let mac = Mac::new(PhoneMode::Tailscale);
    let cookie = mac.pair("Pixel").await;
    mac.access.stay_unlocked(true);
    let mut watching = mac.socket("/api/events?watch", &cookie).await;
    assert!(watching.next().await.unwrap().unwrap().is_text());
    assert!(!mac.access.stays_unlocked());
    drop(watching);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!mac.access.stays_unlocked());
    let mut events = mac.socket("/api/events", &cookie).await;
    assert!(events.next().await.unwrap().unwrap().is_text());
    assert!(mac.access.stays_unlocked());
}

mod fast {
    use super::*;
    use buadive_cursor::remote::{Act, Ask, Button, Camera, Desk, Display, Event, Hands, Picture, Point, Shot, Tell, Unable, View};
    use std::sync::atomic::AtomicBool;

    /// Records what would happen to the Mac.
    pub struct Facts {
        pub(super) abandoned: AtomicBool,
        pub(super) locked: AtomicBool,
        /// Who shows the screen while this one is locked.
        successor: Mutex<Option<FakeMac>>,
        no_recording: AtomicBool,
        no_access: AtomicBool,
        asking: Mutex<Option<Duration>>,
        lock_when_typed: AtomicBool,
        refused: AtomicBool,
        /// Events take as long as on a real Mac.
        slow: AtomicBool,
        displays: Mutex<Vec<Display>>,
        cursor: Mutex<Point>,
        said: Mutex<Vec<Event>>,
        tell: Mutex<Option<Tell>>,
        /// Recordings that run now, and all there ever were.
        running: AtomicUsize,
        starts: AtomicUsize,
        broken: AtomicBool,
        fresh: AtomicBool,
        asks: Mutex<Vec<Ask>>,
        size: AtomicUsize,
    }

    #[derive(Clone)]
    pub struct FakeMac(Arc<Facts>);

    impl std::ops::Deref for FakeMac {
        type Target = Facts;
        fn deref(&self) -> &Facts { &self.0 }
    }

    fn display(id: u32, x: f64, w: f64) -> Display {
        Display { id, main: id == 1, x, y: 0., w, h: 500., scale: 2. }
    }

    impl Default for FakeMac {
        fn default() -> Self {
            Self(Arc::new(Facts {
                locked: false.into(), successor: Mutex::default(), abandoned: false.into(), no_recording: false.into(), no_access: false.into(), asking: Mutex::default(), lock_when_typed: false.into(), refused: false.into(), slow: false.into(),
                displays: Mutex::new(vec![display(1, 0., 1000.), display(2, -500., 500.)]),
                cursor: Mutex::new((10., 10.)), said: Mutex::default(), tell: Mutex::default(), running: 0.into(), starts: 0.into(),
                broken: false.into(), fresh: false.into(), asks: Mutex::default(), size: 100.into(),
            }))
        }
    }

    /// What this system calls the key.
    fn key_code(name: &str) -> u16 {
        let desk = FakeMac::default();
        Hands::new(Box::new(desk.clone())).key(name, true);
        match desk.said()[..] { [Event::Key { code, .. }, ..] => code, _ => panic!("no {name}") }
    }

    fn on(what: &AtomicBool) -> bool { what.load(Ordering::SeqCst) }
    fn set(what: &AtomicBool, to: bool) { what.store(to, Ordering::SeqCst); }

    impl FakeMac {
        fn shot(&self, shot: Shot) {
            let tell = self.tell.lock().clone().unwrap();
            tell(shot);
        }

        fn change(&self) {
            set(&self.fresh, true);
            self.shot(Shot::Changed);
        }

        fn running(&self) -> usize { self.running.load(Ordering::SeqCst) }
        fn starts(&self) -> usize { self.starts.load(Ordering::SeqCst) }
        fn said(&self) -> Vec<Event> { std::mem::take(&mut *self.said.lock()) }

        async fn until(&self, what: &str, met: impl Fn(&Self) -> bool) {
            for _ in 0..100 {
                if met(self) { return; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("not within a second: {what}. {:?}, {} running", self.said.lock(), self.running());
        }
    }

    impl control::Mac for FakeMac {
        fn locked(&self) -> bool { on(&self.locked) }
        fn unused(&self) -> Duration { if on(&self.abandoned) { Duration::from_secs(9999) } else { Duration::ZERO } }
        fn may_record(&self) -> bool { !on(&self.no_recording) }
        fn may_control(&self) -> bool { !on(&self.no_access) }
        fn asking(&self) -> Option<Duration> { *self.asking.lock() }
        fn desk(&self) -> Box<dyn Desk> { Box::new(self.clone()) }
        fn watch(&self, _: &View, _: u32, tell: Tell) -> Result<Box<dyn Camera>> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(50));
            if on(&self.broken) { return Err(anyhow::anyhow!("broken").context(Unable("Switch the display on."))); }
            self.running.fetch_add(1, Ordering::SeqCst);
            *self.tell.lock() = Some(Arc::clone(&tell));
            self.change();
            Ok(Box::new(FakeCamera(self.clone(), tell, 0)))
        }
        fn successor(&self) -> futures_util::future::BoxFuture<'static, Option<Arc<dyn control::Mac>>> {
            let next = self.successor.lock().clone().map(|next| Arc::new(next) as Arc<dyn control::Mac>);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                next
            })
        }
    }

    impl Desk for FakeMac {
        fn post(&mut self, event: Event) {
            if let Event::Mouse { at, .. } = event { *self.cursor.lock() = at; }
            if on(&self.slow) { std::thread::sleep(Duration::from_micros(50)); }
            if on(&self.lock_when_typed) { set(&self.locked, true); }
            self.said.lock().push(event);
        }
        fn cursor(&self) -> Option<Point> { Some(*self.cursor.lock()) }
        fn displays(&self) -> Vec<Display> { self.displays.lock().clone() }
        fn refused(&self) -> bool { on(&self.refused) }
    }

    struct FakeCamera(FakeMac, Tell, u64);

    impl Camera for FakeCamera {
        fn take(&mut self, ask: Ask) -> bool {
            if !self.0.fresh.swap(false, Ordering::SeqCst) && !ask.again { return false; }
            self.0.asks.lock().push(ask);
            self.2 += 1;
            let mut data = vec![7; self.0.size.load(Ordering::SeqCst)];
            data[..8].copy_from_slice(&[0, 0, 0, 1, 0x27, 0x42, 0xc0, 0x32]);
            (self.1)(Shot::Picture(Some(Picture { key: ask.key, at: self.2, data })));
            true
        }
    }

    impl Drop for FakeCamera {
        fn drop(&mut self) { self.0.running.fetch_sub(1, Ordering::SeqCst); }
    }

    struct Line(WebSocketStream<TcpStream>);

    #[derive(Debug, PartialEq)]
    enum Told { Say(Value), Picture { key: bool, n: u32, len: usize }, Closed(u16) }

    impl Line {
        async fn say(&mut self, what: Value) {
            self.0.send(Message::text(what.to_string())).await.unwrap();
        }

        async fn hear(&mut self, wait: u64) -> Option<Told> {
            timeout(Duration::from_millis(wait), async {
                loop {
                    match self.0.next().await {
                        Some(Ok(Message::Text(text))) => return Told::Say(serde_json::from_str(&text).unwrap()),
                        Some(Ok(Message::Binary(b))) => return Told::Picture { key: b[0] & 1 == 1, n: u32::from_be_bytes(b[1..5].try_into().unwrap()), len: b.len() },
                        Some(Ok(Message::Close(why))) => return Told::Closed(why.map_or(0, |w| w.code.into())),
                        Some(Ok(_)) => {}
                        other => panic!("{other:?}"),
                    }
                }
            }).await.ok()
        }

        /// Everything up to the first picture, and its number.
        async fn picture(&mut self) -> (Vec<Value>, bool, u32) {
            let mut said = Vec::new();
            loop {
                match self.hear(2000).await.expect("no picture") {
                    Told::Say(what) => said.push(what),
                    Told::Picture { key, n, .. } => return (said, key, n),
                    closed => panic!("{closed:?}"),
                }
            }
        }

        /// The first picture of a new view. A sharper one of the old view may come before it.
        async fn new_view(&mut self) -> (Value, bool, u32) {
            loop {
                let (said, key, n) = self.picture().await;
                if let Some(view) = said.into_iter().find(|s| s["t"] == "video") { return (view, key, n); }
            }
        }

        async fn end(&mut self) -> u16 {
            loop {
                if let Told::Closed(code) = self.hear(1500).await.expect("still open") { return code; }
            }
        }
    }

    async fn ready(name: &str) -> (Mac, String) {
        let mac = Mac::new(PhoneMode::Tailscale);
        let cookie = mac.pair(name).await;
        mac.access.set_control(&mac.access.visitor(Some(&format!("dive={cookie}"))).ok().unwrap().id, true);
        (mac, cookie)
    }

    async fn line(mac: &Mac, cookie: &str) -> Line {
        Line(mac.socket("/api/control", cookie).await)
    }

    async fn showing(mac: &Mac, cookie: &str) -> Line {
        let mut line = line(mac, cookie).await;
        line.say(json!({ "t": "show", "monitor": 1, "max": 1920 })).await;
        line.picture().await;
        line
    }

    #[tokio::test]
    async fn control_is_refused_with_a_reason() {
        let mac = Mac::new(PhoneMode::Tailscale);
        let new = mac.pair("New").await;
        assert_eq!(line(&mac, &new).await.end().await, 4003);
        let (mac, cookie) = ready("OnePlus").await;
        let fake = mac.app.mac.clone();
        for (what, code) in [(&fake.locked, 4004), (&fake.no_recording, 4005), (&fake.no_access, 4006)] {
            set(what, true);
            assert_eq!(line(&mac, &cookie).await.end().await, code);
            set(what, false);
        }
        assert_eq!((fake.starts(), fake.said()), (0, vec![]));

        for (what, code) in [(&fake.locked, 4004), (&fake.no_recording, 4005), (&fake.no_access, 4006)] {
            let mut line = showing(&mac, &cookie).await;
            line.say(json!({ "t": "key", "k": "⌘", "down": true })).await;
            fake.until("a key was held", |f| !f.said.lock().is_empty()).await;
            let at = Instant::now();
            set(what, true);
            assert_eq!(line.end().await, code);
            assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
            fake.until("it all stopped", |f| f.running() == 0 && f.said.lock().len() == 2).await;
            assert!(matches!(fake.said()[1], Event::Key { code: key, down: false, .. } if key == key_code("⌘")));
            set(what, false);
        }
    }

    #[tokio::test]
    async fn the_lock_screen_takes_over_on_the_same_line_and_gives_back() {
        let (mac, cookie) = ready("OnePlus").await;
        let (pc, lock) = (mac.app.mac.clone(), FakeMac::default());
        *pc.successor.lock() = Some(lock.clone());
        *lock.successor.lock() = Some(pc.clone());
        *lock.displays.lock() = vec![display(1, 0., 800.)];
        let mut line = showing(&mac, &cookie).await;
        line.say(json!({ "t": "key", "k": "⇧", "down": true })).await;
        pc.until("a key is held", |f| !f.said.lock().is_empty()).await;

        set(&pc.locked, true);
        let (view, key, _) = line.new_view().await;
        assert!(view["pw"] == 800. && key, "{view}");
        assert_eq!((pc.running(), lock.running()), (0, 1));
        assert!(matches!(pc.said()[..], [Event::Key { down: true, .. }, Event::Key { down: false, .. }]), "what was held is let go where it was pressed");
        line.say(json!({ "t": "text", "s": "secret" })).await;
        lock.until("it is typed there", |f| !f.said.lock().is_empty()).await;
        assert!(pc.said().is_empty());

        set(&pc.locked, false);
        set(&lock.locked, true);
        assert_eq!(line.new_view().await.0["pw"], 1000.);
        line.say(json!({ "t": "text", "s": "hello" })).await;
        pc.until("it is typed here again", |f| !f.said.lock().is_empty()).await;
        assert_eq!(lock.running(), 0);

        // A phone that comes while it is locked starts there.
        set(&lock.locked, false);
        set(&pc.locked, true);
        showing(&mac, &cookie).await;
        assert_eq!(lock.starts(), 2);
        // Nobody may look on when the helper is gone.
        *pc.successor.lock() = None;
        assert_eq!(self::line(&mac, &cookie).await.end().await, 4004);
    }

    /// The code and reason a phone hears right after opening `path`.
    async fn closed(mac: &Mac, path: &str, cookie: &str) -> (u16, String) {
        match timeout(Duration::from_secs(1), mac.socket(path, cookie).await.next()).await.unwrap().unwrap().unwrap() {
            Message::Close(Some(why)) => (why.code.into(), why.reason.to_string()),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_mac_wants_a_sign_in_and_a_pc_its_switch() {
        assert_eq!(Machine::this().screen_sharing.map(|a| a.to_string()), cfg!(target_os = "macos").then(|| "127.0.0.1:5900".into()));
        let mac = Mac::new(PhoneMode::Tailscale);
        let cookie = mac.pair("OnePlus").await;
        let (code, reason) = closed(&mac, "/api/control", &cookie).await;
        assert!(code == 4003 && reason.contains("hasn't signed in to the "), "{code} {reason}");

        let mut mac = Mac::new(PhoneMode::Tailscale);
        mac.serve(None);
        let cookie = mac.pair("OnePlus").await;
        let (code, reason) = closed(&mac, "/api/control", &cookie).await;
        assert!(code == 4003 && reason.starts_with("Turn on Control for this phone in Dive on the "), "{code} {reason}");
        assert_eq!(closed(&mac, "/api/vnc", &cookie).await.0, 4001);
        assert_eq!(mac.app.mac.starts(), 0);
    }

    #[tokio::test]
    async fn on_a_pc_only_its_user_gives_and_takes_control() {
        let mut mac = Mac::new(PhoneMode::Tailscale);
        mac.serve(None);
        let sure = json!({ "code": mac.code().await, "name": "Sly", "control": true }).to_string();
        let asked = mac.call("POST", "/api/pair", "", sure.as_bytes()).await.json()["id"].as_str().unwrap().to_owned();
        mac.access.answer(&asked, true);
        let sly = mac.call("GET", &format!("/api/pair/{asked}"), "", b"").await.cookie();
        let other = mac.pair("Other").await;
        let id = mac.access.status().devices[0].id.clone();
        let body = json!({ "id": id, "control": true, "on": true }).to_string();
        for path in ["/api/control", "/api/phone", "/api/state", "/api/approval", "/api/handoff", "/api/app", "/api/vnc", "/api/events"] {
            for method in ["POST", "PUT", "PATCH"] { mac.call(method, path, &sly, body.as_bytes()).await; }
        }
        closed(&mac, "/api/vnc", &sly).await;
        let allowed = async |mac: &Mac, cookie: &str| mac.call("GET", "/api/state", cookie, b"").await.json()["control"] == true;
        assert!(!allowed(&mac, &sly).await && mac.access.status().devices.iter().all(|d| !d.control));

        mac.access.set_control(&id, true);
        assert!(allowed(&mac, &sly).await && !allowed(&mac, &other).await);
        assert_eq!(mac.access.status().devices.iter().map(|d| d.control).collect::<Vec<_>>(), [true, false]);
        assert!(Access::load(&mac.dir).status().devices[0].control, "after a restart");
        assert_eq!(closed(&mac, "/api/control", &other).await.0, 4003);

        let others = mac.access.status().devices[1].id.clone();
        mac.access.set_control(&others, true);
        let mut stays = showing(&mac, &other).await;
        let mut phone = holding(&mac, &sly).await;
        let at = Instant::now();
        mac.access.set_control(&id, false);
        released(&mac.app.mac).await;
        assert!(at.elapsed() < Duration::from_millis(200), "{:?}", at.elapsed());
        assert_eq!(phone.end().await, 4003);
        mac.app.mac.until("one is left", |f| f.running() == 1).await;
        stays.say(json!({ "t": "key frame" })).await;
        assert!(stays.picture().await.1, "the other phone goes on");
        assert!(!allowed(&mac, &sly).await && !Access::load(&mac.dir).status().devices[0].control);
        assert_eq!(closed(&mac, "/api/control", &sly).await.0, 4003);

        // The file that still allows it must not come back.
        std::fs::create_dir_all(mac.dir.join("phones.part/in the way")).unwrap();
        mac.access.set_control(&others, false);
        assert_eq!(stays.end().await, 4003);
        assert!(Access::load(&mac.dir).status().devices.is_empty());
    }

    #[tokio::test]
    async fn the_picture_is_described_and_never_piles_up() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        let mut phone = line(&mac, &cookie).await;
        phone.say(json!({ "t": "show", "monitor": 1, "max": 1000 })).await;
        let (said, key, n) = phone.picture().await;
        let video = json!({ "t": "video", "codec": "avc1.42c032", "w": 1000, "h": 500, "monitor": 1, "x": 500., "y": 0., "pw": 1000., "ph": 500. });
        assert_eq!(said.last(), Some(&video));
        assert!(said[..said.len() - 1].iter().all(|s| *s == json!({ "t": "cursor", "x": 510., "y": 10. })), "{said:?}");
        assert!(key && n == 1);

        for _ in 0..20 { fake.change(); tokio::time::sleep(Duration::from_millis(5)).await; }
        while let Some(told) = phone.hear(200).await { assert!(!matches!(told, Told::Picture { .. }), "one until the first answer"); }
        phone.say(json!({ "t": "ack", "n": 1 })).await;
        assert_eq!(phone.picture().await.2, 2, "the newest one, and only that");
        fake.asks.lock().clear();
        phone.say(json!({ "t": "ack", "n": 2 })).await;
        let mut got = Vec::new();
        for _ in 0..60 {
            fake.change();
            if let Some(Told::Picture { n, .. }) = phone.hear(5).await { got.push(n); }
        }
        while let Some(Told::Picture { n, .. }) = phone.hear(100).await { got.push(n); }
        assert!((3..30).contains(&got.len()) && got.iter().copied().eq(3..3 + got.len() as u32), "{got:?}");
        assert!(fake.asks.lock().iter().all(|a| !a.key));

        phone.say(json!({ "t": "key frame" })).await;
        let (_, key, _) = phone.picture().await;
        assert!(key, "although the others were never answered");
        phone.say(json!({ "t": "show", "monitor": "all", "max": 1500 })).await;
        let (view, key, n) = phone.new_view().await;
        assert_eq!((&view["monitor"], &view["w"], &view["x"], &view["pw"], key), (&json!("all"), &json!(1500), &json!(0.), &json!(1500.), true));
        phone.say(json!({ "t": "ack", "n": n })).await;
        fake.displays.lock().pop();
        let (view, key, _) = phone.new_view().await;
        assert_eq!((&view["pw"], key), (&json!(1000.), true), "a display was taken away");
        assert_eq!(fake.running(), 1);
    }

    #[tokio::test]
    async fn a_picture_the_phone_keeps_is_followed_until_it_shows() {
        let (mac, cookie) = ready("OnePlus").await;
        let mut phone = showing(&mac, &cookie).await;
        // This phone shows a picture only when three more have arrived.
        let (mut n, mut last) = (1, 0);
        let at = Instant::now();
        while last < 1 {
            phone.say(json!({ "t": "got", "n": n })).await;
            if n > 3 { last = n - 3; phone.say(json!({ "t": "ack", "n": last })).await; }
            if last < 1 { n = phone.picture().await.2; }
        }
        // Windows' timers go in steps of 16 ms.
        let quick = Duration::from_millis(if cfg!(windows) { 400 } else { 130 });
        assert!(n == 4 && at.elapsed() < quick, "{n} after {:?}", at.elapsed());
        assert!(mac.app.mac.asks.lock().iter().skip(1).all(|a| a.again && !a.key));
    }

    #[tokio::test]
    async fn a_phone_that_shows_nothing_is_not_followed_for_ever() {
        let (mac, cookie) = ready("OnePlus").await;
        let mut phone = showing(&mac, &cookie).await;
        phone.say(json!({ "t": "got", "n": 1 })).await;
        let mut last = 1;
        while let Some(told) = phone.hear(600).await {
            if let Told::Picture { n, .. } = told { last = n; phone.say(json!({ "t": "got", "n": n })).await; }
        }
        assert!((20..150).contains(&last), "{last}");
    }

    #[tokio::test]
    async fn a_phone_that_plays_slowly_is_waited_for() {
        let (mac, cookie) = ready("OnePlus").await;
        let mut phone = showing(&mac, &cookie).await;
        phone.say(json!({ "t": "ack", "n": 1 })).await;
        // All arrive at once, and one is shown every 50 ms.
        let (mut got, mut shown, mut most, mut next) = (1, 1, 0, Instant::now());
        let end = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < end {
            mac.app.mac.change();
            if let Some(Told::Picture { n, .. }) = phone.hear(5).await { got = n; phone.say(json!({ "t": "got", "n": n })).await; }
            if next <= Instant::now() && shown < got { shown += 1; next = Instant::now() + Duration::from_millis(50); phone.say(json!({ "t": "ack", "n": shown })).await; }
            most = most.max(got - shown);
        }
        assert!(shown > 15 && most <= 9, "{most} waited, {shown} shown");
    }

    #[tokio::test]
    async fn a_still_screen_is_sharpened_and_then_costs_nothing() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        fake.size.store(5000, Ordering::SeqCst);
        let mut phone = showing(&mac, &cookie).await;
        phone.say(json!({ "t": "ack", "n": 1 })).await;
        for n in 2..6 {
            assert_eq!(phone.picture().await.2, n);
            phone.say(json!({ "t": "ack", "n": n })).await;
        }
        assert_eq!(phone.hear(1500).await, None, "sharp enough");
        assert!(fake.asks.lock()[1..].iter().all(|a| a.again && !a.key));
        fake.size.store(500, Ordering::SeqCst);
        fake.change();
        for n in [6, 7] {
            assert_eq!(phone.picture().await.2, n);
            phone.say(json!({ "t": "ack", "n": n })).await;
        }
        assert_eq!(phone.hear(1000).await, None, "nothing was left to add");
    }

    #[tokio::test]
    async fn pictures_that_were_lost_are_replaced() {
        let (mac, cookie) = ready("OnePlus").await;
        let mut phone = showing(&mac, &cookie).await;
        let at = Instant::now();
        let (_, key, n) = loop {
            phone.say(json!({ "t": "scroll", "dx": 0, "dy": 0 })).await;
            match phone.hear(100).await {
                Some(Told::Picture { key, n, .. }) => break ((), key, n),
                Some(Told::Closed(code)) => panic!("{code}"),
                _ => {}
            }
        };
        assert!(key && n == 2 && (3..5).contains(&at.elapsed().as_secs()));
        let rates: Vec<_> = mac.app.mac.asks.lock().iter().map(|a| a.rate).collect();
        assert_eq!(rates, [4_000_000, 2_000_000]);
    }

    #[tokio::test]
    async fn what_the_phone_does_happens_on_the_mac() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        let mut phone = showing(&mac, &cookie).await;
        for what in [
            json!({ "t": "key", "k": "⇧", "down": true }),
            json!({ "t": "down", "b": "left", "x": 600, "y": 20, "clicks": 2 }),
            json!({ "t": "nonsense" }), json!([1]), json!({ "t": "move", "x": "1", "y": null }),
            json!({ "t": "move", "x": 610.5, "y": 20 }),
            json!({ "t": "up", "b": "left", "x": 610.5, "y": 20 }),
            json!({ "t": "scroll", "dx": 1.5, "dy": -20 }),
            json!({ "t": "key", "k": "⇧", "down": false }),
            json!({ "t": "key", "k": "Space", "down": true }),
            json!({ "t": "key", "k": "Space", "down": false }),
            json!({ "t": "text", "s": "hé 🙂" }),
        ] { phone.say(what).await; }
        fake.until("everything was done", |f| f.said.lock().len() == 10).await;
        let said = fake.said();
        let kinds: Vec<_> = said.iter().map(|e| match e {
            Event::Mouse { act, button, at, clicks, .. } => format!("{act:?} {button:?} {at:?} {clicks}"),
            Event::Scroll { dx, dy, .. } => format!("scroll {dx} {dy}"),
            Event::Key { code, down, .. } => format!("key {} {down}", ["⇧", "Space"].into_iter().find(|name| key_code(name) == *code).unwrap_or("?")),
            Event::Text(text) => text.clone(),
        }).collect();
        assert_eq!(kinds, [
            "key ⇧ true", "Move None (100.0, 20.0) 0", "Down Some(Left) (100.0, 20.0) 2", "Move Some(Left) (110.5, 20.0) 0",
            "Up Some(Left) (110.5, 20.0) 2", "scroll 1 -20", "key ⇧ false", "key Space true", "key Space false", "hé 🙂",
        ].iter().map(ToString::to_string).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn the_phone_hears_once_when_the_program_in_front_gets_nothing() {
        let (mac, cookie) = ready("OnePlus").await;
        let mut phone = showing(&mac, &cookie).await;
        for _ in 0..2 {
            set(&mac.app.mac.refused, true);
            let mut told = 0;
            let end = Instant::now() + Duration::from_millis(1300);
            while Instant::now() < end {
                if let Some(Told::Say(what)) = phone.hear(100).await && what == json!({ "t": "refused" }) { told += 1; }
            }
            assert_eq!(told, 1);
            set(&mac.app.mac.refused, false);
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
    }

    /// The mouse button and a key are down.
    async fn holding(mac: &Mac, cookie: &str) -> Line {
        let mut phone = showing(mac, cookie).await;
        phone.say(json!({ "t": "down", "b": "right", "x": 600, "y": 20 })).await;
        phone.say(json!({ "t": "key", "k": "a", "down": true })).await;
        mac.app.mac.until("both were held", |f| f.said.lock().len() == 3).await;
        mac.app.mac.said();
        phone
    }

    async fn released(fake: &FakeMac) {
        fake.until("everything was let go", |f| f.said.lock().len() == 2).await;
        let said = fake.said();
        assert!(matches!(said[0], Event::Mouse { act: Act::Up, button: Some(Button::Right), .. }), "{said:?}");
        assert!(matches!(said[1], Event::Key { code: key, down: false, .. } if key == key_code("a")), "{said:?}");
    }

    #[tokio::test]
    async fn everything_stops_when_the_phone_rests_or_leaves() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;

        let mut phone = holding(&mac, &cookie).await;
        phone.say(json!({ "t": "rest" })).await;
        released(fake).await;
        fake.until("the recording stopped", |f| f.running() == 0).await;
        phone.say(json!({ "t": "move", "x": 1, "y": 1 })).await;
        assert_eq!(phone.hear(700).await, None);
        assert_eq!((fake.said(), fake.running()), (vec![], 0));
        phone.say(json!({ "t": "go" })).await;
        let (said, key, _) = phone.picture().await;
        assert!(key && said.iter().any(|s| s["t"] == "video") && fake.running() == 1);

        phone.say(json!({ "t": "rest" })).await;
        phone.say(json!({ "t": "go" })).await;
        phone.say(json!({ "t": "rest" })).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.running(), 0, "also when it had only begun to start");
        drop(phone);

        for how in ["closes", "vanishes"] {
            let mut phone = holding(&mac, &cookie).await;
            if how == "closes" { phone.0.close(None).await.unwrap(); }
            drop(phone);
            released(fake).await;
            fake.until("the recording stopped", |f| f.running() == 0).await;
        }

        let phone = holding(&mac, &cookie).await;
        let at = Instant::now();
        while fake.said.lock().is_empty() && at.elapsed() < Duration::from_secs(7) { tokio::time::sleep(Duration::from_millis(20)).await; }
        assert!((4900..5500).contains(&at.elapsed().as_millis()), "{:?}", at.elapsed());
        released(fake).await;
        assert_eq!(fake.running(), 1, "a phone that only watches stays");
        drop(phone);
        fake.until("the recording stopped", |f| f.running() == 0).await;

        let mut phone = holding(&mac, &cookie).await;
        let at = Instant::now();
        mac.access.remove(&mac.access.status().devices[0].id);
        released(fake).await;
        fake.until("the recording stopped", |f| f.running() == 0).await;
        assert!(at.elapsed() < Duration::from_millis(200), "{:?}", at.elapsed());
        phone.end().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_phone_that_never_pauses_is_still_cut_off() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        set(&fake.slow, true);
        for (stop, code) in [(false, 4004), (true, 4005)] {
            let (mut to_mac, mut from_mac) = showing(&mac, &cookie).await.0.split();
            let flood = tokio::spawn(async move {
                while to_mac.feed(Message::text(r#"{"t":"key","k":"a","down":true}"#)).await.is_ok() {}
            });
            fake.until("it is busy", |f| f.said.lock().len() > 300).await;
            if stop { fake.shot(Shot::Stopped { by_user: true }); } else { set(&fake.locked, true); }
            let end = timeout(Duration::from_secs(2), async {
                loop { if let Message::Close(why) = from_mac.next().await.unwrap().unwrap() { break why.unwrap().code; } }
            }).await.expect("still open");
            assert_eq!(u16::from(end), code);
            fake.until("the recording stopped", |f| f.running() == 0).await;
            set(&fake.locked, false);
            flood.abort();
            fake.said();
        }
    }

    #[tokio::test]
    async fn a_long_text_ends_with_the_lock() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        set(&fake.lock_when_typed, true);
        showing(&mac, &cookie).await.say(json!({ "t": "text", "s": "a".repeat(900_000) })).await;
        fake.until("it was locked", |f| on(&f.locked)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(fake.said().len() < 100);
    }

    #[tokio::test]
    async fn an_approval_that_just_opened_is_not_answered_by_accident() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        let mut phone = showing(&mac, &cookie).await;
        let mut events = async |asking, said: &[Value]| {
            *fake.asking.lock() = asking;
            for what in said { phone.say(what.clone()).await; }
            phone.say(json!({ "t": "scroll", "dx": 0, "dy": 5 })).await;
            fake.until("it was heard", |f| f.said.lock().iter().any(|e| matches!(e, Event::Scroll { .. }))).await;
            fake.said().len() - 1
        };
        let key = |down| json!({ "t": "key", "k": "Return", "down": down });
        let click = |t: &str| json!({ "t": t, "b": "left", "x": 600, "y": 20 });
        let (new, old) = (Some(Duration::from_millis(300)), Some(Duration::from_secs(9)));
        for asking in [new, old] {
            assert_eq!(events(asking, &[key(true), key(false), json!({ "t": "text", "s": "done\n" })]).await, 0);
        }
        assert_eq!(events(new, &[click("down"), click("up")]).await, 0);
        assert_eq!(events(old, &[click("down"), click("up")]).await, 3, "by now it was seen");
        assert_eq!(events(None, &[key(true), key(false)]).await, 2);
    }

    #[tokio::test]
    async fn only_one_recording_starts_at_a_time() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        let mut phone = line(&mac, &cookie).await;
        for n in 0..500 { phone.say(json!({ "t": "show", "monitor": 1, "max": 400 + n })).await; }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!((1..5).contains(&fake.starts()), "{}", fake.starts());
        assert_eq!(fake.running(), 1);
        let (said, ..) = phone.picture().await;
        assert_eq!(said.last().unwrap()["w"], 900 - 900 % 2, "the newest wish");
    }

    #[tokio::test]
    async fn pictures_do_not_pile_up_for_a_phone_that_only_says_it_saw_them() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        fake.size.store(1_000_000, Ordering::SeqCst);
        let mut phone = showing(&mac, &cookie).await;
        for n in 1..200 {
            phone.say(json!({ "t": "ack", "n": n })).await;
            fake.change();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let made = fake.asks.lock().len();
        assert!((3..20).contains(&made), "{made}");
        assert!(matches!(phone.picture().await, (_, _, 2)), "it can still catch up");
    }

    #[tokio::test]
    async fn a_button_is_let_go_also_before_there_is_a_picture() {
        let (mac, cookie) = ready("OnePlus").await;
        let mut phone = line(&mac, &cookie).await;
        phone.say(json!({ "t": "down", "b": "left", "x": 600, "y": 20 })).await;
        for _ in 0..60 {
            assert!(phone.hear(100).await.is_none());
            if matches!(mac.app.mac.said.lock().last(), Some(Event::Mouse { act: Act::Up, .. })) { return; }
        }
        panic!("still down");
    }

    #[tokio::test]
    async fn a_new_session_replaces_the_old_one_of_that_phone_only() {
        let (mac, first) = ready("First").await;
        let second = mac.pair("Second").await;
        mac.access.set_control(&mac.access.visitor(Some(&format!("dive={second}"))).ok().unwrap().id, true);
        let mut other = showing(&mac, &second).await;
        let mut old = holding(&mac, &first).await;
        let mut new = showing(&mac, &first).await;
        assert_eq!(old.end().await, 4002);
        released(&mac.app.mac).await;
        mac.app.mac.until("two are left", |f| f.running() == 2).await;
        new.say(json!({ "t": "key frame" })).await;
        assert!(new.picture().await.1);
        other.say(json!({ "t": "key frame" })).await;
        assert!(other.picture().await.1);
    }

    #[tokio::test]
    async fn the_cursor_is_told_when_the_mac_moves_it() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        let mut phone = showing(&mac, &cookie).await;
        while phone.hear(200).await.is_some() {}
        phone.say(json!({ "t": "move", "x": 700, "y": 30 })).await;
        assert_eq!(phone.hear(400).await, None, "the phone knows where it put it");
        *fake.cursor.lock() = (-100., 40.);
        assert_eq!(phone.hear(200).await, Some(Told::Say(json!({ "t": "cursor", "x": 400., "y": 40. }))));
        assert_eq!(phone.hear(300).await, None);
    }

    #[tokio::test]
    async fn a_recording_that_ends_is_started_again_unless_someone_stopped_it() {
        let (mac, cookie) = ready("OnePlus").await;
        let fake = &mac.app.mac;
        let mut phone = showing(&mac, &cookie).await;
        fake.shot(Shot::Stopped { by_user: false });
        let (said, key, _) = phone.picture().await;
        assert!(key && said.iter().any(|s| s["t"] == "video") && fake.running() == 1);
        fake.shot(Shot::Stopped { by_user: true });
        assert_eq!(phone.end().await, 4005);
        fake.until("the recording stopped", |f| f.running() == 0).await;

        set(&fake.broken, true);
        let before = fake.starts();
        let mut phone = line(&mac, &cookie).await;
        phone.say(json!({ "t": "show", "monitor": 1 })).await;
        let end = loop {
            if let Message::Close(why) = timeout(Duration::from_secs(6), phone.0.next()).await.unwrap().unwrap().unwrap() { break why.unwrap(); }
        };
        assert_eq!((end.code.into(), end.reason.as_str(), fake.starts() - before), (1011, "Switch the display on.", 5));
    }
}

mod talk {
    use super::*;
    use buadive_voice::{SimpleVad, TranscribeEngine, VadEngine};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    struct Taken { id: String, spoken: Option<live::Spoken>, pcm: Vec<u8>, known: Option<mpsc::Receiver<String>> }

    /// Stands in for the queue and the speech model.
    #[derive(Default)]
    pub struct Facts {
        locked: AtomicBool,
        busy: AtomicBool,
        full: AtomicBool,
        /// The speech model finds no words.
        silent: AtomicBool,
        /// Or always these.
        words: Mutex<Option<String>>,
        /// How long the speech model takes, in milliseconds.
        slow: AtomicUsize,
        asked: Mutex<Vec<Vec<u8>>>,
        at_once: AtomicUsize,
        taken: Mutex<Vec<Taken>>,
        over: Mutex<Vec<live::Spoken>>,
        /// The real ones instead, from this folder.
        pack: Mutex<Option<PathBuf>>,
        model: Mutex<Option<TranscribeEngine>>,
    }

    #[derive(Clone, Default)]
    pub struct FakeEars(Arc<Facts>);

    impl std::ops::Deref for FakeEars {
        type Target = Facts;
        fn deref(&self) -> &Facts { &self.0 }
    }

    impl live::Ears for FakeEars {
        fn locked(&self) -> bool { self.locked.load(Ordering::SeqCst) }
        fn detector(&self) -> VadEngine {
            match &*self.pack.lock() {
                Some(pack) => VadEngine::load_or_fallback(&pack.join("silero_vad.onnx"), 1000, 32),
                None => VadEngine::Fallback(SimpleVad::new(1000, 32)),
            }
        }
        fn busy(&self) -> bool { self.busy.load(Ordering::SeqCst) }
        fn preview(&self, pcm: &[u8]) -> Option<String> {
            assert_eq!(self.at_once.fetch_add(1, Ordering::SeqCst), 0, "one at a time");
            self.asked.lock().push(pcm.to_vec());
            std::thread::sleep(Duration::from_millis(self.slow.load(Ordering::SeqCst) as u64));
            let words = match &mut *self.model.lock() {
                Some(model) => model.transcribe(&floats(pcm)).ok(),
                None if self.silent.load(Ordering::SeqCst) => Some(String::new()),
                None => self.words.lock().clone().or_else(|| Some(format!(" {} bytes ", pcm.len()))),
            };
            self.at_once.fetch_sub(1, Ordering::SeqCst);
            words
        }
        fn over(&self, spoken: live::Spoken) { self.over.lock().push(spoken); }
        fn knows(&self, id: &str) -> bool { self.taken.lock().iter().any(|t| t.id == id) }
        fn take(&self, _: &str, id: &str, spoken: Option<live::Spoken>, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<(), Reply> {
            if self.full.load(Ordering::SeqCst) { return Err(Reply::error("429 Too Many Requests", "Enough")); }
            self.taken.lock().push(Taken { id: id.into(), spoken, pcm: pcm.into(), known });
            Ok(())
        }
    }

    fn floats(pcm: &[u8]) -> Vec<f32> {
        pcm.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.).collect()
    }

    /// Sound of this loudness. 1 is quiet.
    fn sound(seconds: f64, loud: i16) -> Vec<i16> {
        (0..(seconds * 16_000.) as i32).map(|n| if n % 13 < 6 { loud } else { -loud }).collect()
    }

    struct Line { socket: WebSocketStream<TcpStream>, sent: usize }

    impl Line {
        async fn open(mac: &Mac, cookie: &str) -> Self {
            Self { socket: mac.socket("/api/live", cookie).await, sent: 0 }
        }

        async fn raw(&mut self, number: usize, sound: &[u8]) {
            let _ = self.socket.send(Message::binary([&(number as u32).to_be_bytes(), sound].concat())).await;
        }

        async fn sound(&mut self, sound: &[i16]) {
            for part in sound.chunks(1600) {
                self.raw(self.sent, &part.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>()).await;
                self.sent += part.len();
            }
        }

        async fn take(&mut self, id: &str, from: u64, to: u64) -> Value {
            self.socket.send(Message::text(json!({ "t": "take", "id": id, "from": from, "to": to }).to_string())).await.unwrap();
            loop {
                let told = self.hear(2000).await.expect("no answer");
                if told["id"] == id { return told; }
            }
        }

        /// What the Mac says next. A number is what it closed with.
        async fn hear(&mut self, wait: u64) -> Option<Value> {
            timeout(Duration::from_millis(wait), async {
                loop {
                    match self.socket.next().await {
                        Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
                        Some(Ok(Message::Close(why))) => return json!(why.map_or(0, |w| w.code.into())),
                        Some(Ok(_)) => {}
                        other => panic!("{other:?}"),
                    }
                }
            }).await.ok()
        }

        async fn next(&mut self, kind: &str) -> Value {
            loop {
                let told = self.hear(3000).await.unwrap_or_else(|| panic!("no {kind}"));
                if told["t"] == kind { return told; }
                assert!(!told.is_number(), "closed with {told}");
            }
        }

        async fn end(&mut self) -> u64 {
            loop {
                if let Some(code) = self.hear(1500).await.expect("still open").as_u64() { return code; }
            }
        }
    }

    async fn ready() -> (Mac, String, FakeEars) {
        let mac = Mac::new(PhoneMode::Tailscale);
        let cookie = mac.pair("OnePlus").await;
        let ears = mac.app.ears.clone();
        (mac, cookie, ears)
    }

    #[tokio::test]
    async fn a_sentence_becomes_a_message_without_being_written_down_twice() {
        let (mac, cookie, ears) = ready().await;
        let mut phone = Line::open(&mac, &cookie).await;
        phone.sound(&sound(1., 1)).await;
        phone.sound(&sound(2., 3000)).await;
        let words = phone.next("words").await;
        assert_eq!((&words["from"], words["text"].as_str().unwrap().ends_with(" bytes")), (&json!(0), true));
        phone.sound(&sound(0.5, 1)).await;
        assert_eq!(phone.next("words").await["from"], 0);
        phone.sound(&sound(0.5, 1)).await;
        let at = phone.next("pause").await["at"].as_u64().unwrap();
        assert!((48_000 + 5120..48_000 + 5632).contains(&at), "{at}");

        assert_eq!(phone.take("a", 0, at).await, json!({ "t": "taken", "id": "a" }));
        assert_eq!(phone.take("a", 0, at).await, json!({ "t": "taken", "id": "a" }), "its sound is gone, but it is known");
        let first = ears.taken.lock().remove(0);
        assert!((38_000 * 2..43_008 * 2).contains(&first.pcm.len()), "a second of quiet is left out: {}", first.pcm.len());
        assert_eq!(first.known.unwrap().recv().unwrap().trim(), format!("{} bytes", first.pcm.len()));
        assert_eq!(ears.asked.lock().iter().filter(|pcm| **pcm == first.pcm).count(), 1);
        assert_eq!(phone.hear(300).await, None);

        // Finished by hand in the middle of a word: nobody has heard exactly this yet.
        phone.sound(&sound(1.5, 3000)).await;
        assert_eq!(phone.next("words").await["from"], at);
        let end = phone.sent as u64;
        assert_eq!(phone.take("b", at, end - 100).await["t"], "taken");
        assert!(ears.taken.lock()[0].known.is_none());
        for (from, to) in [(0, at), (at, end - 100), (end - 100, end + 1), (end, end), (end, 5)] {
            let refused = phone.take("c", from, to).await;
            assert_eq!((&refused["t"], &refused["status"]), (&json!("refused"), &json!(410)), "{from} {to}");
        }
        ears.full.store(true, Ordering::SeqCst);
        assert_eq!(phone.take("d", end - 100, end).await, json!({ "t": "refused", "id": "d", "status": 429, "error": "Enough" }));
        ears.full.store(false, Ordering::SeqCst);
        assert_eq!(phone.take("d", end - 100, end).await["t"], "taken", "a refused one may be sent again");
    }

    #[tokio::test]
    async fn a_held_recording_is_taken_whole_and_nobody_listens_before() {
        let (mac, cookie, ears) = ready().await;
        let mut phone = Line { socket: mac.socket("/api/live?held", &cookie).await, sent: 0 };
        // A soft word, a long pause and a loud one: Live would make two sentences of it and doubt the first.
        for (seconds, loud) in [(1., 1), (0.1, 3000), (1.5, 1), (2., 3000), (0.3, 1)] { phone.sound(&sound(seconds, loud)).await; }
        assert_eq!(phone.hear(1200).await, None, "no pauses and no words");
        let end = phone.sent as u64;
        assert_eq!(phone.take("a", 0, end).await, json!({ "t": "taken", "id": "a" }));
        let taken = ears.taken.lock().remove(0);
        assert_eq!((taken.pcm.len() as u64, taken.known.is_none(), taken.spoken), (end * 2, true, None), "with its quiet start");
        assert_eq!(ears.asked.lock().len(), 0, "the speech model was never asked");

        // Let go of without sending: the Mac has heard it and keeps nothing.
        let mut phone = Line { socket: mac.socket("/api/live?held", &cookie).await, sent: 0 };
        phone.sound(&sound(2., 3000)).await;
        drop(phone);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!((ears.taken.lock().len(), ears.asked.lock().len()), (0, 0));
    }

    #[tokio::test]
    async fn words_on_their_way_go_along_with_the_message() {
        let (mac, cookie, ears) = ready().await;
        ears.slow.store(700, Ordering::SeqCst);
        let mut phone = Line::open(&mac, &cookie).await;
        phone.sound(&sound(0.5, 3000)).await;
        phone.sound(&sound(0.9, 1)).await;
        let at = phone.next("pause").await["at"].as_u64().unwrap();
        assert_eq!(phone.take("a", 0, at + 1).await["t"], "taken");
        let taken = ears.taken.lock().remove(0);
        assert_eq!(ears.at_once.load(Ordering::SeqCst), 1, "still at it");
        drop(phone);
        let words = tokio::task::spawn_blocking(move || taken.known.unwrap().recv()).await.unwrap();
        assert_eq!(words.unwrap().trim(), format!("{} bytes", taken.pcm.len() - 2), "one sample more is no other sentence, also when the phone leaves");
    }

    #[tokio::test]
    async fn a_sentence_is_sent_while_the_next_one_is_said() {
        let (mac, cookie, ears) = ready().await;
        let mut phone = Line::open(&mac, &cookie).await;
        *ears.words.lock() = Some("Check my email.".into());
        phone.sound(&sound(1., 3000)).await;
        phone.sound(&sound(0.4, 1)).await;
        assert_eq!(phone.next("words").await["text"], "Check my email.");
        assert_eq!(phone.hear(600).await, None);
        *ears.words.lock() = Some("Check my email. There should be".into());
        phone.sound(&sound(0.9, 3000)).await;
        // The phone never shows the next sentence as part of this one.
        let at = phone.hear(2000).await.unwrap();
        assert_eq!(at["t"], "pause", "{at}");
        let at = at["at"].as_u64().unwrap();
        assert!((16_000..16_000 + 6400).contains(&at), "{at}");
        assert_eq!(phone.take("a", 0, at).await["t"], "taken");
        *ears.words.lock() = Some("There should be one.".into());
        phone.sound(&sound(0.3, 3000)).await;
        let next = phone.next("words").await;
        assert_eq!((&next["from"], &next["text"]), (&json!(at), &json!("There should be one.")));
        phone.sound(&sound(0.6, 1)).await;
        assert!(phone.next("pause").await["at"].as_u64().unwrap() > at);
        assert_eq!(ears.taken.lock()[0].pcm.len() as u64, at * 2, "nothing is lost between them");
        let end = phone.sent as u64;
        assert_eq!(phone.take("b", at, end).await["t"], "taken");
        let first = ears.taken.lock()[0].spoken.unwrap();
        assert_eq!(ears.taken.lock()[1].spoken, Some(first), "one request");
        assert_eq!(*ears.over.lock(), [], "it may still grow");
        phone.sound(&sound(1., 1)).await;
        phone.sound(&sound(1., 3000)).await;
        phone.next("words").await;
        assert_eq!(*ears.over.lock(), [first]);
        let (from, end) = (end, phone.sent as u64);
        assert_eq!(phone.take("c", from, end).await["t"], "taken");
        assert_eq!(ears.taken.lock()[2].spoken, Some((first.0, 1)));
        drop(phone);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(*ears.over.lock(), [first, (first.0, 1)], "also when the phone leaves");
    }

    #[tokio::test]
    async fn a_noise_the_speech_model_finds_no_words_in_is_no_sentence() {
        let (mac, cookie, ears) = ready().await;
        ears.silent.store(true, Ordering::SeqCst);
        let mut phone = Line::open(&mac, &cookie).await;
        phone.sound(&sound(0.5, 3000)).await;
        phone.sound(&sound(0.5, 1)).await;
        assert_eq!(phone.hear(300).await, None);
        phone.sound(&sound(1., 1)).await;
        assert_eq!(phone.hear(300).await, None);
        ears.silent.store(false, Ordering::SeqCst);
        phone.sound(&sound(0.5, 3000)).await;
        phone.sound(&sound(1., 1)).await;
        let at = phone.next("pause").await["at"].as_u64().unwrap();
        assert_eq!(phone.take("a", 0, at).await["t"], "taken");
        assert!(ears.taken.lock()[0].pcm.len() < 2 * 16_000 * 2, "only the words");
    }

    #[tokio::test]
    async fn previews_wait_for_real_messages_and_for_a_slow_model() {
        let (mac, cookie, ears) = ready().await;
        ears.busy.store(true, Ordering::SeqCst);
        let mut phone = Line::open(&mac, &cookie).await;
        phone.sound(&sound(2., 3000)).await;
        assert_eq!(phone.hear(500).await, None);
        assert_eq!(ears.asked.lock().len(), 0);
        ears.busy.store(false, Ordering::SeqCst);
        ears.slow.store(500, Ordering::SeqCst);
        for _ in 0..25 {
            phone.sound(&sound(0.1, 3000)).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let asked = ears.asked.lock().len();
        assert!((2..=3).contains(&asked), "{asked} in 2.5 s, each half a second and then a rest");
    }

    #[tokio::test]
    async fn live_ends_with_the_lock_the_phone_and_a_newer_one() {
        let (mac, cookie, ears) = ready().await;
        ears.locked.store(true, Ordering::SeqCst);
        assert_eq!(Line::open(&mac, &cookie).await.end().await, 4004);
        ears.locked.store(false, Ordering::SeqCst);
        let mut phone = Line::open(&mac, &cookie).await;
        phone.sound(&sound(1., 3000)).await;
        ears.locked.store(true, Ordering::SeqCst);
        assert_eq!(phone.end().await, 4004);
        ears.locked.store(false, Ordering::SeqCst);

        let second = mac.pair("Second").await;
        let mut other = Line::open(&mac, &second).await;
        let mut old = Line::open(&mac, &cookie).await;
        old.sound(&sound(0.2, 1)).await;
        let mut new = Line::open(&mac, &cookie).await;
        assert_eq!(old.end().await, 4002);
        for phone in [&mut other, &mut new] {
            phone.sound(&sound(0.5, 3000)).await;
            phone.sound(&sound(1., 1)).await;
            phone.next("pause").await;
        }
        let id = mac.access.status().devices.iter().find(|d| d.name == "OnePlus").unwrap().id.clone();
        let at = Instant::now();
        mac.access.remove(&id);
        new.end().await;
        assert!(at.elapsed() < Duration::from_secs(1));
        assert!(other.take("a", 0, 100).await["t"] == "taken", "the other phone stays");
    }

    #[tokio::test]
    async fn a_phone_that_breaks_the_rules_is_let_go() {
        let (mac, cookie, _) = ready().await;
        for (what, number, sound) in [("half a sample", 0, &[1, 2, 3][..]), ("a gap", 1601, &[0, 0]), ("a repeat", 0, &[0, 0])] {
            let mut phone = Line::open(&mac, &cookie).await;
            phone.sound(&sound_of_quiet()).await;
            phone.raw(number, sound).await;
            assert_eq!(phone.end().await, 1008, "{what}");
        }
        for bad in [Message::binary(vec![0, 0]), Message::text("nonsense"), Message::text("{\"t\":\"take\",\"id\":\"a\",\"from\":-1,\"to\":2}")] {
            let mut phone = Line::open(&mac, &cookie).await;
            phone.socket.send(bad.clone()).await.unwrap();
            assert_eq!(phone.end().await, 1008, "{bad}");
        }
        let mut phone = Line::open(&mac, &cookie).await;
        let at = Instant::now();
        phone.sound(&sound(119., 1)).await;
        assert_eq!(phone.hear(300).await, None, "a phone may catch up");
        phone.sound(&sound(10., 1)).await;
        assert_eq!(phone.end().await, 1008);
        assert!(at.elapsed() < Duration::from_secs(8), "{:?}", at.elapsed());
    }

    fn sound_of_quiet() -> Vec<i16> { sound(0.1, 1) }

    fn pack() -> PathBuf { std::env::var_os("BUADIVE_VOICE_PACK").expect("set BUADIVE_VOICE_PACK to a folder with the voice pack").into() }

    /// Spoken into a file, never aloud, without the quiet around it.
    fn say(dir: &std::path::Path, voice: &str, text: &str) -> Vec<i16> {
        let (aiff, wav) = (dir.join("said.aiff"), dir.join("said.wav"));
        assert!(std::process::Command::new("/usr/bin/say").args(["-v", voice, "-o"]).arg(&aiff).arg(text).status().unwrap().success());
        assert!(std::process::Command::new("/usr/bin/afconvert").args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"]).arg(&aiff).arg(&wav).status().unwrap().success());
        let file = std::fs::read(&wav).unwrap();
        let data = file.windows(4).position(|w| w == b"data").unwrap() + 8;
        let all: Vec<i16> = file[data..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let loud = |s: &i16| s.unsigned_abs() > 200;
        all[all.iter().position(loud).unwrap()..=all.iter().rposition(loud).unwrap()].to_vec()
    }

    /// The pauses the Mac tells about while this is spoken at normal speed, and how long after the last word.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs BUADIVE_VOICE_PACK, a folder with the voice pack"]
    async fn real_speech_is_cut_at_its_pauses_only() {
        let (mac, _, ears) = ready().await;
        *ears.pack.lock() = Some(pack());
        let mut lines = JoinSet::new();
        let mac = Arc::new(mac);
        for voice in ["Samantha", "Daniel"] {
            for noise in [0., 0.03, 0.1] {
                let cookie = mac.pair(&format!("{voice} {noise}")).await;
                let (mut all, mut words) = (sound(1., 1), Vec::new());
                for (text, gap) in [("Open the mail app", 0.3), ("and find the message from Anna", 1.), ("Reply that Thursday works", 0.6),
                    ("and add it to my calendar", 2.), ("Stop.", 1.), ("Then play some quiet music", 2.)] {
                    all.extend(say(&mac.dir, voice, text));
                    words.push((all.len(), gap));
                    all.extend(sound(gap, 1));
                }
                // Reproducible hiss, as loud as this part of the speech.
                let loud = (all.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / all.len() as f64).sqrt();
                let mut dice = 1u32;
                for s in &mut all {
                    dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *s = s.saturating_add(((f64::from(dice) / f64::from(u32::MAX) - 0.5) * 3.4 * loud * noise) as i16);
                }
                let mac = Arc::clone(&mac);
                lines.spawn(async move {
                    let mut phone = Line::open(&mac, &cookie).await;
                    let started = Instant::now();
                    let mut cuts = Vec::new();
                    for (n, part) in all.chunks(1600).enumerate() {
                        let due = Duration::from_millis(100 * (n as u64 + 1));
                        while let Some(told) = phone.hear(due.saturating_sub(started.elapsed()).as_millis() as u64).await {
                            if told["t"] == "pause" { cuts.push((told["at"].as_u64().unwrap() as usize, started.elapsed())); }
                        }
                        phone.sound(part).await;
                    }
                    let ends: Vec<_> = words.iter().filter(|(_, gap)| *gap >= 1.).map(|(at, _)| *at).collect();
                    println!("{voice}, noise {noise}: cut {:?} after the last word, told {:?} after it",
                        cuts.iter().zip(&ends).map(|((at, _), end)| format!("{:.2}", (*at as f64 - *end as f64) / 16_000.)).collect::<Vec<_>>(),
                        cuts.iter().zip(&ends).map(|((_, when), end)| format!("{:.2}", when.as_secs_f64() - *end as f64 / 16_000.)).collect::<Vec<_>>());
                    assert_eq!(cuts.len(), ends.len(), "{cuts:?} {ends:?}");
                    for ((at, when), end) in cuts.iter().zip(&ends) {
                        assert!((*end..end + 12_000).contains(at), "{at} {end}");
                        assert!(when.as_secs_f64() - (*end as f64 / 16_000.) < 1.2);
                    }
                });
            }
        }
        while let Some(done) = lines.join_next().await { done.unwrap(); }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs BUADIVE_VOICE_PACK, a folder with the voice pack and Moonshine"]
    async fn a_real_sentence_is_understood_while_it_is_said() {
        let (mac, cookie, ears) = ready().await;
        let pack = pack();
        let model = TranscribeEngine::load(&pack.join(buadive_core::paths::TRANSCRIBE_LIB), &pack.join(buadive_core::SpeechModel::Moonshine.file_name()), 4, false).unwrap();
        (*ears.model.lock(), *ears.pack.lock()) = (Some(model), Some(pack));
        let said = say(&mac.dir, "Samantha", "Open the calendar and move the meeting with Anna to Thursday afternoon.");
        let mut phone = Line::open(&mac, &cookie).await;
        let started = Instant::now();
        let mut at = None;
        for (n, part) in [sound(0.5, 1), said.clone(), sound(2., 1)].concat().chunks(1600).enumerate() {
            let due = Duration::from_millis(100 * (n as u64 + 1));
            while let Some(told) = phone.hear(due.saturating_sub(started.elapsed()).as_millis() as u64).await {
                println!("{:.2} s: {told}", started.elapsed().as_secs_f64());
                if told["t"] == "pause" { at = told["at"].as_u64(); break; }
            }
            if at.is_some() { break; }
            phone.sound(part).await;
        }
        assert_eq!(phone.take("a", 0, at.unwrap()).await["t"], "taken");
        let taken = ears.taken.lock().remove(0);
        let known = taken.known.map(|known| known.recv().unwrap());
        println!("the last word ended at {:.2} s, the final words were there at {:.2} s: {known:?}", 0.5 + said.len() as f64 / 16_000., started.elapsed().as_secs_f64());
        let asked = Instant::now();
        let words = ears.model.lock().as_mut().unwrap().transcribe(&floats(&taken.pcm)).unwrap();
        println!("writing it down alone takes {:.2} s", asked.elapsed().as_secs_f64());
        assert_eq!(known, Some(words.clone()));
        let words = words.to_lowercase();
        for word in ["calendar", "meeting", "thursday", "afternoon"] { assert!(words.contains(word), "{words}"); }
    }
}
