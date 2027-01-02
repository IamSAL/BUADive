//! The user's own words, learned from what Dive heard and read. Kept on this computer only.
use buadive_core::DEVICE;
use buadive_voice::ContextSpeechCorrector;
use buadive_voice::words::{Said, Suggestion, Word, Words};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How often to look whether there is something new to learn from.
const LOOK: Duration = Duration::from_secs(300);

pub struct Book {
    dir: PathBuf,
    words: Words,
    suggestions: Vec<Suggestion>,
    apps: Vec<String>,
    corrector: ContextSpeechCorrector,
    /// The log as it was when it was last studied.
    studied: Option<SystemTime>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

fn today() -> i64 { chrono::Utc::now().timestamp() / 86_400 }

impl Book {
    fn open(dir: PathBuf, corrector: ContextSpeechCorrector, apps: Vec<String>) -> Self {
        let words = match std::fs::read(dir.join("personal-words.json")) {
            Ok(raw) => serde_json::from_slice(&raw).unwrap_or_else(|e| {
                tracing::warn!("Could not read the personal words: {e}");
                // A newer list must not replace what may still be saved.
                let _ = std::fs::rename(dir.join("personal-words.json"), dir.join("personal-words.damaged.json"));
                Words::default()
            }),
            Err(_) => Words::default(),
        };
        let book = Self { dir, words, suggestions: Vec::new(), apps, corrector, studied: None };
        book.corrector.set_personal_words(book.words.fixes(today()));
        book
    }

    fn keep(&self, words: &Words) -> anyhow::Result<()> {
        let (file, stage) = (self.dir.join("personal-words.json"), self.dir.join("personal-words.json.new"));
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(&stage, serde_json::to_vec_pretty(words)?)?;
        Ok(std::fs::rename(stage, file)?)
    }

    fn change(&mut self, change: impl FnOnce(&mut Words) -> Result<(), &'static str>) -> Result<(), String> {
        let mut words = self.words.clone();
        change(&mut words)?;
        self.keep(&words).map_err(|e| {
            tracing::warn!("Could not save the personal words: {e:#}");
            format!("Couldn't save this on your {DEVICE}. Try again.")
        })?;
        self.words = words;
        self.corrector.set_personal_words(self.words.fixes(today()));
        self.studied = None;
        Ok(())
    }

    fn log(&self) -> PathBuf { self.dir.join("memory").join("session-log.md") }
}

fn rows(log: &str) -> Vec<Said<'_>> {
    log.lines().filter_map(|line| line.split_once("**Goal**: ")?.1.split_once(" | **Result**: ")).map(|(you, dive)| Said { you, dive }).collect()
}

/// Learns from the log when it changed. Nobody waits for the lock while it does.
fn study(book: &Mutex<Option<Book>>) {
    let (log, mut words, apps) = {
        let book = book.lock();
        let Some(book) = &*book else { return };
        let written = changed(&book.log());
        if book.studied.is_some() && book.studied == written { return; }
        (book.log(), book.words.clone(), book.apps.clone())
    };
    let (before, written) = (words.clone(), changed(&log));
    let text = std::fs::read(&log).unwrap_or_default();
    let suggestions = words.study(&rows(&String::from_utf8_lossy(&text)), &apps, today());
    if let Some(book) = book.lock().as_mut() {
        // The user was quicker. The next look sees what they changed.
        if book.words != before { return; }
        if words != before {
            if let Err(e) = book.keep(&words) { tracing::warn!("Could not save the personal words: {e:#}"); }
            book.words = words;
        }
        book.corrector.set_personal_words(book.words.fixes(today()));
        (book.suggestions, book.studied) = (suggestions, Some(written.unwrap_or(SystemTime::UNIX_EPOCH)));
    }
}

fn changed(path: &Path) -> Option<SystemTime> { path.metadata().ok()?.modified().ok() }

pub fn start(corrector: ContextSpeechCorrector, apps: Vec<String>) {
    let Some(dir) = buadive_core::AppConfig::config_path().parent().map(Path::to_path_buf) else { return };
    *BOOK.lock() = Some(Book::open(dir, corrector, apps));
    let _ = std::thread::Builder::new().name("personal-words".into()).spawn(|| loop {
        study(&BOOK);
        std::thread::park_timeout(LOOK);
    }).map(|learner| *LEARNER.lock() = Some(learner.thread().clone()));
}

static LEARNER: Mutex<Option<std::thread::Thread>> = Mutex::new(None);

pub fn list() -> (Vec<Word>, Vec<Suggestion>) {
    BOOK.lock().as_ref().map_or_else(Default::default, |b| (b.words.words.clone(), b.suggestions.clone()))
}

fn with(work: impl FnOnce(&mut Book) -> Result<(), String>) -> Result<(), String> {
    let done = BOOK.lock().as_mut().map_or_else(|| Err("Dive is still starting. Try again.".into()), work);
    if let Some(learner) = &*LEARNER.lock() { learner.unpark(); }
    done
}

pub fn add(word: &str, heard: Option<&str>) -> Result<(), String> {
    with(|b| {
        b.change(|words| words.add(word, heard, today()))?;
        b.suggestions.retain(|s| match (&s.heard, heard) {
            (Some(had), Some(heard)) => !had.eq_ignore_ascii_case(heard.trim()),
            (None, _) => !s.word.as_ref().is_some_and(|w| w.eq_ignore_ascii_case(word.trim())),
            _ => true,
        });
        Ok(())
    })
}

pub fn remove(word: &str) -> Result<(), String> {
    with(|b| b.change(|words| { words.remove(word); Ok(()) }))
}

pub fn skip(heard: Option<&str>, word: Option<&str>) -> Result<(), String> {
    with(|b| {
        b.change(|words| { words.skip(heard, word); Ok(()) })?;
        b.suggestions.retain(|s| s.heard.as_deref() != heard || s.word.as_deref() != word);
        Ok(())
    })
}

/// Names that someone typed are spelled right.
pub fn typed(text: &str) {
    if let Some(book) = BOOK.lock().as_mut() {
        let mut words = book.words.clone();
        if words.typed(text) && book.keep(&words).is_ok() { book.words = words; }
    }
}

/// For pictures of the window.
pub fn preview() {
    let mut book = Book::open(std::env::temp_dir().join("buadive-preview"), ContextSpeechCorrector::new(), Vec::new());
    let some = |text: &str| Some(text.to_owned());
    book.words.words = vec![
        Word { word: "Excalidraw".into(), heard: vec!["excalydro".into(), "x cali draw".into()], learned: true, used: 0 },
        Word { word: "Mahfuzur".into(), heard: Vec::new(), learned: false, used: 0 },
    ];
    book.suggestions = vec![Suggestion { heard: some("Boardive"), word: some("BUA Dive") }, Suggestion { heard: None, word: some("Kubernetes") }, Suggestion { heard: some("blippy"), word: None }];
    *BOOK.lock() = Some(book);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_learned_is_used_kept_and_can_be_taken_back() {
        let dir = std::env::temp_dir().join(format!("buadive-words-{}", buadive_core::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("memory")).unwrap();
        let log = dir.join("memory/session-log.md");
        let row = |you: &str, dive: &str| format!("- [2027-01-02 10:00:00] **Goal**: {you} | **Result**: {dive}\n");
        std::fs::write(&log, [row("open it", "Excalidraw is open."), row("close it", "Closed Excalidraw."), row("open excalydro", "Nothing | found.")].concat()).unwrap();
        let corrector = ContextSpeechCorrector::new();
        let book = Mutex::new(Some(Book::open(dir.clone(), corrector.clone(), Vec::new())));
        assert_eq!(corrector.correct("open excalydro").corrected, "open excalydro");
        study(&book);
        assert_eq!(corrector.correct("open excalydro").corrected, "open Excalidraw");
        let again = ContextSpeechCorrector::new();
        Book::open(dir.clone(), again.clone(), Vec::new());
        assert_eq!(again.correct("open excalydro").corrected, "open Excalidraw", "also after a restart");

        book.lock().as_mut().unwrap().change(|w| { w.remove("Excalidraw"); Ok(()) }).unwrap();
        assert_eq!(corrector.correct("open excalydro").corrected, "open excalydro");
        study(&book);
        assert_eq!(corrector.correct("open excalydro").corrected, "open excalydro", "never again");

        std::fs::write(dir.join("personal-words.json"), "{\"words\": [").unwrap();
        assert!(Book::open(dir.clone(), again, Vec::new()).words.words.is_empty());
        assert!(dir.join("personal-words.damaged.json").exists(), "nothing is thrown away");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Every sentence goes through this.
    #[test]
    fn fixing_words_takes_no_time() {
        let corrector = ContextSpeechCorrector::new();
        let said = "Okay, open the calendar and move the meeting with Anna to Thursday, then tell her about it. ".repeat(3);
        let time = || { let at = std::time::Instant::now(); for _ in 0..200 { corrector.correct(&said); } at.elapsed() / 200 };
        let before = time();
        corrector.set_personal_words((0..500).map(|n| (format!("heard{n}"), format!("Word{n}"))).collect());
        let after = time();
        println!("{before:?} before, {after:?} with 500 words");
        assert!(after < before + Duration::from_millis(5), "{before:?} {after:?}");
    }
}
