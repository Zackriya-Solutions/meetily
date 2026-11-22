// speak/shortcuts.rs
//
// Global shortcuts for "speak translated", registered from Rust (no JS access, so no
// capability permission is needed):
//   ⌥⇧S  start / pause / resume — while the feature is enabled
//   ⌥⏎   send the oldest sentence waiting for review   — only while one waits
//   ⌥⌫   discard the oldest sentence waiting for review — only while one waits
//   ⌥Space  voice message: held = the microphone is heard, released = send — while a
//           session runs (listening or paused)
//   ⌥M      mic on / off (the mic toggle) — while a session runs
//   Esc     cancel the hold — only while a hold is in progress (also ⌥Esc / ⌥⇧Esc:
//           during an ⌥Space hold Option is down)
// ⌥Space presses, releases and Esc go through one ordered driver (`spawn_talk_driver`):
// a release ends the hold its press started, never another.
// The session ignores a review press within its debounce or on a sentence just shown.
// Handlers act on key press only (the plugin also reports the release) and only post
// to the session. A shortcut another app holds yields a `speak-notice`, not an error.

use std::sync::Arc;

use tauri::{AppHandle, Runtime};
use tokio::sync::mpsc::UnboundedSender;

use super::session::NOTICE_EVENT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    SendOldest,
    DiscardOldest,
    TalkStart,
    TalkEnd,
    TalkCancel,
    MicToggle,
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

/// The labels of the Esc shortcuts registered during a hold.
pub const ESCAPE_LABELS: [&str; 3] = ["Esc", "⌥Esc", "⌥⇧Esc"];

/// ⌥Space and ⌥M are registered only while a session runs (they would otherwise take
/// them from every app for nothing).
pub fn talk_key_wanted(enabled: bool, session_running: bool) -> bool {
    enabled && session_running
}

/// What the ⌥Space driver needs from the session.
#[async_trait::async_trait]
pub trait TalkOps: Send + Sync {
    async fn start(&self) -> Result<u64, String>;
    async fn end(&self, gen: u64);
    /// None: whatever hold is in progress (Esc during a button hold).
    async fn cancel(&self, gen: Option<u64>);
}

/// Handles ⌥Space pressed (`TalkStart`), released (`TalkEnd`) and Esc (`TalkCancel`)
/// one at a time, in order: a release ends the hold its own press started; key repeats
/// while pressed start nothing; a refused press leaves its release with nothing to do.
pub fn spawn_talk_driver(ops: Arc<dyn TalkOps>) -> UnboundedSender<Action> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Action>();
    tauri::async_runtime::spawn(async move {
        let mut pressed = false;
        let mut held: Option<u64> = None;
        while let Some(action) = rx.recv().await {
            match action {
                Action::TalkStart => {
                    if pressed {
                        continue;
                    }
                    pressed = true;
                    held = ops.start().await.ok();
                }
                Action::TalkEnd => {
                    pressed = false;
                    if let Some(gen) = held.take() {
                        ops.end(gen).await;
                    }
                }
                Action::TalkCancel => ops.cancel(held.take()).await,
                _ => {}
            }
        }
    });
    tx
}

struct AppTalk<R: Runtime>(AppHandle<R>);

#[async_trait::async_trait]
impl<R: Runtime> TalkOps for AppTalk<R> {
    async fn start(&self) -> Result<u64, String> {
        let r = super::commands::with_session(&self.0, |s| async move { s.talk_start().await }).await;
        if let Err(message) = &r {
            notice(&self.0, message);
        }
        r
    }
    async fn end(&self, gen: u64) {
        let _ = super::commands::with_session(&self.0, |s| async move { s.talk_end(Some(gen)).await }).await;
    }
    async fn cancel(&self, gen: Option<u64>) {
        let _ = super::commands::with_session(&self.0, |s| async move { s.talk_cancel(gen).await }).await;
    }
}

/// The ⌥Space driver while ⌥Space is registered (Esc posts its cancel there too).
static TALK_TX: std::sync::Mutex<Option<UnboundedSender<Action>>> = std::sync::Mutex::new(None);

fn talk_tx() -> Option<UnboundedSender<Action>> {
    TALK_TX.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
        Action::TalkStart => {
            super::commands::with_session(&app, |s| async move { s.talk_start().await.map(|_| ()) }).await
        }
        // A release or Esc with no session or no hold is nothing to report.
        Action::TalkEnd => {
            let _ = super::commands::with_session(&app, |s| async move { s.talk_end(None).await }).await;
            Ok(())
        }
        Action::TalkCancel => {
            let _ = super::commands::with_session(&app, |s| async move { s.talk_cancel(None).await }).await;
            Ok(())
        }
        Action::MicToggle => {
            super::commands::with_session(&app, |s| async move { s.mic_toggle().await.map(|_| ()) }).await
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

    pub(super) fn mic_key() -> [Entry; 1] {
        [(Shortcut::new(Some(Modifiers::ALT), Code::KeyM), Action::MicToggle, "⌥M")]
    }

    pub fn set_mic_key<R: Runtime>(app: &AppHandle<R>, on: bool) {
        if on {
            register_entries(app, &mic_key());
        } else {
            unregister_entries(app, &mic_key());
        }
    }

    fn talk_key() -> Shortcut {
        Shortcut::new(Some(Modifiers::ALT), Code::Space)
    }

    pub(super) fn escape() -> [Entry; 3] {
        [
            (Shortcut::new(None, Code::Escape), Action::TalkCancel, ESCAPE_LABELS[0]),
            (Shortcut::new(Some(Modifiers::ALT), Code::Escape), Action::TalkCancel, ESCAPE_LABELS[1]),
            (Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::Escape), Action::TalkCancel, ESCAPE_LABELS[2]),
        ]
    }

    /// ⌥Space acts on both edges: pressed starts the hold, released ends it.
    pub fn set_talk_key<R: Runtime>(app: &AppHandle<R>, on: bool) {
        let gs = app.global_shortcut();
        let key = talk_key();
        if !on {
            if gs.is_registered(key) {
                let _ = gs.unregister(key);
            }
            TALK_TX.lock().unwrap_or_else(|e| e.into_inner()).take();
            return;
        }
        if gs.is_registered(key) {
            return;
        }
        let tx = spawn_talk_driver(Arc::new(AppTalk(app.clone())));
        *TALK_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        let registered = gs.on_shortcut(key, move |_app, _shortcut, event| {
            let action = if event.state == ShortcutState::Pressed { Action::TalkStart } else { Action::TalkEnd };
            let _ = tx.send(action);
        });
        if registered.is_err() && first_taken_report("⌥Space") {
            log::warn!("A speak shortcut could not be registered (taken by another app)");
            notice(app, "The shortcut ⌥Space is used by another app. Hold the voice message button in the panel or the widget instead.");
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
                if event.state != ShortcutState::Pressed {
                    return;
                }
                // Esc during an ⌥Space hold: in order with that hold's press and release.
                if action == Action::TalkCancel {
                    if let Some(tx) = talk_tx() {
                        let _ = tx.send(action);
                        return;
                    }
                }
                tauri::async_runtime::spawn(run(app.clone(), action));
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
        set_mic_key(app, false);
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
    pub fn set_mic_key<R: Runtime>(_app: &AppHandle<R>, _on: bool) {}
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

/// ⌥Space (voice message), registered while a session runs.
pub fn set_talk_key<R: Runtime>(app: &AppHandle<R>, on: bool) {
    imp::set_talk_key(app, on)
}

/// ⌥Space and ⌥M together: both follow "a session runs" (`talk_key_wanted`).
pub fn set_session_keys<R: Runtime>(app: &AppHandle<R>, on: bool) {
    imp::set_talk_key(app, on);
    imp::set_mic_key(app, on);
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
                        // ⌥Space waits for a session (`talk_key_wanted`).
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

    /// A fake session for the ⌥Space driver: start takes a while.
    #[derive(Default)]
    struct Ops {
        log: std::sync::Mutex<Vec<String>>,
        next: std::sync::atomic::AtomicU64,
        refuse: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl TalkOps for Ops {
        async fn start(&self) -> Result<u64, String> {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("no".into());
            }
            let g = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            self.log.lock().unwrap().push(format!("start {g}"));
            Ok(g)
        }
        async fn end(&self, gen: u64) {
            self.log.lock().unwrap().push(format!("end {gen}"));
        }
        async fn cancel(&self, gen: Option<u64>) {
            self.log.lock().unwrap().push(format!("cancel {gen:?}"));
        }
    }

    /// N-2: ⌥Space press and release are handled in order, the release ends the hold its
    /// press started; key repeats do not start another; Esc cancels that hold.
    #[tokio::test]
    async fn talk_key_events_are_ordered_and_bound_to_their_hold() {
        let ops = std::sync::Arc::new(Ops::default());
        let tx = spawn_talk_driver(ops.clone());
        for a in [Action::TalkStart, Action::TalkStart, Action::TalkEnd, Action::TalkStart, Action::TalkCancel, Action::TalkEnd] {
            tx.send(a).unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(*ops.log.lock().unwrap(), vec!["start 1", "end 1", "start 2", "cancel Some(2)"]);

        // A refused press: its release does nothing.
        ops.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
        tx.send(Action::TalkStart).unwrap();
        tx.send(Action::TalkEnd).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(ops.log.lock().unwrap().len(), 4);
        // Esc with no key hold (a button hold): cancels whatever is held.
        tx.send(Action::TalkCancel).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(ops.log.lock().unwrap().last().unwrap(), "cancel None");
    }

    /// N-1: during an ⌥Space hold Option is down, so Esc arrives as ⌥Esc.
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    #[test]
    fn escape_cancels_with_or_without_option() {
        use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};
        assert_eq!(ESCAPE_LABELS, ["Esc", "⌥Esc", "⌥⇧Esc"]);
        let entries = imp::escape();
        let keys: Vec<Shortcut> = entries.iter().map(|e| e.0).collect();
        assert!(keys.contains(&Shortcut::new(None, Code::Escape)));
        assert!(keys.contains(&Shortcut::new(Some(Modifiers::ALT), Code::Escape)), "⌥Esc during an ⌥Space hold");
        assert!(keys.contains(&Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::Escape)));
        assert!(entries.iter().all(|e| e.1 == Action::TalkCancel));
    }

    /// ⌥Space (voice message) and ⌥M (mic) only while a session runs, whatever the mic
    /// setting.
    #[test]
    fn session_keys_only_while_a_session_runs() {
        assert!(talk_key_wanted(true, true));
        assert!(!talk_key_wanted(true, false), "enabled but no session: ⌥Space and ⌥M are left to other apps");
        assert!(!talk_key_wanted(false, true));
    }

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    #[test]
    fn option_m_toggles_the_mic() {
        use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};
        let entries = imp::mic_key();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, Shortcut::new(Some(Modifiers::ALT), Code::KeyM));
        assert_eq!(entries[0].1, Action::MicToggle);
        assert_eq!(entries[0].2, "⌥M");
    }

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
