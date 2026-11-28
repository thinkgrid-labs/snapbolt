// Resource matrix for snapbolt-server in memory/CPU-limited containers (Linux,
// Docker, cgroup v2).
//
//   node benchmarks/resource/server.mjs --fixtures DIR \
//     --image base=snapbolt-server:base --image head=snapbolt-server:head \
//     [--limits 1:512m,2:1g,4:2g] [--workloads thumb,photo,...] \
//     [--duration 20] [--idle 15] [--env head=MALLOC_ARENA_MAX=2] [--json out.json]
//
// Every (image, limits, workload) runs in a fresh container with
// `--cpus C --memory M --memory-swap M` (no swap) and the image's default
// configuration, except MAX_CONCURRENT_JOBS = C. Measurements come from the
// host's view of the container cgroup and from /proc/1/status in the container:
//
//   peak       memory.peak (cgroup high-water, includes everything the kernel charges)
//   hwm        VmHWM of the server process (peak RSS)
//   idle       memory.current / VmRSS after --idle seconds without requests
//   cpu        cpu.stat usage_usec delta, per successful image
//   oom        memory.events oom_kill delta, and whether the container died
//   latency    exact p50/p95/p99 over every response (ms)
//
// A local upstream serves the fixtures. Cache-miss workloads add ?v=<n> so every
// request is fetch + decode + resize + encode.
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

function args(name) {
  const out = [];
  process.argv.forEach((a, i) => { if (a === `--${name}`) out.push(process.argv[i + 1]); });
  return out;
}
const one = (name, fallback) => args(name)[0] ?? fallback;
const pairs = (name) => args(name).map((s) => s.split(/=(.*)/s).slice(0, 2));

const fixtures = one('fixtures');
if (!fixtures) throw new Error('--fixtures DIR required');
const images = pairs('image');
if (!images.length) throw new Error('pass at least one --image name=tag');
const extraEnv = pairs('env'); // name=KEY=VALUE
const limits = one('limits', '1:512m,2:1g,4:2g').split(',').map((s) => {
  const [cpus, memory] = s.split(':');
  return { cpus: Number(cpus), memory };
});
const duration = Number(one('duration', 20));
const idle = Number(one('idle', 15));
const upstreamPort = Number(one('upstream-port', 8765));
const serverPort = 3000;

// name -> { conns(cpus), pick(n) -> query string }
const W = {
  thumb: { conns: (c) => 2 * c, pick: (n) => `url=${src(n % 2 ? 'large.jpg' : 'medium.jpg', n)}&w=200&fmt=webp` },
  photo: { conns: (c) => 2 * c, pick: (n) => `url=${src(['medium.jpg', 'bridge.jpg', 'cat.jpg', 'sunflower.jpg'][n % 4], n)}&w=1200&fmt=webp` },
  large: { conns: (c) => 2 * c, pick: (n) => `url=${src('large.jpg', n)}&w=1600&fmt=webp` },
  alpha: { conns: (c) => 2 * c, pick: (n) => `url=${src('alpha.png', n)}&w=800&fmt=webp` },
  avif: { conns: (c) => 2 * c, pick: (n) => `url=${src('medium.jpg', n)}&w=800&fmt=avif` },
  mixed: {
    conns: (c) => 2 * c,
    pick: (n) => [
      `url=${src('medium.jpg', n)}&w=400&fmt=webp`,
      `url=${src('large.jpg', n)}&w=1200&fmt=webp`,
      `url=${src('alpha.png', n)}&w=600&fmt=png`,
      `url=${src('input.webp', n)}&w=800&fmt=webp`,
      `url=${src('rotated.jpg', n)}&w=300&h=300&fit=cover&fmt=jpeg`,
      `url=${src('large-progressive.jpg', n)}&w=640&fmt=webp`,
    ][n % 6],
  },
  // Same 8 URLs over and over: cache hits after the first round.
  hit: { conns: (c) => 4 * c, pick: (n) => `url=${src('medium.jpg', n % 8, true)}&w=800&fmt=webp` },
  // All connections ask for the same new key at once (in-flight deduplication).
  stampede: { conns: (c) => 8 * c, pick: (n, conns) => `url=${src('large.jpg', Math.floor(n / conns))}&w=1200&fmt=webp` },
  // Worst cases inside the default limits: 50 MP RGBA PNG and 4096 px AVIF.
  heavy: {
    conns: (c) => 2 * c,
    pick: (n) => (n % 2
      ? `url=${src('bomb-50mp.png', n)}&w=4096&fmt=webp`
      : `url=${src('large.jpg', n)}&w=4096&fmt=avif`),
  },
};
const workloads = one('workloads', 'thumb,photo,large,alpha,avif,mixed,hit,stampede,heavy').split(',');

function src(file, n, fixed = false) {
  return encodeURIComponent(`http://127.0.0.1:${upstreamPort}/${file}${fixed ? `?k=${n}` : `?v=${n}`}`);
}

function startUpstream() {
  const cache = new Map();
  const server = http.createServer((req, res) => {
    const name = path.basename(decodeURIComponent((req.url || '/').split('?')[0]));
    let body = cache.get(name);
    if (!body) {
      try { body = fs.readFileSync(path.join(fixtures, name)); } catch { res.writeHead(404); res.end(); return; }
      cache.set(name, body);
    }
    res.writeHead(200, { 'content-type': 'application/octet-stream', 'content-length': body.length });
    res.end(body);
  });
  return new Promise((resolve) => server.listen(upstreamPort, '0.0.0.0', () => resolve(server)));
}

const sh = (cmd, a, opts = {}) => execFileSync(cmd, a, { encoding: 'utf8', ...opts }).trim();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function cgroupDir(id) {
  for (const d of [`/sys/fs/cgroup/system.slice/docker-${id}.scope`, `/sys/fs/cgroup/docker/${id}`]) {
    if (fs.existsSync(path.join(d, 'memory.current'))) return d;
  }
  throw new Error(`cgroup of container ${id} not found (cgroup v2 required)`);
}
const readNum = (dir, file) => Number(fs.readFileSync(path.join(dir, file), 'utf8').trim());
function readKv(dir, file) {
  return Object.fromEntries(fs.readFileSync(path.join(dir, file), 'utf8').trim().split('\n').map((l) => {
    const [k, v] = l.split(' ');
    return [k, Number(v)];
  }));
}
function procStatus(name) {
  try {
    const s = sh('docker', ['exec', name, 'cat', '/proc/1/status']);
    const kb = (k) => Number((s.match(new RegExp(`${k}:\\s+(\\d+)`)) || [])[1] || 0) / 1024;
    return { hwmMiB: kb('VmHWM'), rssMiB: kb('VmRSS'), threads: Number((s.match(/Threads:\s+(\d+)/) || [])[1] || 0) };
  } catch {
    return { hwmMiB: null, rssMiB: null, threads: null };
  }
}

async function load(base, wl, conns, seconds) {
  const latencies = [];
  const statuses = {};
  let n = 0;
  let errors = 0;
  const deadline = Date.now() + seconds * 1000;
  const agent = new http.Agent({ keepAlive: true, maxSockets: conns });
  async function worker() {
    while (Date.now() < deadline) {
      const q = W[wl].pick(n++, conns);
      const t = performance.now();
      try {
        const status = await new Promise((resolve, reject) => {
          const req = http.get(`${base}/image?${q}`, { agent, timeout: 120000 }, (res) => {
            res.resume();
            res.on('end', () => resolve(res.statusCode));
          });
          req.on('timeout', () => req.destroy(new Error('timeout')));
          req.on('error', reject);
        });
        statuses[status] = (statuses[status] || 0) + 1;
        if (status === 200 || status === 304) latencies.push(performance.now() - t);
      } catch {
        errors++;
        await sleep(100); // container gone or refusing: do not spin
      }
    }
  }
  await Promise.all(Array.from({ length: conns }, worker));
  agent.destroy();
  latencies.sort((a, b) => a - b);
  const pct = (p) => (latencies.length ? latencies[Math.min(latencies.length - 1, Math.floor(p * latencies.length))] : null);
  return { ok: latencies.length, statuses, errors, p50: pct(0.5), p95: pct(0.95), p99: pct(0.99) };
}

async function runOne(imageName, tag, lim, wl) {
  const name = `sbres-${process.pid}`;
  try { sh('docker', ['rm', '-f', name], { stdio: 'ignore' }); } catch { /* none */ }
  const env = ['-e', `PORT=${serverPort}`, '-e', 'ALLOW_PRIVATE_NETWORKS=true', '-e', `MAX_CONCURRENT_JOBS=${lim.cpus}`];
  for (const [n, kv] of extraEnv) if (n === imageName) env.push('-e', kv);
  const id = sh('docker', ['run', '-d', '--name', name, '--network', 'host', '--cpus', String(lim.cpus),
    '--memory', lim.memory, '--memory-swap', lim.memory, ...env, tag]);
  const dir = cgroupDir(id);
  const base = `http://127.0.0.1:${serverPort}`;
  for (let i = 0; i < 60; i++) {
    try { await fetch(`${base}/health`); break; } catch { await sleep(250); }
  }
  const startCpu = readKv(dir, 'cpu.stat').usage_usec;
  const startOom = readKv(dir, 'memory.events').oom_kill || 0;
  const startMem = readNum(dir, 'memory.current');
  const conns = W[wl].conns(lim.cpus);
  const r = await load(base, wl, conns, duration);
  let alive = true;
  try { alive = sh('docker', ['inspect', '-f', '{{.State.Running}}', name]) === 'true'; } catch { alive = false; }
  const result = {
    image: imageName, cpus: lim.cpus, memory: lim.memory, workload: wl, conns,
    ...r,
    reqPerSec: r.ok / duration,
    startMiB: startMem / 2 ** 20,
    peakMiB: null, hwmMiB: null, idleMiB: null, idleRssMiB: null, idleAnonMiB: null,
    cpuMsPerImage: null, cpuCores: null, oomKills: 0, alive,
  };
  try {
    result.peakMiB = readNum(dir, 'memory.peak') / 2 ** 20;
    const cpu = readKv(dir, 'cpu.stat').usage_usec - startCpu;
    result.cpuCores = cpu / 1e6 / duration;
    result.cpuMsPerImage = r.ok ? cpu / 1000 / r.ok : null;
    result.oomKills = (readKv(dir, 'memory.events').oom_kill || 0) - startOom;
    if (alive) {
      result.hwmMiB = procStatus(name).hwmMiB;
      await sleep(idle * 1000);
      const st = procStatus(name);
      result.idleRssMiB = st.rssMiB;
      result.threads = st.threads;
      result.idleMiB = readNum(dir, 'memory.current') / 2 ** 20;
      result.idleAnonMiB = readKv(dir, 'memory.stat').anon / 2 ** 20;
    }
  } catch { /* cgroup removed with a dead container */ }
  try { result.logTail = sh('docker', ['logs', '--tail', '3', name], { stdio: ['ignore', 'pipe', 'pipe'] }); } catch { /* ignore */ }
  sh('docker', ['rm', '-f', name]);
  return result;
}

async function main() {
  const upstream = await startUpstream();
  const results = [];
  for (const lim of limits) {
    for (const wl of workloads) {
      if (!W[wl]) throw new Error(`unknown workload ${wl}`);
      for (const [imageName, tag] of images) {
        const r = await runOne(imageName, tag, lim, wl);
        results.push(r);
        console.error(`${lim.cpus}cpu/${lim.memory} ${wl} ${imageName}: ${r.reqPerSec.toFixed(1)} req/s peak ${r.peakMiB?.toFixed(0)} MiB oom ${r.oomKills} alive ${r.alive}`);
      }
    }
  }
  upstream.close();
  const f = (v, d = 0) => (v == null ? 'n/a' : v.toFixed(d));
  const env = {
    date: new Date().toISOString(),
    host: `${os.cpus()[0]?.model} x${os.cpus().length}, ${(os.totalmem() / 2 ** 30).toFixed(0)} GiB, kernel ${os.release()}`,
    duration, idle,
  };
  console.log(`\nEnvironment: ${JSON.stringify(env)}\n`);
  console.log('| limits | workload | image | req/s | p50 ms | p95 ms | p99 ms | non-200 | errors | peak MiB | peak RSS MiB | idle MiB | idle RSS MiB | CPU ms/img | OOM kills | alive |');
  console.log('|---|---|---|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---|');
  for (const r of results) {
    const non200 = Object.entries(r.statuses).filter(([s]) => s !== '200').map(([s, c]) => `${s}x${c}`).join(' ') || '0';
    console.log(`| ${r.cpus}cpu/${r.memory} | ${r.workload} | ${r.image} | ${f(r.reqPerSec, 2)} | ${f(r.p50)} | ${f(r.p95)} | ${f(r.p99)} | ${non200} | ${r.errors} | ${f(r.peakMiB)} | ${f(r.hwmMiB)} | ${f(r.idleMiB)} | ${f(r.idleRssMiB)} | ${f(r.cpuMsPerImage)} | ${r.oomKills} | ${r.alive ? 'yes' : '**no**'} |`);
  }
  const out = one('json', null);
  if (out) {
    fs.mkdirSync(path.dirname(path.resolve(out)), { recursive: true });
    fs.writeFileSync(out, JSON.stringify({ env, results }, null, 2));
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
