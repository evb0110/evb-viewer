import {describe, expect, it, vi} from 'vitest';
import {
    createPdfRasterSinkController,
    type IOpfsDirectoryHandleLike,
    type IOpfsFileHandleLike,
    type IOpfsSyncAccessHandle,
} from '@app/platform/pdf-raster/sink.worker';
import {createBrowserPdfBoxRaster, streamBrowserPdfRasterTiles} from '@app/platform/browser-api/browserPdfRaster';
import type {TPdfRasterSinkToRendererMessage} from '@contracts/pdfRasterJob';
import {createPpmRaster, writePpmTile} from '@ocr-core/ppmRaster';
import {cast} from '@tests/helpers/cast';

interface IMockOpfsState {
    files: Map<string, Uint8Array>;
    openHandles: Set<string>;
    removed: string[];
    shortWriteOnCall?: number;
    failRemoveEntry?: Error | undefined;
}

function createMockOpfsRoot(state: IMockOpfsState): IOpfsDirectoryHandleLike {
    let writeCallCount = 0;
    const makeDir = (prefix: string): IOpfsDirectoryHandleLike => ({
        async getDirectoryHandle(name) {
            return makeDir(`${prefix}${name}/`);
        },
        async getFileHandle(name) {
            const key = `${prefix}${name}`;
            if (!state.files.has(key)) {
                state.files.set(key, new Uint8Array(0));
            }
            const fileHandle: IOpfsFileHandleLike = {
                async createSyncAccessHandle(): Promise<IOpfsSyncAccessHandle> {
                    if (state.openHandles.has(key)) {
                        throw new Error(`NoModificationAllowedError: handle already open for ${key}`);
                    }
                    state.openHandles.add(key);
                    let closed = false;
                    return {
                        truncate(newSize: number) {
                            if (closed) {
                                throw new Error('Handle closed');
                            }
                            const cur = state.files.get(key) ?? new Uint8Array(0);
                            const next = new Uint8Array(newSize);
                            next.set(cur.subarray(0, Math.min(cur.byteLength, newSize)));
                            state.files.set(key, next);
                        },
                        write(buffer, options) {
                            if (closed) {
                                throw new Error('Handle closed');
                            }
                            writeCallCount += 1;
                            const src = ArrayBuffer.isView(buffer)
                                ? new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength)
                                : new Uint8Array(buffer);
                            if (state.shortWriteOnCall === writeCallCount) {
                                return Math.max(0, src.byteLength - 1);
                            }
                            const at = options?.at ?? 0;
                            const cur = state.files.get(key) ?? new Uint8Array(0);
                            const needed = Math.max(cur.byteLength, at + src.byteLength);
                            const next = needed > cur.byteLength ? new Uint8Array(needed) : cur;
                            if (next !== cur) {
                                next.set(cur);
                            }
                            next.set(src, at);
                            state.files.set(key, next);
                            return src.byteLength;
                        },
                        flush() {
                            if (closed) {
                                throw new Error('Handle closed');
                            }
                        },
                        close() {
                            closed = true;
                            state.openHandles.delete(key);
                        },
                        getSize() {
                            if (closed) {
                                throw new Error('Handle closed');
                            }
                            return (state.files.get(key) ?? new Uint8Array(0)).byteLength;
                        },
                    };
                },
                async getFile() {
                    const bytes = state.files.get(key) ?? new Uint8Array(0);
                    return new File([new Uint8Array(bytes)], name, {type: 'application/octet-stream'});
                },
            };
            return fileHandle;
        },
        async removeEntry(name, options) {
            if (state.failRemoveEntry) {
                throw state.failRemoveEntry;
            }
            const target = `${prefix}${name}`;
            state.removed.push(target);
            if (options?.recursive) {
                for (const key of Array.from(state.files.keys())) {
                    if (key === target || key.startsWith(`${target}/`)) {
                        state.files.delete(key);
                    }
                }
            } else {
                state.files.delete(target);
            }
        },
    });
    return makeDir('');
}

describe('pdf-raster OPFS sink controller', () => {
    it('streams row-major tiles into an exclusive OPFS file matching full-buffer P6 and P5 bytes identically', async () => {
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
            const state: IMockOpfsState = {files: new Map(), openHandles: new Set(), removed: []};
            const replies: TPdfRasterSinkToRendererMessage[] = [];
            const controller = createPdfRasterSinkController(
                (msg) => replies.push(msg),
                async () => createMockOpfsRoot(state),
            );

            await controller.handleMessage({type: 'begin', job: 'job-1', seq: 1, width, height, channels, tileCapPx});
            expect(replies.at(-1)?.type).toBe('ready');
            expect(state.openHandles.size).toBe(1);

            let tileIndex = 0;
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
                    });
                    const ack = replies.at(-1);
                    expect(ack?.type).toBe('ack');
                    if (ack?.type === 'ack') {
                        expect(ack.tileIndex).toBe(tileIndex);
                    }
                    tileIndex += 1;
                }
            }

            await controller.handleMessage({type: 'finish', job: 'job-1', seq: 1});
            const completed = replies.at(-1);
            expect(completed?.type).toBe('completed');
            expect(state.openHandles.size).toBe(0);
            if (completed?.type === 'completed') {
                const actualBytes = new Uint8Array(await completed.file.arrayBuffer());
                const expected = createPpmRaster(width, height, channels);
                writePpmTile(expected, width, fullRgba, 0, 0, width, height);
                expect(actualBytes).toEqual(expected.image);
            }

            await controller.handleMessage({type: 'release', job: 'job-1', seq: 1});
            expect(replies.at(-1)?.type).toBe('released');
            expect(state.files.size).toBe(0);
            expect(state.openHandles.size).toBe(0);
        }
    });

    it('rejects out-of-order tiles, incomplete coverage on finish, and fatal short writes while cleaning up OPFS', async () => {
        const state: IMockOpfsState = {files: new Map(), openHandles: new Set(), removed: []};
        const replies: TPdfRasterSinkToRendererMessage[] = [];
        const controller = createPdfRasterSinkController(
            (msg) => replies.push(msg),
            async () => createMockOpfsRoot(state),
        );

        await controller.handleMessage({type: 'begin', job: 'job-2', seq: 1, width: 100, height: 100, channels: 3, tileCapPx: 64});
        await controller.handleMessage({type: 'finish', job: 'job-2', seq: 1});
        expect(replies.at(-1)).toMatchObject({type: 'error', code: 'VERIFICATION_FAILED'});
        expect(state.openHandles.size).toBe(0);
        expect(state.files.size).toBe(0);

        // Short write during row write is fatal and removes the spool.
        const shortState: IMockOpfsState = {files: new Map(), openHandles: new Set(), removed: [], shortWriteOnCall: 2};
        const shortReplies: TPdfRasterSinkToRendererMessage[] = [];
        const shortController = createPdfRasterSinkController(
            (msg) => shortReplies.push(msg),
            async () => createMockOpfsRoot(shortState),
        );
        await shortController.handleMessage({type: 'begin', job: 'job-3', seq: 1, width: 16, height: 16, channels: 3, tileCapPx: 64});
        await shortController.handleMessage({
            type: 'tile',
            job: 'job-3',
            seq: 1,
            tileIndex: 0,
            left: 0,
            top: 0,
            tileWidth: 16,
            tileHeight: 16,
            rgbaBuffer: new ArrayBuffer(16 * 16 * 4),
        });
        expect(shortReplies.at(-1)).toMatchObject({type: 'error', code: 'SHORT_WRITE'});
        expect(shortState.openHandles.size).toBe(0);
        expect(shortState.files.size).toBe(0);
    });

    it('propagates removeEntry failures on ordinary release without clearing activeSpool or replying released (S9)', async () => {
        const state: IMockOpfsState = {files: new Map(), openHandles: new Set(), removed: []};
        const replies: TPdfRasterSinkToRendererMessage[] = [];
        const controller = createPdfRasterSinkController(
            (msg) => replies.push(msg),
            async () => createMockOpfsRoot(state),
        );

        await controller.handleMessage({type: 'begin', job: 'job-s9', seq: 1, width: 8, height: 8, channels: 3, tileCapPx: 64});
        await controller.handleMessage({
            type: 'tile',
            job: 'job-s9',
            seq: 1,
            tileIndex: 0,
            left: 0,
            top: 0,
            tileWidth: 8,
            tileHeight: 8,
            rgbaBuffer: new ArrayBuffer(8 * 8 * 4),
        });
        await controller.handleMessage({type: 'finish', job: 'job-s9', seq: 1});
        expect(replies.at(-1)?.type).toBe('completed');
        expect(state.files.size).toBe(1);

        // Simulate OPFS removeEntry failure during ordinary page release.
        state.failRemoveEntry = new Error('OPFS removeEntry EBUSY');
        await controller.handleMessage({type: 'release', job: 'job-s9', seq: 1});
        expect(replies.at(-1)).toMatchObject({
            type: 'error',
            job: 'job-s9',
            seq: 1,
            stage: 'release',
            code: 'SINK_FAILED',
        });
        expect(replies.some((msg) => msg.type === 'released')).toBe(false);
        expect(controller.getActiveSpoolState()).toMatchObject({job: 'job-s9', seq: 1, state: 'awaiting-release'});
        expect(state.files.size).toBe(1);

        // Starting another page while the failed spool is still active is refused.
        await controller.handleMessage({type: 'begin', job: 'job-s9', seq: 2, width: 8, height: 8, channels: 3, tileCapPx: 64});
        expect(replies.at(-1)).toMatchObject({type: 'error', code: 'INVALID_STATE'});

        // Once removeEntry succeeds on retry, activeSpool clears and released is emitted.
        state.failRemoveEntry = undefined;
        await controller.handleMessage({type: 'release', job: 'job-s9', seq: 1});
        expect(replies.at(-1)).toMatchObject({type: 'released', job: 'job-s9', seq: 1});
        expect(controller.getActiveSpoolState()).toBeNull();
        expect(state.files.size).toBe(0);
    });
});

describe('browserPdfRaster shared streaming paint loop and canonical rotation override', () => {
    it('passes explicit canonical rotation to page.getViewport when supplied', () => {
        const getViewport = vi.fn(({scale, rotation}: {scale: number; rotation?: number}) => ({
            viewBox: [0, 0, 200, 100],
            userUnit: 2,
            scale,
            rotation: rotation ?? 0,
            offsetX: 0,
            offsetY: 0,
            width: rotation === 90 || rotation === 270 ? 200 * scale : 400 * scale,
            height: rotation === 90 || rotation === 270 ? 400 * scale : 200 * scale,
            rawDims: {},
            transform: [1, 0, 0, 1, 0, 0],
            convertToViewportPoint: (x: number, y: number) => [x * scale * 2, y * scale * 2],
            convertToPdfPoint: (x: number, y: number) => [x, y],
            clone: () => ({}) as never,
        }));
        const page = cast<Parameters<typeof createBrowserPdfBoxRaster>[0]>({getViewport});
        const boxRaster = createBrowserPdfBoxRaster(
            page,
            {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100, rotation: 90, userUnit: 2},
            72,
        );
        expect(getViewport).toHaveBeenCalledWith({scale: 1, rotation: 90});
        expect(boxRaster.width).toBe(200);
        expect(boxRaster.height).toBe(400);
    });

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
        vi.stubGlobal('document', {createElement: () => fakeCanvas});
        try {
            const page = cast<Parameters<typeof streamBrowserPdfRasterTiles>[0]>({
                render: (params: {transform?: number[]; intent?: string}) => {
                    transforms.push(params.transform ?? []);
                    intents.push(params.intent);
                    return {promise: Promise.resolve(), cancel: vi.fn()};
                },
            });
            const viewport = cast<Parameters<typeof streamBrowserPdfRasterTiles>[1]>({width: 200, height: 150});
            const seenTiles: Array<{tileIndex: number; left: number; top: number; tileWidth: number; tileHeight: number}> = [];
            const result = await streamBrowserPdfRasterTiles(page, viewport, new AbortController().signal, {
                annotationMode: 0,
                intent: 'print',
                maxPixels: 100_000,
                maxDimensionPx: 1000,
                tileSizePx: 64,
                region: {x: 10, y: 20, width: 100, height: 80},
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

            expect(result).toEqual({width: 100, height: 80, tileCount: 4});
            expect(maxConcurrentOnTile).toBe(1);
            expect(seenTiles).toEqual([
                {tileIndex: 0, left: 0, top: 0, tileWidth: 64, tileHeight: 64},
                {tileIndex: 1, left: 64, top: 0, tileWidth: 36, tileHeight: 64},
                {tileIndex: 2, left: 0, top: 64, tileWidth: 64, tileHeight: 16},
                {tileIndex: 3, left: 64, top: 64, tileWidth: 36, tileHeight: 16},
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
});
