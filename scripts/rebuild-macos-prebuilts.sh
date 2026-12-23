#!/usr/bin/env bash
# Maintainer-only. Never run during cargo build or app packaging.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
export LC_ALL=C MACOSX_DEPLOYMENT_TARGET=14.0
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
out="$work/prebuilt"
mkdir -p "$out/arm64" "$out/x86_64"

case "${1:-}" in
  permissions)
    cd "$root/desktop/macos/permissions"
    inputs=(Package.swift Package.resolved Sources/Bridge.swift)
    sdk="$(xcrun --sdk macosx --show-sdk-path)"
    # Standalone CLT 27 lacks SwiftUIMacros. This fallback is only for regeneration.
    if [[ "$sdk" == */CommandLineTools/* && -d "${sdk%/*}/MacOSX26.sdk" ]]; then
      sdk="${sdk%/*}/MacOSX26.sdk"
    fi
    for arch in arm64 x86_64; do
      scratch="$work/swift-$arch"
      args=(--scratch-path "$scratch" --sdk "$sdk" --force-resolved-versions
            --triple "$arch-apple-macosx14.0" -c release -debug-info-format none)
      swift build "${args[@]}" --product TukaPermissions
      bin="$(swift build "${args[@]}" --show-bin-path)"
      lib="$out/$arch/libTukaPermissions.a"
      cp "$bin/libTukaPermissions.a" "$lib"
      xcrun lipo -verify_arch "$arch" "$lib"
    done
    cp "$scratch/checkouts/PermissionFlow/LICENSE" "$out/PermissionFlow-LICENSE.txt"
    # Share localization data across architectures, without Xcode build-machine metadata.
    bundle=PermissionFlow_PermissionFlow.bundle
    mkdir -p "$out/$bundle/Contents/Resources"
    cp -R "$scratch/checkouts/PermissionFlow/Sources/PermissionFlow/Resources/"*.lproj \
      "$out/$bundle/Contents/Resources/"
    cat > "$out/$bundle/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>permissionflow.PermissionFlow.resources</string>
  <key>CFBundlePackageType</key><string>BNDL</string>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
</dict></plist>
PLIST
    ;;
  credentials)
    cd "$root/desktop/macos/credentials"
    inputs=(service.m protocol.h Info.plist)
    for arch in arm64 x86_64; do
      exe="$out/$arch/tuka-credentials"
      xcrun clang -arch "$arch" -mmacosx-version-min=14.0 -Os -fobjc-arc \
        -framework Security -framework Foundation service.m -o "$exe"
      # Strip the linker's ad-hoc signature. Only the packager signs the XPC.
      if codesign -d "$exe" 2>/dev/null; then codesign --remove-signature "$exe"; fi
      xcrun lipo -verify_arch "$arch" "$exe"
      chmod 644 "$exe"
    done
    ;;
  *) echo "Usage: bash scripts/rebuild-macos-prebuilts.sh permissions|credentials" >&2; exit 2 ;;
esac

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
