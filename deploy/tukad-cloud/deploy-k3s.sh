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
BUILD_DIR="${REPO_ROOT}"

# Avoid building directly from /mnt/* on WSL.
if [[ "${REPO_ROOT}" == /mnt/* ]]; then
  BUILD_DIR="${HOME}/build/tuka"
  rm -rf "${BUILD_DIR}" && mkdir -p "${BUILD_DIR}"
  tar -C "${REPO_ROOT}" \
    --exclude="daemon/tukad.exe" \
    --exclude="daemon/tukad" \
    -cf - daemon builtin-skills | tar -C "${BUILD_DIR}" -xf -
fi

cd "${BUILD_DIR}"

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
