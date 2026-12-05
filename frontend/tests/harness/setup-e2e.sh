#!/usr/bin/env bash
# Prepares the machine for the mic-path E2E scenarios (BlackHole 2ch virtual loopback).
# This script NEVER runs sudo itself. `brew install --cask blackhole-2ch` installs a
# CoreAudio driver via a .pkg and will ask for your admin password interactively;
# a logout/reboot (or `sudo killall coreaudiod`) may be required before it shows up.
#   setup-e2e.sh            -> only prints what is missing / what to run
#   setup-e2e.sh --install  -> runs the brew command for you (interactive password prompt)
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
if blackhole_present; then log "BlackHole 2ch already installed."; else
  log "BlackHole 2ch is NOT installed."
  if [ "${1:-}" = "--install" ]; then
    command -v brew >/dev/null || { echo "Homebrew not found: https://brew.sh" >&2; exit 2; }
    brew install --cask blackhole-2ch
    log "Installed. If 'preflight' still says missing: reboot or run 'sudo killall coreaudiod' yourself, then retry."
  else
    echo "  Run:  brew install --cask blackhole-2ch    (or: $0 --install)"
  fi
fi
cat <<'T'

Permissions (granted to the app that LAUNCHES the tests: Terminal, iTerm, VS Code, ...):
  1. Microphone         System Settings > Privacy & Security > Microphone
  2. Audio capture      System Settings > Privacy & Security > Screen & System Audio Recording
     (the app's system-audio path is a CoreAudio tap; without permission it records silence)
First run of each scenario may pop a permission dialog: approve it, then re-run.
T
