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

/// Cancel on the auto-start toast (stops + deletes the recording) or "Not now".
#[tauri::command]
pub async fn cancel_auto_recording(service: tauri::State<'_, Arc<Service>>) -> Result<(), String> {
    service.cancel().await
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
