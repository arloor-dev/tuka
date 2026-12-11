# syntax=docker/dockerfile:1.7
# Runtime image only: compile with `npm run build` on the developer machine first.
# Do not run npm ci / npm run build on the production Docker host.

FROM node:26.15.0-alpine

WORKDIR /app
ENV TZ=Asia/Shanghai \
    DB_HOST=localhost \
    DB_USER=root \
    DB_PASSWORD=password \
    DB_NAME=test \
    DB_PORT=3306 \
    DB_SSL_MODE=false \
    SESSION_SECRET=replace-me

RUN --mount=type=cache,id=tuka-web-apk,target=/var/cache/apk,sharing=locked \
    apk add --no-cache --upgrade ca-certificates tzdata \
    && cp "/usr/share/zoneinfo/${TZ}" /etc/localtime \
    && echo "${TZ}" > /etc/timezone \
    && apk del tzdata

COPY package.json package-lock.json ./
COPY node_modules ./node_modules
COPY build ./build

CMD ["npm", "run", "start"]
