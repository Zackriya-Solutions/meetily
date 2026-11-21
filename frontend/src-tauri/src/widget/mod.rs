//! Floating recording widget (window label `recording-widget`, route `/widget`).
//!
//! Rust owns the lifecycle so it works with the main window hidden: the window
//! opens when a recording starts (if `widgetEnabled`), ✕ hides it for the
//! current recording only, every new recording shows it again, and it closes
//! when the recording ends. A "speak translated" session also opens it (without
//! a recording) and keeps it open until both have ended. The "visible" state is broadcast as
//! `widget-visibility-changed { visible, recording, speak }` and mirrored in the tray menu.

pub mod commands;
pub mod lifecycle;
pub mod settings;
pub mod snapshot;
pub mod window;

use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};

use lifecycle::{Lifecycle, Visibility, WidgetHost};
use settings::WidgetSettings;
pub use window::WIDGET_LABEL;

pub const VISIBILITY_EVENT: &str = "widget-visibility-changed";

static LIFECYCLE: Lifecycle = Lifecycle::new();

pub fn is_visible() -> bool {
    LIFECYCLE.is_visible()
}

async fn load_settings<R: Runtime>(app: &AppHandle<R>) -> WidgetSettings {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return WidgetSettings::defaults();
    };
    match settings::load_widget_settings(state.db_manager.pool()).await {
        Ok(s) => s,
        Err(e) => {
            log::warn!("Recording widget: settings unavailable, using defaults: {}", e);
            WidgetSettings::defaults()
        }
    }
}

/// Remember where the user left the widget (position and width).
fn save_geometry<R: Runtime>(app: &AppHandle<R>) {
    let Some(geometry) = app.get_webview_window(WIDGET_LABEL).and_then(|w| window::geometry(&w)) else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(state) = app.try_state::<crate::state::AppState>() {
            let (x, y, width) = geometry;
            if let Err(e) = settings::save_widget_geometry(state.db_manager.pool(), x, y, width).await {
                log::warn!("Recording widget: failed to save position: {}", e);
            }
        }
    });
}

/// The real window side of the lifecycle.
struct TauriHost<'a, R: Runtime>(&'a AppHandle<R>);

impl<R: Runtime> WidgetHost for TauriHost<'_, R> {
    fn open(&self, settings: &WidgetSettings, reload: bool) -> Result<(), String> {
        window::open(self.0, settings, reload).map_err(|e| e.to_string())
    }

    fn hide_window(&self) {
        if let Some(w) = self.0.get_webview_window(WIDGET_LABEL) {
            save_geometry(self.0);
            if let Err(e) = w.hide() {
                log::warn!("Recording widget: failed to hide: {}", e);
            }
        }
    }

    fn close_window(&self) {
        if let Some(w) = self.0.get_webview_window(WIDGET_LABEL) {
            save_geometry(self.0);
            if let Err(e) = w.destroy() {
                log::warn!("Recording widget: failed to close: {}", e);
            }
        }
    }

    /// `widget-visibility-changed { visible, recording, speak }`, plus the tray's
    /// Show/Hide item when asked.
    fn notify(&self, visibility: Visibility, refresh_tray: bool) {
        let payload = serde_json::json!({
            "visible": visibility.visible(),
            "recording": visibility.is_recording(),
            "speak": visibility.is_speak(),
        });
        if let Err(e) = self.0.emit(VISIBILITY_EVENT, payload) {
            log::warn!("Recording widget: failed to emit visibility: {}", e);
        }
        if refresh_tray {
            crate::tray::update_tray_menu(self.0);
        }
    }
}

/// App setup: follow live transcription / translation state for the snapshot,
/// whichever code path emits the change (commands, worker fallbacks).
pub fn init<R: Runtime>(app: &AppHandle<R>) {
    app.listen("live-transcription-changed", |event| {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(event.payload()) {
            snapshot::set_live(!value["selection"].is_null());
        }
    });
    app.listen(crate::translation::session::LIVE_TRANSLATION_CHANGED_EVENT, |event| {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(event.payload()) {
            if let Some(enabled) = value["enabled"].as_bool() {
                snapshot::set_translation_on(enabled);
            }
        }
    });
}

/// A recording became live. Clears the snapshot and the hidden flag now (before
/// the transcription worker starts); reads the settings and opens the window in
/// the background so recording start is never delayed.
pub fn on_recording_started<R: Runtime>(app: &AppHandle<R>, live_on: bool, translation_on: bool) {
    snapshot::reset(live_on, translation_on);
    let generation = LIFECYCLE.begin();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let settings = load_settings(&app).await;
        LIFECYCLE.finish_start(&TauriHost(&app), generation, &settings);
    });
}

/// The recording is ending (stop admitted, including stop errors and the
/// Meet-detection cancel): save the geometry and close the window.
pub fn on_recording_ended<R: Runtime>(app: &AppHandle<R>) {
    LIFECYCLE.end(&TauriHost(app));
}

/// ✕ (or a close request on the widget window): hidden for this recording.
pub fn hide<R: Runtime>(app: &AppHandle<R>) {
    LIFECYCLE.hide(&TauriHost(app));
}

/// The Settings switch was turned off during a recording: hide it now.
pub fn on_disabled<R: Runtime>(app: &AppHandle<R>) {
    LIFECYCLE.disabled(&TauriHost(app));
}

/// A speak translated session started: open the widget if no recording has it open.
pub fn on_speak_started<R: Runtime>(app: &AppHandle<R>) {
    let Some(token) = LIFECYCLE.speak_begin() else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let settings = load_settings(&app).await;
        LIFECYCLE.speak_finish(&TauriHost(&app), token, &settings);
    });
}

/// The speak session ended (off, disabled, device fault): close the widget unless a
/// recording keeps it.
pub fn on_speak_ended<R: Runtime>(app: &AppHandle<R>) {
    LIFECYCLE.speak_end(&TauriHost(app));
}

/// "Show widget" (main window, speak panel) / tray. Errors when neither a recording nor a
/// speak session is active.
pub async fn show<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let Some(generation) = LIFECYCLE.request_show() else {
        return Err(lifecycle::NO_RECORDING.to_string());
    };
    let settings = load_settings(app).await;
    LIFECYCLE.finish_show(&TauriHost(app), generation, &settings)
}
