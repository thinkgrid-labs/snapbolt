# @thinkgrid/snapbolt

React components and hooks for [Snapbolt](https://github.com/thinkgrid-labs/snapbolt): `SmartImage` (responsive `src`/`srcset`, priority preload, blur placeholder) and `useImageOptimizer` (WebP compression in the browser).

> Full guide: **[USAGE.md](https://github.com/thinkgrid-labs/snapbolt/blob/main/USAGE.md)**

```bash
npm install @thinkgrid/snapbolt
# For server-side optimization (Next.js route handler) also:
npm install @thinkgrid/snapbolt-cli
```

## Next.js (App Router)

```js
// next.config.mjs
export default {
  transpilePackages: ['@thinkgrid/snapbolt'],
  serverExternalPackages: ['@thinkgrid/snapbolt-cli'],
};
```

```ts
// app/api/image/route.ts
export { GET } from '@thinkgrid/snapbolt/handler';
```

```tsx
// components/Providers.tsx
'use client';
import { SnapboltProvider } from '@thinkgrid/snapbolt';

export default function Providers({ children }: { children: React.ReactNode }) {
  return <SnapboltProvider serverUrl="/api">{children}</SnapboltProvider>;
}
```

```tsx
import SmartImage from '@thinkgrid/snapbolt/image';

<SmartImage src="https://cdn.example.com/hero.jpg" alt="Hero" width={1200} height={630} priority />
```

Set `SNAPBOLT_ALLOWED_DOMAINS` in production. Set `SNAPBOLT_ORIGIN` to use relative sources such as `src="/hero.jpg"`. On React 19, `priority` preloads are emitted in the server-rendered HTML.

## In the browser (React / Vite)

```tsx
import { useImageOptimizer } from '@thinkgrid/snapbolt';

const { optimizedUrl, loading, error } = useImageOptimizer(file, { quality: 80, width: 1600 });
```

Output is always **WebP**, produced by the browser's own encoder in a Web Worker (`OffscreenCanvas`) when available, otherwise on the main thread. The `format` option is ignored in the browser. No WebAssembly is loaded and no bundler configuration is needed. Images are never enlarged.

`SmartImage` without a `serverUrl` uses the same browser path.

## WebAssembly export

`@thinkgrid/snapbolt/browser` is a separate `wasm-pack` build of the Rust core. It re-encodes JPEG and PNG; it has no WebP or AVIF encoder (those throw). The hook does not use it.

## License

MIT
