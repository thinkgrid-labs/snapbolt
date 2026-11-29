# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased] — v0.4.0

### Security

- **SSRF defences** in `snapbolt-server` and the Node.js handler: http/https only, no URL credentials, loopback/private/link-local/CGNAT/reserved destinations refused (as IP literals and as DNS answers, with the connection pinned to the vetted address), every redirect hop re-validated, proxy env vars ignored by the server. `ALLOW_PRIVATE_NETWORKS` / `SNAPBOLT_ALLOW_PRIVATE_NETWORKS` opt out for development.
- **Resource limits**: source size cap (streamed), fetch timeouts, input pixel/dimension limits checked before decoding, output dimension limit, bounded concurrent jobs with `503` + `Retry-After`.
- Error responses no longer echo upstream or decoder details and are sent with `Cache-Control: no-store`.
- **AVIF resource policy.** AVIF output is capped by pixels (`MAX_AVIF_OUTPUT_PIXELS` / `SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS`, default 2560 × 1920 in the server and Node.js handler; `Limits::max_avif_output_pixels`/`maxAvifOutputPixels`, default 4096 × 4096, in the library), checked from the header before decoding. Previously a request without `w`/`h` encoded AVIF at the full source size (up to 50 MP, ~2 GB). Explicit `fmt=avif` over the limit returns `422`; `fmt=auto` falls back to WebP. AVIF jobs run in a bounded lane of their own in `snapbolt-server` (`MAX_CONCURRENT_AVIF_JOBS`, `MAX_QUEUED_AVIF_JOBS`) and are capped within the Node.js handler's job slots, so slow AVIF encodes cannot starve other requests.
- A request cancelled while its memory estimate was being computed no longer frees its job slot before that work ends.
- **The configured origin is trusted only for itself.** `ORIGIN_BASE_URL` / `SNAPBOLT_ORIGIN` exempted every URL on the origin's host from the private-address policy, so another port or path on that host (e.g. an internal service on `localhost`) could be fetched. Trust now needs the same scheme, host and port and a path under the base path; other URLs on that host are refused (`403`) unless private networks are allowed.
- **The memory estimate is an upper bound for high-entropy images too.** Noise-like images (encoded output about as large as the raw pixels, libwebp state ~5× a photo's) used up to 2.8× their estimate, so concurrent jobs could exceed the memory budget. The estimate now plans for that worst case; full-size re-encodes of photos reserve 2–3× their real peak.

### Fixed

- `snapbolt-server` built on its own (as the Dockerfile and docs did) had no WebP/AVIF encoder: WebP requests returned the original file and AVIF requests failed with 422. The server now always builds with native encoders.
- The core no longer returns input bytes unchanged under a wrong MIME type; output is verified against the requested format.
- Grayscale and 16-bit images encode to WebP; images with alpha encode to JPEG.
- `fmt=avif` from the Node.js handler/addon now returns AVIF (previously WebP).
- The Dockerfile builds from a clean checkout (`Cargo.lock` is now tracked).
- The CLI never overwrites another source image: `scan --format png --overwrite` in a directory with `photo.jpg` and `photo.png` used to replace the original `photo.png`.
- The Node.js handler's memory budget counts both copies of the source (its Buffer and the addon's copy).
- The addon's synchronous exports (`estimateMemory`, `optimizeImage`, `optimizeDirectory`) turn a panic into a JavaScript error instead of aborting the process, and `width`/`height`/`maxOutputDimension` must be whole numbers (previously `-1` wrapped to 4294967295).
- CLI `--width`/`--height` and the Vite plugin's `w`/`h` work up to 16384 (they failed every file above 4096).

### Changed

- **`@thinkgrid/snapbolt` is now a native ES module package** (`"type": "module"`, explicit `.js` import specifiers), so it loads in Node.js ESM/SSR without a bundler. The CommonJS handler entry is `handler.cjs` (the `@thinkgrid/snapbolt/handler` import path is unchanged).
- `SmartImage` `priority` uses `ReactDOM.preload()` on React 19+, so the preload is in the server-rendered HTML; `react-dom` is a declared peer dependency. Browser-mode encode failures call `onError`.
- `@thinkgrid/snapbolt-cli` no longer lists 18 `optionalDependencies` for platform packages that were never published; binaries ship inside the package. Requires Node.js ≥ 18.17.
- **Images are no longer enlarged** beyond the source size by default (the Node.js API has `enlarge: true`). Previously `w`/`h` larger than the source upscaled it.
- **Resizing is ~2× faster end-to-end** (native path; resize step ~8× faster) with `fast_image_resize` (SIMD Lanczos3, alpha-premultiplied). Output size and SSIM are unchanged versus 0.3.0 on the benchmark corpus.
- The Node.js handler's default `SNAPBOLT_MAX_CONCURRENT_JOBS` is `UV_THREADPOOL_SIZE - 1` (3) so DNS lookups are not starved by encodes.
- **`Cache-Control` default is now `public, max-age=86400`** (was `max-age=31536000, immutable`). Set `CACHE_CONTROL_IMMUTABLE=true` / `SNAPBOLT_CACHE_IMMUTABLE=true` (and the max-age) to restore the old behaviour when source URLs are content-addressed.
- `ETag` is derived from the encoded bytes; `If-None-Match` returns `304`. Negotiated responses send `Vary: Accept`.
- Invalid `w`, `h`, `q` or `fmt` return `400` instead of falling back to defaults. Invalid server env values stop startup.
- The Node.js handler returns a standard `Response`, has one implementation (`@thinkgrid/snapbolt-cli/handler`, re-exported by `@thinkgrid/snapbolt/handler`) and adds `createImageHandler(options)`.
- WASM `optimize_image(…, 'webp' | 'avif')` now throws instead of returning the input unchanged.
- Removed the unused WASM Web Worker code (`workerBridge`, `optimizer.worker`) from the React package; it was never called by the hook.
- CORS on `snapbolt-server` is limited to `GET`/`HEAD`; `CORS_ALLOWED_ORIGINS` restricts origins.
- **Lower memory per image** (native): large JPEG downscales decode at 1/2, 1/4 or 1/8 size (a 200 px thumbnail of a 12 MP photo peaks at ~3 MiB instead of ~31 MiB), and full-size pixel buffers are no longer copied between stages (e.g. a 24 MP JPEG re-encode peaks at 72 MiB instead of 206 MiB). Output dimensions are unchanged; resize SSIM stays ≥ 0.998 against a full-decode reference.
- **Memory budget**: `snapbolt-server` (`MEMORY_BUDGET_BYTES`) and the Node.js handler (`SNAPBOLT_MEMORY_BUDGET_BYTES`) reserve each job's estimated memory before decoding, so concurrent large images cannot exceed a container's limit; a job larger than the whole budget returns `422`. Defaults are derived from the container (cgroup) memory limit. The addon exports `estimateMemory(input, options)`.
- `snapbolt-server`'s default `CACHE_MAX_BYTES` is a quarter of the container memory limit when that is below 2 GiB (was always 500 MiB), and cache entries are weighed with their real overhead.
- Encoded output buffers carry no spare capacity (JPEG/PNG previously held up to 2× their size).
- The Node.js addon hands freed memory back to the OS when it goes idle (glibc).

### Added

- **CLI** `scan` options: `--format`, `--quality`, `--width`, `--height`, `--fit`, `--preset`, `--out-dir`, `--overwrite`, `--dry-run`, `--json`, `--concurrency`; accurate converted/skipped/failed counts; exit codes (1 on failures, 2 on usage errors); existing outputs and sources are protected; output collisions are reported.
- **Official Vite plugin** `@thinkgrid/snapbolt-cli/vite`: `?snapbolt` image imports and build-time compression of bundled images.
- **Presets** (`web`, `hero`, `thumbnail`, `og`, `webp-only`) via `@thinkgrid/snapbolt-cli/presets`, `--preset` and `?snapbolt&preset=`.
- **Origin base URL** (`ORIGIN_BASE_URL` / `SNAPBOLT_ORIGIN`): relative `url=/path` values resolve against a public S3-compatible bucket, CDN or your own site, so `SmartImage src="/hero.jpg"` works. URLs inside the configured origin are trusted (even on a private network); paths cannot escape it, and other URLs on its host are refused.
- **Prebuilt binaries for Linux arm64 (glibc) and Linux x64 (musl/Alpine)**, in addition to macOS arm64/x64, Linux x64 and Windows x64.
- **Deployment examples** (`examples/deploy/`): hardened `snapbolt-server` Compose file and a Next.js `output: 'standalone'` Dockerfile.
- **Package distribution tests** (`scripts/pack-smoke.mjs`): packs both packages, installs the tarballs into a fresh project and exercises every integration on Linux (x64, arm64, musl), macOS and Windows in CI.
- **Image correctness:** EXIF orientation is applied; embedded ICC profiles are converted to sRGB; all metadata (EXIF/XMP/GPS/ICC) is stripped; JPEG output composites transparency onto a background colour (white) instead of exposing hidden pixel colours.
- **`fit` modes** (`inside`, `cover`, `contain`, `fill`) for `snapbolt-server`, the Node.js handler and the Node.js API.
- **Async Node.js API** `optimize(buffer, options)` → `Promise<{ data, mime, width, height }>`, running on the libuv threadpool. The Next.js handler uses it, so encoding no longer blocks the event loop (p99 event-loop delay 11 ms vs 666 ms with the sync API in our test).
- **Browser encoding in a Web Worker** (`createImageBitmap` + `OffscreenCanvas`), with automatic fallback to the main-thread `<canvas>` path (no Worker/OffscreenCanvas, CSP-blocked blob: workers, or decode failures).
- **Benchmark suite** (`benchmarks/`): Snapbolt vs sharp (library) and snapbolt-server vs imgproxy (HTTP), with throughput, latency percentiles, CPU, peak memory, output size and SSIM; CI workflow on a clean runner.
- Concurrent identical requests share one fetch and encode (server and Node.js handler).
- CI: fmt/clippy gates, per-package tests (catches feature-unification gaps), Docker smoke test, Node.js handler integration tests, CI on PRs into `dev`.

---

## [0.3.0] - 2026-03-22

### Added

- **Web Worker offloading** — WASM encoding now runs off the main thread via a dedicated module Worker (`optimizer.worker.ts`), with automatic fallback to main-thread execution in SSR/Node.js environments. Eliminates jank on encode-heavy pages.
- **`workerBridge.ts` singleton** — shared Worker instance across all `useImageOptimizer` hook invocations; input buffers transferred as `Transferable` (zero-copy) to avoid doubling memory on large images.
- **SIMD128 WASM optimization** — `target-feature=+simd128` applied via `.cargo/config.toml` scoped to `wasm32-unknown-unknown` only. ~2× faster encoding on Chrome 91+, Firefox 89+, Safari 16.4+.
- **Docker multi-stage build** for `snapbolt-server` (`packages/server/Dockerfile`) — Alpine-based, statically linked via musl, final image ~15 MB. No OpenSSL dependency.
- **macOS Intel (x64) CLI binary** — `@thinkgrid/snapbolt-cli-darwin-x64` now listed in `optionalDependencies`; npm installs the correct binary automatically on Intel Macs.
- **Comprehensive test suite** — 37 TypeScript unit tests across `useImageOptimizer`, `SmartImage`, and `workerBridge`; additional Rust unit tests for `snapbolt-core` (resize variants, quality boundaries, AVIF error, format coverage) and `snapbolt-cli` (directory scanning, subdirectory recursion, non-image skipping, valid PNG → WebP output).
- **`tsconfig.test.json`** — separate TypeScript config for test files with `node` types and `webworker` lib, scoped to `src/**/*.test.*`.
- **`vitest.config.ts`** — explicit Vitest config with `jsdom` environment and `tsconfig.test.json` reference.
- **`benchmarks/run.js`** — Node.js benchmark script; measures per-image optimization time and size savings using `@thinkgrid/snapbolt-cli`.

### Fixed

- **`SmartImage` preload link cleanup** — changed `document.head.removeChild(link)` to `link.remove()` in the priority `useEffect` cleanup. Prevents `NotFoundError` (DOM code 8) when test cleanup order is non-deterministic.
- **CI `macos-13` removed** — GitHub deprecated the `macos-13` runner. Both `ci.yml` and `release.yml` now cross-compile `darwin-x64` from `macos-latest` (ARM64) by passing `--target x86_64-apple-darwin` to `napi build`.
- **TypeScript build error** — `"webworker"` added to `tsconfig.json` `lib` array, resolving `Cannot find name 'DedicatedWorkerGlobalScope'` (`TS2304`) in CI `build:ts` step.

### Changed

- `tsconfig.json` `lib` array expanded: `["dom", "dom.iterable", "esnext", "webworker"]`
- CI `cli` job matrix converted from simple `os` list to explicit `include` entries with `target` fields, matching the release workflow.

---

## [0.2.1] - 2026-02-15

### Fixed

- **CLI `optionalDependencies` missing** — `packages/cli/package.json` was not listing any platform sub-packages, so `npm install @thinkgrid/snapbolt-cli` never downloaded the native `.node` binary on any platform. Added all 18 platform entries. Most visibly affected macOS Intel users.
- **GitHub Actions release workflow** — `build-cli` matrix was only building `darwin-arm64` (`macos-latest`). Added explicit `darwin-x64` matrix entry targeting `x86_64-apple-darwin`.
- **Scope rename** — all package names updated from `@think-grid-labs/*` to `@thinkgrid/*` across `package.json` files, import paths, and documentation.

---

## [0.2.0] - 2026-01-20

### Added

- **`SmartImage` React component** with two rendering modes:
  - *Server mode* — builds `src`, `srcset` (responsive), and `sizes` URLs pointing at snapbolt-server or the Next.js handler
  - *WASM mode* — falls back to client-side encoding when no `serverUrl` is configured; shows shimmer skeleton while encoding
- **`SnapboltProvider`** context — `serverUrl`, `defaultQuality`, `defaultFormat`, `breakpoints` props
- **`fill` prop** — absolute positioning + `object-fit: cover`, mirroring `next/image`'s fill behaviour
- **Blur placeholder** — `placeholder="blur"` + `blurDataURL` with CSS fade-out transition after the main image loads
- **`priority` prop** — sets `fetchpriority="high"`, `loading="eager"`, and injects `<link rel="preload">` into `document.head` for LCP images
- **Per-image `serverUrl` override** — bypasses the provider value for a single `SmartImage` instance
- **`snapbolt-server`** standalone Axum HTTP microservice:
  - `GET /image?url=&w=&h=&q=&fmt=` endpoint
  - moka LRU in-memory cache (configurable size)
  - SSRF protection via `ALLOWED_DOMAINS` env var
  - Content-Negotiation: serves AVIF when `Accept: image/avif` is present, otherwise WebP
  - `GET /health` endpoint
- **Next.js API route handler** — `export { GET } from '@thinkgrid/snapbolt/handler'`; one-line integration with no config required
- **`useImageOptimizer` hook** improvements — `cache` option (Cache API, default `true`), `crossOrigin` option, `width`/`height` canvas resize before encoding

### Changed

- `useImageOptimizer` now accepts an options object as the second argument in addition to a plain quality number: `useImageOptimizer(src, { quality: 80, width: 1200 })`

---

## [0.1.0] - 2025-12-01

### Added

- **`snapbolt-core`** Rust crate — `optimize_buffer()` supporting WebP output (native `libwebp-sys` in native builds, pure-Rust `image` crate encoder in WASM), JPEG, and PNG; Lanczos3 resize
- **`snapbolt-cli`** NAPI addon — `optimizeImage(buffer, quality?, width?, height?, format?)` and `optimizeDirectory(path)` Node.js exports; Rayon parallel directory processing
- **WASM build** via `wasm-pack` targeting `wasm32-unknown-unknown`; exports `optimize_image_sync(bytes, quality)` and `default` init function
- **`useImageOptimizer` hook** (initial version) — URL string source only; fetch → WASM encode → `blob:` URL
- **Monorepo structure** — `packages/core`, `packages/cli`, `packages/snapbolt`, `packages/server` with npm workspaces
- **GitHub Actions** — CI (`ci.yml`) and release (`release.yml`) workflows
