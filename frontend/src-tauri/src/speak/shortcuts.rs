// speak/shortcuts.rs
//
// Global shortcuts for "speak translated", registered from Rust only while the feature
// is enabled (no JS access, so no capability permission is needed):
//   ⌥⇧S  start / pause / resume
//   ⌥⏎   send the oldest sentence waiting for review
//   ⌥⌫   discard the oldest sentence waiting for review
// Handlers act on key press only (the plugin also reports the release) and only post
// to the session. A shortcut another app holds yields a `speak-notice`, not an error.

use tauri::{AppHandle, Runtime};

use super::session::NOTICE_EVENT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    SendOldest,
    DiscardOldest,
}

fn notice<R: Runtime>(app: &AppHandle<R>, message: &str) {
    use tauri::Emitter;
    let _ = app.emit(NOTICE_EVENT, serde_json::json!({ "message": message }));
}

async fn run<R: Runtime>(app: AppHandle<R>, action: Action) {
    let result = match action {
        Action::Toggle => super::commands::toggle(&app).await,
        Action::SendOldest => super::commands::with_session(&app, |s| async move { s.send(None).await }).await,
        Action::DiscardOldest => {
            super::commands::with_session(&app, |s| async move { s.discard(None).await }).await
        }
    };
    if let Err(message) = result {
        notice(&app, &message);
    }
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod imp {
    use super::*;
    use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

    fn all() -> [(Shortcut, Action, &'static str); 3] {
        [
            (Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyS), Action::Toggle, "⌥⇧S"),
            (Shortcut::new(Some(Modifiers::ALT), Code::Enter), Action::SendOldest, "⌥⏎"),
            (Shortcut::new(Some(Modifiers::ALT), Code::Backspace), Action::DiscardOldest, "⌥⌫"),
        ]
    }

    pub fn register<R: Runtime>(app: &AppHandle<R>) {
        let gs = app.global_shortcut();
        for (shortcut, action, label) in all() {
            if gs.is_registered(shortcut) {
                continue;
            }
            let registered = gs.on_shortcut(shortcut, move |app, _shortcut, event| {
                if event.state == ShortcutState::Pressed {
                    tauri::async_runtime::spawn(run(app.clone(), action));
                }
            });
            if registered.is_err() {
                log::warn!("A speak shortcut could not be registered (taken by another app)");
                notice(app, &format!("The shortcut {label} is used by another app. Use the panel or the widget instead."));
            }
        }
    }

    pub fn unregister<R: Runtime>(app: &AppHandle<R>) {
        let gs = app.global_shortcut();
        for (shortcut, _, _) in all() {
            if gs.is_registered(shortcut) {
                let _ = gs.unregister(shortcut);
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod imp {
    use super::*;
    pub fn register<R: Runtime>(_app: &AppHandle<R>) {}
    pub fn unregister<R: Runtime>(_app: &AppHandle<R>) {}
}

/// Register the shortcuts (those already registered are left alone).
pub fn register<R: Runtime>(app: &AppHandle<R>) {
    imp::register(app)
}

pub fn unregister<R: Runtime>(app: &AppHandle<R>) {
    imp::unregister(app)
}

/// At startup: once the database is ready, register when the feature is enabled.
pub fn register_at_startup<R: Runtime>(app: &AppHandle<R>) {
    use tauri::Manager;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for _ in 0..120 {
            if let Some(state) = app.try_state::<crate::state::AppState>() {
                if let Ok(s) = super::settings::load_speak_settings(state.db_manager.pool()).await {
                    if s.enabled {
                        register(&app);
                    }
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    });
}
