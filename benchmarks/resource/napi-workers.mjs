// Native addon (async `optimize`) under different libuv pool sizes and glibc
// arena settings: throughput, latency, event-loop delay, peak RSS and RSS after
// idle. Each configuration runs in a fresh child process.
//
//   node benchmarks/resource/napi-workers.mjs --fixtures DIR [--pools 1,2,4,8]
//        [--arenas default,2] [--images 48] [--idle 10] [--addon PATH] [--label head] [--json out.json]
//
// Load: closed loop with 2 x pool requests in flight, so every pool thread is
// busy and there is always a queue; latency includes queue wait. Workload: the
// four corpus photos plus the 12 MP and 24 MP fixtures, fit 1200 px, WebP q80.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { monitorEventLoopDelay } from 'node:perf_hooks';

const argv = process.argv;
const opt = (name, fallback) => {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 ? argv[i + 1] : fallback;
};

if (opt('child') === '1') {
  const require = createRequire(import.meta.url);
  const { optimize } = require(opt('addon'));
  const dir = opt('fixtures');
  const files = ['medium.jpg', 'large.jpg', 'bridge.jpg', 'cat.jpg', 'fruits.jpg', 'sunflower.jpg']
    .map((f) => path.join(dir, f))
    .filter((f) => fs.existsSync(f))
    .map((f) => fs.readFileSync(f));
  const total = Number(opt('images'));
  const inflight = 2 * Number(process.env.UV_THREADPOOL_SIZE);
  const latencies = [];
  const h = monitorEventLoopDelay({ resolution: 10 });
  h.enable();
  const rssStart = process.memoryUsage().rss;
  const cpu0 = process.cpuUsage();
  const t0 = performance.now();
  let next = 0;
  async function worker() {
    while (next < total) {
      const input = files[next++ % files.length];
      const t = performance.now();
      await optimize(input, { width: 1200, quality: 80, format: 'webp' });
      latencies.push(performance.now() - t);
    }
  }
  await Promise.all(Array.from({ length: inflight }, worker));
  const wall = (performance.now() - t0) / 1000;
  const cpu = process.cpuUsage(cpu0);
  h.disable();
  const peakRss = process.resourceUsage().maxRSS * 1024;
  await new Promise((r) => setTimeout(r, Number(opt('idle')) * 1000));
  const idleRss = process.memoryUsage().rss;
  latencies.sort((a, b) => a - b);
  const pct = (p) => latencies[Math.min(latencies.length - 1, Math.floor(p * latencies.length))];
  console.log(JSON.stringify({
    imagesPerSec: total / wall,
    p50: pct(0.5), p95: pct(0.95), p99: pct(0.99),
    eventLoopP99: h.percentile(99) / 1e6,
    cpuMsPerImage: (cpu.user + cpu.system) / 1000 / total,
    startRssMiB: rssStart / 2 ** 20, peakRssMiB: peakRss / 2 ** 20, idleRssMiB: idleRss / 2 ** 20,
  }));
  process.exit(0);
}

const addon = path.resolve(opt('addon', 'packages/cli'));
const pools = opt('pools', '1,2,4,8').split(',').map(Number);
const arenas = opt('arenas', 'default,2').split(',');
const label = opt('label', 'head');
const rows = [];
for (const arena of arenas) {
  for (const pool of pools) {
    const env = { ...process.env, UV_THREADPOOL_SIZE: String(pool) };
    delete env.MALLOC_ARENA_MAX;
    if (arena !== 'default') env.MALLOC_ARENA_MAX = arena;
    const r = spawnSync(process.execPath, [new URL(import.meta.url).pathname, '--child', '1', '--addon', addon,
      '--fixtures', opt('fixtures'), '--images', opt('images', '48'), '--idle', opt('idle', '10')], { env, encoding: 'utf8' });
    if (r.status !== 0) throw new Error(`pool ${pool} arena ${arena}: ${r.stderr}`);
    const v = JSON.parse(r.stdout.trim().split('\n').pop());
    rows.push({ label, pool, arena, ...v });
    console.error(`${label} pool=${pool} arena=${arena}: ${v.imagesPerSec.toFixed(2)} img/s, peak ${v.peakRssMiB.toFixed(0)} MiB, idle ${v.idleRssMiB.toFixed(0)} MiB`);
  }
}
const f = (v, d = 0) => (v == null ? 'n/a' : v.toFixed(d));
console.log(`\nHost: ${os.cpus()[0]?.model} x${os.cpus().length}, ${os.platform()} ${os.release()}, Node ${process.version}\n`);
console.log('| build | UV_THREADPOOL_SIZE | MALLOC_ARENA_MAX | img/s | p50 ms | p95 ms | p99 ms | event-loop p99 ms | CPU ms/img | peak RSS MiB | RSS after idle MiB |');
console.log('|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|');
for (const r of rows) {
  console.log(`| ${r.label} | ${r.pool} | ${r.arena} | ${f(r.imagesPerSec, 2)} | ${f(r.p50)} | ${f(r.p95)} | ${f(r.p99)} | ${f(r.eventLoopP99, 1)} | ${f(r.cpuMsPerImage)} | ${f(r.peakRssMiB)} | ${f(r.idleRssMiB)} |`);
}
const out = opt('json');
if (out) {
  fs.mkdirSync(path.dirname(path.resolve(out)), { recursive: true });
  fs.writeFileSync(out, JSON.stringify(rows, null, 2));
}
