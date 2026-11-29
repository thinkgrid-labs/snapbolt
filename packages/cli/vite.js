// Official Vite plugin for Snapbolt.
//
//   // vite.config.ts
//   import { defineConfig } from 'vite';
//   import snapbolt from '@thinkgrid/snapbolt-cli/vite';
//   export default defineConfig({ plugins: [snapbolt()] });
//
// 1. Query imports — generate an optimized variant of a local image:
//      import hero from './hero.jpg?snapbolt&w=1200&format=webp';
//      import thumb from './hero.jpg?snapbolt&preset=thumbnail';
//    Params: w, h, format (webp|avif|jpeg|png), quality, fit, preset.
//    In `vite build` the result is emitted as a hashed asset; in `vite dev` it is
//    served as a data: URL (no files written).
//
// 2. Build-time compression — JPEG/PNG/WebP assets in the bundle are re-encoded
//    in their own format and replaced only when the result is smaller. Disable
//    with `compress: false`.
//
// Processing uses the same native pipeline as everywhere else: EXIF orientation
// applied, sRGB, metadata stripped, never enlarged.

"use strict";

const fsp = require("node:fs/promises");
const path = require("node:path");
const { createRequire } = require("node:module");
const { resolvePreset } = require("./presets.js");

const nodeRequire = createRequire(__filename);
const EXT = { webp: ".webp", avif: ".avif", jpeg: ".jpg", png: ".png" };
const ASSET_FORMAT = { ".jpg": "jpeg", ".jpeg": "jpeg", ".png": "png", ".webp": "webp" };

function intParam(params, name, min, max, id) {
  const raw = params.get(name);
  if (raw === null || raw === "") return undefined;
  if (!/^\d+$/.test(raw) || Number(raw) < min || Number(raw) > max) {
    throw new Error(`[snapbolt] ${name} must be an integer from ${min} to ${max} in ${id}`);
  }
  return Number(raw);
}

function matches(pattern, id) {
  if (!pattern) return false;
  if (pattern instanceof RegExp) return pattern.test(id);
  if (typeof pattern === "function") return Boolean(pattern(id));
  if (Array.isArray(pattern)) return pattern.some((p) => matches(p, id));
  return id.includes(String(pattern));
}

/**
 * @param {import('./vite').SnapboltViteOptions} [options]
 * @returns {import('vite').Plugin}
 */
function snapbolt(options = {}) {
  const {
    compress = true,
    include = /\.(jpe?g|png|webp)$/i,
    exclude,
    quality = 80,
    minSavings = 0.02,
    defaults = {},
  } = options;
  let optimizeFn = null;
  const optimize = (...args) => {
    if (!optimizeFn) optimizeFn = options.optimize || nodeRequire("./index.js").optimize;
    return optimizeFn(...args);
  };
  let isBuild = false;
  let logger = console;

  return {
    name: "snapbolt",
    enforce: "pre",

    configResolved(config) {
      isBuild = config.command === "build";
      logger = config.logger || console;
    },

    async load(id) {
      const q = id.indexOf("?");
      if (q < 0) return null;
      const params = new URLSearchParams(id.slice(q + 1));
      if (!params.has("snapbolt")) return null;
      const file = id.slice(0, q);
      const opts = resolvePreset(params.get("preset") || undefined, {
        ...defaults,
        format: params.get("format") || undefined,
        quality: intParam(params, "quality", 1, 100, id),
        width: intParam(params, "w", 1, 16384, id),
        height: intParam(params, "h", 1, 16384, id),
        fit: params.get("fit") || undefined,
      });
      opts.format = opts.format || "webp";
      if (!EXT[opts.format]) throw new Error(`[snapbolt] unsupported format "${opts.format}" in ${id}`);
      this.addWatchFile?.(file);

      // Build-time, local files: allow w/h up to the decoder limit (16384).
      const out = await optimize(await fsp.readFile(file), { maxOutputDimension: 16384, ...opts });
      if (isBuild) {
        const name = path.basename(file, path.extname(file)) + EXT[opts.format];
        const ref = this.emitFile({ type: "asset", name, source: out.data });
        return `export default import.meta.ROLLUP_FILE_URL_${ref};`;
      }
      return `export default ${JSON.stringify(`data:${out.mime};base64,${out.data.toString("base64")}`)};`;
    },

    async generateBundle(_outputOptions, bundle) {
      if (!isBuild || compress === false) return;
      const assets = Object.values(bundle).filter(
        (a) =>
          a.type === "asset" &&
          ASSET_FORMAT[path.extname(a.fileName).toLowerCase()] &&
          matches(include, a.fileName) &&
          !matches(exclude, a.fileName) &&
          typeof a.source !== "string",
      );
      let before = 0;
      let after = 0;
      for (const asset of assets) {
        const input = Buffer.from(asset.source);
        try {
          const out = await optimize(input, {
            format: ASSET_FORMAT[path.extname(asset.fileName).toLowerCase()],
            quality,
          });
          before += input.length;
          if (out.data.length <= input.length * (1 - minSavings)) {
            asset.source = out.data;
            after += out.data.length;
          } else {
            after += input.length;
          }
        } catch (e) {
          logger.warn(`[snapbolt] kept ${asset.fileName} unchanged: ${e.message}`);
        }
      }
      if (assets.length && before > after) {
        const pct = (((before - after) / before) * 100).toFixed(1);
        logger.info(`[snapbolt] compressed ${assets.length} image asset(s): ${before} → ${after} bytes (-${pct}%)`);
      }
    },
  };
}

module.exports = snapbolt;
module.exports.default = snapbolt;
module.exports.snapbolt = snapbolt;
