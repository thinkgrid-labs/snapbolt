#!/usr/bin/env node
// Package distribution smoke test: pack both npm packages, install the tarballs
// into a fresh project, and exercise every advertised integration from there.
//
//   node scripts/pack-smoke.mjs [--next] [--keep]
//
// Prerequisites: packages/snapbolt built (`npm run build -w @thinkgrid/snapbolt`)
// and the native addon built for this platform (`npm run build -w @thinkgrid/snapbolt-cli`).
//   --next   also build and run a minimal Next.js app against the tarballs (slow)
//   --keep   keep the temp project for inspection
import { execFile, execFileSync, spawn } from 'node:child_process';
import { promisify } from 'node:util';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const fixtures = path.join(repo, 'packages', 'server', 'tests', 'fixtures');
const withNext = process.argv.includes('--next');
const keep = process.argv.includes('--keep');
const isWin = process.platform === 'win32';
const npm = isWin ? 'npm.cmd' : 'npm';

const results = [];
function check(name, fn) {
  return Promise.resolve()
    .then(fn)
    .then(
      (detail) => results.push({ name, ok: true, detail }),
      (e) => results.push({ name, ok: false, detail: String(e && e.stack ? e.stack : e) }),
    );
}
function run(cmd, args, cwd, extraEnv = {}) {
  return execFileSync(cmd, args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, ...extraEnv },
    // Windows needs a shell only for .cmd shims (npm.cmd, node_modules/.bin/*.cmd).
    // Never for node itself: cmd.exe would mangle multi-line `-e` scripts.
    shell: isWin && /\.cmd$/i.test(cmd),
  });
}
function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'snapbolt-pack-')));
const app = path.join(tmp, 'app');
fs.mkdirSync(app);

// 1. Pack
const tarballs = {};
for (const ws of ['@thinkgrid/snapbolt', '@thinkgrid/snapbolt-cli']) {
  const out = run(npm, ['pack', '-w', ws, '--pack-destination', tmp, '--json'], repo);
  const info = JSON.parse(out)[0];
  tarballs[ws] = path.join(tmp, info.filename);
  console.log(`packed ${info.filename} (${info.files.length} files, ${(info.size / 1024).toFixed(0)} KB)`);
}

// 2. Install into a fresh project (as a user would)
fs.writeFileSync(path.join(app, 'package.json'), JSON.stringify({ name: 'pack-smoke', private: true, type: 'module' }, null, 2));
run(npm, ['install', '--no-audit', '--no-fund', '--loglevel=error', tarballs['@thinkgrid/snapbolt-cli'], tarballs['@thinkgrid/snapbolt'], 'react@19', 'react-dom@19', 'vite@6'], app);
for (const ws of Object.keys(tarballs)) {
  // npm drops a package silently when a peer range does not match; fail loudly instead.
  assert(fs.existsSync(path.join(app, 'node_modules', ...ws.split('/'), 'package.json')), `${ws} was not installed`);
}
fs.mkdirSync(path.join(app, 'img'));
fs.mkdirSync(path.join(app, 'assets'));
for (const f of ['gradient.jpg', 'alpha.png']) fs.copyFileSync(path.join(fixtures, f), path.join(app, 'img', f));
fs.copyFileSync(path.join(fixtures, 'gradient.png'), path.join(app, 'assets', 'gradient.png'));

const nodeEval = (code) => run(process.execPath, ['--input-type=module', '-e', code], app);
// Async variant: the parent's event loop must keep running (e.g. to serve an upstream).
const nodeEvalAsync = async (code) =>
  (await promisify(execFile)(process.execPath, ['--input-type=module', '-e', code], { cwd: app, encoding: 'utf8' })).stdout;

// 3. Checks
await check('native addon loads and optimize() encodes WebP', () => {
  const out = nodeEval(`
    import { optimize } from '@thinkgrid/snapbolt-cli';
    import fs from 'node:fs';
    const r = await optimize(fs.readFileSync('img/gradient.jpg'), { format: 'webp', width: 100 });
    console.log(JSON.stringify({ mime: r.mime, w: r.width, h: r.height, magic: r.data.subarray(8, 12).toString() }));`);
  const r = JSON.parse(out);
  assert(r.mime === 'image/webp' && r.magic === 'WEBP' && r.w === 100 && r.h === 75, out);
  return out.trim();
});

await check('presets export', () => {
  const out = nodeEval(`import { resolvePreset } from '@thinkgrid/snapbolt-cli/presets'; console.log(JSON.stringify(resolvePreset('thumbnail')));`);
  assert(JSON.parse(out).fit === 'cover', out);
  return out.trim();
});

await check('CLI bin: scan --json converts and reports', () => {
  const bin = path.join(app, 'node_modules', '.bin', isWin ? 'snapbolt-cli.cmd' : 'snapbolt-cli');
  const out = run(bin, ['scan', 'img', '--json', '--format', 'avif', '--width', '64'], app);
  const report = JSON.parse(out);
  assert(report.summary.converted === 2 && report.summary.failed === 0, JSON.stringify(report.summary));
  assert(fs.existsSync(path.join(app, 'img', 'gradient.avif')), 'gradient.avif missing');
  return JSON.stringify(report.summary);
});

await check('Next.js handler via @thinkgrid/snapbolt/handler', async () => {
  const upstream = http.createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'image/png' });
    res.end(fs.readFileSync(path.join(fixtures, 'alpha.png')));
  });
  await new Promise((r) => upstream.listen(0, '127.0.0.1', r));
  const port = upstream.address().port;
  try {
    const out = await nodeEvalAsync(`
      import { createImageHandler } from '@thinkgrid/snapbolt/handler';
      const GET = createImageHandler({ allowPrivateNetworks: true, origin: 'http://127.0.0.1:${port}/' });
      const res = await GET(new Request('http://app/api/image?url=/a.png&w=40&fmt=webp'));
      const blocked = await createImageHandler({})(new Request('http://app/api/image?url=' + encodeURIComponent('http://127.0.0.1:${port}/a.png')));
      console.log(JSON.stringify({ status: res.status, type: res.headers.get('content-type'), blocked: blocked.status }));`);
    const r = JSON.parse(out);
    assert(r.status === 200 && r.type === 'image/webp' && r.blocked === 403, out);
    return out.trim();
  } finally {
    upstream.close();
  }
});

await check('ESM entry points resolve (hook, SmartImage, WASM export)', () => {
  const out = nodeEval(`
    const a = await import('@thinkgrid/snapbolt');
    const b = await import('@thinkgrid/snapbolt/image');
    const c = await import('@thinkgrid/snapbolt/browser');
    console.log([typeof a.useImageOptimizer, typeof a.SmartImage, typeof b.default, typeof c.optimize_image].join(','));`);
  assert(out.trim() === 'function,function,function,function', out);
  return out.trim();
});

await check('Vite build: plugin + React hook + WASM export', () => {
  fs.writeFileSync(path.join(app, 'index.html'), '<!doctype html><div id="root"></div><script type="module" src="/main.jsx"></script>');
  fs.writeFileSync(
    path.join(app, 'main.jsx'),
    `import React from 'react';
     import { createRoot } from 'react-dom/client';
     import { useImageOptimizer, SnapboltProvider } from '@thinkgrid/snapbolt';
     import SmartImage from '@thinkgrid/snapbolt/image';
     import init, { optimize_image } from '@thinkgrid/snapbolt/browser';
     import hero from './assets/gradient.png?snapbolt&w=120&format=webp';
     function App() {
       const { optimizedUrl } = useImageOptimizer(hero, { width: 60 });
       return <SnapboltProvider><SmartImage src={optimizedUrl || hero} alt="" width={60} /></SnapboltProvider>;
     }
     init().then(() => console.log(typeof optimize_image));
     createRoot(document.getElementById('root')).render(<App />);`,
  );
  fs.writeFileSync(
    path.join(app, 'vite.config.js'),
    `import snapbolt from '@thinkgrid/snapbolt-cli/vite';
     export default { plugins: [snapbolt()], logLevel: 'warn', build: { assetsInlineLimit: 0 } };`,
  );
  run(process.execPath, [path.join(app, 'node_modules', 'vite', 'bin', 'vite.js'), 'build'], app);
  const assets = fs.readdirSync(path.join(app, 'dist', 'assets'));
  assert(assets.some((f) => /^gradient-.*\.webp$/.test(f)), `no emitted WebP: ${assets}`);
  assert(assets.some((f) => f.endsWith('.wasm')), `no .wasm asset for the WASM export: ${assets}`);
  return assets.join(', ');
});

if (withNext) {
  await check('Next.js standalone build + /api/image (installed tarballs)', async () => {
    const nextApp = path.join(tmp, 'next');
    fs.mkdirSync(path.join(nextApp, 'app', 'api', 'image'), { recursive: true });
    fs.mkdirSync(path.join(nextApp, 'public'));
    fs.copyFileSync(path.join(fixtures, 'gradient.jpg'), path.join(nextApp, 'public', 'hero.jpg'));
    fs.writeFileSync(path.join(nextApp, 'package.json'), JSON.stringify({ name: 'next-smoke', private: true }, null, 2));
    run(npm, ['install', '--no-audit', '--no-fund', '--loglevel=error', tarballs['@thinkgrid/snapbolt-cli'], tarballs['@thinkgrid/snapbolt'], 'next@15', 'react@19', 'react-dom@19'], nextApp);
    // Same config as examples/deploy/nextjs-standalone: the tracing include ships the native addon.
    fs.writeFileSync(
      path.join(nextApp, 'next.config.mjs'),
      `export default {
        output: 'standalone',
        transpilePackages: ['@thinkgrid/snapbolt'],
        serverExternalPackages: ['@thinkgrid/snapbolt-cli'],
        outputFileTracingIncludes: { '/api/image': ['./node_modules/@thinkgrid/snapbolt-cli/**/*'] },
      };`,
    );
    fs.writeFileSync(path.join(nextApp, 'app', 'api', 'image', 'route.js'), `export { GET } from '@thinkgrid/snapbolt/handler';`);
    fs.writeFileSync(path.join(nextApp, 'app', 'providers.jsx'), `'use client';\nimport { SnapboltProvider } from '@thinkgrid/snapbolt';\nexport default function P({ children }) { return <SnapboltProvider serverUrl="/api">{children}</SnapboltProvider>; }`);
    fs.writeFileSync(path.join(nextApp, 'app', 'layout.jsx'), `import P from './providers';\nexport default function L({ children }) { return <html><body><P>{children}</P></body></html>; }`);
    fs.writeFileSync(path.join(nextApp, 'app', 'page.jsx'), `import SmartImage from '@thinkgrid/snapbolt/image';\nexport default function Page() { return <SmartImage src="/hero.jpg" alt="Hero" width={320} height={240} priority />; }`);
    run(process.execPath, [path.join(nextApp, 'node_modules', 'next', 'dist', 'bin', 'next'), 'build'], nextApp, { NEXT_TELEMETRY_DISABLED: '1' });
    const port = 3000 + Math.floor(Math.random() * 1000);
    // Run the traced standalone output (what a Docker image ships), not `next start`.
    const standalone = path.join(nextApp, '.next', 'standalone');
    fs.cpSync(path.join(nextApp, 'public'), path.join(standalone, 'public'), { recursive: true });
    fs.cpSync(path.join(nextApp, '.next', 'static'), path.join(standalone, '.next', 'static'), { recursive: true });
    assert(
      fs.existsSync(path.join(standalone, 'node_modules', '@thinkgrid', 'snapbolt-cli', 'index.js')),
      'standalone output is missing @thinkgrid/snapbolt-cli',
    );
    const server = spawn(process.execPath, [path.join(standalone, 'server.js')], {
      cwd: standalone,
      env: { ...process.env, PORT: String(port), HOSTNAME: '127.0.0.1', NEXT_TELEMETRY_DISABLED: '1', SNAPBOLT_ORIGIN: `http://127.0.0.1:${port}/`, SNAPBOLT_ALLOW_PRIVATE_NETWORKS: 'true' },
      stdio: 'ignore',
    });
    try {
      let page = null;
      for (let i = 0; i < 60 && !page; i++) {
        await new Promise((r) => setTimeout(r, 500));
        page = await fetch(`http://127.0.0.1:${port}/`).then((r) => r.text()).catch(() => null);
      }
      assert(page && page.includes('rel="preload"'), 'page did not render a preload link');
      const img = await fetch(`http://127.0.0.1:${port}/api/image?url=/hero.jpg&w=160&q=75&fmt=auto`);
      const body = Buffer.from(await img.arrayBuffer());
      assert(img.status === 200 && body.subarray(8, 12).toString() === 'WEBP', `api/image ${img.status} ${img.headers.get('content-type')}`);
      return `page preload ok; /api/image → ${img.headers.get('content-type')} ${body.length} B`;
    } finally {
      server.kill();
    }
  });
}

// 4. Report
let failed = 0;
for (const r of results) {
  console.log(`${r.ok ? 'PASS' : 'FAIL'}  ${r.name}${r.detail ? `\n      ${r.detail.split('\n').join('\n      ')}` : ''}`);
  if (!r.ok) failed++;
}
console.log(`\n${results.length - failed}/${results.length} passed on ${process.platform}-${process.arch}, Node ${process.version}`);
if (!keep) fs.rmSync(tmp, { recursive: true, force: true });
else console.log(`kept ${tmp}`);
process.exit(failed ? 1 : 0);
