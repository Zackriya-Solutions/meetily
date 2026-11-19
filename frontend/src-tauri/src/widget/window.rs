//! The `recording-widget` window: geometry rules, the Rust-owned visibility
//! state, and window creation. AppKit calls sit behind [`NativeWindow`] so the
//! rules stay testable; they are real on macOS only.

use std::sync::Mutex;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use super::settings::{WidgetSettings, MAX_WIDTH, MIN_WIDTH};

pub const WIDGET_LABEL: &str = "recording-widget";
/// Route of the widget page (static export: `widget.html`).
pub const WIDGET_ROUTE: &str = "widget";
/// Upper bound for the auto height (the page sets the height itself).
pub const MAX_HEIGHT: f64 = 320.0;

/// Logical-point rectangle on the virtual desktop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

pub const MARGIN: f64 = 16.0;
pub const COLLAPSED_HEIGHT: f64 = 44.0;
pub const EXPANDED_HEIGHT: f64 = 120.0;

/// Top-right of the main screen's work area, `MARGIN` points in.
pub fn default_position(main_work_area: Rect, width: f64) -> (f64, f64) {
    (
        main_work_area.x + main_work_area.width - width - MARGIN,
        main_work_area.y + MARGIN,
    )
}

/// The saved position when the centre of the collapsed bar is still on a
/// connected screen; otherwise the default position.
pub fn restore_position(
    saved: Option<(f64, f64)>,
    width: f64,
    screens: &[Rect],
    main_work_area: Rect,
) -> (f64, f64) {
    match saved {
        Some((x, y))
            if screens
                .iter()
                .any(|s| s.contains(x + width / 2.0, y + COLLAPSED_HEIGHT / 2.0)) =>
        {
            (x, y)
        }
        _ => default_position(main_work_area, width),
    }
}

/// "Hidden for this recording", owned by Rust and broadcast on change.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Visibility {
    recording: bool,
    hidden: bool,
}

impl Visibility {
    pub const fn new() -> Self {
        Self { recording: false, hidden: false }
    }

    /// Every new recording shows the widget again (when enabled).
    pub fn begin_recording(&mut self, enabled: bool) {
        self.recording = true;
        self.hidden = !enabled;
    }

    /// ✕: hidden for the current recording only.
    pub fn hide(&mut self) {
        self.hidden = true;
    }

    /// "Show widget" / tray: false when no recording is active.
    pub fn show(&mut self) -> bool {
        if self.recording {
            self.hidden = false;
        }
        self.recording
    }

    pub fn end_recording(&mut self) {
        self.recording = false;
        self.hidden = false;
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    pub fn visible(&self) -> bool {
        self.recording && !self.hidden
    }
}

static VISIBILITY: Mutex<Visibility> = Mutex::new(Visibility::new());

pub fn with_visibility<T>(f: impl FnOnce(&mut Visibility) -> T) -> T {
    let mut guard = VISIBILITY.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Window behaviour Tauri does not expose. Real on macOS, a no-op (or the
/// plain Tauri call) elsewhere.
pub trait NativeWindow {
    /// Join every Space and sit over full-screen apps at the floating level.
    fn float_over_fullscreen(&self);
    /// Bring the window to the front without making it key or activating
    /// Meetily (Tauri's `show()` makes the window key).
    fn order_front_without_focus(&self);
}

pub struct TauriNativeWindow<'a, R: Runtime>(pub &'a WebviewWindow<R>);

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc 0.2 macros check a `cargo-clippy` feature
mod appkit {
    use objc::runtime::Object;
    use objc::{msg_send, sel, sel_impl};

    // NSWindowCollectionBehavior / NSWindowLevel values from AppKit.
    const CAN_JOIN_ALL_SPACES: u64 = 1 << 0;
    const MOVE_TO_ACTIVE_SPACE: u64 = 1 << 1;
    const FULL_SCREEN_PRIMARY: u64 = 1 << 7;
    const FULL_SCREEN_AUXILIARY: u64 = 1 << 8;
    const FULL_SCREEN_NONE: u64 = 1 << 9;
    /// Bits AppKit rejects (with an exception) next to the ones we set.
    const CONFLICTING: u64 = MOVE_TO_ACTIVE_SPACE | FULL_SCREEN_PRIMARY | FULL_SCREEN_NONE;
    const FLOATING_WINDOW_LEVEL: i64 = 3;

    /// SAFETY: `ns_window` is a live NSWindow pointer; call on the main thread.
    pub unsafe fn float_over_fullscreen(ns_window: usize) {
        let window = ns_window as *mut Object;
        let behavior: u64 = msg_send![window, collectionBehavior];
        let behavior = (behavior & !CONFLICTING) | CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY;
        let _: () = msg_send![window, setCollectionBehavior: behavior];
        let _: () = msg_send![window, setLevel: FLOATING_WINDOW_LEVEL];
    }

    /// SAFETY: as above.
    pub unsafe fn order_front_regardless(ns_window: usize) {
        let window = ns_window as *mut Object;
        let _: () = msg_send![window, orderFrontRegardless];
    }
}

impl<R: Runtime> TauriNativeWindow<'_, R> {
    #[cfg(target_os = "macos")]
    fn on_main(&self, f: unsafe fn(usize)) {
        let Ok(ptr) = self.0.ns_window() else {
            log::warn!("Recording widget: native window unavailable");
            return;
        };
        let ptr = ptr as usize;
        let window = self.0.clone();
        let result = self.0.run_on_main_thread(move || {
            // The window may have been destroyed before this ran.
            if window.is_visible().is_ok() {
                unsafe { f(ptr) }
            }
        });
        if let Err(e) = result {
            log::warn!("Recording widget: main-thread call failed: {}", e);
        }
    }
}

impl<R: Runtime> NativeWindow for TauriNativeWindow<'_, R> {
    fn float_over_fullscreen(&self) {
        #[cfg(target_os = "macos")]
        self.on_main(appkit::float_over_fullscreen);
    }

    fn order_front_without_focus(&self) {
        #[cfg(target_os = "macos")]
        self.on_main(appkit::order_front_regardless);
        #[cfg(not(target_os = "macos"))]
        if let Err(e) = self.0.show() {
            log::warn!("Recording widget: show failed: {}", e);
        }
    }
}

fn logical_rect(position: &tauri::PhysicalPosition<i32>, size: &tauri::PhysicalSize<u32>, scale: f64) -> Rect {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    Rect {
        x: position.x as f64 / scale,
        y: position.y as f64 / scale,
        width: size.width as f64 / scale,
        height: size.height as f64 / scale,
    }
}

/// Where to open: the saved position if still on a connected screen, else the
/// top-right of the main screen.
fn placement<R: Runtime>(app: &AppHandle<R>, settings: &WidgetSettings, width: f64) -> (f64, f64) {
    let monitors = app.available_monitors().unwrap_or_default();
    let screens: Vec<Rect> = monitors
        .iter()
        .map(|m| logical_rect(m.position(), m.size(), m.scale_factor()))
        .collect();
    let main = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| logical_rect(&m.work_area().position, &m.work_area().size, m.scale_factor()))
        .or_else(|| screens.first().copied())
        .unwrap_or(Rect { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 });
    let saved = settings.widget_x.zip(settings.widget_y);
    restore_position(saved, width, &screens, main)
}

/// Logical `(x, y, width)` of the widget window, for saving.
pub fn geometry<R: Runtime>(window: &WebviewWindow<R>) -> Option<(f64, f64, f64)> {
    let scale = window.scale_factor().ok()?;
    let position = window.outer_position().ok()?.to_logical::<f64>(scale);
    let size = window.inner_size().ok()?.to_logical::<f64>(scale);
    Some((position.x, position.y, size.width))
}

/// Show the widget without focusing it, creating the window when needed.
/// `reload`: an existing window reloads so it reads the new recording's snapshot.
pub fn open<R: Runtime>(app: &AppHandle<R>, settings: &WidgetSettings, reload: bool) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(WIDGET_LABEL) {
        if reload {
            let _ = window.eval("window.location.reload()");
        }
        TauriNativeWindow(&window).order_front_without_focus();
        return Ok(());
    }

    let width = settings.effective_width();
    let height = if settings.widget_show_translation { EXPANDED_HEIGHT } else { COLLAPSED_HEIGHT };
    let (x, y) = placement(app, settings, width);

    let window = WebviewWindowBuilder::new(app, WIDGET_LABEL, WebviewUrl::App(WIDGET_ROUTE.into()))
        .title("Meetily recording")
        .inner_size(width, height)
        .min_inner_size(MIN_WIDTH, COLLAPSED_HEIGHT)
        .max_inner_size(MAX_WIDTH, MAX_HEIGHT)
        .position(x, y)
        .resizable(true)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .content_protected(true)
        .focused(false)
        .visible(false)
        .build()?;

    let native = TauriNativeWindow(&window);
    native.float_over_fullscreen();
    native.order_front_without_focus();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Rect = Rect { x: 0.0, y: 25.0, width: 1512.0, height: 920.0 };
    const SECOND: Rect = Rect { x: 1512.0, y: -200.0, width: 1920.0, height: 1080.0 };

    #[test]
    fn default_position_top_right_with_margin() {
        assert_eq!(default_position(MAIN, 360.0), (1512.0 - 360.0 - 16.0, 25.0 + 16.0));
        assert_eq!(default_position(SECOND, 500.0), (1512.0 + 1920.0 - 500.0 - 16.0, -200.0 + 16.0));
    }

    #[test]
    fn position_restored_only_on_connected_screen() {
        let both = [MAIN, SECOND];
        let default = default_position(MAIN, 360.0);
        // On the second screen while it is connected: kept.
        assert_eq!(restore_position(Some((2000.0, 100.0)), 360.0, &both, MAIN), (2000.0, 100.0));
        // The second screen was unplugged: back to the default on the main screen.
        assert_eq!(restore_position(Some((2000.0, 100.0)), 360.0, &[MAIN], MAIN), default);
        // Mostly off every screen (bar centre outside): default.
        assert_eq!(restore_position(Some((-300.0, 100.0)), 360.0, &both, MAIN), default);
        // Never saved: default.
        assert_eq!(restore_position(None, 360.0, &both, MAIN), default);
        // No screens reported: default.
        assert_eq!(restore_position(Some((10.0, 40.0)), 360.0, &[], MAIN), default);
        // Saved on the main screen: kept.
        assert_eq!(restore_position(Some((10.0, 40.0)), 360.0, &both, MAIN), (10.0, 40.0));
    }

    #[test]
    fn hidden_flag_resets_on_new_recording() {
        let mut v = Visibility::new();
        assert!(!v.visible());
        assert!(!v.show(), "nothing to show outside a recording");
        assert!(!v.visible());

        v.begin_recording(true);
        assert!(v.visible());
        v.hide();
        assert!(!v.visible());
        assert!(v.show());
        assert!(v.visible());
        v.hide();
        v.end_recording();
        assert!(!v.visible() && !v.is_recording());

        // Hidden last time: the next recording shows it again.
        v.begin_recording(true);
        assert!(v.visible());

        // Disabled in settings: starts hidden, but "Show widget" still works.
        v.end_recording();
        v.begin_recording(false);
        assert!(!v.visible());
        assert!(v.show());
        assert!(v.visible());
    }
}
