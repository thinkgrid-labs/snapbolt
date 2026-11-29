# Snapbolt

**Optimize images anywhere. Serve them your way.**

An open-source image optimization toolkit for modern applications. Compress, resize, and deliver images with Rust-powered native processing, React integrations, and self-hosted infrastructure.

[![npm](https://img.shields.io/npm/v/@thinkgrid/snapbolt?label=%40thinkgrid%2Fsnapbolt&color=c8102e)](https://www.npmjs.com/package/@thinkgrid/snapbolt)
[![npm](https://img.shields.io/npm/v/@thinkgrid/snapbolt-cli?label=%40thinkgrid%2Fsnapbolt-cli&color=c8102e)](https://www.npmjs.com/package/@thinkgrid/snapbolt-cli)
[![CI](https://img.shields.io/github/actions/workflow/status/thinkgrid-labs/snapbolt/ci.yml?branch=main&label=CI)](https://github.com/thinkgrid-labs/snapbolt/actions/workflows/ci.yml)
[![npm provenance](https://img.shields.io/badge/npm-provenance-2f855a)](https://www.npmjs.com/package/@thinkgrid/snapbolt)
[![License: MIT](https://img.shields.io/github/license/thinkgrid-labs/snapbolt)](./LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/snapbolt-banner-dark.svg">
  <img src="./assets/snapbolt-banner-light.svg" alt="An original image passes through Snapbolt and comes out as a smaller optimized image, delivered from the browser, Node.js, or your own server." width="100%">
</picture>

---

## What is Snapbolt?

Snapbolt is a set of small, composable packages for making images smaller before they reach your users. It is not tied to one framework or hosting provider: the same project can compress uploads in the browser, convert a folder of assets at build time, and resize images on request from a Next.js route or a standalone server you run yourself.

Server-side work is done in Rust. A shared core crate (`snapbolt-core`) decodes JPEG, PNG and WebP, applies EXIF orientation and converts colour to sRGB, resizes with a SIMD Lanczos3 filter, and encodes WebP (libwebp), AVIF (rav1e), JPEG or PNG. Node.js reaches it through a prebuilt native addon, and the standalone HTTP server links it directly. In the browser, Snapbolt uses the platform's own encoder (Canvas, in a Web Worker when available) to produce WebP, so there is no server round trip and nothing to host.

You choose where optimization happens: in the browser before upload, at build time with the CLI or the Vite plugin, at request time inside your Next.js app, or on a separate image server. Each path is independent, so you can adopt one without the others.

## Why Snapbolt?

- **You control the infrastructure.** Images are processed by code you install and run. No hosted service or per-image billing is involved.
- **Several ways to deploy.** A browser hook, a Next.js route handler, a CLI, a Vite plugin, or a self-hosted HTTP server. Mix them as your app needs.
- **Easy to wire into React.** `SmartImage` takes the props you already know from `next/image` (`width`, `sizes`, `priority`, `fill`, blur placeholder) and builds `src`/`srcset` URLs for you.
- **Safe to expose.** The handlers refuse private and internal destinations (also after DNS resolution and on every redirect), cap source size, pixels and output size, and return clear errors instead of passing input through.
- **Bounded memory.** Each request reserves its estimated peak memory before decoding, so concurrent large images cannot exceed a container's limit; defaults follow the container's memory limit.
- **Open source, MIT licensed.** Fork it, self-host it, change it.

Snapbolt is younger and narrower than established tools. If you need broad format support, complex transformations, or a battle-tested image proxy, look at [sharp](https://sharp.pixelplumbing.com/), [imgproxy](https://imgproxy.net/), or the built-in [`next/image`](https://nextjs.org/docs/app/api-reference/components/image) optimizer. These are mature options with wider coverage.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/snapbolt-architecture-dark.svg">
  <img src="./assets/snapbolt-architecture-light.svg" alt="Three independent paths. Browser and React: the browser encodes WebP. Node.js, Next.js, Vite and CLI: the native Rust addon encodes WebP, AVIF, JPEG or PNG. Self-hosted server: the Rust core encodes WebP, AVIF, JPEG or PNG with Accept negotiation. All end in optimized images." width="100%">
</picture>

| Path | Package | Encoder | Output |
|---|---|---|---|
| **Browser / React** | `@thinkgrid/snapbolt` | The browser's own encoder (`OffscreenCanvas` in a Web Worker, or `<canvas>`) | WebP |
| **Node.js / Next.js / Vite / CLI** | `@thinkgrid/snapbolt-cli` | Rust `snapbolt-core` via a native addon | WebP, AVIF, JPEG, PNG |
| **Self-hosted server** | `snapbolt-server` (Docker image you build) | Rust `snapbolt-core` | WebP, AVIF, JPEG, PNG; `fmt=auto` negotiates AVIF/WebP from `Accept` |

`SmartImage` connects these paths. If you give it a `serverUrl`, it renders an `<img>` whose `src`/`srcset` point at the Next.js handler or `snapbolt-server`, and the browser fetches already-optimized images. Without a `serverUrl`, it encodes in the browser.

The package also exports a WebAssembly build at `@thinkgrid/snapbolt/browser`. It is separate from the React hook, which does not use it, and it re-encodes JPEG and PNG only. See [USAGE.md](./USAGE.md#4-webassembly-export-thinkgridsnapboltbrowser).

**Which path should I use?**

- **Next.js app** → the route handler plus `SmartImage`.
- **Compress user uploads in the browser** → `useImageOptimizer` with a `File`.
- **Convert images at build time** → the CLI, or the Vite plugin for bundled images.
- **One image endpoint for any frontend** → `snapbolt-server`.

## Quick start

### Next.js (App Router)

```bash
npm install @thinkgrid/snapbolt @thinkgrid/snapbolt-cli
```

```js
// next.config.mjs
const nextConfig = {
  transpilePackages: ['@thinkgrid/snapbolt'],
  serverExternalPackages: ['@thinkgrid/snapbolt-cli'],
};
export default nextConfig;
```

```ts
// app/api/image/route.ts → serves /api/image?url=…&w=…&q=…&fmt=…
export { GET } from '@thinkgrid/snapbolt/handler';
```

```tsx
// components/Providers.tsx — render this inside app/layout.tsx
'use client';
import { SnapboltProvider } from '@thinkgrid/snapbolt';

export default function Providers({ children }: { children: React.ReactNode }) {
  // serverUrl="/api" → SmartImage requests /api/image?…
  return <SnapboltProvider serverUrl="/api">{children}</SnapboltProvider>;
}
```

```tsx
import SmartImage from '@thinkgrid/snapbolt/image';

<SmartImage src="https://cdn.example.com/hero.jpg" alt="Hero" width={1200} height={630} priority />
```

Set `SNAPBOLT_ALLOWED_DOMAINS=cdn.example.com` in production (or `SNAPBOLT_ORIGIN` for relative `src` paths). Without an allowlist the handler fetches any public URL. The full walkthrough is in [USAGE.md → Next.js](./USAGE.md#nextjs-app-router).

### React / Vite (in the browser)

```bash
npm install @thinkgrid/snapbolt
```

```tsx
import { useImageOptimizer } from '@thinkgrid/snapbolt';

function UploadPreview({ file }: { file: File }) {
  // Resizes to at most 1600px wide and encodes WebP with the browser's encoder
  const { optimizedUrl, loading, error } = useImageOptimizer(file, { quality: 80, width: 1600 });

  if (loading) return <p>Optimizing…</p>;
  if (error || !optimizedUrl) return <p>Could not optimize: {error}</p>;
  return <img src={optimizedUrl} alt="Optimized preview" />;
}
```

The hook also accepts an image URL; cross-origin URLs need CORS. Try the [Vite demo on StackBlitz](https://stackblitz.com/github/thinkgrid-labs/snapbolt/tree/main/examples/vite), or read [USAGE.md → React / Vite](./USAGE.md#react--vite-in-the-browser).

### CLI and Vite plugin (build time)

```bash
npx @thinkgrid/snapbolt-cli scan ./public                          # WebP q80 next to each image
npx @thinkgrid/snapbolt-cli scan ./public --preset hero --out-dir dist/img --dry-run
```

Originals are never overwritten. `--format`, `--quality`, `--width`, `--fit`, `--json` and exit codes are described in [USAGE.md → CLI](./USAGE.md#cli--bulk-build-time-conversion); the Vite plugin (`@thinkgrid/snapbolt-cli/vite`) is in [USAGE.md → Vite plugin](./USAGE.md#vite-plugin).

### Standalone server

```bash
docker build -f packages/server/Dockerfile -t snapbolt-server .
docker run -p 3000:3000 -e ALLOWED_DOMAINS=cdn.example.com snapbolt-server
# GET http://localhost:3000/image?url=https://cdn.example.com/a.jpg&w=800
```

The image is Alpine (musl) based. See [USAGE.md → Standalone server](./USAGE.md#standalone-rust-server-snapbolt-server) for settings and [`examples/deploy`](./examples/deploy/) for a hardened Compose file.

## Features

### React (`@thinkgrid/snapbolt`)

- `SmartImage`: responsive `src`/`srcset`/`sizes`, `breakpoints`, `priority` (`fetchpriority="high"`, eager loading, and a preload that is server-rendered on React 19), `fill`, blur placeholder, per-image `serverUrl`, `File`/`Blob` sources, relative paths with an origin.
- `SnapboltProvider`: app-wide `serverUrl`, `defaultQuality`, `defaultFormat`, `breakpoints`.
- `useImageOptimizer`: URL or `File`/`Blob` input, `quality`, `width`/`height` downscaling, encoded off the main thread when the browser supports it.

### Native (Node.js, CLI, Vite, server)

- **Image handling:** JPEG, PNG and WebP input; EXIF orientation applied; ICC profiles converted to sRGB; all metadata stripped; `fit` = `inside`, `cover`, `contain` or `fill`; never enlarged unless asked.
- **Output:** WebP, AVIF, JPEG and PNG, verified against the requested format (no passthrough).
- **Node.js API:** async `optimize()` on the libuv threadpool (the event loop stays responsive), `estimateMemory()`, presets (`web`, `hero`, `thumbnail`, `og`, `webp-only`).
- **Request handlers** (Next.js handler and `snapbolt-server`): SSRF protection (private, loopback, link-local, CGNAT and reserved addresses refused as literals, DNS answers and redirect targets), domain allowlist, origin base URL for relative paths, source size/pixel/dimension limits, bounded concurrency with `503` + `Retry-After`, a memory budget, AVIF size and concurrency limits, content-based `ETag` and `304`.
- **`snapbolt-server`:** in-memory cache sized from the container limit, request deduplication, `fmt=auto` AVIF/WebP negotiation with `Vary: Accept`, `/health`.
- **Prebuilt Node.js binaries:** macOS arm64 and x64, Linux x64 (glibc and musl/Alpine), Linux arm64 (glibc), Windows x64. Other platforms (Linux arm64 musl, Windows arm64, FreeBSD) are not provided.

### Limits worth knowing

- The browser path always outputs WebP, and the WebAssembly export has no WebP or AVIF encoder.
- AVIF is the most expensive format: request-time AVIF output is capped at 2560 × 1920 pixels by default and runs with its own concurrency limit. See [AVIF limits](./USAGE.md#avif-limits).
- The memory budget plans for worst-case (high-entropy) content, so full-size re-encodes of large photos reserve 2–3× their typical peak. See [memory sizing](./USAGE.md#memory-sizing).
- The default server image uses musl, chosen for lower memory; it is slower on CPU than a glibc build. See [Performance](#performance).
- Caches are in memory only. There is no published server image yet; build it from the Dockerfile.

## Performance

The [benchmark suite](./benchmarks/) compares Snapbolt with sharp (library) and snapbolt-server with imgproxy (HTTP), and records throughput, latency, CPU, peak memory, output size and SSIM. In CI (4 vCPU AMD EPYC runner, Node 22):

| Workload | Snapbolt | sharp |
|---|---|---|
| WebP, fit 1200 px | 16.1 img/s, 89.6 KB, SSIM 0.967 | 13.3 img/s, 88.0 KB, SSIM 0.966 |
| JPEG, fit 800 px | 31.9 img/s, 84.3 KB | 33.3 img/s, 63.8 KB (mozjpeg) |
| AVIF, fit 800 px | 1.6 img/s, 25.4 KB, SSIM 0.950 | 1.4 img/s, 35.7 KB, SSIM 0.968 |

Over HTTP, snapbolt-server and imgproxy are within about 10% of each other on throughput across runs, with imgproxy ahead on latency. sharp produces smaller JPEGs, and its AVIF settings target higher quality, so those rows are not equal-quality comparisons. Shared CI runners vary from run to run: compare within a run, and measure with your own images (`node benchmarks/native.mjs`).

**Memory.** A 200 px thumbnail of a 12–24 MP JPEG peaks at 3–9 MiB (the JPEG is decoded at reduced size), and a 24 MP JPEG re-encode at 72 MiB. The Alpine (musl) server image keeps peak and idle memory lowest; a glibc build runs 30–45% faster on CPU but holds 1.3–2× more memory. Details: [USAGE.md → Memory sizing](./USAGE.md#memory-sizing).

## Community

- **Documentation:** [USAGE.md](./USAGE.md) · [Migrating from next/image](./docs/MIGRATION.md) · [Changelog](./CHANGELOG.md)
- **Issues:** [report a bug or request a feature](https://github.com/thinkgrid-labs/snapbolt/issues). Include your OS, Node.js version, package versions and the error output.
- **Contributing:** pull requests are welcome. Open an issue first for larger changes. [CI](./.github/workflows/ci.yml) shows the checks a PR must pass.
- **License:** [MIT](./LICENSE) © [Think Grid Labs](https://github.com/thinkgrid-labs)
