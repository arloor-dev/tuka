#!/usr/bin/env bash
# 本机编译 Web 产物后打 runtime 镜像 docker.io/arloor/app:tuka-web，再更新远端 Compose。
# 依赖层（tuka-web-deps:<hash>）按 package-lock.json + Dockerfile.deps 哈希缓存；
# 依赖未变时仅压缩上传 ~1.6 MB 的 build/，且不再在旧 tuka-web 上反复叠层导致镜像膨胀。
# 不要在生产机上跑 npm ci / npm run build。
set -euo pipefail
cd "$(dirname "$0")"

IMAGE=${IMAGE:-docker.io/arloor/app:tuka-web}
REMOTE=${REMOTE:-root@ttl.arloor.com}
COMPOSE_FILE=${COMPOSE_FILE:-/opt/stock-stack/compose.yaml}
COMPOSE_SERVICE=${COMPOSE_SERVICE:-web}
STAGE_DIR=${STAGE_DIR:-"$HOME/build/tuka-web-image"}
REMOTE_STAGE=${REMOTE_STAGE:-/tmp/tuka-web-image}

compute_deps_hash() {
  if command -v sha256sum >/dev/null 2>&1; then
    cat package-lock.json Dockerfile.deps | sha256sum | cut -c1-12
  else
    cat package-lock.json Dockerfile.deps | shasum -a 256 | cut -c1-12
  fi
}

stage_prod_deps() {
  local deps_dir="$1"
  echo "[deploy] installing linux/amd64/musl production node_modules"
  rm -rf "$deps_dir"
  mkdir -p "$deps_dir"
  cp package.json package-lock.json Dockerfile.deps "$deps_dir/"
  npm ci --omit=dev --os=linux --cpu=x64 --libc=musl --prefix "$deps_dir"
  find "$deps_dir" -name '._*' -delete
}

stage_app_build() {
  local app_dir="$1"
  rm -rf "$app_dir"
  mkdir -p "$app_dir"
  cp Dockerfile "$app_dir/"
  cp -a build "$app_dir/build"
  find "$app_dir" -name '._*' -delete
}

echo "[deploy] installing JS deps and building on this machine"
npm ci
npm run build

DEPS_HASH="$(compute_deps_hash)"
DEPS_IMAGE="tuka-web-deps:${DEPS_HASH}"
DEPS_STAGE="${STAGE_DIR}/deps"
APP_STAGE="${STAGE_DIR}/app"

stage_app_build "$APP_STAGE"

if command -v docker >/dev/null 2>&1; then
  if ! docker image inspect "$DEPS_IMAGE" >/dev/null 2>&1; then
    stage_prod_deps "$DEPS_STAGE"
    echo "[deploy] building local deps base image $DEPS_IMAGE"
    docker build "$DEPS_STAGE" \
      --file "$DEPS_STAGE/Dockerfile.deps" \
      --platform linux/amd64 \
      --tag "$DEPS_IMAGE" \
      --network host \
      --build-arg "HTTP_PROXY=${HTTP_PROXY:-}" \
      --build-arg "HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}" \
      --build-arg "NO_PROXY=${NO_PROXY:-localhost}"
  else
    echo "[deploy] reusing local deps base image $DEPS_IMAGE"
  fi

  echo "[deploy] building local runtime image $IMAGE (base: $DEPS_IMAGE)"
  docker build "$APP_STAGE" \
    --file "$APP_STAGE/Dockerfile" \
    --platform linux/amd64 \
    --build-arg "BASE_IMAGE=$DEPS_IMAGE" \
    --tag "$IMAGE" \
    --network host

  docker save "$IMAGE" | gzip -1 | ssh "$REMOTE" "gunzip | docker load"
else
  if ! ssh "$REMOTE" "docker image inspect '$DEPS_IMAGE' >/dev/null 2>&1"; then
    stage_prod_deps "$DEPS_STAGE"
    echo "[deploy] uploading compressed prod deps to $REMOTE (first time for lock hash $DEPS_HASH)"
    ssh "$REMOTE" "rm -rf '$REMOTE_STAGE/deps' && mkdir -p '$REMOTE_STAGE/deps'"
    COPYFILE_DISABLE=1 tar -C "$DEPS_STAGE" --exclude='._*' -cf - . \
      | gzip -1 \
      | ssh "$REMOTE" "tar -C '$REMOTE_STAGE/deps' --warning=no-unknown-keyword -xzf - && find '$REMOTE_STAGE/deps' -name '._*' -delete"
    echo "[deploy] building remote deps base image $DEPS_IMAGE"
    ssh "$REMOTE" "docker build --network host -f '$REMOTE_STAGE/deps/Dockerfile.deps' -t '$DEPS_IMAGE' '$REMOTE_STAGE/deps' && rm -rf '$REMOTE_STAGE/deps'"
    ssh "$REMOTE" "docker images --format '{{.Repository}}:{{.Tag}}' tuka-web-deps | grep -vx '$DEPS_IMAGE' | xargs -r docker rmi >/dev/null 2>&1 || true"
  else
    echo "[deploy] reusing remote deps base image $DEPS_IMAGE (skipping node_modules upload)"
  fi

  echo "[deploy] uploading compressed build/ to $REMOTE"
  ssh "$REMOTE" "rm -rf '$REMOTE_STAGE/app' && mkdir -p '$REMOTE_STAGE/app'"
  COPYFILE_DISABLE=1 tar -C "$APP_STAGE" --exclude='._*' -cf - . \
    | gzip -1 \
    | ssh "$REMOTE" "tar -C '$REMOTE_STAGE/app' --warning=no-unknown-keyword -xzf - && find '$REMOTE_STAGE/app' -name '._*' -delete"
  echo "[deploy] building remote runtime image $IMAGE (base: $DEPS_IMAGE)"
  ssh "$REMOTE" "docker build --network host --build-arg 'BASE_IMAGE=$DEPS_IMAGE' --tag '$IMAGE' '$REMOTE_STAGE/app' && rm -rf '$REMOTE_STAGE/app'"
fi

ssh "$REMOTE" "docker compose -f '$COMPOSE_FILE' up -d --force-recreate --no-deps '$COMPOSE_SERVICE'"
