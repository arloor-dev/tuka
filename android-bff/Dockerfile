FROM quay.io/arloor/ubi-micro:10

RUN cp /usr/share/zoneinfo/Asia/Shanghai /etc/localtime \
    && echo "Asia/Shanghai" > /etc/timezone

ARG TARGET_PATH=/x86_64-unknown-linux-gnu
ARG BIN_NAME=android-bff

COPY target${TARGET_PATH}/release/${BIN_NAME} /android-bff

EXPOSE 3000

ENV HOST=0.0.0.0 \
    PORT=3000 \
    RUST_LOG=info

ENTRYPOINT ["/android-bff"]
