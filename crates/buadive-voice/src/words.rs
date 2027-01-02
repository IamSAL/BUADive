//! The user's own words: names of people, tools and projects that no speech model knows.
//!
//! Dive reads them correctly on screen and hears them wrong. This brings the two together by sound. A word
//! that was only ever heard is never taken for a spelling, and an ordinary English word is never replaced
//! unless the user asked for it.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Lower case and sorted. Where it comes from is in `assets/english-LICENSE.txt`.
const ENGLISH: &str = include_str!("../assets/english.txt");
/// Shorter names sound like too many other words.
const SHORTEST: usize = 5;
/// How alike a heard word and a name have to be, from 0 to 2: half for the letters and half for the sound.
const SURE: f32 = 1.5;
const MAYBE: f32 = 1.2;
/// By how much the next best name has to be further away.
const CLEAR: f32 = 0.5;
/// A name has to turn up in this many messages before Dive fixes it without asking.
const OFTEN: usize = 2;
const SUGGESTED: usize = 10;
/// Days after which a word that Dive learned by itself and nobody used is left alone.
const FORGOTTEN: i64 = 120;
const MOST: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub word: String,
    /// What it was heard as.
    #[serde(default)]
    pub heard: Vec<String>,
    /// Dive found it by itself.
    #[serde(default)]
    pub learned: bool,
    /// Days since 1970 when it last turned up.
    #[serde(default)]
    pub used: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    /// `None` for a name that was not heard wrong yet.
    pub heard: Option<String>,
    /// `None` when Dive knows no spelling for it.
    pub word: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Words {
    #[serde(default)]
    pub words: Vec<Word>,
    /// What the user doesn't want, as heard and word in lower case. Never suggested or learned again.
    #[serde(default)]
    unwanted: Vec<(String, String)>,
    /// Names the user typed.
    #[serde(default)]
    typed: Vec<String>,
}

/// What Dive was told and what it answered, oldest first.
pub struct Said<'a> { pub you: &'a str, pub dive: &'a str }

fn english(word: &str) -> bool {
    static WORDS: std::sync::LazyLock<HashSet<&str>> = std::sync::LazyLock::new(|| ENGLISH.lines().collect());
    let low = word.to_lowercase();
    // "don't", "Anna's"
    low.contains(['\'', '’']) || WORDS.contains(low.as_str()) || low.strip_suffix('s').is_some_and(|one| WORDS.contains(one))
}

fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().filter(|t| !t.contains("://") && !t.trim_end_matches(['.', ',']).contains(['.', '/', '@', '_', '\\', '=']))
        .flat_map(|t| t.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')).map(|t| t.trim_matches(['\'', '’']))
}

/// The words of a text that no dictionary has.
fn unusual(text: &str) -> impl Iterator<Item = &str> {
    tokens(text).filter(|t| t.chars().count() >= SHORTEST && t.chars().all(|c| c.is_ascii_alphabetic()) && !english(t))
}

/// Roughly how a word sounds: consonants that sound the same are one letter, and vowels count only at the start.
fn sound(word: &str) -> String {
    let w = word.to_ascii_lowercase();
    let w = [("ph", "f"), ("ck", "k"), ("qu", "k"), ("gh", "g"), ("x", "ks"), ("ce", "s"), ("ci", "s"), ("cy", "s"), ("c", "k"), ("q", "k"),
        ("z", "s"), ("v", "f"), ("dg", "j"), ("ge", "j"), ("gi", "j"), ("h", ""), ("w", "")].iter().fold(w, |w, (from, to)| w.replace(from, to));
    let mut out = String::new();
    for (n, c) in w.chars().enumerate() {
        let c = if "aeiou".contains(c) { if n > 0 { continue } else { '*' } } else if c == 'y' && n > 0 { continue } else { c };
        if !out.ends_with(c) { out.push(c); }
    }
    out
}

fn alike(a: &str, b: &str) -> f32 {
    let longest = a.chars().count().max(b.chars().count()).max(1);
    1. - crate::corrector::levenshtein(a, b) as f32 / longest as f32
}

fn likeness(heard: &str, name: &str) -> f32 {
    let letters = alike(&heard.to_ascii_lowercase(), &name.to_ascii_lowercase());
    let sounds = alike(&sound(heard), &sound(name));
    if letters < 0.5 || sounds < 0.6 { 0. } else { letters + sounds }
}

fn same(a: &str, b: &str) -> bool { a.to_lowercase() == b.to_lowercase() }

/// A name as it is written most often, and in how many messages it was.
fn names(said: &[Said], apps: &[String], typed: &[String]) -> Vec<(String, usize)> {
    let mut seen: BTreeMap<String, HashMap<&str, usize>> = BTreeMap::new();
    for Said { you, dive } in said {
        // The answer may only repeat what was heard.
        let echo: HashSet<String> = tokens(you).map(str::to_lowercase).collect();
        let once: HashSet<&str> = unusual(dive).filter(|w| w.starts_with(|c: char| c.is_uppercase()) && !echo.contains(&w.to_lowercase())).collect();
        for w in once { *seen.entry(w.to_lowercase()).or_default().entry(w).or_default() += 1; }
    }
    for w in apps.iter().chain(typed).flat_map(|text| unusual(text)) { *seen.entry(w.to_lowercase()).or_default().entry(w).or_default() += OFTEN; }
    seen.into_values().map(|ways| {
        let all = ways.values().sum();
        let (way, _) = ways.into_iter().max_by_key(|&(way, n)| (n, way)).expect("one at least");
        (way.to_owned(), all)
    }).collect()
}

impl Words {
    /// What to write instead of what was heard.
    pub fn fixes(&self, today: i64) -> Vec<(String, String)> {
        self.words.iter().filter(|w| !w.learned || today - w.used <= FORGOTTEN)
            .flat_map(|w| w.heard.iter().map(|heard| (heard.clone(), w.word.clone()))).collect()
    }

    pub fn typed(&mut self, text: &str) -> bool {
        let new: Vec<String> = unusual(text).filter(|w| !self.typed.iter().any(|t| same(t, w))).map(str::to_owned).collect();
        let any = !new.is_empty();
        self.typed.extend(new);
        let over = self.typed.len().saturating_sub(MOST);
        self.typed.drain(..over);
        any
    }

    /// The user wants this word, also in place of what was heard.
    pub fn add(&mut self, word: &str, heard: Option<&str>, today: i64) -> Result<(), &'static str> {
        let clean = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let (word, heard) = (clean(word), heard.map(clean).filter(|h| !h.is_empty()));
        let fits = |text: &str| (1..=60).contains(&text.chars().count());
        if !fits(&word) || !heard.as_deref().is_none_or(fits) { return Err("A word can have up to 60 characters."); }
        if self.words.len() >= MOST { return Err("That is as many words as Dive can keep. Remove one first."); }
        self.unwanted.retain(|(h, w)| !(same(w, &word) && heard.as_deref().is_none_or(|heard| same(h, heard))));
        self.put(&word, heard, false, today);
        Ok(())
    }

    fn put(&mut self, word: &str, heard: Option<String>, learned: bool, today: i64) {
        // One sound has one meaning.
        if let Some(heard) = &heard { for w in &mut self.words { w.heard.retain(|h| !same(h, heard)); } }
        let at = self.words.iter().position(|w| same(&w.word, word)).unwrap_or_else(|| {
            self.words.insert(0, Word { word: word.into(), heard: Vec::new(), learned, used: today });
            0
        });
        let entry = &mut self.words[at];
        entry.used = today;
        if !learned { (entry.word, entry.learned) = (word.into(), false); }
        entry.heard.extend(heard.filter(|h| h != word));
    }

    pub fn remove(&mut self, word: &str) {
        for w in self.words.extract_if(.., |w| same(&w.word, word)) {
            self.unwanted.extend(w.heard.iter().map(|h| (h.to_lowercase(), w.word.to_lowercase())));
            self.unwanted.push((String::new(), w.word.to_lowercase()));
        }
    }

    pub fn skip(&mut self, heard: Option<&str>, word: Option<&str>) {
        self.unwanted.push((heard.unwrap_or_default().to_lowercase(), word.unwrap_or_default().to_lowercase()));
    }

    fn unwanted(&self, heard: &str, word: &str) -> bool {
        self.unwanted.iter().any(|(h, w)| *h == heard.to_lowercase() && *w == word.to_lowercase())
    }

    /// Learns what is certain and answers with what the user may want to confirm, newest first.
    pub fn study(&mut self, said: &[Said], apps: &[String], today: i64) -> Vec<Suggestion> {
        let mut names = names(said, apps, &self.typed);
        // What the user confirmed is a spelling like any other, and one that is sure.
        for w in self.words.iter().filter(|w| !w.word.contains(' ')) {
            match names.iter_mut().find(|(n, _)| same(n, &w.word)) {
                Some(known) => *known = (w.word.clone(), known.1.max(OFTEN)),
                None => names.push((w.word.clone(), OFTEN)),
            }
        }
        let mut maybe: Vec<Suggestion> = Vec::new();
        let mut done = HashSet::new();
        for heard in said.iter().rev().flat_map(|s| unusual(s.you)) {
            if !done.insert(heard.to_lowercase()) { continue; }
            if let Some((name, _)) = names.iter().find(|(name, _)| same(name, heard)) {
                if let Some(w) = self.words.iter_mut().find(|w| same(&w.word, name)) { w.used = today; }
                continue;
            }
            if self.words.iter().any(|w| w.heard.iter().any(|h| same(h, heard))) { continue; }
            let mut near: Vec<(f32, &String, usize)> = names.iter().map(|(name, often)| (likeness(heard, name), name, *often))
                .filter(|(like, name, _)| *like >= MAYBE && !self.unwanted(heard, name) && !self.unwanted("", name)).collect();
            near.sort_by(|a, b| b.0.total_cmp(&a.0));
            let next = near.get(1).map_or(0., |n| n.0);
            match near.first() {
                Some(&(like, name, often)) if like >= SURE && like - next >= CLEAR && often >= OFTEN => {
                    let name = name.clone();
                    self.put(&name, Some(heard.into()), true, today);
                }
                Some((_, name, _)) => maybe.push(Suggestion { heard: Some(heard.into()), word: Some(name.to_string()) }),
                None if !self.unwanted(heard, "") => maybe.push(Suggestion { heard: Some(heard.into()), word: None }),
                None => {}
            }
        }
        // Names that were read a lot are likely to be said one day.
        let mut often: Vec<_> = names.into_iter().filter(|(name, n)| *n > OFTEN && !self.words.iter().any(|w| same(&w.word, name)) && !self.unwanted("", name)
            && !maybe.iter().any(|m| m.word.as_ref().is_some_and(|w| same(w, name)))).collect();
        often.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        // A spelling to confirm is worth more than a riddle.
        let (fixes, riddles): (Vec<_>, Vec<_>) = maybe.into_iter().partition(|m| m.word.is_some());
        fixes.into_iter().chain(often.into_iter().take(SUGGESTED / 2).map(|(name, _)| Suggestion { heard: None, word: Some(name) }))
            .chain(riddles).take(SUGGESTED).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 20_000;
    fn said<'a>(of: &[(&'a str, &'a str)]) -> Vec<Said<'a>> { of.iter().map(|&(you, dive)| Said { you, dive }).collect() }
    fn fix(heard: &str, word: &str) -> (String, String) { (heard.into(), word.into()) }

    #[test]
    fn a_name_that_was_read_often_is_learned_from_how_it_sounds() {
        let mut words = Words::default();
        let maybe = words.study(&said(&[("open the whiteboard", "Excalidraw is open."), ("close it", "Closed Excalidraw."), ("open excalydro", "I found nothing.")]), &[], DAY);
        assert_eq!((words.fixes(DAY), maybe), (vec![fix("excalydro", "Excalidraw")], vec![]));
        assert!(words.words[0].learned);
        assert_eq!(words.fixes(DAY + FORGOTTEN), words.fixes(DAY));
        assert_eq!(words.fixes(DAY + FORGOTTEN + 1), [], "nobody used it for months");
        words.study(&said(&[("open Excalidraw", "Done.")]), &["Excalidraw".into()], DAY + 300);
        assert_eq!(words.fixes(DAY + 300).len(), 1, "used again");
    }

    #[test]
    fn what_is_not_certain_is_only_suggested() {
        // Once is not often.
        let mut words = Words::default();
        let maybe = words.study(&said(&[("where is it", "In Ljubljana."), ("show me Lubliana", "Here.")]), &[], DAY);
        assert_eq!((words.fixes(DAY), maybe), (vec![], vec![Suggestion { heard: Some("Lubliana".into()), word: Some("Ljubljana".into()) }]));
        // Two names are as near.
        let apps = ["Tarmin".to_owned(), "Tarmon".into()];
        let maybe = words.study(&said(&[("open tarmen", "Which one?")]), &apps, DAY);
        assert!(words.fixes(DAY).is_empty() && maybe[0].heard.as_deref() == Some("tarmen"), "{maybe:?}");
    }

    #[test]
    fn dive_never_learns_from_what_it_heard_wrong_or_replaces_an_ordinary_word() {
        let mut words = Words::default();
        let maybe = words.study(&said(&[("open excalydro", "Excalydro isn't installed."), ("start excalydro", "I can't find Excalydro."), ("close excalidro", "Nothing to close.")]), &[], DAY);
        assert!(words.words.is_empty() && maybe.iter().all(|m| m.word.is_none()), "{maybe:?}");
        let apps = ["Kloude".to_owned(), "Downlods".into(), "Printz".into()];
        words.study(&said(&[("the cloud printed what I downloads", "Done.")]), &apps, DAY);
        assert!(words.words.is_empty());
    }

    #[test]
    fn what_the_user_decides_stays_decided() {
        let log = [("open the whiteboard", "Excalidraw is open."), ("close it", "Closed Excalidraw."), ("open excalydro", "Nothing.")];
        let mut words = Words::default();
        words.study(&said(&log), &[], DAY);
        words.remove("excalidraw");
        for _ in 0..2 { words.study(&said(&log), &[], DAY); assert!(words.words.is_empty(), "never again"); }
        words.add(" Excalidraw ", Some("x  cali draw"), DAY).unwrap();
        assert_eq!(words.fixes(DAY + 9999), [fix("x cali draw", "Excalidraw")], "the user's own are never forgotten");
        words.add("Claude", Some("tell plot"), DAY).unwrap();
        words.add("Plotly", Some("Tell Plot"), DAY).unwrap();
        assert_eq!(words.fixes(DAY).iter().filter(|(h, _)| h.eq_ignore_ascii_case("tell plot")).count(), 1);
        assert!(words.add("  ", None, DAY).is_err() && words.add(&"a".repeat(61), None, DAY).is_err());

        let mut words = Words::default();
        let maybe = words.study(&said(&[("find blippy", "Nothing.")]), &[], DAY);
        assert_eq!(maybe, [Suggestion { heard: Some("blippy".into()), word: None }]);
        words.skip(Some("Blippy"), None);
        assert_eq!(words.study(&said(&[("find blippy", "Nothing.")]), &[], DAY), []);
    }

    #[test]
    fn typed_names_count_and_few_are_suggested() {
        let mut words = Words::default();
        assert!(words.typed("ask Mahfuzur about it") && !words.typed("Mahfuzur again"));
        words.study(&said(&[("call mahfusur", "Who?")]), &[], DAY);
        assert_eq!(words.fixes(DAY), [fix("mahfusur", "Mahfuzur")]);
        let many: Vec<String> = ["blaxo", "crodi", "drumpy", "fwelk", "glonti", "hruvo", "jaxim", "klorb", "mluno", "nwiff", "prugz", "quolm"].map(|w| format!("find {w}")).into();
        let log: Vec<Said> = many.iter().map(|you| Said { you, dive: "No." }).collect();
        let maybe = words.study(&log, &[], DAY);
        assert_eq!((maybe.len(), maybe[0].heard.as_deref()), (SUGGESTED, Some("quolm")));
    }

    /// What it makes of this computer's own log. `WORDS_LOG` is a session-log.md, and nothing is written.
    #[test]
    #[ignore = "needs WORDS_LOG"]
    fn a_real_log() {
        let log = std::fs::read_to_string(std::env::var("WORDS_LOG").unwrap()).unwrap();
        let rows: Vec<Said> = log.lines().filter_map(|l| l.split_once("**Goal**: ")?.1.split_once(" | **Result**: ")).map(|(you, dive)| Said { you, dive }).collect();
        let apps: Vec<String> = std::fs::read_dir("/Applications").unwrap().flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".app")?.to_owned())).collect();
        let mut words = Words::default();
        let at = std::time::Instant::now();
        let maybe = words.study(&rows, &apps, DAY);
        println!("{} messages in {:?}", rows.len(), at.elapsed());
        for w in &words.words { println!("learned {} <- {:?}", w.word, w.heard); }
        for m in maybe { println!("maybe {:?} <- {:?}", m.word, m.heard); }
    }
}
