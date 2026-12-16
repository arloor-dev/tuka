#!/usr/bin/env bash
# Build and push quay.io/arloor/app:tuka (headless tukad) and restart k3s deployment/tuka-agent.
set -euo pipefail

IMAGE=${IMAGE:-quay.io/arloor/app:tuka}
CACHE_IMAGE=${CACHE_IMAGE:-${IMAGE}-buildcache}
CACHE_MODE=${CACHE_MODE:-inline}
BUILDER=${BUILDER:-cache-builder}
KUBE_CONTEXT=${KUBE_CONTEXT:-default}
KUBE_NAMESPACE=${KUBE_NAMESPACE:-default}
DEPLOYMENT=${DEPLOYMENT:-tuka-agent}
SKIP_ROLLOUT=${SKIP_ROLLOUT:-0}
PULL=${PULL:-0}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# Compile on the developer machine. Keep the build and image context off /mnt in WSL.
mkdir -p "$HOME/build"
STAGE_DIR=$(mktemp -d "$HOME/build/tukad-cloud.XXXXXXXX")
trap 'rm -rf "$STAGE_DIR"' EXIT
mkdir "$STAGE_DIR/daemon"
if [[ -n "${TUKAD_BINARY:-}" ]]; then
  cp "$TUKAD_BINARY" "$STAGE_DIR/daemon/tukad"
else
  DAEMON_DIR="$REPO_ROOT/daemon"
  if [[ "$DAEMON_DIR" == /mnt/* ]]; then
    mkdir "$STAGE_DIR/src"
    tar -C "$DAEMON_DIR" --exclude='./tukad.exe' --exclude='./tukad' -cf - . | tar -C "$STAGE_DIR/src" -xf -
    DAEMON_DIR="$STAGE_DIR/src"
  fi
  (cd "$DAEMON_DIR" && CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build \
    ${TUKA_BUILD_TAGS:+-tags "$TUKA_BUILD_TAGS"} -trimpath -ldflags="-s -w" \
    -o "$STAGE_DIR/daemon/tukad" ./cmd/tukad)
fi
if command -v file >/dev/null && ! file "$STAGE_DIR/daemon/tukad" | grep -Eq 'ELF.*(x86-64|x86_64|AMD64).*statically linked'; then
  echo "Expected a static linux/amd64 tukad binary" >&2
  exit 1
fi
cp "$REPO_ROOT/daemon/Dockerfile" "$REPO_ROOT/daemon/Dockerfile.dockerignore" "$STAGE_DIR/daemon/"
cp -R "$REPO_ROOT/builtin-skills" "$STAGE_DIR/"
cd "$STAGE_DIR"

if ! docker buildx inspect "${BUILDER}" >/dev/null 2>&1; then
  docker buildx create \
    --name "${BUILDER}" \
    --driver docker-container \
    --driver-opt network=host \
    --driver-opt "env.HTTP_PROXY=${HTTP_PROXY:-}" \
    --driver-opt "env.HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}" \
    --driver-opt "\"env.NO_PROXY=${NO_PROXY:-localhost}\"" \
    --buildkitd-flags '--allow-insecure-entitlement=network.host'
fi

BUILD_ARGS=(
  --builder "${BUILDER}"
  --file daemon/Dockerfile
  --platform linux/amd64
  --tag "${IMAGE}"
  --network host
  --build-arg "HTTP_PROXY=${HTTP_PROXY:-}"
  --build-arg "HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}"
  --build-arg "NO_PROXY=${NO_PROXY:-localhost}"
  --push
)

if [[ "${CACHE_MODE}" == "inline" ]]; then
  BUILD_ARGS+=(
    --cache-from "type=registry,ref=${IMAGE}"
    --cache-to "type=inline"
  )
else
  BUILD_ARGS+=(
    --cache-from "type=registry,ref=${CACHE_IMAGE}"
    --cache-to "type=registry,ref=${CACHE_IMAGE},mode=${CACHE_MODE}"
  )
fi

if [[ "${PULL}" == "1" ]]; then
  BUILD_ARGS+=(--pull)
fi

docker buildx build . "${BUILD_ARGS[@]}"

if [[ "${SKIP_ROLLOUT}" != "1" ]]; then
  kubectl --context "${KUBE_CONTEXT}" --namespace "${KUBE_NAMESPACE}" \
    rollout restart "deployment/${DEPLOYMENT}"
  kubectl --context "${KUBE_CONTEXT}" --namespace "${KUBE_NAMESPACE}" \
    rollout status "deployment/${DEPLOYMENT}" --timeout=5m
fi
