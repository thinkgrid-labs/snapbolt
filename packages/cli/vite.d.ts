import type { Plugin } from 'vite';
import type { OptimizeInput } from './index';

export interface SnapboltViteOptions {
  /** Re-encode JPEG/PNG/WebP assets in the bundle (same format; kept only if smaller). Default true. */
  compress?: boolean;
  /** Assets considered for compression. Default /\.(jpe?g|png|webp)$/i. */
  include?: RegExp | string | ((fileName: string) => boolean) | Array<RegExp | string>;
  /** Assets never compressed. */
  exclude?: RegExp | string | ((fileName: string) => boolean) | Array<RegExp | string>;
  /** Quality for build-time compression. Default 80. */
  quality?: number;
  /** Minimum relative saving before an asset is replaced. Default 0.02 (2%). */
  minSavings?: number;
  /** Defaults merged into every `?snapbolt` import. */
  defaults?: OptimizeInput;
  /** Override the encoder (defaults to the native addon's `optimize`). */
  optimize?: (input: Buffer, options: OptimizeInput) => Promise<{ data: Buffer; mime: string; width: number; height: number }>;
}

/** Vite plugin: `?snapbolt` image imports and build-time asset compression. */
declare function snapbolt(options?: SnapboltViteOptions): Plugin;
export default snapbolt;
export { snapbolt };
