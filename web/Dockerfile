# Runtime app image: compile with `npm run build` on the developer machine first.
# Do not run npm ci / npm run build on the production Docker host.
# Base on the content-addressed deps image (`tuka-web-deps:<hash>`) built from
# `Dockerfile.deps` so deploys only add one ~6 MB `build/` layer instead of
# stacking `node_modules` on top of previous `tuka-web` images.

ARG BASE_IMAGE=tuka-web-deps:latest
FROM ${BASE_IMAGE}

WORKDIR /app

COPY build ./build

CMD ["node", "./node_modules/@react-router/serve/bin.js", "./build/server/index.js"]
