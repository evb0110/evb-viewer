import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import * as v from 'valibot';
import { PDFDocument, PDFName, PDFString, degrees, rgb } from 'pdf-lib';
import {
    callWasmTool,
    compileWasmBinary,
    createPdfEngineWorkerController,
    fillCheckedWasmCryptoRandom,
    getCheckedWasmMemoryView,
    instantiateWasmTool,
    openDocument,
    renderPdfPageTile,
    type TPdfEngineWorkerToMainMessage,
} from 'evb-pdf-rs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
    IPdfNativeAnnotationAppearance,
    TPdfPagePaintAnnotations,
    TPdfPagePaintIntent,
    TPdfPageRenderOptions,
} from '@app/types/pdfDocument';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import { openPdfEngineDocument } from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfEngineDocument';
import { renderPdfPageTiles, type TPdfTileReader } from '@app/modules/pdf-viewer/engine/pdf-document-source/renderPdfPageTiles';
import { readEngineEvent } from '@contracts/engine';
import type { PdfOptions, Request as TEngineRequest } from '@contracts/engine.generated';
import {
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    type TPdfPageImageResult,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
import { PDF_RASTER_ANNOTATION_MODES, type TPdfRasterLayerPolicy } from '@contracts/pdfRasterJob';
import { PDF_VIEWER_DATA_SCHEMA } from '@contracts/pdfViewerData';
import { isAbortError } from '@contracts/isAbortError';
import { cast } from '@tests/helpers/cast';

interface IPutCall {
    readonly x: number;
    readonly y: number;
    readonly width: number;
    readonly height: number;
    readonly data: Uint8ClampedArray | null;
}

class StrictMockImageData {
    public readonly data: Uint8ClampedArray;
    public readonly width: number;
    public readonly height: number;

    public constructor(data: Uint8ClampedArray, width: number, height?: number) {
        if (!(data instanceof Uint8ClampedArray)) {
            throw new TypeError('ImageData requires a Uint8ClampedArray');
        }
        if (!(data.buffer instanceof ArrayBuffer)) {
            throw new TypeError('ImageData cannot use a SharedArrayBuffer');
        }
        const resolvedHeight = height ?? data.length / (width * 4);
        if (!Number.isInteger(width) || !Number.isInteger(resolvedHeight) || width < 1 || resolvedHeight < 1) {
            throw new RangeError('Invalid ImageData dimensions');
        }
        if (data.length !== width * resolvedHeight * 4) {
            throw new RangeError('ImageData buffer length does not match dimensions');
        }
        this.data = data;
        this.width = width;
        this.height = resolvedHeight;
    }
}

function createCanvasFixture(width: number, height: number, options: { retainPixels?: boolean } = {}) {
    const retainPixels = options.retainPixels ?? true;
    const puts: IPutCall[] = [];
    const backing = retainPixels && width > 0 && height > 0 ? new Uint8ClampedArray(width * height * 4) : null;
    const canvas = {
        width,
        height,
        getContext: vi.fn(),
    };
    const context = {
        canvas,
        putImageData: vi.fn((imageData: ImageData, x: number, y: number) => {
            puts.push({
                x,
                y,
                width: imageData.width,
                height: imageData.height,
                data: retainPixels ? new Uint8ClampedArray(imageData.data) : null,
            });
            if (backing) {
                for (let row = 0; row < imageData.height; row += 1) {
                    const dstRow = y + row;
                    if (dstRow < 0 || dstRow >= canvas.height) {
                        continue;
                    }
                    const srcStart = row * imageData.width * 4;
                    const dstStart = (dstRow * canvas.width + x) * 4;
                    backing.set(imageData.data.subarray(srcStart, srcStart + imageData.width * 4), dstStart);
                }
            }
        }),
    };
    canvas.getContext.mockReturnValue(context);
    return {
        canvas: cast<HTMLCanvasElement>(canvas),
        rawCanvas: canvas,
        context: cast<CanvasRenderingContext2D>(context),
        putImageData: context.putImageData,
        puts,
        backing,
    };
}

function makeSolidPixels(width: number, height: number, rgba: readonly [number, number, number, number]): Uint8Array {
    const pixels = new Uint8Array(width * height * 4);
    for (let offset = 0; offset < pixels.length; offset += 4) {
        pixels[offset] = rgba[0];
        pixels[offset + 1] = rgba[1];
        pixels[offset + 2] = rgba[2];
        pixels[offset + 3] = rgba[3];
    }
    return pixels;
}

function applyMatrix(matrix: readonly number[], x: number, y: number): [number, number] {
    return [matrix[0]! * x + matrix[2]! * y + matrix[4]!, matrix[1]! * x + matrix[3]! * y + matrix[5]!];
}

function decodeBase64Bytes(encoded: string): Uint8Array {
    const binary = atob(encoded);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
        bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
}

function assertValidTileRequest(request: TPdfPageTileRequest) {
    const parsed = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, request);
    expect(parsed.success, parsed.success ? undefined : JSON.stringify(parsed.issues)).toBe(true);
}

describe('renderPdfPageTiles', () => {
    beforeEach(() => {
        vi.stubGlobal('ImageData', StrictMockImageData);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    describe('affine transform composition and canvas output', () => {
        it('composes device transforms with rotated, scaled, and offset PDF viewports', async () => {
            // Real rotated + UserUnit + non-zero viewBox viewport, paired with a general affine device transform.
            const viewport = createPdfPageViewport({
                viewBox: [10, 20, 210, 120],
                userUnit: 2,
                scale: 1.5,
                rotation: 90,
            });
            const deviceTransform = [2, 0.5, -0.25, 1.5, -150, -450];
            const fixture = createCanvasFixture(4, 3);
            const requests: TPdfPageTileRequest[] = [];
            const read: TPdfTileReader = vi.fn(async (request) => {
                assertValidTileRequest(request);
                requests.push(request);
                return { pixels: makeSolidPixels(request.width, request.height, [12, 34, 56, 255]) };
            });

            const task = renderPdfPageTiles(
                3,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                    transform: deviceTransform,
                },
                read,
                new AbortController().signal,
            );
            // Caller mutations after scheduling must not corrupt the captured matrix.
            deviceTransform[0] = 999;

            await task.promise;

            expect(requests).toHaveLength(1);
            const request = requests[0]!;
            expect(request).toEqual({
                pageNumber: 3,
                width: 4,
                height: 3,
                matrix: [-0.75, 4.5, 6, 1.5, -262.5, -525],
                opaque: true,
                intent: 'display',
            });

            // Verify composed matrix equals deviceTransform * viewport.transform on real PDF points.
            const samplePdfPoint: [number, number] = [110, 45];
            const [vx, vy] = viewport.convertToViewportPoint(samplePdfPoint[0], samplePdfPoint[1]);
            const expected = applyMatrix([2, 0.5, -0.25, 1.5, -150, -450], vx, vy);
            const actual = applyMatrix(request.matrix, samplePdfPoint[0], samplePdfPoint[1]);
            expect(actual[0]).toBeCloseTo(expected[0], 10);
            expect(actual[1]).toBeCloseTo(expected[1], 10);

            // Caller provided canvasContext directly: do not re-query canvas.getContext('2d').
            expect(fixture.rawCanvas.getContext).not.toHaveBeenCalled();
            expect(fixture.puts).toHaveLength(1);
            expect(fixture.puts[0]).toMatchObject({ x: 0, y: 0, width: 4, height: 3 });
        });

        it('copies viewport.transform when transform is omitted, falls back to canvas.getContext, and overwrites prior canvas pixels', async () => {
            const viewport = createPdfPageViewport({ viewBox: [0, 0, 100, 200], scale: 1, rotation: 0 });
            const fixture = createCanvasFixture(2, 2);
            // Mirrors pdfPrint.ts browserPrintCanvasHoldsPixels red probe at the far corner.
            fixture.backing!.set([255, 0, 0, 255], (2 * 2 - 1) * 4);

            // Return pixels backed by a non-zero byteOffset slice inside a larger ArrayBuffer.
            const padded = new Uint8Array(2 * 2 * 4 + 16);
            padded.fill(99);
            const slice = padded.subarray(8, 8 + 2 * 2 * 4);
            slice.set(makeSolidPixels(2, 2, [255, 255, 255, 255]));
            slice.set([10, 20, 30, 255], 0);
            slice.set([240, 241, 242, 255], (2 * 2 - 1) * 4);

            const requests: TPdfPageTileRequest[] = [];
            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    viewport,
                },
                async (request) => {
                    assertValidTileRequest(request);
                    requests.push(request);
                    return { pixels: slice };
                },
                new AbortController().signal,
            );
            viewport.transform[4] = 999;

            await task.promise;

            expect(fixture.rawCanvas.getContext).toHaveBeenCalledWith('2d', { alpha: false });
            expect(requests).toHaveLength(1);
            expect(requests[0]!.opaque).toBe(true);
            expect(requests[0]!.matrix).toEqual([1, 0, 0, -1, 0, 200]);
            expect([...fixture.backing!.subarray(0, 4)]).toEqual([10, 20, 30, 255]);
            expect([...fixture.backing!.subarray((2 * 2 - 1) * 4)]).toEqual([240, 241, 242, 255]);
        });
    });

    describe('bounded and translated regions', () => {
        it('subdivides canvases exceeding PDF_PAGE_IMAGE_MAX_PIXELS into bounded translated strips', async () => {
            const width = 6_000;
            const height = 4_000;
            const viewport = createPdfPageViewport({ viewBox: [0, 0, 600, 400], scale: 10, rotation: 0 });
            const fixture = createCanvasFixture(width, height, { retainPixels: false });
            const reusableBuffer = new Uint8Array(PDF_PAGE_IMAGE_MAX_PIXELS * 4);
            const requests: TPdfPageTileRequest[] = [];
            const signals = new Set<AbortSignal>();

            const task = renderPdfPageTiles(
                2,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                    transform: [1, 0, 0, 1, -12, -34],
                },
                async (request, signal, multiRegion) => {
                    expect(multiRegion).toBe(true);
                    expect(signal.aborted).toBe(false);
                    signals.add(signal);
                    assertValidTileRequest(request);
                    requests.push(request);
                    return { pixels: reusableBuffer.subarray(0, request.width * request.height * 4) };
                },
                new AbortController().signal,
            );

            await task.promise;
            expect(signals.size).toBe(1);
            expect([...signals][0]!.aborted).toBe(true);

            const expectedRowHeight = Math.floor(PDF_PAGE_IMAGE_MAX_PIXELS / width);
            expect(expectedRowHeight).toBe(2_796);
            expect(requests).toHaveLength(2);
            expect(requests[0]).toMatchObject({
                width: 6_000,
                height: 2_796,
                matrix: [10, 0, 0, -10, -12, 3_966],
            });
            expect(requests[1]).toMatchObject({
                width: 6_000,
                height: 1_204,
                matrix: [10, 0, 0, -10, -12, 3_966 - 2_796],
            });
            expect(fixture.puts.map(({ x, y, width: w, height: h }) => ({ x, y, width: w, height: h }))).toEqual([
                { x: 0, y: 0, width: 6_000, height: 2_796 },
                { x: 0, y: 2_796, width: 6_000, height: 1_204 },
            ]);
        });

        it('caps each tile dimension at 32768 and translates both X and Y origins', async () => {
            const width = 40_000;
            const height = 600;
            const viewport = createPdfPageViewport({ viewBox: [0, 0, 400, 60], scale: 100, rotation: 0 });
            const fixture = createCanvasFixture(width, height, { retainPixels: false });
            const reusableBuffer = new Uint8Array(PDF_PAGE_IMAGE_MAX_PIXELS * 4);
            const requests: TPdfPageTileRequest[] = [];

            await renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                async (request) => {
                    assertValidTileRequest(request);
                    expect(request.width).toBeLessThanOrEqual(32_768);
                    expect(request.height).toBeLessThanOrEqual(32_768);
                    expect(request.width * request.height).toBeLessThanOrEqual(PDF_PAGE_IMAGE_MAX_PIXELS);
                    requests.push(request);
                    return { pixels: reusableBuffer.subarray(0, request.width * request.height * 4) };
                },
                new AbortController().signal,
            ).promise;

            expect(requests.map((r) => ({ width: r.width, height: r.height, tx: r.matrix[4], ty: r.matrix[5] }))).toEqual([
                { width: 32_768, height: 512, tx: 0, ty: 6_000 },
                { width: 7_232, height: 512, tx: -32_768, ty: 6_000 },
                { width: 32_768, height: 88, tx: 0, ty: 6_000 - 512 },
                { width: 7_232, height: 88, tx: -32_768, ty: 6_000 - 512 },
            ]);
            expect(fixture.puts.map(({ x, y, width: w, height: h }) => ({ x, y, width: w, height: h }))).toEqual([
                { x: 0, y: 0, width: 32_768, height: 512 },
                { x: 32_768, y: 0, width: 7_232, height: 512 },
                { x: 0, y: 512, width: 32_768, height: 88 },
                { x: 32_768, y: 512, width: 7_232, height: 88 },
            ]);
        });
    });

    describe('annotation selection and captured edits', () => {
        const viewport = createPdfPageViewport({ viewBox: [0, 0, 100, 100], scale: 1, rotation: 0 });

        it('maps annotations axis and snapshots hiddenAnnotationIds while omitting empty sets', async () => {
            const hidden = new Set(['10R', '25R']);
            const requests: TPdfPageTileRequest[] = [];
            const runWith = async (overrides: Partial<TPdfPageRenderOptions>) => {
                const fixture = createCanvasFixture(2, 2);
                const task = renderPdfPageTiles(
                    1,
                    {
                        canvas: fixture.canvas,
                        canvasContext: fixture.context,
                        viewport,
                        ...overrides,
                    },
                    async (request) => {
                        assertValidTileRequest(request);
                        requests.push(request);
                        return { pixels: makeSolidPixels(request.width, request.height, [255, 255, 255, 255]) };
                    },
                    new AbortController().signal,
                );
                // Mutate caller's set after task creation to verify snapshotting.
                hidden.add('99R');
                await task.promise;
            };

            await runWith({ annotations: 'include', hiddenAnnotationIds: hidden });
            await runWith({ annotations: 'include', hiddenAnnotationIds: new Set() });
            await runWith({ annotations: 'exclude' });

            expect(requests[0]!.intent).toBe('display');
            expect(requests[0]!.hiddenAnnotationIds).toEqual(['10R', '25R']);
            expect(requests[1]!.intent).toBe('display');
            expect('hiddenAnnotationIds' in requests[1]!).toBe(false);
            expect(requests[2]!.intent).toBe('none');
            expect('hiddenAnnotationIds' in requests[2]!).toBe(false);
        });

        it('captures single multi-chunk PDF edits, defaults appearanceDocument to 0, and isolates caller mutations', async () => {
            // Exceed 24 KiB chunk boundary with non-zero byteOffset and full 0..255 byte range.
            const backing = new Uint8Array(24 * 1024 + 21);
            for (let i = 0; i < backing.length; i += 1) {
                backing[i] = i & 0xff;
            }
            const appearancePdf = backing.subarray(7, 7 + 24 * 1024 + 5);
            const mutableEntries: Array<IPdfNativeAnnotationAppearance['annotations'][number]> = [
                { action: 'retain', id: '4R' },
                { action: 'delete', id: '5R' },
                { action: 'replace', id: '6R', appearanceIndex: 2 },
                { action: 'append', id: 'new-1', appearanceIndex: 0 },
            ];
            const fixture = createCanvasFixture(2, 2);
            const requests: TPdfPageTileRequest[] = [];

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                    nativeAnnotationAppearance: {
                        digest: 'digest-1',
                        pdf: appearancePdf,
                        annotations: mutableEntries,
                    },
                },
                async (request) => {
                    assertValidTileRequest(request);
                    requests.push(request);
                    return { pixels: makeSolidPixels(request.width, request.height, [255, 255, 255, 255]) };
                },
                new AbortController().signal,
            );
            mutableEntries.push({ action: 'delete', id: 'late-7R' });

            await task.promise;

            expect(requests).toHaveLength(1);
            const { edits } = requests[0]!;
            expect(edits).toBeDefined();
            expect(edits!.documents).toHaveLength(1);
            expect(decodeBase64Bytes(edits!.documents[0]!)).toEqual(appearancePdf);
            expect(edits!.entries).toEqual([
                { action: 'retain', id: '4R' },
                { action: 'delete', id: '5R' },
                { action: 'replace', id: '6R', appearanceIndex: 2, appearanceDocument: 0 },
                { action: 'append', id: 'new-1', appearanceIndex: 0, appearanceDocument: 0 },
            ]);
            // Strict schema: retain/delete entries must not carry appearanceDocument.
            expect('appearanceDocument' in edits!.entries[0]!).toBe(false);
            expect('appearanceDocument' in edits!.entries[1]!).toBe(false);
        });

        it('handles multi-PDF edit arrays, delete-only null pdf, empty annotation plans, and cached document encoding', async () => {
            const pdf0 = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37]);
            const pdf1 = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x32, 0x2e, 0x30]);
            const requests: TPdfPageTileRequest[] = [];
            const renderOne = async (appearance: TPdfPageRenderOptions['nativeAnnotationAppearance']) => {
                const fixture = createCanvasFixture(2, 2);
                await renderPdfPageTiles(
                    1,
                    {
                        canvas: fixture.canvas,
                        canvasContext: fixture.context,
                        viewport,
                        nativeAnnotationAppearance: appearance,
                    },
                    async (request) => {
                        assertValidTileRequest(request);
                        requests.push(request);
                        return { pixels: makeSolidPixels(request.width, request.height, [255, 255, 255, 255]) };
                    },
                    new AbortController().signal,
                ).promise;
            };

            await renderOne({
                digest: 'multi',
                pdf: [pdf0, pdf1],
                annotations: [
                    { action: 'replace', id: '1R', appearanceIndex: 0 },
                    { action: 'append', id: 'new-2', appearanceIndex: 3, appearanceDocument: 1 },
                ],
            });
            await renderOne({
                digest: 'delete-only',
                pdf: null,
                annotations: [{ action: 'delete', id: '2R' }],
            });
            await renderOne({
                digest: 'empty',
                pdf: pdf0,
                annotations: [],
            });
            await renderOne({
                digest: 'cached',
                pdf: pdf0,
                annotations: [{ action: 'replace', id: '3R', appearanceIndex: 1 }],
            });

            expect(requests[0]!.edits).toEqual({
                documents: [btoa('%PDF-1.7'), btoa('%PDF-2.0')],
                entries: [
                    { action: 'replace', id: '1R', appearanceIndex: 0, appearanceDocument: 0 },
                    { action: 'append', id: 'new-2', appearanceIndex: 3, appearanceDocument: 1 },
                ],
            });
            expect(requests[1]!.edits).toEqual({
                documents: [],
                entries: [{ action: 'delete', id: '2R' }],
            });
            expect('edits' in requests[2]!).toBe(false);
            expect(requests[3]!.edits!.documents).toEqual([btoa('%PDF-1.7')]);
        });
    });

    describe('layer and intent forwarding', () => {
        const viewport = createPdfPageViewport({ viewBox: [0, 0, 100, 100], scale: 1, rotation: 0 });

        it('forwards intent, layerIntent, layerPolicy, and box across print/display and annotation modes', async () => {
            const cases: Array<{
                options: Partial<TPdfPageRenderOptions>;
                expected: Partial<TPdfPageTileRequest>;
                omitted: Array<'layerPolicy' | 'layerIntent' | 'box'>;
            }> = [
                {
                    options: { annotations: 'exclude', intent: 'print', layerPolicy: 'intent-usage', box: 'media' },
                    expected: { intent: 'none', layerIntent: 'print', layerPolicy: 'intent-usage', box: 'media' },
                    omitted: [],
                },
                {
                    options: { annotations: 'exclude', intent: 'display', layerPolicy: 'pdf-default', box: 'view' },
                    expected: { intent: 'none', layerPolicy: 'pdf-default', box: 'view' },
                    omitted: ['layerIntent'],
                },
                {
                    options: { annotations: 'include', intent: 'print', layerPolicy: 'intent-usage' },
                    expected: { intent: 'print', layerPolicy: 'intent-usage' },
                    omitted: ['layerIntent', 'box'],
                },
                {
                    options: {},
                    expected: { intent: 'display' },
                    omitted: ['layerPolicy', 'layerIntent', 'box'],
                },
            ];

            for (const testCase of cases) {
                const fixture = createCanvasFixture(2, 2);
                const received: TPdfPageTileRequest[] = [];
                await renderPdfPageTiles(
                    1,
                    {
                        canvas: fixture.canvas,
                        canvasContext: fixture.context,
                        viewport,
                        ...testCase.options,
                    },
                    async (request) => {
                        assertValidTileRequest(request);
                        received.push(request);
                        return { pixels: makeSolidPixels(request.width, request.height, [255, 255, 255, 255]) };
                    },
                    new AbortController().signal,
                ).promise;

                expect(received).toHaveLength(1);
                expect(received[0]).toMatchObject(testCase.expected);
                for (const key of testCase.omitted) {
                    expect(key in received[0]!).toBe(false);
                }
            }
        });
    });

    describe('continuation pause/resume and cancellation', () => {
        const viewport = createPdfPageViewport({ viewBox: [0, 0, 600, 400], scale: 10, rotation: 0 });

        it('pauses before each tile via onContinue and resumes one tile at a time', async () => {
            const fixture = createCanvasFixture(6_000, 4_000, { retainPixels: false });
            const reusableBuffer = new Uint8Array(PDF_PAGE_IMAGE_MAX_PIXELS * 4);
            const events: string[] = [];
            const resumes: Array<() => void> = [];
            let firstPauseReady!: () => void;
            let secondPauseReady!: () => void;
            const firstPause = new Promise<void>((resolve) => {
                firstPauseReady = resolve;
            });
            const secondPause = new Promise<void>((resolve) => {
                secondPauseReady = resolve;
            });

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                async (request) => {
                    events.push(`read:${request.height}`);
                    return { pixels: reusableBuffer.subarray(0, request.width * request.height * 4) };
                },
                new AbortController().signal,
            );
            task.onContinue = (resume) => {
                events.push(`pause:${resumes.length + 1}`);
                resumes.push(resume);
                if (resumes.length === 1) {
                    firstPauseReady();
                } else if (resumes.length === 2) {
                    secondPauseReady();
                }
            };

            await firstPause;
            expect(events).toEqual(['pause:1']);
            expect(fixture.puts).toHaveLength(0);

            resumes[0]!();
            await secondPause;
            expect(events).toEqual(['pause:1', 'read:2796', 'pause:2']);
            expect(fixture.puts).toHaveLength(1);

            resumes[1]!();
            await task.promise;
            expect(events).toEqual(['pause:1', 'read:2796', 'pause:2', 'read:1204']);
            expect(fixture.puts).toHaveLength(2);
        });

        it('honors delete task.onContinue both when cleared and when reassigned on multi-tile renders', async () => {
            const fixture = createCanvasFixture(6_000, 4_000, { retainPixels: false });
            const reusableBuffer = new Uint8Array(PDF_PAGE_IMAGE_MAX_PIXELS * 4);
            const clearedContinue = vi.fn((resume: () => void) => {
                resume();
            });
            const clearedTask = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                async (request) => {
                    // Mirrors coordinatedPdfPageRender.ts disposeContinuation calling `delete task.onContinue`.
                    if (clearedContinue.mock.calls.length === 1) {
                        delete clearedTask.onContinue;
                        expect(clearedTask.onContinue).toBeUndefined();
                    }
                    return { pixels: reusableBuffer.subarray(0, request.width * request.height * 4) };
                },
                new AbortController().signal,
            );
            clearedTask.onContinue = clearedContinue;
            await clearedTask.promise;
            expect(clearedContinue).toHaveBeenCalledTimes(1);

            const oldContinue = vi.fn((resume: () => void) => {
                resume();
            });
            const replacementContinue = vi.fn((resume: () => void) => {
                resume();
            });
            const reassignedTask = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                async (request) => {
                    if (oldContinue.mock.calls.length === 1) {
                        delete reassignedTask.onContinue;
                        reassignedTask.onContinue = replacementContinue;
                    }
                    return { pixels: reusableBuffer.subarray(0, request.width * request.height * 4) };
                },
                new AbortController().signal,
            );
            reassignedTask.onContinue = oldContinue;

            await reassignedTask.promise;

            expect(oldContinue).toHaveBeenCalledTimes(1);
            expect(replacementContinue).toHaveBeenCalledTimes(1);
        });

        it('rejects before paint starts on user cancel or an already-aborted lifetime, including zeroed canvases', async () => {
            const normal = createCanvasFixture(4, 4);
            const read = vi.fn<TPdfTileReader>();
            const onContinue = vi.fn();
            const normalTask = renderPdfPageTiles(
                1,
                {
                    canvas: normal.canvas,
                    canvasContext: normal.context,
                    viewport,
                },
                read,
                new AbortController().signal,
            );
            normalTask.onContinue = onContinue;
            normalTask.cancel();

            const normalError = await normalTask.promise.catch((caught: unknown) => caught);
            expect(isAbortError(normalError)).toBe(true);

            const zeroed = createCanvasFixture(4, 4);
            const zeroedTask = renderPdfPageTiles(
                1,
                {
                    canvas: zeroed.canvas,
                    canvasContext: zeroed.context,
                    viewport,
                },
                read,
                new AbortController().signal,
            );
            zeroedTask.onContinue = onContinue;
            // Mirrors cleanupCanvas / discard zeroing the canvas immediately upon cancellation.
            zeroedTask.cancel();
            zeroed.rawCanvas.width = 0;
            zeroed.rawCanvas.height = 0;

            const zeroedError = await zeroedTask.promise.catch((caught: unknown) => caught);
            expect(isAbortError(zeroedError)).toBe(true);

            const lifetime = new AbortController();
            const closedError = new Error('Document already destroyed');
            lifetime.abort(closedError);
            const abortedTask = renderPdfPageTiles(
                1,
                {
                    canvas: normal.canvas,
                    canvasContext: normal.context,
                    viewport,
                },
                read,
                lifetime.signal,
            );
            abortedTask.onContinue = onContinue;
            await expect(abortedTask.promise).rejects.toBe(closedError);

            expect(onContinue).not.toHaveBeenCalled();
            expect(read).not.toHaveBeenCalled();
            expect(normal.putImageData).not.toHaveBeenCalled();
            expect(zeroed.putImageData).not.toHaveBeenCalled();
        });

        it('aborts immediately on user cancel while paused in onContinue without calling read', async () => {
            const fixture = createCanvasFixture(4, 4);
            const read = vi.fn<TPdfTileReader>();
            let pausedResume: (() => void) | undefined;
            let onPaused!: () => void;
            const paused = new Promise<void>((resolve) => {
                onPaused = resolve;
            });

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                read,
                new AbortController().signal,
            );
            task.onContinue = (resume) => {
                pausedResume = resume;
                onPaused();
            };

            await paused;
            task.cancel();

            const error = await task.promise.catch((caught: unknown) => caught);
            expect(isAbortError(error)).toBe(true);
            // Resuming after cancel must remain a no-op.
            pausedResume?.();
            await Promise.resolve();
            expect(read).not.toHaveBeenCalled();
            expect(fixture.putImageData).not.toHaveBeenCalled();
        });

        it('aborts immediately with the lifecycle reason when lifetime aborts while paused', async () => {
            const fixture = createCanvasFixture(4, 4);
            const read = vi.fn<TPdfTileReader>();
            const lifetime = new AbortController();
            const staleError = new Error('Document revision expired');
            let onPaused!: () => void;
            const paused = new Promise<void>((resolve) => {
                onPaused = resolve;
            });

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                read,
                lifetime.signal,
            );
            task.onContinue = () => {
                onPaused();
            };

            await paused;
            lifetime.abort(staleError);

            await expect(task.promise).rejects.toBe(staleError);
            expect(read).not.toHaveBeenCalled();
            expect(fixture.putImageData).not.toHaveBeenCalled();
        });

        it('aborts an in-flight read on user cancel and ignores a late result or late error', async () => {
            const fixture = createCanvasFixture(2, 2);
            const deferred = Promise.withResolvers<TPdfPageImageResult>();
            const readStarted = Promise.withResolvers<AbortSignal>();

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                (_request, signal) => {
                    readStarted.resolve(signal);
                    return deferred.promise;
                },
                new AbortController().signal,
            );

            const readSignal = await readStarted.promise;
            expect(readSignal.aborted).toBe(false);
            task.cancel();
            expect(readSignal.aborted).toBe(true);

            const error = await task.promise.catch((caught: unknown) => caught);
            expect(isAbortError(error)).toBe(true);

            // A late resolution arriving after cancellation must never touch the canvas.
            deferred.resolve({ pixels: makeSolidPixels(2, 2, [10, 20, 30, 255]) });
            await Promise.resolve();
            await Promise.resolve();
            expect(fixture.putImageData).not.toHaveBeenCalled();
        });

        it('ignores a late reader rejection after lifecycle abort without leaking unhandled rejections', async () => {
            const fixture = createCanvasFixture(2, 2);
            const lifetime = new AbortController();
            const teardownError = new Error('Document closed');
            const deferred = Promise.withResolvers<TPdfPageImageResult>();
            const readStarted = Promise.withResolvers<AbortSignal>();

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                (_request, signal) => {
                    readStarted.resolve(signal);
                    return deferred.promise;
                },
                lifetime.signal,
            );

            const readSignal = await readStarted.promise;
            lifetime.abort(teardownError);
            expect(readSignal.aborted).toBe(true);
            await expect(task.promise).rejects.toBe(teardownError);

            deferred.reject(new Error('Late worker failure'));
            await Promise.resolve();
            expect(fixture.putImageData).not.toHaveBeenCalled();
        });

        it('rejects an expired result returned on the same turn as abort without painting the canvas', async () => {
            const fixture = createCanvasFixture(2, 2);
            const lifetime = new AbortController();
            const expiredReason = new Error('Stale revision during tile read');

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                async (request) => {
                    const pixels = makeSolidPixels(request.width, request.height, [42, 43, 44, 255]);
                    // Result resolves even though lifetime aborts before paint() resumes.
                    lifetime.abort(expiredReason);
                    return { pixels };
                },
                lifetime.signal,
            );

            await expect(task.promise).rejects.toBe(expiredReason);
            expect(fixture.putImageData).not.toHaveBeenCalled();
        });

        it('reports the abort reason instead of Incomplete PDF page tile when an aborted read resolves null', async () => {
            const fixture = createCanvasFixture(2, 2);
            const lifetime = new AbortController();
            const abortReason = new Error('Cancelled while decoding');

            const task = renderPdfPageTiles(
                1,
                {
                    canvas: fixture.canvas,
                    canvasContext: fixture.context,
                    viewport,
                },
                async () => {
                    lifetime.abort(abortReason);
                    return { pixels: null };
                },
                lifetime.signal,
            );

            await expect(task.promise).rejects.toBe(abortReason);
            expect(fixture.putImageData).not.toHaveBeenCalled();
        });
    });

    describe('validation', () => {
        const viewport = createPdfPageViewport({ viewBox: [0, 0, 100, 100], scale: 1, rotation: 0 });

        it('rejects when neither canvasContext nor a 2D canvas context is available', async () => {
            const read = vi.fn<TPdfTileReader>();

            await expect(renderPdfPageTiles(1, { canvas: null, viewport }, read, new AbortController().signal).promise).rejects.toThrow(
                'PDF rendering requires a 2D canvas',
            );

            const brokenCanvas = cast<HTMLCanvasElement>({ width: 10, height: 10, getContext: () => null });
            await expect(
                renderPdfPageTiles(1, { canvas: brokenCanvas, viewport }, read, new AbortController().signal).promise,
            ).rejects.toThrow('PDF rendering requires a 2D canvas');

            expect(read).not.toHaveBeenCalled();
        });

        it('completes without reading tiles when an un-aborted canvas has zero width or height', async () => {
            const read = vi.fn<TPdfTileReader>();
            const zero = createCanvasFixture(0, 0);
            const flat = createCanvasFixture(0, 16);

            await expect(
                renderPdfPageTiles(1, { canvas: zero.canvas, canvasContext: zero.context, viewport }, read, new AbortController().signal)
                    .promise,
            ).resolves.toBeUndefined();
            await expect(
                renderPdfPageTiles(1, { canvas: flat.canvas, canvasContext: flat.context, viewport }, read, new AbortController().signal)
                    .promise,
            ).resolves.toBeUndefined();

            expect(read).not.toHaveBeenCalled();
            expect(zero.putImageData).not.toHaveBeenCalled();
            expect(flat.putImageData).not.toHaveBeenCalled();
        });

        it('rejects null, truncated, oversized, and SharedArrayBuffer-backed tile pixels without painting', async () => {
            const badResults: Array<{ label: string; result: TPdfPageImageResult }> = [
                { label: 'null pixels', result: { pixels: null } },
                { label: 'truncated pixels', result: { pixels: new Uint8Array(2 * 2 * 4 - 4) } },
                { label: 'oversized pixels', result: { pixels: new Uint8Array(2 * 2 * 4 + 4) } },
                { label: 'SharedArrayBuffer pixels', result: { pixels: new Uint8Array(new SharedArrayBuffer(2 * 2 * 4)) } },
            ];

            for (const { label, result } of badResults) {
                const fixture = createCanvasFixture(2, 2);
                await expect(
                    renderPdfPageTiles(
                        1,
                        { canvas: fixture.canvas, canvasContext: fixture.context, viewport },
                        async () => result,
                        new AbortController().signal,
                    ).promise,
                    label,
                ).rejects.toThrow('Incomplete PDF page tile');
                expect(fixture.putImageData).not.toHaveBeenCalled();
            }
        });

        it('rejects an incomplete or oversized run before exposing any of the tile', async () => {
            for (const words of [[-4], [-3, -1], [-5, -1], [4, 1, 2, 3], [0, -4, 1]]) {
                const fixture = createCanvasFixture(2, 2);
                const pixels = new Uint8Array(new Int32Array(words).buffer);
                await expect(
                    renderPdfPageTiles(
                        1,
                        { canvas: fixture.canvas, canvasContext: fixture.context, viewport },
                        async () => ({ pixels, encoding: 'rgba-rle' }),
                        new AbortController().signal,
                    ).promise,
                ).rejects.toThrow(/PDF (page )?tile/u);
                expect(fixture.putImageData).not.toHaveBeenCalled();
            }
        });

        it('stops a multi-tile render immediately when a later tile is incomplete or fails', async () => {
            const fixture = createCanvasFixture(40_000, 600, { retainPixels: false });
            const reusableBuffer = new Uint8Array(PDF_PAGE_IMAGE_MAX_PIXELS * 4);
            let calls = 0;
            const release = vi.fn();

            await expect(
                renderPdfPageTiles(
                    1,
                    { canvas: fixture.canvas, canvasContext: fixture.context, viewport },
                    async (request, signal) => {
                        calls += 1;
                        if (calls === 1) {
                            signal.addEventListener('abort', release, { once: true });
                            return { pixels: reusableBuffer.subarray(0, request.width * request.height * 4) };
                        }
                        return { pixels: null };
                    },
                    new AbortController().signal,
                ).promise,
            ).rejects.toThrow('Incomplete PDF page tile');

            expect(calls).toBe(2);
            expect(release).toHaveBeenCalledOnce();
            expect(fixture.puts).toHaveLength(1);

            const workerError = new Error('Worker crashed');
            const single = createCanvasFixture(2, 2);
            await expect(
                renderPdfPageTiles(
                    1,
                    { canvas: single.canvas, canvasContext: single.context, viewport },
                    async () => {
                        throw workerError;
                    },
                    new AbortController().signal,
                ).promise,
            ).rejects.toBe(workerError);
            expect(single.putImageData).not.toHaveBeenCalled();
        });
    });

    describe('R04 paint-axis matrix and real Rust-backed pixel parity', () => {
        const repoRoot = resolve(import.meta.dirname, '../../../../../..');
        const sha256 = (bytes: Uint8Array | Uint8ClampedArray) =>
            createHash('sha256')
                .update(new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength))
                .digest('hex');

        it('matches all 45 legacy annotationMode/intent/layerPolicy combinations and v2 raster-job annotation variants', async () => {
            // Pre-R04 PDF.js AnnotationMode values: undefined (default=include), DISABLE(0), ENABLE(1), ENABLE_FORMS(2), ENABLE_STORAGE(3).
            const legacyModes: ReadonlyArray<number | undefined> = [undefined, 0, 1, 2, 3];
            const intents: ReadonlyArray<TPdfPagePaintIntent | undefined> = [undefined, 'display', 'print'];
            const layerPolicies: ReadonlyArray<TPdfRasterLayerPolicy | undefined> = [undefined, 'intent-usage', 'pdf-default'];
            const viewport = createPdfPageViewport({ viewBox: [0, 0, 100, 100], scale: 1, rotation: 0 });

            const capture = async (overrides: Partial<TPdfPageRenderOptions>): Promise<TPdfPageTileRequest> => {
                const captured: TPdfPageTileRequest[] = [];
                await renderPdfPageTiles(
                    1,
                    {
                        canvas: null,
                        rasterTarget: { width: 2, height: 2, write: () => {} },
                        viewport,
                        ...overrides,
                    },
                    async (request) => {
                        assertValidTileRequest(request);
                        captured.push(request);
                        return { pixels: makeSolidPixels(request.width, request.height, [255, 255, 255, 255]) };
                    },
                    new AbortController().signal,
                ).promise;
                return captured[0]!;
            };

            let combinations = 0;
            for (const legacyMode of legacyModes) {
                for (const intent of intents) {
                    for (const layerPolicy of layerPolicies) {
                        combinations += 1;
                        const mappedAnnotations: TPdfPagePaintAnnotations | undefined =
                            legacyMode === undefined ? undefined : legacyMode === 0 ? 'exclude' : 'include';
                        const legacyInclude = legacyMode !== 0;
                        const legacyPaintIntent: TPdfPagePaintIntent = intent === 'print' ? 'print' : 'display';
                        const expectedLegacyRequest: TPdfPageTileRequest = {
                            pageNumber: 1,
                            width: 2,
                            height: 2,
                            matrix: [1, 0, 0, -1, 0, 100],
                            opaque: true,
                            intent: legacyInclude ? legacyPaintIntent : 'none',
                            ...(!legacyInclude && legacyPaintIntent === 'print' ? { layerIntent: 'print' as const } : {}),
                            ...(layerPolicy !== undefined ? { layerPolicy } : {}),
                        };
                        const axisReq = await capture({
                            ...(mappedAnnotations !== undefined ? { annotations: mappedAnnotations } : {}),
                            ...(intent !== undefined ? { intent } : {}),
                            ...(layerPolicy !== undefined ? { layerPolicy } : {}),
                        });
                        expect(axisReq, `mode=${String(legacyMode)} intent=${String(intent)} policy=${String(layerPolicy)}`).toEqual(
                            expectedLegacyRequest,
                        );
                        if (mappedAnnotations === 'exclude' && intent === 'print') {
                            expect(axisReq.intent).toBe('none');
                            expect(axisReq.layerIntent).toBe('print');
                        }
                    }
                }
            }
            expect(combinations).toBe(45);

            // Verify all 4 v2 raster-job annotation modes map identically through the new axis.
            for (const v2Mode of PDF_RASTER_ANNOTATION_MODES) {
                const expectedAnnotations: TPdfPagePaintAnnotations = v2Mode === 'disable' ? 'exclude' : 'include';
                const req = await capture({ annotations: expectedAnnotations, intent: 'print', layerPolicy: 'intent-usage' });
                expect(req.intent).toBe(v2Mode === 'disable' ? 'none' : 'print');
                if (v2Mode === 'disable') {
                    expect(req.layerIntent).toBe('print');
                } else {
                    expect('layerIntent' in req).toBe(false);
                }
            }
        });

        it('renders real Rust pixels across OCG view/print policies, shifted CropBox/MediaBox, rotation/UserUnit, and opaque page vs transparent stamp', async () => {
            const [readerWasm, engineWasm, tileWasm] = await Promise.all([
                compileWasmBinary(readFileSync(resolve(repoRoot, 'public/wasm/evb-pdf-reader.wasm'))),
                compileWasmBinary(readFileSync(resolve(repoRoot, 'public/wasm/evb-engine.wasm'))),
                compileWasmBinary(readFileSync(resolve(repoRoot, 'public/wasm/evb-pdf-tile.wasm'))),
            ]);

            const openLocalEngineDoc = async (bytes: Uint8Array) => {
                const pending = new Map<number, { resolve: (msg: TPdfEngineWorkerToMainMessage) => void; reject: (err: Error) => void }>();
                let nextId = 1;
                const workerController = createPdfEngineWorkerController((msg) => {
                    if ('id' in msg) {
                        const waiter = pending.get(msg.id);
                        if (waiter) {
                            pending.delete(msg.id);
                            if ('ok' in msg && !msg.ok) {
                                waiter.reject(new Error(msg.error));
                            } else {
                                waiter.resolve(msg);
                            }
                        }
                    }
                });
                const send = (payload: Record<string, unknown>) => {
                    const id = nextId++;
                    return new Promise<TPdfEngineWorkerToMainMessage>((resolveMsg, rejectMsg) => {
                        pending.set(id, { resolve: resolveMsg, reject: rejectMsg });
                        void workerController.handleMessage({ ...payload, id });
                    });
                };
                await workerController.handleMessage({ type: 'init-bytes', data: new Uint8Array(bytes), readerWasm, tileWasm });
                const controller = new AbortController();
                const doc = await openPdfEngineDocument({
                    controller,
                    read: async (query) => {
                        const reply = await send({ type: 'query', query });
                        if (reply.type !== 'query-result' || !reply.ok) {
                            throw new Error(`Unexpected worker reply ${reply.type}`);
                        }
                        return v.parse(PDF_VIEWER_DATA_SCHEMA, reply.data);
                    },
                    readTile: async (request) => {
                        const reply = await send({ type: 'tile', request });
                        if (reply.type !== 'tile-result' || !reply.ok) {
                            throw new Error(`Unexpected worker tile reply ${reply.type}`);
                        }
                        return { pixels: reply.pixels };
                    },
                });
                return {
                    doc,
                    async close() {
                        await doc.loadingTask.destroy();
                        workerController.dispose();
                    },
                };
            };

            const renderViaLocalFacade = async (
                bytes: Uint8Array,
                options: {
                    intent?: TPdfPagePaintIntent;
                    annotations?: TPdfPagePaintAnnotations;
                    layerPolicy?: TPdfRasterLayerPolicy;
                    box?: 'view' | 'media';
                    scale?: number;
                    rotation?: number;
                },
            ) => {
                const { doc, close } = await openLocalEngineDoc(bytes);
                try {
                    const page = await doc.getPage(1);
                    const vp = page.getViewport({
                        scale: options.scale ?? 1,
                        ...(options.rotation !== undefined ? { rotation: options.rotation } : {}),
                    });
                    const width = Math.max(1, Math.ceil(vp.width));
                    const height = Math.max(1, Math.ceil(vp.height));
                    let painted: Uint8ClampedArray<ArrayBuffer> | null = null;
                    await page.render({
                        canvas: null,
                        rasterTarget: {
                            width,
                            height,
                            write(rgba) {
                                painted = new Uint8ClampedArray(rgba);
                            },
                        },
                        viewport: vp,
                        ...(options.intent !== undefined ? { intent: options.intent } : {}),
                        ...(options.annotations !== undefined ? { annotations: options.annotations } : {}),
                        ...(options.layerPolicy !== undefined ? { layerPolicy: options.layerPolicy } : {}),
                        ...(options.box !== undefined ? { box: options.box } : {}),
                    }).promise;
                    expect(painted).not.toBeNull();
                    return { width, height, pixels: painted!, sha: sha256(painted!) };
                } finally {
                    await close();
                }
            };

            // 1. Real OCG + annotation fixture (policy.pdf): compare against direct evb-pdf-rs reference + negative controls.
            const policyBytes = readFileSync(resolve(repoRoot, 'tests/fixtures/pdf-raster/policy.pdf'));
            const refPolicyDoc = await openDocument({ data: policyBytes, readerWasm, tileWasm });
            try {
                const refPage = await refPolicyDoc.getPage(1);
                const refVp = refPage.getViewport({ scale: 1 });
                const matrixCases = [
                    {
                        name: 'display+include',
                        intent: 'display' as const,
                        annotations: 'include' as const,
                        legacyMode: 1,
                        layerPolicy: 'intent-usage' as const,
                    },
                    {
                        name: 'display+exclude',
                        intent: 'display' as const,
                        annotations: 'exclude' as const,
                        legacyMode: 0,
                        layerPolicy: 'intent-usage' as const,
                    },
                    {
                        name: 'print+include',
                        intent: 'print' as const,
                        annotations: 'include' as const,
                        legacyMode: 1,
                        layerPolicy: 'intent-usage' as const,
                    },
                    {
                        name: 'print+exclude',
                        intent: 'print' as const,
                        annotations: 'exclude' as const,
                        legacyMode: 0,
                        layerPolicy: 'intent-usage' as const,
                    },
                    {
                        name: 'display+exclude+pdf-default',
                        intent: 'display' as const,
                        annotations: 'exclude' as const,
                        legacyMode: 0,
                        layerPolicy: 'pdf-default' as const,
                    },
                ];
                const hashes: Record<string, string> = {};
                for (const c of matrixCases) {
                    const actual = await renderViaLocalFacade(policyBytes, {
                        intent: c.intent,
                        annotations: c.annotations,
                        layerPolicy: c.layerPolicy,
                    });
                    const expected = await refPage.renderToRGBA({
                        viewport: refVp,
                        intent: c.intent,
                        annotationMode: c.legacyMode,
                        layerPolicy: c.layerPolicy,
                    });
                    expect(actual.sha, c.name).toBe(sha256(expected.data));
                    hashes[c.name] = actual.sha;
                }
                // Negative controls: view-only vs print-only OCGs and annotations genuinely change rendered pixels,
                // and suppressed-annotation print still keeps print-only OCGs distinct from display-exclude.
                expect(hashes['print+exclude']).not.toBe(hashes['display+exclude']);
                expect(hashes['display+include']).not.toBe(hashes['display+exclude']);
                expect(hashes['print+include']).not.toBe(hashes['print+exclude']);
            } finally {
                await refPolicyDoc.loadingTask.destroy();
            }

            // 2. Shifted CropBox/MediaBox fixture (crop.pdf): pixel parity against evb-pdf-rs reference + distinct view vs media clipping.
            const cropBytes = readFileSync(resolve(repoRoot, 'tests/fixtures/pdf-raster/crop.pdf'));
            const refCropDoc = await openDocument({ data: cropBytes, readerWasm, tileWasm });
            try {
                const refCropPage = await refCropDoc.getPage(1);
                const refCropVp = refCropPage.getViewport({ scale: 1 });
                const cropView = await renderViaLocalFacade(cropBytes, { annotations: 'exclude', box: 'view' });
                const refCropRgba = await refCropPage.renderToRGBA({ viewport: refCropVp, annotationMode: 0, box: 'view' });
                expect(cropView.sha).toBe(sha256(refCropRgba.data));
            } finally {
                await refCropDoc.loadingTask.destroy();
            }

            // 3. Rotation + non-unit UserUnit + shifted CropBox synthetic PDF:
            // - opaque white background without `background` option
            // - distinct `box: 'view'` vs `box: 'media'` clipping on outside-CropBox ink
            // - transparent Stamp annotation fetched via getStampImage (opaque: false).
            const synthDoc = await PDFDocument.create();
            const synthPage = synthDoc.addPage([200, 100]);
            synthPage.node.set(PDFName.of('UserUnit'), synthDoc.context.obj(2));
            synthPage.setCropBox(20, 10, 140, 80);
            synthPage.setRotation(degrees(90));
            // Rectangle inside CropBox
            synthPage.drawRectangle({ x: 30, y: 20, width: 40, height: 30, color: rgb(0.1, 0.4, 0.8) });
            // Rectangle strictly outside CropBox (in MediaBox left margin x=[2..14])
            synthPage.drawRectangle({ x: 2, y: 20, width: 12, height: 30, color: rgb(0.1, 0.7, 0.2) });
            const stampImgAttrs = { Type: 'XObject', Subtype: 'Image', Width: 2, Height: 1, BitsPerComponent: 8 };
            const stampMaskRef = synthDoc.context.register(
                synthDoc.context.flateStream(Uint8Array.of(255, 128), { ...stampImgAttrs, ColorSpace: 'DeviceGray' }),
            );
            const stampImageRef = synthDoc.context.register(
                synthDoc.context.flateStream(Uint8Array.of(255, 0, 0, 0, 255, 0), {
                    ...stampImgAttrs,
                    ColorSpace: 'DeviceRGB',
                    SMask: stampMaskRef,
                    EVBImageSourceLength: 64,
                }),
            );
            const stampStreamRef = synthDoc.context.register(
                synthDoc.context.flateStream('q 40 0 0 40 0 0 cm /Photo Do Q', {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 40, 40],
                    Resources: { XObject: { Photo: stampImageRef } },
                }),
            );
            const stampAnnotRef = synthDoc.context.register(
                synthDoc.context.obj({
                    Type: 'Annot',
                    Subtype: 'Stamp',
                    Rect: [80, 20, 120, 60],
                    F: 4,
                    EVBPlacedImage: true,
                    NM: PDFString.of('placed-image-native:r04-test'),
                    AP: { N: stampStreamRef },
                }),
            );
            synthPage.node.set(PDFName.of('Annots'), synthDoc.context.obj([stampAnnotRef]));
            const synthBytes = await synthDoc.save();
            const synthRendered = await renderViaLocalFacade(synthBytes, { annotations: 'include', intent: 'display' });
            // 140x80 crop * UserUnit 2 rotated 90deg => 160x280 pixels.
            expect([synthRendered.width, synthRendered.height]).toEqual([160, 280]);
            // Corner pixel outside the drawn blue rectangle must be opaque white (255, 255, 255, 255) without a `background` option.
            expect([...synthRendered.pixels.subarray(0, 4)]).toEqual([255, 255, 255, 255]);
            // Verify actual non-white painted rectangle pixels exist (negative control against blank render).
            let bluePixels = 0;
            for (let offset = 0; offset < synthRendered.pixels.length; offset += 4) {
                if (synthRendered.pixels[offset + 2]! > 180 && synthRendered.pixels[offset]! < 60) {
                    bluePixels += 1;
                }
            }
            expect(bluePixels).toBeGreaterThan(500);

            // MediaBox viewport renders green outside-CropBox ink when box:'media', and clips it to white when box:'view'.
            const boxEngine = await openLocalEngineDoc(synthBytes);
            try {
                const boxPage = await boxEngine.doc.getPage(1);
                const mediaVp = createPdfPageViewport({ viewBox: [0, 0, 200, 100], userUnit: 2, scale: 1, rotation: 90 });
                const renderWithBox = async (box: 'view' | 'media') => {
                    let pixels: Uint8ClampedArray<ArrayBuffer> | null = null;
                    await boxPage.render({
                        canvas: null,
                        rasterTarget: {
                            width: Math.ceil(mediaVp.width),
                            height: Math.ceil(mediaVp.height),
                            write(rgba) {
                                pixels = new Uint8ClampedArray(rgba);
                            },
                        },
                        viewport: mediaVp,
                        annotations: 'exclude',
                        box,
                    }).promise;
                    return sha256(pixels!);
                };
                expect(await renderWithBox('view')).not.toBe(await renderWithBox('media'));
            } finally {
                await boxEngine.close();
            }

            // Transparent stamp raster keeps exact SMask alpha (255 on pixel 0, 128 on pixel 1) while page paint stays opaque white.
            const runSharedEnginePdfOp = (sourceBytes: Uint8Array, options: PdfOptions) => {
                const handles = new Map<string, number>();
                const files = new Map<number, Uint8Array[]>();
                let nextHandle = 1;
                const decoder = new TextDecoder();
                let memory: WebAssembly.Memory | null = null;
                const getMemory = () => {
                    if (memory === null) {
                        throw new Error('WASM memory is not initialized');
                    }
                    return memory;
                };
                const tool = instantiateWasmTool(
                    engineWasm,
                    { prefixes: ['evb_engine'], runExport: 'run' },
                    {
                        env: { evb_now_ms: () => performance.now() },
                        evb_host: {
                            evb_host_source_len: (index: number) =>
                                index === 0 ? sourceBytes.byteLength : (files.get(index)?.reduce((n, c) => n + c.byteLength, 0) ?? -1),
                            evb_host_source_read: (index: number, offset: number, pointer: number, len: number) => {
                                if (index !== 0) {
                                    return -1;
                                }
                                const byteLength = len >>> 0;
                                getCheckedWasmMemoryView(getMemory(), pointer, byteLength, 'engine test read').set(
                                    sourceBytes.subarray(offset, offset + byteLength),
                                );
                                return 0;
                            },
                            evb_host_open: (pointer: number, len: number, create: number) => {
                                const path = decoder.decode(getCheckedWasmMemoryView(getMemory(), pointer, len >>> 0, 'open').slice());
                                if (create === 0) {
                                    return handles.get(path) ?? -1;
                                }
                                const handle = handles.get(path) ?? nextHandle++;
                                handles.set(path, handle);
                                files.set(handle, []);
                                return handle;
                            },
                            evb_host_write: (index: number, pointer: number, len: number) => {
                                const chunks = files.get(index);
                                if (!chunks) {
                                    return -1;
                                }
                                chunks.push(getCheckedWasmMemoryView(getMemory(), pointer, len >>> 0, 'write').slice());
                                return 0;
                            },
                            evb_host_move: () => 0,
                            evb_host_progress: () => undefined,
                            evb_host_random_fill: (pointer: number, len: number) => fillCheckedWasmCryptoRandom(getMemory, pointer, len),
                        },
                    },
                );
                if (!tool) {
                    throw new Error('Unable to instantiate evb-engine.wasm');
                }
                memory = tool.memory;
                const request: TEngineRequest = {
                    inputs: ['0'],
                    scratch: 'r04-stamp',
                    job: { kind: 'pdf-operation', options },
                    cores: 1,
                };
                const result = callWasmTool(
                    tool,
                    { label: 'evb-engine', maxRequestBytes: 64 * 1024 * 1024, maxOutputBytes: 64 * 1024 * 1024 },
                    new TextEncoder().encode(JSON.stringify(request)),
                );
                if (result.status !== 'succeeded') {
                    throw new Error(result.error.message);
                }
                const event = readEngineEvent(decoder.decode(result.output));
                if (event.type !== 'result' || event.result.kind !== 'pdf-operation') {
                    throw new Error(`Unexpected evb-engine event: ${event.type}`);
                }
                let output: Uint8Array | null = null;
                if (event.result.output !== null) {
                    const handle = handles.get(event.result.output);
                    const chunks = handle === undefined ? undefined : files.get(handle);
                    if (chunks) {
                        const total = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
                        output = new Uint8Array(total);
                        let at = 0;
                        for (const chunk of chunks) {
                            output.set(chunk, at);
                            at += chunk.byteLength;
                        }
                    }
                }
                return { data: event.result.report.data, output };
            };
            const stampDoc = await openPdfEngineDocument({
                controller: new AbortController(),
                read: async (query) =>
                    v.parse(
                        PDF_VIEWER_DATA_SCHEMA,
                        runSharedEnginePdfOp(synthBytes, { operation: 'readViewerData', afterPage: 0, payload: query }).data,
                    ),
                readTile: async (request) => {
                    const { output } = runSharedEnginePdfOp(synthBytes, {
                        operation: 'readViewerSlice',
                        pages: [request.pageNumber],
                        afterPage: 0,
                        payload: {
                            intent: request.intent,
                            box: request.box,
                            layerPolicy: request.layerPolicy,
                            layerIntent: request.layerIntent,
                            hiddenAnnotationIds: request.hiddenAnnotationIds,
                            annotationId: request.annotationId,
                            stamp: request.stamp,
                            edits: request.edits,
                        },
                    });
                    if (!output) {
                        throw new Error('Expected slice bytes for stamp render');
                    }
                    return { pixels: renderPdfPageTile(tileWasm, output, request) };
                },
            });
            try {
                const stampPage = await stampDoc.getPage(1);
                const stampImg = await stampPage.getStampImage(
                    { num: stampImageRef.objectNumber, gen: stampImageRef.generationNumber },
                    new AbortController().signal,
                );
                expect(stampImg).not.toBeNull();
                expect([stampImg!.width, stampImg!.height]).toEqual([2, 1]);
                expect([...stampImg!.pixels]).toEqual([255, 0, 0, 255, 0, 255, 0, 128]);
            } finally {
                await stampDoc.loadingTask.destroy();
            }
        });
    });
});
