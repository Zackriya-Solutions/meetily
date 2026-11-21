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
