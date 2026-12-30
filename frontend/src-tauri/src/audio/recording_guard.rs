//! Session-scoped auto-stop. Based on the policy and warning model in
//! lumiqstack/meetily#100 (9566dbbe, cf53ce15, MIT). Each limit owns its warning.
use super::recording_commands::{self, StopOutcome};
use super::recording_state::RecordingState;
use crate::notifications::{
    commands::NotificationManagerState,
    types::{Notification, NotificationTimeout, NotificationType},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use uuid::Uuid;

const LEAD: Duration = Duration::from_secs(60);
const EXTEND: Duration = Duration::from_secs(1800);
const EVENT: &str = "recording-guard";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SpeechSensitivity {
    Low,
    #[default]
    Normal,
    High,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct AutoStop {
    pub no_speech_enabled: bool,
    pub no_speech_minutes: u32,
    #[serde(default)]
    pub speech_sensitivity: SpeechSensitivity,
    pub max_duration_enabled: bool,
    pub max_duration_minutes: u32,
}

impl Default for AutoStop {
    fn default() -> Self {
        Self {
            no_speech_enabled: false,
            no_speech_minutes: 15,
            speech_sensitivity: SpeechSensitivity::Normal,
            max_duration_enabled: false,
            max_duration_minutes: 120,
        }
    }
}

impl AutoStop {
    pub fn from_store(value: serde_json::Value) -> Self {
        let mut settings = Self::default();
        if let Some(mode) = value.get("speech_sensitivity") {
            settings.speech_sensitivity =
                serde_json::from_value(mode.clone()).unwrap_or_else(|_| {
                    log::warn!("Invalid speech sensitivity, using normal");
                    SpeechSensitivity::Normal
                });
        }
        // Recover each pair independently. A partial pair never opts a user in.
        for (key, enabled, minutes, range) in [
            (
                "max_duration",
                &mut settings.max_duration_enabled,
                &mut settings.max_duration_minutes,
                5..=1440,
            ),
            (
                "no_speech",
                &mut settings.no_speech_enabled,
                &mut settings.no_speech_minutes,
                2..=720,
            ),
        ] {
            let flag = value.get(format!("{key}_enabled"));
            let duration = value.get(format!("{key}_minutes"));
            if flag.is_none() && duration.is_none() {
                continue;
            }
            match (
                flag.and_then(|v| v.as_bool()),
                duration
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u32::try_from(n).ok()),
            ) {
                (Some(on), Some(n)) if range.contains(&n) => {
                    *enabled = on;
                    *minutes = n;
                }
                _ => log::warn!("Invalid {key} preference, disabling this timer"),
            }
        }
        settings
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !(5..=1440).contains(&self.max_duration_minutes) {
            return Err("Maximum recording duration must be between 5 and 1440 minutes.");
        }
        if !(2..=720).contains(&self.no_speech_minutes) {
            return Err("Speech inactivity must be between 2 and 720 minutes.");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    MaxDuration,
    NoSpeech,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct Warning {
    warning_id: String,
    reason: Reason,
    remaining_seconds: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Snapshot {
    session_id: String,
    revision: u64,
    paused: bool,
    activity_status: Activity,
    warnings: Vec<Warning>,
    stop_reason: Option<Reason>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Accepted,
    Stale,
    Expired,
}

const STALE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Activity {
    Off,
    Unknown,
    Speech,
    Quiet,
}

/// Counts only confirmed VAD samples. The active clock caps the count when
/// queued windows arrive in a burst or the mixer inserts padding.
#[derive(Debug)]
struct Inactivity {
    limit: Duration,
    quiet: Duration,
    since: Duration,
    last_window: Option<(Duration, std::time::SystemTime)>,
}

impl Inactivity {
    fn reset(&mut self, now: Duration) {
        self.since = now;
        self.quiet = Duration::ZERO;
    }

    fn stale(&self, now: Duration) -> bool {
        self.last_window.is_some_and(|(active, wall)| {
            now.saturating_sub(active) >= STALE || wall.elapsed().map_or(true, |age| age >= STALE)
        })
    }
}

#[derive(Debug)]
pub(super) struct Guard {
    view: Snapshot,
    maximum: Option<Duration>,
    inactivity: Option<Inactivity>,
}

impl Guard {
    fn new(settings: &AutoStop) -> Self {
        Self {
            view: Snapshot {
                session_id: Uuid::new_v4().to_string(),
                revision: 0,
                paused: false,
                activity_status: if settings.no_speech_enabled {
                    Activity::Unknown
                } else {
                    Activity::Off
                },
                warnings: Vec::new(),
                stop_reason: None,
            },
            inactivity: settings.no_speech_enabled.then(|| Inactivity {
                limit: Duration::from_secs(u64::from(settings.no_speech_minutes) * 60),
                quiet: Duration::ZERO,
                since: Duration::ZERO,
                last_window: None,
            }),
            maximum: settings
                .max_duration_enabled
                .then(|| Duration::from_secs(u64::from(settings.max_duration_minutes) * 60)),
        }
    }

    pub(super) fn pause(&mut self, paused: bool) {
        if let Some(timer) = &mut self.inactivity {
            timer.last_window = None;
            self.view.activity_status = Activity::Unknown;
        }
        self.view.paused = paused;
        self.view.warnings.clear();
        self.view.revision += 1;
    }

    fn observe(&mut self, active: Duration, window: Option<(bool, Duration)>) {
        if self.view.paused || self.view.stop_reason.is_some() {
            return;
        }
        let Some(timer) = &mut self.inactivity else {
            return;
        };
        if timer.stale(active) {
            timer.reset(active);
            self.view.warnings.retain(|w| w.reason != Reason::NoSpeech);
        }
        match window {
            None => {
                timer.reset(active);
                timer.last_window = None;
                self.view.activity_status = Activity::Unknown;
                self.view.warnings.retain(|w| w.reason != Reason::NoSpeech);
            }
            Some((speech, trailing)) => {
                if speech {
                    timer.reset(active.saturating_sub(trailing));
                    self.view.warnings.retain(|w| w.reason != Reason::NoSpeech);
                }
                timer.quiet = (timer.quiet + trailing).min(active.saturating_sub(timer.since));
                timer.last_window = Some((active, std::time::SystemTime::now()));
                self.view.activity_status = if speech {
                    Activity::Speech
                } else {
                    Activity::Quiet
                };
            }
        }
    }

    fn update_warning(&mut self, reason: Reason, remaining: Option<Duration>) {
        let current = self.view.warnings.iter().position(|w| w.reason == reason);
        if let Some(left) = remaining.filter(|left| !left.is_zero() && *left <= LEAD) {
            let seconds = left.as_millis().div_ceil(1000).max(1) as u64;
            if let Some(index) = current {
                self.view.warnings[index].remaining_seconds = seconds;
            } else {
                self.view.warnings.push(Warning {
                    warning_id: Uuid::new_v4().to_string(),
                    reason,
                    remaining_seconds: seconds,
                });
            }
        } else if let Some(index) = current {
            self.view.warnings.remove(index);
        }
    }

    fn step(&mut self, active: Duration) -> Option<Reason> {
        if self.view.paused {
            return None;
        }
        if self
            .inactivity
            .as_ref()
            .is_some_and(|timer| timer.stale(active))
        {
            self.observe(active, None);
        }
        let quiet_deadline = self.inactivity.as_ref().and_then(|timer| {
            timer.last_window.map(|(last, _)| {
                if timer.quiet >= timer.limit {
                    last.saturating_sub(timer.quiet - timer.limit)
                } else {
                    active + (timer.limit - timer.quiet)
                }
            })
        });
        self.update_warning(
            Reason::MaxDuration,
            self.maximum.map(|deadline| deadline.saturating_sub(active)),
        );
        self.update_warning(
            Reason::NoSpeech,
            quiet_deadline.map(|deadline| deadline.saturating_sub(active)),
        );
        self.view.revision += 1;
        // Minimum keeps the first entry on ties.
        [
            (self.maximum, Reason::MaxDuration),
            (quiet_deadline, Reason::NoSpeech),
        ]
        .into_iter()
        .filter_map(|(deadline, reason)| deadline.map(|d| (d, reason)))
        .filter(|(deadline, _)| *deadline <= active)
        .min_by_key(|(deadline, _)| *deadline)
        .map(|(_, reason)| reason)
    }

    fn keep(&mut self, active: Duration, id: &str) -> Reply {
        if self.step(active).is_some() {
            return Reply::Expired;
        }
        let Some(warning) = self.view.warnings.iter().find(|w| w.warning_id == id) else {
            return Reply::Stale;
        };
        match warning.reason {
            Reason::NoSpeech => {
                if let Some(timer) = &mut self.inactivity {
                    timer.reset(active);
                }
            }
            Reason::MaxDuration => {
                if let Some(limit) = &mut self.maximum {
                    *limit += EXTEND;
                }
            }
        }
        self.step(active);
        Reply::Accepted
    }
}

pub(super) fn inputs_fresh(now: f64, expected: [bool; 2], last: [Option<f64>; 2]) -> bool {
    expected.contains(&true)
        && expected.into_iter().zip(last).all(|(required, timestamp)| {
            !required || timestamp.is_some_and(|t| (now - t).abs() < STALE.as_secs_f64())
        })
}

pub(super) fn record_activity(session: &RecordingState, window: Option<(bool, Duration)>) {
    if let Some(guard) = session.guard.get() {
        let mut guard = guard.lock().unwrap();
        if guard.inactivity.is_some() {
            if let Some(active) = active_time(session) {
                guard.observe(active, window);
            }
        }
    }
}

fn active_time(session: &RecordingState) -> Option<Duration> {
    Duration::try_from_secs_f64(session.get_active_recording_duration()?.max(0.0)).ok()
}

#[tauri::command]
pub fn get_recording_guard() -> Option<Snapshot> {
    let session = recording_commands::current_session()?;
    let guard = session.guard.get()?.lock().unwrap();
    Some(guard.view.clone())
}

#[tauri::command]
pub fn keep_recording<R: Runtime>(
    app: AppHandle<R>,
    session_id: String,
    warning_id: String,
) -> Reply {
    let Some(session) = recording_commands::current_session() else {
        return Reply::Stale;
    };
    let Some(guard) = session.guard.get() else {
        return Reply::Stale;
    };
    let mut guard = guard.lock().unwrap();
    if guard.view.session_id != session_id
        || guard.view.stop_reason.is_some()
        || !session.is_recording()
    {
        return Reply::Stale;
    }
    let Some(active) = active_time(&session) else {
        return Reply::Stale;
    };
    let result = guard.keep(active, &warning_id);
    let view = guard.view.clone();
    drop(guard);
    publish(&app, &view);
    result
}

fn publish<R: Runtime>(app: &AppHandle<R>, view: &Snapshot) {
    if app.emit(EVENT, view).is_err() {
        log::warn!("Could not send recording timer update");
    }
}

fn notify<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<NotificationManagerState<R>>() else {
            return;
        };
        let manager = state.read().await;
        if let Some(manager) = manager.as_ref() {
            let notice = Notification::new(
                "Meetily",
                "Recording will stop soon. Open Meetily to keep recording.",
                NotificationType::RecordingGuard,
            )
            .with_timeout(NotificationTimeout::Seconds(60));
            if manager.show_notification(notice).await.is_err() {
                log::warn!("Recording timer notification unavailable");
            }
        }
    });
}

// Recheck the deadline inside the manager's stop admission critical section.
pub(super) fn admit(session: &RecordingState, reason: Reason) -> bool {
    let Some(guard) = session.guard.get() else {
        return false;
    };
    let mut guard = guard.lock().unwrap();
    if !session.is_active()
        || guard.view.stop_reason.is_some()
        || active_time(session).and_then(|now| guard.step(now)) != Some(reason)
    {
        return false;
    }
    guard.view.stop_reason = Some(reason);
    guard.view.warnings.clear();
    true
}

pub(super) fn start<R: Runtime>(
    app: AppHandle<R>,
    session: Arc<RecordingState>,
    settings: AutoStop,
) {
    if !settings.max_duration_enabled && !settings.no_speech_enabled {
        return;
    }
    if session
        .guard
        .set(Mutex::new(Guard::new(&settings)))
        .is_err()
    {
        log::warn!("Duplicate recording timer start");
        return;
    }
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous: Option<Snapshot> = None;
        loop {
            ticks.tick().await;
            if !session.is_recording() {
                break;
            }
            let (due, view) = {
                let mut guard = session.guard.get().unwrap().lock().unwrap();
                let Some(now) = active_time(&session) else {
                    break;
                };
                let due = guard.step(now);
                (due, guard.view.clone())
            };
            if let Some(reason) = due {
                match recording_commands::stop_recording_for_session(
                    app.clone(),
                    Some(&session),
                    Some(reason),
                )
                .await
                {
                    Ok(StopOutcome::Stopped) => {
                        log::info!("Automatic recording stop completed, reason={reason:?}");
                        if app.emit("recording-stop-complete", true).is_err() {
                            log::error!("Could not start post-processing after automatic stop");
                            let _ = app.emit(
                                "recording-guard-error",
                                "Recording stopped. Check whether the meeting was saved.",
                            );
                        }
                        let mut stopped = view;
                        stopped.stop_reason = Some(reason);
                        stopped.warnings.clear();
                        stopped.revision += 1;
                        publish(&app, &stopped);
                    }
                    Ok(StopOutcome::NotActive) if recording_commands::session_live(&session) => {
                        continue
                    }
                    Ok(_) => (),
                    Err(_) => {
                        log::error!("Automatic recording stop failed");
                        let _ = app.emit("recording-guard-error", "Automatic stop failed. Check the recording and stop it manually if needed.");
                    }
                }
                break;
            }
            let new_warning = view.warnings.iter().any(|w| {
                !previous
                    .as_ref()
                    .is_some_and(|p| p.warnings.iter().any(|old| old.warning_id == w.warning_id))
            });
            if previous.as_ref().map(|p| {
                (
                    &p.warnings,
                    p.paused,
                    p.activity_status == Activity::Unknown,
                )
            }) != Some((
                &view.warnings,
                view.paused,
                view.activity_status == Activity::Unknown,
            )) {
                publish(&app, &view);
            }
            if new_warning {
                notify(app.clone());
            }
            previous = Some(view);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    const SEC: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn sensitivity_round_trips_and_preserves_legacy_timers() {
        let mut value = serde_json::json!({
            "no_speech_enabled": true, "no_speech_minutes": 5,
            "max_duration_enabled": true, "max_duration_minutes": 10,
        });
        let old: AutoStop = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(old.speech_sensitivity, SpeechSensitivity::Normal);
        assert_eq!(AutoStop::from_store(value.clone()), old);
        for name in ["low", "normal", "high"] {
            value["speech_sensitivity"] = name.into();
            let settings = AutoStop::from_store(value.clone());
            assert_eq!(serde_json::to_value(settings).unwrap(), value);
        }
        value["speech_sensitivity"] = "invalid".into();
        assert!(serde_json::from_value::<AutoStop>(value.clone()).is_err());
        assert_eq!(AutoStop::from_store(value), old);
    }

    fn limited() -> Guard {
        Guard::new(&AutoStop {
            max_duration_enabled: true,
            ..Default::default()
        })
    }

    #[test]
    fn stop_admission_rechecks_pause_reason_and_ownership() {
        let session = RecordingState::new();
        session.start_recording().unwrap();
        let mut guard = both();
        guard.maximum = Some(Duration::ZERO);
        session.guard.set(Mutex::new(guard)).unwrap();
        session.pause_recording().unwrap();
        assert!(!admit(&session, Reason::MaxDuration));
        session.resume_recording().unwrap();
        assert!(!admit(&session, Reason::NoSpeech));
        assert!(admit(&session, Reason::MaxDuration));
        assert!(!admit(&session, Reason::MaxDuration));
    }

    #[test]
    fn maximum_deadline_never_moves_on_late_tick() {
        let mut guard = limited();
        assert_eq!(guard.step(SEC(7139)), None);
        assert!(guard.view.warnings.is_empty());
        guard.step(SEC(7182));
        assert_eq!(guard.view.warnings[0].remaining_seconds, 18);
        let id = guard.view.warnings[0].warning_id.clone();
        assert_eq!(guard.keep(SEC(7200), &id), Reply::Expired);
        assert_eq!(limited().step(SEC(7205)), Some(Reason::MaxDuration));
        assert_eq!(Guard::new(&AutoStop::default()).step(SEC(108000)), None);
    }

    #[test]
    fn pause_invalidates_warning_and_extend_is_idempotent() {
        let mut guard = limited();
        guard.step(SEC(7170));
        let old = guard.view.warnings[0].warning_id.clone();
        guard.pause(true);
        assert_eq!(guard.step(SEC(7200)), None);
        guard.pause(false);
        assert_eq!(guard.keep(SEC(7170), &old), Reply::Stale);
        let new = guard.view.warnings[0].warning_id.clone();
        assert_eq!(guard.keep(SEC(7170), &new), Reply::Accepted);
        assert_eq!(guard.keep(SEC(7170), &new), Reply::Stale);
        assert_eq!(guard.step(SEC(8999)), None);
        assert_eq!(guard.step(SEC(9000)), Some(Reason::MaxDuration));
    }

    fn both() -> Guard {
        Guard::new(&AutoStop {
            no_speech_enabled: true,
            max_duration_enabled: true,
            ..Default::default()
        })
    }

    fn quiet(guard: &mut Guard, start: u64, end: u64) {
        for time in start..=end {
            guard.observe(SEC(time), Some((false, SEC(1))));
        }
    }

    #[test]
    fn inactive_from_start_and_monologue_without_transcript() {
        let mut guard = both();
        quiet(&mut guard, 1, 840);
        assert_eq!(guard.step(SEC(840)), None);
        assert_eq!(guard.view.warnings[0].remaining_seconds, 60);
        quiet(&mut guard, 841, 900);
        assert_eq!(guard.step(SEC(900)), Some(Reason::NoSpeech));
        let mut guard = both();
        for t in 1..1800 {
            guard.observe(SEC(t), Some((true, Duration::ZERO)));
            assert_eq!(guard.step(SEC(t)), None);
            assert!(guard.view.warnings.is_empty());
        }
    }

    #[test]
    fn independent_actions_and_tie_break() {
        for (extend, restart, expected) in [
            (false, false, Some(Reason::MaxDuration)),
            (true, false, Some(Reason::NoSpeech)),
            (false, true, Some(Reason::MaxDuration)),
            (true, true, None),
        ] {
            let mut guard = both();
            quiet(&mut guard, 6301, 7140);
            guard.step(SEC(7140));
            assert_eq!(guard.view.warnings.len(), 2);
            for warning in guard.view.warnings.clone() {
                if (warning.reason == Reason::MaxDuration && extend)
                    || (warning.reason == Reason::NoSpeech && restart)
                {
                    assert_eq!(guard.keep(SEC(7140), &warning.warning_id), Reply::Accepted);
                }
            }
            quiet(&mut guard, 7141, 7200);
            assert_eq!(guard.step(SEC(7200)), expected);
        }
    }

    #[test]
    fn short_speech_cancels_only_inactivity_even_between_ticks() {
        let mut guard = both();
        quiet(&mut guard, 6271, 7110);
        guard.step(SEC(7110));
        let old = guard.view.warnings[0].warning_id.clone();
        quiet(&mut guard, 7111, 7144);
        guard.observe(SEC(7145), Some((true, Duration::from_millis(30))));
        assert_eq!(guard.keep(SEC(7145), &old), Reply::Stale);
        assert_eq!(guard.view.warnings.len(), 1);
        assert_eq!(guard.view.warnings[0].reason, Reason::MaxDuration);
        assert_eq!(guard.view.warnings[0].remaining_seconds, 55);
    }

    #[test]
    fn unknown_breaks_silence_and_pause_preserves_it() {
        let mut guard = both();
        quiet(&mut guard, 1, 870);
        guard.step(SEC(870));
        guard.pause(true);
        assert!(guard.view.warnings.is_empty());
        guard.pause(false);
        guard.step(SEC(870));
        assert!(guard.view.warnings.is_empty());
        quiet(&mut guard, 871, 899);
        guard.step(SEC(899));
        assert_eq!(guard.view.warnings[0].remaining_seconds, 1);
        guard.observe(SEC(900), None);
        assert_eq!(guard.step(SEC(900)), None);
        quiet(&mut guard, 901, 1799);
        assert_eq!(guard.step(SEC(1799)), None);
        assert_eq!(guard.step(SEC(1802)), None);
        assert_eq!(guard.view.activity_status, Activity::Unknown);
        assert!(guard.view.warnings.is_empty());
        assert_eq!(guard.step(SEC(7200)), Some(Reason::MaxDuration));
    }

    #[test]
    fn late_tick_preserves_first_expired_condition() {
        let mut guard = both();
        quiet(&mut guard, 6300, 7200);
        assert_eq!(guard.step(SEC(7201)), Some(Reason::NoSpeech));
    }

    #[test]
    fn missing_input_is_not_silence() {
        assert!(inputs_fresh(5., [true, false], [Some(5.), None]));
        assert!(inputs_fresh(5., [false, true], [None, Some(4.)]));
        assert!(!inputs_fresh(5., [true, true], [Some(5.), None]));
        assert!(!inputs_fresh(5., [true, true], [Some(5.), Some(2.)]));
        assert!(!inputs_fresh(5., [false, false], [None, None]));
    }

    #[test]
    fn corrupt_setting_cannot_enable_either_timer_or_erase_valid_sibling() {
        let prefs = AutoStop::from_store(serde_json::json!({
            "max_duration_enabled": true, "max_duration_minutes": 1441,
            "no_speech_enabled": true, "no_speech_minutes": 180
        }));
        assert!(!prefs.max_duration_enabled);
        assert!(prefs.no_speech_enabled);
        assert_eq!(prefs.no_speech_minutes, 180);
        assert!(prefs.validate().is_ok());
        for (minutes, ok) in [(1, false), (2, true), (720, true), (721, false)] {
            assert_eq!(
                AutoStop {
                    no_speech_minutes: minutes,
                    ..Default::default()
                }
                .validate()
                .is_ok(),
                ok
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn capture_failure_invalidates_quiet_before_next_mixed_window() {
        let session = RecordingState::new();
        session.start_recording().unwrap();
        let mut guard = both();
        quiet(&mut guard, 1, 870);
        guard.step(SEC(870));
        assert_eq!(guard.view.warnings[0].reason, Reason::NoSpeech);
        session.guard.set(Mutex::new(guard)).unwrap();
        session.report_error(super::super::recording_state::AudioError::LinuxCapture(
            "test input lost".into(),
        ));
        let guard = session.guard.get().unwrap().lock().unwrap();
        assert_eq!(guard.view.activity_status, Activity::Unknown);
        assert!(guard.view.warnings.is_empty());
        assert_eq!(guard.inactivity.as_ref().unwrap().quiet, Duration::ZERO);
        assert_eq!(guard.maximum, Some(SEC(7200)));
        assert_eq!(session.get_error_count(), 0);
    }
}
