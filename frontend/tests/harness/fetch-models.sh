#!/usr/bin/env bash
# Usage: fetch-models.sh [DEST_DIR]
# Ensures the small whisper model used by integration/e2e tests exists in DEST_DIR
# (default: frontend/tests/.cache/models), verified by SHA-256. Idempotent.
# Re-uses a verified copy from the real app models dir if one happens to exist
# (read-only copy; the real dir is never modified).
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
DEST="${1:-$MODELS_DIR}"
mkdir -p "$DEST"
TARGET="$DEST/$WHISPER_MODEL_FILE"

if [ -f "$TARGET" ] && [ "$(sha256_of "$TARGET")" = "$WHISPER_MODEL_SHA256" ]; then
  log "model already present and verified: $TARGET"; exit 0
fi

REAL="$HOME/Library/Application Support/com.meetily.ai/models/$WHISPER_MODEL_FILE"
if [ -f "$REAL" ] && [ "$(sha256_of "$REAL")" = "$WHISPER_MODEL_SHA256" ]; then
  log "copying verified model from existing app install"; cp "$REAL" "$TARGET"; exit 0
fi

log "downloading $WHISPER_MODEL_FILE (~142 MB) ..."
TMP="$TARGET.part"
curl -fL --retry 3 --progress-bar -o "$TMP" "$WHISPER_MODEL_URL"
GOT="$(sha256_of "$TMP")"
if [ "$GOT" != "$WHISPER_MODEL_SHA256" ]; then
  rm -f "$TMP"; echo "checksum mismatch: got $GOT expected $WHISPER_MODEL_SHA256" >&2; exit 1
fi
mv "$TMP" "$TARGET"
log "model ready: $TARGET"
