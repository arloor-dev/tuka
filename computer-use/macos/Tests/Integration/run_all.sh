#!/bin/bash
# Builds current source; runs every suite even when a preceding suite is RED.
set -euo pipefail
cd "$(dirname "$0")"
exec python3 run_all.py "$@"
