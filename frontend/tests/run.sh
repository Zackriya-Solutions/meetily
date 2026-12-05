#!/usr/bin/env bash
# Meetily test harness entry point.   Run from anywhere:  frontend/tests/run.sh <command>
#
#   preflight [--fix]   check tools/fixtures/model/BlackHole (--fix: generate fixtures, download model)
#   unit                cargo test (lib+bins, whole workspace) + bun test
#   integration         Rust integration tests in frontend/src-tauri/tests (fixtures + small model)
#   e2e [scenarios]     real app + injected audio; scenarios: silent system mic dual
#   smoke               unit + integration + e2e(system, mic)
#   all                 unit + integration + e2e (all scenarios)
# Options: --skip-known (unit: skip tests listed in tests/known-failures.txt; implied by smoke/all)
# Exit codes: 0 pass | 1 test failure | 2 environment/usage error | 3 passed but something was skipped
# Artifacts: frontend/tests/.artifacts/<timestamp>-<tier>/   (gitignored)
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/harness/lib.sh"
H="$HARNESS_DIR"
CMD="${1:-}"; shift || true
SKIP_KNOWN=0; PASS_ARGS=()
for a in "$@"; do case "$a" in --skip-known) SKIP_KNOWN=1;; *) PASS_ARGS+=("$a");; esac; done

usage() { sed -n "2,12p" "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

# The Homebrew ffmpeg on many machines is broken (missing dylib); product code finds ffmpeg via PATH
# in test binaries, so put the known-good bundled one first. Also keeps tests hermetic.
shim_ffmpeg() {
  local ff; ff="$(find_ffmpeg)" || return 0
  mkdir -p "$CACHE_DIR/bin" && ln -sf "$ff" "$CACHE_DIR/bin/ffmpeg" && export PATH="$CACHE_DIR/bin:$PATH"
}
shim_ffmpeg

ensure_data() { # fixtures + model for tiers I/E
  "$H/gen-fixtures.sh" >/dev/null || return 2
  "$H/fetch-models.sh" >/dev/null || return 2
}

do_unit() {
  local d; d="$(new_run_dir unit)"; local rc=0
  local skip_args=()
  if [ $SKIP_KNOWN -eq 1 ] && [ -f "$TESTS_DIR/known-failures.txt" ]; then
    while IFS= read -r l; do l="${l%%#*}"; l="$(echo "$l" | xargs)"; [ -n "$l" ] && skip_args+=(--skip "$l"); done < "$TESTS_DIR/known-failures.txt"
    log "skipping known failures: ${skip_args[*]:-none}"
  fi
  log "unit: cargo test --workspace --lib --bins  -> $d/cargo.log"
  ( cd "$FRONTEND_DIR" && cargo test --workspace --lib --bins --no-fail-fast -- ${skip_args[@]+"${skip_args[@]}"} ) >"$d/cargo.log" 2>&1; local crc=$?
  grep -E "^test result|^test .* FAILED|panicked at" "$d/cargo.log" | sed 's/^/    /'
  [ $crc -eq 0 ] && ok "cargo unit tests" || { bad "cargo unit tests failed (see $d/cargo.log)"; rc=1; }
  log "unit: bun test  -> $d/bun.log"
  ( cd "$FRONTEND_DIR" && bun test ) >"$d/bun.log" 2>&1; local brc=$?
  grep -E "^ *[0-9]+ (pass|fail)|^Ran " "$d/bun.log" | sed 's/^/    /'
  [ $brc -eq 0 ] && ok "bun tests" || { bad "bun tests failed (see $d/bun.log)"; rc=1; }
  return $rc
}

do_integration() {
  ensure_data || { bad "could not prepare fixtures/model (run: tests/run.sh preflight)"; return 2; }
  local d; d="$(new_run_dir integration)"
  log "integration: cargo test -p meetily --test '*'  -> $d/cargo.log"
  ( cd "$FRONTEND_DIR" && MEETILY_TEST_STRICT=1 cargo test -p meetily --test '*' -- --nocapture --test-threads=1 ) >"$d/cargo.log" 2>&1; local rc=$?
  grep -E "^test |WER=|^test result" "$d/cargo.log" | sed 's/^/    /'
  [ $rc -eq 0 ] && ok "integration tests" || bad "integration tests failed (see $d/cargo.log)"
  return $([ $rc -eq 0 ] && echo 0 || echo 1)
}

do_e2e() { ensure_data || { bad "could not prepare fixtures/model"; return 2; }; "$H/e2e.sh" "$@"; }

combine() { # run steps, keep worst of {1 fail, 2 env, 3 skip}
  local worst=0 rc
  for step in "$@"; do
    eval "$step"; rc=$?
    case $rc in 0) ;; 1) worst=1;; 2) [ $worst -ne 1 ] && worst=2;; 3) [ $worst -eq 0 ] && worst=3;; esac
  done
  return $worst
}

case "$CMD" in
  preflight)   "$H/preflight.sh" ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}; exit $?;;
  unit)        do_unit; exit $?;;
  integration) do_integration; exit $?;;
  e2e)         do_e2e ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}; exit $?;;
  smoke)       SKIP_KNOWN=1; combine do_unit do_integration "do_e2e --smoke"; rc=$?; log "smoke exit code: $rc"; exit $rc;;
  all)         SKIP_KNOWN=1; combine do_unit do_integration "do_e2e"; rc=$?; log "overall exit code: $rc"; exit $rc;;
  ""|-h|--help|help) usage; exit 0;;
  *) echo "unknown command: $CMD" >&2; usage; exit 2;;
esac
