import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageNumber } from '@contracts/pageNumbers';
import { computePnmByteLength, encodePnm } from '@ocr-core/ppmRaster';
import { OcrFatalJobError } from '@ocr-core/recognizeOcrPages';
import type { IPdfPageSize } from '@electron/pdf/pdfPageSizes';
import type { ICreatePdfDerivedViewOptions, IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import type {
    IOpenPdfRasterJobOptions,
    IPdfRasterJob,
    IPdfRasterPageProbeRequest,
    IPdfRasterPageProbeResult,
    IPdfRasterPageRequest,
    IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import type { IOcrPageSizeInches } from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import type { IOcrJob } from '@electron/features/ocr/pipeline/runOcrJob';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { tesseractHocr } from '@tests/helpers/tesseractHocr';

const state = vi.hoisted(() => ({
    appReady: true,
    tempDir: '',
    pageSizes: new Map<number, IOcrPageSizeInches>(),
    openCalls: [] as IOpenPdfRasterJobOptions[],
    hostPages: [] as number[][],
    stagedPaths: [] as string[],
    probeCalls: [] as IPdfRasterPageProbeRequest[],
    renderCalls: [] as IPdfRasterPageRequest[],
    closeCalls: [] as Array<{ keepStagedOutputs?: boolean; reason?: string }>,
    derivedViewCalls: [] as ICreatePdfDerivedViewOptions[],
    derivedViewDisposeCalls: 0,
    cleanupCalls: 0,
    writeSearchablePdfCalls: 0,
    mergedPages: [] as number[],
    pdftoppmCalls: [] as Array<{ command: string; args: string[] }>,
    callOrder: [] as string[],
    rasterBudgetBytes: undefined as number | undefined,
    openImpl: null as ((options: IOpenPdfRasterJobOptions) => Promise<IPdfRasterJob>) | null,
    probeImpl: null as ((request: IPdfRasterPageProbeRequest) => Promise<IPdfRasterPageProbeResult>) | null,
    renderImpl: null as ((request: IPdfRasterPageRequest, stagedDir: string) => Promise<IPdfRasterPageResult>) | null,
    closeImpl: null as ((options: Parameters<IPdfRasterJob['close']>[0], stagedDir: string) => ReturnType<IPdfRasterJob['close']>) | null,
    derivedViewDisposeImpl: null as (() => Promise<void>) | null,
    engineImpl: null as
        ((request: unknown, signal: AbortSignal) => Promise<{ passes: Array<{ stderr: string; outputs: Uint8Array[] }> }>) | null,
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
    selectOcrPagesForSupersession: async ({ pages }: { pages: unknown[] }) => ({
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
            state.pdftoppmCalls.push({ command, args });
            throw new Error(`Unexpected native tool invocation (${command}) after P2-13 pdftoppm fallback removal`);
        },
    };
});

vi.mock('@electron/features/ocr/pipeline/writeSearchablePdf', () => ({
    writeSearchablePdf: async ({ sessionId, pages }: { sessionId: string; pages: AsyncIterable<{ pageNumber: number }> }) => {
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
                sourceWitness: options.sourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                witness: { dev: '1', ino: String(100 + viewSeq), size: '1024', mtimeNs: '2' },
                assertCurrent: async () => undefined,
                trackConsumerTerminationProof: () => undefined,
                dispose: async () => {
                    state.derivedViewDisposeCalls += 1;
                    state.callOrder.push('disposeDerivedView');
                    if (state.derivedViewDisposeImpl) {
                        await state.derivedViewDisposeImpl();
                        return { removed: true, terminationProven: true };
                    }
                    await rm(viewPath, { force: true });
                    return { removed: true, terminationProven: true };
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
            const id = ++jobSeq;
            const hostPages: number[] = [];
            state.hostPages.push(hostPages);
            const jobDir = join(options.scratchRoot ?? state.tempDir, `mock-pdf-raster-host-${id}`);
            const stagedDir = join(jobDir, 'staged');
            await mkdir(stagedDir, { recursive: true });
            let seq = 0;
            let jobClosed = false;
            return {
                jobId: `mock-job-${id}`,
                revisionId: `mock-rev-${id}`,
                numPages: Math.max(1, state.pageSizes.size),
                rendererPid: 5000 + id,
                rendererStartTime: '1000.0',
                engineIdentity: 'pdfjs-6.3.319',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                get isClosed() {
                    return jobClosed;
                },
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
                    if (jobClosed) {
                        throw new PdfRasterHostError('render', 'CANCELED', 'PDF raster host job is closed');
                    }
                    hostPages.push(request.page);
                    state.renderCalls.push(request);
                    state.callOrder.push(`renderPage:${request.page}`);
                    if (state.renderImpl) {
                        try {
                            return await state.renderImpl(request, stagedDir);
                        } catch (error) {
                            if (error instanceof PdfRasterHostError && error.stage === 'sink') {
                                jobClosed = true;
                            }
                            throw error;
                        }
                    }
                    return stageMockPage(request, stagedDir, ++seq);
                },
                getMetrics: () => ({
                    jobId: `mock-job-${id}`,
                    rendererPid: 5000 + id,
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
                        const result = await state.closeImpl(closeOptions, stagedDir);
                        if (result.terminationProven) {
                            state.callOrder.push(`proven:${id}`);
                        }
                        return result;
                    }
                    if (!closeOptions?.keepStagedOutputs) {
                        await rm(jobDir, { recursive: true, force: true });
                    }
                    state.callOrder.push(`proven:${id}`);
                    return {
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved: !closeOptions?.keepStagedOutputs,
                        stagedDir,
                    };
                },
                cleanupStagedOutputs: async () => {
                    state.cleanupCalls += 1;
                    state.callOrder.push(`cleanupStagedOutputs:${id}`);
                    await rm(jobDir, { recursive: true, force: true });
                },
            };
        },
    };
});

const { estimatePdfRasterScratchBytes, PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES, PdfRasterHostError } =
    await import('@electron/pdf/pdfRasterHost');
const { OCR_RASTER_LOOKAHEAD_MAX_BYTES, planOcrPageRaster, resolveOcrPdfRasterHostPagePlan, splitOcrHostRasterBatches } =
    await import('@electron/features/ocr/pipeline/popplerStage');
const { runOcrJob } = await import('@electron/features/ocr/pipeline/runOcrJob');
const { getHostResourceProfileSnapshot, initializeHostResourceProfile } = await import('@electron/resources/hostResourceProfile');
const { configureMainJobBroker } = await import('@electron/resources/jobBroker');

try {
    getHostResourceProfileSnapshot();
} catch {
    configureMainJobBroker(
        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) } as never,
            performanceMode: 'auto',
        }),
    );
}

const REVISION_TOKEN = parseDocumentRevisionToken('rev-p213-ocr-1')!;
const FAKE_HOCR = new TextEncoder().encode(
    tesseractHocr(20, 20, [{ lines: [{ box: [2, 2, 18, 12], words: [{ text: 'word', box: [2, 2, 18, 12] }] }] }]),
);

async function stageMockPage(request: IPdfRasterPageRequest, stagedDir: string, seq = request.page): Promise<IPdfRasterPageResult> {
    const channels = request.channels ?? 3;
    const width = 20;
    const height = 20;
    const bytes = encodePnm(width, height, channels, new Uint8Array(width * height * channels).fill(220));
    const outputPath = join(stagedDir, `page-${request.page}-seq${seq}.ppm`);
    await writeFile(outputPath, bytes);
    state.stagedPaths.push(outputPath);
    return {
        seq,
        page: request.page,
        outputPath,
        width,
        height,
        channels,
        format: channels === 1 ? 'P5' : 'P6',
        bytes: bytes.byteLength,
        headerBytes: bytes.byteLength - width * height * channels,
        renderDurationMs: 1,
        downloadDurationMs: 1,
        verifyDurationMs: 1,
        totalDurationMs: 3,
        rendererWorkingSetKb: 1024,
    };
}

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
        ...(userUnit === 1 ? {} : { userUnit }),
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
        pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
        options: { renderDpi: 300, supersessionPolicy: 'missing-only' },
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
            return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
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
    state.hostPages = [];
    state.stagedPaths = [];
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
    vi.unstubAllEnvs();
    if (state.tempDir) {
        await rm(state.tempDir, { recursive: true, force: true });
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
            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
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
            expect(disjointPlan.hostPlan.box).toEqual({ xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 });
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
            expect(offCropDecision.hostPlan.box).toEqual({ xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792 });
        }
    });

    it('routes missing/unprovable geometry to probePage and refuses >45 MP or >40,000 px pages without lowering DPI', () => {
        expect(resolveOcrPdfRasterHostPagePlan(undefined, 300)).toEqual({
            kind: 'probe',
            probeReason: 'missing-geometry',
        });
        expect(resolveOcrPdfRasterHostPagePlan({ width: 8.5, height: 11 }, 300)).toEqual({
            kind: 'probe',
            probeReason: 'missing-geometry',
        });
        const missingUserUnitPage = makePageSize(1);
        delete missingUserUnitPage.geometry!.userUnit;
        expect(resolveOcrPdfRasterHostPagePlan(missingUserUnitPage, 300)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-user-unit',
        });
        expect(resolveOcrPdfRasterHostPagePlan(makePageSize(1, { userUnit: 0 }), 300)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-user-unit',
        });
        expect(resolveOcrPdfRasterHostPagePlan(makePageSize(1, { widthPoints: 0 }), 300)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-box',
        });
        expect(
            resolveOcrPdfRasterHostPagePlan(
                makePageSize(1, { widthPoints: 2400, heightPoints: 2400, mediaWidthPoints: 2400, mediaHeightPoints: 2400 }),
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
        const largePages = Array.from({ length: 11 }, (_, index) => {
            const pageNumber = index + 1;
            const pageSize = makePageSize(pageNumber, {
                widthPoints: 24 * 72,
                heightPoints: 36 * 72,
                mediaWidthPoints: 24 * 72,
                mediaHeightPoints: 36 * 72,
            });
            const plan = planOcrPageRaster(pageSize, 200);
            expect(plan.hostPlan).toBeDefined();
            return { pageNumber, hostPlan: plan.hostPlan! };
        });

        const chunks = splitOcrHostRasterBatches(largePages, PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES);
        expect(chunks.map((chunk) => chunk.map((page) => page.pageNumber))).toEqual([[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], [11]]);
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
            { pageNumber: requirePageNumber(1), languages: ['eng'] },
            { pageNumber: requirePageNumber(2), languages: ['eng'] },
            { pageNumber: requirePageNumber(3), languages: ['eng'] },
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

        const result = await runOcrJob(createJob({ pages }));
        expect(result.success).toBe(true);
        expect(state.mergedPages).toEqual([1, 3]);
        expect(result.errors).toEqual(['Page 2: unsupported operator on page 2']);
        expect(state.hostPages).toHaveLength(2);
        expect(state.hostPages).toEqual(expect.arrayContaining([[1, 2], [3]]));
        expect(state.renderCalls.map((call) => call.page).sort((a, b) => a - b)).toEqual([1, 2, 3]);
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.cleanupCalls).toBe(2);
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
                        { pageNumber: requirePageNumber(1), languages: ['eng'] },
                        { pageNumber: requirePageNumber(2), languages: ['eng'] },
                    ],
                    signal: controller.signal,
                }),
            ),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(state.pdftoppmCalls).toHaveLength(0);
        expect(state.closeCalls).toEqual([{ keepStagedOutputs: false, reason: 'User canceled OCR' }]);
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
            await runOcrJob(createJob({ pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }] }));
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
                { pageNumber: requirePageNumber(1), languages: ['eng'] },
                { pageNumber: requirePageNumber(3), languages: ['eng'] },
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
                await mkdir(stagedDir, { recursive: true });
                return {
                    jobId: 'mock-s1-job',
                    revisionId: 'mock-s1-rev',
                    numPages: 3,
                    rendererPid: 5101,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
                    stagedDir,
                    sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                    probePage: async (request) => ({ seq: 1, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1 }),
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
                        await rm(stagedDir, { recursive: true, force: true });
                    },
                };
            };

            let caught: unknown;
            try {
                await runOcrJob(createJob({ pages }));
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(OcrFatalJobError);
            expect((caught as OcrFatalJobError).cause).toBeInstanceOf(PdfRasterHostError);
            expect((caught as OcrFatalJobError).cause).toMatchObject({ code: 'SOURCE_REPLACED' });
            expect(state.writeSearchablePdfCalls).toBe(0);
            expect(state.pdftoppmCalls).toHaveLength(0);

            // Also verify DEADLINE_EXCEEDED stays fatal.
            state.openImpl = null;
            state.renderImpl = async () => {
                throw new PdfRasterHostError('render', 'DEADLINE_EXCEEDED', 'page render deadline exceeded');
            };
            let deadlineCaught: unknown;
            try {
                await runOcrJob(
                    createJob({ jobId: 'ocr-deadline-job', pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }] }),
                );
            } catch (error) {
                deadlineCaught = error;
            }
            expect(deadlineCaught).toBeInstanceOf(OcrFatalJobError);
            expect((deadlineCaught as OcrFatalJobError).cause).toMatchObject({ code: 'DEADLINE_EXCEEDED' });
            expect(state.pdftoppmCalls).toHaveLength(0);
        } finally {
            vi.unstubAllEnvs();
        }
    });
});

describe('PW-14f desktop raster dispatch', () => {
    const pageNumbers = (first: number, last: number) => Array.from({ length: last - first + 1 }, (_, index) => first + index);
    const knownPages = (numbers: number[]) =>
        numbers.map((pageNumber) => {
            state.pageSizes.set(pageNumber, makePageSize(pageNumber));
            return { pageNumber: requirePageNumber(pageNumber), languages: ['eng'] };
        });

    beforeEach(() => {
        vi.stubEnv('OCR_CONCURRENCY', '1');
    });

    it('dispatches twelve known pages in two windows and hands off the first raster before opening the follow-up', async () => {
        const all = pageNumbers(1, 12);
        const result = await runOcrJob(createJob({ pages: knownPages(all) }));
        expect(result).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages).toEqual([[1, 2], pageNumbers(3, 12)]);
        const firstProof = state.callOrder.findIndex((event) => event.startsWith('proven:'));
        const firstEngine = state.callOrder.indexOf('runEngine');
        expect(firstProof).toBeGreaterThan(-1);
        expect(firstEngine).toBeGreaterThan(firstProof);
        expect(firstEngine).toBeLessThan(state.callOrder.lastIndexOf('openPdfRasterJob'));
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);
    });

    it('uses its two-page first dispatch after restoring two pages from the same selection', async () => {
        const all = pageNumbers(1, 12);
        const job = createJob({ pages: knownPages(all) });
        state.renderImpl = async (request, stagedDir) => {
            if (request.page >= 3) {
                throw new PdfRasterHostError('render', 'RENDER_FAILED', 'fixture interrupted recognition');
            }
            return stageMockPage(request, stagedDir);
        };
        expect(await runOcrJob(job)).toMatchObject({
            success: true,
            errors: pageNumbers(3, 12).map((page) => `Page ${page}: fixture interrupted recognition`),
        });
        expect(state.mergedPages).toEqual([1, 2]);

        state.hostPages = [];
        state.renderImpl = null;
        expect(await runOcrJob(job)).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages).toEqual([[3, 4], pageNumbers(5, 12)]);
    });

    it('consumes the first dispatch on a singleton and respects a gap and a language change across mixed geometry', async () => {
        const selected = [1, ...pageNumbers(3, 12), 13, 14];
        const pages = knownPages(selected);
        pages.at(-2)!.languages = ['ell'];
        pages.at(-1)!.languages = ['ell'];
        state.pageSizes.set(
            4,
            makePageSize(4, {
                rotation: 90,
                userUnit: 2,
                xPoints: -10,
                yPoints: 5,
                widthPoints: 180,
                heightPoints: 320,
            }),
        );

        expect(await runOcrJob(createJob({ pages }))).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(selected);
        expect(state.hostPages).toEqual([[1], pageNumbers(3, 12), [13, 14]]);
        expect(state.renderCalls.find(({ page }) => page === 4)).toMatchObject({ rotation: 90, userUnit: 2, dpi: 300 });
    });

    it('preserves the two-page first dispatch when the first selected page is refused before opening a host', async () => {
        const all = pageNumbers(1, 13);
        const pages = knownPages(all);
        state.pageSizes.set(
            1,
            makePageSize(1, {
                widthPoints: 2400,
                heightPoints: 2400,
                mediaWidthPoints: 2400,
                mediaHeightPoints: 2400,
            }),
        );

        expect(await runOcrJob(createJob({ pages }))).toMatchObject({
            success: true,
            errors: [expect.stringMatching(/Page 1:.*exceeds limits/u)],
        });
        expect(state.mergedPages).toEqual(pageNumbers(2, 13));
        expect(state.hostPages).toEqual([[2, 3], pageNumbers(4, 13)]);
    });

    it.each([
        { extraByte: 0, expected: [[1, 2], pageNumbers(3, 12)] },
        { extraByte: 1, expected: [[1, 2], pageNumbers(3, 11), [12]] },
    ])('admits ten follow-up pages at the exact single-write scratch boundary (short by $extraByte B)', async ({ extraByte, expected }) => {
        const all = pageNumbers(1, 12);
        // At 300 DPI, a 612 × 792 point page is RGB 2550 × 3300 plus its 17-byte P6 header.
        // Single-write staging reserves 1x page bytes + 16 MiB session overhead + retained batch pages.
        const pageBytes = 25_245_017;
        state.rasterBudgetBytes = 16 * 1024 * 1024 + 10 * pageBytes - extraByte;
        expect(await runOcrJob(createJob({ pages: knownPages(all) }))).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages).toEqual(expected);
    });

    it('shrinks the follow-up while the first host still owns its reservation', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '3');
        const all = pageNumbers(1, 12);
        const pageBytes = 25_245_017;
        state.rasterBudgetBytes = 16 * 1024 * 1024 + 10 * pageBytes;
        const followUpQueued = Promise.withResolvers<void>();
        const job = createJob({
            pages: knownPages(all),
            log: (_level, event, detail) => {
                if (event === 'OCR raster batch enqueued' && detail?.firstPage === 3) {
                    followUpQueued.resolve();
                }
            },
        });
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 1) {
                await followUpQueued.promise;
            }
            return stageMockPage(request, stagedDir);
        };

        expect(await runOcrJob(job)).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages[0]).toEqual([1, 2]);
        expect(state.hostPages[1]).toEqual(pageNumbers(3, 9));
        expect(state.hostPages.slice(1).flat()).toEqual(pageNumbers(3, 12));
        expect(state.openCalls[1]?.maxScratchBytes).toBe(8 * pageBytes);
    });

    it('budgets multi-page batch lookahead independently of large free disk space', async () => {
        const all = pageNumbers(1, 10);
        const pages = all.map((pageNumber) => {
            // 24" × 36" @ 200 DPI -> ~98.9 MiB per page (~103.68 MB).
            state.pageSizes.set(
                pageNumber,
                makePageSize(pageNumber, {
                    widthPoints: 24 * 72,
                    heightPoints: 36 * 72,
                    mediaWidthPoints: 24 * 72,
                    mediaHeightPoints: 36 * 72,
                }),
            );
            return { pageNumber: requirePageNumber(pageNumber), languages: ['eng'] };
        });
        // Simulate huge free disk (10 GiB budget): lookahead must remain capped at OCR_RASTER_LOOKAHEAD_MAX_BYTES (512 MiB).
        state.rasterBudgetBytes = 10 * 1024 * 1024 * 1024;
        const result = await runOcrJob(createJob({ pages, options: { renderDpi: 200 } }));
        expect(result).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        // First dispatch: [1, 2]. Remaining 8 pages (~98.9 MiB each) must split at 5 pages (~494 MiB + 16 MiB <= 512 MiB),
        // never silently expanding into a single 8-page (~791 MiB) batch just because single-write scratch dropped 2x -> 1x.
        expect(state.hostPages).toEqual([
            [1, 2],
            [3, 4, 5, 6, 7],
            [8, 9, 10],
        ]);
        for (const call of state.openCalls) {
            expect(call.maxScratchBytes).toBeLessThanOrEqual(OCR_RASTER_LOOKAHEAD_MAX_BYTES);
        }
    });

    it('keeps the queued known-geometry run at six pages while the first run has unmeasured geometry', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '3');
        state.rasterBudgetBytes = 700 * 1024 * 1024;
        const all = pageNumbers(1, 12);
        const pages = knownPages(all);
        state.pageSizes.delete(1);
        state.pageSizes.delete(2);
        const followUpQueued = Promise.withResolvers<void>();
        state.probeImpl = async (request) => {
            await followUpQueued.promise;
            return { seq: request.page, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1 };
        };
        const job = createJob({
            pages,
            log: (_level, event, detail) => {
                if (event === 'OCR raster batch enqueued' && detail?.firstPage === 3) {
                    followUpQueued.resolve();
                }
            },
        });

        expect(await runOcrJob(job)).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.probeCalls.map(({ page }) => page)).toEqual([1, 2]);
        expect(state.hostPages).toEqual([[1, 2], pageNumbers(3, 8), pageNumbers(9, 12)]);
    });

    it('remaps only the unfinished range-limited suffix to fresh runs capped at six', async () => {
        const all = pageNumbers(1, 12);
        let failedDir: string | undefined;
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 5 && failedDir === undefined) {
                failedDir = stagedDir;
                throw new PdfRasterHostError('range', 'RANGE_LIMIT_EXCEEDED', 'Aggregate PDF byte-range cap exceeded');
            }
            return stageMockPage(request, stagedDir);
        };

        expect(await runOcrJob(createJob({ pages: knownPages(all) }))).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages).toEqual([[1, 2], [3, 4, 5], pageNumbers(5, 10), [11, 12]]);
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);
        expect(state.openCalls.map(({ expectedSourceWitness }) => expectedSourceWitness)).toEqual(
            Array.from({ length: 4 }, () => state.openCalls[0]!.expectedSourceWitness),
        );
    });

    it('reports a single-range span refusal without opening a suffix window', async () => {
        const all = pageNumbers(1, 12);
        const reason = 'Single PDF.js range span 67108864 exceeds limit 8388608';
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 5) {
                throw new PdfRasterHostError('range', 'RANGE_LIMIT_EXCEEDED', reason);
            }
            return stageMockPage(request, stagedDir);
        };

        expect(await runOcrJob(createJob({ pages: knownPages(all) }))).toMatchObject({
            success: true,
            errors: pageNumbers(5, 12).map((page) => `Page ${page}: ${reason}`),
        });
        expect(state.mergedPages).toEqual([1, 2, 3, 4]);
        expect(state.hostPages).toEqual([
            [1, 2],
            [3, 4, 5],
        ]);
    });

    it.each(['queued', 'mid-follow-up', 'verified-before-handoff'] as const)(
        'cancels %s, drains opened windows and leaves no searchable PDF or staged PNM',
        async (phase) => {
            const controller = new AbortController();
            const abort = () => controller.abort(new DOMException('Canceled PW-14f witness', 'AbortError'));
            if (phase === 'queued') {
                vi.stubEnv('OCR_CONCURRENCY', '3');
            }
            const followUpQueued = Promise.withResolvers<void>();
            const job = createJob({
                pages: knownPages(pageNumbers(1, 12)),
                signal: controller.signal,
                log: (_level, event, detail) => {
                    if (phase === 'queued' && event === 'OCR raster batch enqueued' && detail?.firstPage === 3) {
                        followUpQueued.resolve();
                    }
                },
            });
            state.renderImpl = async (request, stagedDir) => {
                if (phase === 'queued' && request.page === 1) {
                    await followUpQueued.promise;
                    abort();
                }
                if (phase === 'mid-follow-up' && request.page === 4) {
                    abort();
                }
                request.signal?.throwIfAborted();
                return stageMockPage(request, stagedDir);
            };
            if (phase === 'verified-before-handoff') {
                state.closeImpl = async (_options, stagedDir) => {
                    expect(state.stagedPaths).toHaveLength(2);
                    expect(state.stagedPaths.every(existsSync)).toBe(true);
                    abort();
                    return { terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir };
                };
            }

            await expect(runOcrJob(job)).rejects.toMatchObject({ name: 'AbortError' });
            expect(state.hostPages).toHaveLength(phase === 'mid-follow-up' ? 2 : 1);
            expect(state.closeCalls).toHaveLength(state.hostPages.length);
            expect(state.stagedPaths.filter(existsSync)).toEqual([]);
            expect(state.writeSearchablePdfCalls).toBe(0);
            if (phase !== 'mid-follow-up') {
                expect(job.runEngine).not.toHaveBeenCalled();
            }
        },
    );

    it('fails the entire job on unproven first-window exit without handing off or opening a replacement', async () => {
        vi.stubEnv('OCR_CONCURRENCY', '3');
        const error = markUnprovenNativeTermination(
            new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'PID 5001 still alive'),
            'PID 5001 still alive',
        );
        state.closeImpl = async () => {
            throw error;
        };
        const job = createJob({ pages: knownPages(pageNumbers(1, 12)) });

        await expect(runOcrJob(job)).rejects.toBe(error);
        expect(state.hostPages).toEqual([[1, 2]]);
        expect(job.runEngine).not.toHaveBeenCalled();
        expect(state.writeSearchablePdfCalls).toBe(0);
        expect(state.stagedPaths).toHaveLength(2);
        expect(state.stagedPaths.every(existsSync)).toBe(true);
        expect(state.cleanupCalls).toBe(0);
    });

    it('preserves verified earlier pages and re-dispatches remaining pages after a mid-batch ENOSPC stream teardown', async () => {
        const all = pageNumbers(1, 5);
        const pages = knownPages(all);
        // Keep [3, 4, 5] on demand (below the eager lane-reserve threshold) so this test exercises
        // demand-path mid-batch ENOSPC teardown; eager-path deferral is tested separately below.
        const pageBytes = 25_245_017;
        const threePageScratchBytes = 16 * 1024 * 1024 + 3 * pageBytes;
        state.rasterBudgetBytes = threePageScratchBytes + estimatePdfRasterScratchBytes(pageBytes, 0) - 1;
        let failedPage4Once = false;
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 4 && !failedPage4Once) {
                failedPage4Once = true;
                throw new PdfRasterHostError('sink', 'SCRATCH_BUDGET_EXCEEDED', 'Staged Netpbm write failed: ENOSPC');
            }
            return stageMockPage(request, stagedDir);
        };
        const result = await runOcrJob(createJob({ pages }));
        expect(result.success).toBe(true);
        // Batch 1 renders [1, 2]. Batch 2 starts [3, 4, 5]: page 3 verifies, page 4 fails with
        // sink ENOSPC and revokes the host, so page 3 is preserved (never deleted by a CANCELED
        // page 5 call), and page 5 re-dispatches cleanly on a fresh host!
        expect(state.mergedPages).toEqual([1, 2, 3, 5]);
        expect(result.errors).toEqual(['Page 4: Staged Netpbm write failed: ENOSPC']);
        expect(state.hostPages).toEqual([[1, 2], [3, 4], [5]]);
    });

    it('overlaps eager 1-batch prefetch with recognition in scheduledPages recipe order without chaining past one window', async () => {
        const all = pageNumbers(1, 20);
        const pages = knownPages(all);
        for (const page of pages) {
            if (page.pageNumber === 3 || page.pageNumber === 4 || page.pageNumber === 19 || page.pageNumber === 20) {
                page.languages = ['rus'];
            }
        }
        // Recipe order: [1, 2] (eng), [5..18] (eng), [3, 4] (rus), [19, 20] (rus).
        const enqueuedBatches: Array<{ firstPage: number; lastPage: number; eager: boolean }> = [];
        const page2EnteredEngine = Promise.withResolvers<void>();
        const window2Finished = Promise.withResolvers<void>();
        const releasePage2Engine = Promise.withResolvers<void>();
        let engineCallCount = 0;
        let window2StartedDuringPage2 = false;
        let closeCount = 0;

        state.closeImpl = async (closeOptions, stagedDir) => {
            closeCount += 1;
            if (closeCount === 2) {
                await page2EnteredEngine.promise;
                window2Finished.resolve();
            }
            return {
                terminationProven: true,
                closeDurationMs: 1,
                scratchRemoved: !closeOptions?.keepStagedOutputs,
                stagedDir,
            };
        };

        state.engineImpl = async () => {
            engineCallCount += 1;
            if (engineCallCount === 1) {
                // While page 1 is recognizing, page 2 is still staged in prefetchedRasters -> no eager run yet.
                expect(state.hostPages).toEqual([[1, 2]]);
            }
            if (engineCallCount === 2) {
                // Page 2 took the last staged raster of [1, 2]; gate window 2's close on
                // page 2 actually entering recognition to prove real overlap.
                page2EnteredEngine.resolve();
                await window2Finished.promise;
                window2StartedDuringPage2 = state.hostPages.length === 2;
                // Flush microtasks after window 2 settles to verify settlement never chains to window 3.
                for (let turn = 0; turn < 8; turn += 1) {
                    await new Promise<void>((resolve) => queueMicrotask(resolve));
                }
                expect(state.hostPages).toEqual([[1, 2], pageNumbers(5, 14)]);
                await releasePage2Engine.promise;
            }
            return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
        };

        const jobPromise = runOcrJob(
            createJob({
                pages,
                log: (_level, event, detail) => {
                    if (event === 'OCR raster batch enqueued' && detail) {
                        enqueuedBatches.push({
                            firstPage: Number(detail.firstPage),
                            lastPage: Number(detail.lastPage),
                            eager: Boolean(detail.eager),
                        });
                    }
                },
            }),
        );
        await window2Finished.promise;
        releasePage2Engine.resolve();

        const result = await jobPromise;
        expect(result).toMatchObject({ success: true, errors: [] });
        expect(window2StartedDuringPage2).toBe(true);
        expect(state.hostPages).toEqual([[1, 2], pageNumbers(5, 14), pageNumbers(15, 18), [3, 4], [19, 20]]);
        expect(enqueuedBatches).toEqual([
            { firstPage: 1, lastPage: 2, eager: false },
            { firstPage: 5, lastPage: 14, eager: true },
            { firstPage: 15, lastPage: 18, eager: true },
            { firstPage: 3, lastPage: 4, eager: true },
            { firstPage: 19, lastPage: 20, eager: true },
        ]);
        expect(state.mergedPages).toEqual(all);
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);
    });

    it('handles unjoined eager rejections: routes job-fatal errors to job failure and defers transient scratch refusals to demand without unhandled rejections', async () => {
        const unhandledRejections: unknown[] = [];
        const onUnhandled = (reason: unknown) => {
            unhandledRejections.push(reason);
        };
        process.on('unhandledRejection', onUnhandled);
        try {
            // (a) Unjoined job-fatal SOURCE_REPLACED aborts the job fatally while page 2 is still in engine.
            const pages = knownPages(pageNumbers(1, 6));
            const page2EnteredEngine = Promise.withResolvers<void>();
            let openCount = 0;
            let engineCallCount = 0;
            let page2SignalAborted = false;
            state.openImpl = async (options) => {
                openCount += 1;
                if (openCount === 2) {
                    await page2EnteredEngine.promise;
                    throw new PdfRasterHostError('open', 'SOURCE_REPLACED', 'Source PDF replaced during eager prefetch');
                }
                const stagedDir = join(options.scratchRoot ?? state.tempDir, `eager-fatal-${openCount}`);
                await mkdir(stagedDir, { recursive: true });
                return {
                    jobId: `mock-eager-fatal-${openCount}`,
                    revisionId: `mock-rev-${openCount}`,
                    numPages: 6,
                    rendererPid: 5200 + openCount,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
                    stagedDir,
                    sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                    probePage: async (request) => ({ seq: 1, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1 }),
                    renderPage: async (request) => stageMockPage(request, stagedDir),
                    getMetrics: () => ({
                        jobId: `mock-eager-fatal-${openCount}`,
                        rendererPid: 5200 + openCount,
                        rendererStartTime: '1000.0',
                        engineIdentity: 'pdfjs-6.3.319',
                        rangeRequests: 1,
                        aggregateReadBytes: 1024,
                        uniqueReadBytes: 1024,
                        pagesRendered: 2,
                        peakScratchReservedBytes: 4096,
                        peakRendererWorkingSetKb: 1024,
                        openDurationMs: 1,
                        closeDurationMs: 1,
                        terminationProven: true,
                    }),
                    close: async () => ({ terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir }),
                    cleanupStagedOutputs: async () => {
                        state.cleanupCalls += 1;
                        await rm(stagedDir, { recursive: true, force: true });
                    },
                };
            };
            state.engineImpl = async (_request, signal) => {
                engineCallCount += 1;
                if (engineCallCount === 2) {
                    page2EnteredEngine.resolve();
                    // Never finish page 2 on our own: wait for the unjoined eager fatal error to abort us.
                    await new Promise<void>((_resolve, reject) => {
                        const onAbort = () => {
                            page2SignalAborted = true;
                            reject(signal.reason);
                        };
                        if (signal.aborted) {
                            onAbort();
                            return;
                        }
                        signal.addEventListener('abort', onAbort, { once: true });
                    });
                }
                return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
            };

            let caughtFatal: unknown;
            try {
                await runOcrJob(createJob({ jobId: 'eager-unjoined-fatal', pages }));
            } catch (error) {
                caughtFatal = error;
            }
            for (let turn = 0; turn < 4; turn += 1) {
                await new Promise<void>((resolve) => queueMicrotask(resolve));
            }
            expect(page2SignalAborted).toBe(true);
            expect(caughtFatal).toBeInstanceOf(OcrFatalJobError);
            expect((caughtFatal as OcrFatalJobError).cause).toMatchObject({ code: 'SOURCE_REPLACED' });
            expect(state.writeSearchablePdfCalls).toBe(0);
            expect(state.stagedPaths.filter(existsSync)).toEqual([]);
            expect(unhandledRejections).toEqual([]);

            // (b) Transient scratch refusal unique to an unclaimed eager attempt defers pages to normal demand with zero page errors.
            await rm(join(state.tempDir, 'ocr-checkpoints'), { recursive: true, force: true });
            state.openCalls = [];
            state.hostPages = [];
            state.stagedPaths = [];
            state.mergedPages = [];
            state.writeSearchablePdfCalls = 0;
            openCount = 0;
            engineCallCount = 0;
            const eagerDeferred = Promise.withResolvers<void>();
            const enqueued: Array<{ firstPage: number; lastPage: number; eager: boolean }> = [];
            state.openImpl = async (options) => {
                openCount += 1;
                if (openCount === 2) {
                    throw new PdfRasterHostError('open', 'STAGING_DISK_BUDGET', 'Temporary staging scratch contention');
                }
                const hostPages: number[] = [];
                state.hostPages.push(hostPages);
                const stagedDir = join(options.scratchRoot ?? state.tempDir, `eager-scratch-${openCount}`);
                await mkdir(stagedDir, { recursive: true });
                return {
                    jobId: `mock-eager-scratch-${openCount}`,
                    revisionId: `mock-rev-${openCount}`,
                    numPages: 6,
                    rendererPid: 5300 + openCount,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
                    stagedDir,
                    sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                    probePage: async (request) => ({ seq: 1, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1 }),
                    renderPage: async (request) => {
                        hostPages.push(request.page);
                        return stageMockPage(request, stagedDir);
                    },
                    getMetrics: () => ({
                        jobId: `mock-eager-scratch-${openCount}`,
                        rendererPid: 5300 + openCount,
                        rendererStartTime: '1000.0',
                        engineIdentity: 'pdfjs-6.3.319',
                        rangeRequests: 1,
                        aggregateReadBytes: 1024,
                        uniqueReadBytes: 1024,
                        pagesRendered: hostPages.length,
                        peakScratchReservedBytes: 4096,
                        peakRendererWorkingSetKb: 1024,
                        openDurationMs: 1,
                        closeDurationMs: 1,
                        terminationProven: true,
                    }),
                    close: async () => ({ terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir }),
                    cleanupStagedOutputs: async () => {
                        state.cleanupCalls += 1;
                        await rm(stagedDir, { recursive: true, force: true });
                    },
                };
            };
            state.engineImpl = async () => {
                engineCallCount += 1;
                if (engineCallCount === 2) {
                    // Wait until the unclaimed eager attempt has failed and deferred before page 2 finishes.
                    await eagerDeferred.promise;
                }
                return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
            };

            const result = await runOcrJob(
                createJob({
                    jobId: 'eager-transient-scratch',
                    pages,
                    log: (_level, event, detail) => {
                        if (event === 'OCR raster batch enqueued' && detail) {
                            enqueued.push({
                                firstPage: Number(detail.firstPage),
                                lastPage: Number(detail.lastPage),
                                eager: Boolean(detail.eager),
                            });
                        }
                        if (event === 'Eager OCR raster prefetch deferred after temporary scratch refusal') {
                            eagerDeferred.resolve();
                        }
                    },
                }),
            );
            for (let turn = 0; turn < 4; turn += 1) {
                await new Promise<void>((resolve) => queueMicrotask(resolve));
            }
            expect(result).toMatchObject({ success: true, errors: [] });
            expect(state.mergedPages).toEqual(pageNumbers(1, 6));
            expect(state.hostPages).toEqual([
                [1, 2],
                [3, 4, 5, 6],
            ]);
            expect(enqueued).toEqual([
                { firstPage: 1, lastPage: 2, eager: false },
                { firstPage: 3, lastPage: 6, eager: true },
                { firstPage: 3, lastPage: 6, eager: false },
            ]);
            expect(state.stagedPaths.filter(existsSync)).toEqual([]);
            expect(unhandledRejections).toEqual([]);
        } finally {
            process.off('unhandledRejection', onUnhandled);
        }
    });

    it('reclaims eagerly prefetched rasters for an upsample re-render and never re-prefetches reclaimed pages ahead of demand', async () => {
        const all = pageNumbers(1, 6);
        const pages = all.map((pageNumber) => {
            // 17" × 22" ledger page: ~5.55 MiB at 72 DPI, ~42.80 MiB at 200 DPI (upsample).
            state.pageSizes.set(
                pageNumber,
                makePageSize(pageNumber, {
                    widthPoints: 17 * 72,
                    heightPoints: 22 * 72,
                    mediaWidthPoints: 17 * 72,
                    mediaHeightPoints: 22 * 72,
                }),
            );
            return { pageNumber: requirePageNumber(pageNumber), languages: ['eng'] };
        });
        // 70 MiB fits eager [3..6] at 72 DPI (38.2 MiB) plus 1-lane 72-DPI reserve (21.55 MiB),
        // but a 200-DPI upsample of page 2 (58.8 MiB) must reclaim staged [3..6] (22.2 MiB) to fit.
        state.rasterBudgetBytes = 70 * 1024 * 1024;
        const eagerWindowStaged = Promise.withResolvers<void>();
        const enqueued: Array<{ firstPage: number; lastPage: number; eager: boolean }> = [];
        let closeCount = 0;
        let page2UpsampleTriggered = false;
        const smallTextHocr = new TextEncoder().encode(
            tesseractHocr(20, 20, [
                {
                    lines: [
                        {
                            box: [0, 0, 20, 10],
                            words: Array.from({ length: 12 }, (_, index) => ({
                                text: `wd${index}`,
                                box: [index, 0, index + 2, 10] as [number, number, number, number],
                            })),
                        },
                    ],
                },
            ]),
        );

        state.renderImpl = async (request, stagedDir) => {
            const result = await stageMockPage(request, stagedDir);
            const plan = planOcrPageRaster(state.pageSizes.get(request.page), request.dpi);
            return {
                ...result,
                bytes: plan.hostPlan!.pnmBytes,
            };
        };
        state.closeImpl = async (closeOptions, stagedDir) => {
            closeCount += 1;
            if (closeCount === 2) {
                eagerWindowStaged.resolve();
            }
            return {
                terminationProven: true,
                closeDurationMs: 1,
                scratchRemoved: !closeOptions?.keepStagedOutputs,
                stagedDir,
            };
        };
        let engineCallCount = 0;
        state.engineImpl = async () => {
            engineCallCount += 1;
            if (engineCallCount === 2 && !page2UpsampleTriggered) {
                // Wait until eager [3..6] is staged before requesting a 200-DPI upsample on page 2.
                await eagerWindowStaged.promise;
                page2UpsampleTriggered = true;
                return { passes: [{ stderr: '', outputs: [smallTextHocr.slice()] }] };
            }
            return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
        };

        const result = await runOcrJob(
            createJob({
                pages,
                options: { renderDpi: 72, supersessionPolicy: 'missing-only' },
                log: (_level, event, detail) => {
                    if (event === 'OCR raster batch enqueued' && detail) {
                        enqueued.push({
                            firstPage: Number(detail.firstPage),
                            lastPage: Number(detail.lastPage),
                            eager: Boolean(detail.eager),
                        });
                    }
                },
            }),
        );

        expect(result).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        // [1, 2] first dispatch, [3, 4, 5, 6] eager prefetch (reclaimed), [2] upsample at 200 DPI,
        // then reclaimed pages [3], [4], [5], [6] each render individually on demand without re-prefetching.
        expect(state.hostPages).toEqual([[1, 2], [3, 4, 5, 6], [2], [3], [4], [5], [6]]);
        expect(state.renderCalls.filter((call) => call.page === 2).map((call) => call.dpi)).toEqual([72, 200]);
        expect(enqueued).toEqual([
            { firstPage: 1, lastPage: 2, eager: false },
            { firstPage: 3, lastPage: 6, eager: true },
        ]);
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);
    });

    it('blocks post-drain eager run starts via the draining guard and cleans up all staged files on abrupt teardown', async () => {
        const all = pageNumbers(1, 14);
        const eagerEntered = Promise.withResolvers<void>();
        const releaseEager = Promise.withResolvers<void>();
        let page2DoneThrown = false;
        let engineCallCount = 0;

        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 3) {
                eagerEntered.resolve();
                await releaseEager.promise;
            }
            return stageMockPage(request, stagedDir);
        };
        state.engineImpl = async () => {
            engineCallCount += 1;
            if (engineCallCount === 2) {
                // Ensure eager window [3..12] is in flight before page 2 completes and triggers teardown.
                await eagerEntered.promise;
            }
            return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
        };

        const jobPromise = runOcrJob(
            createJob({
                pages: knownPages(all),
                publish: (progress) => {
                    // Fail onPageDone for page 2 without aborting jobSignal, forcing finally/draining
                    // while eager [3..12] is still in flight and [13, 14] remains unstarted.
                    if (
                        progress.phase === 'processing' &&
                        progress.currentPage === 2 &&
                        progress.processedCount === 2 &&
                        !page2DoneThrown
                    ) {
                        page2DoneThrown = true;
                        queueMicrotask(() => releaseEager.resolve());
                        throw new Error('Progress sink disconnected during teardown');
                    }
                },
            }),
        );

        const result = await jobPromise;
        expect(result.success).toBe(false);
        expect(result.errors).toContain('Critical error: Progress sink disconnected during teardown');
        // Eager window [3..12] drained and cleaned up; window [13, 14] never started after draining began.
        expect(state.hostPages).toEqual([[1, 2], pageNumbers(3, 12)]);
        expect(state.cleanupCalls).toBe(2);
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);
        expect(state.writeSearchablePdfCalls).toBe(0);
    });

    it('skips eager prefetch without mutating chunk maps when tight scratch cannot fit an untrimmed chunk plus lane reserve', async () => {
        const all = pageNumbers(1, 12);
        const pageBytes = 25_245_017;
        const singleLaneReserveBytes = estimatePdfRasterScratchBytes(pageBytes, 0);
        const fullTenPageScratchBytes = 16 * 1024 * 1024 + 10 * pageBytes;

        // Case 1: Budget fits 10 pages on demand, and even 10 pages + 10 MiB, but falls 1 byte short of
        // 10 pages + 1-lane single-page reserve -> eager skips without mutating/fragmenting [3..12],
        // so normal demand renders the full intact 10-page [3..12] window.
        state.rasterBudgetBytes = fullTenPageScratchBytes + singleLaneReserveBytes - 1;
        const enqueuedTight: Array<{ firstPage: number; lastPage: number; eager: boolean }> = [];
        const tightResult = await runOcrJob(
            createJob({
                jobId: 'eager-untrimmed-tight',
                pages: knownPages(all),
                log: (_level, event, detail) => {
                    if (event === 'OCR raster batch enqueued' && detail) {
                        enqueuedTight.push({
                            firstPage: Number(detail.firstPage),
                            lastPage: Number(detail.lastPage),
                            eager: Boolean(detail.eager),
                        });
                    }
                },
            }),
        );
        expect(tightResult).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages).toEqual([[1, 2], pageNumbers(3, 12)]);
        expect(enqueuedTight).toEqual([
            { firstPage: 1, lastPage: 2, eager: false },
            { firstPage: 3, lastPage: 12, eager: false },
        ]);

        // Case 2: Budget fits full 10-page chunk + 1-lane reserve + held page 2 raster -> eager dispatches
        // the full untrimmed [3..12] window cleanly.
        await rm(join(state.tempDir, 'ocr-checkpoints'), { recursive: true, force: true });
        state.hostPages = [];
        state.mergedPages = [];
        state.rasterBudgetBytes = fullTenPageScratchBytes + singleLaneReserveBytes + 4096;
        const enqueuedRoomy: Array<{ firstPage: number; lastPage: number; eager: boolean }> = [];
        const roomyResult = await runOcrJob(
            createJob({
                jobId: 'eager-untrimmed-roomy',
                pages: knownPages(all),
                log: (_level, event, detail) => {
                    if (event === 'OCR raster batch enqueued' && detail) {
                        enqueuedRoomy.push({
                            firstPage: Number(detail.firstPage),
                            lastPage: Number(detail.lastPage),
                            eager: Boolean(detail.eager),
                        });
                    }
                },
            }),
        );
        expect(roomyResult).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        expect(state.hostPages).toEqual([[1, 2], pageNumbers(3, 12)]);
        expect(enqueuedRoomy).toEqual([
            { firstPage: 1, lastPage: 2, eager: false },
            { firstPage: 3, lastPage: 12, eager: true },
        ]);
    });

    it('keeps verified prefix and remaps scratch-refused suffix without single-page fragmentation when demand joins an eager run', async () => {
        // Case A: Partial eager render ([3] succeeds, [4, 5, 6] hit temporary STAGING_DISK_BUDGET)
        // keeps page 3 staged and remaps [4, 5, 6] for a single normal demand batch with zero page errors.
        const all = [1, 2, 3, 4, 5, 6];
        const pages = knownPages(all);
        let openCount = 0;
        const eagerPrefixReady = Promise.withResolvers<void>();
        let engineCallCount = 0;

        state.openImpl = async (options) => {
            openCount += 1;
            const hostPages: number[] = [];
            state.hostPages.push(hostPages);
            const stagedDir = join(options.scratchRoot ?? state.tempDir, `eager-partial-scratch-${openCount}`);
            await mkdir(stagedDir, { recursive: true });
            const currentOpen = openCount;
            return {
                jobId: `mock-partial-${currentOpen}`,
                revisionId: `mock-rev-${currentOpen}`,
                numPages: 6,
                rendererPid: 5400 + currentOpen,
                rendererStartTime: '1000.0',
                engineIdentity: 'pdfjs-6.3.319',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                probePage: async (request) => ({ seq: 1, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1 }),
                renderPage: async (request) => {
                    hostPages.push(request.page);
                    if (currentOpen === 2 && request.page >= 4) {
                        throw new PdfRasterHostError('render', 'STAGING_DISK_BUDGET', 'Transient ENOSPC on suffix');
                    }
                    return stageMockPage(request, stagedDir);
                },
                getMetrics: () => ({
                    jobId: `mock-partial-${currentOpen}`,
                    rendererPid: 5400 + currentOpen,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
                    rangeRequests: 1,
                    aggregateReadBytes: 1024,
                    uniqueReadBytes: 1024,
                    pagesRendered: hostPages.length,
                    peakScratchReservedBytes: 4096,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: true,
                }),
                close: async () => {
                    if (currentOpen === 2) {
                        eagerPrefixReady.resolve();
                    }
                    return { terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir };
                },
                cleanupStagedOutputs: async () => {
                    state.cleanupCalls += 1;
                    await rm(stagedDir, { recursive: true, force: true });
                },
            };
        };
        state.engineImpl = async () => {
            engineCallCount += 1;
            if (engineCallCount === 2) {
                await eagerPrefixReady.promise;
            }
            return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
        };

        const partialResult = await runOcrJob(createJob({ jobId: 'eager-partial-scratch', pages }));
        expect(partialResult).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        // Host 1: [1, 2]; Host 2 (eager): [3] rendered + [4, 5, 6] scratch-refused; Host 3 (demand): [4, 5, 6] intact.
        expect(state.hostPages).toEqual([
            [1, 2],
            [3, 4, 5, 6],
            [4, 5, 6],
        ]);
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);

        // Case B: Demand joins an in-flight eager run [3..6] before that eager run hits STAGING_DISK_BUDGET;
        // joined demand follows the replacement [3..6] chunk intact instead of fragmenting into single page 3.
        await rm(join(state.tempDir, 'ocr-checkpoints'), { recursive: true, force: true });
        state.openCalls = [];
        state.hostPages = [];
        state.stagedPaths = [];
        state.mergedPages = [];
        openCount = 0;
        engineCallCount = 0;
        const releaseEagerScratchRefusal = Promise.withResolvers<void>();
        const eagerRunOpened = Promise.withResolvers<void>();

        state.openImpl = async (options) => {
            openCount += 1;
            if (openCount === 2) {
                eagerRunOpened.resolve();
                await releaseEagerScratchRefusal.promise;
                throw new PdfRasterHostError('open', 'STAGING_DISK_BUDGET', 'Temporary staging contention while joined');
            }
            const hostPages: number[] = [];
            state.hostPages.push(hostPages);
            const stagedDir = join(options.scratchRoot ?? state.tempDir, `eager-joined-scratch-${openCount}`);
            await mkdir(stagedDir, { recursive: true });
            return {
                jobId: `mock-joined-${openCount}`,
                revisionId: `mock-rev-${openCount}`,
                numPages: 6,
                rendererPid: 5500 + openCount,
                rendererStartTime: '1000.0',
                engineIdentity: 'pdfjs-6.3.319',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                probePage: async (request) => ({ seq: 1, page: request.page, view: [0, 0, 612, 792], rotate: 0, userUnit: 1 }),
                renderPage: async (request) => {
                    hostPages.push(request.page);
                    return stageMockPage(request, stagedDir);
                },
                getMetrics: () => ({
                    jobId: `mock-joined-${openCount}`,
                    rendererPid: 5500 + openCount,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-6.3.319',
                    rangeRequests: 1,
                    aggregateReadBytes: 1024,
                    uniqueReadBytes: 1024,
                    pagesRendered: hostPages.length,
                    peakScratchReservedBytes: 4096,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: true,
                }),
                close: async () => ({ terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir }),
                cleanupStagedOutputs: async () => {
                    state.cleanupCalls += 1;
                    await rm(stagedDir, { recursive: true, force: true });
                },
            };
        };
        state.engineImpl = async () => {
            engineCallCount += 1;
            if (engineCallCount === 2) {
                await eagerRunOpened.promise;
                // Let page 2 complete and yield microtasks so demand for page 3 joins the blocked eager run.
                void Promise.resolve()
                    .then(() => new Promise<void>((resolve) => queueMicrotask(resolve)))
                    .then(() => new Promise<void>((resolve) => queueMicrotask(resolve)))
                    .then(() => new Promise<void>((resolve) => queueMicrotask(resolve)))
                    .then(() => new Promise<void>((resolve) => queueMicrotask(resolve)))
                    .then(() => releaseEagerScratchRefusal.resolve());
            }
            return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
        };

        const joinedResult = await runOcrJob(createJob({ jobId: 'eager-joined-scratch', pages: knownPages(all) }));
        expect(joinedResult).toMatchObject({ success: true, errors: [] });
        expect(state.mergedPages).toEqual(all);
        // Demand followed the replacement [3, 4, 5, 6] batch cleanly instead of rendering [3] alone!
        expect(state.hostPages).toEqual([
            [1, 2],
            [3, 4, 5, 6],
        ]);
        expect(state.stagedPaths.filter(existsSync)).toEqual([]);
    });
});
