//! Tauri commands used by the widget, the main window and the Settings page.

use serde::Serialize;
use tauri::{AppHandle, Runtime};

use super::settings::{load_widget_settings, save_widget_settings as save_settings, WidgetSettings, WidgetSettingsPatch};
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

/// Fields left out (or null) keep their stored value: the Settings switch sends
/// `widgetEnabled`, the widget's 🌐 `widgetShowTranslation`. Turning the switch
/// off during a recording hides the widget now.
#[tauri::command]
pub async fn save_widget_settings<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, crate::state::AppState>,
    settings: WidgetSettingsPatch,
) -> Result<(), String> {
    save_settings(state.db_manager.pool(), &settings).await?;
    if settings.widget_enabled == Some(false) {
        super::on_disabled(&app);
    }
    Ok(())
}

/// `get_widget_snapshot`: the snapshot plus whether ✨ can work (the live
/// summary needs a cloud provider, as the main window's ✨).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct WidgetSnapshotReply {
    #[serde(flatten)]
    pub snapshot: WidgetSnapshot,
    pub summary_available: bool,
}

/// Same rule as the main window's ✨ and `interim_summary`: cloud providers only.
pub fn summary_available(provider: Option<&str>) -> bool {
    provider.is_some_and(crate::attachments::interim_summary::is_cloud_provider)
}

/// Last lines (with translations) and live/translation state of the current
/// recording, read by the widget when it loads.
#[tauri::command]
pub async fn get_widget_snapshot(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<WidgetSnapshotReply, String> {
    let provider = crate::database::repositories::setting::SettingsRepository::get_model_config(state.db_manager.pool())
        .await
        .ok()
        .flatten()
        .map(|c| c.provider);
    Ok(WidgetSnapshotReply {
        snapshot: super::snapshot::current(),
        summary_available: summary_available(provider.as_deref()),
    })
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

    /// The clock's inputs come from `RecordingState` (as `current_clock_inputs`
    /// reads them): a closed and an open pause are not counted.
    #[test]
    fn clock_excludes_pauses_from_the_recording_state() {
        use std::thread::sleep;
        use std::time::Duration;
        let state = crate::audio::recording_state::RecordingState::new();
        state.start_recording().unwrap();
        sleep(Duration::from_millis(60));
        state.pause_recording().unwrap();
        sleep(Duration::from_millis(250));
        state.resume_recording().unwrap();
        sleep(Duration::from_millis(60));
        state.pause_recording().unwrap();
        sleep(Duration::from_millis(250));

        let total = state.get_recording_duration().unwrap();
        let clock = clock_from(true, Some((state.is_paused(), state.get_active_recording_duration().unwrap())));
        assert_eq!(clock.state, ClockState::Paused);
        assert!(clock.seconds >= 0.1, "active {}", clock.seconds);
        assert!(clock.seconds <= total - 0.5, "pauses counted: total {total}, clock {}", clock.seconds);
    }

    #[test]
    fn summary_available_only_with_a_cloud_provider() {
        for p in ["claude", "openai", "groq", "openrouter", "custom-openai", "Claude"] {
            assert!(summary_available(Some(p)), "{p}");
        }
        for p in ["ollama", "builtin-ai", ""] {
            assert!(!summary_available(Some(p)), "{p}");
        }
        assert!(!summary_available(None));

        let reply = WidgetSnapshotReply {
            snapshot: WidgetSnapshot { lines: vec![], live_on: true, translation_on: false },
            summary_available: true,
        };
        let v = serde_json::to_value(reply).unwrap();
        // Flat wire format: the widget reads one object.
        assert_eq!(v["live_on"], true);
        assert_eq!(v["summary_available"], true);
    }
}
