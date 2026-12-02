import {afterEach, describe, expect, it, vi} from 'vitest';
import {decodeDjvuPageImageData} from '@app/platform/browser-api/browserDjvuRasterizer';
import {setDjvuWorkerPageSizes} from '@app/platform/browser-api/browserDjvuSource';
import type {IDjvuWorker} from '@app/platform/browser-api/browserDjvuWorkerClient';

class StrictImageData {
    public readonly data: Uint8ClampedArray<ArrayBuffer>;
    public readonly width: number;
    public readonly height: number;

    public constructor(data: Uint8ClampedArray, width: number, height: number) {
        if (!(data instanceof Uint8ClampedArray)) {
            throw new TypeError('ImageData requires a Uint8ClampedArray');
        }
        if (!(data.buffer instanceof ArrayBuffer)) {
            throw new TypeError('ImageData does not accept SharedArrayBuffer-backed views');
        }
        if (data.byteLength !== width * height * 4) {
            throw new RangeError('ImageData byte length does not match dimensions');
        }
        this.data = data as Uint8ClampedArray<ArrayBuffer>;
        this.width = width;
        this.height = height;
    }
}

function createFakeDjvuWorker(renderedBytes: Uint8Array, width: number, height: number): IDjvuWorker {
    const worker = {
        getDocInfo: vi.fn(async () => ({
            pageCount: 1,
            docType: 'single-page' as const,
            files: [],
        })),
        getPageInfo: vi.fn(async () => ({
            width,
            height,
            dpi: 300,
            rotation: 0,
            version: 24,
        })),
        renderPage: vi.fn(async () => ({
            width,
            height,
            present: true,
            format: 'rgba' as const,
            bytes: renderedBytes,
        })),
    } as unknown as IDjvuWorker;
    setDjvuWorkerPageSizes(worker, [{width, height, dpi: 300}]);
    return worker;
}

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('decodeDjvuPageImageData', () => {
    it('wraps an owned ArrayBuffer RGBA plane in a zero-copy ImageData view', async () => {
        vi.stubGlobal('ImageData', StrictImageData);
        const pixels = Uint8Array.of(10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255);
        const worker = createFakeDjvuWorker(pixels, 2, 2);

        const imageData = await decodeDjvuPageImageData(worker, 1);

        expect(imageData.width).toBe(2);
        expect(imageData.height).toBe(2);
        expect(imageData.data.buffer).toBe(pixels.buffer);
        expect(imageData.data.byteOffset).toBe(0);
        expect(imageData.data.byteLength).toBe(pixels.byteLength);
        expect([...imageData.data]).toEqual([...pixels]);
    });

    it('preserves byteOffset and byteLength for ArrayBuffer subarrays without copying', async () => {
        vi.stubGlobal('ImageData', StrictImageData);
        const backing = Uint8Array.of(1, 2, 3, 4, 11, 22, 33, 255, 44, 55, 66, 255, 9, 9, 9, 9);
        const slice = backing.subarray(4, 12);
        const worker = createFakeDjvuWorker(slice, 2, 1);

        const imageData = await decodeDjvuPageImageData(worker, 1);

        expect(imageData.width).toBe(2);
        expect(imageData.height).toBe(1);
        expect(imageData.data.buffer).toBe(backing.buffer);
        expect(imageData.data.byteOffset).toBe(4);
        expect(imageData.data.byteLength).toBe(8);
        expect([...imageData.data]).toEqual([11, 22, 33, 255, 44, 55, 66, 255]);
    });

    it('copies SharedArrayBuffer-backed RGBA planes and subarrays into an owned ArrayBuffer', async () => {
        vi.stubGlobal('ImageData', StrictImageData);
        const shared = new SharedArrayBuffer(16);
        const sharedView = new Uint8Array(shared);
        sharedView.set([99, 98, 97, 96, 12, 34, 56, 255, 78, 90, 123, 255, 1, 2, 3, 4]);
        const sharedSubarray = sharedView.subarray(4, 12);
        const worker = createFakeDjvuWorker(sharedSubarray, 2, 1);

        const imageData = await decodeDjvuPageImageData(worker, 1);

        expect(imageData.width).toBe(2);
        expect(imageData.height).toBe(1);
        expect(imageData.data.buffer).toBeInstanceOf(ArrayBuffer);
        expect(imageData.data.buffer).not.toBe(shared);
        expect([...imageData.data]).toEqual([12, 34, 56, 255, 78, 90, 123, 255]);
    });
});
