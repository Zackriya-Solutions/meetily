# Speak Translated Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The user speaks (or types) Arabic; the app transcribes it, translates it to English with Claude (plus a back-translation for checking), speaks it in the user's cloned ElevenLabs voice into the BlackHole virtual microphone that Meet uses — in Auto or Review mode, with enrichment never spoken before approval.

**Architecture:** A new Rust module `speak/` owns an independent pipeline: its own cpal input stream → its own `ContinuousVadProcessor` + `ScribeLiveSession` (language `ar`) → a streaming Claude request returning `{translation, improved, back_translation}` → a `TtsProvider` (ElevenLabs HTTP stream) → a cpal output stream on the chosen device with a single-source selector (speech / raw passthrough / silence). State is owned in Rust and pushed to the UI by events; the main-window panel, the floating widget and global shortcuts drive it through commands. The existing recording and meeting-transcription paths are untouched.

**Tech Stack:** Rust (cpal 0.15, tokio, reqwest stream/SSE, rubato via existing `audio_processing::resample`, sqlx migration, `tauri-plugin-global-shortcut`), Anthropic Messages API (streaming, `cache_control`), ElevenLabs TTS `POST /v1/text-to-speech/{voice_id}/stream`, Next.js/TypeScript, `cargo test --lib`, `bun:test`, `tsc`.

**Spec:** `docs/superpowers/specs/2026-11-21-speak-translated-design.md` (Arabic; section «قرارات حُسمت بعد مراجعة المنفّذ» is binding; direct mode is deferred).

## Global Constraints

- Branch `feature/record-only-playback`; local commits only; explicit `git add <paths>`; messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Language pair: speech/typed text Arabic → spoken English. English input detected by `translation::detect` is spoken as-is after a light correction (no translation).
- Modes: `"review"` (default) | `"auto"`. Review never speaks before `speak_send`. Enrichment additions are never spoken before `speak_accept_enrichment`, in both modes; an accepted addition is spoken as a follow-up sentence.
- Enhancement levels reuse `translation::prompt::EnhanceLevel` and the same "never change numbers, dates, names, commitments, decisions" rules; enrichment reuses `translation::enrich::{build_enrich_prompt, parse_proposals, screen}`.
- Claude: model from speak settings, default `claude-opus-5-5`, `output_config.effort: "low"`, streaming; the JSON output puts `"translation"` FIRST so speech can start when that field closes; cached prefix (instructions + rolling summary + glossary) with `cache_control: {"type":"ephemeral"}`; context = last 4–6 meeting lines when a recording is active, empty otherwise.
- TTS: ElevenLabs `eleven_flash_v2_5`, `output_format=pcm_24000`, voice = settings `voiceId`; resampled to the output device rate. Key = the existing ElevenLabs key saved for transcription (`cloud::commands` provider `"elevenlabs"`).
- STT: default ElevenLabs Scribe v3 Live, language `ar`, audio sent only during VAD speech segments; session closed when idle (existing behaviour of `ScribeLiveSession`).
- Output: one source at a time on the output device — speaking, or raw mic passthrough (only while paused and `passThroughWhenPaused`), or silence. Never raw mic while active. Optional monitor to the default output device (off by default).
- Rejected as speak microphone: any device whose name contains `BlackHole` and the selected output device.
- Running requires a non-empty `voiceId` and a selected output device; otherwise start fails with a user-facing message.
- Without a recording, utterances live in memory only; with a recording, `spoken` utterances are saved to the meeting transcript as speaker `"Me (translated)"` with the Arabic in the original text and the English in the translation field; discarded/failed ones are not saved. The audio recording is unchanged.
- Cost counter per session: seconds of audio sent to STT and characters sent to TTS; no cap.
- Direct mode: only a disabled switch and a `test_realtime_translation_access` command (WebSocket handshake to `wss://api.elevenlabs.io/v1/translation/realtime?target_language=en&voice_id=…` → `"available" | "denied" | "error"`).
- Global shortcuts, registered only while the feature is enabled: ⌥⇧S toggle start/pause, ⌥⏎ send oldest pending, ⌥⌫ discard oldest pending; a taken shortcut yields a visible message, not a failure.
- Never log transcript text, translations, voice IDs or keys. No work on audio callbacks beyond copying into channels. macOS verified manually; other platforms must compile.
- Per the user's instruction: one implementer agent per task, no per-task reviewer; one whole-branch review at the end.

## Review Focus

1. Review mode + global ⌥⏎ while Meet is focused → only the oldest pending utterance is spoken, once. → Task 4 test `send_speaks_oldest_pending_once`.
2. User keeps talking while a sentence is being spoken → new utterances queue in order; Stop clears queue and cuts current audio. → Task 3 test `queue_order_and_stop`.
3. Pause mid-speech → current audio is cut, output switches to passthrough (if enabled) with no overlap of both sources. → Task 3 test `pause_switches_source_without_overlap`.
4. Claude/TTS failure → utterance `failed` with retry; nothing partial is spoken; pipeline keeps listening. → Task 4 test `failure_marks_failed_and_continues`.
5. Speak mic = BlackHole or output device → rejected at save and at start. → Task 1 test `rejects_loopback_input`.

---

### Task 1: Settings, devices and cost counter (Rust)

**Files:** Create `frontend/src-tauri/src/speak/{mod.rs,settings.rs,devices.rs,cost.rs,commands.rs}`; migration `frontend/src-tauri/migrations/20261121010000_speak_settings.sql`; modify `lib.rs` (module + commands).

**Interfaces — Produces:**
- `SpeakSettings { enabled: bool, mode: String /*"review"|"auto"*/, level: String, input_device: Option<String>, output_device: Option<String>, stt_provider: String /*"elevenlabs"*/, stt_model: String /*"scribe_v3_live"*/, translation_model: String, tts_provider: String /*"elevenlabs"*/, tts_model: String /*"eleven_flash_v2_5"*/, voice_id: String, pass_through_when_paused: bool /*true*/, monitor: bool /*false*/ }` (serde camelCase), `load_speak_settings(pool) -> Result<SpeakSettings,String>`, `save_speak_settings(pool,&SpeakSettings)`, `SpeakSettings::validate(&self, outputs:&[String]) -> Result<(),String>`.
- `devices::is_loopback_input(name:&str, output:Option<&str>) -> bool`; `devices::list() -> SpeakDevices { inputs: Vec<String>, outputs: Vec<String>, blackhole: Option<String> }`.
- `cost::CostCounter { add_stt_seconds(f64), add_tts_chars(usize), snapshot() -> SpeakCost { stt_seconds: f64, tts_chars: usize } }`.
- Commands `get_speak_settings`, `save_speak_settings`, `list_speak_devices`.

- [ ] **Step 1: Failing tests:** `defaults_and_round_trip` (mode `review`, passthrough true, monitor false, models as above, voice_id empty); `rejects_loopback_input` (`"BlackHole 2ch"` and input == output rejected; built-in mic accepted); `validate_requires_voice_and_output_only_when_enabled`; `cost_counter_accumulates`; `blackhole_detected_from_names`.
- [ ] **Step 2:** RED. **Step 3:** implement (device listing via cpal behind a small fn taking names so detection is testable). **Step 4:** `cargo test --lib speak`. **Step 5:** commit `feat(speak): settings, devices and cost counter`.

### Task 2: Streaming translation for the user's speech (Rust)

**Files:** Create `speak/translate.rs`; modify `translation/client.rs` only to add a streaming send helper reused here (non-streaming paths unchanged).

**Interfaces — Consumes:** `EnhanceLevel`, `detect::needs_translation`, rolling summary/glossary accessors used by `translation/session.rs`.
**Produces:**
- `SpeakContext { rolling_summary: Option<String>, glossary: Vec<String>, recent_lines: Vec<String> }`.
- `build_speak_request(model:&str, level:EnhanceLevel, ctx:&SpeakContext, arabic:&str, english_input: bool) -> serde_json::Value` — system blocks with `cache_control` on the last fixed block; asks for JSON `{"translation":"…","improved":"…","back_translation":"…"}` in that key order.
- `TranslationStream` yielding `SpeakDelta::TranslationReady(String)` then `SpeakDelta::Done(SpeakResult { translation, improved, back_translation })` or `SpeakDelta::Failed(TranslateError)`.
- `extract_closed_field(partial_json:&str, key:&str) -> Option<String>` (incremental extractor; handles escapes and `\uXXXX`).
- `async fn translate_streaming(client:&ClaudeTranslator, body) -> impl Stream<Item=SpeakDelta>` over Anthropic SSE `content_block_delta`/`text_delta`.

- [ ] **Step 1: Failing tests:** `request_puts_translation_first_and_caches_prefix_only`; `extract_closed_field_waits_for_closing_quote` (partial `{"translation":"We need` → None; with `…week.",` → Some); `extract_handles_escapes`; `sse_stream_emits_translation_ready_before_done` (mock server, chunked deltas); `english_input_requests_correction_not_translation`; `rules_forbid_changing_numbers_names` (prompt text); `http_error_yields_failed`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `cargo test --lib speak translation`. **Step 5:** commit `feat(speak): streaming Arabic→English translation with back-translation`.

### Task 3: TTS, output device and speaking queue (Rust)

**Files:** Create `speak/{tts.rs,output.rs,queue.rs}`; command `test_speak_voice(text?)` in `speak/commands.rs`.

**Interfaces — Produces:**
- `trait TtsProvider: Send+Sync { async fn synthesize(&self, text:&str) -> Result<BoxStream<Result<Vec<f32>,TtsError>>, TtsError>; fn sample_rate(&self)->u32 }`; `ElevenLabsTts::new(api_key, voice_id, model, base_url)` posting to `/v1/text-to-speech/{voice_id}/stream?model_id=…&output_format=pcm_24000`; errors map 401/403/404 (bad voice) to user-facing messages.
- `enum OutputSource { Silence, Speech, Passthrough }`; `OutputSink::open(device:&str, monitor:bool) -> Result<OutputSink,String>`, `sink.set_source(OutputSource)`, `sink.push_speech(&[f32], rate)`, `sink.push_passthrough(&[f32], rate)`, `sink.cut_speech()`; resamples to device rate; samples of a non-current source are dropped, never mixed.
- `SpeakQueue` (async): `enqueue(id:u64, text:String)`, `stop()` (clears queue + `cut_speech`), emits `QueueEvent::{Speaking(id), Spoken(id), Failed(id, String)}`; adds TTS chars to `CostCounter`.

- [ ] **Step 1: Failing tests:** `elevenlabs_request_shape` (URL, `xi-api-key`, body `{"text"}`, pcm_24000); `bad_voice_maps_to_clear_error`; `queue_order_and_stop` (mock TTS; three items speak in order; stop mid-second → third never speaks, second cut); `pause_switches_source_without_overlap` (sink fed both; only current source reaches the device buffer); `resampled_to_device_rate`; `tts_chars_counted`.
- [ ] **Step 2:** RED. **Step 3:** implement (device I/O behind a trait so the sink is testable without hardware). **Step 4:** `cargo test --lib speak`. **Step 5:** commit `feat(speak): text-to-speech, output device and speaking queue`.

### Task 4: Capture, session orchestration, commands and shortcuts (Rust)

**Files:** Create `speak/{capture.rs,session.rs}`; extend `speak/commands.rs`; `Cargo.toml` + `tauri.conf.json`/capabilities for `tauri-plugin-global-shortcut`; `lib.rs` wiring; meeting-save hook through the existing transcript repository.

**Interfaces — Consumes:** Tasks 1–3; `ScribeLiveSession::new(key, ar, base)` + `push_frames`/`subscribe`; `ContinuousVadProcessor::new(rate, redemption_ms)` + `set_live_tap`/`take_live_frames`; `enrich::{build_enrich_prompt, parse_proposals, screen}`.
**Produces:**
- `Utterance { id: u64, said: String, heard: Option<String>, back: Option<String>, improved: Option<String>, status: UtteranceStatus, enrichments: Vec<Enrichment>, source: "voice"|"typed" }`; `UtteranceStatus = transcribing|translating|pending_review|queued|speaking|spoken|failed|discarded`.
- Events: `speak-state { state: "off"|"listening"|"paused", error?: String }`, `speak-utterance Utterance`, `speak-cost SpeakCost`, `speak-notice { message }`.
- Commands: `speak_start`, `speak_pause`, `speak_stop_audio`, `speak_send(id)`, `speak_discard(id)`, `speak_edit(id, english?: String, arabic?: String)` (Arabic edit re-translates), `speak_type(text)`, `speak_retry(id)`, `speak_accept_enrichment(id, enrichment_id)`, `speak_reject_enrichment(id, enrichment_id)`, `get_speak_state`, `test_realtime_translation_access`.
- Shortcuts registered on `speak_start`/enable and unregistered on disable.
- STT behind `trait SpeakStt`; `stt_provider` `"elevenlabs"` (Scribe) always; `"deepgram"` too if the existing Deepgram live client can be driven as a standalone session — otherwise settings list only ElevenLabs (record the ruling).

- [ ] **Step 1: Failing tests:** `review_mode_never_speaks_before_send`; `auto_mode_speaks_on_translation_ready_and_back_translation_arrives_after`; `send_speaks_oldest_pending_once`; `enrichment_spoken_only_after_accept`; `typed_text_follows_same_flow`; `arabic_edit_retranslates`; `failure_marks_failed_and_continues`; `audio_sent_to_stt_only_during_speech` (VAD mock); `start_requires_voice_and_output`; `spoken_saved_to_meeting_only_when_recording`; `realtime_access_maps_denied`.
- [ ] **Step 2:** RED. **Step 3:** implement (orchestrator generic over STT/translator/TTS/sink traits; real capture behind a trait). **Step 4:** full `cargo test --lib` (only the known `test_builtin_mic_detection` failure). **Step 5:** commit `feat(speak): capture, session, commands and global shortcuts`.

### Task 5: UI — panel, widget and settings

**Files:** Create `frontend/src/lib/speak.ts`, `frontend/src/components/Speak/{SpeakPanel.tsx,UtteranceCard.tsx,SpeakTypeBox.tsx,SpeakSettings.tsx,BlackHoleSetupHint.tsx}`; modify `frontend/src/app/(main)/settings/page.tsx` (new tab `speak`), the main recording view to host the panel (also reachable with no recording — a "Speak translated" entry in the main nav), `frontend/src/components/RecordingWidget/*` (🗣 toggle, state dot, pending card ✓/✕, ⌨ → `show_main_window` + focus type box).

**Interfaces — Consumes:** Task 4 commands/events; Task 1 settings/devices.

Card copy (exact): labels `قلتَ` / `سمعوا` / `عكسية`; buttons `✓ Send`, `✎ Edit`, `✕`; statuses `Listening…`, `Translating…`, `Waiting for review`, `Speaking`, `Spoken`, `Failed — Retry`. Direct-mode switch label `Direct (Eleven Realtime Translation) — coming later` disabled, with `Test access` button showing the command result. Settings show the BlackHole hint with `brew install blackhole-2ch` when `blackhole` is null, and `Try voice` calling `test_speak_voice`. Cost line: `This session: {m:ss} sent · {n} characters spoken`.

- [ ] **Step 1: Failing tests:** `panel renders utterances from events in order`; `review card send/edit/discard call commands`; `enrichment chips accept/reject`; `type box sends speak_type on Enter`; `start disabled with reason when no voice or output`; `widget toggle and pending card`; `settings round trip and loopback input not offered`; `direct mode switch disabled and test access shows result`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `bun test tests` + `tsc` + `next build`. **Step 5:** commit `feat(speak): panel, widget controls and settings`.

### Task 6: Verification

- [ ] Both suites + `tsc` + `next build`; only the known Rust failure.
- [ ] Controller real-key smoke on synthetic text (no meeting data): streaming translate of a fixed Arabic sentence (time to `TranslationReady`), TTS of the result with a premade voice (time to first audio), `test_realtime_translation_access` result. Numbers only, no text logged.
- [ ] Build, sign, relaunch. Manual (user, after installing BlackHole and pasting a Voice ID): Review and Auto in a test Meet, typed text, ⌥⇧S/⌥⏎/⌥⌫ with Meet focused, pause → real voice passthrough, measured speech-end → audio latency.
