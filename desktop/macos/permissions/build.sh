#!/usr/bin/env bash
# Normal Cargo builds consume the verified static library, not a SwiftPM checkout.
set -euo pipefail
cd "$(dirname "$0")"
arch="${CARGO_CFG_TARGET_ARCH/aarch64/arm64}"
if ! shasum -a 256 --strict --check SHA256SUMS >/dev/null; then
  echo 'Stale PermissionFlow inputs or binaries. Run: bash scripts/rebuild-macos-prebuilts.sh permissions' >&2
  exit 1
fi
lib="$PWD/prebuilt/$arch"
xcrun lipo -verify_arch "$arch" "$lib/libTukaPermissions.a"

# Make localizations available to cargo run and the tests as well as Tuka.app.
bundle=PermissionFlow_PermissionFlow.bundle
ditto "prebuilt/$bundle" "$1/$bundle"

sdk="$(xcrun --sdk macosx --show-sdk-path)"
toolchain="$(dirname "$(xcrun --find clang)")/.."
echo "cargo:rustc-link-search=native=$lib"
echo "cargo:rustc-link-search=native=$toolchain/lib/swift/macosx"
echo "cargo:rustc-link-search=native=$sdk/usr/lib/swift"
echo 'cargo:rustc-link-lib=static=TukaPermissions'
echo 'cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift'
