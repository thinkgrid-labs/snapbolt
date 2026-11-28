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
  /** Images fetched/encoded at once. Default 4. `SNAPBOLT_MAX_CONCURRENT_JOBS` */
  maxConcurrentJobs?: number;
  /** Requests allowed to wait for a job slot before 503. Default 64. `SNAPBOLT_MAX_QUEUE` */
  maxQueue?: number;
  /** `Cache-Control` max-age in seconds. Default 86400. `SNAPBOLT_CACHE_MAX_AGE` */
  cacheMaxAge?: number;
  /** Add `immutable` to `Cache-Control`. Default false. `SNAPBOLT_CACHE_IMMUTABLE` */
  cacheImmutable?: boolean;
  /** Override the encoder (defaults to the native addon's `optimizeImage`). */
  optimizeImage?: (
    input: Buffer,
    quality?: number,
    width?: number,
    height?: number,
    format?: string,
  ) => Buffer;
}

/**
 * GET handler for on-demand image optimization, configured from `SNAPBOLT_*`
 * environment variables. Query: `url` (required), `w`, `h`, `q` (1-100), `fmt`
 * (`auto` | `webp` | `avif` | `jpeg` | `png`; `auto` = WebP).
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
