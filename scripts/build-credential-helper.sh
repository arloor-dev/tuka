#!/usr/bin/env bash
# Build separately from Cargo and the app's changing version/build metadata.
set -euo pipefail
src="$(cd "$(dirname "$0")/../desktop/macos/credentials" && pwd)"
dest="${1:?destination .xpc}"
identity="${2:?signing certificate SHA-1}"
[[ "$identity" =~ ^[0-9a-fA-F]{40}$ ]] || exit 2
arch="$(uname -m)"
deployment=14.0
id=com.arloor.tuka.credentials
exe=Contents/MacOS/tuka-credentials
cache="${TUKA_CREDENTIAL_CACHE:-$HOME/Library/Application Support/Tuka/credential-helper}"
inputs="$(cd "$src" && {
  printf '%s\n' "$arch" "$deployment" "$identity" "${TUKA_CODESIGN_HARDENED_RUNTIME:-0}"
  shasum -a 256 service.m protocol.h Info.plist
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
  xcrun clang -arch "$arch" -mmacosx-version-min="$deployment" -Os -fobjc-arc \
    -framework Security -framework Foundation "$src/service.m" -o "$bundle/$exe"
  args=(--force --sign "$identity" --options runtime)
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
  echo "Built new credential helper; existing items may require one authorization each."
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
