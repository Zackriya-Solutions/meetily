# Screenshots, Interim Summary and Recordings Screen Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** During a recording, let the user take manual screenshots and an Arabic "summary so far", both saved as meeting attachments; add a full-page screen listing all recordings with date, duration, quick summary and attachment count; show attachments on the meeting page.

**Architecture:** A Rust `attachments` module owns `<meeting folder>/attachments/index.json` and its files. Rust commands capture screenshots (macOS `screencapture`), produce interim summaries (existing `summary::llm_client::generate_summary`), and list recordings for the new page. The UI adds two buttons to the recording bar, an interim-summary panel, a `/recordings` page and an attachments section on the meeting page.

**Tech Stack:** Rust (Tauri 2 commands, tokio, serde_json, sqlx/SQLite, `tempfile` in tests), Next.js/React/TypeScript, `cargo test --lib`, `bun:test` (+ react-test-renderer), `tsc`.

**Spec:** `docs/superpowers/specs/2026-11-16-screenshots-interim-summary-recordings-design.md` (Arabic). Its section «قرارات حُسمت بعد مراجعة المنفّذ» is binding.

## Global Constraints

- Branch `feature/record-only-playback`; local commits only; stage only your own files (never `git commit -a`); commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- macOS only for capture; other platforms compile, and `capture_screenshot` returns an error "Screenshots are available on macOS only".
- Attachments live in `<meeting folder>/attachments/`; index file `attachments/index.json` with `{"version":1,"items":[...]}`; ids `shot-NNNN` (`.png`) and `sum-NNNN` (`.md`), 4-digit zero-padded; next number = max(number in index, number in existing file names) + 1. Index writes are atomic (temp file + rename) and serialized by one in-process lock.
- `audio_time` for every attachment comes only from Rust: the recording manager's active duration (pauses excluded) at the moment the command runs. The UI never passes a time.
- During recording, the meeting folder comes only from Rust (current recording manager). After saving, commands take the meeting's `folder_path` from the DB.
- Screenshots never leave the device; never captured automatically; logs never contain window titles or meeting text.
- Interim summary: summary provider settings from the same source as the final summary; allowed providers: `claude`, `openai`, `groq`, `openrouter`, `custom-openai` (cloud). Local providers (`ollama`, built-in) → refused with "The live summary needs a cloud summary provider so recording is not slowed down". Max output 2048 tokens. Language = pinned summary language default (Arabic by default). One request at a time per recording. The final summary never reads interim summaries.
- No work on the audio callback/pipeline threads; external processes and LLM calls run in async tasks/`spawn_blocking` with timeouts (screencapture 20 s except region mode, which waits for the user up to 120 s).
- UI copy in English (matches the app); dates on the recordings page in Arabic (`Intl.DateTimeFormat('ar', …)`, e.g. «الاثنين، 16 نوفمبر 2026 · 09:17»), durations via existing `formatRecordingDuration` (`frontend/src/lib/recording-duration.ts`).
- Images reach the webview only through a command returning bytes for an id listed in the index (no `assetProtocol` scope changes).
- Per the user's instruction: no per-task reviewer; one whole-branch review at the end.
- Do not touch uncommitted earlier work unless the task says so (e.g. `frontend/src/lib/after-stop.ts`, `frontend/src/app/_components/TranscriptPanel.tsx`, Sidebar duration edits) beyond what the task needs.

## Review Focus

1. Screenshot or summary pressed while paused, twice quickly, or right as the user presses Stop → each saved once with a correct `audio_time`, index never corrupted, stop flow unaffected. → Task 1 (concurrency test), Task 2 (paused time test).
2. Meet window minimized / off-screen / several Meet windows / no Meet → full screen with a note, or the frontmost on-screen Meet window matching the detected code. → Task 2 tests.
3. Region selection cancelled with Esc → no file, no index entry, no error toast. → Task 2 test.
4. Interim summary with live transcription off part of the time, or no text, or no key, or a local provider → button disabled or friendly error, gap notice shows the right seconds, recording continues. → Tasks 3 and 5 tests.
5. Recordings page with old meetings (no folder, no summary, failed summary, Arabic/English summary markdown) → card renders with what is known, quick summary cut on character boundaries. → Task 4 tests.

---

### Task 1: Attachments store (Rust)

**Files:** Create `frontend/src-tauri/src/attachments/{mod.rs,store.rs,commands.rs}`; modify `frontend/src-tauri/src/lib.rs` (module + command registration).

**Interfaces (produces):**
```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AttachmentItem { pub id: String, pub kind: AttachmentKind, pub file: String, pub audio_time: f64,
    pub created_at: String, #[serde(default)] pub source: Option<String>,
    #[serde(default)] pub covers_until: Option<f64>, #[serde(default)] pub untranscribed_seconds: Option<f64>,
    #[serde(default)] pub note: Option<String> }
#[serde(rename_all = "snake_case")] pub enum AttachmentKind { Screenshot, InterimSummary }
pub fn list(folder: &Path) -> Vec<AttachmentItem>;                       // missing/corrupt index → empty
pub fn next_id(folder: &Path, kind: AttachmentKind) -> String;           // "shot-0001" / "sum-0001"
pub fn add(folder: &Path, item: AttachmentItem, bytes: &[u8]) -> Result<AttachmentItem, String>; // writes file then index, atomically, under lock
pub fn remove(folder: &Path, id: &str) -> Result<(), String>;
pub fn read_bytes(folder: &Path, id: &str) -> Result<Vec<u8>, String>;   // only ids in the index; rejects path traversal
pub fn count(folder: &Path) -> usize;
// Tauri commands: list_meeting_attachments(meeting_id) -> Vec<AttachmentItem>,
// read_meeting_attachment(meeting_id, id) -> Vec<u8>, delete_meeting_attachment(meeting_id, id),
// list_current_recording_attachments() -> Vec<AttachmentItem>
```
- Commands resolve `meeting_id` → `folder_path` via `MeetingsRepository`; no folder → empty list / friendly error.

- [ ] **Step 1: Failing tests** (`store.rs`, temp dirs): `add_then_list_round_trip`; `ids_increment_and_survive_missing_index` (files `shot-0003.png` present, no index → next is `shot-0004`); `corrupt_index_lists_empty_and_add_recovers`; `concurrent_adds_keep_every_item` (8 threads adding → 8 unique ids, valid JSON); `read_bytes_rejects_unknown_and_traversal_ids` (`../metadata.json`, `shot-9999`); `remove_deletes_file_and_entry`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** focused + full `cargo test --lib`. **Step 5:** commit `feat(attachments): meeting attachments store and commands`.

### Task 2: Screenshot capture (Rust)

**Files:** Modify `frontend/src-tauri/src/meeting_detect/{window_source.rs,detector.rs}` (`window_id`, on-screen flag); create `frontend/src-tauri/src/attachments/screenshot.rs`; modify `attachments/commands.rs`, `lib.rs`.

**Interfaces:**
- Consumes: Task 1 `add`, `next_id`; recording manager (`get_meeting_folder()`, `get_active_recording_duration()`) via a small accessor in `audio/recording_commands.rs` that does not hold `RECORDING_MANAGER` across awaits.
- Produces:
```rust
pub struct WindowInfo { pub bundle_id: String, pub title: String, pub window_id: u32, pub on_screen: bool } // RawWindow gains window_id + on_screen too
pub enum CaptureMode { Auto, MeetWindow, Region, FullScreen }           // serde: "auto" | "meet_window" | "region" | "full_screen"
pub enum CaptureTarget { Window(u32), Region, FullScreen { note: Option<String> } }
pub fn choose_target(mode: CaptureMode, windows: &[WindowInfo], detected_code: Option<&str>) -> CaptureTarget;
pub fn screencapture_args(target: &CaptureTarget, out: &Path) -> Vec<String>; // always "-x"; window: "-o","-l<id>"; region: "-i"
// command: capture_screenshot(mode: CaptureMode) -> Option<AttachmentItem>   (None = region cancelled)
```
- `choose_target` rules (spec decision 6): windows are in front-to-back order; pick the first on-screen window whose title parses as Meet (`parse_meet_title`) and whose code equals `detected_code` when given, else the first on-screen Meet window; Meet windows present but none on-screen → `FullScreen { note: Some("Meet window is minimized; captured the full screen") }`; no Meet → `FullScreen { note: None }`. `MeetWindow` mode with no on-screen Meet window behaves like the fallback above.
- Region cancel: `screencapture -i` exits 0 without creating the file → return `Ok(None)`, add nothing.
- Permission: check `meeting_detect::permission` preflight first → error "Allow Meetily to record the screen in System Settings → Privacy & Security → Screen Recording".
- No recording in progress → error "Start a recording to take screenshots".
- Item `source`: `meet_window` | `region` | `full_screen`; `note` carries the minimized note.

- [ ] **Step 1: Failing tests:** `picks_frontmost_onscreen_meet_window_matching_code`; `minimized_meet_falls_back_to_full_screen_with_note`; `no_meet_window_captures_full_screen`; `region_mode_ignores_windows`; `args_per_target` (exact arg vectors); `cancelled_region_adds_nothing` (fake runner trait that creates no file); `audio_time_excludes_pauses` (fake clock/duration source returning active duration).
- [ ] **Step 2:** RED. **Step 3:** implement (process runner behind a trait so tests use a fake; real runner uses `tokio::process::Command` with the timeouts from Global Constraints). **Step 4:** full suite; one manual run from the signed app (`target/debug/bundle/macos/meetily.app`) to confirm `screencapture` inherits Screen Recording permission — if the image is only the wallpaper/menu bar, record it and switch window/full-screen capture to `cidre` ScreenCaptureKit `SCScreenshotManager` (spec decision 10), keeping `-i` for region. **Step 5:** commit `feat(attachments): manual screenshot capture`.

### Task 3: Interim "summary so far" (Rust)

**Files:** Create `frontend/src-tauri/src/attachments/interim_summary.rs`; modify `attachments/commands.rs`, `lib.rs`.

**Interfaces:**
- Consumes: Task 1 `add`/`next_id`; `summary::llm_client::generate_summary`; `SettingsRepository::get_model_config` / `get_api_key` (as `summary/service.rs` uses them); live slot `untranscribed_ranges(now)` and the session's live-off periods; summary language default.
- Produces:
```rust
#[derive(Deserialize)] pub struct InterimLine { pub text: String, pub start: f64, pub end: f64 }
pub fn is_cloud_provider(provider: &str) -> bool;
pub fn build_interim_prompt(lines: &[InterimLine], language: &str) -> (String /*system*/, String /*user*/);
pub fn untranscribed_seconds(ranges: &[(f64, f64)], until: f64) -> f64;   // merged overlap, clipped to [0, until]
// command: summarize_so_far(lines: Vec<InterimLine>, language: Option<String>) -> AttachmentItem (kind InterimSummary, covers_until = audio_time)
```
- Prompt meaning (exact wording is the implementer's): the meeting is still running; summarize only what was said so far, in `language`, as three sections — key points, decisions so far, action items; never invent. Lines are sent as `[mm:ss] text`.
- Long input: reuse `processor::chunk_text` with the final summary's token limits (summarize chunks, then combine).
- Single flight: a static guard; a second call while one runs → error "A summary is already being prepared".
- Empty `lines` → error "There is no live transcript yet. Turn on live transcription first."
- Missing key → "Add your Claude API key in Settings" (provider name from config).
- Saved as `sum-NNNN.md` containing only the summary markdown; `covers_until` and `untranscribed_seconds` live in the index item.

- [ ] **Step 1: Failing tests:** `cloud_providers_allowed_local_refused`; `prompt_contains_timestamps_and_language`; `untranscribed_seconds_merges_and_clips` (`[(10,20),(15,30),(50,70)]`, until 60 → 30); `empty_lines_rejected`; `second_call_while_running_is_rejected` (guard test with a pending future); `saves_markdown_attachment_with_covers_until` (fake LLM fn injected).
- [ ] **Step 2:** RED. **Step 3:** implement (LLM call behind a function parameter/trait for tests). **Step 4:** full suite. **Step 5:** commit `feat(attachments): interim summary so far`.

### Task 4: Recordings list (Rust)

**Files:** Create `frontend/src-tauri/src/recordings_list.rs` (or `api/recordings.rs`); modify `lib.rs`.

**Interfaces:**
- Consumes: `recording_duration_from_folder` + transcript-end fallback (already in `api/api.rs`; move to a shared helper if needed, keep `api_get_meetings` behaviour), Task 1 `count`.
- Produces:
```rust
#[derive(Serialize)] pub struct RecordingCard { pub id: String, pub title: String, pub created_at: String,
  pub duration_seconds: Option<f64>, pub summary_status: String /* "completed"|"processing"|"failed"|"none" */,
  pub quick_summary: Option<String>, pub attachment_count: usize }
pub fn extract_quick_summary(markdown: &str, max_chars: usize) -> Option<String>;
// command: api_list_recordings() -> Vec<RecordingCard>, newest first
```
- Quick summary source: `summary_processes.result` JSON → `markdown` (or `english_cache.markdown` only when `markdown` is absent). Take the first prose paragraph after the summary heading (`**Summary**`, `## Summary`, `**الملخص**`, `## الملخص`, case-insensitive), else the first prose paragraph after the title; strip markdown emphasis; collapse whitespace; cut to 300 chars on a char boundary with "…".
- Status mapping: `completed` with content → "completed"; `pending|processing` → "processing"; `error|failed` → "failed"; no row → "none".
- One DB query joining meetings and summary_processes; per-meeting reads only of small local files.

- [ ] **Step 1: Failing tests:** `quick_summary_from_english_markdown`; `quick_summary_from_arabic_markdown`; `quick_summary_cut_on_char_boundary` (long Arabic paragraph → ≤ 301 chars, ends with "…", no panic); `quick_summary_none_for_empty_or_headings_only`; `status_mapping`; `cards_newest_first_with_counts` (in-memory SQLite + temp folders).
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(recordings): list recordings with quick summaries`.

### Task 5: Recording bar buttons and interim-summary panel (UI)

**Files:** Create `frontend/src/lib/attachments.ts` (typed invoke wrappers), `frontend/src/components/RecordingAttachmentButtons.tsx`, `frontend/src/components/InterimSummaryPanel.tsx`; modify `frontend/src/components/RecordingControls.tsx` (render the buttons next to pause/stop while recording).

**Interfaces:**
- Consumes: Tasks 2–3 commands; `useTranscripts()` transcripts (`text`, `audio_start_time`, `audio_end_time`; never translations); engine settings / live state to know if live is on; summary provider from config.
- Produces: `captureScreenshot(mode)`, `summarizeSoFar(lines)`, `listMeetingAttachments(meetingId)`, `readMeetingAttachment(meetingId, id) -> Blob URL`, `deleteMeetingAttachment(...)` in `lib/attachments.ts`.
- 📷 button: click → `capture_screenshot("auto")`; chevron menu: "Meet window", "Select area…", "Full screen". Success toast "Screenshot saved · 12:40" (+ `note` if any); `None` → no toast; error → toast with the message.
- ✨ button: disabled with tooltip "Turn on live transcription first" when there are no transcript lines; disabled with the provider tooltip when the summary provider is local. Click → opens `InterimSummaryPanel` (large overlay over the transcript area, not a narrow side strip) titled "Summary up to 23:14", shows a spinner while running, renders markdown, "Refresh" and "Copy" buttons, and a gap notice "Does not include 3:20 not transcribed live" when `untranscribed_seconds > 0`.

- [ ] **Step 1: Failing tests** (`frontend/tests/components/recording-attachment-buttons.test.tsx`, `interim-summary-panel.test.tsx`): `buttons render only while recording`; `click captures in auto mode and toasts the time`; `cancelled region shows no toast`; `summary button disabled without transcript lines`; `summary button disabled for a local provider`; `panel sends original text without translations`; `panel shows gap notice`; `refresh while running does not send a second request`.
- [ ] **Step 2:** RED. **Step 3:** implement; restore stubbed globals in tests. **Step 4:** `bun test tests` + `npx tsc --noEmit -p .`. **Step 5:** commit `feat(ui): screenshot and summary-so-far buttons`.

### Task 6: Full-page recordings screen (UI)

**Files:** Create `frontend/src/app/recordings/page.tsx`, `frontend/src/components/Recordings/RecordingCard.tsx`, `frontend/src/lib/recordings.ts` (`listRecordings()`, `formatRecordingDateAr(iso)`); modify `frontend/src/components/Sidebar/index.tsx` (collapsed notebook icon → `/recordings`; "View all" link above "Meeting Notes" when expanded).

**Interfaces:**
- Consumes: Task 4 `api_list_recordings`; `api_search_transcripts` (ids) for search; `formatRecordingDuration`.
- Page fills the main content area (full width/height, grid of cards: 1 column narrow, 2 columns ≥ 1024 px). Search box at top filters by title match ∪ transcript-search ids (debounced 300 ms). Card: title, Arabic date + time, duration, 📷 count if > 0, quick summary clamped to 2 lines, status chips: "⏳ Summarizing…", "No summary", "Summary failed". Click → existing meeting page route (same navigation the sidebar uses). Empty: "No recordings yet — start a recording".

- [ ] **Step 1: Failing tests** (`frontend/tests/lib/recordings.test.ts`, `frontend/tests/components/recordings-page.test.tsx`): `formats Arabic date and time` (fixed timezone); `cards render duration, count and quick summary`; `status chips per summary_status`; `search filters by title and transcript ids`; `empty state`; `card click navigates to the meeting`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(ui): full-page recordings screen`.

### Task 7: Attachments on the meeting page (UI)

**Files:** Create `frontend/src/components/MeetingDetails/AttachmentsSection.tsx`; modify the meeting details layout (`frontend/src/components/MeetingDetails/MeetingDetailsSplitView.tsx` or `frontend/src/app/meeting-details/page-content.tsx`, implementer's choice per current layout) and `RecordingPlayer.tsx` only if a seek API is not already exposed.

**Interfaces:**
- Consumes: Task 5 `lib/attachments.ts`; the player's existing seek mechanism.
- Thumbnails grid (time label "12:40"); click → enlarged view with "Go to this moment" (seeks the player) and "Delete" (confirm dialog). Interim summaries as expandable cards "Summary up to 23:14" with Copy. Blob URLs revoked on unmount. Section hidden when there are no attachments.

- [ ] **Step 1: Failing tests** (`frontend/tests/components/attachments-section.test.tsx`): `lists screenshots and summaries ordered by time`; `go to moment seeks the player`; `delete asks for confirmation then removes`; `hidden when empty`; `revokes blob urls on unmount`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(ui): meeting attachments section`.

### Task 8: Verification (controller + user)

- [ ] Full `cargo test --lib` (only the known `test_builtin_mic_detection` failure), `bun test tests`, `tsc`.
- [ ] Build, sign and relaunch the app (`npx tauri build --debug --bundles app --features coreml`, then codesign with the Apple Development identity and `src-tauri/entitlements.plist`, hardened runtime).
- [ ] Manual in a real Meet: screenshot with Meet behind other windows; minimized Meet; Select area → Esc; summary so far mid-meeting (Arabic), refresh; stop → attachments on the meeting page, seek from a screenshot; `/recordings` shows the meeting with date, duration, quick summary, 📷 count; search.
