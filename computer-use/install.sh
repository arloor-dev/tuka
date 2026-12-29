#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
INSTALL_SKILL=0
SKILL_DIR="$HOME/.agents/skills/win-computer-use"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --install-skill) INSTALL_SKILL=1 ;;
    --skill-dir) shift; SKILL_DIR="${1:?Missing --skill-dir value}" ;;
    *) echo "Usage: $0 [--install-skill] [--skill-dir <path>]" >&2; exit 1 ;;
  esac
  shift
done

echo "[1/4] Running Swift unit tests..."
(cd "$ROOT_DIR/macos" && swift test)

echo "[2/4] Building release binary (mac-ctl)..."
(cd "$ROOT_DIR/macos" && swift build -c release)

mkdir -p "$ROOT_DIR/bin"
rm -f "$ROOT_DIR/bin/mac-ctl"
cp "$ROOT_DIR/macos/.build/release/mac-ctl" "$ROOT_DIR/bin/mac-ctl"
chmod +x "$ROOT_DIR/bin/mac-ctl"

echo "[3/4] Building daemon and CLI/MCP client..."
python3 "$ROOT_DIR/../scripts/build-tukad.py" build --output "$ROOT_DIR/bin/tukad" --licenses "$ROOT_DIR/bin/database-licenses.txt"
echo "[4/4] Verifying daemon and computer-use client..."
python3 "$ROOT_DIR/../scripts/build-tukad.py" verify --output "$ROOT_DIR/bin/tukad"

if [ "$INSTALL_SKILL" -eq 1 ]; then
  mkdir -p "$SKILL_DIR/bin" "$SKILL_DIR/references"
  cp "$ROOT_DIR/bin/database-licenses.txt" "$SKILL_DIR/bin/"
  cp "$ROOT_DIR/SKILL.md" "$SKILL_DIR/SKILL.md"
  cp "$ROOT_DIR/references/native-controller.md" "$SKILL_DIR/references/"
  for binary in mac-ctl tukad; do
    cp "$ROOT_DIR/bin/$binary" "$SKILL_DIR/bin/.$binary.new"
    mv -f "$SKILL_DIR/bin/.$binary.new" "$SKILL_DIR/bin/$binary"
  done
  echo "Skill installed: $SKILL_DIR"
fi
echo "Done! Start updated Tuka or $ROOT_DIR/bin/tukad, then run:"
echo "  $ROOT_DIR/bin/tukad computer-use status"
echo "  $ROOT_DIR/bin/tukad computer-use mcp"
