#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="Tuka.app"
DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/$APP_NAME"

echo "[1/4] Building release tukad (Go ADK v2 daemon)..."
(cd "$ROOT_DIR/daemon" && go build -trimpath -ldflags="-s -w" -o "$ROOT_DIR/daemon/tukad" ./cmd/tukad)

echo "[2/4] Building release mac-ctl (Swift native computer-use controller)..."
(cd "$ROOT_DIR/computer-use/macos" && swift build -c release)

echo "[3/4] Building release tuka (Rust GPUI desktop)..."
(cd "$ROOT_DIR/desktop" && cargo build --release --bin tuka)

echo "[4/4] Assembling $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/desktop/target/release/tuka" "$APP_DIR/Contents/MacOS/tuka"
cp "$ROOT_DIR/daemon/tukad" "$APP_DIR/Contents/MacOS/tukad"
cp "$ROOT_DIR/computer-use/macos/.build/release/mac-ctl" "$APP_DIR/Contents/MacOS/mac-ctl"
cp "$ROOT_DIR/desktop/assets/tuka.icns" "$APP_DIR/Contents/Resources/tuka.icns"
cp -R "$ROOT_DIR/builtin-skills" "$APP_DIR/Contents/Resources/builtin-skills"
printf 'APPL????' > "$APP_DIR/Contents/PkgInfo"

cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleExecutable</key>
  <string>tuka</string>
  <key>CFBundleIdentifier</key>
  <string>com.arloor.tuka</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleIconFile</key>
  <string>tuka.icns</string>
  <key>CFBundleName</key>
  <string>Tuka</string>
  <key>CFBundleDisplayName</key>
  <string>Tuka</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_DIR" >/dev/null 2>&1 || true
fi
touch "$APP_DIR"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_DIR" >/dev/null 2>&1 || true

echo "Done! Bundle created at: $APP_DIR"
