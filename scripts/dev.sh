#!/usr/bin/env bash
set -euo pipefail
if [ "$(uname -s)" = Darwin ]; then export MACOSX_DEPLOYMENT_TARGET=14.0; fi

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

echo "[1/3] Building Rust sidecar daemon (tukad)..."
python3 "$ROOT_DIR/scripts/build-tukad.py" build --debug --output "$ROOT_DIR/desktop/target/debug/tukad"

if [ "$(uname -s)" = Darwin ] && [ -f "$ROOT_DIR/computer-use/macos/Package.swift" ] &&
   [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 14 ]; then
  echo "[2/3] Building native computer-use controller (mac-ctl)..."
  (cd "$ROOT_DIR/computer-use/macos" && swift build -c release)
  export TUKA_COMPUTER_CTL_BIN="$ROOT_DIR/computer-use/macos/.build/release/mac-ctl"
fi

echo "[3/3] Launching Tuka Desktop (Rust + GPUI)..."
export TUKA_DAEMON_BIN="$ROOT_DIR/desktop/target/debug/tukad"
export TUKA_BUILTIN_SKILLS_DIR="$ROOT_DIR/builtin-skills"
cd "$ROOT_DIR/desktop"
exec cargo run --locked --bin tuka "$@"
