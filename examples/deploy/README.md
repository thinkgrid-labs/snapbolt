# Deployment examples

| Folder | What | Verified by |
|---|---|---|
| [`snapbolt-server/`](./snapbolt-server/docker-compose.yml) | `snapbolt-server` with an origin bucket, allowlist, resource limits, read-only container, health check | CI `snapbolt-server (Docker smoke)`: builds the image, runs it via this compose file, runs `scripts/smoke-server.sh` |
| [`nextjs-standalone/`](./nextjs-standalone/Dockerfile) | Next.js `output: 'standalone'` image with the `/api/image` route | CI `pack + install smoke (linux-x64)`: builds a standalone app from the packed packages with this `next.config.mjs` and serves images from the traced `server.js` |

## Next.js + `SNAPBOLT_ORIGIN`

With `SNAPBOLT_ORIGIN` set to the app's own URL, `SmartImage` can use files from `public/` (`src="/hero.jpg"`); the route fetches them from the origin. The configured origin host is **trusted**, so inside a container the app can fetch from itself at `http://127.0.0.1:3000/` without `SNAPBOLT_ALLOW_PRIVATE_NETWORKS`. Every other private or loopback address stays blocked, and redirects away from the origin are re-validated.

## S3-compatible buckets

`ORIGIN_BASE_URL` / `SNAPBOLT_ORIGIN` accept any **public** HTTP(S) base URL: an S3 bucket website or virtual-hosted URL, Cloudflare R2 public bucket, MinIO, Google Cloud Storage, or a CDN in front of a private bucket. Private buckets that require signed requests (AWS SigV4) are not supported yet; put a CDN with origin access in front of them.
