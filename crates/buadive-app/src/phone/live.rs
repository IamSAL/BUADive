//! `/api/live`: a phone's hands-free talk, cut into sentences while it goes on.
//!
//! The Mac only says where the pauses are and what it understood so far. The phone answers with the
//! range that is a message, which then waits in the same queue as any other recording.
//!
//! With `?held` it is one recording that ends when the button is let go. The Mac only keeps its sound,
//! so that nothing is left to send by then.
use super::socket::{LOCKED, Phones, REPLACED, SILENCE, close, send};
use super::{MAX_BODY, Phone, Reply, actions};
use buadive_core::DEVICE;
use buadive_voice::VadEngine;
use futures_util::{Sink, Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Error, Message};

const IS_LOCKED: &str = if cfg!(target_os = "macos") { "The Mac is locked" } else { "The PC is locked" };
/// The WebSocket code for a phone that doesn't keep to the rules.
const REFUSED: u16 = 1008;
const RATE: u64 = 16_000;
/// What the voice detector looks at in one go, 32 ms.
const FRAME: usize = 512;
/// This much quiet ends a sentence. Less cuts people off who look for a word.
const PAUSE: u64 = 26 * FRAME as u64;
/// Kept after the last voiced frame, because the detector misses soft word ends.
const TAIL: u64 = 10 * FRAME as u64;
/// Kept before the first one.
const LEAD: u64 = 10 * FRAME as u64;
/// How certain the detector is about real words, and for how many frames in the shortest command.
/// Coughs seldom get there.
const SURE: f32 = 0.9;
const REAL: usize = 2;
/// Two minutes, as for a recording.
const KEPT: usize = MAX_BODY / 2;
/// Someone who talks this long without a pause is cut off. The rest of the two minutes is for the
/// phone's answer to arrive in.
const LONGEST: u64 = 110 * RATE;
/// Speech models make words up when they hear less.
const SHORTEST_PREVIEW: u64 = RATE;
const REST: Duration = Duration::from_millis(400);
const CHECK: Duration = Duration::from_millis(500);
const PING: Duration = Duration::from_secs(20);

/// The Mac as this needs it. Tests bring their own.
pub(super) trait Ears: Send + Sync {
    fn locked(&self) -> bool;
    /// Takes a moment.
    fn detector(&self) -> VadEngine;
    /// Real messages wait to be written down.
    fn busy(&self) -> bool;
    /// What the recording would be written down as, or `None` when the speech model has better things
    /// to do. Takes a while.
    fn preview(&self, pcm: &[u8]) -> Option<String>;
    fn knows(&self, id: &str) -> bool;
    /// `known` brings what [`Self::preview`] made of exactly this sound, unless it is dropped.
    fn take(&self, phone: &str, id: &str, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<(), Reply>;
}

impl Ears for Phone {
    fn locked(&self) -> bool { self.desk().locked }

    fn detector(&self) -> VadEngine {
        let model = self.config.read().voice.vad_model_path.clone();
        // Only its view of single frames is used here, not its own idea of a pause.
        VadEngine::load_or_fallback(Path::new(&model), 1000, 32)
    }

    fn busy(&self) -> bool { actions::QUEUE.is_hearing() }
    fn preview(&self, pcm: &[u8]) -> Option<String> { actions::preview(self, pcm) }
    fn knows(&self, id: &str) -> bool { actions::QUEUE.knows(id) }

    fn take(&self, phone: &str, id: &str, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<(), Reply> {
        actions::keep_voice(self, phone, id, pcm, known)
    }
}

struct Frame { voiced: bool, sure: bool, loud: f32 }

/// Voiced sound since the last cut.
struct Speech {
    /// It has words, as far as the detector can tell.
    real: bool,
    start: u64,
    /// The end of the last voiced frame.
    last: u64,
}

/// The sound that was not taken yet, and where its sentences end. Positions are the phone's numbers.
struct Ear {
    detector: VadEngine,
    begin: u64,
    sound: VecDeque<i16>,
    /// One for each full 512 samples of `sound`.
    frames: VecDeque<Frame>,
    /// Where the sentence being said begins, for the phone.
    cut: u64,
    /// Something said before this was taken or had to be given up.
    lost: u64,
    /// The speech model found no words here.
    empty: Option<Range<u64>>,
}

impl Ear {
    fn new(detector: VadEngine, begin: u64) -> Self {
        Self { detector, begin, sound: VecDeque::new(), frames: VecDeque::new(), cut: begin, lost: begin, empty: None }
    }

    fn end(&self) -> u64 { self.begin + self.sound.len() as u64 }
    fn position(&self, frame: usize) -> u64 { self.begin + (frame * FRAME) as u64 }
    fn judged(&self) -> u64 { self.position(self.frames.len()) }
    fn frame(&self, position: u64) -> usize { (position.saturating_sub(self.begin) as usize).div_ceil(FRAME) }

    /// Answers where sentences ended.
    fn hear(&mut self, sound: &[i16]) -> Vec<u64> {
        self.sound.extend(sound);
        let mut ends = Vec::new();
        while self.end() - self.judged() >= FRAME as u64 {
            let at = self.frames.len() * FRAME;
            let frame: Vec<f32> = self.sound.range(at..at + FRAME).map(|&s| f32::from(s) / 32768.).collect();
            let (voiced, loud, certain, _) = self.detector.process(&frame);
            self.frames.push_back(Frame { voiced, sure: voiced && certain >= SURE, loud });
            if let Some(end) = self.finished() {
                self.cut = end;
                ends.push(end);
            }
        }
        while self.sound.len() > KEPT {
            if self.drop_frame() { self.lost = self.begin; }
        }
        ends
    }

    /// Whether it was voiced.
    fn drop_frame(&mut self) -> bool {
        self.sound.drain(..FRAME);
        self.begin += FRAME as u64;
        self.frames.pop_front().is_some_and(|f| f.voiced)
    }

    fn speech(&self, from: u64) -> Option<Speech> {
        let from_frame = self.frame(from);
        let voiced = || self.frames.iter().enumerate().skip(from_frame).filter(|(_, f)| f.voiced);
        let (first, last) = (voiced().next()?.0, voiced().next_back()?.0);
        Some(Speech {
            real: voiced().filter(|(_, f)| f.sure).count() >= REAL,
            start: self.position(first).saturating_sub(LEAD).max(from).max(self.begin),
            last: self.position(last + 1),
        })
    }

    fn finished(&mut self) -> Option<u64> {
        let speech = self.speech(self.cut)?;
        let now = self.judged();
        if now - speech.last >= PAUSE {
            let end = speech.last + TAIL;
            if speech.real && self.empty != Some(speech.start..end) { return Some(end); }
            let from = self.frame(self.cut);
            for frame in self.frames.iter_mut().skip(from) { frame.voiced = false; }
            return None;
        }
        (now - speech.start >= LONGEST).then(|| self.quietest(speech.start + LONGEST / 2))
    }

    /// The middle of the quietest third of a second since then.
    fn quietest(&mut self, from: u64) -> u64 {
        const WINDOW: usize = 10;
        let from = self.frame(from);
        let loud = |frames: &[Frame]| frames.iter().map(|f| f.loud).sum::<f32>();
        let best = self.frames.make_contiguous()[from..].windows(WINDOW).enumerate()
            .min_by(|(_, a), (_, b)| loud(a).total_cmp(&loud(b))).map_or(0, |(n, _)| n);
        self.position(from + best + WINDOW / 2)
    }

    /// The part of the sentence being said that is worth writing down, and whether it seems to be over.
    fn sentence(&self) -> Option<(Range<u64>, bool)> {
        let speech = self.speech(self.cut).filter(|s| s.real)?;
        let over = self.judged() - speech.last >= TAIL;
        Some((speech.start..if over { speech.last + TAIL } else { self.judged() }, over))
    }

    /// The same sound without the quiet before its first word, unless all of it is `wanted`. `None` when
    /// a part of it isn't here.
    fn part(&self, from: u64, to: u64, wanted: bool) -> Option<Range<u64>> {
        if from < self.lost || from >= to || to > self.end() || to <= self.begin { return None; }
        if wanted { return (from >= self.begin).then_some(from..to); }
        let start = self.speech(from).map(|s| s.start).filter(|start| *start < to);
        Some(start.unwrap_or(from.max(self.begin))..to)
    }

    fn pcm(&self, part: &Range<u64>) -> Vec<u8> {
        let at = |position: u64| (position - self.begin) as usize;
        self.sound.range(at(part.start)..at(part.end)).flat_map(|s| s.to_le_bytes()).collect()
    }

    fn forget(&mut self, to: u64) {
        while !self.frames.is_empty() && self.begin + FRAME as u64 <= to { self.drop_frame(); }
        self.lost = self.lost.max(to);
        self.cut = self.cut.max(to);
    }
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Said {
    Take { id: String, from: u64, to: u64 },
}

/// The number of the first sample, and the samples.
fn read(frame: &[u8]) -> Option<(u64, Vec<i16>)> {
    let (number, sound) = frame.split_first_chunk()?;
    if sound.len() % 2 != 0 { return None; }
    Some((u32::from_be_bytes(*number).into(), sound.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()))
}

/// Stays until the phone leaves. The answer is what to close with.
pub(super) async fn serve(
    to_phone: &mut (impl Sink<Message, Error = Error> + Unpin), from_phone: &mut (impl Stream<Item = Result<Message, Error>> + Unpin),
    phone: &str, ears: Arc<dyn Ears>, talking: &Phones, held: bool,
) -> Option<CloseFrame> {
    if ears.locked() { return close(LOCKED, IS_LOCKED); }
    let replaced = talking.take(phone);
    tokio::select! {
        end = Talk::new(ears, phone, held).run(to_phone, from_phone) => end,
        _ = replaced => close(REPLACED, "Live was opened again on this phone"),
    }
}

/// What was last given to the speech model.
struct Preview {
    part: Range<u64>,
    over: bool,
    /// Where its sentence begins, for the phone.
    from: u64,
    known: Option<mpsc::Receiver<String>>,
    started: Instant,
}

struct Talk {
    phone: String,
    ears: Arc<dyn Ears>,
    /// The phone's button ends the message, and a finger that slides away throws it out. So the Mac
    /// says nothing, writes nothing down before it is asked to, and then takes every sample.
    held: bool,
    listening: Option<JoinHandle<Option<String>>>,
    preview: Option<Preview>,
    /// When the speech model may be asked again.
    again: Instant,
    /// The words the phone shows, and for which sentence.
    shown: (u64, String),
}

impl Talk {
    fn new(ears: Arc<dyn Ears>, phone: &str, held: bool) -> Self {
        Self { phone: phone.into(), ears, held, listening: None, preview: None, again: Instant::now(), shown: (0, String::new()) }
    }

    async fn run(
        mut self, to_phone: &mut (impl Sink<Message, Error = Error> + Unpin), from_phone: &mut (impl Stream<Item = Result<Message, Error>> + Unpin),
    ) -> Option<CloseFrame> {
        let ears = Arc::clone(&self.ears);
        let mut detector = Some(spawn_blocking(move || ears.detector()).await.ok()?);
        let mut ear: Option<Ear> = None;
        let (opened, mut received) = (Instant::now(), 0);
        let mut check = tokio::time::interval(CHECK);
        let mut ping = tokio::time::interval(PING);
        for tick in [&mut check, &mut ping] { tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay); }
        let mut silence = std::pin::pin!(tokio::time::sleep(SILENCE));
        loop {
            let mut say = Vec::new();
            tokio::select! {
                message = from_phone.next() => {
                    silence.as_mut().reset(tokio::time::Instant::now() + SILENCE);
                    match message?.ok()? {
                        Message::Binary(frame) => {
                            let Some((number, sound)) = read(&frame) else { return close(REFUSED, "This isn't sound"); };
                            received += sound.len() as u64;
                            // A phone that was held up may catch up with what it kept, but not without end.
                            if received > KEPT as u64 + (opened.elapsed().as_secs_f64() * RATE as f64) as u64 { return close(REFUSED, "That is too much sound"); }
                            let mut now = ear.take().or_else(|| Some(Ear::new(detector.take()?, number)))?;
                            if number != now.end() { return close(REFUSED, "Some sound is missing"); }
                            let (heard, ends) = spawn_blocking(move || { let ends = now.hear(&sound); (now, ends) }).await.ok()?;
                            ear = Some(heard);
                            if !self.held { say.extend(ends.iter().map(|at| json!({ "t": "pause", "at": at }))); }
                        }
                        Message::Text(text) => {
                            let Ok(Said::Take { id, from, to }) = serde_json::from_str(&text) else { return close(REFUSED, "Dive didn't understand this phone"); };
                            say.push(match self.take(ear.as_mut(), &id, from, to) {
                                Ok(()) => json!({ "t": "taken", "id": id }),
                                Err(Reply { status, body, .. }) => {
                                    let error = serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default()["error"].take();
                                    json!({ "t": "refused", "id": id, "status": status[..3].parse::<u16>().unwrap_or(500), "error": error })
                                }
                            });
                        }
                        Message::Ping(_) | Message::Pong(_) => {}
                        _ => return None,
                    }
                }
                words = async { self.listening.as_mut().expect("checked").await }, if self.listening.is_some() => {
                    self.listening = None;
                    say.extend(self.understood(ear.as_mut()?, words.ok().flatten()));
                }
                _ = check.tick() => if self.ears.locked() { return close(LOCKED, IS_LOCKED); },
                () = &mut silence => return None,
                _ = ping.tick() => send(to_phone, Message::Ping(Default::default())).await.ok()?,
            }
            for what in say { send(to_phone, Message::text(what.to_string())).await.ok()?; }
            if let Some(ear) = &ear { self.listen(ear); }
        }
    }

    fn take(&mut self, ear: Option<&mut Ear>, id: &str, from: u64, to: u64) -> Result<(), Reply> {
        if self.ears.knows(id) { return Ok(()); }
        let missing = || Reply::error("410 Gone", format!("Your {DEVICE} no longer has this part of what you said. Send it again."));
        let ear = ear.ok_or_else(missing)?;
        let part = ear.part(from, to, self.held).ok_or_else(missing)?;
        // A phone whose microphone has another rate can be a sample off, which is a moment of quiet here.
        let same = |p: &&mut Preview| p.part.start == part.start && p.part.end.abs_diff(part.end) <= 1;
        let known = self.preview.as_mut().filter(same).and_then(|p| p.known.take());
        self.ears.take(&self.phone, id, &ear.pcm(&part), known)?;
        ear.forget(to);
        Ok(())
    }

    /// Asks the speech model for the words so far when there is something new and nothing better to do.
    fn listen(&mut self, ear: &Ear) {
        if self.held { return; }
        let Some((part, over)) = ear.sentence().filter(|_| self.listening.is_none()) else { return };
        if self.preview.as_ref().is_some_and(|p| p.part == part) { return; }
        // Once it seems to be over these may be the final words, so they are worth having at once.
        if !over && (self.again > Instant::now() || part.end - part.start < SHORTEST_PREVIEW) { return; }
        if self.ears.busy() { return; }
        let (tell, known) = mpsc::channel();
        let (ears, pcm) = (Arc::clone(&self.ears), ear.pcm(&part));
        self.preview = Some(Preview { part, over, from: ear.cut, known: Some(known), started: Instant::now() });
        self.listening = Some(spawn_blocking(move || {
            let words = ears.preview(&pcm)?;
            let _ = tell.send(words.clone());
            Some(words)
        }));
    }

    fn understood(&mut self, ear: &mut Ear, words: Option<String>) -> Option<serde_json::Value> {
        let preview = self.preview.as_ref()?;
        // The Mac's own microphone needs the speech model as well.
        self.again = Instant::now() + (preview.started.elapsed() * 3 / 2).max(REST);
        let words = words?.trim().to_owned();
        if preview.over && words.is_empty() { ear.empty = Some(preview.part.clone()); }
        if self.shown.0 != ear.cut { self.shown = (ear.cut, String::new()); }
        if preview.from != ear.cut || words == self.shown.1 { return None; }
        self.shown.1.clone_from(&words);
        Some(json!({ "t": "words", "from": ear.cut, "text": words }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_voice::SimpleVad;

    fn ear() -> Ear { Ear::new(VadEngine::Fallback(SimpleVad::new(1000, 32)), 0) }
    fn noise(seconds: f64, loud: i16) -> Vec<i16> {
        (0..(seconds * RATE as f64) as i32).map(|n| if n % 13 < 6 { loud } else { -loud }).collect()
    }
    fn at(seconds: f64) -> u64 { (seconds * RATE as f64) as u64 }

    #[test]
    fn a_pause_ends_a_sentence_and_a_short_break_does_not() {
        let mut ear = ear();
        let said = [noise(1., 1), noise(1., 3000), noise(0.6, 1), noise(1., 3000), noise(1., 1), noise(0.008, 3000), noise(3., 1), noise(1., 3000)].concat();
        let ends: Vec<u64> = said.chunks(1600).flat_map(|part| ear.hear(part)).collect();
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert!((at(3.6) + TAIL..at(3.6) + TAIL + FRAME as u64).contains(&ends[0]), "a little after the last word: {ends:?}");
        let part = ear.part(0, ends[0], false).unwrap();
        assert!((at(1.) - LEAD - FRAME as u64..=at(1.) - LEAD).contains(&part.start) && part.end == ends[0], "without the quiet before it: {part:?}");
        assert_eq!(ear.pcm(&part).len() as u64, (part.end - part.start) * 2);
        ear.forget(ends[0]);
        assert!(ear.begin <= ends[0] && ear.part(ends[0] - 1, ear.end(), false).is_none() && ear.part(0, ends[0], false).is_none());
        let next = ear.part(ends[0], ear.end(), false).unwrap();
        assert!(next.start > at(7.), "the click is not part of it: {next:?}");
        assert!(ear.part(ends[0], ear.end() + 1, false).is_none());
        assert_eq!(ear.sentence().unwrap().0.start, next.start);
    }

    #[test]
    fn talking_without_a_pause_is_cut_where_it_is_quietest() {
        let mut ear = ear();
        let said = [noise(70., 3000), noise(0.3, 900), noise(80., 3000)].concat();
        let ends: Vec<u64> = said.chunks(16_000).flat_map(|part| ear.hear(part)).collect();
        assert_eq!(ends.len(), 1);
        assert!((at(70.)..at(70.3)).contains(&ends[0]), "{ends:?}");
        assert!(ear.sound.len() <= KEPT);
        assert!(ear.part(0, ends[0], false).is_none(), "its start is gone");
        let part = ear.part(ends[0], ear.end(), false).unwrap();
        assert_eq!(part, ends[0]..ear.end());
    }

    #[test]
    fn only_quiet_may_be_missing_from_the_start() {
        let mut ear = ear();
        for part in [noise(200., 1), noise(2., 3000), noise(2., 1)].concat().chunks(1600) { ear.hear(part); }
        assert_eq!((ear.sound.len(), ear.lost), (KEPT, 0));
        let part = ear.part(0, ear.cut, false).unwrap();
        assert!(part.start > at(199.) && part.end - part.start < at(3.), "{part:?}");
        assert!(ear.part(0, ear.cut, true).is_none(), "but not when all of it is wanted");
    }

    struct Deaf;

    impl Ears for Deaf {
        fn locked(&self) -> bool { false }
        fn detector(&self) -> VadEngine { VadEngine::Fallback(SimpleVad::new(1000, 32)) }
        fn busy(&self) -> bool { false }
        fn preview(&self, _: &[u8]) -> Option<String> { None }
        fn knows(&self, _: &str) -> bool { false }
        fn take(&self, _: &str, _: &str, _: &[u8], _: Option<mpsc::Receiver<String>>) -> Result<(), Reply> { Ok(()) }
    }

    #[tokio::test(start_paused = true)]
    async fn a_phone_that_fell_silent_is_let_go() {
        use futures_util::{SinkExt, sink, stream};
        let answers = stream::unfold(10, |left| async move {
            if left == 0 { std::future::pending::<()>().await; }
            tokio::time::sleep(PING).await;
            Some((Ok(Message::Pong(Default::default())), left - 1))
        });
        let started = tokio::time::Instant::now();
        let mut to_phone = sink::drain().sink_map_err(|never| match never {});
        let (mut answers, phones) = (std::pin::pin!(answers), Phones::default());
        let end = serve(&mut to_phone, &mut answers, "a phone", Arc::new(Deaf), &phones, false);
        assert!(tokio::time::timeout(Duration::from_secs(3600), end).await.expect("still open").is_none());
        assert_eq!(started.elapsed().as_secs(), 10 * PING.as_secs() + SILENCE.as_secs());
    }

    #[test]
    fn nothing_but_whole_samples_is_sound() {
        assert_eq!(read(&[0, 0, 1, 2, 0xff, 0x7f, 1, 0]), Some((258, vec![i16::MAX, 1])));
        assert_eq!(read(&[0, 0, 0, 0]), Some((0, vec![])));
        for bad in [&[][..], &[0, 0, 0], &[0, 0, 0, 0, 1]] { assert_eq!(read(bad), None); }
    }
}
