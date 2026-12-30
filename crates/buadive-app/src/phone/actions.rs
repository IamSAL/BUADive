//! What a paired phone can see and do: commands, threads, approvals, the clipboard, speech models.
use super::{Phone, Reply, Request, STARTED};
use anyhow::{Result, anyhow};
use base64::Engine;
use buadive_agent::harness::Activity;
use buadive_core::{SpeechModel, SteerEvent, SteerSignal};
use buadive_cursor::screenshot::{ScreenResolution, ScreenshotScope, capture_screenshot};
use buadive_voice::{classify_speech_signal, next_session};
use serde_json::{Value, json};
use std::time::Duration;

/// `None` when the path is not one of these.
pub(super) async fn respond(request: Request, phone: &Phone) -> Option<Reply> {
    Some(match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/state") => Reply::json("200 OK", state(phone)),
        ("GET", "/api/screen.jpg") => match tokio::task::spawn_blocking(screen).await {
            Ok(Ok(body)) => Reply { status: "200 OK", kind: "image/jpeg", body },
            Ok(Err(e)) => Reply::error("503 Service Unavailable", format!("{e:#}")),
            Err(e) => Reply::error("503 Service Unavailable", e.to_string()),
        },
        ("POST", "/api/text") => match String::from_utf8(request.body) {
            Ok(text) if !text.trim().is_empty() => sent(phone, text.trim()),
            _ => Reply::error("400 Bad Request", "Nothing to send."),
        },
        ("POST", "/api/voice") => {
            let pcm: Vec<f32> = request.body.chunks_exact(2)
                .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.).collect();
            let words = phone.voice.transcribe(pcm);
            match tokio::task::spawn_blocking(move || words.recv_timeout(Duration::from_secs(60))).await {
                Ok(Ok(Ok(text))) if text.is_empty() => Reply::error("422 Unprocessable Content", "Didn't catch that. Try again."),
                Ok(Ok(Ok(text))) => sent(phone, &phone.voice.corrector().correct(&text).corrected),
                Ok(Ok(Err(e))) => Reply::error("503 Service Unavailable", format!("{e:#}")),
                _ => Reply::error("503 Service Unavailable", "The speech model didn't answer."),
            }
        }
        ("POST", "/api/stop") => {
            phone.hub.request_cancel();
            Reply::json("200 OK", json!({ "stopped": true }))
        }
        _ => return None,
    })
}

fn sent(phone: &Phone, text: &str) -> Reply {
    if screen_locked() {
        return Reply::json("423 Locked", json!({ "heard": text, "error": "Your Mac is locked. Unlock it over screen sharing, then send this again." }));
    }
    wake_display();
    if let Some(commands) = buadive_core::app_command::parse(text) {
        phone.hub.send_app_commands(&commands);
    } else if classify_speech_signal(text) == SteerSignal::Stop {
        phone.hub.request_cancel();
    } else {
        phone.hub.send(SteerEvent::text_final(text, text.split_whitespace().count()).in_session(next_session()));
    }
    Reply::json("200 OK", json!({ "heard": text }))
}

pub(super) fn state(phone: &Phone) -> Value {
    let s = phone.harness.status();
    let voice = phone.config.read().voice.clone();
    let activity = match s.activity {
        Activity::Idle => "Ready",
        Activity::StartingCli => "Starting",
        Activity::Reading => "Reading",
        Activity::Thinking => "Thinking",
        Activity::Acting => "Acting",
        Activity::Watching => "Watching",
        Activity::Verifying => "Verifying",
    };
    json!({
        "running": s.running,
        "activity": if s.running && s.activity == Activity::Idle { "Working" } else { activity },
        "detail": s.network_prompt.or_else(|| [s.tool_text, s.thinking_text].into_iter().find(|t| s.running && !t.is_empty())),
        "reply": if s.output_text.is_empty() { s.status_text } else { s.output_text },
        "replied": s.output_updated_at.map(|at| at.saturating_duration_since(*STARTED).as_millis() as u64),
        "model": SpeechModel::from_path(&voice.stt_model_path).label(),
        "claude": voice.claude_dictation,
        "locked": screen_locked(),
        "asking": crate::confirm::waiting(),
    })
}

fn screen() -> Result<Vec<u8>> {
    if screen_locked() { return Err(anyhow!("Your Mac is locked.")); }
    let shot = capture_screenshot(ScreenResolution::P720, ScreenshotScope::Screen, &[])?;
    Ok(base64::engine::general_purpose::STANDARD.decode(shot.base64_data)?)
}

/// Counts as someone using the Mac for a moment, so the display is on for the task.
fn wake_display() {
    #[cfg(target_os = "macos")]
    if let Ok(mut child) = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "30"]).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(target_os = "macos")]
fn screen_locked() -> bool {
    use objc2::{msg_send, runtime::AnyObject};
    use objc2_foundation::{NSDictionary, NSString, ns_string};
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *mut NSDictionary<NSString, AnyObject>;
    }
    objc2::rc::autoreleasepool(|_| unsafe {
        let Some(session) = objc2::rc::Retained::from_raw(CGSessionCopyCurrentDictionary()) else { return true };
        session.objectForKey(ns_string!("CGSSessionScreenIsLocked")).is_some_and(|locked| msg_send![&*locked, boolValue])
    })
}

#[cfg(not(target_os = "macos"))]
fn screen_locked() -> bool {
    false
}
