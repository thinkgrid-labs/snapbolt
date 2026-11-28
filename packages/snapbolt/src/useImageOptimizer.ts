import { useState, useEffect } from 'react';
import { encodeWebP } from './encoder.js';

export interface ImageOptimizerOptions {
    quality?: number;
    /**
     * Output format.
     * Ignored in the browser — output is always WebP via the browser's Canvas encoder
     * (in a Web Worker when available). Takes effect in server and native/CLI mode only.
     */
    format?: 'webp' | 'avif' | 'jpeg' | 'png';
    crossOrigin?: 'anonymous' | 'use-credentials';
    /** @deprecated Has no effect; the browser path does not load WebAssembly. */
    wasmUrl?: string;
    width?: number;
    height?: number;
    cache?: boolean;
}

export interface UseImageOptimizerResult {
    optimizedUrl: string | null;
    loading: boolean;
    error: string | null;
}

export const useImageOptimizer = (
    src: string | Blob,
    optionsOrQuality: number | ImageOptimizerOptions = {}
): UseImageOptimizerResult => {
    const options: ImageOptimizerOptions =
        typeof optionsOrQuality === 'number' ? { quality: optionsOrQuality } : optionsOrQuality;

    const { quality = 80, format = 'webp', crossOrigin, width, height, cache = true } = options;

    const [state, setState] = useState<UseImageOptimizerResult>({
        optimizedUrl: null,
        loading: false,
        error: null,
    });

    useEffect(() => {
        let mounted = true;
        let currentUrl: string | null = null;

        const process = async () => {
            if (!src) return;

            setState(prev => ({ ...prev, loading: true, error: null }));

            try {
                // Cache API requires an http/https URL as the key — encode params as query string.
                const cacheKey = typeof src === 'string'
                    ? `https://snapbolt.cache/v1?url=${encodeURIComponent(src)}&q=${quality}&fmt=${format}&w=${width || ''}&h=${height || ''}`
                    : null;

                if (cache && cacheKey && 'caches' in window) {
                    try {
                        const cacheStorage = await caches.open('snapbolt-v1');
                        const cachedResponse = await cacheStorage.match(cacheKey);
                        if (cachedResponse) {
                            const cachedBlob = await cachedResponse.blob();
                            const url = URL.createObjectURL(cachedBlob);
                            currentUrl = url;
                            if (mounted) setState({ optimizedUrl: url, loading: false, error: null });
                            return;
                        }
                    } catch (e) {
                        console.warn('Snapbolt Cache Error:', e);
                    }
                }

                let blob: Blob;
                if (typeof src === 'string') {
                    const fetchOpts: RequestInit = {};
                    if (crossOrigin === 'use-credentials') fetchOpts.credentials = 'include';
                    else if (crossOrigin === 'anonymous') fetchOpts.credentials = 'same-origin';

                    const resp = await fetch(src, fetchOpts);
                    if (!resp.ok) throw new Error(`Failed to fetch image: ${resp.statusText}`);

                    const contentType = resp.headers.get('Content-Type');
                    if (contentType && !['image/jpeg', 'image/jpg', 'image/png', 'image/webp'].some(t => contentType.includes(t))) {
                        console.warn(`Snapbolt: Unsupported Content-Type ${contentType}, skipping optimization.`);
                        if (mounted) setState({ optimizedUrl: src, loading: false, error: null });
                        return;
                    }

                    blob = await resp.blob();
                } else {
                    blob = src;
                }

                // Decode, resize and encode to WebP in a Web Worker (OffscreenCanvas) when
                // available, else on the main thread (<canvas>). The `format` option is
                // server/CLI only; browser mode always outputs WebP. Never enlarges.
                const optimizedBlob = await encodeWebP(blob, { quality, maxWidth: width, maxHeight: height });

                if (cache && cacheKey && 'caches' in window) {
                    try {
                        const cacheStorage = await caches.open('snapbolt-v1');
                        await cacheStorage.put(cacheKey, new Response(optimizedBlob, {
                            headers: new Headers({ 'Content-Type': 'image/webp' }),
                        }));
                    } catch (e) {
                        console.warn('Snapbolt Cache Write Error:', e);
                    }
                }

                const url = URL.createObjectURL(optimizedBlob);
                currentUrl = url;
                if (mounted) setState({ optimizedUrl: url, loading: false, error: null });
            } catch (err: any) {
                console.error('Snapbolt Optimization Failed:', err);
                if (mounted) {
                    setState({
                        optimizedUrl: typeof src === 'string' ? src : null,
                        loading: false,
                        error: err.message || 'Unknown error',
                    });
                }
            }
        };

        process();

        return () => {
            mounted = false;
            if (currentUrl) URL.revokeObjectURL(currentUrl);
        };
    }, [src, quality, format, crossOrigin, width, height, cache]);

    return state;
};
