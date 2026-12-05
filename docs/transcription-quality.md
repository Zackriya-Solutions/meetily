# Transcription quality: findings and product improvements

Case study: `Meeting 2026-12-04_12-01-47` (47 min, Russian with English terms, Bluetooth headset `soundcore Liberty 5` as both mic and system device).

## What the recording contained (before this change)

- `audio.mp4`: **mono mix** of mic + system. `transcripts.json`: text + a `You`/`Them` label. No per-channel audio, no per-segment energy.
- Speaker label = "which stream had the higher smoothed raw RMS at the moment the VAD segment was emitted" (`pipeline.rs`). It is computed on the mixed signal's VAD segments, so it is a guess that can't be repaired afterwards.
- Language setting was one global value, default `auto-translate` / auto-detect. Parakeet ignores it.

## Re-transcription benchmark (same VAD segmentation, 625 segments)

| Run | non-empty segs | words | Russian / English segs | silence hallucinations ("Субтитры … DimaTorzok", "Продолжение следует") |
|---|---|---|---|---|
| Original (live, auto) | 467 | 3899 | 303 / 162 | 2 |
| Whisper large-v3, forced `ru` | 598 | 3899 | 592 / 6 | 11 |
| Parakeet v3 int8 (auto) | 518 | 3381 | 318 / 200 | 0 |

- 35% of live segments came out English; most are hallucinated translations of Russian speech ("In the sounds of it", French "Et puis, il y a eu…"). Forcing the language removes them. The 6 remaining English segments in the forced-`ru` run are real code-switching ("AI-first, AI-native", "Dark Factory").
- Forced-language Whisper trades language drift for classic silence hallucinations (11 here). A post-filter is needed (see below).
- Parakeet is fast (~67 s for 47 min vs ~10 min) but drops many short segments and cannot be language-constrained.
- No ground truth exists for this recording, so there is no WER. Producing a reference for one short excerpt would let future runs be scored.

Reproduce: `BENCH_AUDIO=<audio.mp4> BENCH_ENGINE=whisper:large-v3|parakeet BENCH_LANG=ru|ru,en|auto BENCH_OUT=out.json cargo test --release --test bench_retranscribe -- --ignored --nocapture` (from `frontend/src-tauri`).

## Implemented

1. **Channel stems**: with auto-save on, each recording now also writes `stems.mp4` (stereo AAC, **L = microphone, R = system**), sample-aligned with `audio.mp4`, taken from the ring-buffer windows right before mixing. `metadata.json` gains `stems_file` and `language`.
2. **Language allow-list**: setting accepts `auto`, `auto-translate`, one code, or a list (`ru,en`). With a list, Whisper's language detector runs per segment and picks the most probable *selected* language, so nothing outside the list can be produced.
3. **Per-recording override**: Language Settings now has "Default for all recordings" vs "Next recording only". The override lives in the Rust core and is cleared when the recording stops. Retranscribe/Import dialogs show the list value.

## Known limits of the stems

- Mic stem is post capture-processing (noise suppression, high-pass, EBU R128 normalization). True raw mic is not stored; the pre-processing RMS is only available as the live `raw_rms`.
- Crash recovery (`recover_audio_from_checkpoints`) restores `audio.mp4` only, not `stems.mp4`.
- Stems exist only when audio auto-save is on.
- Parakeet ignores the language list.

## Recommended next steps (not done)

1. **Attribute speaker offline from stems**: per VAD segment, compare mic vs system energy (and cross-correlation, to detect system audio leaking into the mic) over that segment's exact time span. Run VAD and ASR per channel instead of on the mix; the mix is then only for playback. This makes You/Them deterministic.
2. **Retranscribe from stems** (UI action "Improve transcript"): per-channel VAD + large-v3 with the language allow-list; keep the original transcript as a version.
3. **Persist per-segment signals** in `transcripts.json`: `mic_rms`, `sys_rms`, VAD confidence, detected language + probabilities, engine/model/params. Needed to compare runs and to tune thresholds.
4. **Hallucination filter**: drop low-confidence segments matching known silence hallucinations ("Субтитры …", "Продолжение следует", "Thanks for watching") and segments with high `no_speech` probability; the Whisper confidence currently stored is a text-length heuristic (`(len/100).min(0.9)+0.1`), not a real score.
5. **Real confidence**: use whisper token log-probs / `no_speech_prob`.
6. **Store raw mic** (pre-processing) as a third stem or a lossless option; consider FLAC/lossless for stems when disk allows (AAC 140 kbps today).
7. **Record the audio-device state**: BT headset in HFP mode (8/16 kHz mic) vs A2DP; log sample rates and any resampling per recording, since they explain a lot of ASR degradation.
8. **Dictionary/initial prompt in the recording's language** and a glossary for recurring terms (CodeMie, ADNOC, Athena).
9. **Ground-truth fixtures**: a 2-3 min hand-corrected excerpt of a real mixed-language recording to score WER across engines in CI (`bench_retranscribe`).
