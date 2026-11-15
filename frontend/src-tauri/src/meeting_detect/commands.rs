//! Tauri commands for Google Meet detection.

use std::sync::Arc;

use super::service::Service;
use super::settings::{load_meet_detect_settings, save_meet_detect_settings, MeetDetectSettings};

#[tauri::command]
pub async fn get_meeting_detection_settings(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<MeetDetectSettings, String> {
    load_meet_detect_settings(state.db_manager.pool()).await
}

#[tauri::command]
pub async fn save_meeting_detection_settings(
    state: tauri::State<'_, crate::state::AppState>,
    settings: MeetDetectSettings,
) -> Result<(), String> {
    save_meet_detect_settings(state.db_manager.pool(), &settings).await
}

/// "Record" on an ask-first prompt.
#[tauri::command]
pub async fn confirm_auto_recording(
    service: tauri::State<'_, Arc<Service>>,
    code: Option<String>,
) -> Result<(), String> {
    service.confirm(code).await
}

/// `target: "prompt"`: "Not now" on an ask-first prompt (never touches a
/// recording). Otherwise (`"recording"`, the default): Cancel on the
/// auto-start toast, which stops and deletes the detector's recording.
#[tauri::command]
pub async fn cancel_auto_recording(
    service: tauri::State<'_, Arc<Service>>,
    target: Option<String>,
) -> Result<(), String> {
    match target.as_deref() {
        Some("prompt") => service.decline_prompt().await,
        _ => service.cancel_recording().await,
    }
}

#[tauri::command]
pub async fn get_screen_recording_permission() -> bool {
    super::screen_recording_permission_async().await
}

#[tauri::command]
pub async fn request_screen_recording_permission() -> bool {
    super::request_screen_recording_permission_async().await;
    super::screen_recording_permission_async().await
}

/// Opens System Settings at Privacy & Security > Screen Recording (macOS only).
#[tauri::command]
pub async fn open_screen_recording_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open System Settings: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}
