#!/bin/bash
# Build Meetily natively on an Intel Mac. Works with the Command Line Tools alone.
# Needs: Rust 1.99.1, CMake, Node.js 20+, pnpm 9.15.9.
set -euo pipefail

cd "$(dirname "$0")"

if [ "$(uname -s)" != "Darwin" ] || [ "$(uname -m)" != "x86_64" ]; then
  echo "This script is for Intel Macs. Use 'pnpm run tauri:build' elsewhere." >&2
  exit 1
fi

for tool in cargo cmake node pnpm; do
  command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 1; }
done

# cidre needs xcodebuild, which only full Xcode provides.
if ! xcodebuild -version >/dev/null 2>&1; then
  echo "Xcode not found: building cidre's helper libraries with the Command Line Tools."
  export PATH="$PWD/scripts/macos-clt:$PATH"
fi

target="x86_64-apple-darwin"
export MACOSX_DEPLOYMENT_TARGET="15.0" # keep in sync with src-tauri/tauri.macos-intel.conf.json

[ -d node_modules ] || pnpm install --frozen-lockfile

cargo build --release --locked -p llama-helper
target_dir="$(cargo metadata --format-version 1 --no-deps | node -p 'JSON.parse(require("fs").readFileSync(0, "utf8")).target_directory')"
mkdir -p src-tauri/binaries
cp "$target_dir/release/llama-helper" "src-tauri/binaries/llama-helper-$target"

pnpm exec tauri build --config src-tauri/tauri.macos-intel.conf.json

echo "Built: $target_dir/release/bundle/macos/meetily.app"
