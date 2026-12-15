import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    createPdfPageRasterSnapshotCache,
    PDF_PAGE_RASTER_SNAPSHOT_MAX_LONG_EDGE_PX,
    PDF_PAGE_RASTER_SNAPSHOT_MAX_SOURCE_PIXELS,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfPageRasterSnapshotCache';
import { cast } from '@tests/helpers/cast';

interface IFakeBitmap {
    readonly width: number;
    readonly height: number;
    readonly close: ReturnType<typeof vi.fn>;
}

function stubOffscreenCanvas() {
    const bitmaps: IFakeBitmap[] = [];
    const drawImageCalls: Array<{ width: number; height: number }> = [];
    vi.stubGlobal(
        'OffscreenCanvas',
        class {
            readonly width: number;
            readonly height: number;

            constructor(width: number, height: number) {
                this.width = width;
                this.height = height;
            }

            getContext() {
                return {
                    drawImage: (_source: unknown, _dx: number, _dy: number, dw: number, dh: number) => {
                        drawImageCalls.push({ width: dw, height: dh });
                    },
                };
            }

            transferToImageBitmap() {
                const bitmap: IFakeBitmap = {
                    width: this.width,
                    height: this.height,
                    close: vi.fn(),
                };
                bitmaps.push(bitmap);
                return bitmap;
            }
        },
    );
    return { bitmaps, drawImageCalls };
}

function fakeCanvas(width: number, height: number) {
    return cast<HTMLCanvasElement>({ width, height });
}

describe('createPdfPageRasterSnapshotCache', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('downscales snapshots to at most the configured max long edge and never upscales', () => {
        const { drawImageCalls } = stubOffscreenCanvas();
        const cache = createPdfPageRasterSnapshotCache(8 * 1024 * 1024);

        expect(cache.captureFromCanvas('large', fakeCanvas(3200, 4000), 1600, 2000, 2)).toBe(true);
        const large = cache.get('large');
        expect(large).not.toBeNull();
        expect(large?.height).toBe(PDF_PAGE_RASTER_SNAPSHOT_MAX_LONG_EDGE_PX);
        expect(large?.width).toBe(Math.round(1600 * (PDF_PAGE_RASTER_SNAPSHOT_MAX_LONG_EDGE_PX / 2000)));
        expect(drawImageCalls[0]).toEqual({ width: large!.width, height: large!.height });

        // Source canvas smaller than CSS size: never upscales beyond source pixels.
        expect(cache.captureFromCanvas('small', fakeCanvas(300, 400), 600, 800, 1)).toBe(true);
        const small = cache.get('small');
        expect(small?.width).toBe(300);
        expect(small?.height).toBe(400);

        cache.clear();
    });

    it('evicts least-recently-used snapshots when byte budget is exceeded and closes their ImageBitmaps', () => {
        const { bitmaps } = stubOffscreenCanvas();
        // Each 100x100 RGBA snapshot is 40,000 bytes (<= 25% of 160,000 budget); 5 entries exceed 160,000.
        const cache = createPdfPageRasterSnapshotCache(160_000);

        expect(cache.captureFromCanvas('p1', fakeCanvas(200, 200), 100, 100, 1)).toBe(true);
        expect(cache.captureFromCanvas('p2', fakeCanvas(200, 200), 100, 100, 1)).toBe(true);
        expect(cache.captureFromCanvas('p3', fakeCanvas(200, 200), 100, 100, 1)).toBe(true);
        expect(cache.captureFromCanvas('p4', fakeCanvas(200, 200), 100, 100, 1)).toBe(true);
        expect(cache.entryCount).toBe(4);
        expect(cache.byteSize).toBe(160_000);

        // Refresh p1 so p2 becomes LRU.
        expect(cache.get('p1')).not.toBeNull();

        expect(cache.captureFromCanvas('p5', fakeCanvas(200, 200), 100, 100, 1)).toBe(true);
        expect(cache.entryCount).toBe(4);
        expect(cache.byteSize).toBe(160_000);
        expect(cache.get('p2')).toBeNull();
        expect(cache.get('p1')).not.toBeNull();
        expect(cache.get('p5')).not.toBeNull();
        expect(bitmaps[0]!.close).not.toHaveBeenCalled();
        expect(bitmaps[1]!.close).toHaveBeenCalledOnce();
        expect(bitmaps[4]!.close).not.toHaveBeenCalled();

        cache.clear();
        expect(cache.entryCount).toBe(0);
        expect(cache.byteSize).toBe(0);
        expect(bitmaps[0]!.close).toHaveBeenCalledOnce();
        expect(bitmaps[4]!.close).toHaveBeenCalledOnce();
    });

    it('skips oversized source canvases and entries exceeding 25% of the budget before allocating OffscreenCanvas', () => {
        const { drawImageCalls } = stubOffscreenCanvas();
        const cache = createPdfPageRasterSnapshotCache(16 * 1024 * 1024);

        // 67 MP backing canvas exceeds PDF_PAGE_RASTER_SNAPSHOT_MAX_SOURCE_PIXELS.
        expect(8192 * 8192).toBeGreaterThan(PDF_PAGE_RASTER_SNAPSHOT_MAX_SOURCE_PIXELS);
        expect(cache.captureFromCanvas('cad-67mp', fakeCanvas(8192, 8192), 4096, 4096, 2)).toBe(false);
        expect(cache.entryCount).toBe(0);
        expect(drawImageCalls).toHaveLength(0);

        // Entry larger than 25% of budget (40,000 bytes > 25% of 100,000) is skipped before OffscreenCanvas allocation.
        const smallBudgetCache = createPdfPageRasterSnapshotCache(100_000);
        expect(smallBudgetCache.captureFromCanvas('too-big-fraction', fakeCanvas(200, 200), 100, 100, 1)).toBe(false);
        expect(smallBudgetCache.entryCount).toBe(0);
        expect(drawImageCalls).toHaveLength(0);
    });

    it('returns false without throwing when OffscreenCanvas is unavailable or source canvas is empty', () => {
        vi.stubGlobal('OffscreenCanvas', undefined);
        const cache = createPdfPageRasterSnapshotCache();
        expect(cache.captureFromCanvas('p1', fakeCanvas(200, 200), 100, 100, 1)).toBe(false);
        expect(cache.entryCount).toBe(0);

        stubOffscreenCanvas();
        expect(cache.captureFromCanvas('zero', fakeCanvas(0, 0), 100, 100, 1)).toBe(false);
        expect(cache.entryCount).toBe(0);
    });
});
