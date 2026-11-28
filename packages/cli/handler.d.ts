/**
 * Options for {@link createImageHandler}. Each overrides the matching
 * `SNAPBOLT_*` environment variable.
 */
export interface ImageHandlerOptions {
  /** Hostname allowlist (exact or subdomain match). Empty = any public host. `SNAPBOLT_ALLOWED_DOMAINS` */
  allowedDomains?: string[];
  /** Allow loopback/private/link-local destinations (development only). `SNAPBOLT_ALLOW_PRIVATE_NETWORKS` */
  allowPrivateNetworks?: boolean;
  /** Largest upstream body accepted, in bytes. Default 25 MiB. `SNAPBOLT_MAX_SOURCE_BYTES` */
  maxSourceBytes?: number;
  /** Total time for fetching the source, including redirects. Default 20000. `SNAPBOLT_FETCH_TIMEOUT_MS` */
  fetchTimeoutMs?: number;
  /** Default 3. `SNAPBOLT_MAX_REDIRECTS` */
  maxRedirects?: number;
  /** Maximum `w`/`h`. Default 4096. `SNAPBOLT_MAX_OUTPUT_DIMENSION` */
  maxOutputDimension?: number;
  /** Largest source image (width × height). Default 50,000,000. `SNAPBOLT_MAX_INPUT_PIXELS` */
  maxInputPixels?: number;
  /**
   * Images fetched/encoded at once. Encodes run on the libuv threadpool (shared with
   * dns.lookup and fs), so the default is `UV_THREADPOOL_SIZE - 1` (3), capped by CPUs.
   * `SNAPBOLT_MAX_CONCURRENT_JOBS`
   */
  maxConcurrentJobs?: number;
  /** Requests allowed to wait for a job slot before 503. Default 64. `SNAPBOLT_MAX_QUEUE` */
  maxQueue?: number;
  /**
   * Largest AVIF output (width × height). Larger `fmt=avif` requests get 422 before
   * any pixels are decoded. Default 4,915,200 (2560 × 1920). 0 turns AVIF off.
   * `SNAPBOLT_MAX_AVIF_OUTPUT_PIXELS`
   */
  maxAvifOutputPixels?: number;
  /**
   * AVIF jobs running at once. They also take job slots, but never more than this,
   * so slow AVIF encodes cannot hold every slot. Default: half of
   * `maxConcurrentJobs`, at least 1. `SNAPBOLT_MAX_CONCURRENT_AVIF_JOBS`
   */
  maxConcurrentAvifJobs?: number;
  /** AVIF requests allowed to wait for an AVIF slot before 503. Default: twice `maxConcurrentAvifJobs`. `SNAPBOLT_MAX_QUEUED_AVIF_JOBS` */
  maxQueuedAvifJobs?: number;
  /**
   * Total estimated memory of concurrent jobs, in bytes. Each job reserves its
   * estimate (`estimateMemory()`, read from the image header) before decoding and
   * waits for room; a job larger than the whole budget gets 422. 0 = no budget.
   * Default: half the container (cgroup) memory limit, or 0 outside a container.
   * `SNAPBOLT_MEMORY_BUDGET_BYTES`
   */
  memoryBudgetBytes?: number;
  /** `Cache-Control` max-age in seconds. Default 86400. `SNAPBOLT_CACHE_MAX_AGE` */
  cacheMaxAge?: number;
  /** Add `immutable` to `Cache-Control`. Default false. `SNAPBOLT_CACHE_IMMUTABLE` */
  cacheImmutable?: boolean;
  /**
   * Base URL that relative `url` values (`/photos/a.jpg`) resolve against: your site,
   * a CDN, or a public S3-compatible bucket. Paths cannot escape it. `SNAPBOLT_ORIGIN`
   */
  origin?: string;
  /**
   * Override the memory estimator (defaults to the native addon's `estimateMemory`).
   * When `optimize` is overridden and this is not, the memory budget is off.
   */
  estimateMemory?: (input: Buffer, options: Record<string, unknown>) => number;
  /** Override the encoder (defaults to the native addon's async `optimize`). */
  optimize?: (
    input: Buffer,
    options: {
      quality?: number;
      width?: number;
      height?: number;
      format?: string;
      fit?: string;
      maxInputPixels?: number;
      maxOutputDimension?: number;
      maxAvifOutputPixels?: number;
    },
  ) => Promise<{ data: Buffer; mime: string; width: number; height: number }>;
}

/**
 * GET handler for on-demand image optimization, configured from `SNAPBOLT_*`
 * environment variables. Query: `url` (required), `w`, `h`, `q` (1-100), `fmt`
 * (`auto` | `webp` | `avif` | `jpeg` | `png`; `auto` = WebP), `fit`
 * (`inside` | `cover` | `contain` | `fill`). Images are never enlarged.
 *
 * @example
 * // app/api/image/route.ts
 * export { GET } from '@thinkgrid/snapbolt-cli/handler';
 */
export declare function GET(request: Request): Promise<Response>;

/** Creates a GET handler with explicit options. */
export declare function createImageHandler(
  options?: ImageHandlerOptions,
): (request: Request) => Promise<Response>;

/** True for loopback, private, link-local, CGNAT, multicast and reserved IP addresses. */
export declare function isForbiddenAddress(ip: string): boolean;

/** MIME type of a JPEG/PNG/WebP/AVIF buffer by magic bytes, or null. */
export declare function sniffMime(buf: Uint8Array): string | null;
