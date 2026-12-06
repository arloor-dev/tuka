#!/usr/bin/env bash
# 构建并推送 quay.io/arloor/app:tuka-android-bff，然后更新远端 Docker Compose 服务。
# 在 WSL debian 中执行；仓库需位于 WSL 原生文件系统（不要用 /mnt 路径）。
set -euo pipefail
cd "$(dirname "$0")"

IMAGE=${IMAGE:-quay.io/arloor/app:tuka-android-bff}
BUILDER=${BUILDER:-cache-builder}
REMOTE=${REMOTE:-root@ttl.arloor.com}
COMPOSE_FILE=${COMPOSE_FILE:-/opt/stock-stack/compose.yaml}
COMPOSE_SERVICE=${COMPOSE_SERVICE:-android-bff}
TARGET_TRIPLE=x86_64-unknown-linux-gnu

# Dockerfile 只拷贝预编译产物，先本地交叉编译 Linux 二进制（同 Makefile 的 build 目标）
cargo build --locked --release --target "$TARGET_TRIPLE"

# 必须用 docker-container driver 的 builder（默认 docker driver 不支持 registry 缓存导出）；
# host 网络 + 继承系统 HTTP 代理环境变量。不存在则创建。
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

docker buildx build . \
  --builder "$BUILDER" \
  --file Dockerfile \
  --pull \
  --platform linux/amd64 \
  --build-arg "TARGET_PATH=/$TARGET_TRIPLE" \
  --build-arg BIN_NAME=android-bff \
  --tag "$IMAGE" \
  --network host \
  --build-arg "HTTP_PROXY=${HTTP_PROXY:-}" \
  --build-arg "HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}" \
  --build-arg "NO_PROXY=${NO_PROXY:-localhost}" \
  --cache-from "type=registry,ref=${IMAGE}-buildcache" \
  --cache-to "type=registry,ref=${IMAGE}-buildcache,mode=max" \
  --push

ssh "$REMOTE" "docker compose -f '$COMPOSE_FILE' pull '$COMPOSE_SERVICE' && docker compose -f '$COMPOSE_FILE' up -d '$COMPOSE_SERVICE'"
