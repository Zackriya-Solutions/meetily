#!/usr/bin/env bash
# Usage: gen-fixtures.sh [DEST_DIR]
# Deterministically generates speech fixtures with macOS `say` (fixed voice + rate)
# and converts them to 16 kHz mono 16-bit WAV with `afconvert` (ffmpeg fallback).
# Output (default frontend/tests/.cache/fixtures, gitignored):
#   speech_a.wav / speech_a.txt   ~10 s, "microphone" script
#   speech_b.wav / speech_b.txt   ~10 s, "system audio" script
#   silence_10s.wav               10 s digital silence
# Regenerated only when missing (pass FORCE=1 to rebuild).
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
DEST="${1:-$FIXTURES_DIR}"
VOICE="${FIXTURE_VOICE:-Samantha}"
RATE="${FIXTURE_RATE:-165}"
mkdir -p "$DEST"

TEXT_A="Good morning everyone. Please review the budget proposal and send your comments to the finance team by Friday afternoon. The planning meeting will start on Tuesday at the main office."
TEXT_B="We have decided to move the product launch to the second week of November because the testing team needs additional time to fix the remaining defects."

command -v say >/dev/null || { echo "macOS 'say' not found" >&2; exit 2; }
say -v "$VOICE" -r "$RATE" "" >/dev/null 2>&1 || { echo "voice '$VOICE' unavailable; set FIXTURE_VOICE (see: say -v '?')" >&2; exit 2; }

make_speech() { # name text
  local name="$1" text="$2" out="$DEST/$1.wav"
  if [ -f "$out" ] && [ -z "${FORCE:-}" ]; then return 0; fi
  local tmp; tmp="$(mktemp -d)"
  printf '%s\n' "$text" > "$DEST/$name.txt"
  say -v "$VOICE" -r "$RATE" -o "$tmp/$name.aiff" "$text"
  if command -v afconvert >/dev/null; then
    afconvert -f WAVE -d LEI16@16000 -c 1 "$tmp/$name.aiff" "$out"
  else
    "$(find_ffmpeg)" -hide_banner -loglevel error -y -i "$tmp/$name.aiff" -ar 16000 -ac 1 -c:a pcm_s16le "$out"
  fi
  rm -rf "$tmp"
  log "generated $out"
}
make_speech speech_a "$TEXT_A"
make_speech speech_b "$TEXT_B"

if [ ! -f "$DEST/silence_10s.wav" ] || [ -n "${FORCE:-}" ]; then
  FF="$(find_ffmpeg)" || { echo "no working ffmpeg found (bundled one missing?)" >&2; exit 2; }
  "$FF" -hide_banner -loglevel error -y -f lavfi -i anullsrc=r=16000:cl=mono -t 10 -c:a pcm_s16le "$DEST/silence_10s.wav"
  log "generated $DEST/silence_10s.wav"
fi
ls -la "$DEST"
