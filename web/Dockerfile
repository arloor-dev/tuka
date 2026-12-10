# syntax=docker/dockerfile:1.7

FROM node:26.15.0-alpine AS development-dependencies-env

WORKDIR /app
COPY package.json package-lock.json ./
RUN --mount=type=cache,id=tuka-web-npm,target=/root/.npm \
    npm ci

FROM node:26.15.0-alpine AS production-dependencies-env

WORKDIR /app
COPY package.json package-lock.json ./
RUN --mount=type=cache,id=tuka-web-npm,target=/root/.npm \
    npm ci --omit=dev

FROM node:26.15.0-alpine AS build-env

WORKDIR /app
COPY --from=development-dependencies-env /app/node_modules ./node_modules
COPY . .
RUN npm run build

FROM node:26.15.0-alpine AS runtime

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
COPY --from=production-dependencies-env /app/node_modules ./node_modules
COPY --from=build-env /app/build ./build

CMD ["npm", "run", "start"]
