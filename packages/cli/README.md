# @thinkgrid/snapbolt-cli

Native (Rust) image optimization for Node.js: an async API, a CLI, a Vite plugin and the Next.js image route handler. Part of [Snapbolt](https://github.com/thinkgrid-labs/snapbolt).

> Full guide: **[USAGE.md](https://github.com/thinkgrid-labs/snapbolt/blob/main/USAGE.md)**

```bash
npm install @thinkgrid/snapbolt-cli
```

Prebuilt binaries ship inside the package (no Rust toolchain needed) for:

| Platform | Binary |
|---|---|
| macOS arm64 / x64 | `snapbolt-cli.darwin-arm64.node`, `snapbolt-cli.darwin-x64.node` |
| Linux x64 / arm64 (glibc) | `snapbolt-cli.linux-x64-gnu.node`, `snapbolt-cli.linux-arm64-gnu.node` |
| Linux x64 (musl, Alpine) | `snapbolt-cli.linux-x64-musl.node` |
| Windows x64 | `snapbolt-cli.win32-x64-msvc.node` |

Requires Node.js 18.17 or newer.

## Node.js API

```js
const { optimize } = require('@thinkgrid/snapbolt-cli');

const { data, mime, width, height } = await optimize(buffer, {
  format: 'webp',   // webp | avif | jpeg | png
  quality: 80,      // 1-100
  width: 1200,      // optional; height too
  fit: 'inside',    // inside | cover | contain | fill
});
```

`optimize()` runs on the libuv threadpool and never blocks the event loop. Every output has EXIF orientation applied, colour converted to sRGB and metadata stripped; images are never enlarged unless `enlarge: true`.

## CLI

```bash
npx @thinkgrid/snapbolt-cli scan ./public                     # JPEG/PNG → WebP next to each file
npx @thinkgrid/snapbolt-cli scan ./public --format avif --width 1600
npx @thinkgrid/snapbolt-cli scan ./images --preset thumbnail --out-dir ./thumbs
npx @thinkgrid/snapbolt-cli scan ./public --dry-run --json
```

Existing outputs are skipped unless `--overwrite`; sources are never overwritten. Exit code 1 if any file fails, 2 for usage errors. Run `snapbolt-cli --help` for every option.

## Vite plugin

```js
// vite.config.js
import snapbolt from '@thinkgrid/snapbolt-cli/vite';
export default { plugins: [snapbolt()] };
```

```js
import hero from './hero.jpg?snapbolt&w=1200&format=webp';
```

Bundled JPEG/PNG/WebP assets are also re-encoded at build time when that makes them smaller.

## Next.js route handler

```ts
// app/api/image/route.ts
export { GET } from '@thinkgrid/snapbolt-cli/handler'; // or '@thinkgrid/snapbolt/handler'
```

Configure with `SNAPBOLT_*` environment variables or `createImageHandler(options)`. Private and loopback destinations are refused by default; set `SNAPBOLT_ALLOWED_DOMAINS` in production. See [USAGE.md](https://github.com/thinkgrid-labs/snapbolt/blob/main/USAGE.md#nextjs-app-router).

## Presets

`web`, `hero`, `thumbnail`, `og`, `webp-only` — usable as `--preset`, `?snapbolt&preset=`, or:

```js
const { resolvePreset } = require('@thinkgrid/snapbolt-cli/presets');
await optimize(buffer, resolvePreset('thumbnail'));
```

## License

MIT
