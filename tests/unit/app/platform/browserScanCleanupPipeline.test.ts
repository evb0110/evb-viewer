import {beforeEach, describe, expect, it, vi} from 'vitest';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createRequestId} from '@contracts/shared';
import type {IScanCleanupWasmAnalyzeResult} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import type {TScanCleanupProgress} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {WasmAnalysisPageV3} from '@contracts/scan-cleanup/nativeWire.generated';
import {reduceScanCleanupRasterRows} from '@evb/scan-cleanup/core/sourceRasterFacts';
import type {IPdfPageSize} from '@evb/scan-cleanup/core/types';
import {
    buildScanCleanupRasterCacheKey,
    createBrowserScanCleanupRasterCache,
    isCacheableScanCleanupRaster,
    scanCleanupRasterCacheBudgetBytes,
} from '@app/platform/browser-api/browserScanCleanupRasterCache';
import {cast} from '@tests/helpers/cast';
import {BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS} from '@contracts/browserPageOpsWorker';
import {BrowserPageOpsWorkerUnavailableError} from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';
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
                    {index: 0, view: 'primary', rerun: false},
                    {index: 1, view: 'primary', rerun: false},
                ],
            },
            'out-of-range page index 1',
        ],
        [{kind: 'analyze', jobs: [{index: 0, view: 'alternate', rerun: false}]}, 'has no alternate view'],
        [{kind: 'finished', pages: []}, '0 finished pages for 1 inputs'],
    ])('rejects a malformed analysis step before asking the caller for pixels (%j)', async (result, error) => {
        const {runBrowserScanCleanupAnalysis} = await import('@app/platform/browser-api/browserScanCleanupJob');
        const estimatePixels = vi.fn(() => 100);
        const rasterize = vi.fn(async () => new Uint8Array([1, 2, 3]));
        mocks.runBrowserScanCleanupWorkerRequest.mockResolvedValueOnce({status: 'ok', result});

        await expect(
            runBrowserScanCleanupAnalysis({
                pages: [cast<WasmAnalysisPageV3>({sourcePageIndex: 0, options: {}})],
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

    it('emits onAnalyzed out-of-order as soon as page 2 finishes while page 1 is still analyzing', async () => {
        const {runBrowserScanCleanupAnalysis} = await import('@app/platform/browser-api/browserScanCleanupJob');
        const page1Gate = Promise.withResolvers<IScanCleanupWasmAnalyzeResult>();
        const page2Gate = Promise.withResolvers<IScanCleanupWasmAnalyzeResult>();
        let planCalls = 0;

        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(async (type: string, payload: {page?: {sourcePageIndex?: number}}) => {
            if (type === 'plan-analysis') {
                planCalls += 1;
                if (planCalls === 1) {
                    return {
                        status: 'ok',
                        result: {
                            kind: 'analyze',
                            jobs: [
                                {index: 0, view: 'primary', rerun: false},
                                {index: 1, view: 'primary', rerun: false},
                            ],
                        },
                    };
                }
                return {
                    status: 'ok',
                    result: {
                        kind: 'finished',
                        pages: [makeAnalyzeResult(0), makeAnalyzeResult(1)],
                    },
                };
            }
            const result = payload.page?.sourcePageIndex === 0 ? await page1Gate.promise : await page2Gate.promise;
            return {status: 'ok', result};
        });

        const makeAnalyzeResult = (sourcePageIndex: number): IScanCleanupWasmAnalyzeResult =>
            cast<IScanCleanupWasmAnalyzeResult>({
                pageMetadata: {
                    pageNumber: sourcePageIndex + 1,
                    canvasScope: 'page',
                    layoutClassification: 'single-uncut-page',
                    layoutConfidence: 0.9,
                    cutterXPx: null,
                    rotationDegrees: 0,
                    excluded: false,
                    blankOutputsSkipped: 0,
                    outputCount: 1,
                    tier1Verdict: 'single-uncut-page',
                    reconciled: false,
                    clusterAgreement: 0,
                },
                pageMetadataJson: JSON.stringify({sourcePageIndex}),
                reconciliation: null,
            });

        const analyzedIndices: number[] = [];
        const completedRecords: Array<{
            index: number;
            pageMetadataJson: string;
        }> = [];
        const firstCallbackGate = Promise.withResolvers<void>();
        let activeCallbacks = 0;
        let maxConcurrentCallbacks = 0;
        const analysis = runBrowserScanCleanupAnalysis({
            pages: [{sourcePageIndex: 0, options: {}} as WasmAnalysisPageV3, {sourcePageIndex: 1, options: {}} as WasmAnalysisPageV3],
            canvasScope: 'page',
            renderMode: 'preview',
            signal: new AbortController().signal,
            estimatePixels: () => 100,
            rasterize: async () => new Uint8Array([1, 2, 3]),
            onAnalyzed: async (job, result) => {
                activeCallbacks += 1;
                maxConcurrentCallbacks = Math.max(maxConcurrentCallbacks, activeCallbacks);
                try {
                    analyzedIndices.push(job.index);
                    if (job.index === 1) {
                        await firstCallbackGate.promise;
                    }
                    completedRecords.push({
                        index: job.index,
                        pageMetadataJson: result.pageMetadataJson,
                    });
                } finally {
                    activeCallbacks -= 1;
                }
            },
        });

        page2Gate.resolve(makeAnalyzeResult(1));
        await vi.waitFor(() => expect(analyzedIndices).toEqual([1]));

        // Page 1 completes while page 2's async onAnalyzed is still in flight;
        // notifications must serialize without overlapping.
        page1Gate.resolve(makeAnalyzeResult(0));
        await Promise.resolve();
        await Promise.resolve();
        expect(analyzedIndices).toEqual([1]);

        firstCallbackGate.resolve();
        await analysis;
        expect(analyzedIndices).toEqual([1, 0]);
        expect(maxConcurrentCallbacks).toBe(1);
        expect(completedRecords).toEqual([
            {
                index: 1,
                pageMetadataJson: '{"sourcePageIndex":1}',
            },
            {
                index: 0,
                pageMetadataJson: '{"sourcePageIndex":0}',
            },
        ]);
    });

    it('runs per-page combinePdfs in parallel during produce, emits out-of-order progress and rasterizedUnits, and emits assembling before merge', async () => {
        const {runBrowserScanCleanupConversion} = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
        const combineStarted: string[] = [];
        const page1CombineGate = Promise.withResolvers<{data: Uint8Array}>();
        const page2CombineGate = Promise.withResolvers<{data: Uint8Array}>();
        const appended: Uint8Array[] = [];
        const progressEvents: TScanCleanupProgress[] = [];
        let stageAtMerge: TScanCleanupProgress['stage'] | undefined;

        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(
            async (type: string, _payload: unknown, opts?: {onEngineIdentity?: (sha: string) => void}) => {
                opts?.onEngineIdentity?.('page-ops-sha');
                if (type === 'renderScanCleanupRaster') {
                    const header = new TextEncoder().encode('P6\n10 10\n255\n');
                    const ppm = new Uint8Array(header.byteLength + 10 * 10 * 3);
                    ppm.set(header);
                    return {
                        data: ppm,
                        report: renderedP6Report(10, 10),
                    };
                }
                if (type === 'ocrTextVisibility') {
                    return {pages: []};
                }
                if (type === 'overlayTextFile') {
                    return {
                        status: 'written',
                        appendedTo: 0,
                        length: 2,
                        pageCount: 2,
                        data: new Uint8Array([9, 9]),
                        report: {accessibilityTagsRemoved: false, textOmittedSourcePages: []},
                    };
                }
                return {status: 'failed', error: {code: 'unsupported', message: 'unused'}};
            },
        );

        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(
            async (
                _type: string,
                payload: {page: {sourcePageIndex: number}},
                _signal: AbortSignal,
                onIdentity?: (sha: string, role: 'scanCleanup') => void,
            ) => {
                onIdentity?.('scan-cleanup-sha', 'scanCleanup');
                const pageNumber = payload.page.sourcePageIndex + 1;
                return {
                    status: 'ok',
                    result: {
                        pageMetadata: {
                            pageNumber,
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
                                    contentBox: {x: 0, y: 0, width: 10, height: 10},
                                },
                                planes: [
                                    {
                                        role: 'composite',
                                        encoding: 'png',
                                        width: 10,
                                        height: 10,
                                        data: new Uint8Array([pageNumber]),
                                    },
                                ],
                            },
                        ],
                    },
                };
            },
        );

        mocks.runBrowserPdfCombineWorkerRequest.mockImplementation(
            async (
                _type: string,
                payload: {inputs: Array<{fileName: string}>},
                _signal: AbortSignal,
                opts?: {onEngineIdentity?: (sha: string) => void},
            ) => {
                opts?.onEngineIdentity?.('combine-sha');
                const name = payload.inputs[0]!.fileName;
                combineStarted.push(name);
                return name.startsWith('p1-') ? page1CombineGate.promise : page2CombineGate.promise;
            },
        );

        mocks.createOrderedPdfMerge.mockReturnValue({
            append: (bytes: Uint8Array) => appended.push(bytes),
            get count() {
                return appended.length;
            },
            mergeInto: async () => {
                stageAtMerge = progressEvents.at(-1)?.stage;
                return new Uint8Array([9, 9]);
            },
        });
        mocks.sha256PdfSourceFile.mockResolvedValueOnce({sha256: 'a'.repeat(64), byteLength: 4});
        mocks.runBrowserQpdfCommand.mockResolvedValue({
            exitCode: 0,
            stdout: '',
            stderr: '',
            output: null,
        });

        const conversion = runBrowserScanCleanupConversion({
            request: {
                sourcePdfPath: '/source/two-pages.pdf',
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
                    marginsMm: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                    despeckle: true,
                    skipBlankPages: false,
                    pageOverrides: {},
                },
            },
            source: {
                ref: '/source/two-pages.pdf',
                revision: 'rev-1',
                pageSizes: [
                    {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100, rotation: 0},
                    {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100, rotation: 0},
                ],
                pageOpsEngineSha256: 'page-ops-sha',
                incompleteRasterPages: new Set(),
                rasterFacts: reduceScanCleanupRasterRows([]),
                annotatedPages: new Set(),
                source: new Blob([new Uint8Array([37, 80, 68, 70])]),
                pdf: {} as never,
            },
            readSource: async () => new Uint8Array([37, 80, 68, 70]),
            signal: new AbortController().signal,
            onProgress: (progress) => progressEvents.push(progress),
        });

        // Both pages enter combinePdfs concurrently before either finishes.
        await vi.waitFor(() => expect(combineStarted).toHaveLength(2));
        expect(progressEvents.some((event) => event.stage === 'rendering' && (event.rasterizedUnits ?? 0) === 2)).toBe(true);

        // Page 2 finishes combinePdfs first and reports out-of-order progress immediately.
        page2CombineGate.resolve({data: new Uint8Array([22])});
        await vi.waitFor(() =>
            expect(
                progressEvents.some(
                    (event) => event.stage === 'rendering' && event.completedUnits === 1 && event.completedPageNumbers?.includes(2),
                ),
            ).toBe(true),
        );

        page1CombineGate.resolve({data: new Uint8Array([11])});
        await (await conversion).release();

        // Pages still assemble into the output PDF in strict document order.
        expect(appended).toEqual([new Uint8Array([11]), new Uint8Array([22])]);
        // Assembling is emitted before the drawn pages are merged.
        expect(stageAtMerge).toBe('assembling');
    });

    it('hands the assembled target and source revision to the range overlay and validates its Blob with qpdf', async () => {
        const {runBrowserScanCleanupConversion} = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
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
            return {sha256: expectedSha256, byteLength: blob.size};
        });
        const assembledBytes = new Uint8Array([1, 2, 3, 4]);
        const overlaidBytes = new Uint8Array([5, 6, 7, 8, 9]);

        const sourceBlob = new Blob([sourceBytes]);
        const sourceArrayBuffer = vi.spyOn(sourceBlob, 'arrayBuffer');
        const inspectedBlobs: unknown[] = [];

        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(
            async (
                type: string,
                payload: {source?: Blob; target?: Blob; output?: string | null; instructions?: {provenanceStampHex?: string}},
                opts?: {onEngineIdentity?: (sha: string) => void},
            ) => {
                opts?.onEngineIdentity?.('page-ops-sha');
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
                    return {pages: []};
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
                        report: {accessibilityTagsRemoved: false, textOmittedSourcePages: []},
                    };
                }
                return {status: 'failed', error: {code: 'unsupported', message: 'unused'}};
            },
        );
        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(
            async (
                _type: string,
                payload: {page: {sourcePageIndex: number}},
                _signal: AbortSignal,
                onIdentity?: (sha: string, role: 'scanCleanup') => void,
            ) => {
                onIdentity?.('scan-cleanup-sha', 'scanCleanup');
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
                                    contentBox: {x: 0, y: 0, width: 10, height: 10},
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
            async (_type: string, _payload: unknown, _signal: AbortSignal, opts?: {onEngineIdentity?: (sha: string) => void}) => {
                opts?.onEngineIdentity?.('combine-sha');
                events.push('combinePdfs');
                return {data: new Uint8Array([10, 11])};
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
                    marginsMm: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                    despeckle: true,
                    skipBlankPages: false,
                    pageOverrides: {},
                },
            },
            source: {
                ref: '/source/deferred.pdf',
                revision: 'rev-deferred',
                pageSizes: [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100, rotation: 0}],
                pageOpsEngineSha256: 'page-ops-sha',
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

    it('uses the original Blob for Lossless split when only the range hash fails', async () => {
        const {runBrowserScanCleanupConversion} = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
        const sourceBytes = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37, 0x0a, 0x4c]);
        const expectedSha256 = Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', sourceBytes)), (byte) =>
            byte.toString(16).padStart(2, '0'),
        ).join('');
        const splitBytes = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x6f, 0x75, 0x74]);
        const events: string[] = [];
        let planCalls = 0;
        const readSource = vi.fn(async () => {
            events.push('readSource');
            return sourceBytes;
        });

        const sourceBlob = new Blob([sourceBytes]);
        const sourceArrayBuffer = vi.spyOn(sourceBlob, 'arrayBuffer');
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(
            async (
                type: string,
                payload: {source?: Blob; output?: string | null; instructions?: {provenanceStampHex?: string}},
                opts?: {onEngineIdentity?: (sha: string) => void},
            ) => {
                opts?.onEngineIdentity?.('page-ops-sha');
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
                if (type === 'splitPagesFile') {
                    events.push(type);
                    expect(payload.source).toBe(sourceBlob);
                    expect(payload.output).toBeNull();
                    const stampJson = Buffer.from(payload.instructions?.provenanceStampHex ?? '', 'hex').toString('utf8');
                    expect(stampJson).toContain(expectedSha256);
                    return {
                        status: 'written',
                        appendedTo: 0,
                        length: splitBytes.byteLength,
                        pageCount: 1,
                        data: splitBytes,
                        report: {accessibilityTagsRemoved: false, textOmittedSourcePages: []},
                    };
                }
                return {status: 'failed', error: {code: 'unsupported', message: 'unused'}};
            },
        );
        const analyzedMetadata = {
            pageNumber: 1,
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
            outputs: [
                {
                    half: 'full',
                    pdfPlacement: {
                        cropRect: {x: 0, y: 0, width: 100, height: 100},
                        contentScaled: false,
                    },
                },
            ],
        };
        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(
            async (type: string, _payload: unknown, _signal: AbortSignal, onIdentity?: (sha: string, role: 'scanCleanup') => void) => {
                onIdentity?.('scan-cleanup-sha', 'scanCleanup');
                if (type === 'plan-analysis') {
                    planCalls += 1;
                    if (planCalls === 1) {
                        return {
                            status: 'ok',
                            result: {
                                kind: 'analyze',
                                jobs: [{index: 0, view: 'primary', rerun: false}],
                            },
                        };
                    }
                    return {
                        status: 'ok',
                        result: {
                            kind: 'finished',
                            pages: [{pageMetadata: analyzedMetadata, pageMetadataJson: JSON.stringify(analyzedMetadata)}],
                        },
                    };
                }
                events.push('analyzePage');
                return {
                    status: 'ok',
                    result: {
                        pageMetadata: analyzedMetadata,
                        pageMetadataJson: JSON.stringify(analyzedMetadata),
                        reconciliation: null,
                    },
                };
            },
        );
        mocks.runBrowserQpdfCommand.mockImplementation(async (_command: string, input: unknown) => {
            events.push('qpdfCheck');
            expect(input).toBeInstanceOf(Blob);
            expect(new Uint8Array(await (input as Blob).arrayBuffer())).toEqual(splitBytes);
            return {exitCode: 0, stdout: '', stderr: '', output: null};
        });

        mocks.sha256PdfSourceFile.mockRejectedValueOnce(
            new BrowserPageOpsWorkerUnavailableError('The browser page operation sha256SourceFile requires a worker'),
        );
        const result = await runBrowserScanCleanupConversion({
            request: {
                sourcePdfPath: '/source/lossless.pdf',
                outputPdfPath: '',
                options: {
                    preserveOriginalQuality: true,
                    layoutMode: 'auto',
                    outputMode: 'auto',
                    readingOrder: 'ltr',
                    thickness: 0,
                    crop: true,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    marginsMm: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                    despeckle: true,
                    skipBlankPages: false,
                    pageOverrides: {},
                },
            },
            source: {
                ref: '/source/lossless.pdf',
                revision: 'rev-lossless',
                pageSizes: [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100, rotation: 0}],
                pageOpsEngineSha256: 'page-ops-sha',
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

        expect(readSource).toHaveBeenCalledOnce();
        expect(sourceArrayBuffer).not.toHaveBeenCalled();
        expect(events).toEqual(['renderRaster', 'analyzePage', 'readSource', 'splitPagesFile', 'qpdfCheck']);
        // The stamp hash falls back to WebCrypto over the bytes in hand when the worker cannot hash.
        expect(mocks.sha256PdfSourceFile).toHaveBeenCalledOnce();
        expect(result.pdf).toBeInstanceOf(Blob);
        expect(new Uint8Array(await result.pdf.arrayBuffer())).toEqual(splitBytes);
        await result.release();
    });

    it('preserves base.source.ppm across base preview and mixed detail fallback while avoiding redundant raster copies', async () => {
        const {renderBrowserScanCleanupWorkspacePreview} = await import('@app/platform/browser-api/browserScanCleanupJob');
        const renderedByDpi = new Map<number, Uint8Array>();
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(
            async (type: string, payload: {request?: {dpi?: number}}, opts?: {onEngineIdentity?: (sha: string) => void}) => {
                opts?.onEngineIdentity?.('page-ops-sha');
                if (type === 'renderScanCleanupRaster') {
                    const dpi = payload.request?.dpi ?? 150;
                    const header = new TextEncoder().encode('P6\n8 8\n255\n');
                    const ppm = new Uint8Array(header.byteLength + 8 * 8 * 3);
                    ppm.set(header);
                    ppm.fill(dpi & 0xff, header.byteLength);
                    renderedByDpi.set(dpi, ppm);
                    return {
                        data: ppm,
                        report: renderedP6Report(8, 8),
                    };
                }
                return {status: 'failed', error: {code: 'unsupported', message: 'unused'}};
            },
        );
        const transferredInputs: Uint8Array[] = [];
        mocks.runBrowserScanCleanupWorkerRequest.mockImplementation(
            async (type: string, payload: {ppm?: Uint8Array; input?: Uint8Array; analysisPlane?: {raster?: Uint8Array}}) => {
                if (type === 'encode-png') {
                    transferredInputs.push(payload.ppm!);
                    return {png: new Uint8Array([0x89, 0x50, 0x4e, 0x47])};
                }
                if (type === 'render-preview') {
                    transferredInputs.push(payload.input!);
                    if (payload.analysisPlane?.raster) {
                        transferredInputs.push(payload.analysisPlane.raster);
                    }
                    const rect = {xPx: 0, yPx: 0, widthPx: 8, heightPx: 8};
                    const appliedMargins = {leftPx: 0, topPx: 0, rightPx: 0, bottomPx: 0};
                    return {
                        status: 'ok',
                        result: {
                            pageMetadataJson: JSON.stringify({
                                version: 3,
                                sourcePageIndex: 0,
                                layoutClassification: 'single-uncut-page',
                                layoutConfidence: 0.9,
                                cutterXPx: null,
                                rotationDegrees: 0,
                                canvasScope: 'page',
                                excluded: false,
                                blankOutputsSkipped: 0,
                                outputCount: 1,
                                outputs: [
                                    {
                                        half: 'full',
                                        sourceRegion: rect,
                                        contentBox: null,
                                        cropRect: rect,
                                        appliedMargins,
                                        inputWidthPx: 8,
                                        inputHeightPx: 8,
                                    },
                                ],
                                tier1Verdict: 'single-uncut-page',
                                reconciled: false,
                                clusterAgreement: 0,
                            }),
                            outputs: [
                                {
                                    metadataJson: JSON.stringify({
                                        version: 3,
                                        sourcePageIndex: 0,
                                        half: 'full',
                                        layoutClassification: 'single-uncut-page',
                                        layoutConfidence: 0.9,
                                        cutterXPx: null,
                                        sourceRegion: rect,
                                        contentBox: null,
                                        cropRect: rect,
                                        appliedMargins,
                                        outputWidthPx: 8,
                                        outputHeightPx: 8,
                                        canvasWidthPx: 8,
                                        canvasHeightPx: 8,
                                        foldClipLeftPx: 0,
                                        foldClipRightPx: 0,
                                        inputWidthPx: 8,
                                        inputHeightPx: 8,
                                        skewApplied: false,
                                        placementOffsetXPx: 0,
                                        placementOffsetYPx: 0,
                                        forwardTransform: null,
                                        inverseTransform: null,
                                        dewarpModel: null,
                                        dewarpMapping: null,
                                        rotationDegrees: 0,
                                        canvasScope: 'page',
                                        resamplePasses: 0,
                                        warnings: [],
                                        warningEvents: [],
                                        outputMode: 'mixed',
                                        renderDpi: 150,
                                        bilevelWritten: false,
                                        layeredWritten: false,
                                    }),
                                    plane: {
                                        role: 'composite',
                                        encoding: 'png',
                                        width: 8,
                                        height: 8,
                                        data: new Uint8Array([1, 2, 3]),
                                    },
                                },
                            ],
                        },
                    };
                }
                throw new Error(`Unexpected scan cleanup worker request: ${type}`);
            },
        );

        const source = cast<import('@app/platform/browser-api/browserScanCleanupJob').IBrowserScanCleanupSource>({
            ref: 'browser://documents/preview-ownership.pdf',
            revision: 'drt1:browser:preview-ownership:1',
            pageSizes: [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0, renderBox: 'cropbox'}],
            incompleteRasterPages: new Set(),
            pageOpsEngineSha256: 'page-ops-sha',
            rasterFacts: reduceScanCleanupRasterRows([]),
            annotatedPages: new Set(),
            source: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]),
            pdf: {},
        });
        const baseOptions = {
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'mixed' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: false,
            pageAlignment: 'top-center' as const,
            marginsMm: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {},
        };

        const basePreview = await renderBrowserScanCleanupWorkspacePreview({
            request: {
                ownerId: 'owner-1',
                sourcePdfPath: source.ref,
                documentRevision: source.revision,
                requestId: createRequestId('req-base'),
                pageNumber: requirePageNumber(1),
                options: baseOptions,
            },
            source,
            signal: new AbortController().signal,
            base: null,
            emitRaw: () => undefined,
        });
        expect(basePreview.base).not.toBeNull();
        // Base preview keeps base.source.ppm unshared with the worker transfer payload.
        expect(transferredInputs).not.toContain(basePreview.base!.source.ppm);

        // Detail fallback (mixed mode) renders a fresh high-DPI raster and transfers it directly
        // without copying, while keeping base.source.ppm untouched.
        transferredInputs.length = 0;
        renderedByDpi.clear();
        await renderBrowserScanCleanupWorkspacePreview({
            request: {
                ownerId: 'owner-1',
                sourcePdfPath: source.ref,
                documentRevision: source.revision,
                requestId: createRequestId('req-detail'),
                pageNumber: requirePageNumber(1),
                options: baseOptions,
                detail: {
                    basePreviewId: 'base-1',
                    outputMode: 'mixed',
                    viewports: {
                        full: {
                            xNormalized: 0.25,
                            yNormalized: 0.25,
                            widthNormalized: 0.25,
                            heightNormalized: 0.25,
                            rotationDegrees: 0,
                        },
                    },
                },
            },
            source,
            signal: new AbortController().signal,
            base: basePreview.base,
            emitRaw: () => undefined,
        });
        expect(transferredInputs).not.toContain(basePreview.base!.source.ppm);
        expect(basePreview.base!.source.ppm.byteLength).toBeGreaterThan(0);
        // Fresh high-DPI detail raster was transferred directly without cloning.
        const detailRaster = [...renderedByDpi.entries()].find(([dpi]) => dpi > 150)?.[1];
        expect(detailRaster).toBeDefined();
        expect(transferredInputs).toContain(detailRaster);
    });

    it('answers an A4 mixed fallback detail from a 300-DPI base without rendering below it', async () => {
        const {renderBrowserScanCleanupWorkspacePreview} = await import('@app/platform/browser-api/browserScanCleanupJob');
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
            raw: {width: 1240, height: 1754, dpi: 150},
            source: {ppm: new Uint8Array(1), width: 2480, height: 3508, dpi: 300},
            sourceDpiCandidate: undefined,
            sourceRasterDetected: false,
            outputMode: 'mixed',
            outputs: {},
            metadataJsonByHalf: {},
            cleanedByHalf: {},
            pageMetadata: {layoutClassification: 'single-uncut-page'},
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
                    marginsMm: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                    despeckle: true,
                    skipBlankPages: false,
                    pageOverrides: {},
                },
                detail: {
                    basePreviewId: 'base-a4',
                    outputMode: 'mixed',
                    viewports: {
                        full: {xNormalized: 0.25, yNormalized: 0.25, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0},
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
            result: {pageNumber: 1, totalPages: 1, rawWidthPx: 1240, rawHeightPx: 1754, pageMetadata: base.pageMetadata, outputs: []},
            base: null,
        });
        expect(mocks.runBrowserPageOpsWorkerRequest).not.toHaveBeenCalled();
        expect(mocks.runBrowserScanCleanupWorkerRequest).not.toHaveBeenCalled();
    });

    it('accepts worker P6 PPM rasters zero-copy on the main thread and rejects mismatched payloads', async () => {
        const {renderPageRaster} = await import('@app/platform/browser-api/browserScanCleanupJob');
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
            makeRasterCachePageSize({pageNumber: 1}),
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
        expect(v.safeParse(schema, {data: workerPpm, report: renderedP6Report(4, 3)}).success).toBe(true);
        expect(v.safeParse(schema, {data: corruptHeader, report: renderedP6Report(4, 3)}).success).toBe(false);
        expect(v.safeParse(schema, {data: workerPpm.subarray(1), report: renderedP6Report(4, 3)}).success).toBe(false);
        expect(
            v.safeParse(schema, {
                data: new Uint8Array(0),
                report: {status: 'unsupported', unsupported: 'page has vector content', reason: 'page has vector content'},
            }).success,
        ).toBe(true);
        expect(
            v.safeParse(schema, {
                data: workerPpm,
                report: {status: 'unsupported', unsupported: 'page has vector content', reason: 'page has vector content'},
            }).success,
        ).toBe(false);
    });
});

describe('range-backed scan raster routing', () => {
    it('asks op 48 for the page over the revision Blob and its pinned session, and leaves unsupported and near pages to PDF.js', async () => {
        const {renderPageRaster} = await import('@app/platform/browser-api/browserScanCleanupJob');
        const blob = new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]);
        const getPage = vi.fn(async () => {
            throw new Error('painted by PDF.js');
        });
        let sessionId: number | undefined = 7;
        const source = cast<import('@app/platform/browser-api/browserScanCleanupJob').IBrowserScanCleanupSource>({
            ref: 'browser://documents/op48-routing.pdf',
            revision: 'drt1:browser:op48-routing:1',
            source: blob,
            get sessionId() {
                return sessionId;
            },
            pageSizes: [],
            incompleteRasterPages: new Set(),
            pageOpsEngineSha256: null,
            rasterFacts: reduceScanCleanupRasterRows([]),
            annotatedPages: new Set(),
            pdf: {getPage},
        });
        const header = new TextEncoder().encode('P6\n4 3\n255\n');
        const ppm = new Uint8Array(header.byteLength + 4 * 3 * 3);
        ppm.set(header);
        const render = () =>
            renderPageRaster(source, makeRasterCachePageSize({pageNumber: 2}), 300, 4_000_000, new AbortController().signal);

        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({data: ppm, report: renderedP6Report(4, 3)});
        expect((await render()).ppm).toBe(ppm);
        expect(mocks.runBrowserPageOpsWorkerRequest).toHaveBeenLastCalledWith(
            'renderScanCleanupRaster',
            {source: blob, sessionId: 7, request: {pageNumber: 2, dpi: 300, renderBox: 'cropBox', maxPixels: 4_000_000}},
            expect.objectContaining({requireWorker: true}),
        );

        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({
            data: new Uint8Array(0),
            report: {status: 'unsupported', unsupported: 'page has vector content', reason: 'page has vector content'},
        });
        await expect(render()).rejects.toThrow('painted by PDF.js');
        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({data: ppm, report: {...renderedP6Report(4, 3), compatibility: 'near'}});
        await expect(render()).rejects.toThrow('painted by PDF.js');
        expect(getPage).toHaveBeenCalledTimes(2);

        // A closed session is not named again: the engine parses the page's source for this one request.
        sessionId = undefined;
        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({data: ppm, report: renderedP6Report(4, 3)});
        await render();
        expect(mocks.runBrowserPageOpsWorkerRequest.mock.lastCall?.[1]).toEqual({
            source: blob,
            request: {pageNumber: 2, dpi: 300, renderBox: 'cropBox', maxPixels: 4_000_000},
        });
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
    it('sizes the byte budget from deviceMemory (64 MiB <=4 GiB, 128 MiB >4 GiB)', () => {
        expect(scanCleanupRasterCacheBudgetBytes(2)).toBe(64 * 1024 * 1024);
        expect(scanCleanupRasterCacheBudgetBytes(4)).toBe(64 * 1024 * 1024);
        expect(scanCleanupRasterCacheBudgetBytes(undefined)).toBe(64 * 1024 * 1024);
        expect(scanCleanupRasterCacheBudgetBytes(8)).toBe(128 * 1024 * 1024);
    });

    it('caches full-page rasters at <=150 DPI and skips cropped regions or high-DPI conversion renders', () => {
        expect(isCacheableScanCleanupRaster(150, undefined)).toBe(true);
        expect(isCacheableScanCleanupRaster(72, undefined)).toBe(true);
        expect(isCacheableScanCleanupRaster(300, undefined)).toBe(false);
        expect(isCacheableScanCleanupRaster(150, {x: 0, y: 0, width: 100, height: 100})).toBe(false);
    });

    it('clones buffers on put and get, replays pageOpsEngineSha256, and evicts in LRU order', () => {
        const cache = createBrowserScanCleanupRasterCache(128);
        const key1 = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({pageNumber: 1}),
            dpi: 150,
        });
        const key2 = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({pageNumber: 2}),
            dpi: 150,
        });
        const key3 = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({pageNumber: 3}),
            dpi: 150,
        });

        const input1 = makeCachedRaster(11, 64);
        cache.set(key1, input1, 'sha-pageops-1');
        input1.ppm.fill(0);

        cache.set(key2, makeCachedRaster(22, 64), 'sha-pageops-1');
        expect(cache.stats()).toMatchObject({entries: 2, bytes: 128});

        const hit1 = cache.get(key1);
        expect(hit1?.pageOpsEngineSha256).toBe('sha-pageops-1');
        expect(hit1?.raster.ppm[0]).toBe(11);
        hit1?.raster.ppm.fill(99);
        expect(cache.get(key1)?.raster.ppm[0]).toBe(11);

        cache.set(key3, makeCachedRaster(33, 64), 'sha-pageops-2');
        expect(cache.get(key2)).toBeNull();
        expect(cache.get(key1)?.raster.ppm[0]).toBe(11);
        expect(cache.get(key3)?.raster.ppm[0]).toBe(33);
        expect(cache.stats()).toMatchObject({entries: 2, bytes: 128});
    });

    it('invalidates cleanly on revision, rotation, DPI, or document ref changes', () => {
        const cache = createBrowserScanCleanupRasterCache(1024);
        const base = makeRasterCachePageSize({pageNumber: 1, rotation: 0});
        const rev1Key = buildScanCleanupRasterCacheKey({ref: 'browser://doc/1', revision: 'rev-1', pageSize: base, dpi: 150});
        const rev2Key = buildScanCleanupRasterCacheKey({ref: 'browser://doc/1', revision: 'rev-2', pageSize: base, dpi: 150});
        const rotatedKey = buildScanCleanupRasterCacheKey({
            ref: 'browser://doc/1',
            revision: 'rev-1',
            pageSize: makeRasterCachePageSize({pageNumber: 1, rotation: 90}),
            dpi: 150,
        });
        const otherDocKey = buildScanCleanupRasterCacheKey({ref: 'browser://doc/2', revision: 'rev-1', pageSize: base, dpi: 150});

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
});

describe('stale OPFS Blob refresh on NotReadableError', () => {
    it('retries renderPageRaster once using refreshSource when worker returns NotReadableError without name in message', async () => {
        const {renderPageRaster} = await import('@app/platform/browser-api/browserScanCleanupJob');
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
            makeRasterCachePageSize({pageNumber: 1}),
            300,
            4_000_000,
            new AbortController().signal,
        );

        expect(refreshSource).toHaveBeenCalledOnce();
        expect(mocks.runBrowserPageOpsWorkerRequest).toHaveBeenCalledTimes(2);
        expect(mocks.runBrowserPageOpsWorkerRequest.mock.calls[1]?.[1]).toMatchObject({source: freshBlob});
        expect(raster.width).toBe(4);
        expect(raster.height).toBe(4);
    });

    it('binds openSource inspection and refreshSource strictly to the revision-pinned Blob through readableRevision(ref, {token})', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const {borrowBrowserScanCleanupSource} = await import('@app/platform/browser-api/browserScanCleanupSources');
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
        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfjsDocument').mockResolvedValue(
            cast({
                loadingTask: {destroy: vi.fn(async () => undefined)},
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
                pageRange: {firstPage: 1, lastPage: 128},
            });
            expect((mocks.runBrowserPageOpsWorkerRequest.mock.calls[0]?.[1] as {data: Uint8Array}).data.byteLength).toBe(0);
            readableRevisionSpy.mockClear();
            const refreshed = await source.refreshSource!();
            expect(readableRevisionSpy).toHaveBeenCalledWith(ref, {token});
            expect(refreshed).toBe(refreshedBlob);
            expect(source.source).toBe(refreshedBlob);
        } finally {
            borrow.release();
            vi.restoreAllMocks();
        }
    });

    it('gives equal-length revisions of one document separate page-ops sessions and closes only the released one', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const {borrowBrowserScanCleanupSource} = await import('@app/platform/browser-api/browserScanCleanupSources');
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
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(async (_type: string, payload: {closeSession?: number}) =>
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
                : {pageCount: 0, pages: []},
        );
        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfjsDocument').mockResolvedValue(cast({loadingTask: {destroy: vi.fn(async () => undefined)}}));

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
                    (call) => (call[1] as {closeSession?: number}).closeSession !== undefined,
                );
            expect(closeCalls()).toHaveLength(0);

            firstBorrow.release();
            await vi.waitFor(() => expect(closeCalls()).toHaveLength(1));
            expect((closeCalls()[0]![1] as {closeSession: number}).closeSession).toBe(firstSession);
            expect(first.sessionId).toBeUndefined();
            expect(second.sessionId).not.toBe(firstSession);
            expect(second.sessionId).toEqual(expect.any(Number));
        } finally {
            firstBorrow.release();
            secondBorrow.release();
            vi.restoreAllMocks();
        }
    });

    it('inspects large browser documents in bounded 128-page windows over the Blob without buffering whole bytes', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const {borrowBrowserScanCleanupSource} = await import('@app/platform/browser-api/browserScanCleanupSources');
        const ref = 'browser://documents/multi-window.pdf';
        const token = requireDocumentRevisionToken('drt1:browser:multi-window:1');
        const instance = Symbol('entry');
        const blob = new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]);

        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob,
            token,
            byteRevision: 1,
            instance,
        });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        const makePages = (first: number, last: number) =>
            Array.from({length: last - first + 1}, (_, offset) => ({
                pageNumber: first + offset,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                userUnit: 1,
                rasterUses: [],
                rasterInventoryComplete: true,
                hasAnnotations: false,
            }));

        mocks.runBrowserPageOpsWorkerRequest
            .mockResolvedValueOnce({pageCount: 130, pages: makePages(1, 128)})
            .mockResolvedValueOnce({pageCount: 130, pages: makePages(129, 130)})
            .mockResolvedValueOnce({pageCount: 0, pages: []});
        let released = false;

        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfjsDocument').mockResolvedValue(
            cast({
                loadingTask: {destroy: vi.fn(async () => undefined)},
            }),
        );

        const borrow = borrowBrowserScanCleanupSource(ref, token);
        try {
            const source = await borrow.opened;
            expect(source.pageSizes).toHaveLength(130);
            expect(source.pageSizes[0]?.widthPoints).toBe(612);
            expect(source.pageSizes[129]?.pageNumber).toBe(130);
            expect('rasterRows' in source).toBe(false);
            // The session inspection parsed the revision under stays open for its rasters.
            expect(mocks.runBrowserPageOpsWorkerRequest).toHaveBeenCalledTimes(2);
            borrow.release();
            released = true;
            await vi.waitFor(() => expect(mocks.runBrowserPageOpsWorkerRequest).toHaveBeenCalledTimes(3));
            expect(source.sessionId).toBeUndefined();
            const firstPayload = mocks.runBrowserPageOpsWorkerRequest.mock.calls[0]?.[1] as {
                source?: Blob;
                data: Uint8Array;
                pageRange?: {firstPage: number; lastPage: number};
                sessionId?: number;
            };
            const secondPayload = mocks.runBrowserPageOpsWorkerRequest.mock.calls[1]?.[1] as {
                source?: Blob;
                data: Uint8Array;
                pageRange?: {firstPage: number; lastPage: number};
                sessionId?: number;
            };
            const closePayload = mocks.runBrowserPageOpsWorkerRequest.mock.calls[2]?.[1] as {
                source?: Blob;
                data: Uint8Array;
                closeSession?: number;
            };
            expect(firstPayload.source).toBe(blob);
            expect(firstPayload.data.byteLength).toBe(0);
            expect(firstPayload.pageRange).toEqual({firstPage: 1, lastPage: 128});
            expect(typeof firstPayload.sessionId).toBe('number');
            expect(secondPayload.source).toBe(blob);
            expect(secondPayload.data.byteLength).toBe(0);
            expect(secondPayload.pageRange).toEqual({firstPage: 129, lastPage: 130});
            expect(secondPayload.sessionId).toBe(firstPayload.sessionId);
            expect(closePayload.source).toBeUndefined();
            expect(closePayload.closeSession).toBe(firstPayload.sessionId);
        } finally {
            if (!released) {
                borrow.release();
            }
            vi.restoreAllMocks();
        }
    });

    it('propagates worker-unavailable without calling Blob.arrayBuffer() on a large Blob (S1)', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const {borrowBrowserScanCleanupSource} = await import('@app/platform/browser-api/browserScanCleanupSources');
        const ref = 'browser://documents/worker-unavailable-large.pdf';
        const token = requireDocumentRevisionToken('drt1:browser:worker-unavailable:1');
        const instance = Symbol('entry');
        const arrayBufferSpy = vi.fn(async () => {
            throw new Error('Must never buffer whole Blob on UI thread');
        });
        const largeBlob = new Proxy(new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]), {
            get(target, prop, receiver) {
                if (prop === 'size') {
                    return 5 * 1024 * 1024 * 1024;
                }
                if (prop === 'arrayBuffer') {
                    return arrayBufferSpy;
                }
                const value = Reflect.get(target, prop, receiver);
                return typeof value === 'function' ? value.bind(target) : value;
            },
        });

        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob: largeBlob,
            token,
            byteRevision: 1,
            instance,
        });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
        mocks.runBrowserPageOpsWorkerRequest.mockRejectedValueOnce(new BrowserPageOpsWorkerUnavailableError('Worker could not start'));

        const borrow = borrowBrowserScanCleanupSource(ref, token);
        try {
            await expect(borrow.opened).rejects.toBeInstanceOf(BrowserPageOpsWorkerUnavailableError);
            expect(arrayBufferSpy).not.toHaveBeenCalled();
        } finally {
            borrow.release();
            vi.restoreAllMocks();
        }
    });

    it('reduces per-window raster facts without retaining raw occurrence rows and preserves exact partial/full facts (S6)', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const {selectScanCleanupPageRasterFacts} = await import('@evb/scan-cleanup/core/sourceRasterFacts');
        const {borrowBrowserScanCleanupSource} = await import('@app/platform/browser-api/browserScanCleanupSources');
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
                pages: Array.from({length: 128}, (_, i) => makePage(i + 1, i === 0, i === 0 ? 300 : 200)),
            })
            .mockResolvedValueOnce({
                pageCount: 130,
                pages: [makePage(129, true, 400), makePage(130, false, 150)],
            })
            .mockResolvedValueOnce({pageCount: 0, pages: []});

        const pdfMod = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
        vi.spyOn(pdfMod, 'loadBrowserPdfjsDocument').mockResolvedValue(
            cast({
                loadingTask: {destroy: vi.fn(async () => undefined)},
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

    it('closes the pinned inspection session deterministically when multi-window open is aborted (S7)', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const {borrowBrowserScanCleanupSource} = await import('@app/platform/browser-api/browserScanCleanupSources');
        const ref = 'browser://documents/abort-close-session.pdf';
        const token = requireDocumentRevisionToken('drt1:browser:abort-close-session:1');
        const instance = Symbol('entry');
        const blob = new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]);

        vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
            blob,
            token,
            byteRevision: 1,
            instance,
        });
        vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);

        let resolveWindow2: ((value: unknown) => void) | undefined;
        let window2Signal: AbortSignal | undefined;
        let callIndex = 0;
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation((_type, payload, options) => {
            callIndex += 1;
            if (callIndex === 1) {
                return Promise.resolve({
                    pageCount: 130,
                    pages: Array.from({length: 128}, (_, offset) => ({
                        pageNumber: offset + 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 612,
                        heightPoints: 792,
                        rotation: 0,
                        userUnit: 1,
                        rasterUses: [],
                        rasterInventoryComplete: true,
                        hasAnnotations: false,
                    })),
                });
            }
            if (callIndex === 2) {
                window2Signal = (options as {signal?: AbortSignal} | undefined)?.signal;
                return new Promise((resolve, reject) => {
                    resolveWindow2 = resolve;
                    window2Signal?.addEventListener('abort', () => reject(new Error('Aborted window 2')), {once: true});
                });
            }
            return Promise.resolve({pageCount: 0, pages: []});
        });

        const borrow = borrowBrowserScanCleanupSource(ref, token);
        const openedError = borrow.opened.catch((error: unknown) => error);
        try {
            await vi.waitFor(() => expect(resolveWindow2).toBeDefined());
            // Releasing the last borrower aborts openSource mid-inspection.
            borrow.release();
            const err = await openedError;
            expect(err).toBeInstanceOf(Error);
            const firstPayload = mocks.runBrowserPageOpsWorkerRequest.mock.calls[0]?.[1] as {sessionId?: number};
            const closeCall = mocks.runBrowserPageOpsWorkerRequest.mock.calls.find(
                (call) => (call[1] as {closeSession?: number}).closeSession !== undefined,
            );
            expect(closeCall).toBeDefined();
            expect((closeCall?.[1] as {closeSession?: number}).closeSession).toBe(firstPayload.sessionId);
            expect((closeCall?.[2] as {signal?: AbortSignal} | undefined)?.signal).toBeUndefined();
        } finally {
            vi.restoreAllMocks();
        }
    });
});
