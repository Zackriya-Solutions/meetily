//! Browser window titles (macOS) via `CGWindowListCopyWindowInfo`.
//!
//! Only the window list is read, never pixels. `kCGWindowName` is empty (or
//! absent) unless the app has the Screen Recording permission. Window titles
//! may contain private meeting names: never log them or put them in errors.

use super::detector::WindowInfo;
use super::title::BROWSERS;

/// One raw entry of the window list, before filtering.
#[derive(Clone, PartialEq, Eq)]
pub struct RawWindow {
    pub pid: i32,
    pub layer: i64,
    pub title: String,
    /// `kCGWindowNumber`: id usable with `screencapture -l`.
    pub window_id: u32,
    /// `kCGWindowIsOnscreen` (absent for minimized / other-space windows).
    pub on_screen: bool,
}

/// True when `bundle_id` is one of the known browsers (exact match: helper
/// processes do not own top-level windows).
pub fn is_browser_bundle(bundle_id: &str) -> bool {
    BROWSERS.iter().any(|(id, _)| *id == bundle_id)
}

/// Keep normal (layer 0) windows with a non-empty title whose owner is a known
/// browser. `bundle_of` resolves an owner pid to its bundle id; it is called
/// only for layer-0 titled windows and at most once per pid.
pub fn filter_browser_windows(
    raw: impl IntoIterator<Item = RawWindow>,
    mut bundle_of: impl FnMut(i32) -> Option<String>,
) -> Vec<WindowInfo> {
    let mut cache: std::collections::HashMap<i32, Option<String>> = Default::default();
    let mut out = Vec::new();
    for w in raw {
        if w.layer != 0 || w.title.trim().is_empty() {
            continue;
        }
        let bundle = cache.entry(w.pid).or_insert_with(|| bundle_of(w.pid));
        if let Some(b) = bundle.as_deref() {
            if is_browser_bundle(b) {
                out.push(WindowInfo {
                    bundle_id: b.to_string(),
                    title: w.title,
                    window_id: w.window_id,
                    on_screen: w.on_screen,
                });
            }
        }
    }
    out
}

/// Read every window of the session (on- and off-screen, desktop elements
/// excluded) as raw entries.
#[cfg(target_os = "macos")]
pub fn raw_windows() -> Result<Vec<RawWindow>, String> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_graphics::window::{
        copy_window_info, kCGNullWindowID, kCGWindowLayer, kCGWindowListExcludeDesktopElements,
        kCGWindowIsOnscreen, kCGWindowListOptionAll, kCGWindowName, kCGWindowNumber,
        kCGWindowOwnerPID,
    };

    // Create rule: `copy_window_info` wraps the +1 array, released on drop.
    let array = copy_window_info(
        kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    )
    .ok_or_else(|| "window list unavailable".to_string())?;

    // The key statics are CoreGraphics constants: wrap under the get rule (no release).
    let (k_pid, k_layer, k_name, k_number, k_onscreen) = unsafe {
        (
            CFString::wrap_under_get_rule(kCGWindowOwnerPID),
            CFString::wrap_under_get_rule(kCGWindowLayer),
            CFString::wrap_under_get_rule(kCGWindowName),
            CFString::wrap_under_get_rule(kCGWindowNumber),
            CFString::wrap_under_get_rule(kCGWindowIsOnscreen),
        )
    };

    let mut out = Vec::with_capacity(array.len() as usize);
    for item in array.iter() {
        let ptr = *item;
        if ptr.is_null() {
            continue;
        }
        // Array items are borrowed from the array: get rule (retain + release on drop).
        let dict: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(ptr as _) };

        let number = |key: &CFString| -> Option<i64> {
            dict.find(key)
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_i64())
        };
        let Some(pid) = number(&k_pid) else { continue };
        let layer = number(&k_layer).unwrap_or(-1);
        let title = dict
            .find(&k_name)
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let window_id = number(&k_number).unwrap_or(0).max(0) as u32;
        let on_screen = dict
            .find(&k_onscreen)
            .and_then(|v| v.downcast::<CFBoolean>())
            .map(bool::from)
            .unwrap_or(false);
        out.push(RawWindow { pid: pid as i32, layer, title, window_id, on_screen });
    }
    Ok(out)
}

#[cfg(not(target_os = "macos"))]
pub fn raw_windows() -> Result<Vec<RawWindow>, String> {
    Ok(Vec::new())
}

/// Bundle id of the app owning `pid` (NSRunningApplication).
#[cfg(target_os = "macos")]
fn bundle_id_of_pid(pid: i32) -> Option<String> {
    use cidre::{ns, objc};
    // Called from blocking worker threads without an autorelease pool: drain
    // anything autoreleased and convert to a Rust String inside the pool.
    objc::ar_pool(|| {
        ns::RunningApp::with_pid(pid)
            .and_then(|app| app.bundle_id())
            .map(|s| s.to_string())
    })
}

/// Normal browser windows (on- and off-screen) with their titles. Titles are
/// empty without the Screen Recording permission, so such windows are dropped.
#[cfg(target_os = "macos")]
pub fn list_browser_windows() -> Result<Vec<WindowInfo>, String> {
    Ok(filter_browser_windows(raw_windows()?, bundle_id_of_pid))
}

#[cfg(not(target_os = "macos"))]
pub fn list_browser_windows() -> Result<Vec<WindowInfo>, String> {
    Ok(Vec::new())
}

/// Async wrapper: runs the window-list query on a blocking thread.
pub async fn list_browser_windows_async() -> Result<Vec<WindowInfo>, String> {
    tokio::task::spawn_blocking(list_browser_windows)
        .await
        .map_err(|e| format!("window source task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "com.google.Chrome";

    fn raw(pid: i32, layer: i64, title: &str) -> RawWindow {
        RawWindow { pid, layer, title: title.into(), window_id: pid as u32 * 100, on_screen: true }
    }

    fn owners(pid: i32) -> Option<String> {
        match pid {
            1 => Some(CHROME.into()),
            2 => Some("com.apple.Safari".into()),
            3 => Some("com.apple.finder".into()),
            4 => Some("com.google.Chrome.helper".into()),
            _ => None,
        }
    }

    #[test]
    fn keeps_titled_layer0_browser_windows() {
        let out = filter_browser_windows(
            vec![raw(1, 0, "Meet - abc-defg-hij"), raw(2, 0, "Start Page")],
            owners,
        );
        assert_eq!(
            out,
            vec![
                WindowInfo {
                    bundle_id: CHROME.into(),
                    title: "Meet - abc-defg-hij".into(),
                    window_id: 100,
                    on_screen: true,
                },
                WindowInfo {
                    bundle_id: "com.apple.Safari".into(),
                    title: "Start Page".into(),
                    window_id: 200,
                    on_screen: true,
                },
            ]
        );
    }

    #[test]
    fn drops_non_browser_untitled_and_non_normal_windows() {
        let out = filter_browser_windows(
            vec![
                raw(3, 0, "Documents"),       // not a browser
                raw(4, 0, "helper window"),   // helper bundle, not the browser
                raw(1, 25, "status item"),    // not layer 0
                raw(1, 0, ""),                // no title (no permission)
                raw(1, 0, "   "),             // blank title
                raw(9, 0, "unknown owner"),   // pid without app
            ],
            owners,
        );
        assert!(out.is_empty());
    }

    #[test]
    fn resolves_each_pid_once() {
        let mut calls = 0;
        let out = filter_browser_windows(
            vec![raw(1, 0, "a"), raw(1, 0, "b"), raw(1, 3, "c")],
            |pid| {
                calls += 1;
                owners(pid)
            },
        );
        assert_eq!(out.len(), 2);
        assert_eq!(calls, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn smoke_window_source() {
        let raw = raw_windows().expect("window list");
        let layer0 = raw.iter().filter(|w| w.layer == 0).count();
        let titled = raw.iter().filter(|w| w.layer == 0 && !w.title.is_empty()).count();
        // Browser-owned layer-0 windows regardless of title: separates a missing
        // permission (titles empty) from a broken pid -> bundle id lookup.
        let browser_any = raw
            .iter()
            .filter(|w| w.layer == 0)
            .filter(|w| bundle_id_of_pid(w.pid).map_or(false, |b| is_browser_bundle(&b)))
            .count();
        let browser_windows = list_browser_windows().expect("browser windows").len();
        println!(
            "window smoke: raw={} layer0={} layer0_titled={} browser_layer0={} browser_titled={} screen_recording={}",
            raw.len(),
            layer0,
            titled,
            browser_any,
            browser_windows,
            super::super::permission::screen_recording_permission()
        );
    }
}
