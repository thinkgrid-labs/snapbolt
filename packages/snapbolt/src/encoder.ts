// Browser WebP encoding.
//
// Preferred path: a dedicated Web Worker decodes with createImageBitmap() and
// encodes with OffscreenCanvas.convertToBlob(), so decoding, resizing and encoding
// all happen off the main thread. The worker is created from an inline Blob URL,
// so no bundler configuration is needed.
//
// Fallback path (main thread, <canvas>): used when Workers, OffscreenCanvas or
// createImageBitmap are unavailable, when a Content-Security-Policy blocks blob:
// workers, or when the worker fails for a particular image.
//
// Neither path uses WebAssembly: lossy WebP needs libwebp (C), which cannot be
// linked into wasm32-unknown-unknown; the browser's own encoder is used instead.

export interface EncodeRequest {
    quality: number;
    maxWidth?: number;
    maxHeight?: number;
}

/** Target size: fit within maxWidth × maxHeight, never enlarge. */
export function targetSize(w: number, h: number, maxWidth?: number, maxHeight?: number): [number, number] {
    let tw = Math.max(1, w);
    let th = Math.max(1, h);
    if (maxWidth && tw > maxWidth) { th = Math.max(1, Math.round((th * maxWidth) / tw)); tw = maxWidth; }
    if (maxHeight && th > maxHeight) { tw = Math.max(1, Math.round((tw * maxHeight) / th)); th = maxHeight; }
    return [tw, th];
}

const notWebP = (type: string) =>
    new Error(`Browser canvas does not support WebP output (got ${type || 'nothing'}).`);

// ── Worker path ───────────────────────────────────────────────────────────────

// Plain ES2017 so it runs as-is inside the worker; keep in sync with targetSize().
const WORKER_SOURCE = `
self.onmessage = async (e) => {
  const { id, blob, quality, maxWidth, maxHeight } = e.data;
  try {
    const bmp = await createImageBitmap(blob);
    let w = Math.max(1, bmp.width), h = Math.max(1, bmp.height);
    if (maxWidth && w > maxWidth) { h = Math.max(1, Math.round((h * maxWidth) / w)); w = maxWidth; }
    if (maxHeight && h > maxHeight) { w = Math.max(1, Math.round((w * maxHeight) / h)); h = maxHeight; }
    const canvas = new OffscreenCanvas(w, h);
    const ctx = canvas.getContext('2d');
    if (!ctx) throw new Error('OffscreenCanvas 2D context unavailable');
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(bmp, 0, 0, w, h);
    bmp.close();
    const out = await canvas.convertToBlob({ type: 'image/webp', quality: quality / 100 });
    self.postMessage({ id, blob: out });
  } catch (err) {
    self.postMessage({ id, error: String((err && err.message) || err) });
  }
};
`;

type Pending = { resolve: (b: Blob) => void; reject: (e: Error) => void };

let worker: Worker | null = null;
let workerDisabled = false;
let nextId = 0;
const pending = new Map<number, Pending>();

function workerSupported(): boolean {
    return (
        !workerDisabled &&
        typeof Worker !== 'undefined' &&
        typeof OffscreenCanvas !== 'undefined' &&
        typeof createImageBitmap === 'function' &&
        typeof Blob !== 'undefined' &&
        typeof URL !== 'undefined' &&
        typeof URL.createObjectURL === 'function'
    );
}

function failAll(message: string) {
    for (const [, p] of pending) p.reject(new Error(message));
    pending.clear();
}

function getWorker(): Worker | null {
    if (worker) return worker;
    if (!workerSupported()) return null;
    try {
        const url = URL.createObjectURL(new Blob([WORKER_SOURCE], { type: 'text/javascript' }));
        const w = new Worker(url);
        URL.revokeObjectURL(url);
        w.onmessage = (e: MessageEvent<{ id: number; blob?: Blob; error?: string }>) => {
            const p = pending.get(e.data.id);
            if (!p) return;
            pending.delete(e.data.id);
            if (e.data.blob) p.resolve(e.data.blob);
            else p.reject(new Error(e.data.error ?? 'Worker returned no result'));
        };
        w.onerror = (e) => {
            // CSP violations and script errors land here: stop using workers.
            e.preventDefault?.();
            workerDisabled = true;
            worker = null;
            w.terminate();
            failAll('Worker unavailable');
        };
        worker = w;
        return w;
    } catch {
        workerDisabled = true;
        return null;
    }
}

function encodeInWorker(blob: Blob, req: EncodeRequest): Promise<Blob> | null {
    const w = getWorker();
    if (!w) return null;
    const id = nextId++;
    return new Promise<Blob>((resolve, reject) => {
        pending.set(id, { resolve, reject });
        w.postMessage({ id, blob, quality: req.quality, maxWidth: req.maxWidth, maxHeight: req.maxHeight });
    });
}

// ── Main-thread path ─────────────────────────────────────────────────────────

export function encodeOnMainThread(blob: Blob, req: EncodeRequest): Promise<Blob> {
    return new Promise((resolve, reject) => {
        const img = new Image();
        const blobUrl = URL.createObjectURL(blob);
        img.onload = () => {
            URL.revokeObjectURL(blobUrl);
            const [w, h] = targetSize(img.naturalWidth || img.width, img.naturalHeight || img.height, req.maxWidth, req.maxHeight);
            const canvas = document.createElement('canvas');
            canvas.width = w;
            canvas.height = h;
            const ctx = canvas.getContext('2d');
            if (!ctx) { reject(new Error('Canvas not supported')); return; }
            ctx.imageSmoothingEnabled = true;
            ctx.imageSmoothingQuality = 'high';
            ctx.drawImage(img, 0, 0, w, h);
            canvas.toBlob(
                (b) => {
                    if (!b) { reject(new Error('Canvas toBlob failed')); return; }
                    if (b.type !== 'image/webp') { reject(notWebP(b.type)); return; }
                    resolve(b);
                },
                'image/webp',
                req.quality / 100,
            );
        };
        img.onerror = () => { URL.revokeObjectURL(blobUrl); reject(new Error('Failed to load image')); };
        img.src = blobUrl;
    });
}

// ── Public entry point ───────────────────────────────────────────────────────

/**
 * Encodes `blob` to WebP at `quality` (1-100), downscaling to fit within
 * maxWidth × maxHeight (never enlarging). Runs in a Web Worker when possible.
 */
export async function encodeWebP(blob: Blob, req: EncodeRequest): Promise<Blob> {
    const viaWorker = encodeInWorker(blob, req);
    if (viaWorker) {
        try {
            const out = await viaWorker;
            if (out.type === 'image/webp') return out;
            // The browser cannot encode WebP at all; the main thread will not either.
            throw notWebP(out.type);
        } catch (e) {
            if (e instanceof Error && e.message.startsWith('Browser canvas does not support WebP')) throw e;
            // Decoder or worker problem for this image: retry on the main thread.
        }
    }
    return encodeOnMainThread(blob, req);
}

/** Test hook: reset the shared worker state. */
export function __resetEncoderForTests() {
    worker?.terminate();
    worker = null;
    workerDisabled = false;
    failAll('reset');
}
