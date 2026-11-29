# Snapbolt — Usage Guide

- [Next.js (App Router)](#nextjs-app-router)
- [React / Vite (in the browser)](#react--vite-in-the-browser)
- [Pre-upload optimization](#pre-upload-optimization)
- [Standalone Rust server](#standalone-rust-server-snapbolt-server)
- [CLI — bulk build-time conversion](#cli--bulk-build-time-conversion)
- [Vite plugin](#vite-plugin)
- [Presets](#presets)
- [Deployment](#deployment)
- [SmartImage prop reference](#smartimage-prop-reference)
- [SnapboltProvider config reference](#snapboltprovider-config-reference)
- [Troubleshooting](#troubleshooting)

---

## Next.js vs Vite — key differences

| | **Next.js (server mode)** | **Vite / browser mode** |
|---|---|---|
| Where optimization runs | Server (Node.js process, native addon on the libuv threadpool) | Browser (Canvas encoder, in a Web Worker when available) |
| Output formats | AVIF, WebP, JPEG, PNG — all work | **WebP only** |
| `format` prop / option | Fully respected | Ignored — always WebP |
| Requires `snapbolt-cli`? | Yes (native encoder) | No |
| Requires a server? | Yes — Next.js API route | No |
| Best for | Production LCP, SEO, all formats | Pre-upload compression, static sites, no-server setups |

> **Why WebP-only in the browser?** `wasm32-unknown-unknown` cannot link C libraries, so `libwebp` (lossy WebP) is unavailable. AVIF via `rav1e` compiles to WASM but its quality/quantizer settings are broken in single-threaded mode. The browser's Canvas API (`canvas.toBlob('image/webp', quality)`) is the only reliable lossy path — the same approach used by Squoosh and browser-image-compression.

---

## Next.js (App Router)

Snapbolt runs image optimization inside your Next.js process via a native NAPI addon. No separate server needed.

### 1. Install

```bash
npm install @thinkgrid/snapbolt @thinkgrid/snapbolt-cli
```

`@thinkgrid/snapbolt-cli` ships prebuilt native binaries (`.node` files) inside the package. No Rust toolchain required. Requires Node.js 18.17+.

**Prebuilt platforms (0.4.0)**: macOS arm64 and x64, Linux x64 and arm64 (glibc), Linux x64 (musl/Alpine), Windows x64.

### 2. Configure `next.config.mjs`

```js
/** @type {import('next').NextConfig} */
const nextConfig = {
  // Lets Next.js/Turbopack compile the snapbolt ESM package on the client
  transpilePackages: ['@thinkgrid/snapbolt'],

  // Keeps the native .node binary out of the bundle.
  // Do NOT add @thinkgrid/snapbolt here — Turbopack rejects a package in both lists.
  serverExternalPackages: ['@thinkgrid/snapbolt-cli'],

  // Turbopack config (next dev default in Next.js 15).
  // WASM is supported natively. resolveExtensions suppresses the
  // "Webpack is configured while Turbopack is not" warning.
  turbopack: {
    resolveExtensions: ['.tsx', '.ts', '.jsx', '.js', '.mjs', '.json', '.wasm'],
  },
};

export default nextConfig;
```

> **Webpack (next build)**: Turbopack is only for `next dev`. The production build uses webpack, which is handled correctly by `serverExternalPackages` — no extra config needed.

### 3. Add the image API route

Create `app/api/image/route.ts`:

```ts
// Zero-config image optimization endpoint.
// SmartImage builds all URLs pointing here automatically.
export { GET } from '@thinkgrid/snapbolt/handler';
```

This adds a `/api/image?url=...&w=...&q=...&fmt=...` endpoint to your app.

**Environment variables (optional):**

| Variable | Description |
|---|---|
| `SNAPBOLT_ALLOWED_DOMAINS` | Comma-separated hostname allowlist (exact or subdomain match). Example: `cdn.example.com,images.example.com`. When unset, any **public** host is allowed — **set this in production**. |
| `SNAPBOLT_ALLOW_PRIVATE_NETWORKS` | `true` allows loopback/private/link-local destinations (local development only). Default `false`. |
| `SNAPBOLT_MAX_SOURCE_BYTES` | Largest source image downloaded. Default `26214400` (25 MiB). |
| `SNAPBOLT_FETCH_TIMEOUT_MS` | Total time to fetch the source, including redirects. Default `20000`. |
| `SNAPBOLT_MAX_REDIRECTS` | Default `3`. Every hop is re-validated. |
| `SNAPBOLT_MAX_OUTPUT_DIMENSION` | Largest allowed `w`/`h`. Default `4096`. |
| `SNAPBOLT_MAX_CONCURRENT_JOBS` / `SNAPBOLT_MAX_QUEUE` | Images processed at once (default `UV_THREADPOOL_SIZE - 1`, capped by CPUs) and requests allowed to wait (default `64`); beyond that the handler returns `503` with `Retry-After`. |
| `SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS` | Largest AVIF output (width × height). Larger `fmt=avif` requests return `422` before any pixels are decoded. `0` turns AVIF off. Default `4915200` (2560 × 1920). |
| `SNAPBOLT_MAX_CONCURRENT_AVIF_JOBS` / `SNAPBOLT_MAX_QUEUED_AVIF_JOBS` | AVIF jobs running at once (default: half of `SNAPBOLT_MAX_CONCURRENT_JOBS`, at least 1) and AVIF requests allowed to wait (default: twice that); beyond that `503`. AVIF jobs also occupy job slots, but never all of them while `SNAPBOLT_MAX_CONCURRENT_JOBS` ≥ 2. |
| `SNAPBOLT_MEMORY_BUDGET_BYTES` | Total estimated memory of images processed at once. Each job reserves its estimate (from the image header) before decoding and waits for room; a job larger than the whole budget returns `422`. `0` disables it. Default: half the container memory limit; `0` outside a container. |
| `SNAPBOLT_ORIGIN` | Base URL for relative `url=/path` values (your site, a CDN or a public S3-compatible bucket); enables `SmartImage src="/hero.jpg"`. URLs inside the origin (same scheme, host and port, under its path) are trusted even if private/loopback; other URLs on that host are refused. |
| `SNAPBOLT_MAX_INPUT_PIXELS` | Largest source image decoded (width × height). Default `50000000`. |
| `SNAPBOLT_CACHE_MAX_AGE` / `SNAPBOLT_CACHE_IMMUTABLE` | `Cache-Control` max-age in seconds (default `86400`) and whether to add `immutable` (default `false`). |

The handler refuses non-HTTP(S) URLs, URLs with credentials, and destinations that are (or resolve to) loopback, private, link-local, CGNAT or other reserved addresses. Responses carry a content-based `ETag` and honour `If-None-Match`. `fmt=avif` returns AVIF; `fmt=auto` returns WebP. `fit` works as on the [standalone server](#endpoint). Encoding runs on the libuv threadpool, so the event loop stays responsive. To configure in code instead of env vars:

```ts
// app/api/image/route.ts
import { createImageHandler } from '@thinkgrid/snapbolt/handler';
export const GET = createImageHandler({ allowedDomains: ['cdn.example.com'] });
```

### 4. Wrap your app with `SnapboltProvider`

`SnapboltProvider` is a client component (`'use client'`). If your layout is a server component, put the provider in a separate file.

**Option A — layout is already a client component:**

```tsx
// app/layout.tsx
import { SnapboltProvider } from '@thinkgrid/snapbolt';

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>
        <SnapboltProvider serverUrl="/api" defaultQuality={80}>
          {children}
        </SnapboltProvider>
      </body>
    </html>
  );
}
```

**Option B — layout is a server component (recommended for Next.js App Router):**

```tsx
// components/Providers.tsx
'use client';
import { SnapboltProvider } from '@thinkgrid/snapbolt';

export default function Providers({ children }: { children: React.ReactNode }) {
  return (
    <SnapboltProvider serverUrl="/api" defaultQuality={80}>
      {children}
    </SnapboltProvider>
  );
}
```

```tsx
// app/layout.tsx  (server component)
import Providers from '@/components/Providers';

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>
        <Providers>{children}</Providers>
      </body>
    </html>
  );
}
```

### 5. Use `SmartImage`

```tsx
import SmartImage from '@thinkgrid/snapbolt/image';
// or: import { SmartImage } from '@thinkgrid/snapbolt/image';

// LCP hero image — priority adds fetchpriority="high" + <link rel="preload">
<SmartImage
  src="https://cdn.example.com/hero.jpg"
  alt="Hero"
  width={1200}
  height={630}
  priority
  sizes="100vw"
/>

// Lazy-loaded responsive image
<SmartImage
  src="https://cdn.example.com/card.jpg"
  alt="Card image"
  width={600}
  quality={75}
  sizes="(max-width: 768px) 100vw, 50vw"
/>

// Fill parent container — like next/image fill
<div style={{ position: 'relative', height: 400 }}>
  <SmartImage src="https://cdn.example.com/bg.jpg" alt="" fill />
</div>

// Blur placeholder while loading
<SmartImage
  src="https://cdn.example.com/photo.jpg"
  alt="Photo"
  width={800}
  height={500}
  placeholder="blur"
  blurDataURL="data:image/jpeg;base64,/9j/4AAQ..."
/>
```

**Relative sources** such as `src="/hero.jpg"` (files in `public/`) work when `SNAPBOLT_ORIGIN` is set — for example `SNAPBOLT_ORIGIN=https://www.example.com/`, or a CDN/bucket base URL. Relative paths resolve against it and cannot escape it. The configured origin host is trusted even when it is private or loopback (e.g. `http://127.0.0.1:3000/` inside a container). Without `SNAPBOLT_ORIGIN`, `src` must be an absolute URL.

---

## React / Vite (in the browser)

No server required. Images are compressed to **WebP** in the browser with the browser's own encoder: in a Web Worker (`createImageBitmap` + `OffscreenCanvas`) when available, otherwise on the main thread with `<canvas>`. No WebAssembly is loaded and no bundler configuration is needed. Images are never enlarged.

> **Output is always WebP** — the `format` option is ignored in browser mode. For AVIF, JPEG, or PNG output, use [server mode (Next.js)](#nextjs-app-router) or the [standalone server](#standalone-rust-server-snapbolt-server).

### 1. Install

```bash
npm install @thinkgrid/snapbolt
```

Vite handles `.wasm` files natively — no extra config needed.

For webpack 5 (without Next.js), add to `webpack.config.js`:

```js
experiments: { asyncWebAssembly: true }
```

### 2. React hook

```tsx
import { useImageOptimizer } from '@thinkgrid/snapbolt';

function OptimizedImage({ src }: { src: string }) {
  // Output is always WebP via Canvas API — `format` is a no-op in browser mode.
  const { optimizedUrl, loading, error } = useImageOptimizer(src, {
    quality: 80,
    width: 1200,  // downscale before encoding — avoids OOM on mobile for large images
    cache: true,  // caches result in Cache API (default: true)
  });

  if (loading) return <div className="skeleton" />;
  if (error) return <img src={src} alt="" />;  // fallback to original

  return <img src={optimizedUrl!} alt="Optimized" />;
}
```

### 3. SmartImage component (browser mode)

When no `serverUrl` is set on `SnapboltProvider`, `SmartImage` encodes in the browser (same path as the hook):

```tsx
import { SnapboltProvider } from '@thinkgrid/snapbolt';
import SmartImage from '@thinkgrid/snapbolt/image';

// No serverUrl → browser mode
<SnapboltProvider defaultQuality={80}>
  <SmartImage src={blobOrUrl} alt="Image" width={800} />
</SnapboltProvider>
```

### 4. WebAssembly export (`@thinkgrid/snapbolt/browser`)

The package also ships a `wasm-pack` build of the Rust core. The hook and `SmartImage` do **not** use it. It has no WebP or AVIF encoder (libwebp cannot be linked into `wasm32-unknown-unknown`): `optimize_image(bytes, quality, 'jpeg' | 'png')` re-encodes (applying EXIF orientation), while `'webp'` and `'avif'` throw `Unsupported format`. `optimize_image_sync` is a legacy passthrough that returns its input unchanged.

```ts
import init, { optimize_image } from '@thinkgrid/snapbolt/browser';

await init(); // or init('/snapbolt_bg.wasm') if you serve the file yourself
const input = new Uint8Array(await (await fetch('/photo.png')).arrayBuffer());
const result = optimize_image(input, 80, 'jpeg');
const blob = new Blob([new Uint8Array(result.data)], { type: result.mime });
result.free();
```

To serve the `.wasm` file from your own static folder, copy it with `npx @thinkgrid/snapbolt-cli sync ./public`. The hook's `wasmUrl` option is deprecated and has no effect.

### Cross-origin images (S3, CDN)

Browsers block `fetch()` on cross-origin images by default.

1. Add `Access-Control-Allow-Origin: *` to your S3 bucket or CDN CORS config.
2. Pass `crossOrigin` to the hook:

```tsx
useImageOptimizer(src, { crossOrigin: 'anonymous' })
```

---

## Pre-upload optimization

Compress user photos in the browser before they leave the device. Works with `File` or `Blob` objects.

```tsx
import { useImageOptimizer } from '@thinkgrid/snapbolt';
import { useState } from 'react';

function UploadForm() {
  const [file, setFile] = useState<File | null>(null);
  const { optimizedUrl, loading } = useImageOptimizer(file, {
    quality: 80,
    width: 1200,  // always cap width before upload
  });

  const handleUpload = async () => {
    if (!optimizedUrl) return;
    const resp = await fetch(optimizedUrl);
    const blob = await resp.blob();

    const form = new FormData();
    form.append('image', blob, 'photo.webp');
    await fetch('/api/upload', { method: 'POST', body: form });
  };

  return (
    <div>
      <input
        type="file"
        accept="image/*"
        onChange={(e) => setFile(e.target.files?.[0] ?? null)}
      />
      <button onClick={handleUpload} disabled={loading || !optimizedUrl}>
        {loading ? 'Optimizing…' : 'Upload'}
      </button>
    </div>
  );
}
```

This also works with `SmartImage` when `src` is a `Blob` or `File` — it always uses browser mode regardless of `serverUrl`.

---

## Standalone Rust server (`snapbolt-server`)

A self-hostable Axum HTTP microservice — an alternative to `/_next/image` that can serve any frontend.

### Run with Docker

```bash
# Build from repo root
docker build -f packages/server/Dockerfile -t snapbolt-server .

docker run -p 3000:3000 \
  -e ALLOWED_DOMAINS=example.com,cdn.example.com \
  -e ORIGIN_BASE_URL=https://my-bucket.s3.amazonaws.com/ \
  snapbolt-server
```

A hardened Compose file (origin, allowlist, limits, read-only container, health check) is in [`examples/deploy/snapbolt-server`](./examples/deploy/snapbolt-server/docker-compose.yml).

### Run from source

```bash
cargo build --release -p snapbolt-server

ALLOWED_DOMAINS=example.com,cdn.example.com \
PORT=3000 \
cargo run --release -p snapbolt-server
```

### Endpoint

```
GET /image?url=<encoded-url>&w=<width>&h=<height>&q=<quality>&fmt=<format>&fit=<fit>
```

| Param | Description | Default |
|---|---|---|
| `url` | Absolute source URL (must match `ALLOWED_DOMAINS`), or a `/path` resolved against `ORIGIN_BASE_URL` | required |
| `w` | Target width in pixels | original |
| `h` | Target height in pixels | original |
| `q` | Quality 1–100 | `80` |
| `fmt` | `webp` \| `avif` \| `jpeg` \| `png` \| `auto` | `auto` |
| `fit` | `inside` \| `cover` \| `contain` \| `fill` (see below) | `inside` |

`fmt=auto` returns AVIF when the `Accept` header lists `image/avif` (with non-zero `q`), otherwise WebP, and adds `Vary: Accept`. Invalid parameters return `400`. Responses carry a content-based `ETag` (`If-None-Match` → `304`) and `X-Cache: HIT|MISS`; concurrent identical requests share one fetch and encode.

### Image processing policy

The same pipeline runs in `snapbolt-server`, the Next.js handler, the CLI and the Node.js `optimize()` API:

- **Orientation:** EXIF orientation is applied, so photos display upright.
- **Colour:** embedded ICC profiles (Display P3, Adobe RGB, …) are converted to sRGB. Invalid profiles are ignored and the pixels are treated as sRGB.
- **Metadata:** EXIF, XMP, GPS and ICC data are **stripped** from every output.
- **Transparency:** kept for WebP, PNG and AVIF. JPEG output is composited onto white (`background` in the Node.js API).
- **Resizing** (Lanczos3, alpha-aware) with `fit`, when both `w` and `h` are given (with only one, every mode behaves like `inside`):
  - `inside`: scale to fit within `w`×`h`, keeping the aspect ratio.
  - `cover`: fill `w`×`h`, cropping the centre.
  - `contain`: fit within `w`×`h`, padded to exactly `w`×`h` (transparent, or white for JPEG).
  - `fill`: stretch to exactly `w`×`h`.
- **No enlargement:** images are never scaled up beyond the source (or its `cover` crop). The Node.js API accepts `enlarge: true`.

### Point `SnapboltProvider` at the server

```tsx
<SnapboltProvider serverUrl="https://images.yourapp.com">
  {children}
</SnapboltProvider>
```

### Environment variables

| Variable | Description | Default |
|---|---|---|
| `PORT` | Listening port | `3000` |
| `ALLOWED_DOMAINS` | Comma-separated domain allowlist (SSRF protection) | open (logs warning) |
| `CACHE_MAX_BYTES` | In-memory LRU cache size in bytes | `524288000` (500 MiB), or a quarter of the container memory limit if smaller |
| `CACHE_TTL_SECS` | In-memory cache entry lifetime | `3600` |
| `DEFAULT_QUALITY` | Quality when `q` param is absent | `80` |
| `ALLOW_PRIVATE_NETWORKS` | `true` allows loopback/private/link-local destinations (development only) | `false` |
| `MAX_SOURCE_BYTES` | Largest source image downloaded | `26214400` (25 MiB) |
| `FETCH_TIMEOUT_SECS` | Upstream request timeout | `20` |
| `MAX_REDIRECTS` | Redirect hops followed (each re-validated) | `3` |
| `MAX_INPUT_PIXELS` | Largest source image (width × height) decoded | `50000000` |
| `MAX_OUTPUT_DIMENSION` | Largest allowed `w`/`h` | `4096` |
| `MAX_CONCURRENT_JOBS` | Non-AVIF images fetched/encoded at once | number of CPUs |
| `MAX_AVIF_OUTPUT_PIXELS` | Largest AVIF output (width × height). Larger requests with `fmt=avif` return `422` before any pixels are decoded; with `fmt=auto` they get WebP instead. `0` turns AVIF off. | `4915200` (2560 × 1920) |
| `MAX_CONCURRENT_AVIF_JOBS` | AVIF images fetched/encoded at once, in a lane of their own (they never take `MAX_CONCURRENT_JOBS` slots) | half the CPUs, at least 1 |
| `MAX_QUEUED_AVIF_JOBS` | AVIF requests allowed to wait for an AVIF slot; more return `503` + `Retry-After` at once | twice `MAX_CONCURRENT_AVIF_JOBS` |
| `MEMORY_BUDGET_BYTES` | Total estimated memory of jobs running at once. Each job reserves its estimate (from the image header) before decoding; a job larger than the whole budget returns `422`. `0` disables it. | in a container: ¾ of (memory limit − cache); otherwise off |
| `QUEUE_TIMEOUT_MS` | Wait for a job slot, and then for memory, before `503` + `Retry-After` | `10000` |
| `CACHE_CONTROL_MAX_AGE` | `Cache-Control` max-age for images | `86400` |
| `CACHE_CONTROL_IMMUTABLE` | Add `immutable` (only if source URLs never change content) | `false` |
| `CORS_ALLOWED_ORIGINS` | Comma-separated origins allowed by CORS | `*` |
| `ORIGIN_BASE_URL` | Base URL for relative `url=/path` values: a public S3/R2/MinIO/GCS bucket, a CDN, or your site. URLs inside the origin (same scheme, host and port, under its path) are always allowed, even on a private network; other URLs on the origin's host are refused unless `ALLOW_PRIVATE_NETWORKS=true`. | — |

Invalid values stop the server at startup. Destinations that are (or resolve to) loopback, private, link-local, CGNAT or other reserved addresses are refused unless `ALLOW_PRIVATE_NETWORKS=true`, and every redirect is re-validated.

#### Memory sizing

Memory per job depends on the image and the request, not on the file size. Measured peaks:

| Request | Memory |
|---|---|
| 200–400 px thumbnail of a 12–24 MP JPEG | 3–9 MiB |
| 1200–1600 px from a 12–24 MP JPEG | 40–95 MiB |
| 800 px AVIF | ~20 MiB |
| 4096 px AVIF from a 24 MP JPEG | ~390 MiB |
| 50 MP RGBA PNG (allowed by the default `MAX_INPUT_PIXELS`) to 4096 px | ~325 MiB |
| Full-size WebP of a 2900 × 2900 noise image (high-entropy worst case) | ~290 MiB |

The budget reserves each job's estimate, which plans for the worst-case content: high-entropy images (noise, fine texture) make libwebp and the JPEG/PNG output buffers several times larger than a photo does. Small and medium outputs are estimated close to their real peak; full-size re-encodes of photos are over-estimated about 2–3×, so fewer of them run at once.

In a memory-limited container the server sizes the cache and `MEMORY_BUDGET_BYTES` from the limit, and logs both at startup. On 512 MiB the default budget is 288 MiB, so the two largest cases above are refused with `422`. Lower `MAX_INPUT_PIXELS` / `MAX_OUTPUT_DIMENSION` if you want those requests to succeed in smaller containers.

Because the budget plans for worst-case content, a **full-size** WebP re-encode (no `w`/`h`) of a photo larger than about 8 MP is refused with `422` on 512 MiB (it reserves about 35 bytes per pixel). Request a width, or give the container more memory.

#### AVIF limits

AVIF encoding (rav1e, one thread per job) is the most expensive request: about 40 bytes of memory and 1–4 CPU-seconds per output megapixel for photos, up to ~9 s for high-entropy content (≈390 MiB and 15–48 s for a 4096 × 2731 photo). The server bounds it three ways:

- **Size:** `MAX_AVIF_OUTPUT_PIXELS` (default 2560 × 1920) caps the output canvas, checked from the image header. It also covers requests without `w`/`h`, whose output keeps the source size and is not bounded by `MAX_OUTPUT_DIMENSION`. Explicit `fmt=avif` over the limit is `422`; it is never silently converted. `fmt=auto` over the limit returns WebP (what `auto` already sends to clients without AVIF support), with `Vary: Accept`.
- **Concurrency:** AVIF jobs run in their own lane (`MAX_CONCURRENT_AVIF_JOBS`), so a burst of AVIF requests cannot occupy the slots WebP, JPEG and PNG requests use. At most `MAX_QUEUED_AVIF_JOBS` AVIF requests wait; more get `503` at once. The default lane is half the CPUs, so a workload that is almost all AVIF gets about half the AVIF throughput it would with every CPU (measured: 1.33 → 0.67 img/s at 2 vCPU); set `MAX_CONCURRENT_AVIF_JOBS` to the number of CPUs if most of your traffic is AVIF.
- **Memory:** AVIF jobs reserve from the same `MEMORY_BUDGET_BYTES` as every other job.

There is no per-request encode timeout: a running encoder cannot be interrupted safely. A request whose client disconnects keeps its slot and memory reservation until its encode finishes, so cancelled requests cannot be used to exceed the limits.

---

## CLI — bulk build-time conversion

### Bulk optimize images

Recursively converts JPEG and PNG files to WebP (or another format), next to each source or into `--out-dir`:

```bash
npx @thinkgrid/snapbolt-cli scan ./public
npx @thinkgrid/snapbolt-cli scan ./public --format avif --width 1600 --quality 60
npx @thinkgrid/snapbolt-cli scan ./images --preset thumbnail --out-dir ./thumbs
npx @thinkgrid/snapbolt-cli scan ./public --dry-run --json
```

| Option | Description |
|---|---|
| `--format <f>` | `webp` (default), `avif`, `jpeg`, `png` |
| `--quality <1-100>` | default `80` |
| `--width <px>` / `--height <px>` / `--fit <mode>` | resize (never enlarges); `fit` is `inside`, `cover`, `contain` or `fill` |
| `--preset <name>` | see [Presets](#presets); explicit flags override it |
| `--out-dir <dir>` | write into `<dir>`, mirroring the source tree |
| `--overwrite` | replace existing outputs (default: skip them). Sources are never overwritten. |
| `--dry-run` | list what would be written; write nothing |
| `--json` | machine-readable report (summary + one entry per file) |
| `--concurrency <n>` | images processed at once |

The summary reports converted, skipped and failed files separately. Exit code is `0` on success (skips included), `1` if any file failed, `2` for usage errors. Two sources that would produce the same output (`a.jpg` and `a.png` → `a.webp`) are reported as failures instead of overwriting each other. Dot-directories, `node_modules` and the `--out-dir` are not scanned.

### Node.js API

```js
const { optimize } = require('@thinkgrid/snapbolt-cli');

const { data, mime, width, height } = await optimize(buffer, {
  format: 'webp',     // webp | avif | jpeg | png
  quality: 80,        // 1-100
  width: 1200,        // optional; height too
  fit: 'inside',      // inside | cover | contain | fill
  enlarge: false,
  background: '#ffffff',
});
```

`optimize()` runs on the libuv threadpool (it does not block the event loop). The older synchronous `optimizeImage(buffer, quality, width, height, format)` still works but blocks the calling thread.

`optimize()` has no queue limit of its own: libuv queues every call, and each running call holds a decoded image. If you call it directly (not through the handler), bound how many run at once, ideally by memory: `estimateMemory(buffer, options)` returns the estimated peak in bytes from the image header only, with the same validation errors as `optimize()`. On Linux with glibc, `MALLOC_ARENA_MAX=2` lowers peak and idle memory at no measured throughput cost, and more threadpool threads than CPUs only adds memory.

## Vite plugin

```js
// vite.config.js
import snapbolt from '@thinkgrid/snapbolt-cli/vite';

export default { plugins: [snapbolt()] };
```

**Query imports** generate an optimized variant of a local image — a hashed asset in `vite build`, a `data:` URL in `vite dev`:

```js
import hero from './hero.jpg?snapbolt&w=1200&format=webp';
import thumb from './hero.jpg?snapbolt&preset=thumbnail';
```

Parameters: `w`, `h`, `format`, `quality`, `fit`, `preset`.

**Build-time compression** re-encodes the JPEG, PNG and WebP assets in the bundle in their own format and keeps the result only when it saves at least 2 %. Options: `compress` (default `true`), `include`, `exclude`, `quality` (default `80`), `minSavings`, `defaults` (merged into every query import).

The plugin needs `@thinkgrid/snapbolt-cli` (native) at build time only; nothing is added to your bundle.

## Presets

| Preset | Options |
|---|---|
| `web` | WebP, q80, fit within 1920 px |
| `hero` | AVIF, q60, fit within 2560 px |
| `thumbnail` | WebP, q75, 320×320 `cover` |
| `og` | JPEG, q85, 1200×630 `cover` |
| `webp-only` | WebP, q80, original size |

Use them as `--preset` (CLI), `?snapbolt&preset=` (Vite) or in code:

```js
const { resolvePreset } = require('@thinkgrid/snapbolt-cli/presets');
await optimize(buffer, resolvePreset('thumbnail', { quality: 70 }));
```

## Deployment

- **snapbolt-server:** [`examples/deploy/snapbolt-server/docker-compose.yml`](./examples/deploy/snapbolt-server/docker-compose.yml).
- **Next.js (`output: 'standalone'`):** [`examples/deploy/nextjs-standalone`](./examples/deploy/nextjs-standalone/). The native addon is loaded at runtime, so add it to the traced files:

  ```js
  // next.config.mjs
  export default {
    output: 'standalone',
    transpilePackages: ['@thinkgrid/snapbolt'],
    serverExternalPackages: ['@thinkgrid/snapbolt-cli'],
    outputFileTracingIncludes: { '/api/image': ['./node_modules/@thinkgrid/snapbolt-cli/**/*'] },
  };
  ```

See [`examples/deploy/README.md`](./examples/deploy/README.md) for origins and S3-compatible buckets (public buckets; signed/private buckets are not supported yet).

### Sync WASM binary

Copies `snapbolt_bg.wasm` from `node_modules` to your static folder:

```bash
npx @thinkgrid/snapbolt-cli sync ./public
```

Only needed for the `@thinkgrid/snapbolt/browser` WebAssembly export; the React hook does not load it.

**Automate with postinstall:**

```json
"scripts": {
  "postinstall": "snapbolt-cli sync ./public"
}
```

---

## `SmartImage` prop reference

| Prop | Type | Default | Description |
|---|---|---|---|
| `src` | `string \| Blob` | required | Image URL (must be absolute in server mode) or a `File`/`Blob` |
| `alt` | `string` | required | Alt text |
| `width` | `number` | — | Width in px — prevents CLS |
| `height` | `number` | — | Height in px — prevents CLS |
| `quality` | `number` | `80` | Output quality 1–100 |
| `format` | `'webp' \| 'avif' \| 'jpeg' \| 'png' \| 'auto'` | `'auto'` | Output format. **Server/CLI mode only** — ignored in browser mode (always WebP). |
| `priority` | `boolean` | `false` | LCP image — adds `fetchpriority="high"`, `loading="eager"`, and a `<link rel="preload">` |
| `sizes` | `string` | `'100vw'` | CSS `sizes` attribute for responsive `srcset` |
| `placeholder` | `'blur' \| 'empty'` | `'empty'` | Show blur overlay while loading |
| `blurDataURL` | `string` | — | Base64 tiny image for the blur placeholder |
| `fill` | `boolean` | `false` | Fill parent container (parent needs `position: relative` + explicit height) |
| `serverUrl` | `string` | — | Override the global server URL for this image only |
| `breakpoints` | `number[]` | `[640, 1080, 1920]` | Widths used to generate the `srcset` |
| `onLoad` | `() => void` | — | Called when the image finishes loading |
| `onError` | `() => void` | — | Called when the image fails to load |

---

## `SnapboltProvider` config reference

```tsx
<SnapboltProvider
  serverUrl="/api"                   // base URL for the image handler
  defaultQuality={80}                // default quality for all SmartImage instances
  defaultFormat="auto"               // default output format
  breakpoints={[640, 1080, 1920]}    // default srcset widths
>
```

`serverUrl` is the base URL; `SmartImage` appends `/image?…` (use `"/api"` for `app/api/image/route.ts`). When it is not set, all `SmartImage` instances fall back to browser mode.

---

## Troubleshooting

**`Module not found: Package path ./handler is not exported`**
Ensure you're on `@thinkgrid/snapbolt` ≥ 0.2.0 and the package is built (`npm run build` in `packages/snapbolt`).

**`Module parse failed: Unexpected character '▒'`**
Webpack is trying to bundle the native `.node` addon. Add `serverExternalPackages: ['@thinkgrid/snapbolt-cli']` to `next.config.mjs`.

**`Module not found` in Next.js**
Ensure `transpilePackages: ['@thinkgrid/snapbolt']` is set in `next.config.mjs`.

**`[snapbolt] @thinkgrid/snapbolt-cli is not installed`**
Run `npm install @thinkgrid/snapbolt-cli`. Required for server-side optimization and the image handler.

**macOS Intel (x64) — native addon not loading**
Make sure you're on `@thinkgrid/snapbolt-cli` ≥ 0.2.1. Earlier versions were missing the `optionalDependencies` entry that tells npm to download the `darwin-x64` binary automatically. After upgrading, run `npm install` again.

**Large images fail or crash the tab (browser mode)**
Pass `width` (and/or `height`) so the browser downscales before encoding:
```tsx
useImageOptimizer(src, { width: 1200 })
```

**Blank image in `fill` mode**
The parent container must have `position: relative` and an explicit `height`.

**CORS — images from S3/CDN not loading in browser mode**
1. Add `Access-Control-Allow-Origin: *` to the remote server.
2. Pass `crossOrigin: 'anonymous'` to `useImageOptimizer`.

**Images not serving in server mode (403)**
Set `SNAPBOLT_ALLOWED_DOMAINS` to include the hostname of your image source.
