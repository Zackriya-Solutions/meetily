# ElevenLabs Scribe Live Transcription Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add ElevenLabs Scribe as a live engine (`scribe_v3_live` over one persistent WebSocket per live session, final text per VAD segment, then word-by-word partials) and as a post-meeting engine (`scribe_v2` over HTTP), with key, consent and UI wiring.

**Architecture:** A new `CloudKind::ElevenLabs` in `audio/transcription/cloud/`. Live: a `ScribeLiveSession` (tokio-tungstenite) owned by the live engine; the existing worker still hands it one VAD segment at a time (send ≤1 s base64 PCM messages, `commit: true` on the last, await `committed_transcript`). Later task streams speech frames into the same session for `partial_transcript` → `transcript-partial` events. Post-meeting: multipart HTTP to `/v1/speech-to-text`.

**Tech Stack:** Rust (tokio, tokio-tungstenite with rustls, reqwest multipart, base64, serde_json), Tauri 2 commands/events, Next.js/TypeScript, `cargo test --lib`, `bun:test`, `tsc`.

**Spec:** `docs/superpowers/specs/2026-11-19-elevenlabs-scribe-live-design.md` (Arabic).

## Global Constraints

- Branch `feature/record-only-playback`; local commits only; explicit `git add <paths>`; messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Provider id `"elevenlabs"`; live model `"scribe_v3_live"`; post-meeting model `"scribe_v2"`. Display names: "ElevenLabs Scribe v3 Live", "ElevenLabs Scribe v2"; short live-bar label "Scribe v3 Live".
- Live URL: `wss://api.elevenlabs.io/v1/speech-to-text/realtime?model_id=scribe_v3_live&audio_format=pcm_16000&commit_strategy=manual`, plus `language_code=en|ar` for `en`/`ar`; `ar-en` sends no `language_code`. Header `xi-api-key`.
- Client message: `{"message_type":"input_audio_chunk","audio_base_64":<b64 16-bit LE mono PCM>,"commit":<bool>,"sample_rate":16000}`; each message ≤ 1.0 s of audio; one `commit:true` per VAD segment; segments longer than 25 s get an intermediate commit every ≤ 25 s and the final texts are joined with a space.
- Server messages handled: `session_started`, `partial_transcript{text}`, `committed_transcript{text}`, `committed_transcript_with_timestamps` (treat like committed), `warning`, errors `{message_type, error}`. Error mapping: `auth_error` → Auth; `insufficient_audio_activity` → empty text (not an error); `quota_exceeded|rate_limited|resource_exhausted|transcriber_error|queue_overflow|session_time_limit_exceeded|commit_throttled|error` and socket close/IO → Transient; `input_error|invalid_request|chunk_size_exceeded|unaccepted_terms` → Rejected/Config (non-retryable).
- Final-text timeout: 10 s after commit → Transient. One reconnect + retry per segment on a transient socket failure, then the existing failure-streak/fallback rules apply. Server idle close (15 s) is expected: reconnect lazily on the next segment; never send silence to keep alive.
- Post-meeting HTTP: `POST https://api.elevenlabs.io/v1/speech-to-text`, header `xi-api-key`, multipart `model_id=scribe_v2`, `file` (WAV), `language_code` for `en`/`ar` only. Use the existing cloud HTTP helpers (no redirects, timeouts, friendly errors).
- Key: existing column `transcript_settings.elevenLabsApiKey` (setting repo provider key `"elevenLabs"`); write-only/presence-only commands like Deepgram's; consent key `"elevenlabs"` in `cloudConsent` checked in Rust before any audio is sent.
- Default: when the ElevenLabs key is saved for the first time and the user never changed the live engine manually, the live default becomes `{provider:"elevenlabs", model:"scribe_v3_live", language: <current live language>}`. Never change a user-chosen engine.
- Never log keys, transcript text or partials. Audio callbacks/pipeline threads are never blocked: WebSocket I/O runs on tokio tasks; the pipeline tap (Task 4) uses a bounded non-blocking channel and drops frames (recording an untranscribed range is not needed for partial-only frames) when full.
- Per the user's instruction: no per-task reviewer; one whole-branch review at the end.

## Review Focus

1. Server closes the idle socket mid-meeting (silence > 15 s) → next segment reconnects transparently; no lost or duplicated line. → Task 1 test.
2. Engine switched (Scribe → Deepgram → Scribe) or live turned off/on mid-segment → session closed/reopened cleanly, no task or socket leak, ordering of lines preserved. → Task 1 test.
3. Segment > 36 s (long monologue) → intermediate commits, one joined final line. → Task 1 test.
4. Network drop / quota error → one retry, then existing fallback to the local engine with gap ranges; recording unaffected. → Task 1 test.
5. Partial lines never appear in Copy, translation, saved transcript or after the final arrives. → Task 4 tests.

---

### Task 1: Scribe live session and live engine (Rust)

**Files:** Create `frontend/src-tauri/src/audio/transcription/cloud/elevenlabs.rs` (session + message codec); modify `cloud/mod.rs` (`CloudKind::ElevenLabs`, `from_provider_id("elevenlabs")`, display name, dispatch), `engine_selection.rs` (`KNOWN_PROVIDERS`, `CLOUD_PROVIDERS`, `CONSENT_KEYS` += `"elevenlabs"`; model catalog), `Cargo.toml` (`tokio-tungstenite` with rustls TLS, matching the reqwest TLS backend; `base64` if absent).

**Interfaces (produces):**
```rust
pub struct ScribeLiveSession { /* lazily connected socket, reconnect on demand */ }
impl ScribeLiveSession {
    pub fn new(api_key: String, language: TranscriptLanguage, base_url: String /* overridable for tests */) -> Self;
    pub async fn transcribe_segment(&self, pcm16k: &[f32]) -> Result<String, TranscriptionError>; // send ≤1 s messages, commit, await final(s)
    pub async fn push_frames(&self, pcm16k: &[f32]) -> Result<(), TranscriptionError>;           // used by Task 4 (no commit)
    pub fn subscribe_partials(&self) -> tokio::sync::broadcast::Receiver<String>;                // used by Task 4
    pub async fn close(&self);
}
pub fn encode_audio_message(pcm16k: &[f32], commit: bool) -> String;
pub fn parse_server_message(text: &str) -> ServerEvent; // SessionStarted | Partial(String) | Committed(String) | Warning | Error{kind: ScribeErrorKind}
pub fn realtime_url(base: &str, language: TranscriptLanguage) -> String;
```
- The live engine for `elevenlabs` wraps one `ScribeLiveSession` for the lifetime of that engine selection in the `LiveEngineSlot` (closed when the slot switches away or turns off).

- [ ] **Step 1: Failing tests** (local mock WebSocket server via tokio-tungstenite `accept_async` on 127.0.0.1): `encodes_pcm16_base64_with_commit_flag`; `url_per_language` (en, ar, ar-en without language_code); `segment_split_into_le_1s_messages_with_single_commit`; `long_segment_gets_intermediate_commits_and_joined_text` (60 s audio → commits at ≤25 s boundaries, text joined); `server_idle_close_reconnects_on_next_segment`; `auth_error_maps_to_auth`; `insufficient_audio_activity_is_empty_text`; `quota_error_is_transient_and_retried_once_with_reconnect`; `final_timeout_is_transient`; `switching_engine_closes_session` (slot-level); `api_key_never_in_debug_or_logs`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** focused + full `cargo test --lib`. **Step 5:** commit `feat(transcription): ElevenLabs Scribe v3 Live engine`.

### Task 2: Post-meeting `scribe_v2` and key/consent commands (Rust)

**Files:** Modify `cloud/elevenlabs.rs` (HTTP transcribe), `cloud/mod.rs` (dispatch for retranscription), `cloud/commands.rs` (save/has/test key for `elevenlabs` following the Deepgram pattern; test key = a tiny silent WAV to `/v1/speech-to-text` or a cheap authenticated GET, whichever the existing Deepgram test mirrors), `lib.rs` registration if new commands.

**Interfaces:** `transcribe_file_scribe_v2(wav: Vec<u8>, language) -> Result<TranscriptResult, TranscriptionError>`; key commands mirror Deepgram's names with `elevenlabs`.

- [ ] **Step 1: Failing tests** (mock HTTP server like existing Deepgram/OpenAI tests): `scribe_v2_multipart_fields_per_language`; `scribe_v2_parses_text`; `scribe_v2_401_is_auth`; `key_presence_only_never_returns_value`; `consent_required_before_send`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(transcription): ElevenLabs Scribe v2 post-meeting engine and key`.

### Task 3: Settings and engine pickers (UI)

**Files:** Modify `frontend/src/lib/engine-settings.ts` (provider/model catalog, short labels), `frontend/src/components/TranscriptSettings.tsx` (ElevenLabs section: key input, Save, Test key — same component pattern as Deepgram), `frontend/src/components/LiveTranscriptionControl.tsx` (option + short label), consent dialog provider name, default-engine rule (Global Constraints) on first key save.

- [ ] **Step 1: Failing tests:** `ElevenLabs appears in live and post-meeting pickers only when key saved`; `short label Scribe v3 Live`; `first key save makes Scribe the live default when user never chose`; `does not override a user-chosen live engine`; `consent dialog names ElevenLabs`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(ui): ElevenLabs Scribe engine settings`.

### Task 4: Words as they are spoken (Rust + UI)

**Files:** Modify the audio pipeline / worker hand-off (find where VAD speech frames are produced for transcription in `audio/pipeline.rs` and `audio/vad.rs`) to tee speech frames, while the live engine is Scribe, into a bounded `tokio::sync::mpsc` (drop when full) consumed by a task calling `ScribeLiveSession::push_frames`; at segment end the worker still calls `transcribe_segment`, which must then only send the remaining unsent audio plus `commit:true` (no double-send). Emit `transcript-partial { text }` (throttled ≤ 10/s) from `subscribe_partials`. UI: `TranscriptContext` holds `partialText` (cleared on the next final line, on stop, on engine switch); `VirtualizedTranscriptView` renders it as a gray italic last line; excluded from Copy, translation and persistence.

- [ ] **Step 1: Failing tests:** Rust — `frames_pushed_before_commit_are_not_resent`; `full_channel_drops_frames_without_blocking`; `partials_throttled`. UI — `partial line shows and is replaced`; `partial cleared when final arrives`; `copy excludes partial`; `partial not sent to translation`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** both suites + `tsc`. **Step 5:** commit `feat(transcription): live partial words from Scribe`.

### Task 5: Verification (controller + user)

- [ ] Both suites + `tsc`; only the known `test_builtin_mic_detection` failure.
- [ ] Controller: real-key smoke test of `ScribeLiveSession` with synthetic speech (an `#[ignore]` test reading `ELEVENLABS_API_KEY` from env) — record latency and text.
- [ ] Build, sign, relaunch the app (scratchpad `build-sign-run.sh`).
- [ ] User: save the key in Settings → Transcription, accept consent, run a real meeting with Scribe live (English + mixed), watch partials and translation timing, switch to Deepgram and back, toggle Wi-Fi briefly.
