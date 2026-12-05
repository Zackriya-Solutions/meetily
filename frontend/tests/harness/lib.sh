# Shared helpers for the Meetily test harness. Source this file; do not execute.
# shellcheck shell=bash

HARNESS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TESTS_DIR="$(cd "$HARNESS_DIR/.." && pwd)"
FRONTEND_DIR="$(cd "$TESTS_DIR/.." && pwd)"
REPO_ROOT="$(cd "$FRONTEND_DIR/.." && pwd)"
CACHE_DIR="${MEETILY_TEST_CACHE:-$TESTS_DIR/.cache}"
MODELS_DIR="$CACHE_DIR/models"
FIXTURES_DIR="$CACHE_DIR/fixtures"
ARTIFACTS_ROOT="${MEETILY_TEST_ARTIFACTS:-$TESTS_DIR/.artifacts}"

# Small multilingual whisper model that is part of the app's own catalog ("base").
WHISPER_MODEL_NAME="base"
WHISPER_MODEL_FILE="ggml-base.bin"
WHISPER_MODEL_SHA256="60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"
WHISPER_MODEL_URL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/$WHISPER_MODEL_FILE"

if [ -t 1 ]; then C_R=$'\033[31m'; C_G=$'\033[32m'; C_Y=$'\033[33m'; C_B=$'\033[1m'; C_0=$'\033[0m'; else C_R=; C_G=; C_Y=; C_B=; C_0=; fi
log()  { printf '%s[harness]%s %s\n' "$C_B" "$C_0" "$*"; }
ok()   { printf '  %sOK%s    %s\n' "$C_G" "$C_0" "$*"; }
warn() { printf '  %sWARN%s  %s\n' "$C_Y" "$C_0" "$*"; }
bad()  { printf '  %sFAIL%s  %s\n' "$C_R" "$C_0" "$*"; }

# Bundled, known-good ffmpeg (the Homebrew one is frequently broken by missing dylibs).
find_ffmpeg() {
  local c
  for c in "$FRONTEND_DIR/src-tauri/binaries/ffmpeg-aarch64-apple-darwin" \
           "$FRONTEND_DIR/src-tauri/binaries/ffmpeg-x86_64-apple-darwin" \
           "$(command -v ffmpeg 2>/dev/null)"; do
    if [ -n "$c" ] && [ -x "$c" ] && ( "$c" -version >/dev/null 2>&1 ) 2>/dev/null; then echo "$c"; return 0; fi
  done
  return 1
}

sha256_of() { shasum -a 256 "$1" | awk '{print $1}'; }

# Name of the BlackHole 2ch device as seen by CoreAudio, or empty.
blackhole_present() { system_profiler SPAudioDataType 2>/dev/null | grep -q "BlackHole 2ch"; }

new_run_dir() { # new_run_dir <tier> -> prints dir
  local d="$ARTIFACTS_ROOT/$(date +%Y%m%d-%H%M%S)-$1"
  mkdir -p "$d" && echo "$d"
}
