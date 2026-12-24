#!/usr/bin/env bash
# Maintainer-only. Never run during cargo build or app packaging.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
export LC_ALL=C MACOSX_DEPLOYMENT_TARGET=14.0
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
out="$work/prebuilt"
mkdir -p "$out/arm64" "$out/x86_64"

if [[ "$#" -ne 1 || "$1" != credentials ]]; then
  echo "Usage: bash scripts/rebuild-macos-prebuilts.sh credentials" >&2
  exit 2
fi

cd "$root/desktop/macos/credentials"
inputs=(service.m protocol.h Info.plist)
for arch in arm64 x86_64; do
  exe="$out/$arch/tuka-credentials"
  xcrun clang -arch "$arch" -mmacosx-version-min=14.0 -Os -fobjc-arc \
    -framework Security -framework Foundation service.m -o "$exe"
  # Strip the linker's ad-hoc signature. Only the packager signs the XPC.
  if codesign -d "$exe" 2>/dev/null; then codesign --remove-signature "$exe"; fi
  xcrun lipo "$exe" -verify_arch "$arch"
  chmod 644 "$exe"
done

if grep -arqE '/Users/[[:alnum:]_.-]+/|/(private/)?var/folders/|/private/tmp/' "$out"; then
  echo 'Refusing to publish prebuilt files containing local paths.' >&2
  exit 1
fi
mkdir -p prebuilt
rsync -a --checksum "$out/" prebuilt/
{
  shasum -a 256 "${inputs[@]}"
  (cd "$work" && find prebuilt -type f) | sort | while IFS= read -r file; do
    shasum -a 256 "$file"
  done
} > SHA256SUMS
