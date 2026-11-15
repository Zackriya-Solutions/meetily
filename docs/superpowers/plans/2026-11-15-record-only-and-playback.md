# Record-Only Mode and Playback Implementation Plan (Phase 1 of 3)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let the user record a meeting without live transcription (transcribe/summarize afterwards), and replay any recorded meeting with its transcript, click-to-seek and active-segment highlighting.

**Architecture:** A `TranscriptionMode` value is passed from the UI into the existing `start_recording_with_devices_and_meeting` command. In `record_only` mode Rust skips model validation and the transcription worker (draining the transcription channel instead) and forces saving. The frontend stop flow saves the meeting without waiting for transcription; the meeting page offers "Transcribe now" via the existing retranscription command. Playback is a new `<audio>` player fed by Tauri's asset protocol, wired to the existing `TranscriptPanel`.

**Tech Stack:** Tauri 2 (Rust, tokio), Next.js/React/TypeScript, `bun:test` + `react-test-renderer` for frontend tests, `cargo test` for Rust.

**Spec:** `docs/superpowers/specs/2026-11-15-recording-video-arabic-translation-design.md` (sections 5.2 and the audio half of 5.4). Phases 2 (video capture) and 3 (Arabic translation) get their own plans after this one ships.

## Global Constraints

- Target: macOS on Apple Silicon, macOS 14.4+. Work in `frontend/`; never touch `backend/` (legacy).
- Preserve both audio outputs: recordings get mixed audio, transcription gets VAD-selected speech (`AGENTS.md`). `live` mode behavior must be byte-for-byte unchanged.
- Do not block async tasks or audio callbacks; use `perf_debug!()`/`perf_trace!()` for hot-path logs.
- Mode wire values (exact): `"record_only"`, `"live"`, `"live_translate"`. Missing/`null` means `"live"`. In this phase `live_translate` behaves exactly like `live`, and the UI does not offer it yet.
- `record_only` forces saving even when `auto_save` is false.
- After-stop transcription engine = the user's configured transcription provider (Whisper or Parakeet), passed to `start_retranscription_command`.
- Setting "auto-transcribe after record-only recording" defaults to **off**.
- New UI copy is English, matching the existing app UI.
- Use Tauri path APIs; no hardcoded absolute paths in code (the asset scope uses `$HOME`).
- Commits are local, on branch `feature/record-only-playback`. Never push or open PRs without the user's explicit approval.

## Review Focus

1. A 2-hour `record_only` meeting: app memory must stay flat (transcription channel drained, not accumulating) and `audio.mp4` must cover the full duration. → manual check in Task 2.
2. `record_only` with `auto_save` off in preferences: the folder and `audio.mp4` must still exist after stop. → manual check in Task 2, unit test in Task 1.
3. Pause/resume during `record_only`: recording resumes, stop still saves the meeting. → manual check in Task 2.
4. Old meetings whose segments lack `audio_start_time`: clicking a segment does nothing, highlighting never throws. → test in Task 5.
5. Meeting folder moved or deleted after recording: the player shows "Recording file not found" instead of crashing the page. → test in Task 5.

---

### Task 0: Toolchain, branch and baseline build

**Files:** none changed.

- [ ] **Step 1:** Install missing tools (`cargo` and `bun` are not installed on this machine): `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y` then `brew install oven-sh/bun/bun`. Verify: `cargo --version && bun --version` print versions.
- [ ] **Step 2:** `cd /Volumes/job/github/meetily && git checkout -b feature/record-only-playback`.
- [ ] **Step 3:** Follow `docs/BUILDING.md` "First-run sidecar setup", then in `frontend/`: `pnpm install --frozen-lockfile`.
- [ ] **Step 4:** Baseline tests: `cd frontend && bun test tests` and `cd src-tauri && cargo test --lib`. Record pass/fail counts as the baseline; pre-existing failures are not ours but must be noted.
- [ ] **Step 5:** `pnpm run tauri:dev`; grant microphone + audio-capture permissions; record 30 s in the current app; confirm `~/Movies/meetily-recordings/<name>_<date>/audio.mp4` exists and the meeting opens. This proves the baseline works before changes.

### Task 1: `TranscriptionMode` type (Rust)

**Files:**
- Create: `frontend/src-tauri/src/audio/transcription_mode.rs`
- Modify: `frontend/src-tauri/src/audio/mod.rs` (add `pub mod transcription_mode;`)

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum TranscriptionMode { RecordOnly, #[default] Live, LiveTranslate }
  impl TranscriptionMode {
      pub fn parse(value: Option<&str>) -> Result<Self, String>;   // None => Live; unknown => Err
      pub fn runs_live_transcription(self) -> bool;                // false only for RecordOnly
      pub fn effective_auto_save(self, auto_save: bool) -> bool;   // RecordOnly => true
  }
  pub fn drain_channel<T: Send + 'static>(rx: tokio::sync::mpsc::UnboundedReceiver<T>) -> tokio::task::JoinHandle<()>;
  ```

- [ ] **Step 1: Write failing tests** in a `#[cfg(test)] mod tests` in the same file:
  - `parse_none_is_live`: `parse(None) == Ok(Live)`
  - `parse_values`: `"record_only"→RecordOnly`, `"live"→Live`, `"live_translate"→LiveTranslate`
  - `parse_unknown_errors`: `parse(Some("bogus")).is_err()`
  - `record_only_skips_live_transcription`: `!RecordOnly.runs_live_transcription() && Live.runs_live_transcription() && LiveTranslate.runs_live_transcription()`
  - `record_only_forces_save`: `RecordOnly.effective_auto_save(false) == true`, `Live.effective_auto_save(false) == false`, `Live.effective_auto_save(true) == true`
  - `#[tokio::test] drain_channel_finishes_when_sender_dropped`: send `1u32,2,3`, drop sender, `tokio::time::timeout(Duration::from_secs(1), handle).await` is `Ok(Ok(()))`
- [ ] **Step 2:** `cd frontend/src-tauri && cargo test --lib transcription_mode` → FAIL (not defined).
- [ ] **Step 3:** Implement. `drain_channel` = `tokio::spawn(async move { while rx.recv().await.is_some() {} })`.
- [ ] **Step 4:** `cargo test --lib transcription_mode` → PASS.
- [ ] **Step 5:** Commit `feat(audio): add TranscriptionMode`.

### Task 2: Honor the mode when recording starts (Rust)

**Files:**
- Modify: `frontend/src-tauri/src/audio/recording_commands.rs:654` (`start_recording_with_devices_and_meeting`) and `:650` (caller passes `None`)
- Modify: `frontend/src-tauri/src/lib.rs:483` (the `#[tauri::command]` wrapper) and `:479`, `:284` (internal callers pass `None`)
- Modify: `frontend/src-tauri/src/audio/recording_saver.rs:29` (`MeetingMetadata`)

**Interfaces:**
- Consumes: Task 1's `TranscriptionMode`, `drain_channel`.
- Produces: Tauri command `start_recording_with_devices_and_meeting(mic_device_name, system_device_name, meeting_name, transcription_mode: Option<String>)`; JS arg key `transcriptionMode`. `MeetingMetadata` gains `#[serde(default)] pub transcription_mode: TranscriptionMode` (default keeps old `metadata.json` files readable).

- [ ] **Step 1: Failing test** in `recording_saver.rs` tests: `metadata_without_mode_defaults_to_live`: deserializing a `metadata.json` string with no `transcription_mode` gives `Live`; one with `"transcription_mode":"record_only"` gives `RecordOnly`.
- [ ] **Step 2:** `cargo test --lib metadata_without_mode` → FAIL.
- [ ] **Step 3:** Implement:
  - Parse the mode first (`TranscriptionMode::parse(transcription_mode.as_deref())?`).
  - When `!mode.runs_live_transcription()`: skip `ensure_onnx_runtime_available()` and `validate_transcription_model_ready()`; spawn `drain_channel(transcription_receiver)` and store its handle in `TRANSCRIPTION_TASK` (same type, so the stop path awaits it unchanged); do **not** register the `transcript-update` listener.
  - Pass `mode.effective_auto_save(prefs.auto_save)` to `manager.start_recording`.
  - Write `transcription_mode` into `MeetingMetadata` wherever it is constructed.
  - `live`/`live_translate` take exactly the existing code path.
- [ ] **Step 4:** `cargo test --lib` → all pass (same baseline count + new tests).
- [ ] **Step 5: Manual verification** (`pnpm run tauri:dev`; invoke with `transcriptionMode: "record_only"` from devtools until Task 3 adds UI):
  - With the transcription model deleted/not downloaded, recording still starts.
  - With `auto_save` off, `audio.mp4` and `metadata.json` (`"transcription_mode": "record_only"`) are written.
  - Pause 10 s, resume, stop → file plays end to end.
  - 20-minute record: Activity Monitor memory for the app stays within ~50 MB of its start value (Review Focus 1; repeat for 2 h before the phase is declared done).
  - A normal `live` recording still transcribes as before.
- [ ] **Step 6:** Commit `feat(audio): support record_only transcription mode`.

### Task 3: Mode choice in the UI and start call (frontend)

**Files:**
- Create: `frontend/src/lib/transcription-mode.ts`
- Modify: `frontend/src/services/recordingService.ts:94` (`startRecordingWithDevices`)
- Modify: `frontend/src/hooks/useRecordingStart.ts` (all three start paths) and the start controls in `frontend/src/components/RecordingControls.tsx` (mode selector next to the start button)
- Test: `frontend/tests/lib/transcription-mode.test.ts`

**Interfaces:**
- Produces:
  ```ts
  export type TranscriptionMode = 'record_only' | 'live' | 'live_translate';
  export const SELECTABLE_MODES: TranscriptionMode[]; // ['live', 'record_only'] in this phase
  export function readDefaultTranscriptionMode(): TranscriptionMode;          // localStorage, fallback 'live'
  export function writeDefaultTranscriptionMode(mode: TranscriptionMode): void;
  export function readAutoTranscribeAfterRecordOnly(): boolean;              // fallback false
  export function writeAutoTranscribeAfterRecordOnly(value: boolean): void;
  export const LAST_RECORDING_MODE_KEY = 'last_recording_transcription_mode'; // sessionStorage
  ```
  `recordingService.startRecordingWithDevices(mic, system, meetingName, transcriptionMode: TranscriptionMode)` sends `{ micDeviceName, systemDeviceName, meetingName, transcriptionMode }`.
- Follow the storage/try-catch pattern of `src/lib/summary-language-preferences.ts`.

- [ ] **Step 1: Failing tests:** `defaults to live when unset`, `round-trips record_only`, `falls back to live for an unknown stored value`, `auto-transcribe defaults to false`, `startRecordingWithDevices passes transcriptionMode to invoke` (mock `@tauri-apps/api/core` as in `tests/hooks/meeting-details-refresh.test.tsx`; assert invoke args include `transcriptionMode: 'record_only'`).
- [ ] **Step 2:** `cd frontend && bun test tests/lib/transcription-mode.test.ts` → FAIL.
- [ ] **Step 3:** Implement the module and service change. In `useRecordingStart.ts`, read the selected mode, pass it, and `sessionStorage.setItem(LAST_RECORDING_MODE_KEY, mode)` on successful start. Selector: a two-option segmented control "Live transcript" / "Record only", disabled while recording; changing it writes the default.
- [ ] **Step 4:** `bun test tests` → new tests pass, baseline unchanged.
- [ ] **Step 5:** Commit `feat(ui): choose live or record-only before recording`.

### Task 4: Record-only stop flow and "Transcribe now"

**Files:**
- Modify: `frontend/src/hooks/useRecordingStop.ts:148-236`
- Create: `frontend/src/components/MeetingDetails/TranscribeNowCard.tsx`
- Modify: `frontend/src/app/meeting-details/page-content.tsx` (render the card when the meeting has zero transcripts and a `folder_path`)
- Test: extend `frontend/tests/components/recording-controls-stop.test.tsx`; create `frontend/tests/components/transcribe-now-card.test.tsx`

**Interfaces:**
- Consumes: `LAST_RECORDING_MODE_KEY`, `readAutoTranscribeAfterRecordOnly` (Task 3); existing `RetranscribeDialog` (`meetingFolderPath`, `onComplete`), existing `start_retranscription_command(meeting_id, meeting_folder_path, language, model, provider)`, existing summary generation hook used by the meeting page.
- Produces: `TranscribeNowCard({ meetingId: string, folderPath: string, onTranscribed: (opts: { summarize: boolean }) => void })`.

- [ ] **Step 1: Failing tests:**
  - `record_only stop saves immediately without polling transcription`: sessionStorage mode `record_only`; assert `get_transcription_status` is never invoked, `saveMeeting` is called with an empty transcript array and the saved folder path, and navigation to meeting details happens.
  - `live stop still waits for transcription`: existing behavior (polling invoked).
  - `TranscribeNowCard renders "Transcribe now" and "Transcribe & summarize"`; clicking the first opens `RetranscribeDialog`.
  - `meeting page hides the card when transcripts exist`.
- [ ] **Step 2:** `bun test tests/components` → FAIL.
- [ ] **Step 3:** Implement:
  - In `useRecordingStop`, when the stored mode is `record_only`: skip the wait loop and the 4 s/500 ms delays, set `transcriptionComplete = true`, save with `[]`. If the backend rejects an empty transcript list, fix `api_save_transcript` (`src-tauri/src/api/api.rs:956`) to accept it and add a Rust test `save_meeting_with_no_transcripts`.
  - After saving, if `readAutoTranscribeAfterRecordOnly()`, invoke `start_retranscription_command` with the configured language/model/provider.
  - `TranscribeNowCard` opens `RetranscribeDialog`; on its `onComplete`, refresh transcripts and, for "Transcribe & summarize", start the existing summary generation.
  - Add the auto-transcribe toggle (off by default) in the recording settings panel.
- [ ] **Step 4:** `bun test tests` → pass.
- [ ] **Step 5: Manual:** record 1 min in record-only → meeting opens immediately with the card → "Transcribe & summarize" → transcript and summary appear. Repeat once with Parakeet selected.
- [ ] **Step 6:** Commit `feat: save record-only meetings and transcribe them later`.

### Task 5: Playback with click-to-seek

**Files:**
- Modify: `frontend/src-tauri/tauri.conf.json:27-37` — add `"$HOME/Movies/meetily-recordings/**"` to `assetProtocol.scope`; add `"media-src": "'self' asset: http://asset.localhost https://asset.localhost"` to `csp`
- Create: `frontend/src/lib/playback.ts`, `frontend/src/components/MeetingDetails/RecordingPlayer.tsx`
- Modify: `frontend/src/components/MeetingDetails/TranscriptPanel.tsx` (click + highlight), `frontend/src/app/meeting-details/page-content.tsx` (place player above the transcript)
- Test: `frontend/tests/lib/playback.test.ts`, `frontend/tests/components/recording-player.test.tsx`

**Interfaces:**
- Produces:
  ```ts
  // playback.ts
  export interface TimedSegment { audio_start_time?: number | null; audio_end_time?: number | null }
  export function findActiveSegmentIndex(segments: TimedSegment[], timeSec: number): number;
  export function recordingAudioPath(folderPath: string): Promise<string>; // join(folderPath, 'audio.mp4') via @tauri-apps/api/path
  // RecordingPlayer.tsx
  export function RecordingPlayer(props: {
    folderPath: string;
    seekTo: { timeSec: number; nonce: number } | null;
    onTimeUpdate: (timeSec: number) => void;
  }): JSX.Element;
  ```
  `TranscriptPanel` gains optional props `activeIndex?: number` and `onSegmentClick?: (timeSec: number) => void` (other callers unaffected).

- [ ] **Step 1: Failing tests** (`findActiveSegmentIndex`, segments sorted by start, e.g. `[0–5], [6–10], [12–20]`):
  - `before first segment → -1` (t = -1 with first start 0.5 variant)
  - `inside a segment → its index` (t=7 → 1)
  - `in a gap → previous segment` (t=11 → 1)
  - `after last → last index` (t=99 → 2)
  - `segments without audio_start_time are skipped, never throw` (Review Focus 4)
  - `empty list → -1`
  - RecordingPlayer: `shows "Recording file not found" when the media element errors` (dispatch `error` on the rendered `<audio>`; Review Focus 5); `applies seekTo by setting currentTime`.
- [ ] **Step 2:** `bun test tests/lib/playback.test.ts tests/components/recording-player.test.tsx` → FAIL.
- [ ] **Step 3:** Implement. `findActiveSegmentIndex` = binary search on `audio_start_time` over the segments that have one, returning the original index. Player: `<audio controls preload="metadata" src={convertFileSrc(path)}>`; `timeupdate` → `onTimeUpdate`; error → message. Transcript click calls `onSegmentClick(audio_start_time)` only when it is a number; the active segment gets a highlight class and `scrollIntoView({ block: 'nearest' })` only when the index changes and the user has not scrolled in the last 3 s.
- [ ] **Step 4:** `bun test tests` → pass.
- [ ] **Step 5: Manual** in `pnpm run tauri:dev`: open a live-transcribed meeting → audio plays, clicking a sentence jumps there, highlight follows playback; rename the meeting folder in Finder → player shows the not-found message; an old meeting without timings → no errors in the console.
- [ ] **Step 6:** Commit `feat(meeting-details): play recordings with click-to-seek transcript`.

### Task 6: Phase verification

- [ ] **Step 1:** `cd frontend && bun test tests` and `cd src-tauri && cargo test --lib` → all new tests pass; failures match the Task 0 baseline only.
- [ ] **Step 2:** `pnpm run tauri:build` succeeds; the built app is signed with the existing "Apple Development" identity (set `bundle.macOS.signingIdentity` or `APPLE_SIGNING_IDENTITY`), and microphone/audio-capture permissions persist across two rebuilds.
- [ ] **Step 3:** Run Review Focus items 1–3 on the built app (including the 2-hour record-only run) and record the results.
- [ ] **Step 4:** Report to the user exactly what ran, results, and what remains untested. No push or PR without approval.
