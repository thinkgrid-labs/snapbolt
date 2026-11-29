// CLI integration tests: real files in a temp directory, real native addon.
"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const CLI = path.join(__dirname, "..", "bin", "cli.js");
const FIXTURES = path.join(__dirname, "..", "..", "server", "tests", "fixtures");

function tree() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "snapbolt-cli-"));
  fs.mkdirSync(path.join(dir, "sub"));
  fs.mkdirSync(path.join(dir, "node_modules"));
  fs.copyFileSync(path.join(FIXTURES, "gradient.jpg"), path.join(dir, "photo.jpg"));
  fs.copyFileSync(path.join(FIXTURES, "alpha.png"), path.join(dir, "sub", "logo.png"));
  fs.copyFileSync(path.join(FIXTURES, "alpha.png"), path.join(dir, "node_modules", "ignored.png"));
  fs.writeFileSync(path.join(dir, "broken.png"), "not an image");
  fs.writeFileSync(path.join(dir, "notes.txt"), "hello");
  return dir;
}

function run(args, cwd) {
  const r = spawnSync(process.execPath, [CLI, ...args], { cwd, encoding: "utf8" });
  return { code: r.status, stdout: r.stdout, stderr: r.stderr };
}

function json(args, cwd) {
  const r = run([...args, "--json"], cwd);
  return { code: r.code, report: JSON.parse(r.stdout) };
}

test("converts, reports accurate counts and exits 1 when a file fails", () => {
  const dir = tree();
  const { code, report } = json(["scan", dir]);
  assert.equal(code, 1, "broken.png must fail the run");
  assert.deepEqual(
    { found: report.summary.found, converted: report.summary.converted, failed: report.summary.failed, skipped: report.summary.skipped },
    { found: 3, converted: 2, failed: 1, skipped: 0 },
  );
  assert.ok(fs.existsSync(path.join(dir, "photo.webp")));
  assert.ok(fs.existsSync(path.join(dir, "sub", "logo.webp")));
  assert.ok(!fs.existsSync(path.join(dir, "node_modules", "ignored.webp")), "node_modules is skipped");
  const broken = report.files.find((f) => f.source.endsWith("broken.png"));
  assert.equal(broken.status, "failed");
  assert.match(broken.reason, /decode/i);
  assert.ok(fs.readFileSync(path.join(dir, "photo.webp")).subarray(8, 12).equals(Buffer.from("WEBP")));
});

test("existing outputs are protected unless --overwrite", () => {
  const dir = tree();
  fs.rmSync(path.join(dir, "broken.png"));
  fs.writeFileSync(path.join(dir, "photo.webp"), "keep me");
  let r = json(["scan", dir]);
  assert.equal(r.code, 0);
  assert.equal(r.report.summary.skipped, 1);
  assert.equal(fs.readFileSync(path.join(dir, "photo.webp"), "utf8"), "keep me");
  r = json(["scan", dir, "--overwrite"]);
  assert.equal(r.report.summary.converted, 2);
  assert.notEqual(fs.readFileSync(path.join(dir, "photo.webp"), "utf8"), "keep me");
});

test("--dry-run writes nothing", () => {
  const dir = tree();
  const { code, report } = json(["scan", dir, "--dry-run"]);
  assert.equal(code, 0);
  assert.equal(report.summary.wouldConvert, 3);
  assert.ok(!fs.existsSync(path.join(dir, "photo.webp")));
});

test("sources are never overwritten, and colliding outputs fail", () => {
  const dir = tree();
  fs.rmSync(path.join(dir, "broken.png"));
  // jpeg output for photo.jpg would be photo.jpg itself.
  let r = json(["scan", dir, "--format", "jpeg", "--overwrite"]);
  const photo = r.report.files.find((f) => f.source.endsWith("photo.jpg"));
  assert.equal(photo.status, "skipped");
  assert.ok(fs.readFileSync(path.join(dir, "photo.jpg")).equals(fs.readFileSync(path.join(FIXTURES, "gradient.jpg"))));
  // a.jpg and a.png both map to a.webp.
  fs.copyFileSync(path.join(FIXTURES, "alpha.png"), path.join(dir, "photo.png"));
  r = json(["scan", dir]);
  assert.equal(r.code, 1);
  assert.equal(r.report.files.find((f) => f.source.endsWith("photo.png")).status, "failed");
  // photo.jpg → photo.png would replace the other source photo.png, even with --overwrite.
  const before = fs.readFileSync(path.join(dir, "photo.png"));
  r = json(["scan", dir, "--format", "png", "--overwrite"]);
  assert.equal(r.code, 1);
  const jpg = r.report.files.find((f) => f.source.endsWith("photo.jpg"));
  assert.equal(jpg.status, "failed");
  assert.match(jpg.reason, /another source/);
  assert.ok(fs.readFileSync(path.join(dir, "photo.png")).equals(before), "a source was overwritten");
});

test("--out-dir mirrors the tree; --preset and sizing flags apply", () => {
  const dir = tree();
  fs.rmSync(path.join(dir, "broken.png"));
  const out = path.join(dir, "optimized");
  const { code, report } = json(["scan", dir, "--out-dir", out, "--preset", "thumbnail", "--format", "png"]);
  assert.equal(code, 0);
  const logo = report.files.find((f) => f.source.endsWith("logo.png"));
  assert.equal(logo.output, path.join(out, "sub", "logo.png"));
  assert.deepEqual([logo.width, logo.height], [120, 120], "thumbnail = cover 320x320, never enlarged → 120x120 crop");
  // A second run must not treat outputs inside --out-dir as sources.
  const again = json(["scan", dir, "--out-dir", out, "--preset", "thumbnail", "--format", "png"]);
  assert.equal(again.report.summary.found, 2);
});

test("usage errors exit 2", () => {
  assert.equal(run(["scan", "/definitely/not/here"]).code, 2);
  assert.equal(run(["scan"]).code, 2);
  assert.equal(run(["scan", ".", "--quality", "0"]).code, 2);
  assert.equal(run(["scan", ".", "--format", "gif"]).code, 2);
  assert.equal(run(["scan", ".", "--preset", "nope"]).code, 2);
  assert.equal(run(["scan", ".", "--bogus"]).code, 2);
  assert.equal(run(["frobnicate"]).code, 2);
  assert.equal(run(["--help"]).code, 0);
  assert.match(run(["--version"]).stdout, /^\d+\.\d+\.\d+/);
});
