import type { OptimizeInput } from './index';

export type PresetName = 'web' | 'hero' | 'thumbnail' | 'og' | 'webp-only';

/** Named option sets for `optimize()`, the CLI (`--preset`) and the Vite plugin. */
export declare const presets: Readonly<Record<PresetName, Readonly<OptimizeInput>>>;

/** Options for `name` merged with `overrides` (undefined values ignored). Throws for unknown names. */
export declare function resolvePreset(
  name?: PresetName | string | null,
  overrides?: OptimizeInput,
): OptimizeInput;
