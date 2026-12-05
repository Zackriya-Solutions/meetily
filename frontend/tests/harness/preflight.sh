#!/usr/bin/env bash
# Usage: preflight.sh [--fix]
# Reports what each tier needs. --fix generates fixtures + downloads the small model
# (never installs system drivers; for BlackHole see setup-e2e.sh).
# Exit: 0 all tiers ready | 3 unit+integration ready, e2e blocked | 2 unit/integration blocked.
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
FIX=0; [ "${1:-}" = "--fix" ] && FIX=1
U_OK=1; I_OK=1; E_OK=1; E_REASON=()

need() { # need <tier-var> <cmd> <hint>
  if command -v "$2" >/dev/null 2>&1; then ok "$2 ($(command -v "$2"))"; else bad "$2 missing -- $3"; eval "$1=0"; fi
}
[ "$(uname -s)" = "Darwin" ] && ok "macOS $(sw_vers -productVersion) $(uname -m)" || { bad "macOS required"; U_OK=0; I_OK=0; E_OK=0; }

log "Tier U (unit)"
need U_OK cargo "install Rust: https://rustup.rs"
need U_OK bun "curl -fsSL https://bun.sh/install | bash"
log "Tier I (integration)"
need I_OK cargo "install Rust"
need I_OK say "macOS builtin"
need I_OK afconvert "macOS builtin"
if FF="$(find_ffmpeg)"; then ok "working ffmpeg: $FF"; else bad "no working ffmpeg (bundled frontend/src-tauri/binaries/ffmpeg-* missing; run a build once)"; I_OK=0; fi
BREW_FF="$(command -v ffmpeg 2>/dev/null || true)"
if [ -n "$BREW_FF" ] && ! ( "$BREW_FF" -version >/dev/null 2>&1 ) 2>/dev/null; then warn "$BREW_FF is broken (missing dylib, e.g. libx265) -- harness ignores it; fix with: brew reinstall ffmpeg"; fi

if [ $FIX -eq 1 ]; then "$HARNESS_DIR/gen-fixtures.sh" >/dev/null && "$HARNESS_DIR/fetch-models.sh"; fi
for f in speech_a.wav speech_a.txt speech_b.wav speech_b.txt silence_10s.wav; do
  [ -f "$FIXTURES_DIR/$f" ] && ok "fixture $f" || { bad "fixture $f missing -- tests/run.sh preflight --fix"; I_OK=0; }
done
if [ -f "$MODELS_DIR/$WHISPER_MODEL_FILE" ]; then
  if [ "$(sha256_of "$MODELS_DIR/$WHISPER_MODEL_FILE")" = "$WHISPER_MODEL_SHA256" ]; then ok "model $WHISPER_MODEL_FILE (sha256 verified)"; else bad "model checksum mismatch -- delete and re-run preflight --fix"; I_OK=0; fi
else bad "model $WHISPER_MODEL_FILE missing -- tests/run.sh preflight --fix"; I_OK=0; fi

log "Tier E (end-to-end, real app + injected audio)"
need E_OK sqlite3 "macOS builtin"
need E_OK python3 "macOS builtin / Xcode CLT"
need E_OK afplay "macOS builtin"
[ $I_OK -eq 0 ] && { E_OK=0; E_REASON+=("fixtures/model missing (see Tier I)"); }
BIN="$REPO_ROOT/target/debug/meetily"
[ -x "$BIN" ] && ok "debug app binary exists ($BIN); e2e re-builds with --features e2e-harness" || warn "debug binary not built yet; e2e will run: cargo build --features e2e-harness (first build is slow)"
VOL="$(osascript -e 'output volume of (get volume settings)' 2>/dev/null || echo ?)"
MUTED="$(osascript -e 'output muted of (get volume settings)' 2>/dev/null || echo ?)"
if [ "$MUTED" = "true" ] || [ "$VOL" = "0" ]; then warn "output volume=$VOL muted=$MUTED -- the system-audio scenario plays through the default output and needs audible volume"; else ok "output volume $VOL (system-audio scenario is audible)"; fi
OUTDEV="$(system_profiler SPAudioDataType 2>/dev/null | awk '/^        [^ ].*:$/ {n=$0} /Default Output Device: Yes/ {gsub(/^ +|:$/,"",n); print n}')"
[ -n "$OUTDEV" ] && ok "default output device: $OUTDEV" || warn "could not determine default output device"
case "$OUTDEV" in *BlackHole*) warn "default output is BlackHole: the system scenario would be silent for you but still captured";; esac
if pgrep -x meetily >/dev/null 2>&1 || pgrep -f "Meetily.app" >/dev/null 2>&1; then warn "a Meetily process is running; close it before e2e (it would also capture the test audio)"; fi
if blackhole_present; then ok "BlackHole 2ch installed (mic-path scenarios enabled)"; else
  warn "BlackHole 2ch NOT installed -> mic-path scenarios (mic, dual) will SKIP. Fix: tests/harness/setup-e2e.sh  (brew install --cask blackhole-2ch; needs your admin password, may need a logout/reboot)"
  E_REASON+=("BlackHole 2ch missing: mic scenarios skipped")
fi
echo "  NOTE  macOS permissions are granted to the host app that launches the tests (Terminal/iTerm/IDE), not to the test script:"
echo "        Microphone, and System Settings > Privacy & Security > Screen & System Audio Recording (audio capture). See docs/testing/HARNESS.md."

echo
log "Summary"
[ $U_OK -eq 1 ] && ok "unit:        READY" || bad "unit:        BLOCKED"
[ $I_OK -eq 1 ] && ok "integration: READY" || bad "integration: BLOCKED"
if [ $E_OK -eq 1 ] && [ ${#E_REASON[@]} -eq 0 ]; then ok "e2e:         READY (all scenarios)";
elif [ $E_OK -eq 1 ]; then warn "e2e:         PARTIAL -- ${E_REASON[*]}"; else bad "e2e:         BLOCKED -- ${E_REASON[*]:-see above}"; fi
if [ $U_OK -eq 0 ] || [ $I_OK -eq 0 ]; then exit 2; fi
[ $E_OK -eq 1 ] && [ ${#E_REASON[@]} -eq 0 ] && exit 0
exit 3
