FROM node:24.21.0-trixie-slim@sha256:173f125896c3b47ddf056734c7ea789d04595a6a08769a8f78e0df642781fb66
WORKDIR /app
COPY node/package.json node/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY node/*.mjs ./
CMD ["node", "--import", "./machine.mjs", "app.mjs"]
