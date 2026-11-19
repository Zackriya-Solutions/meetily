//! Tauri commands used by the widget, the main window and the Settings page.

use serde::Serialize;
use tauri::{AppHandle, Runtime};

use super::settings::{load_widget_settings, save_widget_settings as save_settings, WidgetSettings};
use super::snapshot::WidgetSnapshot;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClockState {
    Recording,
    Paused,
    Stopped,
}

/// `get_recording_clock`: state plus active seconds (pauses excluded), the
/// same clock as screenshot attachments.
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct RecordingClock {
    pub state: ClockState,
    pub seconds: f64,
}

/// `session`: `(is_paused, active_seconds)` of the current recording manager.
pub fn clock_from(is_recording: bool, session: Option<(bool, f64)>) -> RecordingClock {
    match session {
        Some((paused, seconds)) if is_recording => RecordingClock {
            state: if paused { ClockState::Paused } else { ClockState::Recording },
            seconds: seconds.max(0.0),
        },
        _ => RecordingClock { state: ClockState::Stopped, seconds: 0.0 },
    }
}

#[tauri::command]
pub async fn get_widget_settings(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<WidgetSettings, String> {
    load_widget_settings(state.db_manager.pool()).await
}

/// Geometry fields left out (or null) keep their stored value.
#[tauri::command]
pub async fn save_widget_settings(
    state: tauri::State<'_, crate::state::AppState>,
    settings: WidgetSettings,
) -> Result<(), String> {
    save_settings(state.db_manager.pool(), &settings).await
}

/// Last lines (with translations) and live/translation state of the current
/// recording, read by the widget when it loads.
#[tauri::command]
pub async fn get_widget_snapshot() -> WidgetSnapshot {
    super::snapshot::current()
}

#[tauri::command]
pub async fn get_recording_clock() -> RecordingClock {
    let (is_recording, session) = crate::audio::recording_commands::current_clock_inputs();
    clock_from(is_recording, session)
}

#[tauri::command]
pub async fn hide_recording_widget<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    super::hide(&app);
    Ok(())
}

#[tauri::command]
pub async fn show_recording_widget<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    super::show(&app).await
}

/// Whether the widget is shown for the current recording (false when idle).
#[tauri::command]
pub async fn is_recording_widget_visible() -> bool {
    super::is_visible()
}

/// Show and focus the main window (the widget's time/state click).
#[tauri::command]
pub async fn show_main_window<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    crate::tray::focus_main_window(&app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_reports_paused_and_active_seconds() {
        assert_eq!(
            clock_from(true, Some((false, 760.4))),
            RecordingClock { state: ClockState::Recording, seconds: 760.4 }
        );
        assert_eq!(
            clock_from(true, Some((true, 12.0))),
            RecordingClock { state: ClockState::Paused, seconds: 12.0 }
        );
        // Not recording, or the manager is already taken by stop.
        assert_eq!(clock_from(false, Some((false, 5.0))).state, ClockState::Stopped);
        assert_eq!(
            clock_from(true, None),
            RecordingClock { state: ClockState::Stopped, seconds: 0.0 }
        );
        // Never negative.
        assert_eq!(clock_from(true, Some((false, -1.0))).seconds, 0.0);

        let v = serde_json::to_value(clock_from(true, Some((true, 3.0)))).unwrap();
        assert_eq!(v["state"], "paused");
        assert_eq!(v["seconds"], 3.0);
    }
}
