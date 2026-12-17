import { describe, expect, it, vi } from 'vitest';
import { createPdfRasterSinkController } from '@app/platform/pdf-raster/sink.worker';
import { streamBrowserPdfRasterTiles } from '@app/platform/browser-api/browserPdfRaster';
import type { TPdfRasterSinkToRendererMessage } from '@contracts/pdfRasterJob';
import { computePnmByteLength, createPpmRaster, writePpmTile } from '@ocr-core/ppmRaster';
import { cast } from '@tests/helpers/cast';
import { renderPdfPageTiles } from '@app/modules/pdf-viewer/engine/pdf-document-source/renderPdfPageTiles';
import type { TPdfPageRenderOptions } from '@app/types/pdfDocument';

describe('pdf-raster bounded tile packer worker controller', () => {
    it('packs row-major tiles into one reused bounded buffer matching full-buffer P6 and P5 bytes identically', async () => {
        const width = 130;
        const height = 97;
        const tileCapPx = 64;
        const fullRgba = new Uint8ClampedArray(width * height * 4);
        for (let y = 0; y < height; y += 1) {
            for (let x = 0; x < width; x += 1) {
                const idx = (y * width + x) * 4;
                fullRgba[idx] = (x * 5 + y * 3) & 0xff;
                fullRgba[idx + 1] = (x * 7 + y * 11) & 0xff;
                fullRgba[idx + 2] = (x * 13 + y * 17) & 0xff;
                fullRgba[idx + 3] = 255;
            }
        }

        for (const channels of [3, 1] as const) {
            const replies: TPdfRasterSinkToRendererMessage[] = [];
            const transfers: Array<Transferable[] | undefined> = [];
            const controller = createPdfRasterSinkController((msg, transfer) => {
                replies.push(msg);
                transfers.push(transfer);
            });

            await controller.handleMessage({ type: 'begin', job: 'job-1', seq: 1, width, height, channels, tileCapPx });
            expect(replies.at(-1)?.type).toBe('ready');

            const layout = computePnmByteLength(width, height, channels);
            const assembled = new Uint8Array(layout.totalBytes);
            assembled.set(layout.header, 0);

            let tileIndex = 0;
            let firstPackedBuffer: ArrayBuffer | null = null;
            let reusableBuffer: ArrayBuffer | undefined;
            for (let top = 0; top < height; top += tileCapPx) {
                for (let left = 0; left < width; left += tileCapPx) {
                    const tileWidth = Math.min(tileCapPx, width - left);
                    const tileHeight = Math.min(tileCapPx, height - top);
                    const tileRgba = new Uint8ClampedArray(tileWidth * tileHeight * 4);
                    for (let row = 0; row < tileHeight; row += 1) {
                        const srcOffset = ((top + row) * width + left) * 4;
                        tileRgba.set(fullRgba.subarray(srcOffset, srcOffset + tileWidth * 4), row * tileWidth * 4);
                    }
                    await controller.handleMessage({
                        type: 'tile',
                        job: 'job-1',
                        seq: 1,
                        tileIndex,
                        left,
                        top,
                        tileWidth,
                        tileHeight,
                        rgbaBuffer: tileRgba.buffer,
                        ...(reusableBuffer === undefined ? {} : { returnBuffer: reusableBuffer }),
                    });
                    const packed = replies.at(-1);
                    expect(packed?.type).toBe('packedTile');
                    if (packed?.type === 'packedTile') {
                        expect(packed.tileIndex).toBe(tileIndex);
                        expect(packed.packedByteLength).toBe(tileWidth * tileHeight * channels);
                        expect(transfers.at(-1)).toEqual([packed.packedBuffer]);
                        firstPackedBuffer ??= packed.packedBuffer;
                        // Reused single bounded buffer across every tile on the page.
                        expect(packed.packedBuffer).toBe(firstPackedBuffer);
                        expect(packed.packedBuffer.byteLength).toBeLessThanOrEqual(tileCapPx * tileCapPx * channels);

                        const packedView = new Uint8Array(packed.packedBuffer, 0, packed.packedByteLength);
                        const rowBytes = tileWidth * channels;
                        for (let row = 0; row < tileHeight; row += 1) {
                            const fileOffset = layout.headerBytes + ((top + row) * width + left) * channels;
                            assembled.set(packedView.subarray(row * rowBytes, (row + 1) * rowBytes), fileOffset);
                        }
                        reusableBuffer = packed.packedBuffer;
                    }
                    tileIndex += 1;
                }
            }

            await controller.handleMessage({ type: 'finish', job: 'job-1', seq: 1 });
            const completed = replies.at(-1);
            expect(completed).toEqual({ type: 'completed', job: 'job-1', seq: 1, bytes: layout.totalBytes });
            expect(controller.getActiveStreamState()).toBeNull();

            const expected = createPpmRaster(width, height, channels);
            writePpmTile(expected, width, fullRgba, 0, 0, width, height);
            expect(assembled).toEqual(expected.image);
        }
    });

    it('rejects out-of-order tiles, geometry mismatches, and incomplete coverage while clearing active state', async () => {
        const replies: TPdfRasterSinkToRendererMessage[] = [];
        const controller = createPdfRasterSinkController((msg) => replies.push(msg));

        await controller.handleMessage({ type: 'begin', job: 'job-2', seq: 1, width: 100, height: 100, channels: 3, tileCapPx: 64 });
        await controller.handleMessage({ type: 'finish', job: 'job-2', seq: 1 });
        expect(replies.at(-1)).toMatchObject({ type: 'error', code: 'VERIFICATION_FAILED' });
        expect(controller.getActiveStreamState()).toBeNull();

        // Out-of-order tile index is rejected and clears active stream.
        await controller.handleMessage({ type: 'begin', job: 'job-3', seq: 1, width: 100, height: 100, channels: 3, tileCapPx: 64 });
        await controller.handleMessage({
            type: 'tile',
            job: 'job-3',
            seq: 1,
            tileIndex: 1,
            left: 64,
            top: 0,
            tileWidth: 36,
            tileHeight: 64,
            rgbaBuffer: new ArrayBuffer(36 * 64 * 4),
        });
        expect(replies.at(-1)).toMatchObject({ type: 'error', code: 'INVALID_MESSAGE' });
        expect(controller.getActiveStreamState()).toBeNull();

        // Starting another page while a stream is active is refused until released/aborted.
        await controller.handleMessage({ type: 'begin', job: 'job-4', seq: 1, width: 16, height: 16, channels: 3, tileCapPx: 64 });
        await controller.handleMessage({ type: 'begin', job: 'job-4', seq: 2, width: 16, height: 16, channels: 3, tileCapPx: 64 });
        expect(replies.at(-1)).toMatchObject({ type: 'error', code: 'INVALID_STATE' });
        await controller.handleMessage({ type: 'release', job: 'job-4', seq: 1 });
        expect(replies.at(-1)).toEqual({ type: 'released', job: 'job-4', seq: 1 });
        expect(controller.getActiveStreamState()).toBeNull();
    });
});

describe('browserPdfRaster shared streaming paint loop', () => {
    it('streams tiles strictly sequentially with exact integer region + tile offsets and intent forwarding', async () => {
        const transforms: number[][] = [];
        const intents: Array<string | undefined> = [];
        let activeOnTile = 0;
        let maxConcurrentOnTile = 0;
        const fakeCtx = {} as CanvasRenderingContext2D;
        const fakeCanvas = {
            width: 0,
            height: 0,
            getContext: () => fakeCtx,
        } as unknown as HTMLCanvasElement;
        vi.stubGlobal('document', { createElement: () => fakeCanvas });
        try {
            const page = cast<Parameters<typeof streamBrowserPdfRasterTiles>[0]>({
                render: (params: { transform?: number[]; intent?: string }) => {
                    transforms.push(params.transform ?? []);
                    intents.push(params.intent);
                    return { promise: Promise.resolve(), cancel: vi.fn() };
                },
            });
            const viewport = cast<Parameters<typeof streamBrowserPdfRasterTiles>[1]>({ width: 200, height: 150 });
            const seenTiles: Array<{ tileIndex: number; left: number; top: number; tileWidth: number; tileHeight: number }> = [];
            const result = await streamBrowserPdfRasterTiles(page, viewport, new AbortController().signal, {
                annotations: 'exclude',
                intent: 'print',
                maxPixels: 100_000,
                maxDimensionPx: 1000,
                tileSizePx: 64,
                region: { x: 10, y: 20, width: 100, height: 80 },
                tooLarge: (w, h) => new Error(`too large ${w}x${h}`),
                onTile: async (tile) => {
                    activeOnTile += 1;
                    maxConcurrentOnTile = Math.max(maxConcurrentOnTile, activeOnTile);
                    seenTiles.push({
                        tileIndex: tile.tileIndex,
                        left: tile.left,
                        top: tile.top,
                        tileWidth: tile.tileWidth,
                        tileHeight: tile.tileHeight,
                    });
                    await Promise.resolve();
                    activeOnTile -= 1;
                },
            });

            expect(result).toEqual({ width: 100, height: 80, tileCount: 4 });
            expect(maxConcurrentOnTile).toBe(1);
            expect(seenTiles).toEqual([
                { tileIndex: 0, left: 0, top: 0, tileWidth: 64, tileHeight: 64 },
                { tileIndex: 1, left: 64, top: 0, tileWidth: 36, tileHeight: 64 },
                { tileIndex: 2, left: 0, top: 64, tileWidth: 64, tileHeight: 16 },
                { tileIndex: 3, left: 64, top: 64, tileWidth: 36, tileHeight: 16 },
            ]);
            expect(transforms).toEqual([
                [1, 0, 0, 1, -10, -20],
                [1, 0, 0, 1, -74, -20],
                [1, 0, 0, 1, -10, -84],
                [1, 0, 0, 1, -74, -84],
            ]);
            expect(intents).toEqual(['print', 'print', 'print', 'print']);
            expect(fakeCanvas.width).toBe(0);
            expect(fakeCanvas.height).toBe(0);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('streams the original worker RGBA buffers with backpressure and no canvas readback', async () => {
        const lifetime = new AbortController();
        const emitted: ArrayBuffer[] = [];
        const page = cast<Parameters<typeof streamBrowserPdfRasterTiles>[0]>({
            render: (options: TPdfPageRenderOptions) => {
                expect(options.canvas).toBeNull();
                return renderPdfPageTiles(
                    3,
                    options,
                    async (request) => {
                        const pixels = new Uint8Array(request.width * request.height * 4).fill(200);
                        emitted.push(pixels.buffer);
                        return { pixels };
                    },
                    lifetime.signal,
                );
            },
        });
        const viewport = cast<Parameters<typeof streamBrowserPdfRasterTiles>[1]>({
            width: 100,
            height: 80,
            transform: [1, 0, 0, -1, 0, 80],
        });
        const consumed: ArrayBuffer[] = [];
        const result = await streamBrowserPdfRasterTiles(page, viewport, lifetime.signal, {
            annotations: 'exclude',
            maxPixels: 100_000,
            maxDimensionPx: 1000,
            tileSizePx: 64,
            tooLarge: (w, h) => new Error(`too large ${w}x${h}`),
            onRgbaTile: async (tile, rgba) => {
                await Promise.resolve();
                expect(emitted).toHaveLength(tile.tileIndex + 1);
                expect(rgba.buffer).toBe(emitted[tile.tileIndex]);
                consumed.push(rgba.buffer);
            },
        });
        expect(result).toEqual({ width: 100, height: 80, tileCount: 4 });
        expect(consumed).toHaveLength(4);
    });
});
