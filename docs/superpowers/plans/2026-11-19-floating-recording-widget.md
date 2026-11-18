# Floating Recording Widget Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A small always-on-top window during recordings showing state + duration, with 📷 screenshot, ✨ summary-so-far (handled by the main window), 🌐 show/hide the last two translated lines, ✕ hide; re-showable from the main window's recording bar and the tray; auto-shown at every new recording.

**Architecture:** Rust owns the widget window lifecycle (Tauri `WebviewWindow` label `recording-widget`, route `/widget`), its settings, a small per-recording snapshot (last 6 lines + translations + live/translation state) and a recording clock command. The Next app is split into route groups so `/widget` loads a minimal layout. The main window keeps doing summaries and shows itself on request.

**Tech Stack:** Rust (Tauri 2.6 window APIs, `objc2`/AppKit calls for collection behaviour and level, sqlx migration), Next.js route groups, TypeScript, `cargo test --lib`, `bun:test`, `tsc`, `next build` (static export).

**Spec:** `docs/superpowers/specs/2026-11-17-floating-recording-widget-design.md` (Arabic; section «قرارات حُسمت بعد مراجعة المنفّذ» is binding).

## Global Constraints

- Branch `feature/record-only-playback`; local commits only; explicit `git add <paths>`; messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Window: label `recording-widget`, URL `/widget`, `decorations:false`, transparent, `alwaysOnTop`, `skipTaskbar`, `visibleOnAllWorkspaces`, `content_protected(true)`, never focused on show; AppKit: collection behaviour `CanJoinAllSpaces | FullScreenAuxiliary`, floating window level. Default width 360 (min 280, max 720), height auto (collapsed bar ≈ 44, with translation ≈ 120). Default position: top-right of the main screen with 16 pt margin; saved position/width restored only if still on a connected screen.
- Lifecycle: created at recording start when `widgetEnabled`; ✕ hides for the current recording only; every new recording shows it again; closed at recording end. "Hidden for this recording" lives in Rust and is broadcast (`widget-visibility-changed { visible }`) so the main window's "Show widget" button and the tray item stay in sync.
- Settings (new migration, `transcript_settings`): `widgetEnabled INTEGER NOT NULL DEFAULT 1`, `widgetShowTranslation INTEGER NOT NULL DEFAULT 1`, `widgetX REAL`, `widgetY REAL`, `widgetWidth REAL`. Commands `get_widget_settings`, `save_widget_settings`.
- Commands for the widget: `get_widget_snapshot`, `get_recording_clock` (`{ state: "recording"|"paused"|"stopped", seconds }`, active time without pauses — same source as attachments), `capture_screenshot` (existing), `hide_recording_widget`, `show_recording_widget`, `show_main_window`. Capability for `recording-widget` limited to events + window drag/resize/position + these commands; CSP unchanged.
- Snapshot ring buffer (Rust, per recording, cleared at start): last 6 final lines `{ sequence_id, text, translation? }`, `live_on`, `translation_on`; updated wherever `transcript-update`, translation updates and live/translation state changes are emitted.
- Widget translation area shows the last 2 lines: translation if present; English original while its translation is pending; Arabic lines as-is; translation off → originals; live off → "Live transcription is off". `dir="auto"`, ~15–16 px, each line clamped to 2 visual lines.
- ✨ in the widget emits `widget-summary-request`; the main window shows itself and runs its existing summary-so-far flow (lines from TranscriptContext, pinned language) and opens the panel.
- Tray: "Show recording widget" / "Hide recording widget" during recordings. Main window recording bar: a small "Show widget" button only while recording and the widget is hidden. Settings → Recording: "Show floating widget while recording".
- Never log transcript text. No work on audio threads. macOS behaviour verified manually; other platforms must still compile.
- Per the user's instruction: no per-task reviewer; one whole-branch review at the end.

## Review Focus

1. Widget never steals focus from Meet when shown/updated. → manual (Task 4) + Rust: show without focus.
2. Widget absent from 📷 full-screen captures and Meet screen sharing. → manual; if it appears in 📷, hide it around the capture (fallback).
3. Main window hidden/closed to tray → widget still updates (reads Rust + events), ✨ brings the main window back. → Task 2/3 tests.
4. Back-to-back recordings → clock resets, snapshot cleared, widget shown again even if hidden last time. → Task 1 tests.
5. Saved position on a disconnected screen → falls back to default. → Task 1 test.

---

### Task 1: Widget window, settings, snapshot and clock (Rust)

**Files:** Create `frontend/src-tauri/src/widget/{mod.rs,window.rs,snapshot.rs,settings.rs,commands.rs}`; migration `frontend/src-tauri/migrations/20261119020000_recording_widget.sql`; modify `lib.rs` (module, commands, lifecycle hooks on recording start/stop events), `tray.rs` (menu item), `tauri.conf.json` (capability for `recording-widget`), the places that emit `transcript-update` / translation updates / live state to feed the snapshot.
- [ ] **Step 1: Failing tests:** `settings_defaults_and_round_trip`; `position_restored_only_on_connected_screen` (pure fn over screen rects); `default_position_top_right_with_margin`; `snapshot_keeps_last_six_and_attaches_translations`; `snapshot_cleared_on_new_recording`; `hidden_flag_resets_on_new_recording`; `clock_reports_paused_and_active_seconds`.
- [ ] **Step 2:** RED. **Step 3:** implement (window creation/AppKit calls behind a small trait so logic is testable; real calls on macOS only). **Step 4:** full suite. **Step 5:** commit `feat(widget): floating widget window, settings and snapshot`.

### Task 2: Route groups and the widget page (UI)

**Files:** Move current pages under `frontend/src/app/(main)/` with the existing layout/providers (URLs unchanged); minimal root `layout.tsx`; `frontend/src/app/(widget)/widget/{layout.tsx,page.tsx}`; `frontend/src/components/RecordingWidget/*`; `frontend/src/lib/widget.ts`.
- [ ] **Step 1: Failing tests:** `shows state and duration from clock`; `last two lines rules (translation / pending english / arabic / translation off / live off)`; `globe toggles area and saves setting`; `camera calls capture_screenshot auto and shows Saved · m:ss`; `sparkle emits widget-summary-request`; `x calls hide_recording_widget`; `time click calls show_main_window`. Also `next build` succeeds and existing routes still render (smoke test of one page import).
- [ ] **Step 2:** RED. **Step 3:** implement (transparent body only in the widget layout; drag region; resize width). **Step 4:** `bun test tests` + `tsc` + `next build`. **Step 5:** commit `feat(widget): widget page and app route groups`.

### Task 3: Main-window integration (UI)

**Files:** `frontend/src/components/RecordingControls.tsx` ("Show widget" button), settings switch in the recording settings next to Google Meet, main-window listener for `widget-summary-request` (show window + open the existing summary panel and run it), listener for `widget-visibility-changed`.
- [ ] **Step 1: Failing tests:** `show widget button only while recording and hidden`; `button calls show_recording_widget`; `settings switch round trip`; `widget-summary-request opens the summary panel and runs summarize`.
- [ ] **Step 2:** RED. **Step 3:** implement. **Step 4:** `bun test tests` + `tsc`. **Step 5:** commit `feat(widget): main window controls for the widget`.

### Task 4: Verification

- [ ] Both suites + `tsc` + `next build`; only the known Rust failure.
- [ ] Build, sign, relaunch. Manual: widget appears at recording start over Meet (normal and native fullscreen), no focus steal while typing in Meet, not visible in 📷 full screen nor in Meet screen share, drag + restore position, ✕ then "Show widget" and tray, 🌐 and last-two-lines behaviour, ✨ opens main window summary, back-to-back recordings.
