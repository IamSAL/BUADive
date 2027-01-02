//! Messages from phones, in the order they arrived, until recordings are written down. Then they are the same
//! as talking or typing at the Mac: a running task gets them at once, and without one they start a task.
use super::super::{Phone, Reply, live::Spoken};
use super::mac;
use anyhow::Context;
use buadive_core::{DEVICE, SteerEvent, SteerSignal, SteeringHub, TraceEventKind, TraceStore};
use buadive_voice::{classify_speech_signal, is_cancel_command, next_session, steerer::has_actionable_text};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Seek, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Notify;

const MOST: usize = 50;
/// A command this old may no longer be wanted by the time someone unlocks the Mac. The same as on the phone.
const STALE: Duration = Duration::from_secs(15 * 60);
/// A phone that fell silent without a word leaves no request open for longer.
const OPEN: Duration = Duration::from_secs(4);
const LOCKED: &str = if cfg!(target_os = "macos") { "Your Mac is locked. Unlock it, then ask again." }
    else { "Your PC is locked. Unlock it, then ask again." };
/// Between two recordings, so the microphone at the Mac can catch up with what was said there.
const PAUSE: Duration = Duration::from_millis(200);

pub static QUEUE: Queue = Queue::new();

/// What the queue has to know about the rest of Dive.
pub struct Desk<'a> {
    pub hub: &'a SteeringHub,
    pub traces: &'a TraceStore,
    pub new_session: &'a AtomicBool,
    pub running: bool,
    pub locked: bool,
    /// An approval is open.
    pub asking: bool,
}

struct Message {
    id: String,
    /// The phone it came from.
    from: String,
    /// The clock, because `Instant` stands still while the Mac sleeps.
    at: SystemTime,
    recorded: bool,
    /// What it is a sentence of, in Live.
    spoken: Option<Spoken>,
    /// It came while the Mac was locked, which only a Stop may.
    only_stop: bool,
    /// `None` until a recording is written down.
    you: Option<String>,
    sound: Option<File>,
    /// Brings the words of `sound` when someone is writing it down already.
    known: Option<mpsc::Receiver<String>>,
    failed: Option<String>,
    /// How often New had been asked for.
    page: u64,
    /// How often Stop had been asked for. `None` while a stopped task is still ending, because that
    /// can count its own Stop again.
    stops: Option<u64>,
    /// The session and utterance it was given to start a task. It stays here until the conversation shows it.
    started: Option<(Option<u64>, Option<u64>)>,
}

impl Message {
    fn waits(&self) -> bool { self.failed.is_none() && self.started.is_none() }

    fn fail(&mut self, reason: impl Into<String>) {
        self.failed = Some(reason.into());
        self.sound = None;
        self.known = None;
    }
}

/// A request from Live that grows with every sentence, as speech at the Mac does while someone talks.
struct Growing {
    spoken: Spoken,
    session: u64,
    utterance: u64,
    revision: u64,
    text: String,
    /// How often Stop had been asked for. Nothing is added to what was stopped.
    stops: u64,
    at: Instant,
}

struct Line {
    messages: VecDeque<Message>,
    growing: Option<Growing>,
    /// The last request of a Live that nothing more is added to.
    over: Option<Spoken>,
    /// Every id a phone used lately, so sending a message again never runs it twice.
    known: VecDeque<String>,
    page: u64,
    /// The page Dive has open.
    open: u64,
    /// Someone is writing recordings down.
    hearing: bool,
    /// The Mac was locked at the last look.
    locked: bool,
}

pub struct Queue {
    line: Mutex<Line>,
    changed: Notify,
}

impl Line {
    fn push(&mut self, desk: &Desk, from: &str, id: &str, spoken: Option<Spoken>, you: Option<&str>, sound: Option<File>, known: Option<mpsc::Receiver<String>>) {
        self.remember(id);
        self.messages.push_back(Message {
            id: id.into(), from: from.into(), at: SystemTime::now(), recorded: sound.is_some(), spoken, only_stop: desk.locked, you: you.map(Into::into), sound, known, failed: None, page: self.page, stops: None, started: None,
        });
    }

    fn remember(&mut self, id: &str) {
        if self.known.len() >= 500 { self.known.pop_front(); }
        self.known.push_back(id.into());
    }

    fn knows(&self, id: &str) -> bool {
        self.known.iter().any(|known| known == id)
    }

    fn room(&self) -> Result<(), Reply> {
        if self.messages.iter().filter(|m| m.waits()).count() < MOST { return Ok(()); }
        Err(Reply::error("429 Too Many Requests", format!("{MOST} messages are waiting already. Let Dive catch up first.")))
    }

    fn find(&self, id: &str, which: impl Fn(&Message) -> bool) -> Option<usize> {
        self.messages.iter().position(|m| m.id == id && which(m))
    }

    /// Catches up with what happened since the last look.
    fn settle(&mut self, desk: &Desk) {
        self.messages.retain(|m| m.started.is_none_or(|spoken| !shown(desk.traces, spoken)));
        if !desk.locked && self.locked {
            for m in self.messages.iter_mut().filter(|m| m.waits() && m.at.elapsed().is_ok_and(|age| age > STALE)) {
                m.fail(format!("Your {DEVICE} was locked for a while, so Dive hasn't done this. Send it again if you still want it."));
            }
        }
        self.locked = desk.locked;
        // Failed ones are kept until the user removes them, but not without end.
        while self.messages.iter().filter(|m| m.failed.is_some()).count() > MOST {
            let oldest = self.messages.iter().position(|m| m.failed.is_some());
            oldest.map(|at| self.messages.remove(at));
        }
        let stops = desk.hub.cancel_epoch();
        let ending = desk.running && desk.hub.is_cancelled();
        for m in self.messages.iter_mut().filter(|m| m.waits()) {
            match m.stops {
                None if !ending => m.stops = Some(stops),
                // Stopped at the Mac.
                Some(before) if before != stops => m.fail("stopped"),
                _ => {}
            }
        }
        let next = self.messages.iter().filter(|m| m.failed.is_none()).map(|m| m.page).min().unwrap_or(self.page);
        if next > self.open {
            self.open = next;
            desk.new_session.store(true, Ordering::SeqCst);
        }
    }

    /// Gives what is ready to the running task, as the microphone and the text field at the Mac do. An open
    /// approval, a lock, a Stop that is still ending the task and New keep it here.
    fn speak(&mut self, desk: &Desk) {
        self.complete(desk.hub);
        let busy = desk.running || self.messages.iter().any(|m| m.started.is_some());
        if !busy || desk.locked || desk.asking || desk.hub.is_cancelled() || desk.new_session.load(Ordering::SeqCst) { return; }
        while let Some(at) = self.messages.iter().position(Message::waits).filter(|&at| self.messages[at].you.is_some()) {
            let Some(message) = self.messages.remove(at) else { return };
            let text = message.you.as_deref().unwrap_or_default();
            if app_command(desk.hub, text) { continue; }
            let event = self.event(desk.hub, &message, text);
            desk.hub.send(event);
        }
        self.settle(desk);
    }

    /// What the microphone or the text field at the Mac would send.
    fn event(&mut self, hub: &SteeringHub, message: &Message, text: &str) -> SteerEvent {
        let count = |text: &str| text.split_whitespace().count();
        let mut event = match message.spoken {
            Some(spoken) => {
                let stops = hub.cancel_epoch();
                let mut growing = self.growing.take().filter(|g| g.spoken == spoken && g.stops == stops).unwrap_or_else(|| Growing {
                    spoken, session: spoken.0, utterance: next_session(), revision: 0, text: String::new(), stops, at: Instant::now(),
                });
                if !growing.text.is_empty() { growing.text.push(' '); }
                growing.text.push_str(text);
                growing.revision += 1;
                growing.at = Instant::now();
                let last = self.over.is_some_and(|over| over.0 == spoken.0 && over.1 >= spoken.1) && !self.messages.iter().any(|m| m.spoken == Some(spoken) && m.waits());
                let event = if last { SteerEvent::voice_final(&growing.text, count(&growing.text)) }
                    else { SteerEvent::voice_partial(&growing.text, text, count(&growing.text)).with_prefix_tail(&growing.text, "") };
                let event = event.in_session(growing.session).in_utterance(growing.utterance).with_revision(growing.revision)
                    .with_signal(classify_speech_signal(&growing.text));
                if !last { self.growing = Some(growing); }
                event
            }
            None if message.recorded => SteerEvent::voice_final(text, count(text)).in_session(next_session()).with_signal(classify_speech_signal(text)),
            None => SteerEvent::text_final(text, count(text)).in_session(next_session()),
        };
        if message.recorded { event = event.with_intent_generation(hub.intent_generation()).with_raw_transcript(text); }
        event.cancel_epoch = Some(hub.cancel_epoch());
        event
    }

    /// Tells the task that the request is complete, once all of it was said.
    fn complete(&mut self, hub: &SteeringHub) {
        let waits = |line: &Self, spoken| line.messages.iter().any(|m| m.spoken == Some(spoken) && m.waits());
        let Some(g) = self.growing.take_if(|g| g.at.elapsed() > OPEN || self.over.is_some_and(|over| over.0 != g.spoken.0 || over.1 >= g.spoken.1)) else { return };
        if waits(self, g.spoken) { self.growing = Some(g); return; }
        if g.stops != hub.cancel_epoch() { return; }
        hub.send(SteerEvent::utterance_end(&g.text, g.text.split_whitespace().count(), g.revision + 1).in_session(g.session).in_utterance(g.utterance));
    }

    /// Ends the task and drops what waits in front of `end`. The messages behind it stay.
    fn stop(&mut self, desk: &Desk, end: usize) -> usize {
        self.settle(desk);
        let later = self.messages.split_off(end.min(self.messages.len()));
        let dropped = self.messages.iter().filter(|m| m.waits()).count();
        self.messages.retain(|m| m.failed.is_some());
        self.messages.extend(later);
        desk.hub.request_cancel();
        for m in self.messages.iter_mut() { m.stops = None; }
        dropped
    }
}

impl Queue {
    pub const fn new() -> Self {
        let line = Line { messages: VecDeque::new(), growing: None, over: None, known: VecDeque::new(), page: 0, open: 0, hearing: false, locked: false };
        Self { line: Mutex::new(line), changed: Notify::const_new() }
    }

    /// Answers whether it runs right away or waits.
    pub fn text(&self, desk: &Desk, from: &str, id: &str, text: &str) -> Result<&'static str, Reply> {
        check(id)?;
        let mut line = self.line.lock();
        if line.knows(id) { return Ok(if line.find(id, Message::waits).is_some() { "waiting" } else { "running" }); }
        if means_stop(text) {
            line.remember(id);
            line.stop(desk, usize::MAX);
            line.settle(desk);
            return Ok("running");
        }
        if desk.locked { return Err(locked()); }
        line.settle(desk);
        line.room()?;
        let first = !desk.running && !desk.asking && line.messages.iter().all(|m| m.failed.is_some());
        line.push(desk, from, id, None, Some(text), None, None);
        line.settle(desk);
        line.speak(desk);
        self.changed.notify_one();
        Ok(if first || line.find(id, |_| true).is_none() { "running" } else { "waiting" })
    }

    /// `spoken` is what it is a sentence of, in Live.
    ///
    /// Answers whether someone has to start writing recordings down, with [`Self::hear`]. If `known` is
    /// dropped without words, this recording is written down like the others.
    pub fn voice(&self, desk: &Desk, from: &str, id: &str, spoken: Option<Spoken>, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<bool, Reply> {
        check(id)?;
        let mut line = self.line.lock();
        if line.knows(id) { return Ok(false); }
        // Nobody knows yet whether it is a Stop.
        if desk.locked && !desk.running { return Err(locked()); }
        line.settle(desk);
        line.room()?;
        // The lock is held, so a message that arrives a moment later also comes later.
        let sound = keep(pcm).map_err(|e| {
            tracing::warn!("Could not keep a recording: {e:#}");
            Reply::error("503 Service Unavailable", format!("Your {DEVICE} couldn't keep this recording. Its disk may be full."))
        })?;
        line.push(desk, from, id, spoken, None, Some(sound), known);
        line.settle(desk);
        Ok(!std::mem::replace(&mut line.hearing, true))
    }

    /// Nothing more is added to this request from Live.
    pub fn over(&self, desk: &Desk, spoken: Spoken) {
        let mut line = self.line.lock();
        line.over = Some(spoken);
        line.complete(desk.hub);
    }

    pub fn knows(&self, id: &str) -> bool { self.line.lock().knows(id) }
    pub fn is_hearing(&self) -> bool { self.line.lock().hearing }

    /// Writes recordings down one after the other until none is left. `write` may take its time.
    pub async fn hear<W>(&self, phone: &Phone, write: W)
    where W: Fn(File) -> Result<String, String> + Clone + Send + 'static {
        while let Some((id, sound, known)) = self.next_sound() {
            let write = write.clone();
            let words = tokio::task::spawn_blocking(move || known.and_then(|k| k.recv().ok()).map_or_else(|| write(sound), Ok)).await;
            self.heard(&phone.desk(), &id, words.unwrap_or_else(|_| Err("The speech model didn't answer. Try again.".into())));
            tokio::time::sleep(PAUSE).await;
        }
    }

    fn next_sound(&self) -> Option<(String, File, Option<mpsc::Receiver<String>>)> {
        let mut line = self.line.lock();
        let next = line.messages.iter_mut().find_map(|m| Some((m.id.clone(), m.sound.take()?, m.known.take())));
        line.hearing = next.is_some();
        next
    }

    fn heard(&self, desk: &Desk, id: &str, words: Result<String, String>) {
        let mut line = self.line.lock();
        line.settle(desk);
        // Removed or stopped meanwhile.
        let Some(at) = line.find(id, Message::waits) else { return };
        match words.as_deref().map(str::trim) {
            Err(problem) => line.messages[at].fail(problem),
            Ok("") => line.messages[at].fail("silence"),
            Ok(text) if means_stop(text) => {
                line.messages.remove(at);
                line.stop(desk, at);
            }
            Ok(_) if desk.locked && line.messages[at].only_stop => line.messages[at].fail(LOCKED),
            // The microphone at the Mac leaves these out too.
            Ok(text) if line.messages[at].spoken.is_some() && !has_actionable_text(text) => { line.messages.remove(at); }
            Ok(text) => line.messages[at].you = Some(text.into()),
        }
        line.settle(desk);
        line.speak(desk);
        self.changed.notify_one();
    }

    /// The message whose turn it is. Only for the loop that starts tasks, which is asking because the last
    /// one is over.
    fn start(&self, desk: &Desk) -> Option<SteerEvent> {
        let mut line = self.line.lock();
        line.settle(desk);
        // Given out before, but no task came of it.
        for m in line.messages.iter_mut() { m.started = None; }
        line.settle(desk);
        while !desk.running && !desk.locked && !desk.asking {
            let at = line.messages.iter().position(Message::waits)?;
            let text = line.messages[at].you.clone()?;
            if app_command(desk.hub, &text) {
                line.messages.remove(at);
                line.settle(desk);
                continue;
            }
            let Some(mut message) = line.messages.remove(at) else { continue };
            let event = line.event(desk.hub, &message, &text);
            message.started = Some((event.session, event.utterance));
            line.messages.insert(at, message);
            line.speak(desk);
            return Some(event);
        }
        None
    }

    #[cfg(test)]
    pub fn clear(&self) {
        *self.line.lock() = Queue::new().line.into_inner();
    }

    fn is_waiting(&self) -> bool {
        self.line.lock().messages.iter().any(|m| m.failed.is_none())
    }

    /// Hands a message to the running task, as if it was said at the Mac.
    pub fn now(&self, desk: &Desk, id: &str) -> Result<(), Reply> {
        let mut line = self.line.lock();
        line.settle(desk);
        let at = line.find(id, |m| m.waits() && m.you.is_some()).ok_or_else(gone)?;
        if desk.locked { return Err(locked()); }
        let busy = desk.running || line.messages.iter().any(|m| m.started.is_some());
        let Some(message) = line.messages.remove(at) else { return Err(gone()) };
        let text = message.you.as_deref().unwrap_or_default();
        if !app_command(desk.hub, text) {
            if busy {
                let event = line.event(desk.hub, &message, text);
                desk.hub.send(event);
            } else {
                line.messages.push_front(message);
                self.changed.notify_one();
            }
        }
        line.settle(desk);
        Ok(())
    }

    pub fn remove(&self, desk: &Desk, id: &str) -> Result<(), Reply> {
        let mut line = self.line.lock();
        line.settle(desk);
        let at = line.find(id, |m| m.started.is_none()).ok_or_else(gone)?;
        line.messages.remove(at);
        line.settle(desk);
        self.changed.notify_one();
        Ok(())
    }

    /// Drops what this phone, or without one any phone, still has here. A task that runs goes on.
    pub fn forget(&self, phone: Option<&str>) {
        self.line.lock().messages.retain(|m| m.started.is_some() || phone.is_some_and(|phone| phone != m.from));
        self.changed.notify_one();
    }

    pub fn stop(&self, desk: &Desk) -> usize {
        let mut line = self.line.lock();
        let dropped = line.stop(desk, usize::MAX);
        line.settle(desk);
        dropped
    }

    /// Messages from now on belong to a fresh conversation.
    pub fn new_page(&self, desk: &Desk) {
        let mut line = self.line.lock();
        line.page += 1;
        line.settle(desk);
    }

    /// The `queue` part of the state.
    pub fn state(&self, desk: &Desk) -> Value {
        let mut line = self.line.lock();
        line.settle(desk);
        line.speak(desk);
        line.messages.iter().map(|m| {
            let state = if m.failed.is_some() { "failed" } else if m.you.is_none() { "hearing" } else { "waiting" };
            json!({ "id": m.id, "you": m.you, "state": state, "reason": m.failed })
        }).collect()
    }
}

impl Phone {
    /// Waits for the next message from a phone whose turn it is. Nothing is lost when this is given up.
    pub async fn next_message(&self) -> SteerEvent {
        loop {
            if let Some(event) = QUEUE.start(&self.desk()) {
                mac::wake_display();
                return event;
            }
            // Nobody tells when the Mac is unlocked, so look again while something waits.
            let again = if QUEUE.is_waiting() { Duration::from_millis(200) } else { Duration::from_secs(3600) };
            let _ = tokio::time::timeout(again, QUEUE.changed.notified()).await;
        }
    }

    pub(in crate::phone) fn desk(&self) -> Desk<'_> {
        Desk {
            hub: &self.hub,
            traces: &self.harness.traces,
            new_session: &self.new_session,
            running: self.harness.live_status.read().running,
            #[cfg(not(test))]
            locked: mac::locked(),
            #[cfg(test)]
            locked: super::tests::LOCKED.load(Ordering::SeqCst),
            asking: crate::confirm::waiting().is_some(),
        }
    }
}

fn check(id: &str) -> Result<(), Reply> {
    if !id.is_empty() && id.len() <= 100 { return Ok(()); }
    Err(Reply::error("400 Bad Request", "Dive didn't understand this phone. Open the page again."))
}

fn locked() -> Reply {
    Reply::error("423 Locked", LOCKED)
}

fn gone() -> Reply {
    Reply::error("409 Conflict", "This message is no longer waiting.")
}

fn means_stop(text: &str) -> bool {
    classify_speech_signal(text) == SteerSignal::Stop || is_cancel_command(text)
        // What the harness itself understands, but only while a task runs.
        || buadive_agent::gives_up(text)
}

/// Carries out a command for Dive itself. `false` when it is one for a task.
fn app_command(hub: &SteeringHub, text: &str) -> bool {
    buadive_core::app_command::parse(text).inspect(|commands| { hub.send_app_commands(commands); }).is_some()
}

/// A conversation shows what was said in this session and utterance.
fn shown(traces: &TraceStore, spoken: (Option<u64>, Option<u64>)) -> bool {
    traces.with_runs(|runs| runs.iter().rev().any(|run| run.events.iter().rev().any(|ev| {
        ev.kind == TraceEventKind::UserUtterance && ev.correlation.as_ref().is_some_and(|c| (c.session_id, c.utterance_id) == spoken)
    })))
}

/// Fifty long recordings would take 200 MB of memory. This file has no name, so nobody else can open it
/// and the system frees it once it is closed, also when Dive crashes.
fn keep(pcm: &[u8]) -> anyhow::Result<File> {
    let path = std::env::temp_dir().join(format!("buadive-{}", buadive_core::Uuid::new_v4()));
    let mut options = File::options();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    // FILE_FLAG_DELETE_ON_CLOSE
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0400_0000);
    let mut file = options.open(&path)?;
    #[cfg(unix)]
    std::fs::remove_file(&path)?;
    file.write_all(pcm).context("writing")?;
    file.rewind()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_core::{AppCommand, CorrelationIds, RunTrace, SteerSource, TraceEvent};

    /// Dive without anything behind it.
    struct Fake { hub: SteeringHub, traces: TraceStore, new_session: AtomicBool, running: bool, locked: bool, asking: bool, queue: Queue }

    impl Fake {
        fn new() -> Self {
            Self { hub: SteeringHub::new(), traces: TraceStore::new(), new_session: AtomicBool::new(false),
                running: false, locked: false, asking: false, queue: Queue::new() }
        }
        fn desk(&self) -> Desk<'_> {
            Desk { hub: &self.hub, traces: &self.traces, new_session: &self.new_session,
                running: self.running, locked: self.locked, asking: self.asking }
        }
        /// The text is also the id.
        fn text(&self, text: &str) -> &'static str { self.queue.text(&self.desk(), "a phone", text, text).ok().unwrap() }
        fn voice(&self, id: &str) { self.queue.voice(&self.desk(), "a phone", id, None, id.as_bytes(), None).ok().unwrap(); }
        /// A sentence of Live session 9, already understood.
        fn live(&self, id: &str, words: &str) {
            self.queue.voice(&self.desk(), "a phone", id, Some((9, 0)), id.as_bytes(), None).ok().unwrap();
            self.heard(id, Ok(words));
        }
        /// Writes down the oldest recording, whose id has to be this.
        fn heard(&self, id: &str, words: Result<&str, &str>) {
            let (next, mut sound, _) = self.queue.next_sound().unwrap();
            assert_eq!((next.as_str(), std::io::read_to_string(&mut sound).unwrap().as_str()), (id, id));
            self.queue.heard(&self.desk(), id, words.map(Into::into).map_err(Into::into));
        }
        fn next(&self) -> Option<String> {
            let event = self.queue.start(&self.desk())?;
            self.show(&event);
            Some(event.text)
        }
        /// What the harness does with an event at once.
        fn show(&self, event: &SteerEvent) {
            let mut run = RunTrace::new("", "test", "model", "low");
            run.events.push(TraceEvent::new(0, TraceEventKind::UserUtterance, "You", &event.text)
                .with_correlation(CorrelationIds { session_id: event.session, utterance_id: event.utterance, ..Default::default() }));
            self.traces.start_run(run);
        }
        fn waiting(&self) -> Vec<(String, String)> {
            self.queue.state(&self.desk()).as_array().unwrap().iter().map(|m| {
                let text = |key: &str| m[key].as_str().unwrap_or_default().to_owned();
                (text("id"), if m["reason"].is_null() { text("state") } else { text("reason") })
            }).collect()
        }
        fn now(&self, id: &str) -> Option<&'static str> { self.queue.now(&self.desk(), id).err().map(|r| r.status) }
        fn remove(&self, id: &str) -> Option<&'static str> { self.queue.remove(&self.desk(), id).err().map(|r| r.status) }
        fn fresh(&self) -> bool { self.new_session.swap(false, Ordering::SeqCst) }
    }

    fn list(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter().map(|&(id, state)| (id.into(), state.into())).collect()
    }

    #[test]
    fn text_waits_for_the_recordings_sent_before_it() {
        let dive = Fake::new();
        dive.voice("v1");
        dive.voice("v2");
        assert_eq!(dive.text("Open mail"), "waiting");
        assert_eq!(dive.waiting(), list(&[("v1", "hearing"), ("v2", "hearing"), ("Open mail", "waiting")]));
        assert_eq!(dive.next(), None);
        dive.heard("v1", Ok(" Open Chrome "));
        assert_eq!(dive.next().as_deref(), Some("Open Chrome"));
        assert_eq!(dive.next(), None, "v2 isn't written down");
        dive.heard("v2", Err("The speech model isn't ready."));
        assert_eq!(dive.next().as_deref(), Some("Open mail"), "a failed one blocks nobody");
        assert_eq!(dive.waiting(), list(&[("v2", "The speech model isn't ready.")]));
        assert_eq!(dive.text("Open notes"), "running", "nor makes the next one wait");
        assert_eq!((dive.remove("v2"), dive.remove("v2")), (None, Some("409 Conflict")));
    }

    #[test]
    fn silence_is_a_failure_that_stays_until_it_is_removed() {
        let dive = Fake::new();
        dive.voice("v1");
        dive.heard("v1", Ok("  "));
        assert_eq!((dive.waiting(), dive.next()), (list(&[("v1", "silence")]), None));
        assert_eq!(dive.queue.stop(&dive.desk()), 0);
        assert_eq!(dive.waiting(), list(&[("v1", "silence")]));
        assert_eq!((dive.now("v1"), dive.remove("v1"), dive.waiting()), (Some("409 Conflict"), None, vec![]));
    }

    #[test]
    fn an_approval_and_a_locked_mac_hold_the_queue() {
        let mut dive = Fake::new();
        dive.asking = true;
        assert_eq!(dive.text("Open mail"), "waiting");
        assert_eq!(dive.next(), None);
        (dive.asking, dive.locked) = (false, true);
        assert_eq!(dive.next(), None);
        assert_eq!(dive.queue.text(&dive.desk(), "a phone", "b", "Open Chrome").err().map(|r| r.status), Some("423 Locked"));
        assert_eq!(dive.queue.voice(&dive.desk(), "a phone", "c", None, b"", None).err().map(|r| r.status), Some("423 Locked"));
        assert_eq!(dive.now("Open mail"), Some("423 Locked"));
        assert_eq!(dive.waiting(), list(&[("Open mail", "waiting")]));
        dive.locked = false;
        assert_eq!(dive.next().as_deref(), Some("Open mail"));
        assert_eq!(dive.queue.text(&dive.desk(), "a phone", "b", "Open Chrome").ok(), Some("running"), "a refused one may be sent again");
    }

    #[test]
    fn stop_is_heard_on_a_locked_mac_and_nothing_else() {
        let mut dive = Fake::new();
        dive.running = true;
        dive.voice("before");
        dive.locked = true;
        for id in ["open", "stop"] { dive.voice(id); }
        dive.heard("before", Ok("Open mail"));
        dive.heard("open", Ok("Open Chrome"));
        assert_eq!(dive.waiting(), list(&[("before", "waiting"), ("open", LOCKED), ("stop", "hearing")]));
        assert!(!dive.hub.is_cancelled());
        dive.heard("stop", Ok("Stop."));
        assert!(dive.hub.is_cancelled());
        assert_eq!(dive.waiting(), list(&[("open", LOCKED)]));
    }

    #[test]
    fn what_waited_long_for_the_lock_is_not_done_without_asking() {
        let mut dive = Fake::new();
        dive.asking = true;
        dive.text("Open mail");
        dive.voice("v1");
        for m in dive.queue.line.lock().messages.iter_mut() { m.at -= STALE + Duration::from_secs(1); }
        dive.text("Open notes");
        assert_eq!(dive.waiting()[0].1, "waiting", "a long approval is no reason");
        (dive.asking, dive.locked) = (false, true);
        assert_eq!((dive.next(), dive.waiting()[0].1.as_str()), (None, "waiting"));
        dive.locked = false;
        assert_eq!(dive.next().as_deref(), Some("Open notes"));
        let waiting = dive.waiting();
        assert!(waiting.len() == 2 && waiting.iter().all(|m| m.1.contains("locked for a while")), "{waiting:?}");
        assert!(dive.queue.next_sound().is_none());
    }

    #[test]
    fn a_phone_that_is_gone_leaves_nothing_to_do() {
        let mut dive = Fake::new();
        (dive.running, dive.asking) = (true, true);
        for (phone, id) in [("lost", "a"), ("mine", "b"), ("lost", "c")] { dive.queue.text(&dive.desk(), phone, id, "Open mail").ok().unwrap(); }
        dive.queue.voice(&dive.desk(), "lost", "v", None, b"v", None).ok().unwrap();
        let (id, ..) = dive.queue.next_sound().unwrap();
        dive.queue.forget(Some("lost"));
        dive.queue.heard(&dive.desk(), &id, Ok("Open Chrome".into()));
        assert_eq!(dive.waiting(), list(&[("b", "waiting")]));
        assert!(!dive.hub.is_cancelled());
        dive.queue.forget(None);
        assert_eq!(dive.waiting(), vec![]);
    }

    #[test]
    fn giving_up_on_the_task_waits_for_nothing() {
        let mut dive = Fake::new();
        dive.running = true;
        dive.text("Open mail");
        assert_eq!(dive.text("Never mind"), "running");
        assert_eq!((dive.hub.is_cancelled(), dive.waiting()), (true, vec![]));
    }

    #[test]
    fn a_repeated_id_never_counts_twice() {
        let mut dive = Fake::new();
        assert_eq!((dive.text("Open mail"), dive.text("Open mail")), ("running", "waiting"));
        assert_eq!(dive.next().as_deref(), Some("Open mail"));
        assert_eq!((dive.text("Open mail"), dive.next()), ("running", None), "also when it is history");
        dive.voice("v1");
        dive.voice("v1");
        assert_eq!(dive.waiting().len(), 1);
        dive.remove("v1");
        dive.voice("v1");
        assert_eq!(dive.waiting(), vec![]);
        dive.running = true;
        dive.queue.text(&dive.desk(), "a phone", "s", "Stop").ok().unwrap();
        dive.text("Open Chrome");
        let stops = dive.hub.cancel_epoch();
        dive.queue.text(&dive.desk(), "a phone", "s", "Stop").ok().unwrap();
        assert_eq!((dive.hub.cancel_epoch(), dive.waiting().len()), (stops, 1), "a late repeat of Stop stops nothing new");
        for id in ["".to_owned(), "a".repeat(101)] {
            assert_eq!(dive.queue.text(&dive.desk(), "a phone", &id, "Hi").err().map(|r| r.status), Some("400 Bad Request"));
        }
    }

    #[test]
    fn a_spoken_stop_drops_what_was_sent_before_it_and_nothing_after() {
        let mut dive = Fake::new();
        dive.running = true;
        dive.text("Open mail");
        for id in ["v1", "v2", "v3"] { dive.voice(id); }
        dive.text("Open notes");
        dive.heard("v1", Ok("Open Chrome"));
        dive.heard("v2", Ok("Okay, stop it."));
        assert!(dive.hub.is_cancelled());
        assert_eq!(dive.waiting(), list(&[("v3", "hearing"), ("Open notes", "waiting")]));
        // The task counts its own Stop once more while it ends.
        dive.hub.request_cancel();
        dive.running = false;
        dive.heard("v3", Ok("Open Safari"));
        assert_eq!(dive.next().as_deref(), Some("Open Safari"));
        assert_eq!(dive.next().as_deref(), Some("Open notes"));
    }

    #[test]
    fn stop_on_the_phone_empties_the_queue_also_while_a_recording_is_written_down() {
        let dive = Fake::new();
        dive.voice("v1");
        dive.text("Open mail");
        let (id, ..) = dive.queue.next_sound().unwrap();
        assert_eq!(dive.queue.stop(&dive.desk()), 2);
        dive.queue.heard(&dive.desk(), &id, Ok("Open Chrome".into()));
        assert_eq!((dive.waiting(), dive.next()), (vec![], None));
        dive.text("Open mail again");
        dive.queue.text(&dive.desk(), "a phone", "s", "Cancel everything.").ok().unwrap();
        assert!(dive.waiting().is_empty());
    }

    #[test]
    fn stop_at_the_mac_leaves_the_messages_to_be_seen_but_not_run() {
        let dive = Fake::new();
        dive.voice("v1");
        dive.text("Open mail");
        dive.hub.request_cancel();
        dive.text("Open notes");
        assert_eq!(dive.waiting(), list(&[("v1", "stopped"), ("Open mail", "stopped"), ("Open notes", "waiting")]));
        assert!(dive.queue.next_sound().is_none(), "its sound is gone");
        assert_eq!((dive.next().as_deref(), dive.next()), (Some("Open notes"), None));
    }

    #[test]
    fn now_steers_a_running_task_or_goes_first() {
        let mut dive = Fake::new();
        let mut events = dive.hub.subscribe();
        (dive.running, dive.asking) = (true, true);
        dive.voice("v1");
        for text in ["Open mail", "Open notes"] { dive.text(text); }
        assert_eq!(dive.now("v1"), Some("409 Conflict"), "not written down yet");
        assert_eq!(dive.now("Open notes"), None);
        assert_eq!(events.try_recv().unwrap().text, "Open notes");
        assert_eq!(dive.now("Open notes"), Some("409 Conflict"));
        (dive.running, dive.asking) = (false, false);
        assert_eq!(dive.now("Open mail"), None);
        assert!(events.try_recv().is_err());
        assert_eq!(dive.next().as_deref(), Some("Open mail"));

        // Given to the loop, but not running yet.
        dive.heard("v1", Ok("Draw a house"));
        assert_eq!(dive.queue.start(&dive.desk()).unwrap().text, "Draw a house");
        assert_eq!((dive.now("v1"), dive.remove("v1")), (Some("409 Conflict"), Some("409 Conflict")));
        assert_eq!(dive.text("Make it blue"), "running");
        assert_eq!(events.try_recv().unwrap().text, "Make it blue");
    }

    #[test]
    fn a_message_is_the_same_as_talking_at_the_mac() {
        let mut dive = Fake::new();
        let mut events = dive.hub.subscribe();
        // One breath is one request that grows, also while the first part is only on its way to the loop.
        dive.live("l1", "Write a report.");
        assert!(events.try_recv().is_err(), "the loop that starts tasks asks for it");
        let first = dive.queue.start(&dive.desk()).unwrap();
        dive.live("l2", "Make it short.");
        let second = events.try_recv().unwrap();
        dive.show(&first);
        dive.running = true;
        dive.live("l3", "Um.");
        dive.queue.over(&dive.desk(), (9, 0));
        let end = events.try_recv().unwrap();
        assert_eq!([&first, &second, &end].map(|ev| ev.text.as_str()), ["Write a report.", "Write a report. Make it short.", "Write a report. Make it short."]);
        assert!(second.extends(&first) && !second.is_final && second.delta.as_deref() == Some("Make it short."), "{second:?}");
        assert!(end.is_final && !end.text_changed && end.signal == SteerSignal::UtteranceEnd && end.revision > second.revision, "{end:?}");
        assert!([&first, &second, &end].iter().all(|ev| ev.session == Some(9) && ev.utterance == first.utterance && ev.source != SteerSource::TextFinal));
        // After a longer pause it is another one. The words may be known only when it is over.
        dive.queue.voice(&dive.desk(), "a phone", "l4", Some((9, 1)), b"l4", None).ok().unwrap();
        dive.queue.over(&dive.desk(), (9, 1));
        dive.heard("l4", Ok("Book a table."));
        let next = events.try_recv().unwrap();
        assert!(next.text == "Book a table." && next.is_final && next.text_changed && next.session == Some(9) && next.utterance > first.utterance, "{next:?}");
        assert!(events.try_recv().is_err() && dive.waiting().is_empty());
        // Typed and recorded messages are requests of their own, and keep their order.
        dive.voice("v1");
        assert_eq!((dive.text("Open mail"), events.try_recv().is_err()), ("waiting", true));
        dive.heard("v1", Ok("Use blue."));
        let (recorded, typed) = (events.try_recv().unwrap(), events.try_recv().unwrap());
        assert_eq!((recorded.text.as_str(), recorded.source, typed.text.as_str(), typed.source), ("Use blue.", SteerSource::VoiceFinal, "Open mail", SteerSource::TextFinal));
        assert!(recorded.session.is_some() && recorded.session != Some(9));
        assert_eq!((dive.text("Open notes"), events.try_recv().unwrap().text.as_str(), dive.waiting()), ("running", "Open notes", vec![]));
    }

    #[test]
    fn nothing_is_added_to_what_was_stopped() {
        let mut dive = Fake::new();
        let mut events = dive.hub.subscribe();
        dive.running = true;
        dive.live("l1", "Write a report.");
        dive.live("l2", "Stop.");
        dive.running = false;
        dive.live("l3", "Open Safari.");
        let next = dive.queue.start(&dive.desk()).unwrap();
        assert_eq!((events.try_recv().unwrap().text.as_str(), next.text.as_str()), ("Write a report.", "Open Safari."));
        assert!(!dive.hub.stopped_since(&next));
    }

    #[test]
    fn what_keeps_a_message_from_the_task() {
        let mut dive = Fake::new();
        let mut events = dive.hub.subscribe();
        let mut told = || events.try_recv().ok().map(|ev| ev.text).filter(|text| !text.is_empty());
        dive.running = true;
        // Never an answer to an approval.
        dive.asking = true;
        dive.live("l1", "Yes, use blue.");
        assert_eq!((told(), dive.waiting()), (None, list(&[("l1", "waiting")])));
        dive.asking = false;
        assert_eq!((dive.waiting(), told().as_deref()), (vec![], Some("Yes, use blue.")));
        // After New it is for a fresh conversation.
        dive.queue.new_page(&dive.desk());
        dive.live("l2", "Open Chrome");
        assert_eq!((told(), dive.waiting()), (None, list(&[("l2", "waiting")])));
        assert!(dive.fresh());
        // A task that is being stopped takes nothing, and a Stop is never late.
        dive.live("l3", "Stop.");
        assert!(dive.hub.is_cancelled());
        dive.live("l4", "Open Safari");
        assert_eq!((told(), dive.waiting()), (None, list(&[("l4", "waiting")])));
        dive.running = false;
        assert_eq!(dive.next().as_deref(), Some("Open Safari"));
    }

    #[test]
    fn a_message_stays_visible_until_the_conversation_shows_it() {
        let dive = Fake::new();
        dive.text("Open mail");
        let event = dive.queue.start(&dive.desk()).unwrap();
        assert_eq!(dive.waiting().len(), 1);
        dive.show(&event);
        assert_eq!(dive.waiting(), vec![]);
        dive.text("Open Chrome");
        // The loop asks again although nothing came of it.
        assert_eq!(dive.queue.start(&dive.desk()).unwrap().text, "Open Chrome");
        let event = dive.queue.start(&dive.desk()).unwrap();
        assert_eq!(event.text, "Open Chrome");
        dive.show(&event);
        dive.traces.start_run(RunTrace::new("Said at the Mac", "test", "model", "low"));
        assert_eq!(dive.next(), None, "also when another conversation was started since");
    }

    #[test]
    fn new_only_counts_for_later_messages() {
        let dive = Fake::new();
        dive.queue.new_page(&dive.desk());
        assert!(dive.fresh(), "nothing waits");
        dive.text("Open mail");
        dive.voice("v1");
        dive.queue.new_page(&dive.desk());
        dive.text("Open notes");
        dive.text("Open Chrome");
        assert_eq!((dive.next().as_deref(), dive.fresh()), (Some("Open mail"), false));
        dive.heard("v1", Err("no"));
        assert_eq!((dive.next().as_deref(), dive.fresh()), (Some("Open notes"), true), "a failed one holds nothing up");
        assert_eq!((dive.next().as_deref(), dive.fresh()), (Some("Open Chrome"), false));
        dive.text("Open mail again");
        dive.queue.new_page(&dive.desk());
        assert!(!dive.fresh());
        dive.queue.stop(&dive.desk());
        assert!(dive.fresh(), "the next command at the Mac is also fresh");
    }

    #[test]
    fn commands_for_dive_itself_keep_their_turn_and_start_nothing() {
        let mut dive = Fake::new();
        let mut app = dive.hub.subscribe_app_commands();
        (dive.running, dive.asking) = (true, true);
        for text in ["Open mail", "Hide the notch", "Show the notch", "Open notes"] { dive.text(text); }
        assert_eq!(dive.now("Show the notch"), None);
        assert_eq!(app.try_recv().unwrap(), AppCommand::ShowNotch);
        (dive.running, dive.asking) = (false, false);
        assert!(app.try_recv().is_err());
        assert_eq!(dive.next().as_deref(), Some("Open mail"));
        assert_eq!((app.try_recv().unwrap(), dive.waiting()), (AppCommand::HideNotch, vec![]), "what comes after it follows at once");
    }

    #[test]
    fn fifty_may_wait() {
        let mut dive = Fake::new();
        dive.running = true;
        for n in 0..MOST { if n % 2 == 0 { dive.voice(&n.to_string()) } else { dive.text(&n.to_string()); } }
        assert_eq!(dive.queue.voice(&dive.desk(), "a phone", "more", None, b"", None).err().map(|r| r.status), Some("429 Too Many Requests"));
        assert_eq!(dive.queue.text(&dive.desk(), "a phone", "more", "more").err().map(|r| r.status), Some("429 Too Many Requests"));
        dive.queue.text(&dive.desk(), "a phone", "s", "Stop").ok().expect("Stop always gets through");
        assert_eq!(dive.text("more"), "waiting");
        for n in 0..=MOST { dive.voice(&format!("v{n}")); dive.heard(&format!("v{n}"), Ok("")); }
        assert_eq!(dive.waiting().iter().filter(|(_, state)| state == "silence").count(), MOST);
    }

    #[test]
    fn a_kept_recording_leaves_no_file_behind() {
        let left = || std::fs::read_dir(std::env::temp_dir()).unwrap().flatten()
            .filter(|f| f.metadata().is_ok_and(|m| m.len() == 3_840_001)).count();
        let mut sound = keep(&vec![7; 3_840_001]).unwrap();
        if cfg!(unix) { assert_eq!(left(), 0); }
        let mut read = Vec::new();
        std::io::Read::read_to_end(&mut sound, &mut read).unwrap();
        assert_eq!(read, vec![7; 3_840_001]);
        drop(sound);
        assert_eq!(left(), 0);
    }
}
