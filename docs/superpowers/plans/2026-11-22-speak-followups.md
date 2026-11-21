# Speak Translated Follow-ups Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Apply the user's follow-up decisions after the first real try of "Speak translated": a maximum sentence length for live transcription, the "nidal meet" name and icon, and one combined recording screen (meeting transcript + speak panel) with clear heard/translated/sent feedback, a Send button for typed text, and the full review card in the floating widget.

**Architecture:** (1) `ContinuousVadProcessor` force-splits uninterrupted speech at a configurable limit; the live tap starts a new speech id at the split so Scribe commits the first part and streams the rest as a new line. (2) Visible name/icon only — bundle identifier unchanged. (3) The recording page hosts the existing speak panel components in a right-hand column; new Rust events carry mic/output levels and Scribe partials for the speak path; the widget renders the same `UtteranceCard` in a compact variant.

**Tech Stack:** Rust (vad.rs, speak/*, sqlx migration), Next.js/TypeScript, Tailwind, `cargo test --lib`, `bun:test`, `tsc`, `next build`, `npx tauri icon`.

**Spec / approved design:** `docs/superpowers/specs/2026-11-21-speak-translated-design.md`; approved mockup `docs/superpowers/specs/assets/2026-11-22-combined-recording-screen.png` (+ `.html` with the exact Tailwind classes); icon `docs/superpowers/specs/assets/nidal-meet-icon.svg` / `-1024.png`.

## Global Constraints

- Branch `feature/record-only-playback`; local commits only; explicit `git add <paths>`; messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Max sentence length options: 10 / 20 / 30 / 60 s, **default 20 s**; stored in `transcript_settings` (`maxSentenceSeconds INTEGER NOT NULL DEFAULT 20`); applies to live meeting transcription (both mic and system paths) and to the speak path. Split point = the lowest-energy 30 ms frame within the last 2 s before the limit (hard cut at the limit if none). Hint next to the setting: "Above 20 s, ElevenLabs live words pause until the line ends."
- Never change the recording file output; only VAD segmentation for transcription changes. Batch paths (`import.rs`, `retranscription.rs`) keep their current behaviour.
- Name: "nidal meet" everywhere the user sees the app name (productName, main window title, metadata title, sidebar/logo/about, tray tooltip/menu). Bundle identifier stays `com.meetily.ai` (keeps data and macOS permissions).
- Combined screen and widget must match the approved mockup layout and copy (labels قلتَ / سمعوا / عكسية, `✓ Send`, `✎ Edit`, `✕`, `Waiting for review`, stage line `Heard → Translated → Sent → Reached Meet ✓ · {s} s`, meters "Mic" and "To Meet", partial line "يسمع: …", Send button next to the type box).
- Never log transcript text. Level events throttled to ≤ 15 Hz; computed off the audio callback.
- One implementer per task, no per-task reviewer; one final review of the whole follow-up range.

## Review Focus

1. Continuous speech for 65 s with limit 20 → three/four lines, no lost or duplicated words at split points. → Task 1 test.
2. Limit changed mid-recording → applies to the next segment, no crash. → Task 1 test.
3. Speak-only session (no recording), widget closed with ✕ → user can re-show it from the speak panel. → Task 3 test.
4. Navigating away from and back to the recording page during a recording keeps Live transcript / Translate state. → Task 3 test (and fix if it resets).
5. Widget card Send/✕ act on that card's id; Edit opens the main window focused on that card. → Task 3 test.

---

### Task 1: Maximum sentence length

**Files:** `frontend/src-tauri/src/audio/vad.rs`, `audio/pipeline.rs` (pass the limit), live tap / speech-id handling used by `audio/transcription/cloud/elevenlabs.rs` (no change to its caps), `speak/capture.rs` (same limit), migration `20261122000000_max_sentence.sql`, settings read/write next to existing transcript settings, UI select in `TranscriptSettings.tsx` and in the live controls row (`LiveTranscriptionControl.tsx`, label "Max sentence {n} s").
- [ ] **Step 1: Failing tests:** `splits_uninterrupted_speech_at_limit`; `split_prefers_quiet_frame_in_last_2s`; `no_samples_lost_or_duplicated_across_split`; `live_tap_new_speech_id_after_split`; `limit_change_applies_to_next_segment`; `default_is_20_and_options_10_20_30_60`; UI `max sentence select saves setting`.
- [ ] **Step 2:** RED. **Step 3:** implement `ContinuousVadProcessor::set_max_segment_ms(u32)`. **Step 4:** full suites. **Step 5:** commit `feat(transcribe): maximum sentence length, default 20 s`.

### Task 2: Name "nidal meet" and new icon

**Files:** `frontend/src-tauri/tauri.conf.json` (`productName`, window `title`), `frontend/src/app/metadata.ts`/`.tsx`, `components/Logo.tsx`, `components/Sidebar/index.tsx`, `components/About.tsx`, tray strings in `src-tauri/src/tray.rs`; icons regenerated with `npx tauri icon docs/superpowers/specs/assets/nidal-meet-icon-1024.png`; in-app logo image replaced by the same icon.
- [ ] Steps: update strings; regenerate icons; `tsc`, `next build`, `cargo check`; check nothing else depends on the bundle name (paths, updater, scripts) and report; commit `feat(brand): rename to nidal meet with a new icon`.

### Task 3: Combined recording screen, feedback and widget card

**Files:** recording page `frontend/src/app/(main)/page.tsx` / `_components/*` (two columns per mockup, speak column 440 px, collapsible), reuse `components/Speak/*` (`SpeakPanel` gets a `compact`/embedded variant; type box gains a `Send` button), live controls row gains the "Speak translated" switch (enables the feature and starts/pauses), Rust `speak/*` emits `speak-levels { mic: f32, out: f32 }` and `speak-partial { text }`, `Utterance` gains `stages` timestamps (heard, translated, sent, reached) used for the stage line, widget renders the full `UtteranceCard` (compact) for the oldest pending item with Send / ✕ by id and Edit → `show_main_window` + focus that card, widget re-show button in the speak panel for speak-only sessions.
- [ ] **Step 1: Failing tests:** `recording page shows transcript and speak column`; `speak switch in live controls enables and starts`; `type box Send button and Enter both send`; `levels and partial events render meters and يسمع line`; `stage line shows times through Reached Meet`; `widget shows full card and acts by id`; `widget edit opens main window on card`; `re-show widget in speak-only session`; `live and translate state survive navigation`; Rust `levels_throttled_and_off_callback`, `stages_recorded`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `cargo test --lib`, `bun test tests`, `tsc`, `next build`. **Step 5:** commit `feat(speak): combined recording screen, live feedback and widget review card`.

### Task 4: Verification

- [ ] Final review of the follow-up range, one fix wave, build/sign/run; user tries it in Meet.
