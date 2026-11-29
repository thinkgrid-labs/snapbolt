// Integration tests for the Node.js image handler: real native addon, real
// upstream HTTP server on 127.0.0.1. Run with `node --test test/` after
// `npm run build` (the addon must be built for this platform).

"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const http = require("node:http");
const fs = require("node:fs");
const path = require("node:path");
const zlib = require("node:zlib");

const { createImageHandler, isForbiddenAddress, sniffMime } = require("../handler.js");

const FIXTURES = path.join(__dirname, "..", "..", "server", "tests", "fixtures");
const GRADIENT_JPG = fs.readFileSync(path.join(FIXTURES, "gradient.jpg")); // 320x240
const ALPHA_PNG = fs.readFileSync(path.join(FIXTURES, "alpha.png")); // 160x120 RGBA

function crc32(buf) {
  let c = ~0;
  for (const b of buf) {
    c ^= b;
    for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
  }
  return ~c >>> 0;
}

function chunk(type, data = Buffer.alloc(0)) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const td = Buffer.concat([Buffer.from(type, "latin1"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(td));
  return Buffer.concat([len, td, crc]);
}

/** PNG header claiming 100000x100000 with no pixel data. */
function pngBomb() {
  return pngHeader(100000, 100000);
}

/** PNG header claiming `w`x`h` with no pixel data. */
function pngHeader(w, h) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", zlib.deflateSync(Buffer.alloc(0))),
    chunk("IEND"),
  ]);
}

let upstream;
let port;
let hits = 0;

test.before(async () => {
  upstream = http.createServer((req, res) => {
    const send = (type, body) => {
      res.writeHead(200, { "content-type": type, "content-length": body.length });
      res.end(body);
    };
    const redirect = (to) => {
      res.writeHead(302, { location: to });
      res.end();
    };
    switch (req.url) {
      case "/gradient.jpg":
        hits++;
        return setTimeout(() => send("image/jpeg", GRADIENT_JPG), 50);
      case "/alpha.png":
        return send("image/png", ALPHA_PNG);
      case "/bomb.png":
        return send("image/png", pngBomb());
      case "/avif-huge.png":
        return send("image/png", pngHeader(4000, 3000));
      case "/text":
        return send("text/plain", Buffer.from("hello"));
      case "/big":
        return send("image/png", Buffer.alloc(2 * 1024 * 1024));
      case "/big-chunked": {
        res.writeHead(200, { "content-type": "image/png" });
        for (let i = 0; i < 64; i++) res.write(Buffer.alloc(64 * 1024));
        return res.end();
      }
      case "/missing":
        res.writeHead(404);
        return res.end();
      case "/slow":
        return setTimeout(() => send("image/jpeg", GRADIENT_JPG), 3000);
      case "/redirect-same":
        return redirect(`http://localhost:${port}/alpha.png`);
      case "/redirect-other":
        return redirect(`http://127.0.0.1:${port}/alpha.png`);
      case "/redirect-metadata":
        return redirect("http://169.254.169.254/latest/meta-data/");
      case "/redirect-loop":
        return redirect(`http://localhost:${port}/redirect-loop`);
      default:
        res.writeHead(404);
        res.end();
    }
  });
  await new Promise((r) => upstream.listen(0, "127.0.0.1", r));
  port = upstream.address().port;
});

test.after(() => {
  upstream.closeAllConnections?.();
  upstream.close();
});

const up = (p) => `http://127.0.0.1:${port}${p}`;
const upLocalhost = (p) => `http://localhost:${port}${p}`;
const call = (handler, query, headers = {}) =>
  handler(new Request(`http://app.test/api/image?${new URLSearchParams(query)}`, { headers }));

// Development-style handler: the upstream is on loopback.
const dev = (opts = {}) => createImageHandler({ allowedDomains: [], allowPrivateNetworks: true, ...opts });

test("every format returns matching bytes and Content-Type", async () => {
  const h = dev();
  for (const [fmt, mime] of [
    ["webp", "image/webp"],
    ["auto", "image/webp"],
    ["jpeg", "image/jpeg"],
    ["png", "image/png"],
    ["avif", "image/avif"],
  ]) {
    const res = await call(h, { url: up("/alpha.png"), w: "64", fmt });
    assert.equal(res.status, 200, fmt);
    assert.equal(res.headers.get("content-type"), mime, fmt);
    assert.equal(res.headers.get("x-content-type-options"), "nosniff");
    assert.equal(sniffMime(Buffer.from(await res.arrayBuffer())), mime, fmt);
  }
});

test("ETag, conditional requests and Cache-Control", async () => {
  const h = dev({ cacheMaxAge: 600 });
  const q = { url: up("/alpha.png"), w: "40", fmt: "png" };
  const first = await call(h, q);
  const etag = first.headers.get("etag");
  assert.match(etag, /^"[0-9a-f]{32}"$/);
  assert.equal(first.headers.get("cache-control"), "public, max-age=600");
  const again = await call(h, q, { "if-none-match": etag });
  assert.equal(again.status, 304);
  assert.equal(again.headers.get("etag"), etag);
  const other = await call(h, q, { "if-none-match": '"nope"' });
  assert.equal(other.status, 200);
});

test("concurrent identical requests share one upstream fetch", async () => {
  const h = dev();
  const before = hits;
  const results = await Promise.all(
    Array.from({ length: 8 }, () => call(h, { url: up("/gradient.jpg"), w: "50", fmt: "png" })),
  );
  for (const r of results) assert.equal(r.status, 200);
  assert.equal(hits - before, 1);
});

test("invalid parameters are 400 with no-store", async () => {
  const h = dev();
  const url = up("/alpha.png");
  for (const q of [
    {},
    { url: "" },
    { url: "not a url" },
    { url, w: "0" },
    { url, w: "99999" },
    { url, w: "12px" },
    { url, q: "0" },
    { url, q: "101" },
    { url, fmt: "gif" },
  ]) {
    const res = await call(h, q);
    assert.equal(res.status, 400, JSON.stringify(q));
    assert.equal(res.headers.get("cache-control"), "no-store");
  }
});

test("private destinations are refused by default", async () => {
  const h = createImageHandler({ allowedDomains: [], allowPrivateNetworks: false });
  const before = hits;
  for (const url of [
    up("/gradient.jpg"),
    upLocalhost("/gradient.jpg"),
    `http://[::1]:${port}/gradient.jpg`,
    `http://[::ffff:127.0.0.1]:${port}/gradient.jpg`,
    `http://0x7f000001:${port}/gradient.jpg`,
    "http://169.254.169.254/latest/meta-data/",
    "http://10.1.2.3/",
    "http://[fd00::1]/",
  ]) {
    const res = await call(h, { url });
    assert.equal(res.status, 403, url);
    const body = await res.text();
    assert.ok(!body.includes(String(port)), `error leaks address: ${body}`);
  }
  assert.equal(hits, before);
});

test("non-http schemes and credentials are rejected", async () => {
  const h = dev();
  for (const url of ["file:///etc/passwd", "ftp://example.com/a.png", "data:image/png;base64,AA==", "http://u:p@example.com/a.png"]) {
    const res = await call(h, { url });
    assert.equal(res.status, 400, url);
  }
});

test("redirects are re-validated against allowlist and address policy", async () => {
  const h = dev({ allowedDomains: ["localhost"] });
  assert.equal((await call(h, { url: upLocalhost("/redirect-same"), fmt: "png" })).status, 200);
  assert.equal((await call(h, { url: upLocalhost("/redirect-other") })).status, 403);
  assert.equal((await call(h, { url: upLocalhost("/redirect-metadata") })).status, 403);
  assert.equal((await call(h, { url: upLocalhost("/redirect-loop") })).status, 502);
});

test("size limits, hostile inputs and timeouts fail cleanly", async () => {
  const h = dev({ maxSourceBytes: 1024 * 1024, fetchTimeoutMs: 500 });
  const cases = [
    ["/big", 413],
    ["/big-chunked", 413],
    ["/bomb.png", 422],
    ["/text", 415],
    ["/missing", 502],
    ["/slow", 504],
  ];
  for (const [p, status] of cases) {
    const res = await call(h, { url: up(p), fmt: "png" });
    assert.equal(res.status, status, p);
    assert.equal(res.headers.get("cache-control"), "no-store", p);
  }
  assert.equal((await call(h, { url: up("/alpha.png"), fmt: "png" })).status, 200);
});

test("queue overflow returns 503 with Retry-After", async () => {
  const h = dev({ maxConcurrentJobs: 1, maxQueue: 0 });
  const slow = call(h, { url: up("/slow"), w: "10" });
  await new Promise((r) => setTimeout(r, 100));
  const res = await call(h, { url: up("/alpha.png"), w: "11" });
  assert.equal(res.status, 503);
  assert.equal(res.headers.get("retry-after"), "1");
  assert.equal((await slow).status, 200);
});

test("memory budget: jobs over the whole budget are 422, smaller ones run", async () => {
  // Real addon estimator: a 320x240 JPEG needs a few MiB.
  const tiny = dev({ memoryBudgetBytes: 1024 * 1024 });
  const over = await call(tiny, { url: up("/alpha.png"), fmt: "png", w: "21" });
  assert.equal(over.status, 422);
  assert.equal(over.headers.get("cache-control"), "no-store");
  assert.match((await over.json()).error, /SNAPBOLT_MEMORY_BUDGET_BYTES/);
  const roomy = dev({ memoryBudgetBytes: 256 * 1024 * 1024 });
  assert.equal((await call(roomy, { url: up("/alpha.png"), fmt: "png", w: "22" })).status, 200);
  // Estimator errors map like encoder errors.
  assert.equal((await call(roomy, { url: up("/bomb.png"), w: "23" })).status, 422);
  assert.equal((await call(roomy, { url: up("/text"), w: "24" })).status, 415);
});

test("memory budget: jobs that do not fit together run one after another", async () => {
  const budget = 100 * 1024 * 1024;
  let running = 0;
  let maxRunning = 0;
  const optimize = async () => {
    running++;
    maxRunning = Math.max(maxRunning, running);
    await new Promise((r) => setTimeout(r, 150));
    running--;
    return { data: ALPHA_PNG };
  };
  const h = dev({
    maxConcurrentJobs: 4,
    memoryBudgetBytes: budget,
    optimize,
    estimateMemory: () => 0.6 * budget,
  });
  const results = await Promise.all(["31", "32", "33"].map((w) => call(h, { url: up("/alpha.png"), fmt: "png", w })));
  for (const r of results) assert.equal(r.status, 200);
  assert.equal(maxRunning, 1);

  // Without the budget the same jobs overlap.
  running = 0;
  maxRunning = 0;
  const free = dev({ maxConcurrentJobs: 4, memoryBudgetBytes: 0, optimize, estimateMemory: () => 0.6 * budget });
  await Promise.all(["34", "35", "36"].map((w) => call(free, { url: up("/alpha.png"), fmt: "png", w })));
  assert.ok(maxRunning > 1, `maxRunning ${maxRunning}`);
});

test("AVIF over maxAvifOutputPixels is 422 before decoding; other formats are not limited", async () => {
  // Real addon. 320x240 = 76 800 px.
  const h = dev({ maxAvifOutputPixels: 50_000 });
  const over = await call(h, { url: up("/gradient.jpg"), fmt: "avif", w: "320" });
  assert.equal(over.status, 422);
  assert.equal(over.headers.get("cache-control"), "no-store");
  assert.match((await over.json()).error, /SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS/);
  const under = await call(h, { url: up("/gradient.jpg"), fmt: "avif", w: "200" });
  assert.equal(under.status, 200);
  assert.equal(under.headers.get("content-type"), "image/avif");
  const webp = await call(h, { url: up("/gradient.jpg"), fmt: "webp", w: "320" });
  assert.equal(webp.status, 200);
  // 0 turns AVIF off.
  const off = dev({ maxAvifOutputPixels: 0 });
  assert.equal((await call(off, { url: up("/alpha.png"), fmt: "avif", w: "40" })).status, 422);
  // The default (2560 x 1920) applies to an implicit full-size output too.
  const huge = await call(dev(), { url: up("/avif-huge.png"), fmt: "avif" });
  assert.equal(huge.status, 422);
  assert.match((await huge.json()).error, /SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS/);
});

test("AVIF jobs are capped and queue-bounded, and never starve other formats", { timeout: 20000 }, async () => {
  const release = [];
  let avifRunning = 0;
  let avifMax = 0;
  const optimize = async (_input, opts) => {
    if (opts.format === "avif") {
      avifRunning++;
      avifMax = Math.max(avifMax, avifRunning);
      await new Promise((r) => release.push(r));
      avifRunning--;
      return { data: Buffer.from([0, 0, 0, 0x1c, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66]) };
    }
    return { data: ALPHA_PNG };
  };
  // 3 job slots → 1 AVIF slot by default; one AVIF request may wait.
  const h = dev({ maxConcurrentJobs: 3, maxQueuedAvifJobs: 1, optimize });
  const a = call(h, { url: up("/alpha.png"), fmt: "avif", w: "41" });
  const queued = call(h, { url: up("/alpha.png"), fmt: "avif", w: "42" });
  while (release.length < 1) await new Promise((r) => setTimeout(r, 10));
  const refused = await call(h, { url: up("/alpha.png"), fmt: "avif", w: "43" });
  assert.equal(refused.status, 503);
  assert.equal(refused.headers.get("retry-after"), "1");
  // Two PNG jobs run beside the AVIF encode (it holds one of the three job slots).
  const pngs = await Promise.all(["44", "45"].map((w) => call(h, { url: up("/alpha.png"), fmt: "png", w })));
  for (const r of pngs) assert.equal(r.status, 200);
  // Release the AVIF jobs one at a time: they never overlap.
  release.shift()();
  assert.equal((await a).status, 200);
  while (release.length < 1) await new Promise((r) => setTimeout(r, 10));
  release.shift()();
  assert.equal((await queued).status, 200);
  assert.equal(avifMax, 1);
  // Recovered after the 503.
  const again = call(h, { url: up("/alpha.png"), fmt: "avif", w: "43" });
  while (release.length < 1) await new Promise((r) => setTimeout(r, 10));
  release.shift()();
  assert.equal((await again).status, 200);
});

test("addon rejects negative, fractional and out-of-range numbers instead of wrapping them", async () => {
  const { optimize, estimateMemory } = require("../index.js");
  for (const bad of [{ width: -1 }, { width: 4.9 }, { height: 0 }, { maxOutputDimension: -1 }, { maxOutputDimension: 100000 }, { width: Number.NaN }]) {
    await assert.rejects(async () => optimize(ALPHA_PNG, bad), /whole number/, JSON.stringify(bad));
    assert.throws(() => estimateMemory(ALPHA_PNG, bad), /whole number/, JSON.stringify(bad));
  }
  const ok = await optimize(ALPHA_PNG, { width: 40, maxOutputDimension: 16384 });
  assert.equal(ok.width, 40);
});

test("handler counts both copies of the source in the memory budget", async () => {
  let reservedFor;
  const h = dev({
    memoryBudgetBytes: 64 * 1024 * 1024,
    optimize: async () => ({ data: ALPHA_PNG }),
    estimateMemory: (input) => {
      reservedFor = input.length;
      return 64 * 1024 * 1024 - 2 * input.length;
    },
  });
  // estimate + 2 x source is exactly the budget: admitted.
  assert.equal((await call(h, { url: up("/alpha.png"), fmt: "png", w: "51" })).status, 200);
  const tight = dev({
    memoryBudgetBytes: 64 * 1024 * 1024,
    optimize: async () => ({ data: ALPHA_PNG }),
    estimateMemory: (input) => 64 * 1024 * 1024 - 2 * input.length + 1,
  });
  // One byte over (it would fit if the source were counted once): refused.
  assert.equal((await call(tight, { url: up("/alpha.png"), fmt: "png", w: "52" })).status, 422);
  assert.equal(reservedFor, ALPHA_PNG.length);
});

test("isForbiddenAddress covers IPv4, IPv6 and embedded IPv4", () => {
  for (const ip of [
    "127.0.0.1", "10.0.0.1", "172.16.5.4", "192.168.0.1", "169.254.169.254", "100.64.0.1", "0.0.0.0",
    "224.0.0.1", "255.255.255.255", "::1", "::", "fc00::1", "fe80::1", "ff02::1", "::ffff:127.0.0.1",
    "::ffff:7f00:1", "64:ff9b::a9fe:a9fe", "2002:a00:1::", "2001:db8::1", "not-an-ip",
  ]) {
    assert.equal(isForbiddenAddress(ip), true, ip);
  }
  for (const ip of ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808"]) {
    assert.equal(isForbiddenAddress(ip), false, ip);
  }
});

test("sniffMime", () => {
  assert.equal(sniffMime(GRADIENT_JPG), "image/jpeg");
  assert.equal(sniffMime(ALPHA_PNG), "image/png");
  assert.equal(sniffMime(Buffer.from("GIF89a")), null);
});

test("fit modes and no enlargement", async () => {
  const h = dev();
  const { optimize } = require("../index.js");
  const cases = [
    [{ fit: "cover", w: "100", h: "100" }, [100, 100]],
    [{ fit: "contain", w: "100", h: "100" }, [100, 100]],
    [{ fit: "inside", w: "100", h: "100" }, [100, 75]],
    [{ w: "640" }, [160, 120]], // alpha.png is 160x120: never enlarged
  ];
  for (const [q, [w, h2]] of cases) {
    const res = await call(h, { url: up("/alpha.png"), fmt: "png", ...q });
    assert.equal(res.status, 200, JSON.stringify(q));
    // Decode dimensions by round-tripping through the addon (PNG in → PNG out, no resize).
    const info = await optimize(Buffer.from(await res.arrayBuffer()), { format: "png" });
    assert.deepEqual([info.width, info.height], [w, h2], JSON.stringify(q));
  }
  assert.equal((await call(h, { url: up("/alpha.png"), fit: "stretch" })).status, 400);
});

test("encoding does not block the event loop", async () => {
  const { optimize } = require("../index.js");
  const { monitorEventLoopDelay } = require("node:perf_hooks");
  // A ~3000x2250 PNG source, so each encode takes hundreds of milliseconds.
  const big = (await optimize(GRADIENT_JPG, { width: 3000, enlarge: true, format: "png" })).data;
  const histogram = monitorEventLoopDelay({ resolution: 10 });
  histogram.enable();
  const started = Date.now();
  await Promise.all([1, 2, 3].map(() => optimize(big, { format: "webp" })));
  const elapsed = Date.now() - started;
  histogram.disable();
  const p99 = histogram.percentile(99) / 1e6;
  assert.ok(elapsed > 200, `encodes should take a while (took ${elapsed} ms)`);
  assert.ok(p99 < 100, `event-loop p99 delay ${p99.toFixed(1)} ms while encoding for ${elapsed} ms`);
});

test("relative urls resolve against the origin and cannot escape it", async () => {
  const h = dev({ origin: `http://127.0.0.1:${port}/` });
  assert.equal((await call(h, { url: "/alpha.png", fmt: "png", w: "20" })).status, 200);
  const sub = dev({ origin: `http://127.0.0.1:${port}/assets` });
  for (const bad of ["/../alpha.png", "/%2e%2e/alpha.png", "//evil.example/x.png", "/..\\x"]) {
    assert.equal((await call(sub, { url: bad })).status, 400, bad);
  }
  assert.equal((await call(dev(), { url: "/alpha.png" })).status, 400, "no origin configured");
  assert.throws(() => createImageHandler({ origin: "ftp://x/" }), /origin must be/);
});

test("the configured origin is trusted even on loopback; other private hosts are not", async () => {
  const h = createImageHandler({ allowedDomains: [], allowPrivateNetworks: false, origin: `http://localhost:${port}/` });
  assert.equal((await call(h, { url: "/alpha.png", fmt: "png", w: "20" })).status, 200);
  assert.equal((await call(h, { url: `http://127.0.0.1:${port}/alpha.png` })).status, 403);
  assert.equal((await call(h, { url: "http://169.254.169.254/" })).status, 403);
  // Inside the origin, written out in full: trusted.
  assert.equal((await call(h, { url: `http://localhost:${port}/alpha.png`, fmt: "png", w: "21" })).status, 200);
  // The origin's host on another port (an internal service) is refused, and the
  // internal service is never contacted.
  let internalHits = 0;
  const internal = http.createServer((req, res) => {
    internalHits++;
    res.writeHead(200, { "content-type": "image/png" });
    res.end(ALPHA_PNG);
  });
  await new Promise((r) => internal.listen(0, "127.0.0.1", r));
  try {
    const other = await call(h, { url: `http://localhost:${internal.address().port}/admin/delete?x=1` });
    assert.equal(other.status, 403);
    assert.equal(internalHits, 0);
  } finally {
    internal.close();
  }
  // A path outside the origin's base path is refused too.
  const based = createImageHandler({ allowedDomains: [], allowPrivateNetworks: false, origin: `http://localhost:${port}/assets/` });
  assert.equal((await call(based, { url: `http://localhost:${port}/alpha.png` })).status, 403);
});
