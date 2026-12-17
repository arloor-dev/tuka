#!/usr/bin/env bash
# 交叉编译 tuka-relay 并在本机构建/推送运行时镜像，随后更新远端 Compose 服务。
# 本脚本只在开发机执行编译与 push；生产机只拉取镜像并重启容器，不复制源码也不运行编译器。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

IMAGE=${IMAGE:-quay.io/arloor/app:tuka-relay}
BUILDER=${BUILDER:-cache-builder}
COMPOSE_FILE=${COMPOSE_FILE:-/opt/stock-stack/compose.yaml}
COMPOSE_SERVICE=${COMPOSE_SERVICE:-tuka-relay}
TARGET_ARCH=${TARGET_ARCH:-amd64}
TARGET_GOARCH=${TARGET_GOARCH:-$TARGET_ARCH}
STAGE_DIR=""
BUILD_DIR=${BUILD_DIR:-"$HOME/build/tuka-relay"}
PUSH=${PUSH:-1}
SKIP_REMOTE=${SKIP_REMOTE:-0}
if [[ "$SKIP_REMOTE" != "1" ]]; then
  : "${REMOTE:?Set REMOTE to the SSH destination or set SKIP_REMOTE=1}"
fi

case "$TARGET_GOARCH" in
  amd64) EXPECT_ARCH_REGEX='x86-64|x86_64|AMD64' ;;
  arm64) EXPECT_ARCH_REGEX='aarch64|ARM aarch64|arm64' ;;
  *) EXPECT_ARCH_REGEX='' ;;
esac

echo "[deploy] cross-compiling relay for linux/${TARGET_GOARCH} on this machine"
mkdir -p "$BUILD_DIR"
CGO_ENABLED=0 GOOS=linux GOARCH="$TARGET_GOARCH" \
  go build -trimpath -ldflags="-s -w" -o "$BUILD_DIR/tuka-relay" ./cmd/tuka-relay
chmod 0755 "$BUILD_DIR/tuka-relay"

if [[ -n "$EXPECT_ARCH_REGEX" ]] && command -v file >/dev/null 2>&1; then
  ARCH_INFO=$(file "$BUILD_DIR/tuka-relay")
  echo "[deploy] binary: $ARCH_INFO"
  if ! printf '%s' "$ARCH_INFO" | grep -Eq 'ELF.*('"$EXPECT_ARCH_REGEX"')'; then
    echo "[deploy] unexpected ELF architecture for linux/${TARGET_GOARCH}: $ARCH_INFO" >&2
    exit 1
  fi
fi

echo "[deploy] staging runtime-only image context"
STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/tuka-relay-image.XXXXXX")"
trap 'rm -rf "$STAGE_DIR"' EXIT
mkdir -p "$STAGE_DIR/build"
cp Dockerfile "$STAGE_DIR/Dockerfile"
cp "$BUILD_DIR/tuka-relay" "$STAGE_DIR/build/tuka-relay"
chmod 0755 "$STAGE_DIR/build/tuka-relay"
test -x "$STAGE_DIR/build/tuka-relay"

if ! docker buildx inspect "$BUILDER" >/dev/null 2>&1; then
  docker buildx create \
    --name "$BUILDER" \
    --driver docker-container \
    --driver-opt network=host \
    --driver-opt "env.HTTP_PROXY=${HTTP_PROXY:-}" \
    --driver-opt "env.HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}" \
    --driver-opt "\"env.NO_PROXY=${NO_PROXY:-localhost}\"" \
    --buildkitd-flags '--allow-insecure-entitlement=network.host'
fi

BUILD_ARGS=(
  --builder "$BUILDER"
  --file "$STAGE_DIR/Dockerfile"
  --platform "linux/${TARGET_ARCH}"
  --tag "$IMAGE"
  --network host
  --cache-from "type=registry,ref=${IMAGE}-buildcache"
  --cache-to "type=registry,ref=${IMAGE}-buildcache,mode=max"
)
if [[ "$PUSH" == "1" ]]; then
  BUILD_ARGS+=(--push)
fi
docker buildx build "$STAGE_DIR" "${BUILD_ARGS[@]}"

if [[ "$SKIP_REMOTE" != "1" ]]; then
  echo "[deploy] checking relay TLS and Compose prerequisites"
  ssh "$REMOTE" bash -s -- "$COMPOSE_FILE" "$COMPOSE_SERVICE" <<'REMOTE_SCRIPT'
set -euo pipefail
compose=$1
service=$2
dc=(docker compose -f "$compose")
# Read only the public hostname and certificate mount. Never print the full config.
tls_config=$("${dc[@]}" config --no-env-resolution --format json "$service" | python3 -c '
import json, os, stat, sys
service = json.load(sys.stdin)["services"][sys.argv[1]]
for entry in service.get("env_file", []):
    path = entry if isinstance(entry, str) else entry["path"]
    if isinstance(entry, dict) and not entry.get("required", True) and not os.path.exists(path):
        continue
    if not os.path.isfile(path) or stat.S_IMODE(os.stat(path).st_mode) != 0o600:
        sys.exit("Expected relay env_file permissions 0600")
mount, = (v for v in service["volumes"] if v["target"] == "/run/tuka-relay-tls")
if mount["type"] != "bind" or not mount.get("read_only"):
    sys.exit("Expected a read-only relay TLS bind mount")
print(service["environment"]["TUKA_RELAY_TLS_SERVER_NAME"])
print(mount["source"])
' "$service")
server_name=${tls_config%%$'\n'*}
tls_dir=${tls_config#*$'\n'}
cert=$tls_dir/fullchain.cer
key=$tls_dir/key
relay_uid=65532 # relay/Dockerfile
if [[ ! "$server_name" =~ ^[a-zA-Z0-9][a-zA-Z0-9.-]*$ || "$server_name" == relay.example.com ||
      "$tls_dir" != /* || "$tls_dir" == / || "$tls_dir" == *$'\n'* ]] ||
   [[ ! -d "$tls_dir" || -L "$tls_dir" || ! -f "$cert" || -L "$cert" || ! -f "$key" || -L "$key" ]]; then
  echo "[deploy] check Compose and proxy TLS paths in docs/deployment.md" >&2
  exit 1
fi

# Check the host pair before granting access, even if the container can't read it yet.
openssl verify -purpose sslserver -verify_hostname "$server_name" -untrusted "$cert" "$cert"
cert_pub=$(openssl x509 -in "$cert" -noout -pubkey)
key_pub=$(openssl pkey -in "$key" -passin pass: -pubout)
if [[ "$cert_pub" != "$key_pub" ]]; then
  echo "[deploy] proxy certificate and private key do not match" >&2
  exit 1
fi

"${dc[@]}" pull "$service"
# Run the new scratch image with the service's actual mounts and UID, without binding its port.
check_tls=("${dc[@]}" run --rm --no-deps -T "$service" --check-tls)
"${check_tls[@]}" </dev/null || {
  rc=$?
  if [[ $rc != 77 ]]; then
    echo "[deploy] relay preflight failed (exit $rc), leaving ACLs unchanged" >&2
    exit "$rc"
  fi
  security=$(docker info --format '{{json .SecurityOptions}}')
  if [[ $security == *userns* || $security == *rootless* ]]; then
    echo "[deploy] UID mapping enabled, cannot safely grant host UID $relay_uid access" >&2
    exit 1
  fi
  if ! command -v setfacl >/dev/null || ! command -v getfacl >/dev/null; then
    echo "[deploy] install the host acl package to allow relay TLS permission repair" >&2
    exit 1
  fi
  # setfacl recomputes the mask. Do not unmask other users' restricted entries.
  acl=$(LC_ALL=C getfacl -acpn "$tls_dir" "$cert" "$key")
  if grep -v "^user:$relay_uid:" <<<"$acl" | grep '#effective:' >/dev/null; then
    echo "[deploy] existing masked ACL entries need review, refusing to broaden access" >&2
    exit 1
  fi
  echo "[deploy] granting relay UID $relay_uid directory traversal and read access to the TLS pair"
  setfacl -m "u:$relay_uid:--x" "$tls_dir"
  setfacl -m "u:$relay_uid:r--" "$cert" "$key"
  "${check_tls[@]}" </dev/null || {
    echo "[deploy] relay TLS preflight failed after ACL repair, keeping the running service" >&2
    exit 1
  }
}
"${dc[@]}" up -d "$service"
curl -fsS --noproxy '*' --resolve "$server_name:4580:127.0.0.1" \
  --retry 8 --retry-delay 1 --retry-all-errors --max-time 5 "https://$server_name:4580/_relay/healthz"
REMOTE_SCRIPT
fi
