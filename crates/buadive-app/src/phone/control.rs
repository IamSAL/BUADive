//! `/api/control`: this computer's screen as video and the phone's mouse and keyboard, and who may have them.
//!
//! One loop does everything, so a picture, an answer and a key press never wait for a lock. What
//! goes to the phone has a sender of its own: a slow line must not hold up what the phone says.
use super::socket::{LOCKED, Phones, REPLACED, close, send};
use anyhow::{Context, Result};
use buadive_core::DEVICE;
use buadive_cursor::remote::{Ask, Button, Camera, Desk, Display, Flow, Hands, Shot, Tell, Unable, View};
use futures_util::future::BoxFuture;
use futures_util::{Sink, Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Error, Message};

pub(super) const NOT_ALLOWED: u16 = 4003;
pub(super) const NO_RECORDING: u16 = 4005;
pub(super) const NO_ACCESS: u16 = 4006;
/// The WebSocket code for a server that failed.
const BROKEN: u16 = 1011;

/// How often the cursor and the phone's silence are looked at.
const LOOK: Duration = Duration::from_millis(33);
/// How often the lock, the permissions and the displays are.
const CHECK: Duration = Duration::from_millis(500);
/// The cursor follows the phone's own moves a little later.
const SETTLE: Duration = Duration::from_millis(150);
/// Browsers answer pings by themselves, also while their page sleeps.
const PING: Duration = Duration::from_secs(5);
const GONE: Duration = Duration::from_secs(20);
const SILENT: Duration = Duration::from_secs(5);
/// A screen this long without a change is sharpened.
const STILL: Duration = Duration::from_millis(150);
/// Each pass is clearly sharper than the one before, until there is nothing left to add.
const PASSES: u32 = 4;
const SHARP: usize = 1000;
/// Many phones keep the newest pictures until more arrive, so the same one follows until it was shown.
const REPEAT: Duration = Duration::from_millis(15);
const REPEATS: u32 = 24;
/// More than this on top of what the phone always keeps means that it can't play them as fast as they come.
const BEHIND: u32 = 4;
/// A phone that shows nothing for so long isn't slow, it needs more pictures.
const PLAYING: Duration = Duration::from_millis(150);
const FAILED: Duration = Duration::from_millis(50);
/// Asking for a key frame gives up on what is on the way, so not every time.
const FORGET: Duration = Duration::from_millis(500);
const RESTARTS: u32 = 5;
/// A PC takes seconds to find out that it can't show a display, and the page waits 15 for the first picture.
const GIVE_UP: Duration = Duration::from_secs(8);
/// Pictures that may wait for a slow line. The phone's own word for what it has shown is not enough.
const WAITING: u32 = 3;
/// Someone who was typing or about to click needs this long to see that a question opened on the Mac.
const NOTICE: Duration = Duration::from_millis(1500);
/// Characters typed before the lock is looked at again.
const TYPED: usize = 50;
const SIZES: std::ops::RangeInclusive<u32> = 320..=4096;

/// The Mac as this needs it. Tests bring their own.
pub(super) trait Mac: Send + Sync {
    fn locked(&self) -> bool;
    /// How long nobody, Dive included, has used the mouse or keyboard.
    fn unused(&self) -> Duration;
    fn may_record(&self) -> bool;
    fn may_control(&self) -> bool;
    /// How long an approval has been open on the Mac.
    fn asking(&self) -> Option<Duration>;
    fn desk(&self) -> Box<dyn Desk>;
    /// Takes a moment.
    fn watch(&self, view: &View, rate: u32, tell: Tell) -> Result<Box<dyn Camera>>;
    /// Who shows the screen instead now that this one is locked, or can't any more. May wait a few seconds.
    fn successor(&self) -> BoxFuture<'static, Option<Arc<dyn Mac>>> { Box::pin(std::future::ready(None)) }
}

pub(super) struct ThisMac;

impl Mac for ThisMac {
    fn locked(&self) -> bool {
        buadive_cursor::remote::locked()
    }

    fn unused(&self) -> Duration {
        buadive_cursor::remote::unused()
    }

    #[cfg(target_os = "macos")]
    fn may_record(&self) -> bool {
        buadive_cursor::screenshot::can_record_screen()
    }

    #[cfg(target_os = "macos")]
    fn may_control(&self) -> bool {
        buadive_uia::ax::trusted()
    }

    /// Windows has no such permissions.
    #[cfg(windows)]
    fn may_record(&self) -> bool { true }
    #[cfg(windows)]
    fn may_control(&self) -> bool { true }

    #[cfg(target_os = "linux")]
    fn may_record(&self) -> bool { false }
    #[cfg(target_os = "linux")]
    fn may_control(&self) -> bool { false }

    fn asking(&self) -> Option<Duration> {
        crate::confirm::open_for()
    }

    fn desk(&self) -> Box<dyn Desk> {
        Box::<buadive_cursor::remote::RealDesk>::default()
    }

    fn watch(&self, view: &View, rate: u32, tell: Tell) -> Result<Box<dyn Camera>> {
        // A sleeping display shows nothing. This counts as someone using the Mac for a moment.
        #[cfg(target_os = "macos")]
        if let Ok(mut child) = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "2"]).spawn() {
            std::thread::spawn(move || child.wait());
        }
        #[cfg(windows)]
        buadive_cursor::remote::wake_display();
        buadive_cursor::remote::watch(view, rate, tell)
    }

    #[cfg(windows)]
    fn successor(&self) -> BoxFuture<'static, Option<Arc<dyn Mac>>> { Box::pin(super::lockscreen::helper()) }
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Said {
    Show { monitor: Value, max: Option<u32> },
    #[serde(rename = "key frame")]
    KeyFrame,
    Rest,
    Go,
    /// It arrived.
    Got { n: u32 },
    /// It was shown, so it arrived too.
    Ack { n: u32 },
    Move { x: f64, y: f64 },
    Down { b: Side, x: f64, y: f64, clicks: Option<u8> },
    Up { b: Side, x: f64, y: f64 },
    Scroll { dx: f64, dy: f64 },
    Key { k: String, down: bool },
    Text { s: String },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side { Left, Right }

impl From<Side> for Button {
    fn from(side: Side) -> Self {
        match side { Side::Left => Self::Left, Side::Right => Self::Right }
    }
}

/// Stays until the phone leaves. The answer is what to close with.
pub(super) async fn serve(
    to_phone: &mut (impl Sink<Message, Error = Error> + Unpin), from_phone: &mut (impl Stream<Item = Result<Message, Error>> + Unpin),
    phone: &str, mac: Arc<dyn Mac>, turns: &Phones,
) -> Option<CloseFrame> {
    let mac = match able(mac).await { Ok(mac) => mac, Err(refused) => return Some(refused) };
    let replaced = turns.take(phone);
    let (out, mut waiting) = unbounded_channel::<Message>();
    let written = Arc::new(AtomicU32::new(0));
    let write = async {
        while let Some(message) = waiting.recv().await {
            let picture = message.is_binary();
            send(to_phone, message).await?;
            if picture { written.fetch_add(1, Ordering::Relaxed); }
        }
        anyhow::Ok(())
    };
    tokio::select! {
        end = Session::new(mac, out, Arc::clone(&written)).run(from_phone) => end,
        _ = write => None,
        _ = replaced => close(REPLACED, "Control was opened again on this phone"),
    }
}

/// The reason with [`NOT_ALLOWED`]. Phones sign in to a Mac, and a PC has a switch for each.
pub(super) fn how_to_allow(sign_in: bool) -> String {
    if sign_in {
        format!("This phone hasn't signed in to the {DEVICE} yet")
    } else {
        format!("Turn on Control for this phone in Dive on the {DEVICE}, under Settings, Phone")
    }
}

fn refusal(mac: &dyn Mac) -> Option<CloseFrame> {
    if mac.locked() { return close(LOCKED, format!("The {DEVICE} is locked")); }
    if !mac.may_record() { return close(NO_RECORDING, "Dive may not record the screen"); }
    if !mac.may_control() { return close(NO_ACCESS, format!("Dive may not control the {DEVICE}")); }
    None
}

/// `mac` itself, or whoever shows the screen while it is locked.
async fn able(mac: Arc<dyn Mac>) -> Result<Arc<dyn Mac>, CloseFrame> {
    let Some(refused) = refusal(&*mac) else { return Ok(mac) };
    if !mac.locked() { return Err(refused); }
    mac.successor().await.filter(|next| refusal(&**next).is_none()).ok_or(refused)
}

/// Whether this key could answer the question that is open. On a Mac Return denies it, on a PC Y allows it.
fn answers(key: &str, windows: bool) -> bool {
    key == "Return" || windows && key.eq_ignore_ascii_case("y")
}

/// Whether starting the picture once more is no use.
fn hopeless(starts: u32, trying: Duration, windows: bool) -> bool {
    starts >= RESTARTS || windows && starts > 0 && trying >= GIVE_UP
}

struct Session {
    mac: Arc<dyn Mac>,
    out: UnboundedSender<Message>,
    /// How many pictures the connection took.
    written: Arc<AtomicU32>,
    hands: Hands<dyn Desk>,
    /// Whether the program in front gets nothing from the phone, as far as the phone knows.
    refused: bool,
    moved: Instant,
    heard: Instant,

    /// What the phone asked for.
    show: Option<(Option<u32>, u32)>,
    resting: bool,
    displays: Vec<Display>,
    view: Option<View>,
    starting: Option<JoinHandle<Result<Box<dyn Camera>>>>,
    /// What is starting is no longer wanted.
    stale: bool,
    camera: Option<Box<dyn Camera>>,
    shots: UnboundedReceiver<Shot>,
    /// Starts since the last picture, when the first of them was, and when to try the next one.
    starts: u32,
    trying: Instant,
    retry: Option<Instant>,
    /// Why the last start failed, if the user can do something about it.
    unable: Option<Unable>,

    flow: Flow,
    number: u32,
    encoding: bool,
    want_key: bool,
    announced: bool,
    forgot: Instant,
    /// When to sharpen the picture, and how often that was done.
    sharpen: Option<Instant>,
    passes: u32,
    sharpening: bool,
    /// The last picture worth seeing, what the phone has shown, and what was sent since to push it out.
    worth: u32,
    shown: u32,
    seen: Instant,
    /// The last one that arrived, and the fewest the phone kept without showing them.
    got: u32,
    keeps: u32,
    repeats: u32,
    repeating: bool,
    sent: Instant,
}

impl Session {
    fn new(mac: Arc<dyn Mac>, out: UnboundedSender<Message>, written: Arc<AtomicU32>) -> Self {
        let now = Instant::now();
        Self {
            hands: Hands::new(mac.desk()), mac, out, written, refused: false, moved: now - SETTLE, heard: now,
            show: None, resting: false, displays: Vec::new(), view: None, starting: None, stale: false, camera: None, shots: unbounded_channel().1,
            starts: 0, trying: now, retry: None, unable: None,
            flow: Flow::new(now), number: 0, encoding: false, want_key: true, announced: false, forgot: now - FORGET,
            sharpen: None, passes: 0, sharpening: false,
            worth: 0, shown: 0, seen: now, got: 0, keeps: u32::MAX, repeats: 0, repeating: false, sent: now,
        }
    }

    async fn run(mut self, from_phone: &mut (impl Stream<Item = Result<Message, Error>> + Unpin)) -> Option<CloseFrame> {
        let mut look = tokio::time::interval(LOOK);
        let mut check = tokio::time::interval(CHECK);
        let mut repeat = tokio::time::interval(REPEAT);
        let mut ping = tokio::time::interval(PING);
        let mut there = Instant::now();
        for tick in [&mut look, &mut check, &mut ping, &mut repeat] { tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay); }
        loop {
            tokio::select! {
                // The phone comes last, because only it can always have more to say.
                biased;
                started = async { self.starting.as_mut().expect("checked").await }, if self.starting.is_some() => {
                    self.starting = None;
                    let started = started.context("the capture crashed").flatten();
                    self.unable = started.as_ref().err().and_then(|e| e.downcast_ref()).copied();
                    match started {
                        _ if self.stale => {
                            drop(started);
                            if !self.resting { self.start(); }
                        }
                        Ok(camera) => self.camera = Some(camera),
                        Err(e) => {
                            tracing::warn!("The screen can't be shown on a phone: {e:#}");
                            if let Some(end) = self.failed() { return Some(end); }
                        }
                    }
                }
                Some(shot) = self.shots.recv() => match shot {
                    Shot::Changed => {}
                    Shot::Picture(picture) => {
                        self.encoding = false;
                        match picture {
                            Some(picture) => self.picture(picture),
                            None => self.sharpen = Some(Instant::now() + FAILED),
                        }
                    }
                    // Whoever pressed Stop at the Mac meant it.
                    Shot::Stopped { by_user: true } => return close(NO_RECORDING, format!("Recording was stopped on the {DEVICE}")),
                    Shot::Stopped { by_user: false } => if let Some(end) = self.failed() { return Some(end); },
                },
                _ = look.tick() => self.look(),
                // `pump` below does it.
                _ = repeat.tick(), if self.shown < self.worth && self.repeats < REPEATS => {}
                _ = check.tick() => {
                    match able(Arc::clone(&self.mac)).await {
                        Ok(mac) => if !Arc::ptr_eq(&mac, &self.mac) { self.change(mac); },
                        Err(refused) => return Some(refused),
                    }
                    let refused = self.hands.desk.refused();
                    if refused && !self.refused { self.tell(Message::text(json!({ "t": "refused" }).to_string())); }
                    self.refused = refused;
                    let changed = self.show.is_some() && !self.resting && self.displays != self.hands.desk.displays();
                    if changed || self.retry.is_some_and(|at| at <= Instant::now()) { self.start(); }
                }
                _ = ping.tick() => {
                    if there.elapsed() >= GONE { return None; }
                    self.tell(Message::Ping(Default::default()));
                }
                message = from_phone.next() => {
                    there = Instant::now();
                    match message?.ok()? {
                        Message::Text(text) => {
                            self.heard = there;
                            match serde_json::from_str(&text) {
                                Ok(said) => self.hear(said),
                                Err(e) => tracing::debug!("A phone sent something unknown: {e}"),
                            }
                            // Typing a long text takes a while, and the phone wasn't heard meanwhile.
                            there = Instant::now();
                        }
                        Message::Ping(_) | Message::Pong(_) => {}
                        _ => return None,
                    }
                }
            }
            self.pump();
        }
    }

    fn tell(&self, message: Message) {
        // Fails when the phone is gone, which `run` hears as well.
        let _ = self.out.send(message);
    }

    fn hear(&mut self, said: Said) {
        let moved = match said {
            Said::Show { monitor, max } => {
                let show = (monitor.as_u64().and_then(|id| id.try_into().ok()), max.unwrap_or(1920).clamp(*SIZES.start(), *SIZES.end()));
                if self.resting || self.show != Some(show) {
                    self.show = Some(show);
                    self.resting = false;
                    self.starts = 0;
                    self.start();
                }
                false
            }
            Said::KeyFrame => {
                self.want_key = true;
                if self.forgot.elapsed() >= FORGET {
                    self.forgot = Instant::now();
                    self.flow.forget(false);
                }
                false
            }
            Said::Rest => {
                self.resting = true;
                self.stop();
                self.hands.let_go();
                false
            }
            Said::Go => {
                if self.resting && self.show.is_some() { self.start(); }
                self.resting = false;
                false
            }
            Said::Got { n } => {
                self.flow.acked(n, Instant::now());
                if n <= self.number { self.got = self.got.max(n); }
                false
            }
            Said::Ack { n } => {
                self.flow.acked(n, Instant::now());
                if n <= self.number && n > self.shown {
                    self.shown = n;
                    self.seen = Instant::now();
                    self.got = self.got.max(n);
                    self.keeps = self.keeps.min(self.got - n);
                }
                false
            }
            _ if self.resting => false,
            Said::Down { .. } if self.mac.asking().is_some_and(|open| open < NOTICE) => false,
            // The question has the keyboard.
            Said::Key { k, down: true } if answers(&k, cfg!(windows)) && self.mac.asking().is_some() => false,
            Said::Move { x, y } => self.hands.go((x, y)).is_some(),
            Said::Down { b, x, y, clicks } => self.hands.press(b.into(), (x, y), clicks.unwrap_or(1)).is_some(),
            Said::Up { b, x, y } => self.hands.lift(b.into(), (x, y)).is_some(),
            Said::Scroll { dx, dy } => {
                self.hands.scroll(dx, dy);
                false
            }
            Said::Key { k, down } => {
                self.hands.key(&k, down);
                false
            }
            Said::Text { s } => {
                for part in s.chars().collect::<Vec<_>>().chunks(TYPED) {
                    if self.mac.locked() || part.contains(&'\n') && self.mac.asking().is_some() { break; }
                    self.hands.text(&String::from_iter(part));
                }
                false
            }
        };
        if moved { self.moved = Instant::now(); }
    }

    fn look(&mut self) {
        if self.heard.elapsed() >= SILENT && self.hands.holds() { self.hands.let_go(); }
        if self.resting || self.show.is_none() { return; }
        if self.moved.elapsed() >= SETTLE && let Some((x, y)) = self.hands.strayed() {
            self.tell(Message::text(json!({ "t": "cursor", "x": x, "y": y }).to_string()));
        }
        if self.flow.lost(Instant::now()) {
            self.flow.forget(true);
            self.want_key = true;
        }
    }

    /// The screen was locked or unlocked. The phone keeps its line and only gets another picture.
    fn change(&mut self, mac: Arc<dyn Mac>) {
        self.hands = Hands::new(mac.desk());
        self.mac = mac;
        self.starts = 0;
        if self.show.is_some() && !self.resting { self.start(); }
    }

    // ---- the picture ----

    fn stop(&mut self) {
        // A start can't be broken off, and only one at a time may be under way.
        self.stale = self.starting.is_some();
        self.camera = None;
        self.shots = unbounded_channel().1;
        self.retry = None;
        self.encoding = false;
        self.sharpen = None;
        self.sharpening = false;
        self.repeating = false;
        self.flow.forget(false);
    }

    fn start(&mut self) {
        self.stop();
        if self.stale { return; }
        if self.starts == 0 { self.trying = Instant::now(); }
        self.starts += 1;
        self.want_key = true;
        self.announced = false;
        self.displays = self.hands.desk.displays();
        let Some((monitor, max)) = self.show else { return };
        self.view = View::of(&self.displays, monitor, max);
        let Some(view) = self.view.clone() else {
            self.retry = Some(Instant::now() + CHECK);
            return;
        };
        let (tell, shots) = unbounded_channel();
        self.shots = shots;
        let (mac, rate) = (Arc::clone(&self.mac), self.flow.rate());
        self.starting = Some(tokio::task::spawn_blocking(move || mac.watch(&view, rate, Arc::new(move |shot| { let _ = tell.send(shot); }))));
    }

    /// Tries again a few times: a display that wakes up or changes can stop a recording.
    fn failed(&mut self) -> Option<CloseFrame> {
        if hopeless(self.starts, self.trying.elapsed(), cfg!(windows)) {
            let why = match self.unable {
                Some(Unable(why)) => why.into(),
                None if cfg!(windows) => "Dive couldn't start the video. Try again, or restart the PC.".into(),
                None => format!("The {DEVICE}'s screen can't be shown"),
            };
            return close(BROKEN, why);
        }
        self.stop();
        self.retry = Some(Instant::now() + CHECK);
        None
    }

    /// Asks for a picture when there is something to show and room for it on the way.
    fn pump(&mut self) {
        if self.number.wrapping_sub(self.written.load(Ordering::Relaxed)) >= WAITING { return; }
        if self.got - self.shown > self.keeps.saturating_add(BEHIND) && self.seen.elapsed() < PLAYING { return; }
        let Some(camera) = self.camera.as_mut().filter(|_| !self.encoding && self.flow.room()) else { return };
        let sharpen = self.sharpen.is_some_and(|at| at <= Instant::now());
        let ask = Ask { key: self.want_key, again: sharpen || self.want_key, rate: self.flow.rate() };
        // Something new always goes first and is no sharpening.
        let new = camera.take(Ask { again: false, ..ask });
        let repeat = !new && !ask.again && self.shown < self.worth && self.repeats < REPEATS && self.sent.elapsed() >= REPEAT;
        self.sharpening = !new && !repeat;
        self.repeating = repeat;
        self.encoding = new || (repeat || ask.again) && camera.take(Ask { again: true, ..ask });
    }

    fn picture(&mut self, picture: buadive_cursor::remote::Picture) {
        self.starts = 0;
        if picture.key { self.want_key = false; }
        if !self.announced && let Some(view) = &self.view {
            self.announced = true;
            let monitor = view.monitor.map_or(json!("all"), Value::from);
            self.tell(Message::text(json!({
                "t": "video", "codec": codec(&picture.data), "w": view.w, "h": view.h, "monitor": monitor,
                "x": view.x, "y": view.y, "pw": view.pw, "ph": view.ph,
            }).to_string()));
        }
        let now = Instant::now();
        self.number = self.number.wrapping_add(1);
        self.sent = now;
        if self.repeating {
            self.repeats += 1;
        } else {
            self.worth = self.number;
            self.repeats = 0;
            self.passes = if self.sharpening { self.passes + 1 } else { 0 };
            let more = !self.sharpening || self.passes < PASSES && picture.data.len() > SHARP;
            self.sharpen = more.then_some(now + STILL);
        }
        let mut frame = Vec::with_capacity(13 + picture.data.len());
        frame.push(u8::from(picture.key) | u8::from(self.repeating) << 1);
        frame.extend(self.number.to_be_bytes());
        frame.extend(picture.at.to_be_bytes());
        frame.extend(picture.data);
        self.flow.sent(self.number, frame.len(), now);
        self.tell(Message::binary(frame));
    }
}

/// From the SPS at the start of a key frame.
fn codec(data: &[u8]) -> String {
    match data.get(4..8) {
        Some([_, profile, limits, level]) => format!("avc1.{profile:02x}{limits:02x}{level:02x}"),
        _ => "avc1.42c033".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_that_could_answer_the_question_are_known() {
        for (key, mac, pc) in [("Return", true, true), ("y", false, true), ("Y", false, true), ("n", false, false), ("Esc", false, false)] {
            assert_eq!((answers(key, false), answers(key, true)), (mac, pc), "{key}");
        }
    }

    #[test]
    fn a_pc_gives_up_before_the_page_does() {
        let s = Duration::from_secs;
        assert!(!hopeless(0, s(900), true), "a picture that worked until now");
        assert!(!hopeless(1, s(5), true) && hopeless(2, s(9), true) && hopeless(5, s(1), true));
        assert!(!hopeless(4, s(60), false) && hopeless(5, s(1), false), "a Mac only counts");
    }

    #[test]
    fn reasons_fit_into_a_close_frame() {
        for reason in [how_to_allow(true), how_to_allow(false)] { assert!(reason.len() <= 123, "{reason}"); }
        #[cfg(target_os = "macos")]
        assert_eq!(how_to_allow(true), "This phone hasn't signed in to the Mac yet");
    }
}
