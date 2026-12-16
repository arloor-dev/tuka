# syntax=docker/dockerfile:1.7
# Runtime only. deploy/tukad-cloud/deploy-k3s.sh stages the locally compiled binary.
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
COPY --chmod=0755 daemon/tukad /usr/local/bin/tukad

ENV TUKA_HEADLESS=true \
    TUKA_ADDR=0.0.0.0:18789 \
    TUKA_DATA_DIR=/data/tuka \
    TUKA_WORKSPACE_DIR=/data/workspace \
    TUKA_BUILTIN_SKILLS_DIR=/opt/tuka/builtin-skills

EXPOSE 18789
VOLUME ["/data/tuka", "/data/workspace"]

ENTRYPOINT ["/usr/local/bin/tukad", "--headless"]
