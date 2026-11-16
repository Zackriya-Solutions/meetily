//! Pure Google Meet detector state machine. No I/O, no clock: time arrives in
//! each [`Snapshot`] as a monotonic `Duration`.

use std::time::Duration;

use super::title::{browser_owns_bundle, meeting_display_name, parse_meet_title, MeetWindow};

/// Both signals must hold this long before a meeting is considered started.
pub const START_AFTER: Duration = Duration::from_secs(6);
/// End signal (see [`MUTE_RELEASES_MIC`]) held this long means the meeting ended.
pub const END_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub bundle_id: String,
    pub title: String,
    /// `kCGWindowNumber` (for `screencapture -l`).
    pub window_id: u32,
    /// Window is on screen (not minimized / on another space).
    pub on_screen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Monotonic time of this poll.
    pub at: Duration,
    pub windows: Vec<WindowInfo>,
    /// Bundle ids of audio processes currently capturing input (browser or helpers).
    pub browser_mic_bundle_ids: Vec<String>,
    /// A recording the user started manually is running.
    pub manual_recording: bool,
    /// The recording the detector started is still running.
    pub detector_recording: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    None,
    StartRecording { name: String, code: Option<String> },
    StopRecording,
    AskToRecord { name: String, code: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Automatic,
    AskFirst,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tracked {
    code: Option<String>,
    bundle_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Idle,
    /// Window + mic seen since `since`; not yet stable for START_AFTER.
    Candidate { since: Duration, meeting: Tracked },
    InMeeting { meeting: Tracked, by_detector: bool },
    /// Neither the Meet window nor the browser mic seen since `since`.
    Ending { since: Duration, meeting: Tracked, by_detector: bool },
}

/// A meeting we must not (re)start; lives until that meeting ends.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Suppression {
    code: Option<String>,
    bundle_id: Option<String>,
    gone_since: Option<Duration>,
}

/// Whether muting in Meet makes the browser stop using the microphone.
///
/// Spec 5.1: the meeting ends when the Meet window is gone for 30 s OR the
/// browser mic is off for 30 s. With `false` (the default, per the spec's
/// expectation that Meet keeps the device open while muted) mic off alone ends
/// the meeting. If the manual mute check shows that muting releases the mic,
/// set this to `true`: mic off then only ends the meeting once the window is
/// gone too, so a long mute never stops the recording. Either way a hidden Meet
/// tab (window gone, mic on) keeps the meeting alive.
///
/// To decide: join a Meet in Chrome, mute for a minute, and check whether the
/// browser still appears among the processes capturing input (the mic source
/// this detector polls, `mic_source.rs`).
pub const MUTE_RELEASES_MIC: bool = false;

pub struct Detector {
    mode: Mode,
    auto_stop: bool,
    mute_releases_mic: bool,
    state: State,
    suppressed: Option<Suppression>,
}

fn mic_on(s: &Snapshot, bundle_id: &str) -> bool {
    s.browser_mic_bundle_ids
        .iter()
        .any(|p| browser_owns_bundle(bundle_id, p))
}

fn meet_windows(s: &Snapshot) -> impl Iterator<Item = MeetWindow> + '_ {
    s.windows
        .iter()
        .filter_map(|w| parse_meet_title(&w.bundle_id, &w.title))
}

/// Lenient code match used to decide whether a window still belongs to a tracked
/// meeting (titles can lose the code): unknown on either side matches.
fn same_meeting(tracked: &Option<String>, window: &Option<String>) -> bool {
    match (tracked, window) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

impl Detector {
    pub fn new(mode: Mode, auto_stop: bool) -> Self {
        Self { mode, auto_stop, mute_releases_mic: MUTE_RELEASES_MIC, state: State::Idle, suppressed: None }
    }

    /// Apply new settings without losing the meeting / suppression state.
    pub fn reconfigure(&mut self, mode: Mode, auto_stop: bool) {
        self.mode = mode;
        self.auto_stop = auto_stop;
    }

    /// Override [`MUTE_RELEASES_MIC`] (tests cover both policies).
    pub fn with_mute_releases_mic(mut self, mute_releases_mic: bool) -> Self {
        self.mute_releases_mic = mute_releases_mic;
        self
    }

    /// The user cancelled / declined the meeting: do not start it again until it ends.
    pub fn on_cancelled(&mut self, code: Option<String>) {
        let bundle_id = match &self.state {
            State::Candidate { meeting, .. }
            | State::InMeeting { meeting, .. }
            | State::Ending { meeting, .. } => Some(meeting.bundle_id.clone()),
            State::Idle => None,
        };
        self.state = State::Idle;
        self.suppressed = Some(Suppression { code, bundle_id, gone_since: None });
    }

    pub fn on_snapshot(&mut self, s: &Snapshot) -> Decision {
        self.update_suppression(s);
        let state = std::mem::replace(&mut self.state, State::Idle);
        match state {
            State::Idle | State::Candidate { .. } => {
                let since = match &state {
                    State::Candidate { since, meeting } => Some((*since, meeting.clone())),
                    _ => None,
                };
                self.on_unstarted(s, since)
            }
            State::InMeeting { meeting, by_detector } => {
                self.on_meeting(s, meeting, by_detector, None)
            }
            State::Ending { since, meeting, by_detector } => {
                self.on_meeting(s, meeting, by_detector, Some(since))
            }
        }
    }

    fn is_suppressed(&self, w: &MeetWindow) -> bool {
        self.suppressed.as_ref().map_or(false, |sp| sp.code == w.code)
    }

    /// Clear the suppression once its meeting has been gone for END_AFTER.
    fn update_suppression(&mut self, s: &Snapshot) {
        let Some(sp) = self.suppressed.as_mut() else { return };
        let window = meet_windows(s).any(|w| same_meeting(&sp.code, &w.code));
        let mic = sp.bundle_id.as_deref().map_or(false, |b| mic_on(s, b));
        if window || mic {
            sp.gone_since = None;
        } else {
            let since = *sp.gone_since.get_or_insert(s.at);
            if s.at.saturating_sub(since) >= END_AFTER {
                self.suppressed = None;
            }
        }
    }

    /// Idle / Candidate handling.
    fn on_unstarted(&mut self, s: &Snapshot, cand: Option<(Duration, Tracked)>) -> Decision {
        // Meeting window of a browser that is also using the mic, not suppressed.
        let found = meet_windows(s).find(|w| !self.is_suppressed(w) && mic_on(s, &w.bundle_id));
        let Some(w) = found else {
            self.state = State::Idle;
            return Decision::None;
        };
        let meeting = Tracked { code: w.code.clone(), bundle_id: w.bundle_id.clone() };

        if s.manual_recording {
            // A manual recording owns this meeting: never start, and do not start
            // later either if the user stops it mid-meeting.
            self.suppressed = Some(Suppression {
                code: meeting.code,
                bundle_id: Some(meeting.bundle_id),
                gone_since: None,
            });
            self.state = State::Idle;
            return Decision::None;
        }

        let since = match cand {
            Some((since, prev)) if prev == meeting => since,
            _ => s.at,
        };
        if s.at.saturating_sub(since) < START_AFTER {
            self.state = State::Candidate { since, meeting };
            return Decision::None;
        }

        let name = meeting_display_name(&w);
        let code = meeting.code.clone();
        match self.mode {
            Mode::Automatic => {
                self.state = State::InMeeting { meeting, by_detector: true };
                Decision::StartRecording { name, code }
            }
            Mode::AskFirst => {
                self.state = State::InMeeting { meeting, by_detector: false };
                Decision::AskToRecord { name, code }
            }
        }
    }

    /// InMeeting / Ending handling. `ending` is the Ending start time, if any.
    fn on_meeting(
        &mut self,
        s: &Snapshot,
        meeting: Tracked,
        mut by_detector: bool,
        ending: Option<Duration>,
    ) -> Decision {
        let window = meet_windows(s)
            .any(|w| w.bundle_id == meeting.bundle_id && same_meeting(&meeting.code, &w.code));
        // Spec 5.1: ended = window gone 30 s OR browser mic off 30 s. Window gone
        // but mic still capturing = Meet tab hidden: keep going. Window present
        // with mic off counts as alive only when muting releases the mic
        // (MUTE_RELEASES_MIC); otherwise it is the mic-off end signal.
        let mic = mic_on(s, &meeting.bundle_id);
        let alive = mic || (self.mute_releases_mic && window);

        // The user accepted an ask-first prompt: the detector now owns the recording.
        if !by_detector && s.detector_recording && !s.manual_recording {
            by_detector = true;
        }
        // The user stopped the detector's recording by hand: leave it stopped.
        if by_detector && !s.detector_recording {
            self.suppressed = Some(Suppression {
                code: meeting.code,
                bundle_id: Some(meeting.bundle_id),
                gone_since: if alive { None } else { Some(ending.unwrap_or(s.at)) },
            });
            self.state = State::Idle;
            return Decision::None;
        }

        if alive {
            self.state = State::InMeeting { meeting, by_detector };
            return Decision::None;
        }

        let since = ending.unwrap_or(s.at);
        if s.at.saturating_sub(since) < END_AFTER {
            self.state = State::Ending { since, meeting, by_detector };
            return Decision::None;
        }

        self.state = State::Idle;
        if by_detector && self.auto_stop && !s.manual_recording {
            Decision::StopRecording
        } else {
            Decision::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "com.google.Chrome";
    const MEET: &str = "Meet - abc-defg-hij - Google Chrome";

    struct Sig {
        window: Option<&'static str>,
        mic: bool,
        manual: bool,
        det_rec: bool,
    }

    fn sig(window: Option<&'static str>, mic: bool) -> Sig {
        Sig { window, mic, manual: false, det_rec: false }
    }

    fn snap(secs: u64, g: &Sig) -> Snapshot {
        Snapshot {
            at: Duration::from_secs(secs),
            windows: g
                .window
                .map(|t| vec![WindowInfo { bundle_id: CHROME.into(), title: t.into(), window_id: 1, on_screen: true }])
                .unwrap_or_default(),
            browser_mic_bundle_ids: if g.mic { vec![format!("{CHROME}.helper")] } else { vec![] },
            manual_recording: g.manual,
            detector_recording: g.det_rec,
        }
    }

    fn start_decision() -> Decision {
        Decision::StartRecording { name: "Google Meet abc-defg-hij".into(), code: Some("abc-defg-hij".into()) }
    }

    /// Feed both signals every 3 s from `from` through `to` inclusive.
    fn run(d: &mut Detector, from: u64, to: u64, g: &Sig) -> Vec<(u64, Decision)> {
        (from..=to)
            .step_by(3)
            .map(|t| (t, d.on_snapshot(&snap(t, g))))
            .filter(|(_, x)| *x != Decision::None)
            .collect()
    }

    /// Detector already recording a meeting at t=6 (det_rec true afterwards).
    fn started() -> Detector {
        let mut d = Detector::new(Mode::Automatic, true);
        assert_eq!(run(&mut d, 0, 6, &sig(Some(MEET), true)), vec![(6, start_decision())]);
        d
    }

    fn rec(window: Option<&'static str>, mic: bool) -> Sig {
        Sig { window, mic, manual: false, det_rec: true }
    }

    #[test]
    fn starts_after_6s_of_both_signals() {
        let mut d = Detector::new(Mode::Automatic, true);
        let g = sig(Some(MEET), true);
        assert_eq!(d.on_snapshot(&snap(0, &g)), Decision::None);
        assert_eq!(d.on_snapshot(&snap(3, &g)), Decision::None);
        assert_eq!(d.on_snapshot(&snap(5, &g)), Decision::None);
        assert_eq!(d.on_snapshot(&snap(6, &g)), start_decision());
        // Does not start again.
        assert_eq!(run(&mut d, 9, 60, &rec(Some(MEET), true)), vec![]);
    }

    #[test]
    fn window_without_mic_or_mic_without_window_never_starts() {
        let mut d = Detector::new(Mode::Automatic, true);
        assert_eq!(run(&mut d, 0, 120, &sig(Some(MEET), false)), vec![]);
        assert_eq!(run(&mut d, 123, 240, &sig(None, true)), vec![]);
    }

    #[test]
    fn mic_from_other_browser_does_not_count() {
        let mut d = Detector::new(Mode::Automatic, true);
        let mut s = snap(0, &sig(Some(MEET), false));
        s.browser_mic_bundle_ids = vec!["com.apple.Safari".into(), "us.zoom.xos".into()];
        for t in (0..60).step_by(3) {
            s.at = Duration::from_secs(t);
            assert_eq!(d.on_snapshot(&s), Decision::None);
        }
    }

    #[test]
    fn landing_page_never_starts() {
        for title in ["Google Meet", "Meet", "Meet - Google Chrome"] {
            let mut d = Detector::new(Mode::Automatic, true);
            assert_eq!(run(&mut d, 0, 120, &sig(Some(title), true)), vec![], "{title}");
        }
    }

    #[test]
    fn mic_flicker_resets_candidate() {
        let mut d = Detector::new(Mode::Automatic, true);
        assert_eq!(run(&mut d, 0, 3, &sig(Some(MEET), true)), vec![]);
        // Mic drops at t=5 -> candidate reset.
        assert_eq!(d.on_snapshot(&snap(5, &sig(Some(MEET), false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(6, &sig(Some(MEET), true))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(9, &sig(Some(MEET), true))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(11, &sig(Some(MEET), true))), Decision::None);
        // 6 s after the new candidate began (t=6) -> t=12.
        assert_eq!(d.on_snapshot(&snap(12, &sig(Some(MEET), true))), start_decision());
    }

    #[test]
    fn mic_off_for_30s_ends_even_with_window_present() {
        // Spec 5.1 default (MUTE_RELEASES_MIC = false): browser mic off 30 s = ended.
        assert!(!MUTE_RELEASES_MIC);
        let mut d = started();
        assert_eq!(d.on_snapshot(&snap(9, &rec(Some(MEET), false))), Decision::None); // mic off at 9
        assert_eq!(d.on_snapshot(&snap(36, &rec(Some(MEET), false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(39, &rec(Some(MEET), false))), Decision::StopRecording);
    }

    #[test]
    fn mic_back_before_30s_cancels_ending() {
        let mut d = started();
        assert_eq!(d.on_snapshot(&snap(9, &rec(Some(MEET), false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(30, &rec(Some(MEET), true))), Decision::None);
        assert_eq!(run(&mut d, 33, 54, &rec(Some(MEET), false)), vec![]);
    }

    #[test]
    fn mute_releases_mic_policy_keeps_meeting_while_window_present() {
        // MUTE_RELEASES_MIC = true: mute in Meet stops the browser's mic use, so
        // mic off alone must not end a meeting whose window is still open.
        let mut d = Detector::new(Mode::Automatic, true).with_mute_releases_mic(true);
        assert_eq!(run(&mut d, 0, 6, &sig(Some(MEET), true)), vec![(6, start_decision())]);
        assert_eq!(run(&mut d, 9, 309, &rec(Some(MEET), false)), vec![]);
        // Window gone too: ends 30 s later.
        assert_eq!(d.on_snapshot(&snap(312, &rec(None, false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(342, &rec(None, false))), Decision::StopRecording);
    }

    #[test]
    fn cancelled_meeting_stays_suppressed_while_muted() {
        // Suppression keeps the window-OR-mic rule: a cancelled meeting is not
        // recorded again just because the user stayed muted for 30 s.
        let mut d = started();
        d.on_cancelled(Some("abc-defg-hij".into()));
        assert_eq!(run(&mut d, 9, 120, &sig(Some(MEET), false)), vec![]);
        assert_eq!(run(&mut d, 123, 140, &sig(Some(MEET), true)), vec![]);
    }

    #[test]
    fn ends_30s_after_window_closes() {
        let mut d = started();
        assert_eq!(d.on_snapshot(&snap(9, &rec(None, false))), Decision::None); // gone at 9
        assert_eq!(d.on_snapshot(&snap(36, &rec(None, false))), Decision::None); // 27 s
        assert_eq!(d.on_snapshot(&snap(38, &rec(None, false))), Decision::None); // 29 s
        assert_eq!(d.on_snapshot(&snap(39, &rec(None, false))), Decision::StopRecording);
        assert_eq!(run(&mut d, 42, 120, &sig(None, false)), vec![]);
    }

    #[test]
    fn window_returning_before_30s_cancels_ending() {
        let mut d = started();
        assert_eq!(d.on_snapshot(&snap(9, &rec(None, false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(30, &rec(Some(MEET), true))), Decision::None);
        // A fresh 30 s clock applies to the next disappearance.
        assert_eq!(d.on_snapshot(&snap(33, &rec(None, false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(60, &rec(None, false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(63, &rec(None, false))), Decision::StopRecording);
    }

    #[test]
    fn hidden_tab_with_mic_on_keeps_meeting_alive() {
        let mut d = started();
        // Meet tab hidden: title is some other page, browser mic still on.
        assert_eq!(run(&mut d, 9, 300, &rec(Some("Inbox - Gmail"), true)), vec![]);
        // Now mic stops too: ends 30 s later.
        assert_eq!(d.on_snapshot(&snap(303, &rec(Some("Inbox - Gmail"), false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(333, &rec(Some("Inbox - Gmail"), false))), Decision::StopRecording);
    }

    #[test]
    fn manual_recording_never_started_or_stopped() {
        let mut d = Detector::new(Mode::Automatic, true);
        let manual = Sig { window: Some(MEET), mic: true, manual: true, det_rec: false };
        assert_eq!(run(&mut d, 0, 300, &manual), vec![]);
        // Meeting window closes: nothing to stop either.
        let gone = Sig { window: None, mic: false, manual: true, det_rec: false };
        assert_eq!(run(&mut d, 303, 400, &gone), vec![]);
        // Manual recording stopped mid-meeting: the meeting stays suppressed.
        let mut d = Detector::new(Mode::Automatic, true);
        assert_eq!(run(&mut d, 0, 30, &manual), vec![]);
        assert_eq!(run(&mut d, 33, 120, &sig(Some(MEET), true)), vec![]);
    }

    #[test]
    fn manual_recording_is_never_stopped_even_after_meeting_ends() {
        let mut d = started();
        // User starts a manual recording over it (detector's own recording gone).
        let manual = Sig { window: None, mic: false, manual: true, det_rec: false };
        assert_eq!(run(&mut d, 9, 200, &manual), vec![]);
    }

    #[test]
    fn user_stopped_detector_recording_is_not_restarted() {
        let mut d = started();
        // det_rec false: user stopped it by hand; window + mic still on.
        assert_eq!(run(&mut d, 9, 120, &sig(Some(MEET), true)), vec![]);
        // Meeting ends (30 s), then a new start is possible again.
        assert_eq!(run(&mut d, 123, 160, &sig(None, false)), vec![]);
        assert_eq!(run(&mut d, 162, 168, &sig(Some(MEET), true)), vec![(168, start_decision())]);
    }

    #[test]
    fn cancel_suppresses_same_code_until_meeting_ends() {
        let mut d = started();
        d.on_cancelled(Some("abc-defg-hij".into()));
        // Recording deleted by the service; meeting continues for a long time.
        assert_eq!(run(&mut d, 9, 300, &sig(Some(MEET), true)), vec![]);
        // Window disappears for 29 s then returns: still the same meeting.
        assert_eq!(run(&mut d, 303, 327, &sig(None, false)), vec![]);
        assert_eq!(run(&mut d, 330, 400, &sig(Some(MEET), true)), vec![]);
        // Window gone for 30 s: meeting over, suppression lifted.
        assert_eq!(run(&mut d, 403, 433, &sig(None, false)), vec![]);
        assert_eq!(run(&mut d, 436, 442, &sig(Some(MEET), true)), vec![(442, start_decision())]);
    }

    #[test]
    fn cancel_does_not_suppress_a_different_code() {
        let mut d = started();
        d.on_cancelled(Some("abc-defg-hij".into()));
        let other = "Meet - xyz-wxyz-abc - Google Chrome";
        let out = run(&mut d, 9, 15, &sig(Some(other), true));
        assert_eq!(
            out,
            vec![(15, Decision::StartRecording {
                name: "Google Meet xyz-wxyz-abc".into(),
                code: Some("xyz-wxyz-abc".into())
            })]
        );
    }

    #[test]
    fn codeless_meeting_is_suppressed_until_it_ends() {
        let named = "Meet - Weekly sync - Google Chrome";
        let mut d = Detector::new(Mode::Automatic, true);
        let out = run(&mut d, 0, 6, &sig(Some(named), true));
        assert_eq!(out, vec![(6, Decision::StartRecording { name: "Weekly sync".into(), code: None })]);
        d.on_cancelled(None);
        assert_eq!(run(&mut d, 9, 200, &sig(Some(named), true)), vec![]);
        assert_eq!(run(&mut d, 203, 233, &sig(None, false)), vec![]);
        assert_eq!(run(&mut d, 236, 242, &sig(Some(named), true)).len(), 1);
    }

    #[test]
    fn cancel_before_start_suppresses_too() {
        let mut d = Detector::new(Mode::AskFirst, true);
        d.on_cancelled(Some("abc-defg-hij".into()));
        assert_eq!(run(&mut d, 0, 120, &sig(Some(MEET), true)), vec![]);
    }

    #[test]
    fn ask_first_mode_emits_ask_once() {
        let mut d = Detector::new(Mode::AskFirst, true);
        let out = run(&mut d, 0, 300, &sig(Some(MEET), true));
        assert_eq!(
            out,
            vec![(6, Decision::AskToRecord {
                name: "Google Meet abc-defg-hij".into(),
                code: Some("abc-defg-hij".into())
            })]
        );
    }

    #[test]
    fn ask_first_accept_then_auto_stops() {
        let mut d = Detector::new(Mode::AskFirst, true);
        assert_eq!(run(&mut d, 0, 6, &sig(Some(MEET), true)).len(), 1);
        // User accepts; service starts recording -> detector_recording true.
        assert_eq!(run(&mut d, 9, 30, &rec(Some(MEET), true)), vec![]);
        assert_eq!(d.on_snapshot(&snap(33, &rec(None, false))), Decision::None);
        assert_eq!(d.on_snapshot(&snap(63, &rec(None, false))), Decision::StopRecording);
    }

    #[test]
    fn ask_first_not_now_suppresses() {
        let mut d = Detector::new(Mode::AskFirst, true);
        assert_eq!(run(&mut d, 0, 6, &sig(Some(MEET), true)).len(), 1);
        d.on_cancelled(Some("abc-defg-hij".into()));
        assert_eq!(run(&mut d, 9, 200, &sig(Some(MEET), true)), vec![]);
    }

    #[test]
    fn ask_first_declined_meeting_never_stops_anything() {
        let mut d = Detector::new(Mode::AskFirst, true);
        assert_eq!(run(&mut d, 0, 6, &sig(Some(MEET), true)).len(), 1);
        // User ignores the prompt; meeting ends. No recording, so no stop.
        assert_eq!(run(&mut d, 9, 100, &sig(None, false)), vec![]);
    }

    #[test]
    fn auto_stop_off_never_stops() {
        let mut d = Detector::new(Mode::Automatic, false);
        assert_eq!(run(&mut d, 0, 6, &sig(Some(MEET), true)), vec![(6, start_decision())]);
        assert_eq!(run(&mut d, 9, 300, &rec(None, false)), vec![]);
        // Meeting over; a later meeting is detected normally.
        assert_eq!(run(&mut d, 303, 309, &sig(Some(MEET), true)), vec![(309, start_decision())]);
    }
}
