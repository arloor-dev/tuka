#!/usr/bin/env bash
# Isolated signed CLI fixture, no desktop UI or production instance data.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
identity="${TUKA_CODESIGN_IDENTITY:-$(cat "$HOME/Library/Application Support/Tuka/codesign-identity")}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export TUKA_CREDENTIAL_CACHE="$tmp/cache"
export TUKA_DATA_DIR="$tmp/synthetic-instance"
export TUKA_CREDENTIAL_TEST_DB_ID="$(openssl rand -hex 16)"
test_bin="$(cd "$root/desktop" && cargo test --locked --bin tuka --no-run --message-format=json |
  python3 -c 'import sys,json
for line in sys.stdin:
    item=json.loads(line)
    if item.get("executable") and item["target"]["name"]=="tuka": print(item["executable"])')"
id=com.arloor.tuka.credentials
hash() { codesign -dvvv "$1" 2>&1 | awk -F= '/^CDHash=/{print $2}'; }
run() {
  local mode="$1" identifier="$2" app="$tmp/$1.app"
  local contents="$app/Contents" helper="$app/Contents/XPCServices/$id.xpc"
  mkdir -p "$contents/MacOS"
  cp "$test_bin" "$contents/MacOS/tuka"
  cat > "$contents/Info.plist" <<EOF
<plist version="1.0"><dict>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>tuka</string>
  <key>CFBundleIdentifier</key><string>$identifier</string>
  <key>CFBundleName</key><string>Fixture-$mode</string>
</dict></plist>
EOF
  if [[ "$mode" != missing ]]; then
    bash "$root/scripts/build-credential-helper.sh" "$helper" "$identity"
  fi
  if [[ "$mode" == wrong-service ]]; then
    codesign --force --sign "$identity" --identifier "$id.wrong" --timestamp=none "$helper"
  fi
  codesign --force --sign "$identity" --timestamp=none "$app"
  codesign --verify --deep --strict "$app"
  if [[ "$mode" == upgrade ]]; then
    test "$(hash "$app")" != "$(hash "$tmp/create.app")"
    test "$(hash "$helper")" = "$(hash "$tmp/create.app/Contents/XPCServices/$id.xpc")"
  fi
  TUKA_CREDENTIAL_TEST="$mode" "$contents/MacOS/tuka" --ignored --exact \
    target_secrets::os::signed_xpc_round_trip --nocapture | tee "$tmp/result"
  grep -q '1 passed' "$tmp/result"
}
run create com.arloor.tuka
# Simulate the same signing identity on another machine with an empty cache.
export TUKA_CREDENTIAL_CACHE="$tmp/fresh-cache"
run upgrade com.arloor.tuka
run denied com.arloor.tuka.wrong
run wrong-service com.arloor.tuka
run missing com.arloor.tuka
