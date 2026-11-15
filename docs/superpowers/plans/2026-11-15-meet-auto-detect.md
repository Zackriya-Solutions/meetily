# Google Meet Auto-Detect and Auto-Record Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Detect a Google Meet call in a browser (window title + the browser using the microphone), start recording automatically (with a 5 s Cancel) or ask first, and stop automatically when the meeting ends.

**Architecture:** A Rust `meeting_detect` module polls every 3 s: a window source (CoreGraphics window list titles, needs Screen Recording permission) and a mic source (Core Audio process objects, macOS 14+). A pure state machine turns snapshots into start/stop decisions; a service drives the existing start/stop commands and emits events; the UI shows notifications and settings.

**Tech Stack:** Rust (tokio, `cidre` / CoreGraphics + Core Audio FFI), Tauri 2 events/commands + existing notification system, Next.js/TypeScript, `cargo test`, `bun:test`.

**Spec:** `docs/superpowers/specs/2026-11-15-meet-auto-detect-design.md`

## Global Constraints

- Runs after the translation phase; same branch `feature/record-only-playback`; local commits only; stage only your own files (never `git commit -a`); messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- macOS 14.4+ only; on other platforms the module compiles to a no-op.
- Timings (exact): poll every 3 s; "in meeting" after both signals for 6 s continuous; "ended" after window gone OR browser mic stopped for 30 s continuous; Cancel window 5 s.
- Browsers: Chrome, Safari, Edge, Arc, Brave, Chromium (bundle IDs, plus their helper processes for the mic signal).
- Never auto-stop a manually started recording; never start a second recording.
- Without Screen Recording permission the feature is disabled (no mic-only fallback).
- No screenshots/pixels captured — titles and process audio state only. Meeting titles are not logged.
- Defaults: detection on (once permission granted), mode "Record automatically", auto-stop on.
- UI copy in English; notification reminds the user to tell participants.
- Per the user's instruction: no per-task reviewer; one whole-branch review at the end.

## Review Focus

1. Meet landing page or pre-join screen (window titled "Google Meet", or mic used for a preview only briefly) → no recording. → Task 1 tests.
2. User mutes in Meet for minutes → no stop (window still present keeps it alive if the mic signal drops). → Task 1 test.
3. Manual recording running when Meet starts/ends → untouched. → Tasks 1, 3 tests.
4. Cancel → recording stopped and its files deleted; same meeting code not re-detected until it ends. → Tasks 1, 3 tests.
5. Permission revoked while running → detection pauses with a settings warning, no crash. → Task 3 test.

---

### Task 1: Detector state machine (pure)

**Files:** Create `frontend/src-tauri/src/meeting_detect/{mod.rs,detector.rs,title.rs}`.

**Interfaces (produces):**
```rust
pub struct WindowInfo { pub bundle_id: String, pub title: String }
pub struct Snapshot { pub at: std::time::Duration, pub windows: Vec<WindowInfo>, pub browser_mic_bundle_ids: Vec<String>, pub manual_recording: bool, pub detector_recording: bool }
pub fn parse_meet_title(bundle_id: &str, title: &str) -> Option<MeetWindow>; // MeetWindow { browser: String, code: Option<String>, name: Option<String> }
pub fn meeting_display_name(m: &MeetWindow) -> String; // name, else "Google Meet <code>"
pub enum Decision { None, StartRecording { name: String, code: Option<String> }, StopRecording, AskToRecord { name: String, code: Option<String> } }
pub enum Mode { Automatic, AskFirst }
pub struct Detector { /* state: Idle | Candidate{since} | InMeeting{code,by_detector} | Ending{since} ; suppressed code */ }
impl Detector { pub fn new(mode: Mode, auto_stop: bool) -> Self; pub fn on_snapshot(&mut self, s: &Snapshot) -> Decision; pub fn on_cancelled(&mut self, code: Option<String>); }
```
- [ ] **Step 1: Failing tests:** title parsing (`"Meet - abc-defg-hij - Google Chrome"`, `"Meet – Weekly sync"`, Safari/Arc variants → Some; `"Google Meet"` / `"Meet"` alone → None; non-browser bundle → None); `starts_after_6s_of_both_signals`; `landing_page_never_starts` (Review Focus 1); `mic_flicker_resets_candidate`; `mute_does_not_end_while_window_present` (Review Focus 2); `ends_30s_after_window_closes`; `manual_recording_never_started_or_stopped` (Review Focus 3); `cancel_suppresses_same_code_until_meeting_ends` (Review Focus 4); `ask_first_mode_emits_ask`; `auto_stop_off_never_stops`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** focused + full `cargo test --lib`. **Step 5:** commit `feat(detect): Google Meet detector state machine`.

### Task 2: Window and mic sources (macOS)

**Files:** Create `frontend/src-tauri/src/meeting_detect/{window_source.rs,mic_source.rs,permission.rs}`.

**Interfaces (produces):**
```rust
pub fn list_browser_windows() -> Result<Vec<WindowInfo>, String>;          // CGWindowListCopyWindowInfo, on-screen + off-screen normal windows; owner bundle id via NSRunningApplication/pid
pub fn browser_processes_using_mic() -> Result<Vec<String>, String>;       // Core Audio kAudioHardwarePropertyProcessObjectList + kAudioProcessPropertyIsRunningInput + kAudioProcessPropertyBundleID, filtered to browser bundle IDs (incl. helpers, mapped to parent browser id)
pub fn screen_recording_permission() -> bool;                              // CGPreflightScreenCaptureAccess
pub fn request_screen_recording_permission();                              // CGRequestScreenCaptureAccess
```
- Unit-test the pure parts (helper bundle id → browser id mapping, title filtering); the FFI calls get a `#[ignore]` smoke test that prints counts (run manually).
- [ ] **Step 1: Failing tests:** `helper_bundle_maps_to_browser` (e.g. `com.google.Chrome.helper` → `com.google.Chrome`); `non_browser_processes_filtered`.
- [ ] **Step 2:** RED. **Step 3:** implement (no blocking on the async runtime: call FFI inside `spawn_blocking`). **Step 4:** full suite; run the ignored smoke test once locally and record output (counts only). **Step 5:** commit `feat(detect): macOS window and mic sources`.

### Task 3: Detection service, settings, commands

**Files:** Create `frontend/src-tauri/src/meeting_detect/{service.rs,settings.rs}`; migration `frontend/src-tauri/migrations/20261115020000_meeting_detect.sql` (`transcript_settings` += `meetDetectEnabled INTEGER NOT NULL DEFAULT 1`, `meetDetectMode TEXT NOT NULL DEFAULT 'automatic'`, `meetAutoStop INTEGER NOT NULL DEFAULT 1`); modify `lib.rs` (start service at app setup; register commands), recording start/stop call sites (reuse existing start command with the user's live-start defaults and meeting name; stop via the normal stop path that the frontend stop flow handles).

**Interfaces (produces):** commands `get_meeting_detection_settings`, `save_meeting_detection_settings`, `confirm_auto_recording(code)`, `cancel_auto_recording()` (stops + deletes the auto recording's folder, then `Detector::on_cancelled`), `get_screen_recording_permission`, `request_screen_recording_permission`; events `meeting-detected {name, code, mode}`, `auto-recording-started {name}`, `auto-recording-cancelled`, `meeting-ended {name}`, `meeting-detection-paused {reason: "permission"}`.

- [ ] **Step 1: Failing tests** (service with fake sources + fake recorder trait): `service_starts_and_stops_via_recorder`; `permission_revoked_pauses_and_emits` (Review Focus 5); `cancel_deletes_auto_recording_folder` (temp dir); `settings_round_trip_and_defaults`; `disabled_setting_stops_polling`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(detect): detection service, settings and commands`.

### Task 4: UI — notifications, stop flow, settings

**Files:** Modify recording settings component (`frontend/src/components/RecordingSettings.tsx`) with a "Google Meet" section (enable, mode, auto-stop, permission status + "Open System Settings"); a listener hook `frontend/src/hooks/useMeetingDetection.ts` mounted at app level: on `auto-recording-started` show an in-app toast "Recording your Google Meet — let participants know" with Cancel (5 s) → `cancel_auto_recording`; on `meeting-detected` in ask mode show Record / Not now; on `meeting-ended` run the normal frontend stop flow (save → auto transcribe → summarize) — reuse `useRecordingStop`; also use the existing native notification service for the system notification.
- [ ] **Step 1: Failing tests:** `cancel toast calls cancel_auto_recording within 5 s`; `ask mode Record calls confirm_auto_recording`; `meeting-ended triggers the normal stop flow once`; `settings show permission warning when not granted`.
- [ ] **Step 2:** RED. **Step 3:** implement; restore stubbed globals. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(ui): Google Meet auto-record notifications and settings`.

### Task 5: Verification (controller + user)

- [ ] Both suites + tsc; only the known pre-existing failure.
- [ ] Manual in a signed dev build: grant Screen Recording; Chrome and Safari: pre-join screen (no recording), join (recording within ~6–9 s, toast with Cancel), mute 2 min (continues), leave (stops within ~30–33 s, then transcription + summary), Cancel path (folder deleted, no re-detect), manual recording + Meet (untouched), revoke permission (paused warning).
