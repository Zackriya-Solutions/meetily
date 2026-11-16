use super::store::{self, AttachmentItem};
use crate::database::repositories::meeting::MeetingsRepository;
use crate::state::AppState;
use std::path::PathBuf;

async fn meeting_folder(
    state: &tauri::State<'_, AppState>,
    meeting_id: &str,
) -> Result<Option<PathBuf>, String> {
    let meeting = MeetingsRepository::get_meeting_metadata(state.db_manager.pool(), meeting_id)
        .await
        .map_err(|e| format!("Failed to look up meeting: {e}"))?
        .ok_or_else(|| "Meeting not found".to_string())?;
    Ok(meeting
        .folder_path
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from))
}

/// Reads an attachment off the async runtime and returns it as raw binary
/// (an `ArrayBuffer` in the webview, not a JSON number array).
async fn read_raw(folder: PathBuf, id: String) -> Result<tauri::ipc::Response, String> {
    let bytes = tokio::task::spawn_blocking(move || store::read_bytes(&folder, &id))
        .await
        .map_err(|_| "Failed to read the attachment".to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn list_meeting_attachments(
    meeting_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<AttachmentItem>, String> {
    match meeting_folder(&state, &meeting_id).await? {
        Some(folder) => Ok(store::list(&folder)),
        None => Ok(Vec::new()),
    }
}

#[tauri::command]
pub async fn read_meeting_attachment(
    meeting_id: String,
    id: String,
    state: tauri::State<'_, AppState>,
) -> Result<tauri::ipc::Response, String> {
    let folder = meeting_folder(&state, &meeting_id)
        .await?
        .ok_or_else(|| "This meeting has no saved folder".to_string())?;
    read_raw(folder, id).await
}

#[tauri::command]
pub async fn delete_meeting_attachment(
    meeting_id: String,
    id: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let folder = meeting_folder(&state, &meeting_id)
        .await?
        .ok_or_else(|| "This meeting has no saved folder".to_string())?;
    store::remove(&folder, &id)
}

/// Bytes of an attachment of the recording in progress (the meeting has no DB row yet).
#[tauri::command]
pub async fn read_current_recording_attachment(id: String) -> Result<tauri::ipc::Response, String> {
    let folder = crate::audio::recording_commands::get_meeting_folder_path()
        .await?
        .ok_or_else(|| "No recording in progress".to_string())?;
    read_raw(PathBuf::from(folder), id).await
}

#[tauri::command]
pub async fn list_current_recording_attachments() -> Result<Vec<AttachmentItem>, String> {
    // Resolve the folder without holding the recording manager lock across awaits.
    let folder = crate::audio::recording_commands::get_meeting_folder_path().await?;
    match folder {
        Some(f) => Ok(store::list(&PathBuf::from(f))),
        None => Ok(Vec::new()),
    }
}

/// Takes a screenshot into the current recording's attachments. `None` means
/// the region selection was cancelled.
#[tauri::command]
pub async fn capture_screenshot(
    mode: super::screenshot::CaptureMode,
    service: tauri::State<'_, std::sync::Arc<crate::meeting_detect::service::Service>>,
) -> Result<Option<AttachmentItem>, String> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (mode, service);
        Err(super::screenshot::ERR_MACOS_ONLY.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let env = super::screenshot::RealEnv { service: service.inner().clone() };
        super::screenshot::capture(&env, mode).await
    }
}

/// Summarizes the live transcript so far and saves it as an attachment of the
/// current recording. `language` is the pinned summary language (default "ar").
#[tauri::command]
pub async fn summarize_so_far(
    lines: Vec<super::interim_summary::InterimLine>,
    language: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<AttachmentItem, String> {
    use super::interim_summary as is;
    if lines.iter().all(|l| l.text.trim().is_empty()) {
        return Err(is::ERR_NO_LINES.to_string());
    }
    let (folder, audio_time) = crate::audio::recording_commands::current_recording_folder_and_time()
        .ok_or_else(|| is::ERR_NOT_RECORDING.to_string())?;
    let ranges = crate::audio::recording_commands::current_untranscribed_ranges(audio_time);
    let language = language
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "ar".to_string());
    is::run_with_settings(state.db_manager.pool(), &folder, audio_time, &ranges, &lines, &language).await
}
