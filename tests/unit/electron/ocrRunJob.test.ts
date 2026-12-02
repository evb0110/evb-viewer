import {createHash} from 'node:crypto';
import {EventEmitter} from 'node:events';
import {existsSync} from 'node:fs';
import {copyFile, mkdtemp, readdir, readFile, rm, stat, utimes, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {parseDocumentRevisionToken} from '@contracts/documentRevision';
import type {IOcrDiagnostic} from '@contracts/electronApiOcr';
import {decodeOcrStructuredPageLayer, type IOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {requirePageNumber} from '@contracts/pageNumbers';
import {ocrPageLayerText} from '@ocr-core/ocrPageLayer';
import {createOcrEnginePool} from '@electron/features/ocr/main/ocrEnginePool';
import type {IOcrEngineLane} from '@electron/features/ocr/main/ocrEngineHostClient';
import {isOcrEngineImageFile} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import {JobBroker} from '@electron/resources/jobBroker';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import type {IOcrJob} from '@electron/features/ocr/pipeline/runOcrJob';

const mocks = vi.hoisted(() => ({
    selectOcrPagesForSupersession: vi.fn(),
    detectSourceDpiDetails: vi.fn(),
    createOcrPageSizeSource: vi.fn(),
    prepareOcrCanonicalRotationPdf: vi.fn(),
    preparePdfForPoppler: vi.fn(),
    renderOcrPageToPpm: vi.fn(),
    renderOcrPageBatchToPpm: vi.fn(),
    prepareOcrPageRasterFile: vi.fn(),
    writeSearchablePdf: vi.fn(),
    /** Overrides the scratch budget raster batches are planned and admitted against. */
    rasterBudgetBytes: undefined as number | undefined,
}));

vi.mock('@electron/features/ocr/pipeline/selectOcrPagesForSupersession', () => ({
    selectOcrPagesForSupersession: mocks.selectOcrPagesForSupersession,
}));
vi.mock('@electron/pdf/sourceDpiDetection', () => ({
    detectSourceDpiDetails: mocks.detectSourceDpiDetails,
}));
vi.mock('@electron/features/ocr/pipeline/pdfPageSizeProbe', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    createOcrPageSizeSource: mocks.createOcrPageSizeSource,
}));
vi.mock('@electron/features/ocr/pipeline/popplerStage', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    prepareOcrCanonicalRotationPdf: mocks.prepareOcrCanonicalRotationPdf,
    preparePdfForPoppler: mocks.preparePdfForPoppler,
    renderOcrPageToPpm: mocks.renderOcrPageToPpm,
    renderOcrPageBatchToPpm: mocks.renderOcrPageBatchToPpm,
}));
vi.mock('@electron/features/ocr/pipeline/tryPreprocessOcrImage', () => ({
    prepareOcrPageRasterFile: mocks.prepareOcrPageRasterFile,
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

const REVISION_TOKEN = parseDocumentRevisionToken('rev-original-1')!;
/** The hOCR of a 100 x 100 page raster holding one word. */
const FAKE_HOCR = new TextEncoder().encode(
    tesseractHocr(100, 100, [{lines: [{box: [10, 10, 90, 30], words: [{text: 'hello', box: [10, 10, 90, 30]}]}]}]),
);
const BLANK_HOCR = new TextEncoder().encode(tesseractHocr(100, 100, []));

let tempDir: string;
let sourcePdfPath: string;
let pageSizeClose: ReturnType<typeof vi.fn>;
let pageSizeRead: ReturnType<typeof vi.fn>;
let mergedPageNumbers: number[];
let onMergeStart: (() => Promise<void>) | undefined;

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
            {pageNumber: requirePageNumber(1), languages: ['eng']},
            {pageNumber: requirePageNumber(2), languages: ['eng']},
        ],
        options: {renderDpi: 150, supersessionPolicy: 'missing-only'},
        paths: {
            tessdataPath: tempDir,
            pdftoppmBinary: '/bin/pdftoppm',
            pdftotextBinary: '/bin/pdftotext',
            pdfPageOpsBinary: '/bin/evb-pdf-page-ops',
            tempDir,
        },
        signal: new AbortController().signal,
        publish: vi.fn(),
        log: vi.fn(),
        engineChargesBroker: true,
        runEngine: vi.fn(async () => ({
            passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}],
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
        tempDir = await mkdtemp(join(tmpdir(), 'evb-run-ocr-job-'));
        sourcePdfPath = join(tempDir, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');
        pageSizeClose = vi.fn(async () => undefined);
        pageSizeRead = vi.fn(async () => ({status: 'available', pageSizes: new Map()}));
        mergedPageNumbers = [];
        onMergeStart = undefined;
        mocks.createOcrPageSizeSource.mockReturnValue({read: pageSizeRead, close: pageSizeClose});
        mocks.prepareOcrCanonicalRotationPdf.mockResolvedValue(null);
        mocks.detectSourceDpiDetails.mockResolvedValue(null);
        mocks.selectOcrPagesForSupersession.mockImplementation(async ({pages}: {pages: unknown[]}) => ({
            pages,
            warnings: [],
            diagnostics: [],
        }));
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            const renderedPath = args[4] as string;
            await writeFile(renderedPath, 'P5\n1 1\n255\n\x00');
        });
        mocks.renderOcrPageBatchToPpm.mockImplementation(async ({targets}: {targets: Array<{outputPath: string}>}) => {
            for (const target of targets) {
                await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
            }
        });
        mocks.prepareOcrPageRasterFile.mockImplementation(async ({renderedPath}: {renderedPath: string}) => ({
            width: 100,
            height: 100,
            image: {kind: 'file', path: renderedPath, width: 100, height: 100},
        }));
        mocks.writeSearchablePdf.mockImplementation(
            async ({sessionId, pages}: {sessionId: string; pages: AsyncIterable<{pageNumber: number}>}) => {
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
        await rm(tempDir, {recursive: true, force: true});
    });

    it('publishes skipped-page progress and returns no-pages-to-process unless a warning diagnostic is present', async () => {
        const infoDiagnostic: IOcrDiagnostic = {
            code: 'OCR_EXISTING_TEXT_SKIPPED',
            severity: 'info',
            pageNumber: requirePageNumber(1),
            message: 'Page 1 already has text',
        };
        mocks.selectOcrPagesForSupersession.mockResolvedValueOnce({
            pages: [],
            warnings: [],
            diagnostics: [infoDiagnostic],
        });
        const publish = vi.fn();

        const skippedResult = await runOcrJob(createJob({publish}));

        expect(skippedResult).toEqual({
            success: false,
            errors: [],
            outcome: 'no-pages-to-process',
            diagnostics: [infoDiagnostic],
        });
        expect(publish).toHaveBeenCalledWith({
            currentPage: 2,
            processedCount: 2,
            totalPages: 2,
            phase: 'processing',
        });
        expect(pageSizeClose).toHaveBeenCalledOnce();

        const warningDiagnostic: IOcrDiagnostic = {
            code: 'OCR_EXISTING_TEXT_SKIPPED',
            severity: 'warning',
            pageNumber: requirePageNumber(1),
            message: 'Text inspection failed',
        };
        mocks.selectOcrPagesForSupersession.mockResolvedValueOnce({
            pages: [],
            warnings: ['Page 1 inspection failed'],
            diagnostics: [warningDiagnostic],
        });

        const failedResult = await runOcrJob(createJob());

        expect(failedResult).toEqual({
            success: false,
            errors: ['Page 1 inspection failed'],
            diagnostics: [warningDiagnostic],
        });
    });

    it('installs only the languages of pages selection kept for recognition, and none when every page keeps its text', async () => {
        const order: string[] = [];
        const prepareLanguageModels = vi.fn(async (languages: readonly string[]) => {
            order.push(`models:${languages.join('+')}`);
        });
        const runEngine = vi.fn(async () => {
            order.push('engine');
            return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
        });
        const pages = [
            {pageNumber: requirePageNumber(1), languages: ['eng']},
            {pageNumber: requirePageNumber(2), languages: ['deu']},
        ];
        // Page 1 keeps its text layer; only page 2 is read.
        mocks.selectOcrPagesForSupersession.mockResolvedValueOnce({pages: [pages[1]], warnings: [], diagnostics: []});

        await runOcrJob(createJob({pages, prepareLanguageModels, runEngine}));
        expect(order).toEqual(['models:deu', 'engine']);

        prepareLanguageModels.mockClear();
        mocks.selectOcrPagesForSupersession.mockResolvedValueOnce({pages: [], warnings: [], diagnostics: []});
        const kept = await runOcrJob(createJob({pages, prepareLanguageModels, runEngine}));
        expect(kept).toMatchObject({outcome: 'no-pages-to-process'});
        expect(prepareLanguageModels).not.toHaveBeenCalled();
    });

    it('renders consecutive pages left after checkpoints in one Poppler batch and renders alone when a batch fails', async () => {
        const pages = Array.from({length: 5}, (_, index) => ({pageNumber: requirePageNumber(index + 1), languages: ['eng']}));
        pageSizeRead.mockResolvedValue({
            status: 'available',
            pageSizes: new Map(pages.map((page) => [page.pageNumber, {width: 8.5, height: 11}])),
        });
        const batches: number[][] = [];
        mocks.renderOcrPageBatchToPpm.mockImplementation(
            async ({targets, dpi}: {dpi: number; targets: Array<{pageNumber: number; outputPath: string; limits: unknown}>}) => {
                batches.push(targets.map((target) => target.pageNumber));
                expect(dpi).toBe(150);
                expect(targets[0]!.limits).toMatchObject({expectedWidthPx: 1275, expectedHeightPx: 1650});
                for (const target of targets) {
                    await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
                }
            },
        );
        const single: number[] = [];
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            single.push(args[2] as number);
            await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
        });
        let accept = (pageNumber: number): boolean => pageNumber === 2;
        const runEngine = vi.fn(async (request: unknown) => {
            const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request))?.[1]);
            if (!accept(pageNumber)) {
                throw new Error(`engine failed on page ${pageNumber}`);
            }
            return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
        });
        const job = () => createJob({pages, runEngine});

        await runOcrJob(job());
        expect(batches).toEqual([[1, 2, 3, 4, 5]]);
        expect(single).toEqual([]);

        // Page 2 restores from its checkpoint, so it is not rendered and splits the run.
        batches.length = 0;
        accept = () => true;
        mergedPageNumbers = [];
        const resumed = await runOcrJob(job());
        expect(resumed.success).toBe(true);
        expect(batches).toEqual([[3, 4, 5]]);
        expect(single).toEqual([1]);
        expect(mergedPageNumbers).toEqual([1, 2, 3, 4, 5]);
        expect((await readdir(tempDir)).filter((name) => name.endsWith('.ppm'))).toEqual([]);
    });

    it('batches only pages of one language set, so no rendered page waits on disk while other languages run', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            // Runs of three pages alternate between English and French across the window.
            const pages = Array.from({length: 60}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                languages: [Math.floor(index / 3) % 2 === 0 ? 'eng' : 'fra'],
            }));
            const languageOf = new Map(pages.map((page) => [page.pageNumber as number, page.languages[0]!]));
            pageSizeRead.mockResolvedValue({
                status: 'available',
                pageSizes: new Map(pages.map((page) => [page.pageNumber, {width: 8.5, height: 11}])),
            });
            const batches: number[][] = [];
            mocks.renderOcrPageBatchToPpm.mockImplementation(
                async ({targets}: {targets: Array<{pageNumber: number; outputPath: string}>}) => {
                    batches.push(targets.map((target) => target.pageNumber));
                    for (const target of targets) {
                        await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
                    }
                },
            );
            let mostRastersOnDisk = 0;
            const runEngine = vi.fn(async () => {
                const rasters = (await readdir(tempDir)).filter((name) => name.endsWith('.ppm')).length;
                mostRastersOnDisk = Math.max(mostRastersOnDisk, rasters);
                return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
            });

            const result = await runOcrJob(createJob({pages, runEngine}));

            expect(result.success).toBe(true);
            // A batch's pages are read one after another: at most one batch's rasters wait.
            expect(mostRastersOnDisk).toBeLessThanOrEqual(3);
            expect(batches).toHaveLength(20);
            for (const batch of batches) {
                expect(new Set(batch.map((pageNumber) => languageOf.get(pageNumber))).size).toBe(1);
            }
            expect(mergedPageNumbers).toEqual(pages.map((page) => page.pageNumber));
            expect((await readdir(tempDir)).filter((name) => name.endsWith('.ppm'))).toEqual([]);
        } finally {
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('renders a batch page by page when the rasters no lane has taken yet would pass the scratch budget', async () => {
        const pageCount = 4;
        const pages = Array.from({length: pageCount}, (_, index) => ({pageNumber: requirePageNumber(index + 1), languages: ['eng']}));
        pageSizeRead.mockResolvedValue({
            status: 'available',
            pageSizes: new Map(pages.map((page) => [page.pageNumber, {width: 8.5, height: 11}])),
        });
        // Room for two letter pages at 150 DPI: batches [1, 2] and [3, 4].
        mocks.rasterBudgetBytes = 2 * (1275 * 1650 * 3 + 64);
        const concurrencySpy = vi.spyOn(ocrRuntimePolicy, 'resolveOcrPageConcurrency').mockReturnValue({lanes: 3, cleanupThreads: 1});
        try {
            const firstBatch = Promise.withResolvers<void>();
            const batches: number[][] = [];
            mocks.renderOcrPageBatchToPpm.mockImplementation(
                async ({targets}: {targets: Array<{pageNumber: number; outputPath: string}>}) => {
                    batches.push(targets.map((target) => target.pageNumber));
                    await firstBatch.promise;
                    for (const target of targets) {
                        await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
                    }
                },
            );
            const single: number[] = [];
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                single.push(args[2] as number);
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });

            const run = runOcrJob(createJob({pages}));
            // Lanes take pages 1 and 2 from the first batch while it renders;
            // the third lane's page 3 would hold a second batch beside it.
            await vi.waitFor(() => expect(batches.length + single.length).toBeGreaterThanOrEqual(2));
            firstBatch.resolve();
            const result = await run;

            expect(result.success).toBe(true);
            expect(batches).toEqual([[1, 2]]);
            expect(single.sort()).toEqual([3, 4]);
            expect(mergedPageNumbers).toEqual([1, 2, 3, 4]);
        } finally {
            concurrencySpy.mockRestore();
        }
    });

    it.each([
        ['taken from a batch', false],
        ['rendered alone after its batch failed', true],
    ])('counts a page raster %s against the scratch budget until its file is deleted', async (_case, batchFails) => {
        const pages = Array.from({length: 4}, (_, index) => ({pageNumber: requirePageNumber(index + 1), languages: ['eng']}));
        pageSizeRead.mockResolvedValue({
            status: 'available',
            pageSizes: new Map(pages.map((page) => [page.pageNumber, {width: 8.5, height: 11}])),
        });
        // Room for two letter pages at 150 DPI: batches [1, 2] and [3, 4].
        mocks.rasterBudgetBytes = 2 * (1275 * 1650 * 3 + 64);
        const concurrencySpy = vi.spyOn(ocrRuntimePolicy, 'resolveOcrPageConcurrency').mockReturnValue({lanes: 2, cleanupThreads: 1});
        try {
            const batches: number[][] = [];
            const page3Rendering = Promise.withResolvers<void>();
            mocks.renderOcrPageBatchToPpm.mockImplementation(
                async ({targets}: {targets: Array<{pageNumber: number; outputPath: string}>}) => {
                    batches.push(targets.map((target) => target.pageNumber));
                    if (targets.some((target) => target.pageNumber === 3)) {
                        page3Rendering.resolve();
                    }
                    if (batchFails) {
                        throw new Error('pdftoppm batch exploded');
                    }
                    for (const target of targets) {
                        await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
                    }
                },
            );
            const single: number[] = [];
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                single.push(args[2] as number);
                if (args[2] === 3) {
                    page3Rendering.resolve();
                }
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });
            const runEngine = vi.fn(async (request: unknown) => {
                const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request))?.[1]);
                // Page 2's raster stays on disk while page 1's lane moves on to page 3.
                if (pageNumber === 2) {
                    await page3Rendering.promise;
                }
                return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
            });

            const result = await runOcrJob(createJob({pages, runEngine}));

            expect(result.success).toBe(true);
            // Pages 3 and 4 would have joined page 2's raster past the budget, so they render alone.
            expect(batches).toEqual([[1, 2]]);
            expect(single.sort()).toEqual(batchFails ? [1, 2, 3, 4] : [3, 4]);
            expect(mergedPageNumbers).toEqual([1, 2, 3, 4]);
            expect((await readdir(tempDir)).filter((name) => name.endsWith('.ppm'))).toEqual([]);
        } finally {
            concurrencySpy.mockRestore();
        }
    });

    it('counts a page of unknown size against the scratch budget at the largest raster until its file is deleted', async () => {
        // Page 1's size is unknown; English pages 2-3 and German pages 4-5 are letter pages.
        const pages = [1, 2, 3, 4, 5].map((pageNumber) => ({
            pageNumber: requirePageNumber(pageNumber),
            languages: [pageNumber <= 3 ? 'eng' : 'deu'],
        }));
        pageSizeRead.mockResolvedValue({
            status: 'available',
            pageSizes: new Map(pages.filter((page) => page.pageNumber !== 1).map((page) => [page.pageNumber, {width: 8.5, height: 11}])),
        });
        // Room for four letter pages at 150 DPI, far below one raster at the OCR pixel cap.
        mocks.rasterBudgetBytes = 4 * (1275 * 1650 * 3 + 64);
        const concurrencySpy = vi.spyOn(ocrRuntimePolicy, 'resolveOcrPageConcurrency').mockReturnValue({lanes: 2, cleanupThreads: 1});
        try {
            const batches: number[][] = [];
            const page2Rendering = Promise.withResolvers<void>();
            mocks.renderOcrPageBatchToPpm.mockImplementation(
                async ({targets}: {targets: Array<{pageNumber: number; outputPath: string}>}) => {
                    batches.push(targets.map((target) => target.pageNumber));
                    if (targets.some((target) => target.pageNumber === 2)) {
                        page2Rendering.resolve();
                    }
                    for (const target of targets) {
                        await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
                    }
                },
            );
            const single: number[] = [];
            let page1RasterPath: string | undefined;
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                single.push(args[2] as number);
                if (args[2] === 1) {
                    page1RasterPath = args[4] as string;
                }
                if (args[2] === 2) {
                    page2Rendering.resolve();
                }
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });
            const page1Released = (async () => {
                await vi.waitFor(async () => {
                    expect(page1RasterPath).toBeDefined();
                    await expect(stat(page1RasterPath!)).rejects.toThrow();
                });
                // The scratch is given back once the deletion settles.
                await new Promise((resolve) => setImmediate(resolve));
            })();
            const runEngine = vi.fn(async (request: unknown) => {
                const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request))?.[1]);
                // Page 1's raster stays on disk while the other lane starts page 2.
                if (pageNumber === 1) {
                    await page2Rendering.promise;
                }
                // Pages 2 and 3 keep their lanes until page 1's raster is gone.
                if (pageNumber === 2 || pageNumber === 3) {
                    await page1Released;
                }
                return {passes: [{stderr: '', outputs: [FAKE_HOCR.slice()]}]};
            });

            const result = await runOcrJob(createJob({pages, runEngine}));

            expect(result.success).toBe(true);
            // Beside page 1's raster, pages 2 and 3 render alone; once it is deleted, 4 and 5 batch.
            expect(single.sort()).toEqual([1, 2, 3]);
            expect(batches).toEqual([[4, 5]]);
            expect(mergedPageNumbers).toEqual([1, 2, 3, 4, 5]);
            expect((await readdir(tempDir)).filter((name) => name.endsWith('.ppm'))).toEqual([]);
        } finally {
            concurrencySpy.mockRestore();
        }
    });

    it('resumes a job whose pages all restore from checkpoints without installing a model', async () => {
        const pages = [
            {pageNumber: requirePageNumber(1), languages: ['deu']},
            {pageNumber: requirePageNumber(2), languages: ['deu']},
        ];
        onMergeStart = async () => {
            throw new Error('merge interrupted');
        };
        const first = await runOcrJob(createJob({pages}));
        expect(first.success).toBe(false);
        onMergeStart = undefined;
        mergedPageNumbers = [];

        mocks.renderOcrPageToPpm.mockClear();
        mocks.renderOcrPageBatchToPpm.mockClear();
        const runEngine = vi.fn();
        // Offline: no model can be downloaded.
        const prepareLanguageModels = vi.fn(async () => {
            throw new Error('model download unavailable');
        });
        const resumed = await runOcrJob(createJob({pages, runEngine, prepareLanguageModels}));

        expect(resumed.success).toBe(true);
        expect(prepareLanguageModels).not.toHaveBeenCalled();
        expect(runEngine).not.toHaveBeenCalled();
        expect(mocks.renderOcrPageToPpm).not.toHaveBeenCalled();
        expect(mocks.renderOcrPageBatchToPpm).not.toHaveBeenCalled();
        expect(mergedPageNumbers).toEqual([1, 2]);
    });

    it('renders each page of a failed Poppler batch on its own', async () => {
        const pages = Array.from({length: 3}, (_, index) => ({pageNumber: requirePageNumber(index + 1), languages: ['eng']}));
        pageSizeRead.mockResolvedValue({
            status: 'available',
            pageSizes: new Map(pages.map((page) => [page.pageNumber, {width: 8.5, height: 11}])),
        });
        mocks.renderOcrPageBatchToPpm.mockRejectedValue(new Error('pdftoppm batch exploded'));
        const single: number[] = [];
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            single.push(args[2] as number);
            await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
        });
        const log = vi.fn();

        const result = await runOcrJob(createJob({pages, log}));

        expect(result.success).toBe(true);
        expect(mocks.renderOcrPageBatchToPpm).toHaveBeenCalledOnce();
        expect(single.sort()).toEqual([1, 2, 3]);
        expect(mergedPageNumbers).toEqual([1, 2, 3]);
        expect(log).toHaveBeenCalledWith('warn', 'Batched OCR page render failed; rendering its pages one at a time', expect.anything());
    });

    it('resumes a two-page job without reading page 1 again and writes only the pages each run accepted', async () => {
        const rendered: number[] = [];
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            rendered.push(args[2] as number);
            await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
        });
        let pageTwo: 'fails' | 'blank' | 'reads' = 'fails';
        const runEngine = vi.fn(async (request: unknown) => {
            const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request))?.[1]);
            if (pageNumber === 2 && pageTwo === 'fails') {
                throw new Error('engine failed on page 2');
            }
            const hocr = pageNumber === 2 && pageTwo === 'blank' ? BLANK_HOCR : FAKE_HOCR;
            return {passes: [{stderr: '', outputs: [hocr.slice()]}]};
        });

        const first = await runOcrJob(createJob({runEngine}));
        expect(first.success).toBe(true);
        expect(mergedPageNumbers).toEqual([1]);

        // Page 1 restores from its checkpoint; page 2 reads without words and keeps its layer.
        rendered.length = 0;
        mergedPageNumbers = [];
        pageTwo = 'blank';
        const second = await runOcrJob(createJob({runEngine}));
        expect(rendered).toEqual([2]);
        expect(mergedPageNumbers).toEqual([1]);
        expect(second.diagnostics).toContainEqual(expect.objectContaining({code: 'OCR_NO_TEXT_RECOGNIZED', pageNumber: 2}));

        rendered.length = 0;
        mergedPageNumbers = [];
        pageTwo = 'reads';
        const third = await runOcrJob(createJob({runEngine}));
        expect(third.success).toBe(true);
        expect(rendered).toEqual([2]);
        expect(mergedPageNumbers).toEqual([1, 2]);
    });

    it('writes nothing when every page reads without words and says why', async () => {
        const result = await runOcrJob(
            createJob({
                runEngine: vi.fn(async () => ({passes: [{stderr: '', outputs: [BLANK_HOCR.slice()]}]})),
            }),
        );

        expect(mocks.writeSearchablePdf).not.toHaveBeenCalled();
        expect(result).toMatchObject({success: false, errors: []});
        expect(result.diagnostics?.map((diagnostic) => [diagnostic.code, diagnostic.pageNumber]).sort()).toEqual([
            ['OCR_NO_TEXT_RECOGNIZED', 1],
            ['OCR_NO_TEXT_RECOGNIZED', 2],
        ]);
    });

    it('says no text was recognized when blank pages come with a non-fatal warning', async () => {
        mocks.selectOcrPagesForSupersession.mockImplementationOnce(async ({pages}: {pages: unknown[]}) => ({
            pages,
            warnings: ['Page 2 text inspection was partial'],
            diagnostics: [],
        }));

        const result = await runOcrJob(
            createJob({
                runEngine: vi.fn(async () => ({passes: [{stderr: '', outputs: [BLANK_HOCR.slice()]}]})),
            }),
        );

        expect(mocks.writeSearchablePdf).not.toHaveBeenCalled();
        expect(result).toMatchObject({success: false, errors: []});
        expect(result.diagnostics?.map((diagnostic) => diagnostic.code)).toEqual(['OCR_NO_TEXT_RECOGNIZED', 'OCR_NO_TEXT_RECOGNIZED']);
    });

    it('reads a page again on the next run when its checkpoint came from a fallback', async () => {
        const rendered: number[] = [];
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            rendered.push(args[2] as number);
            await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
        });
        let degraded = true;
        mocks.prepareOcrPageRasterFile.mockImplementation(
            async ({renderedPath, pageNumber}: {renderedPath: string; pageNumber: number}) => ({
                width: 100,
                height: 100,
                image: {kind: 'file', path: renderedPath, width: 100, height: 100},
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
        expect(retried.diagnostics ?? []).not.toContainEqual(expect.objectContaining({code: 'OCR_PREPROCESSING_FAILED'}));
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
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            const renderedPath = args[4] as string;
            renderedPaths.push(renderedPath);
            await writeFile(renderedPath, 'P5\n1 1\n255\n\x00');
        });
        mocks.prepareOcrPageRasterFile.mockImplementation(
            async ({renderedPath, pageNumber}: {renderedPath: string; pageNumber: number}) => {
                if (pageNumber === 1) {
                    throw new Error('raster cleanup crashed');
                }
                return {
                    width: 100,
                    height: 100,
                    image: {kind: 'file', path: renderedPath, width: 100, height: 100},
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

    it('still counts the messages its collectors dropped when the job fails after recognition', async () => {
        // Two warnings past the collector's 10,000-message bound.
        const warnings = Array.from({length: 10_002}, (_, index) => `Page text inspection warning ${index + 1}`);
        mocks.selectOcrPagesForSupersession.mockImplementationOnce(async ({pages}: {pages: unknown[]}) => ({
            pages,
            warnings,
            diagnostics: [],
        }));
        // The merge names a file that is not there, so hashing the result fails.
        mocks.writeSearchablePdf.mockImplementationOnce(async ({sessionId}: {sessionId: string}) =>
            join(tempDir, `${sessionId}-missing.pdf`),
        );

        const result = await runOcrJob(createJob());

        expect(result.success).toBe(false);
        expect(result.errors).toEqual([expect.stringMatching(/^Critical error: .*ENOENT/)]);
        expect(result.omittedCount).toBe(2);
    });

    it('aborts and retains rendered rasters and session files when raster preparation has unproven native termination', async () => {
        const unprovenError = markUnprovenNativeTermination(new Error('native helper still running'), 'pid still alive');
        let renderedPath = '';
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            renderedPath = args[4] as string;
            await writeFile(renderedPath, 'P5\n1 1\n255\n\x00');
        });
        mocks.prepareOcrPageRasterFile.mockRejectedValueOnce(unprovenError);

        await expect(
            runOcrJob(
                createJob({
                    pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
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
        type TMergeInput = {
            sessionId: string;
            pages: AsyncIterable<{layerPath: string}>;
            onInputsRetained?: (exitProof: Promise<boolean>) => void;
        };
        const merge =
            (retain: boolean) =>
            async ({sessionId, pages, onInputsRetained}: TMergeInput) => {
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
        const job = () => createJob({pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}]});

        mocks.writeSearchablePdf.mockImplementationOnce(merge(true));
        await expect(runOcrJob(job())).rejects.toThrow('canceled');
        const retainedDir = checkpointDirs.at(-1)!;
        // Old enough for the stale sweep, which still keeps it.
        const weeksAgo = new Date(Date.now() - 30 * 24 * 60 * 60 * 1000);
        await utimes(retainedDir, weeksAgo, weeksAgo);

        mocks.writeSearchablePdf.mockImplementationOnce(merge(false));
        await expect(runOcrJob(job())).resolves.toMatchObject({success: true});
        // The rerun wrote its checkpoints elsewhere, leaving the engine's inputs as they were.
        expect(checkpointDirs.at(-1)).not.toBe(retainedDir);
        await expect(stat(join(retainedDir, 'page-1.layer.json'))).resolves.toBeDefined();

        proof.resolve(true);
        await proof.promise;
        mocks.writeSearchablePdf.mockImplementationOnce(merge(false));
        await expect(runOcrJob(job())).resolves.toMatchObject({success: true});
        // Once the engine is proven gone, the job's own directory serves it again.
        expect(checkpointDirs.at(-1)).toBe(retainedDir);
    });

    it('runs lazy Poppler fallback once across degraded batches, renders from the repaired PDF, and reports degraded geometry warning once', async () => {
        const repairedPdfPath = join(tempDir, 'repaired.pdf');
        const renderedPdfPaths: string[] = [];
        await writeFile(repairedPdfPath, '%PDF-1.7\nrepaired\n%%EOF\n');
        mocks.selectOcrPagesForSupersession.mockImplementation(async ({pages}: {pages: unknown[]}) => ({
            pages: pages.slice(0, 1),
            warnings: [],
            diagnostics: [],
        }));
        mocks.preparePdfForPoppler.mockResolvedValue({
            pdfPath: repairedPdfPath,
            warnings: ['Normalized PDF for Poppler'],
        });
        mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
            renderedPdfPaths.push(args[3] as string);
            await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
        });
        pageSizeRead.mockImplementation(async () => ({
            status: 'degraded',
            reason: 'native-tool-failed',
            message: 'Native PDF page-size inspection failed',
            pageSizes: new Map(),
        }));

        const result = await runOcrJob(
            createJob({
                pages: {
                    kind: 'range',
                    firstPage: requirePageNumber(1),
                    lastPage: requirePageNumber(5001),
                    languages: ['eng'],
                },
            }),
        );

        expect(result.success).toBe(true);
        if (!result.success) {
            throw new Error('expected success');
        }
        expect(mocks.selectOcrPagesForSupersession).toHaveBeenCalledTimes(2);
        expect(mocks.preparePdfForPoppler).toHaveBeenCalledOnce();
        expect(renderedPdfPaths).toEqual([repairedPdfPath, repairedPdfPath]);
        expect(mergedPageNumbers).toEqual([1, 5001]);
        expect(result.errors).toEqual(['Normalized PDF for Poppler', 'Native PDF page-size inspection failed']);
        expect(pageSizeClose).toHaveBeenCalledOnce();
    });

    const createEarlyPrintHocr = (word: string, withCharBoxes = false) => {
        const spans = Array.from({length: 18}, (_, index) => {
            const left = 10 + index * 20;
            const right = 28 + index * 20;
            if (!withCharBoxes) {
                return `<span class='ocrx_word' id='word_1_${index + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${word}</span>`;
            }
            const chars = [...word];
            const step = Math.max(1, Math.floor((right - left) / Math.max(1, chars.length)));
            const charSpans = chars
                .map((ch, cIdx) => {
                    const cLeft = left + cIdx * step;
                    const cRight = cIdx === chars.length - 1 ? right : cLeft + step;
                    return `<span class='ocrx_cinfo' title='x_bboxes ${cLeft} 10 ${cRight} 30; x_conf 95'>${ch}</span>`;
                })
                .join('');
            return `<span class='ocrx_word' id='word_1_${index + 1}' title='bbox ${left} 10 ${right} 30; x_wconf 95'>${charSpans}</span>`;
        }).join(' ');
        return new TextEncoder().encode(
            `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 400 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 370 30; x_size 20">${spans}</span></div></body></html>`,
        );
    };

    it('reuses the per-page prepared raster across Early Print reread passes and unlinks it once the page finishes', async () => {
        // Minimal 0-entry traineddata header so readEarlyPrintDictionary succeeds cleanly.
        await writeFile(join(tempDir, 'eng.traineddata'), new Uint8Array(4));
        // 36 in-word 'f' characters and no 's' cross the long-s signature threshold (>= 30 letters, >= 45% f).
        const longSHocrFirstReading = createEarlyPrintHocr('fefto', false);
        const baseHocr = createEarlyPrintHocr('fefto', true);
        const longSHocr = createEarlyPrintHocr('ſeſto', true);
        const fraHocr = createEarlyPrintHocr('fefto', false);
        const engineCalls: Array<{path: string; existsDuringPass: boolean; languages: string[][]}> = [];
        let rasterStatAtMerge: string | undefined;

        const runEngine = vi.fn(async (request: Parameters<IOcrJob['runEngine']>[0]) => {
            if (request.image instanceof Uint8Array) {
                throw new Error('expected file-backed raster');
            }
            const existsDuringPass = await stat(request.image.path).then(
                () => true,
                () => false,
            );
            engineCalls.push({
                path: request.image.path,
                existsDuringPass,
                languages: request.passes.map((pass) => [...pass.languages]),
            });
            return {
                passes: request.passes.map((pass) => {
                    if (pass.languages[0] === 'ita_old') {
                        return {stderr: '', outputs: [longSHocr.slice()]};
                    }
                    if (pass.languages[0] === 'fra') {
                        return {stderr: '', outputs: [fraHocr.slice()]};
                    }
                    return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseHocr.slice() : longSHocrFirstReading.slice()]};
                }),
            };
        });

        onMergeStart = async () => {
            rasterStatAtMerge = await stat(engineCalls[0]!.path).then(
                () => 'EXISTS',
                (error: NodeJS.ErrnoException) => error.code,
            );
        };

        const result = await runOcrJob(
            createJob({
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                runEngine,
            }),
        );

        expect(result.success).toBe(true);
        expect(mocks.renderOcrPageToPpm).toHaveBeenCalledTimes(1);
        expect(mocks.prepareOcrPageRasterFile).toHaveBeenCalledTimes(1);
        expect(engineCalls).toHaveLength(3);
        expect(engineCalls[0]).toMatchObject({existsDuringPass: true, languages: [['eng']]});
        expect(engineCalls[1]).toEqual({
            path: engineCalls[0]!.path,
            existsDuringPass: true,
            languages: [['ita_old']],
        });
        expect(engineCalls[2]).toEqual({
            path: engineCalls[0]!.path,
            existsDuringPass: true,
            languages: [['eng'], ['fra']],
        });
        expect(rasterStatAtMerge).toBe('ENOENT');
    });

    it('caches decoded early-print dictionaries across 5,000-page desktop batches and releases them when the job finishes', async () => {
        const dictionaryPath = join(tempDir, 'eng.traineddata');
        await writeFile(dictionaryPath, new Uint8Array(4));
        const longSHocrFirstReading = createEarlyPrintHocr('fefto', false);
        const baseHocr = createEarlyPrintHocr('fefto', true);
        const longSHocr = createEarlyPrintHocr('ſeſto', true);
        const fraHocr = createEarlyPrintHocr('fefto', false);
        let batchSelectCalls = 0;

        mocks.selectOcrPagesForSupersession.mockImplementation(async ({pages}: {pages: unknown[]}) => {
            batchSelectCalls += 1;
            if (batchSelectCalls === 2) {
                // Remove the traineddata file before batch 2 starts: batch 2 must reuse
                // the job-scoped dictionary cached in batch 1 instead of re-reading disk.
                await rm(dictionaryPath, {force: true});
            }
            return {
                pages: pages.slice(0, 1),
                warnings: [],
                diagnostics: [],
            };
        });

        const makeEarlyPrintEngine = () =>
            vi.fn(async (request: Parameters<IOcrJob['runEngine']>[0]) => ({
                passes: request.passes.map((pass) => {
                    if (pass.languages[0] === 'ita_old') {
                        return {stderr: '', outputs: [longSHocr.slice()]};
                    }
                    if (pass.languages[0] === 'fra') {
                        return {stderr: '', outputs: [fraHocr.slice()]};
                    }
                    return {stderr: '', outputs: [pass.runtime.hocrCharBoxes ? baseHocr.slice() : longSHocrFirstReading.slice()]};
                }),
            }));

        const job1 = await runOcrJob(
            createJob({
                jobId: 'job-dict-cache-1',
                pages: {
                    kind: 'range',
                    firstPage: requirePageNumber(1),
                    lastPage: requirePageNumber(5001),
                    languages: ['eng'],
                },
                runEngine: makeEarlyPrintEngine(),
            }),
        );

        expect(job1.success).toBe(true);
        expect(batchSelectCalls).toBe(2);
        expect(mergedPageNumbers).toEqual([1, 5001]);
        expect(job1.diagnostics?.some((d) => d.code === 'OCR_EARLY_PRINT_UNAVAILABLE')).toBeFalsy();

        // A second job after job 1 finishes must NOT inherit job 1's cleared cache:
        // because eng.traineddata is still absent, early-print reading reports unavailable.
        const job2 = await runOcrJob(
            createJob({
                jobId: 'job-dict-cache-2',
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                runEngine: makeEarlyPrintEngine(),
            }),
        );

        expect(job2.success).toBe(true);
        expect(job2.diagnostics?.some((d) => d.code === 'OCR_EARLY_PRINT_UNAVAILABLE')).toBe(true);
    });

    it('unlinks the page raster after an Early Print reread failure', async () => {
        await writeFile(join(tempDir, 'eng.traineddata'), new Uint8Array(4));
        // 36 in-word 'f' characters and no 's' cross the long-s signature threshold (>= 30 letters, >= 45% f).
        const longSHocrFirstReading = createEarlyPrintHocr('fefto');
        const failedRasterPaths: string[] = [];

        const failingEarlyPrintResult = await runOcrJob(
            createJob({
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                runEngine: vi.fn(async (request: Parameters<IOcrJob['runEngine']>[0]) => {
                    if (!(request.image instanceof Uint8Array)) {
                        failedRasterPaths.push(request.image.path);
                    }
                    if (!request.passes[0]!.languages.includes('ita_old')) {
                        return {passes: [{stderr: '', outputs: [longSHocrFirstReading.slice()]}]};
                    }
                    throw new Error('early-print reread timed out');
                }),
            }),
        );

        expect(failingEarlyPrintResult.success).toBe(true);
        expect(mocks.renderOcrPageToPpm).toHaveBeenCalledTimes(1);
        expect(failedRasterPaths).toHaveLength(2);
        expect(failedRasterPaths[1]).toBe(failedRasterPaths[0]);
        await expect(stat(failedRasterPaths[0]!)).rejects.toMatchObject({code: 'ENOENT'});
    });

    it('unlinks the page raster when aborted mid-Early-Print reread', async () => {
        await writeFile(join(tempDir, 'eng.traineddata'), new Uint8Array(4));
        // 36 in-word 'f' characters and no 's' cross the long-s signature threshold (>= 30 letters, >= 45% f).
        const longSHocrFirstReading = createEarlyPrintHocr('fefto');
        const controller = new AbortController();
        let abortedRasterPath = '';

        await expect(
            runOcrJob(
                createJob({
                    pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                    signal: controller.signal,
                    runEngine: vi.fn(async (request: Parameters<IOcrJob['runEngine']>[0]) => {
                        if (!(request.image instanceof Uint8Array)) {
                            abortedRasterPath = request.image.path;
                        }
                        if (!request.passes[0]!.languages.includes('ita_old')) {
                            return {passes: [{stderr: '', outputs: [longSHocrFirstReading.slice()]}]};
                        }
                        controller.abort(new DOMException('user canceled', 'AbortError'));
                        throw controller.signal.reason;
                    }),
                }),
            ),
        ).rejects.toMatchObject({name: 'AbortError'});

        expect(mocks.renderOcrPageToPpm).toHaveBeenCalledTimes(1);
        expect(abortedRasterPath).not.toBe('');
        await expect(stat(abortedRasterPath)).rejects.toMatchObject({code: 'ENOENT'});
    });

    it('retains the page raster when the engine fails with unproven native termination on first pass or Early Print reread', async () => {
        const unprovenError = markUnprovenNativeTermination(new Error('engine helper still alive'), 'pid still running');
        let rasterPath = '';
        await expect(
            runOcrJob(
                createJob({
                    pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                    runEngine: vi.fn(async (request: Parameters<IOcrJob['runEngine']>[0]) => {
                        if (!(request.image instanceof Uint8Array)) {
                            rasterPath = request.image.path;
                        }
                        throw unprovenError;
                    }),
                }),
            ),
        ).rejects.toBe(unprovenError);

        expect(rasterPath).not.toBe('');
        await expect(stat(rasterPath)).resolves.toBeDefined();

        // Also verify unproven termination during the Early Print reread propagates and retains the raster.
        await writeFile(join(tempDir, 'eng.traineddata'), new Uint8Array(4));
        // 36 in-word 'f' characters and no 's' cross the long-s signature threshold (>= 30 letters, >= 45% f).
        const longSHocrFirstReading = createEarlyPrintHocr('fefto');
        const rereadUnproven = markUnprovenNativeTermination(new Error('reread helper still alive'), 'pid still running');
        let rereadRasterPath = '';
        await expect(
            runOcrJob(
                createJob({
                    jobId: 'job-reread-unproven',
                    pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                    runEngine: vi.fn(async (request: Parameters<IOcrJob['runEngine']>[0]) => {
                        if (!(request.image instanceof Uint8Array)) {
                            rereadRasterPath = request.image.path;
                        }
                        if (!request.passes[0]!.languages.includes('ita_old')) {
                            return {passes: [{stderr: '', outputs: [longSHocrFirstReading.slice()]}]};
                        }
                        throw rereadUnproven;
                    }),
                }),
            ),
        ).rejects.toBe(rereadUnproven);

        expect(rereadRasterPath).not.toBe('');
        await expect(stat(rereadRasterPath)).resolves.toBeDefined();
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
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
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
            await expect(job1).rejects.toMatchObject({name: 'AbortError'});
            await expect(stat(rasterPath1)).rejects.toMatchObject({code: 'ENOENT'});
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
                pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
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
                await expect(stat(rasterPath2)).rejects.toMatchObject({code: 'ENOENT'});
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
                        {pageNumber: requirePageNumber(1), languages: ['eng']},
                        {pageNumber: requirePageNumber(2), languages: ['eng']},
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
            await expect(stat(lanePaths[1]!)).rejects.toMatchObject({code: 'ENOENT'});

            stuckExit.resolve();
            await vi.waitFor(async () => {
                await expect(stat(lanePaths[0]!)).rejects.toMatchObject({code: 'ENOENT'});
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
                getPageRaster: async (pageNumber: number) => ({dpi: dpiByPage.get(pageNumber)!}),
            });
            const recognizedOrder: Array<{pageNumber: number; dpi: string}> = [];
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                const pageNumber = args[2] as number;
                const dpi = String(args[5]);
                recognizedOrder.push({pageNumber, dpi});
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });

            const result = await runOcrJob(
                createJob({
                    pages: [1, 2, 3, 4, 5, 6].map((pageNumber) => ({
                        pageNumber: requirePageNumber(pageNumber),
                        languages: ['eng'],
                    })),
                    options: {supersessionPolicy: 'missing-only'},
                }),
            );

            expect(result.success).toBe(true);
            // Resolution is a per-call engine parameter, so one warm instance reads every page in document order.
            expect(recognizedOrder).toEqual([
                {pageNumber: 1, dpi: '150'},
                {pageNumber: 2, dpi: '300'},
                {pageNumber: 3, dpi: '150'},
                {pageNumber: 4, dpi: '200'},
                {pageNumber: 5, dpi: '300'},
                {pageNumber: 6, dpi: '150'},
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
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                langOrder.push(args[2] as number);
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });

            const langResult = await runOcrJob(
                createJob({
                    jobId: 'job-mixed-lang',
                    pages: [
                        {pageNumber: requirePageNumber(1), languages: ['eng', 'ara']},
                        {pageNumber: requirePageNumber(2), languages: ['rus']},
                        {pageNumber: requirePageNumber(3), languages: ['ara', 'eng']},
                        {pageNumber: requirePageNumber(4), languages: ['rus']},
                        {pageNumber: requirePageNumber(5), languages: ['eng', 'ara']},
                    ],
                    options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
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

    it('preserves exact checkpoint resume semantics and merged page order across mixed-DPI jobs', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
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
                getPageRaster: async (pageNumber: number) => ({dpi: dpiByPage.get(pageNumber)!}),
            });

            const pages = [1, 2, 3, 4, 5, 6].map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages: ['eng'],
            }));
            const abortController = new AbortController();
            const firstRunRendered: number[] = [];
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                const pageNumber = args[2] as number;
                firstRunRendered.push(pageNumber);
                if (pageNumber === 4) {
                    abortController.abort(new DOMException('interrupted mid-batch', 'AbortError'));
                    throw abortController.signal.reason;
                }
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });

            await expect(
                runOcrJob(
                    createJob({
                        jobId: 'job-resume-1',
                        pages,
                        options: {supersessionPolicy: 'missing-only'},
                        signal: abortController.signal,
                    }),
                ),
            ).rejects.toMatchObject({name: 'AbortError'});
            expect(firstRunRendered).toEqual([1, 2, 3, 4]);

            // Resume the identical job: pages 1 to 3 must restore from checkpoints without re-rendering.
            const resumedRendered: number[] = [];
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                resumedRendered.push(args[2] as number);
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });

            const resumed = await runOcrJob(
                createJob({
                    jobId: 'job-resume-2',
                    pages,
                    options: {supersessionPolicy: 'missing-only'},
                }),
            );

            expect(resumed.success).toBe(true);
            expect(resumedRendered).toEqual([4, 5, 6]);
            expect(mergedPageNumbers).toEqual([1, 2, 3, 4, 5, 6]);
        } finally {
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('keeps language grouping strictly bounded inside each 5,000-page checkpoint batch', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            // Two batches (1..5000 and 5001..5004), each keeping 3 targets in alternating languages.
            const languagesByPage = new Map<number, string[]>([
                [1, ['eng']],
                [2, ['rus']],
                [3, ['eng']],
                [5001, ['rus']],
                [5002, ['eng']],
                [5003, ['rus']],
            ]);
            mocks.selectOcrPagesForSupersession.mockImplementation(async ({pages}: {pages: Array<{pageNumber: number}>}) => ({
                pages: pages
                    .filter((page) => languagesByPage.has(page.pageNumber))
                    .map((page) => ({...page, languages: languagesByPage.get(page.pageNumber)!})),
                warnings: [],
                diagnostics: [],
            }));
            const renderedOrder: number[] = [];
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                renderedOrder.push(args[2] as number);
                await writeFile(args[4] as string, 'P5\n1 1\n255\n\x00');
            });

            const result = await runOcrJob(
                createJob({
                    jobId: 'job-batch-bounded-languages',
                    pages: {
                        kind: 'range',
                        firstPage: requirePageNumber(1),
                        lastPage: requirePageNumber(5003),
                        languages: ['eng'],
                    },
                    options: {supersessionPolicy: 'missing-only'},
                }),
            );

            expect(result.success).toBe(true);
            // Batch 1 (1, 2, 3) finishes grouped [1, 3, 2] before Batch 2 (5001, 5002, 5003) runs grouped [5001, 5003, 5002].
            expect(renderedOrder).toEqual([1, 3, 2, 5001, 5003, 5002]);
            // Writer still receives all recognized pages in exact document order.
            expect(mergedPageNumbers).toEqual([1, 2, 3, 5001, 5002, 5003]);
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
            const baseWords = ['Pafchz', ...Array.from({length: 17}, () => 'fefto')];
            const itaOldWords = ['Paſchz', ...Array.from({length: 17}, () => 'feſto')];
            const fraWords = ['Pafchæ', ...Array.from({length: 17}, () => 'fefto')];
            const basePlain = buildWordsHocr(baseWords, false);
            const baseChars = buildWordsHocr(baseWords, true);
            const itaOldChars = buildWordsHocr(itaOldWords, true);
            const fraPlain = buildWordsHocr(fraWords, false);
            const releaseEngIta = Promise.withResolvers<void>();
            const latPrepStarted = Promise.withResolvers<void>();
            const writtenLayers = new Map<number, IOcrStructuredPageLayer>();
            mocks.writeSearchablePdf.mockImplementationOnce(
                async ({sessionId, pages}: {sessionId: string; pages: AsyncIterable<{pageNumber: number; layerPath: string}>}) => {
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
                        {pageNumber: requirePageNumber(1), languages: ['lat']},
                        {pageNumber: requirePageNumber(2), languages: ['eng']},
                    ],
                    options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                        const pageNumber = Number(/-page-(\d+)-/u.exec(JSON.stringify(request.image))?.[1]);
                        return {
                            passes: await Promise.all(
                                request.passes.map(async (pass) => {
                                    if (pass.languages[0] === 'ita_old') {
                                        if (pageNumber === 2) {
                                            await releaseEngIta.promise;
                                        }
                                        return {stderr: '', outputs: [itaOldChars.slice()]};
                                    }
                                    if (pass.languages[0] === 'fra') {
                                        return {stderr: '', outputs: [fraPlain.slice()]};
                                    }
                                    return {stderr: '', outputs: [(pass.runtime.hocrCharBoxes ? baseChars : basePlain).slice()]};
                                }),
                            ),
                        };
                    }),
                    prepareEarlyPrintModels,
                }),
            );

            expect(result.success).toBe(true);
            expect(result.diagnostics).toContainEqual(expect.objectContaining({pageNumber: 1, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
            expect(result.diagnostics).not.toContainEqual(expect.objectContaining({pageNumber: 2, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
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

    it('evicts rejected early-print model installs in runOcrJob so a subsequent batch retries and succeeds', async () => {
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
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
            const baseWords = ['Pafchz', ...Array.from({length: 17}, () => 'fefto')];
            const itaOldWords = ['Paſchz', ...Array.from({length: 17}, () => 'feſto')];
            const fraWords = ['Pafchæ', ...Array.from({length: 17}, () => 'fefto')];
            const basePlain = buildWordsHocr(baseWords, false);
            const baseChars = buildWordsHocr(baseWords, true);
            const itaOldChars = buildWordsHocr(itaOldWords, true);
            const fraPlain = buildWordsHocr(fraWords, false);

            // Span two 5,000-page checkpoint batches: page 1 in batch 1, page 5001 in batch 2.
            mocks.selectOcrPagesForSupersession.mockImplementation(async ({pages}: {pages: Array<{pageNumber: number}>}) => ({
                pages: pages.filter((page) => page.pageNumber === 1 || page.pageNumber === 5001),
                warnings: [],
                diagnostics: [],
            }));
            const writtenLayers = new Map<number, IOcrStructuredPageLayer>();
            mocks.writeSearchablePdf.mockImplementationOnce(
                async ({sessionId, pages}: {sessionId: string; pages: AsyncIterable<{pageNumber: number; layerPath: string}>}) => {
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
            let fraAttempts = 0;
            const prepareEarlyPrintModels = vi.fn<IOcrJob['prepareEarlyPrintModels']>(async (codes) => {
                if (codes.includes('fra')) {
                    fraAttempts += 1;
                    if (fraAttempts === 1) {
                        throw new Error('transient fra download failure');
                    }
                }
            });

            const result = await runOcrJob(
                createJob({
                    jobId: 'job-evict-rejected-early-print-models',
                    pages: {
                        kind: 'range',
                        firstPage: requirePageNumber(1),
                        lastPage: requirePageNumber(5001),
                        languages: ['eng'],
                    },
                    options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => ({
                        passes: request.passes.map((pass) => {
                            if (pass.languages[0] === 'ita_old') {
                                return {stderr: '', outputs: [itaOldChars.slice()]};
                            }
                            if (pass.languages[0] === 'fra') {
                                return {stderr: '', outputs: [fraPlain.slice()]};
                            }
                            return {stderr: '', outputs: [(pass.runtime.hocrCharBoxes ? baseChars : basePlain).slice()]};
                        }),
                    })),
                    prepareEarlyPrintModels,
                }),
            );

            expect(result.success).toBe(true);
            expect(fraAttempts).toBe(2);
            expect(result.diagnostics).toContainEqual(expect.objectContaining({pageNumber: 1, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
            expect(result.diagnostics).not.toContainEqual(expect.objectContaining({pageNumber: 5001, code: 'OCR_EARLY_PRINT_UNAVAILABLE'}));
            expect(ocrPageLayerText(writtenLayers.get(1)!)).not.toContain('ſ');
            const page5001Text = ocrPageLayerText(writtenLayers.get(5001)!);
            expect(page5001Text).toContain('Paſchæ');
            expect(page5001Text).toContain('feſto');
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
            const engineCalls: Array<{pageNumber: number; languages: string[]; path: string; exists: boolean}> = [];
            mocks.prepareOcrPageRasterFile.mockImplementation(async ({renderedPath}: {renderedPath: string}) => ({
                width: 800,
                height: 100,
                image: {kind: 'file', path: renderedPath, width: 800, height: 100},
            }));
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                const pageNumber = args[2] as number;
                const outputPath = args[4] as string;
                rasterPathsByPage.set(pageNumber, outputPath);
                await writeFile(outputPath, 'P5\n1 1\n255\n\x00');
            });

            const result = await runOcrJob(
                createJob({
                    jobId: 'job-multilingual-chunk',
                    pages: [
                        {pageNumber: requirePageNumber(1), languages: ['eng', 'heb']},
                        {pageNumber: requirePageNumber(2), languages: ['eng', 'heb']},
                        {pageNumber: requirePageNumber(3), languages: ['eng', 'heb']},
                    ],
                    options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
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
            expect(mocks.renderOcrPageToPpm).toHaveBeenCalledTimes(3);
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
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                const outputPath = args[4] as string;
                cancelRasterPaths.push(outputPath);
                await writeFile(outputPath, 'P5\n1 1\n255\n\x00');
            });

            await expect(
                runOcrJob(
                    createJob({
                        jobId: 'job-multilingual-cancel',
                        pages: [
                            {pageNumber: requirePageNumber(1), languages: ['heb', 'eng']},
                            {pageNumber: requirePageNumber(2), languages: ['heb', 'eng']},
                        ],
                        options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
                        signal: cancelController.signal,
                        runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                            const lang = request.passes[0]!.languages[0]!;
                            if (lang === 'eng') {
                                cancelController.abort(new DOMException('Canceled mid-page', 'AbortError'));
                                throw cancelController.signal.reason;
                            }
                            return {passes: [{stderr: '', outputs: [hocr('שלום', 'heb', 'rtl', 200, 320)]}]};
                        }),
                    }),
                ),
            ).rejects.toMatchObject({name: 'AbortError'});

            expect(cancelRasterPaths).toHaveLength(1);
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

    it('bounds desktop multi-script live rasters and Poppler prefetch batches by estimated scratch budget', async () => {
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
            const pages = [1, 2, 3, 4, 5, 6].map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages: ['eng', 'heb'],
            }));
            // 21 x 22 in at 300 DPI = 6300 x 6600 px (~119 MiB PPM per page; 6 pages = ~714 MiB).
            pageSizeRead.mockResolvedValue({
                status: 'available',
                pageSizes: new Map(pages.map((page) => [page.pageNumber, {width: 21, height: 22}])),
            });

            // Case 1: 188 MiB scratch budget (700 MiB free disk minus 512 MiB reserve) -> 1 page fits per raster batch,
            // never prefetching 6 x 119 MiB = 714 MiB onto disk.
            mocks.rasterBudgetBytes = 188 * 1024 * 1024;
            const livePaths1 = new Set<string>();
            let maxLiveDuringRecognition = 0;
            const calls1: string[] = [];
            mocks.prepareOcrPageRasterFile.mockImplementation(async ({renderedPath}: {renderedPath: string}) => ({
                width: 800,
                height: 100,
                image: {kind: 'file', path: renderedPath, width: 800, height: 100},
            }));
            mocks.renderOcrPageToPpm.mockImplementation(async (args: unknown[]) => {
                const outputPath = args[4] as string;
                livePaths1.add(outputPath);
                await writeFile(outputPath, 'P5\n1 1\n255\n\x00');
            });

            const result1 = await runOcrJob(
                createJob({
                    jobId: 'job-multilingual-scratch-188mib',
                    pages,
                    options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                        const path = isOcrEngineImageFile(request.image) ? request.image.path : '';
                        const pageNumber = Number(/-page-(\d+)-/u.exec(path)?.[1]);
                        const lang = request.passes[0]!.languages[0]!;
                        const currentlyExisting = [...livePaths1].filter((candidate) => existsSync(candidate)).length;
                        maxLiveDuringRecognition = Math.max(maxLiveDuringRecognition, currentlyExisting);
                        calls1.push(`${pageNumber}:${lang}`);
                        return {
                            passes: [
                                {
                                    stderr: '',
                                    outputs: [
                                        lang === 'eng'
                                            ? hocr(`Page${pageNumber}`, 'eng', 'ltr', 20, 160)
                                            : hocr('שלום', 'heb', 'rtl', 200, 320),
                                    ],
                                },
                            ],
                        };
                    }),
                }),
            );

            expect(result1.success).toBe(true);
            expect(maxLiveDuringRecognition).toBe(1);
            expect(calls1).toEqual([
                '1:eng',
                '1:heb',
                '2:heb',
                '2:eng',
                '3:eng',
                '3:heb',
                '4:heb',
                '4:eng',
                '5:eng',
                '5:heb',
                '6:heb',
                '6:eng',
            ]);

            // Case 2: 250 MiB scratch budget with mixed DPI (page 1 at 150 DPI, pages 2-4 at 300 DPI).
            // Page 1 renders alone (150 DPI); pages 2+3 (~238 MiB <= 250 MiB) batch together in Poppler; page 4 renders alone.
            mocks.rasterBudgetBytes = 250 * 1024 * 1024;
            const fourPages = [1, 2, 3, 4].map((pageNumber) => ({
                pageNumber: requirePageNumber(pageNumber),
                languages: ['eng', 'heb'],
            }));
            mocks.detectSourceDpiDetails.mockResolvedValue({
                documentDpi: 300,
                getPageRaster: async (pageNumber: number) => ({dpi: pageNumber === 1 ? 150 : 300}),
            });
            pageSizeRead.mockResolvedValue({
                status: 'available',
                pageSizes: new Map([
                    [1, {width: 42, height: 44}],
                    [2, {width: 21, height: 22}],
                    [3, {width: 21, height: 22}],
                    [4, {width: 21, height: 22}],
                ]),
            });
            const batchedPageGroups: number[][] = [];
            mocks.renderOcrPageBatchToPpm.mockImplementation(
                async ({targets}: {targets: Array<{pageNumber: number; outputPath: string}>}) => {
                    batchedPageGroups.push(targets.map((target) => target.pageNumber));
                    for (const target of targets) {
                        await writeFile(target.outputPath, 'P5\n1 1\n255\n\x00');
                    }
                },
            );
            const calls2: string[] = [];
            const result2 = await runOcrJob(
                createJob({
                    jobId: 'job-multilingual-scratch-250mib-boundary',
                    pages: fourPages,
                    options: {supersessionPolicy: 'missing-only'},
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                        const path = isOcrEngineImageFile(request.image) ? request.image.path : '';
                        const pageNumber = Number(/-page-(\d+)-/u.exec(path)?.[1]);
                        const lang = request.passes[0]!.languages[0]!;
                        calls2.push(`${pageNumber}:${lang}`);
                        return {
                            passes: [
                                {
                                    stderr: '',
                                    outputs: [
                                        lang === 'eng'
                                            ? hocr(`Page${pageNumber}`, 'eng', 'ltr', 20, 160)
                                            : hocr('שלום', 'heb', 'rtl', 200, 320),
                                    ],
                                },
                            ],
                        };
                    }),
                }),
            );

            expect(result2.success).toBe(true);
            expect(calls2).toEqual(['1:eng', '1:heb', '2:heb', '2:eng', '3:eng', '3:heb', '4:heb', '4:eng']);
            expect(batchedPageGroups).toEqual([[2, 3]]);

            // Case 3: Unknown page geometry renders one page at a time without batching.
            mocks.rasterBudgetBytes = 200 * 1024 * 1024;
            mocks.detectSourceDpiDetails.mockResolvedValue(null);
            pageSizeRead.mockResolvedValue({status: 'available', pageSizes: new Map()});
            const calls3: string[] = [];
            const result3 = await runOcrJob(
                createJob({
                    jobId: 'job-multilingual-scratch-unknown-geometry',
                    pages: [1, 2, 3].map((pageNumber) => ({
                        pageNumber: requirePageNumber(pageNumber),
                        languages: ['eng', 'heb'],
                    })),
                    options: {renderDpi: 300, supersessionPolicy: 'missing-only'},
                    runEngine: vi.fn<IOcrJob['runEngine']>(async (request) => {
                        const path = isOcrEngineImageFile(request.image) ? request.image.path : '';
                        const pageNumber = Number(/-page-(\d+)-/u.exec(path)?.[1]);
                        const lang = request.passes[0]!.languages[0]!;
                        calls3.push(`${pageNumber}:${lang}`);
                        return {
                            passes: [
                                {
                                    stderr: '',
                                    outputs: [
                                        lang === 'eng'
                                            ? hocr(`Page${pageNumber}`, 'eng', 'ltr', 20, 160)
                                            : hocr('שלום', 'heb', 'rtl', 200, 320),
                                    ],
                                },
                            ],
                        };
                    }),
                }),
            );
            expect(result3.success).toBe(true);
            expect(calls3).toEqual(['1:eng', '1:heb', '2:heb', '2:eng', '3:eng', '3:heb']);
        } finally {
            mocks.rasterBudgetBytes = undefined;
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('uses the repaired Poppler PDF and keeps the memoized fallback for later pages in the same batch (S2)', async () => {
        const repairedPdfPath = join(tempDir, 'repaired-mid-batch.pdf');
        await writeFile(repairedPdfPath, '%PDF-1.7\nrepaired\n%%EOF\n');
        mocks.preparePdfForPoppler.mockResolvedValue({
            pdfPath: repairedPdfPath,
            warnings: ['Normalized PDF for Poppler'],
        });
        const observedInputs: Array<{pageNumber: number; pdfPath: string; fallbackPath: string}> = [];
        const policySpy = vi.spyOn(ocrRuntimePolicy, 'getOcrRuntimePolicy').mockReturnValue({
            globalPageSlots: 1,
            modelDownloadConcurrency: 1,
        });
        vi.stubEnv('OCR_CONCURRENCY', '1');
        try {
            mocks.renderOcrPageToPpm.mockImplementation(
                async (args: unknown[], prepareFallback: () => Promise<{pdfPath: string; warnings: string[]}>) => {
                    const pageNumber = args[2] as number;
                    const pdfPath = args[3] as string;
                    const renderedPath = args[4] as string;
                    const fallback = await prepareFallback();
                    observedInputs.push({pageNumber, pdfPath, fallbackPath: fallback.pdfPath});
                    await writeFile(renderedPath, 'P5\n1 1\n255\n\x00');
                },
            );

            const result = await runOcrJob(
                createJob({
                    pages: [
                        {pageNumber: requirePageNumber(1), languages: ['eng']},
                        {pageNumber: requirePageNumber(2), languages: ['eng']},
                    ],
                }),
            );

            expect(result.success).toBe(true);
            expect(mocks.preparePdfForPoppler).toHaveBeenCalledOnce();
            expect(observedInputs).toEqual([
                {pageNumber: 1, pdfPath: sourcePdfPath, fallbackPath: repairedPdfPath},
                {pageNumber: 2, pdfPath: repairedPdfPath, fallbackPath: repairedPdfPath},
            ]);
        } finally {
            policySpy.mockRestore();
            vi.unstubAllEnvs();
        }
    });

    it('releases each batch canonical-rotation PDF after its renders settle, and retains it on unproven termination (S3)', async () => {
        const canonicalPath1 = join(tempDir, 'batch-1-canonical.pdf');
        const canonicalPath2 = join(tempDir, 'batch-2-canonical.pdf');
        await writeFile(canonicalPath1, '%PDF-1.7\nrot1\n%%EOF\n');
        await writeFile(canonicalPath2, '%PDF-1.7\nrot2\n%%EOF\n');
        let canonicalBatch1ExistsWhenBatch2Starts: boolean | undefined;
        mocks.selectOcrPagesForSupersession.mockImplementation(async ({pages}: {pages: unknown[]}) => ({
            pages: pages.slice(0, 1),
            warnings: [],
            diagnostics: [],
        }));
        mocks.prepareOcrCanonicalRotationPdf
            .mockImplementationOnce(async () => canonicalPath1)
            .mockImplementationOnce(async () => {
                canonicalBatch1ExistsWhenBatch2Starts = existsSync(canonicalPath1);
                return canonicalPath2;
            });

        const result = await runOcrJob(
            createJob({
                pages: {
                    kind: 'range',
                    firstPage: requirePageNumber(1),
                    lastPage: requirePageNumber(5001),
                    languages: ['eng'],
                },
            }),
        );

        expect(result.success).toBe(true);
        expect(canonicalBatch1ExistsWhenBatch2Starts).toBe(false);
        expect(existsSync(canonicalPath2)).toBe(false);

        // On unproven native termination, the active batch's canonical PDF stays retained.
        const retainedCanonical = join(tempDir, 'batch-unproven-canonical.pdf');
        await writeFile(retainedCanonical, '%PDF-1.7\nrot-unproven\n%%EOF\n');
        mocks.prepareOcrCanonicalRotationPdf.mockResolvedValueOnce(retainedCanonical);
        mocks.renderOcrPageToPpm.mockRejectedValueOnce(
            markUnprovenNativeTermination(new Error('pdftoppm timed out'), 'pdftoppm child still alive'),
        );

        await expect(
            runOcrJob(
                createJob({
                    pages: [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                }),
            ),
        ).rejects.toThrow('pdftoppm timed out');
        expect(existsSync(retainedCanonical)).toBe(true);
    });
});
