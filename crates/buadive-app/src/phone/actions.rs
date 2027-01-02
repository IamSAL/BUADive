//! What a paired phone can see and do: commands, threads, approvals, the clipboard, speech models.
use super::{Phone, Reply, Request};
use anyhow::Context;
use buadive_agent::harness::{Activity, LiveStatus};
use buadive_core::{DEVICE, SpeechModel, VoiceConfig};
use buadive_voice::ContextSpeechCorrector;
pub(super) use queue::QUEUE;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fs::File;
use std::io::Read;
use std::sync::{LazyLock, mpsc};
use std::sync::atomic::Ordering;
use std::time::Duration;

mod mac;
mod queue;
mod saved;
mod speech;
mod threads;

const MAX_CLIPBOARD: usize = 1 << 20;
/// Every state sent to a phone repeats the conversation, and the last answers are kept.
const MAX_COMMAND: usize = 64 * 1024;

/// Whether this build carries the Android app, which `/app.apk` serves.
static ANDROID_APP: LazyLock<bool> = LazyLock::new(|| super::assets::android_app().is_some());

static ANDROID_VERSION: LazyLock<Value> = LazyLock::new(|| super::assets::android_app_version()
    .map_or(Value::Null, |(version, build)| json!({ "version": version, "build": build })));

#[derive(Deserialize)]
struct Text { id: String, text: String }
#[derive(Deserialize)]
struct Waiting { id: String, #[serde(rename = "do")] action: Action }
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action { Now, Remove }
#[derive(Deserialize)]
struct Approval { id: String, allow: bool }
#[derive(Deserialize)]
struct Saved { items: Vec<String> }
#[derive(Deserialize)]
struct Change { #[serde(rename = "do")] action: Wish, word: Option<String>, heard: Option<String> }
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Wish { Add, Remove, Skip }
#[derive(Deserialize)]
struct Clipboard { text: String }
#[derive(Deserialize)]
struct Model { id: String }

/// `None` when the path is not one of these.
pub(super) async fn respond(request: Request, phone: &Phone, from: &str) -> Option<Reply> {
    let reply = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/state") => Ok(ok(state(phone))),
        ("GET", "/api/screen.jpg") => Ok(match mac::screen(mac::longest_side(&request.query)).await {
            Ok(body) => Reply { status: "200 OK", kind: "image/jpeg", body },
            Err(e) => Reply::error("503 Service Unavailable", format!("{e:#}")),
        }),
        ("POST", "/api/text") => text(&request, phone, from).await,
        ("POST", "/api/voice") => voice(&request, phone, from).await,
        ("POST", "/api/queue") => json_body::<Waiting>(&request).and_then(|w| match w.action {
            Action::Now => QUEUE.now(&phone.desk(), &w.id),
            Action::Remove => QUEUE.remove(&phone.desk(), &w.id),
        }).map(|()| ok(json!({}))),
        ("POST", "/api/stop") => Ok(ok(json!({ "removed": QUEUE.stop(&phone.desk()) }))),
        ("POST", "/api/new") => {
            QUEUE.new_page(&phone.desk());
            Ok(ok(json!({})))
        }
        ("GET", "/api/threads") => {
            let running = phone.harness.status().running;
            Ok(ok(threads::list(&phone.harness.traces, current_run(phone, running).as_deref(), running)))
        }
        ("GET", path) if path.starts_with("/api/threads/") => Ok(
            threads::one(&phone.harness.traces, &path["/api/threads/".len()..]).map_or_else(
                || Reply::error("404 Not Found", "This conversation is gone. The list empties when Dive restarts."), ok)),
        ("POST", "/api/approval") => json_body::<Approval>(&request).map(|a| {
            if crate::confirm::answer(&a.id, a.allow) { ok(json!({})) }
            else { Reply::error("409 Conflict", "This was already answered.") }
        }),
        ("GET", "/api/saved") => Ok(match saved::read(&saved::path()) {
            Ok(items) => ok(json!({ "items": items })),
            Err(e) => Reply::error("500 Internal Server Error", e.to_string()),
        }),
        ("POST", "/api/saved") => json_body::<Saved>(&request).map(|s| save(&saved::path(), s.items)),
        ("GET", "/api/words") => Ok(ok(words())),
        ("POST", "/api/words") => json_body::<Change>(&request).map(|c| {
            let (word, heard) = (c.word.as_deref(), c.heard.as_deref());
            let done = match c.action {
                Wish::Add => crate::personal::add(word.unwrap_or_default(), heard),
                Wish::Remove => crate::personal::remove(word.unwrap_or_default()),
                Wish::Skip => crate::personal::skip(heard, word),
            };
            done.map_or_else(|e| Reply::error("409 Conflict", e), |()| ok(words()))
        }),
        ("GET", "/api/clipboard") => Ok(blocking(copy_from_mac).await),
        ("POST", "/api/clipboard") => match json_body::<Clipboard>(&request) {
            Ok(c) => Ok(blocking(move || paste_on_mac(c.text)).await),
            Err(e) => Err(e),
        },
        ("GET", "/api/models") => Ok(ok(speech::list(phone))),
        ("POST", "/api/model") => json_body::<Model>(&request).map(|m| speech::choose(phone, &m.id)),
        ("POST", "/api/model/cancel") => {
            speech::cancel();
            Ok(ok(json!({})))
        }
        ("POST", "/api/lock") => Ok(match mac::lock().await {
            Ok(()) => ok(json!({})),
            Err(e) => Reply::error("503 Service Unavailable", format!("{e:#}")),
        }),
        _ => return None,
    };
    Some(reply.unwrap_or_else(|refused| refused))
}

fn words() -> Value {
    let (words, suggestions) = crate::personal::list();
    json!({ "words": words.iter().map(|w| json!({ "word": w.word, "heard": w.heard, "learned": w.learned })).collect::<Vec<_>>(), "suggestions": suggestions })
}

fn ok(value: Value) -> Reply {
    Reply::json("200 OK", value)
}

fn json_body<T: DeserializeOwned>(request: &Request) -> Result<T, Reply> {
    serde_json::from_slice(&request.body).map_err(|_| Reply::error("400 Bad Request", "Dive didn't understand this phone. Open the page again."))
}

async fn blocking(work: impl FnOnce() -> Reply + Send + 'static) -> Reply {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Reply::error("500 Internal Server Error", "Something went wrong. Try again."))
}

async fn text(request: &Request, phone: &Phone, from: &str) -> Result<Reply, Reply> {
    let Text { id, text } = json_body(request)?;
    let text = text.trim();
    if text.is_empty() { return Err(Reply::error("400 Bad Request", "Type a command first.")); }
    if text.len() > MAX_COMMAND { return Err(Reply::error("413 Content Too Large", "That is too long for one command.")); }
    let state = QUEUE.text(&phone.desk(), from, &id, text)?;
    crate::personal::typed(text);
    Ok(ok(json!({ "state": state })))
}

async fn voice(request: &Request, phone: &Phone, from: &str) -> Result<Reply, Reply> {
    let id = request.query.split('&').find_map(|part| part.strip_prefix("id=")).unwrap_or_default();
    keep_voice(phone, from, id, None, &request.body, None)?;
    Ok(Reply::json("202 Accepted", json!({ "state": "hearing" })))
}

/// Puts a recording in the queue. `known` may bring its words, see [`Queue::voice`](queue::Queue::voice).
pub(super) fn keep_voice(phone: &Phone, from: &str, id: &str, spoken: Option<super::live::Spoken>, pcm: &[u8], known: Option<mpsc::Receiver<String>>) -> Result<(), Reply> {
    if QUEUE.voice(&phone.desk(), from, id, spoken, pcm, known)? {
        let phone = phone.clone();
        tokio::spawn(async move {
            let ears = phone.clone();
            QUEUE.hear(&phone, move |sound| write_down(&ears, sound)).await;
        });
    }
    Ok(())
}

/// The words so far of someone who is still talking, one at a time. `None` when the speech model is needed
/// for something else.
pub(super) fn preview(phone: &Phone, pcm: &[u8]) -> Option<String> {
    static ONE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = ONE.try_lock()?;
    let words = phone.voice.transcribe_if_free(samples(pcm)).recv_timeout(Duration::from_secs(300)).ok()?.ok()?;
    let voice = phone.config.read().voice.clone();
    Some(correct(phone.voice.corrector(), &voice, words))
}

fn write_down(phone: &Phone, mut sound: File) -> Result<String, String> {
    let mut pcm = Vec::new();
    sound.read_to_end(&mut pcm).map_err(|e| format!("Your {DEVICE} couldn't read this recording: {e}"))?;
    // The same model writes down what is said at the Mac. Let someone who is talking there finish,
    // unless a task runs: this may be a Stop.
    for _ in 0..150 {
        if phone.harness.live_status.read().running || !phone.voice.is_listening() || phone.voice.ui_state().partial_transcript.trim().is_empty() { break; }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Loading another model or a long recording on a slow Mac takes a while.
    let words = phone.voice.transcribe(samples(&pcm)).recv_timeout(Duration::from_secs(300))
        .map_err(|_| "The speech model didn't answer. Try again.")?.map_err(|e| format!("{e:#}"))?;
    let voice = phone.config.read().voice.clone();
    Ok(correct(phone.voice.corrector(), &voice, words))
}

/// Follows the settings for speech at the Mac.
fn correct(corrector: &ContextSpeechCorrector, voice: &VoiceConfig, words: String) -> String {
    if !voice.contextual_correction { return words; }
    // The same rule as `TranscribeEngine::allows_fuzzy_names`, which only the voice thread can ask.
    corrector.correct_with(&words, SpeechModel::from_path(&voice.stt_model_path) != SpeechModel::Qwen3Asr).corrected
}

fn samples(pcm: &[u8]) -> Vec<f32> {
    pcm.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.).collect()
}

fn save(path: &std::path::Path, items: Vec<String>) -> Reply {
    let items = match saved::check(items) {
        Ok(items) => items,
        Err(e) => return Reply::error("400 Bad Request", e.to_string()),
    };
    match saved::write(path, &items) {
        Ok(()) => ok(json!({ "items": items })),
        Err(e) => {
            tracing::warn!("Could not save commands: {e:#}");
            Reply::error("500 Internal Server Error", format!("Couldn't save this on your {DEVICE}. Try again."))
        }
    }
}

fn copy_from_mac() -> Reply {
    copied(arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()).ok())
}

fn copied(text: Option<String>) -> Reply {
    match text.filter(|t| !t.is_empty()) {
        None => Reply::error("404 Not Found", format!("There is no copied text on your {DEVICE}.")),
        Some(text) if text.len() > MAX_CLIPBOARD => Reply::error("413 Content Too Large", "The copied text is too long to send."),
        Some(text) => ok(json!({ "text": text })),
    }
}

fn paste_on_mac(text: String) -> Reply {
    paste(text, mac::locked(), |text| {
        arboard::Clipboard::new()?.set_text(text).with_context(|| format!("The {DEVICE}'s clipboard is busy. Try again."))?;
        #[cfg(windows)]
        anyhow::ensure!(!buadive_cursor::remote::Desk::refused(&buadive_cursor::remote::RealDesk::default()),
            "The text is on your PC's clipboard, but Windows doesn't let Dive paste into the program in front.");
        buadive_cursor::send_hotkey(if cfg!(windows) { "ctrl+v" } else { "cmd+v" })
    })
}

fn paste(text: String, locked: bool, press: impl FnOnce(String) -> anyhow::Result<()>) -> Reply {
    if text.is_empty() { return Reply::error("400 Bad Request", "There is no copied text on this phone."); }
    if text.len() > MAX_CLIPBOARD { return Reply::error("413 Content Too Large", "The copied text is too long to send."); }
    if locked { return Reply::error("423 Locked", format!("Your {DEVICE} is locked. Unlock it, then paste again.")); }
    match press(text) {
        Ok(()) => ok(json!({})),
        Err(e) => Reply::error("503 Service Unavailable", format!("{e:#}")),
    }
}

/// The conversation the next command continues. After New there is none, once a running task ends.
fn current_run(phone: &Phone, running: bool) -> Option<String> {
    if !running && phone.new_session.load(Ordering::SeqCst) { return None; }
    phone.harness.traces.with_runs(|runs| runs.last().map(|run| run.run_id.clone()))
}

/// Of the app on this computer.
pub(super) fn app() -> Value {
    json!({ "version": env!("CARGO_PKG_VERSION"), "build": env!("BUADIVE_BUILD").parse().unwrap_or(0u32) })
}

pub(super) fn state(phone: &Phone) -> Value {
    let status = phone.harness.status();
    let voice = phone.config.read().voice.clone();
    let approval = crate::confirm::waiting();
    let (activity, detail) = activity(&status, approval.is_some());
    // Before the conversation, so a message on its way there is in one of them.
    let queue = QUEUE.state(&phone.desk());
    json!({
        "system": if cfg!(target_os = "macos") { "mac" } else { "windows" },
        "running": status.running,
        "activity": activity,
        "detail": detail,
        "locked": mac::locked(),
        "unlockable": cfg!(windows) && unlockable(),
        "thread": current_run(phone, status.running).and_then(|id| threads::one(&phone.harness.traces, &id)).unwrap_or_else(threads::empty),
        "queue": queue,
        "approval": approval.map(|(id, asked)| json!({ "id": id, "action": asked.action, "target": asked.target, "detail": asked.detail })),
        "speech": speech::state(&voice, &phone.voice.ui_state()),
        "monitors": mac::monitors(),
        "screen_sharing": mac::screen_sharing(),
        "android_app": *ANDROID_APP,
        "version": super::assets::version(),
        "app": app(),
        "android_version": *ANDROID_VERSION,
    })
}

/// Whether a phone with Control can use the PC although it is locked.
fn unlockable() -> bool {
    #[cfg(windows)]
    return super::lockscreen::ready();
    #[cfg(not(windows))]
    return false;
}

fn activity(status: &LiveStatus, asking: bool) -> (&'static str, Option<String>) {
    let activity = match status.activity {
        _ if asking => "Waiting",
        Activity::Idle if status.running => "Starting",
        Activity::Idle => "Ready",
        Activity::StartingCli => "Starting",
        Activity::Reading => "Reading",
        Activity::Thinking => "Thinking",
        Activity::Acting => "Acting",
        Activity::Watching => "Watching",
        Activity::Verifying => "Verifying",
    };
    let detail = status.network_prompt.clone().or_else(|| [&status.tool_text, &status.thinking_text].into_iter()
        .find(|t| status.running && !t.is_empty()).cloned());
    (activity, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_core::{AppConfig, RunTrace, SteerEvent, SteeringHub, TraceEvent, TraceEventKind, TraceStore};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// What tests see instead of the real lock screen.
    pub static LOCKED: AtomicBool = AtomicBool::new(false);
    /// These tests share the one queue.
    static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn alone() -> tokio::sync::MutexGuard<'static, ()> {
        let alone = ALONE.lock().await;
        LOCKED.store(false, Ordering::SeqCst);
        QUEUE.clear();
        alone
    }

    fn body(reply: &Reply) -> Value {
        serde_json::from_slice(&reply.body).unwrap()
    }

    fn request(method: &str, path: &str, body: &str) -> Request {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        Request { method: method.into(), path: path.into(), query: query.into(), headers: Default::default(), body: body.into() }
    }

    /// Dive's memory and logs live in the home folder.
    fn phone() -> Phone {
        let home = buadive_core::paths::home_dir().unwrap();
        assert!(home.file_name().unwrap().to_string_lossy().starts_with("buadive-test-"), "point HOME at a temporary buadive-test- folder first");
        let hub = SteeringHub::new();
        let off = VoiceConfig { enabled: false, ..Default::default() };
        Phone {
            harness: buadive_agent::AgentHarness::new(
                buadive_providers::ProviderEngine::new(),
                buadive_agent::ToolExecutor::new(buadive_uia::UiaEngine::start().unwrap(), None, buadive_cursor::AppCatalog::new_indexed()),
                TraceStore::new(), hub.clone()),
            voice: buadive_voice::VoiceEngine::start(off.clone(), hub.clone()),
            hub,
            config: Arc::new(parking_lot::RwLock::new(AppConfig { voice: off, ..Default::default() })),
            new_session: Arc::new(AtomicBool::new(false)),
        }
    }

    async fn call(phone: &Phone, method: &str, path: &str, body: &str) -> Reply {
        respond(request(method, path, body), phone, "a phone").await.unwrap()
    }

    #[test]
    fn a_recording_is_corrected_like_speech_at_the_mac() {
        let corrector = ContextSpeechCorrector::new();
        corrector.set_installed_apps(vec!["Kalendar".into()]);
        let mut voice = VoiceConfig { stt_model_path: SpeechModel::GigaAm.file_name().into(), ..Default::default() };
        let heard = |voice: &VoiceConfig| correct(&corrector, voice, "Buka kalender".into());
        assert_eq!(heard(&voice), "Buka Kalendar");
        voice.contextual_correction = false;
        assert_eq!(heard(&voice), "Buka kalender");
        voice = VoiceConfig { stt_model_path: SpeechModel::Qwen3Asr.file_name().into(), ..Default::default() };
        assert_eq!(heard(&voice), "Buka kalender", "an Indonesian word is not an app name");
    }

    #[tokio::test]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn a_command_of_absurd_length_is_refused() {
        let _alone = alone().await;
        let phone = phone();
        let long = json!({ "id": "long", "text": "a".repeat(MAX_COMMAND + 1) }).to_string();
        assert_eq!(call(&phone, "POST", "/api/text", &long).await.status, "413 Content Too Large");
    }

    #[test]
    fn sound_is_read_as_little_endian_halves() {
        assert_eq!(samples(&[0, 0x80, 0, 0x40, 0, 0, 7]), [-1., 0.5, 0.]);
    }

    #[test]
    fn the_clipboard_only_moves_text_of_a_sane_size() {
        assert_eq!(copied(None).status, "404 Not Found");
        assert_eq!(copied(Some(String::new())).status, "404 Not Found");
        assert_eq!(copied(Some("a".repeat(MAX_CLIPBOARD + 1))).status, "413 Content Too Large");
        assert_eq!(body(&copied(Some("å".into()))), json!({ "text": "å" }));

        let never = |_| panic!("must not press keys");
        assert_eq!(paste("secret".into(), true, never).status, "423 Locked");
        assert_eq!(paste(String::new(), false, never).status, "400 Bad Request");
        assert_eq!(paste("a".repeat(MAX_CLIPBOARD + 1), false, never).status, "413 Content Too Large");
        assert_eq!(paste("hi".into(), false, |text| { assert_eq!(text, "hi"); Ok(()) }).status, "200 OK");
        assert_eq!(paste("hi".into(), false, |_| Err(anyhow::anyhow!("no access"))).status, "503 Service Unavailable");
    }

    #[test]
    fn activity_says_waiting_while_a_question_is_open() {
        let mut status = LiveStatus { tool_text: "Opening Chrome…".into(), ..Default::default() };
        assert_eq!(activity(&status, false), ("Ready", None));
        status.running = true;
        assert_eq!(activity(&status, false), ("Starting", Some("Opening Chrome…".into())));
        status.activity = Activity::Acting;
        assert_eq!(activity(&status, false).0, "Acting");
        assert_eq!(activity(&status, true).0, "Waiting");
    }

    #[test]
    fn saving_answers_with_what_was_kept() {
        let file = std::env::temp_dir().join(format!("buadive-saved-{}.json", buadive_core::Uuid::new_v4()));
        assert_eq!(body(&save(&file, vec![" Open mail ".into(), String::new()])), json!({ "items": ["Open mail"] }));
        assert_eq!(save(&file, vec!["a".into(); 101]).status, "400 Bad Request");
        assert_eq!(saved::read(&file).unwrap(), ["Open mail"], "a refused list changes nothing");
        std::fs::remove_file(file).unwrap();
    }

    #[tokio::test]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn requests_reach_their_answers() {
        let _alone = alone().await;
        let phone = phone();
        let state = body(&call(&phone, "GET", "/api/state", "").await);
        for key in ["system", "running", "activity", "detail", "locked", "thread", "queue", "approval", "speech", "monitors", "screen_sharing", "android_app", "version", "app", "android_version"] {
            assert!(state.as_object().unwrap().contains_key(key), "{key}");
        }
        assert_eq!((&state["activity"], &state["thread"]), (&json!("Ready"), &json!({ "id": null, "turns": [] })));

        let mut run = RunTrace::new("Open mail", "test", "model", "low");
        run.events.push(TraceEvent::new(0, TraceEventKind::RunStarted, "Started", ""));
        run.events.push(TraceEvent::new(0, TraceEventKind::UserUtterance, "You", "Open mail"));
        let id = phone.harness.traces.start_run(run);
        assert_eq!(super::state(&phone)["thread"]["id"], json!(id));
        assert_eq!(body(&call(&phone, "GET", "/api/threads", "").await)["threads"][0]["open"], true);

        assert_eq!(body(&call(&phone, "POST", "/api/new", "").await), json!({}));
        assert_eq!(super::state(&phone)["thread"], json!({ "id": null, "turns": [] }));
        assert_eq!(body(&call(&phone, "GET", "/api/threads", "").await)["threads"][0]["open"], false);
        phone.harness.live_status.write().running = true;
        assert_eq!(super::state(&phone)["thread"]["id"], json!(id), "a running task stays visible");
        phone.harness.live_status.write().running = false;
        assert_eq!(body(&call(&phone, "GET", &format!("/api/threads/{id}"), "").await)["turns"][0]["you"], "Open mail");

        for (method, path, sent, status) in [
            ("GET", "/api/threads/missing", "", "404 Not Found"),
            ("POST", "/api/text", "Open Chrome", "400 Bad Request"),
            ("POST", "/api/text", r#"{"id":"x","text":"  "}"#, "400 Bad Request"),
            ("POST", "/api/voice", "", "400 Bad Request"),
            ("POST", "/api/voice?id=v1", "", "202 Accepted"),
            ("POST", "/api/voice?id=v1", "", "202 Accepted"),
            ("POST", "/api/queue", r#"{"id":"gone","do":"now"}"#, "409 Conflict"),
            ("POST", "/api/queue", r#"{"id":"gone","do":"later"}"#, "400 Bad Request"),
            ("POST", "/api/approval", r#"{"id":"gone","allow":true}"#, "409 Conflict"),
            ("POST", "/api/approval", r#"{"id":"gone"}"#, "400 Bad Request"),
            ("POST", "/api/model", r#"{"id":"nope"}"#, "404 Not Found"),
            ("POST", "/api/model/cancel", "", "200 OK"),
            ("POST", "/api/stop", "", "200 OK"),
        ] {
            assert_eq!(call(&phone, method, path, sent).await.status, status, "{method} {path} {sent}");
        }
        assert_eq!(body(&call(&phone, "POST", "/api/stop", "").await), json!({ "removed": 0 }));
        assert_eq!(body(&call(&phone, "GET", "/api/models", "").await)["models"].as_array().unwrap().len(), 16);
        assert!(respond(request("GET", "/api/text", ""), &phone, "").await.is_none());
        assert!(respond(request("GET", "/api/pair/1", ""), &phone, "").await.is_none());

        let started = std::time::Instant::now();
        for _ in 0..200 { super::state(&phone); }
        assert!(started.elapsed() < Duration::from_secs(1), "{:?} for 200", started.elapsed());
    }

    /// Two commands, the first interrupted by another, read back from what the harness really recorded.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn a_real_conversation_reads_back_turn_by_turn() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let _alone = alone().await;
        let phone = phone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = AppConfig { provider: buadive_core::ProviderKind::OpenAiByok, animate_cursor: false, ..Default::default() };
        cfg.byok.openai_base_url = format!("http://{}", listener.local_addr().unwrap());
        cfg.byok.openai_api_key = "test".into();
        let hub = phone.hub.clone();
        let said = |n: u64, text: &str| SteerEvent::text_final(text, 4).in_session(n);
        tokio::spawn(async move {
            for answer in ["6", "Second item checked", "First item checked", "Third item checked", "Fourth item checked", "", "stop"] {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    if line.trim().is_empty() { break; }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") { length = n.trim().parse().unwrap(); }
                }
                stream.read_exact(&mut vec![0; length]).await.unwrap();
                if answer == "stop" { return hub.request_cancel(); }
                let interruption = match answer { "6" => Some((2, "Check the second item")), "" => Some((6, "Check the sixth item")), _ => None };
                if let Some((n, text)) = interruption {
                    hub.send(SteerEvent::voice_final(text, 4).in_session(n));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                let content = json!({ "done": answer }).to_string();
                let sent = json!({ "choices": [{ "message": { "content": content } }] }).to_string();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n", sent.len());
                stream.get_mut().write_all((head + &sent).as_bytes()).await.unwrap();
            }
        });
        let mut events = phone.hub.subscribe();
        // An invalid window keeps the test from reading the real desktop.
        let first = phone.harness.run_with_events(said(1, "Check the first item"), cfg.clone(), Some(-1), None, &mut events).await.unwrap();
        phone.harness.run_with_events(said(3, "Check the third item"), cfg.clone(), Some(-1), Some(&first), &mut events).await.unwrap();
        let broken_off = SteerEvent::voice_partial("Check the fourth", "Check the fourth", 3).in_session(4);
        phone.harness.run_with_events(broken_off, cfg.clone(), Some(-1), Some(&first), &mut events).await.unwrap();
        phone.harness.run_with_events(said(5, "Check the fifth item"), cfg, Some(-1), Some(&first), &mut events).await.unwrap();
        let thread = super::state(&phone)["thread"].clone();
        let read: Vec<_> = thread["turns"].as_array().unwrap().iter()
            .map(|t| (t["you"].as_str().unwrap(), t["dive"].as_str().unwrap(), t["ok"].as_bool().unwrap())).collect();
        assert_eq!(read, [
            ("Check the first item", "First item checked", true),
            ("Check the second item", "Second item checked", true),
            ("Check the third item", "Third item checked", true),
            ("Check the fourth", "Fourth item checked", true),
            ("Check the fifth item", "Stopped.", false),
            ("Check the sixth item", "Stopped.", false),
        ]);
    }

    /// A model that says every goal is done, after a moment. Goals with "slow" take until `go`.
    async fn stand_in(go: Arc<tokio::sync::Notify>) -> AppConfig {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = AppConfig { provider: buadive_core::ProviderKind::OpenAiByok, animate_cursor: false,
            voice: VoiceConfig { enabled: false, ..Default::default() }, ..Default::default() };
        cfg.byok.openai_base_url = format!("http://{}", listener.local_addr().unwrap());
        cfg.byok.openai_api_key = "test".into();
        tokio::spawn(async move {
            loop {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let go = Arc::clone(&go);
                tokio::spawn(async move {
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        if stream.read_line(&mut line).await.unwrap_or(0) == 0 { return; }
                        if line.trim().is_empty() { break; }
                        if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") { length = n.trim().parse().unwrap(); }
                    }
                    let mut sent = vec![0; length];
                    stream.read_exact(&mut sent).await.unwrap();
                    let sent: Value = serde_json::from_slice(&sent).unwrap();
                    let prompt = sent["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
                    let goal = prompt.rsplit("USER GOAL: ").next().unwrap().split("\\n").next().unwrap().to_owned();
                    if goal.contains("slow") { go.notified().await } else { tokio::time::sleep(Duration::from_millis(30)).await }
                    let content = json!({ "done": format!("{} finished", goal.trim_matches('"')) }).to_string();
                    let answer = json!({ "choices": [{ "message": { "content": content } }] }).to_string();
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n", answer.len());
                    let _ = stream.get_mut().write_all((head + &answer).as_bytes()).await;
                });
            }
        });
        cfg
    }

    /// The whole of Dive that runs tasks, with the stand-in model.
    async fn working() -> (Phone, Arc<tokio::sync::Notify>) {
        let go = Arc::new(tokio::sync::Notify::new());
        let phone = phone();
        *phone.config.write() = stand_in(Arc::clone(&go)).await;
        // An invalid window keeps the test from reading the real desktop.
        tokio::spawn(crate::start_tasks(
            phone.clone(),
            Arc::default(),
            phone.hub.subscribe(),
            Some(-1),
            #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
            None,
        ));
        (phone, go)
    }

    async fn say(phone: &Phone, text: &str) -> Value {
        body(&call(phone, "POST", "/api/text", &json!({ "id": text, "text": text }).to_string()).await)
    }

    fn live(phone: &Phone, spoken: crate::phone::live::Spoken, words: &str) { keep(phone, Some(spoken), words); }
    fn record(phone: &Phone, words: &str) { keep(phone, None, words); }

    /// A recording of these words. They are read back by a fake speech model that takes a moment.
    fn keep(phone: &Phone, spoken: Option<crate::phone::live::Spoken>, words: &str) {
        if QUEUE.voice(&phone.desk(), "a phone", &buadive_core::Uuid::new_v4().to_string(), spoken, words.as_bytes(), None).ok().unwrap() {
            let phone = phone.clone();
            tokio::spawn(async move {
                QUEUE.hear(&phone, |mut sound: File| {
                    std::thread::sleep(Duration::from_millis(40));
                    let mut words = String::new();
                    sound.read_to_string(&mut words).unwrap();
                    assert!(!words.contains("crash"), "the speech model crashed");
                    if words.contains("broken") { Err("The speech model isn't ready.".into()) } else { Ok(words) }
                }).await;
            });
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn live_talk_goes_through_the_same_queue_as_recordings() {
        use crate::phone::live::Ears;
        let _alone = alone().await;
        let phone = phone();
        let mut events = phone.hub.subscribe();
        phone.harness.live_status.write().running = true;
        let (tell, known) = mpsc::channel();
        phone.take("a phone", "a", Some((9, 0)), &[0; 3200], Some(known)).ok().unwrap();
        // Nobody else brings its words. The speech model is off in tests, so it says so.
        phone.take("a phone", "b", Some((9, 0)), &[0; 3200], Some(mpsc::channel().1)).ok().unwrap();
        assert_eq!(call(&phone, "POST", "/api/voice?id=a", "sound").await.status, "202 Accepted");
        phone.take("a phone", "b", Some((9, 0)), &[0; 3200], None).ok().unwrap();
        assert_eq!((phone.knows("a"), phone.knows("c"), phone.busy()), (true, false, true));
        assert_eq!(phone.preview(&[0; 3200]), None);
        let state = super::state(&phone);
        assert_eq!(state["queue"].as_array().unwrap().iter().map(|m| m["state"].as_str().unwrap()).collect::<Vec<_>>(), ["hearing", "hearing"]);
        tell.send(" Open mail ".into()).unwrap();
        let state = until(&phone, "both are done", |s| s["queue"][0]["state"] == "failed").await;
        let said = events.try_recv().unwrap();
        assert_eq!((said.text.as_str(), said.session, said.is_final), ("Open mail", Some(9), false), "the running task has it");
        assert!(state["queue"][0]["reason"].as_str().unwrap().contains("speech model isn't ready"), "{state}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!phone.busy());

        // A Stop ends the task and what was said before it, also when its words were known.
        let (tell, known) = mpsc::channel();
        tell.send("Stop.".into()).unwrap();
        phone.take("a phone", "stop", Some((9, 0)), &[0; 3200], Some(known)).ok().unwrap();
        until(&phone, "Stop is heard", |_| phone.hub.is_cancelled()).await;
        assert!(super::state(&phone)["queue"].as_array().unwrap().iter().all(|m| m["state"] == "failed"));
        LOCKED.store(true, Ordering::SeqCst);
        phone.harness.live_status.write().running = false;
        phone.harness.live_status.write().running = false;
        assert!(phone.locked());
        assert_eq!(phone.take("a phone", "d", Some((9, 0)), &[0; 3200], None).err().unwrap().status, "423 Locked");
        LOCKED.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn what_a_removed_phone_sent_is_dropped() {
        let _alone = alone().await;
        let phone = phone();
        phone.harness.live_status.write().running = true;
        // So that they wait.
        phone.hub.request_cancel();
        let send = async |from: &str| respond(request("POST", "/api/text", &json!({ "id": from, "text": "Open mail" }).to_string()), &phone, from).await;
        for from in ["lost", "mine"] { send(from).await.unwrap(); }
        let dir = std::env::temp_dir().join(format!("buadive-removed-{}", buadive_core::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("phones.json"), r#"{"phones":[{"id":"lost","name":"Lost","added":0,"last_used":null,"tokens":[]}]}"#).unwrap();
        crate::phone::pair::Access::load(&dir).remove("lost");
        std::fs::remove_dir_all(dir).unwrap();
        let queue = super::state(&phone)["queue"].take();
        assert_eq!(queue.as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect::<Vec<_>>(), ["mine"]);
    }

    async fn until(phone: &Phone, what: &str, seen: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..4000 {
            let state = super::state(phone);
            if seen(&state) { return state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}: {}", super::state(phone));
    }

    fn turns(state: &Value) -> Vec<(String, String)> {
        state["thread"]["turns"].as_array().unwrap().iter()
            .map(|t| (t["you"].as_str().unwrap().into(), t["dive"].as_str().unwrap_or("…").into())).collect()
    }

    fn rest(state: &Value) -> bool { state["running"] == false && state["queue"].as_array().unwrap().iter().all(|m| m["state"] == "failed") }
    fn finished(of: &[&str]) -> Vec<(String, String)> { of.iter().map(|t| (t.to_string(), format!("{t} finished"))).collect() }

    /// The harness decides what becomes of them, but each one reaches it, in order, and none waits here.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn quick_messages_reach_the_running_task_in_order() {
        let _alone = alone().await;
        let (phone, go) = working().await;
        let said: Vec<String> = ["slow start", "second", "third", "fourth", "fifth", "sixth"].iter().map(|n| format!("Check the {n} item")).collect();
        assert_eq!(say(&phone, &said[0]).await["state"], "running");
        until(&phone, "the first one runs", |s| turns(s).len() == 1).await;
        for (n, text) in said.iter().enumerate().skip(1) { if n % 3 == 0 { say(&phone, text).await; } else { record(&phone, text); } }
        record(&phone, "broken");
        record(&phone, "crash");
        let state = until(&phone, "all six", |s| { go.notify_one(); rest(s) && turns(s).len() == 6 && s["queue"].as_array().unwrap().len() == 2 }).await;
        assert_eq!(turns(&state).into_iter().map(|t| t.0).collect::<Vec<_>>(), said);
        assert_eq!((&state["queue"][0]["reason"], &state["queue"][1]["reason"]),
            (&json!("The speech model isn't ready."), &json!("The speech model didn't answer. Try again.")));
        assert_eq!(phone.harness.traces.with_runs(<[_]>::len), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn sentences_said_in_one_breath_are_one_request() {
        let _alone = alone().await;
        let (phone, go) = working().await;
        let said = ["Check the slow calendar.", "Check the meeting on Friday.", "Check what Anna wrote.", "Check the weather."];
        for (n, text) in said.iter().enumerate() {
            live(&phone, (9, 0), text);
            until(&phone, "it is heard", |s| turns(s).last().is_some_and(|t| t.0.contains(text))).await;
            if n == 2 { tokio::time::sleep(Duration::from_millis(300)).await; }
        }
        QUEUE.over(&phone.desk(), (9, 0));
        for _ in 0..4 { go.notify_one(); tokio::time::sleep(Duration::from_millis(50)).await; }
        let state = until(&phone, "the end", |s| { go.notify_one(); rest(s) }).await;
        let (you, dive) = turns(&state).pop().unwrap();
        assert!(turns(&state).len() == 1 && you == said.join(" ") && dive.ends_with(&format!("{} finished", said.join(" "))), "{you}: {dive}");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn stop_in_the_middle_ends_the_task_and_what_waits() {
        let _alone = alone().await;
        let (phone, _go) = working().await;
        for round in 0..20 {
            let slow = format!("Check the slow item {round}");
            say(&phone, &slow).await;
            until(&phone, "it runs", |s| turns(s).last().is_some_and(|t| t.0 == slow)).await;
            if round % 2 == 0 {
                // Nobody has written these down yet.
                for n in 0..3 { record(&phone, &format!("Check number {n} of {round}")); }
                assert_eq!(body(&call(&phone, "POST", "/api/stop", "").await), json!({ "removed": 3 }));
            } else {
                record(&phone, &if round % 4 == 1 { "Stop.".to_owned() } else { "stop it".into() });
                until(&phone, "Stop is heard", |_| phone.hub.is_cancelled()).await;
            }
            // Sent while the stopped task is still ending.
            let after = format!("Check what is after {round}");
            say(&phone, &after).await;
            let state = until(&phone, "the one after Stop", |s| rest(s) && turns(s).last().is_some_and(|t| t.0 == after)).await;
            assert_eq!(turns(&state)[round * 2..], [(slow, "Stopped.".to_owned()), (after.clone(), format!("{after} finished"))]);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn new_and_a_locked_mac_with_the_real_harness() {
        let _alone = alone().await;
        let (phone, go) = working().await;
        say(&phone, "Check the slow item").await;
        until(&phone, "it runs", |s| turns(s).len() == 1 && s["activity"] == "Thinking").await;
        call(&phone, "POST", "/api/new", "").await;
        for text in ["Check the new item", "Check the removed item"] { assert_eq!(say(&phone, text).await["state"], "waiting"); }
        assert_eq!(call(&phone, "POST", "/api/queue", r#"{"id":"Check the removed item","do":"remove"}"#).await.status, "200 OK");
        LOCKED.store(true, Ordering::SeqCst);
        assert_eq!(call(&phone, "POST", "/api/text", r#"{"id":"x","text":"Check the lock"}"#).await.status, "423 Locked");
        go.notify_one();
        let state = until(&phone, "the first one ends", |s| s["running"] == false).await;
        assert_eq!(turns(&state), [], "New shows at once");
        tokio::time::sleep(Duration::from_millis(700)).await;
        let state = super::state(&phone);
        assert_eq!((state["running"].as_bool(), state["queue"].as_array().unwrap().len()), (Some(false), 1));

        LOCKED.store(false, Ordering::SeqCst);
        let state = until(&phone, "the rest", |s| rest(s) && turns(s) == finished(&["Check the new item"])).await;
        let threads = body(&call(&phone, "GET", "/api/threads", "").await);
        assert_eq!((threads["threads"].as_array().unwrap().len(), &threads["threads"][0]["id"]), (2, &state["thread"]["id"]));
        let old = body(&call(&phone, "GET", &format!("/api/threads/{}", threads["threads"][1]["id"].as_str().unwrap()), "").await);
        assert_eq!(turns(&json!({ "thread": old })), finished(&["Check the slow item"]));
    }

    /// Someone talks at the Mac while a phone's messages run one after the other.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn commands_at_the_mac_get_between_messages_without_losing_one() {
        let _alone = alone().await;
        let (phone, _go) = working().await;
        let sent: Vec<String> = (0..40).map(|n| format!("Check phone number {n}")).collect();
        for text in &sent { say(&phone, text).await; }
        for spoken in 0..60 {
            let text = format!("Check the report {spoken}");
            phone.hub.send(SteerEvent::voice_final(&text, 4).in_session(buadive_voice::next_session()));
            tokio::time::sleep(Duration::from_millis(37 + spoken % 7 * 31)).await;
        }
        let state = until(&phone, "the end", rest).await;
        let turns = turns(&state);
        let phones: Vec<_> = turns.iter().filter(|t| t.0.contains("phone")).map(|t| t.0.clone()).collect();
        assert_eq!(phones, sent, "each once, in order");
        assert!(turns.len() > sent.len());
        assert!(turns.iter().all(|t| t.1 != "…"));
    }
}
