#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

echo "[1/2] Building Go ADK v2 sidecar daemon (tukad)..."
(cd "$ROOT_DIR/daemon" && go build -o "$ROOT_DIR/daemon/tukad" ./cmd/tukad)

echo "[2/2] Launching Tuka Desktop (Rust + GPUI)..."
export TUKA_DAEMON_BIN="$ROOT_DIR/daemon/tukad"
export TUKA_BUILTIN_SKILLS_DIR="$ROOT_DIR/builtin-skills"
cd "$ROOT_DIR/desktop"
exec cargo run --bin tuka "$@"
