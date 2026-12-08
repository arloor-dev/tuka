# Multi-stage build for standalone headless tukad
FROM golang:1.26-bookworm AS builder
WORKDIR /src

COPY daemon/go.mod daemon/go.sum ./daemon/
COPY daemon/adkcontextcompact/go.mod ./daemon/adkcontextcompact/go.mod
RUN cd daemon && go mod download

COPY daemon ./daemon
COPY builtin-skills ./builtin-skills

ARG TUKA_BUILD_TAGS=""
RUN cd daemon && CGO_ENABLED=0 GOOS=linux go build ${TUKA_BUILD_TAGS:+-tags "$TUKA_BUILD_TAGS"} -trimpath -o /out/tukad ./cmd/tukad

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    ripgrep \
    curl \
    tzdata \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /opt/tuka
COPY --from=builder /out/tukad /usr/local/bin/tukad
COPY --from=builder /src/builtin-skills /opt/tuka/builtin-skills

ENV TUKA_HEADLESS=true \
    TUKA_ADDR=0.0.0.0:18789 \
    TUKA_DATA_DIR=/data/tuka \
    TUKA_WORKSPACE_DIR=/data/workspace \
    TUKA_BUILTIN_SKILLS_DIR=/opt/tuka/builtin-skills

EXPOSE 18789
VOLUME ["/data/tuka", "/data/workspace"]

ENTRYPOINT ["/usr/local/bin/tukad", "--headless"]
