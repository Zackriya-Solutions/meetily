# Live English→Arabic Translation Implementation Plan (Phase 3)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A "Translate" switch usable mid-meeting (only while live transcript is on) shows an Arabic translation under every English transcript line within seconds; English lines of recorded meetings can be translated afterwards, and translations are re-run automatically after post-meeting re-transcription.

**Architecture:** The transcription worker forwards final updates over an in-process channel to a new Rust translation worker, which filters English lines (`needs_translation`), keeps two lines of context, coalesces a backlog, calls Claude (default) or Ollama through `summary/llm_client.rs`, and emits `translation-update`. Translations persist in `transcripts.json` during recording and in new `transcripts` columns. A `translate_meeting` command handles post-meeting translation.

**Tech Stack:** Rust (tokio, reqwest via `llm_client`), Tauri 2, Next.js/TypeScript, `cargo test`, `bun:test`, `wiremock` (already a dev-dependency).

**Spec:** `docs/superpowers/specs/2026-11-15-live-translation-design.md` (builds on `2026-11-15-cloud-arabic-transcription-design.md`).

## Global Constraints

- Starts after Phase 2 Task 7 is committed (it edits `worker.rs`). Same branch `feature/record-only-playback`; local commits only, messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Rust 1.99.1 pinned; run cargo with the shell sandbox disabled if "Operation not permitted". Never call real Claude/Ollama in tests (wiremock / fake client).
- Translate only lines where Arabic letters < 30% of (Arabic + Latin) letters AND ≥ 3 Latin-script words. Never translate Arabic→English.
- Translate switch works only while live transcript is on; turning live off turns translation off; turning live on again does not re-enable it.
- Translation never blocks transcription, the recording path, or the appearance of the English line.
- Default provider `claude`, default model `claude-opus-5-5` with `output_config.effort = "low"`; no `temperature`; handle `stop_reason: "refusal"` as `failed`. `claude-haiku-5-5` is a user-selectable model. Optional provider `ollama`.
- Nothing is sent to Claude for translation without stored consent `cloudConsent["claude-translation"]`, checked in Rust (background jobs included).
- Every English final line ends as `ok` or `failed` (retryable) — never silently dropped.
- API keys and meeting text never logged.
- New UI copy in English; Arabic lines rendered `dir="rtl" lang="ar"`.
- Per the user's instruction: no per-task reviewer; one whole-branch review at the end.

## Review Focus

1. Mixed line "تمام بس الـ revenue أقل من الـ forecast" must NOT be translated; "OK let's review the Q4 numbers" must. → Task 1 tests.
2. Slow Claude (3 s/line) with fast speech: backlog coalesces, every line still gets its own translation in order, delay badge shown. → Task 2 tests.
3. Translation in flight when live is switched off or recording stops: the line still ends `ok`/`failed` and is persisted. → Tasks 3, 5 tests.
4. Bad API key: one clear error, switch turns off, no retry loop. → Task 2 test.
5. Post-meeting re-transcription deletes translations: they are regenerated automatically when `translation_used`. → Task 6 test.

---

### Task 1: Detection, settings, schema

**Files:** Create `frontend/src-tauri/src/translation/{mod.rs,detect.rs,settings.rs}`; migration `frontend/src-tauri/migrations/20261115010000_translation.sql`; modify `engine_selection.rs` (or settings) to add translation fields; `lib.rs` (module + commands).

**Interfaces (produces):**
```rust
pub fn needs_translation(text: &str) -> bool;
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)] #[serde(rename_all = "camelCase")]
pub struct TranslationSettings { pub translation_provider: String /* "claude"|"ollama" */, pub translation_model: String, pub translation_starts_enabled: bool }
pub async fn load_translation_settings(pool: &SqlitePool) -> Result<TranslationSettings, String>; // defaults: claude, claude-opus-5-5, false
pub async fn save_translation_settings(pool: &SqlitePool, s: &TranslationSettings) -> Result<(), String>;
```
Commands `get_translation_settings`, `save_translation_settings`. Migration: `transcript_settings` += `translationProvider TEXT`, `translationModel TEXT`, `translationStartsEnabled INTEGER NOT NULL DEFAULT 0`; `transcripts` += `translation TEXT`, `translation_lang TEXT`, `translation_provider TEXT`.

- [ ] **Step 1: Failing tests:** `english_sentence_translated` ("OK let's review the Q4 numbers" → true); `arabic_sentence_skipped`; `mostly_arabic_with_english_terms_skipped` ("تمام بس الـ revenue في الربع الأخير أقل من الـ forecast" → false); `short_english_skipped` ("OK thanks" → false); `numbers_only_skipped`; `settings_defaults_and_round_trip`; `transcripts_translation_columns_exist`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** focused + full `cargo test --lib`. **Step 5:** commit `feat(translation): detection, settings and schema`.

### Task 2: Translation worker with Claude

**Files:** Create `frontend/src-tauri/src/translation/{worker.rs,client.rs,prompt.rs}`; modify `frontend/src-tauri/src/summary/llm_client.rs` (`ClaudeRequest` gains `#[serde(skip_serializing_if="Option::is_none")] output_config: Option<serde_json::Value>`; Claude branch surfaces `stop_reason`).

**Interfaces (produces):**
```rust
pub struct LineToTranslate { pub sequence_id: u64, pub text: String, pub audio_start_time: f64 }
pub enum TranslationStatus { Ok, Pending, Failed }
pub struct TranslationUpdate { pub sequence_id: u64, pub text: Option<String>, pub status: TranslationStatus, pub provider: String } // emitted as "translation-update"
#[async_trait] pub trait Translator: Send + Sync {
    async fn translate(&self, lines: &[LineToTranslate], context: &[(String, String)]) -> Result<Vec<String>, TranslateError>; // same length/order as lines
}
pub enum TranslateError { Auth, Refusal, Transient(String), BadShape }
pub struct ClaudeTranslator { /* api key, model, base_url (overridable for tests) */ }
pub fn spawn_translation_worker(rx: UnboundedReceiver<LineToTranslate>, translator: Arc<dyn Translator>, sink: impl TranslationSink + 'static) -> JoinHandle<()>;
```
Rules (exact): context = last 2 `(english, arabic)` pairs; coalesce when queue ≥ 3 lines or oldest waiting ≥ 10 s (numbered JSON in/out; on `BadShape` retry each line singly); `Transient` → one retry after 1 s, then `Failed`; `Auth` → `Failed` for the line, emit `translation-error {kind:"auth", message}` once and stop translating (switch off); `Refusal` → `Failed`. Emit `Pending` when a line is queued, then `Ok`/`Failed`. Emit `translation-delay {seconds}` while the oldest queued line waits ≥ 5 s.

- [ ] **Step 1: Failing tests** (fake `Translator` + wiremock for `ClaudeTranslator`): `claude_request_shape` (model, `output_config.effort=="low"`, no `temperature`, system prompt asks for Arabic only, context included); `parses_text_and_refusal`; `ordered_updates_one_per_line`; `backlog_coalesces_and_preserves_order` (Review Focus 2; paused tokio time); `bad_shape_falls_back_to_single_lines`; `transient_retry_once_then_failed`; `auth_stops_and_emits_error_once` (Review Focus 4; mock asserts 1 call).
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** focused + full suite. **Step 5:** commit `feat(translation): translation worker with Claude`.

### Task 3: Translate switch and wiring to live transcription (Rust)

**Files:** Modify `frontend/src-tauri/src/audio/transcription/worker.rs` (forward final updates to an optional translation sender), `live_slot.rs` or a new `translation/session.rs` (session state), `audio/recording_commands.rs` (start/stop), `recording_saver.rs` (`translation_used`, `translation_changes` in metadata, `#[serde(default)]`), `lib.rs`.

**Interfaces (produces):**
- `set_live_translation(enabled: bool) -> Result<(), String>`: error "Turn on live transcript first" when live is off; consent + key checked for Claude; builds translator from `TranslationSettings`.
- `get_live_translation_state() -> bool`; event `live-translation-changed {enabled}`.
- Turning live transcription off (user or fallback) turns translation off and emits the event.
- Start command takes optional `translation: bool` (JS `translation`) applied only if live starts on.
- On stop: worker drains its queue up to 10 s; remaining lines are emitted `Failed`.

- [ ] **Step 1: Failing tests:** `translation_requires_live_on`; `live_off_turns_translation_off`; `live_on_again_does_not_reenable`; `only_needs_translation_lines_forwarded`; `stop_drains_or_fails_remaining` (Review Focus 3); `metadata_records_translation_used`.
- [ ] **Step 2:** RED. **Step 3:** implement (forwarding must be non-blocking: unbounded send, never await the translator in the transcription worker). **Step 4:** full suite. **Step 5:** commit `feat(translation): live translate switch wired to transcription`.

### Task 4: Live UI

**Files:** Modify `frontend/src/components/LiveTranscriptionControl.tsx` (enable Translate switch), the live transcript view component(s) rendering `transcript-update` (find via `transcriptService.ts` listeners), `frontend/src/lib/engine-settings.ts` (translation settings + commands); create `frontend/src/lib/translation.ts`.
- Translate switch: enabled only when live is on (tooltip "Turn on live transcript first"); calls `set_live_translation`; reverts on error with toast; listens to `live-translation-changed`.
- Under each English line: Arabic text (`dir="rtl" lang="ar"`, muted), "Translating…" when pending, "Translation failed · Retry" when failed (Retry → command `retry_translation(sequence_id)` added in this task on the Rust side, re-queues the line); delay badge from `translation-delay`.
- Copy button (recording page, `TranscriptContext.copyTranscript`): include each line's Arabic translation on the next line (`    ↳ <arabic>`) when present.
- [ ] **Step 1: Failing tests:** `copy includes arabic translations under english lines`; `translate switch disabled while live off`; `shows arabic under the matching sequence_id`; `pending and failed states render`; `retry calls retry_translation`.
- [ ] **Step 2:** RED. **Step 3:** implement; restore stubbed globals. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(ui): live Arabic translation under English lines`.

### Task 5: Persistence during and after recording

**Files:** `recording_saver.rs` (`TranscriptSegment.translation: Option<String>`), translation sink writes to the saver, `api/api.rs` save payload + `database/repositories/transcript.rs` insert translation columns, frontend save path (`useRecordingStop.ts` / storage service) includes translations, late-translation DB update by `folder_path` + `audio_start_time`.
- [ ] **Step 1: Failing tests:** `segment_translation_written_to_transcripts_json`; `save_transcript_persists_translation_columns`; `late_translation_updates_db_by_folder_and_time` (Review Focus 3); frontend `stop saves translations with segments`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** both suites + tsc. **Step 5:** commit `feat(translation): persist translations`.

### Task 6: Post-meeting translation and re-translation after re-transcription

**Files:** Create `frontend/src-tauri/src/translation/meeting.rs` (`translate_meeting(meeting_id)` command, bounded concurrency 3, progress `translation-progress`, cancel `cancel_translate_meeting`), modify `audio/retranscription.rs` completion path (if metadata `translation_used` → start `translate_meeting`), meeting page (`page-content.tsx`): "Translate to Arabic" button + progress, "Show translation" toggle; transcript panel renders translations.
- [ ] **Step 1: Failing tests:** `translates_only_untranslated_english_rows`; `failed_rows_retried_on_second_run`; `retranscription_with_translation_used_triggers_translate` (Review Focus 5); UI `translate button shows progress and fills lines`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** both suites + tsc. **Step 5:** commit `feat(translation): translate recorded meetings and re-translate after re-transcription`.

### Task 7: Ollama provider, settings section, consent

**Files:** `translation/client.rs` (`OllamaTranslator` via `llm_client` Ollama branch), settings UI section "Translation" (provider, model list — Claude models fetched from the account like summaries; Ollama from `ollama list`; "Start meetings with translation on"), consent dialog for Claude translation ("Transcript text will be sent to Anthropic for translation."), Rust consent check already in Task 3.
- [ ] **Step 1: Failing tests:** `ollama_request_shape` (wiremock); `settings section saves provider and model`; `consent dialog blocks enabling translation until accepted`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** both suites + tsc. **Step 5:** commit `feat(translation): Ollama provider, settings and consent`.

### Task 8: Verification (controller + user)

- [ ] Both suites + tsc; failures only the known `test_builtin_mic_detection`.
- [ ] Manual in `pnpm run tauri:dev`: live on + translate on in a mixed meeting → English lines get Arabic under them, Arabic lines untouched; switch translate off/on; turn live off (translate turns off); stop → translations saved; re-transcription → translations regenerated; compare Opus 5.5 (effort low) vs Haiku 5.5 latency/quality for the user's choice.
