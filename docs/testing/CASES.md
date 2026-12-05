# Meetily Test Case Catalog

Design only. Tier = third segment of the ID (`AREA-FEATURE-TIER-NNN`): **U** unit, **I** integration, **E** end-to-end. `★` = SMOKE (Stream 2 implements first). `E-manual` = needs hardware/TCC/real Teams, runs from the release checklist, not automated.
Priority: P0 release-blocking or past regression, P1 core, P2 edge.
Coverage column: `EXISTS file::test` (paths relative to `frontend/src-tauri/src/` unless prefixed `tests/lib/`), `PARTIAL`, or `GAP`. `SEAM-x` = small product-code extraction needed first (see section "Seams" at the bottom). Fixture IDs (F01...) are defined in [FIXTURES.md](FIXTURES.md). Strategy and rules: [STRATEGY.md](STRATEGY.md).

## SMOKE table (implement first)

| ID | What it proves | Required fixtures / setup |
|---|---|---|
| DEV-SEL-U-001 | Bluetooth default mic is overridden by built-in; wired kept | none (pure fn after SEAM-DEV) |
| DEV-SEL-E-001 | Built app lists BlackHole 2ch and records from it | BlackHole 2ch installed, built app, fresh data dir |
| MIC-CAP-U-002 | Resampler to 48 kHz preserves RMS across chunk sizes | in-test sine 1 kHz, 16k/44.1k |
| MIC-CAP-I-001 | `AudioCapture` at 16 kHz input emits 48 kHz chunks, correct duration, `raw_rms` set | F01 resampled to 16k (F15) |
| MIC-CAP-E-001 | Mic-only speech -> labelled "You" transcript within WER | BlackHole 2ch, F01, model `base.en` |
| SYS-BT-U-001 | Aggregate-device anchor choice: BT output -> built-in UID; none built-in -> default | none (pure fn after SEAM-ANCHOR) |
| SYS-CAP-E-001 | System-only speech (afplay) -> labelled "Them" transcript | F01, screen-recording permission granted, `base.en` |
| MIX-RING-U-002 | Short/empty stream is zero-padded, other stream untouched | in-test vectors |
| MIX-PIPE-I-001 | Pipeline records mic-only audio; recorded length ~ input length | F01 @48k as 100 ms chunks |
| VAD-SEG-U-001 | Silence yields no speech segments | in-test zeros 5 s (F04) |
| VAD-SEG-I-001 | Two-speaker clip yields segments covering each scripted span | F02 + `F02.expected.json` spans |
| STT-PRV-U-001 | Confidence-threshold policy per engine | none (pure fn after SEAM-STT) |
| STT-WH-I-001 | Whisper `base.en` transcribes F01 within WER | F01, `ggml-base.en.bin` |
| STT-PK-I-001 | Parakeet transcribes F01 within WER | F01, parakeet int8 model dir |
| DIA-ATTR-U-002 | Dominant-stream pick: sys>mic -> System, tie -> Microphone | none (pure fn after SEAM-ATTR) |
| DIA-ATTR-I-001 | Quiet-raw mic + loud-raw system speech -> every chunk tagged System (0.5.4 regression) | F01 as system stream; mic = in-test noise at raw_rms 0.002 |
| DIA-ATTR-E-001 | Alternating mic/system speakers -> DB speaker `You`/`Them` | F03 (A and B stems), BlackHole, afplay |
| REC-RETR-U-003 | Speaker carry-over by greatest time overlap | in-test segment lists (after SEAM-RETR) |
| REC-INC-I-001 | 70 s fed audio -> 2 checkpoints -> finalized file duration within 0.5 s | in-test tone 70 s @48k (F08); ffmpeg available |
| REC-SAVE-I-003 | Speaker survives segment -> transcripts.json -> SQLite row | in-test `TranscriptSegment{speaker:"Them"}` |
| REC-E-001 | Real start/stop: meeting folder has audio, transcripts.json, metadata.json; DB rows exist | F02, BlackHole |
| MTG-AUTO-U-001 | Countdown 15 -> 0 calls `onStop` exactly once | bun fake timers |
| MTG-AUTO-I-001 | `system-audio-started/stopped` events produce `teams-meeting-started/ended` when enabled; none when disabled | mock Tauri runtime + temp DB |
| MTG-AUTO-E-001 | Teams-end event during recording -> popup -> countdown -> recording actually stops | built app, injected event hook (Q3) |
| SUM-PRM-U-002 | `chunk_text` size/overlap | in-test 5k-word string |
| SUM-FLOW-I-001 | Long transcript -> chunked LLM calls -> summary stored, status completed | F10, local HTTP mock (custom-openai endpoint), temp DB |
| SUM-E-001 | Imported transcript -> Generate Summary -> summary visible and persisted | built app, local HTTP mock |
| TPL-VAL-U-005 | Custom template overrides builtin with same id; malformed skipped | temp template dir |
| DB-MIG-I-001 | All migrations apply to empty DB, expected tables/columns present | temp dir |
| DB-REPO-I-001 | Transcript with speaker round-trips through repositories | temp DB |
| SET-SHORT-U-001 | Shortcut normalization (Rust) and validation (TS) agree | none (existing tests) |
| SET-PREF-I-001 | Recording preferences save/load round trip | temp dir, mock app |
| SET-E-001 | Settings survive app restart | built app |
| UI-TRX-U-001 | Transcript list renders `You:`/`Them:` prefix from `source` | bun test, mock invoke |
| UI-E-001 | App launches, onboarding bypass, home renders, recording button toggles | built app |
| UPD-U-001 | Update check wrapper maps plugin result to UI state | mock `@tauri-apps/plugin-updater` |

Case counts are in the final section.

---

## 1. DEV - Device discovery and selection

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| DEV-KIND-U-001 | AirPods / "Bluetooth" names classify as Bluetooth | P1 | name strings | EXISTS audio/device_detection.rs::test_airpods_detection | pure string logic |
| DEV-KIND-U-002 | Built-in mic names classify BuiltIn | P1 | names | EXISTS device_detection.rs::test_builtin_mic_detection | pure |
| DEV-KIND-U-003 | Small buffer + low sample rate heuristics: BT vs wired | P2 | numbers | EXISTS device_detection.rs::test_bluetooth_by_buffer_size, test_wired_by_buffer_size | pure |
| DEV-KIND-U-004 | BlackHole / virtual devices classify Virtual and not Bluetooth (E2E harness depends on this) | P0 | names | EXISTS device_detection.rs::test_virtual_device_detection | pure |
| DEV-KIND-U-005 | Buffer timeout differs for BT vs wired | P2 | kinds | EXISTS device_detection.rs::test_buffer_timeout_*, test_calculate_buffer_timeout_* | pure |
| DEV-PARSE-U-001 | `AudioDevice::from_name` parses `(input)`/`(output)` suffix case-insensitively and trims | P1 | "Mic (INPUT)" | GAP (devices/configuration.rs:66) | pure |
| DEV-PARSE-U-002 | `from_name` rejects empty and suffix-less names | P1 | "", "Mic" | GAP | pure |
| DEV-PARSE-U-003 | `Display` -> `from_name` round trip is stable | P2 | any name | GAP | pure |
| DEV-SEL-U-001 ★ | BT default mic + built-in present -> built-in; BT only -> BT; wired -> unchanged | P0 | device lists as data | PARTIAL devices/fallback.rs::test_bluetooth_override_logic has empty body; SEAM-DEV | logic is welded to cpal; extract then pure |
| DEV-SEL-U-002 | BT default speaker is kept for system capture (not overridden) | P0 | same | GAP; SEAM-DEV | regression family 35ccfa9 |
| DEV-SEL-U-003 | macOS output list excludes names containing "speakers", keeps AirPods/BlackHole | P2 | names | GAP; SEAM-DEV (nested fn in platform/macos.rs) | pure after extraction |
| DEV-MON-U-001 | Disconnect threshold 3 polls BT / 2 wired; reconnect interval 5 s / 3 s | P2 | monitor state | PARTIAL device_monitor.rs::test_bluetooth_detection (kind only) | pure |
| DEV-BACK-U-001 | `AudioCaptureBackend` string round trip, default, availability | P2 | strings | EXISTS audio/capture/backend_config.rs (5 tests) | pure |
| DEV-MON-I-001 | Monitor emits `Disconnected` after threshold missed polls then `Reconnected` | P1 | injected fake device lister (SEAM-MON) | GAP | time + channel, no hardware |
| DEV-LIST-I-001 | `list_audio_devices` returns on this host without panic (hardware smoke; tag `needs-hardware`, nightly laptop only) | P2 | any Mac | EXISTS-WEAK audio/diagnostics.rs::test_diagnostics_dont_panic, audio/system_audio_commands.rs::test_list_system_audio_devices | touches real CoreAudio; keep out of default run |
| DEV-SEL-E-001 ★ | BlackHole 2ch appears in the mic selector; selecting it persists and recording starts on it | P0 | BlackHole installed, built app | GAP | needs real device enumeration |
| DEV-BT-E-001 | (E-manual) Bluetooth headset as default input: app records from built-in mic, no sped-up audio | P0 | BT headset | GAP | hardware only |

## 2. MIC - Microphone capture and preprocessing

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| MIC-CAP-U-001 | `audio_to_mono` averages N channels; 1 channel passthrough | P1 | in-test interleaved stereo | GAP (audio_processing.rs:478) | pure |
| MIC-CAP-U-002 ★ | `resample_audio` 16k/44.1k -> 48k: length = ratio +/-1%, RMS within +/-5% of input, across chunk sizes 320/512/1024 | P0 | in-test 1 kHz sine | GAP (guards "173% RMS amplification" comment, pipeline.rs:~400) | pure math |
| MIC-CAP-U-003 | Resampler empty input / 1-sample input no panic | P2 | vectors | GAP | pure |
| MIC-PROC-U-001 | `HighPassFilter` attenuates below cutoff, passes above | P2 | in-test sines | GAP (audio_processing.rs:362) | pure |
| MIC-PROC-U-002 | `LoudnessNormalizer` brings a -30 dBFS tone near -23 LUFS; digital silence stays silence; very low noise is not boosted above a bound | P0 | in-test | GAP (root cause of 0.5.4 regression: normalization inflating noise) | pure |
| MIC-BUF-U-001 | `AudioBufferPool` reuse / max size / RAII return | P2 | none | EXISTS audio/buffer_pool.rs (3 tests) | pure |
| MIC-CAP-I-001 ★ | `AudioCapture` with 16 kHz mono device feeds 10 s in 320-sample callbacks -> emitted 48 kHz samples total 480000 +/-2%, ordered, `device_type=Microphone` | P0 | F01@16k (F15), `RecordingState::new()` started, channel | GAP | needs `RecordingState`+channel, no hardware |
| MIC-CAP-I-002 | Stereo 44.1 kHz input is downmixed and resampled; `state` not recording -> samples dropped | P1 | F15 | GAP | same |
| MIC-CAP-I-003 | Emitted chunk `raw_rms` equals pre-enhancement RMS of the input (+/-1%) even after noise suppression/normalization | P0 | in-test sine 0.05 amplitude | GAP (contract the 0.5.4 fix depends on) | needs full capture path |
| MIC-CAP-E-001 ★ | Mic-only speech via BlackHole -> transcript row, speaker `You`, WER <= threshold | P0 | F01, BlackHole, `base.en` | GAP | only a real run proves device->pipeline->UI |
| MIC-PERM-E-001 | (E-manual) Mic permission denied -> permission warning shown, no crash | P1 | `tccutil reset Microphone` | GAP | TCC |

## 3. SYS - System-audio capture

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| SYS-BT-U-001 ★ | Anchor choice: default output BT -> built-in UID if exists, else keep default; non-BT -> default | P0 | enum inputs | PARTIAL capture/core_audio.rs::test_find_builtin_output_uid_returns_option (type-level only); SEAM-ANCHOR | the 35ccfa9 fix lives in a CoreAudio-bound ctor |
| SYS-DET-U-001 | `DetectorState::should_trigger` ignores unchanged state and changes within 500 ms; accepts after | P1 | injected clock (SEAM-CLOCK) | GAP (system_detector.rs:112) | pure after clock injection |
| SYS-CFG-U-001 | `should_use_enhanced_system_audio` decision | P2 | flags | EXISTS audio/system_audio_stream.rs::test_should_use_enhanced_system_audio | pure |
| SYS-CAP-I-001 | System chunks (`DeviceType::System`) pass resample/mono and reach pipeline as System | P1 | F01 as system stream | GAP | fed by test, no CoreAudio |
| SYS-CAP-E-001 ★ | System-only speech via afplay -> transcript speaker `Them`, WER <= threshold | P0 | F01, screen-recording granted | GAP | process tap needs a real OS |
| SYS-CAP-E-002 | System silent (nothing playing) for 20 s -> no transcript rows, recording still valid, no crash | P1 | none | GAP | real tap behavior |
| SYS-CAP-E-003 | Stop/start recording 3x quickly -> every run produces its own meeting, no stale tap | P1 | F01 | GAP | resource lifecycle |
| SYS-BT-E-001 | (E-manual) BT headphones default output while recording -> system transcript non-empty (35ccfa9) | P0 | BT headphones | GAP | hardware |
| SYS-PERM-E-001 | (E-manual) Screen-recording denied -> tap returns silence (core_audio.rs:62); app should warn. Expected behavior undefined (Q5) | P1 | `tccutil reset ScreenCapture` | GAP | TCC |

## 4. MIX - Ring buffer and mixer (`audio/pipeline.rs`)

Current behavior pinned: window 600 ms, max buffer 8 windows, no ducking, overshoot clipped to +/-1.0 (`sum/|sum|`), fires when **either** stream has a full window.

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| MIX-RING-U-001 | `can_mix` true iff mic >= window OR system >= window (window = 0.6 s * sr) | P1 | vectors | GAP | private type -> inline `#[cfg(test)]` |
| MIX-RING-U-002 ★ | `extract_window` zero-pads the shorter stream and returns silence for an empty one; consumed samples removed | P0 | vectors | GAP | pure |
| MIX-RING-U-003 | Overflow keeps only newest `8*window` samples per stream (oldest dropped) | P1 | vectors | GAP | pure |
| MIX-RING-U-004 | FIFO order preserved across chunk boundaries (ramp signal continuity) | P1 | ramp | GAP | pure |
| MIX-MIX-U-001 | Sum within +/-1 unchanged | P0 | vectors | GAP | pure |
| MIX-MIX-U-002 | Any `|sum|>1` sample is limited to +/-1.0 and output never exceeds 1.0 (current code hard-limits; document, decide if intended) | P1 | vectors | GAP | pure |
| MIX-MIX-U-003 | Mic silent -> output equals system exactly (no ducking); and vice versa | P1 | vectors | GAP | pins "no ducking" vs docs |
| MIX-MIX-U-004 | Unequal-length windows handled to max length | P2 | vectors | GAP | pure |
| MIX-MIX-U-005 | NaN/inf input does not propagate to recording (decide: sanitize) | P2 | vectors | GAP (NaN passes `abs()>1.0` false branch) | pure |
| MIX-EXT-U-001 | `FFmpegAudioMixer` internals (RMS, clipping, source buffer) - dead code in live path; keep or delete | P2 | none | EXISTS audio/ffmpeg_mixer.rs (4 tests) | pure; flag for removal |
| MIX-PIPE-I-001 ★ | Mic-only 10 s in, system silent: recording channel receives >= 9.4 s of audio at 48 kHz (loss <= 1 window) | P0 | F01@48k, 100 ms chunks, `AudioPipeline::new` | GAP | channels + VAD + mixer wired, no device |
| MIX-PIPE-I-002 | Mic + system together: recorded mix ~ sum of inputs (RMS within 1 dB), peak <= 1.0 | P0 | F03 A (mic) + B (sys) | GAP | whole mixer path |
| MIX-PIPE-I-003 | System stream gap of 1.2 s mid-stream: recording length preserved, no panic, mic intact | P1 | F01 + gap | GAP (comment "Core Audio jitter") | timing behavior |
| MIX-PIPE-I-004 | Closing sender drains ring buffer and VAD: last words appear in transcription channel (premature-completion bug in `run` comment) | P0 | F01 | GAP | shutdown ordering |
| MIX-PIPE-I-005 | Recording chunks at 48 kHz; transcription chunks at 16 kHz, `timestamp` monotonic | P1 | F01 | GAP | wiring contract |
| MIX-PIPE-E-001 | Mic fixture + system fixture simultaneously: saved `audio.mp4` duration within 2 s of fixture; STT of recording contains both scripts (WER on concatenation <= 0.30) | P1 | F03, BlackHole | GAP | file muxing and real devices |

## 5. VAD (`audio/vad.rs`, Silero)

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| VAD-SEG-U-001 ★ | 5 s digital silence -> zero segments; flush returns empty | P0 | F04 | GAP | synthetic input, model embedded in crate |
| VAD-SEG-U-002 | Chunked feeding equals single-shot (+/- 1 segment) | P1 | speech-like input | EXISTS vad.rs::test_vad_chunked_vs_single_processing | pure |
| VAD-SEG-U-003 | State continuity across chunk boundaries | P1 | same | EXISTS vad.rs::test_vad_continuous_processor_state_across_chunks | pure |
| VAD-SEG-U-004 | Cancellation flag aborts file VAD with partial result | P1 | long input | EXISTS vad.rs::test_vad_cancellation, test_vad_large_file_progress | pure |
| VAD-SEG-U-005 | Segments: start<end, monotonic, duration >= 250 ms (`min_speech_time`) | P1 | F02 | PARTIAL vad.rs::test_vad_400ms_vs_2000ms_segmentation | pure |
| VAD-SEG-U-006 | Redemption 400 ms vs 2000 ms changes segmentation as expected | P2 | F02 | EXISTS vad.rs::test_vad_400ms_vs_2000ms_segmentation | pure |
| VAD-SEG-I-001 ★ | Each scripted speech span in F02 overlaps >= 1 segment (+/-0.5 s); no segment starts inside a >1.5 s silence | P0 | F02 + spans | GAP | real speech; model behavior |
| VAD-SEG-I-002 | 300 ms pause bridged (1 segment), 1000 ms pause splits (2) at 400 ms redemption | P1 | F02b pauses | PARTIAL | speech fixture |
| VAD-SEG-I-003 | 16 kHz and 48 kHz versions of F01 produce same segment count (+/-1), starts within 0.3 s | P1 | F01, F15 | GAP (internal resample) | wiring |
| VAD-SEG-I-004 | Speech with white noise at SNR 15 dB still detected; 10 s noise-only gives <= 1 segment | P1 | F07, F05 | GAP | model behavior |
| VAD-SEG-I-005 | Pipeline drops segments < 800 samples; none reach transcription channel | P2 | in-test 40 ms click | GAP (pipeline.rs:864) | wiring |
| VAD-SEG-I-006 | Retranscription/import VAD path: `get_speech_chunks` on F02 gives spans consistent with live path (+/-1 s) | P2 | F02 | PARTIAL | two code paths |

(No VAD E-tier case: covered by STT E-cases.)

## 6. STT - Transcription (Whisper, Parakeet, worker)

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| STT-PRV-U-001 ★ | Confidence policy: Whisper/Provider drop < 0.3, Parakeet accepts all, `None` accepted | P0 | enum + floats | GAP; SEAM-STT (inline at worker.rs:157) | pure after extraction |
| STT-PRV-U-002 | Empty/whitespace transcript dropped; partial flag passed through | P1 | strings | GAP; SEAM-STT | pure |
| STT-PRV-U-003 | `format_recording_time` / `format_current_timestamp` shapes `[MM:SS]`, `HH:MM:SS` | P2 | numbers | GAP (worker.rs:582,596) | pure |
| STT-PRV-U-004 | `TranscriptionError` Display strings, `AudioTooShort` fields | P2 | none | GAP | pure |
| STT-PRV-U-005 | Whisper acceleration / hardware tier config selection | P2 | flags | EXISTS whisper_engine/acceleration.rs (4), audio/hardware_detector.rs (5) | pure |
| STT-PROMPT-U-001 | Effective prompt = prompt then dictionary, per-provider keys, empty defaults | P1 | localStorage mock | EXISTS tests/lib/transcription-prompt.test.ts | pure |
| STT-WH-I-001 ★ | Whisper `base.en` on F01: WER <= 0.15 | P0 | F01, `ggml-base.en.bin`, `#[ignore=needs-model]` | GAP | needs model |
| STT-WH-I-002 | Whisper large-v3 on F02 (mixed voices) WER <= 0.08 per voice segment (nightly) | P2 | F02, large-v3 | GAP | slow |
| STT-WH-I-003 | Audio shorter than minimum -> `AudioTooShort`/empty, no panic | P1 | 100 ms tone | GAP | needs model load |
| STT-WH-I-004 | 5 s silence or 5 s noise -> empty text or text filtered (no "Thank you." hallucination) | P1 | F04, F05 | GAP | model behavior |
| STT-WH-I-005 | Unload then transcribe -> `ModelNotLoaded`; reload works | P1 | model | GAP | engine lifecycle |
| STT-WH-I-006 | Language hint `en` vs wrong hint `es`: no error; WER with correct hint better | P2 | F01 | GAP | model behavior |
| STT-WH-I-007 | Dictionary term: with prompt "Meetily" the brand word is spelled correctly in F11 (probabilistic, nightly, P2 report-only) | P2 | F11 brand-term clip | GAP | model behavior |
| STT-PK-I-001 ★ | Parakeet int8 on F01: WER <= 0.15 | P0 | F01, parakeet dir, `#[ignore]` | GAP | needs model |
| STT-PK-I-002 | Parakeet accepts 50 ms (800-sample) input without error | P2 | in-test | GAP (pipeline comment) | engine |
| STT-PK-I-003 | `discover_models` finds installed model and reports it available; missing dir -> empty list | P1 | temp models dir | GAP | filesystem + engine |
| STT-WK-I-001 | Worker with 3 VAD chunks (mic, system, mic) emits `transcript-update` events: `source` You/Them/You, `sequence_id` increasing, `audio_start_time` monotonic | P0 | mock Tauri app (R6), F02 chunks | GAP | needs `AppHandle` + engine |
| STT-WK-I-002 | Zero chunk loss: N chunks in, sender closed -> N results processed before task joins | P0 | N=20 short chunks | GAP | concurrency contract |
| STT-WK-I-003 | `speech-detected` emitted once per session; `reset_speech_detected_flag` re-arms | P2 | mock app | GAP | event wiring |
| STT-WK-I-004 | Engine init failure -> `transcription-error` event with userMessage, recording not corrupted | P1 | no model dir | GAP | error path |
| STT-ENG-E-001 | Switching engine Whisper -> Parakeet in Settings: next recording uses Parakeet (log/engine name in transcripts metadata) | P1 | both models | GAP | settings -> engine, only real run |

## 7. DIA - Diarization / speaker attribution

Mechanism: per-stream EMA (alpha 0.3) of `raw_rms`; label = System if `sys > mic` else Microphone; `You`/`Them` from `speaker.rs`.

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| DIA-LBL-U-001 | `SpeakerLabel::for_channel`: Microphone -> "You", System -> "Them" | P0 | none | GAP (speaker.rs has no tests) | pure |
| DIA-LBL-U-002 | `From<&DeviceType>` maps both variants | P1 | none | GAP | pure |
| DIA-ATTR-U-001 | EMA update: constant input converges, step response matches alpha 0.3 for 3 steps | P1 | numbers | GAP; SEAM-ATTR | pure |
| DIA-ATTR-U-002 ★ | Dominant pick: sys>mic -> System; equal -> Microphone; both 0 -> Microphone | P0 | numbers | GAP; SEAM-ATTR | pure |
| DIA-ATTR-U-003 | Regression 0.5.4: mic raw 0.002 vs system raw 0.05 -> System, irrespective of any post-processing level | P0 | numbers | GAP; SEAM-ATTR | pins the fix |
| DIA-ATTR-I-001 ★ | System speech + near-silent mic noise (raw_rms 0.002, post-normalization louder) -> all transcription chunks `System` | P0 | F01 as system chunks; noise as mic chunks | GAP | exercises real chunk flow |
| DIA-ATTR-I-002 | Mic speech, system silent -> all `Microphone` | P0 | F01 as mic | GAP | same |
| DIA-ATTR-I-003 | Alternating A (mic) / B (sys) with 2 s gaps: labels follow; at most 1 mislabelled segment per transition | P1 | F03 | GAP | EMA lag |
| DIA-ATTR-I-004 | KNOWN BUG: final segment flushed at Stop from system speech is labelled `Microphone` (hard-coded at pipeline.rs:959). Test expects `System`; mark `#[ignore]`/expected-fail until fixed | P0 | F01 as system, close sender mid-speech | GAP | wiring bug |
| DIA-ATTR-I-005 | Simultaneous talk-over: label equals louder-raw stream, no panic | P2 | F03 overlapped | GAP | robustness |
| DIA-ATTR-I-006 | `raw_rms` of chunks emitted by the pipeline is 0.0 by design; transcription chunk device_type is the only carrier (assert contract so a refactor must update the test) | P2 | any | GAP | contract |
| DIA-ATTR-E-001 ★ | Mic speaker A then system speaker B (non-overlapping): DB rows `You` for A lines, `Them` for B lines. Subject to R1 leakage (Q1): mic fixture gain set so mic raw > leaked system raw | P0 | F03, BlackHole, afplay | GAP | only real routing proves it |
| DIA-ATTR-E-002 | Silent user + remote speaker (system only) for 60 s: 0 `You` rows (0.5.4 symptom) | P0 | F01 looped | GAP | background-noise realism needs real mic |

## 8. REC - Recording save, incremental save, import, retranscription

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| REC-STATE-U-001 | `RecordingState`: start -> pause -> resume -> stop transitions; double start errors; durations exclude pause | P1 | state | GAP (recording_state.rs) | pure state |
| REC-STATE-U-002 | `AudioError::is_recoverable` / `user_message` table | P2 | enum | GAP | pure |
| REC-SAVE-U-001 | `sanitize_filename` strips `/ : * ? " < > |`, trims, handles empty | P2 | strings | GAP (audio_processing.rs:15) | pure |
| REC-SAVE-U-002 | `create_meeting_folder` creates unique folder under base; second call same name gets distinct path | P2 | tempdir | GAP | pure + tempfile |
| REC-SAVE-U-003 | `TranscriptSegment` serde round trip; JSON lacking `speaker` deserializes to None | P1 | JSON strings | GAP (recording_saver.rs:16) | pure |
| REC-SAVE-U-004 | `generate_recording_filename` pattern per format | P2 | none | GAP | pure |
| REC-INC-U-001 | Empty recording finalize returns clean error/empty | P1 | tempdir | EXISTS audio/incremental_saver.rs::test_empty_recording | pure+tempfile |
| REC-INC-U-002 | Checkpoint creation writes expected file | P1 | tempdir | EXISTS incremental_saver.rs::test_checkpoint_creation | same |
| REC-IMP-U-001 | Extension whitelist; nonexistent / wrong extension rejected | P1 | paths | EXISTS audio/import.rs::test_audio_extensions, test_validate_audio_file_* | pure |
| REC-IMP-U-002 | Duration from WAV/MP3 metadata | P1 | generated files | EXISTS import.rs::test_extract_duration_from_metadata_wav/mp3 | pure |
| REC-IMP-U-003 | Long-segment split at silence / overlap fallback | P1 | vectors | EXISTS import.rs::test_split_segment_at_silence_* | pure |
| REC-IMP-U-004 | `transcripts.json` and import metadata writers | P2 | tempdir | EXISTS import.rs::test_write_transcripts_json, test_write_import_metadata | pure |
| REC-DEC-U-001 | `to_whisper_format`: stereo->mono, 48k->16k, chunked resample equals single-pass, NaN/inf sanitized | P1 | vectors | EXISTS audio/decoder.rs (16 tests) | pure |
| REC-RETR-U-001 | `find_audio_file` candidate priority, fallback scan, empty/missing folder | P1 | tempdir | EXISTS audio/retranscription.rs::test_find_audio_file_* | pure |
| REC-RETR-U-002 | `create_transcript_segments` trim / unique ids / empty | P2 | vectors | EXISTS retranscription.rs::test_create_transcript_segments_* | pure |
| REC-RETR-U-003 ★ | Speaker carry-over: each new segment takes speaker of old segment with greatest time overlap; no overlap -> None | P0 | in-test lists | GAP; SEAM-RETR (inline at retranscription.rs:433-462) | pure after extraction |
| REC-INC-I-001 ★ | 70 s tone fed in chunks -> 2 checkpoints -> `finalize()` file duration = 70 s +/-0.5 | P0 | F08, ffmpeg | GAP | filesystem + ffmpeg |
| REC-INC-I-002 | Crash recovery: drop saver without finalize; `recover_audio_from_checkpoints` returns audio of checkpointed duration | P0 | F08 | GAP | filesystem |
| REC-INC-I-003 | `cleanup_checkpoints` deletes; `has_audio_checkpoints` truthful | P1 | tempdir | GAP | filesystem |
| REC-SAVE-I-001 | `RecordingSaver` accumulate + `stop_and_save`: folder has `audio.mp4`, `transcripts.json`, `metadata.json` with device names and segment count | P0 | mock app, F01@48k | GAP | multi-file output |
| REC-SAVE-I-002 | Pause for 3 s: paused audio absent (duration = fed - paused +/-0.7), stats report pause time | P1 | F01 | GAP | state + saver |
| REC-SAVE-I-003 ★ | Segment `speaker:"Them"` survives `transcripts.json` write and DB insert (commits 78be206, a9ef494) | P0 | temp DB, mock app | GAP | cross-module propagation |
| REC-SAVE-I-004 | Stop with zero transcript segments: meeting still saved, no DB row error | P1 | silence | GAP | edge |
| REC-IMP-I-001 | Import F01 WAV end-to-end: decode -> VAD -> engine -> DB meeting with segments, WER <= 0.20 | P0 | F01, model, mock app (R6/R7) | GAP | full pipeline |
| REC-IMP-I-002 | Import mp3/m4a/flac derived from F01 (duration within 1 s, WER <= 0.25) | P1 | F14 | GAP | decoder + ffmpeg |
| REC-IMP-I-003 | Cancel mid-import: no partial meeting rows/folders left | P1 | long fixture | GAP | cleanup |
| REC-IMP-I-004 | Corrupt / zero-byte / unsupported file -> clear error, no panic, nothing persisted | P1 | F16 | GAP | error path |
| REC-RETR-I-001 | Retranscribe a saved meeting folder with another model: old rows replaced, count > 0 | P1 | F13 folder, model | GAP | engine + DB |
| REC-RETR-I-002 | Retranscription preserves You/Them by overlap (commit 1cca834) | P0 | F13 with labelled rows | GAP | DB + engine |
| REC-E-001 ★ | Full real run (F02 through mic and system, then Stop): meeting folder files exist; SQLite has meeting + >= 2 transcript rows; `audio.mp4` playable (ffprobe duration within 2 s) | P0 | BlackHole, `base.en` | GAP | whole product |
| REC-E-002 | Kill -9 the app mid-recording; relaunch -> recovery offered/available, recovered audio duration > 0 | P1 | F08 | GAP | crash recovery |
| REC-E-003 | Pause/resume in UI: timer stops during pause, transcript resumes | P2 | F02 | GAP | UI + state |

## 9. MTG - Meeting detection and Teams auto-stop

State machine (macOS): `system-audio-started` payload = JSON array of app names; `TEAMS_AUDIO_WAS_ACTIVE` edge detect; emits `teams-meeting-started/ended`; gated by DB flag `autoDetectTeamsEnabled`. Non-macOS: process polling with 3-poll stop debounce.

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| MTG-DET-U-001 | Prefix match: "Microsoft Teams", "Teams", "(work or school)", "WebView", case-insensitive | P0 | strings | EXISTS audio/teams_detector.rs::test_teams_app_names_matching | pure |
| MTG-DET-U-002 | Notification Center source excluded | P0 | string | EXISTS same test | pure |
| MTG-DET-U-003 | Non-Teams apps / empty string rejected; "Teams Rooms Helper"-style false positives reviewed | P1 | strings | PARTIAL same test | pure |
| MTG-DET-U-004 | `detect_teams_audio_active` over lists | P1 | vectors | EXISTS teams_detector.rs::test_detect_teams_audio_active | pure |
| MTG-DET-U-005 | Malformed event payload (not JSON array) -> treated as empty, no panic | P1 | strings | GAP (`unwrap_or_default` in teams_detection_commands.rs) | pure after SEAM-TEAMS |
| MTG-DET-U-006 | Transition fn `(was_active, teams_active) -> {Start, End, None}`; `audio-stopped` while active -> End once; repeated started while active -> None | P0 | enum table | GAP; SEAM-TEAMS | pure after extraction |
| MTG-DET-U-007 | Non-macOS debounce: End only after 3 consecutive not-running polls; flapping resets | P2 | counters | GAP; SEAM-TEAMS | pure after extraction |
| MTG-AUTO-U-001 ★ | Countdown from 15 reaches 0 and calls `onStop` exactly once (0.5.3: display shows 0 not 15) | P0 | bun fake timers, hook/reducer | GAP; SEAM-HOOK or dev-dep Q4 | pure logic over timers |
| MTG-AUTO-U-002 | `handleContinue` cancels countdown and hides popup; `onStop` not called | P0 | same | GAP | same |
| MTG-AUTO-U-003 | `teams-meeting-ended` ignored when not recording; `teams-meeting-started` ignored while recording | P1 | mock `listen` | GAP | same |
| MTG-AUTO-U-004 | Start popup auto-dismisses after `START_POPUP_DISMISS_MS`; never auto-starts recording | P1 | fake timers | GAP | same |
| MTG-AUTO-U-005 | `handleTeamsStop` calls `recordingService.stopRecording` first, then post-processing (the 0.5.3 bug) | P0 | mock services; SEAM-HOOK (lives in app/page.tsx) | GAP | order-of-calls contract |
| MTG-AUTO-U-006 | `set/get_teams_detection_enabled` wrapper invokes the right commands | P2 | mock invoke | GAP | pure |
| MTG-AUTO-I-001 ★ | Mock runtime: emit `system-audio-started ["Spotify","Microsoft Teams"]` -> `teams-meeting-started` once; second identical event -> none; `system-audio-stopped` -> `teams-meeting-ended` once | P0 | mock app (R6), temp DB with flag on | GAP | event bus + DB flag |
| MTG-AUTO-I-002 | Flag off in DB -> no events emitted either direction | P0 | temp DB flag 0 | GAP | DB gating |
| MTG-AUTO-I-003 | Teams started while detection disabled then enabled mid-call: next event starts normally, no spurious End | P2 | same | GAP | state leakage (R5 statics) |
| MTG-AUTO-E-001 ★ | Recording running; inject `teams-meeting-ended`: popup appears, countdown runs, recording stops, meeting saved (Q3 for injection hook) | P0 | built app, F02 | GAP | only E proves frontend->backend stop chain |
| MTG-AUTO-E-002 | Inject `teams-meeting-started` with detection on and idle: popup shows, Start Recording begins a recording | P1 | built app | GAP | UI |
| MTG-REAL-E-001 | (E-manual) Real Teams call start/end on macOS triggers the above | P1 | Teams client | GAP | real app |

## 10. SUM - Summary generation (LLM mocked)

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| SUM-PRM-U-001 | `rough_token_count` monotonic, empty = 0 | P2 | strings | GAP (processor.rs:175) | pure |
| SUM-PRM-U-002 ★ | `chunk_text` size and overlap honored; no empty chunks; reassembly covers input | P0 | 5k-word text | GAP (processor.rs:190) | pure |
| SUM-PRM-U-003 | `clean_llm_markdown_output` strips fences/think tags/leading chatter | P1 | strings | GAP (processor.rs:261) | pure |
| SUM-PRM-U-004 | `extract_meeting_name_from_markdown` from H1/title line; none when absent | P1 | strings | GAP (processor.rs:290) | pure |
| SUM-PRM-U-005 | Prompt builders force English base output; normalization flow decisions | P0 | prompts | EXISTS summary/processor.rs (10 tests: *_prompt_forces_english_base_output, english_target_*, failed/cancelled normalization) | pure |
| SUM-LANG-U-001 | Transcript language detection incl. tie reasons and unsupported | P1 | text | EXISTS summary/language_detection.rs (6) | pure |
| SUM-LANG-U-002 | Translation cache reuse rules (case, locale variants) | P1 | JSON | EXISTS summary/processor.rs (11 cache tests) | pure |
| SUM-LANG-U-003 | `metadata.json` summary_language read/write/null/concurrent/malformed | P1 | tempdir | EXISTS summary/metadata.rs (8) | pure |
| SUM-LANG-U-004 | Global default language is applied before auto-detection (9c5ae67) | P0 | mock invoke/localStorage | PARTIAL tests/lib/summary-language-preferences.test.js (local fallback only) | pure TS |
| SUM-CACHE-U-001 | Cache fingerprint changes with template/threshold/inputs; legacy field is miss; title stripping | P1 | JSON | EXISTS summary/service.rs (21) | pure |
| SUM-PRV-U-001 | `LLMProvider::from_str` all aliases (`builtin-ai`, `local-llama`, `custom-openai`...), unknown -> Err | P1 | strings | GAP (llm_client.rs:80) | pure |
| SUM-PRV-U-002 | Ollama context parse (`num_ctx`) and model fallback metadata | P2 | strings | EXISTS ollama/metadata.rs (8) | pure |
| SUM-PRV-U-003 | Built-in engine: model registry, prompt templates escape control markers, sampling sanitize, RAM-based recommendation | P1 | none | EXISTS summary/summary_engine/models.rs (8), commands.rs (3), client.rs (3) | pure |
| SUM-PRV-I-001 | Ollama: mock server at configured endpoint receives POST at expected path; response parsed to summary text | P0 | `tiny_http`/`wiremock` mock, canned F12 | GAP | HTTP wire contract |
| SUM-PRV-I-002 | Custom OpenAI: URL = `{endpoint}/chat/completions` (trailing slash trimmed), Bearer header, JSON body model+messages | P0 | mock | GAP | wire contract |
| SUM-PRV-I-003 | Claude request: `x-api-key`, `anthropic-version`, `/v1/messages` shape; OpenAI/Groq/OpenRouter chat-completions shape and auth header | P1 | SEAM-LLM-URL (hard-coded URLs, llm_client.rs:~150-196) | GAP | wire contract |
| SUM-PRV-I-004 | HTTP 401/429/500 -> error surfaced with status text, no panic | P1 | mock | GAP | error path |
| SUM-PRV-I-005 | Malformed JSON / empty `choices` -> Err | P1 | mock | GAP | error path |
| SUM-PRV-I-006 | Missing API key / endpoint -> specific error before any network call | P1 | none | GAP | pure-ish but in same fn |
| SUM-FLOW-I-001 ★ | `process_transcript_background`: F10 (4000 words) exceeds token threshold -> N chunk calls + 1 combine call; `summary_processes` -> completed; result JSON markdown non-empty | P0 | mock LLM, temp DB, mock app | GAP | orchestration + DB |
| SUM-FLOW-I-002 | `cancel_summary` mid-flight -> status cancelled, no result written | P1 | slow mock (delay) | GAP | concurrency |
| SUM-FLOW-I-003 | LLM failure -> status failed with message | P1 | mock 500 | GAP | error path |
| SUM-FLOW-I-004 | Regenerate with identical inputs -> cache hit, 0 LLM calls; changed template -> miss | P1 | call-counting mock | GAP | cache + orchestration |
| SUM-FLOW-I-005 | Non-English target language triggers translation call(s); English target + non-English transcript triggers normalization | P1 | call-recording mock | PARTIAL decision logic EXISTS in processor.rs | orchestration |
| SUM-FLOW-I-006 | Title extracted from markdown updates meeting title when still default | P2 | mock | GAP | DB write |
| SUM-ENG-I-001 | Built-in llama sidecar produces non-empty summary for a 200-word transcript with Qwen3.5-4B (nightly, report-only) | P2 | model, sidecar | GAP | model |
| SUM-E-001 ★ | Imported transcript -> Generate Summary (provider = custom-openai pointing to local mock) -> summary visible, DB updated | P1 | built app, mock server | GAP | UI->Rust->HTTP |
| SUM-E-002 | Provider/API-key settings persist and are used after restart | P2 | built app | GAP | settings |

## 11. TPL - Summary templates

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| TPL-VAL-U-001 | Valid template passes; empty name / invalid format fails | P1 | JSON | EXISTS summary/templates/types.rs (3), template_commands.rs::test_validate_template_* | pure |
| TPL-VAL-U-002 | All 6 builtin JSONs parse, every section has `instruction` | P0 | embedded | EXISTS templates/defaults.rs::test_builtin_templates_valid_json, template_commands.rs::test_get_template_full_sections_have_instruction | pure |
| TPL-VAL-U-003 | List/get builtin by id; nonexistent -> None/Err; ids stable | P1 | none | EXISTS templates/loader.rs (4), defaults.rs, mod.rs | pure |
| TPL-VAL-U-004 | `frontend/src-tauri/templates/*.json` files equal embedded defaults (drift check) | P2 | files | GAP | pure file compare |
| TPL-VAL-U-005 ★ | Custom template in user dir overrides builtin with same id; malformed custom file is skipped without failing the list | P1 | temp template dir | GAP (loader.rs) | pure + tempfile |
| TPL-RND-U-001 | Rendered prompt contains every section title+instruction in order, and format (bullets/table) hints | P1 | builtin | GAP | pure |
| TPL-RND-U-002 | Template cache fingerprint changes with rendered content | P1 | two templates | EXISTS summary/service.rs::test_template_cache_fingerprint_changes_with_rendered_template | pure |
| TPL-CMD-I-001 | `list_templates`/`get_template_details` via mock app returns builtins + custom | P2 | mock app | PARTIAL template_commands.rs::test_list_templates | Tauri command |

(No TPL E-case: UI is a thin list over TPL-CMD; revisit if a UI regression appears.)

## 12. DB - SQLite, migrations, repositories

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| DB-MODEL-U-001 | `DateTimeUtc::from(NaiveDateTime)` and serde shapes of `MeetingModel`/`Transcript` | P2 | values | GAP (database/models.rs; guide lists it) | pure |
| DB-MIG-I-001 ★ | `DatabaseManager::new` on empty path applies all 11 migrations; tables meetings, transcripts, transcript_chunks, summary_processes, settings exist; `transcripts.speaker` and `settings.autoDetectTeamsEnabled` columns exist | P0 | temp dir | GAP | real SQLite + sqlx migrate |
| DB-MIG-I-002 | Upgrade: snapshot DB at first migration with seed rows -> latest keeps rows, adds columns | P0 | F17 | GAP | forward-compat |
| DB-MIG-I-003 | Re-open existing DB: migrations idempotent, no error | P1 | temp dir | GAP | sqlx |
| DB-MIG-I-004 | Teams flag default: column default is 0, but `get_teams_detection_enabled` returns **true** when no `settings` row (`unwrap_or(true)`). Pin both and decide intended default (Q6) | P0 | fresh DB with/without row | GAP (f57af2e) | repo + migration |
| DB-MIG-I-005 | Legacy copy: tauri path absent + backend path present -> file copied then migrated | P1 | F17 | GAP | filesystem |
| DB-REPO-I-001 ★ | Insert meeting + transcripts with speaker; `get_meeting` returns them with speaker intact | P0 | temp DB | GAP | repo |
| DB-REPO-I-002 | `get_meetings` ordered `created_at DESC` | P1 | 3 rows | GAP | repo |
| DB-REPO-I-003 | `delete_meeting` removes transcripts, chunks, summary rows; returns false for unknown id | P0 | seeded | GAP | transactional delete |
| DB-REPO-I-004 | Paginated transcripts: limit/offset, total count, stable order | P1 | 120 rows | GAP | repo |
| DB-REPO-I-005 | `search_transcripts` substring match, case-insensitive, scoped result shape | P1 | seeded | GAP | repo |
| DB-REPO-I-006 | `update_meeting_title` / `update_meeting_name` update `updated_at` | P2 | seeded | GAP | repo |
| DB-REPO-I-007 | Summary process lifecycle: create_or_reset -> completed / failed / cancelled; reset clears old result | P1 | seeded | GAP | repo |
| DB-REPO-I-008 | API keys per provider save/get/delete/overwrite; missing -> None | P0 | temp DB | GAP | repo |
| DB-REPO-I-009 | Model config / transcript config / custom OpenAI config round trip | P1 | temp DB | GAP | repo |
| DB-REPO-I-010 | `with_transaction` rolls back on error, commits on Ok | P1 | temp DB | GAP | manager |
| DB-E-001 | After relaunch, meetings list shows previously recorded meeting | P2 | built app | GAP | persistence through real startup |

## 13. SET - Settings, shortcuts, onboarding

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| SET-SHORT-U-001 ★ | Rust `normalize_shortcut` canonicalizes modifiers; TS `validateShortcut` accepts modifier+key only; `formatShortcut`; default `Control+F8` | P1 | strings | EXISTS shortcuts.rs (3 tests), tests/lib/shortcut-settings.test.ts | pure |
| SET-SHORT-U-002 | Rust normalization and TS validation accept/reject the same corpus (shared table test) | P2 | table | GAP | cross-language contract |
| SET-ONB-U-001 | Onboarding status JSON deserializes without `selected_summary_model` (old files) | P1 | JSON | EXISTS onboarding.rs::onboarding_status_deserializes_without_selected_summary_model, tests/lib/onboarding-summary-model.test.mjs | pure |
| SET-ONB-U-002 | Onboarding step progression/skip logic in `OnboardingContext` | P2 | mock invoke | GAP | pure TS |
| SET-PRM-U-001 | Transcription dictionary/prompt persist per provider | P1 | localStorage mock | EXISTS tests/lib/transcription-prompt.test.ts | pure |
| SET-ANA-U-001 | Analytics properties drop sensitive meeting metadata (no title) | P1 | structs | EXISTS analytics/analytics.rs (2) | pure |
| SET-PREF-U-001 | `RecordingPreferences` default folder, serde defaults for missing fields | P2 | JSON | GAP (recording_preferences.rs:15) | pure |
| SET-PREF-I-001 ★ | Save then load recording preferences (folder, format, auto-save) via mock app store | P1 | mock app, tempdir | GAP | plugin-store + fs |
| SET-PREF-I-002 | Set audio backend CoreAudio/ScreenCaptureKit persists, unknown rejected | P2 | mock | GAP | command |
| SET-SHORT-I-001 | `save_shortcut` + `load_shortcut` round trip; invalid -> Err; `init` registers | P1 | mock app | GAP | plugin |
| SET-E-001 ★ | Change shortcut/device/language, quit, relaunch: values retained | P1 | built app | GAP | real persistence |
| SET-E-002 | Global shortcut `Control+F8` toggles recording from background (needs accessibility permission; E-manual if not granted) | P2 | built app | GAP | OS-level hook |

## 14. UI - Frontend state and rendering (bun test; Tauri `invoke`/`listen` mocked)

Needs decision Q4 (DOM test deps). Until then only pure-TS modules and services are testable.

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| UI-TRX-U-001 ★ | Transcript row shows `You:`/`Them:` prefix from `source`; missing source -> no prefix | P0 | DOM env (Q4) | GAP | pure render |
| UI-TRX-U-002 | `transcript-update` events append in `sequence_id` order, duplicates ignored, partials replaced | P0 | mock `listen` | GAP (`useTranscriptStreaming`, `TranscriptContext`) | state logic |
| UI-TRX-U-003 | Speaker survives paginated load path and live path (a9ef494) | P0 | mock invoke rows | GAP (`usePaginatedTranscripts`) | state logic |
| UI-TRX-U-004 | Transcript recovery (`useTranscriptRecovery`) restores from IndexedDB after crash | P1 | fake-indexeddb | GAP (services/indexedDBService.ts) | state logic |
| UI-REC-U-001 | `recordingService` wraps `start_recording`/`stop_recording` args (`mic_device_name`, `system_device_name`, `meeting_name`) | P1 | mock invoke | GAP | contract with Rust command |
| UI-REC-U-002 | `useRecordingStateSync` reflects `get_recording_state`/events (started, stopped, paused) | P1 | mock | GAP | state sync |
| UI-REC-U-003 | `useRecordingStop` calls backend stop before post-processing, handles stop errors without losing transcript | P0 | mock | GAP | order contract |
| UI-SUM-U-001 | BlockNote blocks -> markdown with fallback on conversion error | P1 | mocks | EXISTS tests/lib/blocknote-markdown.test.ts | pure |
| UI-SUM-U-002 | Summary language preference: local fallback, auto clears, detect cache, persistence failure rejects | P1 | mock invoke | EXISTS tests/lib/summary-language-preferences.test.js | pure |
| UI-SUM-U-003 | `normaliseLanguageCode` / `labelForCode` table | P2 | strings | GAP (lib/summary-languages.ts) | pure |
| UI-SUM-U-004 | `useSummaryGeneration` states: idle -> processing -> completed/failed/cancelled from events | P1 | mock listen | GAP | state |
| UI-MOD-U-001 | `isOllamaNotInstalledError` classification | P2 | strings | GAP (lib/utils.ts:13) | pure |
| UI-MOD-U-002 | Whisper/Parakeet model helpers (`lib/whisper.ts`, `lib/parakeet.ts`) size formatting, status mapping | P2 | values | GAP | pure |
| UI-DEV-U-001 | `DeviceSelection` persists chosen devices, falls back when saved device missing | P1 | DOM env | GAP | state |
| UI-E-001 ★ | Launch built app with onboarding completed: home renders, recording button visible; start/stop toggles state | P0 | built app, temp data dir | GAP | real WebView |
| UI-E-002 | Meeting details page opens from sidebar, transcript + summary tabs visible | P1 | seeded DB | GAP | real WebView |
| UI-E-003 | Search finds a seeded transcript phrase | P2 | seeded DB | GAP | real WebView |
| UI-E-004 | Edit title persists across reload | P2 | seeded DB | GAP | real WebView |

## 15. UPD - Updater and permissions

| ID | Behavior | P | Fixture / precondition | Coverage | Why this tier |
|---|---|---|---|---|---|
| UPD-U-001 ★ | `UpdateService.check` maps plugin result (none / available with version, notes) to `UpdateInfo` | P1 | mock `@tauri-apps/plugin-updater` | GAP (services/updateService.ts) | pure wrapper |
| UPD-U-002 | Download progress events map to `UpdateProgress` percentages; error -> failed state | P1 | mock | GAP | pure |
| UPD-U-003 | `useUpdateCheck` throttles/auto-checks per options; dismissed version not re-shown | P2 | fake timers | GAP | state |
| UPD-U-004 | `usePermissionCheck` maps command results (mic, screen recording) to warning state | P1 | mock invoke | GAP | state |
| UPD-U-005 | Rust `check_permission` / `check_screen_recording_permission_command` return bool without panic (hardware smoke; tag needs-hardware) | P2 | any Mac | EXISTS-WEAK audio/permissions.rs::test_check_permission | reads TCC |
| UPD-I-001 | Updater config: `tauri.conf.json` has pubkey and endpoints, capability `updater:default` present (static config test) | P2 | json | GAP | config drift guard |
| UPD-E-001 | (E-manual) Fresh user: mic and screen-recording prompts appear; after grant, recording works | P0 | clean macOS user | GAP | TCC |
| UPD-E-002 | (E-manual) Update available banner against a staged `latest.json` | P2 | local update server + signed build | GAP | signing |

---

## Seams (small product changes the catalog depends on)

| Seam | Change | Unblocks |
|---|---|---|
| SEAM-DEV | Extract `choose_mic(default, builtin)` and `should_include_output_device` into pure fns taking data | DEV-SEL-U-001..003 |
| SEAM-ANCHOR | Extract aggregate-device anchor selection in `core_audio.rs` into a pure fn over (transport_type, builtin_uid) | SYS-BT-U-001 |
| SEAM-CLOCK | `DetectorState::should_trigger(new_state, now)` | SYS-DET-U-001 |
| SEAM-MON | Trait/closure for device listing in `device_monitor` | DEV-MON-I-001 |
| SEAM-ATTR | Extract `update_ema` and `pick_dominant(sys, mic)` from `AudioPipeline::run` | DIA-ATTR-U-001..003 |
| SEAM-STT | Extract `accept_transcript(engine, text, confidence)` from worker | STT-PRV-U-001..002 |
| SEAM-RETR | Extract `assign_speakers_by_overlap(old, new)` | REC-RETR-U-003 |
| SEAM-TEAMS | Extract transition fn and payload parse from `run_teams_detection_loop` | MTG-DET-U-005..007 |
| SEAM-HOOK | Move countdown/`handleTeamsStop` logic into a pure module (or add DOM test deps, Q4) | MTG-AUTO-U-001..005 |
| SEAM-LLM-URL | Make base URLs overridable (env var or argument) for OpenAI/Groq/OpenRouter/Claude | SUM-PRV-I-003 |
| R6 (dev-dep) | Enable Tauri `test` feature for `mock_app` | STT-WK, MTG-AUTO-I, REC-SAVE-I, SUM-FLOW-I, SET-*-I |

## Counts

Totals: **241 cases** = U 125 (52%), I 86 (36%), E 30 (12%, of which 7 are E-manual, so 23 automated).
Priority: P0 69, P1 111, P2 61. Existing coverage: 44 cases fully EXISTS, 10 PARTIAL, 2 EXISTS-WEAK (hardware-dependent, vacuous), remaining 185 GAP. SMOKE: 36.

| Area | U | I | E | Area | U | I | E |
|---|---|---|---|---|---|---|---|
| DEV | 13 | 2 | 2 | SUM | 13 | 13 | 2 |
| MIC | 6 | 3 | 2 | TPL | 7 | 1 | 0 |
| SYS | 3 | 1 | 5 | DB | 1 | 15 | 1 |
| MIX | 10 | 5 | 1 | SET | 7 | 3 | 2 |
| VAD | 6 | 6 | 0 | UI | 14 | 0 | 4 |
| STT | 6 | 14 | 1 | UPD | 5 | 1 | 2 |
| DIA | 5 | 6 | 2 | | | | |
| REC | 16 | 13 | 3 | | | | |
| MTG | 13 | 3 | 3 | | | | |

Counts are by ID tier segment; regenerate with `grep -E "^\| [A-Z]+(-[A-Z]+)?-[UIE]-[0-9]+" CASES.md`.
