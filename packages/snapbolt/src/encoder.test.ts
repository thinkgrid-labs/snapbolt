/** @vitest-environment jsdom */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { encodeWebP, targetSize, __resetEncoderForTests } from './encoder';

// ── Fakes ─────────────────────────────────────────────────────────────────────

type Reply = { blob?: Blob; error?: string };
let workerReply: (msg: { id: number; quality: number; maxWidth?: number }) => Reply;
let constructed = 0;
let posted: Array<Record<string, unknown>> = [];

class FakeWorker {
    onmessage: ((e: MessageEvent) => void) | null = null;
    onerror: ((e: ErrorEvent) => void) | null = null;
    constructor() {
        constructed++;
    }
    postMessage(msg: { id: number; quality: number; maxWidth?: number }) {
        posted.push(msg);
        const reply = workerReply(msg);
        setTimeout(() => this.onmessage?.({ data: { id: msg.id, ...reply } } as MessageEvent), 0);
    }
    terminate() {}
}

let imagesCreated = 0;
class MockImage {
    width = 400;
    height = 200;
    naturalWidth = 400;
    naturalHeight = 200;
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    constructor() {
        imagesCreated++;
    }
    set src(v: string) {
        if (v) setTimeout(() => this.onload?.(), 0);
    }
}

const tagOf = new WeakMap<Blob, string>();
const webp = (tag = 'main') => {
    const b = new Blob([tag], { type: 'image/webp' });
    tagOf.set(b, tag);
    return b;
};
const tag = (b: Blob) => tagOf.get(b);
const input = () => new Blob(['png'], { type: 'image/png' });

beforeEach(() => {
    __resetEncoderForTests();
    constructed = 0;
    imagesCreated = 0;
    posted = [];
    workerReply = () => ({ blob: webp('worker') });
    vi.stubGlobal('Worker', FakeWorker);
    vi.stubGlobal('OffscreenCanvas', class {});
    vi.stubGlobal('createImageBitmap', vi.fn());
    vi.stubGlobal('Image', MockImage);
    URL.createObjectURL = vi.fn(() => 'blob:x');
    URL.revokeObjectURL = vi.fn();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
        drawImage: vi.fn(),
    } as unknown as CanvasRenderingContext2D);
    vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation(function (cb: BlobCallback) {
        cb(webp('main'));
    });
});

afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
});

// ── Tests ─────────────────────────────────────────────────────────────────────

describe('targetSize', () => {
    it('fits within the box and never enlarges', () => {
        expect(targetSize(400, 200, 100)).toEqual([100, 50]);
        expect(targetSize(400, 200, undefined, 50)).toEqual([100, 50]);
        expect(targetSize(400, 200, 1000, 1000)).toEqual([400, 200]);
        expect(targetSize(400, 200, 100, 10)).toEqual([20, 10]);
        expect(targetSize(0, 0)).toEqual([1, 1]);
    });
});

describe('encodeWebP', () => {
    it('uses the worker when Worker + OffscreenCanvas + createImageBitmap exist', async () => {
        const out = await encodeWebP(input(), { quality: 70, maxWidth: 100 });
        expect(tag(out)).toBe('worker');
        expect(posted[0]).toMatchObject({ quality: 70, maxWidth: 100 });
        expect(imagesCreated).toBe(0); // main thread not touched
        await encodeWebP(input(), { quality: 70 });
        expect(constructed).toBe(1); // one shared worker
    });

    it('falls back to the main thread when the worker fails for an image', async () => {
        workerReply = () => ({ error: 'The source image could not be decoded.' });
        const out = await encodeWebP(input(), { quality: 80 });
        expect(tag(out)).toBe('main');
        expect(imagesCreated).toBe(1);
    });

    it('falls back permanently when the worker cannot be created (e.g. CSP)', async () => {
        vi.stubGlobal(
            'Worker',
            class {
                constructor() {
                    constructed++;
                    throw new Error('blocked by CSP');
                }
            },
        );
        expect(tag(await encodeWebP(input(), { quality: 80 }))).toBe('main');
        expect(tag(await encodeWebP(input(), { quality: 80 }))).toBe('main');
        expect(constructed).toBe(1);
    });

    it('uses the main thread when OffscreenCanvas is missing', async () => {
        vi.stubGlobal('OffscreenCanvas', undefined);
        expect(tag(await encodeWebP(input(), { quality: 80 }))).toBe('main');
        expect(constructed).toBe(0);
    });

    it('rejects when the browser cannot encode WebP at all', async () => {
        workerReply = () => ({ blob: new Blob(['png'], { type: 'image/png' }) });
        await expect(encodeWebP(input(), { quality: 80 })).rejects.toThrow(/does not support WebP/);

        vi.stubGlobal('Worker', undefined);
        __resetEncoderForTests();
        vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation(function (cb: BlobCallback) {
            cb(new Blob(['png'], { type: 'image/png' }));
        });
        await expect(encodeWebP(input(), { quality: 80 })).rejects.toThrow(/does not support WebP/);
    });

    it('main-thread path downsizes without enlarging', async () => {
        vi.stubGlobal('Worker', undefined);
        const sizes: Array<[number, number]> = [];
        vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation(function (this: HTMLCanvasElement, cb: BlobCallback) {
            sizes.push([this.width, this.height]);
            cb(webp());
        });
        await encodeWebP(input(), { quality: 80, maxWidth: 100 });
        await encodeWebP(input(), { quality: 80, maxWidth: 4000 });
        expect(sizes).toEqual([[100, 50], [400, 200]]);
    });
});
