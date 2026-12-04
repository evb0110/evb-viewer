import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {requireRequestId} from '@contracts/shared';
import {computePnmByteLength, encodePnm} from '@ocr-core/ppmRaster';
import type {ICreatePdfDerivedViewOptions, IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import type {IPdfPageSize} from '@electron/pdf/pdfPageSizes';
import type {
    IOpenPdfRasterJobOptions,
    IPdfRasterJob,
    IPdfRasterPageProbeRequest,
    IPdfRasterPageProbeResult,
    IPdfRasterPageRequest,
    IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import type {IReplacementPage} from '@electron/features/documents/main/pdfOptimizationPasses';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const state = vi.hoisted(() => ({
    appReady: true,
    tempRoot: '',
    pageSizes: [] as IPdfPageSize[],
    openCalls: [] as IOpenPdfRasterJobOptions[],
    probeCalls: [] as IPdfRasterPageProbeRequest[],
    renderCalls: [] as IPdfRasterPageRequest[],
    closeCalls: [] as Array<{keepStagedOutputs?: boolean; reason?: string}>,
    derivedViewCalls: [] as ICreatePdfDerivedViewOptions[],
    derivedViewDisposeCalls: 0,
    forEachChunkCalls: 0,
    readRangeCalls: 0,
    replacedPageRequests: [] as IReplacementPage[],
    cleanupCalls: 0,
    combineCalls: 0,
    callOrder: [] as string[],
    openImpl: null as ((options: IOpenPdfRasterJobOptions) => Promise<IPdfRasterJob>) | null,
    probeImpl: null as ((request: IPdfRasterPageProbeRequest) => Promise<IPdfRasterPageProbeResult>) | null,
    renderImpl: null as ((request: IPdfRasterPageRequest, stagedDir: string) => Promise<IPdfRasterPageResult>) | null,
    closeImpl: null as
        | ((options?: {
              keepStagedOutputs?: boolean;
              reason?: string;
          }) => Promise<{terminationProven: boolean; closeDurationMs: number; scratchRemoved: boolean; stagedDir: string}>)
        | null,
    derivedViewImpl: null as ((options: ICreatePdfDerivedViewOptions) => Promise<IPdfDerivedView>) | null,
    derivedViewDisposeImpl: null as (() => Promise<{removed: boolean; terminationProven: boolean}>) | null,
}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => state.appReady,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/pdf/pdfDerivedView', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfDerivedView')>();
    return {
        ...actual,
        createPdfDerivedView: async (options: ICreatePdfDerivedViewOptions): Promise<IPdfDerivedView> => {
            state.derivedViewCalls.push(options);
            state.callOrder.push(`createPdfDerivedView:${options.kind}`);
            if (state.derivedViewImpl) {
                return state.derivedViewImpl(options);
            }
            const stageDir = join(options.scratchRoot ?? state.tempRoot, 'mock-derived-view');
            await mkdir(stageDir, {recursive: true});
            const derivedPath = join(stageDir, 'uncropped.pdf');
            await writeFile(derivedPath, Buffer.from('%PDF-1.4\n%derived\n%%EOF\n', 'ascii'));
            const witness = {dev: '2', ino: '2', size: '24', mtimeNs: '2'};
            return {
                kind: options.kind,
                path: derivedPath,
                stageDir,
                witness,
                sourceWitness: options.sourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                assertCurrent: async () => undefined,
                trackConsumerTerminationProof: () => undefined,
                dispose: async () => {
                    state.derivedViewDisposeCalls += 1;
                    state.callOrder.push('derivedView.dispose');
                    if (state.derivedViewDisposeImpl) {
                        return state.derivedViewDisposeImpl();
                    }
                    await rm(stageDir, {recursive: true, force: true});
                    return {removed: true, terminationProven: true};
                },
            };
        },
    };
});

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    return {
        ...actual,
        openPdfRasterJob: async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
            state.openCalls.push(options);
            state.callOrder.push('openPdfRasterJob');
            if (state.openImpl) {
                return state.openImpl(options);
            }
            const stagedDir = join(options.scratchRoot ?? state.tempRoot, 'mock-raster-staged');
            await mkdir(stagedDir, {recursive: true});
            let seq = 0;
            return {
                jobId: 'mock-job-1',
                revisionId: 'mock-rev-1',
                numPages: state.pageSizes.length,
                rendererPid: 4242,
                rendererStartTime: '1000.0',
                engineIdentity: 'pdfjs-mock',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                probePage: async (request: IPdfRasterPageProbeRequest) => {
                    state.probeCalls.push(request);
                    state.callOrder.push(`probePage:${request.page}`);
                    if (state.probeImpl) {
                        return state.probeImpl(request);
                    }
                    seq += 1;
                    return {
                        seq,
                        page: request.page,
                        view: [0, 0, 200, 200],
                        userUnit: 1,
                        rotate: 0,
                    };
                },
                renderPage: async (request: IPdfRasterPageRequest) => {
                    state.renderCalls.push(request);
                    state.callOrder.push(`renderPage:${request.page}`);
                    if (state.renderImpl) {
                        return state.renderImpl(request, stagedDir);
                    }
                    seq += 1;
                    const channels = request.channels ?? 3;
                    const width = 20;
                    const height = 20;
                    const bytes = encodePnm(width, height, channels, new Uint8Array(width * height * channels).fill(200));
                    const ext = channels === 1 ? 'pgm' : 'ppm';
                    const outputPath = join(stagedDir, `page-${request.page}-seq${seq}.${ext}`);
                    await writeFile(outputPath, bytes);
                    return {
                        seq,
                        page: request.page,
                        outputPath,
                        width,
                        height,
                        channels,
                        format: channels === 1 ? 'P5' : 'P6',
                        bytes: bytes.byteLength,
                        headerBytes: 12,
                        renderDurationMs: 1,
                        downloadDurationMs: 1,
                        verifyDurationMs: 1,
                        totalDurationMs: 3,
                        rendererWorkingSetKb: 1024,
                    };
                },
                getMetrics: () => ({
                    jobId: 'mock-job-1',
                    rendererPid: 4242,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-mock',
                    rangeRequests: 1,
                    aggregateReadBytes: 1024,
                    uniqueReadBytes: 1024,
                    pagesRendered: seq,
                    peakScratchReservedBytes: 4096,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: true,
                }),
                close: async (closeOptions) => {
                    state.closeCalls.push(closeOptions ?? {});
                    state.callOrder.push(`close:${closeOptions?.keepStagedOutputs === true ? 'keep' : 'drop'}`);
                    if (state.closeImpl) {
                        return state.closeImpl(closeOptions);
                    }
                    if (!closeOptions?.keepStagedOutputs) {
                        await rm(stagedDir, {recursive: true, force: true});
                    }
                    return {
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved: !closeOptions?.keepStagedOutputs,
                        stagedDir,
                    };
                },
                cleanupStagedOutputs: async () => {
                    state.cleanupCalls += 1;
                    state.callOrder.push('cleanupStagedOutputs');
                    await rm(stagedDir, {recursive: true, force: true});
                },
            };
        },
    };
});

vi.mock('@electron/features/page-ops/public', () => ({
    assertNonEmptyPdfOutput: async () => undefined,
    getPdfPageCount: async () => state.pageSizes.length,
    resolveNativePageOpsPath: () => '/mock/evb-pdf-page-ops',
}));

vi.mock('@electron/pdf/pdfPageSizes', () => ({
    createPdfPageSizeStore: () => ({
        forEachChunk: async (
            onChunk: (chunk: {
                pageCount: number;
                chunkIndex: number;
                firstPageNumber: number;
                offset: number;
                byteLength: number;
                pages: IPdfPageSize[];
            }) => Promise<void> | void,
        ) => {
            state.forEachChunkCalls += 1;
            await onChunk({
                pageCount: state.pageSizes.length,
                chunkIndex: 0,
                firstPageNumber: 1,
                offset: 0,
                byteLength: 0,
                pages: state.pageSizes,
            });
        },
        readRange: async (firstPage: number, lastPageExclusive: number) => {
            state.readRangeCalls += 1;
            return state.pageSizes.filter((p) => p.pageNumber >= firstPage && p.pageNumber < lastPageExclusive);
        },
        close: async () => undefined,
    }),
}));

vi.mock('@electron/image/tryCreatePdfWithNativeImageCombiner', () => ({
    writePdfWithNativeImageCombineManifest: async (_manifestPath: string, chunkPath: string) => {
        state.combineCalls += 1;
        state.callOrder.push('writePdfWithNativeImageCombineManifest');
        await writeFile(chunkPath, Buffer.from('%PDF-1.4\n%chunk\n', 'ascii'));
        return true;
    },
}));

vi.mock('@electron/features/documents/main/pdfOptimizationPasses', () => ({
    classifyPageImages: async (_inputPath: string, _tempDir: string, firstPage: number, lastPage: number) =>
        new Map(
            Array.from({length: Math.max(0, lastPage - firstPage + 1)}, (_, index) => [
                firstPage + index,
                {outcome: 'eligible', sourceDpi: null, directRecompressEligible: false},
            ]),
        ),
    replacePageImages: async (paths: {output: string}, pages: IReplacementPage[]) => {
        state.replacedPageRequests.push(...pages);
        // Write a strictly smaller PDF so optimizePdfToFile publishes outcome='saved'.
        await writeFile(paths.output, Buffer.from('%PDF-1.4\n%small\n', 'ascii'));
        return pages.map((p) => p.pageNumber);
    },
    recompressImages: async () => ({format: 'evb-pdf-recompress-images', images: [], pages: []}),
}));

vi.mock('@electron/features/documents/main/pdfSaveAsOptimization', async () => {
    const {copyFile} = await import('node:fs/promises');
    return {
        rewritePdfForOptimize: async (sourcePath: string, outputPath: string) => copyFile(sourcePath, outputPath),
    };
});

vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    analyzePdfConformanceFile: async () => ({
        isSigned: false,
        isEncrypted: false,
        isPdfA: false,
        hasXfa: false,
    }),
    validatePdfFile: async () => ({
        isValid: true,
        tool: 'qpdf',
        errors: [],
        warnings: [],
    }),
}));

const {
    estimatePdfRasterPageResources,
    estimatePdfRasterScratchBytes,
    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
    PDF_RASTER_LIMIT_PRESETS,
    PdfRasterHostError,
    resolvePdfRasterOpenLimits,
} = await import('@electron/pdf/pdfRasterHost');
const {PdfDerivedViewError} = await import('@electron/pdf/pdfDerivedView');
const {optimizePdfToFile, planOptimizePdfRasterPage, splitOptimizeRasterPageChunks} =
    await import('@electron/features/documents/main/pdfOptimization');

const tempDirs: string[] = [];

async function makeWorkDir() {
    const dir = await mkdtemp(join(tmpdir(), 'optimize-raster-cutover-unit-'));
    tempDirs.push(dir);
    state.tempRoot = dir;
    return dir;
}

function resetState() {
    state.appReady = true;
    state.pageSizes = [];
    state.openCalls = [];
    state.probeCalls = [];
    state.renderCalls = [];
    state.closeCalls = [];
    state.derivedViewCalls = [];
    state.derivedViewDisposeCalls = 0;
    state.forEachChunkCalls = 0;
    state.readRangeCalls = 0;
    state.replacedPageRequests = [];
    state.cleanupCalls = 0;
    state.combineCalls = 0;
    state.callOrder = [];
    state.openImpl = null;
    state.probeImpl = null;
    state.renderImpl = null;
    state.closeImpl = null;
    state.derivedViewImpl = null;
    state.derivedViewDisposeImpl = null;
}

afterEach(async () => {
    resetState();
    while (tempDirs.length > 0) {
        await rm(tempDirs.pop()!, {recursive: true, force: true});
    }
});

describe('planOptimizePdfRasterPage D26 planning (no pdftoppm fallback)', () => {
    it('routes standard, rotated inset CropBox, UserUnit, disjoint CropBox, and <= 80 MP pages to direct host render', () => {
        const standard = planOptimizePdfRasterPage(
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 612,
                mediaHeightPoints: 792,
            },
            200,
        );
        expect(standard).toMatchObject({
            kind: 'render',
            pageNumber: 1,
            box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
            rotation: 0,
            userUnit: 1,
            requiresRemoveCrop: false,
        });

        // Negative MediaBox + inset CropBox + rotation 90 + UserUnit 2.5
        const rotatedCrop = planOptimizePdfRasterPage(
            {
                pageNumber: 2,
                xPoints: -64,
                yPoints: -14,
                widthPoints: 228,
                heightPoints: 192,
                rotation: 90,
                userUnit: 2.5,
                mediaXPoints: -100,
                mediaYPoints: -50,
                mediaWidthPoints: 300,
                mediaHeightPoints: 300,
                cropXPoints: -64,
                cropYPoints: -14,
                cropWidthPoints: 228,
                cropHeightPoints: 192,
            },
            150,
        );
        expect(rotatedCrop).toMatchObject({
            kind: 'render',
            pageNumber: 2,
            box: {xPoints: -64, yPoints: -14, widthPoints: 228, heightPoints: 192},
            rotation: 90,
            userUnit: 2.5,
            requiresRemoveCrop: false,
        });

        // Disjoint CropBox falls back to MediaBox in both page-ops and PDF.js.
        const disjoint = planOptimizePdfRasterPage(
            {
                pageNumber: 3,
                xPoints: 250,
                yPoints: 250,
                widthPoints: 150,
                heightPoints: 150,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 250,
                cropYPoints: 250,
                cropWidthPoints: 150,
                cropHeightPoints: 150,
            },
            200,
        );
        expect(disjoint).toMatchObject({
            kind: 'render',
            pageNumber: 3,
            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200},
            rotation: 0,
            userUnit: 1,
            requiresRemoveCrop: false,
        });

        // Optimize preset admits up to 80 MP (10,000 x 8,000 px at 72 DPI = 80,000,000 px).
        const at80Mp = planOptimizePdfRasterPage(
            {
                pageNumber: 4,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 10_000,
                heightPoints: 8_000,
                rotation: 0,
                userUnit: 1,
            },
            72,
        );
        expect(at80Mp).toMatchObject({kind: 'render', pageNumber: 4, requiresRemoveCrop: false});
    });

    it('routes off-crop MediaBox to remove-crop derived view, unprovable geometry to probePage, and > 80 MP / > 40,000 px to skip', () => {
        const offCrop = planOptimizePdfRasterPage(
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 160,
                cropHeightPoints: 160,
                renderBox: 'mediabox',
            },
            200,
        );
        expect(offCrop).toMatchObject({kind: 'render', requiresRemoveCrop: true});

        const missingUserUnit = planOptimizePdfRasterPage(
            {
                pageNumber: 2,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
            },
            200,
        );
        expect(missingUserUnit).toMatchObject({kind: 'probe', probeReason: 'unprovable-user-unit'});

        const invalidBox = planOptimizePdfRasterPage(
            {
                pageNumber: 3,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 0,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
            },
            200,
        );
        expect(invalidBox).toMatchObject({kind: 'probe', probeReason: 'unprovable-box'});

        // Oversized raster (> 80 MP Optimize preset cap) -> skip (keeps original content).
        const over80Mp = planOptimizePdfRasterPage(
            {
                pageNumber: 4,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 2000,
                heightPoints: 2000,
                rotation: 0,
                userUnit: 2,
            },
            300,
        );
        expect(over80Mp).toMatchObject({kind: 'skip', skipReason: 'raster-too-large'});

        // Extreme edge (> 40,000 px Optimize preset cap) -> skip.
        const over40kEdge = planOptimizePdfRasterPage(
            {
                pageNumber: 5,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 7500,
                heightPoints: 10,
                rotation: 0,
                userUnit: 2,
            },
            200,
        );
        expect(over40kEdge).toMatchObject({kind: 'skip', skipReason: 'raster-too-large'});
    });
});

describe('optimizePdfToFile D26 raster host orchestration', () => {
    it('routes balancedScanned (P6 RGB), smallScanned (P5 gray), and blackAndWhite (P5 gray) with optimize preset and display/disable paint policy', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'input.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));

        for (const [preset, expectedChannels, expectedDpi] of [
            ['balancedScanned', 3, 200],
            ['smallScanned', 1, 150],
            ['blackAndWhite', 1, 300],
        ] as const) {
            resetState();
            state.tempRoot = dir;
            state.pageSizes = [
                {
                    pageNumber: 1,
                    xPoints: 10,
                    yPoints: 20,
                    widthPoints: 200,
                    heightPoints: 100,
                    rotation: 90,
                    popplerRotation: 0,
                    userUnit: 2,
                    mediaXPoints: 0,
                    mediaYPoints: 0,
                    mediaWidthPoints: 240,
                    mediaHeightPoints: 160,
                    cropXPoints: 10,
                    cropYPoints: 20,
                    cropWidthPoints: 200,
                    cropHeightPoints: 100,
                },
            ];
            const outputPath = join(dir, `out-${preset}.pdf`);
            const result = await optimizePdfToFile(inputPath, outputPath, {preset}, {requestId: requireRequestId(`opt-${preset}`)});
            expect(result.outcome).toBe('saved');
            expect(state.openCalls).toHaveLength(1);
            expect(state.openCalls[0]?.limitPreset).toBe('optimize');
            expect(state.openCalls[0]?.expectedSourceWitness).toBeDefined();
            expect(state.renderCalls).toHaveLength(1);
            expect(state.renderCalls[0]).toMatchObject({
                page: 1,
                box: {xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100},
                rotation: 90,
                userUnit: 2,
                dpi: expectedDpi,
                intent: 'display',
                annotations: 'disable',
                channels: expectedChannels,
            });
            expect(state.callOrder).toEqual([
                'openPdfRasterJob',
                'renderPage:1',
                'close:keep',
                'writePdfWithNativeImageCombineManifest',
                'cleanupStagedOutputs',
            ]);
        }
    });

    it('creates one remove-crop derived view per job for off-crop MediaBox pages and disposes it in finally (propagating unproven termination)', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'offcrop.pdf');
        const outputPath = join(dir, 'offcrop.out.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));
        state.pageSizes = [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 160,
                cropHeightPoints: 160,
                renderBox: 'mediabox',
            },
            {
                pageNumber: 2,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
            },
        ];

        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('opt-offcrop')},
        );
        expect(result.outcome).toBe('saved');
        expect(state.derivedViewCalls).toHaveLength(1);
        expect(state.derivedViewCalls[0]).toMatchObject({kind: 'remove-crop', pages: [1]});
        expect(state.openCalls[0]?.derivedView).toBeDefined();
        expect(state.openCalls[0]?.sourcePath).toBe(state.openCalls[0]?.derivedView?.path);
        expect(state.derivedViewDisposeCalls).toBe(1);
        expect(state.replacedPageRequests.map((p) => p.pageNumber)).toEqual([1, 2]);

        // Unproven termination from derivedView.dispose() must propagate and block publication!
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 160,
                cropHeightPoints: 160,
                renderBox: 'mediabox',
            },
        ];
        state.derivedViewDisposeImpl = async () => {
            throw markUnprovenNativeTermination(
                new PdfDerivedViewError('TERMINATION_UNPROVEN', 'derived view worker still alive'),
                'derived view worker still alive',
            );
        };
        const unprovenOut = join(dir, 'offcrop-unproven.out.pdf');
        let caught: unknown;
        try {
            await optimizePdfToFile(inputPath, unprovenOut, {preset: 'balancedScanned'}, {requestId: requireRequestId('opt-offcrop-k1')});
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('derived view worker still alive');
        expect(existsSync(unprovenOut)).toBe(false);
    });

    it('probes unprovable UserUnit/box pages via probePage, renders valid ones, and keeps original content when still unprovable or host-refused', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'probe-and-skip.pdf');
        const outputPath = join(dir, 'probe-and-skip.out.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));
        state.pageSizes = [
            // Page 1: missing UserUnit -> probePage resolves valid geometry -> rendered & replaced!
            {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0},
            // Page 2: missing UserUnit -> probePage returns invalid box -> skipped (keeps original content)!
            {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0},
            // Page 3: valid geometry, but host refuses DIMENSION_MISMATCH -> skipped (keeps original content)!
            {pageNumber: 3, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
            // Page 4: over 80 MP -> skipped before host open (keeps original content)!
            {pageNumber: 4, xPoints: 0, yPoints: 0, widthPoints: 2000, heightPoints: 2000, rotation: 0, userUnit: 2},
        ];
        state.probeImpl = async (request) => {
            if (request.page === 1) {
                return {seq: 1, page: 1, view: [0, 0, 200, 300], userUnit: 2, rotate: 90};
            }
            return {seq: 2, page: 2, view: [0, 0, 0, 0], userUnit: 1, rotate: 0};
        };
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 3) {
                throw new PdfRasterHostError('render', 'DIMENSION_MISMATCH', 'Synthetic userUnit disagreement');
            }
            const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(180));
            const outputFile = join(stagedDir, `p${request.page}.ppm`);
            await writeFile(outputFile, bytes);
            return {
                seq: request.page,
                page: request.page,
                outputPath: outputFile,
                width: 20,
                height: 20,
                channels: 3,
                format: 'P6',
                bytes: bytes.byteLength,
                headerBytes: 12,
                renderDurationMs: 1,
                downloadDurationMs: 1,
                verifyDurationMs: 1,
                totalDurationMs: 3,
                rendererWorkingSetKb: 1024,
            };
        };

        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('opt-probe-skip')},
        );
        expect(result.outcome).toBe('saved');
        expect(state.probeCalls.map((call) => call.page)).toEqual([1, 2]);
        expect(state.renderCalls.map((call) => call.page)).toEqual([1, 3]);
        expect(state.renderCalls[0]).toMatchObject({
            page: 1,
            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 300},
            rotation: 90,
            userUnit: 2,
        });
        // Only page 1 enters replacePageImages; pages 2, 3, and 4 keep their original content!
        expect(state.replacedPageRequests.map((p) => p.pageNumber)).toEqual([1]);
    });

    it('keeps cancel, deadline, SOURCE_REPLACED, and TERMINATION_UNPROVEN (K1) fatal without publishing output', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'input.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));

        for (const fatalCode of ['SOURCE_REPLACED', 'DEADLINE_EXCEEDED', 'CANCELED'] as const) {
            resetState();
            state.tempRoot = dir;
            state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];
            state.renderImpl = async () => {
                throw new PdfRasterHostError('render', fatalCode, `Fatal ${fatalCode}`);
            };
            const outPath = join(dir, `out-${fatalCode}.pdf`);
            await expect(
                optimizePdfToFile(inputPath, outPath, {preset: 'balancedScanned'}, {requestId: requireRequestId(`opt-${fatalCode}`)}),
            ).rejects.toMatchObject({code: fatalCode});
            expect(existsSync(outPath)).toBe(false);
        }

        // TERMINATION_UNPROVEN during close after a skippable page error must take precedence!
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];
        state.renderImpl = async () => {
            throw new PdfRasterHostError('render', 'RENDER_FAILED', 'Synthetic render error');
        };
        state.closeImpl = async () => {
            throw markUnprovenNativeTermination(
                new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'PID 4242 still running'),
                'PID 4242 still running',
            );
        };
        const outUnproven = join(dir, 'out-unproven.pdf');
        let caught: unknown;
        try {
            await optimizePdfToFile(inputPath, outUnproven, {preset: 'balancedScanned'}, {requestId: requireRequestId('opt-k1')});
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('PID 4242');
        expect(existsSync(outUnproven)).toBe(false);
    });

    it('splits ten 24x36-inch balancedScanned pages across chunks under the 1 GiB pdfRasterHost scratch ceiling', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'large-format-10p.pdf');
        const outputPath = join(dir, 'large-format-10p.out.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));

        const pageSizes: IPdfPageSize[] = Array.from({length: 10}, (_, index) => ({
            pageNumber: index + 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 24 * 72,
            heightPoints: 36 * 72,
            rotation: 0,
            userUnit: 1,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 24 * 72,
            mediaHeightPoints: 36 * 72,
        }));
        const planned = pageSizes.map((pageSize) => planOptimizePdfRasterPage(pageSize, 200));
        expect(planned.every((entry) => entry.kind === 'render')).toBe(true);

        const chunks = splitOptimizeRasterPageChunks(planned, 200, 3);
        expect(chunks.map((chunk) => [chunk.range.firstPage, chunk.range.lastPage])).toEqual([
            [1, 9],
            [10, 10],
        ]);
        const tightChunks = splitOptimizeRasterPageChunks(planned.slice(0, 2), 200, 3, 1);
        expect(tightChunks.map((chunk) => [chunk.range.firstPage, chunk.range.lastPage])).toEqual([
            [1, 1],
            [2, 2],
        ]);

        state.pageSizes = pageSizes;
        const expectedP6Bytes = computePnmByteLength(4800, 7200, 3).totalBytes;
        const observedScratchBytes: number[] = [];
        let seq = 0;
        state.renderImpl = async (request, stagedDir) => {
            const requiredScratch = estimatePdfRasterScratchBytes(expectedP6Bytes, request.retainedCallerPagesBytes ?? 0);
            observedScratchBytes.push(requiredScratch);
            if (requiredScratch > PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES) {
                throw new PdfRasterHostError(
                    'render',
                    'SCRATCH_BUDGET_EXCEEDED',
                    `Required raster scratch ${requiredScratch} bytes exceeds ${PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES} bytes`,
                );
            }
            seq += 1;
            const stubPpm = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(200));
            const filePath = join(stagedDir, `large-p${request.page}-seq${seq}.ppm`);
            await writeFile(filePath, stubPpm);
            return {
                seq,
                page: request.page,
                outputPath: filePath,
                width: 4800,
                height: 7200,
                channels: 3,
                format: 'P6',
                bytes: expectedP6Bytes,
                headerBytes: 17,
                renderDurationMs: 1,
                downloadDurationMs: 1,
                verifyDurationMs: 1,
                totalDurationMs: 3,
                rendererWorkingSetKb: 1024,
            };
        };

        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('opt-24x36-10p')},
        );
        expect(result.outcome).toBe('saved');
        expect(state.openCalls).toHaveLength(2);
        expect(state.combineCalls).toBe(2);
        expect(state.cleanupCalls).toBe(2);
        expect(state.renderCalls).toHaveLength(10);
        expect(observedScratchBytes.every((bytes) => bytes <= PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES)).toBe(true);
        expect(state.renderCalls[9]?.page).toBe(10);
        expect(state.renderCalls[9]?.retainedCallerPagesBytes).toBe(0);
        const firstCleanupIdx = state.callOrder.indexOf('cleanupStagedOutputs');
        const secondOpenIdx = state.callOrder.lastIndexOf('openPdfRasterJob');
        expect(firstCleanupIdx).toBeGreaterThan(-1);
        expect(secondOpenIdx).toBeGreaterThan(firstCleanupIdx);
    });

    it('sizes Optimize raster leases with the D21 +112 MiB surcharge for 60 MP (6,000x10,000) known and probed pages so they render instead of skipping', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'large-60mp.pdf');
        const outputPath = join(dir, 'large-60mp.out.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));

        const optimizeLimits = resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.optimize);
        const baselineLeaseBytes = estimatePdfRasterPageResources(optimizeLimits).estimatedResidentBytes;
        const expected60MpLeaseBytes = estimatePdfRasterPageResources(optimizeLimits, {
            pagePixels: 60_000_000,
            hasTransparencyGroup: true,
            inventoryComplete: false,
            largestImagesDecodedBytes: [0, 0],
        }).estimatedResidentBytes;
        expect(expected60MpLeaseBytes - baselineLeaseBytes).toBe(112 * 1024 * 1024);

        const installD21LeaseEnforcingOpen = () => {
            let openIndex = 0;
            state.openImpl = async (options) => {
                openIndex += 1;
                const leaseBytes = estimatePdfRasterPageResources(optimizeLimits, options.complexity).estimatedResidentBytes;
                const stagedDir = join(options.scratchRoot ?? state.tempRoot, `mock-d21-staged-${openIndex}`);
                await mkdir(stagedDir, {recursive: true});
                let seq = 0;
                return {
                    jobId: `mock-d21-job-${openIndex}`,
                    revisionId: 'mock-rev-d21',
                    numPages: state.pageSizes.length,
                    rendererPid: 4242 + openIndex,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-mock',
                    stagedDir,
                    sourceWitness: options.expectedSourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                    probePage: async (request) => {
                        state.probeCalls.push(request);
                        state.callOrder.push(`probePage:${request.page}`);
                        if (state.probeImpl) {
                            return state.probeImpl(request);
                        }
                        seq += 1;
                        return {seq, page: request.page, view: [0, 0, 2160, 3600], userUnit: 1, rotate: 0};
                    },
                    renderPage: async (request) => {
                        state.renderCalls.push(request);
                        state.callOrder.push(`renderPage:${request.page}`);
                        const widthPx = Math.round((request.box.widthPoints * request.userUnit * request.dpi) / 72);
                        const heightPx = Math.round((request.box.heightPoints * request.userUnit * request.dpi) / 72);
                        const pagePixels = widthPx * heightPx;
                        const effectiveComplexity = request.complexity
                            ? {...request.complexity, pagePixels: Math.max(pagePixels, request.complexity.pagePixels)}
                            : {
                                  pagePixels,
                                  hasTransparencyGroup: true,
                                  inventoryComplete: false,
                                  largestImagesDecodedBytes: [0, 0] as const,
                              };
                        const requiredBytes = estimatePdfRasterPageResources(optimizeLimits, effectiveComplexity).estimatedResidentBytes;
                        if (requiredBytes > leaseBytes) {
                            throw new PdfRasterHostError(
                                'render',
                                'COMPLEXITY_BUDGET_EXCEEDED',
                                `Estimated page resident memory (${requiredBytes} B) exceeds active lease (${leaseBytes} B)`,
                            );
                        }
                        seq += 1;
                        const stub = encodePnm(20, 20, request.channels ?? 3, new Uint8Array(20 * 20 * (request.channels ?? 3)).fill(200));
                        const outputFile = join(stagedDir, `p${request.page}-seq${seq}.ppm`);
                        await writeFile(outputFile, stub);
                        return {
                            seq,
                            page: request.page,
                            outputPath: outputFile,
                            width: widthPx,
                            height: heightPx,
                            channels: request.channels ?? 3,
                            format: (request.channels ?? 3) === 1 ? 'P5' : 'P6',
                            bytes: stub.byteLength,
                            headerBytes: 12,
                            renderDurationMs: 1,
                            downloadDurationMs: 1,
                            verifyDurationMs: 1,
                            totalDurationMs: 3,
                            rendererWorkingSetKb: 1024,
                        };
                    },
                    getMetrics: () => ({
                        jobId: `mock-d21-job-${openIndex}`,
                        rendererPid: 4242 + openIndex,
                        rendererStartTime: '1000.0',
                        engineIdentity: 'pdfjs-mock',
                        rangeRequests: 1,
                        aggregateReadBytes: 1024,
                        uniqueReadBytes: 1024,
                        pagesRendered: seq,
                        peakScratchReservedBytes: 4096,
                        peakRendererWorkingSetKb: 1024,
                        openDurationMs: 1,
                        closeDurationMs: 1,
                        terminationProven: true,
                    }),
                    close: async (closeOptions) => {
                        state.closeCalls.push(closeOptions ?? {});
                        state.callOrder.push(`close:${closeOptions?.keepStagedOutputs === true ? 'keep' : 'drop'}`);
                        if (!closeOptions?.keepStagedOutputs) {
                            await rm(stagedDir, {recursive: true, force: true});
                        }
                        return {
                            terminationProven: true,
                            closeDurationMs: 1,
                            scratchRemoved: !closeOptions?.keepStagedOutputs,
                            stagedDir,
                        };
                    },
                    cleanupStagedOutputs: async () => {
                        state.cleanupCalls += 1;
                        state.callOrder.push('cleanupStagedOutputs');
                        await rm(stagedDir, {recursive: true, force: true});
                    },
                };
            };
        };

        // Case 1: Known 60 MP (2160x3600 pt @ 200 DPI = 6,000x10,000 px) page sizes its lease with D21 surcharge and renders.
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 2160, heightPoints: 3600, rotation: 0, userUnit: 1}];
        installD21LeaseEnforcingOpen();

        const knownResult = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('opt-60mp-known')},
        );
        expect(knownResult.outcome).toBe('saved');
        expect(state.openCalls).toHaveLength(1);
        expect(state.openCalls[0]?.complexity).toMatchObject({
            pagePixels: 60_000_000,
            hasTransparencyGroup: true,
            inventoryComplete: false,
        });
        expect(state.renderCalls).toHaveLength(1);
        expect(state.renderCalls[0]?.complexity).toMatchObject({pagePixels: 60_000_000});
        expect(state.replacedPageRequests.map((p) => p.pageNumber)).toEqual([1]);

        // Case 2: Probed 60 MP page after a small page resizes the lease (closing job #1 keeping staged outputs, reopening with 60 MP complexity).
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [
            {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
            {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0},
        ];
        installD21LeaseEnforcingOpen();
        const probedOutputPath = join(dir, 'large-60mp-probed.out.pdf');
        const probedResult = await optimizePdfToFile(
            inputPath,
            probedOutputPath,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('opt-60mp-probed')},
        );
        expect(probedResult.outcome).toBe('saved');
        expect(state.openCalls).toHaveLength(2);
        expect(state.openCalls[0]?.complexity?.pagePixels).toBeLessThanOrEqual(45_000_000);
        expect(state.openCalls[1]?.complexity).toMatchObject({
            pagePixels: 60_000_000,
            hasTransparencyGroup: true,
            inventoryComplete: false,
        });
        expect(state.closeCalls[0]?.keepStagedOutputs).toBe(true);
        expect(state.replacedPageRequests.map((p) => p.pageNumber)).toEqual([1, 2]);
        expect(state.cleanupCalls).toBe(2);
        // S5: Off-crop scan uses one forEachChunk() pass rather than repeated readRange() calls.
        expect(state.forEachChunkCalls).toBe(1);
    });
});
