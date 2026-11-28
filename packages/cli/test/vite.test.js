// Vite plugin integration test: a real `vite build` of a temp project.
"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const snapbolt = require("../vite.js");
const { optimize, sniffMime } = { ...require("../index.js"), ...require("../handler.js") };
const FIXTURES = path.join(__dirname, "..", "..", "server", "tests", "fixtures");

let vite;
try {
  vite = require("vite");
} catch {
  vite = null;
}

test("vite build: ?snapbolt imports and in-place asset compression", { skip: !vite && "vite not installed" }, async () => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "snapbolt-vite-")));
  fs.copyFileSync(path.join(FIXTURES, "gradient.png"), path.join(root, "hero.png")); // 320x240, ~210 KB
  fs.copyFileSync(path.join(FIXTURES, "gradient.jpg"), path.join(root, "photo.jpg"));
  fs.writeFileSync(path.join(root, "index.html"), '<!doctype html><script type="module" src="./main.js"></script>');
  fs.writeFileSync(
    path.join(root, "main.js"),
    [
      "import hero from './hero.png?snapbolt&w=160&format=webp';",
      "import thumb from './hero.png?snapbolt&preset=thumbnail&format=png';",
      "import photo from './hero.png';",
      "document.body.dataset.urls = JSON.stringify([hero, thumb, photo]);",
    ].join("\n"),
  );

  await vite.build({
    root,
    logLevel: "silent",
    configFile: false,
    plugins: [snapbolt()],
    build: { outDir: path.join(root, "dist"), assetsInlineLimit: 0 },
  });

  const assetsDir = path.join(root, "dist", "assets");
  const files = fs.readdirSync(assetsDir);
  const webp = files.find((f) => /^hero-.*\.webp$/.test(f));
  assert.ok(webp, `expected an emitted hero-*.webp, got ${files.join(", ")}`);
  const webpBytes = fs.readFileSync(path.join(assetsDir, webp));
  assert.equal(sniffMime(webpBytes), "image/webp");
  const info = await optimize(webpBytes, { format: "png" });
  assert.deepEqual([info.width, info.height], [160, 120]);

  const pngs = files.filter((f) => /^hero-.*\.png$/.test(f)).map((f) => fs.readFileSync(path.join(assetsDir, f)));
  assert.equal(pngs.length, 2, "thumbnail variant + original asset");
  const dims = await Promise.all(pngs.map((b) => optimize(b, { format: "png" }).then((o) => `${o.width}x${o.height}`)));
  assert.ok(dims.includes("240x240"), `thumbnail is a 240x240 cover crop (never enlarged): ${dims}`);

  const js = fs.readFileSync(path.join(assetsDir, files.find((f) => f.endsWith(".js"))), "utf8");
  assert.ok(js.includes(webp), "bundle references the emitted WebP");
});

test("dev mode returns a data: URL", async () => {
  const plugin = snapbolt();
  plugin.configResolved({ command: "serve" });
  const code = await plugin.load.call({}, path.join(FIXTURES, "alpha.png") + "?snapbolt&w=20&format=webp");
  assert.match(code, /^export default "data:image\/webp;base64,/);
  assert.equal(await plugin.load.call({}, path.join(FIXTURES, "alpha.png")), null, "plain imports untouched");
  await assert.rejects(() => plugin.load.call({}, path.join(FIXTURES, "alpha.png") + "?snapbolt&w=0"), /w must be/);
});
