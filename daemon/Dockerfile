# syntax=docker/dockerfile:1.7
# Multi-stage build for standalone headless tukad
FROM golang:1.26-bookworm AS builder
WORKDIR /src

COPY daemon/go.mod daemon/go.sum ./daemon/
COPY daemon/adkcontextcompact/go.mod ./daemon/adkcontextcompact/go.mod
RUN --mount=type=cache,id=tuka-go-mod,target=/go/pkg/mod \
    cd daemon && go mod download

COPY daemon ./daemon

ARG TUKA_BUILD_TAGS=""
RUN --mount=type=cache,id=tuka-go-mod,target=/go/pkg/mod \
    --mount=type=cache,id=tuka-go-build,target=/root/.cache/go-build \
    cd daemon && CGO_ENABLED=0 GOOS=linux go build ${TUKA_BUILD_TAGS:+-tags "$TUKA_BUILD_TAGS"} -trimpath -ldflags="-s -w" -o /out/tukad ./cmd/tukad

FROM debian:bookworm-slim
RUN --mount=type=cache,id=tuka-apt-cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,id=tuka-apt-lists,target=/var/lib/apt/lists,sharing=locked \
    rm -f /etc/apt/apt.conf.d/docker-clean \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        git \
        ripgrep \
        curl \
        tzdata

WORKDIR /opt/tuka
COPY builtin-skills /opt/tuka/builtin-skills
COPY --from=builder /out/tukad /usr/local/bin/tukad

ENV TUKA_HEADLESS=true \
    TUKA_ADDR=0.0.0.0:18789 \
    TUKA_DATA_DIR=/data/tuka \
    TUKA_WORKSPACE_DIR=/data/workspace \
    TUKA_BUILTIN_SKILLS_DIR=/opt/tuka/builtin-skills

EXPOSE 18789
VOLUME ["/data/tuka", "/data/workspace"]

ENTRYPOINT ["/usr/local/bin/tukad", "--headless"]
