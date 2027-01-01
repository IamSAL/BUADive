//! The WebSockets: what Dive is doing, Screen Sharing, live talk, and Dive's own fast control.
use super::control;
use super::pair::Visitor;
use super::{Answer, App, Reply, Request, Site, live};
use anyhow::{Context, Result};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error, Message, Utf8Bytes};

const EVERY: Duration = Duration::from_millis(250);
const PING: Duration = Duration::from_secs(20);
/// Browsers answer pings by themselves, so a phone this quiet is gone.
pub(super) const SILENCE: Duration = Duration::from_secs(60);
const SEND: Duration = Duration::from_secs(20);
/// A Mac that was unlocked from a phone locks again when nobody has used it for so long.
const UNUSED: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 * 60 });
const LOOK: Duration = Duration::from_millis(250);
const SHARING_OFF: u16 = 4001;
pub(super) const REPLACED: u16 = 4002;
pub(super) const LOCKED: u16 = 4004;
const MAX_MESSAGE: usize = 1024 * 1024;

pub(super) fn wanted(request: &Request) -> bool {
    request.method == "GET" && (matches!(request.path.as_str(), "/api/events" | "/api/vnc" | "/api/live") || is_control(request))
}

fn is_control(request: &Request) -> bool {
    request.path == "/api/control"
}

/// The one session of a kind each phone may have.
#[derive(Default)]
pub(super) struct Phones(Mutex<HashMap<String, oneshot::Sender<()>>>);

impl Phones {
    /// Ends the phone's session before this one. The answer comes when a later one ends this.
    pub fn take(&self, phone: &str) -> oneshot::Receiver<()> {
        let (end, ended) = oneshot::channel();
        let mut phones = self.0.lock();
        phones.retain(|_, end| !end.is_closed());
        phones.insert(phone.to_owned(), end);
        ended
    }
}

pub(super) fn close(code: u16, reason: impl Into<Utf8Bytes>) -> Option<CloseFrame> {
    Some(CloseFrame { code: code.into(), reason: reason.into() })
}

/// Upgrades the connection and stays until either side leaves. An `Err` still has to be sent.
pub(super) async fn open<A: App, S: AsyncRead + AsyncWrite + Unpin + Send>(
    stream: &mut S, request: &Request, rest: Vec<u8>, visitor: &Visitor, site: &Site<A>,
) -> Result<(), Answer> {
    let accept = accept(request)?;
    let live = request.path == "/api/vnc";
    let screen = match site.machine.screen_sharing.filter(|_| live) {
        Some(address) => timeout(Duration::from_secs(3), TcpStream::connect(address)).await.ok().and_then(Result::ok),
        None => None,
    };
    if let Some(screen) = &screen { let _ = screen.set_nodelay(true); }
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    if !matches!(timeout(SEND, stream.write_all(head.as_bytes())).await, Ok(Ok(()))) { return Ok(()); }
    // A phone that only watches this computer beside another one doesn't keep it unlocked.
    let here = (request.path != "/api/events" || request.query != "watch").then(|| site.access.here());
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let (mut to_phone, mut from_phone) =
        WebSocketStream::from_partially_read(stream, rest, Role::Server, Some(limits)).await.split();
    if is_control(request) {
        let end = tokio::select! {
            // Nothing of a session may begin before these two had their say.
            biased;
            () = site.access.gone(visitor) => None,
            () = site.access.control_over(visitor) => close(control::NOT_ALLOWED, control::how_to_allow(site.machine.screen_sharing.is_some())),
            end = control::serve(&mut to_phone, &mut from_phone, &visitor.id, site.app.mac(), &site.turns) => end,
        };
        let _ = timeout(Duration::from_secs(1), to_phone.send(Message::Close(end))).await;
        return Ok(());
    }
    if request.path == "/api/live" {
        let end = tokio::select! {
            end = live::serve(&mut to_phone, &mut from_phone, &visitor.id, site.app.ears(), &site.talking, request.query == "held") => end,
            () = site.access.gone(visitor) => None,
        };
        let _ = timeout(Duration::from_secs(1), to_phone.send(Message::Close(end))).await;
        return Ok(());
    }
    match screen {
        // A page cannot see why an upgrade was refused, only why a socket was closed.
        None if live => {
            let _ = send(&mut to_phone, Message::Close(Some(CloseFrame { code: SHARING_OFF.into(), reason: "Screen Sharing is off".into() }))).await;
            return Ok(());
        }
        None => tokio::select! {
            _ = events(&mut to_phone, visitor, site) => {}
            _ = async { while next(&mut from_phone).await.is_some() {} } => {}
            () = site.access.gone(visitor) => {}
        },
        Some(screen) => {
            let was_locked = AtomicBool::new(site.app.mac().locked());
            // The Mac can also lock and be unlocked again while the phone watches.
            let locks = async {
                while !was_locked.load(Ordering::Relaxed) {
                    was_locked.store(site.app.mac().locked(), Ordering::Relaxed);
                    tokio::time::sleep(LOOK).await;
                }
                std::future::pending().await
            };
            let (mut from_screen, mut to_screen) = screen.into_split();
            let sign_in = Mutex::new(SignIn::new());
            tokio::select! {
                _ = picture(&mut from_screen, &mut to_phone, |bytes| {
                    if sign_in.lock().follow(Talker::Mac, bytes) { site.access.set_control(&visitor.id, true); }
                }) => {}
                _ = input(&mut from_phone, &mut to_screen, |bytes| { sign_in.lock().follow(Talker::Phone, bytes); }) => {}
                () = locks => {}
                () = site.access.gone(visitor) => {}
            }
            if was_locked.into_inner() && sign_in.into_inner().accepted && !site.app.mac().locked() {
                let _ = timeout(Duration::from_secs(1), to_phone.close()).await;
                drop(here);
                tokio::select! {
                    () = stay_unlocked(from_screen, site) => {}
                    () = site.access.gone(visitor) => {}
                }
                return Ok(());
            }
        }
    }
    let _ = timeout(Duration::from_secs(1), to_phone.close()).await;
    Ok(())
}

fn accept(request: &Request) -> Result<String, Answer> {
    let has = |name: &str, value: &str| request.headers.get(name)
        .is_some_and(|v| v.split(',').any(|v| v.trim().eq_ignore_ascii_case(value)));
    match request.headers.get("sec-websocket-key") {
        Some(key) if has("upgrade", "websocket") && has("connection", "upgrade") && has("sec-websocket-version", "13") => {
            Ok(derive_accept_key(key.as_bytes()))
        }
        _ => Err(Answer {
            reply: Reply::error("426 Upgrade Required", "Open this as a WebSocket."),
            headers: "Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n".into(),
        }),
    }
}

pub(super) async fn send(to: &mut (impl Sink<Message, Error = Error> + Unpin), message: Message) -> Result<()> {
    Ok(timeout(SEND, to.send(message)).await??)
}

/// `None` once the phone left or fell silent.
async fn next(from: &mut (impl Stream<Item = Result<Message, Error>> + Unpin)) -> Option<Message> {
    timeout(SILENCE, from.next()).await.ok()??.ok().filter(|m| !m.is_close())
}

async fn events<A: App>(to_phone: &mut (impl Sink<Message, Error = Error> + Unpin), visitor: &Visitor, site: &Site<A>) -> Result<()> {
    let mut last = String::new();
    let mut pings = 0u64;
    let mut pinged = Instant::now();
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let state = site.state(visitor).to_string();
        if state != last {
            send(to_phone, Message::text(state.clone())).await?;
            last = state;
        }
        if pinged.elapsed() >= PING {
            pings += 1;
            pinged = Instant::now();
            send(to_phone, Message::text(json!({ "ping": pings }).to_string())).await?;
            send(to_phone, Message::Ping(Default::default())).await?;
        }
    }
}

/// macOS locks the Mac again as soon as the connection that unlocked it closes. This keeps it, without
/// the phone, until the Mac locks for another reason or nobody uses it any more.
async fn stay_unlocked<A: App>(mut screen: impl AsyncRead + Unpin, site: &Site<A>) {
    let mac = site.app.mac();
    let mut left = vec![0; 64 * 1024];
    let mut look = tokio::time::interval(LOOK);
    let mut busy = Instant::now();
    loop {
        tokio::select! {
            n = screen.read(&mut left) => if !matches!(n, Ok(1..)) { return },
            _ = look.tick() => {
                if mac.locked() { return; }
                if site.access.stays_unlocked() || mac.unused() < UNUSED { continue; }
                if site.app.state()["running"] == true { busy = Instant::now(); }
                if busy.elapsed() >= UNUSED { return; }
            }
        }
    }
}

async fn picture(
    mut screen: impl AsyncRead + Unpin, to_phone: &mut (impl Sink<Message, Error = Error> + Unpin), watch: impl Fn(&[u8]),
) -> Result<()> {
    let mut chunk = vec![0; 64 * 1024];
    let mut ping = tokio::time::interval(PING);
    loop {
        tokio::select! {
            n = screen.read(&mut chunk) => match n? {
                0 => return Ok(()),
                n => {
                    watch(&chunk[..n]);
                    send(to_phone, Message::binary(chunk[..n].to_vec())).await?;
                }
            },
            _ = ping.tick() => send(to_phone, Message::Ping(Default::default())).await?,
        }
    }
}

async fn input(
    from_phone: &mut (impl Stream<Item = Result<Message, Error>> + Unpin), mut screen: impl AsyncWrite + Unpin, watch: impl Fn(&[u8]),
) -> Result<()> {
    loop {
        match next(from_phone).await.context("the phone left")? {
            Message::Binary(bytes) => {
                watch(&bytes);
                timeout(SEND, screen.write_all(&bytes)).await??;
            }
            Message::Ping(_) | Message::Pong(_) => {}
            _ => return Ok(()),
        }
    }
}

/// Follows a sign-in to Screen Sharing (RFB, RFC 6143) to see it accepted. It keeps none of the name
/// and password, which pass encrypted: of most bytes it only counts how many are left.
struct SignIn {
    step: Step,
    /// Bytes until the next step.
    left: usize,
    /// Only for steps that are read: version, key length and result.
    seen: Vec<u8>,
    offered: bool,
    key: usize,
    accepted: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Step { MacVersion, PhoneVersion, Count, Kinds, Kind, Sizes, Keys, Answer, Result, Over }

#[derive(Clone, Copy, PartialEq)]
enum Talker { Mac, Phone }

/// Apple's own kind of sign-in, with a name and password of this Mac.
const APPLE: u8 = 30;
/// The encrypted name and password.
const SECRET: usize = 128;

impl SignIn {
    fn new() -> Self {
        Self { step: Step::MacVersion, left: 12, seen: Vec::new(), offered: false, key: 0, accepted: false }
    }

    /// `true` once, when the Mac accepts.
    fn follow(&mut self, side: Talker, bytes: &[u8]) -> bool {
        bytes.iter().any(|&byte| self.step != Step::Over && self.byte(side, byte))
    }

    fn byte(&mut self, side: Talker, byte: u8) -> bool {
        use Step::*;
        let turn = if matches!(self.step, PhoneVersion | Kind | Answer) { Talker::Phone } else { Talker::Mac };
        if side != turn {
            self.step = Over;
            return false;
        }
        match self.step {
            Kinds => self.offered |= byte == APPLE,
            Keys | Answer => {}
            _ => self.seen.push(byte),
        }
        self.left -= 1;
        if self.left > 0 { return false; }
        let seen = std::mem::take(&mut self.seen);
        (self.step, self.left) = match (self.step, &seen[..]) {
            (MacVersion, [b'R', b'F', b'B', b' ', ..]) => (PhoneVersion, 12),
            // Older ones let the Mac choose.
            (PhoneVersion, version) if version[4..11] >= b"003.007"[..] => (Count, 1),
            (Count, &[count]) if count > 0 => (Kinds, count.into()),
            (Kinds, _) if self.offered => (Kind, 1),
            (Kind, [APPLE]) => (Sizes, 4),
            (Sizes, &[_, _, high, low]) if (high, low) != (0, 0) => {
                let key = usize::from(u16::from_be_bytes([high, low]));
                self.key = key;
                (Keys, key * 2)
            }
            (Keys, _) => (Answer, SECRET + self.key),
            (Answer, _) => (Result, 4),
            (Result, [0, 0, 0, 0]) => {
                self.step = Over;
                self.accepted = true;
                return true;
            }
            _ => (Over, 0),
        };
        false
    }
}
