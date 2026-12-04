#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="Tuka.app"
DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/$APP_NAME"
TOOLS_DIR="$ROOT_DIR/desktop/target/bundle-tools"
DEFAULT_CERT_NAME="Tuka Local Code Signing"
IDENTITY_PIN="$HOME/Library/Application Support/Tuka/codesign-identity"
INSTALL_APP=0
INSTALL_DIR="/Applications"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --install)
      INSTALL_APP=1
      ;;
    --install-dir)
      shift
      if [ "$#" -eq 0 ]; then
        echo "Missing argument for --install-dir" >&2
        exit 1
      fi
      INSTALL_DIR="$1"
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--install] [--install-dir <dir>]" >&2
      exit 1
      ;;
  esac
  shift
done

find_codesign_sha1() {
  local name="$1"
  local keychain="${2:-}"
  local out
  if [ -n "$keychain" ]; then
    out="$(security find-identity -p codesigning "$keychain" 2>/dev/null || true)"
  else
    out="$(security find-identity -p codesigning 2>/dev/null || true)"
  fi
  printf '%s\n' "$out" | awk -v target="\"$name\"" 'index($0, target) > 0 { print $2; exit }'
}

ensure_local_codesign_identity() {
  local login_keychain="$HOME/Library/Keychains/login.keychain-db"
  local existing_sha1
  existing_sha1="$(find_codesign_sha1 "$DEFAULT_CERT_NAME" "$login_keychain")"
  if [ -n "$existing_sha1" ]; then
    printf '%s\n' "$existing_sha1"
    return 0
  fi

  if [ ! -f "$login_keychain" ] || ! command -v openssl >/dev/null 2>&1; then
    return 1
  fi

  echo "Creating persistent local code signing certificate ($DEFAULT_CERT_NAME) in login keychain..." >&2
  local tmpdir
  tmpdir="$(mktemp -d)"
  local cfg="$tmpdir/openssl.cnf"
  local key="$tmpdir/key.pem"
  local crt="$tmpdir/crt.pem"
  local p12="$tmpdir/cert.p12"
  local pw="tuka-local-codesign"

  cat > "$cfg" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no

[dn]
CN = $DEFAULT_CERT_NAME

[ext]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
EOF

  if ! openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$key" -out "$crt" -days 3650 -config "$cfg" >/dev/null 2>&1; then
    rm -rf "$tmpdir"
    return 1
  fi

  # OpenSSL 3.x defaults to PKCS#12 ciphers that macOS security import rejects unless -legacy is passed;
  # fall back without -legacy for LibreSSL.
  if ! openssl pkcs12 -export -legacy -out "$p12" -inkey "$key" -in "$crt" -passout "pass:$pw" >/dev/null 2>&1; then
    if ! openssl pkcs12 -export -out "$p12" -inkey "$key" -in "$crt" -passout "pass:$pw" >/dev/null 2>&1; then
      rm -rf "$tmpdir"
      return 1
    fi
  fi

  if ! security import "$p12" -k "$login_keychain" -P "$pw" \
    -T /usr/bin/codesign -T /usr/bin/security >/dev/null 2>&1; then
    rm -rf "$tmpdir"
    return 1
  fi
  rm -rf "$tmpdir"

  existing_sha1="$(find_codesign_sha1 "$DEFAULT_CERT_NAME" "$login_keychain")"
  if [ -n "$existing_sha1" ]; then
    printf '%s\n' "$existing_sha1"
    return 0
  fi
  return 1
}

resolve_codesign_identity() {
  if [ -n "${TUKA_CODESIGN_IDENTITY:-}" ]; then
    if [ "$TUKA_CODESIGN_IDENTITY" = "-" ]; then
      echo "Error: ad-hoc signing is not supported; set a persistent TUKA_CODESIGN_IDENTITY." >&2
      return 1
    fi
    printf '%s\n' "$TUKA_CODESIGN_IDENTITY"
    return 0
  fi

  if [ -f "$IDENTITY_PIN" ]; then
    local pinned_sha1
    pinned_sha1="$(cat "$IDENTITY_PIN")"
    if ! security find-identity -p codesigning 2>/dev/null | grep -Fq "$pinned_sha1"; then
      echo "Error: pinned signing identity is missing. Restore its certificate and private key; refusing to create a replacement." >&2
      return 1
    fi
    printf '%s\n' "$pinned_sha1"
    return 0
  fi

  local local_sha1
  if local_sha1="$(ensure_local_codesign_identity)"; then
    printf '%s\n' "$local_sha1"
    return 0
  fi

  echo "Error: persistent signing identity unavailable. Restore the existing keychain certificate/private key or set TUKA_CODESIGN_IDENTITY; refusing ad-hoc signing." >&2
  return 1
}

SIGN_IDENTITY="$(resolve_codesign_identity)"
# Pin the resolved certificate hash, not a name which may match a replacement.
RESOLVED_IDENTITY="$(security find-identity -p codesigning 2>/dev/null | awk -v identity="$SIGN_IDENTITY" '$2 == identity || index($0, "\"" identity "\"") {print $2; exit}')"
if [ -z "$RESOLVED_IDENTITY" ]; then
  echo "Error: code signing identity could not be resolved to a certificate hash." >&2
  exit 1
fi
if [ -f "$IDENTITY_PIN" ] && [ "$(cat "$IDENTITY_PIN")" != "$RESOLVED_IDENTITY" ]; then
  echo "Error: signing identity differs from $IDENTITY_PIN; restore the original identity to preserve TCC grants." >&2
  exit 1
fi
mkdir -p "$(dirname "$IDENTITY_PIN")"
printf '%s\n' "$RESOLVED_IDENTITY" > "$IDENTITY_PIN"
chmod 600 "$IDENTITY_PIN"
SIGN_IDENTITY="$RESOLVED_IDENTITY"

echo "[1/5] Building bundled ripgrep (without Homebrew library dependencies)..."
cargo install ripgrep --version 15.1.0 --locked --no-default-features --root "$TOOLS_DIR"

echo "[2/5] Building release tukad (Go ADK v2 daemon)..."
(cd "$ROOT_DIR/daemon" && go build -trimpath -ldflags="-s -w" -o "$ROOT_DIR/daemon/tukad" ./cmd/tukad)

echo "[3/5] Building release mac-ctl (Swift native computer-use controller)..."
(cd "$ROOT_DIR/computer-use/macos" && swift build -c release)

echo "[4/5] Building release tuka (Rust GPUI desktop)..."
(cd "$ROOT_DIR/desktop" && cargo build --release --bin tuka)

echo "[5/5] Assembling $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/desktop/target/release/tuka" "$APP_DIR/Contents/MacOS/tuka"
cp "$ROOT_DIR/daemon/tukad" "$APP_DIR/Contents/MacOS/tukad"
cp "$TOOLS_DIR/bin/rg" "$APP_DIR/Contents/MacOS/rg"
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

echo "Signing $APP_DIR with identity: $SIGN_IDENTITY"
for binary in tukad mac-ctl rg; do
  codesign --force --sign "$SIGN_IDENTITY" --identifier "com.arloor.tuka.$binary" "$APP_DIR/Contents/MacOS/$binary"
done
codesign --force --sign "$SIGN_IDENTITY" "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

# Validate every TCC-relevant executable, including the worker (tukad).
for signed_path in "$APP_DIR" "$APP_DIR/Contents/MacOS/tukad" "$APP_DIR/Contents/MacOS/mac-ctl"; do
  DESIGNATED_REQ="$(codesign -d -r- "$signed_path" 2>&1)"
  if printf '%s\n' "$DESIGNATED_REQ" | grep -q 'cdhash H"'; then
    echo "Error: unstable designated requirement for $signed_path:" >&2
    printf '%s\n' "$DESIGNATED_REQ" >&2
    exit 1
  fi
done

env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin "$APP_DIR/Contents/MacOS/rg" --version
touch "$APP_DIR"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_DIR" >/dev/null 2>&1 || true

echo "Done! Bundle created at: $APP_DIR"

if [ "$INSTALL_APP" -eq 1 ]; then
  TARGET_APP="$INSTALL_DIR/$APP_NAME"
  echo "Installing $APP_DIR -> $TARGET_APP..."
  mkdir -p "$INSTALL_DIR"
  rm -rf "$TARGET_APP"
  ditto "$APP_DIR" "$TARGET_APP"
  codesign --verify --deep --strict "$TARGET_APP"
  touch "$TARGET_APP"
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$TARGET_APP" >/dev/null 2>&1 || true
  echo "Installed: $TARGET_APP"
fi
