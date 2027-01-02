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
/// This much quiet ends a sentence when its words don't tell. Less cuts people off who look for a word.
const PAUSE: u64 = 26 * FRAME as u64;
/// The same after words that sound finished, and after ones that can't be the end.
const SHORT_PAUSE: u64 = 16 * FRAME as u64;
const LONG_PAUSE: u64 = 35 * FRAME as u64;
/// This much may lie between two sentences of someone who goes on talking.
const BREATH: u64 = 6 * FRAME as u64;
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
const SHORTEST_PREVIEW: u64 = RATE * 4 / 5;
const REST: Duration = Duration::from_millis(250);
/// A slower speech model would still be busy with a breath when the sentence is over.
const QUICK: Duration = Duration::from_millis(120);
const CHECK: Duration = Duration::from_millis(500);
const PING: Duration = Duration::from_secs(20);

/// Someone who is quiet for this long has finished what they were saying, as with the microphone at the Mac.
/// Sentences closer together are one request that grows.
const BREATH_OVER: u64 = LONG_PAUSE;

/// What a sentence is part of: one Live, and one request in it.
pub(super) type Spoken = (u64, usize);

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
    /// Nothing is `spoken` in a held recording.
    fn take(&self, phone: &str, id: &str, spoken: Option<Spoken>, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<(), Reply>;
    /// No more sentences are part of this.
    fn over(&self, spoken: Spoken);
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

    fn take(&self, phone: &str, id: &str, spoken: Option<Spoken>, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<(), Reply> {
        actions::keep_voice(self, phone, id, spoken, pcm, known)
    }

    fn over(&self, spoken: Spoken) { actions::QUEUE.over(&self.desk(), spoken); }
}

/// What the end of a part sounds like.
#[derive(Clone, Copy, PartialEq)]
enum End { Talking, Breath, Over }

struct Frame { voiced: bool, sure: bool, loud: f32 }

/// Nobody ends a sentence with these.
const UNFINISHED: &[&str] = &[
    "a", "an", "and", "as", "at", "because", "but", "except", "for", "from", "if", "into", "its", "my", "of", "or", "our", "than", "the",
    "their", "to", "uh", "um", "when", "which", "while", "who", "with", "your",
];
/// "Turn it on." is a sentence, and "turn it on the" is not.
const EITHER: &[&str] = &["about", "are", "by", "called", "her", "his", "i", "in", "is", "on", "so", "that", "then", "this", "was"];
/// After these the speaker may still mean the sentence before, even when the speech model ended it.
const GOES_ON: &[&str] = &[
    "and", "as", "at", "because", "but", "by", "called", "except", "for", "from", "if", "in", "of", "on", "or", "so", "than", "that", "then",
    "to", "unless", "until", "when", "which", "while", "who", "with", "without",
];

fn bare(word: &str) -> String { word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase() }
fn ends_sentence(word: &str) -> bool { word.ends_with(['.', '?', '!', '。', '？', '！', '।', '؟']) && !word.ends_with("..") }

/// How long to wait for more after these words.
fn patience(words: &str) -> u64 {
    let Some(last) = words.split_whitespace().next_back() else { return PAUSE };
    let (word, ended) = (bare(last), ends_sentence(last));
    let among = |list: &[&str]| list.contains(&word.as_str());
    if last.ends_with(['…', ',', '-', ':']) || last.ends_with("..") || among(UNFINISHED) || !ended && among(EITHER) { return LONG_PAUSE; }
    if ended && !among(EITHER) { SHORT_PAUSE } else { PAUSE }
}

/// The sentence in `all` that ended where `before` did, once the speaker went on with another one.
fn first_of(before: &str, all: &str) -> Option<String> {
    let (count, all) = (before.split_whitespace().count(), all.split_whitespace().collect::<Vec<_>>());
    let [end, next, _, ..] = all.get(count.checked_sub(1)?..)? else { return None };
    (ends_sentence(end) && !GOES_ON.contains(&bare(next).as_str())).then(|| all[..count].join(" "))
}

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
    /// What it understood when the sentence last seemed to be over, and where that was.
    so_far: Option<(Range<u64>, String)>,
    /// Where else the words sounded finished since the last cut, although the speaker went on.
    maybe: Vec<(u64, String)>,
    /// The end of the last voice, also of one that was taken.
    voiced: Option<u64>,
    /// Where someone had been quiet for so long that a new request begins, and where its last voice ended.
    breaths: Vec<(u64, u64)>,
}

impl Ear {
    fn new(detector: VadEngine, begin: u64) -> Self {
        Self { detector, begin, sound: VecDeque::new(), frames: VecDeque::new(), cut: begin, lost: begin, empty: None, so_far: None, maybe: Vec::new(), voiced: None, breaths: Vec::new() }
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
            if voiced { self.voiced = Some(self.judged()); }
            if let Some(last) = self.voiced.filter(|last| self.judged() - last == BREATH_OVER) { self.breaths.push((self.judged(), last)); }
            ends.extend(self.finish());
        }
        while self.sound.len() > KEPT {
            if self.drop_frame() { self.lost = self.begin; }
        }
        ends
    }

    fn finish(&mut self) -> Option<u64> {
        let end = self.finished()?;
        self.cut_at(end);
        Some(end)
    }

    fn cut_at(&mut self, end: u64) {
        self.cut = end;
        self.so_far = None;
        self.maybe.clear();
    }

    /// Brings the words of a part that begins after the last cut. Answers with the sentence that ended, if they show it.
    fn understood(&mut self, part: &Range<u64>, end: End, words: &str) -> Option<(u64, String)> {
        let went_on = |(at, before): &(u64, String)| first_of(before, words).filter(|_| *at < part.end).map(|sentence| (*at, sentence));
        if let Some((at, sentence)) = self.maybe.iter().rev().find_map(went_on) {
            self.cut_at(at);
            return Some((at, sentence));
        }
        if end != End::Talking && patience(words) == SHORT_PAUSE { self.maybe.push((part.end, words.into())); }
        if end != End::Over { return None; }
        if words.is_empty() { self.empty = Some(part.clone()); }
        self.so_far = Some((part.clone(), words.into()));
        self.finish().map(|at| (at, words.into()))
    }

    /// Which request the speech that begins here belongs to.
    fn request(&self, start: u64) -> usize { self.breaths.iter().filter(|(at, _)| *at <= start + LEAD).count() }

    /// Whether everything said in this request was taken, or was no speech.
    fn is_over(&self, request: usize) -> bool {
        self.breaths.get(request).is_some_and(|(_, last)| !self.frames.iter().take(self.frame(*last)).any(|f| f.voiced))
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
        let end = speech.last + TAIL;
        let wait = self.so_far.as_ref().filter(|(part, _)| *part == (speech.start..end)).map_or(PAUSE, |(_, words)| patience(words));
        if now - speech.last >= wait {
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

    /// The part of the sentence being said that is worth writing down.
    fn sentence(&self) -> Option<(Range<u64>, End)> {
        let speech = self.speech(self.cut).filter(|s| s.real)?;
        let (to, end) = match self.judged() - speech.last {
            TAIL.. => (speech.last + TAIL, End::Over),
            BREATH.. => (speech.last + BREATH, End::Breath),
            _ => (self.judged(), End::Talking),
        };
        Some((speech.start..to, end))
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
        if to > self.cut { self.cut_at(to); }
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
    let talk = Talk::new(ears, phone, held);
    tokio::select! {
        end = talk.run(to_phone, from_phone) => end,
        _ = replaced => close(REPLACED, "Live was opened again on this phone"),
    }
}

/// What was last given to the speech model.
struct Preview {
    part: Range<u64>,
    end: End,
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
    /// This Live, and the request in it that may still grow.
    spoken: Spoken,
    listening: Option<JoinHandle<Option<String>>>,
    preview: Option<Preview>,
    /// The speech model was last done within [`QUICK`].
    quick: bool,
    /// When the speech model may be asked again.
    again: Instant,
    /// The words the phone shows, and for which sentence.
    shown: (u64, String),
}

/// However Live ends, nothing more is said.
impl Drop for Talk {
    fn drop(&mut self) { if !self.held { self.ears.over(self.spoken); } }
}

impl Talk {
    fn new(ears: Arc<dyn Ears>, phone: &str, held: bool) -> Self {
        Self { phone: phone.into(), ears, held, spoken: (buadive_voice::next_session(), 0), listening: None, preview: None, quick: false, again: Instant::now(), shown: (0, String::new()) }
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
            if let Some(ear) = &ear {
                self.listen(ear);
                while !self.held && ear.is_over(self.spoken.1) { self.end_request(); }
            }
        }
    }

    fn end_request(&mut self) {
        self.ears.over(self.spoken);
        self.spoken.1 += 1;
    }

    fn take(&mut self, ear: Option<&mut Ear>, id: &str, from: u64, to: u64) -> Result<(), Reply> {
        if self.ears.knows(id) { return Ok(()); }
        let missing = || Reply::error("410 Gone", format!("Your {DEVICE} no longer has this part of what you said. Send it again."));
        let ear = ear.ok_or_else(missing)?;
        let part = ear.part(from, to, self.held).ok_or_else(missing)?;
        // A phone whose microphone has another rate can be a sample off, which is a moment of quiet here.
        let same = |p: &&mut Preview| p.part.start == part.start && p.part.end.abs_diff(part.end) <= 1;
        let known = self.preview.as_mut().filter(same).and_then(|p| p.known.take());
        self.ears.take(&self.phone, id, (!self.held).then(|| (self.spoken.0, ear.request(part.start))), &ear.pcm(&part), known)?;
        ear.forget(to);
        Ok(())
    }

    /// Asks the speech model for the words so far when there is something new and nothing better to do.
    fn listen(&mut self, ear: &Ear) {
        if self.held { return; }
        let Some((part, end)) = ear.sentence().filter(|_| self.listening.is_none()) else { return };
        if self.preview.as_ref().is_some_and(|p| p.part == part) { return; }
        // In a pause these may be the final words, so they are worth having at once.
        if (end == End::Talking || end == End::Breath && !self.quick) && (self.again > Instant::now() || part.end - part.start < SHORTEST_PREVIEW) { return; }
        if self.ears.busy() { return; }
        let (tell, known) = mpsc::channel();
        let (ears, pcm) = (Arc::clone(&self.ears), ear.pcm(&part));
        self.preview = Some(Preview { part, end, from: ear.cut, known: Some(known), started: Instant::now() });
        self.listening = Some(spawn_blocking(move || {
            let words = ears.preview(&pcm)?;
            let _ = tell.send(words.clone());
            Some(words)
        }));
    }

    fn understood(&mut self, ear: &mut Ear, words: Option<String>) -> Vec<serde_json::Value> {
        let Some(preview) = &self.preview else { return Vec::new() };
        // The Mac's own microphone needs the speech model as well.
        let took = preview.started.elapsed();
        self.quick = took <= QUICK;
        self.again = Instant::now() + (took * 3 / 2).max(REST);
        let Some(words) = words.filter(|_| preview.from == ear.cut) else { return Vec::new() };
        let (from, words) = (ear.cut, words.trim());
        let ended = ear.understood(&preview.part, preview.end, words);
        let (words, mut say) = (ended.as_ref().map_or(words, |(_, sentence)| sentence), Vec::new());
        if self.shown.0 != from { self.shown = (from, String::new()); }
        if words != self.shown.1 {
            self.shown.1 = words.into();
            say.push(json!({ "t": "words", "from": from, "text": words }));
        }
        say.extend(ended.as_ref().map(|(at, _)| json!({ "t": "pause", "at": at })));
        say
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

    #[test]
    fn how_long_to_wait_follows_from_the_words() {
        for (words, wait) in [
            ("Open the calendar.", SHORT_PAUSE), ("Stop!", SHORT_PAUSE), ("কাজটা করো।", SHORT_PAUSE), ("", PAUSE), ("open the calendar", PAUSE),
            ("Turn it on.", PAUSE), ("turn it on", LONG_PAUSE), ("Open the...", LONG_PAUSE), ("Open the calendar…", LONG_PAUSE),
            ("Milk, eggs,", LONG_PAUSE), ("Remind me to call the.", LONG_PAUSE), ("Open Safari and", LONG_PAUSE),
        ] { assert_eq!(patience(words), wait, "{words}"); }
    }

    #[test]
    fn a_sentence_ends_while_the_speaker_goes_on() {
        assert_eq!(first_of("Check my email.", "Check my email. There should").as_deref(), Some("Check my email."));
        assert_eq!(first_of("From the bang.", "From the bank. Save the").as_deref(), Some("From the bank."), "with more to go by the model corrects itself");
        for (before, all) in [
            ("Check my email.", "Check my email."), ("Check my email.", "Check my email. There"), ("Open Safari.", "Open Safari. And search for"),
            ("Buy milk.", "Buy milk, eggs and bread."), ("Check.", "Check... my email"), ("", "Check my email."), ("One two three.", "One."),
        ] { assert_eq!(first_of(before, all), None, "{all}"); }
    }

    #[test]
    fn sentences_of_one_breath_are_one_request() {
        let mut ear = ear();
        for (seconds, loud) in [(1., 1), (1., 3000), (0.7, 1), (1., 3000), (1.3, 1), (1., 3000), (0.3, 1)] { ear.hear(&noise(seconds, loud)); }
        assert_eq!([1., 2.7, 5.].map(|start| ear.request(at(start) - LEAD)), [0, 0, 1]);
        assert!(!ear.is_over(0), "nobody took it yet");
        ear.forget(at(4.));
        assert!(ear.is_over(0) && !ear.is_over(1));
        ear.hear(&noise(3., 1));
        assert!(!ear.is_over(1));
        ear.forget(at(7.));
        assert!(ear.is_over(1) && !ear.is_over(2), "one end, however long the quiet");
    }

    /// One piece after the other, each with what is understood once it was said.
    fn told(said: &[(f64, i16, &str)]) -> Vec<(u64, String)> {
        let (mut ear, mut told) = (ear(), Vec::new());
        for (seconds, loud, words) in said {
            told.extend(ear.hear(&noise(*seconds, *loud)).into_iter().map(|at| (at, "pause".into())));
            if let Some((part, end)) = ear.sentence().filter(|_| !words.is_empty()) { told.extend(ear.understood(&part, end, words)); }
        }
        told
    }

    #[test]
    fn words_that_sound_finished_need_a_shorter_pause() {
        let at = |told: &[(u64, String)]| told.iter().map(|(at, _)| *at as f64 / RATE as f64).collect::<Vec<_>>();
        let done = told(&[(1., 3000, ""), (0.4, 1, "Open it now."), (0.2, 1, "")]);
        assert!(done.len() == 1 && (1.3..1.4).contains(&at(&done)[0]), "{done:?}");
        assert_eq!(told(&[(1., 3000, ""), (0.4, 1, "Open the..."), (0.6, 1, "")]), []);
        assert_eq!(told(&[(1., 3000, ""), (0.4, 1, "Open the..."), (0.8, 1, "")]).len(), 1, "but not without end");
        assert_eq!(told(&[(1., 3000, ""), (0.6, 1, "")]), [], "nobody has said yet what it was");
        assert_eq!(told(&[(1., 3000, ""), (0.7, 1, "Open it now.")]), [(done[0].0, "Open it now.".into())], "the words came late");
    }

    #[test]
    fn a_short_gap_ends_a_sentence_once_another_one_follows() {
        for gap in [0.25, 0.4] {
            let on = told(&[(1., 3000, ""), (gap, 1, "Check my email."), (0.8, 3000, "Check my email. There should"), (0.5, 3000, "There should be a")]);
            assert!(on.len() == 1 && on[0].1 == "Check my email." && (1.15..1. + gap + 0.04).contains(&(on[0].0 as f64 / RATE as f64)), "{on:?}");
            assert_eq!(told(&[(1., 3000, ""), (gap, 1, "Open Safari."), (0.8, 3000, "Open Safari and search for")]), []);
        }
        assert_eq!(told(&[(1., 3000, ""), (0.1, 1, "Check my email."), (0.8, 3000, "Check my email. There should")]), [], "no gap to cut at");
    }

    struct Deaf;

    impl Ears for Deaf {
        fn locked(&self) -> bool { false }
        fn detector(&self) -> VadEngine { VadEngine::Fallback(SimpleVad::new(1000, 32)) }
        fn busy(&self) -> bool { false }
        fn preview(&self, _: &[u8]) -> Option<String> { None }
        fn knows(&self, _: &str) -> bool { false }
        fn take(&self, _: &str, _: &str, _: Option<Spoken>, _: &[u8], _: Option<mpsc::Receiver<String>>) -> Result<(), Reply> { Ok(()) }
        fn over(&self, _: Spoken) {}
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
