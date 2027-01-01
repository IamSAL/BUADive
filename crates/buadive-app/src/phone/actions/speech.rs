//! Choosing the speech model from a phone, with the same downloads as Dive's window.
use crate::install;
use crate::phone::{Phone, Reply};
use anyhow::Result;
use buadive_core::{AppConfig, DEVICE, SpeechModel, VoiceConfig};
use buadive_voice::VoiceUiState;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

static DOWNLOADS: LazyLock<Downloads> = LazyLock::new(Downloads::default);

/// What a phone calls each model, and what it says about it. In the order shown there.
const MODELS: [(SpeechModel, &str, &str); 16] = [
    (SpeechModel::Cohere2Nano, "cohere", "14 languages. Fast."),
    (SpeechModel::Cohere2Q6, "cohere-q6", "14 languages. More accurate, larger."),
    (SpeechModel::Cohere2Q8, "cohere-q8", "14 languages. Most accurate, largest."),
    (SpeechModel::WhisperV3, "whisper", "English. Slower, hears the whole sentence."),
    (SpeechModel::Moonshine, "moonshine", "English. Less accurate than Cohere."),
    (SpeechModel::Qwen3Asr, "qwen3", "Chinese, Indonesian and English."),
    (SpeechModel::GigaAm, "gigaam", "Russian and English."),
    (SpeechModel::ParakeetUltra, "parakeet-ultra", "Romanian and 24 more languages."),
    (SpeechModel::WhisperUrdu, "whisper-urdu", "Urdu."),
    (SpeechModel::WhisperBengali, "whisper-bengali", "Bengali."),
    (SpeechModel::IndicFlexBengali, "indic-bengali", "Bengali, with another model."),
    (SpeechModel::WhisperTurkish, "whisper-turkish", "Turkish."),
    (SpeechModel::WhisperSindhi, "whisper-sindhi", "Sindhi."),
    (SpeechModel::TinyAsrEnglish, "tiny-english", "English. Smallest and fastest, more mistakes than Cohere."),
    (SpeechModel::TinyAsrBengali, "tiny-bengali", "Bengali. Smallest and fastest."),
    (SpeechModel::TinyAsrTurkish, "tiny-turkish", "Turkish. Smallest and fastest."),
];

fn id(model: SpeechModel) -> &'static str {
    MODELS.iter().find(|(m, ..)| *m == model).map_or("", |(_, id, _)| id)
}

/// Where a finished download went: the full voice pack or just the model.
enum Installed {
    Pack(PathBuf),
    Model(PathBuf),
}

struct Running {
    round: u64,
    model: SpeechModel,
    percent: u8,
    task: tokio::task::AbortHandle,
}

#[derive(Default)]
struct Progress {
    round: u64,
    running: Option<Running>,
    failed: Option<(SpeechModel, String)>,
}

#[derive(Clone, Default)]
struct Downloads(Arc<Mutex<Progress>>);

impl Downloads {
    /// `false` when a download is already running. `done` only runs for one nobody cancelled.
    fn start<T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
        &self,
        model: SpeechModel,
        work: impl FnOnce(Box<dyn FnMut(u8) + Send>) -> F,
        done: impl FnOnce(T) -> Result<()> + Send + 'static,
    ) -> bool {
        let mut state = self.0.lock();
        if state.running.is_some() { return false; }
        state.failed = None;
        state.round += 1;
        let round = state.round;
        let progress = self.clone();
        let work = work(Box::new(move |percent| {
            if let Some(running) = progress.0.lock().running.as_mut().filter(|r| r.round == round) { running.percent = percent; }
        }));
        let this = self.clone();
        let task = tokio::spawn(async move {
            let result = work.await;
            let mut state = this.0.lock();
            if state.running.as_ref().is_none_or(|r| r.round != round) { return; }
            state.running = None;
            if let Err(e) = result.and_then(done) {
                tracing::warn!("Could not install {}: {e:#}", model.label());
                state.failed = Some((model, explain(&e)));
            }
        });
        state.running = Some(Running { round, model, percent: 0, task: task.abort_handle() });
        true
    }

    fn cancel(&self) {
        let mut state = self.0.lock();
        state.failed = None;
        if let Some(running) = state.running.take() { running.task.abort(); }
    }

    fn running(&self) -> Option<SpeechModel> {
        self.0.lock().running.as_ref().map(|r| r.model)
    }
}

fn explain(e: &anyhow::Error) -> String {
    if e.chain().any(|cause| cause.is::<reqwest::Error>()) {
        return format!("Download failed. Check your {DEVICE}'s internet connection, then try again.");
    }
    format!("{e:#}")
}

/// The `speech` part of the state.
pub fn state(voice: &VoiceConfig, engine: &VoiceUiState) -> Value {
    describe(voice, engine, &DOWNLOADS)
}

fn describe(voice: &VoiceConfig, engine: &VoiceUiState, downloads: &Downloads) -> Value {
    let active = SpeechModel::from_path(&voice.stt_model_path);
    let state = downloads.0.lock();
    let failed = state.failed.clone()
        // Loaded again after a switch, but the engine refused it.
        .or_else(|| engine.last_error.clone().filter(|_| !engine.ready).map(|e| (active, e)));
    json!({
        "id": id(active),
        "label": active.label(),
        "claude": voice.claude_dictation,
        "download": state.running.as_ref().map(|r| json!({ "id": id(r.model), "percent": r.percent })),
        "error": failed.map(|(model, message)| json!({ "id": id(model), "message": message })),
    })
}

fn runtime_ready(voice: &VoiceConfig) -> bool {
    Path::new(&voice.transcribe_dll_path).is_file() && Path::new(&voice.vad_model_path).is_file()
}

/// Cohere needs a newer speech library than the others.
fn runtime_fits(model: SpeechModel, voice: &VoiceConfig, backend: &str) -> bool {
    runtime_ready(voice) && (model != SpeechModel::Cohere2Nano
        || voice.transcribe_dll_path.contains("voice-0.6") || backend.contains("0.6."))
}

pub fn list(phone: &Phone) -> Value {
    let voice = phone.config.read().voice.clone();
    let backend = phone.voice.ui_state().backend_label;
    let active = SpeechModel::from_path(&voice.stt_model_path);
    let models: Vec<Value> = MODELS.iter().map(|&(model, id, about)| json!({
        "id": id, "label": model.label(), "about": about,
        "mb": install::download_mb(model, runtime_fits(model, &voice, &backend)),
        "installed": model.installed_path().is_some(), "active": model == active,
    })).collect();
    json!({ "models": models })
}

/// Switches, or downloads first. Dive keeps using the old model until the new one is there.
pub fn choose(phone: &Phone, wanted: &str) -> Reply {
    let Some(&(model, ..)) = MODELS.iter().find(|(_, id, _)| *id == wanted) else {
        return Reply::error("404 Not Found", "That speech model doesn't exist.");
    };
    let voice = phone.config.read().voice.clone();
    let engine = phone.voice.ui_state();
    if let Some(path) = model.installed_path().filter(|_| runtime_ready(&voice)) {
        DOWNLOADS.cancel();
        if voice.enabled && voice.stt_model_path == path && engine.last_error.is_none() { return Reply::json("200 OK", json!({})); }
        return match activate(phone, Installed::Model(path.into())) {
            Ok(()) => Reply::json("200 OK", json!({})),
            Err(e) => Reply::error("500 Internal Server Error", format!("Couldn't save your choice: {e:#}")),
        };
    }
    let whole_pack = !runtime_fits(model, &voice, &engine.backend_label);
    let owner = phone.clone();
    let started = DOWNLOADS.start(model, |progress| fetch(model, whole_pack, progress), move |ready| activate(&owner, ready));
    if started || DOWNLOADS.running() == Some(model) {
        return Reply::json("200 OK", json!({}));
    }
    Reply::error("409 Conflict", "Another speech model is downloading. Wait for it or cancel it first.")
}

pub fn cancel() {
    DOWNLOADS.cancel();
}

async fn fetch(model: SpeechModel, whole_pack: bool, progress: impl FnMut(u8) + Send) -> Result<Installed> {
    if !whole_pack {
        return install::download_model(model, progress).await.map(Installed::Model);
    }
    crate::dependencies::speech_runtime().await?;
    let dir = install::folder()?;
    install::download(&dir, model, progress).await?;
    Ok(Installed::Pack(dir.join(model.file_name())))
}

fn activate(phone: &Phone, installed: Installed) -> Result<()> {
    let voice = change(&phone.config, AppConfig::save, |voice| match installed {
        Installed::Model(path) => voice.stt_model_path = path.to_string_lossy().into_owned(),
        Installed::Pack(path) => if let Some(dir) = path.parent() {
            install::configure(voice, dir, SpeechModel::from_path(&path.to_string_lossy()));
        },
    })?;
    phone.voice.reload(voice);
    crate::notch::wake();
    Ok(())
}

/// Changes only the voice settings, on the live settings, and undoes that when they can't be saved.
fn change(
    config: &RwLock<AppConfig>,
    save: impl FnOnce(&AppConfig) -> Result<()>,
    edit: impl FnOnce(&mut VoiceConfig),
) -> Result<VoiceConfig> {
    let mut config = config.write();
    let before = config.voice.clone();
    edit(&mut config.voice);
    config.voice.enabled = true;
    if let Err(e) = save(&config) {
        config.voice = before;
        return Err(e);
    }
    Ok(config.voice.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::Duration;
    use tokio::sync::oneshot;

    async fn until(check: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !check() { tokio::time::sleep(Duration::from_millis(2)).await; }
        }).await.unwrap();
    }

    fn shown(downloads: &Downloads) -> Value {
        describe(&VoiceConfig { stt_model_path: "moonshine.gguf".into(), ..Default::default() }, &VoiceUiState { ready: true, ..Default::default() }, downloads)
    }

    #[test]
    fn every_model_has_its_own_id() {
        for model in SpeechModel::ALL { assert!(!id(model).is_empty()); }
        let ids: std::collections::HashSet<_> = MODELS.iter().map(|m| m.1).collect();
        assert_eq!(ids.len(), SpeechModel::ALL.len());
    }

    #[tokio::test]
    async fn one_download_at_a_time_with_progress_then_the_switch() {
        let downloads = Downloads::default();
        assert_eq!((&shown(&downloads)["id"], &shown(&downloads)["download"], &shown(&downloads)["error"]), (&json!("moonshine"), &Value::Null, &Value::Null));
        let (go, wait) = oneshot::channel();
        let switched = Arc::new(AtomicU8::new(0));
        let seen = Arc::clone(&switched);
        assert!(downloads.start(SpeechModel::Qwen3Asr, |mut progress| async move { progress(40); Ok(wait.await?) },
            move |n: u8| { seen.store(n, Ordering::SeqCst); Ok(()) }));
        until(|| shown(&downloads)["download"] == json!({ "id": "qwen3", "percent": 40 })).await;
        assert!(!downloads.start(SpeechModel::GigaAm, |_| async { Ok(()) }, |()| Ok(())));
        assert_eq!(downloads.running(), Some(SpeechModel::Qwen3Asr));
        go.send(7).unwrap();
        until(|| downloads.running().is_none()).await;
        assert_eq!(switched.load(Ordering::SeqCst), 7);
        assert!(shown(&downloads)["error"].is_null());
    }

    #[tokio::test]
    async fn a_cancelled_download_never_switches_and_a_failed_one_can_be_retried() {
        let downloads = Downloads::default();
        let (go, wait) = oneshot::channel::<()>();
        assert!(downloads.start(SpeechModel::Qwen3Asr, |_| async move { Ok(wait.await?) }, |()| panic!("cancelled")));
        downloads.cancel();
        assert!(shown(&downloads)["download"].is_null() && shown(&downloads)["error"].is_null());
        until(|| go.is_closed()).await;

        assert!(downloads.start(SpeechModel::GigaAm, |_| async { Err::<(), _>(anyhow!("Could not verify it. Retry the download.")) }, |()| Ok(())));
        until(|| !shown(&downloads)["error"].is_null()).await;
        assert_eq!(shown(&downloads)["error"], json!({ "id": "gigaam", "message": "Could not verify it. Retry the download." }));
        assert!(downloads.start(SpeechModel::GigaAm, |_| async { Ok(()) }, |()| Err(anyhow!("disk full"))));
        until(|| shown(&downloads)["error"]["message"] == "disk full").await;
        assert!(downloads.start(SpeechModel::GigaAm, |_| async { Ok(()) }, |()| Ok(())));
        assert!(shown(&downloads)["error"].is_null());
    }

    #[test]
    fn a_model_the_engine_refuses_is_reported() {
        let engine = VoiceUiState { last_error: Some("bad file".into()), ..Default::default() };
        let voice = VoiceConfig { stt_model_path: "gigaam.gguf".into(), ..Default::default() };
        assert_eq!(describe(&voice, &engine, &Downloads::default())["error"], json!({ "id": "gigaam", "message": "bad file" }));
    }

    #[test]
    fn switching_keeps_other_settings_and_undoes_itself_when_saving_fails() {
        let config = RwLock::new(AppConfig { hide_notch: true, phone_page: true, ..Default::default() });
        config.write().voice.enabled = false;
        let voice = change(&config, |saved| {
            assert!(saved.hide_notch && saved.phone_page && saved.voice.stt_model_path == "new");
            Ok(())
        }, |v| v.stt_model_path = "new".into()).unwrap();
        assert!(voice.enabled && voice.stt_model_path == "new" && config.read().voice.stt_model_path == "new");
        assert!(change(&config, |_| Err(anyhow!("disk full")), |v| v.stt_model_path = "newer".into()).is_err());
        assert_eq!(config.read().voice.stt_model_path, "new");
    }
}
