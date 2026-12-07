#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="Tuka.app"
DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/$APP_NAME"
TOOLS_DIR="$ROOT_DIR/desktop/target/bundle-tools"
DEFAULT_CERT_NAME="Tuka Local Code Signing"
IDENTITY_PIN="$HOME/Library/Application Support/Tuka/codesign-identity"
AGENT_BROWSER_VERSION="0.45.0"
INSTALL_APP=0
INSTALL_DIR="/Applications"
SKIP_IDENTITY_PIN="${TUKA_SKIP_IDENTITY_PIN:-0}"
CODESIGN_KEYCHAIN="${TUKA_CODESIGN_KEYCHAIN:-}"
HARDENED_RUNTIME="${TUKA_CODESIGN_HARDENED_RUNTIME:-0}"
APP_VERSION=""
APP_BUILD_NUMBER="1"
OUTPUT_DMG=""
OUTPUT_ZIP=""

read_cargo_version() {
  awk -F'"' '
    /^\[package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && /^[[:space:]]*version[[:space:]]*=/ { print $2; exit }
  ' "$ROOT_DIR/desktop/Cargo.toml"
}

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
    --version)
      shift
      if [ "$#" -eq 0 ]; then
        echo "Missing argument for --version" >&2
        exit 1
      fi
      APP_VERSION="$1"
      ;;
    --build-number)
      shift
      if [ "$#" -eq 0 ]; then
        echo "Missing argument for --build-number" >&2
        exit 1
      fi
      APP_BUILD_NUMBER="$1"
      ;;
    --output-dmg)
      shift
      if [ "$#" -eq 0 ]; then
        echo "Missing argument for --output-dmg" >&2
        exit 1
      fi
      OUTPUT_DMG="$1"
      ;;
    --output-zip)
      shift
      if [ "$#" -eq 0 ]; then
        echo "Missing argument for --output-zip" >&2
        exit 1
      fi
      OUTPUT_ZIP="$1"
      ;;
    --no-identity-pin)
      SKIP_IDENTITY_PIN=1
      ;;
    -h|--help)
      echo "Usage: $0 [--install] [--install-dir <dir>] [--version <X.Y.Z>] [--build-number <N>] [--output-dmg <path>] [--output-zip <path>] [--no-identity-pin]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--install] [--install-dir <dir>] [--version <X.Y.Z>] [--build-number <N>] [--output-dmg <path>] [--output-zip <path>] [--no-identity-pin]" >&2
      exit 1
      ;;
  esac
  shift
done

if [ -z "$APP_VERSION" ]; then
  APP_VERSION="$(read_cargo_version)"
fi
if [ -z "$APP_VERSION" ]; then
  APP_VERSION="0.1.0"
fi
APP_VERSION="${APP_VERSION#v}"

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

  if [ "$SKIP_IDENTITY_PIN" -ne 1 ] && [ -f "$IDENTITY_PIN" ]; then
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
if [ -n "$CODESIGN_KEYCHAIN" ]; then
  IDENTITY_LIST="$(security find-identity -p codesigning "$CODESIGN_KEYCHAIN" 2>/dev/null || true)"
else
  IDENTITY_LIST="$(security find-identity -p codesigning 2>/dev/null || true)"
fi
RESOLVED_IDENTITY="$(printf '%s\n' "$IDENTITY_LIST" | awk -v identity="$SIGN_IDENTITY" '$2 == identity || index($0, "\"" identity "\"") {print $2; exit}')"
if [ -z "$RESOLVED_IDENTITY" ]; then
  echo "Error: code signing identity could not be resolved to a certificate hash." >&2
  exit 1
fi
if [ "$SKIP_IDENTITY_PIN" -ne 1 ]; then
  if [ -f "$IDENTITY_PIN" ] && [ "$(cat "$IDENTITY_PIN")" != "$RESOLVED_IDENTITY" ]; then
    echo "Error: signing identity differs from $IDENTITY_PIN; restore the original identity to preserve TCC grants." >&2
    exit 1
  fi
  mkdir -p "$(dirname "$IDENTITY_PIN")"
  printf '%s\n' "$RESOLVED_IDENTITY" > "$IDENTITY_PIN"
  chmod 600 "$IDENTITY_PIN"
fi
SIGN_IDENTITY="$RESOLVED_IDENTITY"
if [ "$HARDENED_RUNTIME" -ne 1 ] && printf '%s\n' "$IDENTITY_LIST" | grep -F "$SIGN_IDENTITY" | grep -q "Developer ID Application:"; then
  HARDENED_RUNTIME=1
fi

ensure_bundled_agent_browser() {
  local dest="$1"
  mkdir -p "$(dirname "$dest")"

  if [ -n "${TUKA_AGENT_BROWSER_BIN:-}" ]; then
    if [ ! -f "$TUKA_AGENT_BROWSER_BIN" ]; then
      echo "Error: TUKA_AGENT_BROWSER_BIN does not exist: $TUKA_AGENT_BROWSER_BIN" >&2
      return 1
    fi
    cp "$TUKA_AGENT_BROWSER_BIN" "$dest"
    chmod 755 "$dest"
    return 0
  fi

  local asset expected_sha
  case "$(uname -m)" in
    arm64)
      asset="agent-browser-darwin-arm64"
      expected_sha="bdd665cddefcc61488e0ffe383d7aee33d47b7a6b5b36dc75ae10d1e827826f7"
      ;;
    x86_64)
      asset="agent-browser-darwin-x64"
      expected_sha="4696167af4c90394c1cd1da78d461f39bd074d3e0d686ac57cf67b29e28b2171"
      ;;
    *)
      echo "Error: unsupported macOS architecture $(uname -m) for bundled agent-browser" >&2
      return 1
      ;;
  esac

  if [ -f "$dest" ]; then
    local existing_sha
    existing_sha="$(shasum -a 256 "$dest" | awk '{print $1}')"
    if [ "$existing_sha" = "$expected_sha" ]; then
      echo "Reusing cached agent-browser v$AGENT_BROWSER_VERSION ($dest)"
      chmod 755 "$dest"
      return 0
    fi
  fi

  local url="https://github.com/vercel-labs/agent-browser/releases/download/v${AGENT_BROWSER_VERSION}/${asset}"
  local tmp="${dest}.download-$$"
  rm -f "$tmp"
  echo "Downloading agent-browser v$AGENT_BROWSER_VERSION ($asset)..."
  if ! curl -fsSL --retry 3 -o "$tmp" "$url"; then
    rm -f "$tmp"
    echo "Error: failed to download $url" >&2
    return 1
  fi
  local actual_sha
  actual_sha="$(shasum -a 256 "$tmp" | awk '{print $1}')"
  if [ "$actual_sha" != "$expected_sha" ]; then
    rm -f "$tmp"
    echo "Error: agent-browser SHA-256 mismatch: expected $expected_sha, got $actual_sha" >&2
    return 1
  fi
  chmod 755 "$tmp"
  mv -f "$tmp" "$dest"
}

ensure_bundled_fonts() {
  local dest_dir="$1"
  mkdir -p "$dest_dir"

  local missing=0
  for f in \
    Inter-Regular.ttf Inter-Medium.ttf Inter-SemiBold.ttf Inter-Bold.ttf \
    HarmonyOS_SansSC_Regular.ttf HarmonyOS_SansSC_Medium.ttf HarmonyOS_SansSC_Bold.ttf \
    JetBrainsMono-Regular.ttf JetBrainsMono-Medium.ttf JetBrainsMono-Bold.ttf; do
    if [ ! -s "$dest_dir/$f" ]; then
      missing=1
      break
    fi
  done
  if [ "$missing" -eq 0 ]; then
    echo "Reusing cached bundled UI fonts ($dest_dir)"
    return 0
  fi

  local tmpdir
  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' RETURN

  fetch_font_zip() {
    local name="$1"
    local url="$2"
    local zip_path="$tmpdir/$name.zip"
    local out_dir="$tmpdir/$name"
    echo "Downloading $name fonts for optional Windows-style comparison..."
    curl -fsSL --retry 3 --connect-timeout 25 -o "$zip_path" "$url"
    unzip -qo "$zip_path" -d "$out_dir"
  }

  copy_first_match() {
    local search_dir="$1"
    local dest_name="$2"
    shift 2
    if [ -s "$dest_dir/$dest_name" ]; then
      return 0
    fi
    for cand in "$@"; do
      local found
      found="$(find "$search_dir" -type f -iname "$cand" | head -n 1 || true)"
      if [ -n "$found" ]; then
        cp "$found" "$dest_dir/$dest_name"
        return 0
      fi
    done
    echo "Warning: font $dest_name not found in $search_dir" >&2
    return 1
  }

  if [ ! -s "$dest_dir/Inter-Regular.ttf" ] || [ ! -s "$dest_dir/Inter-Medium.ttf" ] || [ ! -s "$dest_dir/Inter-SemiBold.ttf" ] || [ ! -s "$dest_dir/Inter-Bold.ttf" ]; then
    fetch_font_zip "inter" "https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip"
    copy_first_match "$tmpdir/inter" "Inter-Regular.ttf" "Inter-Regular.ttf" "Inter_18pt-Regular.ttf"
    copy_first_match "$tmpdir/inter" "Inter-Medium.ttf" "Inter-Medium.ttf" "Inter_18pt-Medium.ttf"
    copy_first_match "$tmpdir/inter" "Inter-SemiBold.ttf" "Inter-SemiBold.ttf" "Inter_18pt-SemiBold.ttf"
    copy_first_match "$tmpdir/inter" "Inter-Bold.ttf" "Inter-Bold.ttf" "Inter_18pt-Bold.ttf"
  fi

  if [ ! -s "$dest_dir/HarmonyOS_SansSC_Regular.ttf" ] || [ ! -s "$dest_dir/HarmonyOS_SansSC_Medium.ttf" ] || [ ! -s "$dest_dir/HarmonyOS_SansSC_Bold.ttf" ]; then
    fetch_font_zip "harmony" "https://developer.huawei.com/images/download/general/HarmonyOS-Sans.zip"
    copy_first_match "$tmpdir/harmony" "HarmonyOS_SansSC_Regular.ttf" "HarmonyOS_SansSC_Regular.ttf" "HarmonyOS_Sans_SC_Regular.ttf"
    copy_first_match "$tmpdir/harmony" "HarmonyOS_SansSC_Medium.ttf" "HarmonyOS_SansSC_Medium.ttf" "HarmonyOS_Sans_SC_Medium.ttf"
    copy_first_match "$tmpdir/harmony" "HarmonyOS_SansSC_Bold.ttf" "HarmonyOS_SansSC_Bold.ttf" "HarmonyOS_Sans_SC_Bold.ttf"
  fi

  if [ ! -s "$dest_dir/JetBrainsMono-Regular.ttf" ] || [ ! -s "$dest_dir/JetBrainsMono-Medium.ttf" ] || [ ! -s "$dest_dir/JetBrainsMono-Bold.ttf" ]; then
    fetch_font_zip "jbmono" "https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip"
    copy_first_match "$tmpdir/jbmono" "JetBrainsMono-Regular.ttf" "JetBrainsMono-Regular.ttf"
    copy_first_match "$tmpdir/jbmono" "JetBrainsMono-Medium.ttf" "JetBrainsMono-Medium.ttf"
    copy_first_match "$tmpdir/jbmono" "JetBrainsMono-Bold.ttf" "JetBrainsMono-Bold.ttf"
  fi
}

echo "[1/6] Building bundled ripgrep (without Homebrew library dependencies)..."
cargo install ripgrep --version 15.1.0 --locked --no-default-features --root "$TOOLS_DIR"

echo "[2/6] Preparing bundled agent-browser v$AGENT_BROWSER_VERSION and optional UI fonts..."
ensure_bundled_agent_browser "$TOOLS_DIR/bin/agent-browser"
ensure_bundled_fonts "$TOOLS_DIR/fonts"

echo "[3/6] Building release tukad (Go ADK v2 daemon)..."
(cd "$ROOT_DIR/daemon" && go build -trimpath -ldflags="-s -w" -o "$ROOT_DIR/daemon/tukad" ./cmd/tukad)

echo "[4/6] Building release mac-ctl (Swift native computer-use controller)..."
(cd "$ROOT_DIR/computer-use/macos" && swift build -c release)

echo "[5/6] Building release tuka (Rust GPUI desktop)..."
(cd "$ROOT_DIR/desktop" && cargo build --release --bin tuka)

echo "[6/6] Assembling $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/desktop/target/release/tuka" "$APP_DIR/Contents/MacOS/tuka"
cp "$ROOT_DIR/daemon/tukad" "$APP_DIR/Contents/MacOS/tukad"
cp "$TOOLS_DIR/bin/rg" "$APP_DIR/Contents/MacOS/rg"
cp "$TOOLS_DIR/bin/agent-browser" "$APP_DIR/Contents/MacOS/agent-browser"
cp "$ROOT_DIR/computer-use/macos/.build/release/mac-ctl" "$APP_DIR/Contents/MacOS/mac-ctl"
cp "$ROOT_DIR/desktop/assets/tuka.icns" "$APP_DIR/Contents/Resources/tuka.icns"
cp -R "$ROOT_DIR/builtin-skills" "$APP_DIR/Contents/Resources/builtin-skills"
if [ -d "$TOOLS_DIR/fonts" ]; then
  mkdir -p "$APP_DIR/Contents/Resources/fonts"
  cp "$TOOLS_DIR/fonts"/*.ttf "$APP_DIR/Contents/Resources/fonts/"
fi
printf 'APPL????' > "$APP_DIR/Contents/PkgInfo"

cat > "$APP_DIR/Contents/Info.plist" <<PLIST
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
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${APP_BUILD_NUMBER}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

CODESIGN_ARGS=(--force --sign "$SIGN_IDENTITY")
if [ -n "$CODESIGN_KEYCHAIN" ]; then
  CODESIGN_ARGS+=(--keychain "$CODESIGN_KEYCHAIN")
fi
if [ "$HARDENED_RUNTIME" -eq 1 ]; then
  CODESIGN_ARGS+=(--options runtime --timestamp)
fi

echo "Signing $APP_DIR (version $APP_VERSION / build $APP_BUILD_NUMBER) with identity: $SIGN_IDENTITY"
for binary in tukad mac-ctl rg agent-browser; do
  codesign "${CODESIGN_ARGS[@]}" --identifier "com.arloor.tuka.$binary" "$APP_DIR/Contents/MacOS/$binary"
done
codesign "${CODESIGN_ARGS[@]}" "$APP_DIR"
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

(cd "$ROOT_DIR/daemon" && PATH="$APP_DIR/Contents/MacOS:$PATH" TUKA_REQUIRE_BUNDLED_AGENT_BROWSER=1 go test -gcflags="all=-N -l" ./internal/browseragent -run '^TestManagerUsesBundledAgentBrowserWithoutPATH$' -count=1)
env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin "$APP_DIR/Contents/MacOS/rg" --version
env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin "$APP_DIR/Contents/MacOS/agent-browser" --version
touch "$APP_DIR"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_DIR" >/dev/null 2>&1 || true

echo "Done! Bundle created at: $APP_DIR"

if [ -n "$OUTPUT_ZIP" ]; then
  mkdir -p "$(dirname "$OUTPUT_ZIP")"
  rm -f "$OUTPUT_ZIP"
  echo "Creating ZIP archive: $OUTPUT_ZIP"
  ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" "$OUTPUT_ZIP"
fi

if [ -n "$OUTPUT_DMG" ]; then
  mkdir -p "$(dirname "$OUTPUT_DMG")"
  rm -f "$OUTPUT_DMG"
  echo "Creating DMG image: $OUTPUT_DMG"
  DMG_STAGE="$(mktemp -d)"
  ditto "$APP_DIR" "$DMG_STAGE/$APP_NAME"
  ln -s /Applications "$DMG_STAGE/Applications"
  hdiutil create \
    -volname "Tuka $APP_VERSION" \
    -srcfolder "$DMG_STAGE" \
    -ov \
    -format UDZO \
    "$OUTPUT_DMG"
  rm -rf "$DMG_STAGE"
  if [ "$HARDENED_RUNTIME" -eq 1 ]; then
    codesign "${CODESIGN_ARGS[@]}" "$OUTPUT_DMG"
  fi
fi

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
