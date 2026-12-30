//! What a paired phone can see and do: commands, threads, approvals, the clipboard, speech models.
use super::{Phone, Reply, Request};
use anyhow::Context;
use buadive_agent::harness::{Activity, LiveStatus};
use buadive_core::{SpeechModel, SteerEvent, SteerSignal, SteeringHub, VoiceConfig};
use buadive_voice::{ContextSpeechCorrector, classify_speech_signal, next_session};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};
use std::sync::atomic::Ordering;
use std::time::Duration;

mod mac;
mod saved;
mod speech;
mod threads;

const MAX_CLIPBOARD: usize = 1 << 20;
/// Every state sent to a phone repeats the conversation, and the last answers are kept.
const MAX_COMMAND: usize = 64 * 1024;

/// Whether this build carries the Android app, which `/app.apk` serves.
static ANDROID_APP: LazyLock<bool> = LazyLock::new(|| std::env::current_exe().ok()
    .and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/BUA-Dive.apk").is_file())).unwrap_or(false));

#[derive(Deserialize)]
struct Text { id: String, text: String }
#[derive(Deserialize)]
struct Approval { id: String, allow: bool }
#[derive(Deserialize)]
struct Saved { items: Vec<String> }
#[derive(Deserialize)]
struct Clipboard { text: String }
#[derive(Deserialize)]
struct Model { id: String }

/// `None` when the path is not one of these.
pub(super) async fn respond(request: Request, phone: &Phone) -> Option<Reply> {
    let reply = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/state") => Ok(ok(state(phone))),
        ("GET", "/api/screen.jpg") => Ok(match mac::screen().await {
            Ok(body) => Reply { status: "200 OK", kind: "image/jpeg", body },
            Err(e) => Reply::error("503 Service Unavailable", format!("{e:#}")),
        }),
        ("POST", "/api/text") => text(&request, phone).await,
        ("POST", "/api/voice") => voice(&request, phone).await,
        ("POST", "/api/stop") => {
            phone.hub.request_cancel();
            Ok(ok(json!({})))
        }
        ("POST", "/api/new") => {
            phone.new_session.store(true, Ordering::SeqCst);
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

fn ok(value: Value) -> Reply {
    Reply::json("200 OK", value)
}

fn json_body<T: DeserializeOwned>(request: &Request) -> Result<T, Reply> {
    serde_json::from_slice(&request.body).map_err(|_| Reply::error("400 Bad Request", "Dive didn't understand this phone. Open the page again."))
}

async fn blocking(work: impl FnOnce() -> Reply + Send + 'static) -> Reply {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Reply::error("500 Internal Server Error", "Something went wrong. Try again."))
}

/// Commands by the id the phone gave them, so sending one again never runs it twice.
struct Heard(parking_lot::Mutex<VecDeque<(String, Slot)>>);
type Slot = Arc<tokio::sync::Mutex<Option<String>>>;

static HEARD: Heard = Heard::new();

impl Heard {
    const fn new() -> Self { Self(parking_lot::Mutex::new(VecDeque::new())) }

    /// A repeat waits for the first one. A refused command did not run, so it may be tried again.
    async fn once(&self, id: &str, run: impl Future<Output = Result<String, Reply>>) -> Result<Reply, Reply> {
        if id.is_empty() || id.len() > 100 { return Err(Reply::error("400 Bad Request", "Dive didn't understand this phone. Open the page again.")); }
        let slot = {
            let mut slots = self.0.lock();
            match slots.iter().find(|(known, _)| known == id) {
                Some((_, slot)) => Arc::clone(slot),
                None => {
                    if slots.len() >= 500 { slots.pop_front(); }
                    slots.push_back((id.to_owned(), Slot::default()));
                    Arc::clone(&slots[slots.len() - 1].1)
                }
            }
        };
        let mut heard = slot.lock().await;
        if heard.is_none() { *heard = Some(run.await?); }
        Ok(ok(json!({ "heard": *heard })))
    }
}

async fn text(request: &Request, phone: &Phone) -> Result<Reply, Reply> {
    let Text { id, text } = json_body(request)?;
    let text = text.trim();
    if text.is_empty() { return Err(Reply::error("400 Bad Request", "Type a command first.")); }
    if text.len() > MAX_COMMAND { return Err(Reply::error("413 Content Too Large", "That is too long for one command.")); }
    HEARD.once(&id, async { command(&phone.hub, text, mac::locked()) }).await
}

async fn voice(request: &Request, phone: &Phone) -> Result<Reply, Reply> {
    let id = request.query.split('&').find_map(|part| part.strip_prefix("id=")).unwrap_or_default();
    HEARD.once(id, async {
        let stops = phone.hub.cancel_epoch();
        let words = phone.voice.transcribe(samples(&request.body));
        let words = tokio::task::spawn_blocking(move || words.recv_timeout(Duration::from_secs(60))).await;
        let words = match words {
            Ok(Ok(Ok(words))) => words,
            Ok(Ok(Err(e))) => return Err(Reply::error("503 Service Unavailable", format!("{e:#}"))),
            _ => return Err(Reply::error("503 Service Unavailable", "The speech model didn't answer. Try again.")),
        };
        if words.trim().is_empty() {
            return Err(Reply::json("422 Unprocessable Content", json!({ "error": "Didn't catch that. Try again.", "reason": "silence" })));
        }
        let voice = phone.config.read().voice.clone();
        spoken(&phone.hub, phone.voice.corrector(), &voice, &words, stops, mac::locked())
    }).await
}

/// Follows the settings for speech at the Mac. `stops` is the hub's cancel epoch from when the recording arrived.
fn spoken(hub: &SteeringHub, corrector: &ContextSpeechCorrector, voice: &VoiceConfig, words: &str, stops: u64, locked: bool) -> Result<String, Reply> {
    let corrected = voice.contextual_correction.then(|| {
        // The same rule as `TranscribeEngine::allows_fuzzy_names`, which only the voice thread can ask.
        corrector.correct_with(words, SpeechModel::from_path(&voice.stt_model_path) != SpeechModel::Qwen3Asr).corrected
    });
    let text = corrected.as_deref().unwrap_or(words).trim();
    if stops != hub.cancel_epoch() && classify_speech_signal(text) != SteerSignal::Stop {
        return Err(Reply::json("409 Conflict", json!({ "heard": text, "error": "Dive was stopped before it heard this. Send it again if you still want it." })));
    }
    command(hub, text, locked)
}

fn samples(pcm: &[u8]) -> Vec<f32> {
    pcm.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.).collect()
}

/// Does what the words say, as if they were said at the Mac. Sent while a task runs, they steer it.
fn command(hub: &SteeringHub, text: &str, locked: bool) -> Result<String, Reply> {
    if classify_speech_signal(text) == SteerSignal::Stop {
        hub.request_cancel();
        return Ok(text.to_owned());
    }
    if locked {
        return Err(Reply::json("423 Locked", json!({ "heard": text, "error": "Your Mac is locked. Unlock it, then ask again." })));
    }
    if let Some(commands) = buadive_core::app_command::parse(text) {
        hub.send_app_commands(&commands);
    } else {
        mac::wake_display();
        hub.send(SteerEvent::text_final(text, text.split_whitespace().count()).in_session(next_session()));
    }
    Ok(text.to_owned())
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
            Reply::error("500 Internal Server Error", "Couldn't save this on your Mac. Try again.")
        }
    }
}

fn copy_from_mac() -> Reply {
    copied(arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()).ok())
}

fn copied(text: Option<String>) -> Reply {
    match text.filter(|t| !t.is_empty()) {
        None => Reply::error("404 Not Found", "There is no copied text on your Mac."),
        Some(text) if text.len() > MAX_CLIPBOARD => Reply::error("413 Content Too Large", "The copied text is too long to send."),
        Some(text) => ok(json!({ "text": text })),
    }
}

fn paste_on_mac(text: String) -> Reply {
    paste(text, mac::locked(), |text| {
        arboard::Clipboard::new()?.set_text(text).context("The Mac's clipboard is busy. Try again.")?;
        buadive_cursor::send_hotkey(if cfg!(windows) { "ctrl+v" } else { "cmd+v" })
    })
}

fn paste(text: String, locked: bool, press: impl FnOnce(String) -> anyhow::Result<()>) -> Reply {
    if text.is_empty() { return Reply::error("400 Bad Request", "There is no copied text on this phone."); }
    if text.len() > MAX_CLIPBOARD { return Reply::error("413 Content Too Large", "The copied text is too long to send."); }
    if locked { return Reply::error("423 Locked", "Your Mac is locked. Unlock it, then paste again."); }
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

pub(super) fn state(phone: &Phone) -> Value {
    let status = phone.harness.status();
    let voice = phone.config.read().voice.clone();
    let approval = crate::confirm::waiting();
    let (activity, detail) = activity(&status, approval.is_some());
    json!({
        "running": status.running,
        "activity": activity,
        "detail": detail,
        "locked": mac::locked(),
        "thread": current_run(phone, status.running).and_then(|id| threads::one(&phone.harness.traces, &id)).unwrap_or_else(threads::empty),
        "approval": approval.map(|(id, asked)| json!({ "id": id, "action": asked.action, "target": asked.target, "detail": asked.detail })),
        "speech": speech::state(&voice, &phone.voice.ui_state()),
        "monitors": mac::monitors(),
        "screen_sharing": mac::screen_sharing(),
        "android_app": *ANDROID_APP,
        "version": super::assets::version(),
    })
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
    use buadive_core::{AppConfig, RunTrace, TraceEvent, TraceEventKind, TraceStore};
    use std::sync::atomic::{AtomicBool, AtomicUsize};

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
        respond(request(method, path, body), phone).await.unwrap()
    }

    #[tokio::test]
    async fn a_repeated_command_waits_for_the_first_and_runs_once() {
        let heard = Heard::new();
        let runs = AtomicUsize::new(0);
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let first = heard.once("a", async { let _ = wait.await; runs.fetch_add(1, Ordering::SeqCst); Ok("Open Chrome".into()) });
        let again = heard.once("a", async { runs.fetch_add(1, Ordering::SeqCst); Ok("something else".into()) });
        let other = async {
            assert!(heard.once("b", async { Ok("Open mail".into()) }).await.is_ok(), "another command doesn't wait");
            go.send(()).unwrap();
        };
        let (first, again, ()) = tokio::join!(first, again, other);
        for reply in [first, again, heard.once("a", async { panic!("ran again") }).await] {
            assert_eq!(body(&reply.ok().unwrap()), json!({ "heard": "Open Chrome" }));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(heard.once("", async { panic!("no id") }).await.is_err());
    }

    #[tokio::test]
    async fn a_command_that_did_not_run_can_be_sent_again() {
        let heard = Heard::new();
        let refused = heard.once("a", async { Err(Reply::error("423 Locked", "Locked")) }).await.err().unwrap();
        assert_eq!(refused.status, "423 Locked");
        // The first one is given up while the words are being written down.
        let gone = tokio::time::timeout(Duration::from_millis(5), heard.once("a", std::future::pending())).await;
        assert!(gone.is_err());
        assert_eq!(body(&heard.once("a", async { Ok("Open Chrome".into()) }).await.ok().unwrap())["heard"], "Open Chrome");
    }

    #[test]
    fn words_go_where_they_would_at_the_mac() {
        let hub = SteeringHub::new();
        let mut events = hub.subscribe();
        let mut app = hub.subscribe_app_commands();
        let locked = command(&hub, "Open Chrome", true).err().unwrap();
        assert_eq!((locked.status, &body(&locked)["heard"]), ("423 Locked", &json!("Open Chrome")));
        assert!(events.try_recv().is_err());
        assert_eq!(command(&hub, "Hide the notch", false).ok().unwrap(), "Hide the notch");
        assert!(app.try_recv().is_ok() && events.try_recv().is_err());
        assert!(command(&hub, "Stop", true).is_ok(), "Stop also works while locked");
        assert!(hub.is_cancelled());
    }

    #[test]
    fn a_recording_is_dropped_when_stop_came_after_it() {
        let hub = SteeringHub::new();
        let mut events = hub.subscribe();
        let (corrector, voice) = (ContextSpeechCorrector::new(), VoiceConfig::default());
        let stops = hub.cancel_epoch();
        hub.request_cancel();
        let _ = events.try_recv();
        let late = spoken(&hub, &corrector, &voice, "Hide the notch", stops, false);
        assert_eq!(late.err().map(|r| r.status), Some("409 Conflict"));
        assert!(spoken(&hub, &corrector, &voice, "Stop", stops, false).is_ok());
        let _ = hub.subscribe_app_commands();
        assert!(spoken(&hub, &corrector, &voice, "Hide the notch", hub.cancel_epoch(), false).is_ok());
    }

    #[test]
    fn a_recording_is_corrected_like_speech_at_the_mac() {
        let hub = SteeringHub::new();
        let corrector = ContextSpeechCorrector::new();
        corrector.set_installed_apps(vec!["Kalendar".into()]);
        let mut voice = VoiceConfig { stt_model_path: SpeechModel::GigaAm.file_name().into(), ..Default::default() };
        // Locked, so nothing is sent on.
        let heard = |voice: &VoiceConfig| body(&spoken(&hub, &corrector, voice, "Buka kalender", 0, true).err().unwrap())["heard"].clone();
        assert_eq!(heard(&voice), "Buka Kalendar");
        voice.contextual_correction = false;
        assert_eq!(heard(&voice), "Buka kalender");
        voice = VoiceConfig { stt_model_path: SpeechModel::Qwen3Asr.file_name().into(), ..Default::default() };
        assert_eq!(heard(&voice), "Buka kalender", "an Indonesian word is not an app name");
    }

    #[tokio::test]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn a_command_of_absurd_length_is_refused() {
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
        let phone = phone();
        let state = body(&call(&phone, "GET", "/api/state", "").await);
        for key in ["running", "activity", "detail", "locked", "thread", "approval", "speech", "monitors", "screen_sharing", "android_app", "version"] {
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
            ("POST", "/api/voice?id=v1", "", "503 Service Unavailable"),
            ("POST", "/api/approval", r#"{"id":"gone","allow":true}"#, "409 Conflict"),
            ("POST", "/api/approval", r#"{"id":"gone"}"#, "400 Bad Request"),
            ("POST", "/api/model", r#"{"id":"nope"}"#, "404 Not Found"),
            ("POST", "/api/model/cancel", "", "200 OK"),
            ("POST", "/api/stop", "", "200 OK"),
        ] {
            assert_eq!(call(&phone, method, path, sent).await.status, status, "{method} {path} {sent}");
        }
        assert_eq!(body(&call(&phone, "GET", "/api/models", "").await)["models"].as_array().unwrap().len(), 5);
        assert!(respond(request("GET", "/api/text", ""), &phone).await.is_none());
        assert!(respond(request("GET", "/api/pair/1", ""), &phone).await.is_none());

        let started = std::time::Instant::now();
        for _ in 0..200 { super::state(&phone); }
        assert!(started.elapsed() < Duration::from_secs(1), "{:?} for 200", started.elapsed());
    }

    /// Two commands, the first interrupted by another, read back from what the harness really recorded.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "writes to the home folder: point HOME at a temporary buadive-test- folder first"]
    async fn a_real_conversation_reads_back_turn_by_turn() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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
}
