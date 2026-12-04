#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"

echo "[1/2] Running Swift unit tests..."
(cd "$ROOT_DIR/macos" && swift test)

echo "[2/2] Building release binary (mac-ctl)..."
(cd "$ROOT_DIR/macos" && swift build -c release)

mkdir -p "$ROOT_DIR/bin"
rm -f "$ROOT_DIR/bin/mac-ctl"
cp "$ROOT_DIR/macos/.build/release/mac-ctl" "$ROOT_DIR/bin/mac-ctl"
chmod +x "$ROOT_DIR/bin/mac-ctl"

echo "Done! Binary ready at: $ROOT_DIR/bin/mac-ctl"
echo "Run \"$ROOT_DIR/bin/mac-ctl\" doctor to verify macOS permissions."
