//! Lifecycle rules of the recording widget, independent of Tauri so they are
//! testable: "hidden for this recording", the recording generation that drops
//! stale work, and what happens when opening the window fails or races a stop.
//! A "speak translated" session also keeps the widget open without a recording
//! (its own counter, so the recording generation and its guards are unchanged).
//! The window side goes through [`WidgetHost`]; `super::TauriHost` is the real one.

use std::sync::Mutex;

use super::settings::WidgetSettings;

/// "Hidden for this recording", owned by Rust and broadcast on change.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Visibility {
    recording: bool,
    hidden: bool,
    /// A speak translated session runs (the widget carries its controls).
    speak: bool,
}

impl Visibility {
    pub const fn new() -> Self {
        Self { recording: false, hidden: false, speak: false }
    }

    fn active(&self) -> bool {
        self.recording || self.speak
    }

    /// A speak session started; a fresh one shows the widget unless a recording owns it.
    pub fn begin_speak(&mut self) {
        if !self.active() {
            self.hidden = false;
        }
        self.speak = true;
    }

    pub fn end_speak(&mut self) {
        self.speak = false;
        if !self.recording {
            self.hidden = false;
        }
    }

    /// Every new recording shows the widget again (the setting may hide it next).
    pub fn begin_recording(&mut self) {
        self.recording = true;
        self.hidden = false;
    }

    /// ✕, the setting turned off, or a failed open: hidden for this recording only.
    pub fn hide(&mut self) {
        self.hidden = true;
    }

    /// "Show widget" / tray: false when neither a recording nor a speak session runs.
    pub fn show(&mut self) -> bool {
        if self.active() {
            self.hidden = false;
        }
        self.active()
    }

    pub fn end_recording(&mut self) {
        self.recording = false;
        if !self.speak {
            self.hidden = false;
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// A speak translated session runs (the widget can be shown again without a recording).
    pub fn is_speak(&self) -> bool {
        self.speak
    }

    pub fn visible(&self) -> bool {
        self.active() && !self.hidden
    }
}

/// The window side of the widget.
pub trait WidgetHost {
    /// Show the window without focusing it, creating it when needed. A reused
    /// window reloads when `reload` (it then reads the new recording's snapshot).
    fn open(&self, settings: &WidgetSettings, reload: bool) -> Result<(), String>;
    /// Save the geometry and hide the window, if there is one.
    fn hide_window(&self);
    /// Save the geometry and destroy the window, if there is one.
    fn close_window(&self);
    /// Broadcast the state; `refresh_tray` also refreshes the tray item.
    fn notify(&self, visibility: Visibility, refresh_tray: bool);
}

#[derive(Default)]
struct State {
    /// Bumped at every recording start and end, so work started for one
    /// recording (a slow settings read, a window being built) never acts on another.
    generation: u64,
    visibility: Visibility,
    /// Bumped at every speak start and end (drops a stale speak open).
    speak_gen: u64,
}

pub struct Lifecycle {
    state: Mutex<State>,
}

pub const NO_RECORDING: &str = "No recording is active";

impl Lifecycle {
    pub const fn new() -> Self {
        Self { state: Mutex::new(State { generation: 0, visibility: Visibility::new(), speak_gen: 0 }) }
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    pub fn visibility(&self) -> Visibility {
        self.with(|s| s.visibility)
    }

    pub fn is_visible(&self) -> bool {
        self.visibility().visible()
    }

    /// A recording became live: shown again even if ✕ hid it last time.
    /// Returns the generation to pass to [`Self::finish_start`].
    pub fn begin(&self) -> u64 {
        self.with(|s| {
            s.generation += 1;
            s.visibility.begin_recording();
            s.generation
        })
    }

    /// After the settings read of [`Self::begin`]: open the window (when
    /// enabled), unless the recording already ended or another one started.
    /// No lock is held while opening (building a window waits on the main thread).
    pub fn finish_start(&self, host: &impl WidgetHost, generation: u64, settings: &WidgetSettings) {
        let visible = self.with(|s| {
            if s.generation != generation {
                return None;
            }
            if !settings.widget_enabled {
                s.visibility.hide();
            }
            Some(s.visibility.visible())
        });
        let Some(visible) = visible else { return };
        if visible {
            if let Err(e) = host.open(settings, true) {
                log::error!("Recording widget: failed to open: {}", e);
                // No window: offer "Show widget" instead of claiming it is shown.
                self.with(|s| if s.generation == generation { s.visibility.hide() });
            } else if self.orphaned(generation) {
                // The recording ended while the window was being built.
                host.close_window();
                return;
            }
        }
        host.notify(self.visibility(), true);
    }

    /// The window opened for `generation` belongs to no shown recording now.
    fn orphaned(&self, generation: u64) -> bool {
        self.with(|s| s.generation != generation && !s.visibility.visible())
    }

    /// The recording is ending (stop admitted): close the window. No tray
    /// refresh, since mid-stop it would replace "Stopping..."; the stop tail does it.
    pub fn end(&self, host: &impl WidgetHost) {
        let visibility = self.with(|s| {
            s.generation += 1;
            s.visibility.end_recording();
            s.visibility
        });
        // A speak session still running keeps the window (and its controls).
        if !visibility.speak {
            host.close_window();
        }
        host.notify(visibility, false);
    }

    /// A speak session started. Returns the token for [`Self::speak_finish`] when the
    /// window must be opened for it (no recording, not already running).
    pub fn speak_begin(&self) -> Option<u64> {
        self.with(|s| {
            let opens = !s.visibility.active();
            s.visibility.begin_speak();
            s.speak_gen += 1;
            opens.then_some(s.speak_gen)
        })
    }

    /// After the settings read: open the window for the speak session, unless it
    /// already ended or a recording took over. Respects the widget switch.
    pub fn speak_finish(&self, host: &impl WidgetHost, token: u64, settings: &WidgetSettings) {
        let visible = self.with(|s| {
            if s.speak_gen != token || !s.visibility.speak || s.visibility.recording {
                return None;
            }
            if !settings.widget_enabled {
                s.visibility.hide();
            }
            Some(s.visibility.visible())
        });
        let Some(visible) = visible else { return };
        if visible {
            if let Err(e) = host.open(settings, true) {
                log::error!("Recording widget: failed to open for speak: {}", e);
                self.with(|s| if s.speak_gen == token { s.visibility.hide() });
            } else if self.with(|s| s.speak_gen != token && !s.visibility.visible()) {
                host.close_window();
                return;
            }
        }
        host.notify(self.visibility(), true);
    }

    /// The speak session ended: closes the window unless a recording keeps it.
    pub fn speak_end(&self, host: &impl WidgetHost) {
        let (was, visibility) = self.with(|s| {
            let was = s.visibility.speak;
            s.visibility.end_speak();
            s.speak_gen += 1;
            (was, s.visibility)
        });
        if !was {
            return;
        }
        if !visibility.recording {
            host.close_window();
        }
        host.notify(visibility, true);
    }

    /// ✕ (or a close request on the widget window): hidden for this recording.
    pub fn hide(&self, host: &impl WidgetHost) {
        let visibility = self.with(|s| {
            s.visibility.hide();
            s.visibility
        });
        host.hide_window();
        host.notify(visibility, true);
    }

    /// The Settings switch was turned off: hide the widget now if it is shown.
    pub fn disabled(&self, host: &impl WidgetHost) {
        if self.is_visible() {
            self.hide(host);
        }
    }

    /// "Show widget" / tray, step 1: marks it shown and returns the generation
    /// to pass to [`Self::finish_show`]; `None` when no recording is active.
    pub fn request_show(&self) -> Option<u64> {
        self.with(|s| s.visibility.show().then_some(s.generation))
    }

    /// Step 2, after the settings read: open the window. A failure leaves it
    /// hidden, so the button and the tray keep offering "Show".
    pub fn finish_show(&self, host: &impl WidgetHost, generation: u64, settings: &WidgetSettings) -> Result<(), String> {
        if self.with(|s| s.generation != generation) {
            return Err(NO_RECORDING.to_string());
        }
        let result = host.open(settings, false);
        match &result {
            Err(_) => self.with(|s| if s.generation == generation { s.visibility.hide() }),
            Ok(()) if self.orphaned(generation) => {
                host.close_window();
                return Err(NO_RECORDING.to_string());
            }
            Ok(()) => {}
        }
        host.notify(self.visibility(), true);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Records what the lifecycle asks of the window side.
    #[derive(Default)]
    struct FakeHost<'a> {
        calls: RefCell<Vec<String>>,
        fail_open: Cell<bool>,
        /// Simulates a stop admitted while the window is being built.
        end_during_open: Cell<Option<&'a Lifecycle>>,
    }

    impl FakeHost<'_> {
        fn take(&self) -> Vec<String> {
            self.calls.take()
        }
    }

    impl WidgetHost for FakeHost<'_> {
        fn open(&self, _settings: &WidgetSettings, reload: bool) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("open reload={reload}"));
            if let Some(lc) = self.end_during_open.take() {
                lc.end(self);
            }
            if self.fail_open.get() {
                return Err("build failed".into());
            }
            Ok(())
        }
        fn hide_window(&self) {
            self.calls.borrow_mut().push("hide_window".into());
        }
        fn close_window(&self) {
            self.calls.borrow_mut().push("close_window".into());
        }
        fn notify(&self, v: Visibility, refresh_tray: bool) {
            self.calls
                .borrow_mut()
                .push(format!("notify visible={} recording={} tray={}", v.visible(), v.is_recording(), refresh_tray));
        }
    }

    fn enabled() -> WidgetSettings {
        WidgetSettings::defaults()
    }

    fn disabled() -> WidgetSettings {
        WidgetSettings { widget_enabled: false, ..WidgetSettings::defaults() }
    }

    #[test]
    fn start_opens_and_reloads_then_end_closes() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let g = lc.begin();
        lc.finish_start(&host, g, &enabled());
        assert_eq!(host.take(), ["open reload=true", "notify visible=true recording=true tray=true"]);
        assert!(lc.is_visible());

        lc.end(&host);
        assert_eq!(host.take(), ["close_window", "notify visible=false recording=false tray=false"]);
        assert!(!lc.is_visible());
    }

    #[test]
    fn hidden_flag_resets_on_new_recording() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        assert_eq!(lc.request_show(), None, "nothing to show outside a recording");

        let g = lc.begin();
        lc.finish_start(&host, g, &enabled());
        lc.hide(&host);
        assert!(!lc.is_visible());
        lc.end(&host);
        host.take();

        // ✕ last time: the next recording shows it again.
        let g = lc.begin();
        lc.finish_start(&host, g, &enabled());
        assert!(lc.is_visible());
        assert_eq!(host.take()[0], "open reload=true");
    }

    #[test]
    fn disabled_setting_starts_hidden_but_show_still_works() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let g = lc.begin();
        lc.finish_start(&host, g, &disabled());
        assert_eq!(host.take(), ["notify visible=false recording=true tray=true"]);

        let g = lc.request_show().expect("recording");
        lc.finish_show(&host, g, &disabled()).unwrap();
        assert_eq!(host.take(), ["open reload=false", "notify visible=true recording=true tray=true"]);
        assert!(lc.is_visible());
    }

    #[test]
    fn slow_settings_read_from_an_ended_recording_opens_nothing() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let old = lc.begin();
        lc.end(&host);
        let new = lc.begin();
        host.take();

        lc.finish_start(&host, old, &enabled());
        assert!(host.take().is_empty(), "stale start must not touch the window");
        lc.finish_start(&host, new, &enabled());
        assert_eq!(host.take()[0], "open reload=true");
    }

    #[test]
    fn window_built_after_the_recording_ended_is_destroyed() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let g = lc.begin();
        host.end_during_open.set(Some(&lc));
        lc.finish_start(&host, g, &enabled());
        assert_eq!(
            host.take(),
            [
                "open reload=true",
                // The stop ran while the window was being built (no window yet)...
                "close_window",
                "notify visible=false recording=false tray=false",
                // ...so the window that build() returned is closed too.
                "close_window",
            ]
        );
        assert!(!lc.is_visible());
    }

    #[test]
    fn failed_open_leaves_it_hidden_so_show_is_offered() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let g = lc.begin();
        host.fail_open.set(true);
        lc.finish_start(&host, g, &enabled());
        assert_eq!(host.take(), ["open reload=true", "notify visible=false recording=true tray=true"]);

        let g = lc.request_show().unwrap();
        assert!(lc.finish_show(&host, g, &enabled()).is_err());
        assert!(!lc.is_visible(), "a failed show must not claim the widget is shown");
        assert_eq!(host.take(), ["open reload=false", "notify visible=false recording=true tray=true"]);

        host.fail_open.set(false);
        let g = lc.request_show().unwrap();
        lc.finish_show(&host, g, &enabled()).unwrap();
        assert!(lc.is_visible());
    }

    #[test]
    fn show_after_the_recording_ended_opens_nothing() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        lc.begin();
        lc.hide(&host);
        let g = lc.request_show().unwrap();
        lc.end(&host);
        host.take();
        assert_eq!(lc.finish_show(&host, g, &enabled()), Err(NO_RECORDING.to_string()));
        assert!(host.take().is_empty());
    }

    #[test]
    fn speak_session_without_a_recording_opens_and_closes_the_widget() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let t = lc.speak_begin().expect("opens for speak");
        lc.speak_finish(&host, t, &enabled());
        assert_eq!(host.take(), ["open reload=true", "notify visible=true recording=false tray=true"]);
        assert!(lc.is_visible());
        // "Show widget" works while speaking.
        lc.hide(&host);
        host.take();
        let g = lc.request_show().expect("speak session counts");
        lc.finish_show(&host, g, &enabled()).unwrap();
        assert!(lc.is_visible());
        host.take();
        // Speak off, no recording: closed.
        lc.speak_end(&host);
        assert_eq!(host.take(), ["close_window", "notify visible=false recording=false tray=true"]);
        assert!(!lc.is_visible());
        assert_eq!(lc.request_show(), None);
    }

    #[test]
    fn widget_stays_while_speak_runs_and_recording_ends_and_vice_versa() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let g = lc.begin();
        lc.finish_start(&host, g, &enabled());
        // Speak starts during a recording: the window is already there.
        assert_eq!(lc.speak_begin(), None);
        host.take();
        // The recording ends while speaking: the window stays.
        lc.end(&host);
        assert_eq!(host.take(), ["notify visible=true recording=false tray=false"]);
        assert!(lc.is_visible());
        // Speak goes off: now it closes.
        lc.speak_end(&host);
        assert_eq!(host.take(), ["close_window", "notify visible=false recording=false tray=true"]);

        // Speak off during a recording: the recording keeps it.
        let g = lc.begin();
        lc.finish_start(&host, g, &enabled());
        let _ = lc.speak_begin();
        host.take();
        lc.speak_end(&host);
        assert_eq!(host.take(), ["notify visible=true recording=true tray=true"]);
        assert!(lc.is_visible());
    }

    #[test]
    fn speak_open_that_lost_the_race_opens_nothing() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let t = lc.speak_begin().unwrap();
        lc.speak_end(&host);
        host.take();
        lc.speak_finish(&host, t, &enabled());
        assert!(host.take().is_empty(), "speak already off: no window");
        // Widget turned off in the settings: speak does not force it open.
        let t = lc.speak_begin().unwrap();
        lc.speak_finish(&host, t, &disabled());
        assert_eq!(host.take(), ["notify visible=false recording=false tray=true"]);
    }

    #[test]
    fn hide_and_turning_the_setting_off() {
        let lc = Lifecycle::new();
        let host = FakeHost::default();
        let g = lc.begin();
        lc.finish_start(&host, g, &enabled());
        host.take();

        lc.disabled(&host);
        assert_eq!(host.take(), ["hide_window", "notify visible=false recording=true tray=true"]);
        // Already hidden: nothing more to do.
        lc.disabled(&host);
        assert!(host.take().is_empty());
    }

    #[test]
    fn visibility_reports_a_speak_session() {
        let mut v = Visibility::new();
        assert!(!v.is_speak());
        v.begin_speak();
        v.hide();
        assert!(v.is_speak() && !v.visible() && !v.is_recording(), "hidden with ✕, speak only");
        assert!(v.show(), "can be shown again for the speak session");
        v.end_speak();
        assert!(!v.is_speak());
    }
}
