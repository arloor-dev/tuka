#!/usr/bin/env bash
# 本机编译 Web 产物后打 runtime 镜像 docker.io/arloor/app:tuka-web，再更新远端 Compose。
# 不要在生产机上跑 npm ci / npm run build。
set -euo pipefail
cd "$(dirname "$0")"

IMAGE=${IMAGE:-docker.io/arloor/app:tuka-web}
BUILDER=${BUILDER:-cache-builder}
REMOTE=${REMOTE:-root@ttl.arloor.com}
COMPOSE_FILE=${COMPOSE_FILE:-/opt/stock-stack/compose.yaml}
COMPOSE_SERVICE=${COMPOSE_SERVICE:-web}
STAGE_DIR=${STAGE_DIR:-"$HOME/build/tuka-web-image"}
REMOTE_STAGE=${REMOTE_STAGE:-/tmp/tuka-web-image}

echo "[deploy] installing JS deps and building on this machine"
npm ci
npm run build

echo "[deploy] installing linux/amd64/musl production node_modules"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR"
cp package.json package-lock.json Dockerfile "$STAGE_DIR/"
cp -a build "$STAGE_DIR/build"
npm ci --omit=dev --os=linux --cpu=x64 --libc=musl --prefix "$STAGE_DIR"
find "$STAGE_DIR" -name '._*' -delete

if command -v docker >/dev/null 2>&1; then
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

  docker buildx build "$STAGE_DIR" \
    --builder "$BUILDER" \
    --file "$STAGE_DIR/Dockerfile" \
    --platform linux/amd64 \
    --tag "$IMAGE" \
    --network host \
    --build-arg "HTTP_PROXY=${HTTP_PROXY:-}" \
    --build-arg "HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}" \
    --build-arg "NO_PROXY=${NO_PROXY:-localhost}" \
    --load

  docker save "$IMAGE" | ssh "$REMOTE" "docker load"
else
  echo "[deploy] no local docker; copying prebuilt artifacts to $REMOTE"
  ssh "$REMOTE" "rm -rf '$REMOTE_STAGE' && mkdir -p '$REMOTE_STAGE'"
  COPYFILE_DISABLE=1 tar -C "$STAGE_DIR" --exclude='._*' -cf - . \
    | ssh "$REMOTE" "tar -C '$REMOTE_STAGE' --warning=no-unknown-keyword -xf - && find '$REMOTE_STAGE' -name '._*' -delete"
  ssh "$REMOTE" "docker build --network host --tag '$IMAGE' '$REMOTE_STAGE' && rm -rf '$REMOTE_STAGE'"
fi

ssh "$REMOTE" "docker compose -f '$COMPOSE_FILE' up -d --force-recreate --no-deps '$COMPOSE_SERVICE'"
