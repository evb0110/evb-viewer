import { readFile } from 'node:fs/promises';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createRequestId } from '@contracts/shared';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IBrowserScanCleanupSource } from '@app/platform/browser-api/browserScanCleanupJob';
import type { WasmAnalysisPageV3 } from '@contracts/scan-cleanup/nativeWire.generated';
import { reduceScanCleanupRasterRows } from '@evb/scan-cleanup/core/sourceRasterFacts';
import type { IPdfPageSize } from '@evb/scan-cleanup/core/types';
import {
    buildScanCleanupRasterCacheKey,
    createBrowserScanCleanupRasterCache,
} from '@app/platform/browser-api/browserScanCleanupRasterCache';
import { cast } from '@tests/helpers/cast';
import { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS } from '@contracts/browserPageOpsWorker';
import * as v from 'valibot';

const mocks = vi.hoisted(() => ({
    runBrowserScanCleanupWorkerRequest: vi.fn(),
    runBrowserPdfCombineWorkerRequest: vi.fn(),
    runBrowserPageOpsWorkerRequest: vi.fn(),
    runBrowserQpdfCommand: vi.fn(),
    createOrderedPdfMerge: vi.fn(),
    sha256PdfSourceFile: vi.fn(),
    resolveBrowserPageLanes: vi.fn(() => ({
        producerConcurrency: 2,
        maxChunkPages: 2,
        maxInFlightPages: 4,
        maxInFlightBytes: 256 * 1024 * 1024,
    })),
}));

vi.mock('@app/platform/browser-api/browserScanCleanupWorkerClient', () => ({
    estimateBrowserScanCleanupEngineBytes: () => 1024,
    resetDrainingBrowserScanCleanupWorkers: vi.fn(),
    runBrowserScanCleanupWorkerRequest: mocks.runBrowserScanCleanupWorkerRequest,
    warmBrowserRasterIoPngWasm: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserWorkerClient', () => ({
    resolveBrowserPageLanes: mocks.resolveBrowserPageLanes,
}));

vi.mock('@app/platform/browser-api/browserPdfCombineWorkerClient', () => ({
    runBrowserPdfCombineWorkerRequest: mocks.runBrowserPdfCombineWorkerRequest,
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', async () => ({
    ...(await import('@app/platform/browser-api/browserPageOpsWorkerUnavailableError')),
    runBrowserPageOpsWorkerRequest: mocks.runBrowserPageOpsWorkerRequest,
}));

vi.mock('@app/platform/browser-api/browserPageOpsCore', () => ({
    createOrderedPdfMerge: mocks.createOrderedPdfMerge,
    sha256PdfSourceFile: mocks.sha256PdfSourceFile,
}));

vi.mock('@app/platform/browser-api/browserQpdfEngineClient', () => ({
    runBrowserQpdfCommand: mocks.runBrowserQpdfCommand,
}));

describe('browser scan cleanup runtime scheduling & progress', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it.each([
        [
            {
                kind: 'analyze',
                jobs: [
                    { index: 0, view: 'primary', rerun: false },
                    { index: 1, view: 'primary', rerun: false },
                ],
            },
            'out-of-range page index 1',
        ],
        [{ kind: 'analyze', jobs: [{ index: 0, view: 'alternate', rerun: false }] }, 'has no alternate view'],
        [{ kind: 'finished', pages: [] }, '0 finished pages for 1 inputs'],
    ])('rejects a malformed analysis step before asking the caller for pixels (%j)', async (result, error) => {
        const { runBrowserScanCleanupAnalysis } = await import('@app/platform/browser-api/browserScanCleanupJob');
        const estimatePixels = vi.fn(() => 100);
        const rasterize = vi.fn(async () => new Uint8Array([1, 2, 3]));
        mocks.runBrowserScanCleanupWorkerRequest.mockResolvedValueOnce({ status: 'ok', result });

        await expect(
            runBrowserScanCleanupAnalysis({
                pages: [cast<WasmAnalysisPageV3>({ sourcePageIndex: 0, options: {} })],
                canvasScope: 'page',
                renderMode: 'preview',
                signal: new AbortController().signal,
                estimatePixels,
                rasterize,
            }),
        ).rejects.toThrow(error);
        expect(estimatePixels).not.toHaveBeenCalled();
        expect(rasterize).not.toHaveBeenCalled();
    });

    it('hands the assembled target and source revision to the range overlay and validates its Blob with qpdf', async () => {
        const { runBrowserScanCleanupConversion } = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
        const sourceBytes = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37, 0x0a]);
        const expectedSha256 = Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', sourceBytes)), (byte) =>
            byte.toString(16).padStart(2, '0'),
        ).join('');
        const events: string[] = [];
        const readSource = vi.fn(async () => {
            events.push('readSource');
            return sourceBytes;
        });
        mocks.sha256PdfSourceFile.mockImplementationOnce(async (blob: Blob) => {
            events.push('hashSource');
            return { sha256: expectedSha256, byteLength: blob.size };
        });
        const assembledBytes = new Uint8Array([1, 2, 3, 4]);
        const overlaidBytes = new Uint8Array([5, 6, 7, 8, 9]);

        const sourceBlob = new Blob([sourceBytes]);
        const sourceArrayBuffer = vi.spyOn(sourceBlob, 'arrayBuffer');
        const inspectedBlobs: unknown[] = [];

        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(
            async (
                type: string,
                payload: { source?: Blob; target?: Blob; output?: string | null; instructions?: { provenanceStampHex?: string } },
                opts?: { onEngineIdentity?: (sha: string) => void },
            ) => {
                opts?.onEngineIdentity?.('a'.repeat(64));
                if (type === 'renderScanCleanupRaster') {
                    events.push('renderRaster');
                    const header = new TextEncoder().encode('P6\n10 10\n255\n');
                    const ppm = new Uint8Array(header.byteLength + 10 * 10 * 3);
                    ppm.set(header);
                    return {
                        data: ppm,
                        report: renderedP6Report(10, 10),
                    };
                }
                if (type === 'ocrTextVisibility') {
                    events.push('ocrTextVisibility');
                    inspectedBlobs.push(payload.source);
                    return { pages: [] };
                }
                if (type === 'overlayTextFile') {
                    events.push('overlay');
                    expect(payload.source).toBe(sourceBlob);
                    expect(payload.target).toBeInstanceOf(Blob);
                    expect(new Uint8Array(await payload.target!.arrayBuffer())).toEqual(assembledBytes);
                    expect(payload.output).toBeNull();
                    const stampJson = Buffer.from(payload.instructions?.provenanceStampHex ?? '', 'hex').toString('utf8');
                    expect(stampJson).toContain(expectedSha256);
                    return {
                        status: 'written',
                        appendedTo: 0,
                        length: overlaidBytes.byteLength,
                        pageCount: 1,
                        data: overlaidBytes,
                        report: { accessibilityTagsRemoved: false, textOmittedSourcePages: [] },
                    };
                }
                return { status: 'failed', error: { code: 'unsupported', message: 'unused' } };
            },
        );
        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(
            async (
                _type: string,
                payload: { page: { sourcePageIndex: number } },
                _signal: AbortSignal,
                onIdentity?: (sha: string, role: 'scanCleanup') => void,
            ) => {
                onIdentity?.('b'.repeat(64), 'scanCleanup');
                return {
                    status: 'ok',
                    result: {
                        pageMetadata: {
                            pageNumber: payload.page.sourcePageIndex + 1,
                            canvasScope: 'document',
                            layoutClassification: 'single-uncut-page',
                            layoutConfidence: 0.95,
                            cutterXPx: null,
                            rotationDegrees: 0,
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 1,
                            tier1Verdict: 'single-uncut-page',
                            reconciled: false,
                            clusterAgreement: 0,
                        },
                        outputs: [
                            {
                                metadata: {
                                    half: 'full',
                                    outputMode: 'bw',
                                    rotationDegrees: 0,
                                    skewApplied: false,
                                    skewDegrees: 0,
                                    canvasWidthPx: 10,
                                    canvasHeightPx: 10,
                                    renderDpi: 150,
                                    bilevelWritten: false,
                                    layeredWritten: false,
                                    contentBox: { x: 0, y: 0, width: 10, height: 10 },
                                },
                                planes: [
                                    {
                                        role: 'composite',
                                        encoding: 'png',
                                        width: 10,
                                        height: 10,
                                        data: new Uint8Array([1]),
                                    },
                                ],
                            },
                        ],
                    },
                };
            },
        );
        mocks.runBrowserPdfCombineWorkerRequest.mockImplementation(
            async (_type: string, _payload: unknown, _signal: AbortSignal, opts?: { onEngineIdentity?: (sha: string) => void }) => {
                opts?.onEngineIdentity?.('c'.repeat(64));
                events.push('combinePdfs');
                return { data: new Uint8Array([10, 11]) };
            },
        );
        mocks.createOrderedPdfMerge.mockReturnValue({
            count: 1,
            append: vi.fn(() => 1),
            mergeInto: async () => {
                events.push('merge');
                return assembledBytes;
            },
        });
        mocks.runBrowserQpdfCommand.mockImplementation(async (_command: string, input: unknown) => {
            events.push('qpdfCheck');
            expect(input).toBeInstanceOf(Blob);
            expect(new Uint8Array(await (input as Blob).arrayBuffer())).toEqual(overlaidBytes);
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
                output: null,
            };
        });

        const result = await runBrowserScanCleanupConversion({
            request: {
                sourcePdfPath: '/source/deferred.pdf',
                outputPdfPath: '',
                options: {
                    preserveOriginalQuality: false,
                    layoutMode: 'auto',
                    outputMode: 'bw',
                    readingOrder: 'ltr',
                    thickness: 0,
                    crop: true,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
                    despeckle: true,
                    skipBlankPages: false,
                    pageOverrides: {},
                },
            },
            source: {
                ref: '/source/deferred.pdf',
                revision: 'rev-deferred',
                pageSizes: [{ pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100, rotation: 0 }],
                pageOpsEngineSha256: 'a'.repeat(64),
                incompleteRasterPages: new Set(),
                rasterFacts: reduceScanCleanupRasterRows([]),
                annotatedPages: new Set(),
                source: sourceBlob,
                pdf: {} as never,
            },
            readSource,
            signal: new AbortController().signal,
            onProgress: () => undefined,
        });

        expect(readSource).not.toHaveBeenCalled();
        expect(sourceArrayBuffer).not.toHaveBeenCalled();
        expect(events).toEqual([
            'renderRaster',
            'renderRaster',
            'combinePdfs',
            'merge',
            'hashSource',
            'overlay',
            'ocrTextVisibility',
            'qpdfCheck',
        ]);
        expect(inspectedBlobs).toEqual([sourceBlob]);
        // The page-ops module that hashes the source binds its identity before the stamp names it.
        expect(mocks.sha256PdfSourceFile).toHaveBeenCalledExactlyOnceWith(sourceBlob, {
            signal: expect.any(AbortSignal),
            onEngineIdentity: expect.any(Function),
        });
        expect(result.pdf).toBeInstanceOf(Blob);
        expect(new Uint8Array(await result.pdf.arrayBuffer())).toEqual(overlaidBytes);
        await result.release();
    });

    it.each([
        { paper: 72, scale: 2 },
        { paper: 288, scale: 0.5 },
    ])('previews and exports $paper pt paper as original images at $scale× on 144 pt sheets', async ({ paper, scale }) => {
        const { renderBrowserScanCleanupWorkspacePreview } = await import('@app/platform/browser-api/browserScanCleanupJob');
        const { runBrowserScanCleanupConversion } = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
        const options: IScanCleanupOptions = {
            preserveOriginalQuality: true,
            layoutMode: 'force-single',
            outputMode: 'auto',
            readingOrder: 'ltr',
            thickness: 0,
            crop: false,
            matchPageSize: true,
            pageAlignment: 'top-center',
            marginsMm: { leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0 },
            despeckle: false,
            skipBlankPages: false,
            pageOverrides: {},
        };
        const source: IBrowserScanCleanupSource = {
            ref: `/source/mixed-paper-${String(paper)}.pdf`,
            revision: `rev-mixed-paper-${String(paper)}`,
            source: new Blob(['%PDF-original']),
            pdf: cast({}),
            annotatedPages: new Set(),
            incompleteRasterPages: new Set(),
            pageOpsEngineSha256: 'a'.repeat(64),
            rasterFacts: reduceScanCleanupRasterRows([]),
            pageSizes: [144, 144, 144, paper].map((size, index) =>
                makeRasterCachePageSize({
                    pageNumber: index + 1,
                    widthPoints: size,
                    heightPoints: size,
                    dominantImageWidthPx: (size / 72) * 150,
                    dominantImageHeightPx: (size / 72) * 150,
                    dominantImageWidthPoints: size,
                    dominantImageHeightPoints: size,
                }),
            ),
        };
        const raw = new Uint8Array([1, 2, 3]);
        const signal = new AbortController().signal;
        const placement = { scale, translateX: expect.closeTo(0, 6), translateY: expect.closeTo(0, 6) };
        const wasm = await readFile('public/wasm/evb-scan-cleanup.wasm');
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('fetch', async () => new Response(new Uint8Array(wasm)));
        onTestFinished(() => {
            vi.unstubAllGlobals();
        });
        const { analyzeBrowserScanCleanupPage, planBrowserScanCleanupAnalysis } =
            await import('@app/platform/browser-api/browserScanCleanupWasm');
        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(async (type, payload, _signal, onIdentity) => {
            if (type === 'encode-png') {
                return { png: raw };
            }
            onIdentity?.('b'.repeat(64), 'scanCleanup');
            if (type === 'analyze-page') {
                return analyzeBrowserScanCleanupPage(payload);
            }
            expect(type).toBe('plan-analysis');
            return planBrowserScanCleanupAnalysis(payload);
        });
        const output = new Uint8Array([4, 5, 6]);
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(async (type, payload) => {
            if (type === 'renderScanCleanupRaster') {
                const points = source.pageSizes[payload.request.pageNumber - 1]!.widthPoints;
                const side = Math.round((points / 72) * payload.request.dpi);
                const header = new TextEncoder().encode(`P6\n${String(side)} ${String(side)}\n255\n`);
                const data = new Uint8Array(header.length + side * side * 3).fill(255);
                data.set(header);
                const middle = header.length + side * Math.floor(side / 2) * 3;
                data.fill(0, middle, middle + side * 5 * 3);
                return { data, report: renderedP6Report(side, side) };
            }
            expect(type).toBe('splitPagesFile');
            expect(payload.source).toBe(source.source);
            expect(payload.instructions.pages).toMatchObject([
                { sourcePageIndex: 3, outputs: [{ cropRect: { width: 144, height: 144 }, contentTransform: placement }] },
            ]);
            return { status: 'written', appendedTo: 0, length: output.byteLength, pageCount: 1, data: output, report: {} };
        });
        const preview = await renderBrowserScanCleanupWorkspacePreview({
            request: {
                pageNumber: requirePageNumber(4),
                options,
                ownerId: 'owner-1',
                sourcePdfPath: source.ref,
                documentRevision: source.revision,
                requestId: createRequestId('mixed-paper'),
            },
            source,
            signal,
            base: null,
            emitRaw: () => undefined,
        });
        expect(preview.result).toMatchObject({
            outputs: [
                {
                    imageData: raw,
                    metadata: { resamplePasses: 0, matchedCanvasContentWidthPx: 300, matchedCanvasTargetWidthPoints: 144 },
                },
            ],
        });
        mocks.sha256PdfSourceFile.mockResolvedValueOnce({ sha256: 'c'.repeat(64), byteLength: source.source!.size });
        mocks.runBrowserQpdfCommand.mockResolvedValueOnce({ exitCode: 0 });
        const result = await runBrowserScanCleanupConversion({
            request: { sourcePdfPath: source.ref, outputPdfPath: '', options, sourcePageNumbers: [4] },
            source,
            signal,
            readSource: vi.fn(),
            onProgress: () => undefined,
        });
        try {
            expect(new Uint8Array(await result.pdf.arrayBuffer())).toEqual(output);
            expect(mocks.runBrowserPdfCombineWorkerRequest).not.toHaveBeenCalled();
        } finally {
            await result.release();
        }
    });

    it('answers an A4 mixed fallback detail from a 300-DPI base without rendering below it', async () => {
        const { renderBrowserScanCleanupWorkspacePreview } = await import('@app/platform/browser-api/browserScanCleanupJob');
        type TJob = typeof import('@app/platform/browser-api/browserScanCleanupJob');
        const a4 = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 595.28,
            heightPoints: 841.89,
            rotation: 0,
            renderBox: 'cropbox',
        } as const;
        // The mixed base was cleaned at min(source, 2 x 150) = 300 DPI; the
        // whole-page fallback budget on A4 is about 193 DPI.
        const base = cast<NonNullable<Parameters<TJob['renderBrowserScanCleanupWorkspacePreview']>[0]['base']>>({
            pageSize: a4,
            raw: { width: 1240, height: 1754, dpi: 150 },
            source: { ppm: new Uint8Array(1), width: 2480, height: 3508, dpi: 300 },
            sourceDpiCandidate: undefined,
            sourceRasterDetected: false,
            outputMode: 'mixed',
            outputs: {},
            metadataJsonByHalf: {},
            cleanedByHalf: {},
            pageMetadata: { layoutClassification: 'single-uncut-page' },
            totalPages: 1,
        });
        const rendering = await renderBrowserScanCleanupWorkspacePreview({
            request: {
                ownerId: 'owner-1',
                sourcePdfPath: 'browser://documents/a4.pdf',
                documentRevision: 'drt1:browser:a4:1',
                requestId: createRequestId('req-a4-detail'),
                pageNumber: requirePageNumber(1),
                options: {
                    preserveOriginalQuality: false,
                    layoutMode: 'auto',
                    outputMode: 'mixed',
                    readingOrder: 'ltr',
                    thickness: 0,
                    crop: true,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
                    despeckle: true,
                    skipBlankPages: false,
                    pageOverrides: {},
                },
                detail: {
                    basePreviewId: 'base-a4',
                    outputMode: 'mixed',
                    viewports: {
                        full: { xNormalized: 0.25, yNormalized: 0.25, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0 },
                    },
                },
            },
            source: cast<import('@app/platform/browser-api/browserScanCleanupJob').IBrowserScanCleanupSource>({
                ref: 'browser://documents/a4.pdf',
                revision: 'drt1:browser:a4:1',
                pageSizes: [a4],
                incompleteRasterPages: new Set(),
                pageOpsEngineSha256: null,
                rasterFacts: reduceScanCleanupRasterRows([]),
                annotatedPages: new Set(),
                pdf: {},
            }),
            signal: new AbortController().signal,
            base,
            emitRaw: () => undefined,
        });
        expect(rendering).toEqual({
            result: { pageNumber: 1, totalPages: 1, rawWidthPx: 1240, rawHeightPx: 1754, pageMetadata: base.pageMetadata, outputs: [] },
            base: null,
        });
        expect(mocks.runBrowserPageOpsWorkerRequest).not.toHaveBeenCalled();
        expect(mocks.runBrowserScanCleanupWorkerRequest).not.toHaveBeenCalled();
    });

    it('accepts worker P6 PPM rasters zero-copy on the main thread and rejects mismatched payloads', async () => {
        const { renderPageRaster } = await import('@app/platform/browser-api/browserScanCleanupJob');
        const header = new TextEncoder().encode('P6\n4 3\n255\n');
        const workerPpm = new Uint8Array(header.byteLength + 4 * 3 * 3);
        workerPpm.set(header);
        workerPpm.fill(0x7a, header.byteLength);

        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({
            data: workerPpm,
            report: renderedP6Report(4, 3),
        });

        const raster = await renderPageRaster(
            cast({
                ref: 'browser://documents/zero-copy-p6.pdf',
                revision: 'drt1:browser:zero-copy-p6:1',
                source: new Blob([Uint8Array.of(1, 2, 3)]),
                pageSizes: [],
                incompleteRasterPages: new Set(),
                pageOpsEngineSha256: null,
                rasterFacts: reduceScanCleanupRasterRows([]),
                annotatedPages: new Set(),
                pdf: {},
            }),
            makeRasterCachePageSize({ pageNumber: 1 }),
            300,
            4_000_000,
            new AbortController().signal,
        );

        expect(raster.ppm).toBe(workerPpm);
        expect(raster.ppm.buffer).toBe(workerPpm.buffer);

        // The worker boundary holds the bytes to their report: a wrong magic or a short buffer never decodes.
        const corruptHeader = workerPpm.slice();
        corruptHeader[1] = 0x35; // P5 instead of P6
        const schema = BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.renderScanCleanupRaster;
        expect(v.safeParse(schema, { data: workerPpm, report: renderedP6Report(4, 3) }).success).toBe(true);
        expect(v.safeParse(schema, { data: corruptHeader, report: renderedP6Report(4, 3) }).success).toBe(false);
        expect(v.safeParse(schema, { data: workerPpm.subarray(1), report: renderedP6Report(4, 3) }).success).toBe(false);
        expect(
            v.safeParse(schema, {
                data: new Uint8Array(0),
                report: { status: 'unsupported', unsupported: 'page has vector content', reason: 'page has vector content' },
            }).success,
        ).toBe(true);
        expect(
            v.safeParse(schema, {
                data: workerPpm,
                report: { status: 'unsupported', unsupported: 'page has vector content', reason: 'page has vector content' },
            }).success,
        ).toBe(false);
    });
});

/** The report `renderScanCleanupRasterFile` gives for an exact P6 page of this size. */
function renderedP6Report(width: number, height: number) {
    return {
        status: 'rendered' as const,
        format: 'ppm' as const,
        width,
        height,
        compatibility: 'exact' as const,
        byteLength: `P6\n${String(width)} ${String(height)}\n255\n`.length + width * height * 3,
    };
}

function makeRasterCachePageSize(overrides: Partial<IPdfPageSize> = {}): IPdfPageSize {
    return {
        pageNumber: 1,
        renderBox: 'cropbox',
        rotation: 0,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 612,
        heightPoints: 792,
        userUnit: 1,
        ...overrides,
    };
}

function makeCachedRaster(fill: number, byteLength = 64, dpi = 150) {
    const ppm = new Uint8Array(byteLength);
    ppm.fill(fill);
    return {
        ppm,
        width: 10,
        height: 10,
        dpi,
    };
}

describe('browserScanCleanupRasterCache', () => {
    it('clones buffers on put and get, replays pageOpsEngineSha256, and evicts in LRU order', () => {
        const cache = createBrowserScanCleanupRasterCache(128);
        const key1 = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({ pageNumber: 1 }),
            dpi: 150,
        });
        const key2 = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({ pageNumber: 2 }),
            dpi: 150,
        });
        const key3 = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({ pageNumber: 3 }),
            dpi: 150,
        });

        const input1 = makeCachedRaster(11, 64);
        cache.set(key1, input1, 'sha-pageops-1');
        input1.ppm.fill(0);

        cache.set(key2, makeCachedRaster(22, 64), 'sha-pageops-1');
        expect(cache.stats()).toMatchObject({ entries: 2, bytes: 128 });

        const hit1 = cache.get(key1);
        expect(hit1?.pageOpsEngineSha256).toBe('sha-pageops-1');
        expect(hit1?.raster.ppm[0]).toBe(11);
        hit1?.raster.ppm.fill(99);
        expect(cache.get(key1)?.raster.ppm[0]).toBe(11);

        cache.set(key3, makeCachedRaster(33, 64), 'sha-pageops-2');
        expect(cache.get(key2)).toBeNull();
        expect(cache.get(key1)?.raster.ppm[0]).toBe(11);
        expect(cache.get(key3)?.raster.ppm[0]).toBe(33);
        expect(cache.stats()).toMatchObject({ entries: 2, bytes: 128 });
    });

    it('invalidates cleanly on revision, rotation, DPI, or document ref changes', () => {
        const cache = createBrowserScanCleanupRasterCache(1024);
        const base = makeRasterCachePageSize({ pageNumber: 1, rotation: 0 });
        const rev1Key = buildScanCleanupRasterCacheKey({ ref: 'browser://doc/1', revision: 'rev-1', pageSize: base, dpi: 150 });
        const rev2Key = buildScanCleanupRasterCacheKey({ ref: 'browser://doc/1', revision: 'rev-2', pageSize: base, dpi: 150 });
        const rotatedKey = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({ pageNumber: 1, rotation: 90 }),
            dpi: 150,
        });
        const otherDocKey = buildScanCleanupRasterCacheKey({ ref: 'browser://doc/2', revision: 'rev-1', pageSize: base, dpi: 150 });

        cache.set(rev1Key, makeCachedRaster(1, 32), null);
        cache.set(rev2Key, makeCachedRaster(2, 32), null);
        cache.set(rotatedKey, makeCachedRaster(3, 32), null);
        cache.set(otherDocKey, makeCachedRaster(4, 32), null);

        expect(rev1Key).not.toBe(rotatedKey);
        expect(rev1Key).not.toBe(rev2Key);

        cache.invalidateByRevision('browser://doc/1', 'rev-1');
        expect(cache.get(rev1Key)).toBeNull();
        expect(cache.get(rotatedKey)).toBeNull();
        expect(cache.get(rev2Key)?.raster.ppm[0]).toBe(2);
        expect(cache.get(otherDocKey)?.raster.ppm[0]).toBe(4);

        cache.invalidateByRef('browser://doc/1');
        expect(cache.get(rev2Key)).toBeNull();
        expect(cache.get(otherDocKey)?.raster.ppm[0]).toBe(4);
    });

    it('runs beforeClone against stored dimensions and rejects over-limit hits before cloning cached bytes', async () => {
        const cache = createBrowserScanCleanupRasterCache(1024);
        const key = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/limit-check',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({ pageNumber: 1 }),
            dpi: 150,
        });
        cache.set(key, { ppm: new Uint8Array(64).fill(7), width: 200, height: 200, dpi: 150 }, 'sha-1');
        const rejection = new Error('over limit');
        const seen: Array<{ width: number; height: number; dpi: number }> = [];

        expect(() =>
            cache.get(key, (dims) => {
                seen.push(dims);
                throw rejection;
            }),
        ).toThrow(rejection);
        expect(seen).toEqual([{ width: 200, height: 200, dpi: 150 }]);
        expect(cache.stats().hits).toBe(0);

        const { browserScanCleanupRasterCache } = await import('@app/platform/browser-api/browserScanCleanupRasterCache');
        const { BrowserScanCleanupEngineError, renderPageRaster } = await import('@app/platform/browser-api/browserScanCleanupJob');
        const pageSize = makeRasterCachePageSize({ pageNumber: 1 });
        const sharedKey = buildScanCleanupRasterCacheKey({
            ref: 'browser://documents/cached-over-limit.pdf',
            revision: 'drt1:browser:cached-over-limit:1',
            pageSize,
            dpi: 150,
        });
        browserScanCleanupRasterCache.set(sharedKey, { ppm: new Uint8Array(64).fill(9), width: 100, height: 100, dpi: 150 }, 'sha-cached');
        const hitsBefore = browserScanCleanupRasterCache.stats().hits;
        try {
            await expect(
                renderPageRaster(
                    cast({
                        ref: 'browser://documents/cached-over-limit.pdf',
                        revision: 'drt1:browser:cached-over-limit:1',
                        pageSizes: [pageSize],
                        incompleteRasterPages: new Set(),
                        pageOpsEngineSha256: null,
                        rasterFacts: reduceScanCleanupRasterRows([]),
                        annotatedPages: new Set(),
                        pdf: {},
                    }),
                    pageSize,
                    150,
                    5_000,
                    new AbortController().signal,
                ),
            ).rejects.toMatchObject({
                name: BrowserScanCleanupEngineError.name,
                code: 'too-large',
            });
            // Rejection happened inside beforeClone before cloning or counting a cache hit.
            expect(browserScanCleanupRasterCache.stats().hits).toBe(hitsBefore);
            // A within-limit call still clones and returns the cached raster cleanly.
            const hit = await renderPageRaster(
                cast({
                    ref: 'browser://documents/cached-over-limit.pdf',
                    revision: 'drt1:browser:cached-over-limit:1',
                    pageSizes: [pageSize],
                    incompleteRasterPages: new Set(),
                    pageOpsEngineSha256: null,
                    rasterFacts: reduceScanCleanupRasterRows([]),
                    annotatedPages: new Set(),
                    pdf: {},
                }),
                pageSize,
                150,
                20_000,
                new AbortController().signal,
            );
            expect(hit.width).toBe(100);
            expect(hit.height).toBe(100);
            expect(hit.ppm[0]).toBe(9);
            expect(browserScanCleanupRasterCache.stats().hits).toBe(hitsBefore + 1);
        } finally {
            browserScanCleanupRasterCache.invalidateByRef('browser://documents/cached-over-limit.pdf');
        }
    });
});

describe('stale OPFS Blob refresh on NotReadableError', () => {
    it('retries renderPageRaster once using refreshSource when worker returns NotReadableError without name in message', async () => {
        const { renderPageRaster } = await import('@app/platform/browser-api/browserScanCleanupJob');
        const staleBlob = new Blob([Uint8Array.of(1, 2, 3)]);
        const freshBlob = new Blob([Uint8Array.of(4, 5, 6)]);
        const refreshSource = vi.fn(async () => freshBlob);
        const notReadable = new Error('The requested file could not be read.');
        notReadable.name = 'NotReadableError';

        const retryHeader = new TextEncoder().encode('P6\n4 4\n255\n');
        const retryPpm = new Uint8Array(retryHeader.byteLength + 4 * 4 * 3);
        retryPpm.set(retryHeader);
        retryPpm.fill(128, retryHeader.byteLength);
        mocks.runBrowserPageOpsWorkerRequest.mockRejectedValueOnce(notReadable).mockResolvedValueOnce({
            data: retryPpm,
            report: renderedP6Report(4, 4),
        });

        const raster = await renderPageRaster(
            cast({
                ref: 'browser://documents/stale-refresh.pdf',
                revision: 'drt1:browser:stale-refresh:1',
                source: staleBlob,
                refreshSource,
                pageSizes: [],
                incompleteRasterPages: new Set(),
                pageOpsEngineSha256: null,
                rasterFacts: reduceScanCleanupRasterRows([]),
                annotatedPages: new Set(),
                pdf: {},
            }),
            makeRasterCachePageSize({ pageNumber: 1 }),
            300,
            4_000_000,
            new AbortController().signal,
        );

        expect(refreshSource).toHaveBeenCalledOnce();
        expect(mocks.runBrowserPageOpsWorkerRequest).toHaveBeenCalledTimes(2);
        expect(mocks.runBrowserPageOpsWorkerRequest.mock.calls[1]?.[1]).toMatchObject({ source: freshBlob });
        expect(raster.width).toBe(4);
        expect(raster.height).toBe(4);
    });

    it('binds openSource inspection and refreshSource strictly to the revision-pinned Blob through readableRevision(ref, {token})', async () => {
        const { browserDocumentStore } = await import('@app/platform/browserDocumentStore');
        const { requireDocumentRevisionToken } = await import('@contracts/documentRevision');
        const { borrowBrowserScanCleanupSource } = await import('@app/platform/browser-api/browserScanCleanupSources');
        const ref = 'browser://documents/refresh-bound.pdf';
        const token = requireDocumentRevisionToken('drt1:browser:refresh-bound:1');
        const instance = Symbol('entry');
        const pinnedBytes = new Uint8Array([0x25, 0x50, 0x44, 0x46]);
        const initialBlob = new Blob([pinnedBytes]);
        const refreshedBlob = new Blob([pinnedBytes]);

        const readableRevisionSpy = vi
            .spyOn(browserDocumentStore, 'readableRevision')
            .mockResolvedValueOnce({
                blob: initialBlob,
                token,
                byteRevision: 1,
                instance,
            })
            .mockResolvedValueOnce({
                blob: refreshedBlob,
                token,
                byteRevision: 1,
                instance,
            });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        const readSpy = vi.spyOn(browserDocumentStore, 'read');
        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({
            pageCount: 1,
            pages: [
                {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    userUnit: 1,
                    rasterUses: [],
                    rasterInventoryComplete: true,
                    hasAnnotations: false,
                },
            ],
        });
        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfDocument').mockResolvedValue(
            cast({
                loadingTask: { destroy: vi.fn(async () => undefined) },
            }),
        );

        const borrow = borrowBrowserScanCleanupSource(ref, token);
        try {
            const source = await borrow.opened;
            // Inspection reads bounded ranges directly from the revision-pinned Blob instead of buffering the whole file or calling store.read(ref).
            expect(readSpy).not.toHaveBeenCalled();
            expect(mocks.runBrowserPageOpsWorkerRequest.mock.calls[0]?.[0]).toBe('inspectScanCleanupPdf');
            expect(mocks.runBrowserPageOpsWorkerRequest.mock.calls[0]?.[1]).toMatchObject({
                source: initialBlob,
                pages: [],
                pageRange: { firstPage: 1, lastPage: 128 },
            });
            expect((mocks.runBrowserPageOpsWorkerRequest.mock.calls[0]?.[1] as { data: Uint8Array }).data.byteLength).toBe(0);
            readableRevisionSpy.mockClear();
            const refreshed = await source.refreshSource!();
            expect(readableRevisionSpy).toHaveBeenCalledWith(ref, { token });
            expect(refreshed).toBe(refreshedBlob);
            expect(source.source).toBe(refreshedBlob);
        } finally {
            borrow.release();
            vi.restoreAllMocks();
        }
    });

    it('gives equal-length revisions of one document separate page-ops sessions and closes only the released one', async () => {
        const { browserDocumentStore } = await import('@app/platform/browserDocumentStore');
        const { requireDocumentRevisionToken } = await import('@contracts/documentRevision');
        const { borrowBrowserScanCleanupSource } = await import('@app/platform/browser-api/browserScanCleanupSources');
        const ref = 'browser://documents/equal-length-revisions.pdf';
        const firstToken = requireDocumentRevisionToken('drt1:browser:equal-length:1');
        const secondToken = requireDocumentRevisionToken('drt1:browser:equal-length:2');
        // The engine recognizes a session by its source's length alone, so these two must never share one.
        const firstBlob = new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46, 1)]);
        const secondBlob = new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46, 2)]);
        expect(firstBlob.size).toBe(secondBlob.size);
        vi.spyOn(browserDocumentStore, 'readableRevision').mockImplementation(async (_ref, options) => ({
            blob: options?.token === firstToken ? firstBlob : secondBlob,
            token: options!.token!,
            byteRevision: 1,
            instance: Symbol('entry'),
        }));
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(async (_type: string, payload: { closeSession?: number }) =>
            payload.closeSession === undefined
                ? {
                      pageCount: 1,
                      pages: [
                          {
                              pageNumber: 1,
                              xPoints: 0,
                              yPoints: 0,
                              widthPoints: 612,
                              heightPoints: 792,
                              rotation: 0,
                              userUnit: 1,
                              rasterUses: [],
                              rasterInventoryComplete: true,
                              hasAnnotations: false,
                          },
                      ],
                  }
                : { pageCount: 0, pages: [] },
        );
        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfDocument').mockResolvedValue(cast({ loadingTask: { destroy: vi.fn(async () => undefined) } }));

        const firstBorrow = borrowBrowserScanCleanupSource(ref, firstToken);
        const secondBorrow = borrowBrowserScanCleanupSource(ref, secondToken);
        try {
            const first = await firstBorrow.opened;
            const second = await secondBorrow.opened;
            expect(first.sessionId).toEqual(expect.any(Number));
            expect(second.sessionId).toEqual(expect.any(Number));
            expect(second.sessionId).not.toBe(first.sessionId);
            const firstSession = first.sessionId;
            const closeCalls = () =>
                mocks.runBrowserPageOpsWorkerRequest.mock.calls.filter(
                    (call) => (call[1] as { closeSession?: number }).closeSession !== undefined,
                );
            expect(closeCalls()).toHaveLength(0);

            firstBorrow.release();
            await vi.waitFor(() => expect(closeCalls()).toHaveLength(1));
            expect((closeCalls()[0]![1] as { closeSession: number }).closeSession).toBe(firstSession);
            expect(first.sessionId).toBeUndefined();
            expect(second.sessionId).not.toBe(firstSession);
            expect(second.sessionId).toEqual(expect.any(Number));
        } finally {
            firstBorrow.release();
            secondBorrow.release();
            vi.restoreAllMocks();
        }
    });

    it('reduces per-window raster facts without retaining raw occurrence rows and preserves exact partial/full facts (S6)', async () => {
        const { browserDocumentStore } = await import('@app/platform/browserDocumentStore');
        const { requireDocumentRevisionToken } = await import('@contracts/documentRevision');
        const { selectScanCleanupPageRasterFacts } = await import('@evb/scan-cleanup/core/sourceRasterFacts');
        const { borrowBrowserScanCleanupSource } = await import('@app/platform/browser-api/browserScanCleanupSources');
        const ref = 'browser://documents/window-reduced-facts.pdf';
        const token = requireDocumentRevisionToken('drt1:browser:window-reduced-facts:1');
        const instance = Symbol('entry');
        const blob = new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]);

        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob,
            token,
            byteRevision: 1,
            instance,
        });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);

        const makePage = (pageNumber: number, withCompactMask: boolean, dpi: number) => ({
            pageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
            userUnit: 1,
            rasterUses: withCompactMask
                ? [
                      {
                          kind: 'image' as const,
                          widthPx: 850,
                          heightPx: 1100,
                          bitsPerComponent: 8,
                          objectNumber: 10,
                          xPpi: 100,
                          yPpi: 100,
                      },
                      {
                          kind: 'image' as const,
                          widthPx: 2550,
                          heightPx: 3300,
                          bitsPerComponent: 8,
                          objectNumber: 11,
                          xPpi: dpi,
                          yPpi: dpi,
                      },
                      {
                          kind: 'smask' as const,
                          widthPx: 2550,
                          heightPx: 3300,
                          bitsPerComponent: 1,
                          objectNumber: 11,
                          xPpi: dpi,
                          yPpi: dpi,
                      },
                  ]
                : [
                      {
                          kind: 'image' as const,
                          widthPx: 1700,
                          heightPx: 2200,
                          bitsPerComponent: 8,
                          objectNumber: 20,
                          xPpi: dpi,
                          yPpi: dpi,
                      },
                  ],
            rasterInventoryComplete: true,
            hasAnnotations: false,
        });

        mocks.runBrowserPageOpsWorkerRequest
            .mockResolvedValueOnce({
                pageCount: 130,
                pages: Array.from({ length: 128 }, (_, i) => makePage(i + 1, i === 0, i === 0 ? 300 : 200)),
            })
            .mockResolvedValueOnce({
                pageCount: 130,
                pages: [makePage(129, true, 400), makePage(130, false, 150)],
            })
            .mockResolvedValueOnce({ pageCount: 0, pages: [] });

        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfDocument').mockResolvedValue(
            cast({
                loadingTask: { destroy: vi.fn(async () => undefined) },
            }),
        );

        const borrow = borrowBrowserScanCleanupSource(ref, token);
        try {
            const source = await borrow.opened;
            expect('rasterRows' in source).toBe(false);
            expect(source.rasterFacts.documentDpi).toBe(400);
            expect(source.rasterFacts.rasterByPage.size).toBe(130);
            expect(source.rasterFacts.rasterByPage.get(1)).toMatchObject({
                dpi: 300,
                hasBilevelLayer: true,
                hasDominantBilevelLayer: true,
                backgroundDpi: 100,
            });
            expect(source.rasterFacts.rasterByPage.get(129)).toMatchObject({
                dpi: 400,
                hasBilevelLayer: true,
                hasDominantBilevelLayer: true,
                backgroundDpi: 100,
            });
            const partial = selectScanCleanupPageRasterFacts(source.rasterFacts, (page) => page === 2 || page === 130);
            expect(partial.documentDpi).toBe(200);
            expect([...partial.rasterByPage.keys()].sort((a, b) => a - b)).toEqual([2, 130]);
        } finally {
            borrow.release();
            vi.restoreAllMocks();
        }
    });
});
