import type { ImageHandlerOptions } from '@thinkgrid/snapbolt-cli/handler';

/**
 * Next.js App Router GET handler for on-demand image optimization.
 * Requires `@thinkgrid/snapbolt-cli` to be installed.
 *
 * @example
 * // app/api/image/route.ts
 * export { GET } from '@thinkgrid/snapbolt/handler';
 */
export declare function GET(request: Request): Promise<Response>;

/** Creates a GET handler with explicit options (overrides `SNAPBOLT_*` env vars). */
export declare function createImageHandler(
  options?: ImageHandlerOptions,
): (request: Request) => Promise<Response>;

export type { ImageHandlerOptions };
