// Named option sets shared by the CLI, the Vite plugin and the Node.js API.
//
//   const { presets, resolvePreset } = require('@thinkgrid/snapbolt-cli/presets');
//   await optimize(buf, resolvePreset('thumbnail', { quality: 70 }));
//
// Every preset is a plain `optimize()` options object; explicit options win.

"use strict";

const presets = Object.freeze({
  /** General web delivery: WebP, fit within 1920 px, quality 80. */
  web: Object.freeze({ format: "webp", quality: 80, width: 1920, fit: "inside" }),
  /** Large hero/LCP images: AVIF, fit within 2560 px, quality 60. */
  hero: Object.freeze({ format: "avif", quality: 60, width: 2560, fit: "inside" }),
  /** Square thumbnails: WebP 320×320, centre-cropped, quality 75. */
  thumbnail: Object.freeze({ format: "webp", quality: 75, width: 320, height: 320, fit: "cover" }),
  /** Social/OG cards: JPEG 1200×630, centre-cropped, quality 85. */
  og: Object.freeze({ format: "jpeg", quality: 85, width: 1200, height: 630, fit: "cover" }),
  /** Keep dimensions, re-encode to WebP at quality 80 (the 0.3.x CLI default). */
  "webp-only": Object.freeze({ format: "webp", quality: 80 }),
});

/**
 * Returns the options for `name`, merged with `overrides` (undefined values ignored).
 * Throws for an unknown preset name.
 */
function resolvePreset(name, overrides = {}) {
  let base = {};
  if (name !== undefined && name !== null && name !== "") {
    if (!Object.prototype.hasOwnProperty.call(presets, name)) {
      throw new Error(`Unknown preset "${name}". Available: ${Object.keys(presets).join(", ")}`);
    }
    base = presets[name];
  }
  const out = { ...base };
  for (const [k, v] of Object.entries(overrides)) {
    if (v !== undefined) out[k] = v;
  }
  return out;
}

module.exports = { presets, resolvePreset };
