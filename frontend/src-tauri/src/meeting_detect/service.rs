//! Background detection service: polls the OS sources every 3 s, feeds the
//! pure [`Detector`], and turns its decisions into recorder calls and events.
//!
//! All side effects sit behind small traits ([`Sources`], [`Recorder`],
//! [`Events`], [`SettingsSource`]) so the logic is tested with fakes and a
//! caller-supplied clock; the `Real*` types wire them to the app.
//!
//! Events (payloads are camelCase JSON):
//! - `meeting-detected {name, code, mode: "automatic"|"ask"}`
//! - `auto-recording-started {name}`
//! - `auto-recording-cancelled {}` (emitted BEFORE the recording is stopped so
//!   the frontend can ignore the `recording-stopped` that follows)
//! - `meeting-ended {name}`: the frontend runs its normal stop flow
//! - `meeting-detection-paused {reason: "permission"}` once per transition
//!
//! Auto-stop trade-off: Rust only emits `meeting-ended`, because the frontend
//! owns the post-stop flow (save, transcribe, summarize). If no frontend
//! handles it, [`FALLBACK_STOP_AFTER`] later Rust stops the recording itself.
//! That keeps the audio files but the meeting is then not saved to the
//! database, which is what we accept when the app window is closed.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::detector::{Decision, Detector, Mode, Snapshot, WindowInfo};
use super::settings::MeetDetectSettings;

pub const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// After `meeting-ended`, Rust stops the recording itself if it still runs.
pub const FALLBACK_STOP_AFTER: Duration = Duration::from_secs(10);
/// An "ask first" prompt stays confirmable this long.
pub const PENDING_ASK_TTL: Duration = Duration::from_secs(120);
pub const AUTO_START_NOTIFICATION: &str = "Recording your Google Meet — let participants know";

pub const EVENT_DETECTED: &str = "meeting-detected";
pub const EVENT_STARTED: &str = "auto-recording-started";
pub const EVENT_CANCELLED: &str = "auto-recording-cancelled";
pub const EVENT_ENDED: &str = "meeting-ended";
pub const EVENT_PAUSED: &str = "meeting-detection-paused";

#[async_trait]
pub trait Sources: Send + Sync {
    async fn windows(&self) -> Result<Vec<WindowInfo>, String>;
    async fn mic_browsers(&self) -> Result<Vec<String>, String>;
    async fn permission(&self) -> bool;
}

/// Opaque handle of the recording session the detector started (the real
/// recorder stores the session's `Arc<RecordingState>`).
pub type SessionHandle = Arc<dyn std::any::Any + Send + Sync>;

/// A recording the detector started.
pub struct Started {
    pub folder: Option<PathBuf>,
    pub session: SessionHandle,
}

#[async_trait]
pub trait Recorder: Send + Sync {
    /// Starts a recording with default devices.
    async fn start(&self, name: &str) -> Result<Started, String>;
    /// Stops `session` without any frontend involvement, only if it is still the
    /// current recording. Ok(true) when this call stopped it.
    async fn stop(&self, session: &SessionHandle) -> Result<bool, String>;
    /// `session` is still the live recording and nobody has begun stopping it.
    async fn owns(&self, session: &SessionHandle) -> bool;
    /// Any recording is running (manual or the detector's).
    async fn is_recording(&self) -> bool;
}

#[async_trait]
pub trait Events: Send + Sync {
    fn emit(&self, event: &str, payload: Value);
    async fn notify_auto_start(&self);
}

#[async_trait]
pub trait SettingsSource: Send + Sync {
    async fn load(&self) -> Result<MeetDetectSettings, String>;
}

#[derive(Debug, Clone)]
struct Meeting {
    name: String,
    code: Option<String>,
}

struct Pending {
    meeting: Meeting,
    at: Duration,
}

struct Inner {
    detector: Option<(Mode, bool, Detector)>,
    paused_for_permission: bool,
    /// The recording the detector started (or the user confirmed) is running.
    detector_recording: bool,
    session: Option<SessionHandle>,
    folder: Option<PathBuf>,
    current: Option<Meeting>,
    pending: Option<Pending>,
    stop_deadline: Option<Duration>,
    last_now: Duration,
}

pub struct Service {
    sources: Arc<dyn Sources>,
    recorder: Arc<dyn Recorder>,
    events: Arc<dyn Events>,
    settings: Arc<dyn SettingsSource>,
    inner: Mutex<Inner>,
}

impl Service {
    pub fn new(
        sources: Arc<dyn Sources>,
        recorder: Arc<dyn Recorder>,
        events: Arc<dyn Events>,
        settings: Arc<dyn SettingsSource>,
    ) -> Self {
        Self {
            sources,
            recorder,
            events,
            settings,
            inner: Mutex::new(Inner {
                detector: None,
                paused_for_permission: false,
                detector_recording: false,
                session: None,
                folder: None,
                current: None,
                pending: None,
                stop_deadline: None,
                last_now: Duration::ZERO,
            }),
        }
    }

    /// Polling loop; runs until the task is dropped.
    pub async fn run(self: Arc<Self>) {
        let start = tokio::time::Instant::now();
        let mut interval = tokio::time::interval(POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            self.tick(start.elapsed()).await;
        }
    }

    /// One poll. `now` is a monotonic time (any origin, only differences matter).
    pub async fn tick(&self, now: Duration) {
        let settings = match self.settings.load().await {
            Ok(s) => s,
            Err(_) => return, // database not ready yet
        };
        let mut inner = self.inner.lock().await;
        inner.last_now = now;

        if !settings.meet_detect_enabled {
            // Feature off: no polling, and the detector forgets everything,
            // except the state of a recording it started (re-enabling must not
            // start that meeting again).
            if !inner.detector_recording {
                inner.detector = None;
            }
            inner.paused_for_permission = false;
            inner.pending = None;
            return;
        }

        if !self.sources.permission().await {
            if !inner.paused_for_permission {
                inner.paused_for_permission = true;
                self.events.emit(EVENT_PAUSED, json!({ "reason": "permission" }));
            }
            if !inner.detector_recording {
                inner.detector = None;
            }
            inner.pending = None;
            return;
        }
        inner.paused_for_permission = false;

        let running = self.recorder.is_recording().await;
        if inner.detector_recording {
            let ours = match inner.session.clone() {
                Some(session) => self.recorder.owns(&session).await,
                None => false,
            };
            if !ours {
                // Stopped (by the frontend flow, the user, or the fallback), being
                // stopped, or replaced by another recording: no longer ours.
                inner.forget_recording();
                inner.stop_deadline = None;
            }
        }

        // New settings apply in place (the detector keeps its meeting and
        // suppression state) and only once the detector's recording is over, so
        // a mode change never re-prompts for, or cancels, a running recording.
        let mode = settings.mode();
        let auto_stop = settings.meet_auto_stop;
        let recording = inner.detector_recording;
        match inner.detector.as_mut() {
            None => inner.detector = Some((mode, auto_stop, Detector::new(mode, auto_stop))),
            Some((m, a, d)) if (*m != mode || *a != auto_stop) && !recording => {
                d.reconfigure(mode, auto_stop);
                *m = mode;
                *a = auto_stop;
            }
            Some(_) => {}
        }

        // Fallback: the frontend did not stop the recording after `meeting-ended`.
        if let Some(deadline) = inner.stop_deadline {
            if now >= deadline {
                inner.stop_deadline = None;
                if let (true, Some(session)) = (inner.detector_recording, inner.session.clone()) {
                    // Only the session the detector started; never a later recording.
                    match self.recorder.stop(&session).await {
                        Ok(_) => inner.forget_recording(),
                        Err(e) => log::warn!("Meeting detection fallback stop failed: {e}"),
                    }
                }
            }
        }

        let (windows, mic) = match (self.sources.windows().await, self.sources.mic_browsers().await) {
            (Ok(w), Ok(m)) => (w, m),
            _ => return, // transient OS read failure: try again next tick
        };
        let snapshot = Snapshot {
            at: now,
            windows,
            browser_mic_bundle_ids: mic,
            manual_recording: running && !inner.detector_recording,
            detector_recording: inner.detector_recording,
        };
        let decision = match inner.detector.as_mut() {
            Some((_, _, d)) => d.on_snapshot(&snapshot),
            None => Decision::None,
        };

        match decision {
            Decision::None => {}
            Decision::StartRecording { name, code } => {
                let meeting = Meeting { name, code };
                self.events.emit(EVENT_DETECTED, detected_payload(&meeting, "automatic"));
                self.start_locked(&mut inner, meeting).await;
            }
            Decision::AskToRecord { name, code } => {
                let meeting = Meeting { name, code };
                self.events.emit(EVENT_DETECTED, detected_payload(&meeting, "ask"));
                inner.pending = Some(Pending { meeting, at: now });
            }
            Decision::StopRecording => {
                if inner.detector_recording {
                    let name = inner.current.as_ref().map(|m| m.name.clone()).unwrap_or_default();
                    self.events.emit(EVENT_ENDED, json!({ "name": name }));
                    inner.stop_deadline = Some(now + FALLBACK_STOP_AFTER);
                }
            }
        }
    }

    async fn start_locked(&self, inner: &mut Inner, meeting: Meeting) {
        match self.recorder.start(&meeting.name).await {
            Ok(started) => {
                inner.detector_recording = true;
                inner.session = Some(started.session);
                inner.folder = started.folder;
                inner.stop_deadline = None;
                self.events.emit(EVENT_STARTED, json!({ "name": meeting.name }));
                inner.current = Some(meeting);
                self.events.notify_auto_start().await;
            }
            Err(e) => {
                // detector_recording stays false: the detector treats this like a
                // manual stop and suppresses the meeting, so no retry loop.
                log::error!("Auto recording start failed: {e}");
            }
        }
    }

    /// Meeting code of the meeting the detector is recording, if known
    /// (read-only; does not affect detection).
    pub async fn current_meeting_code(&self) -> Option<String> {
        self.inner.lock().await.current.as_ref().and_then(|m| m.code.clone())
    }

    /// "Record" on an ask-first prompt: starts the recording for that meeting.
    pub async fn confirm(&self, code: Option<String>) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let now = inner.last_now;
        let Some(p) = inner.pending.take() else {
            return Err("No meeting is waiting for confirmation".to_string());
        };
        if p.meeting.code != code {
            inner.pending = Some(p);
            return Err("The meeting to confirm does not match".to_string());
        }
        if now.saturating_sub(p.at) > PENDING_ASK_TTL {
            return Err("The recording prompt has expired".to_string());
        }
        self.start_locked(&mut inner, p.meeting).await;
        if inner.detector_recording {
            Ok(())
        } else {
            Err("Failed to start recording".to_string())
        }
    }

    /// Cancel on the auto-start toast: stops the recording the detector started
    /// and deletes its folder (no meeting is saved), and the meeting is not
    /// detected again until it ends. Refused when that recording is no longer
    /// ours to cancel (the user is already stopping/saving it, or it ended).
    /// Only when this call actually stopped the recording is its folder
    /// deleted, `auto-recording-cancelled` emitted and `Ok` returned; otherwise
    /// the folder is kept and an error says why.
    pub async fn cancel_recording(&self) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let (true, Some(session), Some(_)) =
            (inner.detector_recording, inner.session.clone(), inner.current.as_ref())
        else {
            return Err("No automatic recording to cancel".to_string());
        };
        if !self.recorder.owns(&session).await {
            return Err("The recording is already being stopped".to_string());
        }
        let meeting = inner.current.take();
        let folder = inner.folder.take();
        inner.session = None;
        inner.detector_recording = false;
        inner.pending = None;
        inner.stop_deadline = None;

        let result = match self.recorder.stop(&session).await {
            Ok(true) => {
                if let Some(folder) = folder {
                    if let Err(e) = std::fs::remove_dir_all(&folder) {
                        log::warn!("Could not delete the cancelled recording folder: {e}");
                    }
                }
                // Only now: the frontend discards this recording (it handles
                // either order with the `recording-stopped` the stop emitted).
                self.events.emit(EVENT_CANCELLED, json!({}));
                Ok(())
            }
            Ok(false) => {
                log::warn!("The cancelled auto recording was stopped elsewhere; its folder is kept");
                Err("The recording was already being stopped; it was not deleted".to_string())
            }
            Err(e) => {
                log::warn!("Stopping the cancelled auto recording failed: {e}");
                Err(format!("Could not stop the recording ({e}); it was not deleted"))
            }
        };
        if let (Some((_, _, d)), Some(meeting)) = (inner.detector.as_mut(), meeting) {
            d.on_cancelled(meeting.code);
        }
        result
    }

    /// "Not now" on an ask-first prompt: acts on the pending prompt only (never
    /// on a running recording); the meeting is not offered again until it ends.
    pub async fn decline_prompt(&self) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let Some(p) = inner.pending.take() else {
            return Err("No meeting is waiting for confirmation".to_string());
        };
        if let Some((_, _, d)) = inner.detector.as_mut() {
            d.on_cancelled(p.meeting.code);
        }
        Ok(())
    }
}

impl Inner {
    /// The detector's recording is over (stopped by anyone): forget it.
    fn forget_recording(&mut self) {
        self.detector_recording = false;
        self.session = None;
        self.folder = None;
        self.current = None;
    }
}

fn detected_payload(m: &Meeting, mode: &str) -> Value {
    json!({ "name": m.name, "code": m.code, "mode": mode })
}

// ---------------------------------------------------------------------------
// Real wiring
// ---------------------------------------------------------------------------

pub struct RealSources;

#[async_trait]
impl Sources for RealSources {
    async fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        super::list_browser_windows_async().await
    }
    async fn mic_browsers(&self) -> Result<Vec<String>, String> {
        super::browser_processes_using_mic_async().await
    }
    async fn permission(&self) -> bool {
        super::screen_recording_permission_async().await
    }
}

/// Live engine for a meeting started automatically: the saved default from
/// Settings (off unless the user turned it on there). The live bar's
/// pre-recording switch is a one-shot for manual starts only.
fn auto_start_live_engine(
    engine: &crate::audio::transcription::engine_selection::EngineSettings,
) -> Option<crate::audio::transcription::engine_selection::EngineSelection> {
    engine.live_starts_enabled.then(|| engine.live_engine.clone())
}

pub struct RealRecorder {
    pub app: tauri::AppHandle<tauri::Wry>,
}

#[async_trait]
impl Recorder for RealRecorder {
    async fn start(&self, name: &str) -> Result<Started, String> {
        use tauri::Manager;
        let state = self
            .app
            .try_state::<crate::state::AppState>()
            .ok_or_else(|| "Database is not ready".to_string())?;
        let pool = state.db_manager.pool();
        // Same defaults the frontend applies to a manual start.
        let engine = crate::audio::transcription::engine_selection::load_engine_settings(pool).await?;
        let live_engine = auto_start_live_engine(&engine);
        let translation = if live_engine.is_some() {
            Some(
                crate::translation::settings::load_translation_settings(pool)
                    .await?
                    .translation_starts_enabled,
            )
        } else {
            None
        };
        crate::audio::recording_commands::start_recording_with_meeting_name(
            self.app.clone(),
            Some(name.to_string()),
            live_engine,
            translation,
        )
        .await?;
        // Session and folder read under one manager lock: both are this recording's.
        let (state, folder) = crate::audio::recording_commands::current_session()
            .ok_or_else(|| "The recording stopped right after it started".to_string())?;
        Ok(Started { folder, session: state })
    }

    async fn stop(&self, session: &SessionHandle) -> Result<bool, String> {
        let Ok(state) = session.clone().downcast::<crate::audio::RecordingState>() else {
            return Ok(false);
        };
        crate::audio::recording_commands::stop_recording_session(self.app.clone(), &state)
            .await
            .map(|outcome| outcome == crate::audio::recording_commands::StopOutcome::Stopped)
    }

    async fn owns(&self, session: &SessionHandle) -> bool {
        session
            .clone()
            .downcast::<crate::audio::RecordingState>()
            .is_ok_and(|state| crate::audio::recording_commands::is_session_live(&state))
    }

    async fn is_recording(&self) -> bool {
        crate::audio::recording_commands::is_recording().await
    }
}

pub struct RealEvents {
    pub app: tauri::AppHandle<tauri::Wry>,
}

#[async_trait]
impl Events for RealEvents {
    fn emit(&self, event: &str, payload: Value) {
        use tauri::Emitter;
        let _ = self.app.emit(event, payload);
    }

    async fn notify_auto_start(&self) {
        use crate::notifications::{Notification, NotificationPriority, NotificationTimeout, NotificationType};
        use tauri::Manager;
        let state = self.app.state::<crate::notifications::commands::NotificationManagerState<tauri::Wry>>();
        let guard = state.read().await;
        if let Some(manager) = guard.as_ref() {
            // Goes through the manager, so notification preferences and DND apply.
            let n = Notification::new(crate::notifications::types::APP_NAME, AUTO_START_NOTIFICATION, NotificationType::RecordingStarted)
                .with_priority(NotificationPriority::High)
                .with_timeout(NotificationTimeout::Seconds(5));
            if let Err(e) = manager.show_notification(n).await {
                log::warn!("Auto start notification failed: {e}");
            }
        }
    }
}

pub struct RealSettings {
    pub app: tauri::AppHandle<tauri::Wry>,
}

#[async_trait]
impl SettingsSource for RealSettings {
    async fn load(&self) -> Result<MeetDetectSettings, String> {
        use tauri::Manager;
        let state = self
            .app
            .try_state::<crate::state::AppState>()
            .ok_or_else(|| "Database is not ready".to_string())?;
        super::settings::load_meet_detect_settings(state.db_manager.pool()).await
    }
}

/// Builds the real service, registers it as managed state and starts polling.
pub fn start(app: &tauri::AppHandle<tauri::Wry>) {
    use tauri::Manager;
    let service = Arc::new(Service::new(
        Arc::new(RealSources),
        Arc::new(RealRecorder { app: app.clone() }),
        Arc::new(RealEvents { app: app.clone() }),
        Arc::new(RealSettings { app: app.clone() }),
    ));
    // Managed everywhere (the commands take `State<Arc<Service>>`), but polled
    // only on macOS: elsewhere the OS sources are stubs and permission reads
    // false, which would only produce a misleading "paused for permission".
    app.manage(service.clone());
    if cfg!(target_os = "macos") {
        tauri::async_runtime::spawn(service.run());
    } else {
        log::info!("Google Meet detection is macOS only; not polling");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    #[test]
    fn auto_start_follows_the_saved_live_default() {
        use crate::audio::transcription::engine_selection::EngineSettings;
        let mut engine = EngineSettings::defaults();
        assert_eq!(auto_start_live_engine(&engine), None, "off by default");
        engine.live_starts_enabled = true;
        assert_eq!(auto_start_live_engine(&engine), Some(engine.live_engine.clone()));
    }

    const CHROME: &str = "com.google.Chrome";
    const MEET: &str = "Meet - abc-defg-hij - Google Chrome";

    struct FakeSources {
        windows: StdMutex<Vec<WindowInfo>>,
        mic: StdMutex<Vec<String>>,
        permission: AtomicBool,
        polls: AtomicUsize,
    }

    impl FakeSources {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                windows: StdMutex::new(vec![]),
                mic: StdMutex::new(vec![]),
                permission: AtomicBool::new(true),
                polls: AtomicUsize::new(0),
            })
        }
        fn set_meeting(&self, on: bool) {
            *self.windows.lock().unwrap() = if on {
                vec![WindowInfo { bundle_id: CHROME.into(), title: MEET.into(), window_id: 1, on_screen: true }]
            } else {
                vec![]
            };
            *self.mic.lock().unwrap() = if on { vec![format!("{CHROME}.helper")] } else { vec![] };
        }
    }

    #[async_trait]
    impl Sources for FakeSources {
        async fn windows(&self) -> Result<Vec<WindowInfo>, String> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            Ok(self.windows.lock().unwrap().clone())
        }
        async fn mic_browsers(&self) -> Result<Vec<String>, String> {
            Ok(self.mic.lock().unwrap().clone())
        }
        async fn permission(&self) -> bool {
            self.permission.load(Ordering::SeqCst)
        }
    }

    /// `running`: any recording. `current`: id of the recording `start` made
    /// (None for a manual one). `stopping`: someone else began stopping it.
    struct FakeRecorder {
        running: AtomicBool,
        current: StdMutex<Option<u64>>,
        next_id: AtomicUsize,
        stopping: AtomicBool,
        /// `stop` reports "not stopped" (e.g. already stopping) without stopping.
        stop_refuses: AtomicBool,
        /// `stop` returns an error without stopping.
        stop_fails: AtomicBool,
        starts: StdMutex<Vec<String>>,
        stops: AtomicUsize,
        folder: Option<PathBuf>,
        fail_start: AtomicBool,
    }

    impl FakeRecorder {
        fn new(folder: Option<PathBuf>) -> Arc<Self> {
            Arc::new(Self {
                running: AtomicBool::new(false),
                current: StdMutex::new(None),
                next_id: AtomicUsize::new(1),
                stopping: AtomicBool::new(false),
                stop_refuses: AtomicBool::new(false),
                stop_fails: AtomicBool::new(false),
                starts: StdMutex::new(vec![]),
                stops: AtomicUsize::new(0),
                folder,
                fail_start: AtomicBool::new(false),
            })
        }

        fn id_of(session: &SessionHandle) -> u64 {
            *session.clone().downcast::<u64>().unwrap()
        }

        /// The user stopped the detector's recording and started a manual one
        /// between two polls.
        fn replace_with_manual(&self) {
            *self.current.lock().unwrap() = None;
            self.running.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl Recorder for FakeRecorder {
        async fn start(&self, name: &str) -> Result<Started, String> {
            if self.fail_start.load(Ordering::SeqCst) {
                return Err("boom".into());
            }
            self.starts.lock().unwrap().push(name.to_string());
            self.running.store(true, Ordering::SeqCst);
            let id = self.next_id.fetch_add(1, Ordering::SeqCst) as u64;
            *self.current.lock().unwrap() = Some(id);
            Ok(Started { folder: self.folder.clone(), session: Arc::new(id) })
        }
        async fn stop(&self, session: &SessionHandle) -> Result<bool, String> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            if self.stop_refuses.load(Ordering::SeqCst) {
                return Ok(false);
            }
            if self.stop_fails.load(Ordering::SeqCst) {
                return Err("device busy".into());
            }
            let mut current = self.current.lock().unwrap();
            if *current == Some(Self::id_of(session)) {
                *current = None;
                self.running.store(false, Ordering::SeqCst);
                Ok(true)
            } else {
                Ok(false)
            }
        }
        async fn owns(&self, session: &SessionHandle) -> bool {
            self.running.load(Ordering::SeqCst)
                && !self.stopping.load(Ordering::SeqCst)
                && *self.current.lock().unwrap() == Some(Self::id_of(session))
        }
        async fn is_recording(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct FakeEvents {
        events: StdMutex<Vec<(String, Value)>>,
        notified: AtomicUsize,
    }

    impl FakeEvents {
        fn names(&self) -> Vec<String> {
            self.events.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
        }
        fn payload(&self, name: &str) -> Value {
            self.events.lock().unwrap().iter().find(|(n, _)| n == name).unwrap().1.clone()
        }
    }

    #[async_trait]
    impl Events for FakeEvents {
        fn emit(&self, event: &str, payload: Value) {
            self.events.lock().unwrap().push((event.to_string(), payload));
        }
        async fn notify_auto_start(&self) {
            self.notified.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeSettings(StdMutex<MeetDetectSettings>);

    #[async_trait]
    impl SettingsSource for FakeSettings {
        async fn load(&self) -> Result<MeetDetectSettings, String> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    struct Rig {
        svc: Service,
        sources: Arc<FakeSources>,
        recorder: Arc<FakeRecorder>,
        events: Arc<FakeEvents>,
        settings: Arc<FakeSettings>,
    }

    fn rig(folder: Option<PathBuf>) -> Rig {
        let sources = FakeSources::new();
        let recorder = FakeRecorder::new(folder);
        let events = Arc::new(FakeEvents::default());
        let settings = Arc::new(FakeSettings(StdMutex::new(MeetDetectSettings::defaults())));
        let svc = Service::new(sources.clone(), recorder.clone(), events.clone(), settings.clone());
        Rig { svc, sources, recorder, events, settings }
    }

    async fn run_ticks(r: &Rig, from: u64, to: u64) {
        let mut t = from;
        while t <= to {
            r.svc.tick(Duration::from_secs(t)).await;
            t += 3;
        }
    }

    #[tokio::test]
    async fn service_starts_and_stops_via_recorder() {
        let r = rig(None);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;

        assert_eq!(*r.recorder.starts.lock().unwrap(), vec!["Google Meet abc-defg-hij".to_string()]);
        assert_eq!(r.events.names(), vec!["meeting-detected", "auto-recording-started"]);
        assert_eq!(r.events.payload("meeting-detected")["mode"], "automatic");
        assert_eq!(r.events.payload("meeting-detected")["code"], "abc-defg-hij");
        assert_eq!(r.events.payload("auto-recording-started")["name"], "Google Meet abc-defg-hij");
        assert_eq!(r.events.notified.load(Ordering::SeqCst), 1);

        // Meeting over: after 30 s the service asks the frontend to stop.
        r.sources.set_meeting(false);
        run_ticks(&r, 15, 60).await;
        assert!(r.events.names().contains(&"meeting-ended".to_string()));
        assert_eq!(r.events.payload("meeting-ended")["name"], "Google Meet abc-defg-hij");
        // The frontend did not stop it: Rust does, 10 s after meeting-ended.
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 1);
        assert!(!r.recorder.running.load(Ordering::SeqCst));
        assert_eq!(r.recorder.starts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn frontend_stop_prevents_fallback_stop() {
        let r = rig(None);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        r.sources.set_meeting(false);
        // Run until meeting-ended is emitted.
        let mut t = 15;
        while !r.events.names().contains(&"meeting-ended".to_string()) {
            r.svc.tick(Duration::from_secs(t)).await;
            t += 3;
            assert!(t < 100);
        }
        // The frontend stop flow stops the recording itself.
        r.recorder.running.store(false, Ordering::SeqCst);
        run_ticks(&r, t, t + 30).await;
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn manual_recording_is_never_started_over_or_stopped() {
        let r = rig(None);
        r.recorder.running.store(true, Ordering::SeqCst);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 30).await;
        r.sources.set_meeting(false);
        run_ticks(&r, 33, 120).await;
        assert!(r.recorder.starts.lock().unwrap().is_empty());
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 0);
        assert!(!r.events.names().contains(&"meeting-ended".to_string()));
    }

    #[tokio::test]
    async fn permission_revoked_pauses_and_emits() {
        let r = rig(None);
        r.sources.set_meeting(true);
        r.sources.permission.store(false, Ordering::SeqCst);
        run_ticks(&r, 0, 30).await;
        // Paused: emitted once for the transition, nothing polled, nothing started.
        let paused: Vec<_> = r.events.names().into_iter().filter(|n| n == "meeting-detection-paused").collect();
        assert_eq!(paused.len(), 1);
        assert_eq!(r.events.payload("meeting-detection-paused")["reason"], "permission");
        assert_eq!(r.sources.polls.load(Ordering::SeqCst), 0);
        assert!(r.recorder.starts.lock().unwrap().is_empty());

        // Permission appears: detection resumes by itself.
        r.sources.permission.store(true, Ordering::SeqCst);
        run_ticks(&r, 33, 51).await;
        assert_eq!(r.recorder.starts.lock().unwrap().len(), 1);

        // Revoked again: a new transition emits again.
        r.sources.permission.store(false, Ordering::SeqCst);
        run_ticks(&r, 54, 60).await;
        let paused = r.events.names().into_iter().filter(|n| n == "meeting-detection-paused").count();
        assert_eq!(paused, 2);
    }

    #[tokio::test]
    async fn disabled_setting_stops_polling() {
        let r = rig(None);
        r.sources.set_meeting(true);
        r.svc.tick(Duration::from_secs(0)).await;
        let before = r.sources.polls.load(Ordering::SeqCst);
        assert!(before > 0);

        r.settings.0.lock().unwrap().meet_detect_enabled = false;
        run_ticks(&r, 3, 60).await;
        assert_eq!(r.sources.polls.load(Ordering::SeqCst), before);
        assert!(r.recorder.starts.lock().unwrap().is_empty());
        // Disabled is not a permission problem.
        assert!(!r.events.names().contains(&"meeting-detection-paused".to_string()));
    }

    #[tokio::test]
    async fn cancel_deletes_auto_recording_folder() {
        let dir = std::env::temp_dir().join(format!("meetily-detect-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("audio.mp4"), b"x").unwrap();
        let r = rig(Some(dir.clone()));
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        assert!(r.recorder.running.load(Ordering::SeqCst));

        r.svc.cancel_recording().await.unwrap();
        assert!(!r.recorder.running.load(Ordering::SeqCst));
        assert!(!dir.exists(), "recording folder must be deleted");
        let names = r.events.names();
        assert!(names.contains(&"auto-recording-cancelled".to_string()));
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 1);

        // Same meeting is not detected again while it lasts.
        run_ticks(&r, 15, 90).await;
        assert_eq!(r.recorder.starts.lock().unwrap().len(), 1);

        // Nothing left to cancel.
        assert!(r.svc.cancel_recording().await.is_err());
    }

    #[tokio::test]
    async fn cancel_never_touches_a_manual_recording() {
        let dir = std::env::temp_dir().join(format!("meetily-detect-manual-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let r = rig(Some(dir.clone()));
        r.recorder.running.store(true, Ordering::SeqCst);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 30).await;
        assert!(r.svc.cancel_recording().await.is_err());
        assert!(r.svc.decline_prompt().await.is_err());
        assert!(r.recorder.running.load(Ordering::SeqCst));
        assert!(dir.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn temp_folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("meetily-detect-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("audio.mp4"), b"x").unwrap();
        dir
    }

    #[tokio::test]
    async fn manual_restart_between_polls_is_never_stopped_by_the_detector() {
        let r = rig(None);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        assert_eq!(r.recorder.starts.lock().unwrap().len(), 1);
        // Within one 3 s poll the user stops the auto recording and starts their own.
        r.recorder.replace_with_manual();
        run_ticks(&r, 15, 30).await;
        r.sources.set_meeting(false);
        run_ticks(&r, 33, 120).await;
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 0, "the manual recording is never stopped");
        assert!(!r.events.names().contains(&"meeting-ended".to_string()));
        assert!(r.recorder.running.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cancel_while_the_user_is_already_stopping_keeps_the_recording() {
        let dir = temp_folder("stopping");
        let r = rig(Some(dir.clone()));
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        // The user pressed Stop: the frontend is saving this meeting.
        r.recorder.stopping.store(true, Ordering::SeqCst);
        assert!(r.svc.cancel_recording().await.is_err());
        assert!(!r.events.names().contains(&"auto-recording-cancelled".to_string()),
            "the frontend must not discard a meeting the user is saving");
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 0);
        assert!(dir.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn cancel_keeps_the_folder_when_the_stop_did_not_happen() {
        let dir = temp_folder("refused");
        let r = rig(Some(dir.clone()));
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        r.recorder.stop_refuses.store(true, Ordering::SeqCst);
        assert!(r.svc.cancel_recording().await.is_err(), "nothing was cancelled");
        assert!(dir.exists(), "folder deleted only after StopOutcome::Stopped");
        assert!(!r.events.names().contains(&"auto-recording-cancelled".to_string()),
            "the frontend must not discard a meeting that was not cancelled");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn cancel_whose_stop_fails_is_an_error_and_keeps_the_folder() {
        let dir = temp_folder("stopfail");
        let r = rig(Some(dir.clone()));
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        r.recorder.stop_fails.store(true, Ordering::SeqCst);
        let error = r.svc.cancel_recording().await.unwrap_err();
        assert!(error.contains("device busy"), "{error}");
        assert!(dir.exists());
        assert!(!r.events.names().contains(&"auto-recording-cancelled".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn settings_change_during_auto_recording_neither_reprompts_nor_cancels_it() {
        let dir = temp_folder("rebuild");
        let r = rig(Some(dir.clone()));
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        // Mode switched to "ask" while the auto recording runs.
        r.settings.0.lock().unwrap().meet_detect_mode = "ask".into();
        run_ticks(&r, 15, 60).await;
        let detected = r.events.names().into_iter().filter(|n| n == "meeting-detected").count();
        assert_eq!(detected, 1, "no ask prompt for the meeting already being recorded");
        // "Not now" acts on a pending prompt only: there is none.
        assert!(r.svc.decline_prompt().await.is_err());
        assert!(r.recorder.running.load(Ordering::SeqCst));
        assert!(dir.exists());
        // The recording still ends with the meeting.
        r.sources.set_meeting(false);
        run_ticks(&r, 63, 120).await;
        assert!(r.events.names().contains(&"meeting-ended".to_string()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn disabling_detection_mid_recording_does_not_restart_it_later() {
        let r = rig(None);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        r.settings.0.lock().unwrap().meet_detect_enabled = false;
        run_ticks(&r, 15, 30).await;
        r.settings.0.lock().unwrap().meet_detect_enabled = true;
        run_ticks(&r, 33, 60).await;
        assert_eq!(r.recorder.starts.lock().unwrap().len(), 1, "no second start for the same meeting");
        let detected = r.events.names().into_iter().filter(|n| n == "meeting-detected").count();
        assert_eq!(detected, 1);
    }

    #[tokio::test]
    async fn not_now_never_touches_a_running_auto_recording() {
        let dir = temp_folder("notnow");
        let r = rig(Some(dir.clone()));
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 12).await;
        assert!(r.svc.decline_prompt().await.is_err());
        assert!(r.recorder.running.load(Ordering::SeqCst));
        assert_eq!(r.recorder.stops.load(Ordering::SeqCst), 0);
        assert!(dir.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn ask_mode_confirm_starts_and_not_now_suppresses() {
        let r = rig(None);
        r.settings.0.lock().unwrap().meet_detect_mode = "ask".into();
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 15).await;
        assert!(r.recorder.starts.lock().unwrap().is_empty());
        assert_eq!(r.events.payload("meeting-detected")["mode"], "ask");

        // Wrong code is rejected and keeps the prompt.
        assert!(r.svc.confirm(Some("zzz-zzzz-zzz".into())).await.is_err());
        r.svc.confirm(Some("abc-defg-hij".into())).await.unwrap();
        assert_eq!(r.recorder.starts.lock().unwrap().len(), 1);
        assert!(r.events.names().contains(&"auto-recording-started".to_string()));
        assert!(r.svc.confirm(Some("abc-defg-hij".into())).await.is_err());

        // A second meeting declined with "Not now".
        let r2 = rig(None);
        r2.settings.0.lock().unwrap().meet_detect_mode = "ask".into();
        r2.sources.set_meeting(true);
        run_ticks(&r2, 0, 15).await;
        r2.svc.decline_prompt().await.unwrap();
        run_ticks(&r2, 18, 120).await;
        let asks = r2.events.names().into_iter().filter(|n| n == "meeting-detected").count();
        assert_eq!(asks, 1);
        assert!(r2.recorder.starts.lock().unwrap().is_empty());
        assert_eq!(r2.recorder.stops.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn failed_start_does_not_retry_in_a_loop() {
        let r = rig(None);
        r.recorder.fail_start.store(true, Ordering::SeqCst);
        r.sources.set_meeting(true);
        run_ticks(&r, 0, 90).await;
        let detected = r.events.names().into_iter().filter(|n| n == "meeting-detected").count();
        assert_eq!(detected, 1);
        assert!(!r.events.names().contains(&"auto-recording-started".to_string()));
    }

    #[tokio::test(start_paused = true)]
    async fn run_loop_polls_every_three_seconds() {
        let r = rig(None);
        r.sources.set_meeting(true);
        let sources = r.sources.clone();
        let recorder = r.recorder.clone();
        let svc = Arc::new(r.svc);
        let handle = tokio::spawn(svc.clone().run());
        tokio::time::sleep(Duration::from_secs(10)).await;
        handle.abort();
        // Ticks at 0, 3, 6, 9: started once the 6 s hold passed.
        assert_eq!(sources.polls.load(Ordering::SeqCst), 4);
        assert_eq!(recorder.starts.lock().unwrap().len(), 1);
    }
}
