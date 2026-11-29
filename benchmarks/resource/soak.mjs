// Endurance (soak) run for snapbolt-server in one memory/CPU-limited container
// (Linux, Docker, cgroup v2). Meant for a dedicated host, for hours.
//
//   node benchmarks/resource/soak.mjs --fixtures DIR --image snapbolt-server:TAG \
//     --cpus 1 --memory 512m --hours 6 --out results/soak-1cpu-512m \
//     [--sample 30] [--idle-every 1800] [--idle-for 90] [--conns N] [--seed 1] \
//     [--env KEY=VALUE ...]
//
// Fixtures: the resource workflow's set (memprofile --make-fixtures, then
// fixtures.mjs, plus the corpus JPEGs). Invalid inputs are generated here.
//
// One closed-loop load generator (`--conns`, default 2 x cpus) draws every
// request from a fixed, seeded mix of classes: thumbnails, large JPEG
// downscales, PNG transparency, WebP input, AVIF (explicit and negotiated),
// cache hits on a small key set (evicted and refilled by the misses: churn),
// stampedes of identical new keys, invalid and truncated images, large valid
// images, requests over the memory budget or AVIF limit, and client
// cancellations (aborted after a random delay).
//
// Every --sample seconds it records the container's cgroup (memory.current,
// memory.peak, anon, cpu.stat, oom_kill), the server's VmRSS/VmHWM/threads,
// and per-window request stats. Every --idle-every seconds the load pauses for
// --idle-for seconds and the idle memory is recorded. Output in --out:
//   meta.json      host, image, arguments
//   samples.jsonl  one line per sample (raw evidence)
//   summary.md     start/middle/end comparison, idle-memory trend, failures
// Exit code 1 if the container died, was OOM-killed or restarted.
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

const fixtures = one('fixtures');
const image = one('image');
if (!fixtures || !image) throw new Error('--fixtures DIR and --image TAG are required');
const cpus = Number(one('cpus', 1));
const memory = one('memory', '512m');
const hours = Number(one('hours', 6));
const sampleSec = Number(one('sample', 30));
const idleEvery = Number(one('idle-every', 1800));
const idleFor = Number(one('idle-for', 90));
const conns = Number(one('conns', 2 * cpus));
const seed = Number(one('seed', 1));
const outDir = one('out', `soak-${cpus}cpu-${memory}-${Date.now()}`);
const extraEnv = args('env');
const upstreamPort = Number(one('upstream-port', 8766));
const serverPort = Number(one('port', 3100));
const name = `sbsoak-${process.pid}`;

// ── Deterministic request mix ──────────────────────────────────────────────

let rng = seed >>> 0 || 1;
function rand() { // xorshift32
  rng ^= rng << 13; rng >>>= 0;
  rng ^= rng >>> 17;
  rng ^= rng << 5; rng >>>= 0;
  return rng / 2 ** 32;
}
let seq = 0;
const u = (file, key) => encodeURIComponent(`http://127.0.0.1:${upstreamPort}/${file}?k=${key}`);
const miss = () => `m${seq++}`;
// [class, weight, () => { query, accept?, abortAfterMs?, fanout? }]
const MIX = [
  ['thumb', 18, () => ({ q: `url=${u(rand() < 0.5 ? 'large.jpg' : 'medium.jpg', miss())}&w=200&fmt=webp` })],
  ['photo', 12, () => ({ q: `url=${u(['medium.jpg', 'bridge.jpg', 'cat.jpg', 'sunflower.jpg'][Math.floor(rand() * 4)], miss())}&w=1200&fmt=webp` })],
  ['large-downscale', 8, () => ({ q: `url=${u('large.jpg', miss())}&w=1600&fmt=webp` })],
  ['png-alpha', 7, () => ({ q: `url=${u('alpha.png', miss())}&w=800&fmt=png` })],
  ['webp-input', 6, () => ({ q: `url=${u('input.webp', miss())}&w=800&fmt=webp` })],
  ['rotated-cover', 4, () => ({ q: `url=${u('rotated.jpg', miss())}&w=300&h=300&fit=cover&fmt=jpeg` })],
  ['avif', 6, () => ({ q: `url=${u('medium.jpg', miss())}&w=800&fmt=avif` })],
  ['avif-auto', 3, () => ({ q: `url=${u('medium.jpg', miss())}&w=640`, accept: 'image/avif,image/webp,*/*' })],
  ['hit', 16, () => ({ q: `url=${u('medium.jpg', `h${Math.floor(rand() * 16)}`)}&w=800&fmt=webp` })],
  ['stampede', 3, () => ({ q: `url=${u('large.jpg', miss())}&w=1200&fmt=webp`, fanout: 8 })],
  ['invalid', 2, () => ({ q: `url=${u('not-an-image.txt', miss())}&w=400` })],
  ['truncated', 2, () => ({ q: `url=${u('truncated.jpg', miss())}&w=400&fmt=webp` })],
  ['large-valid', 3, () => ({ q: `url=${u('large-progressive.jpg', miss())}&w=2048&fmt=webp` })],
  ['over-limits', 3, () => ({ q: rand() < 0.5 ? `url=${u('bomb-50mp.png', miss())}&w=4096&fmt=webp` : `url=${u('large.jpg', miss())}&fmt=avif` })],
  ['cancelled', 7, () => ({ q: `url=${u('large.jpg', miss())}&w=${rand() < 0.5 ? 1600 : 800}&fmt=${rand() < 0.3 ? 'avif' : 'webp'}`, abortAfterMs: 20 + Math.floor(rand() * 480) })],
];
const totalWeight = MIX.reduce((s, m) => s + m[1], 0);
function pick() {
  let r = rand() * totalWeight;
  for (const m of MIX) { if ((r -= m[1]) < 0) return m; }
  return MIX[0];
}

// ── Upstream ───────────────────────────────────────────────────────────────

function startUpstream() {
  const cache = new Map();
  const generated = {
    'not-an-image.txt': Buffer.from('this is not an image\n'.repeat(100)),
  };
  const large = fs.readFileSync(path.join(fixtures, 'large.jpg'));
  generated['truncated.jpg'] = large.subarray(0, Math.floor(large.length * 0.6));
  const server = http.createServer((req, res) => {
    const file = path.basename(decodeURIComponent((req.url || '/').split('?')[0]));
    let body = generated[file] || cache.get(file);
    if (!body) {
      try { body = fs.readFileSync(path.join(fixtures, file)); } catch { res.writeHead(404); res.end(); return; }
      cache.set(file, body);
    }
    res.writeHead(200, { 'content-type': 'application/octet-stream', 'content-length': body.length });
    res.end(body);
  });
  return new Promise((resolve) => server.listen(upstreamPort, '0.0.0.0', () => resolve(server)));
}

// ── Container and cgroup ───────────────────────────────────────────────────

const sh = (cmd, a, opts = {}) => execFileSync(cmd, a, { encoding: 'utf8', ...opts }).trim();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function cgroupDir(id) {
  for (const d of [`/sys/fs/cgroup/system.slice/docker-${id}.scope`, `/sys/fs/cgroup/docker/${id}`]) {
    if (fs.existsSync(path.join(d, 'memory.current'))) return d;
  }
  throw new Error(`cgroup of container ${id} not found (cgroup v2 and host cgroup access required)`);
}
const readNum = (dir, file) => Number(fs.readFileSync(path.join(dir, file), 'utf8').trim());
function readKv(dir, file) {
  return Object.fromEntries(fs.readFileSync(path.join(dir, file), 'utf8').trim().split('\n').map((l) => {
    const [k, v] = l.split(' ');
    return [k, Number(v)];
  }));
}
function procStatus() {
  try {
    const s = sh('docker', ['exec', name, 'cat', '/proc/1/status']);
    const kb = (k) => Number((s.match(new RegExp(`${k}:\\s+(\\d+)`)) || [])[1] || 0) / 1024;
    return { rssMiB: kb('VmRSS'), hwmMiB: kb('VmHWM'), threads: Number((s.match(/Threads:\s+(\d+)/) || [])[1] || 0) };
  } catch {
    return { rssMiB: null, hwmMiB: null, threads: null };
  }
}
function containerState() {
  try {
    const [running, restarts, oom, exit] = sh('docker', ['inspect', '-f',
      '{{.State.Running}} {{.RestartCount}} {{.State.OOMKilled}} {{.State.ExitCode}}', name]).split(' ');
    return { running: running === 'true', restarts: Number(restarts), oomKilled: oom === 'true', exitCode: Number(exit) };
  } catch {
    return { running: false, restarts: null, oomKilled: null, exitCode: null };
  }
}

// ── Load ───────────────────────────────────────────────────────────────────

const base = `http://127.0.0.1:${serverPort}`;
let window = newWindow();
let paused = false;
let stopping = false;
let inFlight = 0;
function newWindow() { return { n: 0, byClass: {}, statuses: {}, lat: [], errors: 0, aborted: 0, maxInFlight: 0 }; }

function request(q, accept, abortAfterMs) {
  return new Promise((resolve) => {
    const t = performance.now();
    inFlight++;
    window.maxInFlight = Math.max(window.maxInFlight, inFlight);
    let done = false;
    const settle = (r) => {
      if (done) return;
      done = true;
      inFlight--;
      resolve(r);
    };
    const req = http.get(`${base}/image?${q}`, { headers: { accept: accept || 'image/webp,*/*' }, timeout: 120000 }, (res) => {
      res.resume();
      res.on('end', () => settle({ status: res.statusCode, ms: performance.now() - t }));
      res.on('error', () => settle({ status: aborted ? 'aborted' : 'error' }));
    });
    let aborted = false;
    if (abortAfterMs) {
      setTimeout(() => { if (!done) { aborted = true; req.destroy(new Error('client abort')); } }, abortAfterMs).unref();
    }
    req.on('timeout', () => req.destroy(new Error('timeout')));
    req.on('error', () => settle({ status: aborted ? 'aborted' : 'error' }));
  });
}

function record(cls, r) {
  const w = window;
  w.n++;
  const c = (w.byClass[cls] ||= {});
  c[r.status] = (c[r.status] || 0) + 1;
  w.statuses[r.status] = (w.statuses[r.status] || 0) + 1;
  if (r.status === 'aborted') w.aborted++;
  else if (r.status === 'error') w.errors++;
  else if (r.status === 200 && cls !== 'stampede') w.lat.push(r.ms);
}

async function worker() {
  while (!stopping) {
    if (paused) { await sleep(200); continue; }
    const [cls, , make] = pick();
    const { q, accept, abortAfterMs, fanout } = make();
    if (fanout) {
      const rs = await Promise.all(Array.from({ length: fanout }, () => request(q, accept)));
      rs.forEach((r) => record(cls, r));
    } else {
      const r = await request(q, accept, abortAfterMs);
      record(cls, r);
      if (r.status === 'error') await sleep(100); // container gone or refusing: do not spin
    }
  }
}

// ── Sampling ───────────────────────────────────────────────────────────────

const pct = (a, p) => (a.length ? a[Math.min(a.length - 1, Math.floor(p * a.length))] : null);
let lastCpu = null;
let lastSampleAt = null;
function sample(dir, t0, phase) {
  const w = window;
  window = newWindow();
  w.lat.sort((a, b) => a - b);
  const now = Date.now();
  const s = { t: (now - t0) / 1000, seconds: (now - (lastSampleAt ?? t0)) / 1000, phase };
  lastSampleAt = now;
  try {
    s.memCurrentMiB = readNum(dir, 'memory.current') / 2 ** 20;
    s.memPeakMiB = readNum(dir, 'memory.peak') / 2 ** 20;
    s.anonMiB = readKv(dir, 'memory.stat').anon / 2 ** 20;
    const cpu = readKv(dir, 'cpu.stat').usage_usec;
    s.cpuUsec = cpu - (lastCpu ?? cpu);  // CPU used during this sample window
    lastCpu = cpu;
    s.oomKills = readKv(dir, 'memory.events').oom_kill || 0;
  } catch { s.cgroupGone = true; }
  Object.assign(s, procStatus(), containerState());
  Object.assign(s, {
    requests: w.n, statuses: w.statuses, byClass: w.byClass, errors: w.errors, aborted: w.aborted,
    ok: w.lat.length, p50: pct(w.lat, 0.5), p95: pct(w.lat, 0.95), p99: pct(w.lat, 0.99), maxInFlight: w.maxInFlight,
  });
  return s;
}

// ── Summary ────────────────────────────────────────────────────────────────

function summarize(samples, meta) {
  const load = samples.filter((s) => s.phase === 'load' && s.requests > 0);
  const idle = samples.filter((s) => s.phase === 'idle-end');
  const f = (v, d = 0) => (v == null || Number.isNaN(v) ? 'n/a' : v.toFixed(d));
  const thirds = [0, 1, 2].map((i) => load.slice(Math.floor((i * load.length) / 3), Math.floor(((i + 1) * load.length) / 3)));
  const agg = (ss) => {
    const sum = (k) => ss.reduce((a, s) => a + (s[k] || 0), 0);
    const st = {};
    ss.forEach((s) => Object.entries(s.statuses).forEach(([k, v]) => { st[k] = (st[k] || 0) + v; }));
    const secs = sum('seconds') || 1;
    const mean = (k) => (ss.length ? sum(k) / ss.length : null);
    const max = (k) => Math.max(...ss.map((s) => s[k] ?? -Infinity));
    return {
      reqPerSec: sum('ok') / secs, p50: mean('p50'), p95: mean('p95'), p99: max('p99'),
      memMean: mean('memCurrentMiB'), memMax: max('memCurrentMiB'), rssMax: max('rssMiB'),
      cpuCores: sum('cpuUsec') / 1e6 / secs, statuses: st, maxInFlight: max('maxInFlight'),
    };
  };
  // Least-squares slope, MiB per hour.
  const slope = (pts) => {
    if (pts.length < 2) return null;
    const n = pts.length, mx = pts.reduce((a, p) => a + p[0], 0) / n, my = pts.reduce((a, p) => a + p[1], 0) / n;
    const num = pts.reduce((a, p) => a + (p[0] - mx) * (p[1] - my), 0);
    const den = pts.reduce((a, p) => a + (p[0] - mx) ** 2, 0);
    return den ? (num / den) * 3600 : null;
  };
  const last = samples[samples.length - 1] || {};
  const lines = [
    `# Soak: ${meta.image} at ${cpus} vCPU / ${memory}, ${f(meta.elapsedHours, 2)} h`,
    '',
    `Host: ${meta.host.cpu} x${meta.host.cpus}, ${meta.host.memGiB} GiB, ${meta.host.os}, Docker ${meta.host.docker}. Image ${meta.imageId}.`,
    `Load: ${conns} connections, seed ${seed}, sample ${sampleSec} s, idle ${idleFor} s every ${idleEvery} s. Env: ${extraEnv.join(' ') || '(defaults)'}.`,
    '',
    '| part | req/s (200) | p50 ms | p95 ms | p99 max ms | mean mem MiB | max mem MiB | max RSS MiB | CPU cores | max in-flight | statuses |',
    '|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|',
    ...['start', 'middle', 'end'].map((label, i) => {
      const a = agg(thirds[i]);
      const st = Object.entries(a.statuses).map(([k, v]) => `${k}×${v}`).join(' ');
      return `| ${label} | ${f(a.reqPerSec, 2)} | ${f(a.p50)} | ${f(a.p95)} | ${f(a.p99)} | ${f(a.memMean)} | ${f(a.memMax)} | ${f(a.rssMax)} | ${f(a.cpuCores, 2)} | ${a.maxInFlight} | ${st} |`;
    }),
    '',
    `Idle memory (end of each idle phase), MiB: ${idle.map((s) => `${f(s.memCurrentMiB)}/${f(s.rssMiB)} RSS`).join(', ') || 'none'}.`,
    `Idle trend: cgroup ${f(slope(idle.map((s) => [s.t, s.memCurrentMiB])), 1)} MiB/h, RSS ${f(slope(idle.map((s) => [s.t, s.rssMiB])), 1)} MiB/h (least squares over ${idle.length} idle points).`,
    `Under-load trend of per-sample memory: ${f(slope(load.map((s) => [s.t, s.memCurrentMiB])), 1)} MiB/h.`,
    `cgroup peak: ${f(last.memPeakMiB)} MiB. OOM kills: ${last.oomKills ?? 'n/a'}. Container running at end: ${last.running}, restarts ${last.restarts}, OOMKilled ${last.oomKilled}.`,
    '',
    'Raw samples: samples.jsonl. A trend is not a leak by itself: compare the idle points, and investigate any sustained growth.',
  ];
  return lines.join('\n');
}

// ── Main ───────────────────────────────────────────────────────────────────

async function main() {
  fs.mkdirSync(outDir, { recursive: true });
  const upstream = await startUpstream();
  try { sh('docker', ['rm', '-f', name], { stdio: 'ignore' }); } catch { /* none */ }
  const env = ['-e', `PORT=${serverPort}`, '-e', 'ALLOW_PRIVATE_NETWORKS=true'];
  for (const kv of extraEnv) env.push('-e', kv);
  const id = sh('docker', ['run', '-d', '--name', name, '--network', 'host', '--restart', 'no',
    '--cpus', String(cpus), '--memory', memory, '--memory-swap', memory, ...env, image]);
  const dir = cgroupDir(id);
  for (let i = 0; i < 120; i++) {
    try { await fetch(`${base}/health`); break; } catch { await sleep(250); }
  }
  const meta = {
    started: new Date().toISOString(), image, imageId: sh('docker', ['inspect', '-f', '{{.Image}}', name]),
    args: process.argv.slice(2), cpus, memory, hours, sampleSec, idleEvery, idleFor, conns, seed,
    host: {
      cpu: os.cpus()[0]?.model, cpus: os.cpus().length, memGiB: (os.totalmem() / 2 ** 30).toFixed(1),
      os: `${os.type()} ${os.release()}`, docker: sh('docker', ['version', '-f', '{{.Server.Version}}']),
    },
    startupLog: sh('docker', ['logs', name], { stdio: ['ignore', 'pipe', 'pipe'] }).split('\n').slice(0, 10),
  };
  fs.writeFileSync(path.join(outDir, 'meta.json'), JSON.stringify(meta, null, 2));
  const samplesFile = fs.createWriteStream(path.join(outDir, 'samples.jsonl'));
  const samples = [];
  const push = (s) => { samples.push(s); samplesFile.write(`${JSON.stringify(s)}\n`); };

  const t0 = Date.now();
  lastCpu = readKv(dir, 'cpu.stat').usage_usec;
  lastSampleAt = t0;
  const end = t0 + hours * 3600 * 1000;
  const workers = Array.from({ length: conns }, worker);
  let nextIdle = t0 + idleEvery * 1000;
  let died = false;
  const onSignal = () => { stopping = true; };
  process.on('SIGINT', onSignal);
  process.on('SIGTERM', onSignal);

  while (!stopping && Date.now() < end) {
    await sleep(sampleSec * 1000);
    const s = sample(dir, t0, 'load');
    push(s);
    console.error(`[${(s.t / 3600).toFixed(2)} h] ${s.requests} req, ok ${s.ok}, p95 ${s.p95?.toFixed(0)} ms, mem ${s.memCurrentMiB?.toFixed(0)} MiB, rss ${s.rssMiB?.toFixed(0)} MiB, oom ${s.oomKills}, running ${s.running}`);
    if (!s.running || s.oomKilled || (s.restarts ?? 0) > 0 || s.cgroupGone) { died = true; break; }
    if (Date.now() >= nextIdle && Date.now() + idleFor * 1000 < end) {
      paused = true;
      while (inFlight > 0) await sleep(100);
      await sleep(idleFor * 1000);
      push(sample(dir, t0, 'idle-end'));
      paused = false;
      nextIdle = Date.now() + idleEvery * 1000;
    }
  }
  stopping = true;
  await Promise.race([Promise.all(workers), sleep(130000)]);
  // Final idle reading.
  if (!died) {
    await sleep(idleFor * 1000);
    push(sample(dir, t0, 'idle-end'));
  }
  meta.elapsedHours = (Date.now() - t0) / 3.6e6;
  meta.died = died;
  try { meta.logTail = sh('docker', ['logs', '--tail', '20', name], { stdio: ['ignore', 'pipe', 'pipe'] }).split('\n'); } catch { /* gone */ }
  fs.writeFileSync(path.join(outDir, 'meta.json'), JSON.stringify(meta, null, 2));
  samplesFile.end();
  const summary = summarize(samples, meta);
  fs.writeFileSync(path.join(outDir, 'summary.md'), `${summary}\n`);
  console.log(summary);
  try { sh('docker', ['rm', '-f', name]); } catch { /* gone */ }
  upstream.close();
  const last = samples[samples.length - 1] || {};
  process.exit(died || (last.oomKills ?? 0) > 0 ? 1 : 0);
}

main().catch((e) => {
  console.error(e);
  try { sh('docker', ['rm', '-f', name]); } catch { /* none */ }
  process.exit(1);
});
