IMAGE ?= quay.io/arloor/app:tuka-android-bff
TARGET_TRIPLE ?= x86_64-unknown-linux-gnu
TARGET_PATH ?= /$(TARGET_TRIPLE)
BIN_NAME ?= android-bff
DOCKERFILE ?= Dockerfile
CONTEXT ?= .
PLATFORM ?= linux/amd64

.PHONY: help build docker-build docker-push docker-buildx sqlx-prepare

help:
	@echo "build        Build release binary for $(TARGET_TRIPLE)"
	@echo "docker-build Build docker image: $(IMAGE)"
	@echo "docker-push  Push docker image: $(IMAGE)"
	@echo "docker-buildx Build and push multi-arch image with buildx"
	@echo "sqlx-prepare Refresh .sqlx offline query metadata"

build:
	cargo build --release --target $(TARGET_TRIPLE)

docker-build: build
	docker build \
		--platform $(PLATFORM) \
		--build-arg TARGET_PATH=$(TARGET_PATH) \
		--build-arg BIN_NAME=$(BIN_NAME) \
		-f $(DOCKERFILE) \
		-t $(IMAGE) \
		$(CONTEXT)

docker-push:
	docker push $(IMAGE)

docker-buildx: build
	docker buildx build \
		--platform $(PLATFORM) \
		--build-arg TARGET_PATH=$(TARGET_PATH) \
		--build-arg BIN_NAME=$(BIN_NAME) \
		-f $(DOCKERFILE) \
		-t $(IMAGE) \
		--push \
		$(CONTEXT)

sqlx-prepare:
	SQLX_OFFLINE=false cargo sqlx prepare -- --all-targets
