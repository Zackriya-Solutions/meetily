// speak/commands.rs
//
// Tauri commands for "speak translated": settings and devices, the running session
// (start / pause / stop, review actions, typed text) and the direct-mode access check.
// The session lives in the managed `SpeakManager`; global shortcuts post to the same
// functions. Never logs text, voice ids or keys.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::capture::{self, CaptureHandle, CpalCapture};
use super::cost::CostCounter;
use super::devices::{self, SpeakDevices};
use super::meeting::RecordingMeetingHook;
use super::output::OutputSink;
use super::session::{
    translate_error_message, RunState, SessionConfig, SessionDeps, SpeakOutput, SpeakSession, SpeakSnapshot,
    SpeakStt, SpeakTranslator, StatePayload, STATE_EVENT,
};
use super::settings::{self, SpeakSettings};
use super::translate::{build_speak_request, translate_streaming, SpeakContext, TranslationStream};
use super::{google, realtime, shortcuts, tts};
use crate::audio::transcription::cloud::elevenlabs::{self, ScribeLiveSession};
use crate::translation::client::ClaudeTranslator;
use crate::translation::prompt::EnhanceLevel;

#[tauri::command]
pub async fn get_speak_settings(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<SpeakSettings, String> {
    settings::load_speak_settings(state.db_manager.pool()).await
}

/// Saves; then enabling registers the global shortcuts, disabling stops a running session
/// and unregisters them, and a running session takes the new mode, level and passthrough
/// at once (device, voice and model changes apply at the next start).
#[tauri::command]
pub async fn save_speak_settings<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, crate::state::AppState>,
    settings: SpeakSettings,
) -> Result<(), String> {
    // Enabling needs a voice and an available output device; the device list is read
    // off the async thread (cpal enumeration can block).
    let outputs = tokio::task::spawn_blocking(devices::list)
        .await
        .map_err(|e| e.to_string())?
        .outputs;
    settings.validate(&outputs)?;
    let previous = settings::load_speak_settings(state.db_manager.pool()).await.ok();
    settings::save_speak_settings(state.db_manager.pool(), &settings).await?;
    // The panel and the widget read the settings once: tell them (contains no secrets).
    let _ = app.emit("speak-settings-changed", &settings);
    if settings.enabled {
        shortcuts::register_toggle(&app);
        let session = current_session(&app).await;
        shortcuts::set_session_keys(&app, shortcuts::talk_key_wanted(true, session.is_some()));
        if let Some(session) = session {
            let _ = session.configure(session_config(&settings)).await;
            if let Some(m) = previous.as_ref().and_then(|p| voice_language_notice(p, &settings, true)) {
                let _ = app.emit(super::session::NOTICE_EVENT, serde_json::json!({ "message": m }));
            }
        }
    } else {
        stop(&app).await;
        shortcuts::unregister(&app);
    }
    Ok(())
}

#[tauri::command]
pub async fn list_speak_devices() -> Result<SpeakDevices, String> {
    tokio::task::spawn_blocking(devices::list).await.map_err(|e| e.to_string())
}

const DEFAULT_TEST_SENTENCE: &str = "Hello, this is a test of my translated voice.";

/// Speak a short sentence with the saved voice on the selected output device (and on the
/// default device when monitor is on), so the user can check voice and routing.
#[tauri::command]
pub async fn test_speak_voice<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, crate::state::AppState>,
    text: Option<String>,
) -> Result<(), String> {
    use super::output::{OutputSink, OutputSource};
    use super::{queue, tts};

    // The test sentence plays on the meeting's microphone (BlackHole): not mid-call.
    if current_session(&app).await.is_some() {
        return Err("Turn Speak translated off first: the test plays into your meeting.".to_string());
    }

    let pool = state.db_manager.pool();
    let s = settings::load_speak_settings(pool).await?;
    if s.voice_id.trim().is_empty() {
        return Err("Choose a voice first (voice ID is empty).".to_string());
    }
    let device = s.output_device.clone().filter(|d| !d.trim().is_empty()).ok_or("Choose an output device first.")?;
    let key = tts::load_api_key(pool).await?;
    let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| DEFAULT_TEST_SENTENCE.to_string());

    let monitor = s.monitor;
    let sink = tokio::task::spawn_blocking(move || OutputSink::open(&device, monitor, None))
        .await
        .map_err(|e| e.to_string())??;
    sink.set_source(OutputSource::Speech);
    let provider = tts::ElevenLabsTts::new(key, s.voice_id, s.tts_model, tts::ELEVENLABS_BASE_URL.to_string());
    let played = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        queue::speak_text(&provider, &sink, None, &text),
    )
    .await
    .map_err(|_| "Playing the test voice timed out.".to_string())?;
    played.map_err(|e| e.to_string())
}

/// The Scribe session for the user's own voice: the language comes from the speak
/// settings (Arabic by default), never from the meeting transcription setting.
pub fn scribe_session(key: String, s: &SpeakSettings) -> ScribeLiveSession {
    ScribeLiveSession::new(key, s.stt_transcript_language(), elevenlabs::DEFAULT_BASE_URL.to_string())
}

pub const NOTICE_APPLIES_NEXT_START: &str = "Applies the next time you start";

/// A running session keeps the voice language it opened with: tell the user a change
/// takes effect at the next start.
pub fn voice_language_notice(old: &SpeakSettings, new: &SpeakSettings, running: bool) -> Option<&'static str> {
    (running && old.stt_language != new.stt_language).then_some(NOTICE_APPLIES_NEXT_START)
}

/// Checks before starting: the settings as if enabled (voice, existing output device,
/// microphone not a loopback), the STT provider, and the microphone that will really be
/// used (`default_input` when none is chosen) must not be a loopback either.
pub fn check_start(s: &SpeakSettings, outputs: &[String], default_input: Option<&str>) -> Result<(), String> {
    if s.stt_provider != "elevenlabs" {
        return Err("Speech recognition for speaking supports ElevenLabs only.".to_string());
    }
    let as_enabled = SpeakSettings { enabled: true, ..s.clone() };
    as_enabled.validate(outputs)?;
    let mic = s.input_device.as_deref().filter(|d| !d.trim().is_empty()).or(default_input);
    match mic {
        None => Err("No microphone is available.".to_string()),
        Some(m) if devices::is_loopback_input(m, s.output_device.as_deref()) => Err(
            "The microphone would feed the spoken translation back in. Choose your real microphone in the speak settings."
                .to_string(),
        ),
        Some(_) => Ok(()),
    }
}


// ---------------------------------------------------------------------------------------
// Production adapters
// ---------------------------------------------------------------------------------------

/// ElevenLabs Scribe v3 Live in Arabic: a session of its own (the meeting's is untouched).
pub struct ScribeStt(pub ScribeLiveSession);

#[async_trait]
impl SpeakStt for ScribeStt {
    async fn push_frames(&self, f: &crate::audio::vad::LiveSpeechFrame) {
        let _ = self.0.push_frames_after(f.follows, f.speech, f.offset, &f.samples).await;
    }
    async fn transcribe(&self, pcm16k: &[f32]) -> Result<String, String> {
        self.0.transcribe_segment(pcm16k).await.map_err(|_| "Speech recognition failed.".to_string())
    }
    fn close(&self) {
        self.0.shutdown();
    }
    fn partials(&self) -> Option<tokio::sync::broadcast::Receiver<String>> {
        Some(self.0.subscribe_partials())
    }
}

/// Claude: streaming translation, and the plain request used for enrichment.
pub struct ClaudeSpeakTranslator {
    client: ClaudeTranslator,
    model: String,
}

#[async_trait]
impl SpeakTranslator for ClaudeSpeakTranslator {
    async fn translate(&self, level: EnhanceLevel, ctx: SpeakContext, text: String, english_input: bool) -> TranslationStream {
        let body = build_speak_request(&self.model, level, &ctx, &text, english_input);
        translate_streaming(&self.client, &body).await
    }
    async fn complete(&self, system: String, user: String) -> Result<String, String> {
        self.client.complete_text(&system, &user).await.map_err(|e| translate_error_message(&e))
    }
}

// ---------------------------------------------------------------------------------------
// Session management
// ---------------------------------------------------------------------------------------

pub const ERR_NO_GOOGLE_KEY: &str = "Add your Google Cloud Translation API key in the speak settings first.";
pub const ERR_NO_GOOGLE_CONSENT: &str = "Allow sending your sentences to Google Translate in the speak settings first.";

/// The translator for a session: Claude, or Google with Claude (when set up) for
/// suggestions and additions. Each needs its key and the user's consent.
pub fn choose_translator(
    s: &SpeakSettings,
    claude_allowed: bool,
    claude: crate::translation::routes::ClaudeRoutes,
    google_allowed: bool,
    google_key: Option<String>,
    google_base_url: &str,
) -> Result<Arc<dyn SpeakTranslator>, String> {
    let claude_translator = |client: ClaudeTranslator| -> Arc<dyn SpeakTranslator> {
        Arc::new(ClaudeSpeakTranslator { client, model: s.translation_model.clone() })
    };
    let claude_client = claude.client(&s.translation_model);
    if s.translation_provider == settings::TRANSLATION_GOOGLE {
        if !google_allowed {
            return Err(ERR_NO_GOOGLE_CONSENT.to_string());
        }
        let key = google_key.ok_or(ERR_NO_GOOGLE_KEY)?;
        let fallback = claude_client.filter(|_| claude_allowed).map(claude_translator);
        return Ok(Arc::new(google::GoogleSpeakTranslator::new(key, google_base_url.to_string(), fallback)));
    }
    if !claude_allowed {
        return Err(crate::translation::session::ERR_NO_CONSENT.to_string());
    }
    Ok(claude_translator(claude_client.ok_or(crate::translation::session::ERR_NO_API_KEY)?))
}

/// Saves the Google Cloud Translation key (blank clears it). It is never read back.
#[tauri::command]
pub async fn speak_save_google_key(
    state: tauri::State<'_, crate::state::AppState>,
    key: String,
) -> Result<(), String> {
    settings::save_google_key(state.db_manager.pool(), &key).await
}

/// Whether a Google key is saved (the key itself never reaches the UI).
#[tauri::command]
pub async fn speak_has_google_key(state: tauri::State<'_, crate::state::AppState>) -> Result<bool, String> {
    Ok(settings::load_google_key(state.db_manager.pool()).await?.is_some())
}

/// Translates one word with the saved key: the settings' "Test" button.
#[tauri::command]
pub async fn speak_test_google_key(state: tauri::State<'_, crate::state::AppState>) -> Result<(), String> {
    let key = settings::load_google_key(state.db_manager.pool()).await?.ok_or(ERR_NO_GOOGLE_KEY)?;
    google::GoogleSpeakTranslator::new(key, google::GOOGLE_TRANSLATE_BASE_URL.to_string(), None).check_key().await
}

const ERR_NOT_STARTED: &str = "Start speak translated first.";
const ERR_NO_STT_CONSENT: &str = "Allow sending audio to ElevenLabs in the transcription settings first.";

struct Running {
    session: SpeakSession,
    _capture: CaptureHandle,
    _output: Arc<OutputSink>,
}

/// The running session, if any (managed state).
#[derive(Default)]
pub struct SpeakManager {
    running: tokio::sync::Mutex<Option<Running>>,
}

pub fn session_config(s: &SpeakSettings) -> SessionConfig {
    SessionConfig {
        mode: s.mode.clone(),
        level: s.level.clone(),
        pass_through_when_paused: s.pass_through_when_paused,
        other_voice_timeout: super::session::OTHER_VOICE_TIMEOUT,
        mic_open_at_start: s.mic_open_at_start,
        also_speak_english: s.also_speak_english,
        hold_timeout: super::session::HOLD_TIMEOUT,
        locked_hold_timeout: super::session::LOCKED_HOLD_TIMEOUT,
        mic_idle_timeout: super::session::MIC_IDLE_TIMEOUT,
        stt_language: s.stt_language.clone(),
    }
}

async fn current_session<R: Runtime>(app: &AppHandle<R>) -> Option<SpeakSession> {
    let manager = app.try_state::<SpeakManager>()?;
    let guard = manager.running.lock().await;
    guard.as_ref().map(|r| r.session.clone())
}

/// Run `f` on the running session, or fail with a user-facing message.
pub async fn with_session<R, F, Fut, T>(app: &AppHandle<R>, f: F) -> Result<T, String>
where
    R: Runtime,
    F: FnOnce(SpeakSession) -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let session = current_session(app).await.ok_or(ERR_NOT_STARTED)?;
    f(session).await
}

/// `enable`: the switch in the live controls turns the feature on with this start; it is
/// saved as enabled only once the session started (see `start_enabling`).
async fn build_running<R: Runtime>(
    app: &AppHandle<R>,
    faults: super::output::FaultSender,
    enable: bool,
) -> Result<Running, String> {
    let state = app.try_state::<crate::state::AppState>().ok_or("The app is still starting.")?;
    let pool = state.db_manager.pool().clone();
    let s = settings::load_speak_settings(&pool).await?;
    crate::audio::sentence_limit::refresh_from_db(&pool).await;
    if !s.enabled && !enable {
        // Shortcuts are registered only while the feature is enabled; so is the session.
        return Err("Turn on speak translated in the settings first.".to_string());
    }
    let (devs, default_input, default_output) = tokio::task::spawn_blocking(|| {
        (devices::list(), capture::default_input_name(), super::activity::default_output_name())
    })
    .await
    .map_err(|e| e.to_string())?;
    // Open mic: on headphones the microphone does not hear the others.
    let headphones = default_output.as_deref().is_some_and(super::activity::looks_like_headphones);
    check_start(&s, &devs.outputs, default_input.as_deref())?;
    super::activity::system().clear();

    // Same privacy gates as the meeting paths: audio to ElevenLabs, text to Anthropic.
    let consent = crate::audio::transcription::engine_selection::load_engine_settings(&pool).await?.cloud_consent;
    if !consent.get(elevenlabs::PROVIDER_ID).copied().unwrap_or(false) {
        return Err(ERR_NO_STT_CONSENT.to_string());
    }
    let claude_allowed =
        consent.get(crate::translation::session::CLAUDE_TRANSLATION_CONSENT_KEY).copied().unwrap_or(false);
    let eleven_key = tts::load_api_key(&pool).await?;
    let claude_routes = crate::translation::routes::load_claude_routes(&pool).await?;
    let translator = choose_translator(
        &s,
        claude_allowed,
        claude_routes,
        consent.get(google::GOOGLE_TRANSLATE_CONSENT_KEY).copied().unwrap_or(false),
        settings::load_google_key(&pool).await?,
        google::GOOGLE_TRANSLATE_BASE_URL,
    )?;

    let device = s.output_device.clone().unwrap_or_default();
    let monitor = s.monitor;
    let output_faults = faults.clone();
    let output = Arc::new(
        tokio::task::spawn_blocking(move || OutputSink::open(&device, monitor, Some(output_faults)))
            .await
            .map_err(|e| e.to_string())??,
    );
    let session = SpeakSession::start(
        SessionDeps {
            stt: Arc::new(ScribeStt(scribe_session(eleven_key.clone(), &s))),
            translator,
            tts: Arc::new(tts::ElevenLabsTts::new(
                eleven_key,
                s.voice_id.clone(),
                s.tts_model.clone(),
                tts::ELEVENLABS_BASE_URL.to_string(),
            )),
            output: output.clone(),
            events: Arc::new(app.clone()),
            meeting: Arc::new(RecordingMeetingHook { app_data: app.path().app_data_dir().ok() }),
            cost: Arc::new(CostCounter::new()),
            faults: Some(faults.clone()),
            others: Some(Arc::new(super::activity::SystemAudioGate { headphones })),
        },
        session_config(&s),
    );
    let input = s.input_device.clone().filter(|d| !d.trim().is_empty());
    let (for_capture, out): (SpeakSession, Arc<dyn SpeakOutput>) = (session.clone(), output.clone());
    let captured = tokio::task::spawn_blocking(move || {
        capture::start_capture(&CpalCapture { faults: Some(faults.clone()) }, input.as_deref(), for_capture, out, Some(faults))
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    match captured {
        Ok(capture) => Ok(Running { session, _capture: capture, _output: output }),
        Err(e) => {
            session.shutdown().await;
            Err(e)
        }
    }
}

/// ⌥⏎ / ⌥⌫ follow "a sentence waits for review" for as long as the session runs.
fn follow_review_shortcuts<R: Runtime>(app: &AppHandle<R>, mut review: tokio::sync::watch::Receiver<bool>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let on = *review.borrow_and_update();
            shortcuts::set_review(&app, on);
            if review.changed().await.is_err() {
                break; // session gone (its shutdown already sent `false`)
            }
        }
    });
}

/// Start, or resume when paused. ⌥⇧S stays registered; the review shortcuts follow the
/// pending sentences.
pub async fn start<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    start_enabling(app, false).await
}

/// Saves the feature as enabled (after a start that turned it on): the panel, the
/// widget and the column follow the settings event.
async fn persist_enabled<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<crate::state::AppState>() else { return };
    let pool = state.db_manager.pool();
    let Ok(mut s) = settings::load_speak_settings(pool).await else { return };
    if s.enabled {
        return;
    }
    s.enabled = true;
    if settings::save_speak_settings(pool, &s).await.is_ok() {
        let _ = app.emit("speak-settings-changed", &s);
    } else {
        log::warn!("Speak translated started, but turning it on in the settings failed");
    }
}

/// `enable`: also turn the feature on, saved only when the start succeeds (M-6: a
/// refused start leaves it off, without its column or shortcuts).
pub async fn start_enabling<R: Runtime>(app: &AppHandle<R>, enable: bool) -> Result<(), String> {
    let manager = app.try_state::<SpeakManager>().ok_or("The app is still starting.")?;
    let mut guard = manager.running.lock().await;
    if let Some(running) = guard.as_ref() {
        return running.session.resume().await;
    }
    let (faults, fault_rx) = tokio::sync::mpsc::unbounded_channel();
    match build_running(app, faults, enable).await {
        Ok(running) => {
            let review = running.session.review_watch();
            let holding = running.session.holding_watch();
            let session = running.session.clone();
            *guard = Some(running);
            drop(guard);
            if enable {
                persist_enabled(app).await;
            }
            shortcuts::reset_taken_reports();
            shortcuts::register_toggle(app);
            refresh_session_keys(app).await;
            follow_review_shortcuts(app, review);
            follow_hold_escape(app, holding);
            follow_device_faults(app, session, fault_rx);
            crate::widget::on_speak_started(app);
            Ok(())
        }
        Err(message) => {
            let _ = app.emit(STATE_EVENT, StatePayload { state: RunState::Off, error: Some(message.clone()) });
            Err(message)
        }
    }
}

/// Esc follows "a hold is in progress" for as long as the session runs.
fn follow_hold_escape<R: Runtime>(app: &AppHandle<R>, mut holding: tokio::sync::watch::Receiver<bool>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let on = *holding.borrow_and_update();
            shortcuts::set_escape(&app, on);
            if holding.changed().await.is_err() {
                shortcuts::set_escape(&app, false);
                break;
            }
        }
    });
}

/// ⌥Space (voice message) and ⌥M (mic) while a session runs.
async fn refresh_session_keys<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<crate::state::AppState>() else { return };
    let running = current_session(app).await.is_some();
    if let Ok(s) = settings::load_speak_settings(state.db_manager.pool()).await {
        shortcuts::set_session_keys(app, shortcuts::talk_key_wanted(s.enabled, running));
    }
}

/// A device fault (a stream died, the microphone went silent, the output stopped
/// playing) stops this session cleanly, with the reason as a notice and in the state.
fn follow_device_faults<R: Runtime>(
    app: &AppHandle<R>,
    session: SpeakSession,
    mut faults: tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(message) = faults.recv().await else { return };
        let Some(manager) = app.try_state::<SpeakManager>() else { return };
        let running = {
            let mut guard = manager.running.lock().await;
            match guard.as_ref() {
                Some(r) if r.session.same(&session) => guard.take(),
                _ => None, // already stopped (or another session started)
            }
        };
        let Some(running) = running else { return };
        let _ = app.emit(super::session::NOTICE_EVENT, serde_json::json!({ "message": message }));
        // The main window may be hidden and the speak widget closes now: tell the user.
        {
            use tauri_plugin_notification::NotificationExt;
            let _ = app.notification().builder().title("Speak translated stopped").body(&message).show();
        }
        running.session.shutdown_with_error(message).await;
        drop(running);
        shortcuts::set_review(&app, false);
        shortcuts::set_escape(&app, false);
        shortcuts::set_session_keys(&app, false);
        crate::widget::on_speak_ended(&app);
    });
}

/// Stop the session (microphone and output released). Emits `off`.
pub async fn stop<R: Runtime>(app: &AppHandle<R>) {
    let Some(manager) = app.try_state::<SpeakManager>() else { return };
    let running = manager.running.lock().await.take();
    if let Some(running) = running {
        running.session.shutdown().await;
        drop(running);
        crate::widget::on_speak_ended(app);
    }
    shortcuts::set_review(app, false);
    shortcuts::set_escape(app, false);
    shortcuts::set_session_keys(app, false);
}

/// ⌥⇧S: off -> start, listening -> pause, paused -> resume.
pub async fn toggle<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    match current_session(app).await {
        None => start(app).await,
        Some(session) => match session.snapshot().await?.state {
            RunState::Listening => session.pause().await,
            _ => session.resume().await,
        },
    }
}

/// `enable`: turn the feature on with this start (saved only if it starts).
#[tauri::command]
pub async fn speak_start<R: Runtime>(app: AppHandle<R>, enable: Option<bool>) -> Result<(), String> {
    start_enabling(&app, enable.unwrap_or(false)).await
}

#[tauri::command]
pub async fn speak_pause<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    with_session(&app, |s| async move { s.pause().await }).await
}

/// Turn the session off (not in the original list: needed to release the microphone).
#[tauri::command]
pub async fn speak_stop<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    stop(&app).await;
    Ok(())
}

/// Push to talk: the button is pressed. Returns the hold's number (end and cancel
/// name it, so they never act on another hold).
#[tauri::command]
pub async fn speak_talk_start<R: Runtime>(app: AppHandle<R>) -> Result<u64, String> {
    with_session(&app, |s| async move { s.talk_start().await }).await
}

/// Released (or Send while locked): what was said in hold `gen` goes to translation.
#[tauri::command]
pub async fn speak_talk_end<R: Runtime>(app: AppHandle<R>, gen: Option<u64>) -> Result<(), String> {
    with_session(&app, |s| async move { s.talk_end(gen).await }).await
}

/// Slide to cancel (or Cancel while locked): nothing of hold `gen` is sent.
#[tauri::command]
pub async fn speak_talk_cancel<R: Runtime>(app: AppHandle<R>, gen: Option<u64>) -> Result<(), String> {
    with_session(&app, |s| async move { s.talk_cancel(gen).await }).await
}

/// Mic toggle (the buttons): open or close the mic; returns whether it is open now
/// (opening during a voice message is ignored: false).
#[tauri::command]
pub async fn speak_mic_set<R: Runtime>(app: AppHandle<R>, open: bool) -> Result<bool, String> {
    with_session(&app, |s| async move { s.mic_set(open).await }).await
}

/// Hold `gen` was locked (hands-free): its safety timeout becomes the longer one.
#[tauri::command]
pub async fn speak_talk_lock<R: Runtime>(app: AppHandle<R>, gen: u64) -> Result<(), String> {
    with_session(&app, |s| async move { s.talk_lock(gen).await }).await
}

#[tauri::command]
pub async fn speak_stop_audio<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    with_session(&app, |s| async move { s.stop_audio().await }).await
}

/// Plays a sentence's saved audio on the system default output (never the meeting
/// device); a second play stops the first. `folder`: a saved meeting's folder, `path`
/// relative to it; else `path` is absolute. Returns the playback's number, sent back in
/// `speak-clip-ended { gen }` when it ends or is stopped.
#[tauri::command]
pub async fn play_speak_clip<R: Runtime>(app: AppHandle<R>, path: String, folder: Option<String>) -> Result<u64, String> {
    use super::clips::{self, CLIP_ENDED_EVENT};
    let app_data = app.path().app_data_dir().ok();
    let meeting_output = match app.try_state::<crate::state::AppState>() {
        Some(state) => settings::load_speak_settings(state.db_manager.pool()).await.ok().and_then(|s| s.output_device),
        None => None,
    };
    let (gen, buffer) = tokio::task::spawn_blocking(move || {
        let file = clips::resolve_clip(&path, folder.as_deref(), app_data.as_deref())?;
        let (samples, rate) = clips::read_clip(&file)?;
        let previous = clips::player().playing();
        let r = clips::player().play(&super::output::CpalBackend { faults: None }, &samples, rate, meeting_output.as_deref());
        Ok::<_, String>((r, previous))
    })
    .await
    .map_err(|e| e.to_string())?
    .and_then(|(r, previous)| {
        if let (Some(p), Ok(_)) = (previous, &r) {
            let _ = app.emit(CLIP_ENDED_EVENT, serde_json::json!({ "gen": p }));
        }
        r
    })?;
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if clips::player().playing() != Some(gen) {
                return; // stopped or replaced (already reported)
            }
            if buffer.len() == 0 {
                // Let the device play its last buffer before releasing it.
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                if clips::player().ended(gen) {
                    let _ = app2.emit(CLIP_ENDED_EVENT, serde_json::json!({ "gen": gen }));
                }
                return;
            }
        }
    });
    Ok(gen)
}

#[tauri::command]
pub async fn stop_speak_clip<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    if let Some(gen) = super::clips::player().stop() {
        let _ = app.emit(super::clips::CLIP_ENDED_EVENT, serde_json::json!({ "gen": gen }));
    }
    Ok(())
}

#[tauri::command]
pub async fn speak_send<R: Runtime>(app: AppHandle<R>, id: u64) -> Result<(), String> {
    with_session(&app, |s| async move { s.send(id).await }).await
}

#[tauri::command]
pub async fn speak_discard<R: Runtime>(app: AppHandle<R>, id: u64) -> Result<(), String> {
    with_session(&app, |s| async move { s.discard(id).await }).await
}

#[tauri::command]
pub async fn speak_edit<R: Runtime>(
    app: AppHandle<R>,
    id: u64,
    english: Option<String>,
    arabic: Option<String>,
) -> Result<(), String> {
    with_session(&app, |s| async move { s.edit(id, english, arabic).await }).await
}

/// Returns the new utterance id.
#[tauri::command]
pub async fn speak_type<R: Runtime>(app: AppHandle<R>, text: String) -> Result<u64, String> {
    with_session(&app, |s| async move { s.type_text(text).await }).await
}

#[tauri::command]
pub async fn speak_retry<R: Runtime>(app: AppHandle<R>, id: u64) -> Result<(), String> {
    with_session(&app, |s| async move { s.retry(id).await }).await
}

#[tauri::command]
pub async fn speak_accept_enrichment<R: Runtime>(app: AppHandle<R>, id: u64, enrichment_id: String) -> Result<(), String> {
    with_session(&app, |s| async move { s.accept_enrichment(id, enrichment_id).await }).await
}

#[tauri::command]
pub async fn speak_reject_enrichment<R: Runtime>(app: AppHandle<R>, id: u64, enrichment_id: String) -> Result<(), String> {
    with_session(&app, |s| async move { s.reject_enrichment(id, enrichment_id).await }).await
}

/// State, utterances and cost of the running session; `off` with nothing when none runs.
#[tauri::command]
pub async fn get_speak_state<R: Runtime>(app: AppHandle<R>) -> Result<SpeakSnapshot, String> {
    match current_session(&app).await {
        Some(s) => s.snapshot().await,
        None => Ok(SpeakSnapshot {
            state: RunState::Off,
            utterances: Vec::new(),
            cost: Default::default(),
            mic_open: false,
            mic_since: None,
        }),
    }
}

/// Direct mode access check: "available" | "denied" | "error".
#[tauri::command]
pub async fn test_realtime_translation_access(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<String, String> {
    let pool = state.db_manager.pool();
    let s = settings::load_speak_settings(pool).await?;
    if s.voice_id.trim().is_empty() {
        return Err("Enter a voice ID first.".to_string());
    }
    let key = tts::load_api_key(pool).await?;
    Ok(realtime::check_access(realtime::REALTIME_BASE_URL, &key, s.voice_id.trim()).await.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn translator_choice_needs_each_services_key_and_consent() {
        let claude = SpeakSettings::defaults();
        let google = SpeakSettings { translation_provider: "google".into(), ..SpeakSettings::defaults() };
        let k = || Some("k".to_string());
        let routes = |key: Option<String>| crate::translation::routes::ClaudeRoutes { direct_key: key, omniroute: None };
        let pick = |s: &SpeakSettings, ca: bool, ck: Option<String>, ga: bool, gk: Option<String>| {
            choose_translator(s, ca, routes(ck), ga, gk, "http://127.0.0.1:9").map(|_| ())
        };
        assert_eq!(pick(&claude, true, k(), false, None), Ok(()));
        assert_eq!(pick(&claude, false, k(), true, k()), Err(crate::translation::session::ERR_NO_CONSENT.to_string()));
        assert_eq!(pick(&claude, true, None, true, k()), Err(crate::translation::session::ERR_NO_API_KEY.to_string()));
        // Google needs only its own key and consent; Claude is optional (suggestions).
        assert_eq!(pick(&google, false, None, true, k()), Ok(()));
        assert_eq!(pick(&google, true, k(), false, k()), Err(ERR_NO_GOOGLE_CONSENT.to_string()));
        assert_eq!(pick(&google, true, k(), true, None), Err(ERR_NO_GOOGLE_KEY.to_string()));
        // Without Claude, a suggestion says what it needs instead of failing silently.
        let t = choose_translator(&google, false, routes(k()), true, k(), "http://127.0.0.1:9").unwrap();
        assert_eq!(t.complete("s".into(), "u".into()).await, Err(google::ERR_NEEDS_CLAUDE.to_string()));
    }

    #[test]
    fn scribe_session_uses_the_voice_language_not_the_meetings() {
        let dbg = |lang: &str| {
            let s = SpeakSettings { stt_language: lang.into(), ..SpeakSettings::defaults() };
            format!("{:?}", scribe_session("k".into(), &s))
        };
        assert!(dbg("ar").contains("language: Ar,"), "{}", dbg("ar"));
        assert!(dbg("ar-en").contains("language: ArEn"), "{}", dbg("ar-en"));
        assert!(dbg("en").contains("language: En,"), "{}", dbg("en"));
        let default = format!("{:?}", scribe_session("k".into(), &SpeakSettings::defaults()));
        assert!(default.contains("language: Ar,"), "{default}");
    }

    #[test]
    fn language_change_while_running_gets_a_notice() {
        let a = SpeakSettings::defaults();
        let b = SpeakSettings { stt_language: "en".into(), ..a.clone() };
        assert_eq!(voice_language_notice(&a, &b, true), Some("Applies the next time you start"));
        assert_eq!(voice_language_notice(&a, &b, false), None);
        assert_eq!(voice_language_notice(&a, &a, true), None);
    }

    #[test]
    fn start_requires_voice_and_output() {
        let outputs = vec!["BlackHole 2ch".to_string(), "Speakers".to_string()];
        let base = SpeakSettings::defaults(); // disabled, no voice, no output
        let err = check_start(&base, &outputs, Some("MacBook Pro Microphone")).unwrap_err();
        assert!(err.contains("voice"), "{err}");
        let voice = SpeakSettings { voice_id: "v".into(), ..base.clone() };
        let err = check_start(&voice, &outputs, Some("MacBook Pro Microphone")).unwrap_err();
        assert!(err.contains("output"), "{err}");
        let ok = SpeakSettings { output_device: Some("BlackHole 2ch".into()), ..voice.clone() };
        assert!(check_start(&ok, &outputs, Some("MacBook Pro Microphone")).is_ok());
        let gone = SpeakSettings { output_device: Some("Gone".into()), ..ok.clone() };
        assert!(check_start(&gone, &outputs, Some("MacBook Pro Microphone")).is_err());
        // The default microphone is BlackHole: refused (it would loop the speech back).
        assert!(check_start(&ok, &outputs, Some("BlackHole 2ch")).is_err());
        assert!(check_start(&ok, &outputs, None).is_err(), "no microphone at all");
        let chosen = SpeakSettings { input_device: Some("USB Mic".into()), ..ok.clone() };
        assert!(check_start(&chosen, &outputs, Some("BlackHole 2ch")).is_ok(), "a chosen mic wins");
        let deepgram = SpeakSettings { stt_provider: "deepgram".into(), ..ok };
        assert!(check_start(&deepgram, &outputs, Some("MacBook Pro Microphone")).is_err());
    }
}
