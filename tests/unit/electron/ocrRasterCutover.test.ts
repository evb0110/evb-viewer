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
});
