// audio/recording_commands.rs
//
// Slim Tauri command layer for recording functionality.
// Delegates to transcription and recording modules for actual implementation.

use anyhow::Result;
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::task::JoinHandle;

use super::{
    recording_manager::RecordingStartError,
    device_from_id,
    DeviceType,
    default_input_device,   // Get default microphone
    default_output_device,  // Get default system audio
    RecordingManager,
};
use super::device_monitor::{DeviceEvent, DeviceMonitorType};
#[cfg(target_os = "linux")]
use super::capture::pulse_enumerator::PulseListError;
#[cfg(target_os = "linux")]
use super::devices::AudioDevice;
#[cfg(target_os = "linux")]
use super::stream::LinuxStreamKind;
#[cfg(target_os = "linux")]
use super::devices::discovery::linux_device_query;

// Import transcription modules
use super::transcription::{
    self,
    engine_selection::EngineSelection,
    live_control::{check_live_switch, plan_stop},
    reset_speech_detected_flag,
    LiveState,
    TranscriptionEngine,
};

use crate::translation::session::{
    check_translation_ready, TranslatorConfig, CLAUDE_TRANSLATION_CONSENT_KEY, ERR_LIVE_OFF,
    LIVE_TRANSLATION_CHANGED_EVENT, STOP_DRAIN_TIMEOUT,
};
use crate::translation::{LiveTranslation, OllamaTranslator, Translator};

// Re-export TranscriptUpdate for backward compatibility
pub use super::transcription::TranscriptUpdate;

// ============================================================================
// GLOBAL STATE
// ============================================================================

// Simple recording state tracking
static IS_RECORDING: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
static START_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "linux")]
static START_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// True for the whole `stop_recording` tail (manager taken -> `recording-stopped`
/// emitted). `IS_RECORDING` must stay true through the tail — the frontend polls
/// it to keep the stop UI up — so the mic-disconnect fallback checks this flag
/// too, otherwise a fallback queued before Stop retries against a taken manager
/// and surfaces a spurious "Microphone fallback failed" toast.
static IS_RECORDING_STOPPING: AtomicBool = AtomicBool::new(false);

/// Recording is live and not being torn down — the only state in which the
/// mic-disconnect fallback should run or report.
fn recording_live() -> bool {
    IS_RECORDING.load(Ordering::SeqCst) && !IS_RECORDING_STOPPING.load(Ordering::SeqCst)
}

/// Recording is live AND the global manager is still the session `s` belongs to.
/// Used by the mic-disconnect fallback to refuse acting on a *later* recording
/// after a Stop/Start swapped the manager out from under an in-flight task.
///
/// NOTE: this locks `RECORDING_MANAGER`. Never call it while already holding
/// that lock (e.g. inside a `RECORDING_MANAGER.lock()` scope) — the std Mutex
/// is non-reentrant and it would self-deadlock. All current callers invoke it
/// outside any held lock; keep it that way.
fn session_live(s: &Arc<super::RecordingState>) -> bool {
    recording_live()
        && RECORDING_MANAGER
            .lock()
            .unwrap()
            .as_ref()
            .map_or(false, |m| Arc::ptr_eq(m.get_state(), s))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    Stopped,
    AlreadyStopping,
    NotActive,
}

// Only the admitted owner clears the flag, including on error or task cancellation.
#[derive(Debug)]
struct StoppingGuard<'a>(&'a AtomicBool);
impl Drop for StoppingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// Called under the manager lock: session validation and ownership must precede removal.
fn take_for_stop<'a, T>(
    manager: &mut Option<T>,
    stopping: &'a AtomicBool,
    active: bool,
    matches_session: impl FnOnce(&T) -> bool,
) -> Result<Result<(T, StoppingGuard<'a>), StopOutcome>, String> {
    if manager.as_ref().is_some_and(|m| !matches_session(m)) {
        return Ok(Err(StopOutcome::NotActive));
    }
    if stopping.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Ok(Err(StopOutcome::AlreadyStopping));
    }
    let guard = StoppingGuard(stopping);
    if !active {
        return Ok(Err(StopOutcome::NotActive));
    }
    let manager = manager.take().ok_or("Active recording has no recording manager")?;
    Ok(Ok((manager, guard)))
}

/// Shared start-path finalize. Both start commands MUST call this so a new
/// start path can't silently ship with a per-session flag left unreset (e.g.
/// the mic-recovery budget already exhausted).
fn finalize_recording_start() {
    info!("🔍 Setting IS_RECORDING to true and resetting SPEECH_DETECTED_EMITTED");
    IS_RECORDING.store(true, Ordering::SeqCst);
    MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst); // fresh mic-recovery budget per session
    reset_speech_detected_flag(); // reset speech-detected emit latch for the new session
}

// Global recording manager and transcription task to keep them alive during recording
static RECORDING_MANAGER: Mutex<Option<RecordingManager>> = Mutex::new(None);
static TRANSCRIPTION_TASK: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

// Listener ID for proper cleanup - prevents microphone from staying active after recording stops
static TRANSCRIPT_LISTENER_ID: Mutex<Option<tauri::EventId>> = Mutex::new(None);
/// `translation-update` listener that writes translations into the recording saver.
/// Removed after the translation drain at stop (late translations still arrive then).
static TRANSLATION_LISTENER_ID: Mutex<Option<tauri::EventId>> = Mutex::new(None);
/// `transcript-enhanced` listener that writes improved lines into the recording saver.
/// Removed with the translation listener at stop.
static ENHANCED_LISTENER_ID: Mutex<Option<tauri::EventId>> = Mutex::new(None);
/// `transcript-enrichment` listener that writes enrichment proposals into the recording
/// saver. Removed with the translation listener at stop.
static ENRICHMENT_LISTENER_ID: Mutex<Option<tauri::EventId>> = Mutex::new(None);

const TRANSCRIPTION_RUNTIME_START_ERROR_CODE: &str =
    "TRANSCRIPTION_RUNTIME_INITIALIZATION_FAILED";
const TRANSCRIPTION_RUNTIME_USER_MESSAGE: &str = "Speech recognition could not initialize. Restart nidal meet. If the problem continues, repair or reinstall the app.";

// ============================================================================
// PUBLIC TYPES
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct RecordingArgs {
    pub save_path: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct TranscriptionStatus {
    pub chunks_in_queue: usize,
    pub is_processing: bool,
    pub last_activity_ms: u64,
}

fn map_recording_start_error<R: Runtime>(
    app: &AppHandle<R>,
    error: RecordingStartError,
) -> String {
    crate::tray::update_tray_menu(app);

    match error {
        RecordingStartError::TranscriptionRuntime(source) => {
            error!("Failed to initialize speech recognition: {source:#}");
            let error = RecordingStartError::TranscriptionRuntime(source);
            if let Err(emit_error) = app.emit("transcription-error", serde_json::json!({
                "error": error.to_string(),
                "userMessage": TRANSCRIPTION_RUNTIME_USER_MESSAGE,
                "actionable": false,
                "phase": "startup"
            })) {
                error!("Failed to emit transcription runtime startup error: {emit_error}");
            }
            TRANSCRIPTION_RUNTIME_START_ERROR_CODE.to_string()
        }
        RecordingStartError::Other(error) => format!("Failed to start recording: {error}"),
    }
}

// ============================================================================
// DEVICE RESOLUTION
// ============================================================================

/// Resolve the microphone to record with: requested device (if it actually
/// enumerates) → system default → none (system-audio-only recording).
///
/// The device picker has no "no microphone" option: choosing "Default
/// Microphone" sends `None`, so `None` here means "use the system default",
/// NOT "record without a mic". A specifically-requested mic that isn't in
/// cpal's current enumeration (a stale saved device, or a Continuity
/// "iPhone Microphone" that isn't available right now) is downgraded to the
/// system default — the same `default_input_device()` helper the
/// mid-recording disconnect path uses — so start never hard-fails with
/// "Device not found".
///
/// Emits at most one event per call:
/// - `mic-device-switched` — a specific mic was requested but unavailable,
///   and we fell back to the default (reuses the existing frontend listener).
/// - `mic-unavailable` — no usable mic at all; recording proceeds with
///   system audio only. If system audio is also unavailable, start_streams'
///   own guard reports it.
/// Resolving `None` to the default is the user's actual choice, so it's silent.
///
/// ponytail: sync pre-flight substitution (matches Pro), not catch-and-retry —
/// stream.rs keeps its hard-fail as the last line of defense. cpal calls
/// block briefly either way.
fn resolve_mic_or_default<R: Runtime>(
    app: &AppHandle<R>,
    requested_name: Option<&str>,
) -> Option<Arc<super::AudioDevice>> {
    let requested_specific = requested_name.is_some();

    match choose_microphone(requested_name, microphone_enumerated, default_input_device) {
        MicChoice::Requested(device) => {
            info!("✅ Using requested microphone: '{}'", device.name);
            Some(Arc::new(device))
        }
        MicChoice::Default(device) => {
            info!("✅ Using default microphone: '{}'", device.name);
            if requested_specific && !cfg!(target_os = "linux") {
                // Tell the user their selected mic wasn't available and which
                // mic is actually recording. Reuses the mic-device-switched
                // listener the disconnect path wires up.
                let _ = app.emit(
                    "mic-device-switched",
                    serde_json::json!({ "device_name": device.name, "device_label": device.label.clone().unwrap_or_else(|| super::devices::device_label(&device.name)) }),
                );
            }
            Some(Arc::new(device))
        }
        MicChoice::Unavailable(e) => {
            warn!("❌ No microphone available: {} — recording system audio only", e);
            let _ = app.emit("mic-unavailable", serde_json::json!({}));
            None
        }
    }
}

enum MicChoice {
    Requested(super::AudioDevice),
    Default(super::AudioDevice),
    Unavailable(anyhow::Error),
}

/// Pure decision core of `resolve_mic_or_default`. The requested value is the
/// exact device ID the picker sent (or the saved preference), never a
/// "<name> (input)" form.
fn choose_microphone(
    requested_id: Option<&str>,
    is_enumerated: impl FnOnce(&super::AudioDevice) -> bool,
    default_device: impl FnOnce() -> Result<super::AudioDevice>,
) -> MicChoice {
    if let Some(id) = requested_id {
        match device_from_id(id, DeviceType::Input) {
            Ok(device) => {
                if is_enumerated(&device) {
                    return MicChoice::Requested(device);
                }
                warn!(
                    "⚠️ Requested mic '{}' not enumerated — falling back to system default",
                    device.name
                );
            }
            Err(e) => {
                warn!(
                    "⚠️ Requested mic '{}' not available: {} — falling back to system default",
                    id, e
                );
            }
        }
    }

    match default_device() {
        Ok(device) => MicChoice::Default(device),
        Err(e) => MicChoice::Unavailable(e),
    }
}

fn microphone_enumerated(device: &super::AudioDevice) -> bool {
    use cpal::traits::{DeviceTrait, HostTrait};

    let cpal_has = || {
        #[cfg(target_os = "linux")]
        let _guard = super::devices::platform::linux::ALSA_GLOBAL_LOCK
            .lock().unwrap_or_else(|e| e.into_inner());
        cpal::default_host()
            .input_devices()
            .map(|mut it| it.any(|d| d.name().map(|n| n == device.name).unwrap_or(false)))
            .unwrap_or(false)
    };

    #[cfg(target_os = "linux")]
    {
        match super::capture::list_pulse_sources() {
            Ok(sources) => sources.iter().any(|s| s.source_name == device.name),
            // Unknown inventory is not evidence the selected mic disappeared; native open validates the ID.
            Err(e) if e.is::<PulseListError>() => true,
            Err(_) => cpal_has(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        cpal_has()
    }
}

/// System-audio analog of `resolve_mic_or_default`: `Some(id)` -> that exact
/// device; `None` ("Default System Audio" in the UI) -> default output. Returns
/// `None` only when no output device exists — system audio is optional,
/// mic-only recording proceeds.
///
/// ponytail: no cpal enumeration check (unlike the mic helper) — Linux system
/// devices are Pulse/ALSA monitor *inputs* tagged Output, so output_devices()
/// would false-negative them. stream.rs still hard-fails on a missing device.
fn resolve_system_for_start<R: Runtime>(app: &AppHandle<R>, requested: Option<&str>) -> Option<Arc<super::AudioDevice>> {
    #[cfg(not(target_os = "linux"))]
    { let _ = app; resolve_system_or_default(requested) }
    #[cfg(target_os = "linux")]
    {
        if let Some(id) = requested {
            if super::capture::find_sink_by_name(id).is_ok() {
                return Some(Arc::new(super::AudioDevice::new(id.into(), DeviceType::Output)));
            }
        }
        match default_output_device() {
            Ok(device) => {
                // Success is announced only after the capture worker is ready.
                Some(Arc::new(device))
            }
            Err(e) => {
                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": e.to_string()}));
                None
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn resolve_linux_devices_for_start<R: Runtime>(
    app: &AppHandle<R>, mic: Option<&str>, system: Option<&str>,
) -> Result<(Option<Arc<AudioDevice>>, Option<Arc<AudioDevice>>), String> {
    let (app, mic, system) = (app.clone(), mic.map(str::to_owned), system.map(str::to_owned));
    linux_device_query(move || Ok((
        resolve_mic_or_default(&app, mic.as_deref()),
        resolve_system_for_start(&app, system.as_deref()),
    ))).await.map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
async fn linux_default_device(microphone: bool) -> Result<AudioDevice> {
    linux_device_query(move || if microphone { default_input_device() } else { default_output_device() }).await
}

fn resolve_system_or_default(requested_id: Option<&str>) -> Option<Arc<super::AudioDevice>> {
    choose_system(requested_id, default_output_device).map(Arc::new)
}

fn choose_system(
    requested_id: Option<&str>,
    default_device: impl FnOnce() -> Result<super::AudioDevice>,
) -> Option<super::AudioDevice> {
    if let Some(id) = requested_id {
        match device_from_id(id, DeviceType::Output) {
            Ok(device) => {
                info!("✅ Using requested system audio: '{}'", device.name);
                return Some(device);
            }
            Err(e) => warn!(
                "⚠️ Requested system audio '{}' not available: {} — falling back to system default",
                id, e
            ),
        }
    }

    match default_device() {
        Ok(device) => {
            info!("✅ Using default system audio: '{}'", device.name);
            Some(device)
        }
        Err(e) => {
            warn!("⚠️ No system audio available: {} — recording will continue with microphone only", e);
            None
        }
    }
}

/// Wake idle audio hardware before checking microphone callbacks, and finish
/// validation before creating any recording resources.
#[cfg(target_os = "macos")]
async fn prepare_audio_for_recording(
    system_device: Option<&super::AudioDevice>,
) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let wake_name = system_device
        .map(|s| s.name.clone())
        .or_else(|| {
            cpal::default_host()
                .default_output_device()
                .and_then(|d| d.name().ok())
        });
    if let Some(name) = wake_name {
        if let Err(e) = super::recording_manager::wake_audio_connection(&name).await {
            warn!("[AUDIO_WAKE] Wake failed: {} — proceeding anyway", e);
        }
    }

    if let Err(e) = super::devices::verify_microphone_access().await {
        error!("Microphone access verification failed: {}", e);
        return Err(format!("Microphone access required: {}", e));
    }
    Ok(())
}

// ============================================================================
// RECORDING COMMANDS
// ============================================================================

/// Recording always saves audio (live transcription is optional and can be
/// toggled mid-meeting, so the recording is the meeting's primary output).
const ALWAYS_SAVE_AUDIO: bool = true;

/// Validate and initialise the live engine requested at start (`None` = live
/// off: no model is validated or loaded). Runs under the engine lifecycle lock,
/// before any recording resource exists, so a failure fails start cleanly and
/// the slot can start On without dropping early chunks.
async fn init_live_engine_for_start<R: Runtime>(
    app: &AppHandle<R>,
    live_engine: Option<EngineSelection>,
) -> Result<Option<(EngineSelection, TranscriptionEngine)>, String> {
    let Some(selection) = live_engine else {
        info!("Live transcription off at start; no transcription model loaded");
        return Ok(None);
    };

    let emit_startup_error = |message: &str| {
        // actionable: false shows a toast instead of a modal
        let _ = app.emit("transcription-error", serde_json::json!({
            "error": message,
            "userMessage": format!("Recording cannot start: {}", message),
            "actionable": false,
            "phase": "startup"
        }));
    };

    if let Err(error) = check_live_switch(None, Some(&selection)) {
        error!("Live engine selection rejected: {}", error);
        emit_startup_error(&error);
        return Err(error);
    }

    if let Err(error) = crate::ensure_onnx_runtime_available() {
        return Err(map_recording_start_error(
            app,
            RecordingStartError::TranscriptionRuntime(error),
        ));
    }

    if !live_allowed_alongside_retranscription(
        app,
        super::retranscription::check_live_engine_against_retranscription(&selection),
    ) {
        return Ok(None);
    }
    info!(
        "🔍 Loading live engine before starting recording: provider={}, model={}",
        selection.provider, selection.model
    );
    match transcription::init_engine_for(app, &selection).await {
        Ok(engine) => {
            info!("✅ Live engine ready");
            Ok(Some((selection, engine)))
        }
        Err(error) => {
            error!("Live engine initialization failed: {}", error);
            emit_startup_error(&error);
            Err(error)
        }
    }
}

/// Start-time answer to a running retranscription that uses another model of
/// the same local engine: `true` = load the live engine. A conflict never
/// refuses the recording (manual or Meet start): it starts with live off and a
/// `live_unavailable` warning.
fn live_allowed_alongside_retranscription<S: transcription::worker::EventSink>(
    sink: &S,
    check: Result<(), String>,
) -> bool {
    match check {
        Ok(()) => true,
        Err(error) => {
            warn!("Live transcription off at start: {}", error);
            let _ = sink.emit_json("transcription-warning", serde_json::json!({
                "kind": "live_unavailable",
                "message": "Live transcript is off while another meeting is being transcribed with a different model.",
            }));
            false
        }
    }
}

/// Put the session's initial live state in its slot at audio time 0.0 and
/// record it for the initial metadata.json (call before `start_recording`).
async fn prime_live_slot(
    manager: &mut RecordingManager,
    initial: Option<(EngineSelection, TranscriptionEngine)>,
) {
    let slot = manager.live_slot().clone();
    let state = match initial {
        Some((selection, engine)) => LiveState::On { selection, engine },
        None => LiveState::Off,
    };
    slot.set(state, 0.0).await;
    manager.set_live_transcription_record(slot.engine_changes(), Vec::new());
}

/// Build the live translator from the saved translation settings, after the
/// privacy gate (consent to send transcript text to Anthropic, stored key).
pub(crate) async fn build_live_translator<R: Runtime>(app: &AppHandle<R>) -> Result<Arc<dyn Translator>, String> {
    let state = app
        .try_state::<crate::state::AppState>()
        .ok_or("App state not available")?;
    let pool = state.db_manager.pool();
    let settings = crate::translation::load_translation_settings(pool).await?;
    let consent = transcription::engine_selection::load_engine_settings(pool)
        .await?
        .cloud_consent
        .get(CLAUDE_TRANSLATION_CONSENT_KEY)
        .copied()
        .unwrap_or(false);
    // Direct key and/or OmniRoute: either one is enough.
    let routes = crate::translation::routes::load_claude_routes(pool).await?;
    let api_key = (!routes.is_empty()).then(|| "saved".to_string());
    // Same endpoint the summary uses for Ollama.
    let ollama_endpoint = crate::database::repositories::setting::SettingsRepository::get_model_config(pool)
        .await
        .ok()
        .flatten()
        .and_then(|s| s.ollama_endpoint);
    match check_translation_ready(&settings, consent, api_key.as_deref(), ollama_endpoint.as_deref())? {
        TranslatorConfig::Claude { model, .. } => Ok(Arc::new(
            routes.client(&model).ok_or_else(|| crate::translation::session::ERR_NO_API_KEY.to_string())?,
        )),
        TranslatorConfig::Ollama { endpoint, model } => {
            Ok(Arc::new(OllamaTranslator::new(endpoint.as_deref(), model)))
        }
    }
}

/// Start command asked for translation (`translation: true`) and live starts
/// on: build the translator before the session exists. A failed check never
/// fails the start (recording always runs): it is reported with
/// `translation-error {kind:"startup"}` and translation stays off.
async fn prepare_start_translation<R: Runtime>(
    app: &AppHandle<R>,
    translation: Option<bool>,
    live_on: bool,
) -> Option<Arc<dyn Translator>> {
    if translation != Some(true) || !live_on {
        return None;
    }
    match build_live_translator(app).await {
        Ok(translator) => Some(translator),
        Err(message) => {
            warn!("Live translation not started with the recording: {}", message);
            let _ = app.emit(
                "translation-error",
                serde_json::json!({ "kind": "startup", "message": message }),
            );
            None
        }
    }
}

/// Turn translation on at audio time 0 (after `prime_live_slot` put live on,
/// before the manager is published, so no toggle can race it).
fn enable_start_translation<R: Runtime>(
    app: &AppHandle<R>,
    manager: &mut RecordingManager,
    translator: Option<Arc<dyn Translator>>,
    live_on: bool,
) -> bool {
    let Some(translator) = translator else {
        return false;
    };
    let translation = manager.live_translation().clone();
    match translation.enable(live_on, translator, app.clone()) {
        Ok(_) => {
            // Recorded in the initial metadata.json too (written by start_recording).
            manager.set_translation_record(translation.used(), translation.changes());
            true
        }
        Err(error) => {
            warn!("Live translation not started with the recording: {}", error);
            false
        }
    }
}

/// Shared tail of both start commands: publish the manager, start the device
/// event processor, flip the recording live, start the transcription worker on
/// the session's live slot (it always runs; chunks dequeued while live is off
/// are dropped and recorded as untranscribed ranges) and register the
/// transcript listener (always, since live can be switched on mid-meeting).
fn activate_recording_session<R: Runtime>(
    app: &AppHandle<R>,
    mut manager: RecordingManager,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<super::AudioChunk>,
    use_default_devices: (bool, bool),
    engine_lifecycle_guard: tokio::sync::OwnedMutexGuard<()>,
    (live_on, translation_on): (bool, bool),
) {
    // Take the device event receiver BEFORE storing manager globally.
    // A background task will process device events (hot-swap) without frontend polling.
    let device_event_receiver = manager.take_device_event_receiver();
    let session = manager.get_state().clone();
    let live_slot = manager.live_slot().clone();
    let live_translation = manager.live_translation().clone();

    // Store the manager globally to keep it alive
    {
        let mut global_manager = RECORDING_MANAGER.lock().unwrap();
        *global_manager = Some(manager);
    }

    // Spawn background device event processor (mic-disconnect fallback).
    if let Some(receiver) = device_event_receiver {
        spawn_device_event_processor(app.clone(), receiver, session, use_default_devices);
    }

    // Flip recording live + reset per-session flags (speech-detected latch,
    // mic-recovery budget).
    finalize_recording_start();
    drop(engine_lifecycle_guard);

    // Fresh widget snapshot / hidden flag before any transcript can arrive;
    // the widget window opens in the background.
    crate::widget::on_recording_started(app, live_on, translation_on);

    // Start the transcription worker and store its handle
    let task_handle = transcription::start_transcription_task(
        app.clone(),
        transcription_receiver,
        live_slot,
        live_translation,
    );
    if live_on {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { sync_rolling_summary(&app).await });
    }
    {
        let mut global_task = TRANSCRIPTION_TASK.lock().unwrap();
        *global_task = Some(task_handle);
    }

    // CRITICAL: Listen for transcript-update events and save to recording manager
    // This enables transcript history persistence for page reload sync
    // Store listener ID for cleanup during stop_recording to ensure microphone is released
    {
        use tauri::Listener;
        let listener_id = app.listen("transcript-update", move |event: tauri::Event| {
            // Parse the transcript update from the event payload
            if let Ok(update) = serde_json::from_str::<TranscriptUpdate>(event.payload()) {
                // Create structured transcript segment
                let segment = crate::audio::recording_saver::TranscriptSegment {
                    id: format!("seg_{}", update.sequence_id),
                    text: update.text.clone(),
                    audio_start_time: update.audio_start_time,
                    audio_end_time: update.audio_end_time,
                    duration: update.duration,
                    display_time: update.timestamp.clone(), // Use wall-clock timestamp for display
                    confidence: update.confidence,
                    sequence_id: update.sequence_id,
                    translation: None,
                    translation_provider: None,
                    improved_text: None,
                    enhancement_level: None,
                    enrichments: None,
                };

                if !update.is_partial {
                    crate::widget::snapshot::push_line(update.sequence_id, &update.text);
                }

                // Save to recording manager
                if let Ok(manager_guard) = RECORDING_MANAGER.lock() {
                    if let Some(manager) = manager_guard.as_ref() {
                        manager.add_transcript_segment(segment);
                    }
                }
            }
        });
        let mut global_listener = TRANSCRIPT_LISTENER_ID.lock().unwrap();
        *global_listener = Some(listener_id);
        info!("✅ Transcript-update event listener registered for history persistence");
    }

    // Persist translations as they arrive (transcripts.json), so a crash keeps them.
    {
        use tauri::Listener;
        if let Some(old) = TRANSLATION_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(old);
        }
        let listener_id = app.listen("translation-update", move |event: tauri::Event| {
            let Some((sequence_id, text, provider)) = parse_translation_update(event.payload()) else {
                return;
            };
            crate::widget::snapshot::set_translation(sequence_id, &text);
            if let Ok(manager_guard) = RECORDING_MANAGER.lock() {
                if let Some(manager) = manager_guard.as_ref() {
                    manager.set_segment_translation(sequence_id, text, provider);
                }
            }
        });
        *TRANSLATION_LISTENER_ID.lock().unwrap() = Some(listener_id);
    }

    // Persist improved lines (correct / rephrase) as they arrive, beside the original.
    {
        use tauri::Listener;
        if let Some(old) = ENHANCED_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(old);
        }
        let listener_id = app.listen(crate::translation::worker::TRANSCRIPT_ENHANCED_EVENT, move |event: tauri::Event| {
            let Some((sequence_id, text, level)) = parse_transcript_enhanced(event.payload()) else {
                return;
            };
            if let Ok(manager_guard) = RECORDING_MANAGER.lock() {
                if let Some(manager) = manager_guard.as_ref() {
                    manager.set_segment_improved(sequence_id, text, level);
                }
            }
        });
        *ENHANCED_LISTENER_ID.lock().unwrap() = Some(listener_id);
    }

    // Persist enrichment proposals (pending) as they arrive; accept / reject rewrite them.
    {
        use tauri::Listener;
        if let Some(old) = ENRICHMENT_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(old);
        }
        let listener_id = app.listen(crate::translation::enrich::TRANSCRIPT_ENRICHMENT_EVENT, move |event: tauri::Event| {
            let Some((sequence_id, items)) = parse_transcript_enrichment(event.payload()) else {
                return;
            };
            if let Ok(manager_guard) = RECORDING_MANAGER.lock() {
                if let Some(manager) = manager_guard.as_ref() {
                    manager.set_segment_enrichments(sequence_id, items);
                }
            }
        });
        *ENRICHMENT_LISTENER_ID.lock().unwrap() = Some(listener_id);
    }
}

/// `(sequence_id, items)` from a `transcript-enrichment` payload.
fn parse_transcript_enrichment(payload: &str) -> Option<(u64, Vec<crate::translation::enrich::Enrichment>)> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let items = serde_json::from_value(value["items"].clone()).ok()?;
    Some((value["sequence_id"].as_u64()?, items))
}

/// A new recording: a saved `enrich` level goes back to the last saved non-enrich level
/// (enrich lasts one recording), and the maximum sentence length is read again.
async fn reset_enrich_for_new_recording<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return;
    };
    // Read the maximum sentence length the new recording's VAD uses.
    crate::audio::sentence_limit::refresh_from_db(state.db_manager.pool()).await;
    match crate::translation::enhancement::reset_enrich_for_new_recording(state.db_manager.pool()).await {
        Ok(true) => info!("Enhancement level enrich reset for the new recording"),
        Ok(false) => {}
        Err(e) => warn!("Could not reset the enrich level: {}", e),
    }
}

/// Accept or reject an enrichment proposal of the recording in progress: the session
/// and transcripts.json are updated. Returns the line's list.
pub(crate) fn set_live_enrichment_status(
    sequence_id: u64,
    id: &str,
    status: crate::translation::enrich::EnrichmentStatus,
) -> Result<Vec<crate::translation::enrich::Enrichment>, String> {
    if !recording_live() {
        return Err("No recording in progress".to_string());
    }
    let guard = RECORDING_MANAGER.lock().unwrap();
    let manager = guard.as_ref().ok_or("No recording in progress")?;
    let items = manager.live_translation().set_enrichment_status(sequence_id, id, status)?;
    manager.set_segment_enrichments(sequence_id, items.clone());
    Ok(items)
}

/// Start the enrichment task when the level is `enrich`, live transcription is on and the
/// summary provider is a cloud one (the rolling summary's gate). Missing key or a local
/// provider: it stays off silently. A running task is left alone.
async fn sync_live_enrichment<R: Runtime>(app: &AppHandle<R>) {
    use crate::attachments::interim_summary as interim;
    use crate::translation::enrich;

    let Ok((slot, _session, translation)) = current_live_session() else {
        return;
    };
    if !translation.needs_enrichment_task() || slot.current().await.is_none() {
        return;
    }
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return;
    };
    let pool = state.db_manager.pool().clone();
    if let Err(reason) = interim::resolve_llm_config(&pool).await {
        info!("Enrichment not started: {}", reason);
        return;
    }
    let client = reqwest::Client::new();
    let llm = move |system: String, user: String| {
        let (pool, client) = (pool.clone(), client.clone());
        async move { interim::resolve_llm_config(&pool).await?.complete(&client, &system, &user).await }
    };
    let live_on = slot.current().await.is_some();
    match translation.start_enrichment(live_on, llm, std::sync::Arc::new(app.clone()), enrich::ENRICH_DELAY) {
        Ok(true) => info!("Enrichment on"),
        Ok(false) => {}
        Err(e) => warn!("Enrichment not started: {}", e),
    }
}

/// `(sequence_id, improved text, level)` from a `transcript-enhanced` payload.
fn parse_transcript_enhanced(payload: &str) -> Option<(u64, String, String)> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let text = value["improved_text"].as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some((value["sequence_id"].as_u64()?, text.to_string(), value["level"].as_str()?.to_string()))
}

/// Apply the saved enhancement level and glossary to the current recording's live
/// session, and start the worker for enhancement-only requests when a level is set,
/// translation is off and live transcription is on. Enhancement sends transcript text
/// out like translation does, so it needs the same readiness (consent + key for
/// Claude); when that is missing it stays off silently: the user never asked for
/// translation. No recording: nothing to do.
pub(crate) async fn refresh_live_enhancement<R: Runtime>(app: &AppHandle<R>) {
    let Ok((slot, session, translation)) = current_live_session() else {
        return;
    };
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return;
    };
    let pool = state.db_manager.pool();
    let settings = crate::translation::enhancement::load_enhancement_settings(pool)
        .await
        .unwrap_or_else(|_| crate::translation::enhancement::EnhancementSettings::defaults());
    // The session applies "correct only with translation on" itself.
    translation.set_level(crate::translation::prompt::EnhanceLevel::from_setting(&settings.enhancement_level));
    // `enrich` also rephrases (above) and adds the separate enrichment request.
    translation.set_enrich(settings.enhancement_level == crate::translation::enhancement::LEVEL_ENRICH);
    let global = crate::translation::enhancement::normalize_glossary(&settings.glossary);
    let meeting = current_recording_folder_and_time()
        .map(|(folder, _)| crate::translation::enhancement::read_meeting_glossary(&folder))
        .unwrap_or_default();
    // ElevenLabs live engine: the glossary as Scribe keyterms from its next connection.
    if let Some((_, transcription::TranscriptionEngine::Provider(provider))) = slot.current().await {
        provider.set_keyterms(crate::translation::enhancement::scribe_keyterms(&global, &meeting));
    }
    let mut glossary = meeting;
    for term in global {
        if !glossary.iter().any(|t| t.eq_ignore_ascii_case(&term)) {
            glossary.push(term);
        }
    }
    translation.set_glossary(glossary);
    sync_rolling_summary(app).await;
    sync_live_enrichment(app).await;

    if !translation.needs_enhancement_worker() || slot.current().await.is_none() {
        return;
    }
    let translator = match build_live_translator(app).await {
        Ok(translator) => translator,
        Err(_) => {
            info!("Live enhancement not started: translation provider not ready");
            return;
        }
    };
    if !session_live(&session) {
        return;
    }
    let live_on = slot.current().await.is_some();
    match translation.start_enhancement(live_on, translator, app.clone()) {
        Ok(true) => info!("Live enhancement on (translation off)"),
        Ok(false) => {}
        Err(e) => warn!("Live enhancement not started: {}", e),
    }
}

/// Start or stop the rolling meeting summary to match the recording: it runs while live
/// transcription is on, the setting is on and the summary provider is a cloud one (the
/// same rule as the interim summary). Safe to call at any time; a running loop is left
/// alone. Provider settings are read again for every update, so a later switch to a
/// local provider stops it. The loop never touches the audio path.
pub(crate) async fn sync_rolling_summary<R: Runtime>(app: &AppHandle<R>) {
    use crate::attachments::interim_summary as interim;
    use crate::translation::rolling_summary as rolling;

    let Ok((slot, _session, translation)) = current_live_session() else {
        return;
    };
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return;
    };
    let pool = state.db_manager.pool().clone();
    let enabled = crate::translation::enhancement::load_enhancement_settings(&pool)
        .await
        .map(|s| s.rolling_summary_enabled)
        .unwrap_or(true);
    if !enabled || slot.current().await.is_none() {
        translation.stop_rolling();
        return;
    }
    if translation.rolling_running() {
        return;
    }
    if let Err(reason) = interim::resolve_llm_config(&pool).await {
        // Missing key or local provider: nothing to run; resynced when settings change.
        info!("Rolling summary not started: {}", reason);
        return;
    }
    let Some((folder, now)) = current_recording_folder_and_time() else {
        return;
    };
    // Resume from the stored summary (live switched off and on within this recording).
    let lines = translation.final_lines();
    let client = reqwest::Client::new();
    let llm_pool = pool.clone();
    let llm = move |system: String, user: String| {
        let (pool, client) = (llm_pool.clone(), client.clone());
        async move { interim::resolve_llm_config(&pool).await?.complete(&client, &system, &user).await }
    };
    let roller = rolling::Roller::new(folder, lines, &translation.summary_language(), llm, now);
    if let Some(previous) = roller.summary() {
        translation.set_rolling_summary(Some(previous.to_string()));
    }
    let (emit_app, emit_translation) = (app.clone(), translation.clone());
    let task = tokio::spawn(rolling::run(
        roller,
        || current_recording_folder_and_time().map(|(_, t)| t).unwrap_or(0.0),
        rolling::POLL,
        move |text, covers_until| {
            emit_translation.set_rolling_summary(Some(text.to_string()));
            let _ = emit_app.emit(
                rolling::ROLLING_SUMMARY_EVENT,
                serde_json::json!({ "text": text, "covers_until": covers_until }),
            );
        },
    ));
    translation.set_rolling_task(task);
    info!("Rolling summary on");
}

/// A finished translation from a `translation-update` payload:
/// `(sequence_id, arabic text, provider)`; `None` for pending/failed updates.
fn parse_translation_update(payload: &str) -> Option<(u64, String, Option<String>)> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    if value["status"].as_str()? != "ok" {
        return None;
    }
    let text = value["text"].as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some((
        value["sequence_id"].as_u64()?,
        text.to_string(),
        value["provider"].as_str().map(str::to_string),
    ))
}

/// Start recording with default devices
/// (live transcription off)
pub async fn start_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    start_recording_with_meeting_name(app, None, None, None).await
}

/// Start recording with default devices and optional meeting name
pub async fn start_recording_with_meeting_name<R: Runtime>(
    app: AppHandle<R>,
    meeting_name: Option<String>,
    live_engine: Option<EngineSelection>,
    translation: Option<bool>,
) -> Result<(), String> {
    info!(
        "Starting recording with default devices; meeting_name_configured={}",
        meeting_name.is_some()
    );

    #[cfg(target_os = "linux")]
    let start_generation = START_GENERATION.load(Ordering::SeqCst);
    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation { return Err("Recording startup cancelled".into()); }

    // Check if already recording
    let current_recording_state = IS_RECORDING.load(Ordering::SeqCst);
    info!("🔍 IS_RECORDING state check: {}", current_recording_state);
    if current_recording_state || IS_RECORDING_STOPPING.load(Ordering::SeqCst) {
        return Err("Recording already in progress".to_string());
    }

    // Validate and load the live engine (only when live transcription starts on)
    let initial_live = init_live_engine_for_start(&app, live_engine).await?;
    // Translation applies only if live starts on.
    let live_on_at_start = initial_live.is_some();
    let start_translator = prepare_start_translation(&app, translation, live_on_at_start).await;

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit("recording-starting", serde_json::json!({
        "message": "Recording initialization started"
    })).map_err(|e| e.to_string())?;

    // Load recording preferences to get device preferences. The recording is always
    // saved, whatever the auto_save preference says.
    let (preferred_mic_name, preferred_system_name) =
        match super::recording_preferences::load_recording_preferences(&app).await {
            Ok(prefs) => {
                info!("📋 Loaded recording preferences: auto_save={}, preferred_mic={:?}, preferred_system={:?}",
                      prefs.auto_save, prefs.preferred_mic_device, prefs.preferred_system_device);
                let (mic, system) = prefs.start_device_selection(
                    prefs.preferred_mic_device.clone(),
                    prefs.preferred_system_device.clone(),
                    cfg!(target_os = "linux"),
                )?;
                (mic, system)
            }
            Err(e) => {
                return Err(format!("Failed to load recording preferences: {}", e));
            }
        };

    #[cfg(target_os = "linux")]
    let (microphone_device, system_device) = resolve_linux_devices_for_start(&app, preferred_mic_name.as_deref(), preferred_system_name.as_deref()).await?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let microphone_device = resolve_mic_or_default(&app, preferred_mic_name.as_deref());

    #[cfg(not(target_os = "linux"))]
    let system_device = resolve_system_for_start(&app, preferred_system_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let microphone_device = resolve_mic_or_default(&app, preferred_mic_name.as_deref());

    // Async-first approach - no more blocking operations!
    info!("🚀 Starting async recording initialization");

    // Create new recording manager only after startup validation succeeds
    let mut manager = RecordingManager::new();

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        // Example: Meeting 2025-10-03_08-25-23
        let now = chrono::Local::now();
        format!(
            "Meeting {}",
            now.format("%Y-%m-%d_%H-%M-%S")
        )
    });
    manager.set_meeting_name(Some(effective_meeting_name));
    prime_live_slot(&mut manager, initial_live).await;
    let translation_on = enable_start_translation(&app, &mut manager, start_translator, live_on_at_start);

    #[cfg(target_os = "linux")]
    {
        let cancel = Arc::new(AtomicBool::new(START_GENERATION.load(Ordering::SeqCst) != start_generation));
        *START_CANCEL.lock().unwrap() = Some(cancel.clone());
        *manager.get_state().capture_cancel.lock().unwrap() = cancel;
    }
    // Set up error callback
    let app_for_error = app.clone();
    manager.set_error_callback(move |error| {
        let _ = app_for_error.emit("recording-error", error.user_message());
        #[cfg(target_os = "linux")]
        let _ = app_for_error.emit("linux-audio-notice", serde_json::json!({"error": true, "message": error.user_message()}));
    });

    // Start recording with resolved devices (replaces start_recording_with_defaults_and_auto_save call)
    let transcription_receiver = manager
        .start_recording(microphone_device, system_device, ALWAYS_SAVE_AUDIO)
        .await
        .map_err(|error| map_recording_start_error(&app, error))?;

    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation {
        manager.cleanup_without_save().await;
        return Err("Recording startup cancelled".into());
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (preferred_system_name.as_deref(), manager.get_state().get_system_device()) {
        if requested != active.name {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("System audio switched to {} for this meeting.", super::devices::device_label(&active.name))}));
        }
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (preferred_mic_name.as_deref(), manager.get_state().get_microphone_device()) {
        if requested != active.name {
            let _ = app.emit("mic-device-switched", serde_json::json!({"device_name": active.name, "device_label": super::devices::device_label(&active.name)}));
        }
    }
    activate_recording_session(
        &app,
        manager,
        transcription_receiver,
        (preferred_mic_name.is_none(), preferred_system_name.is_none()),
        engine_lifecycle_guard,
        (live_on_at_start, translation_on),
    );

    if translation_on {
        let _ = app.emit(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": true }));
    }
    reset_enrich_for_new_recording(&app).await;
    refresh_live_enhancement(&app).await;

    // Emit success event
    app.emit("recording-started", serde_json::json!({
        "message": "Recording started successfully with parallel processing",
        "devices": ["Default Microphone", "Default System Audio"],
        "workers": 3
    })).map_err(|e| e.to_string())?;

    // Update tray menu to reflect recording state
    crate::tray::update_tray_menu(&app);

    info!("✅ Recording started successfully with async-first approach");

    Ok(())
}

/// Start recording with specific devices
pub async fn start_recording_with_devices<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
) -> Result<(), String> {
    start_recording_with_devices_and_meeting(app, mic_device_name, system_device_name, None, None, None).await
}

/// Start recording with specific devices and optional meeting name
pub async fn start_recording_with_devices_and_meeting<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
    live_engine: Option<EngineSelection>,
    translation: Option<bool>,
) -> Result<(), String> {
    info!(
        "Starting recording with specific devices; microphone_configured={}, system_audio_configured={}, meeting_name_configured={}",
        mic_device_name.is_some(),
        system_device_name.is_some(),
        meeting_name.is_some()
    );

    #[cfg(target_os = "linux")]
    let start_generation = START_GENERATION.load(Ordering::SeqCst);
    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation { return Err("Recording startup cancelled".into()); }

    // Check if already recording
    let current_recording_state = IS_RECORDING.load(Ordering::SeqCst);
    info!("🔍 IS_RECORDING state check: {}", current_recording_state);
    if current_recording_state || IS_RECORDING_STOPPING.load(Ordering::SeqCst) {
        return Err("Recording already in progress".to_string());
    }

    // Validate and load the live engine (only when live transcription starts on)
    let initial_live = init_live_engine_for_start(&app, live_engine).await?;
    // Translation applies only if live starts on.
    let live_on_at_start = initial_live.is_some();
    let start_translator = prepare_start_translation(&app, translation, live_on_at_start).await;

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit("recording-starting", serde_json::json!({
        "message": "Recording initialization started"
    })).map_err(|e| e.to_string())?;

    let prefs = super::recording_preferences::load_recording_preferences(&app).await
        .map_err(|e| format!("Failed to load recording preferences: {}", e))?;
    let (mic_device_name, system_device_name) = super::recording_preferences::resolve_start_devices(&prefs, mic_device_name, system_device_name).await?;

    #[cfg(target_os = "linux")]
    let (mic_device, system_device) = resolve_linux_devices_for_start(&app, mic_device_name.as_deref(), system_device_name.as_deref()).await?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let mic_device = resolve_mic_or_default(&app, mic_device_name.as_deref());

    #[cfg(not(target_os = "linux"))]
    let system_device = resolve_system_for_start(&app, system_device_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let mic_device = resolve_mic_or_default(&app, mic_device_name.as_deref());

    // Async-first approach for custom devices - no more blocking operations!
    info!("🚀 Starting async recording initialization with custom devices");

    // Create new recording manager
    let mut manager = RecordingManager::new();

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        let now = chrono::Local::now();
        format!(
            "Meeting {}",
            now.format("%Y-%m-%d_%H-%M-%S")
        )
    });
    manager.set_meeting_name(Some(effective_meeting_name));
    prime_live_slot(&mut manager, initial_live).await;
    let translation_on = enable_start_translation(&app, &mut manager, start_translator, live_on_at_start);

    #[cfg(target_os = "linux")]
    {
        let cancel = Arc::new(AtomicBool::new(START_GENERATION.load(Ordering::SeqCst) != start_generation));
        *START_CANCEL.lock().unwrap() = Some(cancel.clone());
        *manager.get_state().capture_cancel.lock().unwrap() = cancel;
    }
    // Set up error callback
    let app_for_error = app.clone();
    manager.set_error_callback(move |error| {
        let _ = app_for_error.emit("recording-error", error.user_message());
        #[cfg(target_os = "linux")]
        let _ = app_for_error.emit("linux-audio-notice", serde_json::json!({"error": true, "message": error.user_message()}));
    });

    // Start recording with specified devices (audio is always saved)
    let transcription_receiver = manager
        .start_recording(mic_device, system_device, ALWAYS_SAVE_AUDIO)
        .await
        .map_err(|error| map_recording_start_error(&app, error))?;

    #[cfg(target_os = "linux")]
    if START_GENERATION.load(Ordering::SeqCst) != start_generation {
        manager.cleanup_without_save().await;
        return Err("Recording startup cancelled".into());
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (system_device_name.as_deref(), manager.get_state().get_system_device()) {
        if requested != active.name {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("System audio switched to {} for this meeting.", super::devices::device_label(&active.name))}));
        }
    }
    #[cfg(target_os = "linux")]
    if let (Some(requested), Some(active)) = (mic_device_name.as_deref(), manager.get_state().get_microphone_device()) {
        if requested != active.name {
            let _ = app.emit("mic-device-switched", serde_json::json!({"device_name": active.name, "device_label": super::devices::device_label(&active.name)}));
        }
    }
    activate_recording_session(
        &app,
        manager,
        transcription_receiver,
        (mic_device_name.is_none(), system_device_name.is_none()),
        engine_lifecycle_guard,
        (live_on_at_start, translation_on),
    );

    if translation_on {
        let _ = app.emit(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": true }));
    }
    reset_enrich_for_new_recording(&app).await;
    refresh_live_enhancement(&app).await;

    // Emit success event
    app.emit("recording-started", serde_json::json!({
        "message": "Recording started with custom devices and parallel processing",
        "devices": [
            mic_device_name.unwrap_or_else(|| "Default Microphone".to_string()),
            system_device_name.unwrap_or_else(|| "Default System Audio".to_string())
        ],
        "workers": 3
    })).map_err(|e| e.to_string())?;

    // Update tray menu to reflect recording state
    crate::tray::update_tray_menu(&app);

    info!("✅ Recording started with custom devices using async-first approach");

    Ok(())
}

/// The current recording's session state and meeting folder, read under one
/// manager lock (so both belong to the same recording).
pub fn current_session() -> Option<(Arc<super::RecordingState>, Option<std::path::PathBuf>)> {
    let guard = RECORDING_MANAGER.lock().unwrap();
    guard
        .as_ref()
        .map(|m| (m.get_state().clone(), m.get_meeting_folder()))
}

/// `session` is still the live recording and no stop has begun.
pub fn is_session_live(session: &Arc<super::RecordingState>) -> bool {
    session_live(session)
}

/// Stop the recording only if it is still `session` (never a later one).
pub async fn stop_recording_session<R: Runtime>(
    app: AppHandle<R>,
    session: &Arc<super::RecordingState>,
) -> Result<StopOutcome, String> {
    stop_recording_for_session(app, RecordingArgs { save_path: String::new() }, Some(session)).await
}

/// Stop recording with optimized graceful shutdown ensuring NO transcript chunks are lost
pub async fn stop_recording<R: Runtime>(
    app: AppHandle<R>,
    args: RecordingArgs,
) -> Result<StopOutcome, String> {
    stop_recording_for_session(app, args, None).await
}

async fn stop_recording_for_session<R: Runtime>(
    app: AppHandle<R>,
    _args: RecordingArgs,
    expected_session: Option<&Arc<super::RecordingState>>,
) -> Result<StopOutcome, String> {
    let (manager_for_cleanup, _stopping_guard) = {
        let mut manager = RECORDING_MANAGER.lock().unwrap();
        let admission = take_for_stop(
            &mut manager,
            &IS_RECORDING_STOPPING,
            IS_RECORDING.load(Ordering::SeqCst),
            |m| expected_session.map_or(true, |s| Arc::ptr_eq(m.get_state(), s)),
        )?;
        // Manual idle Stop still cancels pending Linux startup; stale automatic Stop must not.
        #[cfg(target_os = "linux")]
        if admission.is_ok() || (expected_session.is_none() && matches!(&admission, Err(StopOutcome::NotActive))) {
            START_GENERATION.fetch_add(1, Ordering::SeqCst);
            if let Some(cancel) = START_CANCEL.lock().unwrap().as_ref() {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        match admission {
            Ok((manager, guard)) => {
                #[cfg(target_os = "linux")]
                manager.request_capture_finish();
                (Some(manager), guard)
            },
            Err(outcome) => return Ok(outcome),
        }
    };
    // The recording is ending whatever happens next (stop errors included).
    crate::widget::on_recording_ended(&app);

    let live_slot = manager_for_cleanup.as_ref().map(|m| m.live_slot().clone());
    let live_translation = manager_for_cleanup.as_ref().map(|m| m.live_translation().clone());
    // Same clock as chunk timestamps and live switches (active time, pauses excluded);
    // read before the streams stop. Used only if the transcription wait times out.
    let recording_end = manager_for_cleanup
        .as_ref()
        .and_then(|m| m.get_active_recording_duration())
        .unwrap_or(0.0);

    // Emit shutdown progress to frontend
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "stopping_audio",
            "message": "Stopping audio capture...",
            "progress": 20
        }),
    );

    let stop_result = if let Some(mut manager) = manager_for_cleanup {
        // Use FORCE FLUSH to immediately process all accumulated audio - eliminates 30s delay!
        info!("🚀 Using FORCE FLUSH to eliminate pipeline accumulation delays");
        let result = manager.stop_streams_and_force_flush().await;
        // Store manager back for later cleanup
        let manager_for_cleanup = Some(manager);
        (result, manager_for_cleanup)
    } else {
        warn!("No recording manager found to stop");
        (Ok(()), None)
    };

    let (stop_result, manager_for_cleanup) = stop_result;

    match stop_result {
        Ok(_) => {
            info!("✅ Audio streams stopped successfully - no more chunks will be created");
        }
        Err(e) => {
            error!("❌ Failed to stop audio streams: {}", e);
            #[cfg(not(target_os = "linux"))]
            return Err(format!("Failed to stop audio streams: {}", e));
            #[cfg(target_os = "linux")]
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
                "message": format!("Some queued audio could not be preserved: {}. Saving the available recording.", e)}));
        }
    }

    // Step 1.5: Clean up transcript listener to release microphone
    // Unlisten transcript-update event to prevent lingering references
    {
        use tauri::Listener;
        if let Some(listener_id) = TRANSCRIPT_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(listener_id);
            info!("✅ Transcript-update listener removed");
        }
    }

    // Fence (after audio capture stopped, so a slow model load in a racing toggle
    // never delays it): wait for an in-flight `set_live_transcription`, which holds
    // the engine lifecycle lock until its slot swap. Later toggles find no manager
    // and fail, so the user can no longer change the slot from here on (the worker
    // may still swap in a local fallback while draining; handled after the drain).
    drop(super::common::acquire_engine_lifecycle_lock().await);

    // Transcript progress only if live is on at stop; model unload only for the
    // local engines this session loaded (a session that never loaded a model leaves
    // the shared engines alone, e.g. for a retranscription job).
    let stop_plan = match &live_slot {
        Some(slot) => plan_stop(
            slot.current().await.is_some(),
            slot.ever_loaded_local_model(),
            &slot.engine_changes(),
        ),
        None => plan_stop(false, false, &[]),
    };
    info!(
        "Stop plan: show_transcript_progress={}, unload_providers={:?}",
        stop_plan.show_transcript_progress, stop_plan.unload_providers
    );

    // Step 2: Signal transcription workers to finish processing ALL queued chunks
    if stop_plan.show_transcript_progress {
        let _ = app.emit(
            "recording-shutdown-progress",
            serde_json::json!({
                "stage": "processing_transcripts",
                "message": "Processing remaining transcript chunks...",
                "progress": 40
            }),
        );
    }

    // Wait for transcription task with enhanced progress monitoring (NO TIMEOUT - we must process all chunks)
    let transcription_task = {
        let mut global_task = TRANSCRIPTION_TASK.lock().unwrap();
        global_task.take()
    };

    if let Some(mut task_handle) = transcription_task {
        info!("⏳ Waiting for ALL transcription chunks to be processed (no timeout - preserving every chunk)");

        // Enhanced progress monitoring during shutdown (only while live is on: an off
        // worker just drops chunks)
        let progress_app = app.clone();
        let progress_task = stop_plan.show_transcript_progress.then(|| tokio::spawn(async move {
            let last_update = std::time::Instant::now();

            loop {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

                // Emit periodic progress updates during shutdown
                let elapsed = last_update.elapsed().as_secs();
                let _ = progress_app.emit(
                    "recording-shutdown-progress",
                    serde_json::json!({
                        "stage": "processing_transcripts",
                        "message": format!("Processing transcripts... ({}s elapsed)", elapsed),
                        "progress": 40,
                        "detailed": true,
                        "elapsed_seconds": elapsed
                    }),
                );
            }
        }));

        // Wait up to 10 minutes for transcription completion to prevent indefinite hangs.
        // On timeout the worker is aborted (no cloud call or transcript-update after
        // stop) and the rest of the recording is recorded as an untranscribed range,
        // so nothing is lost silently: it can be retranscribed from the audio file.
        if transcription::worker::await_transcription_or_abort(
            &mut task_handle,
            tokio::time::Duration::from_secs(600), // 10 minutes max
            live_slot.as_ref(),
            recording_end,
        )
        .await
        {
            info!("✅ ALL transcription chunks processed successfully - no data lost");
        } else {
            warn!("⏱️ Transcription timeout (10 minutes) reached: worker aborted, remaining audio marked untranscribed");
        }

        // Stop progress monitoring
        if let Some(progress_task) = progress_task {
            progress_task.abort();
        }
    } else {
        info!("ℹ️ No transcription task found to wait for");
    }

    // Live translation: the transcription worker has drained (it forwards final
    // lines while draining), so close the translation channel now and let the
    // translation workers finish for up to 10 s; lines still unresolved are
    // emitted `failed`. Runs even if the transcription wait above timed out.
    // Late translations are in `outcomes()` from here on: Task 5 persists them
    // at this point, before metadata and the recording are saved below.
    let mut manager_for_cleanup = manager_for_cleanup;
    if let Some(translation) = &live_translation {
        translation.finish(STOP_DRAIN_TIMEOUT).await;
        if let Some(manager) = manager_for_cleanup.as_mut() {
            manager.set_translation_record(translation.used(), translation.changes());
            // The listener has been writing translations as they arrived; settle every
            // final outcome now so transcripts.json is complete before it is read back.
            let provider = translation.provider();
            for (sequence_id, outcome) in translation.outcomes() {
                if let Some(text) = outcome {
                    manager.set_segment_translation(sequence_id, text, Some(provider.clone()));
                }
            }
            for (sequence_id, (text, level)) in translation.improvements() {
                manager.set_segment_improved(sequence_id, text, level);
            }
            for (sequence_id, items) in translation.enrichments() {
                manager.set_segment_enrichments(sequence_id, items);
            }
        }
    }
    {
        use tauri::Listener;
        if let Some(listener_id) = TRANSLATION_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(listener_id);
        }
        if let Some(listener_id) = ENHANCED_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(listener_id);
        }
        if let Some(listener_id) = ENRICHMENT_LISTENER_ID.lock().unwrap().take() {
            app.unlisten(listener_id);
        }
    }
    // A meeting already saved from this folder (not the usual order: the UI saves after
    // stop) gets the late translations by folder + start time.
    if let (Some(manager), Some(state)) = (manager_for_cleanup.as_ref(), app.try_state::<crate::state::AppState>()) {
        if let Some(folder) = manager.meeting_folder() {
            let folder = folder.to_string_lossy().to_string();
            if let Err(e) = crate::database::repositories::transcript::TranscriptsRepository::apply_translations_from_folder(
                state.db_manager.pool(),
                &folder,
            )
            .await
            {
                warn!("Could not store late translations: {}", e);
            }
        }
    }

    // The worker has drained: ranges are final. Ranges come from the chunks the
    // worker actually dropped, so they need no clamp to the recording end.
    if let (Some(slot), Some(manager)) = (&live_slot, manager_for_cleanup.as_mut()) {
        let ranges = slot.untranscribed_ranges(f64::INFINITY);
        info!("Live transcription summary: {} untranscribed range(s)", ranges.len());
        manager.set_live_transcription_record(slot.engine_changes(), ranges);
    }

    // The worker may have swapped in a local fallback engine while draining
    // (cloud failure), after the plan above was made: recompute which local
    // engines to unload from the final engine history.
    let mut stop_plan = stop_plan;
    if let Some(slot) = &live_slot {
        stop_plan.unload_providers =
            plan_stop(false, slot.ever_loaded_local_model(), &slot.engine_changes()).unload_providers;
    }
    // A running retranscription keeps its model; it unloads it when it ends.
    // Decided and unloaded under the engine lifecycle lock, which the
    // retranscription holds while it checks and loads its engine.
    let unload_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    stop_plan.unload_providers = transcription::live_control::unload_after_stop(
        stop_plan.unload_providers,
        super::retranscription::retranscription_engine().as_ref(),
    );

    // Step 3: Now safely unload the local models after ALL chunks are processed
    if !stop_plan.unload_providers.is_empty() {
        let _ = app.emit(
            "recording-shutdown-progress",
            serde_json::json!({
                "stage": "unloading_model",
                "message": "Unloading speech recognition model...",
                "progress": 70
            }),
        );

        info!("🧠 All transcript chunks processed. Now safely unloading transcription model...");

        for provider in &stop_plan.unload_providers {
            match provider.as_str() {
                transcription::engine_selection::PROVIDER_PARAKEET => {
                    info!("🦜 Unloading Parakeet model...");
                    let engine_clone = {
                        let engine_guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
                            .lock()
                            .unwrap();
                        engine_guard.as_ref().cloned()
                    };

                    if let Some(engine) = engine_clone {
                        let current_model = engine
                            .get_current_model()
                            .await
                            .unwrap_or_else(|| "unknown".to_string());
                        info!("Current Parakeet model before unload: '{}'", current_model);

                        if engine.unload_model().await {
                            info!("✅ Parakeet model '{}' unloaded successfully", current_model);
                        } else {
                            warn!("⚠️ Failed to unload Parakeet model '{}'", current_model);
                        }
                    } else {
                        warn!("⚠️ No Parakeet engine found to unload model");
                    }
                }
                transcription::engine_selection::PROVIDER_LOCAL_WHISPER => {
                    info!("🎤 Unloading Whisper model...");
                    let engine_clone = {
                        let engine_guard = crate::whisper_engine::commands::WHISPER_ENGINE
                            .lock()
                            .unwrap();
                        engine_guard.as_ref().cloned()
                    };

                    if let Some(engine) = engine_clone {
                        let current_model = engine
                            .get_current_model()
                            .await
                            .unwrap_or_else(|| "unknown".to_string());
                        info!("Current Whisper model before unload: '{}'", current_model);

                        if engine.unload_model().await {
                            info!("✅ Whisper model '{}' unloaded successfully", current_model);
                        } else {
                            warn!("⚠️ Failed to unload Whisper model '{}'", current_model);
                        }
                    } else {
                        warn!("⚠️ No Whisper engine found to unload model");
                    }
                }
                other => warn!("⚠️ No unload path for live provider '{}'", other),
            }
        }
    } else {
        info!("No local transcription model loaded by this session: leaving the engines untouched");
    }
    drop(unload_lifecycle_guard);

    // Step 3.5: Track meeting ended analytics with privacy-safe metadata
    // Extract all data from manager BEFORE any async operations to avoid Send issues
    let analytics_data = if let Some(ref manager) = manager_for_cleanup {
        let state = manager.get_state();
        let stats = state.get_stats();

        Some((
            manager.get_recording_duration(),
            manager.get_active_recording_duration().unwrap_or(0.0),
            manager.get_total_pause_duration(),
            manager.get_transcript_segments().len() as u64,
            state.has_fatal_error(),
            state.get_microphone_device().map(|d| d.name.clone()),
            state.get_system_device().map(|d| d.name.clone()),
            stats.chunks_processed,
        ))
    } else {
        None
    };

    // Now perform async analytics tracking without holding manager reference
    if let Some((total_duration, active_duration, pause_duration, transcript_segments_count, had_fatal_error, mic_device_name, sys_device_name, chunks_processed)) = analytics_data {
        info!("📊 Collecting analytics for meeting end");

        // Helper function to classify device type from device name (privacy-safe)
        fn classify_device_type(device_name: &str) -> &'static str {
            let name_lower = device_name.to_lowercase();
            // Check for Bluetooth keywords
            if name_lower.contains("bluetooth")
                || name_lower.contains("airpods")
                || name_lower.contains("beats")
                || name_lower.contains("headphones")
                || name_lower.contains("bt ")
                || name_lower.contains("wireless") {
                "Bluetooth"
            } else {
                "Wired"
            }
        }

        // Get transcription model info (already loaded above for model unload)
        let transcription_config = match crate::api::api::api_get_transcript_config(
            app.clone(),
            app.clone().state(),
            None,
        )
        .await
        {
            Ok(Some(config)) => Some((config.provider, config.model)),
            _ => None,
        };

        let (transcription_provider, transcription_model) = transcription_config
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));

        // Get summary model info from API
        let summary_config = match crate::api::api::api_get_model_config(
            app.clone(),
            app.clone().state(),
            None,
        )
        .await
        {
            Ok(Some(config)) => Some((config.provider, config.model)),
            _ => None,
        };

        let (summary_provider, summary_model) = summary_config
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));

        // Classify device types (privacy-safe)
        let microphone_device_type = mic_device_name
            .as_ref()
            .map(|name| classify_device_type(name))
            .unwrap_or("Unknown");

        let system_audio_device_type = sys_device_name
            .as_ref()
            .map(|name| classify_device_type(name))
            .unwrap_or("Unknown");

        // Track meeting ended event with privacy-safe data
        match crate::analytics::commands::track_meeting_ended(
            transcription_provider.clone(),
            transcription_model.clone(),
            summary_provider.clone(),
            summary_model.clone(),
            total_duration,
            active_duration,
            pause_duration,
            microphone_device_type.to_string(),
            system_audio_device_type.to_string(),
            chunks_processed,
            transcript_segments_count,
            had_fatal_error,
        )
        .await
        {
            Ok(_) => info!("✅ Analytics tracked successfully for meeting end"),
            Err(e) => warn!("⚠️ Failed to track analytics: {}", e),
        }
    }

    // Step 4: Finalize recording state and cleanup resources safely
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "finalizing",
            "message": "Finalizing recording and cleaning up resources...",
            "progress": 90
        }),
    );

    // Perform final cleanup with the manager if available
    let (meeting_folder, meeting_name) = if let Some(mut manager) = manager_for_cleanup {
        info!("🧹 Performing final cleanup and saving recording data");

        // Extract meeting info BEFORE async operations
        let meeting_folder = manager.get_meeting_folder();
        let meeting_name = manager.get_meeting_name();

        match tokio::time::timeout(
            tokio::time::Duration::from_secs(300), // 5 minutes max for file I/O
            manager.save_recording_only(&app)
        ).await {
            Ok(Ok(_)) => {
                info!("Recording data saved successfully during cleanup");
            }
            Ok(Err(_)) => {
                warn!("Recording cleanup failed; transcripts preserved");
                // Don't fail shutdown - transcripts are already preserved
            }
            Err(_) => {
                warn!("⏱️ File I/O timeout (5 minutes) reached during save, continuing shutdown");
                // Don't fail shutdown - transcripts are already preserved
            }
        }

        (meeting_folder, meeting_name)
    } else {
        info!("ℹ️ No recording manager available for cleanup");
        (None, None)
    };

    // Set recording flag to false
    info!("🔍 Setting IS_RECORDING to false");
    IS_RECORDING.store(false, Ordering::SeqCst);
    // IS_RECORDING_STOPPING is cleared by _stopping_guard on scope exit.

    // Step 4.5: Prepare metadata for frontend (NO database save)
    // NOTE: We do NOT save to database here. The frontend will save after all transcripts are displayed.
    // This ensures the user sees all transcripts streaming in before the database save happens.
    let (folder_path_str, meeting_name_str) = match (&meeting_folder, &meeting_name) {
        (Some(path), Some(name)) => (
            Some(path.to_string_lossy().to_string()),
            Some(name.clone()),
        ),
        _ => (None, None),
    };

    info!(
        "Preparing recording metadata for frontend save; folder_available={}, meeting_name_available={}",
        folder_path_str.is_some(),
        meeting_name_str.is_some()
    );

    // Database save removed - frontend will handle this after receiving all transcripts
    info!("ℹ️ Skipping database save in Rust - frontend will save after all transcripts received");

    // Step 5: Complete shutdown
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "complete",
            "message": "Recording stopped successfully",
            "progress": 100
        }),
    );

    // Emit final stop event with folder_path and meeting_name for frontend to save
    app.emit(
        "recording-stopped",
        serde_json::json!({
            "message": "Recording stopped - frontend will save after all transcripts received",
            "folder_path": folder_path_str,
            "meeting_name": meeting_name_str
        }),
    )
    .map_err(|e| e.to_string())?;

    // Update tray menu to reflect stopped state
    crate::tray::update_tray_menu(&app);

    info!("🎉 Recording stopped successfully with ZERO transcript chunks lost");
    Ok(StopOutcome::Stopped)
}

/// Check if recording is active
pub async fn is_recording() -> bool {
    IS_RECORDING.load(Ordering::SeqCst)
}

/// Get recording statistics
pub async fn get_transcription_status() -> TranscriptionStatus {
    TranscriptionStatus {
        chunks_in_queue: 0,
        is_processing: IS_RECORDING.load(Ordering::SeqCst),
        last_activity_ms: 0,
    }
}

// ============================================================================
// LIVE TRANSCRIPTION TOGGLE
// ============================================================================

/// What "speak translated" needs from the recording in progress.
pub(crate) struct SpeakMeetingInfo {
    pub folder: Option<std::path::PathBuf>,
    /// Recording-relative seconds now (pauses excluded).
    pub now: f64,
    /// Last `recent` meeting lines: `(start seconds, text)` (improved text when there is one).
    pub recent: Vec<(f64, String)>,
    pub rolling_summary: Option<String>,
    pub glossary: Vec<String>,
}

/// None without a live recording. `recent = 0` skips copying the transcript.
pub(crate) fn speak_meeting_info(recent: usize) -> Option<SpeakMeetingInfo> {
    if !recording_live() {
        return None;
    }
    let guard = RECORDING_MANAGER.lock().ok()?;
    let manager = guard.as_ref()?;
    let lines = if recent == 0 {
        Vec::new()
    } else {
        let segments = manager.get_transcript_segments();
        let skip = segments.len().saturating_sub(recent);
        segments
            .into_iter()
            .skip(skip)
            .map(|s| {
                let text = s.improved_text.filter(|t| !t.trim().is_empty()).unwrap_or(s.text);
                (s.audio_start_time, text)
            })
            .collect()
    };
    let (rolling_summary, glossary) = {
        let ctx = manager.live_translation().enhance_context();
        let c = ctx.lock().unwrap_or_else(|e| e.into_inner());
        (c.rolling_summary.clone(), c.glossary.clone())
    };
    Some(SpeakMeetingInfo {
        folder: manager.meeting_folder(),
        now: manager.get_active_recording_duration().unwrap_or(0.0),
        recent: lines,
        rolling_summary,
        glossary,
    })
}

/// Slot, session and translation of the live recording, cloned out of the
/// manager lock.
fn current_live_session(
) -> Result<(transcription::LiveEngineSlot, Arc<super::RecordingState>, LiveTranslation), String> {
    if !recording_live() {
        return Err("No recording in progress".to_string());
    }
    let guard = RECORDING_MANAGER.lock().unwrap();
    let manager = guard.as_ref().ok_or("No recording in progress")?;
    Ok((
        manager.live_slot().clone(),
        manager.get_state().clone(),
        manager.live_translation().clone(),
    ))
}

/// Turn live transcription on (with `selection`), switch its engine, or turn it
/// off (`None`) during a recording. The engine is initialised before the swap;
/// on any error the slot is unchanged. Emits `live-transcription-changed`.
///
/// Holds the engine lifecycle lock throughout, which serialises toggles with
/// each other, with recording start, and with stop's fence.
pub async fn set_live_transcription<R: Runtime>(
    app: AppHandle<R>,
    selection: Option<EngineSelection>,
) -> Result<(), String> {
    let _engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    let (slot, session, translation) = current_live_session()?;

    let current = slot.current().await.map(|(selection, _)| selection);
    if current == selection {
        // Already in the requested state: nothing to load or record.
        let _ = app.emit(
            "live-transcription-changed",
            serde_json::json!({ "selection": selection }),
        );
        return Ok(());
    }
    check_live_switch(current.as_ref(), selection.as_ref())?;

    let next = match &selection {
        Some(next) => {
            crate::ensure_onnx_runtime_available().map_err(|error| {
                error!("Failed to initialize speech recognition runtime: {error:#}");
                TRANSCRIPTION_RUNTIME_USER_MESSAGE.to_string()
            })?;
            super::retranscription::check_live_engine_against_retranscription(next)?;
            let engine = transcription::init_engine_for(&app, next).await?;
            LiveState::On { selection: next.clone(), engine }
        }
        None => LiveState::Off,
    };

    // Stop may have taken the session while the engine was loading.
    if !session_live(&session) {
        return Err("Recording is no longer active".to_string());
    }
    let at_audio_time = session.get_active_recording_duration().unwrap_or(0.0);
    slot.set(next, at_audio_time).await;
    info!(
        "Live transcription {} at {:.1}s",
        if selection.is_some() { "on" } else { "off" },
        at_audio_time
    );

    let _ = app.emit(
        "live-transcription-changed",
        serde_json::json!({ "selection": selection }),
    );
    // Live off turns translation off (live on again does not re-enable it).
    // Engine switches, including the worker's cloud -> local fallback, leave
    // translation on.
    if translation.on_live_switched(selection.is_some()) {
        info!("Live translation off (live transcription turned off) at {:.1}s", at_audio_time);
        let _ = app.emit(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": false }));
    }
    // Live on again: the enhancement level resumes (translation does not).
    if selection.is_some() && (translation.needs_enhancement_worker() || translation.needs_enrichment_task()) {
        refresh_live_enhancement(&app).await;
    }
    // Rolling summary follows live transcription (off stops it, on resumes it).
    sync_rolling_summary(&app).await;
    Ok(())
}

/// Live engine of the current recording, or `None` when live transcription is
/// off or no recording is active.
pub async fn get_live_transcription_state() -> Option<EngineSelection> {
    let slot = RECORDING_MANAGER
        .lock()
        .unwrap()
        .as_ref()
        .map(|manager| manager.live_slot().clone())?;
    slot.current().await.map(|(selection, _)| selection)
}

// ============================================================================
// LIVE TRANSLATION TOGGLE
// ============================================================================

/// Turn live translation on or off during a recording. On requires live
/// transcription on and, for Claude, consent plus a stored API key; the
/// translator is built from the saved translation settings. Emits
/// `live-translation-changed {enabled}`.
///
/// Holds the engine lifecycle lock throughout, so it serialises with
/// `set_live_transcription` (live off turns translation off) and stop's fence.
pub async fn set_live_translation<R: Runtime>(app: AppHandle<R>, enabled: bool) -> Result<(), String> {
    let _engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    let (slot, session, translation) = current_live_session()?;

    if !enabled {
        if translation.disable() {
            info!("Live translation off");
        }
        let _ = app.emit(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": false }));
        return Ok(());
    }
    if translation.is_enabled() {
        let _ = app.emit(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": true }));
        return Ok(());
    }
    if slot.current().await.is_none() {
        return Err(ERR_LIVE_OFF.to_string());
    }
    let translator = build_live_translator(&app).await?;

    // Stop may have taken the session while settings were read.
    if !session_live(&session) {
        return Err("Recording is no longer active".to_string());
    }
    let live_on = slot.current().await.is_some();
    translation.enable(live_on, translator, app.clone())?;
    info!("Live translation on");
    let _ = app.emit(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": true }));
    Ok(())
}

/// The translation settings or the key changed: let the recording's live session try
/// the provider again after a fatal error (no recording: nothing to do).
pub(crate) fn clear_live_provider_failure() {
    if let Ok(guard) = RECORDING_MANAGER.lock() {
        if let Some(manager) = guard.as_ref() {
            manager.live_translation().clear_provider_failure();
        }
    }
}

/// Queue a failed translated line again (by its transcript `sequence_id`).
/// Needs an active recording with translation on; the result arrives as the
/// usual `translation-update` events.
pub async fn retry_translation(sequence_id: u64) -> Result<(), String> {
    let (_, _, translation) = current_live_session()?;
    translation.retry(sequence_id)
}

/// Whether live translation is on (false when no recording is active).
pub async fn get_live_translation_state() -> bool {
    RECORDING_MANAGER
        .lock()
        .unwrap()
        .as_ref()
        .map(|manager| manager.live_translation().is_enabled())
        .unwrap_or(false)
}

/// Pause the current recording
#[tauri::command]
pub async fn pause_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    info!("Pausing recording");

    // Check if currently recording
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    // Access the recording manager and pause it
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.pause_recording().map_err(|e| e.to_string())?;

        // Emit pause event to frontend
        app.emit(
            "recording-paused",
            serde_json::json!({
                "message": "Recording paused"
            }),
        )
        .map_err(|e| e.to_string())?;

        // Update tray menu to reflect paused state
        crate::tray::update_tray_menu(&app);

        info!("Recording paused successfully");
        Ok(())
    } else {
        Err("No recording manager found".to_string())
    }
}

/// Resume the current recording
#[tauri::command]
pub async fn resume_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    info!("Resuming recording");

    // Check if currently recording
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    // Access the recording manager and resume it
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.resume_recording().map_err(|e| e.to_string())?;

        // Emit resume event to frontend
        app.emit(
            "recording-resumed",
            serde_json::json!({
                "message": "Recording resumed"
            }),
        )
        .map_err(|e| e.to_string())?;

        // Update tray menu to reflect resumed state
        crate::tray::update_tray_menu(&app);

        info!("Recording resumed successfully");
        Ok(())
    } else {
        Err("No recording manager found".to_string())
    }
}

/// Check if recording is currently paused
#[tauri::command]
pub async fn is_recording_paused() -> bool {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        manager.is_paused()
    } else {
        false
    }
}

/// Get detailed recording state
#[tauri::command]
pub async fn get_recording_state() -> serde_json::Value {
    let is_recording = IS_RECORDING.load(Ordering::SeqCst);
    let manager_guard = RECORDING_MANAGER.lock().unwrap();

    if let Some(manager) = manager_guard.as_ref() {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": manager.is_paused(),
            "is_active": manager.is_active(),
            "recording_duration": manager.get_recording_duration(),
            "active_duration": manager.get_active_recording_duration(),
            "total_pause_duration": manager.get_total_pause_duration(),
            "current_pause_duration": manager.get_current_pause_duration()
        })
    } else {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": false,
            "is_active": false,
            "recording_duration": null,
            "active_duration": null,
            "total_pause_duration": 0.0,
            "current_pause_duration": null
        })
    }
}

/// Get the meeting folder path for the current recording
/// Returns the path if a meeting name was set and folder structure initialized
#[tauri::command]
pub async fn get_meeting_folder_path() -> Result<Option<String>, String> {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();
    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_meeting_folder().map(|p| p.to_string_lossy().to_string()))
    } else {
        Ok(None)
    }
}

/// Meeting folder and active recording seconds (pauses excluded) of the current
/// recording, or None. Holds `RECORDING_MANAGER` only for this synchronous read.
pub fn current_recording_folder_and_time() -> Option<(std::path::PathBuf, f64)> {
    let guard = RECORDING_MANAGER.lock().unwrap();
    let manager = guard.as_ref()?;
    let folder = manager.get_meeting_folder()?;
    Some((folder, manager.get_active_recording_duration().unwrap_or(0.0)))
}

/// Recording flag and `(is_paused, active seconds)` of the current recording
/// (pauses excluded, the attachments clock), read under one manager lock.
pub fn current_clock_inputs() -> (bool, Option<(bool, f64)>) {
    let guard = RECORDING_MANAGER.lock().unwrap();
    let session = guard
        .as_ref()
        .map(|m| (m.is_paused(), m.get_active_recording_duration().unwrap_or(0.0)));
    (IS_RECORDING.load(Ordering::SeqCst), session)
}

/// Ranges of the current recording that were never transcribed live (chunks
/// dropped while live transcription was off or failing), clamped to `end`.
pub fn current_untranscribed_ranges(end_audio_time: f64) -> Vec<(f64, f64)> {
    let guard = RECORDING_MANAGER.lock().unwrap();
    guard
        .as_ref()
        .map(|m| m.live_slot().untranscribed_ranges(end_audio_time))
        .unwrap_or_default()
}

/// Get accumulated transcript segments from current recording session
/// Used for syncing frontend state after page reload during active recording
#[tauri::command]
pub async fn get_transcript_history() -> Result<Vec<crate::audio::recording_saver::TranscriptSegment>, String> {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();

    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_transcript_segments())
    } else {
        Ok(Vec::new()) // No recording active, return empty
    }
}

/// Get meeting name from current recording session
/// Used for syncing frontend state after page reload during active recording
#[tauri::command]
pub async fn get_recording_meeting_name() -> Result<Option<String>, String> {
    let manager_guard = RECORDING_MANAGER.lock().unwrap();

    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_meeting_name())
    } else {
        Ok(None)
    }
}

// ============================================================================
// DEVICE MONITORING COMMANDS (AirPods/Bluetooth disconnect/reconnect support)
// ============================================================================

/// Get information about the active audio output device
/// Used to warn users about Bluetooth playback issues
#[tauri::command]
pub async fn get_active_audio_output() -> Result<super::playback_monitor::AudioOutputInfo, String> {
    super::playback_monitor::get_active_audio_output()
        .await
        .map_err(|e| format!("Failed to get audio output info: {}", e))
}


// ============================================================================
// MIC HOT-SWAP (disconnect recovery)
// ============================================================================

// Guard against concurrent mic hot-swap tasks. Only used by the disconnect
// fallback path (trigger_mic_fallback_to_default) — the "chase the new
// default" auto-swap has been removed.
static MIC_SWAP_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Bounded retry budget for the disconnect fallback (P1 #2). Counts COMPLETED
// failed attempts; MIC_SWAP_IN_PROGRESS still prevents overlapping swaps.
static MIC_FALLBACK_FAILED_ATTEMPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const MAX_MIC_FALLBACK_ATTEMPTS: u32 = 3;

/// Perform mic hot-swap using phased locking — never holds RECORDING_MANAGER during I/O
/// except the brief mic-stream stop in Phase 1.
/// If CPAL hangs during stream creation, only this task blocks; stop flow stays unblocked.
async fn perform_mic_hot_swap_task<R: Runtime>(
    new_device_name: String,
    expected_device_name: &str,
    session: &Arc<super::RecordingState>,
    app: AppHandle<R>,
) -> Result<bool, String> {
    info!("[HOT_SWAP] Starting mic hot-swap to '{}'", new_device_name);

    match do_mic_swap(&new_device_name, expected_device_name, session).await {
        Ok(false) => Ok(false),
        Ok(true) => {
            info!("[HOT_SWAP] Mic switched to '{}'", new_device_name);
            let _ = app.emit("mic-device-switched", serde_json::json!({
                "device_name": new_device_name,
                "device_label": super::devices::device_label(&new_device_name),
            }));
            Ok(true)
        }
        Err(e) => {
            if !session_live(session) {
                return Err(e);
            }
            warn!("[HOT_SWAP] First attempt failed: {} — retrying in 500ms", e);
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

            match do_mic_swap(&new_device_name, expected_device_name, session).await {
                Ok(false) => Ok(false),
                Ok(true) => {
                    info!("[HOT_SWAP] Mic switched to '{}' on retry", new_device_name);
                    let _ = app.emit("mic-device-switched", serde_json::json!({
                        "device_name": new_device_name,
                        "device_label": super::devices::device_label(&new_device_name),
                    }));
                    Ok(true)
                }
                Err(e) => {
                    error!("[HOT_SWAP] Mic swap failed after retry: {}", e);
                    if session_live(session) {
                        let _ = app.emit("mic-swap-failed", serde_json::json!({
                            "error": e,
                            "device_name": new_device_name,
                            "device_label": super::devices::device_label(&new_device_name),
                        }));
                    }
                    Err(e)
                }
            }
        }
    }
}

/// Phased mic swap — lock is never held during async I/O.
async fn do_mic_swap(device_name: &str, expected_device_name: &str, session: &Arc<super::RecordingState>) -> Result<bool, String> {
    // Phase 1: Lock briefly — verify identity, take old stream OUT (no teardown under lock)
    let old_mic = {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        let manager = guard.as_mut().ok_or_else(|| "Recording manager not available".to_string())?;
        if !manager.is_recording() {
            return Err("Recording stopped — aborting mic hot-swap".to_string());
        }
        if !Arc::ptr_eq(manager.get_state(), session) {
            return Err("Session changed before hot-swap — aborting".to_string());
        }
        #[cfg(target_os = "linux")]
        if manager.get_state().get_microphone_device().as_ref().map(|d| d.name.as_str()) != Some(expected_device_name) {
            return Ok(false);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = expected_device_name;
        manager.take_mic_stream_for_swap()
    }; // lock released

    // Tear down the dead mic OUTSIDE the lock — cpal stop()/drop on a
    // disconnected BT device can stall on the CoreAudio HAL lock; doing it
    // under RECORDING_MANAGER would freeze stop_recording (deep-review #2).
    // Non-fatal: the replacement stream is created next regardless, so a
    // teardown error/stall on the already-dead device must not abort the swap.
    if let Some(s) = old_mic {
        if let Err(e) = s.stop().await {
            warn!("[HOT_SWAP] Failed to stop old mic stream (proceeding): {}", e);
        }
    }

    // Phase 2: Async I/O WITHOUT lock — may be slow, that's OK
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Build the AudioDevice directly from the name — the caller
    // (trigger_mic_fallback_to_default) already resolved it via
    // default_input_device(). Skipping list_audio_devices() here avoids a
    // full cpal enumeration on the exact BT-transition hot path where it's
    // known to hang 100+ s (see H2 in PR-175 review). The real device
    // validation happens inside AudioStream::create → get_device_and_config
    // which does a targeted host.input_devices() lookup by name.
    let device_arc = std::sync::Arc::new(super::AudioDevice::new(
        device_name.to_string(),
        super::DeviceType::Input,
    ));

    info!("[HOT_SWAP] Creating new mic stream for '{}' (lock released)", device_name);
    let new_stream = super::stream::AudioStream::create(
        device_arc.clone(),
        session.clone(),
        super::recording_state::DeviceType::Microphone,
        None,
    ).await.map_err(|e| format!("Failed to create mic stream: {}", e))?;

    // Resolve the current default output OUTSIDE the lock — a CoreAudio stall here
    // must not block stop_recording (which needs RECORDING_MANAGER). (P1 #1)
    #[cfg(not(target_os = "linux"))]
    let system_name = default_output_device().ok().map(|d| d.name);

    #[cfg(target_os = "linux")]
    {
        let mut stream = Some(new_stream);
        {
            let mut guard = RECORDING_MANAGER.lock().unwrap();
            if let Some(manager) = guard.as_mut() {
                if recording_live() && Arc::ptr_eq(manager.get_state(), session) {
                    manager.set_mic_stream_after_swap(stream.take().unwrap(), device_arc, None);
                }
            }
        }
        if let Some(stale) = stream {
            let _ = stale.stop().await;
            return Err("Recording stopped during microphone recovery".into());
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
    // Phase 3: Lock briefly — install ONLY if still the same session
    {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        match guard.as_mut() {
            Some(manager) if Arc::ptr_eq(manager.get_state(), session) => {
                manager.set_mic_stream_after_swap(new_stream, device_arc, system_name);
                info!("[HOT_SWAP] Mic hot-swap to '{}' completed", device_name);
            }
            Some(_) => {
                return Err("Session changed during hot-swap — discarding stale mic stream".to_string());
            }
            None => {
                return Err("Recording manager gone during hot-swap".to_string());
            }
        }
    } // lock released
    }

    Ok(true)
}

/// Background processor for device monitor events during a recording session.
///
/// The ONLY mid-recording mic switch that is allowed is the fallback from a
/// dead device to the system default, triggered by the device monitor's
/// DeviceDisconnected event. Any other device event is explicitly ignored —
/// recording stays on whatever device was picked at start time until the
/// meeting ends.
///
/// Rationale: auto-swapping to a freshly-connected BT device during recording
/// triggers a reliable hang inside cpal's stream creation on macOS. Locking
/// the device at start eliminates that hang and also makes the recording
/// session predictable.
///
/// The task stops automatically when the receiver is dropped (recording
/// ends / monitor stops).
fn spawn_device_event_processor<R: Runtime>(
    app: AppHandle<R>,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<DeviceEvent>,
    session: Arc<super::RecordingState>,
    follow_defaults: (bool, bool),
) {
    tokio::spawn(async move {
        #[cfg(not(target_os = "linux"))]
        let _ = follow_defaults;
        #[cfg(target_os = "linux")]
        let mut default_attempts = [(String::new(), 0u8), (String::new(), 0u8)];
        #[cfg(target_os = "linux")]
        let mut audio_loss_since = None;
        #[cfg(target_os = "linux")]
        let mut recovery_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(2),
        );
        #[cfg(target_os = "linux")]
        recovery_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        info!("[DEVICE_EVENTS] Background event processor started");

        loop {
            let event = tokio::select! {
                event = receiver.recv() => { let Some(event) = event else { break; }; event },
                _ = async {
                    #[cfg(target_os = "linux")]
                    recovery_tick.tick().await;
                    #[cfg(not(target_os = "linux"))]
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                } => {
                    #[cfg(target_os = "linux")]
                    {
                        let all_ended = {
                            let guard = RECORDING_MANAGER.lock().unwrap();
                            guard.as_ref().is_some_and(|m| recording_live() && Arc::ptr_eq(m.get_state(), &session) && !m.has_working_streams())
                        };
                        linux_audio_loss_expired(&mut audio_loss_since, all_ended, tokio::time::Instant::now());
                        for (index, follow) in [follow_defaults.0, follow_defaults.1].into_iter().enumerate() {
                            if follow {
                                follow_linux_default(&app, &session, index == 0, &mut default_attempts[index]).await;
                            } else {
                                repair_linux_stream(&app, &session, index == 0, &mut default_attempts[index], None).await;
                            }
                        }
                        let all_ended = {
                            let guard = RECORDING_MANAGER.lock().unwrap();
                            guard.as_ref().is_some_and(|m| recording_live() && Arc::ptr_eq(m.get_state(), &session) && !m.has_working_streams())
                        };
                        if linux_audio_loss_expired(&mut audio_loss_since, all_ended, tokio::time::Instant::now())
                            && !MIC_SWAP_IN_PROGRESS.load(Ordering::SeqCst)
                        {
                            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": "Audio capture is unavailable. Stopping and saving this recording."}));
                            let result = stop_recording_for_session(app.clone(), RecordingArgs { save_path: String::new() }, Some(&session)).await;
                            let result = result.and_then(|outcome| {
                                if outcome == StopOutcome::Stopped { app.emit("recording-stop-complete", true).map_err(|e| e.to_string()) } else { Ok(()) }
                            });
                            if let Err(e) = result {
                                error!("Automatic recording shutdown failed: {}", e);
                                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": format!("Could not finish saving the recording: {}", e)}));
                            }
                            break;
                        }
                    }
                    continue;
                }
            };
            // Skip if recording has stopped
            if !recording_live() {
                info!("[DEVICE_EVENTS] Recording stopped — ignoring event: {:?}", event);
                continue;
            }

            match event {
                DeviceEvent::DeviceDisconnected { ref device_name, ref device_type } => {
                    info!("[DEVICE_EVENTS] Device disconnected: '{}' ({:?})", device_name, device_type);
                    // The only automatic mid-recording mic change allowed:
                    // when the active microphone dies, fall back to the
                    // system default input. Triggered after the device
                    // monitor's polling threshold fires.
                    #[cfg(target_os = "linux")]
                    {
                        let microphone = matches!(device_type, DeviceMonitorType::Microphone);
                        let index = if microphone { 0 } else { 1 };
                        repair_linux_stream(&app, &session, microphone, &mut default_attempts[index], Some(device_name)).await;
                    }
                    #[cfg(not(target_os = "linux"))]
                    if matches!(device_type, DeviceMonitorType::Microphone) {
                        let name = device_name.clone();
                        let app_clone = app.clone();
                        let session = session.clone();
                        tokio::spawn(async move {
                            trigger_mic_fallback_to_default(app_clone, name, session).await;
                        });
                    }
                }
                DeviceEvent::DeviceReconnected { ref device_name, ref device_type } => {
                    // Per product decision: once we have fallen back to the
                    // built-in mic we stay there for the rest of the meeting.
                    // This is intentional — just log and do nothing.
                    info!("[DEVICE_EVENTS] Device reconnected: '{}' ({:?}) — staying on current mic (fallback is sticky)", device_name, device_type);
                }
                DeviceEvent::DeviceListChanged => {
                    debug!("[DEVICE_EVENTS] Device list changed");
                }
            }
        }
        info!("[DEVICE_EVENTS] Background event processor stopped (channel closed)");
    });
}

#[cfg(target_os = "linux")]
fn linux_audio_loss_expired(
    since: &mut Option<tokio::time::Instant>,
    all_ended: bool,
    now: tokio::time::Instant,
) -> bool {
    if !all_ended {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= std::time::Duration::from_secs(10)
}

#[cfg(target_os = "linux")]
async fn swap_linux_stream<R: Runtime>(
    app: &AppHandle<R>,
    session: &Arc<super::RecordingState>,
    device: Arc<AudioDevice>,
    microphone: bool,
    follow_default: bool,
) -> Result<(), String> {
    if !session_live(session) { return Err("Recording stopped".into()); }
    let role = if microphone { super::recording_state::DeviceType::Microphone } else { super::recording_state::DeviceType::System };
    let stream = super::stream::AudioStream::prepare_linux(device.clone(), session.clone(), role).await.map_err(|e| e.to_string())?;
    if follow_default {
        let latest = linux_default_device(microphone).await;
        if latest.map_or(true, |d| d.name != device.name) {
            let _ = stream.stop().await;
            return Err("The default audio device changed during preparation".into());
        }
    }
    if !session_live(session) || stream.has_ended() {
        let _ = stream.stop().await;
        return Err("Audio replacement is no longer available".into());
    }
    loop {
        let finished = {
            let guard = RECORDING_MANAGER.lock().unwrap();
            match guard.as_ref() {
                Some(manager) if recording_live() && Arc::ptr_eq(manager.get_state(), session) => Some(manager.finish_role(microphone)),
                _ => None,
            }
        };
        match finished {
            Some(true) => break,
            Some(false) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            None => { let _ = stream.stop().await; return Err("Recording stopped".into()); }
        }
    }
    if stream.has_ended() { let _ = stream.stop().await; return Err("Audio replacement ended during preparation".into()); }
    // Retirement commits this successor; follow any newer default on the next cycle.
    let mut prepared = Some(stream);
    let old = {
        let mut guard = RECORDING_MANAGER.lock().unwrap();
        match guard.as_mut() {
            Some(manager) if recording_live() && Arc::ptr_eq(manager.get_state(), session) => {
                let old = if microphone { manager.take_mic_stream_for_swap() } else { manager.take_system_stream_for_swap() };
                prepared.as_ref().unwrap().set_delivery(true);
                if microphone { manager.set_mic_stream_after_swap(prepared.take().unwrap(), device.clone(), None); }
                else { manager.set_system_stream_after_swap(prepared.take().unwrap(), device.clone()); }
                old
            }
            _ => None,
        }
    };
    if let Some(stream) = prepared { let _ = stream.stop().await; return Err("Recording stopped".into()); }
    if let Some(old) = old {
        if let Err(e) = old.stop().await {
            if session_live(session) {
                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
                    "message": format!("Some audio from the previous device could not be preserved: {}", e)}));
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn follow_linux_default<R: Runtime>(app: &AppHandle<R>, session: &Arc<super::RecordingState>, microphone: bool, attempts: &mut (String, u8)) {
    if !session_live(session) { return; }
    let target = linux_default_device(microphone).await;
    if !session_live(session) { return; }
    let Ok(target) = target else { return; };
    let active = if microphone { session.get_microphone_device() } else { session.get_system_device() };
    let working = {
        let guard = RECORDING_MANAGER.lock().unwrap();
        guard.as_ref().is_some_and(|m| Arc::ptr_eq(m.get_state(), session) && m.has_working_stream(microphone))
    };
    if working && active.as_ref().is_some_and(|d| d.name == target.name) {
        *attempts = (String::new(), 0);
        return;
    }
    if attempts.0 != target.name { *attempts = (target.name.clone(), 0); }
    if working && attempts.1 >= 3 { return; }
    attempts.1 = attempts.1.saturating_add(1);
    let device = Arc::new(target);
    match swap_linux_stream(app, session, device.clone(), microphone, true).await {
        Ok(()) => {
            *attempts = (String::new(), 0);
            if session_live(session) {
                let role = if microphone { "Microphone" } else { "System audio" };
                let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false, "message": format!("{} switched to {} to follow your system default.", role, super::devices::device_label(&device.name))}));
            }
        }
        Err(e) if attempts.1 == 1 && session_live(session) => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true, "message": format!("Could not follow the default audio device: {}", e)}));
        }
        Err(_) => {}
    }
}

#[cfg(target_os = "linux")]
fn linux_mic_uses_legacy_recovery(kind: Option<LinuxStreamKind>, failed_attempts: u32) -> bool {
    kind == Some(LinuxStreamKind::Cpal) || (kind.is_none() && failed_attempts > 0)
}

#[cfg(target_os = "linux")]
async fn attempt_linux_recovery<
    F: std::future::Future<Output = Result<(), String>>,
    I: std::future::Future<Output = Result<bool, String>>,
    D: std::future::Future<Output = Result<AudioDevice, String>>,
>(
    working: bool,
    recheck_availability: bool,
    active: Arc<AudioDevice>,
    attempts: &mut (String, u8),
    inspect: impl FnOnce(&AudioDevice) -> I,
    default_device: impl FnOnce() -> D,
    replace: impl FnOnce(Arc<AudioDevice>) -> F,
) -> Result<Option<Arc<AudioDevice>>, String> {
    // A live native worker can outlast its unavailable microphone port.
    if working && !recheck_availability { return Ok(None); }
    let present = match inspect(&active).await {
        Ok(present) => present,
        Err(e) => {
            warn!("Could not inspect native audio devices for recovery: {}", e);
            return Ok(None);
        }
    };
    if working && present { return Ok(None); }
    let target = if present {
        Ok(active.clone())
    } else {
        default_device().await.and_then(|device| {
            if device.name == active.name { Err("No replacement default audio device is available".into()) }
            else { Ok(Arc::new(device)) }
        })
    };
    let key = target.as_ref().map_or(active.name.as_str(), |device| device.name.as_str());
    if attempts.0 != key { *attempts = (key.to_string(), 0); }
    // Failed native capture stays retryable; this counter only throttles notices.
    attempts.1 = attempts.1.saturating_add(1);
    let device = target?;
    replace(device.clone()).await?;
    *attempts = (String::new(), 0);
    Ok(Some(device))
}

#[cfg(target_os = "linux")]
async fn repair_linux_stream<R: Runtime>(
    app: &AppHandle<R>,
    session: &Arc<super::RecordingState>,
    microphone: bool,
    attempts: &mut (String, u8),
    expected_device: Option<&str>,
) {
    let (device, kind, working) = {
        let guard = RECORDING_MANAGER.lock().unwrap();
        let Some(manager) = guard.as_ref() else { return; };
        if !recording_live() || !Arc::ptr_eq(manager.get_state(), session) { return; }
        let active = if microphone { session.get_microphone_device() } else { session.get_system_device() };
        let Some(device) = active else { return; };
        if expected_device.is_some_and(|expected| expected != device.name) { return; }
        (device, manager.linux_stream_kind(microphone), manager.has_working_stream(microphone))
    };
    if microphone && linux_mic_uses_legacy_recovery(kind, MIC_FALLBACK_FAILED_ATTEMPTS.load(Ordering::SeqCst)) {
        // Keep the existing CPAL event/retry policy, including empty slots after a failed swap.
        if expected_device.is_some() || (!working && linux_device_query(super::capture::list_pulse_sources).await
            .is_ok_and(|sources| !sources.iter().any(|source| source.source_name == device.name)))
        {
            trigger_mic_fallback_to_default(app.clone(), device.name.clone(), session.clone()).await;
        }
        return;
    }
    if kind != Some(LinuxStreamKind::Pulse) { return; }
    let previous_name = device.name.clone();
    let result = attempt_linux_recovery(working, microphone && expected_device.is_some(), device, attempts,
        |device| {
            let name = device.name.clone();
            async move {
                linux_device_query(move || {
                    if microphone {
                        super::capture::list_pulse_sources().map(|sources| sources.iter().any(|s| s.source_name == name))
                    } else {
                        super::capture::list_pulse_sinks().map(|sinks| sinks.iter().any(|s| s.name == name))
                    }
                }).await.map_err(|e| e.to_string())
            }
        },
        || async { linux_default_device(microphone).await.map_err(|e| e.to_string()) },
        |device| async move { swap_linux_stream(app, session, device, microphone, false).await },
    ).await;
    if !session_live(session) { return; }
    let role = if microphone { "Microphone" } else { "System audio" };
    match result {
        Ok(Some(device)) if device.name != previous_name => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": false,
                "message": format!("{} switched to {} for this meeting.", role, super::devices::device_label(&device.name))}));
        }
        Err(e) if attempts.1 == 1 => {
            let _ = app.emit("linux-audio-notice", serde_json::json!({"error": true,
                "message": format!("{} is unavailable: {}", role, e)}));
        }
        _ => {}
    }
}

/// Disconnect fallback: swap the active mic to the system default input
/// device. Triggered from the background device event processor after the
/// device monitor's polling threshold (3 × 2s) fires `DeviceDisconnected`
/// for the active microphone.
///
/// `disconnected_name` is the device that just died. We keep it to detect
/// the edge case where macOS hasn't yet updated the system default input
/// away from the dead device — we wait and retry in that case rather than
/// swapping back to the same broken device.
///
/// This function takes the MIC_SWAP_IN_PROGRESS guard itself; the caller
/// must NOT already hold it. If a swap is somehow already running this
/// returns immediately.
async fn trigger_mic_fallback_to_default<R: Runtime>(
    app: AppHandle<R>,
    disconnected_name: String,
    session: Arc<super::RecordingState>,
) {
    if !session_live(&session) {
        info!(
            "[MIC_FALLBACK] Not recording — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    }

    #[cfg(target_os = "linux")]
    if session.get_microphone_device().as_ref().map(|d| d.name.as_str()) != Some(disconnected_name.as_str()) {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let working = {
            let guard = RECORDING_MANAGER.lock().unwrap();
            guard.as_ref().is_some_and(|m| Arc::ptr_eq(m.get_state(), &session) && m.has_working_stream(true))
        };
        // Preserve the legacy CPAL inventory check on Linux.
        if working {
            match linux_device_query(super::capture::list_pulse_sources).await {
                Ok(sources) if sources.iter().any(|s| s.source_name == disconnected_name) => return,
                Err(e) if e.is::<PulseListError>() => return,
                _ => {}
            }
        }
        if !session_live(&session) || session.get_microphone_device().as_ref().map(|d| d.name.as_str()) != Some(disconnected_name.as_str()) {
            return;
        }
    }

    if MIC_FALLBACK_FAILED_ATTEMPTS.load(Ordering::SeqCst) >= MAX_MIC_FALLBACK_ATTEMPTS {
        warn!(
            "[MIC_FALLBACK] {} failed attempts reached — giving up on '{}' (terminal event already announced)",
            MAX_MIC_FALLBACK_ATTEMPTS, disconnected_name
        );
        return;
    }

    if MIC_SWAP_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        info!(
            "[MIC_FALLBACK] Swap already in progress — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    }

    // Guard that clears MIC_SWAP_IN_PROGRESS on any return path below so a
    // panic or early return can't leave the flag stuck.
    struct SwapGuard;
    impl Drop for SwapGuard {
        fn drop(&mut self) {
            MIC_SWAP_IN_PROGRESS.store(false, Ordering::SeqCst);
        }
    }
    let _guard = SwapGuard;

    info!(
        "[MIC_FALLBACK] Starting fallback from disconnected device '{}'",
        disconnected_name
    );

    // Let macOS finish swapping the system default input away from the dead
    // device. 150ms is enough in practice for the built-in mic to become the
    // default when an explicitly-selected BT device disconnects.
    tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;

    // A Stop-A/Start-B during the sleep swapped our session out. Bail silently —
    // emitting or spending the recovery budget here would fire against B with
    // A's device. Covers the default_input_device() error branch below.
    if !session_live(&session) {
        info!("[MIC_FALLBACK] Session no longer live after wait — aborting fallback for '{}'", disconnected_name);
        return;
    }

    // Query the current system default input. If it still reports the
    // disconnected device, back off once more and re-query — this handles
    // the edge case where the OS hasn't propagated the change yet.
    #[cfg(target_os = "linux")]
    let fallback = linux_default_device(true).await;
    #[cfg(not(target_os = "linux"))]
    let fallback = default_input_device();
    #[cfg(target_os = "linux")]
    if !session_live(&session) { return; }
    let fallback_name = match fallback {
        Ok(dev) => dev.name,
        Err(e) => {
            error!("[MIC_FALLBACK] Failed to query default input device: {}", e);
            let _ = app.emit(
                "mic-swap-failed",
                serde_json::json!({
                    "error": format!("Failed to query default input: {}", e),
                    "device_name": disconnected_name,
                    "device_label": super::devices::device_label(&disconnected_name),
                }),
            );
            let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
            if n == MAX_MIC_FALLBACK_ATTEMPTS {
                let _ = app.emit(
                    "mic-recovery-exhausted",
                    serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                );
            }
            return;
        }
    };

    let fallback_name = if fallback_name == disconnected_name {
        warn!(
            "[MIC_FALLBACK] Default input still reports disconnected device '{}' — retrying after 300ms",
            disconnected_name
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
        if !session_live(&session) {
            info!("[MIC_FALLBACK] Session no longer live after retry wait — aborting fallback for '{}'", disconnected_name);
            return;
        }
        #[cfg(target_os = "linux")]
        let fallback = linux_default_device(true).await;
        #[cfg(not(target_os = "linux"))]
        let fallback = default_input_device();
        #[cfg(target_os = "linux")]
        if !session_live(&session) { return; }
        match fallback {
            Ok(dev) if dev.name != disconnected_name => dev.name,
            Ok(dev) => {
                error!(
                    "[MIC_FALLBACK] Default input still '{}' after retry — aborting fallback",
                    dev.name
                );
                let _ = app.emit(
                    "mic-swap-failed",
                    serde_json::json!({
                        "error": "System default input still reports disconnected device after retry",
                        "device_name": disconnected_name,
                        "device_label": super::devices::device_label(&disconnected_name),
                    }),
                );
                let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                if n == MAX_MIC_FALLBACK_ATTEMPTS {
                    let _ = app.emit(
                        "mic-recovery-exhausted",
                        serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                    );
                }
                return;
            }
            Err(e) => {
                error!("[MIC_FALLBACK] Failed to re-query default input device: {}", e);
                let _ = app.emit(
                    "mic-swap-failed",
                    serde_json::json!({
                        "error": format!("Failed to re-query default input: {}", e),
                        "device_name": disconnected_name,
                        "device_label": super::devices::device_label(&disconnected_name),
                    }),
                );
                let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                if n == MAX_MIC_FALLBACK_ATTEMPTS {
                    let _ = app.emit(
                        "mic-recovery-exhausted",
                        serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                    );
                }
                return;
            }
        }
    } else {
        fallback_name
    };

    info!(
        "[MIC_FALLBACK] Falling back '{}' → '{}'",
        disconnected_name, fallback_name
    );

    // macOS Core Audio pre-wake for the hot-swap path — before we call the
    // rebuild path (which internally calls `AudioDeviceStart` on the new
    // mic), play 150ms of digital silence through the current system
    // output device to force the Core Audio hardware unit out of its idle
    // power state. Without this, `AudioDeviceStart` can return `noErr` but
    // the IO proc will not fire for 10-30 seconds until some other audio
    // nudges the hardware awake — the "backend idle until you play YouTube"
    // symptom from earlier testing.
    //
    // `wake_audio_connection_for_swap` has a built-in fallback: if the
    // current system device name doesn't enumerate (e.g. the BT output just
    // disappeared), it plays through `default_output_device()` instead,
    // which on macOS will now be the built-in speakers — exactly the
    // hardware unit we want to wake for the fallback mic.
    //
    // Non-fatal: on error we log and proceed to the swap anyway. A failed
    // wake is strictly better than no wake.
    #[cfg(target_os = "macos")]
    {
        // Read from the captured session directly (no manager lock) — this
        // stays correct even if the global manager has since been swapped by
        // a Stop/Start of a different session.
        let sys_device_name = session.get_system_device().map(|d| d.name.clone());
        if let Some(name) = sys_device_name {
            match super::recording_manager::wake_audio_connection_for_swap(&name).await {
                Ok(()) => info!("[MIC_FALLBACK] Pre-swap audio wake completed"),
                Err(e) => warn!(
                    "[MIC_FALLBACK] Pre-swap audio wake failed: {} — proceeding anyway",
                    e
                ),
            }
        } else {
            log::debug!("[MIC_FALLBACK] No system device recorded — skipping pre-swap wake");
        }
    }

    // Stop may have started during the sleeps above — bail before touching
    // the (possibly already taken) manager.
    if !session_live(&session) {
        info!("[MIC_FALLBACK] Recording stopping — aborting fallback for '{}'", disconnected_name);
        return;
    }

    // perform_mic_hot_swap_task performs its own retry-once logic on failure
    // and emits the mic-device-switched / mic-swap-failed events, so we can
    // just delegate here. It does NOT touch MIC_SWAP_IN_PROGRESS internally.
    match perform_mic_hot_swap_task(fallback_name.clone(), &disconnected_name, &session, app.clone()).await {
        Ok(false) => {},
        Ok(true) => {
            info!(
                "[MIC_FALLBACK] Fallback complete: now recording via '{}'",
                fallback_name
            );
            MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst);
        }
        Err(e) => {
            error!("[MIC_FALLBACK] Fallback swap failed: {}", e);
            if !session_live(&session) {
                return;
            }
            let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
            if n == MAX_MIC_FALLBACK_ATTEMPTS {
                let _ = app.emit(
                    "mic-recovery-exhausted",
                    serde_json::json!({ "device_name": disconnected_name, "device_label": super::devices::device_label(&disconnected_name) }),
                );
            }
        }
    }
}

/// What the meeting page needs from a saved recording's `metadata.json` to decide on the
/// after-stop pipeline (what live transcription left untranscribed).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RecordingMetadataInfo {
    pub untranscribed_ranges: Vec<(f64, f64)>,
    pub live_engine_changes: Vec<super::transcription::live_slot::LiveEngineChange>,
}

/// Read the live-coverage fields of `<folder>/metadata.json`. A missing, unreadable or older
/// file yields empty lists (nothing known to be missing), never an error.
pub fn read_recording_metadata(folder: &std::path::Path) -> RecordingMetadataInfo {
    let value = std::fs::read_to_string(folder.join("metadata.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let Some(value) = value else {
        return RecordingMetadataInfo::default();
    };
    RecordingMetadataInfo {
        // A re-transcription covers the whole recording, whatever live missed.
        untranscribed_ranges: if value.get("retranscribed_at").is_some_and(|v| !v.is_null()) {
            Vec::new()
        } else {
            value
                .get("untranscribed_ranges")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default()
        },
        live_engine_changes: value
            .get("live_engine_changes")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
    }
}

#[tauri::command]
pub async fn get_recording_metadata(folder_path: String) -> Result<RecordingMetadataInfo, String> {
    Ok(read_recording_metadata(std::path::Path::new(&folder_path)))
}

#[cfg(test)]
mod live_start_retranscription_tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<(String, serde_json::Value)>>>);
    impl transcription::worker::EventSink for Sink {
        fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
            self.0.lock().unwrap().push((event.to_string(), payload));
            true
        }
    }

    fn whisper(model: &str) -> EngineSelection {
        EngineSelection {
            provider: "localWhisper".into(),
            model: model.into(),
            language: transcription::engine_selection::TranscriptLanguage::Ar,
        }
    }

    #[test]
    fn the_real_conflict_rule_turns_live_off_only_for_another_model() {
        let batch = whisper("large-v3-turbo");
        let sink = Sink::default();
        let other = super::super::retranscription::live_engine_against(Some(&batch), &whisper("small"));
        assert!(!live_allowed_alongside_retranscription(&sink, other));
        let same = super::super::retranscription::live_engine_against(Some(&batch), &batch);
        assert!(live_allowed_alongside_retranscription(&sink, same));
        let none = super::super::retranscription::live_engine_against(None, &whisper("small"));
        assert!(live_allowed_alongside_retranscription(&sink, none));
        assert_eq!(sink.0.lock().unwrap().len(), 1, "one warning, for the conflicting model only");
    }

    #[test]
    fn no_conflict_loads_the_live_engine_silently() {
        let sink = Sink::default();
        assert_eq!(live_allowed_alongside_retranscription(&sink, Ok(())), true);
        assert!(sink.0.lock().unwrap().is_empty());
    }

    /// Manual and Meet starts both go through init_live_engine_for_start:
    /// the recording must start (live off), never be refused.
    #[test]
    fn a_conflicting_retranscription_starts_with_live_off_and_warns() {
        let sink = Sink::default();
        assert!(!live_allowed_alongside_retranscription(&sink, Err("busy".into())));
        let seen = sink.0.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "transcription-warning");
        assert_eq!(seen[0].1["kind"], "live_unavailable");
        assert_eq!(
            seen[0].1["message"],
            "Live transcript is off while another meeting is being transcribed with a different model."
        );
    }
}

#[cfg(test)]
mod recording_metadata_tests {
    use super::*;

    #[test]
    fn missing_or_broken_metadata_means_nothing_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_recording_metadata(dir.path()), RecordingMetadataInfo::default());
        std::fs::write(dir.path().join("metadata.json"), "not json").unwrap();
        assert_eq!(read_recording_metadata(dir.path()), RecordingMetadataInfo::default());
    }

    #[test]
    fn older_metadata_without_the_new_fields_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("metadata.json"), r#"{"meeting_id":"m"}"#).unwrap();
        assert_eq!(read_recording_metadata(dir.path()), RecordingMetadataInfo::default());
    }

    #[test]
    fn a_retranscribed_meeting_has_no_gaps_left() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("metadata.json"),
            r#"{"untranscribed_ranges":[[0.0,12.5]],"retranscribed_at":"2026-11-15T10:00:00Z"}"#,
        )
        .unwrap();
        assert!(read_recording_metadata(dir.path()).untranscribed_ranges.is_empty());
    }

    #[test]
    fn ranges_and_engine_changes_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("metadata.json"),
            r#"{"untranscribed_ranges":[[0.0,12.5],[30.0,45.0]],
                "live_engine_changes":[{"audio_time":0.0,"selection":null}]}"#,
        )
        .unwrap();
        let info = read_recording_metadata(dir.path());
        assert_eq!(info.untranscribed_ranges, vec![(0.0, 12.5), (30.0, 45.0)]);
        assert_eq!(info.live_engine_changes.len(), 1);
        assert!(info.live_engine_changes[0].selection.is_none());
    }
}

#[cfg(test)]
mod device_resolution_tests {
    use super::*;
    use crate::audio::AudioDevice;
    use anyhow::anyhow;

    fn input(name: &str) -> AudioDevice {
        AudioDevice::new(name.to_string(), DeviceType::Input)
    }

    fn output(name: &str) -> AudioDevice {
        AudioDevice::new(name.to_string(), DeviceType::Output)
    }

    const IDS: [&str; 4] = [
        "alsa_input.usb-1.analog-stereo",
        "Microphone (Realtek High Definition Audio)",
        "MacBook Pro Microphone",
        "Speakers (USB Audio)",
    ];

    #[test]
    fn selected_available_mic_wins_over_the_default() {
        for id in IDS {
            let choice = choose_microphone(
                Some(id),
                |d| d.name == id,
                || Ok(input("some.other.default")),
            );
            match choice {
                MicChoice::Requested(d) => {
                    assert_eq!(d.name, id);
                    assert_eq!(d.device_type, DeviceType::Input);
                }
                _ => panic!("'{id}' should resolve to itself"),
            }
        }
    }

    #[test]
    fn missing_selected_mic_falls_back_to_the_default() {
        let choice = choose_microphone(Some("gone"), |_| false, || Ok(input("def")));
        match choice {
            MicChoice::Default(d) => assert_eq!(d.name, "def"),
            _ => panic!("expected default fallback"),
        }
    }

    #[test]
    fn no_request_follows_the_default_without_enumerating() {
        let choice = choose_microphone(
            None,
            |_| panic!("must not enumerate"),
            || Ok(input("def")),
        );
        assert!(matches!(choice, MicChoice::Default(d) if d.name == "def"));
    }

    #[test]
    fn unavailable_default_is_reported_as_unavailable_not_replaced() {
        let choice = choose_microphone(None, |_| true, || Err(anyhow!("excluded")));
        assert!(matches!(choice, MicChoice::Unavailable(_)));
    }

    #[test]
    fn selected_system_output_wins_over_the_default() {
        for id in IDS {
            let device = choose_system(Some(id), || Ok(output("some.other.default")))
                .expect("a requested output resolves");
            assert_eq!(device.name, id);
            assert_eq!(device.device_type, DeviceType::Output);
        }
    }

    #[test]
    fn no_request_follows_the_default_output() {
        let device = choose_system(None, || Ok(output("def"))).expect("default output");
        assert_eq!(device.name, "def");
        assert!(choose_system(None, || Err(anyhow!("none"))).is_none());
    }

    #[test]
    fn empty_requested_id_follows_the_default() {
        let device = choose_system(Some("  "), || Ok(output("def"))).expect("default output");
        assert_eq!(device.name, "def");
    }
}

#[cfg(test)]
mod stop_admission_tests {
    use super::*;

    #[test]
    fn only_one_stop_takes_the_manager_and_loser_keeps_owner_flag() {
        let stopping = AtomicBool::new(false);
        let mut manager = Some(42);
        let (value, owner) = take_for_stop(&mut manager, &stopping, true, |_| true).unwrap().unwrap();
        assert_eq!(value, 42);
        assert!(matches!(take_for_stop(&mut manager, &stopping, true, |_| true).unwrap(), Err(StopOutcome::AlreadyStopping)));
        assert!(stopping.load(Ordering::SeqCst));
        drop(owner);
        assert!(!stopping.load(Ordering::SeqCst));
    }

    #[test]
    fn racing_stops_have_one_owner_until_both_attempt_admission() {
        let stopping = AtomicBool::new(false);
        let manager = Mutex::new(Some(42));
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2).map(|_| scope.spawn(|| {
                barrier.wait();
                let result = take_for_stop(&mut manager.lock().unwrap(), &stopping, true, |_| true).unwrap();
                barrier.wait();
                match result {
                    Ok((42, _guard)) => true,
                    Err(StopOutcome::AlreadyStopping) => false,
                    other => panic!("Unexpected admission: {:?}", other),
                }
            })).collect();
            let owners = handles.into_iter().map(|h| h.join().unwrap()).filter(|owned| *owned).count();
            assert_eq!(owners, 1);
        });
        assert!(!stopping.load(Ordering::SeqCst));
        assert!(manager.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn aborting_owner_releases_the_stop_claim() {
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_stopping = stopping.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut manager = Some(42);
            let (_manager, _guard) = take_for_stop(&mut manager, &worker_stopping, true, |_| true).unwrap().unwrap();
            ready_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        ready_rx.await.unwrap();
        assert!(stopping.load(Ordering::SeqCst));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!stopping.load(Ordering::SeqCst));
    }

    #[test]
    fn only_finished_translations_are_persisted() {
        let ok = r#"{"sequence_id":4,"text":" مرحبا ","status":"ok","provider":"claude"}"#;
        assert_eq!(parse_translation_update(ok), Some((4, "مرحبا".to_string(), Some("claude".to_string()))));
        for payload in [
            r#"{"sequence_id":4,"text":null,"status":"pending","provider":"claude"}"#,
            r#"{"sequence_id":4,"text":null,"status":"failed","provider":"claude"}"#,
            r#"{"sequence_id":4,"text":"  ","status":"ok","provider":"claude"}"#,
            "not json",
        ] {
            assert_eq!(parse_translation_update(payload), None, "{payload}");
        }
    }

    #[test]
    fn stop_outcomes_match_the_ipc_contract() {
        for (outcome, wire) in [
            (StopOutcome::Stopped, "stopped"),
            (StopOutcome::AlreadyStopping, "already_stopping"),
            (StopOutcome::NotActive, "not_active"),
        ] {
            assert_eq!(serde_json::to_value(outcome).unwrap(), wire);
        }
    }

    #[test]
    fn stale_and_idle_stops_leave_resources_untouched() {
        let stopping = AtomicBool::new(false);
        let mut manager = Some(42);
        assert!(matches!(take_for_stop(&mut manager, &stopping, true, |_| false).unwrap(), Err(StopOutcome::NotActive)));
        assert_eq!(manager, Some(42));
        assert!(!stopping.load(Ordering::SeqCst));
        assert!(matches!(take_for_stop(&mut manager, &stopping, false, |_| true).unwrap(), Err(StopOutcome::NotActive)));
        assert_eq!(manager, Some(42));
    }

    #[test]
    fn missing_active_manager_is_an_error_and_releases_claim() {
        let stopping = AtomicBool::new(false);
        let mut manager: Option<i32> = None;
        assert!(take_for_stop(&mut manager, &stopping, true, |_| true).is_err());
        assert!(!stopping.load(Ordering::SeqCst));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_audio_loss_tests {
    use super::linux_audio_loss_expired;
    use tokio::time::{Duration, Instant};

    #[test]
    fn total_loss_gets_ten_seconds_and_any_healthy_role_resets_it() {
        let start = Instant::now();
        let mut since = None;
        assert!(!linux_audio_loss_expired(&mut since, true, start));
        assert!(!linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(9)));
        assert!(linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(10)));
        assert!(!linux_audio_loss_expired(&mut since, false, start + Duration::from_secs(11)));
        assert_eq!(since, None);
        assert!(!linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(12)));
        assert!(!linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(21)));
        assert!(linux_audio_loss_expired(&mut since, true, start + Duration::from_secs(22)));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_recovery_tests {
    use super::*;
    use std::future::ready;
    use super::super::stream::linux_clock_tests::test_stream;

    fn input(name: &str) -> Arc<AudioDevice> {
        Arc::new(AudioDevice::new(name.into(), DeviceType::Input))
    }

    #[tokio::test]
    async fn live_native_source_missing_after_disconnect_uses_default() {
        let mut attempts = (String::new(), 0);
        let replaced = std::cell::Cell::new(false);
        let result = attempt_linux_recovery(true, true, input("missing"), &mut attempts,
            |device| { assert_eq!(device.name, "missing"); ready(Ok(false)) },
            || ready(Ok(AudioDevice::new("replacement".into(), DeviceType::Input))),
            |device| {
                assert_eq!(device.name, "replacement");
                replaced.set(true);
                ready(Ok(()))
            },
        ).await.unwrap();
        assert_eq!(result.expect("a live worker cannot establish source availability").name, "replacement");
        assert!(replaced.get());
        assert_eq!(attempts, (String::new(), 0));
    }

    #[tokio::test]
    async fn live_native_source_reappeared_after_disconnect_is_not_reopened() {
        let mut attempts = ("previous".into(), 2);
        let inspected = std::cell::Cell::new(false);
        let result = attempt_linux_recovery(true, true, input("active"), &mut attempts,
            |_| { inspected.set(true); ready(Ok(true)) },
            || -> std::future::Ready<Result<AudioDevice, String>> { panic!("a present source must remain pinned") },
            |_| -> std::future::Ready<Result<(), String>> { panic!("a live present source must not restart") },
        ).await.unwrap();
        assert!(inspected.get());
        assert!(result.is_none());
        assert_eq!(attempts, ("previous".into(), 2));
    }

    #[tokio::test]
    async fn healthy_native_capture_does_not_inspect_or_replace() {
        let mut attempts = (String::new(), 0);
        let result = attempt_linux_recovery(true, false, input("active"), &mut attempts,
            |_| -> std::future::Ready<Result<bool, String>> { panic!("healthy capture must not enumerate") },
            || -> std::future::Ready<Result<AudioDevice, String>> { panic!("healthy capture must not query the default") },
            |_| std::future::ready(Err("healthy capture must not be replaced".into())),
        ).await.unwrap();
        assert!(result.is_none());
        assert_eq!(attempts, (String::new(), 0));
    }

    #[tokio::test]
    async fn unknown_inventory_does_not_select_a_default_or_replace() {
        for working in [false, true] {
            let mut attempts = ("previous".into(), 2);
            let inspected = std::cell::Cell::new(false);
            let result = attempt_linux_recovery(working, true, input("active"), &mut attempts,
                |_| { inspected.set(true); ready(Err("enumeration unavailable".into())) },
                || -> std::future::Ready<Result<AudioDevice, String>> { panic!("unknown inventory is not confirmed absence") },
                |_| -> std::future::Ready<Result<(), String>> { panic!("unknown inventory must not replace capture") },
            ).await.unwrap();
            assert!(inspected.get());
            assert!(result.is_none());
            assert_eq!(attempts, ("previous".into(), 2));
        }
    }

    #[tokio::test]
    async fn native_recovery_attempts_a_fourth_replacement_and_resets_on_success() {
        for working in [false, true] {
            let replacements = std::cell::Cell::new(0);
            let mut attempts = (String::new(), 0);
            for attempt in 1..=4 {
                let result = attempt_linux_recovery(working, true, input("missing"), &mut attempts,
                    |_| ready(Ok(false)),
                    || ready(Ok(AudioDevice::new("replacement".into(), DeviceType::Input))),
                    |device| {
                        assert_eq!(device.name, "replacement");
                        replacements.set(replacements.get() + 1);
                        std::future::ready(if attempt < 4 { Err("not ready".into()) } else { Ok(()) })
                    },
                ).await;
                assert_eq!(replacements.get(), attempt);
                if attempt < 4 {
                    assert!(result.is_err());
                    assert_eq!(attempts, ("replacement".into(), attempt));
                } else {
                    assert_eq!(result.unwrap().unwrap().name, "replacement");
                    assert_eq!(attempts, (String::new(), 0));
                }
            }
        }
    }

    #[tokio::test]
    async fn present_native_device_is_reopened_without_querying_the_default() {
        let mut attempts = ("active".into(), 3);
        let result = attempt_linux_recovery(false, false, input("active"), &mut attempts,
            |device| { assert_eq!(device.name, "active"); ready(Ok(true)) },
            || -> std::future::Ready<Result<AudioDevice, String>> { panic!("explicit present device must remain pinned") },
            |device| {
                assert_eq!(device.name, "active");
                std::future::ready(Ok(()))
            },
        ).await.unwrap().unwrap();
        assert_eq!(result.name, "active");
        assert_eq!(attempts, (String::new(), 0));
    }

    #[tokio::test]
    async fn unresolved_default_is_retryable_without_replacing_capture() {
        for working in [false, true] {
            let mut attempts = (String::new(), 0);
            for default in [Err("no default".into()), Ok((*input("missing")).clone())] {
                assert!(attempt_linux_recovery(working, true, input("missing"), &mut attempts,
                    |_| ready(Ok(false)), || ready(default),
                    |_| -> std::future::Ready<Result<(), String>> { panic!("an unresolved default must not replace capture") },
                ).await.is_err());
            }
            assert_eq!(attempts, ("missing".into(), 2));
        }
    }

    #[test]
    fn backend_routing_preserves_empty_slot_legacy_retries() {
        use super::super::stream::LinuxStreamKind;
        for failures in [0, 1, MAX_MIC_FALLBACK_ATTEMPTS] {
            assert!(!linux_mic_uses_legacy_recovery(Some(LinuxStreamKind::Pulse), failures));
            assert!(linux_mic_uses_legacy_recovery(Some(LinuxStreamKind::Cpal), failures));
            assert_eq!(linux_mic_uses_legacy_recovery(None, failures), failures > 0);
        }
    }

    #[tokio::test]
    async fn stale_disconnect_cannot_take_a_replacement_microphone() {
        struct Reset {
            manager: Option<RecordingManager>,
            worker: tokio::task::AbortHandle,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                *RECORDING_MANAGER.lock().unwrap() = self.manager.take();
                self.worker.abort();
            }
        }
        let mut manager = super::super::RecordingManager::new();
        let session = manager.get_state().clone();
        session.start_recording().unwrap();
        let device = Arc::new(AudioDevice::new("replacement".into(), DeviceType::Input));
        let worker = tokio::spawn(std::future::pending());
        let abort = worker.abort_handle();
        let stream = test_stream("replacement", Arc::new(AtomicBool::new(false)), worker);
        manager.set_mic_stream_after_swap(stream, device, None);
        let previous = RECORDING_MANAGER.lock().unwrap().replace(manager);
        let _reset = Reset { manager: previous, worker: abort };
        let result = tokio::time::timeout(std::time::Duration::from_millis(100),
            do_mic_swap("default", "disconnected", &session)).await.unwrap().unwrap();
        assert!(!result);
        let guard = RECORDING_MANAGER.lock().unwrap();
        assert_eq!(guard.as_ref().unwrap().active_stream_count(), 1);
        assert_eq!(session.get_microphone_device().unwrap().name, "replacement");
    }
}
