// Next.js App Router (or any Fetch-API runtime on Node.js) GET handler for
// on-demand image optimization.
//
// Usage — one file:
//
//   // app/api/image/route.ts
//   export { GET } from '@thinkgrid/snapbolt/handler';   // or '@thinkgrid/snapbolt-cli/handler'
//
// Configure with environment variables (see USAGE.md), or build a handler with
// explicit options:
//
//   import { createImageHandler } from '@thinkgrid/snapbolt-cli/handler';
//   export const GET = createImageHandler({ allowedDomains: ['cdn.example.com'] });
//
// Security model (mirrors snapbolt-server):
//   - only http/https, no credentials in URLs
//   - optional hostname allowlist (SNAPBOLT_ALLOWED_DOMAINS)
//   - loopback/private/link-local/reserved destinations are refused, both as IP
//     literals and as DNS answers; the socket connects to the vetted address
//   - every redirect hop is re-validated; hop limit
//   - download size cap, timeouts, bounded concurrency with 503 backpressure
//   - memory budget: each job reserves its estimated peak memory (read from the
//     image header) before decoding; a job larger than the whole budget is 422

"use strict";

const { createRequire } = require("node:module");
const http = require("node:http");
const https = require("node:https");
const dns = require("node:dns");
const net = require("node:net");
const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");

// createRequire(__filename) keeps the native addon load opaque to bundlers.
const nodeRequire = createRequire(__filename);

const MiB = 1024 * 1024;

// ── Network policy ───────────────────────────────────────────────────────────

const blockList = new net.BlockList();
for (const [addr, prefix] of [
  ["0.0.0.0", 8],
  ["10.0.0.0", 8],
  ["100.64.0.0", 10],
  ["127.0.0.0", 8],
  ["169.254.0.0", 16],
  ["172.16.0.0", 12],
  ["192.0.0.0", 24],
  ["192.0.2.0", 24],
  ["192.168.0.0", 16],
  ["198.18.0.0", 15],
  ["198.51.100.0", 24],
  ["203.0.113.0", 24],
  ["224.0.0.0", 4],
  ["240.0.0.0", 4],
]) {
  blockList.addSubnet(addr, prefix, "ipv4");
}
for (const [addr, prefix] of [
  ["::", 128],
  ["::1", 128],
  ["fc00::", 7],
  ["fe80::", 10],
  ["fec0::", 10],
  ["ff00::", 8],
  ["2001:db8::", 32],
  ["100::", 16],
]) {
  blockList.addSubnet(addr, prefix, "ipv6");
}

/** Expands an IPv6 address (incl. embedded dotted quad) into 8 hextets. */
function ipv6Hextets(ip) {
  let s = ip.toLowerCase().split("%")[0];
  const dotted = s.match(/(\d+\.\d+\.\d+\.\d+)$/);
  if (dotted) {
    const p = dotted[1].split(".").map(Number);
    s = s.slice(0, -dotted[1].length) + ((p[0] << 8) | p[1]).toString(16) + ":" + ((p[2] << 8) | p[3]).toString(16);
  }
  const [head, tail] = s.split("::");
  const h = head ? head.split(":") : [];
  const t = tail !== undefined && tail !== "" ? tail.split(":") : [];
  const fill = s.includes("::") ? new Array(8 - h.length - t.length).fill("0") : [];
  return [...h, ...fill, ...t].map((x) => parseInt(x || "0", 16));
}

function v4FromHextets(a, b) {
  return [a >> 8, a & 255, b >> 8, b & 255].join(".");
}

/** IPv4 address embedded in an IPv6 address (mapped, NAT64, 6to4, compatible), if any. */
function embeddedV4(ip) {
  const x = ipv6Hextets(ip);
  const zero = (from, to) => x.slice(from, to).every((v) => v === 0);
  if (zero(0, 5) && x[5] === 0xffff) return v4FromHextets(x[6], x[7]); // ::ffff:a.b.c.d
  if (x[0] === 0x64 && x[1] === 0xff9b && zero(2, 6)) return v4FromHextets(x[6], x[7]); // 64:ff9b::/96
  if (x[0] === 0x2002) return v4FromHextets(x[1], x[2]); // 6to4
  if (zero(0, 6) && !(x[6] === 0 && (x[7] === 0 || x[7] === 1))) return v4FromHextets(x[6], x[7]); // ::a.b.c.d
  return null;
}

/** True for loopback/private/link-local/CGNAT/multicast/reserved addresses. */
function isForbiddenAddress(ip) {
  const family = net.isIP(ip);
  if (family === 4) return blockList.check(ip, "ipv4");
  if (family === 6) {
    const v4 = embeddedV4(ip);
    if (v4) return blockList.check(v4, "ipv4");
    return blockList.check(ip, "ipv6");
  }
  return true; // not an IP at all: refuse
}

class HandlerError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

const policyError = {
  invalid: (why) => new HandlerError(400, `invalid url: ${why}`),
  domain: () => new HandlerError(403, "Domain not in SNAPBOLT_ALLOWED_DOMAINS"),
  address: () => new HandlerError(403, "destination address is not allowed"),
};

function isDomainAllowed(cfg, hostname) {
  if (cfg.allowedDomains.length === 0) return true;
  const h = hostname.replace(/\.$/, "").toLowerCase();
  return cfg.allowedDomains.some((d) => h === d || h.endsWith("." + d));
}

/** The configured origin was chosen by the operator: its host may be private (e.g. the app itself). */
function isTrustedOrigin(cfg, hostname) {
  return Boolean(cfg.origin) && cfg.origin.hostname.replace(/^\[|\]$/g, "").toLowerCase() === hostname.toLowerCase();
}

/** True if `url` lies inside the origin: same scheme, host and port, under its base path. */
function isWithinOrigin(cfg, url) {
  return Boolean(cfg.origin) && url.origin === cfg.origin.origin && url.pathname.startsWith(cfg.origin.pathname);
}

/** Validates the requested URL and every redirect target. Returns a URL. */
function validateUrl(cfg, input) {
  let url;
  try {
    url = input instanceof URL ? input : new URL(input);
  } catch {
    throw new HandlerError(400, "url must be an absolute http(s) URL");
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw policyError.invalid("only http and https URLs are allowed");
  }
  if (url.username || url.password) throw policyError.invalid("credentials in URLs are not allowed");
  const host = url.hostname.replace(/^\[|\]$/g, "");
  if (!host) throw policyError.invalid("URL has no host");
  if (!isDomainAllowed(cfg, host)) throw policyError.domain();
  // Trust covers the origin only. The lookup exempts the origin's host name from the
  // address filter, so any other URL on that host (another port or path) is refused:
  // it would otherwise reach private services on the same machine.
  const originHost = isTrustedOrigin(cfg, host);
  const trusted = originHost && isWithinOrigin(cfg, url);
  if (originHost && !trusted && !cfg.allowPrivateNetworks) throw policyError.address();
  if (!cfg.allowPrivateNetworks && !trusted && net.isIP(host) && isForbiddenAddress(host)) {
    throw policyError.address();
  }
  return url;
}

/** dns.lookup replacement that drops forbidden addresses (DNS-rebinding safe). */
function makeLookup(cfg) {
  return function safeLookup(hostname, options, callback) {
    if (typeof options === "function") {
      callback = options;
      options = {};
    }
    dns.lookup(hostname, { ...options, all: true }, (err, addresses) => {
      if (err) return callback(err);
      const ok = cfg.allowPrivateNetworks || isTrustedOrigin(cfg, hostname)
        ? addresses
        : addresses.filter((a) => !isForbiddenAddress(a.address));
      if (ok.length === 0) return callback(policyError.address());
      if (options.all) return callback(null, ok);
      callback(null, ok[0].address, ok[0].family);
    });
  };
}

/** Parses the origin base URL and ensures a trailing slash. */
function parseOrigin(raw) {
  let u;
  try {
    u = new URL(raw);
  } catch {
    throw new Error(`[snapbolt] invalid origin ${JSON.stringify(raw)}`);
  }
  if ((u.protocol !== "http:" && u.protocol !== "https:") || u.username || u.password || u.search || u.hash) {
    throw new Error("[snapbolt] origin must be an absolute http(s) URL without credentials, query or fragment");
  }
  if (!u.pathname.endsWith("/")) u.pathname += "/";
  return u;
}

/** Resolves a relative `/path` against the origin; refuses paths that escape it. */
function resolveRelative(cfg, p) {
  if (!cfg.origin) throw new HandlerError(400, "relative urls require SNAPBOLT_ORIGIN");
  if (p.includes("\\") || p.startsWith("//")) throw new HandlerError(400, "invalid path");
  let joined;
  try {
    joined = new URL(p.replace(/^\/+/, ""), cfg.origin);
  } catch {
    throw new HandlerError(400, "invalid path");
  }
  if (joined.origin !== cfg.origin.origin || !joined.pathname.startsWith(cfg.origin.pathname)) {
    throw new HandlerError(400, "path escapes SNAPBOLT_ORIGIN");
  }
  return joined;
}

// ── Download ─────────────────────────────────────────────────────────────────

function fetchOnce(cfg, url, lookup, deadline) {
  return new Promise((resolve, reject) => {
    const remaining = deadline - Date.now();
    if (remaining <= 0) return reject(new HandlerError(504, "upstream timed out"));
    const mod = url.protocol === "https:" ? https : http;
    const req = mod.get(url, {
      lookup,
      headers: {
        accept: "image/jpeg,image/png,image/webp,*/*;q=0.5",
        "user-agent": "snapbolt-handler",
      },
    });
    const timer = setTimeout(() => req.destroy(new HandlerError(504, "upstream timed out")), remaining);
    const done = (fn, v) => {
      clearTimeout(timer);
      fn(v);
    };
    req.on("error", (e) =>
      done(reject, e instanceof HandlerError ? e : new HandlerError(502, "upstream could not be reached")),
    );
    req.on("response", (res) => {
      const status = res.statusCode || 0;
      if (status >= 300 && status < 400 && res.headers.location) {
        res.resume();
        return done(resolve, { redirect: res.headers.location });
      }
      if (status < 200 || status >= 300) {
        res.resume();
        return done(reject, new HandlerError(502, `upstream responded with HTTP ${status}`));
      }
      const declared = Number(res.headers["content-length"]);
      if (Number.isFinite(declared) && declared > cfg.maxSourceBytes) {
        res.destroy();
        return done(reject, new HandlerError(413, "source image exceeds the size limit"));
      }
      const chunks = [];
      let total = 0;
      res.on("data", (chunk) => {
        total += chunk.length;
        if (total > cfg.maxSourceBytes) {
          res.destroy();
          req.destroy();
          done(reject, new HandlerError(413, "source image exceeds the size limit"));
          return;
        }
        chunks.push(chunk);
      });
      res.on("end", () => done(resolve, { body: Buffer.concat(chunks) }));
      res.on("error", () => done(reject, new HandlerError(502, "upstream could not be reached")));
    });
  });
}

async function fetchSource(cfg, url) {
  const lookup = makeLookup(cfg);
  const deadline = Date.now() + cfg.fetchTimeoutMs;
  let current = url;
  for (let hop = 0; hop <= cfg.maxRedirects; hop++) {
    const result = await fetchOnce(cfg, current, lookup, deadline);
    if (result.body) return result.body;
    let next;
    try {
      next = new URL(result.redirect, current);
    } catch {
      throw new HandlerError(502, "upstream sent an invalid redirect");
    }
    current = validateUrl(cfg, next);
  }
  throw new HandlerError(502, "too many upstream redirects");
}

// ── Encoding ─────────────────────────────────────────────────────────────────

const MIME = { webp: "image/webp", avif: "image/avif", jpeg: "image/jpeg", png: "image/png" };

function sniffMime(buf) {
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) return "image/jpeg";
  if (buf.length >= 8 && buf.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])))
    return "image/png";
  if (buf.length >= 12 && buf.toString("latin1", 0, 4) === "RIFF" && buf.toString("latin1", 8, 12) === "WEBP")
    return "image/webp";
  if (buf.length >= 12 && buf.toString("latin1", 4, 8) === "ftyp" && /^avi[fs]$/.test(buf.toString("latin1", 8, 12)))
    return "image/avif";
  return null;
}

function mapEncodeError(e) {
  const msg = String((e && e.message) || e);
  if (/^Failed to decode image|^Unsupported input format/.test(msg))
    return new HandlerError(415, "source is not a decodable JPEG, PNG or WebP image");
  if (/^Image too large/.test(msg)) return new HandlerError(422, "source image is too large");
  if (/^AVIF output too large/.test(msg))
    return new HandlerError(
      422,
      "AVIF output exceeds SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS; request a smaller size or another format",
    );
  if (/^Invalid (dimensions|quality)/.test(msg)) return new HandlerError(400, msg);
  return new HandlerError(500, "image could not be encoded");
}

// ── Configuration ────────────────────────────────────────────────────────────

function envNumber(name, fallback) {
  const raw = process.env[name];
  if (raw === undefined || raw.trim() === "") return fallback;
  const n = Number(raw);
  if (!Number.isFinite(n) || n < 0) throw new Error(`[snapbolt] invalid ${name}=${JSON.stringify(raw)}`);
  return n;
}

function envBool(name, fallback) {
  const raw = (process.env[name] || "").trim().toLowerCase();
  if (raw === "") return fallback;
  if (["1", "true", "yes", "on"].includes(raw)) return true;
  if (["0", "false", "no", "off"].includes(raw)) return false;
  throw new Error(`[snapbolt] invalid ${name}=${JSON.stringify(raw)}`);
}

/** Memory limit of this process's cgroup (container), or null. */
function containerMemoryLimit() {
  for (const file of ["/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"]) {
    let raw;
    try {
      raw = fs.readFileSync(file, "utf8").trim();
    } catch {
      continue;
    }
    const n = Number(raw);
    // "max", and cgroup v1's near-2^63 "unlimited", mean no limit.
    return raw === "max" || !Number.isFinite(n) || n <= 0 || n >= 2 ** 60 ? null : n;
  }
  return null;
}

/**
 * Default job memory budget: half the container's memory limit (the Node.js
 * process also runs the application), or 0 = no budget outside a container.
 */
function defaultMemoryBudget() {
  const limit = containerMemoryLimit();
  return limit ? Math.floor(limit / 2) : 0;
}

/**
 * Job slots: `max` run at once, up to `maxQueue` wait (FIFO), more are refused
 * with 503 at once.
 */
function slotPool(max, maxQueue) {
  let active = 0;
  const waiting = [];
  return {
    acquire() {
      if (active < max) {
        active++;
        return Promise.resolve();
      }
      if (waiting.length >= maxQueue) return Promise.reject(new HandlerError(503, "server is busy, retry shortly"));
      return new Promise((resolve) => waiting.push(resolve));
    },
    release() {
      const next = waiting.shift();
      if (next) next();
      else active--;
    },
  };
}

/** FIFO weighted semaphore: a large job is never starved by a stream of small ones. */
function weightedSemaphore(total) {
  let free = total;
  const waiting = [];
  return {
    acquire(n) {
      if (!waiting.length && n <= free) {
        free -= n;
        return Promise.resolve();
      }
      return new Promise((resolve) => waiting.push({ n, resolve }));
    },
    release(n) {
      free += n;
      while (waiting.length && waiting[0].n <= free) {
        const next = waiting.shift();
        free -= next.n;
        next.resolve();
      }
    },
  };
}

/** Encodes run on the libuv threadpool, which dns.lookup and fs share: leave one thread free. */
function defaultConcurrency() {
  const pool = Number(process.env.UV_THREADPOOL_SIZE) || 4;
  const cpus = typeof os.availableParallelism === "function" ? os.availableParallelism() : os.cpus().length;
  return Math.max(1, Math.min(pool - 1, cpus));
}

function configFromEnv() {
  return {
    allowedDomains: (process.env.SNAPBOLT_ALLOWED_DOMAINS || "").split(","),
    allowPrivateNetworks: envBool("SNAPBOLT_ALLOW_PRIVATE_NETWORKS", false),
    maxSourceBytes: envNumber("SNAPBOLT_MAX_SOURCE_BYTES", 25 * MiB),
    fetchTimeoutMs: envNumber("SNAPBOLT_FETCH_TIMEOUT_MS", 20000),
    maxRedirects: envNumber("SNAPBOLT_MAX_REDIRECTS", 3),
    maxOutputDimension: envNumber("SNAPBOLT_MAX_OUTPUT_DIMENSION", 4096),
    maxInputPixels: envNumber("SNAPBOLT_MAX_INPUT_PIXELS", 50_000_000),
    maxConcurrentJobs: envNumber("SNAPBOLT_MAX_CONCURRENT_JOBS", defaultConcurrency()),
    maxQueue: envNumber("SNAPBOLT_MAX_QUEUE", 64),
    maxAvifOutputPixels: envNumber("SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS", 2560 * 1920),
    maxConcurrentAvifJobs: envNumber("SNAPBOLT_MAX_CONCURRENT_AVIF_JOBS", undefined),
    maxQueuedAvifJobs: envNumber("SNAPBOLT_MAX_QUEUED_AVIF_JOBS", undefined),
    memoryBudgetBytes: envNumber("SNAPBOLT_MEMORY_BUDGET_BYTES", defaultMemoryBudget()),
    cacheMaxAge: envNumber("SNAPBOLT_CACHE_MAX_AGE", 86400),
    cacheImmutable: envBool("SNAPBOLT_CACHE_IMMUTABLE", false),
    origin: process.env.SNAPBOLT_ORIGIN || undefined,
  };
}

function normalizeConfig(options) {
  const cfg = { ...configFromEnv(), ...options };
  cfg.allowedDomains = (cfg.allowedDomains || [])
    .map((d) => String(d).trim().replace(/\.$/, "").toLowerCase())
    .filter(Boolean);
  for (const k of ["maxConcurrentJobs", "maxQueue", "maxConcurrentAvifJobs", "maxQueuedAvifJobs", "maxOutputDimension"]) {
    if (cfg[k] !== undefined && !Number.isInteger(cfg[k])) throw new Error(`[snapbolt] ${k} must be a whole number`);
  }
  if (!(cfg.maxConcurrentJobs >= 1)) throw new Error("[snapbolt] maxConcurrentJobs must be at least 1");
  if (!(cfg.maxOutputDimension >= 1 && cfg.maxOutputDimension <= 16384)) {
    throw new Error("[snapbolt] maxOutputDimension must be from 1 to 16384");
  }
  // AVIF jobs take general job slots too (they share the libuv threadpool), but at
  // most this many at once, so slow AVIF encodes cannot hold every slot.
  cfg.maxConcurrentAvifJobs ??= Math.max(1, Math.floor(cfg.maxConcurrentJobs / 2));
  cfg.maxQueuedAvifJobs ??= cfg.maxConcurrentAvifJobs * 2;
  if (!(cfg.maxConcurrentAvifJobs >= 1)) {
    throw new Error("[snapbolt] maxConcurrentAvifJobs must be at least 1 (set maxAvifOutputPixels to 0 to turn AVIF off)");
  }
  cfg.origin = cfg.origin ? parseOrigin(String(cfg.origin)) : null;
  // The origin is always allowed; add it so an allowlist cannot lock it out.
  if (cfg.origin && cfg.allowedDomains.length && !isDomainAllowed(cfg, cfg.origin.hostname)) {
    cfg.allowedDomains.push(cfg.origin.hostname.toLowerCase());
  }
  return cfg;
}

// ── Handler ──────────────────────────────────────────────────────────────────

function jsonError(err) {
  const status = err instanceof HandlerError ? err.status : 500;
  const message = err instanceof HandlerError ? err.message : "internal error";
  return new Response(JSON.stringify({ error: message }), {
    status,
    headers: {
      "Content-Type": "application/json",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      ...(status === 503 ? { "Retry-After": "1" } : {}),
    },
  });
}

function parseIntParam(params, name, min, max) {
  const raw = params.get(name);
  if (raw === null || raw === "") return undefined;
  if (!/^\d+$/.test(raw) || Number(raw) < min || Number(raw) > max) {
    throw new HandlerError(400, `${name} must be an integer from ${min} to ${max}`);
  }
  return Number(raw);
}

function parseFormat(raw) {
  const f = (raw || "auto").toLowerCase();
  if (f === "auto" || f === "webp") return "webp"; // `auto` = WebP (no AVIF negotiation in the Node handler)
  if (f === "jpg" || f === "jpeg") return "jpeg";
  if (f === "png" || f === "avif") return f;
  throw new HandlerError(400, "fmt must be one of auto, webp, avif, jpeg, png");
}

const FITS = new Set(["inside", "cover", "contain", "fill"]);
function parseFit(raw) {
  const f = (raw || "inside").toLowerCase();
  if (!FITS.has(f)) throw new HandlerError(400, "fit must be one of inside, cover, contain, fill");
  return f;
}

function etagMatches(ifNoneMatch, etag) {
  return ifNoneMatch
    .split(",")
    .map((s) => s.trim())
    .some((c) => c === "*" || c.replace(/^W\//, "") === etag);
}

/**
 * Creates a GET handler. Options override the SNAPBOLT_* environment variables.
 * `optimize` can be injected (defaults to the native addon's async `optimize`).
 */
function createImageHandler(options = {}) {
  const cfg = normalizeConfig(options);
  let optimize = options.optimize || null;
  const getOptimizer = () => {
    if (!optimize) optimize = nodeRequire("./index.js").optimize;
    return optimize;
  };
  // With an injected optimizer and no injected estimator there is nothing to
  // estimate with, so the memory budget is off.
  let estimateMemory = options.estimateMemory || null;
  const getEstimator = () => {
    if (!estimateMemory && !options.optimize) estimateMemory = nodeRequire("./index.js").estimateMemory;
    return estimateMemory;
  };
  const memory = cfg.memoryBudgetBytes > 0 ? weightedSemaphore(cfg.memoryBudgetBytes) : null;

  const inflight = new Map();
  const jobs = slotPool(cfg.maxConcurrentJobs, cfg.maxQueue);
  const avifJobs = slotPool(cfg.maxConcurrentAvifJobs, cfg.maxQueuedAvifJobs);

  // An AVIF job takes an AVIF slot first, then a job slot; it holds both until its
  // encode settles (the promise is not tied to the client request, so a client
  // that goes away does not free them early).
  async function produce(job) {
    if (job.fmt !== "avif") return run(job);
    await avifJobs.acquire();
    try {
      return await run(job);
    } finally {
      avifJobs.release();
    }
  }

  async function run(job) {
    await jobs.acquire();
    let reserved = 0;
    try {
      const source = await fetchSource(cfg, job.url);
      const opts = {
        quality: job.q,
        width: job.w,
        height: job.h,
        format: job.fmt,
        fit: job.fit,
        maxInputPixels: cfg.maxInputPixels,
        maxOutputDimension: cfg.maxOutputDimension,
        maxAvifOutputPixels: cfg.maxAvifOutputPixels,
      };
      const estimate = memory && getEstimator();
      if (estimate) {
        let need;
        try {
          // Header-only. The job holds the source twice while it runs: this Buffer,
          // and the addon's own copy (it cannot read memory JavaScript may change).
          need = estimate(source, opts) + 2 * source.length;
        } catch (e) {
          throw mapEncodeError(e);
        }
        if (need > cfg.memoryBudgetBytes) {
          throw new HandlerError(422, "source image needs more memory than SNAPBOLT_MEMORY_BUDGET_BYTES allows");
        }
        await memory.acquire(need);
        reserved = need;
      }
      let output;
      try {
        // Runs on the libuv threadpool: the event loop stays free while encoding.
        const result = await getOptimizer()(source, opts);
        output = result.data;
      } catch (e) {
        throw mapEncodeError(e);
      }
      const mime = sniffMime(output);
      if (mime !== MIME[job.fmt]) throw new HandlerError(500, "image could not be encoded");
      const etag = `"${crypto.createHash("sha256").update(output).digest("hex").slice(0, 32)}"`;
      return { body: output, mime, etag };
    } finally {
      if (reserved) memory.release(reserved);
      jobs.release();
    }
  }

  return async function GET(request) {
    try {
      const params = new URL(request.url).searchParams;
      const rawUrl = params.get("url");
      if (!rawUrl) throw new HandlerError(400, "url is required");
      const url = validateUrl(cfg, rawUrl.startsWith("/") ? resolveRelative(cfg, rawUrl) : rawUrl);
      const job = {
        url,
        w: parseIntParam(params, "w", 1, cfg.maxOutputDimension),
        h: parseIntParam(params, "h", 1, cfg.maxOutputDimension),
        q: parseIntParam(params, "q", 1, 100) ?? 80,
        fmt: parseFormat(params.get("fmt")),
        fit: parseFit(params.get("fit")),
      };

      // Concurrent identical requests share one fetch+encode.
      const key = JSON.stringify([url.href, job.w, job.h, job.q, job.fmt, job.fit]);
      let pending = inflight.get(key);
      if (!pending) {
        pending = produce(job).finally(() => inflight.delete(key));
        inflight.set(key, pending);
      }
      const result = await pending;

      const cacheControl = `public, max-age=${cfg.cacheMaxAge}${cfg.cacheImmutable ? ", immutable" : ""}`;
      const inm = request.headers.get("if-none-match");
      if (inm && etagMatches(inm, result.etag)) {
        return new Response(null, { status: 304, headers: { ETag: result.etag, "Cache-Control": cacheControl } });
      }
      // A view, not a copy: the Response only reads the bytes, and deduplicated
      // requests share one output buffer.
      const body = new Uint8Array(result.body.buffer, result.body.byteOffset, result.body.byteLength);
      return new Response(body, {
        headers: {
          "Content-Type": result.mime,
          "Cache-Control": cacheControl,
          ETag: result.etag,
          "X-Content-Type-Options": "nosniff",
          "X-Powered-By": "snapbolt",
        },
      });
    } catch (e) {
      return jsonError(e);
    }
  };
}

let defaultHandler = null;
/** Default handler configured from SNAPBOLT_* environment variables (created on first request). */
async function GET(request) {
  if (!defaultHandler) defaultHandler = createImageHandler();
  return defaultHandler(request);
}

module.exports = {
  GET,
  createImageHandler,
  // Exported for tests and advanced use.
  isForbiddenAddress,
  sniffMime,
};
