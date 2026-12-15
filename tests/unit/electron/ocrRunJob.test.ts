import { createHash } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { copyFile, mkdtemp, readdir, readFile, rm, stat, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { tesseractHocr } from '@tests/helpers/tesseractHocr';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import type { IOcrDiagnostic } from '@contracts/electronApiOcr';
import { decodeOcrStructuredPageLayer, type IOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { requirePageNumber } from '@contracts/pageNumbers';
import { ocrPageLayerText } from '@ocr-core/ocrPageLayer';
import { createOcrEnginePool } from '@electron/features/ocr/main/ocrEnginePool';
import type { IOcrEngineLane } from '@electron/features/ocr/main/ocrEngineHostClient';
import { isOcrEngineImageFile } from '@electron/features/ocr/main/ocrEngineHostProtocol';
import { JobBroker } from '@electron/resources/jobBroker';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import type { IOcrHostRasterBatchResult, IRenderOcrPagesWithPdfRasterHostInput } from '@electron/features/ocr/pipeline/popplerStage';
import type { IOcrJob } from '@electron/features/ocr/pipeline/runOcrJob';
import { getScanCleanupEngineHostIdleSnapshot } from '@electron/features/scan-cleanup/public/scanCleanupEngine';

const mocks = vi.hoisted(() => ({
    selectOcrPagesForSupersession: vi.fn(),
    detectSourceDpiDetails: vi.fn(),
    createOcrPageSizeSource: vi.fn(),
    renderOcrPagesWithPdfRasterHost: vi.fn<(input: IRenderOcrPagesWithPdfRasterHostInput) => Promise<IOcrHostRasterBatchResult>>(),
    prepareOcrPageRasterFile: vi.fn(),
    writeSearchablePdf: vi.fn(),
    /** Overrides the scratch budget raster batches are planned and admitted against. */
    rasterBudgetBytes: undefined as number | undefined,
}));

vi.mock('@electron/features/ocr/pipeline/selectOcrPagesForSupersession', () => ({
    selectOcrPagesForSupersession: mocks.selectOcrPagesForSupersession,
}));
vi.mock('@electron/pdf/sourceDpiDetection', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@electron/pdf/sourceDpiDetection')>()),
    detectSourceDpiDetails: mocks.detectSourceDpiDetails,
}));
vi.mock('@electron/features/ocr/pipeline/pdfPageSizeProbe', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    createOcrPageSizeSource: mocks.createOcrPageSizeSource,
}));
vi.mock('@electron/features/ocr/pipeline/popplerStage', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    canUsePdfRasterHost: () => true,
    renderOcrPagesWithPdfRasterHost: mocks.renderOcrPagesWithPdfRasterHost,
}));
vi.mock('@electron/features/ocr/pipeline/tryPreprocessOcrImage', () => ({
    prepareOcrPageRasterFile: mocks.prepareOcrPageRasterFile,
    withOcrScanCleanupSession: <T>(run: () => Promise<T>) => run(),
}));
vi.mock('@electron/features/ocr/pipeline/writeSearchablePdf', () => ({
    writeSearchablePdf: mocks.writeSearchablePdf,
}));
vi.mock('@evb/scan-cleanup/core/resolveRasterHandoff', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@evb/scan-cleanup/core/resolveRasterHandoff')>();
    return {
        ...actual,
        resolveRasterBudgetBytes: (availableBytes: number | null) =>
            mocks.rasterBudgetBytes ?? actual.resolveRasterBudgetBytes(availableBytes),
    };
});

const ocrRuntimePolicy = await import('@electron/features/ocr/main/ocrRuntimePolicy');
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

const REVISION_TOKEN = parseDocumentRevisionToken('rev-original-1')!;
/** The hOCR of a 100 x 100 page raster holding one word. */
const FAKE_HOCR = new TextEncoder().encode(
    tesseractHocr(100, 100, [{ lines: [{ box: [10, 10, 90, 30], words: [{ text: 'hello', box: [10, 10, 90, 30] }] }] }]),
);
const BLANK_HOCR = new TextEncoder().encode(tesseractHocr(100, 100, []));

let tempDir: string;
let sourcePdfPath: string;
let pageSizeClose: ReturnType<typeof vi.fn>;
let pageSizeRead: ReturnType<typeof vi.fn>;
let mergedPageNumbers: number[];
let onMergeStart: (() => Promise<void>) | undefined;
let hostRenderSeq = 0;

async function writeMockHostTargets(
    input: IRenderOcrPagesWithPdfRasterHostInput,
    options?: { bytesForPage?: (pageNumber: number) => number },
): Promise<IOcrHostRasterBatchResult> {
    const renderedPages: IOcrHostRasterBatchResult['renderedPages'] = [];
    for (const target of input.targets) {
        hostRenderSeq += 1;
        const outputPath = join(tempDir, `host-page-${target.pageNumber}-${hostRenderSeq}.ppm`);
        await writeFile(outputPath, 'P5\n1 1\n255\n\x00');
        const defaultBytes = target.kind === 'render' ? target.hostPlan.pnmBytes : 16;
        renderedPages.push({
            pageNumber: target.pageNumber,
            outputPath,
            bytes: options?.bytesForPage ? options.bytesForPage(target.pageNumber) : defaultBytes,
            width: 100,
            height: 100,
        });
    }
    return { renderedPages, failedPages: [] };
}

function createJob(overrides: Partial<IOcrJob> = {}): IOcrJob {
    return {
        jobId: 'job-1',
        sourcePdfPath,
        documentRevision: {
            version: 1,
            documentRef: sourcePdfPath,
            authority: 'electron-working-copy',
            token: REVISION_TOKEN,
            contentRevision: 1,
            mintedAt: 1,
        } as IOcrJob['documentRevision'],
        pages: [
            { pageNumber: requirePageNumber(1), languages: ['eng'] },
            { pageNumber: requirePageNumber(2), languages: ['eng'] },
        ],
        options: { renderDpi: 150, supersessionPolicy: 'missing-only' },
        paths: {
            tessdataPath: tempDir,
            pdfPageOpsBinary: '/bin/evb-pdf-page-ops',
            tempDir,
        },
        signal: new AbortController().signal,
        publish: vi.fn(),
        log: vi.fn(),
        engineChargesBroker: true,
        runEngine: vi.fn(async () => ({
            passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }],
        })),
        prepareLanguageModels: vi.fn(async () => undefined),
        prepareEarlyPrintModels: vi.fn(async () => undefined),
        ...overrides,
    };
}

describe('runOcrJob', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        mocks.rasterBudgetBytes = undefined;
        hostRenderSeq = 0;
        tempDir = await mkdtemp(join(tmpdir(), 'evb-run-ocr-job-'));
        sourcePdfPath = join(tempDir, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');
        pageSizeClose = vi.fn(async () => undefined);
        pageSizeRead = vi.fn(async () => ({ status: 'available', pageSizes: new Map() }));
        mergedPageNumbers = [];
        onMergeStart = undefined;
        mocks.createOcrPageSizeSource.mockReturnValue({ read: pageSizeRead, close: pageSizeClose });
        mocks.detectSourceDpiDetails.mockResolvedValue(null);
        mocks.selectOcrPagesForSupersession.mockImplementation(async ({ pages }: { pages: unknown[] }) => ({
            pages,
            warnings: [],
            diagnostics: [],
        }));
        mocks.renderOcrPagesWithPdfRasterHost.mockImplementation((input: IRenderOcrPagesWithPdfRasterHostInput) =>
            writeMockHostTargets(input),
        );
        mocks.prepareOcrPageRasterFile.mockImplementation(async ({ renderedPath }: { renderedPath: string }) => ({
            width: 100,
            height: 100,
            image: { kind: 'file', path: renderedPath, width: 100, height: 100 },
        }));
        mocks.writeSearchablePdf.mockImplementation(
            async ({ sessionId, pages }: { sessionId: string; pages: AsyncIterable<{ pageNumber: number }> }) => {
                await onMergeStart?.();
                for await (const checkpoint of pages) {
                    mergedPageNumbers.push(checkpoint.pageNumber);
                }
                if (mergedPageNumbers.length === 0) {
                    throw new Error('Cannot write searchable PDF without recognized page checkpoints');
                }
                const mergedPath = join(tempDir, `${sessionId}-merged.pdf`);
                await writeFile(mergedPath, '%PDF-1.7\nmerged\n%%EOF\n');
                return mergedPath;
            },
        );
    });

    afterEach(async () => {
        await rm(tempDir, { recursive: true, force: true });
    });

    it('reports per-page host batch failures while sibling pages finish and merge', async () => {
        const pages = Array.from({ length: 3 }, (_, index) => ({ pageNumber: requirePageNumber(index + 1), languages: ['eng'] }));
        pageSizeRead.mockResolvedValue({
            status: 'available',
            pageSizes: new Map(pages.map((page) => [page.pageNumber, { width: 8.5, height: 11 }])),
        });
        mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
            const partial = await writeMockHostTargets({
                ...input,
                targets: input.targets.filter((target) => target.pageNumber !== 2),
            });
            return {
                renderedPages: partial.renderedPages,
                failedPages: input.targets.some(({ pageNumber }) => pageNumber === 2)
                    ? [{ pageNumber: 2, code: 'RENDER_FAILED', message: 'host failed on page 2' }]
                    : [],
            };
        });

        const result = await runOcrJob(createJob({ pages }));

        expect(result.success).toBe(true);
        expect(
            mocks.renderOcrPagesWithPdfRasterHost.mock.calls.map(([input]) => input.targets.map(({ pageNumber }) => pageNumber)),
        ).toEqual([[1, 2], [3]]);
        expect(mergedPageNumbers).toEqual([1, 3]);
        expect(result.errors).toEqual(['Page 2: host failed on page 2']);
    });

    it('resumes a two-page job without reading page 1 again and writes only the pages each run accepted', async () => {
        const rendered: number[] = [];
        mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
            rendered.push(...input.targets.map((target) => target.pageNumber));
            return writeMockHostTargets(input);
        });
        let pageTwo: 'fails' | 'blank' | 'reads' = 'fails';
        const runEngine = vi.fn(async (request: unknown) => {
            const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request))?.[1]);
            if (pageNumber === 2 && pageTwo === 'fails') {
                throw new Error('engine failed on page 2');
            }
            const hocr = pageNumber === 2 && pageTwo === 'blank' ? BLANK_HOCR : FAKE_HOCR;
            return { passes: [{ stderr: '', outputs: [hocr.slice()] }] };
        });

        const first = await runOcrJob(createJob({ runEngine }));
        expect(first.success).toBe(true);
        expect(mergedPageNumbers).toEqual([1]);

        // Page 1 restores from its checkpoint; page 2 reads without words and keeps its layer.
        rendered.length = 0;
        mergedPageNumbers = [];
        pageTwo = 'blank';
        const second = await runOcrJob(createJob({ runEngine }));
        expect(rendered).toEqual([2]);
        expect(mergedPageNumbers).toEqual([1]);
        expect(second.diagnostics).toContainEqual(expect.objectContaining({ code: 'OCR_NO_TEXT_RECOGNIZED', pageNumber: 2 }));

        rendered.length = 0;
        mergedPageNumbers = [];
        pageTwo = 'reads';
        const third = await runOcrJob(createJob({ runEngine }));
        expect(third.success).toBe(true);
        expect(rendered).toEqual([2]);
        expect(mergedPageNumbers).toEqual([1, 2]);
    });

    it('reads a page again on the next run when its checkpoint came from a fallback', async () => {
        const rendered: number[] = [];
        mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
            rendered.push(...input.targets.map((target) => target.pageNumber));
            return writeMockHostTargets(input);
        });
        let degraded = true;
        mocks.prepareOcrPageRasterFile.mockImplementation(
            async ({ renderedPath, pageNumber }: { renderedPath: string; pageNumber: number }) => ({
                width: 100,
                height: 100,
                image: { kind: 'file', path: renderedPath, width: 100, height: 100 },
                ...(pageNumber === 1 && degraded
                    ? {
                          diagnostic: {
                              code: 'OCR_PREPROCESSING_FAILED',
                              severity: 'warning',
                              pageNumber: requirePageNumber(1),
                              message: 'cleanup failed; raw render used',
                          } satisfies IOcrDiagnostic,
                      }
                    : {}),
            }),
        );

        await runOcrJob(createJob());
        expect(rendered.sort()).toEqual([1, 2]);
        expect(mergedPageNumbers).toEqual([1, 2]);

        rendered.length = 0;
        mergedPageNumbers = [];
        degraded = false;
        const retried = await runOcrJob(createJob());
        expect(rendered).toEqual([1]);
        expect(mergedPageNumbers).toEqual([1, 2]);
        expect(retried.diagnostics ?? []).not.toContainEqual(expect.objectContaining({ code: 'OCR_PREPROCESSING_FAILED' }));
    });

    it('unlinks failed raster files on normal errors and preserves partial results, revision token, hash, and cleanup ack', async () => {
        const renderedPaths: string[] = [];
        let rasterStatCodesAtMerge: Array<string | undefined> = [];
        const pageDiagnostic: IOcrDiagnostic = {
            code: 'OCR_PREPROCESSING_FAILED',
            severity: 'warning',
            pageNumber: requirePageNumber(2),
            message: 'Cleanup fell back to rendered raster',
        };
        mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
            const result = await writeMockHostTargets(input);
            renderedPaths.push(...result.renderedPages.map((page) => page.outputPath));
            return result;
        });
        mocks.prepareOcrPageRasterFile.mockImplementation(
            async ({ renderedPath, pageNumber }: { renderedPath: string; pageNumber: number }) => {
                if (pageNumber === 1) {
                    throw new Error('raster cleanup crashed');
                }
                return {
                    width: 100,
                    height: 100,
                    image: { kind: 'file', path: renderedPath, width: 100, height: 100 },
                    diagnostic: pageDiagnostic,
                };
            },
        );
        onMergeStart = async () => {
            rasterStatCodesAtMerge = await Promise.all(
                renderedPaths.map((path) =>
                    stat(path).then(
                        () => 'EXISTS',
                        (error: NodeJS.ErrnoException) => error.code,
                    ),
                ),
            );
        };

        const result = await runOcrJob(createJob());

        expect(result.success).toBe(true);
        if (!result.success) {
            throw new Error('expected partial success');
        }
        expect(mergedPageNumbers).toEqual([2]);
        expect(result.sourceDocumentRevisionToken).toBe(REVISION_TOKEN);
        expect(result.requiresCleanupAck).toBe(true);
        expect(result.resultSha256).toBe(createHash('sha256').update('%PDF-1.7\nmerged\n%%EOF\n').digest('hex'));
        expect(result.errors).toEqual(['Page 1: raster cleanup crashed']);
        expect(result.diagnostics).toEqual([pageDiagnostic]);
        expect(renderedPaths).toHaveLength(2);
        expect(rasterStatCodesAtMerge).toEqual(['ENOENT', 'ENOENT']);
        await expect(stat(result.pdfPath)).resolves.toBeDefined();
        expect(pageSizeClose).toHaveBeenCalledOnce();
    });

    it('aborts and retains rendered rasters and session files when raster preparation has unproven native termination', async () => {
        const unprovenError = markUnprovenNativeTermination(new Error('native helper still running'), 'pid still alive');
        let renderedPath = '';
        mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
            const result = await writeMockHostTargets(input);
            renderedPath = result.renderedPages[0]!.outputPath;
            return result;
        });
        mocks.prepareOcrPageRasterFile.mockRejectedValueOnce(unprovenError);

        await expect(
            runOcrJob(
                createJob({
                    pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                }),
            ),
        ).rejects.toBe(unprovenError);

        await expect(stat(renderedPath)).resolves.toBeDefined();
        const files = await readdir(tempDir);
        expect(files.some((name) => name.endsWith('.ppm'))).toBe(true);
        expect(pageSizeClose).toHaveBeenCalledOnce();
    });

    it('holds the checkpoint directory a page engine of unproven exit may read until its exit is proven', async () => {
        const proof = Promise.withResolvers<boolean>();
        const checkpointDirs: string[] = [];
        interface IMergeInput {
            sessionId: string;
            pages: AsyncIterable<{ layerPath: string }>;
            onInputsRetained?: (exitProof: Promise<boolean>) => void;
        }
        const merge =
            (retain: boolean) =>
            async ({ sessionId, pages, onInputsRetained }: IMergeInput) => {
                for await (const checkpoint of pages) {
                    checkpointDirs.push(dirname(checkpoint.layerPath));
                }
                if (retain) {
                    onInputsRetained?.(proof.promise);
                    throw markUnprovenNativeTermination(new Error('canceled'), 'page engine did not confirm exit');
                }
                const mergedPath = join(tempDir, `${sessionId}-merged.pdf`);
                await writeFile(mergedPath, '%PDF-1.7\nmerged\n%%EOF\n');
                return mergedPath;
            };
        const job = () => createJob({ pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }] });

        mocks.writeSearchablePdf.mockImplementationOnce(merge(true));
        await expect(runOcrJob(job())).rejects.toThrow('canceled');
        const retainedDir = checkpointDirs.at(-1)!;
        // Old enough for the stale sweep, which still keeps it.
        const weeksAgo = new Date(Date.now() - 30 * 24 * 60 * 60 * 1000);
        await utimes(retainedDir, weeksAgo, weeksAgo);

        mocks.writeSearchablePdf.mockImplementationOnce(merge(false));
        await expect(runOcrJob(job())).resolves.toMatchObject({ success: true });
        // The rerun wrote its checkpoints elsewhere, leaving the engine's inputs as they were.
        expect(checkpointDirs.at(-1)).not.toBe(retainedDir);
        await expect(stat(join(retainedDir, 'page-1.layer.json'))).resolves.toBeDefined();

        proof.resolve(true);
        await proof.promise;
        mocks.writeSearchablePdf.mockImplementationOnce(merge(false));
        await expect(runOcrJob(job())).resolves.toMatchObject({ success: true });
        // Once the engine is proven gone, the job's own directory serves it again.
        expect(checkpointDirs.at(-1)).toBe(retainedDir);
    });

    it('keeps the page raster on disk until a canceled engine lane confirms exit, and retains it if exit times out', async () => {
        const createDelayedExitLane = (exitGate: Promise<void>, onMessagePath: (path: string) => void): IOcrEngineLane => {
            const emitter = new EventEmitter();
            let exited = false;
            return {
                on: (event, listener) => emitter.on(event, listener),
                off: (event, listener) => emitter.off(event, listener),
                postMessage: (message) => {
                    if (!(message.request.image instanceof Uint8Array)) {
                        onMessagePath(message.request.image.path);
                    }
                },
                terminate: async () => {
                    await exitGate;
                    if (!exited) {
                        exited = true;
                        emitter.emit('exit', 0);
                    }
                },
            };
        };

        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 1024 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 2,
        });

        // Case 1: Delayed lane exit completes within timeout -> raster stays intact while lane runs, then unlinks after exit.
        const exitGate1 = Promise.withResolvers<void>();
        const started1 = Promise.withResolvers<string>();
        const pool1 = createOcrEnginePool({
            size: () => 1,
            tessdataDir: tempDir,
            broker,
            exitProofTimeoutMs: 5_000,
            startLane: () => createDelayedExitLane(exitGate1.promise, (path) => started1.resolve(path)),
        });
        const abort1 = new AbortController();
        const job1 = runOcrJob(
            createJob({
                pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                signal: abort1.signal,
                engineChargesBroker: true,
                runEngine: (request, signal) => pool1.run(request, signal),
            }),
        );
        try {
            const rasterPath1 = await started1.promise;
            vi.useFakeTimers();
            abort1.abort(new DOMException('cancel delayed exit', 'AbortError'));
            await vi.advanceTimersByTimeAsync(1_000);
            vi.useRealTimers();
            // Lane has not acknowledged exit yet -> raster file MUST still exist on disk.
            await expect(stat(rasterPath1)).resolves.toBeDefined();

            exitGate1.resolve();
            await expect(job1).rejects.toMatchObject({ name: 'AbortError' });
            await expect(stat(rasterPath1)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            vi.useRealTimers();
            exitGate1.resolve();
            pool1.terminate();
            await job1.catch(() => undefined);
        }

        // Case 2: Wedged lane never acknowledges exit -> unproven termination propagates and raster is retained.
        const exitGate2 = Promise.withResolvers<void>();
        const started2 = Promise.withResolvers<string>();
        const pool2 = createOcrEnginePool({
            size: () => 1,
            tessdataDir: tempDir,
            broker,
            exitProofTimeoutMs: 5_000,
            startLane: () => createDelayedExitLane(exitGate2.promise, (path) => started2.resolve(path)),
        });
        const abort2 = new AbortController();
        const job2 = runOcrJob(
            createJob({
                jobId: 'job-wedged',
                pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                signal: abort2.signal,
                engineChargesBroker: true,
                runEngine: (request, signal) => pool2.run(request, signal),
            }),
        );
        const job2Error = job2.then(
            () => null,
            (caught: unknown) => caught,
        );
        try {
            const rasterPath2 = await started2.promise;
            vi.useFakeTimers();
            abort2.abort(new DOMException('cancel wedged exit', 'AbortError'));
            await vi.advanceTimersByTimeAsync(5_000);
            vi.useRealTimers();
            const wedgedError = await job2Error;
            expect(getUnprovenNativeTerminationDetail(wedgedError)).toBeDefined();
            await expect(stat(rasterPath2)).resolves.toBeDefined();

            // Once the late exit acknowledgement finally arrives, deferred cleanup removes the raster.
            exitGate2.resolve();
            await vi.waitFor(async () => {
                await expect(stat(rasterPath2)).rejects.toMatchObject({ code: 'ENOENT' });
            });
        } finally {
            vi.useRealTimers();
            exitGate2.resolve();
            pool2.terminate();
            await job2.catch(() => undefined);
        }

        // Case 3: Parallel 2-lane job where lane 1 is stuck and aborts the job while sibling lane 2 exits cleanly ->
        // sibling lane 2's raster is unlinked immediately without waiting for lane 1's stuck exit.
        const stuckExit = Promise.withResolvers<void>();
        const lanePaths: string[] = [];
        const bothStarted = Promise.withResolvers<void>();
        let stuckEmitter: EventEmitter | null = null;
        let laneIndex = 0;
        const pool3 = createOcrEnginePool({
            size: () => 2,
            tessdataDir: tempDir,
            broker,
            exitProofTimeoutMs: 5_000,
            startLane: () => {
                const isStuck = laneIndex++ === 0;
                const emitter = new EventEmitter();
                if (isStuck) {
                    stuckEmitter = emitter;
                }
                let exited = false;
                return {
                    on: (event, listener) => emitter.on(event, listener),
                    off: (event, listener) => emitter.off(event, listener),
                    postMessage: (message) => {
                        if (!(message.request.image instanceof Uint8Array)) {
                            lanePaths.push(message.request.image.path);
                            if (lanePaths.length === 2) {
                                bothStarted.resolve();
                            }
                        }
                    },
                    terminate: async () => {
                        if (isStuck) {
                            await stuckExit.promise;
                        }
                        if (!exited) {
                            exited = true;
                            emitter.emit('exit', 0);
                        }
                    },
                };
            },
        });
        // Pin policy to 2 lanes regardless of host RAM / CPU count so both lanes always start.
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 2,
            modelDownloadConcurrency: 3,
        });
        vi.stubEnv('OCR_CONCURRENCY', '2');
        try {
            const job3 = runOcrJob(
                createJob({
                    jobId: 'job-parallel-sibling',
                    pages: [
                        { pageNumber: requirePageNumber(1), languages: ['eng'] },
                        { pageNumber: requirePageNumber(2), languages: ['eng'] },
                    ],
                    engineChargesBroker: true,
                    runEngine: (request, signal) => pool3.run(request, signal),
                }),
            );
            const job3Error = job3.then(
                () => null,
                (caught: unknown) => caught,
            );
            await bothStarted.promise;
            vi.useFakeTimers();
            // Emit lane 1's error only after both lanes have posted their rasters.
            stuckEmitter!.emit('error', new Error('lane 1 stuck'));
            await vi.advanceTimersByTimeAsync(5_000);
            vi.useRealTimers();
            const err3 = await job3Error;
            expect(getUnprovenNativeTerminationDetail(err3)).toBeDefined();
            // Stuck lane 1's raster stays on disk; cleanly exited sibling lane 2's raster is already unlinked.
            await expect(stat(lanePaths[0]!)).resolves.toBeDefined();
            await expect(stat(lanePaths[1]!)).rejects.toMatchObject({ code: 'ENOENT' });

            stuckExit.resolve();
            await vi.waitFor(async () => {
                await expect(stat(lanePaths[0]!)).rejects.toMatchObject({ code: 'ENOENT' });
            });
        } finally {
            vi.useRealTimers();
            policySpy.mockRestore();
            vi.unstubAllEnvs();
            stuckExit.resolve();
            pool3.terminate();
        }
    });

    it('groups mixed-language pages within a batch, keeps mixed-DPI pages in document order, and merges in exact document order', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            // Alternating source DPIs across 6 pages: [150, 300, 150, 200, 300, 150].
            const dpiByPage = new Map<number, number>([
                [1, 150],
                [2, 300],
                [3, 150],
                [4, 200],
                [5, 300],
                [6, 150],
            ]);
            mocks.detectSourceDpiDetails.mockResolvedValue({
                documentDpi: 300,
                getPageRaster: async (pageNumber: number) => ({ dpi: dpiByPage.get(pageNumber)! }),
            });
            const recognizedOrder: Array<{ pageNumber: number; dpi: string }> = [];
            mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
                for (const target of input.targets) {
                    const dpi = target.kind === 'render' ? target.hostPlan.dpi : target.dpi;
                    recognizedOrder.push({ pageNumber: target.pageNumber, dpi: String(dpi) });
                }
                return writeMockHostTargets(input);
            });

            const result = await runOcrJob(
                createJob({
                    pages: [1, 2, 3, 4, 5, 6].map((pageNumber) => ({
                        pageNumber: requirePageNumber(pageNumber),
                        languages: ['eng'],
                    })),
                    options: { supersessionPolicy: 'missing-only' },
                }),
            );

            expect(result.success).toBe(true);
            // Resolution is a per-call engine parameter, so one warm instance reads every page in document order.
            expect(recognizedOrder).toEqual([
                { pageNumber: 1, dpi: '150' },
                { pageNumber: 2, dpi: '300' },
                { pageNumber: 3, dpi: '150' },
                { pageNumber: 4, dpi: '200' },
                { pageNumber: 5, dpi: '300' },
                { pageNumber: 6, dpi: '150' },
            ]);
            // Checkpointed pages merge back in exact original document order.
            expect(mergedPageNumbers).toEqual([1, 2, 3, 4, 5, 6]);

            // Primary-first language order keeps `['eng', 'ara']` and `['ara', 'eng']` distinct
            // while grouping identical Primary-first plans (`['eng', 'ara']` with `['eng', 'ara', 'eng']`,
            // and `['rus']` with `['rus']`).
            recognizedOrder.length = 0;
            mergedPageNumbers = [];
            const langOrder: number[] = [];
            mocks.detectSourceDpiDetails.mockResolvedValue(null);
            mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
                for (const target of input.targets) {
                    langOrder.push(target.pageNumber);
                }
                return writeMockHostTargets(input);
            });

            const langResult = await runOcrJob(
                createJob({
                    jobId: 'job-mixed-lang',
                    pages: [
                        { pageNumber: requirePageNumber(1), languages: ['eng', 'ara'] },
                        { pageNumber: requirePageNumber(2), languages: ['rus'] },
                        { pageNumber: requirePageNumber(3), languages: ['ara', 'eng'] },
                        { pageNumber: requirePageNumber(4), languages: ['rus'] },
                        { pageNumber: requirePageNumber(5), languages: ['eng', 'ara'] },
                    ],
                    options: { renderDpi: 300, supersessionPolicy: 'missing-only' },
                }),
            );

            expect(langResult.success).toBe(true);
            expect(langOrder).toEqual([1, 5, 2, 4, 3]);
            expect(mergedPageNumbers).toEqual([1, 2, 3, 4, 5]);
        } finally {
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('isolates early-print model preparation failures per model code in desktop jobs so lat_dictionary failure does not block fra on eng pages', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 2,
            modelDownloadConcurrency: 2,
        });
        vi.stubEnv('OCR_CONCURRENCY', '2');
        try {
            await copyFile(
                join(process.cwd(), 'tests/fixtures/electron/early-print/eight-latin-words.traineddata'),
                join(tempDir, 'eng.traineddata'),
            );
            const encoder = new TextEncoder();
            const buildWordsHocr = (wordsList: readonly string[], withCharBoxes: boolean) => {
                const wordSpans = wordsList
                    .map((word, wIdx) => {
                        const left = 10 + wIdx * 50;
                        const right = left + 40;
                        if (!withCharBoxes) {
                            return `<span class='ocrx_word' id='word_1_${wIdx + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${word}</span>`;
                        }
                        const chars = [...word];
                        const step = Math.max(1, Math.floor(40 / Math.max(1, chars.length)));
                        const charSpans = chars
                            .map((ch, cIdx) => {
                                const cLeft = left + cIdx * step;
                                const cRight = cIdx === chars.length - 1 ? right : cLeft + step;
                                return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} 10 ${cRight} 30; x_conf 95'>${ch}</span>`;
                            })
                            .join('');
                        return `<span class='ocrx_word' id='word_1_${wIdx + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${charSpans}</span>`;
                    })
                    .join(' ');
                const lineRight = 10 + wordsList.length * 50;
                return encoder.encode(
                    `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 ${lineRight + 20} 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 ${lineRight} 30; x_size 20">${wordSpans}</span></div></body></html>`,
                );
            };
            const baseWords = ['Pafchz', ...Array.from({ length: 17 }, () => 'fefto')];
            const itaOldWords = ['Paſchz', ...Array.from({ length: 17 }, () => 'feſto')];
            const fraWords = ['Pafchæ', ...Array.from({ length: 17 }, () => 'fefto')];
            const basePlain = buildWordsHocr(baseWords, false);
            const baseChars = buildWordsHocr(baseWords, true);
            const itaOldChars = buildWordsHocr(itaOldWords, true);
            const fraPlain = buildWordsHocr(fraWords, false);
            const releaseEngIta = Promise.withResolvers<void>();
            const latPrepStarted = Promise.withResolvers<void>();
            const writtenLayers = new Map<number, IOcrStructuredPageLayer>();
            mocks.writeSearchablePdf.mockImplementationOnce(
                async ({ sessionId, pages }: { sessionId: string; pages: AsyncIterable<{ pageNumber: number; layerPath: string }> }) => {
                    await onMergeStart?.();
                    for await (const checkpoint of pages) {
                        mergedPageNumbers.push(checkpoint.pageNumber);
                        const layer = decodeOcrStructuredPageLayer(await readFile(checkpoint.layerPath));
                        expect(layer).not.toBeNull();
                        writtenLayers.set(checkpoint.pageNumber, layer!);
                    }
                    const mergedPath = join(tempDir, `${sessionId}-merged.pdf`);
                    await writeFile(mergedPath, '%PDF-1.7\nmerged\n%%EOF\n');
                    return mergedPath;
                },
            );
            const prepareEarlyPrintModels = vi.fn<IOcrJob['prepareEarlyPrintModels']>(async (codes) => {
                if (codes.includes('lat_dictionary')) {
                    latPrepStarted.resolve();
                    releaseEngIta.resolve();
                    throw new Error('lat_dictionary download failed');
                }
                if (codes.includes('fra')) {
                    await latPrepStarted.promise;
                }
            });

            const result = await runOcrJob(
                createJob({
                    jobId: 'job-per-model-early-print-prep',
                    pages: [
                        { pageNumber: requirePageNumber(1), languages: ['lat'] },
                        { pageNumber: requirePageNumber(2), languages: ['eng'] },
                    ],
                    options: { renderDpi: 300, supersessionPolicy: 'missing-only' },
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                        const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request.image))?.[1]);
                        return {
                            passes: await Promise.all(
                                request.passes.map(async (pass) => {
                                    if (pass.languages[0] === 'ita_old') {
                                        if (pageNumber === 2) {
                                            await releaseEngIta.promise;
                                        }
                                        return { stderr: '', outputs: [itaOldChars.slice()] };
                                    }
                                    if (pass.languages[0] === 'fra') {
                                        return { stderr: '', outputs: [fraPlain.slice()] };
                                    }
                                    return { stderr: '', outputs: [(pass.runtime.hocrCharBoxes ? baseChars : basePlain).slice()] };
                                }),
                            ),
                        };
                    }),
                    prepareEarlyPrintModels,
                }),
            );

            expect(result.success).toBe(true);
            expect(result.diagnostics).toContainEqual(expect.objectContaining({ pageNumber: 1, code: 'OCR_EARLY_PRINT_UNAVAILABLE' }));
            expect(result.diagnostics).not.toContainEqual(expect.objectContaining({ pageNumber: 2, code: 'OCR_EARLY_PRINT_UNAVAILABLE' }));
            expect(prepareEarlyPrintModels).toHaveBeenCalledWith(['fra'], expect.anything());
            const page1Text = ocrPageLayerText(writtenLayers.get(1)!);
            const page2Text = ocrPageLayerText(writtenLayers.get(2)!);
            expect(page1Text).not.toContain('ſ');
            expect(page2Text).toContain('Paſchæ');
            expect(page2Text).toContain('feſto');
        } finally {
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('runs desktop multi-script chunks language-major, reuses page rasters, persists one fused checkpoint per page, and cleans up on cancel', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            const encoder = new TextEncoder();
            const hocr = (text: string, lang: string, dir: 'ltr' | 'rtl', left: number, right: number) =>
                encoder.encode(
                    `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 800 100'><div class='ocr_carea' title='bbox 10 20 780 60'><p class='ocr_par' dir='${dir}' lang='${lang}' title='bbox 10 20 780 60'><span class='ocr_line' id='line_1_1' title='bbox 10 20 780 60'><span class='ocrx_word' id='word_1_1' lang='${lang}' dir='${dir}' title='bbox ${left} 20 ${right} 60; x_wconf 95'>${text}</span></span></p></div></div></body></html>`,
                );
            const rasterPathsByPage = new Map<number, string>();
            const engineCalls: Array<{ pageNumber: number; languages: string[]; path: string; exists: boolean }> = [];
            mocks.prepareOcrPageRasterFile.mockImplementation(async ({ renderedPath }: { renderedPath: string }) => ({
                width: 800,
                height: 100,
                image: { kind: 'file', path: renderedPath, width: 800, height: 100 },
            }));
            mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
                const result = await writeMockHostTargets(input);
                for (const rendered of result.renderedPages) {
                    rasterPathsByPage.set(rendered.pageNumber, rendered.outputPath);
                }
                return result;
            });

            const result = await runOcrJob(
                createJob({
                    jobId: 'job-multilingual-chunk',
                    pages: [
                        { pageNumber: requirePageNumber(1), languages: ['eng', 'heb'] },
                        { pageNumber: requirePageNumber(2), languages: ['eng', 'heb'] },
                        { pageNumber: requirePageNumber(3), languages: ['eng', 'heb'] },
                    ],
                    options: { renderDpi: 300, supersessionPolicy: 'missing-only' },
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                        const path = isOcrEngineImageFile(request.image) ? request.image.path : '';
                        const pageNumber = Number(/-page-(\d+)-/u.exec(path)?.[1]);
                        const lang = request.passes[0]!.languages[0]!;
                        engineCalls.push({
                            pageNumber,
                            languages: [...request.passes[0]!.languages],
                            path,
                            exists: existsSync(path),
                        });
                        return {
                            passes: [
                                {
                                    stderr: '',
                                    outputs: [
                                        lang === 'eng'
                                            ? hocr(`Hello${pageNumber}`, 'eng', 'ltr', 20, 160)
                                            : hocr('שלום', 'heb', 'rtl', 200, 320),
                                    ],
                                },
                            ],
                        };
                    }),
                }),
            );

            expect(result.success).toBe(true);
            // Streams per-page in warm-engine ping-pong order (`1:eng`, `1:heb`, `2:heb`, `2:eng`, `3:eng`, `3:heb`).
            expect(engineCalls.map((call) => `${call.pageNumber}:${call.languages.join('+')}`)).toEqual([
                '1:eng',
                '1:heb',
                '2:heb',
                '2:eng',
                '3:eng',
                '3:heb',
            ]);
            // Each page renders once and reuses its exact raster file across both passes, then unlinks it.
            expect(rasterPathsByPage.size).toBe(3);
            expect(engineCalls.every((call) => call.exists)).toBe(true);
            expect(engineCalls[0]!.path).toBe(engineCalls[1]!.path);
            expect(engineCalls[2]!.path).toBe(engineCalls[3]!.path);
            expect(engineCalls[4]!.path).toBe(engineCalls[5]!.path);
            for (const path of rasterPathsByPage.values()) {
                expect(existsSync(path)).toBe(false);
            }
            // Only ONE fused checkpoint file pair exists per page (no intermediate per-language checkpoints).
            const checkpointDirs = await readdir(join(tempDir, 'ocr-checkpoints'));
            expect(checkpointDirs).toHaveLength(1);
            const checkpointDir = join(tempDir, 'ocr-checkpoints', checkpointDirs[0]!);
            const checkpointFiles = (await readdir(checkpointDir)).sort();
            expect(checkpointFiles).toEqual([
                'page-1.json',
                'page-1.layer.json',
                'page-2.json',
                'page-2.layer.json',
                'page-3.json',
                'page-3.layer.json',
            ]);
            for (const pageNumber of [1, 2, 3]) {
                const layer = decodeOcrStructuredPageLayer(await readFile(join(checkpointDir, `page-${pageNumber}.layer.json`)));
                expect(layer).not.toBeNull();
                expect(ocrPageLayerText(layer!)).toBe(`Hello${pageNumber} שלום`);
            }

            // Now verify canceling mid-page releases the rendered raster and persists zero partial checkpoints for the aborted page.
            const cancelController = new AbortController();
            const cancelRasterPaths: string[] = [];
            mocks.renderOcrPagesWithPdfRasterHost.mockImplementation(async (input: IRenderOcrPagesWithPdfRasterHostInput) => {
                const result = await writeMockHostTargets(input);
                cancelRasterPaths.push(...result.renderedPages.map((page) => page.outputPath));
                return result;
            });

            await expect(
                runOcrJob(
                    createJob({
                        jobId: 'job-multilingual-cancel',
                        pages: [
                            { pageNumber: requirePageNumber(1), languages: ['heb', 'eng'] },
                            { pageNumber: requirePageNumber(2), languages: ['heb', 'eng'] },
                        ],
                        options: { renderDpi: 300, supersessionPolicy: 'missing-only' },
                        signal: cancelController.signal,
                        runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                            const lang = request.passes[0]!.languages[0]!;
                            if (lang === 'eng') {
                                cancelController.abort(new DOMException('Canceled mid-page', 'AbortError'));
                                throw cancelController.signal.reason;
                            }
                            return { passes: [{ stderr: '', outputs: [hocr('שלום', 'heb', 'rtl', 200, 320)] }] };
                        }),
                    }),
                ),
            ).rejects.toMatchObject({ name: 'AbortError' });

            expect(cancelRasterPaths.length).toBeGreaterThanOrEqual(1);
            for (const path of cancelRasterPaths) {
                expect(existsSync(path)).toBe(false);
            }
            // The new `['heb', 'eng']` checkpoint directory (distinct from `['eng', 'heb']`!) must contain zero checkpoints.
            const allCheckpointDirs = await readdir(join(tempDir, 'ocr-checkpoints'));
            expect(allCheckpointDirs).toHaveLength(2);
            const canceledDir = allCheckpointDirs.find((dir) => dir !== checkpointDirs[0])!;
            expect(await readdir(join(tempDir, 'ocr-checkpoints', canceledDir))).toEqual([]);
        } finally {
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('holds the Scan Cleanup engine host keepalive for the job and releases it on success, failure, abort, and unproven termination', async () => {
        expect(getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount).toBe(0);

        // 1. Success: held during recognition and released once the job completes.
        let holdDuringSuccess = 0;
        const successResult = await runOcrJob(
            createJob({
                jobId: 'job-keepalive-success',
                pages: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                runEngine: vi.fn(async () => {
                    holdDuringSuccess = getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount;
                    return { passes: [{ stderr: '', outputs: [FAKE_HOCR.slice()] }] };
                }),
            }),
        );
        expect(successResult.success).toBe(true);
        expect(holdDuringSuccess).toBe(1);
        expect(getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount).toBe(0);

        // 2. Failed job: held during execution and released after critical failure.
        let holdDuringFailure = 0;
        const failedResult = await runOcrJob(
            createJob({
                jobId: 'job-keepalive-failure',
                pages: [{ pageNumber: requirePageNumber(2), languages: ['eng'] }],
                prepareLanguageModels: vi.fn(async () => {
                    holdDuringFailure = getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount;
                    throw new Error('model download failed');
                }),
            }),
        );
        expect(failedResult.success).toBe(false);
        expect(holdDuringFailure).toBe(1);
        expect(getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount).toBe(0);

        // 3. Aborted job: held during execution and released after abort.
        let holdDuringAbort = 0;
        const abortController = new AbortController();
        await expect(
            runOcrJob(
                createJob({
                    jobId: 'job-keepalive-abort',
                    pages: [{ pageNumber: requirePageNumber(3), languages: ['eng'] }],
                    signal: abortController.signal,
                    runEngine: vi.fn(async () => {
                        holdDuringAbort = getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount;
                        abortController.abort(new DOMException('aborted mid-job', 'AbortError'));
                        throw abortController.signal.reason;
                    }),
                }),
            ),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(holdDuringAbort).toBe(1);
        expect(getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount).toBe(0);

        // 4. Unproven native termination: held during execution and still released in outer finally.
        let holdDuringUnproven = 0;
        const unprovenError = markUnprovenNativeTermination(new Error('cleanup worker wedged'), 'pid still alive');
        mocks.prepareOcrPageRasterFile.mockImplementationOnce(async () => {
            holdDuringUnproven = getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount;
            throw unprovenError;
        });
        await expect(
            runOcrJob(
                createJob({
                    jobId: 'job-keepalive-unproven',
                    pages: [{ pageNumber: requirePageNumber(4), languages: ['eng'] }],
                }),
            ),
        ).rejects.toBe(unprovenError);
        expect(holdDuringUnproven).toBe(1);
        expect(getScanCleanupEngineHostIdleSnapshot().keepaliveHoldCount).toBe(0);
    });
});
