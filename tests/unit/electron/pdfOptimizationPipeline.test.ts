import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {basename, join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {IRecompressImagesInstructions} from '@contracts/browserPageOpsWriters';
import {requireRequestId} from '@contracts/shared';
import {encodePnm} from '@ocr-core/ppmRaster';
import type {IPdfPageSize} from '@electron/pdf/pdfPageSizes';
import type {IOpenPdfRasterJobOptions, IPdfRasterJob, IPdfRasterPageRequest} from '@electron/pdf/pdfRasterHost';
import type {IClassifiedPage, IRecompressImagesReport, IReplacementPage} from '@electron/features/documents/main/pdfOptimizationPasses';

const state = vi.hoisted(() => ({
    tempRoot: '',
    pageSizes: [] as IPdfPageSize[],
    classified: new Map<number, IClassifiedPage>(),
    renderCalls: [] as IPdfRasterPageRequest[],
    replaceRequests: [] as IReplacementPage[],
    recompressCalls: [] as Array<{input: string; output: string; instructions: IRecompressImagesInstructions}>,
    recompressReports: [] as Array<(IRecompressImagesReport & {writes: boolean}) | undefined>,
    rewriteCalls: [] as Array<{sourcePath: string; outputPath: string; compressStreams: boolean; linearize: boolean}>,
    rewriteBytes: 8 as number,
    rewriteError: null as Error | null,
    isSigned: false,
}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => true,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({getAppTempDir: () => state.tempRoot}));

vi.mock('@electron/features/page-ops/public', () => ({
    assertNonEmptyPdfOutput: async () => undefined,
    getPdfPageCount: async () => state.pageSizes.length,
    resolveNativePageOpsPath: () => '/mock/evb-pdf-page-ops',
}));

vi.mock('@electron/pdf/pdfPageSizes', () => ({
    createPdfPageSizeStore: () => ({
        forEachChunk: async (onChunk: (chunk: {pages: IPdfPageSize[]}) => void) => onChunk({pages: state.pageSizes}),
        readRange: async (firstPage: number, lastPageExclusive: number) =>
            state.pageSizes.filter((page) => page.pageNumber >= firstPage && page.pageNumber < lastPageExclusive),
        close: async () => undefined,
    }),
}));

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    return {
        ...actual,
        openPdfRasterJob: async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
            const stagedDir = join(options.scratchRoot ?? state.tempRoot, 'raster-staged');
            await mkdir(stagedDir, {recursive: true});
            return {
                stagedDir,
                renderPage: async (request: IPdfRasterPageRequest) => {
                    state.renderCalls.push(request);
                    const channels = request.channels ?? 3;
                    const bytes = encodePnm(4, 4, channels, new Uint8Array(4 * 4 * channels).fill(128));
                    const outputPath = join(stagedDir, `page-${request.page}.pnm`);
                    await writeFile(outputPath, bytes);
                    return {seq: 1, page: request.page, outputPath, width: 4, height: 4, channels, bytes: bytes.byteLength};
                },
                close: async () => ({terminationProven: true, closeDurationMs: 0, scratchRemoved: false, stagedDir}),
                cleanupStagedOutputs: async () => rm(stagedDir, {recursive: true, force: true}),
            } as unknown as IPdfRasterJob;
        },
    };
});

vi.mock('@electron/image/tryCreatePdfWithNativeImageCombiner', () => ({
    writePdfWithNativeImageCombineManifest: async (_manifestPath: string, chunkPath: string) => {
        await writeFile(chunkPath, '%PDF-1.4\n%chunk\n');
        return true;
    },
}));

vi.mock('@electron/features/documents/main/pdfOptimizationPasses', () => ({
    classifyPageImages: async (_input: string, _scratch: string, firstPage: number, lastPage: number) =>
        new Map([...state.classified].filter(([pageNumber]) => pageNumber >= firstPage && pageNumber <= lastPage)),
    replacePageImages: async (paths: {output: string}, pages: IReplacementPage[]) => {
        state.replaceRequests.push(...pages);
        await writeFile(paths.output, '%PDF-1.4\n%replaced\n');
        return pages.map((page) => page.pageNumber);
    },
    recompressImages: async (paths: {input: string; output: string}, instructions: IRecompressImagesInstructions) => {
        state.recompressCalls.push({input: paths.input, output: paths.output, instructions});
        const report = state.recompressReports.shift();
        if (report?.writes) {
            await writeFile(paths.output, `%PDF-1.4\n%${basename(paths.output)}\n`);
        }
        return report ?? {format: 'evb-pdf-recompress-images', images: [], pages: []};
    },
}));

vi.mock('@electron/features/documents/main/pdfSaveAsOptimization', () => ({
    rewritePdfForOptimize: async (sourcePath: string, outputPath: string, options: {compressStreams: boolean; linearize: boolean}) => {
        state.rewriteCalls.push({sourcePath, outputPath, compressStreams: options.compressStreams, linearize: options.linearize});
        if (state.rewriteError) {
            throw state.rewriteError;
        }
        await writeFile(outputPath, Buffer.alloc(state.rewriteBytes, 0x25));
    },
}));

vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    analyzePdfConformanceFile: async () => ({
        isSigned: state.isSigned,
        isEncrypted: false,
        isTagged: false,
        pdfaLevel: null,
        hasAcroForm: false,
        hasXfa: false,
        canIncrementalSave: true,
        saveRestrictions: [],
    }),
    validatePdfFile: async () => ({isValid: true, tool: 'qpdf', errors: [], warnings: []}),
}));

const {normalizePdfOptimizeOptions, optimizePdfCandidateFile, optimizePdfToFile, resolveOptimizePageRenderDpi} =
    await import('@electron/features/documents/main/pdfOptimization');
const {resolvePdfOptimizeSettings} = await import('@pdf-core/pdfOptimization');

function letterPage(pageNumber: number): IPdfPageSize {
    return {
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
    };
}

function report(pages: number[], summary: Partial<NonNullable<IRecompressImagesReport['summary']>>) {
    return {
        format: 'evb-pdf-recompress-images' as const,
        images: [],
        pages,
        summary: {
            jpegRecompressed: 0,
            flateConverted: 0,
            losslessJpegStripped: 0,
            losslessBilevelReencoded: 0,
            thumbnailsStripped: 0,
            notSmaller: 0,
            unsupported: 0,
            ...summary,
        },
        writes: true,
    };
}

let inputPath = '';

beforeEach(async () => {
    state.tempRoot = await mkdtemp(join(tmpdir(), 'optimize-pipeline-unit-'));
    state.pageSizes = [letterPage(1)];
    state.classified = new Map();
    state.renderCalls = [];
    state.replaceRequests = [];
    state.recompressCalls = [];
    state.recompressReports = [];
    state.rewriteCalls = [];
    state.rewriteBytes = 8;
    state.rewriteError = null;
    state.isSigned = false;
    inputPath = join(state.tempRoot, 'input.pdf');
    await writeFile(inputPath, Buffer.alloc(4096, 0x25));
});

afterEach(async () => {
    await rm(state.tempRoot, {recursive: true, force: true});
});

describe('normalizePdfOptimizeOptions', () => {
    it('accepts a legacy preset and a preset with setting overrides, and refuses anything else', () => {
        expect(normalizePdfOptimizeOptions({preset: 'balancedScanned'})).toEqual({preset: 'balancedScanned'});
        expect(normalizePdfOptimizeOptions({preset: 'custom', settings: {maxDpi: null, linearize: true}})).toEqual({
            preset: 'custom',
            settings: {maxDpi: null, linearize: true},
        });
        expect(normalizePdfOptimizeOptions({preset: 'lossless', settings: undefined})).toEqual({preset: 'lossless'});
        expect(() => normalizePdfOptimizeOptions({preset: 'tiny'})).toThrow('Invalid PDF optimize options');
        expect(() => normalizePdfOptimizeOptions({preset: 'custom', settings: {maxDpi: '300'}})).toThrow('Invalid PDF optimize options');
        expect(() => normalizePdfOptimizeOptions({preset: 'custom', settings: {pieceInfo: true}})).toThrow('Invalid PDF optimize options');
        expect(() => normalizePdfOptimizeOptions(null)).toThrow('Invalid PDF optimize options');
    });
});

describe('resolveOptimizePageRenderDpi', () => {
    const eligible = (sourceDpi: number | null, directRecompressEligible = false): IClassifiedPage => ({
        outcome: 'eligible',
        sourceDpi,
        directRecompressEligible,
    });

    it('never renders above the source DPI, caps at the preset DPI, and leaves direct image pages to recompress-images', () => {
        const balanced = resolvePdfOptimizeSettings({preset: 'balancedScanned'});
        expect(resolveOptimizePageRenderDpi(balanced, eligible(400))).toBe(200);
        expect(resolveOptimizePageRenderDpi(balanced, eligible(150))).toBe(150);
        expect(resolveOptimizePageRenderDpi(balanced, eligible(null))).toBe(200);
        // Within 1.2x of the cap: the image is rewritten in place instead of the page rendered.
        expect(resolveOptimizePageRenderDpi(balanced, eligible(240, true))).toBeNull();
        expect(resolveOptimizePageRenderDpi(balanced, eligible(400, true))).toBe(200);
        expect(resolveOptimizePageRenderDpi(balanced, eligible(null, true))).toBe(200);

        const keepResolution = resolvePdfOptimizeSettings({preset: 'custom', settings: {maxDpi: null}});
        expect(resolveOptimizePageRenderDpi(keepResolution, eligible(1200, true))).toBeNull();
        expect(resolveOptimizePageRenderDpi(keepResolution, eligible(null))).toBeNull();

        // Black and white binarizes the whole page, which an image rewrite cannot do.
        const blackAndWhite = resolvePdfOptimizeSettings({preset: 'blackAndWhite'});
        expect(resolveOptimizePageRenderDpi(blackAndWhite, eligible(300, true))).toBe(300);

        const imagesOnly = resolvePdfOptimizeSettings({preset: 'custom', settings: {scope: 'embeddedImagesOnly'}});
        expect(resolveOptimizePageRenderDpi(imagesOnly, eligible(400))).toBeNull();
    });
});

describe('optimizePdfCandidateFile', () => {
    it('runs one lossless image pass and a required compacting rewrite for the lossless preset', async () => {
        state.recompressReports = [report([1], {losslessJpegStripped: 2, losslessBilevelReencoded: 1})];
        const candidatePath = join(state.tempRoot, 'candidate.pdf');

        const result = await optimizePdfCandidateFile(
            inputPath,
            candidatePath,
            {preset: 'lossless'},
            {requestId: requireRequestId('lossless')},
        );

        expect(state.renderCalls).toHaveLength(0);
        expect(state.recompressCalls).toHaveLength(1);
        expect(state.recompressCalls[0]?.instructions).toEqual({maxByteRatio: 1, losslessOnly: true, stripThumbnails: false});
        expect(state.rewriteCalls).toEqual([
            {
                sourcePath: state.recompressCalls[0]?.output,
                outputPath: candidatePath,
                compressStreams: true,
                linearize: false,
            },
        ]);
        expect(result).toMatchObject({
            outcome: 'ready',
            originalBytes: 4096,
            optimizedBytes: 8,
            optimizedPages: 1,
            pageCount: 1,
            diagnostics: {
                replacedPages: 0,
                losslessJpegStripped: 2,
                losslessBilevelReencoded: 1,
                linearizeRequested: false,
                changedPageNumbers: [1],
            },
        });
        expect(existsSync(candidatePath)).toBe(true);
    });

    it('strips only thumbnails when lossless image optimization is off', async () => {
        state.pageSizes = [letterPage(1), letterPage(2), letterPage(3)];
        await optimizePdfCandidateFile(
            inputPath,
            join(state.tempRoot, 'candidate.pdf'),
            {preset: 'custom', settings: {mode: 'lossless', losslessImageOptimization: false, stripThumbnails: true, linearize: true}},
            {requestId: requireRequestId('thumbs')},
        );
        expect(state.recompressCalls[0]?.instructions).toEqual({
            maxByteRatio: 1,
            losslessOnly: true,
            stripThumbnails: true,
            skipPages: [1, 2, 3],
        });
        // Nothing changed, so the rewrite reads the source; it still runs, and linearizes as asked.
        expect(state.rewriteCalls[0]).toMatchObject({sourcePath: inputPath, linearize: true});
    });

    it('renders scan pages at their own DPI, leaves direct image pages to the image pass, and chains every pass', async () => {
        state.pageSizes = [letterPage(1), letterPage(2), letterPage(3), letterPage(4)];
        state.classified = new Map([
            [1, {outcome: 'eligible', sourceDpi: 180, directRecompressEligible: true}],
            [2, {outcome: 'eligible', sourceDpi: 400, directRecompressEligible: false}],
            [3, {outcome: 'eligible', sourceDpi: 150, directRecompressEligible: false}],
            [4, {outcome: 'visible-text', sourceDpi: null, directRecompressEligible: false}],
        ]);
        state.recompressReports = [
            report([1, 4], {jpegRecompressed: 1, flateConverted: 1, thumbnailsStripped: 0}),
            report([4], {losslessJpegStripped: 1}),
        ];
        const candidatePath = join(state.tempRoot, 'candidate.pdf');

        const result = await optimizePdfCandidateFile(
            inputPath,
            candidatePath,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('lossy')},
        );

        // Page 1 (direct, 180 <= 240) is not rendered; page 2 caps at 200; page 3 keeps its 150 DPI.
        expect(state.renderCalls.map((call) => [call.page, call.dpi, call.intent, call.annotations])).toEqual([
            [2, 200, 'display', 'disable'],
            [3, 150, 'display', 'disable'],
        ]);
        expect(state.replaceRequests.map((page) => page.pageNumber)).toEqual([2, 3]);
        const [lossyPass, losslessPass] = state.recompressCalls;
        expect(basename(lossyPass!.input)).toBe('replaced-pages.pdf');
        expect(lossyPass?.instructions).toEqual({
            targetDpi: 200,
            quality: 72,
            maxByteRatio: 0.9,
            skipPages: [2, 3],
            colorMode: 'original',
            recompressFlateImages: true,
            stripThumbnails: false,
        });
        expect(losslessPass?.input).toBe(lossyPass?.output);
        expect(losslessPass?.instructions).toEqual({maxByteRatio: 1, losslessOnly: true, skipPages: [2, 3]});
        expect(state.rewriteCalls[0]?.sourcePath).toBe(losslessPass?.output);
        expect(result.diagnostics).toEqual({
            replacedPages: 2,
            recompressedImages: 1,
            flateConvertedImages: 1,
            losslessJpegStripped: 1,
            losslessBilevelReencoded: 0,
            thumbnailsStripped: 0,
            linearizeRequested: false,
            changedPageNumbers: [1, 2, 3, 4],
        });
        expect(result.optimizedPages).toBe(4);
    });

    it('recompresses embedded images without rendering pages when the scope is embedded images only', async () => {
        state.classified = new Map([[1, {outcome: 'eligible', sourceDpi: 400, directRecompressEligible: false}]]);
        await optimizePdfCandidateFile(
            inputPath,
            join(state.tempRoot, 'candidate.pdf'),
            {preset: 'smallScanned', settings: {scope: 'embeddedImagesOnly', losslessImageOptimization: false}},
            {requestId: requireRequestId('images-only')},
        );
        expect(state.renderCalls).toHaveLength(0);
        expect(state.recompressCalls).toHaveLength(1);
        expect(state.recompressCalls[0]?.instructions).toMatchObject({targetDpi: 150, quality: 58, colorMode: 'grayscale'});
    });

    it('forwards imageScale to recompressImages and scales render DPI for low-DPI scans', async () => {
        const scaled = resolvePdfOptimizeSettings({preset: 'balancedScanned', settings: {imageScale: 0.5}});
        expect(resolveOptimizePageRenderDpi(scaled, {outcome: 'eligible', sourceDpi: 72, directRecompressEligible: false})).toBe(36);

        state.classified = new Map([[1, {outcome: 'eligible', sourceDpi: 72, directRecompressEligible: true}]]);
        await optimizePdfCandidateFile(
            inputPath,
            join(state.tempRoot, 'candidate.pdf'),
            {preset: 'balancedScanned', settings: {imageScale: 0.75, losslessImageOptimization: false}},
            {requestId: requireRequestId('scaled')},
        );
        expect(state.recompressCalls[0]?.instructions).toMatchObject({targetDpi: 200, imageScale: 0.75, quality: 72});
    });

    it('reports not-smaller with the compacted size and removes the copy', async () => {
        state.rewriteBytes = 4096;
        const candidatePath = join(state.tempRoot, 'candidate.pdf');
        const result = await optimizePdfCandidateFile(
            inputPath,
            candidatePath,
            {preset: 'lossless'},
            {requestId: requireRequestId('same')},
        );
        expect(result).toMatchObject({outcome: 'not-smaller', optimizedBytes: 4096, diagnostics: {changedPageNumbers: []}});
        expect(existsSync(candidatePath)).toBe(false);
    });

    it('fails when the compacting rewrite after an image pass fails, and writes nothing', async () => {
        state.recompressReports = [report([1], {losslessJpegStripped: 1})];
        state.rewriteError = new Error('qpdf exited with code 2');
        const outputPath = join(state.tempRoot, 'out.pdf');
        await expect(
            optimizePdfToFile(inputPath, outputPath, {preset: 'lossless'}, {requestId: requireRequestId('broken')}),
        ).rejects.toThrow('qpdf exited with code 2');
        expect(existsSync(outputPath)).toBe(false);
    });

    it('refuses a signed document before any pass', async () => {
        state.isSigned = true;
        await expect(
            optimizePdfCandidateFile(
                inputPath,
                join(state.tempRoot, 'candidate.pdf'),
                {preset: 'lossless'},
                {requestId: requireRequestId('signed')},
            ),
        ).rejects.toThrow(/does not rewrite/u);
        expect(state.recompressCalls).toHaveLength(0);
        expect(state.rewriteCalls).toHaveLength(0);
    });

    it('publishes a smaller legacy Optimize copy with its diagnostics', async () => {
        const outputPath = join(state.tempRoot, 'out.pdf');
        const result = await optimizePdfToFile(inputPath, outputPath, {preset: 'lossless'}, {requestId: requireRequestId('legacy')});
        expect(result).toMatchObject({outcome: 'saved', path: outputPath, optimizedBytes: 8, diagnostics: {linearizeRequested: false}});
        expect(existsSync(outputPath)).toBe(true);
    });
});
