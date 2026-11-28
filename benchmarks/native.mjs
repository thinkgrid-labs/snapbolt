// Library-level benchmark: Snapbolt (native addon, async `optimize`) vs sharp.
//
//   cd benchmarks && npm install && npm run build:cli --prefix ..   (or install @thinkgrid/snapbolt-cli)
//   node native.mjs [--iterations 24] [--concurrency 4] [--workloads webp-1200,jpeg-800]
//                   [--tools snapbolt,sharp,snapbolt-baseline] [--json results/out.json]
//   SNAPBOLT_BASELINE_PATH=/path/to/old/snapbolt-cli node native.mjs --tools snapbolt,snapbolt-baseline
//
// Method
//   - Each (tool, workload) pair runs in a fresh child process, so peak RSS and CPU
//     belong to that pair only. Both tools use their default threading.
//   - Workloads resize the corpus photos (pinned by SHA-256, see corpus.mjs)
//     and encode WebP/JPEG/AVIF at the same nominal quality. Encoders interpret
//     "quality" differently, so compare output size *together with* SSIM.
//   - Quality: every output is decoded with sharp and compared with one shared
//     reference (sharp Lanczos3 resize of the source, lossless), as SSIM on luma
//     over 8x8 windows (1.0 = identical).
//   - Reported: throughput (images/s), latency p50/p95/p99 (ms), CPU time per
//     image (user+system ms), peak RSS (MiB), mean output bytes, mean SSIM.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { ensureCorpus } from './corpus.mjs';

const require = createRequire(import.meta.url);
const here = path.dirname(new URL(import.meta.url).pathname);

export const WORKLOADS = {
  'webp-1200': { format: 'webp', width: 1200, quality: 80 },
  'jpeg-800': { format: 'jpeg', width: 800, quality: 80 },
  'avif-800': { format: 'avif', width: 800, quality: 60 },
};
// `snapbolt-baseline` loads another build of the addon (e.g. the published 0.3.0,
// which only has the synchronous API) from SNAPBOLT_BASELINE_PATH for regression checks.
const DEFAULT_TOOLS = ['snapbolt', 'sharp'];

function arg(name, fallback) {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 ? process.argv[i + 1] : fallback;
}

function loadSnapbolt() {
  try {
    return require(path.join(here, '..', 'packages', 'cli'));
  } catch {
    return require('@thinkgrid/snapbolt-cli');
  }
}

// ── Child: run one (tool, workload) ─────────────────────────────────────────

async function runChild(tool, workloadName, iterations, concurrency) {
  const sharp = require('sharp');
  const w = WORKLOADS[workloadName];
  const files = await ensureCorpus();
  const inputs = files.map((f) => fs.readFileSync(f));

  let encode;
  if (tool === 'snapbolt') {
    const { optimize } = loadSnapbolt();
    encode = async (buf) =>
      (await optimize(buf, { format: w.format, width: w.width, quality: w.quality })).data;
  } else if (tool === 'snapbolt-baseline') {
    const { optimizeImage } = require(process.env.SNAPBOLT_BASELINE_PATH);
    encode = async (buf) => optimizeImage(buf, w.quality, w.width, undefined, w.format);
  } else {
    encode = (buf) => {
      let p = sharp(buf).rotate().resize({ width: w.width, withoutEnlargement: true, kernel: 'lanczos3' });
      p = w.format === 'webp' ? p.webp({ quality: w.quality })
        : w.format === 'jpeg' ? p.jpeg({ quality: w.quality })
        : p.avif({ quality: w.quality });
      return p.toBuffer();
    };
  }

  // Warm-up (load codecs, JIT, thread pools).
  for (const buf of inputs) await encode(buf);

  let peakRss = process.memoryUsage().rss;
  const sampler = setInterval(() => {
    peakRss = Math.max(peakRss, process.memoryUsage().rss);
  }, 10);

  const latencies = [];
  const outputs = [];
  let next = 0;
  const cpu0 = process.cpuUsage();
  const t0 = performance.now();
  async function worker() {
    for (;;) {
      const i = next++;
      if (i >= iterations) return;
      const input = inputs[i % inputs.length];
      const s = performance.now();
      const out = await encode(input);
      latencies.push(performance.now() - s);
      if (i < inputs.length) outputs[i] = out;
    }
  }
  await Promise.all(Array.from({ length: concurrency }, worker));
  const wall = performance.now() - t0;
  const cpu = process.cpuUsage(cpu0);
  clearInterval(sampler);
  peakRss = Math.max(peakRss, process.memoryUsage().rss);

  // Quality vs a shared lossless reference at the output size.
  const ssims = [];
  const sizes = [];
  for (let i = 0; i < inputs.length; i++) {
    const out = outputs[i];
    sizes.push(out.length);
    const meta = await sharp(out).metadata();
    const ref = await sharp(inputs[i]).rotate().resize(meta.width, meta.height, { kernel: 'lanczos3', fit: 'fill' })
      .removeAlpha().raw().toBuffer();
    const got = await sharp(out).removeAlpha().raw().toBuffer();
    ssims.push(ssim(ref, got, meta.width, meta.height));
  }

  latencies.sort((a, b) => a - b);
  const pct = (p) => latencies[Math.min(latencies.length - 1, Math.floor((p / 100) * latencies.length))];
  return {
    tool,
    workload: workloadName,
    iterations,
    concurrency,
    throughput: iterations / (wall / 1000),
    p50: pct(50),
    p95: pct(95),
    p99: pct(99),
    cpuMsPerImage: (cpu.user + cpu.system) / 1000 / iterations,
    peakRssMiB: peakRss / 1024 / 1024,
    meanBytes: sizes.reduce((a, b) => a + b, 0) / sizes.length,
    meanSsim: ssims.reduce((a, b) => a + b, 0) / ssims.length,
  };
}

/** Mean SSIM on luma over non-overlapping 8x8 windows of two RGB buffers. */
function ssim(a, b, width, height) {
  const C1 = (0.01 * 255) ** 2;
  const C2 = (0.03 * 255) ** 2;
  const luma = (buf, i) => 0.299 * buf[i] + 0.587 * buf[i + 1] + 0.114 * buf[i + 2];
  let total = 0;
  let count = 0;
  for (let by = 0; by + 8 <= height; by += 8) {
    for (let bx = 0; bx + 8 <= width; bx += 8) {
      let ma = 0, mb = 0;
      const va = [], vb = [];
      for (let y = 0; y < 8; y++) {
        for (let x = 0; x < 8; x++) {
          const i = ((by + y) * width + (bx + x)) * 3;
          const la = luma(a, i), lb = luma(b, i);
          va.push(la); vb.push(lb); ma += la; mb += lb;
        }
      }
      ma /= 64; mb /= 64;
      let sa = 0, sb = 0, sab = 0;
      for (let k = 0; k < 64; k++) {
        sa += (va[k] - ma) ** 2; sb += (vb[k] - mb) ** 2; sab += (va[k] - ma) * (vb[k] - mb);
      }
      sa /= 63; sb /= 63; sab /= 63;
      total += ((2 * ma * mb + C1) * (2 * sab + C2)) / ((ma * ma + mb * mb + C1) * (sa + sb + C2));
      count++;
    }
  }
  return total / count;
}

// ── Parent: orchestrate and report ──────────────────────────────────────────

async function main() {
  if (process.argv[2] === '--child') {
    const [, , , tool, workload, iterations, concurrency] = process.argv;
    const r = await runChild(tool, workload, Number(iterations), Number(concurrency));
    process.stdout.write(JSON.stringify(r));
    return;
  }
  const iterations = Number(arg('iterations', 24));
  const concurrency = Number(arg('concurrency', 4));
  const only = arg('workloads', Object.keys(WORKLOADS).join(',')).split(',');
  const tools = arg('tools', DEFAULT_TOOLS.join(',')).split(',');
  await ensureCorpus();

  const sharpVersion = require('sharp').versions.sharp;
  const sbPkg = (() => {
    try { return require(path.join(here, '..', 'packages', 'cli', 'package.json')).version + ' (workspace build)'; }
    catch { return require('@thinkgrid/snapbolt-cli/package.json').version; }
  })();
  const env = {
    date: new Date().toISOString(),
    node: process.version,
    platform: `${os.platform()} ${os.arch()}`,
    cpu: `${os.cpus()[0]?.model} x${os.cpus().length}`,
    memoryGiB: +(os.totalmem() / 2 ** 30).toFixed(1),
    uvThreadpool: process.env.UV_THREADPOOL_SIZE || '4 (default)',
    sharp: sharpVersion,
    snapbolt: sbPkg,
    iterations,
    concurrency,
  };

  const results = [];
  for (const workload of only) {
    for (const tool of tools) {
      const child = spawnSync(process.execPath, [new URL(import.meta.url).pathname, '--child', tool, workload, String(iterations), String(concurrency)], {
        encoding: 'utf8',
        maxBuffer: 16 * 1024 * 1024,
      });
      if (child.status !== 0) {
        console.error(`${tool}/${workload} failed:\n${child.stderr}`);
        process.exitCode = 1;
        continue;
      }
      results.push(JSON.parse(child.stdout));
    }
  }

  const f = (n, d = 1) => n.toFixed(d);
  console.log(`\nEnvironment: ${JSON.stringify(env)}\n`);
  console.log('| Workload | Tool | img/s | p50 ms | p95 ms | p99 ms | CPU ms/img | Peak RSS MiB | Mean bytes | SSIM |');
  console.log('|---|---|---:|---:|---:|---:|---:|---:|---:|---:|');
  for (const r of results) {
    console.log(`| ${r.workload} | ${r.tool} | ${f(r.throughput, 2)} | ${f(r.p50, 0)} | ${f(r.p95, 0)} | ${f(r.p99, 0)} | ${f(r.cpuMsPerImage, 0)} | ${f(r.peakRssMiB, 0)} | ${Math.round(r.meanBytes)} | ${f(r.meanSsim, 4)} |`);
  }
  const out = arg('json', null);
  if (out) {
    fs.mkdirSync(path.dirname(path.resolve(out)), { recursive: true });
    fs.writeFileSync(out, JSON.stringify({ env, results }, null, 2));
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
