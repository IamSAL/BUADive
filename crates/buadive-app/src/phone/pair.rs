//! Which phones may use Dive, and how a new one gets in.
use super::setup::{Asking, Code, Device, Problem, Status};
use super::actions::QUEUE;
use super::{Answer, Reply};
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buadive_core::DEVICE;
use parking_lot::Mutex;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;

const CODE_LIFE: Duration = Duration::from_secs(5 * 60);
const HANDOFF_LIFE: Duration = Duration::from_secs(10 * 60);
const ASKING_LIFE: Duration = Duration::from_secs(2 * 60);
/// Another computer's page may put so many questions on this screen in `ASKED_LIFE`.
const MAX_ASKED: usize = 5;
const ASKED_LIFE: Duration = Duration::from_secs(10 * 60);
/// How long the Phone tab may go without looking before it counts as closed.
const LOOKING: Duration = Duration::from_secs(10);
const WRONG_LIFE: Duration = Duration::from_secs(60);
const MAX_WRONG: u32 = 10;
/// Browser and app on the same phone, with room for reinstalling the app.
const MAX_TOKENS: usize = 5;
/// A phone still counts as connected this long after its last connection ended, so losing the network
/// for a moment changes nothing.
const AWAY: Duration = if cfg!(test) { Duration::from_millis(400) } else { Duration::from_secs(5 * 60) };
const MAX_REMOVED: usize = 100;
const SAVE_LAST_USED: i64 = 5 * 60 * 1000;

#[derive(Clone, Serialize, Deserialize)]
struct Paired {
    id: String,
    name: String,
    added: i64,
    last_used: Option<i64>,
    /// SHA-256 of each cookie this phone holds: its browser's and its Android app's.
    tokens: Vec<String>,
    /// It may use the mouse and keyboard. On a Mac it has signed in once with the Mac's own name and
    /// password, on a PC the user has turned this on in the Phone tab.
    #[serde(default)]
    control: bool,
    /// Other computers whose page may act for this phone.
    #[serde(default)]
    homes: Vec<String>,
}

impl Paired {
    /// `old` is the cookie a new one is for. It makes room first, so the phone's other apps stay connected.
    fn add(&mut self, token: String, old: Option<&str>, home: Option<String>) {
        if self.tokens.len() == MAX_TOKENS {
            self.tokens.remove(self.tokens.iter().position(|t| Some(&**t) == old).unwrap_or(1));
        }
        self.tokens.push(token);
        self.homes.extend(home.filter(|home| !self.homes.contains(home)));
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Book {
    phones: Vec<Paired>,
    /// Cookies of removed phones, so those phones can say why they no longer work.
    removed: Vec<String>,
}

/// `Instant` stands still while a Mac sleeps and the clock can be set back, so whichever ends first counts.
#[derive(Clone, Copy)]
struct Until(Instant, SystemTime);

impl Until {
    fn after(life: Duration) -> Self {
        Self(Instant::now() + life, SystemTime::now() + life)
    }

    fn left(&self) -> Duration {
        self.0.saturating_duration_since(Instant::now()).min(self.1.duration_since(SystemTime::now()).unwrap_or_default())
    }

    fn passed(&self) -> bool {
        self.left().is_zero()
    }
}

struct Ask {
    id: String,
    name: String,
    number: u8,
    allowed: Option<bool>,
    until: Until,
    /// The other computer whose page asks.
    page: Option<String>,
    /// The phone is paired already and only that page is new.
    phone: Option<Visitor>,
}

struct Handoff {
    code: String,
    phone: String,
    until: Until,
}

#[derive(Default)]
struct Inner {
    book: Book,
    saved_at: i64,
    /// The file still has what was taken from a phone.
    stale: bool,
    base: Option<String>,
    problem: Option<Problem>,
    looked: Option<Instant>,
    code: Option<(String, Until)>,
    asks: Vec<Ask>,
    /// When questions without a code were asked.
    asked: Vec<Instant>,
    handoffs: Vec<Handoff>,
    downloads: Vec<Handoff>,
    wrong: HashMap<IpAddr, (u32, Instant)>,
}

/// A paired phone making a request.
#[derive(Clone)]
pub(super) struct Visitor {
    pub id: String,
    pub name: String,
    token: String,
}

/// Open connections of phones, and when the last one ended.
#[derive(Default)]
struct Near {
    open: usize,
    left: Option<Instant>,
    /// The user wants this Mac unlocked while a phone is connected.
    wanted: bool,
}

/// One open connection of a phone.
pub(super) struct Here(Arc<Access>);

impl Drop for Here {
    fn drop(&mut self) {
        let mut near = self.0.near.lock();
        near.open -= 1;
        near.left = Some(Instant::now());
    }
}

pub(super) struct Access {
    near: Mutex<Near>,
    file: PathBuf,
    inner: Mutex<Inner>,
    changed: watch::Sender<()>,
}

impl Access {
    pub fn here(self: &Arc<Self>) -> Here {
        self.near.lock().open += 1;
        Here(Arc::clone(self))
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn stay_unlocked(&self, wanted: bool) {
        self.near.lock().wanted = wanted;
    }

    /// Whether this Mac must not lock by itself right now.
    pub fn stays_unlocked(&self) -> bool {
        let near = self.near.lock();
        near.wanted && (near.open > 0 || near.left.is_some_and(|left| left.elapsed() < AWAY))
    }

    pub fn load(dir: &Path) -> Self {
        let file = dir.join("phones.json");
        let book = std::fs::read(&file).ok().map(|raw| serde_json::from_slice(&raw).unwrap_or_else(|e| {
            tracing::warn!("{} can't be read, so every phone has to connect again: {e}", file.display());
            Book::default()
        })).unwrap_or_default();
        Self { near: Default::default(), file, inner: Mutex::new(Inner { book, ..Default::default() }), changed: watch::channel(()).0 }
    }

    pub fn online(&self, base: &str) {
        let mut s = self.inner.lock();
        s.base = Some(base.to_owned());
        s.problem = None;
    }

    pub fn offline(&self, problem: Option<Problem>) {
        let mut s = self.inner.lock();
        s.base = None;
        s.problem = problem;
        s.code = None;
        s.asks.clear();
        s.handoffs.clear();
        s.downloads.clear();
    }

    /// Whether the Phone tab is open.
    pub fn watched(&self) -> bool {
        self.inner.lock().looked.is_some_and(|at| at.elapsed() < LOOKING)
    }

    pub fn status(&self) -> Status {
        let mut s = self.inner.lock();
        let now = Instant::now();
        let looking = s.looked.replace(now).is_some_and(|at| now - at < LOOKING);
        s.asks.retain(|a| !a.until.passed());
        let asking = s.asks.iter().find(|a| a.allowed.is_none())
            .map(|a| Asking { id: a.id.clone(), name: a.name.clone(), number: a.number, page: a.page.clone() });
        let base = s.base.clone().filter(|_| asking.is_none());
        let code = base.map(|base| {
            if !looking || s.code.as_ref().is_none_or(|(_, until)| until.passed()) {
                s.code = Some((URL_SAFE_NO_PAD.encode(random::<16>()), Until::after(CODE_LIFE)));
            }
            let (code, until) = s.code.as_ref().unwrap();
            Code { url: format!("{base}/#pair={code}"), left: until.left() }
        });
        let devices = s.book.phones.iter()
            .map(|p| Device { id: p.id.clone(), name: p.name.clone(), added: p.added, last_used: p.last_used, control: p.control }).collect();
        Status { problem: s.problem.clone(), code, asking, devices }
    }

    /// Whether a phone waits for an answer on this computer.
    pub fn asking(&self) -> bool {
        self.inner.lock().asks.iter().any(|a| a.allowed.is_none() && !a.until.passed())
    }

    pub fn answer(&self, id: &str, allow: bool) {
        if let Some(ask) = self.inner.lock().asks.iter_mut().find(|a| a.id == id && a.allowed.is_none() && !a.until.passed()) {
            ask.allowed = Some(allow);
            // The phone still has to come and hear it.
            ask.until = Until::after(ASKING_LIFE);
        }
    }

    pub fn remove(&self, id: &str) {
        self.forget(id, None);
    }

    /// The phone asked for it itself, so its own cookie isn't told that someone removed it.
    pub fn disconnect(&self, visitor: &Visitor) {
        self.forget(&visitor.id, Some(&visitor.token));
    }

    fn forget(&self, id: &str, own: Option<&String>) {
        let mut s = self.inner.lock();
        let Some(at) = s.book.phones.iter().position(|p| p.id == id) else { return };
        let phone = s.book.phones.remove(at);
        s.handoffs.retain(|h| h.phone != id);
        s.downloads.retain(|h| h.phone != id);
        s.asks.retain(|a| a.phone.as_ref().is_none_or(|phone| phone.id != id));
        s.book.removed.extend(phone.tokens.into_iter().filter(|t| Some(t) != own));
        let extra = s.book.removed.len().saturating_sub(MAX_REMOVED);
        s.book.removed.drain(..extra);
        self.save_or_drop(&mut s, "Removing a phone");
        drop(s);
        self.changed.send_replace(());
        QUEUE.forget(Some(id));
    }

    /// For what is taken from a phone, because the old file would give it back.
    fn save_or_drop(&self, s: &mut Inner, what: &str) {
        if let Err(e) = self.take_back(s) {
            tracing::error!("{what} was not saved, so every phone has to connect again if Dive restarts now: {e:#}");
        }
    }

    fn take_back(&self, s: &mut Inner) -> Result<()> {
        let saved = self.save(s);
        if saved.is_err() {
            s.saved_at = 0;
            s.stale = std::fs::remove_file(&self.file).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
        }
        saved
    }

    /// Windows neither replaces nor deletes a file while some program reads it, so this is tried until it works.
    pub fn retry(&self) {
        let mut s = self.inner.lock();
        if s.stale { let _ = self.take_back(&mut s); }
    }

    /// The paired phone a `Cookie` header belongs to.
    pub fn visitor(&self, cookies: Option<&str>) -> Result<Visitor, Answer> {
        let mut s = self.inner.lock();
        let mut removed = false;
        for token in cookies.unwrap_or_default().split(';').filter_map(|c| c.trim().strip_prefix("dive=")) {
            let token = hash(token);
            let now = chrono::Utc::now().timestamp_millis();
            if let Some(phone) = s.book.phones.iter_mut().find(|p| p.tokens.contains(&token)) {
                phone.last_used = Some(now);
                let visitor = Visitor { id: phone.id.clone(), name: phone.name.clone(), token };
                if now - s.saved_at > SAVE_LAST_USED && let Err(e) = self.save(&mut s) {
                    tracing::warn!("When phones were last used was not saved: {e:#}");
                }
                return Ok(visitor);
            }
            removed |= s.book.removed.contains(&token);
        }
        Err(refused(removed))
    }

    /// Whether the page of another computer may act for this phone.
    pub fn acts_for(&self, visitor: &Visitor, page: &str) -> bool {
        self.inner.lock().book.phones.iter().any(|p| p.id == visitor.id && p.homes.iter().any(|home| home == page))
    }

    /// Whether it may for any phone.
    pub fn knows(&self, page: &str) -> bool {
        self.inner.lock().book.phones.iter().any(|p| p.homes.iter().any(|home| home == page))
    }

    pub fn may_control(&self, visitor: &Visitor) -> bool {
        self.inner.lock().book.phones.iter().any(|p| p.id == visitor.id && p.control)
    }

    /// Never at a phone's request: a Mac accepted the name and password it sent, or the user of a PC
    /// used the switch in the Phone tab.
    pub fn set_control(&self, id: &str, on: bool) {
        let mut s = self.inner.lock();
        let Some(phone) = s.book.phones.iter_mut().find(|p| p.id == id && p.control != on) else { return };
        phone.control = on;
        if !on {
            self.save_or_drop(&mut s, "Taking Control from a phone");
        } else if let Err(e) = self.save(&mut s) {
            tracing::warn!("That a phone may control this {DEVICE} was not saved, so it has to be allowed again after a restart: {e:#}");
        }
        drop(s);
        self.changed.send_replace(());
    }

    /// Returns once this phone is no longer allowed in.
    pub async fn gone(&self, visitor: &Visitor) {
        self.while_any(|p| p.tokens.contains(&visitor.token)).await;
    }

    /// Returns once this phone may not control, so at once when it never could.
    pub async fn control_over(&self, visitor: &Visitor) {
        self.while_any(|p| p.id == visitor.id && p.control).await;
    }

    async fn while_any(&self, phone: impl Fn(&Paired) -> bool) {
        let mut changed = self.changed.subscribe();
        while self.inner.lock().book.phones.iter().any(&phone) {
            if changed.changed().await.is_err() { return; }
        }
    }

    /// `POST /api/pair`. `page` is the other computer whose page asks, and `phone` who asks when it is
    /// paired here already.
    pub fn pair(&self, body: &[u8], from: IpAddr, page: Option<&str>, phone: Option<Visitor>) -> Answer {
        let Ok(body) = serde_json::from_slice::<Value>(body) else {
            return Reply::error("400 Bad Request", "Scan the code again.").into();
        };
        let code = body["code"].as_str().unwrap_or_default();
        let now = Instant::now();
        let mut s = self.inner.lock();
        if body["ask"] == true && body["code"].is_null() {
            if page.is_none() { return Reply::error("403 Forbidden", "Scan the code in Dive on this computer.").into(); }
            if s.asks.iter().any(|a| a.allowed.is_none() && !a.until.passed()) {
                return Reply::json("409 Conflict", json!({
                    "error": "A phone is already waiting for an answer on that computer. Answer there first, then try again.", "reason": "busy",
                })).into();
            }
            s.asked.retain(|at| now - *at < ASKED_LIFE);
            if s.asked.len() >= MAX_ASKED {
                return Reply::error("429 Too Many Requests", "You asked too often. Wait ten minutes, or scan the code on that computer.").into();
            }
            s.asked.push(now);
            return ask(&mut s, &body, page, phone);
        }
        s.wrong.retain(|_, (_, since)| now - *since < WRONG_LIFE);
        if s.wrong.get(&from).is_some_and(|(n, _)| *n >= MAX_WRONG) {
            return Reply::error("429 Too Many Requests", "Too many wrong codes. Wait a minute, then scan again.").into();
        }

        s.handoffs.retain(|h| !h.until.passed());
        if let Some(at) = s.handoffs.iter().position(|h| h.code == code) {
            let phone = s.handoffs.remove(at).phone;
            return match self.admit(&mut s, |book, token| {
                let phone = book.phones.iter_mut().find(|p| p.id == phone).context("the phone was removed")?;
                phone.add(token, None, page.map(str::to_owned));
                Ok(())
            }) {
                Ok(cookie) => Answer { reply: Reply::json("200 OK", json!({ "state": "allowed" })), headers: cookie },
                Err(answer) => answer,
            };
        }

        let watched = s.looked.is_some_and(|at| now - at < LOOKING);
        if s.code.take_if(|(right, until)| right == code && !until.passed() && watched).is_none() {
            s.wrong.entry(from).or_insert((0, now)).0 += 1;
            return Reply::json("410 Gone", json!({
                "error": format!("This code has expired. Scan the new one in Dive on your {DEVICE}, under Settings, Phone."), "reason": "expired",
            })).into();
        }
        ask(&mut s, &body, page, phone)
    }

    /// `GET /api/pair/{id}`, answered only to the page that asked.
    pub fn poll(&self, id: &str, page: Option<&str>) -> Answer {
        let state = |state| Reply::json("200 OK", json!({ "state": state }));
        let mut s = self.inner.lock();
        s.asks.retain(|a| !a.until.passed());
        let Some(at) = s.asks.iter().position(|a| a.id == id && a.page.as_deref() == page) else { return state("expired").into() };
        match s.asks[at].allowed {
            None => state("waiting").into(),
            Some(false) => state("denied").into(),
            Some(true) => {
                let Ask { name, page, phone, .. } = s.asks.remove(at);
                match self.admit(&mut s, |book, token| {
                    if let Some(old) = phone {
                        book.phones.iter_mut().find(|p| p.id == old.id).context("the phone was removed")?.add(token, Some(&old.token), page);
                        return Ok(());
                    }
                    let added = chrono::Utc::now().timestamp_millis();
                    book.phones.push(Paired {
                        id: hex(&random::<8>()), name, added, last_used: Some(added), tokens: vec![token], control: false,
                        homes: page.into_iter().collect(),
                    });
                    Ok(())
                }) {
                    Ok(cookie) => Answer { reply: state("allowed"), headers: cookie },
                    Err(answer) => answer,
                }
            }
        }
    }

    /// A code that lets another app on the same phone in without asking on the Mac again.
    pub fn handoff(&self, visitor: &Visitor) -> String {
        let code = URL_SAFE_NO_PAD.encode(random::<16>());
        let mut s = self.inner.lock();
        s.handoffs.retain(|h| h.phone != visitor.id);
        s.handoffs.push(Handoff { code: code.clone(), phone: visitor.id.clone(), until: Until::after(HANDOFF_LIFE) });
        code
    }

    /// A key that lets the phone's browser fetch the Android app, because the app itself can't and the
    /// browser may never have been connected. It opens nothing else.
    pub fn download(&self, visitor: &Visitor) -> String {
        let code = URL_SAFE_NO_PAD.encode(random::<16>());
        let mut s = self.inner.lock();
        s.downloads.retain(|h| h.phone != visitor.id);
        s.downloads.push(Handoff { code: code.clone(), phone: visitor.id.clone(), until: Until::after(HANDOFF_LIFE) });
        code
    }

    pub fn may_download(&self, query: &str) -> bool {
        let Some(key) = query.strip_prefix("key=") else { return false };
        self.inner.lock().downloads.iter().any(|h| h.code == key && !h.until.passed())
    }

    /// Makes a cookie and stores its hash with `add`. The phone only gets it once it is saved.
    fn admit(&self, s: &mut Inner, add: impl FnOnce(&mut Book, String) -> Result<()>) -> Result<String, Answer> {
        let token = URL_SAFE_NO_PAD.encode(random::<32>());
        let before = s.book.phones.clone();
        if let Err(e) = add(&mut s.book, hash(&token)).and_then(|()| self.save(s)) {
            s.book.phones = before;
            tracing::error!("A phone was not connected: {e:#}");
            return Err(Reply::error("500 Internal Server Error", format!("Your {DEVICE} couldn't save this phone. Free some disk space, then scan again.")).into());
        }
        Ok(cookie(&token, 365 * 24 * 60 * 60))
    }

    fn save(&self, s: &mut Inner) -> Result<()> {
        write_private(&self.file, &serde_json::to_vec_pretty(&s.book)?)?;
        s.saved_at = chrono::Utc::now().timestamp_millis();
        s.stale = false;
        Ok(())
    }

    #[cfg(test)]
    pub fn age(&self, by: Duration) {
        // On Windows no `Instant` is older than the last start of the PC.
        let age = |until: &mut Until| until.0 = until.0.checked_sub(by).unwrap_or_else(Instant::now);
        let mut s = self.inner.lock();
        if let Some((_, until)) = &mut s.code { age(until); }
        for ask in &mut s.asks { age(&mut ask.until); }
        for handoff in &mut s.handoffs { age(&mut handoff.until); }
        for download in &mut s.downloads { age(&mut download.until); }
        for (_, since) in s.wrong.values_mut() { *since -= by; }
        for at in &mut s.asked { *at -= by; }
    }

    /// Only the clock goes on.
    #[cfg(test)]
    pub fn sleep(&self, by: Duration) {
        let mut s = self.inner.lock();
        if let Some((_, until)) = &mut s.code { until.1 -= by; }
        for ask in &mut s.asks { ask.until.1 -= by; }
        for handoff in &mut s.handoffs { handoff.until.1 -= by; }
        for download in &mut s.downloads { download.until.1 -= by; }
    }

    #[cfg(test)]
    pub fn look_away(&self) {
        self.inner.lock().looked = None;
    }
}

/// Puts the question on this computer's screen.
fn ask(s: &mut Inner, body: &Value, page: Option<&str>, phone: Option<Visitor>) -> Answer {
    let ask = Ask {
        id: hex(&random::<16>()),
        name: clean_name(body["name"].as_str().unwrap_or_default()),
        // Rejecting the uneven tail keeps every number equally likely.
        number: loop { let [n] = random(); if n < 180 { break 10 + n % 90; } },
        allowed: None,
        until: Until::after(ASKING_LIFE),
        page: page.map(str::to_owned),
        phone,
    };
    let reply = Reply::json("200 OK", json!({ "id": ask.id, "number": ask.number, "state": "waiting" }));
    s.asks.push(ask);
    reply.into()
}

pub(super) fn refused(removed: bool) -> Answer {
    let (error, reason) = if removed {
        (format!("This phone was removed in Dive on your {DEVICE}. To connect again, scan the code under Settings, Phone."), "removed")
    } else {
        (format!("Scan the code in Dive on your {DEVICE}, under Settings, Phone."), "unpaired")
    };
    Reply::json("401 Unauthorized", json!({ "error": error, "reason": reason })).into()
}

pub(super) fn cookie(token: &str, seconds: u32) -> String {
    format!("Set-Cookie: dive={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={seconds}\r\nCache-Control: no-store\r\n")
}

/// Replaces `file` in one step, readable by this user only.
pub(super) fn write_private(file: &Path, body: &[u8]) -> Result<()> {
    let dir = file.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    let part = file.with_extension("part");
    let _ = std::fs::remove_file(&part);
    #[cfg(windows)]
    let mut out = super::pc::create_private(&part)?;
    #[cfg(not(windows))]
    let mut out = {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&part)?
    };
    out.write_all(body)?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&part, file).with_context(|| format!("{} can't be written", file.display()))
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).expect("the system has no random numbers");
    bytes
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash(token: &str) -> String {
    hex(&Sha256::digest(token))
}

/// The name is shown next to Allow, so it must not be able to look like anything else.
fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| c.is_alphanumeric() || " -_.'’()+".contains(*c)).take(40).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() { "Phone".into() } else { name }
}
