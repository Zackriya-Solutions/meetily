//! Manual screenshot capture (macOS `screencapture`).
//!
//! The user presses a button; nothing is captured automatically and the image
//! never leaves the device. Window titles are only parsed to find the Meet
//! window and are never logged. External processes run in async tasks, never on
//! the audio threads.

use super::store::{self, AttachmentItem, AttachmentKind};
use crate::meeting_detect::{parse_meet_title, WindowInfo};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const ERR_NO_RECORDING: &str = "Start a recording to take screenshots";
pub const ERR_NO_PERMISSION: &str =
    "Allow Meetily to record the screen in System Settings → Privacy & Security → Screen Recording";
pub const ERR_MACOS_ONLY: &str = "Screenshots are available on macOS only";
pub const NOTE_MINIMIZED: &str = "Meet window is minimized; captured the full screen";

/// Window and full-screen captures finish at once.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);
/// Region mode waits for the user to drag a selection.
pub const REGION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Auto,
    MeetWindow,
    Region,
    FullScreen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    Window(u32),
    Region,
    FullScreen { note: Option<String> },
}

/// Decide what to capture. `windows` are in front-to-back order.
pub fn choose_target(
    mode: CaptureMode,
    windows: &[WindowInfo],
    detected_code: Option<&str>,
) -> CaptureTarget {
    match mode {
        CaptureMode::Region => return CaptureTarget::Region,
        CaptureMode::FullScreen => return CaptureTarget::FullScreen { note: None },
        CaptureMode::Auto | CaptureMode::MeetWindow => {}
    }
    let meet: Vec<(&WindowInfo, Option<String>)> = windows
        .iter()
        .filter_map(|w| parse_meet_title(&w.bundle_id, &w.title).map(|m| (w, m.code)))
        .collect();
    let on_screen: Vec<_> = meet.iter().filter(|(w, _)| w.on_screen).collect();
    let chosen = detected_code
        .and_then(|c| on_screen.iter().find(|(_, code)| code.as_deref() == Some(c)))
        .or_else(|| on_screen.first());
    match chosen {
        Some((w, _)) => CaptureTarget::Window(w.window_id),
        None if !meet.is_empty() => CaptureTarget::FullScreen { note: Some(NOTE_MINIMIZED.into()) },
        None => CaptureTarget::FullScreen { note: None },
    }
}

/// Arguments for `screencapture`; always silent (`-x`).
pub fn screencapture_args(target: &CaptureTarget, out: &Path) -> Vec<String> {
    let mut args = vec!["-x".to_string()];
    match target {
        CaptureTarget::Window(id) => {
            args.push("-o".into()); // no window shadow
            args.push(format!("-l{id}"));
        }
        CaptureTarget::Region => args.push("-i".into()),
        CaptureTarget::FullScreen { .. } => {}
    }
    args.push(out.to_string_lossy().into_owned());
    args
}

fn source_of(target: &CaptureTarget) -> &'static str {
    match target {
        CaptureTarget::Window(_) => "meet_window",
        CaptureTarget::Region => "region",
        CaptureTarget::FullScreen { .. } => "full_screen",
    }
}

/// Everything `capture` needs from the outside world, so tests use a fake.
#[async_trait::async_trait]
pub trait CaptureEnv: Send + Sync {
    /// Folder and active (pause-excluded) seconds of the current recording.
    fn current_recording(&self) -> Option<(PathBuf, f64)>;
    fn has_permission(&self) -> bool;
    /// Browser windows, front to back.
    async fn windows(&self) -> Result<Vec<WindowInfo>, String>;
    async fn detected_code(&self) -> Option<String>;
    /// Runs `screencapture` with `args`; Ok when it exits successfully.
    async fn run_screencapture(&self, args: Vec<String>, timeout: Duration) -> Result<(), String>;
}

/// Takes a screenshot of the current recording. `Ok(None)`: the user cancelled
/// the region selection (no file, nothing added).
pub async fn capture(env: &dyn CaptureEnv, mode: CaptureMode) -> Result<Option<AttachmentItem>, String> {
    if !env.has_permission() {
        return Err(ERR_NO_PERMISSION.to_string());
    }
    // Folder and time come only from the recording manager, read once up front
    // so a long region selection does not shift `audio_time`.
    let (folder, audio_time) = env.current_recording().ok_or_else(|| ERR_NO_RECORDING.to_string())?;

    let target = if matches!(mode, CaptureMode::Auto | CaptureMode::MeetWindow) {
        let windows = env.windows().await?;
        let code = env.detected_code().await;
        choose_target(mode, &windows, code.as_deref())
    } else {
        choose_target(mode, &[], None)
    };

    let dir = folder.join("attachments");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to prepare attachments folder: {e}"))?;
    let tmp = dir.join(format!(".capture-{}.png", uuid::Uuid::new_v4()));
    let timeout = if target == CaptureTarget::Region { REGION_TIMEOUT } else { CAPTURE_TIMEOUT };

    let result = env.run_screencapture(screencapture_args(&target, &tmp), timeout).await;
    let bytes = std::fs::read(&tmp);
    let _ = std::fs::remove_file(&tmp);
    result?;
    let bytes = match bytes {
        Ok(b) if !b.is_empty() => b,
        // `screencapture -i` cancelled with Esc exits 0 without a file.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && target == CaptureTarget::Region => {
            return Ok(None)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("The screenshot was not created. Check the Screen Recording permission.".into())
        }
        Err(e) => return Err(format!("Failed to read the screenshot: {e}")),
        Ok(_) => return Err("The screenshot was empty".into()),
    };

    let note = match &target {
        CaptureTarget::FullScreen { note } => note.clone(),
        _ => None,
    };
    let id = store::next_id(&folder, AttachmentKind::Screenshot);
    let item = AttachmentItem {
        file: format!("{id}.png"),
        id, // `add` reassigns both if they collide with a concurrent save
        kind: AttachmentKind::Screenshot,
        audio_time,
        created_at: chrono::Utc::now().to_rfc3339(),
        source: Some(source_of(&target).to_string()),
        covers_until: None,
        untranscribed_seconds: None,
        note,
    };
    store::add(&folder, item, &bytes).map(Some)
}

/// Real environment: recording manager, CoreGraphics window list and the
/// `screencapture` binary (macOS).
pub struct RealEnv {
    pub service: std::sync::Arc<crate::meeting_detect::service::Service>,
}

#[async_trait::async_trait]
impl CaptureEnv for RealEnv {
    fn current_recording(&self) -> Option<(PathBuf, f64)> {
        crate::audio::recording_commands::current_recording_folder_and_time()
    }
    fn has_permission(&self) -> bool {
        crate::meeting_detect::screen_recording_permission()
    }
    async fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        crate::meeting_detect::list_browser_windows_async().await
    }
    async fn detected_code(&self) -> Option<String> {
        self.service.current_meeting_code().await
    }
    async fn run_screencapture(&self, args: Vec<String>, timeout: Duration) -> Result<(), String> {
        let mut cmd = tokio::process::Command::new("/usr/sbin/screencapture");
        cmd.args(&args).kill_on_drop(true);
        let status = tokio::time::timeout(timeout, cmd.status())
            .await
            .map_err(|_| "The screenshot timed out".to_string())?
            .map_err(|e| format!("Failed to run screencapture: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("The screenshot failed".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_detect::WindowInfo;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Duration;

    fn win(title: &str, id: u32, on_screen: bool) -> WindowInfo {
        WindowInfo {
            bundle_id: "com.google.Chrome".into(),
            title: title.into(),
            window_id: id,
            on_screen,
        }
    }

    const MEET_A: &str = "Meet - abc-defg-hij - Google Chrome";
    const MEET_B: &str = "Meet - xyz-wxyz-wxy - Google Chrome";

    #[test]
    fn picks_frontmost_onscreen_meet_window_matching_code() {
        let windows = vec![
            win("Docs - Google Chrome", 1, true),
            win(MEET_B, 2, true),
            win(MEET_A, 3, true),
            win(MEET_A, 4, true),
        ];
        assert_eq!(
            choose_target(CaptureMode::Auto, &windows, Some("abc-defg-hij")),
            CaptureTarget::Window(3)
        );
        // No code: the frontmost on-screen Meet window.
        assert_eq!(
            choose_target(CaptureMode::MeetWindow, &windows, None),
            CaptureTarget::Window(2)
        );
        // Code matches only an off-screen window: fall back to the first on-screen one.
        let windows = vec![win(MEET_B, 5, true), win(MEET_A, 6, false)];
        assert_eq!(
            choose_target(CaptureMode::Auto, &windows, Some("abc-defg-hij")),
            CaptureTarget::Window(5)
        );
    }

    #[test]
    fn minimized_meet_falls_back_to_full_screen_with_note() {
        let windows = vec![win("Docs - Google Chrome", 1, true), win(MEET_A, 2, false)];
        let expected = CaptureTarget::FullScreen {
            note: Some("Meet window is minimized; captured the full screen".into()),
        };
        assert_eq!(choose_target(CaptureMode::Auto, &windows, None), expected);
        assert_eq!(choose_target(CaptureMode::MeetWindow, &windows, None), expected);
    }

    #[test]
    fn no_meet_window_captures_full_screen() {
        let windows = vec![win("Docs - Google Chrome", 1, true)];
        let expected = CaptureTarget::FullScreen { note: None };
        assert_eq!(choose_target(CaptureMode::Auto, &windows, None), expected);
        assert_eq!(choose_target(CaptureMode::MeetWindow, &[], None), expected);
        assert_eq!(choose_target(CaptureMode::FullScreen, &windows, None), expected);
    }

    #[test]
    fn region_mode_ignores_windows() {
        let windows = vec![win(MEET_A, 3, true)];
        assert_eq!(
            choose_target(CaptureMode::Region, &windows, Some("abc-defg-hij")),
            CaptureTarget::Region
        );
    }

    #[test]
    fn full_screen_mode_ignores_meet_windows() {
        let windows = vec![win(MEET_A, 3, true)];
        assert_eq!(
            choose_target(CaptureMode::FullScreen, &windows, None),
            CaptureTarget::FullScreen { note: None }
        );
    }

    #[test]
    fn args_per_target() {
        let out = Path::new("/tmp/x.png");
        assert_eq!(
            screencapture_args(&CaptureTarget::Window(42), out),
            vec!["-x", "-o", "-l42", "/tmp/x.png"]
        );
        assert_eq!(
            screencapture_args(&CaptureTarget::Region, out),
            vec!["-x", "-i", "/tmp/x.png"]
        );
        assert_eq!(
            screencapture_args(&CaptureTarget::FullScreen { note: Some("n".into()) }, out),
            vec!["-x", "/tmp/x.png"]
        );
    }

    #[test]
    fn mode_serde_names() {
        let m: CaptureMode = serde_json::from_str("\"meet_window\"").unwrap();
        assert_eq!(m, CaptureMode::MeetWindow);
        let m: CaptureMode = serde_json::from_str("\"full_screen\"").unwrap();
        assert_eq!(m, CaptureMode::FullScreen);
    }

    struct FakeEnv {
        folder: Option<PathBuf>,
        active: f64,
        permission: bool,
        windows: Vec<WindowInfo>,
        code: Option<String>,
        /// Whether the fake screencapture writes the output file.
        writes_file: bool,
        runs: Mutex<Vec<(Vec<String>, Duration)>>,
    }

    impl FakeEnv {
        fn new(folder: &Path) -> Self {
            Self {
                folder: Some(folder.to_path_buf()),
                active: 12.5,
                permission: true,
                windows: vec![win(MEET_A, 7, true)],
                code: Some("abc-defg-hij".into()),
                writes_file: true,
                runs: Mutex::new(vec![]),
            }
        }
    }

    #[async_trait::async_trait]
    impl CaptureEnv for FakeEnv {
        fn current_recording(&self) -> Option<(PathBuf, f64)> {
            self.folder.clone().map(|f| (f, self.active))
        }
        fn has_permission(&self) -> bool {
            self.permission
        }
        async fn windows(&self) -> Result<Vec<WindowInfo>, String> {
            Ok(self.windows.clone())
        }
        async fn detected_code(&self) -> Option<String> {
            self.code.clone()
        }
        async fn run_screencapture(&self, args: Vec<String>, timeout: Duration) -> Result<(), String> {
            if self.writes_file {
                std::fs::write(args.last().unwrap(), b"\x89PNG fake").unwrap();
            }
            self.runs.lock().unwrap().push((args, timeout));
            Ok(())
        }
    }

    #[tokio::test]
    async fn saves_window_capture_into_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let env = FakeEnv::new(dir.path());
        let item = capture(&env, CaptureMode::Auto).await.unwrap().unwrap();
        assert_eq!(item.id, "shot-0001");
        assert_eq!(item.source.as_deref(), Some("meet_window"));
        assert_eq!(item.note, None);
        let runs = env.runs.lock().unwrap();
        assert!(runs[0].0.contains(&"-l7".to_string()));
        assert_eq!(runs[0].1, Duration::from_secs(20));
        let saved = crate::attachments::store::list(dir.path());
        assert_eq!(saved, vec![item.clone()]);
        assert_eq!(
            crate::attachments::store::read_bytes(dir.path(), &item.id).unwrap(),
            b"\x89PNG fake"
        );
        // No temp capture file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("attachments"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains("capture"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn minimized_note_is_saved_on_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = FakeEnv::new(dir.path());
        env.windows = vec![win(MEET_A, 7, false)];
        let item = capture(&env, CaptureMode::Auto).await.unwrap().unwrap();
        assert_eq!(item.source.as_deref(), Some("full_screen"));
        assert_eq!(
            item.note.as_deref(),
            Some("Meet window is minimized; captured the full screen")
        );
    }

    #[tokio::test]
    async fn cancelled_region_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = FakeEnv::new(dir.path());
        env.writes_file = false;
        let out = capture(&env, CaptureMode::Region).await.unwrap();
        assert!(out.is_none());
        assert!(crate::attachments::store::list(dir.path()).is_empty());
        assert_eq!(env.runs.lock().unwrap()[0].1, Duration::from_secs(120));
    }

    #[tokio::test]
    async fn audio_time_excludes_pauses() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = FakeEnv::new(dir.path());
        env.active = 73.25; // active duration reported by the recording manager
        let item = capture(&env, CaptureMode::FullScreen).await.unwrap().unwrap();
        assert_eq!(item.audio_time, 73.25);
    }

    #[tokio::test]
    async fn refuses_without_recording_or_permission() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = FakeEnv::new(dir.path());
        env.folder = None;
        assert_eq!(
            capture(&env, CaptureMode::Auto).await.unwrap_err(),
            "Start a recording to take screenshots"
        );
        let mut env = FakeEnv::new(dir.path());
        env.permission = false;
        assert_eq!(
            capture(&env, CaptureMode::Auto).await.unwrap_err(),
            "Allow Meetily to record the screen in System Settings → Privacy & Security → Screen Recording"
        );
        assert!(env.runs.lock().unwrap().is_empty());
    }
}
