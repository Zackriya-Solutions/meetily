# Transcript Enhancement and Rolling Summary Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Improve live transcript lines with four levels (off / correct / rephrase / enrich-with-approval) without delaying the conversation, and keep a rolling meeting summary every 5 minutes that also serves as context.

**Architecture:** Extend the existing Rust translation worker (frontend/src-tauri/src/translation/) so one Claude request returns `{improved, translation}` for correct/rephrase; a separate enrichment request returns proposed additions validated in Rust; a rolling-summary task runs on the recording clock. Results reach the UI through new events and persist as new transcript columns. The UI replaces lines in place and shows approval controls for enrichments.

**Tech Stack:** Rust (tokio, reqwest, serde_json, sqlx migrations), Anthropic Messages API (prompt caching with `cache_control`), Tauri 2 events/commands, Next.js/TypeScript, `cargo test --lib`, `bun:test`, `tsc`.

**Spec:** `docs/superpowers/specs/2026-11-19-transcript-enhancement-design.md` (Arabic).

## Global Constraints

- Branch `feature/record-only-playback`; local commits only; explicit `git add <paths>`; messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Levels: `"off" | "correct" | "rephrase" | "enrich"`. Defaults: `correct` whenever translation is on; `rephrase`/`enrich` manual; `enrich` resets to the saved non-enrich level at every new recording. Rolling summary on by default whenever live transcription runs (`rollingSummaryEnabled` default 1).
- The original line is shown immediately and never delayed; improvements and translations arrive later and replace/annotate in place. The original text is always kept (existing `transcript` column).
- Correct/rephrase with translation on = the SAME single Claude request as today's translation (no extra request). Without translation = one enhancement request per batch on the same worker.
- Never change numbers, dates, names, commitments or decisions; enrichment additions containing a number/date/proper name not present in the meeting lines, rolling summary or glossary are dropped in Rust before reaching the UI.
- Enrichment confidence: `high` → shown inline as pending `[+ …]` with ✓/✕; `medium` → faint suggestion; `low` → never shown. Only `accepted` additions enter Copy, saved transcript, translation exports and the final summary.
- Rolling summary: every 300 s of active recording time, only if new final lines exist since the last update; incremental (previous summary + new lines); summary language default (Arabic); cloud summary providers only (same allow-list as the interim summary); saved as ONE updating attachment `kind: "rolling_summary"` (id `roll-0001`, overwritten); event `rolling-summary-updated { text, covers_until }`; resumes from the previous summary if live is turned off and on.
- Prompt caching: system instructions + rolling summary + glossary form a cached prefix (`cache_control: {"type":"ephemeral"}` on the last fixed block); recent lines and the new line(s) follow uncached.
- Glossary: global (settings) + per meeting; ≤ 50 terms × ≤ 20 chars are also passed to Scribe as `keyterms` when the live engine is Scribe.
- Never log transcript text, summaries, glossary terms or keys. No blocking on audio threads.
- Per the user's instruction: no per-task reviewer; one whole-branch review at the end.

## Review Focus

1. Claude slow/failing mid-meeting → original lines and existing translation behaviour unchanged; no backlog growth beyond today's coalescing. → Task 2 test.
2. Level switched mid-meeting → applies to new lines only; no line improved twice. → Task 2 test.
3. Enrichment proposing a new number/name/date → dropped before UI. → Task 4 test.
4. Silence for 10 minutes → no rolling-summary requests; resumes correctly. → Task 3 test.
5. Pending/rejected enrichments never appear in Copy, saved transcript or final summary. → Tasks 4–5 tests.

---

### Task 1: Settings, storage and glossary (Rust)

**Files:** migration `frontend/src-tauri/migrations/20261119000000_transcript_enhancement.sql` (`transcript_settings` += `enhancementLevel TEXT NOT NULL DEFAULT 'correct'`, `rollingSummaryEnabled INTEGER NOT NULL DEFAULT 1`, `glossary TEXT NOT NULL DEFAULT ''`; `transcripts` += `improved_text TEXT`, `enhancement_level TEXT`, `enrichments TEXT`); settings repository + commands `get_enhancement_settings` / `save_enhancement_settings`, per-meeting glossary stored in the recording folder `metadata.json` (`glossary`), command `set_meeting_glossary`.
- [ ] **Step 1: Failing tests:** `defaults_and_round_trip`; `glossary_normalized_and_capped` (trim, dedupe, ≤50 terms, ≤20 chars each for keyterms); `meeting_glossary_in_metadata`; `transcript_columns_exist_and_null_by_default`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(enhance): settings, storage and glossary`.

### Task 2: Correct / rephrase in the translation worker (Rust)

**Files:** `translation/{prompt.rs,client.rs,worker.rs,session.rs}`; persistence of `improved_text` in the late-translation update path (`database/repositories/transcript.rs` ~line 85); event `transcript-enhanced { sequence_id, improved_text, level }`.
- Combined prompt asks for JSON `{"items":[{"n":1,"improved":"…","translation":"…"}]}`; Arabic lines: `translation` empty, `improved` still produced (Arabic correction/rephrase). Without translation: `{"items":[{"n":1,"improved":"…"}]}`.
- Context = cached prefix (instructions + rolling summary + glossary) + last 4–6 lines (improved where available) + new lines.
- [ ] **Step 1: Failing tests:** `combined_request_single_call_per_batch`; `parses_improved_and_translation`; `arabic_line_improved_without_translation`; `rephrase_instructions_forbid_meaning_change` (prompt contains the rules); `cache_control_on_fixed_prefix_only`; `failure_keeps_original_and_translation_rules`; `level_switch_applies_to_new_lines_only`; `improved_persisted_with_level`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(enhance): correct and rephrase with translation in one request`.

### Task 3: Rolling summary (Rust)

**Files:** `translation/rolling_summary.rs` (or `attachments/rolling_summary.rs`), wiring in the live session lifecycle; reuse the interim-summary provider gating and `attachments::store`.
- [ ] **Step 1: Failing tests:** `fires_every_300s_of_active_time_with_new_lines`; `no_request_during_silence`; `incremental_prompt_has_previous_summary_and_new_lines_only`; `resumes_after_live_off_on`; `single_updating_attachment`; `local_provider_disables`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(enhance): rolling meeting summary every 5 minutes`.

### Task 4: Enrichment with approval (Rust)

**Files:** `translation/enrich.rs`; event `transcript-enrichment { sequence_id, items:[{id,text,anchor,confidence,source}] }`; commands `accept_enrichment(sequence_id, id)` / `reject_enrichment(...)` persisting to `transcripts.enrichments`.
- [ ] **Step 1: Failing tests:** `low_confidence_dropped`; `new_number_or_name_dropped`; `source_required`; `accept_and_reject_persist`; `only_accepted_in_export_text` (helper used by Copy/summary/export).
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** full suite. **Step 5:** commit `feat(enhance): enrichment proposals with approval`.

### Task 5: UI

**Files:** `frontend/src/lib/enhancement.ts`; level picker next to Translate in `LiveTranscriptionControl.tsx`; line replacement + ✎ tooltip in `VirtualizedTranscriptView.tsx`/`TranscriptContext.tsx`; enrichment chips with ✓/✕ and source tooltip; rolling summary in the interim summary panel with "Updated 12:40"; settings (default level, rolling summary toggle, glossary) in `TranscriptSettings.tsx`; per-meeting glossary field in the recording view; Copy uses improved + accepted only.
- [ ] **Step 1: Failing tests:** `picker levels and enrich resets per recording`; `line replaced with improved and keeps original tooltip`; `accept/reject enrichment calls commands`; `copy uses improved and accepted only`; `rolling summary panel updates on event`; `settings round trip`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(ui): transcript enhancement levels and rolling summary`.

### Task 6: Verification

- [ ] Both suites + `tsc`; only the known `test_builtin_mic_detection` failure.
- [ ] Controller: real-key smoke of the combined correct+translate request and one rolling-summary update on synthetic transcript lines (no meeting data).
- [ ] Build, sign, relaunch; user tries each level in a real meeting.
