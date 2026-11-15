//! Which browsers are currently capturing microphone input (macOS 14+).
//!
//! Core Audio exposes one "process object" per client process
//! (`kAudioHardwarePropertyProcessObjectList`). For each we read
//! `kAudioProcessPropertyIsRunningInput` and `kAudioProcessPropertyBundleID`
//! and keep the ones that belong to a known browser. Browsers capture audio in
//! helper processes (`com.google.Chrome.helper`, ...), which are mapped back to
//! the parent browser bundle id.
//!
//! Safari ambiguity: Safari's media runs in shared WebKit processes
//! (`com.apple.WebKit.GPU`, `com.apple.WebKit.WebContent`, ...). Those
//! processes are also used by every other app that embeds WebKit (Mail,
//! in-app web views, Tauri itself), so they are attributed to Safari only
//! while Safari is running. A WebKit capture from another app while Safari is
//! open is therefore reported as Safari; the detector still needs a Meet
//! window in Safari for 6 s before acting, which bounds the impact.

use super::title::{browser_owns_bundle, BROWSERS};

pub const SAFARI: &str = "com.apple.Safari";
const WEBKIT_PREFIX: &str = "com.apple.WebKit.";

/// Map a Core Audio process bundle id to the known browser it belongs to.
///
/// Matching is case-insensitive because helper bundle ids do not always keep
/// the parent's casing (Arc's helper is `company.thebrowser.browser.helper`).
pub fn map_to_browser(process_bundle_id: &str, safari_running: bool) -> Option<&'static str> {
    if process_bundle_id.is_empty() {
        return None;
    }
    let lower = process_bundle_id.to_ascii_lowercase();
    if let Some((id, _)) = BROWSERS
        .iter()
        .find(|(id, _)| browser_owns_bundle(&id.to_ascii_lowercase(), &lower))
    {
        return Some(id);
    }
    if safari_running && lower.starts_with(&WEBKIT_PREFIX.to_ascii_lowercase()) {
        return Some(SAFARI);
    }
    None
}

/// Deduplicated, sorted browser bundle ids for the given capturing processes.
pub fn browsers_from_processes<'a>(
    capturing_bundle_ids: impl IntoIterator<Item = &'a str>,
    safari_running: bool,
) -> Vec<String> {
    let mut out: Vec<String> = capturing_bundle_ids
        .into_iter()
        .filter_map(|b| map_to_browser(b, safari_running))
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// True when any process bundle id is a shared WebKit process.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn has_webkit(ids: &[String]) -> bool {
    ids.iter()
        .any(|b| b.to_ascii_lowercase().starts_with(&WEBKIT_PREFIX.to_ascii_lowercase()))
}

/// Browser bundle ids (parent ids, deduplicated) whose processes are currently
/// running audio input. Processes whose properties cannot be read (for example
/// because they exited mid-enumeration) are skipped.
#[cfg(target_os = "macos")]
pub fn browser_processes_using_mic() -> Result<Vec<String>, String> {
    use cidre::core_audio as ca;

    let processes = ca::Process::list()
        .map_err(|e| format!("Core Audio process list unavailable: {e:?}"))?;

    let capturing: Vec<String> = processes
        .iter()
        .filter(|p| p.is_running_input().unwrap_or(false))
        // `bundle_id()` returns a +1 CFString owned by `arc::R`; it is released on drop.
        .filter_map(|p| p.bundle_id().ok().map(|s| s.to_string()))
        .collect();

    let safari_running = has_webkit(&capturing) && is_app_running(SAFARI);
    Ok(browsers_from_processes(
        capturing.iter().map(String::as_str),
        safari_running,
    ))
}

#[cfg(not(target_os = "macos"))]
pub fn browser_processes_using_mic() -> Result<Vec<String>, String> {
    Ok(Vec::new())
}

/// True when an app with this bundle id is running (NSRunningApplication).
#[cfg(target_os = "macos")]
pub(crate) fn is_app_running(bundle_id: &str) -> bool {
    use cidre::{ns, objc};
    // Called from blocking worker threads without an autorelease pool.
    objc::ar_pool(|| {
        let id = ns::String::with_str(bundle_id);
        !ns::RunningApp::with_bundle_id(&id).is_empty()
    })
}

/// Async wrapper: runs the Core Audio queries on a blocking thread.
pub async fn browser_processes_using_mic_async() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(browser_processes_using_mic)
        .await
        .map_err(|e| format!("mic source task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_bundle_maps_to_browser() {
        assert_eq!(map_to_browser("com.google.Chrome.helper", false), Some("com.google.Chrome"));
        assert_eq!(
            map_to_browser("com.google.Chrome.helper.Renderer", false),
            Some("com.google.Chrome")
        );
        assert_eq!(map_to_browser("com.google.Chrome", false), Some("com.google.Chrome"));
        assert_eq!(
            map_to_browser("com.microsoft.edgemac.helper", false),
            Some("com.microsoft.edgemac")
        );
        assert_eq!(
            map_to_browser("company.thebrowser.browser.helper", false),
            Some("company.thebrowser.Browser")
        );
        assert_eq!(map_to_browser("com.brave.Browser.helper", false), Some("com.brave.Browser"));
        assert_eq!(
            map_to_browser("org.chromium.Chromium.helper", false),
            Some("org.chromium.Chromium")
        );
    }

    #[test]
    fn non_browser_processes_filtered() {
        assert_eq!(map_to_browser("us.zoom.xos", false), None);
        assert_eq!(map_to_browser("com.google.ChromeX", false), None);
        assert_eq!(map_to_browser("", true), None);
        assert_eq!(map_to_browser("com.apple.Safarix", false), None);
        let out = browsers_from_processes(
            ["us.zoom.xos", "com.google.Chrome.helper", "com.google.Chrome", "com.brave.Browser.helper"],
            false,
        );
        assert_eq!(out, vec!["com.brave.Browser".to_string(), "com.google.Chrome".to_string()]);
    }

    #[test]
    fn webkit_maps_to_safari_only_when_safari_running() {
        assert_eq!(map_to_browser("com.apple.WebKit.GPU", true), Some(SAFARI));
        assert_eq!(map_to_browser("com.apple.WebKit.WebContent", true), Some(SAFARI));
        assert_eq!(map_to_browser("com.apple.WebKit.GPU", false), None);
        assert_eq!(map_to_browser("com.apple.Safari", false), Some(SAFARI));
    }

    #[test]
    fn webkit_detection() {
        assert!(has_webkit(&["com.apple.WebKit.GPU".to_string()]));
        assert!(!has_webkit(&["com.google.Chrome.helper".to_string()]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn smoke_mic_source() {
        use cidre::core_audio as ca;
        let procs = ca::Process::list().expect("process list");
        let capturing = procs.iter().filter(|p| p.is_running_input().unwrap_or(false)).count();
        let with_bundle = procs.iter().filter(|p| p.bundle_id().is_ok()).count();
        println!(
            "mic smoke: process_objects={} with_bundle_id={} capturing_input_any_app={}",
            procs.len(),
            with_bundle,
            capturing
        );
        let r = browser_processes_using_mic();
        match r {
            Ok(v) => println!("mic smoke: browsers capturing input = {}", v.len()),
            Err(_) => println!("mic smoke: error reading Core Audio process list"),
        }
    }
}
