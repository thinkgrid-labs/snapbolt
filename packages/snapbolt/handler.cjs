// Next.js App Router GET handler for on-demand image optimization.
//
//   // app/api/image/route.ts
//   export { GET } from '@thinkgrid/snapbolt/handler';
//
// The implementation lives in @thinkgrid/snapbolt-cli/handler (next to the native
// addon); this entry point loads it at runtime so bundlers never trace into the
// .node binary. See USAGE.md for the SNAPBOLT_* environment variables.

"use strict";

// createRequire(__filename) keeps the load opaque to webpack/Turbopack.
const { createRequire } = require("node:module");
const nodeRequire = createRequire(__filename);

let impl = null;
function load() {
  if (!impl) {
    try {
      impl = nodeRequire("@thinkgrid/snapbolt-cli/handler");
    } catch (e) {
      if (e && e.code === "MODULE_NOT_FOUND" && String(e.message).includes("@thinkgrid/snapbolt-cli")) {
        throw new Error(
          "[snapbolt] @thinkgrid/snapbolt-cli is not installed.\nRun: npm install @thinkgrid/snapbolt-cli",
        );
      }
      throw e;
    }
  }
  return impl;
}

async function GET(request) {
  return load().GET(request);
}

function createImageHandler(options) {
  return load().createImageHandler(options);
}

module.exports = { GET, createImageHandler };
