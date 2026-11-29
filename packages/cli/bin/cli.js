#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const fsp = require("node:fs/promises");
const path = require("node:path");
const os = require("node:os");

const { resolvePreset, presets } = require("../presets.js");
const pkg = require("../package.json");

const HELP = `@thinkgrid/snapbolt-cli v${pkg.version}

Usage:
  snapbolt-cli scan <dir> [options]   Convert JPEG and PNG images under <dir>
  snapbolt-cli sync <dir>             Copy the WebAssembly binary to <dir>
  snapbolt-cli --version | --help

scan options:
  --format <f>        webp (default) | avif | jpeg | png
  --quality <1-100>   default 80
  --width <px>        fit within this width (never enlarges)
  --height <px>       fit within this height
  --fit <mode>        inside (default) | cover | contain | fill
  --preset <name>     ${Object.keys(presets).join(" | ")}
  --out-dir <dir>     write into <dir>, mirroring the source tree (default: next to each source)
  --overwrite         replace existing outputs (default: skip them; sources are never overwritten)
  --dry-run           show what would be written; write nothing
  --json              print a JSON report to stdout
  --concurrency <n>   images processed at once (default: ${defaultConcurrency()})

Exit codes: 0 = success (skips included), 1 = one or more files failed, 2 = usage error.
`;

const EXT = { webp: ".webp", avif: ".avif", jpeg: ".jpg", png: ".png" };
// Originals only: WebP files are what this tool writes, so re-runs never pick up their own outputs.
const INPUT_EXTS = new Set([".jpg", ".jpeg", ".png"]);

function defaultConcurrency() {
  const pool = Number(process.env.UV_THREADPOOL_SIZE) || 4;
  const cpus = typeof os.availableParallelism === "function" ? os.availableParallelism() : os.cpus().length;
  return Math.max(1, Math.min(pool, cpus));
}

class UsageError extends Error {}

function parseArgs(argv) {
  const opts = { _: [] };
  const valueFlags = new Set(["format", "quality", "width", "height", "fit", "preset", "out-dir", "concurrency"]);
  const boolFlags = new Set(["overwrite", "dry-run", "json", "help", "version"]);
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "-h") { opts.help = true; continue; }
    if (a === "-v") { opts.version = true; continue; }
    if (!a.startsWith("--")) { opts._.push(a); continue; }
    const [flag, inline] = a.slice(2).split(/=(.*)/s);
    if (boolFlags.has(flag)) { opts[flag] = true; continue; }
    if (!valueFlags.has(flag)) throw new UsageError(`Unknown option --${flag}`);
    const value = inline !== undefined ? inline : argv[++i];
    if (value === undefined || value.startsWith("--")) throw new UsageError(`--${flag} needs a value`);
    opts[flag] = value;
  }
  return opts;
}

function intFlag(opts, name, min, max) {
  if (opts[name] === undefined) return undefined;
  const raw = String(opts[name]);
  if (!/^\d+$/.test(raw) || Number(raw) < min || Number(raw) > max) {
    throw new UsageError(`--${name} must be an integer from ${min} to ${max}`);
  }
  return Number(raw);
}

/** Recursively lists candidate images (no symlink following; skips dot-dirs and node_modules). */
async function walk(root, exclude) {
  const out = [];
  async function visit(dir) {
    let entries;
    try {
      entries = await fsp.readdir(dir, { withFileTypes: true });
    } catch (e) {
      throw new UsageError(`Cannot read ${dir}: ${e.code || e.message}`);
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (entry.name.startsWith(".") || entry.name === "node_modules") continue;
        if (exclude && path.resolve(full) === exclude) continue;
        await visit(full);
      } else if (entry.isFile() && INPUT_EXTS.has(path.extname(entry.name).toLowerCase())) {
        out.push(full);
      }
    }
  }
  await visit(root);
  return out.sort();
}

async function writeAtomic(file, data) {
  await fsp.mkdir(path.dirname(file), { recursive: true });
  const tmp = `${file}.${process.pid}.${Date.now()}.tmp`;
  await fsp.writeFile(tmp, data);
  await fsp.rename(tmp, file);
}

async function scan(opts) {
  const dir = opts._[1];
  if (!dir) throw new UsageError("scan needs a directory, e.g. snapbolt-cli scan ./public");
  const root = path.resolve(dir);
  if (!fs.existsSync(root) || !fs.statSync(root).isDirectory()) throw new UsageError(`Not a directory: ${dir}`);

  let options;
  try {
    options = resolvePreset(opts.preset, {
    format: opts.format,
    quality: intFlag(opts, "quality", 1, 100),
    width: intFlag(opts, "width", 1, 16384),
    height: intFlag(opts, "height", 1, 16384),
    fit: opts.fit,
    });
  } catch (e) {
    throw new UsageError(e.message);
  }
  options.format = options.format || "webp";
  options.quality = options.quality ?? 80;
  if (!EXT[options.format]) throw new UsageError(`--format must be one of ${Object.keys(EXT).join(", ")}`);
  if (options.fit && !["inside", "cover", "contain", "fill"].includes(options.fit)) {
    throw new UsageError("--fit must be one of inside, cover, contain, fill");
  }
  const concurrency = intFlag(opts, "concurrency", 1, 256) ?? defaultConcurrency();
  const outDir = opts["out-dir"] ? path.resolve(opts["out-dir"]) : null;

  const sources = await walk(root, outDir);
  const planned = new Map(); // output path → first source claiming it
  // Case-insensitive file systems (Windows, default macOS) treat Photo.PNG and
  // photo.png as one file, so compare paths case-insensitively there.
  const fold = process.platform === "win32" || process.platform === "darwin";
  const key = (p) => (fold ? path.resolve(p).toLowerCase() : path.resolve(p));
  const sourceKeys = new Set(sources.map(key));
  const jobs = sources.map((src) => {
    const rel = path.relative(root, src);
    const base = rel.slice(0, rel.length - path.extname(rel).length) + EXT[options.format];
    const output = outDir ? path.join(outDir, base) : path.join(root, base);
    return { source: src, output };
  });
  for (const job of jobs) {
    if (key(job.output) === key(job.source)) {
      job.status = "skipped";
      job.reason = "output would replace the source (use --out-dir or another --format)";
    } else if (sourceKeys.has(key(job.output))) {
      // Never replace another input, even with --overwrite.
      job.status = "failed";
      job.reason = `output ${path.relative(process.cwd(), job.output)} would replace another source image (use --out-dir)`;
    } else if (planned.has(job.output)) {
      job.status = "failed";
      job.reason = `output ${path.relative(process.cwd(), job.output)} is also produced by ${path.relative(process.cwd(), planned.get(job.output))}`;
    } else {
      planned.set(job.output, job.source);
      if (!opts.overwrite && fs.existsSync(job.output)) {
        job.status = "skipped";
        job.reason = "output exists (use --overwrite to replace it)";
      }
    }
  }

  let optimize = null;
  const pending = jobs.filter((j) => !j.status);
  if (pending.length && !opts["dry-run"]) {
    optimize = require("../index.js").optimize;
  }

  let next = 0;
  async function worker() {
    for (;;) {
      const job = pending[next++];
      if (!job) return;
      try {
        const input = await fsp.readFile(job.source);
        job.inputBytes = input.length;
        if (opts["dry-run"]) {
          job.status = "would-convert";
          continue;
        }
        // Local build-time files: allow outputs up to the decoder limit (the addon's
        // default 4096 cap is for servers), so --width up to 16384 works.
        const result = await optimize(input, { maxOutputDimension: 16384, ...options });
        await writeAtomic(job.output, result.data);
        job.status = "converted";
        job.outputBytes = result.data.length;
        job.width = result.width;
        job.height = result.height;
      } catch (e) {
        job.status = "failed";
        job.reason = String((e && e.message) || e);
      }
      if (!opts.json) printJob(job);
    }
  }
  if (!opts.json) for (const j of jobs) if (j.status) printJob(j);
  await Promise.all(Array.from({ length: Math.min(concurrency, pending.length) }, worker));
  if (!opts.json && opts["dry-run"]) for (const j of pending) printJob(j);

  const count = (s) => jobs.filter((j) => j.status === s).length;
  const summary = {
    directory: root,
    options,
    dryRun: Boolean(opts["dry-run"]),
    found: jobs.length,
    converted: count("converted"),
    wouldConvert: count("would-convert"),
    skipped: count("skipped"),
    failed: count("failed"),
    inputBytes: jobs.filter((j) => j.status === "converted").reduce((a, j) => a + j.inputBytes, 0),
    outputBytes: jobs.filter((j) => j.status === "converted").reduce((a, j) => a + j.outputBytes, 0),
  };
  if (opts.json) {
    process.stdout.write(JSON.stringify({ summary, files: jobs.map(publicJob) }, null, 2) + "\n");
  } else {
    const saved = summary.inputBytes - summary.outputBytes;
    const ratio = summary.inputBytes ? (Math.abs(saved) / summary.inputBytes) * 100 : 0;
    const pct = summary.inputBytes ? ` (${ratio.toFixed(1)}% ${saved >= 0 ? "smaller" : "larger"})` : "";
    console.log(
      opts["dry-run"]
        ? `\nDry run: ${summary.wouldConvert} would be converted, ${summary.skipped} skipped, ${summary.failed} failed (${summary.found} found).`
        : `\nConverted ${summary.converted}, skipped ${summary.skipped}, failed ${summary.failed} (${summary.found} found). ${fmtBytes(summary.inputBytes)} → ${fmtBytes(summary.outputBytes)}${pct}.`,
    );
  }
  return summary.failed > 0 ? 1 : 0;
}

function publicJob(j) {
  return {
    source: j.source,
    output: j.output,
    status: j.status,
    ...(j.reason ? { reason: j.reason } : {}),
    ...(j.inputBytes !== undefined ? { inputBytes: j.inputBytes } : {}),
    ...(j.outputBytes !== undefined ? { outputBytes: j.outputBytes, width: j.width, height: j.height } : {}),
  };
}

function fmtBytes(n) {
  if (n >= 1048576) return `${(n / 1048576).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${n} B`;
}

function printJob(j) {
  const rel = (p) => path.relative(process.cwd(), p) || p;
  if (j.status === "converted") console.log(`✓ ${rel(j.source)} → ${rel(j.output)} (${fmtBytes(j.inputBytes)} → ${fmtBytes(j.outputBytes)})`);
  else if (j.status === "would-convert") console.log(`• would write ${rel(j.output)} from ${rel(j.source)}`);
  else if (j.status === "skipped") console.log(`- skipped ${rel(j.source)}: ${j.reason}`);
  else if (j.status === "failed") console.error(`✗ ${rel(j.source)}: ${j.reason}`);
}

function sync(opts) {
  const targetDir = opts._[1];
  if (!targetDir) throw new UsageError("sync needs a target directory, e.g. snapbolt-cli sync ./public");
  let wasmPkgPath;
  try {
    wasmPkgPath = path.dirname(require.resolve("@thinkgrid/snapbolt/package.json", { paths: [process.cwd(), __dirname] }));
  } catch {
    throw new UsageError("@thinkgrid/snapbolt is not installed in this project.");
  }
  const wasmSource = path.join(wasmPkgPath, "pkg", "snapbolt_bg.wasm");
  if (!fs.existsSync(wasmSource)) throw new UsageError(`WASM binary not found at ${wasmSource}`);
  fs.mkdirSync(targetDir, { recursive: true });
  const dest = path.join(targetDir, "snapbolt_bg.wasm");
  fs.copyFileSync(wasmSource, dest);
  console.log(`Copied snapbolt_bg.wasm to ${dest}`);
  console.log("Only needed for the @thinkgrid/snapbolt/browser WebAssembly export; the React hook does not load it.");
  return 0;
}

async function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
    if (opts.version) { console.log(pkg.version); return 0; }
    const command = opts._[0];
    if (!command || opts.help) { console.log(HELP); return 0; }
    if (command === "scan") return await scan(opts);
    if (command === "sync") return sync(opts);
    throw new UsageError(`Unknown command: ${command}`);
  } catch (e) {
    if (e instanceof UsageError) {
      console.error(`Error: ${e.message}\nRun snapbolt-cli --help for usage.`);
      return 2;
    }
    console.error(e && e.stack ? e.stack : e);
    return 1;
  }
}

main().then((code) => { process.exitCode = code; });
