# Meetily Test Strategy

Scope: Tauri 2 desktop app, Rust core in `frontend/src-tauri/src`, Next.js UI in `frontend/src`. Target: macOS laptop only (for now). Design only; no test code lives here. Case catalog: [CASES.md](CASES.md). Fixture spec: [FIXTURES.md](FIXTURES.md).

## 1. Current state (grounded in the repo)

| Fact | Evidence |
|---|---|
| ~190 Rust `#[test]` items inline in 39 files (CLAUDE.md guide says 177); none in `src-tauri/tests/` | `grep -rc "#\[test\]" src` |
| `audio/pipeline.rs` (mixer, ring buffer, speaker attribution, VAD hand-off, 1121 lines) has **zero tests** | no `#[cfg(test)]` in file |
| `audio/transcription/worker.rs`, `recording_manager.rs`, `recording_saver.rs`, `database/**`, `summary/llm_client.rs` have **zero tests** | same grep |
| `FFmpegAudioMixer` (`ffmpeg_mixer.rs`, 4 tests) is **not used** by the live pipeline; only `RNNOISE_APPLY_ENABLED` is. The live mixer is the private `ProfessionalAudioMixer` (`pipeline.rs:147`) | `grep ffmpeg_mixer` |
| 5 bun test files in `frontend/tests/lib/` (shortcut utils, prompt/dictionary, blocknote, summary-language, onboarding model) | `frontend/tests/lib` |
| Several "tests" need real hardware and pass vacuously (`test_diagnostics_dont_panic`, `test_list_system_audio_devices`, `test_get_output_device`, `test_system_audio_detector`, `devices/fallback.rs::test_bluetooth_override_logic` has an **empty body**) | files cited |
| Models on dev box: `ggml-large-v3.bin`, `parakeet-tdt-0.6b-v3-int8`, Qwen3.5-4B GGUF under `~/Library/Application Support/com.meetily.ai/models/`. No BlackHole, no sox, no switchaudio-osx. `ffmpeg`, `say`, `bun`, `cargo` present | env probe |
| Lib crate is `app_lib` (rlib); engines are constructible without Tauri: `WhisperEngine::new_with_models_dir`, `ParakeetEngine::new_with_models_dir`, `AudioPipeline::new`, `IncrementalAudioSaver::new`, `DatabaseManager::new(path, path)` (runs `sqlx::migrate!`) | `lib.rs:38-57`, signatures |

### Doc drift found while reading (fix docs or code; tests should pin current behavior)

- `AudioMixerRingBuffer` window is **600 ms** (`window_ms = 600.0`, max buffer 8 windows = 4.8 s). Comments and CLAUDE.md say 50 ms / 400 ms.
- `ProfessionalAudioMixer::mix_window` does **no RMS ducking**: it sums mic+system and proportionally scales when `|sum| > 1.0`. CLAUDE.md and `audio-pipeline.md` describe ducking.
- `flush_remaining_audio()` (`pipeline.rs:959`) hard-codes `DeviceType::Microphone` for the final VAD segment, so the last utterance after Stop is labelled "You" even when it is system audio. Same class as the 0.5.4 regression. Catalogued as known-bug case `DIA-ATTR-I-004`.
- Attribution is per mixing window from EMA of `raw_rms` (alpha 0.3, strict `sys > mic` else Microphone), but a VAD segment can span many windows and takes the label from the window in which it was emitted.
- `raw_rms` is set by `AudioCapture::process_audio_data` (`pipeline.rs:514`) and then zeroed on every chunk the pipeline emits.

## 2. Tier decision rules

```
Does the behavior need a real built app, real OS audio routing, or the real WebView?
  yes -> E   (only if no lower tier can prove it)
  no  -> Does it need >1 real module wired together, a model file, WAV fixture, SQLite, or a local HTTP mock?
           yes -> I
           no  -> U
```

| Question | U | I | E |
|---|---|---|---|
| Pure function / state machine / parser / serializer | yes | | |
| Needs `RecordingState`, channels, VAD, resampler, engine, DB file | | yes | |
| Needs a model (Whisper/Parakeet/Silero) | | yes | |
| Needs Tauri `AppHandle`/events | | yes (mock runtime) or E | |
| Needs the OS to route audio (BlackHole, CoreAudio tap, TCC prompts) | | | yes |
| Asserts what the user sees in the window | U for hook/util logic | | E (rare) |
| Needs Bluetooth hardware, TCC reset, real Teams | | | **manual checklist** (listed as E-manual in CASES) |

Rules of thumb:
1. Push down. If an E failure could be reproduced with a WAV and `AudioPipeline::new`, write the I test and keep only a thin E smoke.
2. Logic buried in a hardware function gets **extracted** into a pure function and unit tested (examples: Bluetooth mic override in `fallback.rs`, `should_include_output_device` in `platform/macos.rs`, Teams state machine in `teams_detection_commands.rs`, `DetectorState::should_trigger` in `system_detector.rs`). This is the only product-code change the catalog asks for, and each is listed in CASES as "needs seam".
3. External services (LLM providers, update server) are never real in U or I. Ollama and Custom-OpenAI endpoints are already configurable strings, so a local HTTP mock works today. OpenAI, Groq, OpenRouter, Claude have hard-coded base URLs in `summary/llm_client.rs`; they need a base-URL seam (`SEAM-LLM-URL`) before I-tier coverage.
4. U tests never touch the filesystem outside `tempfile`, never sleep more than 50 ms, never read the user's real models dir.

## 3. Pyramid proportions (case catalog target)

| Tier | Target share | Wall-clock budget | Runs |
|---|---|---|---|
| U | ~52% (125 cases) | < 30 s total (`cargo test --lib`, `bun test`) | every commit, CI |
| I | ~36% (86 cases) | < 8 min with `tiny.en` model; large-model cases tagged `#[ignore]` + `--include-ignored` nightly | PR + nightly |
| E | ~12% (30 cases: 23 automated, 7 manual-checklist; only the P0/SMOKE subset runs nightly) | < 15 min total | nightly on the laptop, pre-release |

Rust integration tests live in `frontend/src-tauri/tests/*.rs`; shared helpers in `tests/common/mod.rs`. Heavy cases use `#[ignore = "needs-model"]` so default `cargo test` stays model-free. Hardware-touching existing tests should be re-marked `#[ignore = "needs-hardware"]`.

## 4. Determinism and flakiness policy

- **No exact-text assertions on STT output.** Assert WER (word error rate) against the known script, normalized (lowercase, strip punctuation, numerals spelled out, contractions expanded). Thresholds per model in FIXTURES.md; defaults: Whisper `base.en` clean TTS <= 0.15, Parakeet <= 0.15, large-v3 <= 0.08, mixed two-channel <= 0.25. Thresholds start 5 points looser than first measured, then ratchet down.
- **Structural assertions are exact**: speaker labels (`You`/`Them`), segment count ranges, timestamps monotonic, DB rows, file existence, event names.
- **Timing**: assert ranges (e.g. segment start within +/-1.0 s of scripted start), never equality. Segment counts are asserted as `>=` / bands because Silero VAD boundaries move with input.
- **Fixtures are generated, not hand-recorded**, by `say` + `ffmpeg` with fixed voices/rates, then committed as 16-bit PCM WAV with a sidecar `*.expected.json` (script text, voice, sample rate, speech spans). Regenerate only via the script; CI checks SHA-256 of checked-in WAVs. `say` voice output differs across macOS versions, so the checked-in WAV is the source of truth and the generator is for regeneration.
- **Synthetic signals** (sine/noise/silence/chirp) generated in-test with a seeded RNG for U/I mixer, resampler, and RMS-attribution cases. No network, no wall clock.
- **E tests**: every wait is an explicit poll with timeout (default 30 s per assertion, 120 s per transcript), never `sleep`. Each E test starts the app with a fresh temp data dir and temp recordings folder, and kills the process in teardown. One automatic retry for E only; a retried pass is reported as flaky and tracked.
- **Quarantine**: a test that fails nondeterministically twice in 20 runs moves to `#[ignore]`/`test.skip` with an issue link within one working day.
- Randomness, time, and IDs (`uuid`, `Instant`) in code under test are injected or asserted by shape (UUID regex), not value.

## 5. E2E mechanics and constraints (macOS)

- Mic injection: BlackHole 2ch as the app's selected microphone; fixtures are played into BlackHole by a small player that can target a named output device (`afplay` cannot; `ffplay`, a Swift/CoreAudio helper, or `sox` can). Needs `brew install blackhole-2ch` (not installed here).
- System-audio injection: `afplay` to the default output. `CoreAudioCapture` uses `with_mono_global_tap_excluding_processes(empty)` (`core_audio.rs:121`), i.e. it captures **all** process output including audio sent to BlackHole. So mic-fixture playback leaks into the system channel. See risk R1 and open question Q1.
- UI assertions: Tauri on macOS has no official WebDriver (WKWebView). Prefer asserting through **side effects** (SQLite `meeting_minutes.sqlite`, `transcripts.json`, `metadata.json`, `audio.mp4` in the meeting folder, app log lines) and use UI automation (AppleScript/Accessibility or a Tauri automation plugin) only for popups. Decision needed (Q2).
- TCC: tests assume microphone, screen-recording/system-audio permissions already granted to the built app bundle; `tccutil reset` cases are manual.
- Teams: real Teams is never driven. E-tier meeting detection injects the `system-audio-started` event payload through a test hook or exercises the frontend with synthetic `teams-meeting-started/ended` events (Q3).

## 6. Explicitly NOT tested

- Audio quality perception (MOS, pumping, "radio breaks"); we assert numeric properties only (peak <= 1.0, RMS ratio bounds, no NaN).
- Real STT accuracy beyond WER on synthetic TTS speech; no accent, noise-robustness or multilingual benchmarking.
- Real LLM output quality. Summary tests use canned provider responses; the prompt text is asserted only for structural instructions (language, template sections).
- Real Bluetooth hardware, Windows (WASAPI), Linux (ALSA/Pulse), CUDA/Vulkan builds. Their pure logic (Vulkan loader detection, acceleration config) keeps existing unit tests only.
- The archived `backend/` (FastAPI, Docker). Per CLAUDE.md it is unsupported.
- Updater against the real GitHub release endpoint and signature verification (Tauri plugin responsibility). We test our own wrapper logic with a mock.
- Analytics network delivery. Only property sanitization (existing tests).
- Visual regression / pixel diffs; Next.js build output; Tailwind styling.
- Third-party crate internals (rubato, silero, whisper.cpp, sqlx).

## 7. Regression coverage map (from `git log`)

| Regression | Commit | Root cause | Guarding cases |
|---|---|---|---|
| System audio empty when Bluetooth headphones are default output | `35ccfa9` (#8) | Aggregate device anchored to BT output clock; IO proc received nothing | `DEV-SEL-U-001..002`, `SYS-BT-U-001` (extracted anchor choice), `SYS-BT-E-001` (manual, BT HW), `SYS-CAP-E-001` (system path alive) |
| Bluetooth mic reports 8/16/44.1 kHz, audio sped up, VAD fails | `AudioCapture` resampler comments | Per-chunk resampler amplified energy | `MIC-CAP-U-002`, `MIC-CAP-I-001`, `MIC-CAP-I-003` |
| Diarization labels remote speaker "You" | `ade21d1` (0.5.4) | Attribution compared post-normalization mic RMS with raw system RMS | `DIA-ATTR-U-001..003`, `DIA-ATTR-I-001..003`, `DIA-ATTR-E-001`, `MIC-PROC-U-002` (normalizer must not boost silence) |
| Final segment after Stop mislabelled "You" (latent, same family) | pipeline.rs:959 | hard-coded `Microphone` in flush | `DIA-ATTR-I-004` (expected-fail until fixed) |
| Teams meeting end countdown reaches 0 but recording never stops | `32bec2f` (#11) | `onStop` skipped backend `stop_recording` | `MTG-AUTO-U-001..004`, `MTG-AUTO-I-001`, `MTG-AUTO-E-001` |
| Meeting detection start/stop false positives (notification chimes, WebView variants) | `d7c0f10` (#10) | name matching | `MTG-DET-U-001..005`, `MTG-DET-U-006` (state machine, needs seam) |
| Missing Teams detection migration | `f57af2e` | forgot SQL migration | `DB-MIG-I-001..003` (fresh DB has `autoDetectTeamsEnabled`; default true) |
| Summary language applied before auto-detect | `9c5ae67` | ordering | `SUM-LANG-U-*` (existing + gaps) |
| Speaker label lost on Enhance/retranscription and paginated path | `1cca834`, `78be206`, `a9ef494` | label not propagated through save paths | `REC-SAVE-I-003`, `REC-RETR-I-002`, `UI-TRX-U-003` |

## 8. Risks

| ID | Risk | Mitigation |
|---|---|---|
| R1 | Global process tap hears the mic-fixture playback, so system channel is never silent in E; "mic-only" and "system-only" E scenarios cannot be isolated | Use `RMS`-dominance scenarios (mic fixture louder than system or vice versa) instead of exclusivity; or add an env-gated test input hook (product change); decision Q1 |
| R2 | BlackHole not installed; first-run needs admin reboot/driver approval | Document in harness README; E tier skipped (not failed) when device missing |
| R3 | `large-v3` makes I tier slow (tens of seconds per clip on CPU) | I tier defaults to `ggml-base.en`/`tiny.en`, downloaded to a test cache; large-v3 only nightly |
| R4 | Many hot-path types are private (`AudioMixerRingBuffer`, `ProfessionalAudioMixer`, `DetectorState`) | U tests inline in the same file (`#[cfg(test)]`); I tests drive via `AudioPipeline::new` + channels |
| R5 | `static mut SAMPLE_COUNTER` and module-level statics (`SEQUENCE_COUNTER`, `SPEECH_DETECTED_EMITTED`, `TEAMS_AUDIO_WAS_ACTIVE`, `RECORDING_MANAGER`) leak state across tests | Run affected I tests with `--test-threads=1` or one test per integration binary; provide reset helpers (`reset_speech_detected_flag` already exists) |
| R6 | `tauri::test::mock_app` requires enabling Tauri's `test` feature in dev-dependencies | Needed for worker/commands I tests; otherwise cover through E |
| R7 | Retranscription/import/worker need `AppHandle<R>` | mock runtime (R6) or extract the engine-driving core into `AppHandle`-free functions |
| R8 | Whisper non-determinism across Metal vs CPU; Silero version bumps shift VAD boundaries | WER bands, count bands; pin model files by SHA-256 |
| R9 | Hardware-dependent existing tests give false confidence | Re-mark `#[ignore]`; do not count as coverage in CASES |
| R10 | UI E2E without WebDriver on macOS | Side-effect assertions first; Q2 |

## 9. Priorities

P0 = release-blocking behavior or a past regression. P1 = core feature, should fail CI. P2 = edge/robustness, nightly acceptable. Smoke cases (marked SMOKE in CASES) are the minimal vertical slice the harness stream implements first.
