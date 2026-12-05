#!/usr/bin/env bash
# Usage: e2e.sh [--no-build] [scenario ...]      scenarios: silent system mic dual   (default: all)
#        e2e.sh --smoke                          = system mic
# Launches the REAL debug app (built with --features e2e-harness) in a sandbox HOME,
# injects audio, lets the in-app control hook record + stop + persist, then verifies the
# transcript in the app's SQLite DB (WER). Exit: 0 pass | 1 fail | 2 env error | 3 pass but skipped.
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

BUILD=1; SCEN=()
for a in "$@"; do case "$a" in
  --no-build) BUILD=0;; --smoke) SCEN+=(system mic);; *) SCEN+=("$a");; esac; done
[ ${#SCEN[@]} -eq 0 ] && SCEN=(silent system mic dual)

RUN_DIR="${HARNESS_RUN_DIR:-$(new_run_dir e2e)}"; mkdir -p "$RUN_DIR"
THRESH="${E2E_WER_THRESHOLD:-0.20}"
BIN="$REPO_ROOT/target/debug/meetily"
REAL_DB="$HOME/Library/Application Support/com.meetily.ai/meeting_minutes.sqlite"
FFMPEG="$(find_ffmpeg)" || { bad "no working ffmpeg"; exit 2; }
for f in speech_a.wav speech_b.wav silence_10s.wav; do [ -f "$FIXTURES_DIR/$f" ] || { bad "missing fixture $f (run: tests/run.sh preflight --fix)"; exit 2; }; done
[ -f "$MODELS_DIR/$WHISPER_MODEL_FILE" ] || { bad "missing model (run: tests/run.sh preflight --fix)"; exit 2; }

if [ $BUILD -eq 1 ]; then
  log "building app with --features e2e-harness (incremental) -> $RUN_DIR/build.log"
  ( cd "$REPO_ROOT" && cargo build --features e2e-harness --bin meetily ) >"$RUN_DIR/build.log" 2>&1 || { bad "build failed, see $RUN_DIR/build.log"; exit 2; }
fi
[ -x "$BIN" ] || { bad "app binary missing: $BIN"; exit 2; }

fingerprint() { stat -f '%m:%z' "$REAL_DB" 2>/dev/null || echo none; }
dur_ceil() { afinfo "$1" | awk '/estimated duration/ {printf "%d", $3 + 0.999}'; }
bh_index() { "$FFMPEG" -hide_banner -f lavfi -i anullsrc -t 0.1 -f audiotoolbox -list_devices true - 2>&1 | sed -n 's/.*\[\([0-9]*\)\] *BlackHole 2ch,.*/\1/p' | head -1; }

PASS=(); FAIL=(); SKIP=()
APP_PID=""; ISO=""
cleanup() { [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null; [ -n "${PLAY_PID:-}" ] && kill "$PLAY_PID" 2>/dev/null; [ -n "$ISO" ] && [ -z "${KEEP_ISO:-}" ] && rm -rf "$ISO"; }
trap cleanup EXIT

# run_scenario <name> <mic_device|""> <system_device|""> <record_secs> <reference_txt|""> <expect_speaker|""> <max_words|""> <inject...>
# inject: sequence of "<delay_s>:<kind>:<wav>" kind = sys|mic
run_scenario() {
  local name="$1" mic="$2" sysdev="$3" secs="$4" ref="$5" spk="$6" maxw="$7"; shift 7
  local sdir="$RUN_DIR/$name"; mkdir -p "$sdir"
  ISO="$(mktemp -d /tmp/mtly-e2e.XXXXXX)"      # short path: unix-socket limits
  local appdata="$ISO/home/Library/Application Support/com.meetily.ai"
  mkdir -p "$appdata/models" "$ISO/tmp" "$ISO/out"
  ln -s "$MODELS_DIR/$WHISPER_MODEL_FILE" "$appdata/models/$WHISPER_MODEL_FILE"
  local title="E2E-$name"
  python3 -I - "$ISO/out" "$title" "$secs" "$mic" "$sysdev" >"$ISO/plan.json" <<'P'
import json, sys
out, title, secs, mic, sysd = sys.argv[1:6]
print(json.dumps({"out_dir": out, "meeting_name": title, "record_seconds": int(secs),
                  "mic_device": mic or None, "system_device": sysd or None, "whisper_model": "base", "language": "en"}))
P
  cp "$ISO/plan.json" "$sdir/plan.json"
  local fp_before; fp_before="$(fingerprint)"
  log "scenario '$name': launching app (HOME=$ISO/home), record ${secs}s"
  HOME="$ISO/home" TMPDIR="$ISO/tmp" MEETILY_E2E_PLAN="$ISO/plan.json" RUST_LOG="${RUST_LOG:-app_lib=info}" \
    "$BIN" >"$sdir/app.log" 2>&1 &
  APP_PID=$!
  local i; for i in $(seq 1 120); do [ -f "$ISO/out/recording-started" ] && break; kill -0 "$APP_PID" 2>/dev/null || break; sleep 1; done
  if [ ! -f "$ISO/out/recording-started" ]; then
    bad "app never started recording (see $sdir/app.log, $ISO/out/status.json)"; cp "$ISO/out/status.json" "$sdir/" 2>/dev/null
    FAIL+=("$name: recording did not start"); kill "$APP_PID" 2>/dev/null; wait "$APP_PID" 2>/dev/null; APP_PID=""; return
  fi
  # inject audio (relative to the recording-started marker)
  local item; PLAY_PIDS=()
  for item in "$@"; do
    local delay="${item%%:*}" rest="${item#*:}"; local kind="${rest%%:*}" wav="${rest#*:}"
    (
      sleep "$delay"
      if [ "$kind" = "sys" ]; then afplay "$wav"
      else "$FFMPEG" -hide_banner -loglevel error -i "$wav" -ar 48000 -ac 2 -f audiotoolbox -audio_device_index "$BH_IDX" - ; fi
    ) >>"$sdir/playback.log" 2>&1 &
    PLAY_PIDS+=($!)
  done
  # wait for the hook to finish and the app to exit
  local waited=0; while kill -0 "$APP_PID" 2>/dev/null && [ $waited -lt $((secs + 240)) ]; do sleep 1; waited=$((waited+1)); done
  if kill -0 "$APP_PID" 2>/dev/null; then bad "app did not exit in time; killing"; kill "$APP_PID"; fi
  wait "$APP_PID" 2>/dev/null; local app_rc=$?; APP_PID=""
  for p in ${PLAY_PIDS[@]+"${PLAY_PIDS[@]}"}; do kill "$p" 2>/dev/null; done
  # collect artifacts
  cp "$ISO/out/"*.json "$sdir/" 2>/dev/null
  cp "$appdata/meeting_minutes.sqlite" "$sdir/" 2>/dev/null
  find "$ISO/home/Movies" -name transcripts.json -o -name metadata.json 2>/dev/null | while read -r f; do cp "$f" "$sdir/$(basename "$f")"; done
  # verify
  local args=(--db "$appdata/meeting_minutes.sqlite" --title "$title" --threshold "$THRESH")
  [ -n "$ref" ] && args+=(--reference-file "$ref"); [ -n "$spk" ] && args+=(--expect-speaker "$spk"); [ -n "$maxw" ] && args+=(--max-words "$maxw")
  python3 -I "$HARNESS_DIR/e2e-check.py" "${args[@]}" >"$sdir/check.json" 2>"$sdir/check.err"; local rc=$?
  local fp_after; fp_after="$(fingerprint)"
  local verdict
  if [ $app_rc -ne 0 ]; then verdict="app exit code $app_rc ($(python3 -I -c 'import json,sys;print(json.load(open(sys.argv[1])).get("extra",{}).get("error",""))' "$ISO/out/status.json" 2>/dev/null))"
  elif [ $rc -ne 0 ]; then verdict="$(python3 -I -c 'import json,sys;d=json.load(open(sys.argv[1]));print(d.get("failures") or d.get("error"))' "$sdir/check.json" 2>/dev/null)"
  else verdict=""; fi
  if [ "$fp_before" != "$fp_after" ] && ! pgrep -x Meetily >/dev/null 2>&1; then verdict="$verdict ISOLATION BREACH: real DB changed"; fi
  if [ -z "$verdict" ]; then ok "$name: PASS  (wer=$(python3 -I -c 'import json,sys;print(json.load(open(sys.argv[1])).get("wer","n/a"))' "$sdir/check.json") speakers=$(python3 -I -c 'import json,sys;print(json.load(open(sys.argv[1])).get("speakers"))' "$sdir/check.json"))"; PASS+=("$name")
  else bad "$name: $verdict  (artifacts: $sdir)"; FAIL+=("$name: $verdict"); fi
  [ -z "${KEEP_ISO:-}" ] && rm -rf "$ISO"; ISO=""
}

BH_IDX=""
for s in "${SCEN[@]}"; do
  case "$s" in
    silent) # system path only, inaudible playback of digital silence: meeting saved, no hallucinated text
      run_scenario silent "" "@default-output" 12 "" "" 3 "1:sys:$FIXTURES_DIR/silence_10s.wav";;
    system) # system path: afplay -> default output -> CoreAudio tap
      run_scenario system "" "@default-output" $(( $(dur_ceil "$FIXTURES_DIR/speech_b.wav") + 4 )) "$FIXTURES_DIR/speech_b.txt" Them "" "1:sys:$FIXTURES_DIR/speech_b.wav";;
    mic|dual)
      if ! blackhole_present; then
        warn "SKIP '$s': BlackHole 2ch is not installed. Install: brew install --cask blackhole-2ch  (see tests/harness/setup-e2e.sh)"; SKIP+=("$s (BlackHole missing)"); continue; fi
      BH_IDX="$(bh_index)"; [ -z "$BH_IDX" ] && { warn "SKIP '$s': BlackHole present in system_profiler but not visible to CoreAudio yet (reboot / restart coreaudiod)"; SKIP+=("$s (BlackHole not visible)"); continue; }
      if [ "$s" = mic ]; then
        run_scenario mic "BlackHole 2ch (input)" "@default-output" $(( $(dur_ceil "$FIXTURES_DIR/speech_a.wav") + 4 )) "$FIXTURES_DIR/speech_a.txt" You "" "1:mic:$FIXTURES_DIR/speech_a.wav"
      else # both paths, sequential, so each speaker's text is separable
        la=$(dur_ceil "$FIXTURES_DIR/speech_a.wav"); lb=$(dur_ceil "$FIXTURES_DIR/speech_b.wav")
        cat "$FIXTURES_DIR/speech_a.txt" "$FIXTURES_DIR/speech_b.txt" > "$RUN_DIR/dual-ref.txt"
        run_scenario dual "BlackHole 2ch (input)" "@default-output" $(( la + lb + 8 )) "$RUN_DIR/dual-ref.txt" "" "" \
          "1:mic:$FIXTURES_DIR/speech_a.wav" "$((la + 4)):sys:$FIXTURES_DIR/speech_b.wav"
      fi;;
    *) bad "unknown scenario '$s'"; exit 2;;
  esac
done

echo
log "E2E summary: pass=${#PASS[@]} fail=${#FAIL[@]} skip=${#SKIP[@]}   (artifacts: $RUN_DIR)"
for x in ${PASS[@]+"${PASS[@]}"}; do ok "$x"; done; for x in ${SKIP[@]+"${SKIP[@]}"}; do warn "SKIPPED $x"; done; for x in ${FAIL[@]+"${FAIL[@]}"}; do bad "$x"; done
{ echo "pass: ${PASS[*]:-}"; echo "skip: ${SKIP[*]:-}"; echo "fail: ${FAIL[*]:-}"; } > "$RUN_DIR/e2e-summary.txt"
[ ${#FAIL[@]} -gt 0 ] && exit 1
[ ${#SKIP[@]} -gt 0 ] && exit 3
exit 0
