# Cloud Arabic Transcription & Live Toggle Implementation Plan (Phase 2)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Recording always runs; live transcription is an on/off switch usable mid-meeting with a per-session engine (local or cloud, Arabic/English/mixed); after stop the meeting is transcribed with a separate post-meeting engine and summarized automatically.

**Architecture:** Replace Phase 1's start-time `TranscriptionMode` with a per-session `LiveEngineSlot` (off | engine) that the transcription worker reads before every VAD chunk; switching or toggling swaps the slot. Cloud providers implement the existing `TranscriptionProvider` trait by uploading each VAD chunk as WAV over HTTPS (reqwest). Defaults live in `transcript_settings` as `liveEngine` / `postMeetingEngine` JSON plus auto flags. Retranscription takes a full `EngineSelection`.

**Tech Stack:** Rust (tokio, reqwest 0.11, async-trait, sqlx/SQLite), Tauri 2 commands/events, Next.js/React/TypeScript, `bun:test`, `cargo test`, `wiremock` (new dev-dependency) for HTTP tests.

**Spec:** `docs/superpowers/specs/2026-11-15-cloud-arabic-transcription-design.md` (builds on Phase 1 branch `feature/record-only-playback`; Phase 1 spec/plan for context only).

## Global Constraints

- Branch: `feature/record-only-playback` continues (Phase 2 builds on Phase 1 code). Local commits only; never push or open PRs without the user's approval. Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Rust toolchain 1.99.1 (rustup override); run cargo with the shell sandbox disabled if "Operation not permitted". Baseline must be re-measured in Task 0.
- Recording always runs from start to stop; live transcription never affects the recording path (AGENTS.md: preserve both audio outputs; never block async tasks or audio callbacks).
- Defaults (exact): live transcription **off** at start; `autoTranscribeAfterStop = true`; `autoSummarizeAfterStop = true`; cloud default language `ar-en`.
- Language values (exact wire strings): `"ar"`, `"en"`, `"ar-en"`. No `"auto"`.
- Provider wire strings: `"parakeet"`, `"localWhisper"`, `"deepgram"`, `"openai"`, `"speechmatics"`.
- Parakeet is never offered/accepted with `ar` or `ar-en` (Rust rejects it; UI hides it).
- No audio is sent to a cloud provider without a stored consent for that provider — enforced in Rust, including background jobs.
- API keys are never logged; request/response bodies are never logged.
- Local fallback: `ar` / `ar-en` → `localWhisper` with language hint `ar`; `en` → `parakeet`.
- Post-meeting failure never deletes the existing transcript; transcripts are replaced only after the whole job succeeds.
- New UI copy in English.
- `live` behavior with local engines must match today's transcription output (same engine calls, same events).

## Review Focus

1. Network drops mid-meeting with a cloud engine: no VAD chunk is lost — each is transcribed by cloud, fallback, or recorded as an untranscribed range. → test in Task 7.
2. Toggling live off/on quickly several times: no duplicated or dropped `sequence_id`s, local model loaded once per session. → test in Task 2.
3. Switching engine while a slow cloud request is in flight: transcript updates still arrive in `sequence_id` order. → test in Task 2.
4. Wrong API key: one clear error, no retry loop, key absent from logs. → test in Task 5.
5. Arabic speech with the local Whisper fallback: the language hint passed is `ar`, never `en`/None (prevents translating Arabic to English). → test in Task 7.

---

### Task 0: Provider spike and baseline (controller + user)

**Files:** scripts only under `.superpowers/spike/` (git-excluded). No product code.

- [ ] **Step 1:** Re-measure baselines: `cd frontend && ~/.bun/bin/bun test tests` and `cd src-tauri && cargo test --lib`; record counts in the ledger.
- [ ] **Step 2:** User provides a 1–2 min mixed Arabic/English recording (`audio.mp4` from a Meetily record-only meeting) and puts keys in `.superpowers/spike/keys.env` (`DEEPGRAM_API_KEY`, `OPENAI_API_KEY`, `SPEECHMATICS_API_KEY`). Deepgram key verified 2026-11-15 (nova-3 accepts `language=ar`, `language=multi`, `language=multi&language_hint=ar&language_hint=en`).
- [ ] **Step 3:** Script `spike.sh` converts the sample to 16 kHz mono WAV with the bundled ffmpeg, splits it into ~10–20 s chunks, and sends each chunk to: Deepgram nova-3 (`language=ar`; `language=multi` + hints), OpenAI (`gpt-4o-transcribe`, prompt/hint for Arabic+English), Speechmatics (bilingual ar-en, batch). Record per-chunk latency and save transcripts side by side to `spike-results.md`.
- [ ] **Step 4:** User reads `spike-results.md` and picks the most accurate. Controller records `Ruling: first provider = X, second = Y` in the ledger; reject for live use any provider with median per-chunk latency > 3 s (it can still be post-meeting only).

### Task 1: Engine settings model and migration (Rust)

**Files:**
- Create: `frontend/src-tauri/src/audio/transcription/engine_selection.rs`; migration `frontend/src-tauri/migrations/20261115000000_engine_settings.sql`
- Modify: `frontend/src-tauri/src/audio/transcription/mod.rs`, `frontend/src-tauri/src/database/repositories/setting.rs` (`get/save_transcript_api_key` gain `speechmatics`), `frontend/src-tauri/src/database/models.rs:111`, `frontend/src-tauri/src/lib.rs` (register commands)

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "kebab-case")] pub enum TranscriptLanguage { Ar, En, ArEn }   // "ar","en","ar-en"
  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct EngineSelection { pub provider: String, pub model: String, pub language: TranscriptLanguage }
  impl EngineSelection {
      pub fn validate(&self) -> Result<(), String>;            // known provider; parakeet only with En
      pub fn is_cloud(&self) -> bool;
      pub fn local_fallback(&self) -> EngineSelection;          // per Global Constraints
      pub fn whisper_language_hint(&self) -> Option<String>;   // Ar|ArEn -> "ar", En -> "en"
  }
  #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(rename_all = "camelCase")]
  pub struct EngineSettings { pub live_engine: EngineSelection, pub post_meeting_engine: EngineSelection,
      pub live_starts_enabled: bool, pub auto_transcribe_after_stop: bool, pub auto_summarize_after_stop: bool,
      pub cloud_consent: std::collections::BTreeMap<String, bool> }
  pub async fn load_engine_settings(pool: &SqlitePool) -> Result<EngineSettings, String>; // migrates legacy row on first read
  pub async fn save_engine_settings(pool: &SqlitePool, s: &EngineSettings) -> Result<(), String>;
  ```
  Tauri commands `get_engine_settings() -> EngineSettings`, `save_engine_settings(settings: EngineSettings)`.
- Migration adds to `transcript_settings`: `liveEngine TEXT`, `postMeetingEngine TEXT`, `liveStartsEnabled INTEGER NOT NULL DEFAULT 0`, `autoTranscribeAfterStop INTEGER NOT NULL DEFAULT 1`, `autoSummarizeAfterStop INTEGER NOT NULL DEFAULT 1`, `cloudConsent TEXT`, `speechmaticsApiKey TEXT`.

- [ ] **Step 1: Failing tests** (in-memory SQLite with `sqlx::migrate!`, as in `transcript.rs` tests):
  - `language_wire_values`: serde of `Ar/En/ArEn` is `"ar"/"en"/"ar-en"`.
  - `parakeet_rejects_arabic`: `{parakeet, *, Ar}.validate()` and `ArEn` are `Err`; `En` is `Ok`; unknown provider `Err`.
  - `fallback_rules`: cloud `ArEn` → `localWhisper` with `whisper_language_hint() == Some("ar")`; cloud `En` → `parakeet`.
  - `legacy_row_migrates`: row `provider=localWhisper, model=large-v3` + global language `ar` → both selections `{localWhisper, large-v3, Ar}`; `live_starts_enabled=false`, auto flags `true`.
  - `legacy_cloud_provider_becomes_parakeet`: row `provider=deepgram` → selections `{parakeet, parakeet-tdt-0.6b-v3-int8, En}`.
  - `no_row_defaults`: empty table → parakeet/En for both.
  - `round_trip_save_load`, `speechmatics_api_key_round_trip`.
- [ ] **Step 2:** `cargo test --lib engine_selection` → FAIL.
- [ ] **Step 3:** Implement. Legacy language source: `crate::get_language_preference_internal()` (`"ar"`→Ar, anything else→En).
- [ ] **Step 4:** focused tests PASS; `cargo test --lib` matches baseline + new.
- [ ] **Step 5:** Commit `feat(transcription): engine selection settings with legacy migration`.

### Task 2: Swappable live engine slot in the worker (Rust)

**Files:**
- Create: `frontend/src-tauri/src/audio/transcription/live_slot.rs`
- Modify: `frontend/src-tauri/src/audio/transcription/worker.rs:181-349,405-470` (engine read per chunk; language from slot), `frontend/src-tauri/src/audio/transcription/engine.rs:149` (add `init_engine_for(app, &EngineSelection) -> Result<TranscriptionEngine, String>`)

**Interfaces:**
- Consumes: Task 1 `EngineSelection`.
- Produces:
  ```rust
  pub enum LiveState { Off, On { selection: EngineSelection, engine: TranscriptionEngine } }
  #[derive(Clone)] pub struct LiveEngineSlot { /* Arc<tokio::sync::RwLock<LiveState>> + Arc<Mutex<GapTracker>> */ }
  impl LiveEngineSlot {
      pub fn new_off() -> Self;
      pub async fn set(&self, next: LiveState, at_audio_time: f64);   // records off-ranges
      pub async fn current(&self) -> Option<(EngineSelection, TranscriptionEngine)>;
      pub fn untranscribed_ranges(&self, end_audio_time: f64) -> Vec<(f64, f64)>;
      pub fn ever_loaded_local_model(&self) -> bool;
  }
  pub fn start_transcription_task<R: Runtime>(app: AppHandle<R>, rx: UnboundedReceiver<AudioChunk>, slot: LiveEngineSlot) -> JoinHandle<()>;
  ```
  `TranscriptUpdate` gains `#[serde(skip_serializing_if = "Option::is_none")] provider: Option<String>, model: Option<String>, language: Option<String>`.
- Rule: the worker snapshots `slot.current()` **when it dequeues** a chunk; `Off` → chunk dropped (counted). Chunk order and `sequence_id` assignment unchanged.

- [ ] **Step 1: Failing tests** (use a fake `TranscriptionProvider` returning `"chunk-<id>"` with a configurable delay, wrapped as `TranscriptionEngine::Provider`):
  - `off_drops_chunks_and_records_range`: off for chunks 0–2, on for 3–5 → 3 updates, ranges `[(t0, t3)]`.
  - `toggle_quickly_no_dup_no_loss` (Review Focus 2): 20 chunks with on/off every 2 chunks → every on-chunk emitted exactly once, ids strictly increasing.
  - `switch_mid_flight_keeps_order` (Review Focus 3): engine A with 300 ms delay, switch to B (0 ms) after chunk 2 → emitted `sequence_id`s strictly increasing; chunks ≤2 carry provider A.
  - `update_carries_engine_fields`.
- [ ] **Step 2:** `cargo test --lib live_slot worker` → FAIL.
- [ ] **Step 3:** Implement; keep the single-worker design (`NUM_WORKERS = 1`) so ordering holds; whisper language from `selection.whisper_language_hint()`, not the global preference.
- [ ] **Step 4:** PASS; full `cargo test --lib` matches baseline.
- [ ] **Step 5:** Commit `feat(transcription): per-session swappable live engine slot`.

### Task 3: Start/stop/toggle commands replace TranscriptionMode (Rust)

**Files:**
- Modify: `frontend/src-tauri/src/audio/recording_commands.rs` (both start paths :431 and :666, stop :885), `frontend/src-tauri/src/lib.rs:489-507`, `frontend/src-tauri/src/audio/recording_manager.rs:546-551`, `frontend/src-tauri/src/audio/recording_saver.rs` (metadata)
- Delete or reduce: `frontend/src-tauri/src/audio/transcription_mode.rs` (keep only `effective_auto_save` logic inline if still needed; recording always saves now)

**Interfaces:**
- Consumes: Tasks 1–2.
- Produces:
  - Start commands take `live_engine: Option<EngineSelection>` (JS key `liveEngine`; `null` = live off) instead of `transcription_mode`. Model/consent validation runs only when `Some`.
  - Recording always saves (forced, like Phase 1 record_only) — `auto_save` no longer gates saving.
  - New commands: `set_live_transcription(selection: Option<EngineSelection>) -> Result<(), String>` (initialises the engine before swapping; on error the slot is unchanged); `get_live_transcription_state() -> Option<EngineSelection>`.
  - Event `live-transcription-changed { selection: Option<EngineSelection> }`.
  - `metadata.json`: replace `transcription_mode` with `live_engine_changes: [{audio_time, selection|null}]` and `untranscribed_ranges: [[start,end]]` (both `#[serde(default)]`; old files still parse).
  - Stop: `processing_transcripts` wait and model unload only if the slot is `On` at stop / `ever_loaded_local_model()`.

- [ ] **Step 1: Failing tests:** `metadata_parses_phase1_file` (has `transcription_mode`, no new fields) ; `metadata_round_trips_ranges_and_changes`; `stop_tears_down_only_if_local_model_loaded` (pure decision fn).
- [ ] **Step 2:** FAIL. **Step 3:** implement; remove `drain_channel` use (worker always runs). **Step 4:** PASS + full suite.
- [ ] **Step 5:** Commit `feat(recording): live transcription toggle commands; recording always saves`.

### Task 4: Frontend live toggle and engine picker

**Files:**
- Create: `frontend/src/lib/engine-settings.ts`, `frontend/src/components/LiveTranscriptionControl.tsx`
- Modify: `frontend/src/components/RecordingControls.tsx:17-70,512-535` (replace mode radiogroup), `frontend/src/services/recordingService.ts:95-107`, `frontend/src/hooks/useRecordingStart.ts` (3 paths), `frontend/src/hooks/useRecordingStop.ts:209` (ask Rust instead of sessionStorage)
- Delete: `frontend/src/lib/transcription-mode.ts` and its tests/usages
- Test: `frontend/tests/components/live-transcription-control.test.tsx`, update `tests/hooks/record-only-start.test.tsx` / `record-only-stop.test.tsx`

**Interfaces:**
- Produces (TS, mirrors Task 1):
  ```ts
  export type TranscriptLanguage = 'ar' | 'en' | 'ar-en';
  export interface EngineSelection { provider: string; model: string; language: TranscriptLanguage }
  export interface EngineSettings { liveEngine: EngineSelection; postMeetingEngine: EngineSelection; liveStartsEnabled: boolean;
    autoTranscribeAfterStop: boolean; autoSummarizeAfterStop: boolean; cloudConsent: Record<string, boolean> }
  export function getEngineSettings(): Promise<EngineSettings>;
  export function saveEngineSettings(s: EngineSettings): Promise<void>;
  export function setLiveTranscription(sel: EngineSelection | null): Promise<void>;
  export function getLiveTranscriptionState(): Promise<EngineSelection | null>;
  export function engineChoices(language: TranscriptLanguage, keys: Record<string, boolean>): EngineSelection[]; // hides parakeet for ar/ar-en, hides cloud without key
  ```
  `startRecordingWithDevices(mic, system, meetingName, liveEngine: EngineSelection | null)`.
- `LiveTranscriptionControl`: before recording = "Live transcript" switch (initial `liveStartsEnabled`) + engine/language picker (initial `liveEngine`); during recording = same switch and picker calling `setLiveTranscription`, with "Switching…" while pending and an error toast on failure (switch reverts). Also a disabled "Translate" switch with tooltip "Coming soon".
- Start model-ready check only when live is on at start.

- [ ] **Step 1: Failing tests:** `engineChoices hides parakeet for ar and ar-en`; `start passes liveEngine null when switch is off`; `toggling during recording calls set_live_transcription and reverts on error`; `stop flow waits for transcription only when get_live_transcription_state returns non-null`.
- [ ] **Step 2:** FAIL. **Step 3:** implement; restore all stubbed globals in `afterAll`. **Step 4:** `bun test tests` + `tsc --noEmit` clean.
- [ ] **Step 5:** Commit `feat(ui): live transcription switch and engine picker during recording`.

### Task 5: Cloud provider core + first provider (Rust)

**Files:**
- Create: `frontend/src-tauri/src/audio/transcription/cloud/{mod.rs,wav.rs,http.rs,<first>.rs}`
- Modify: `frontend/src-tauri/Cargo.toml` (`[dev-dependencies] wiremock = "0.6"`), `engine.rs` (`init_engine_for` builds cloud engines), `engine.rs:55` (`validate_transcription_model_ready` → `validate_selection_ready(app, &EngineSelection)`: key present + consent for cloud)

**Interfaces:**
- Produces:
  ```rust
  pub fn encode_wav_16k_mono(samples: &[f32]) -> Vec<u8>;            // PCM16 LE, 44-byte header
  pub enum CloudErrorKind { Auth, RateLimited { retry_after_ms: Option<u64> }, Transient, Other }
  pub struct CloudProvider { kind: CloudKind, client: reqwest::Client, base_url: String, api_key: String, model: String, language: TranscriptLanguage }
  impl CloudProvider { pub fn new(kind: CloudKind, base_url: Option<String>, api_key: String, model: String, language: TranscriptLanguage, consent: bool) -> Result<Self, String>; }
  // impl TranscriptionProvider for CloudProvider; errors map to TranscriptionError::EngineFailed("<kind>:<status>") and expose classify(&TranscriptionError) -> CloudErrorKind
  ```
  `new` returns `Err` when `consent == false` (the consent gate). Request timeout 15 s. Provider-specific URL/params per the spike's winning request (Task 0).

- [ ] **Step 1: Failing tests** (wiremock server as `base_url`):
  - `wav_header_and_length`: 16000 samples → 32044 bytes, RIFF/WAVE/fmt/data, rate 16000, 1 channel, 16 bits.
  - `sends_expected_request_and_parses_text` for the first provider (method, path, auth header scheme, language params for `ar-en`, body is WAV) → `TranscriptResult.text`.
  - `auth_error_is_classified_and_not_retried` (401 → `Auth`; mock asserts exactly 1 call) (Review Focus 4).
  - `rate_limit_classified_with_retry_after` (429 + `Retry-After: 2`).
  - `refuses_without_consent`.
  - `api_key_never_in_error_strings`: error `Display` for all classes does not contain the key.
- [ ] **Step 2:** FAIL. **Step 3:** implement; no logging of key/body (use `perf_debug!` only for status + latency). **Step 4:** PASS + full suite.
- [ ] **Step 5:** Commit `feat(transcription): cloud provider core and <first> adapter`.

### Task 6: Post-meeting transcription with any engine (Rust + UI)

**Files:**
- Modify: `frontend/src-tauri/src/audio/retranscription.rs:91-120,173-470,781-800`, `frontend/src/components/MeetingDetails/RetranscribeDialog.tsx:75,217`, `frontend/src/hooks/useTranscriptionModels.ts`, `frontend/src/components/MeetingDetails/TranscribeNowCard.tsx`
- Test: Rust tests in `retranscription.rs`; `frontend/tests/components/retranscribe-dialog-engine.test.tsx`

**Interfaces:**
- `start_retranscription_command(app, meeting_id, meeting_folder_path, selection: EngineSelection)` (JS key `selection`); old `language/model/provider` args removed and all callers updated.
- Cloud selections transcribe segments with up to 3 in flight (`futures::stream::buffered(3)`, preserving order); local unchanged (sequential).
- Any segment failing after one retry (or `Auth` immediately) aborts the job **before** the DELETE+INSERT transaction; `retranscription-error` payload gains `kind: "auth"|"network"|"rate_limit"|"other"`.
- Dialog defaults to `postMeetingEngine`, lists `engineChoices(...)`.

- [ ] **Step 1: Failing tests:** `cloud_failure_keeps_existing_transcripts` (seed 2 transcript rows, mock provider fails on segment 3 → rows unchanged); `cloud_results_inserted_in_order_with_concurrency` (mock delays reversed → DB order by audio_start_time correct); dialog test `defaults to postMeetingEngine and sends selection`.
- [ ] **Step 2:** FAIL. **Step 3:** implement (make the per-segment transcribe call go through a `TranscriptionEngine` built by `init_engine_for` so it is mockable). **Step 4:** PASS, both suites + tsc.
- [ ] **Step 5:** Commit `feat(retranscription): any engine, all-or-nothing replace, bounded concurrency`.

### Task 7: Live failure handling and fallback (Rust)

**Files:**
- Modify: `frontend/src-tauri/src/audio/transcription/worker.rs` (per-chunk error path), `live_slot.rs`
- Test: in `worker.rs` / `live_slot.rs` tests

**Interfaces:**
- Per chunk with a cloud engine: `Transient` → wait 1 s, retry once; `RateLimited` → wait `retry_after_ms` (cap 5 s) then retry once; `Auth` → no retry. Still failing → build fallback via `init_engine_for(selection.local_fallback())`; if ready: transcribe this chunk with it, swap the slot to the fallback, emit `live-transcription-changed` and `transcription-warning { kind: "fallback", from, to }`; if not ready: emit `transcript-gap { audio_start_time, audio_end_time }` and add the range to untranscribed ranges.

- [ ] **Step 1: Failing tests** (fake providers): `transient_then_success_retries_once`; `persistent_failure_falls_back_and_swaps_slot`; `auth_failure_no_retry_then_fallback`; `fallback_unavailable_records_gap_no_loss` (Review Focus 1: every chunk ends as update or gap); `fallback_for_ar_en_uses_whisper_hint_ar` (Review Focus 5: fake whisper records the hint == "ar").
- [ ] **Step 2:** FAIL. **Step 3:** implement without blocking the receive loop (waits happen in the worker task, the channel keeps buffering). **Step 4:** PASS + full suite.
- [ ] **Step 5:** Commit `feat(transcription): live retry and local fallback without losing chunks`.

### Task 8: After-stop pipeline: auto transcribe then auto summarize (UI)

**Files:**
- Modify: `frontend/src/hooks/useRecordingStop.ts:423-475`, `frontend/src/lib/background-transcription.ts`, `frontend/src/app/meeting-details/page.tsx:67-119`, `frontend/src/app/meeting-details/page-content.tsx:172-226`, `frontend/src/hooks/meeting-details/useBackgroundTranscription.ts`
- Test: `frontend/tests/hooks/after-stop-pipeline.test.tsx`

**Interfaces:**
- After save: read `getEngineSettings()` and metadata (`untranscribed_ranges`, via a new Rust command `get_recording_metadata(folder_path) -> {untranscribed_ranges, live_engine_changes}` added in this task).
  - If `autoTranscribeAfterStop` and (no transcripts or any untranscribed range) → start retranscription with `postMeetingEngine`, mark meeting for auto-summary.
  - Else if `autoSummarizeAfterStop` and transcripts exist → navigate with `source=recording` (existing auto-summary path), but that path must use `autoSummarizeAfterStop` instead of localStorage `isAutoSummary`.
  - When a marked meeting's `retranscription-complete` arrives (page open or later open), run `handleGenerateSummary('')` once if `autoSummarizeAfterStop`.
- `canAutoTranscribe` (local-only) is removed; readiness = `validate_selection_ready`.
- Gap notice on the meeting page when ranges exist and no retranscription ran: "Parts of this meeting were not transcribed" + "Transcribe whole meeting".

- [ ] **Step 1: Failing tests:** `no live → transcribes with postMeetingEngine then summarizes once`; `full live coverage → skips transcription, summarizes`; `auto flags off → does neither`; `summary not triggered twice when page reopens`.
- [ ] **Step 2:** FAIL. **Step 3:** implement. **Step 4:** PASS, tsc clean.
- [ ] **Step 5:** Commit `feat: transcribe and summarize automatically after each meeting`.

### Task 9: Settings UI, keys, consent (UI + small Rust)

**Files:**
- Modify: `frontend/src/components/TranscriptSettings.tsx` (restructure into "Live transcription" and "After the meeting" sections), `frontend/src/components/RecordingSettings.tsx` (auto flags; remove Phase 1 toggle), `frontend/src/contexts/ConfigContext.tsx:113,162`
- Create: `frontend/src/components/CloudConsentDialog.tsx`; Rust command `test_transcription_api_key(provider) -> Result<(), String>` (tiny silent-audio request through `CloudProvider`, bypassing consent only for this zero-content probe)
- Test: `frontend/tests/components/transcript-settings-engines.test.tsx`

**Interfaces:**
- Selecting a cloud provider without consent opens `CloudConsentDialog` ("Meeting audio will be sent to {Provider} for transcription."); accept → `cloudConsent[provider]=true` saved; cancel → selection reverts.
- Key fields for deepgram/openai/speechmatics (password inputs, existing save path `api_save_transcript_api_key` or equivalent) + "Test key".
- Warning when a cloud engine with `ar`/`ar-en` is selected and no multilingual Whisper model is downloaded: "No local engine supports Arabic; if the internet drops, Arabic speech won't be transcribed until you re-transcribe."

- [ ] **Step 1: Failing tests:** `consent dialog blocks cloud selection until accepted`; `parakeet hidden for ar-en`; `arabic fallback warning shown without whisper model`; `test key shows success/failure`.
- [ ] **Step 2:** FAIL. **Step 3:** implement. **Step 4:** PASS, tsc clean.
- [ ] **Step 5:** Commit `feat(settings): live and post-meeting engines, cloud keys and consent`.

### Task 10: Second cloud provider

**Files:** Create `frontend/src-tauri/src/audio/transcription/cloud/<second>.rs`; register in `CloudKind`; UI lists it.
- [ ] Mirror Task 5's provider tests for the second provider (request shape, parse, 401, 429). If the spike showed latency > 3 s per chunk, mark it post-meeting-only (`engineChoices` hides it from the live picker) and add that test.
- [ ] Commit `feat(transcription): <second> cloud adapter`.

### Task 11: Phase verification (controller + user)

- [ ] Both suites + tsc; failures only those in the Task 0 baseline.
- [ ] Manual, in `pnpm run tauri:dev`: (1) default meeting: record 2 min mixed speech → auto transcription with post-meeting engine → auto summary in Claude; (2) live switch on mid-meeting with cloud engine, off, on again → transcript only for on-periods, gap notice after stop; (3) switch engine mid-meeting; (4) Wi-Fi off during live cloud → fallback toast, no gaps if Whisper multilingual present; (5) wrong key → one clear error; (6) consent dialog on first cloud selection; (7) Phase 1 checks still pass (player, recovery).
- [ ] Report results; no push without approval.

### Task 12 (added 2026-11-16, user request): Custom OpenAI-compatible transcription endpoint

**Files:** `frontend/src-tauri/src/audio/transcription/cloud/{openai.rs,mod.rs}` (reuse the OpenAI adapter with a configurable base URL), settings (`engine_selection.rs` or a new `custom_stt` settings row: `customSttBaseUrl`, `customSttModel`), key column `customSttApiKey` (migration), presence/test-key commands, UI fields in `TranscriptSettings.tsx`, `engineChoices`.
- Provider wire string `"custom-openai"`; display "Custom (OpenAI-compatible)". Request = OpenAI transcription request (`POST {base_url}/audio/transcriptions`, multipart `file`, `model`, `response_format=json`) with the user's base URL (e.g. `https://oroute.sslab.om/v1`) and model (e.g. `nidal-stt`, a router over Groq Whisper).
- Language mapping for Whisper-backed routers: `ar` → `language=ar`; `en` → `language=en`; `ar-en` → `language=ar` + prompt "The speakers mix Arabic and English. Write English words in English as spoken; do not translate." (Whisper translates Arabic to English when the hint is wrong.)
- Consent key `cloudConsent["custom-openai"]`; base URL validated (https only, no credentials in URL); key never reaches the webview.
- [ ] Failing tests (wiremock): request to the custom base URL with model and language/prompt mapping; 401/429/5xx classification; https-only validation; UI shows the provider when base URL + key are saved; consent dialog.
- [ ] Implement, both suites + tsc, commit `feat(transcription): custom OpenAI-compatible endpoint`.
