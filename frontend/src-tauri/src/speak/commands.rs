// speak/commands.rs
//
// Tauri commands for the speak settings and device list.

use super::devices::{self, SpeakDevices};
use super::settings::{self, SpeakSettings};

#[tauri::command]
pub async fn get_speak_settings(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<SpeakSettings, String> {
    settings::load_speak_settings(state.db_manager.pool()).await
}

#[tauri::command]
pub async fn save_speak_settings(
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
    settings::save_speak_settings(state.db_manager.pool(), &settings).await
}

#[tauri::command]
pub async fn list_speak_devices() -> Result<SpeakDevices, String> {
    tokio::task::spawn_blocking(devices::list).await.map_err(|e| e.to_string())
}

const DEFAULT_TEST_SENTENCE: &str = "Hello, this is a test of my translated voice.";

/// Speak a short sentence with the saved voice on the selected output device (and on the
/// default device when monitor is on), so the user can check voice and routing.
#[tauri::command]
pub async fn test_speak_voice(
    state: tauri::State<'_, crate::state::AppState>,
    text: Option<String>,
) -> Result<(), String> {
    use super::output::{OutputSink, OutputSource};
    use super::{queue, tts};

    let pool = state.db_manager.pool();
    let s = settings::load_speak_settings(pool).await?;
    if s.voice_id.trim().is_empty() {
        return Err("Choose a voice first (voice ID is empty).".to_string());
    }
    let device = s.output_device.clone().filter(|d| !d.trim().is_empty()).ok_or("Choose an output device first.")?;
    let key = tts::load_api_key(pool).await?;
    let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| DEFAULT_TEST_SENTENCE.to_string());

    let monitor = s.monitor;
    let sink = tokio::task::spawn_blocking(move || OutputSink::open(&device, monitor))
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
