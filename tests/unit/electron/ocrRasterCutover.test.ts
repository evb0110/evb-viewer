import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {parseDocumentRevisionToken} from '@contracts/documentRevision';
import {requirePageNumber} from '@contracts/pageNumbers';
import {computePnmByteLength, encodePnm} from '@ocr-core/ppmRaster';
import {OcrFatalJobError} from '@ocr-core/recognizeOcrPages';
import type {IPdfPageSize} from '@electron/pdf/pdfPageSizes';
import type {ICreatePdfDerivedViewOptions, IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import type {
    IOpenPdfRasterJobOptions,
    IPdfRasterJob,
    IPdfRasterPageProbeRequest,
    IPdfRasterPageProbeResult,
    IPdfRasterPageRequest,
    IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import type {IOcrPageSizeInches} from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import type {IOcrJob} from '@electron/features/ocr/pipeline/runOcrJob';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

const state = vi.hoisted(() => ({
    appReady: true,
    tempDir: '',
    pageSizes: new Map<number, IOcrPageSizeInches>(),
    openCalls: [] as IOpenPdfRasterJobOptions[],
    probeCalls: [] as IPdfRasterPageProbeRequest[],
    renderCalls: [] as IPdfRasterPageRequest[],
    closeCalls: [] as Array<{keepStagedOutputs?: boolean; reason?: string}>,
    derivedViewCalls: [] as ICreatePdfDerivedViewOptions[],
    derivedViewDisposeCalls: 0,
    cleanupCalls: 0,
    writeSearchablePdfCalls: 0,
    mergedPages: [] as number[],
    pdftoppmCalls: [] as Array<{command: string; args: string[]}>,
    callOrder: [] as string[],
    rasterBudgetBytes: undefined as number | undefined,
    openImpl: null as ((options: IOpenPdfRasterJobOptions) => Promise<IPdfRasterJob>) | null,
    probeImpl: null as ((request: IPdfRasterPageProbeRequest) => Promise<IPdfRasterPageProbeResult>) | null,
    renderImpl: null as ((request: IPdfRasterPageRequest, stagedDir: string) => Promise<IPdfRasterPageResult>) | null,
    closeImpl: null as
        | ((options?: {
              keepStagedOutputs?: boolean;
              reason?: string;
          }) => Promise<{terminationProven: boolean; closeDurationMs: number; scratchRemoved: boolean; stagedDir: string}>)
        | null,
    derivedViewDisposeImpl: null as (() => Promise<void>) | null,
    engineImpl: null as
        ((request: unknown, signal: AbortSignal) => Promise<{passes: Array<{stderr: string; outputs: Uint8Array[]}>}>) | null,
}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => state.appReady,
        getPath: () => state.tempDir,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/features/ocr/pipeline/selectOcrPagesForSupersession', () => ({
    selectOcrPagesForSupersession: async ({pages}: {pages: unknown[]}) => ({
        pages,
        warnings: [],
        diagnostics: [],
    }),
}));

vi.mock('@electron/pdf/sourceDpiDetection', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@electron/pdf/sourceDpiDetection')>()),
    detectSourceDpiDetails: async () => null,
}));

vi.mock('@electron/features/ocr/pipeline/pdfPageSizeProbe', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    createOcrPageSizeSource: () => ({
        read: async () => ({
            status: 'available' as const,
            pageSizes: new Map(state.pageSizes),
        }),
        close: async () => undefined,
    }),
}));

vi.mock('@electron/native-tools/runNativeToolCommand', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/native-tools/runNativeToolCommand')>();
    return {
        ...actual,
        runNativeToolCommand: async (command: string, args: string[]) => {
            state.pdftoppmCalls.push({command, args});
            throw new Error(`Unexpected native tool invocation (${command}) after P2-13 pdftoppm fallback removal`);
        },
    };
});

vi.mock('@electron/features/ocr/pipeline/writeSearchablePdf', () => ({
    writeSearchablePdf: async ({sessionId, pages}: {sessionId: string; pages: AsyncIterable<{pageNumber: number}>}) => {
        state.writeSearchablePdfCalls += 1;
        const merged: number[] = [];
        for await (const page of pages) {
            merged.push(page.pageNumber);
        }
        state.mergedPages = merged;
        const outPath = join(state.tempDir, `${sessionId}-merged.pdf`);
        await writeFile(outPath, `%PDF-1.7\n%pages:${merged.join(',')}\n%%EOF\n`);
        return outPath;
    },
}));

vi.mock('@evb/scan-cleanup/core/resolveRasterHandoff', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@evb/scan-cleanup/core/resolveRasterHandoff')>();
    return {
        ...actual,
        resolveRasterBudgetBytes: (availableBytes: number | null) =>
            state.rasterBudgetBytes ?? actual.resolveRasterBudgetBytes(availableBytes),
    };
});

vi.mock('@electron/pdf/pdfDerivedView', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfDerivedView')>();
    let viewSeq = 0;
    return {
        ...actual,
        createPdfDerivedView: async (options: ICreatePdfDerivedViewOptions): Promise<IPdfDerivedView> => {
            state.derivedViewCalls.push(options);
            state.callOrder.push(`createPdfDerivedView:${options.kind}`);
            viewSeq += 1;
            const viewPath = join(options.scratchRoot ?? state.tempDir, `derived-view-${viewSeq}.pdf`);
            await writeFile(viewPath, '%PDF-1.7\n%derived\n%%EOF\n');
            return {
                kind: options.kind,
                path: viewPath,
                stageDir: options.scratchRoot ?? state.tempDir,
                sourceWitness: options.sourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                witness: {dev: '1', ino: String(100 + viewSeq), size: '1024', mtimeNs: '2'},
                assertCurrent: async () => undefined,
                trackConsumerTerminationProof: () => undefined,
                dispose: async () => {
                    state.derivedViewDisposeCalls += 1;
                    state.callOrder.push('disposeDerivedView');
                    if (state.derivedViewDisposeImpl) {
                        await state.derivedViewDisposeImpl();
                        return {removed: true, terminationProven: true};
                    }
                    await rm(viewPath, {force: true});
                    return {removed: true, terminationProven: true};
                },
            };
        },
    };
});

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    let jobSeq = 0;
    return {
        ...actual,
        openPdfRasterJob: async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
            state.openCalls.push(options);
            state.callOrder.push('openPdfRasterJob');
            if (state.openImpl) {
                return state.openImpl(options);
            }
            jobSeq += 1;
            const jobDir = join(options.scratchRoot ?? state.tempDir, `mock-pdf-raster-host-${jobSeq}`);
            const stagedDir = join(jobDir, 'staged');
            await mkdir(stagedDir, {recursive: true});
            let seq = 0;
            return {
                jobId: `mock-job-${jobSeq}`,
                revisionId: `mock-rev-${jobSeq}`,
                numPages: Math.max(1, state.pageSizes.size),
                rendererPid: 5000 + jobSeq,
                rendererStartTime: '1000.0',
                engineIdentity: 'pdfjs-6.3.319',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                probePage: async (request: IPdfRasterPageProbeRequest): Promise<IPdfRasterPageProbeResult> => {
                    state.probeCalls.push(request);
                    state.callOrder.push(`probePage:${request.page}`);
                    if (state.probeImpl) {
                        return state.probeImpl(request);
                    }
                    return {
                        seq: ++seq,
                        page: request.page,
                        view: [0, 0, 612, 792],
                        rotate: 0,
                        userUnit: 1,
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
                    const bytes = encodePnm(width, height, channels, new Uint8Array(width * height * channels).fill(220));
                    const outputPath = join(stagedDir, `page-${String(request.page).padStart(4, '0')}-seq${seq}.ppm`);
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
                    jobId: `mock-job-${jobSeq}`,
                    rendererPid: 5000 + jobSeq,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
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
                        await rm(jobDir, {recursive: true, force: true});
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
                    state.callOrder.push(`cleanupStagedOutputs:${jobSeq}`);
                    await rm(jobDir, {recursive: true, force: true});
                },
            };
        },
    };
});

const {estimatePdfRasterScratchBytes, PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES, PdfRasterHostError} =
    await import('@electron/pdf/pdfRasterHost');
const {planOcrPageRaster, resolveOcrPdfRasterHostPagePlan, splitOcrHostRasterBatches} =
    await import('@electron/features/ocr/pipeline/popplerStage');
const {runOcrJob} = await import('@electron/features/ocr/pipeline/runOcrJob');
const {getHostResourceProfileSnapshot, initializeHostResourceProfile} = await import('@electron/resources/hostResourceProfile');
const {configureMainJobBroker} = await import('@electron/resources/jobBroker');

try {
    getHostResourceProfileSnapshot();
} catch {
    configureMainJobBroker(
        initializeHostResourceProfile({
            app: {getGPUFeatureStatus: () => ({})} as never,
            performanceMode: 'auto',
        }),
    );
}

const REVISION_TOKEN = parseDocumentRevisionToken('rev-p213-ocr-1')!;
const FAKE_HOCR = new TextEncoder().encode(
    tesseractHocr(20, 20, [{lines: [{box: [2, 2, 18, 12], words: [{text: 'word', box: [2, 2, 18, 12]}]}]}]),
);

function makePageSize(pageNumber: number, overrides: Partial<IPdfPageSize> = {}): IOcrPageSizeInches {
    const geometry: IPdfPageSize = {
        pageNumber,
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
        ...overrides,
    };
    const userUnit = geometry.userUnit ?? 1;
    const swaps = Math.abs(Math.round(geometry.rotation / 90)) % 2 === 1;
    return {
        width: ((swaps ? geometry.heightPoints : geometry.widthPoints) * userUnit) / 72,
        height: ((swaps ? geometry.widthPoints : geometry.heightPoints) * userUnit) / 72,
        ...(userUnit === 1 ? {} : {userUnit}),
        geometry,
    };
}

let sourcePdfPath = '';

function createJob(overrides: Partial<IOcrJob> = {}): IOcrJob {
    return {
        jobId: 'ocr-cutover-job',
        sourcePdfPath,
        documentRevision: {
            version: 1,
            documentRef: sourcePdfPath,
            authority: 'electron-working-copy',
            token: REVISION_TOKEN,
            contentRevision: 1,
            mintedAt: 1,
        } as IOcrJob['documentRevision'],
        pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
        options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
        paths: {
            tessdataPath: state.tempDir,
            pdfPageOpsBinary: '/bin/evb-pdf-page-ops',
            tempDir: state.tempDir,
        },
        signal: new AbortController().signal,
        publish: vi.fn(),
        log: vi.fn(),
        engineChargesBroker: true,
        runEngine: vi.fn(async (request, signal) => {
            state.callOrder.push('runEngine');
            if (state.engineImpl) {
                return state.engineImpl(request, signal);
            }
            return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
        }),
        prepareLanguageModels: vi.fn(async () => undefined),
        prepareEarlyPrintModels: vi.fn(async () => undefined),
        ...overrides,
    };
}

beforeEach(async () => {
    vi.clearAllMocks();
    state.appReady = true;
    state.tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-raster-cutover-'));
    sourcePdfPath = join(state.tempDir, 'source.pdf');
    await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');
    state.pageSizes = new Map();
    state.openCalls = [];
    state.probeCalls = [];
    state.renderCalls = [];
    state.closeCalls = [];
    state.derivedViewCalls = [];
    state.derivedViewDisposeCalls = 0;
    state.cleanupCalls = 0;
    state.writeSearchablePdfCalls = 0;
    state.mergedPages = [];
    state.pdftoppmCalls = [];
    state.callOrder = [];
    state.rasterBudgetBytes = undefined;
    state.openImpl = null;
    state.probeImpl = null;
    state.renderImpl = null;
    state.closeImpl = null;
    state.derivedViewDisposeImpl = null;
    state.engineImpl = null;
});

afterEach(async () => {
    if (state.tempDir) {
        await rm(state.tempDir, {recursive: true, force: true});
    }
});

describe('P2-13 Desktop OCR D26: geometry planning & scratch splitting', () => {
    it('plans standard, rotated, UserUnit, inset/fractional CropBox, disjoint CropBox, and off-crop MediaBox pages on pdfRasterHost', () => {
        const userUnitPage = makePageSize(1, {
            widthPoints: 200,
            heightPoints: 100,
            mediaWidthPoints: 200,
            mediaHeightPoints: 100,
            userUnit: 2,
            rotation: 90,
        });
        const plan = planOcrPageRaster(userUnitPage, 300);
        expect(plan.hostPlan).toEqual({
            dpi: 300,
            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100},
            rotation: 90,
            userUnit: 2,
            widthPx: 834,
            heightPx: 1667,
            pnmBytes: computePnmByteLength(834, 1667, 3).totalBytes,
            requiresRemoveCrop: false,
        });

        const croppedPage = makePageSize(2, {
            xPoints: -64.5,
            yPoints: -14.5,
            widthPoints: 228,
            heightPoints: 192,
            mediaXPoints: -100,
            mediaYPoints: -50,
            mediaWidthPoints: 300,
            mediaHeightPoints: 300,
            cropXPoints: -64.5,
            cropYPoints: -14.5,
            cropWidthPoints: 228,
            cropHeightPoints: 192,
            rotation: 90,
        });
        const croppedPlan = planOcrPageRaster(croppedPage, 150);
        expect(croppedPlan.hostPlan).toBeDefined();
        expect(croppedPlan.hostPlan!.requiresRemoveCrop).toBe(false);
        expect(croppedPlan.hostPlan!.box).toEqual({
            xPoints: -64.5,
            yPoints: -14.5,
            widthPoints: 228,
            heightPoints: 192,
        });

        const disjointPage = makePageSize(3, {
            xPoints: 250,
            yPoints: 250,
            widthPoints: 150,
            heightPoints: 150,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 200,
            cropXPoints: 250,
            cropYPoints: 250,
            cropWidthPoints: 150,
            cropHeightPoints: 150,
        });
        const disjointPlan = resolveOcrPdfRasterHostPagePlan(disjointPage, 144);
        expect(disjointPlan.kind).toBe('render');
        if (disjointPlan.kind === 'render') {
            expect(disjointPlan.hostPlan.requiresRemoveCrop).toBe(false);
            expect(disjointPlan.hostPlan.box).toEqual({xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200});
        }

        // Explicit mediabox with inset crop routes through a D20 `remove-crop` derived view (no pdftoppm fallback).
        const offCropDecision = resolveOcrPdfRasterHostPagePlan(
            makePageSize(4, {
                renderBox: 'mediabox',
                cropXPoints: 36,
                cropYPoints: 36,
                cropWidthPoints: 500,
                cropHeightPoints: 700,
            }),
            300,
        );
        expect(offCropDecision.kind).toBe('render');
        if (offCropDecision.kind === 'render') {
            expect(offCropDecision.hostPlan.requiresRemoveCrop).toBe(true);
            expect(offCropDecision.hostPlan.box).toEqual({xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792});
        }
    });

    it('routes missing/unprovable geometry to probePage and refuses >45 MP or >40,000 px pages without lowering DPI', () => {
        expect(resolveOcrPdfRasterHostPagePlan(undefined, 300)).toEqual({
            kind: 'probe',
            probeReason: 'missing-geometry',
        });
        expect(resolveOcrPdfRasterHostPagePlan({width: 8.5, height: 11}, 300)).toEqual({
            kind: 'probe',
            probeReason: 'missing-geometry',
        });
        const missingUserUnitPage = makePageSize(1);
        delete missingUserUnitPage.geometry!.userUnit;
        expect(resolveOcrPdfRasterHostPagePlan(missingUserUnitPage, 300)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-user-unit',
        });
        expect(resolveOcrPdfRasterHostPagePlan(makePageSize(1, {userUnit: 0}), 300)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-user-unit',
        });
        expect(resolveOcrPdfRasterHostPagePlan(makePageSize(1, {widthPoints: 0}), 300)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-box',
        });
        expect(
            resolveOcrPdfRasterHostPagePlan(
                makePageSize(1, {widthPoints: 2400, heightPoints: 2400, mediaWidthPoints: 2400, mediaHeightPoints: 2400}),
                300,
            ),
        ).toMatchObject({
            kind: 'refuse',
            refusalReason: 'raster-too-large',
            widthPx: 10_000,
            heightPx: 10_000,
        });
        expect(
            resolveOcrPdfRasterHostPagePlan(
                makePageSize(1, {
                    widthPoints: 7500,
                    heightPoints: 10,
                    mediaWidthPoints: 7500,
                    mediaHeightPoints: 10,
                    userUnit: 2,
                }),
                200,
            ),
        ).toMatchObject({
            kind: 'refuse',
            refusalReason: 'raster-too-large',
            widthPx: 41_667,
            heightPx: 56,
        });
    });

    it('dynamically splits host batches under PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES (1 GiB) while keeping at least 1 page per batch', () => {
        const largePages = Array.from({length: 10}, (_, index) => {
            const pageNumber = index + 1;
            const pageSize = makePageSize(pageNumber, {
                widthPoints: 24 * 72,
                heightPoints: 36 * 72,
                mediaWidthPoints: 24 * 72,
                mediaHeightPoints: 36 * 72,
            });
            const plan = planOcrPageRaster(pageSize, 200);
            expect(plan.hostPlan).toBeDefined();
            return {pageNumber, hostPlan: plan.hostPlan!};
        });

        const chunks = splitOcrHostRasterBatches(largePages, PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES);
        expect(chunks.map((chunk) => chunk.map((page) => page.pageNumber))).toEqual([[1, 2, 3, 4, 5, 6, 7, 8, 9], [10]]);
        for (const chunk of chunks) {
            let retained = 0;
            for (const page of chunk) {
                expect(estimatePdfRasterScratchBytes(page.hostPlan.pnmBytes, retained)).toBeLessThanOrEqual(
                    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                );
                retained += page.hostPlan.pnmBytes;
            }
        }

        const singleSplit = splitOcrHostRasterBatches(largePages.slice(0, 3), 1024);
        expect(singleSplit.map((chunk) => chunk.map((page) => page.pageNumber))).toEqual([[1], [2], [3]]);
    });
});

describe('P2-13 Desktop OCR D26: runOcrJob orchestration, derived views, probing, and K1', () => {
    it('routes multi-page OCR batch through pdfRasterHost with limitPreset=ocr, annotations=enable, closes before engine, and makes 0 pdftoppm calls', async () => {
        const pages = [
            {pageNumber: requirePageNumber(1), languages: ['eng']},
            {pageNumber: requirePageNumber(2), languages: ['eng']},
            {pageNumber: requirePageNumber(3), languages: ['eng']},
        ];
        state.pageSizes.set(1, makePageSize(1));
        state.pageSizes.set(
            2,
            makePageSize(2, {userUnit: 2, widthPoints: 306, heightPoints: 396, mediaWidthPoints: 306, mediaHeightPoints: 396}),
        );
        state.pageSizes.set(3, makePageSize(3, {rotation: 90, xPoints: 18.5, yPoints: 18.5, widthPoints: 500, heightPoints: 700}));

        const result = await runOcrJob(createJob({pages}));
        expect(result.success).toBe(true);
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.openCalls).toHaveLength(1);
        expect(state.openCalls[0]!.limitPreset).toBe('ocr');
        expect(state.openCalls[0]!.expectedSourceWitness).toBeDefined();
        expect(state.renderCalls).toHaveLength(3);
        expect(
            state.renderCalls.map((call) => [
                call.page,
                call.dpi,
                call.userUnit,
                call.rotation,
                call.intent,
                call.annotations,
                call.channels,
            ]),
        ).toEqual([
            [1, 300, 1, 0, 'display', 'enable', 3],
            [2, 300, 2, 0, 'display', 'enable', 3],
            [3, 300, 1, 90, 'display', 'enable', 3],
        ]);
        expect(state.closeCalls).toEqual([{keepStagedOutputs: true, reason: 'OCR raster batch rendered'}]);
        expect(state.cleanupCalls).toBe(1);
        const closeIndex = state.callOrder.indexOf('close:keep');
        const firstEngineIndex = state.callOrder.indexOf('runEngine');
        const cleanupIndex = state.callOrder.indexOf('cleanupStagedOutputs:1');
        expect(closeIndex).toBeGreaterThan(-1);
        expect(firstEngineIndex).toBeGreaterThan(closeIndex);
        expect(cleanupIndex).toBeGreaterThan(firstEngineIndex);
    });

    it('renders off-crop MediaBox pages through one job-scoped remove-crop derived view and disposes it in finally (0 pdftoppm calls)', async () => {
        state.pageSizes.set(1, makePageSize(1));
        state.pageSizes.set(
            2,
            makePageSize(2, {
                renderBox: 'mediabox',
                cropXPoints: 36,
                cropYPoints: 36,
                cropWidthPoints: 500,
                cropHeightPoints: 700,
            }),
        );
        state.pageSizes.set(
            3,
            makePageSize(3, {
                renderBox: 'mediabox',
                cropXPoints: 24,
                cropYPoints: 24,
                cropWidthPoints: 520,
                cropHeightPoints: 720,
            }),
        );

        const result = await runOcrJob(
            createJob({
                pages: [
                    {pageNumber: requirePageNumber(1), languages: ['eng']},
                    {pageNumber: requirePageNumber(2), languages: ['eng']},
                    {pageNumber: requirePageNumber(3), languages: ['eng']},
                ],
            }),
        );
        expect(result.success).toBe(true);
        expect(state.mergedPages).toEqual([1, 2, 3]);
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.derivedViewCalls).toHaveLength(1);
        expect(state.derivedViewCalls[0]!.kind).toBe('remove-crop');
        expect(state.derivedViewCalls[0]!.pages).toEqual([2, 3]);
        expect(state.derivedViewDisposeCalls).toBe(1);

        // Page 1 rendered directly from sourcePdfPath; pages 2 & 3 shared one host job against the derived view!
        const directOpen = state.openCalls.find((call) => call.derivedView === undefined);
        const derivedOpen = state.openCalls.find((call) => call.derivedView !== undefined);
        expect(directOpen?.sourcePath).toBe(sourcePdfPath);
        expect(derivedOpen?.sourcePath).toBe(derivedOpen?.derivedView?.path);
        expect(derivedOpen?.expectedSourceWitness).toBeUndefined();
        expect(state.renderCalls.map((call) => call.page).sort((a, b) => a - b)).toEqual([1, 2, 3]);
    });

    it('propagates unproven native termination from remove-crop derivedView.dispose() fatally', async () => {
        state.pageSizes.set(
            1,
            makePageSize(1, {
                renderBox: 'mediabox',
                cropXPoints: 36,
                cropYPoints: 36,
                cropWidthPoints: 500,
                cropHeightPoints: 700,
            }),
        );
        const disposeUnproven = markUnprovenNativeTermination(new Error('derived view helper stuck'), 'page-ops PID alive');
        state.derivedViewDisposeImpl = async () => {
            throw disposeUnproven;
        };

        await expect(runOcrJob(createJob({pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}]}))).rejects.toBe(disposeUnproven);
        expect(state.pdftoppmCalls).toHaveLength(0);
    });

    it('probes missing/unprovable geometry via job.probePage, renders valid probed pages, and fails oversized/unprovable pages while siblings finish', async () => {
        // Page 1: missing geometry -> probePage returns valid letter page -> renders & merges.
        // Page 2: unprovable box -> probePage returns oversized 10,000x10,000 px -> fails with diagnostic.
        // Page 3: unprovable userUnit -> probePage returns invalid box -> fails with diagnostic.
        // Page 4: valid geometry -> renders & merges.
        state.pageSizes.set(2, makePageSize(2, {widthPoints: 0}));
        state.pageSizes.set(3, makePageSize(3, {userUnit: 0}));
        state.pageSizes.set(4, makePageSize(4));
        state.probeImpl = async (request) => {
            if (request.page === 1) {
                return {seq: 1, page: 1, view: [0, 0, 612, 792], rotate: 0, userUnit: 1};
            }
            if (request.page === 2) {
                return {seq: 2, page: 2, view: [0, 0, 2400, 2400], rotate: 0, userUnit: 1};
            }
            return {seq: 3, page: request.page, view: [0, 0, 0, 0], rotate: 0, userUnit: 1};
        };

        const result = await runOcrJob(
            createJob({
                pages: [1, 2, 3, 4].map((pageNumber) => ({pageNumber: requirePageNumber(pageNumber), languages: ['eng']})),
            }),
        );
        expect(result.success).toBe(true);
        expect(state.mergedPages).toEqual([1, 4]);
        expect(state.probeCalls.map((call) => call.page)).toEqual([1, 2, 3]);
        expect(state.renderCalls.map((call) => call.page).sort((a, b) => a - b)).toEqual([1, 4]);
        expect(result.errors).toEqual(
            expect.arrayContaining([expect.stringMatching(/Page 2:.*exceeds limits/u), expect.stringMatching(/Page 3:.*unprovable/u)]),
        );
        expect(state.pdftoppmCalls).toHaveLength(0);
    });

    it('fails oversized (>45 MP / >40k px) pages with diagnostic without lowering DPI while sibling pages finish (0 pdftoppm calls)', async () => {
        state.pageSizes.set(1, makePageSize(1));
        state.pageSizes.set(2, makePageSize(2, {widthPoints: 2400, heightPoints: 2400, mediaWidthPoints: 2400, mediaHeightPoints: 2400}));
        state.pageSizes.set(3, makePageSize(3));

        const result = await runOcrJob(
            createJob({
                pages: [1, 2, 3].map((pageNumber) => ({pageNumber: requirePageNumber(pageNumber), languages: ['eng']})),
            }),
        );
        expect(result.success).toBe(true);
        expect(state.mergedPages).toEqual([1, 3]);
        expect(state.renderCalls.map((call) => call.page)).toEqual([1, 3]);
        expect(result.errors).toEqual([expect.stringMatching(/Page 2:.*10000x10000.*exceeds limits/u)]);
        expect(state.pdftoppmCalls).toHaveLength(0);
    });

    it('records a page diagnostic on RENDER_FAILED without retrying or falling back to pdftoppm while sibling pages finish', async () => {
        const pages = [
            {pageNumber: requirePageNumber(1), languages: ['eng']},
            {pageNumber: requirePageNumber(2), languages: ['eng']},
            {pageNumber: requirePageNumber(3), languages: ['eng']},
        ];
        state.pageSizes.set(1, makePageSize(1));
        state.pageSizes.set(2, makePageSize(2));
        state.pageSizes.set(3, makePageSize(3));
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 2) {
                throw new PdfRasterHostError('render', 'RENDER_FAILED', 'unsupported operator on page 2');
            }
            const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
            const outputPath = join(stagedDir, `page-${request.page}.ppm`);
            await writeFile(outputPath, bytes);
            return {
                seq: request.page,
                page: request.page,
                outputPath,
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

        const result = await runOcrJob(createJob({pages}));
        expect(result.success).toBe(true);
        expect(state.mergedPages).toEqual([1, 3]);
        expect(result.errors).toEqual(['Page 2: unsupported operator on page 2']);
        expect(state.openCalls).toHaveLength(1);
        expect(state.renderCalls.map((call) => call.page)).toEqual([1, 2, 3]);
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.cleanupCalls).toBe(1);
    });

    it('consumes already-staged host PPMs for pages 1-3 after page 4 hits RANGE_LIMIT_EXCEEDED and reports page 4 failure (0 pdftoppm calls)', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            const pages = [1, 2, 3, 4].map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages: ['eng'],
            }));
            for (const page of pages) {
                state.pageSizes.set(page.pageNumber, makePageSize(page.pageNumber));
            }
            state.renderImpl = async (request, stagedDir) => {
                if (request.page === 4) {
                    throw new PdfRasterHostError('range', 'RANGE_LIMIT_EXCEEDED', 'Aggregate PDF byte-range cap exceeded');
                }
                const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
                const outputPath = join(stagedDir, `page-${request.page}.ppm`);
                await writeFile(outputPath, bytes);
                return {
                    seq: request.page,
                    page: request.page,
                    outputPath,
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

            const result = await runOcrJob(createJob({pages}));
            expect(result.success).toBe(true);
            expect(state.mergedPages).toEqual([1, 2, 3]);
            expect(result.errors).toEqual(['Page 4: Aggregate PDF byte-range cap exceeded']);
            expect(state.openCalls).toHaveLength(1);
            expect(state.renderCalls.map((call) => call.page)).toEqual([1, 2, 3, 4]);
            expect(state.pdftoppmCalls).toHaveLength(0);
            expect(state.cleanupCalls).toBe(1);
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('reports DOCUMENT_OPEN_FAILED cleanly without calling pdftoppm', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            const pages = [
                {pageNumber: requirePageNumber(1), languages: ['eng']},
                {pageNumber: requirePageNumber(2), languages: ['eng']},
            ];
            state.pageSizes.set(1, makePageSize(1));
            state.pageSizes.set(2, makePageSize(2));
            state.openImpl = async () => {
                throw new PdfRasterHostError('open', 'DOCUMENT_OPEN_FAILED', 'malformed xref');
            };

            const result = await runOcrJob(createJob({pages}));
            expect(result.success).toBe(false);
            expect(result.errors).toEqual(['Page 1: malformed xref', 'Page 2: malformed xref']);
            expect(state.openCalls).toHaveLength(1);
            expect(state.pdftoppmCalls).toHaveLength(0);
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('propagates AbortError immediately on cancellation without calling pdftoppm', async () => {
        const controller = new AbortController();
        state.pageSizes.set(1, makePageSize(1));
        state.pageSizes.set(2, makePageSize(2));
        state.renderImpl = async (request) => {
            if (request.page === 1) {
                controller.abort(new DOMException('User canceled OCR', 'AbortError'));
                throw new DOMException('User canceled OCR', 'AbortError');
            }
            throw new Error('Should not reach page 2');
        };

        await expect(
            runOcrJob(
                createJob({
                    pages: [
                        {pageNumber: requirePageNumber(1), languages: ['eng']},
                        {pageNumber: requirePageNumber(2), languages: ['eng']},
                    ],
                    signal: controller.signal,
                }),
            ),
        ).rejects.toMatchObject({name: 'AbortError'});
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.closeCalls).toEqual([{keepStagedOutputs: false, reason: 'User canceled OCR'}]);
    });

    it('propagates K1 TERMINATION_UNPROVEN immediately without calling pdftoppm or deleting staged scratch', async () => {
        state.pageSizes.set(1, makePageSize(1));
        const unprovenError = markUnprovenNativeTermination(
            new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'Hidden PDF raster renderer PID 5001 still running'),
            'Hidden PDF raster renderer PID 5001 still running',
        );
        let retainedStagedPath = '';
        state.renderImpl = async (request, stagedDir) => {
            const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
            retainedStagedPath = join(stagedDir, `page-${request.page}.ppm`);
            await writeFile(retainedStagedPath, bytes);
            return {
                seq: 1,
                page: request.page,
                outputPath: retainedStagedPath,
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
        state.closeImpl = async () => {
            throw unprovenError;
        };

        let caught: unknown;
        try {
            await runOcrJob(createJob({pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}]}));
        } catch (error) {
            caught = error;
        }
        expect(caught).toBe(unprovenError);
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('PID 5001');
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.cleanupCalls).toBe(0);
        expect(existsSync(retainedStagedPath)).toBe(true);
    });

    it('retains staged host directory when a downstream OCR engine lane has unproven termination', async () => {
        state.pageSizes.set(1, makePageSize(1));
        let stagedFilePath = '';
        state.renderImpl = async (request, stagedDir) => {
            const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
            stagedFilePath = join(stagedDir, `page-${request.page}.ppm`);
            await writeFile(stagedFilePath, bytes);
            return {
                seq: 1,
                page: request.page,
                outputPath: stagedFilePath,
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
        const engineUnproven = markUnprovenNativeTermination(new Error('engine lane hung'), 'OCR lane still alive');
        state.engineImpl = async () => {
            throw engineUnproven;
        };

        let caught: unknown;
        try {
            await runOcrJob(createJob({pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}]}));
        } catch (error) {
            caught = error;
        }
        expect(caught).toBe(engineUnproven);
        expect(state.cleanupCalls).toBe(0);
        expect(existsSync(stagedFilePath)).toBe(true);
    });

    it('fails fatally when Electron app is not ready and no raster host opener is injected (0 pdftoppm calls)', async () => {
        state.appReady = false;
        state.pageSizes.set(1, makePageSize(1));
        await expect(runOcrJob(createJob({pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}]}))).rejects.toBeInstanceOf(
            OcrFatalJobError,
        );
        expect(state.openCalls).toHaveLength(0);
        expect(state.pdftoppmCalls).toHaveLength(0);
    });

    it('aborts fatally on SOURCE_REPLACED and DEADLINE_EXCEEDED and never runs the PDF writer', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            const pages = [
                {pageNumber: requirePageNumber(1), languages: ['eng']},
                {pageNumber: requirePageNumber(3), languages: ['eng']},
            ];
            state.pageSizes.set(1, makePageSize(1));
            state.pageSizes.set(3, makePageSize(3));
            let openCount = 0;
            state.openImpl = async (options) => {
                openCount += 1;
                if (openCount === 2) {
                    throw new PdfRasterHostError('open', 'SOURCE_REPLACED', 'PDF source witness does not match pinned revision');
                }
                const stagedDir = join(options.scratchRoot ?? state.tempDir, 'mock-s1-staged');
                await mkdir(stagedDir, {recursive: true});
                return {
                    jobId: 'mock-s1-job',
                    revisionId: 'mock-s1-rev',
                    numPages: 3,
                    rendererPid: 5101,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
                    stagedDir,
                    sourceWitness: options.expectedSourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                    probePage: async (request) => ({seq: 1, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1}),
                    renderPage: async (request) => {
                        state.renderCalls.push(request);
                        const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
                        const outputPath = join(stagedDir, `page-${request.page}.ppm`);
                        await writeFile(outputPath, bytes);
                        return {
                            seq: 1,
                            page: request.page,
                            outputPath,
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
                    },
                    getMetrics: () => ({
                        jobId: 'mock-s1-job',
                        rendererPid: 5101,
                        rendererStartTime: '1000.0',
                        engineIdentity: 'pdfjs-6.3.319',
                        rangeRequests: 1,
                        aggregateReadBytes: 1024,
                        uniqueReadBytes: 1024,
                        pagesRendered: 1,
                        peakScratchReservedBytes: 4096,
                        peakRendererWorkingSetKb: 1024,
                        openDurationMs: 1,
                        closeDurationMs: 1,
                        terminationProven: true,
                    }),
                    close: async () => ({
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved: false,
                        stagedDir,
                    }),
                    cleanupStagedOutputs: async () => {
                        state.cleanupCalls += 1;
                        await rm(stagedDir, {recursive: true, force: true});
                    },
                };
            };

            let caught: unknown;
            try {
                await runOcrJob(createJob({pages}));
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(OcrFatalJobError);
            expect((caught as OcrFatalJobError).cause).toBeInstanceOf(PdfRasterHostError);
            expect((caught as OcrFatalJobError).cause).toMatchObject({code: 'SOURCE_REPLACED'});
            expect(state.writeSearchablePdfCalls).toBe(0);
            expect(state.pdftoppmCalls).toHaveLength(0);

            // Also verify DEADLINE_EXCEEDED stays fatal.
            state.openImpl = null;
            state.renderImpl = async () => {
                throw new PdfRasterHostError('render', 'DEADLINE_EXCEEDED', 'page render deadline exceeded');
            };
            let deadlineCaught: unknown;
            try {
                await runOcrJob(createJob({jobId: 'ocr-deadline-job', pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}]}));
            } catch (error) {
                deadlineCaught = error;
            }
            expect(deadlineCaught).toBeInstanceOf(OcrFatalJobError);
            expect((deadlineCaught as OcrFatalJobError).cause).toMatchObject({code: 'DEADLINE_EXCEEDED'});
            expect(state.pdftoppmCalls).toHaveLength(0);
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('dynamically splits large host-eligible OCR batches in runOcrJob so retainedCallerPagesBytes stays bounded', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            state.rasterBudgetBytes = 450 * 1024 * 1024;
            const pages = Array.from({length: 6}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                languages: ['eng'],
            }));
            for (const page of pages) {
                state.pageSizes.set(
                    page.pageNumber,
                    makePageSize(page.pageNumber, {
                        widthPoints: 24 * 72,
                        heightPoints: 36 * 72,
                        mediaWidthPoints: 24 * 72,
                        mediaHeightPoints: 36 * 72,
                    }),
                );
            }

            const result = await runOcrJob(createJob({pages, options: {renderDpi: 200, supersessionPolicy: 'missing-only'}}));
            expect(result.success).toBe(true);
            expect(state.pdftoppmCalls).toHaveLength(0);
            expect(state.openCalls.length).toBeGreaterThanOrEqual(2);
            expect(state.openCalls.every((call) => call.maxScratchBytes === 450 * 1024 * 1024)).toBe(true);
            expect(state.cleanupCalls).toBe(state.openCalls.length);
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('declines a 60 MiB single-page host render under an 88 MiB scratch budget with diagnostic and admits smaller pages capped at 88 MiB', async () => {
        const budget88MiB = 88 * 1024 * 1024;
        state.rasterBudgetBytes = budget88MiB;
        state.pageSizes.set(
            1,
            makePageSize(1, {
                widthPoints: 25 * 72,
                heightPoints: 20 * 72,
                mediaWidthPoints: 25 * 72,
                mediaHeightPoints: 20 * 72,
            }),
        );
        const declinedResult = await runOcrJob(
            createJob({
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                options: {renderDpi: 200, supersessionPolicy: 'missing-only'},
            }),
        );
        expect(declinedResult.success).toBe(false);
        expect(declinedResult.errors).toEqual([expect.stringMatching(/Page 1:.*scratch/u)]);
        expect(state.openCalls).toHaveLength(0);
        expect(state.pdftoppmCalls).toHaveLength(0);

        state.openCalls = [];
        state.pageSizes.clear();
        state.pageSizes.set(1, makePageSize(1));
        const admittedResult = await runOcrJob(
            createJob({
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                options: {renderDpi: 150, supersessionPolicy: 'missing-only'},
            }),
        );
        expect(admittedResult.success).toBe(true);
        expect(state.openCalls).toHaveLength(1);
        expect(state.openCalls[0]!.maxScratchBytes).toBe(budget88MiB);
        expect(state.pdftoppmCalls).toHaveLength(0);
    });

    it('serializes concurrent pdfRasterHost openings across parallel multi-language OCR lanes so renderer OS PIDs stay exclusive', async () => {
        const pages = [
            {pageNumber: requirePageNumber(1), languages: ['eng']},
            {pageNumber: requirePageNumber(2), languages: ['ell']},
        ];
        state.pageSizes.set(1, makePageSize(1));
        state.pageSizes.set(2, makePageSize(2));
        let activeHostJobs = 0;
        let maxConcurrentHostJobs = 0;
        state.renderImpl = async (request, stagedDir) => {
            activeHostJobs += 1;
            maxConcurrentHostJobs = Math.max(maxConcurrentHostJobs, activeHostJobs);
            await new Promise((resolveDelay) => setTimeout(resolveDelay, 20));
            const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
            const outputPath = join(stagedDir, `page-${request.page}.ppm`);
            await writeFile(outputPath, bytes);
            return {
                seq: 1,
                page: request.page,
                outputPath,
                width: 20,
                height: 20,
                channels: 3,
                format: 'P6',
                bytes: bytes.byteLength,
                headerBytes: 12,
                renderDurationMs: 1,
                downloadDurationMs: 1,
                verifyDurationMs: 1,
                totalDurationMs: 20,
                rendererWorkingSetKb: 1024,
            };
        };
        state.closeImpl = async () => {
            activeHostJobs -= 1;
            return {terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir: state.tempDir};
        };

        const result = await runOcrJob(createJob({pages}));
        expect(result.success).toBe(true);
        expect(state.openCalls).toHaveLength(2);
        expect(maxConcurrentHostJobs).toBe(1);
        expect(state.pdftoppmCalls).toHaveLength(0);
    });

    it('waits for another lane to release its raster under a tight scratch budget so both 30 MiB pages finish on pdfRasterHost (0 pdftoppm calls)', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '2');
        try {
            const budget88MiB = 88 * 1024 * 1024;
            state.rasterBudgetBytes = budget88MiB;
            const sizePts = 16.2 * 72;
            state.pageSizes.set(
                1,
                makePageSize(1, {
                    widthPoints: sizePts,
                    heightPoints: sizePts,
                    mediaWidthPoints: sizePts,
                    mediaHeightPoints: sizePts,
                }),
            );
            state.pageSizes.set(
                2,
                makePageSize(2, {
                    widthPoints: sizePts,
                    heightPoints: sizePts,
                    mediaWidthPoints: sizePts,
                    mediaHeightPoints: sizePts,
                }),
            );
            state.renderImpl = async (request, stagedDir) => {
                const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
                const outputPath = join(stagedDir, `page-${request.page}.ppm`);
                await writeFile(outputPath, bytes);
                return {
                    seq: 1,
                    page: request.page,
                    outputPath,
                    width: 20,
                    height: 20,
                    channels: 3,
                    format: 'P6',
                    bytes: 30 * 1024 * 1024,
                    headerBytes: 12,
                    renderDurationMs: 1,
                    downloadDurationMs: 1,
                    verifyDurationMs: 1,
                    totalDurationMs: 5,
                    rendererWorkingSetKb: 1024,
                };
            };

            const result = await runOcrJob(
                createJob({
                    pages: [
                        {pageNumber: requirePageNumber(1), languages: ['eng']},
                        {pageNumber: requirePageNumber(2), languages: ['ell']},
                    ],
                    options: {renderDpi: 200, supersessionPolicy: 'missing-only'},
                }),
            );
            expect(result.success).toBe(true);
            expect(state.mergedPages).toEqual([1, 2]);
            expect(state.openCalls).toHaveLength(2);
            expect(state.pdftoppmCalls).toHaveLength(0);
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('reclaims unconsumed prefetched page 2 before a 200-DPI host reread of page 1 without deadlocking (0 pdftoppm calls)', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            // Two 16x16" pages stage at 72 DPI (~3.98 MiB each). A 200-DPI reread of page 1
            // needs estimatePdfRasterScratchBytes(29.30 MiB, 0) ≈ 74.60 MiB, which exceeds 76 MiB
            // while page 2's prefetched PPM is held (78.60 MiB > 76 MiB) and fits once reclaimed!
            state.rasterBudgetBytes = 76 * 1024 * 1024;
            const square16In = (pageNumber: number) =>
                makePageSize(pageNumber, {
                    widthPoints: 1152,
                    heightPoints: 1152,
                    mediaWidthPoints: 1152,
                    mediaHeightPoints: 1152,
                });
            state.pageSizes.set(1, square16In(1));
            state.pageSizes.set(2, square16In(2));
            state.renderImpl = async (request, stagedDir) => {
                const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
                const outputPath = join(stagedDir, `page-${request.page}-dpi-${request.dpi}.ppm`);
                await writeFile(outputPath, bytes);
                return {
                    seq: request.page,
                    page: request.page,
                    outputPath,
                    width: 20,
                    height: 20,
                    channels: 3,
                    format: 'P6',
                    bytes: request.dpi === 72 ? 4 * 1024 * 1024 : 31 * 1024 * 1024,
                    headerBytes: 12,
                    renderDurationMs: 1,
                    downloadDurationMs: 1,
                    verifyDurationMs: 1,
                    totalDurationMs: 3,
                    rendererWorkingSetKb: 1024,
                };
            };
            const smallWordsHocr = new TextEncoder().encode(
                tesseractHocr(1152, 1152, [
                    {
                        lines: [
                            {
                                box: [10, 10, 400, 22],
                                words: Array.from({length: 10}, (_, i) => ({
                                    text: `tiny${i}`,
                                    box: [10 + i * 25, 10, 30 + i * 25, 22] as [number, number, number, number],
                                })),
                            },
                        ],
                    },
                ]),
            );
            let engineCallCount = 0;
            state.engineImpl = async () => {
                engineCallCount += 1;
                if (engineCallCount === 1) {
                    return {passes: [{stderr: '', outputs: [smallWordsHocr.slice()]}]};
                }
                return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
            };

            const result = await runOcrJob(
                createJob({
                    pages: [
                        {pageNumber: requirePageNumber(1), languages: ['eng']},
                        {pageNumber: requirePageNumber(2), languages: ['eng']},
                    ],
                    options: {renderDpi: 72, supersessionPolicy: 'missing-only'},
                }),
            );

            expect(result.success).toBe(true);
            expect(state.mergedPages).toEqual([1, 2]);
            expect(state.pdftoppmCalls).toHaveLength(0);
            expect(state.renderCalls.some((call) => call.page === 1 && call.dpi === 200)).toBe(true);
            expect(state.openCalls.length).toBeGreaterThanOrEqual(3);
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('treats host SCRATCH_BUDGET_EXCEEDED after probePage as a bounded page refusal so sibling pages finish and merge (S3)', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            state.rasterBudgetBytes = 64 * 1024 * 1024;
            const pages = [1, 2, 3].map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages: ['eng'],
            }));
            // Missing metadata forces probePage on all three pages; page 2 probes larger than the 64 MiB scratch budget.
            state.probeImpl = async (request) => {
                if (request.page === 2) {
                    return {seq: request.page, page: 2, view: [0, 0, 1440, 2160], userUnit: 1, rotate: 0};
                }
                return {seq: request.page, page: request.page, view: [0, 0, 612, 792], userUnit: 1, rotate: 0};
            };
            state.renderImpl = async (request, stagedDir) => {
                if (request.page === 2) {
                    throw new PdfRasterHostError(
                        'render',
                        'SCRATCH_BUDGET_EXCEEDED',
                        'Required raster scratch 160777216 bytes exceeds job scratch limit 67108864 bytes',
                    );
                }
                const bytes = encodePnm(20, 20, 3, new Uint8Array(20 * 20 * 3).fill(220));
                const outputPath = join(stagedDir, `page-${request.page}.ppm`);
                await writeFile(outputPath, bytes);
                return {
                    seq: request.page,
                    page: request.page,
                    outputPath,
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

            const result = await runOcrJob(createJob({pages, options: {renderDpi: 200, supersessionPolicy: 'missing-only'}}));
            expect(result.success).toBe(true);
            expect(state.mergedPages).toEqual([1, 3]);
            expect(result.errors).toEqual(['Page 2: Required raster scratch 160777216 bytes exceeds job scratch limit 67108864 bytes']);
            expect(state.probeCalls.map((call) => call.page)).toEqual([1, 2, 3]);
            expect(state.pdftoppmCalls).toHaveLength(0);
        } finally {
            vi.unstubAllEnvs();
        }
    });
});
