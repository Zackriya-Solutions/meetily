# Test Harness

One entry point runs all three tiers on a macOS Apple-silicon laptop. Nothing here touches your real
`~/Library/Application Support/com.meetily.ai` data.

```
frontend/tests/run.sh preflight [--fix] | unit | integration | e2e [scenarios] | smoke | all
```

npm aliases (from `frontend/`): `pnpm test:preflight|unit|integration|e2e|smoke|all`.

**Exit codes:** `0` pass, `1` test failure, `2` environment/usage error, `3` passed but something was skipped
(e.g. BlackHole missing). **Artifacts** (gitignored): `frontend/tests/.artifacts/<timestamp>-<tier>/`
(cargo/bun logs, per-scenario `app.log`, `plan.json`, `result.json`, DB copy, `transcripts.json`, `check.json`).
**Cache** (gitignored): `frontend/tests/.cache/{fixtures,models,bin}`.

## Setup

```bash
frontend/tests/run.sh preflight --fix   # generates speech fixtures, downloads + sha256-verifies ggml-base.bin (~142 MB, once)
frontend/tests/harness/setup-e2e.sh     # prints how to install BlackHole 2ch (add --install to run brew; needs your admin password)
```

Preflight reports READY / PARTIAL / BLOCKED per tier and exactly what is missing.

## Tiers

| Tier | Command | What runs | Needs |
|---|---|---|---|
| U | `run.sh unit` | `cargo test --workspace --lib --bins --no-fail-fast` + `bun test` | cargo, bun |
| I | `run.sh integration` | `frontend/src-tauri/tests/*.rs` (strict: missing fixtures/model = failure) | fixtures, model |
| E | `run.sh e2e` | real debug app, injected audio, DB check | fixtures, model, (BlackHole for mic scenarios) |

`smoke` = U + I + E(`system`, `mic`). `smoke`/`all` imply `--skip-known` for unit tests listed in
`frontend/tests/known-failures.txt` (reported, not hidden; plain `unit` runs them and fails).

### Tier I details
Helpers in `src-tauri/tests/common/mod.rs`: WAV loader, fixture lookup (skip, or fail under `MEETILY_TEST_STRICT=1`),
`TempAppData`, `load_whisper()` (small model from the cache, never the user's app dir), `transcribe()`, `wer()`/`assert_wer()`.
Smoke: `integration_speech.rs` (speech -> VAD -> Whisper, WER <= 0.20; silence -> no segments). Fixtures are generated
by `harness/gen-fixtures.sh` (`say -v Samantha -r 165` + `afconvert`, 16 kHz mono; output is byte-deterministic on a given macOS).
Scripts: `speech_a.txt` ("mic"), `speech_b.txt` ("system"). Override the model/fixture dirs with `MEETILY_TEST_MODELS` / `MEETILY_TEST_FIXTURES`.

### Tier E architecture
**Driving/observing choice: an in-process control hook, not UI automation.** Tauri has no WKWebView WebDriver on
macOS; AppleScript/accessibility on a WKWebView is brittle, and CDP is unavailable for WKWebView. The recording pipeline,
transcription and DB live in the Rust core, so the hook (`src-tauri/src/e2e_harness.rs`) drives exactly the internal
functions the frontend invokes (`start_recording_with_devices_and_meeting`, `stop_recording`, then persists the transcript
the way `api_save_transcript` does). It is compiled only with `--features e2e-harness` and is inert unless
`MEETILY_E2E_PLAN=<plan.json>` is set; release builds are unaffected. Observation is read-only: `status.json`/`result.json`
written by the hook, the app log, and the app's SQLite DB (`meetings`, `transcripts` incl. `speaker`). The frontend UI is
**not** exercised (webview stays blank because no dev server runs); UI tests remain a gap (see STRATEGY).

**Isolation:** each scenario launches the binary with `HOME` and `TMPDIR` pointed at a fresh `/tmp/mtly-e2e.XXXX` dir, so the
Tauri app-data dir, recordings (`~/Movies/meetily-recordings`), preferences, DB and single-instance socket are all in the sandbox.
The cached model is symlinked in. The harness fingerprints the real DB before/after and flags a breach. (macOS TCC
permissions are per-binary and unaffected by `HOME`.)

**Audio injection:**
- *System path* (works today): `afplay speech_b.wav` -> default output (speakers) -> the app's CoreAudio tap on the default
  output device. Audible; needs non-zero volume. No BlackHole required. Expected speaker label: `Them`.
- *Mic path* (needs BlackHole 2ch): the app uses `BlackHole 2ch (input)` as its microphone; the harness plays the WAV into
  BlackHole's output with the bundled ffmpeg (`-f audiotoolbox -audio_device_index N`), so **no default-device switching, no
  aggregate/multi-output device and no SwitchAudioSource** is needed, and mic audio never reaches the speakers/system tap.
  Expected speaker label: `You`.
- Scenarios: `silent` (system path, playing digital silence: meeting persists, <=3 words), `system`, `mic`, `dual`
  (mic then system speech, sequential so text is separable; checks combined WER).

### Permissions (granted to the app that launches the tests: Terminal, iTerm, VS Code...)
Microphone; and System Settings > Privacy & Security > *Screen & System Audio Recording* (audio capture; without it the
tap yields silence). The first run may prompt; approve and re-run.

## Adding a test
- **Unit:** inline `#[cfg(test)]` in the module (`cargo test <name>`), or `frontend/tests/lib/<name>.test.ts` (bun).
- **Integration:** new `frontend/src-tauri/tests/<name>.rs` starting with `mod common; use common::*;`; load fixtures via
  `load_fixture_16k("x.wav")`, add new scripts/fixtures to `gen-fixtures.sh`. Use `Some(..) = ... else { return }` for skippable inputs.
- **E2E:** add a `case` branch in `harness/e2e.sh` calling `run_scenario <name> <mic> <system> <secs> <ref.txt> <speaker> <maxwords> "<delay>:<sys|mic>:<wav>"...`.
  Extend `e2e_harness.rs`/`e2e-check.py` only if a new assertion needs new data.

## Troubleshooting
- `cargo test` incremental_saver "Broken pipe": Homebrew `ffmpeg` is broken (missing libx265). `run.sh` shims the bundled
  ffmpeg onto PATH; fix the system one with `brew reinstall ffmpeg`.
- Mic scenarios SKIP: BlackHole not installed or not yet visible to CoreAudio (reboot or `sudo killall coreaudiod`).
- `system` scenario fails with empty transcript: audio-capture permission not granted to the launching app, volume muted, or a real Meetily instance is running.
- App never reports `recording-started`: see `<scenario>/app.log` and `status.json` (model missing, device name wrong; names use the `"<name> (input|output)"` format).
- Keep the sandbox for inspection: `KEEP_ISO=1 tests/run.sh e2e system`.
- E2E builds `cargo build --features e2e-harness` into the normal `target/debug`; the next non-feature dev build relinks once.
