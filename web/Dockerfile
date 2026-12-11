# Runtime image only: compile with `npm run build` on the developer machine first.
# Do not run npm ci / npm run build on the production Docker host.
# Base on the already-running image so the production host does not pull compiler layers.

FROM docker.io/arloor/app:tuka-web

WORKDIR /app

COPY package.json package-lock.json ./
COPY node_modules ./node_modules
COPY build ./build

CMD ["npm", "run", "start"]
