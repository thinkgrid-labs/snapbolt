// HTTP-level benchmark: snapbolt-server vs imgproxy (or either alone).
//
//   node http.mjs --target snapbolt=http://127.0.0.1:3000 [--target imgproxy=http://127.0.0.1:8080]
//                 [--container snapbolt=sb-bench] [--container imgproxy=imgproxy-bench]
//                 [--pid snapbolt=12345] [--duration 30] [--connections 8] [--json out.json]
//
// Method
//   - A local upstream (this script) serves the corpus on 127.0.0.1:<port>.
//   - Every request asks for a *different* source URL (?v=<n>), so neither server
//     can answer from its cache: each request is fetch + decode + resize + encode.
//   - Same operation for both: fit inside 1200 px wide, quality 80, WebP.
//   - Load: autocannon, fixed connections and duration, after a 5 s warm-up.
//   - Resources: `docker stats` per container (or `ps` per pid) sampled once a second;
//     reports mean CPU % and peak memory. Run both servers with the same limits.
import autocannon from 'autocannon';
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
import { ensureCorpus } from './corpus.mjs';

function args(name) {
  const out = [];
  process.argv.forEach((a, i) => { if (a === `--${name}`) out.push(process.argv[i + 1]); });
  return out;
}
const one = (name, fallback) => args(name)[0] ?? fallback;
const pairs = (name) => Object.fromEntries(args(name).map((s) => s.split(/=(.*)/s).slice(0, 2)));

const targets = pairs('target');
const containers = pairs('container');
const pids = pairs('pid');
const duration = Number(one('duration', 30));
const connections = Number(one('connections', 8));
const upstreamPort = Number(one('upstream-port', 8765));

const URL_BUILDERS = {
  snapbolt: (base, src) => `${base}/image?url=${encodeURIComponent(src)}&w=1200&q=80&fmt=webp`,
  imgproxy: (base, src) => `${base}/insecure/rs:fit:1200:0:0/q:80/plain/${encodeURIComponent(src)}@webp`,
};

function startUpstream(files) {
  const bodies = files.map((f) => fs.readFileSync(f));
  const server = http.createServer((req, res) => {
    const name = decodeURIComponent((req.url || '/').split('?')[0].slice(1));
    const i = files.findIndex((f) => path.basename(f) === name);
    if (i < 0) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { 'content-type': 'image/jpeg', 'content-length': bodies[i].length });
    res.end(bodies[i]);
  });
  return new Promise((resolve) => server.listen(upstreamPort, '127.0.0.1', () => resolve(server)));
}

function sampleResources(name) {
  const samples = [];
  let stop;
  if (containers[name]) {
    const proc = spawn('docker', ['stats', '--format', '{{.CPUPerc}};{{.MemUsage}}', containers[name]]);
    proc.stdout.on('data', (d) => {
      for (const line of d.toString().split('\n')) {
        // eslint-disable-next-line no-control-regex
        const m = line.replace(/\x1b\[[0-9;]*[A-Za-z]/g, '').match(/([\d.]+)%;([\d.]+)(KiB|MiB|GiB)/);
        if (!m) continue;
        const scale = { KiB: 1 / 1024, MiB: 1, GiB: 1024 }[m[3]];
        samples.push({ cpu: Number(m[1]), memMiB: Number(m[2]) * scale });
      }
    });
    stop = () => proc.kill();
  } else if (pids[name]) {
    const timer = setInterval(() => {
      try {
        const [rss, cpu] = execFileSync('ps', ['-o', 'rss=,%cpu=', '-p', pids[name]]).toString().trim().split(/\s+/);
        samples.push({ cpu: Number(cpu), memMiB: Number(rss) / 1024 });
      } catch { /* process gone */ }
    }, 1000);
    stop = () => clearInterval(timer);
  } else {
    stop = () => {};
  }
  return () => {
    stop();
    if (!samples.length) return { meanCpuPercent: null, peakMemMiB: null };
    return {
      meanCpuPercent: samples.reduce((a, s) => a + s.cpu, 0) / samples.length,
      peakMemMiB: Math.max(...samples.map((s) => s.memMiB)),
    };
  };
}

async function load(name, base, files, seconds) {
  let n = 0;
  const sources = files.map((f) => path.basename(f));
  const builder = URL_BUILDERS[name];
  const instance = autocannon({
    url: base,
    connections,
    duration: seconds,
    requests: [{
      setupRequest: (req) => {
        const src = `http://127.0.0.1:${upstreamPort}/${sources[n % sources.length]}?v=${n}`;
        n++;
        req.path = builder('', src);
        return req;
      },
    }],
  });
  return new Promise((resolve, reject) => {
    instance.on('done', resolve);
    instance.on('error', reject);
  });
}

async function main() {
  if (!Object.keys(targets).length) throw new Error('pass at least one --target name=url');
  const files = await ensureCorpus();
  const upstream = await startUpstream(files);
  const results = [];
  for (const [name, base] of Object.entries(targets)) {
    if (!URL_BUILDERS[name]) throw new Error(`unknown target ${name}`);
    // Sanity check: the endpoint must return a WebP.
    const probe = await fetch(URL_BUILDERS[name](base, `http://127.0.0.1:${upstreamPort}/${path.basename(files[0])}?probe`));
    const type = probe.headers.get('content-type');
    if (!probe.ok || !String(type).includes('webp')) throw new Error(`${name}: probe returned ${probe.status} ${type}`);
    await load(name, base, files, 5); // warm-up
    const finish = sampleResources(name);
    const r = await load(name, base, files, duration);
    const res = finish();
    results.push({
      target: name,
      requests: r.requests.total,
      non2xx: r.non2xx,
      errors: r.errors,
      throughput: r.requests.average,
      p50: r.latency.p50,
      p90: r.latency.p90,
      p99: r.latency.p99,
      ...res,
    });
  }
  upstream.close();

  const env = {
    date: new Date().toISOString(),
    platform: `${os.platform()} ${os.arch()}`,
    cpu: `${os.cpus()[0]?.model} x${os.cpus().length}`,
    duration,
    connections,
    operation: 'fit inside 1200px, q80, WebP, unique source URL per request',
  };
  const f = (v, d = 0) => (v == null ? 'n/a' : v.toFixed(d));
  console.log(`\nEnvironment: ${JSON.stringify(env)}\n`);
  console.log('| Server | req/s | p50 ms | p90 ms | p99 ms | non-2xx | errors | mean CPU % | peak mem MiB |');
  console.log('|---|---:|---:|---:|---:|---:|---:|---:|---:|');
  for (const r of results) {
    console.log(`| ${r.target} | ${f(r.throughput, 2)} | ${f(r.p50)} | ${f(r.p90)} | ${f(r.p99)} | ${r.non2xx} | ${r.errors} | ${f(r.meanCpuPercent)} | ${f(r.peakMemMiB)} |`);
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
