// speak/shortcuts.rs
//
// Global shortcuts for "speak translated", registered from Rust (no JS access, so no
// capability permission is needed):
//   ⌥⇧S  start / pause / resume — while the feature is enabled
//   ⌥⏎   send the oldest sentence waiting for review   — only while one waits
//   ⌥⌫   discard the oldest sentence waiting for review — only while one waits
//   ⌥Space  push to talk: held = the microphone is heard, released = send — while the
//           feature is enabled in push to talk mode
//   Esc     cancel the hold — only while a hold is in progress
// The session ignores a review press within its debounce or on a sentence just shown.
// Handlers act on key press only (the plugin also reports the release) and only post
// to the session. A shortcut another app holds yields a `speak-notice`, not an error.

use tauri::{AppHandle, Runtime};

use super::session::NOTICE_EVENT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    SendOldest,
    DiscardOldest,
    TalkStart,
    TalkEnd,
    TalkCancel,
}

/// Shortcuts already reported as taken by another app in this session: the review
/// shortcuts are registered again at every new pending sentence, and the notice must
/// not repeat each time.
static TAKEN_REPORTED: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// True the first time `label` is reported in this session.
pub fn first_taken_report(label: &'static str) -> bool {
    let mut seen = TAKEN_REPORTED.lock().unwrap_or_else(|e| e.into_inner());
    if seen.contains(&label) {
        return false;
    }
    seen.push(label);
    true
}

/// A new session reports a taken shortcut again (once).
pub fn reset_taken_reports() {
    TAKEN_REPORTED.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn notice<R: Runtime>(app: &AppHandle<R>, message: &str) {
    use tauri::Emitter;
    let _ = app.emit(NOTICE_EVENT, serde_json::json!({ "message": message }));
}

async fn run<R: Runtime>(app: AppHandle<R>, action: Action) {
    let result = match action {
        Action::Toggle => super::commands::toggle(&app).await,
        // A press that is ignored (debounce, sentence just shown) stays silent.
        Action::SendOldest => {
            super::commands::with_session(&app, |s| async move { s.send_oldest().await.map(|_| ()) }).await
        }
        Action::DiscardOldest => {
            super::commands::with_session(&app, |s| async move { s.discard_oldest().await.map(|_| ()) }).await
        }
        Action::TalkStart => super::commands::with_session(&app, |s| async move { s.talk_start().await }).await,
        // A release or Esc with no session or no hold is nothing to report.
        Action::TalkEnd => {
            let _ = super::commands::with_session(&app, |s| async move { s.talk_end().await }).await;
            Ok(())
        }
        Action::TalkCancel => {
            let _ = super::commands::with_session(&app, |s| async move { s.talk_cancel().await }).await;
            Ok(())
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

    type Entry = (Shortcut, Action, &'static str);

    fn toggle() -> [Entry; 1] {
        [(Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyS), Action::Toggle, "⌥⇧S")]
    }

    fn review() -> [Entry; 2] {
        [
            (Shortcut::new(Some(Modifiers::ALT), Code::Enter), Action::SendOldest, "⌥⏎"),
            (Shortcut::new(Some(Modifiers::ALT), Code::Backspace), Action::DiscardOldest, "⌥⌫"),
        ]
    }

    fn talk_key() -> Shortcut {
        Shortcut::new(Some(Modifiers::ALT), Code::Space)
    }

    fn escape() -> [Entry; 1] {
        [(Shortcut::new(None, Code::Escape), Action::TalkCancel, "Esc")]
    }

    /// ⌥Space acts on both edges: pressed starts the hold, released ends it.
    pub fn set_talk_key<R: Runtime>(app: &AppHandle<R>, on: bool) {
        let gs = app.global_shortcut();
        let key = talk_key();
        if !on {
            if gs.is_registered(key) {
                let _ = gs.unregister(key);
            }
            return;
        }
        if gs.is_registered(key) {
            return;
        }
        let registered = gs.on_shortcut(key, |app, _shortcut, event| {
            let action = if event.state == ShortcutState::Pressed { Action::TalkStart } else { Action::TalkEnd };
            tauri::async_runtime::spawn(run(app.clone(), action));
        });
        if registered.is_err() && first_taken_report("⌥Space") {
            log::warn!("A speak shortcut could not be registered (taken by another app)");
            notice(app, "The shortcut ⌥Space is used by another app. Hold the microphone button in the panel or the widget instead.");
        }
    }

    pub fn set_escape<R: Runtime>(app: &AppHandle<R>, on: bool) {
        if on {
            register_entries(app, &escape());
        } else {
            unregister_entries(app, &escape());
        }
    }

    fn register_entries<R: Runtime>(app: &AppHandle<R>, entries: &[Entry]) {
        let gs = app.global_shortcut();
        for &(shortcut, action, label) in entries {
            if gs.is_registered(shortcut) {
                continue;
            }
            let registered = gs.on_shortcut(shortcut, move |app, _shortcut, event| {
                if event.state == ShortcutState::Pressed {
                    tauri::async_runtime::spawn(run(app.clone(), action));
                }
            });
            if registered.is_err() && first_taken_report(label) {
                log::warn!("A speak shortcut could not be registered (taken by another app)");
                notice(app, &format!("The shortcut {label} is used by another app. Use the panel or the widget instead."));
            }
        }
    }

    fn unregister_entries<R: Runtime>(app: &AppHandle<R>, entries: &[Entry]) {
        let gs = app.global_shortcut();
        for &(shortcut, _, _) in entries {
            if gs.is_registered(shortcut) {
                let _ = gs.unregister(shortcut);
            }
        }
    }

    pub fn register_toggle<R: Runtime>(app: &AppHandle<R>) {
        register_entries(app, &toggle());
    }

    pub fn set_review<R: Runtime>(app: &AppHandle<R>, on: bool) {
        if on {
            register_entries(app, &review());
        } else {
            unregister_entries(app, &review());
        }
    }

    pub fn unregister<R: Runtime>(app: &AppHandle<R>) {
        unregister_entries(app, &toggle());
        unregister_entries(app, &review());
        unregister_entries(app, &escape());
        set_talk_key(app, false);
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod imp {
    use super::*;
    pub fn register_toggle<R: Runtime>(_app: &AppHandle<R>) {}
    pub fn set_review<R: Runtime>(_app: &AppHandle<R>, _on: bool) {}
    pub fn unregister<R: Runtime>(_app: &AppHandle<R>) {}
    pub fn set_talk_key<R: Runtime>(_app: &AppHandle<R>, _on: bool) {}
    pub fn set_escape<R: Runtime>(_app: &AppHandle<R>, _on: bool) {}
}

/// ⌥⇧S, registered while the feature is enabled (left alone when already registered).
pub fn register_toggle<R: Runtime>(app: &AppHandle<R>) {
    imp::register_toggle(app)
}

/// ⌥⏎ / ⌥⌫, registered only while a sentence waits for review: they would otherwise
/// take Option+Enter / Option+Backspace from every app.
pub fn set_review<R: Runtime>(app: &AppHandle<R>, on: bool) {
    imp::set_review(app, on)
}

/// ⌥Space (push to talk), registered while the feature is enabled in push to talk mode.
pub fn set_talk_key<R: Runtime>(app: &AppHandle<R>, on: bool) {
    imp::set_talk_key(app, on)
}

/// Esc cancels a hold: registered only while one is in progress (it would otherwise
/// take Esc from every app).
pub fn set_escape<R: Runtime>(app: &AppHandle<R>, on: bool) {
    imp::set_escape(app, on)
}

/// All speak shortcuts (feature disabled).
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
                        register_toggle(&app);
                        set_talk_key(&app, s.push_to_talk());
                    }
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taken_shortcut_is_reported_once_per_session() {
        reset_taken_reports();
        assert!(first_taken_report("⌥⏎"));
        assert!(!first_taken_report("⌥⏎"), "the next pending sentence re-registers: no repeat");
        assert!(first_taken_report("⌥⌫"));
        reset_taken_reports();
        assert!(first_taken_report("⌥⏎"), "a new session reports it again");
    }
}
