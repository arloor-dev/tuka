#!/usr/bin/env bash
# Sign the pinned executable locally. Never recompile it during app packaging.
set -euo pipefail
src="$(cd "$(dirname "$0")/../desktop/macos/credentials" && pwd)"
dest="${1:?destination .xpc}"
identity="${2:?signing certificate SHA-1}"
[[ "$identity" =~ ^[0-9a-fA-F]{40}$ ]] || exit 2
arch="$(uname -m)"
prebuilt="$src/prebuilt/$arch/tuka-credentials"
if ! (cd "$src" && shasum -a 256 --strict --check SHA256SUMS >/dev/null); then
  echo 'Stale XPC helper inputs or binaries. Run: bash scripts/rebuild-macos-prebuilts.sh credentials' >&2
  exit 1
fi
xcrun lipo "$prebuilt" -verify_arch "$arch"
id=com.arloor.tuka.credentials
exe=Contents/MacOS/tuka-credentials
# Pin CodeDirectory page size across macOS versions (macOS 15 defaults to 4096,
# macOS 26 defaults to 16384 on arm64) so every build machine produces the same
# CDHash and macOS Keychain partition_id stays stable across upgrades.
page_size=4096
cache="${TUKA_CREDENTIAL_CACHE:-$HOME/Library/Application Support/Tuka/credential-helper}"
inputs="$(cd "$src" && {
  printf '%s\n' "$arch" "$identity" "${TUKA_CODESIGN_HARDENED_RUNTIME:-0}" "pagesize=$page_size"
  shasum -a 256 "prebuilt/$arch/tuka-credentials" Info.plist
} | shasum -a 256 | awk '{print $1}')"
dir="$cache/$inputs"
requirement="identifier \"$id\" and certificate leaf = H\"$identity\""

cdhash() {
  codesign -dvvv "$1" 2>&1 | awk -F= '/^CDHash=/{print $2}'
}

verify() {
  local bundle="$1" expected="$2"
  codesign --verify --strict -R="$requirement" "$bundle"
  cmp "$src/Info.plist" "$bundle/Contents/Info.plist"
  if [[ ! "$expected" =~ ^[0-9a-fA-F]{40}$ || "$(cdhash "$bundle")" != "$expected" ]]; then
    echo "Credential helper CDHash changed unexpectedly; inspect the signing cache." >&2
    exit 1
  fi
}

if [[ ! -d "$dir" ]]; then
  mkdir -p "$cache"
  tmp="$(mktemp -d "$cache/.build.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT
  bundle="$tmp/$id.xpc"
  mkdir -p "$bundle/Contents/MacOS"
  cp "$src/Info.plist" "$bundle/Contents/"
  install -m 755 "$prebuilt" "$bundle/$exe"
  args=(--force --sign "$identity" --options runtime --pagesize "$page_size")
  if [[ -n "${TUKA_CODESIGN_KEYCHAIN:-}" ]]; then args+=(--keychain "$TUKA_CODESIGN_KEYCHAIN"); fi
  if [[ "${TUKA_CODESIGN_HARDENED_RUNTIME:-0}" == 1 ]]; then
    args+=(--timestamp)
  else
    args+=(--timestamp=none)
  fi
  codesign "${args[@]}" "$bundle"
  cdhash "$bundle" > "$tmp/cdhash"
  verify "$bundle" "$(cat "$tmp/cdhash")"
  mv "$tmp" "$dir"
  echo "Signed prebuilt credential helper."
fi

# Only ship the verified executable, seal and source plist, never arbitrary
# additional files from the cache. Don't re-sign when signing the parent.
expected="$(cat "$dir/cdhash")"
verify "$dir/$id.xpc" "$expected"
mkdir -p "$dest/Contents/MacOS" "$dest/Contents/_CodeSignature"
cp "$dir/$id.xpc/Contents/_CodeSignature/CodeResources" "$dest/Contents/_CodeSignature/"
cp "$src/Info.plist" "$dest/Contents/"
cp "$dir/$id.xpc/$exe" "$dest/$exe"
chmod 755 "$dest/$exe"
verify "$dest" "$expected"
echo "Credential helper CDHash: $expected"
