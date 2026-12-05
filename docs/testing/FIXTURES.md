# Meetily Test Fixtures

Spec only. A generator script (`frontend/tests/fixtures/generate.sh`, owned by the harness stream) produces everything below from this table; generated WAVs are committed with a sidecar `<name>.expected.json` and a `SHA256SUMS` file. Policy and WER rules: [STRATEGY.md](STRATEGY.md). Consumers: [CASES.md](CASES.md).

Host tools available today: `say`, `ffmpeg` (`/opt/homebrew/bin`). Missing: BlackHole, sox. Models on the dev box: `ggml-large-v3.bin`, `parakeet-tdt-0.6b-v3-int8`, `Qwen3.5-4B-Q4_K_M.gguf`; CI/I-tier should use `ggml-base.en.bin` (and `tiny.en` for speed) in a test model cache, never the user's models dir.

## 1. Scripts (known text)

Plain declarative sentences, no digits, no proper nouns that TTS or STT would spell variably, 10-14 words each, so normalized WER is meaningful.

| Script | Text |
|---|---|
| S1 | "The quarterly budget review is scheduled for next Thursday afternoon in the main conference room." |
| S2 | "Please send the updated project timeline to the whole team before the end of the week." |
| S3 | "We agreed to postpone the product launch until the testing results are fully reviewed." |
| S4 | "The customer asked for a longer trial period and a clearer explanation of the pricing plan." |
| S5 | "I will prepare the summary document and share it with everyone tomorrow morning." |
| S6 | "Thank you all for joining today and have a great rest of your day." |
| B1 | "The meetily recording assistant works entirely on this laptop." (brand-term clip; STT-WH-I-007 report-only) |

## 2. Voices and generation

| Role | `say` voice | Rate | Notes |
|---|---|---|---|
| Speaker A (local user, mic) | `Samantha` | 175 wpm | |
| Speaker B (remote, system) | `Daniel` (en_GB) or `Alex` if unavailable | 170 wpm | different timbre and accent help VAD/STT variety |

Pipeline per clip (deterministic given same macOS voice assets):

```
say -v Samantha -r 175 -o /tmp/a.aiff "<script>"
ffmpeg -y -i /tmp/a.aiff -ac 1 -ar 16000 -sample_fmt s16 out_16k.wav      # base format
ffmpeg -y -i out_16k.wav -ar 48000 out_48k.wav                             # 48 kHz variant
```

Concatenations use ffmpeg `concat` with `anullsrc` silence gaps (`-f lavfi -i anullsrc=r=16000:cl=mono -t <gap>`), peak-normalized to -3 dBFS (`-af loudnorm=I=-23:TP=-3` for stems used at "natural" level; plain `volume` for level-controlled stems). Record each clip's start/end times in the sidecar JSON from the concat plan (not measured), plus `script`, `voice`, `sample_rate`, `duration_s`.

Sidecar schema:

```json
{ "id": "F02", "sample_rate": 16000, "duration_s": 10.0,
  "segments": [ {"speaker":"A","text":"...","start_s":0.0,"end_s":4.2},
                {"speaker":"B","text":"...","start_s":5.5,"end_s":9.8} ],
  "full_text_normalized": "..." }
```

## 3. Fixture catalog

| ID | File | Spec | Used by (examples) |
|---|---|---|---|
| F01 | `single_speaker_en_10s.wav` | Speaker A reads S1 then S2, 16 kHz mono s16, 10 s (pad/trim with silence), 0.8 s lead-in silence | STT-WH-I-001, STT-PK-I-001, MIC-CAP-I-001, MIX-PIPE-I-001, MIC-CAP-E-001, SYS-CAP-E-001, REC-IMP-I-001 |
| F02 | `two_speaker_dialog_16k_10s.wav` | A: S3 (0.5-4.5 s), 1.2 s gap, B: S4 (5.7-10 s). 16 kHz mono. Sidecar lists both spans | VAD-SEG-I-001, REC-E-001, STT-WH-I-002 |
| F02b | `pauses_300ms_1000ms.wav` | A: S5 first half, 300 ms silence, second half, 1000 ms silence, S6. Spans in sidecar | VAD-SEG-I-002 |
| F03 | `dialog_A_stem.wav`, `dialog_B_stem.wav` | Same timeline as F02 but separate full-length stems (A silent while B speaks and vice versa), 48 kHz mono, 12 s. A = mic stem, B = system stem. Also `dialog_overlap_*` variant with 2 s of overlap | DIA-ATTR-I-003/005, DIA-ATTR-E-001, MIX-PIPE-I-002 |
| F04 | `silence_5s.wav` | 5 s digital zero, 16 kHz | VAD-SEG-U-001, STT-WH-I-004 |
| F05 | `noise_white_-35dBFS_10s.wav` | seeded white noise, 10 s, 16 kHz | VAD-SEG-I-004, STT-WH-I-004 |
| F06 | in-test | 1 kHz sine, 0.05 amplitude, any duration/rate (no file) | MIC-CAP-U-002, MIC-CAP-I-003 |
| F07 | `speech_in_noise_snr15_10s.wav` | F01 + F05 scaled to SNR 15 dB | VAD-SEG-I-004 |
| F08 | in-test | 70 s 440 Hz tone @48 kHz mono (generated in test, no file) | REC-INC-I-001/002, REC-E-002 |
| F10 | `long_transcript_4000w.txt` | ~4000-word synthetic meeting transcript (repeating S1-S6 with varied nouns, 3 topic blocks, speaker prefixes `You:`/`Them:`), checked-in text | SUM-FLOW-I-001..004, SUM-E-001 |
| F11 | `brand_term_B1.wav` | Speaker A reads B1, 16 kHz | STT-WH-I-007 |
| F12 | `llm_responses/*.json` | Canned provider responses: OpenAI-style chat completion, Anthropic messages response, Ollama response, 401 body, 429 body, 500 body, empty-choices body, malformed JSON | SUM-PRV-I-001..006 |
| F13 | `meeting_folder_fixture/` | A saved meeting: `audio.mp4` (F02 encoded via ffmpeg), `transcripts.json` with `speaker` You/Them per segment, `metadata.json`; plus matching SQLite rows script | REC-RETR-I-001/002 |
| F14 | `single_speaker_en_10s.{mp3,m4a,flac}` | F01 re-encoded with ffmpeg | REC-IMP-I-002 |
| F15 | `single_speaker_en_10s_{8k,16k,44k1,48k}.wav` and stereo 44.1k variant | F01 resampled with ffmpeg (`-ar`, `-ac 2`) | MIC-CAP-I-001/002, VAD-SEG-I-003 |
| F16 | `corrupt_truncated_header.wav`, `zero_byte.wav`, `not_audio.wav` | first 20 bytes of F01; empty file; text renamed `.wav` | REC-IMP-I-004 |
| F17 | `legacy_db_first_migration.sqlite` | SQLite created by applying only `20250916100000_initial_schema.sql`, seeded with 2 meetings, 5 transcripts, 1 summary process (generated by a script, committed) | DB-MIG-I-002, DB-MIG-I-005 |

## 4. WER definition and thresholds

Normalization before scoring: lowercase, strip punctuation, collapse whitespace, expand contractions, drop filler tokens (`uh`, `um`). Score with word-level Levenshtein (the repo already has `strsim` in dev-dependencies; implement WER as edit distance over word tokens in the shared test helper). Compare against `full_text_normalized` from the sidecar.

| Context | Model | Clean TTS (F01) | Two voices (F02) | Speech in noise (F07) | Mixed mic+system recording (E) |
|---|---|---|---|---|---|
| I tier | Whisper `base.en` | <= 0.15 | <= 0.20 | <= 0.30 | n/a |
| I tier | Whisper `tiny.en` | <= 0.25 | <= 0.30 | <= 0.40 | n/a |
| I tier (nightly) | Whisper large-v3 | <= 0.08 | <= 0.12 | <= 0.15 | n/a |
| I tier | Parakeet int8 | <= 0.15 | <= 0.20 | <= 0.30 | n/a |
| E tier | Whisper `base.en` | <= 0.20 | <= 0.30 per speaker | n/a | <= 0.30 |
| Import (mp3/m4a) | any | +0.05 vs wav threshold | | | |

Rules:
- Initial thresholds are provisional: measure 5 runs, set threshold = worst observed + 0.05, then ratchet down only after 20 consecutive runs.
- Short outputs: if the reference has < 15 words, use absolute word errors (<= 3) instead of rate.
- Speaker-labelled assertions are exact (`You`/`Them`); text assertions are WER only.

## 5. Structural assertions common to fixtures

| Property | Assertion |
|---|---|
| Segment timing | Each transcript segment `audio_start_time` within +/- 1.0 s of scripted span start (I), +/- 2.0 s (E) |
| Ordering | `audio_start_time` and `sequence_id` non-decreasing |
| Count | `>= number of scripted utterances` and `<= 3x` (VAD can split long speech) |
| Duration | recorded `audio.mp4` duration within +/- 0.6 s of fed audio (I, one mixing window) or +/- 2 s (E) |

## 6. E2E audio injection plan (macOS)

| Channel | Mechanism | Notes |
|---|---|---|
| Mic | Select `BlackHole 2ch` as microphone in the app; play fixture to BlackHole with a player that can target a named device (CoreAudio helper, `ffplay` with device, or sox) | `afplay` cannot choose output device |
| System | `afplay fixture.wav` to the default output (or a Multi-Output device) | process tap captures all process output |
| Leakage | Mic playback to BlackHole is also heard by the global process tap (`core_audio.rs:121`, no processes excluded) | Q1; attribution cases set mic fixture gain so mic raw RMS dominates |
| Timing | Start playback after `recording-started` event or log line; stop 3 s after last scripted word | poll, no fixed sleeps |
| Isolation | Fresh temp data dir (`HOME` override or app env) and recordings folder; models pre-seeded from test cache | avoid touching `~/Library/Application Support/com.meetily.ai` |

## 7. Storage and size budget

Total committed fixture size target < 15 MB (16 kHz mono WAV ~32 KB/s: F01 320 KB, F02 320 KB, F03 stems 2x1.1 MB at 48k, F13 < 1 MB). Large models are never committed; the harness downloads `ggml-base.en.bin` / `tiny.en` to `~/.cache/meetily-tests/models` and verifies SHA-256.
