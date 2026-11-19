//! Floating recording widget (window label `recording-widget`, route `/widget`).
//!
//! Rust owns the lifecycle so it works with the main window hidden: the window
//! opens when a recording starts (if `widgetEnabled`), ✕ hides it for the
//! current recording only, every new recording shows it again, and it closes
//! when the recording ends. The "visible" state is broadcast as
//! `widget-visibility-changed { visible }` and mirrored in the tray menu.

pub mod commands;
pub mod settings;
pub mod snapshot;
pub mod window;

use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};

use settings::WidgetSettings;
pub use window::WIDGET_LABEL;

pub const VISIBILITY_EVENT: &str = "widget-visibility-changed";

/// Bumped at every recording start and end, so a slow settings read from an
/// earlier recording never opens the widget for a later one.
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn is_visible() -> bool {
    window::with_visibility(|v| v.visible())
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

fn emit_visibility<R: Runtime>(app: &AppHandle<R>) {
    let visible = is_visible();
    if let Err(e) = app.emit(VISIBILITY_EVENT, serde_json::json!({ "visible": visible })) {
        log::warn!("Recording widget: failed to emit visibility: {}", e);
    }
}

/// Visibility event plus a tray refresh (its Show/Hide item).
fn broadcast<R: Runtime>(app: &AppHandle<R>) {
    emit_visibility(app);
    crate::tray::update_tray_menu(app);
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
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    window::with_visibility(|v| v.begin_recording(true));

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let settings = load_settings(&app).await;
        let visible = window::with_visibility(|v| {
            if GENERATION.load(Ordering::SeqCst) != generation {
                return None;
            }
            if !settings.widget_enabled {
                v.hide();
            }
            Some(v.visible())
        });
        let Some(visible) = visible else { return };
        if visible {
            if let Err(e) = window::open(&app, &settings, true) {
                log::error!("Recording widget: failed to open: {}", e);
            }
        }
        broadcast(&app);
    });
}

/// The recording is ending (stop admitted, including stop errors and the
/// Meet-detection cancel): save the geometry and close the window.
pub fn on_recording_ended<R: Runtime>(app: &AppHandle<R>) {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    window::with_visibility(|v| v.end_recording());
    if let Some(w) = app.get_webview_window(WIDGET_LABEL) {
        save_geometry(app);
        if let Err(e) = w.destroy() {
            log::warn!("Recording widget: failed to close: {}", e);
        }
    }
    // No tray refresh here: mid-stop it would replace "Stopping..." with the
    // recording items; the stop tail refreshes the tray itself.
    emit_visibility(app);
}

/// ✕ (or a close request on the widget window): hidden for this recording.
pub fn hide<R: Runtime>(app: &AppHandle<R>) {
    window::with_visibility(|v| v.hide());
    if let Some(w) = app.get_webview_window(WIDGET_LABEL) {
        save_geometry(app);
        if let Err(e) = w.hide() {
            log::warn!("Recording widget: failed to hide: {}", e);
        }
    }
    broadcast(app);
}

/// "Show widget" (main window) / tray. Errors when no recording is active.
pub async fn show<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    if !window::with_visibility(|v| v.show()) {
        return Err("No recording is active".to_string());
    }
    let settings = load_settings(app).await;
    let result = window::open(app, &settings, false).map_err(|e| e.to_string());
    broadcast(app);
    result
}
