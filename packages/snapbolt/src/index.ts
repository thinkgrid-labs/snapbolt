// Hook: client-side WebP optimization (browser Canvas encoder, in a Web Worker when available)
export { useImageOptimizer } from './useImageOptimizer.js';
export type { ImageOptimizerOptions, UseImageOptimizerResult } from './useImageOptimizer.js';

export type OutputFormat = 'webp' | 'avif' | 'jpeg' | 'png';

// SmartImage component + provider
export { SmartImage, default } from './SmartImage.js';
export type { SmartImageProps } from './SmartImage.js';

export { SnapboltProvider, useSnapboltConfig } from './context.js';
export type { SnapboltConfig } from './context.js';
