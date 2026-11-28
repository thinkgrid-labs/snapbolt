# Benchmarks

Reproducible comparisons. Shared CI runners and laptops are noisy, so compare
tools **within one run**, never numbers from different machines or runs.

| Script | What it compares | Where it runs |
|---|---|---|
| `native.mjs` | `@thinkgrid/snapbolt-cli` (async `optimize`) vs [sharp](https://sharp.pixelplumbing.com/), in-process | locally or CI |
| `http.mjs` | `snapbolt-server` vs [imgproxy](https://imgproxy.net/) over HTTP | CI (needs Docker for imgproxy); locally against any running server |
| `run.js` | Per-file size/time for your own folder of images (native addon, WebP q80) | locally |

## Corpus

`corpus.mjs` downloads four public photos from Wikimedia Commons (2434×1697 to
3818×2540 JPEG) on first run, verifies their SHA-256 and caches them in
`benchmarks/.cache/` (not committed).

## Library benchmark (`native.mjs`)

```bash
npm run build:cli                       # from the repo root (needs Rust)
npm install --prefix benchmarks
node benchmarks/native.mjs --iterations 24 --concurrency 4
```

- Each (tool, workload) runs in a fresh child process, so peak RSS and CPU are attributed correctly.
- Workloads: `webp-1200` (fit 1200 px wide, q80), `jpeg-800` (q80), `avif-800` (q60).
- Both tools use their default threading; `UV_THREADPOOL_SIZE` is recorded.
- **Quality** is SSIM on luma (8×8 windows) against one shared lossless Lanczos3 reference; all outputs are decoded by the same decoder. Encoders interpret `quality` differently, so read **output size together with SSIM**.
- Regression check against another build of the addon (e.g. a published version):

  ```bash
  SNAPBOLT_BASELINE_PATH=/path/to/old/node_modules/@thinkgrid/snapbolt-cli \
    node benchmarks/native.mjs --concurrency 1 --tools snapbolt,snapbolt-baseline
  ```

## HTTP benchmark (`http.mjs`)

```bash
# terminal 1
ALLOW_PRIVATE_NETWORKS=true PORT=3000 ./target/release/snapbolt-server
# terminal 2
node benchmarks/http.mjs --target snapbolt=http://127.0.0.1:3000 --pid snapbolt=<server pid>
```

- The script serves the corpus itself and gives **every request a unique source URL**, so caches never answer: each request is fetch + decode + resize + encode.
- Same operation for every server: fit inside 1200 px wide, quality 80, WebP.
- autocannon load (default 8 connections, 30 s) after a 5 s warm-up; CPU and peak memory sampled from `docker stats` (`--container`) or `ps` (`--pid`).

The [Benchmark workflow](../.github/workflows/benchmark.yml) runs both scripts on `ubuntu-latest`, with snapbolt-server and imgproxy in containers under identical `--cpus`/`--memory` limits, and publishes the tables in the job summary.
