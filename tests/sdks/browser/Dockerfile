FROM node:24.21.0-trixie-slim@sha256:173f125896c3b47ddf056734c7ea789d04595a6a08769a8f78e0df642781fb66
WORKDIR /app
COPY browser/package.json browser/package-lock.json ./
RUN npm ci --no-audit --no-fund && npx playwright install --with-deps --only-shell chromium
COPY browser/*.mjs ./
CMD ["node", "app.mjs"]
