# Next.js (App Router) + Snapbolt image route, `output: 'standalone'`.
# Copy into your app next to package.json and build from the app root:
#   docker build -t my-app .
#
# Requires next.config.mjs with (see next.config.mjs in this folder):
#   output: 'standalone'
#   serverExternalPackages: ['@thinkgrid/snapbolt-cli']
#   outputFileTracingIncludes: { '/api/image': ['./node_modules/@thinkgrid/snapbolt-cli/**/*'] }
#
# Base image: glibc (node:22-slim). @thinkgrid/snapbolt-cli ships prebuilt binaries
# for linux-x64 and linux-arm64 (glibc) and linux-x64 (musl, Alpine).

FROM node:22-slim AS deps
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci

FROM node:22-slim AS build
WORKDIR /app
ENV NEXT_TELEMETRY_DISABLED=1
COPY --from=deps /app/node_modules ./node_modules
COPY . .
RUN npm run build

FROM node:22-slim AS run
WORKDIR /app
ENV NODE_ENV=production NEXT_TELEMETRY_DISABLED=1 PORT=3000 HOSTNAME=0.0.0.0
# Serve /public through the image route: SmartImage src="/hero.jpg" → /api/image?url=/hero.jpg.
# The configured origin is trusted, so the app may fetch from itself on loopback.
ENV SNAPBOLT_ORIGIN=http://127.0.0.1:3000/
COPY --from=build --chown=node:node /app/.next/standalone ./
COPY --from=build --chown=node:node /app/.next/static ./.next/static
COPY --from=build --chown=node:node /app/public ./public
USER node
EXPOSE 3000
CMD ["node", "server.js"]
