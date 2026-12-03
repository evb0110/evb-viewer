import {createHash} from 'node:crypto';
import {access, copyFile, link, mkdir, mkdtemp, readFile, readdir, rm, stat, utimes, writeFile} from 'node:fs/promises';
import {existsSync, readdirSync, statSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {encode as encodePng} from 'fast-png';
import {join, relative, sep} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import type {IScanCleanupDetectionResult, IScanCleanupOptions, TScanCleanupProgress} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IScanCleanupRuntimePolicy} from '@contracts/resourcePolicies';
import {
    createArrayBackedPdfPageSizeStore,
    PDF_PAGE_SIZE_SIDECAR_FORMAT,
    PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES,
    PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
    readPdfPageSizeChunks,
    type IPdfPageSize,
    type IPdfPageSizeStore,
} from '@evb/scan-cleanup/core/pdfPageSizes';
import {createFileBackedScanCleanupResultStore} from '@evb/scan-cleanup/core/fileBackedResultStore';
import {decodeScanCleanupProvenanceStampHex} from '@evb/scan-cleanup/core/provenanceStamp';
import {sha256Utf8Hex} from '@evb/scan-cleanup/core/sha256Utf8Hex';
import {mergeScanCleanupPdfPathSidecar} from '@evb/scan-cleanup/core/streamingSidecars';
import {overlayScanCleanupTextLayerAndMeasure} from '@evb/scan-cleanup/core/overlayScanCleanupTextLayerAndMeasure';
import {readDetectionResultsForPageNumbers} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import {
    runScanCleanupConversion,
    validateScanCleanupBatchSummarySidecar,
    validateScanCleanupStreamingReport,
    type IRunScanCleanupPipelineDependencies,
    type IScanCleanupWorkerPaths,
} from '@evb/scan-cleanup/core/runScanCleanupConversion';
import type {ScanCleanupStreamingEvidenceError} from '@evb/scan-cleanup/core/errors';
import type {
    IScanCleanupDetectionResultStore,
    IScanCleanupPageRasterSource,
    IPdfPageSizeChunk,
    ISourceDpiDetectionResult,
    TScanCleanupLog,
} from '@evb/scan-cleanup/core/types';
import {resolveSourceDpi} from '@evb/scan-cleanup/core/types';
import {requirePageNumber} from '@contracts/pageNumbers';
import {loadScanCleanupPipelineWithBatchPages} from '@tests/helpers/loadScanCleanupPipelineWithBatchPages';
import {SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES, SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@contracts/scan-cleanup/inputLimits';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const roots: string[] = [];
const PNG = Buffer.from(
    encodePng({
        width: 1,
        height: 1,
        data: new Uint8Array(3),
        channels: 3,
        depth: 8,
    }),
);
const PPM = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([0, 0, 0])]);

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'color',
    readingOrder: 'ltr',
    thickness: 0,
    crop: false,
    matchPageSize: false,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 0,
        topMm: 0,
        rightMm: 0,
        bottomMm: 0,
    },
    despeckle: true,
    skipBlankPages: false,
    pageOverrides: {},
};

const policy: IScanCleanupRuntimePolicy = {
    rasterConcurrency: 2,
    logicalCpus: 8,
    totalRamBytes: 8 * 1024 ** 3,
};

function pageGeometry(pageNumber: number): IPdfPageSize {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 72,
        heightPoints: 72,
        rotation: 0,
    };
}

function detectionResultForPage(pageNumber: number): IScanCleanupDetectionResult {
    const brandedPageNumber = requirePageNumber(pageNumber);
    return {
        pageNumber: brandedPageNumber,
        classification: 'single-uncut-page',
        confidence: 1,
        cutterXPx: null,
        documentPrior: null,
        tier1Verdict: 'single-uncut-page',
        reconciled: false,
        clusterAgreement: 1,
        recommendedOutputMode: 'color',
        pagePlanEvidence: {
            pageNumber: brandedPageNumber,
            rotationDegrees: 0,
            layoutClassification: 'single-uncut-page',
            outputs: {},
        },
        sourcePageMetadata: {
            pageNumber: brandedPageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
            sourceDpi: 300,
        },
    };
}

function createBoundedDetectionResultStore(pageCount: number): IScanCleanupDetectionResultStore {
    const records = (firstPageNumber: number, lastPageNumberExclusive: number) =>
        Array.from({length: lastPageNumberExclusive - firstPageNumber}, (_, index) => detectionResultForPage(firstPageNumber + index));
    return {
        pageCount,
        resultCount: pageCount,
        append: async () => undefined,
        replace: async () => undefined,
        getPage: async (pageNumber) => (pageNumber >= 1 && pageNumber <= pageCount ? detectionResultForPage(pageNumber) : undefined),
        readRange: async (firstPageNumber, lastPageNumberExclusive) => records(firstPageNumber, lastPageNumberExclusive),
        forEachChunk: async (onChunk) => {
            for (let firstPageNumber = 1; firstPageNumber <= pageCount; firstPageNumber += SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
                const lastPageNumberExclusive = Math.min(pageCount + 1, firstPageNumber + SCAN_CLEANUP_STREAMING_BATCH_PAGES);
                await onChunk(records(firstPageNumber, lastPageNumberExclusive), firstPageNumber);
            }
        },
        close: async () => undefined,
    };
}

function paths(tempDir: string): IScanCleanupWorkerPaths {
    return {
        qpdfBinary: '/qpdf',
        pdftoppmBinary: '/pdftoppm',
        scanCleanupBinary: '/scan-cleanup',
        pdfImageCombineBinary: '/pdf-image-combine',
        pdfPageOpsBinary: '/pdf-page-ops',
        tempDir,
        provenanceStampSupport: false,
    };
}

// A run's scratch holds each batch's own directory, so a file is looked for
// at any depth below the root.
function findScratchFile(root: string, fileName: string) {
    return (
        readdirSync(root, {
            recursive: true,
            withFileTypes: true,
        })
            .filter((entry) => entry.isFile() && entry.name === fileName && entry.parentPath !== root)
            .map((entry) => join(entry.parentPath, entry.name))
            .sort((left, right) => statSync(right).mtimeMs - statSync(left).mtimeMs)[0] ?? null
    );
}

// These conversion controls are rasters; the native read must not write an
// assembler output or invent positioned source text on their refused pages.
async function rasterTextVisibilityResult(args: readonly string[]) {
    if (args[0] === 'annotation-index') {
        await writeFile(
            args[args.indexOf('--output') + 1]!,
            `${JSON.stringify({
                format: 'evb-pdf-annotation-name-index',
                schemaVersion: 1,
                pageCount: 200_000,
                chunkBytes: 4 * 1024 * 1024,
            })}\n`,
        );
        return {
            exitCode: 0,
            stderr: '',
            stdout: '',
        };
    }
    if (args[0] !== 'ocr-text-visibility') {
        return null;
    }
    const pages = (await readFile(args[args.indexOf('--pages-file') + 1]!, 'utf8')).trim().split('\n').map(Number);
    return {
        exitCode: 0,
        stderr: '',
        stdout: JSON.stringify({
            format: 'evb-pdf-ocr-text-visibility',
            schemaVersion: 4,
            pages: pages.map((pageNumber) => ({
                pageNumber,
                evbOcrLayer: false,
                paintedText: false,
                hiddenText: false,
                uncertain: null,
                unsupported: null,
                evbOcrLines: null,
                imageCoverage: 0,
                bitonalImageCoverage: 0,
                rotation: 0,
            })),
        }),
    };
}

function outputMetadata() {
    return {
        outputWidthPx: 1,
        outputHeightPx: 1,
        canvasWidthPx: 1,
        canvasHeightPx: 1,
        placementOffsetXPx: 0,
        placementOffsetYPx: 0,
        forwardTransform: null,
        rotationDegrees: 0,
        renderDpi: 300,
        layoutClassification: 'single-uncut-page',
        skewApplied: true,
        bilevelWritten: false,
        layeredWritten: false,
        half: 'full',
        outputMode: 'color',
        contentBox: {
            xPx: 0,
            yPx: 0,
            widthPx: 1,
            heightPx: 1,
        },
        warnings: [],
        warningEvents: [],
    };
}

// The text layer places words only through a forward transform.
function textOutputMetadata() {
    return {
        ...outputMetadata(),
        forwardTransform: {
            matrix: [
                [1, 0, 0],
                [0, 1, 0],
                [0, 0, 1],
            ],
        },
        inputWidthPx: 1,
        inputHeightPx: 1,
    };
}

function compactOutputMetadata() {
    return {
        ...outputMetadata(),
        cropRect: {
            xPx: 0,
            yPx: 0,
            widthPx: 1,
            heightPx: 1,
        },
        inputWidthPx: 1,
        inputHeightPx: 1,
        skewApplied: false,
    };
}

function losslessOutput() {
    const region = {
        xPx: 0,
        yPx: 0,
        widthPx: 300,
        heightPx: 300,
    };
    return {
        half: 'full',
        sourceRegion: region,
        cropRect: region,
        contentBox: region,
        inputWidthPx: 300,
        inputHeightPx: 300,
        pdfPlacement: {
            cropRect: {
                x: 0,
                y: 0,
                width: 612,
                height: 792,
            },
            contentScaled: false,
        },
    };
}

function pageMetadata() {
    return {
        layoutClassification: 'single-uncut-page',
        cutterXPx: null,
        rotationDegrees: 0,
        canvasScope: 'document',
        excluded: false,
        blankOutputsSkipped: 0,
        outputCount: 1,
    };
}

// Exercise the real coordinator with file-backed native inputs/outputs. The
// adapters stand in for binaries; assertions below inspect public summaries,
// native wire manifests, published evidence and the live scratch filesystem.
async function conversionRegressionFixture(
    documentPageCount: number,
    log: TScanCleanupLog = () => undefined,
    convert = runScanCleanupConversion,
    pathOverrides: Partial<IScanCleanupWorkerPaths> = {},
) {
    const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-core-regression-'));
    roots.push(root);
    const scratch = join(root, 'scratch');
    await mkdir(scratch);
    const sourcePdfPath = join(root, 'source.pdf');
    const outputPdfPath = join(root, 'output.pdf');
    await writeFile(sourcePdfPath, '%PDF-source');
    const pageSizes = Array.from({length: documentPageCount}, (_, index) => pageGeometry(index + 1));
    const render: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _page, _source, outputPath) => {
        await writeFile(outputPath, outputPath.endsWith('.ppm') ? PPM : PNG);
    };
    const dependencies: IRunScanCleanupPipelineDependencies = {
        getPageCount: async () => documentPageCount,
        getPageSizeStore: async () => createArrayBackedPdfPageSizeStore(pageSizes),
        detectSourceDpi: async () => ({
            detected: true,
            documentDpi: 300,
            compactLayeredPageCount: 0,
            compactLayeredPageCountComplete: true,
            getPageRaster: () => ({
                dpi: 300,
                width: 300,
                height: 300,
            }),
        }),
        getAvailableScratchBytes: async () => null,
        hashNativeBinary: async () => 'a'.repeat(64),
        renderPage: render,
        renderPagePpm: render,
        runSidecar: async (_binary, manifestPath, _signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                pages: Array<{
                    sourcePageIndex: number;
                    pageMetadataPath: string;
                    options: {excluded: boolean};
                    outputs: Array<{
                        outputPath: string;
                        metadataPath: string;
                    }>;
                }>;
            };
            for (const [index, page] of manifest.pages.entries()) {
                const excluded = page.options.excluded;
                await writeFile(
                    page.pageMetadataPath,
                    JSON.stringify({
                        ...pageMetadata(),
                        sourcePageIndex: page.sourcePageIndex,
                        excluded,
                        outputCount: excluded ? 0 : 1,
                        // A lossless run places the source page from this record.
                        outputs: excluded ? [] : [losslessOutput()],
                    }),
                );
                if (!excluded && page.outputs[0]) {
                    await writeFile(page.outputs[0].outputPath, PNG);
                    await writeFile(page.outputs[0].metadataPath, JSON.stringify(textOutputMetadata()));
                }
                onProgress({
                    stage: 'page-complete',
                    pageNumber: requirePageNumber(index + 1),
                    completedPages: index + 1,
                    totalPages: manifest.pages.length,
                });
            }
        },
        runCommand: async (_binary, args) => {
            const visibility = await rasterTextVisibilityResult(args);
            if (visibility) {
                return visibility;
            }
            if (args[0] !== '--check') {
                const outputIndex = args.indexOf('--output');
                const output = outputIndex >= 0 ? args[outputIndex + 1]! : args.at(-1)!;
                await writeFile(output, '%PDF-adapter-output');
            }
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
            };
        },
    };
    const workerPaths: IScanCleanupWorkerPaths = {
        ...paths(root),
        scratchDir: scratch,
        pdfPageOpsBinary: '/pdf-page-ops.wasm',
        ...pathOverrides,
    };
    const run = (request: Partial<Parameters<typeof runScanCleanupConversion>[0]> = {}) =>
        convert(
            {
                sourcePdfPath,
                outputPdfPath,
                options,
                ...request,
            },
            workerPaths,
            new AbortController().signal,
            () => undefined,
            policy,
            log,
            dependencies,
        );
    return {
        root,
        scratch,
        sourcePdfPath,
        outputPdfPath,
        pageSizes,
        dependencies,
        workerPaths,
        run,
    };
}

function sidecarPage(pageNumber: number) {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthInches: 8.5,
        heightInches: 11,
        rotation: pageNumber === 1 ? 90 : 0,
        mediaXPoints: 0,
        mediaYPoints: 0,
        mediaWidthPoints: 612,
        mediaHeightPoints: 792,
        cropXPoints: 10,
        cropYPoints: 20,
        cropWidthPoints: 590,
        cropHeightPoints: 760,
        renderBox: 'cropbox',
        dominantImageWidthPx: 2_550,
        dominantImageHeightPx: 3_300,
        dominantImageWidthPoints: 612,
        dominantImageHeightPoints: 792,
    };
}

async function writePageSizeSidecar(outputPath: string, pages: readonly unknown[]) {
    const header = {
        format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
        schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
        pageCount: pages.length,
        declaredPageCount: pages.length,
        reachablePageCount: pages.length,
        chunkBytes: PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES,
        dominantImageAnalysis: 'performed',
    };
    const chunk = {
        chunkIndex: 0,
        firstPageNumber: 1,
        pages,
    };
    await writeFile(outputPath, `${JSON.stringify(header)}\n${JSON.stringify(chunk)}\n`);
}

afterEach(async () => {
    await Promise.all(
        roots.splice(0).map((root) =>
            rm(root, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('scan-cleanup-core conversion coverage', () => {
    it('hashes stamp text as SHA-256 across padding boundaries and multi-byte text', () => {
        // 55 and 56 bytes straddle the length field's block, 63 and 64 a full
        // block, 119 two blocks; the last input is 3-byte UTF-8 characters.
        for (const text of [
            '',
            'a'.repeat(55),
            'a'.repeat(56),
            'a'.repeat(63),
            'a'.repeat(64),
            'a'.repeat(119),
            '\u043f\u0440\u043e\u0432\u0435\u0440\u043a\u0430 \u2014 \u4e2d\u6587',
        ]) {
            expect(sha256Utf8Hex(text)).toBe(createHash('sha256').update(text, 'utf8').digest('hex'));
        }
    });

    it('gives the final overlay the run provenance and every merged page as a link target', async () => {
        // A qpdf merge keeps neither batch's Info stamp nor its catalog. The run
        // records one stamp for the whole document and rebuilds navigation in
        // its final overlay, which native writes into the merged output.
        const pipeline = await loadScanCleanupPipelineWithBatchPages(2);
        const fixture = await conversionRegressionFixture(1_025, undefined, pipeline.runScanCleanupConversion, {
            provenanceStampSupport: true,
        });
        const baseRunCommand = fixture.dependencies.runCommand;
        let overlay: {
            pages: Array<{
                sourcePageIndex: number;
                outputPageIndex: number;
            }>;
            provenanceStampHex?: string;
        } | null = null;
        fixture.dependencies.runCommand = async (binary, args, commandOptions) => {
            if (args[0] === 'overlay-text') {
                overlay = JSON.parse(await readFile(args[args.indexOf('--instructions-file') + 1]!, 'utf8'));
            }
            return baseRunCommand(binary, args, commandOptions);
        };
        const summary = await fixture.run({sourcePageNumbers: [1, 2, 1_025]});
        expect(summary.outputPages).toBe(3);
        expect(overlay).not.toBeNull();
        const {pages, provenanceStampHex} = overlay!;
        expect(pages.map((page) => [page.sourcePageIndex + 1, page.outputPageIndex + 1]).sort(([left], [right]) => left! - right!)).toEqual(
            [
                [1, 1],
                [2, 2],
                [1_025, 3],
            ],
        );
        expect(provenanceStampHex).toBeDefined();
        const stamp = decodeScanCleanupProvenanceStampHex(provenanceStampHex!);
        expect(
            stamp.outputMappings
                .filter((mapping) => mapping.outputOrdinal !== null)
                .map((mapping) => [mapping.sourcePage, mapping.outputOrdinal]),
        ).toEqual([
            [1, 1],
            [2, 2],
            [1_025, 3],
        ]);
        expect(stamp.effectiveOptions.perSourcePage.map((record) => record.sourcePage)).toEqual([1, 2, 1_025]);
    });

    it('keeps the run provenance out of the overlay for an assembler without stamp support', async () => {
        const pipeline = await loadScanCleanupPipelineWithBatchPages(2);
        const fixture = await conversionRegressionFixture(1_025, undefined, pipeline.runScanCleanupConversion);
        const baseRunCommand = fixture.dependencies.runCommand;
        const overlays: Array<Record<string, unknown>> = [];
        fixture.dependencies.runCommand = async (binary, args, commandOptions) => {
            if (args[0] === 'overlay-text') {
                overlays.push(JSON.parse(await readFile(args[args.indexOf('--instructions-file') + 1]!, 'utf8')));
            }
            return baseRunCommand(binary, args, commandOptions);
        };
        const summary = await fixture.run({sourcePageNumbers: [1, 1_025]});
        expect(summary.outputPages).toBe(2);
        expect(overlays).toHaveLength(1);
        expect(overlays[0]).not.toHaveProperty('provenanceStampHex');
    });

    it.each([false, true])(
        'publishes real per-output mappings and page records in streaming report sidecars (lossless: %s)',
        async (preserveOriginalQuality) => {
            const fixture = await conversionRegressionFixture(1_025);
            const summary = await fixture.run({
                sourcePageNumbers: [1],
                options: {
                    ...options,
                    preserveOriginalQuality,
                },
            });
            expect(summary.outputPages).toBe(1);
            const report = JSON.parse(await readFile(join(fixture.scratch, 'scan-cleanup-representation-report.json'), 'utf8'));
            const readRecords = async (path: string) =>
                (await readFile(path, 'utf8'))
                    .trim()
                    .split('\n')
                    .map((line) => JSON.parse(line));
            const mappings =
                report.outputMappings.length > 0
                    ? report.outputMappings
                    : (await readRecords(report.outputMappingsSidecarPath)).flatMap(
                          (record) => record.outputMappings ?? (record.sourcePage === undefined ? [] : [record]),
                      );
            const pages =
                report.pages.length > 0
                    ? report.pages
                    : (await readRecords(report.pagesSidecarPath)).flatMap(
                          (record) => record.pages ?? (record.outputPageNumber === undefined ? [] : [record]),
                      );
            expect(mappings).toEqual([
                expect.objectContaining({
                    sourcePage: 1,
                    outputOrdinal: 1,
                    half: 'full',
                }),
            ]);
            expect(pages).toEqual([
                expect.objectContaining({
                    sourcePageNumber: 1,
                    outputPageNumber: 1,
                    outputOrdinal: 1,
                }),
            ]);
        },
    );

    it.each(['first', 'last'] as const)('publishes a globally nonempty run when the %s child has no output', async (emptyChild) => {
        const pipeline = await loadScanCleanupPipelineWithBatchPages(2);
        const fixture = await conversionRegressionFixture(1_025, undefined, pipeline.runScanCleanupConversion);
        const excludedPages = emptyChild === 'first' ? [1, 2] : [1_025];
        const summary = await fixture.run({
            sourcePageNumbers: [1, 2, 1_025],
            options: {
                ...options,
                pageOverrides: Object.fromEntries(
                    excludedPages.map((page) => [
                        String(page),
                        {
                            rotationDegrees: 0,
                            layoutOverride: 'auto',
                            excluded: true,
                            manualSplit: null,
                        },
                    ]),
                ),
            },
        });
        expect(summary).toMatchObject({
            inputPages: 3,
            outputPages: 3 - excludedPages.length,
            excludedPages: excludedPages.length,
        });
        expect(await readFile(fixture.outputPdfPath, 'utf8')).toContain('%PDF');
    });

    it('releases source and cleaned raster files after each completed streaming batch', async () => {
        const filesAfterBatch: string[][] = [];
        const pipeline = await loadScanCleanupPipelineWithBatchPages(2);
        const fixture = await conversionRegressionFixture(1_025, undefined, pipeline.runScanCleanupConversion);
        const finishedPages = new Set<number>();
        // Each batch stages its rasters in its own directory under scratch.
        const retainedRasters = async (root: string) =>
            (await readdir(root, {recursive: true})).filter((path) => {
                const sourcePage = /(?:^|[\\/])(?:source|clean)-(\d+)[^\\/]*\.(?:png|ppm|pgm|pbm)$/u.exec(path);
                return sourcePage !== null && finishedPages.has(Number(sourcePage[1]));
            });
        const native = fixture.dependencies.runSidecar;
        fixture.dependencies.runSidecar = async (...args) => {
            // At the next native invocation, earlier child PDFs have been
            // assembled. Ignore this invocation's active raster inputs.
            filesAfterBatch.push(await retainedRasters(fixture.scratch));
            const manifest = JSON.parse(await readFile(args[1], 'utf8')) as {pages: Array<{sourcePageIndex: number}>};
            await native(...args);
            for (const page of manifest.pages) {
                finishedPages.add(page.sourcePageIndex + 1);
            }
        };
        const summary = await fixture.run({sourcePageNumbers: [1, 2, 1_025]});
        expect(summary.outputPages).toBe(3);
        // Caller-owned scratch keeps the last child's physical occupancy
        // observable after the coordinator settles.
        filesAfterBatch.push(await retainedRasters(fixture.scratch));
        expect(filesAfterBatch.flat()).toEqual([]);
        expect(await readFile(fixture.outputPdfPath, 'utf8')).toContain('%PDF');
    });

    it('returns native page warnings on both sides of the 1,024-page threshold', async () => {
        for (const documentPageCount of [1_024, 1_025]) {
            const fixture = await conversionRegressionFixture(documentPageCount);
            const native = fixture.dependencies.runSidecar;
            fixture.dependencies.runSidecar = async (...args) => {
                await native(...args);
                const manifest = JSON.parse(await readFile(args[1], 'utf8'));
                const output = manifest.pages[0].outputs[0];
                await writeFile(
                    output.metadataPath,
                    JSON.stringify({
                        ...textOutputMetadata(),
                        warnings: ['source warning retained for the caller'],
                    }),
                );
            };
            const summary = await fixture.run({sourcePageNumbers: [1]});
            expect(summary.outputPages).toBe(1);
            expect(summary.warnings).toContain('Page 1: source warning retained for the caller');
        }
    });

    it('assembles a native mixed page with a valid one-channel P5 soft-alpha layer', async () => {
        const fixture = await conversionRegressionFixture(1);
        const native = fixture.dependencies.runSidecar;
        fixture.dependencies.runSidecar = async (...args) => {
            await native(...args);
            const manifest = JSON.parse(await readFile(args[1], 'utf8'));
            const output = manifest.pages[0].outputs[0];
            await writeFile(output.backgroundOutputPath, PPM);
            await writeFile(output.foregroundAlphaOutputPath, Buffer.from('P5\n1 1\n255\n\x80', 'binary'));
            await writeFile(
                output.metadataPath,
                JSON.stringify({
                    ...textOutputMetadata(),
                    outputMode: 'mixed',
                    layeredWritten: true,
                    layeredForegroundKind: 'soft-alpha',
                    layeredBackgroundDpi: 300,
                    layeredForegroundDpi: 300,
                }),
            );
        };
        const summary = await fixture.run({
            options: {
                ...options,
                outputMode: 'mixed',
            },
        });
        expect(summary.outputPages).toBe(1);
        const report = JSON.parse(await readFile(join(fixture.scratch, 'scan-cleanup-representation-report.json'), 'utf8'));
        expect(report.pages[0].representation).toBe('mixed');
        expect(await readFile(join(fixture.scratch, 'combine-manifest.tsv'), 'utf8')).toContain('soft-layered-jpeg\t');
        expect(await readFile(fixture.outputPdfPath, 'utf8')).toContain('%PDF');
    });

    it.each([1, SCAN_CLEANUP_STREAMING_BATCH_PAGES])(
        'hydrates locked Auto decisions from a supplied detection store for %i source pages',
        async (documentPageCount) => {
            const fixture = await conversionRegressionFixture(documentPageCount);
            const summary = await fixture.run({
                sourcePageNumbers: [1],
                detectionResultStore: createBoundedDetectionResultStore(documentPageCount),
                options: {
                    ...options,
                    outputMode: 'auto',
                },
            });
            expect(summary).toMatchObject({
                inputPages: 1,
                outputPages: 1,
            });
            expect(await readFile(fixture.outputPdfPath, 'utf8')).toContain('%PDF');
        },
    );

    it('hydrates accepted MediaBox geometry from a supplied small detection store', async () => {
        const fixture = await conversionRegressionFixture(1);
        const store = createBoundedDetectionResultStore(1);
        const result = detectionResultForPage(1);
        result.sourcePageMetadata = {
            ...result.sourcePageMetadata!,
            widthPoints: 144,
            heightPoints: 72,
            renderBox: 'mediabox',
        };
        store.getPage = async () => result;
        store.readRange = async () => [result];
        await fixture.run({detectionResultStore: store});
        const manifest = JSON.parse(await readFile(join(fixture.scratch, 'cleanup-manifest-0.json'), 'utf8'));
        expect(manifest.pages[0].pdfPage).toMatchObject({
            widthPoints: 144,
            heightPoints: 72,
        });
    });

    it('validates the fallback used when source DPI metadata is absent', () => {
        expect(resolveSourceDpi(undefined, 72.4)).toBe(72);
        expect(resolveSourceDpi(null, Number.NaN)).toBe(300);
        expect(resolveSourceDpi(undefined, 0)).toBe(300);
        expect(resolveSourceDpi(undefined, -150)).toBe(300);
    });

    it('reads empty, sparse, and long contiguous detection windows with bounded calls', async () => {
        const records = new Map<number, IScanCleanupDetectionResult>();
        for (let pageNumber = 1; pageNumber <= 1_025; pageNumber += 1) {
            records.set(pageNumber, {pageNumber} as IScanCleanupDetectionResult);
        }
        const getPage = vi.fn(async (pageNumber: number) => (pageNumber === 2_000 ? undefined : records.get(pageNumber)));
        const readRange = vi.fn(async (firstPageNumber: number, lastPageNumberExclusive: number) => {
            const result: IScanCleanupDetectionResult[] = [];
            for (let pageNumber = firstPageNumber; pageNumber < lastPageNumberExclusive; pageNumber += 1) {
                const record = records.get(pageNumber);
                if (record !== undefined) {
                    result.push(record);
                }
            }
            return result;
        });
        const store: IScanCleanupDetectionResultStore = {
            append: async () => undefined,
            close: async () => undefined,
            forEachChunk: async () => undefined,
            getPage,
            pageCount: 2_000,
            readRange,
            replace: async () => undefined,
            resultCount: records.size,
        };
        const signal = new AbortController().signal;

        await expect(readDetectionResultsForPageNumbers(store, [], signal)).resolves.toEqual([]);
        await expect(readDetectionResultsForPageNumbers(store, [1, 2_000], signal)).resolves.toEqual([{pageNumber: 1}]);
        expect(getPage).toHaveBeenCalledWith(1);
        expect(getPage).toHaveBeenCalledWith(2_000);

        const contiguous = await readDetectionResultsForPageNumbers(
            store,
            Array.from({length: 1_025}, (_, index) => index + 1),
            signal,
        );
        expect(contiguous).toHaveLength(1_025);
        expect(readRange).toHaveBeenNthCalledWith(1, 1, 1_025);
        expect(readRange).toHaveBeenNthCalledWith(2, 1_025, 1_026);

        const controller = new AbortController();
        controller.abort(new Error('detection window canceled'));
        await expect(readDetectionResultsForPageNumbers(store, [1], controller.signal)).rejects.toThrow('detection window canceled');
    });

    it('rejects invalid result-store writes and bounded reads without losing cleanup', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-result-store-errors-test-'));
        roots.push(root);
        await expect(
            createFileBackedScanCleanupResultStore({
                pageCount: -1,
                pageNumberOf: (record: {pageNumber: number}) => record.pageNumber,
                rootDir: root,
            }),
        ).rejects.toThrow('non-negative safe integer');
        const invalidPageNumberReaderOptions = {
            pageCount: 2,
            pageNumberOf: (record: {pageNumber: number}) => record.pageNumber,
            rootDir: root,
        };
        Reflect.set(invalidPageNumberReaderOptions, 'pageNumberOf', undefined);
        await expect(createFileBackedScanCleanupResultStore(invalidPageNumberReaderOptions)).rejects.toThrow('page-number reader');

        const store = await createFileBackedScanCleanupResultStore({
            maxReadPages: 1,
            pageCount: 2,
            pageNumberOf: (record: {pageNumber: number}) => record.pageNumber,
            rootDir: root,
        });
        await expect(store.append({pageNumber: 0})).rejects.toThrow('has no page 0');
        await expect(store.append({pageNumber: 1})).resolves.toBeUndefined();
        await expect(store.append({pageNumber: 1})).rejects.toThrow('already contains page 1');
        await expect(store.replace(2, {pageNumber: 1})).rejects.toThrow('received page 1 for page 2');
        await expect(store.replace(2, {pageNumber: 2})).rejects.toThrow('replace missing page 2');
        await expect(store.getPage(3)).rejects.toThrow('has no page 3');
        await expect(store.readRange(0, 1)).rejects.toThrow('read range is invalid');
        await expect(store.readRange(1, 3)).rejects.toThrow('bounded window');
        await store.close();
        await expect(store.append({pageNumber: 2})).rejects.toThrow('result store is closed');
    });

    it.each([
        ['invalid JSON', '{not-json}\n', 'contains invalid JSON'],
        ['unterminated JSON', '{"pageNumber":1}', 'unterminated or oversized record'],
    ])('reports a %s file-backed record', async (_label, contents, message) => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-result-store-record-test-'));
        roots.push(root);
        const store = await createFileBackedScanCleanupResultStore({
            pageCount: 1,
            pageNumberOf: (record: {pageNumber: number}) => record.pageNumber,
            rootDir: root,
        });
        await store.append({pageNumber: 1});
        const [directory] = await readdir(root);
        await writeFile(join(root, directory!, 'records.jsonl'), contents);
        await expect(store.getPage(1)).rejects.toThrow(message);
        await store.close();
    });

    it.each([
        ['missing', undefined],
        ['truncated', '{"batchIndex":0'],
    ])('fails closed for a %s batch-summary sidecar', async (_label, contents) => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-summary-sidecar-error-test-'));
        roots.push(root);
        const sidecarPath = join(root, 'batch-summaries.jsonl');
        if (contents !== undefined) {
            await writeFile(sidecarPath, contents);
        }
        await expect(validateScanCleanupBatchSummarySidecar(sidecarPath, 1, new AbortController().signal)).rejects.toMatchObject({
            code: 'SCAN_CLEANUP_STREAMING_EVIDENCE_INVALID',
            name: 'ScanCleanupStreamingEvidenceError',
            sidecarPath,
        } satisfies Partial<ScanCleanupStreamingEvidenceError>);
    });

    it.each([
        [
            'duplicate batch index',
            [
                {
                    batchIndex: 0,
                    firstPageNumber: 1,
                    inputPages: SCAN_CLEANUP_STREAMING_BATCH_PAGES,
                    outputPages: SCAN_CLEANUP_STREAMING_BATCH_PAGES,
                },
                {
                    batchIndex: 0,
                    firstPageNumber: 5,
                    inputPages: 1,
                    outputPages: 1,
                },
            ],
            'out-of-order batch index',
        ],
        [
            'page-scope discontinuity',
            [
                {
                    batchIndex: 0,
                    firstPageNumber: 1,
                    inputPages: SCAN_CLEANUP_STREAMING_BATCH_PAGES,
                    outputPages: SCAN_CLEANUP_STREAMING_BATCH_PAGES,
                },
                {
                    batchIndex: 1,
                    firstPageNumber: 1024,
                    inputPages: 1,
                    outputPages: 1,
                },
            ],
            'requested page scope',
        ],
    ] as const)('rejects a %s batch-summary sequence', async (_label, records, message) => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-summary-order-test-'));
        roots.push(root);
        const sidecarPath = join(root, 'batch-summaries.jsonl');
        const expectedPageScope = Array.from({length: SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1}, (_, index) => index + 1);
        await writeFile(
            sidecarPath,
            records
                .map((record) =>
                    JSON.stringify({
                        ...record,
                        summary: {
                            inputPages: record.inputPages,
                            outputPages: record.outputPages,
                        },
                    }),
                )
                .join('\n') + '\n',
        );

        await expect(
            validateScanCleanupBatchSummarySidecar(sidecarPath, 2, new AbortController().signal, expectedPageScope),
        ).rejects.toThrow(message);
    });

    it.each([
        ['missing', undefined],
        ['truncated', '{"path":"/tmp/batch-0.pdf"'],
    ])('fails closed for a %s batch-output merge sidecar', async (_label, contents) => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-merge-sidecar-error-test-'));
        roots.push(root);
        const sidecarPath = join(root, 'batch-outputs.jsonl');
        if (contents !== undefined) {
            await writeFile(sidecarPath, contents);
        }
        const runCommand: IRunScanCleanupPipelineDependencies['runCommand'] = vi.fn(async () => ({
            exitCode: 0,
            stdout: '',
            stderr: '',
        }));
        await expect(
            mergeScanCleanupPdfPathSidecar({
                inputPath: sidecarPath,
                inputCount: 1,
                scratch: root,
                stagedPdfPath: join(root, 'staged.pdf'),
                qpdfBinary: '/qpdf',
                signal: new AbortController().signal,
                log: vi.fn<TScanCleanupLog>(),
                runCommand,
            }),
        ).rejects.toMatchObject({
            code: 'SCAN_CLEANUP_STREAMING_EVIDENCE_INVALID',
            name: 'ScanCleanupStreamingEvidenceError',
            sidecarPath,
        } satisfies Partial<ScanCleanupStreamingEvidenceError>);
    });

    it.each([
        ['missing report', undefined, '{"batchIndex":0}\n'],
        ['truncated report', '{"schemaVersion":1', '{"batchIndex":0}\n'],
        ['missing sidecar', '{"schemaVersion":1,"outputMappingsSidecarPath":"SIDEcar","pagesSidecarPath":"SIDEcar"}', undefined],
        ['truncated sidecar', '{"schemaVersion":1,"outputMappingsSidecarPath":"SIDEcar","pagesSidecarPath":"SIDEcar"}', '{"batchIndex":0'],
    ])('retains a diagnostic for a %s streaming report or sidecar', async (_label, reportContents, sidecarContents) => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-streaming-report-error-test-'));
        roots.push(root);
        const reportPath = join(root, 'representation-report.json');
        const sidecarPath = join(root, 'batch-summaries.jsonl');
        if (reportContents !== undefined) {
            await writeFile(reportPath, reportContents.replaceAll('SIDEcar', sidecarPath));
        }
        if (sidecarContents !== undefined) {
            await writeFile(sidecarPath, sidecarContents);
        }
        await expect(validateScanCleanupStreamingReport(reportPath, sidecarPath, 1, new AbortController().signal)).rejects.toMatchObject({
            code: 'SCAN_CLEANUP_STREAMING_EVIDENCE_INVALID',
            name: 'ScanCleanupStreamingEvidenceError',
        } satisfies Partial<ScanCleanupStreamingEvidenceError>);
    });

    it('rejects a direct oversized ink conversion before opening unbounded state', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-ink-capacity-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        const runScratchPath = join(root, 'run-scratch');
        await writeFile(sourcePdfPath, '%PDF-oversized-ink-source');
        await mkdir(runScratchPath);
        const runCommand: IRunScanCleanupPipelineDependencies['runCommand'] = vi.fn(async () => ({
            exitCode: 0,
            stdout: '',
            stderr: '',
        }));
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(async () => 20_001),
            getPageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore([])),
            detectSourceDpi: vi.fn(),
            renderPage: vi.fn(),
            renderPagePpm: vi.fn(),
            runSidecar: vi.fn(),
            runCommand,
            getAvailableScratchBytes: vi.fn(async () => null),
        };
        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath,
                    outputPdfPath,
                    options: {
                        ...options,
                        matchPageSize: true,
                        pageAlignment: 'ink',
                    },
                },
                {
                    ...paths(root),
                    scratchDir: runScratchPath,
                },
                new AbortController().signal,
                vi.fn(),
                policy,
                vi.fn<TScanCleanupLog>(),
                dependencies,
            ),
        ).rejects.toThrow(`${SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES.toLocaleString('en-US')}-page`);
        expect(dependencies.getPageSizeStore).not.toHaveBeenCalled();
        expect(runCommand).not.toHaveBeenCalled();
        expect(await readdir(root)).not.toContain('output.pdf');
        // An explicitly supplied run directory belongs to the main-process
        // caller; the worker conversion must leave it for that owner to reap.
        await expect(access(runScratchPath)).resolves.toBeUndefined();
        await rm(runScratchPath, {
            recursive: true,
            force: true,
        });
    });

    it('streams native page geometry from the page-ops sidecar', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-page-size-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-source');
        const log = vi.fn<TScanCleanupLog>();
        const runCommand = vi.fn(async (_command: string, args: string[]) => {
            await writePageSizeSidecar(args[args.indexOf('--output') + 1]!, [sidecarPage(1), sidecarPage(2)]);
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
            };
        });
        const chunks: IPdfPageSizeChunk[] = [];
        for await (const chunk of readPdfPageSizeChunks(sourcePdfPath, {
            pdfPageOpsBinary: '/pdf-page-ops',
            qpdfBinary: '/qpdf',
            tempDir: root,
            log,
            runCommand,
        })) {
            chunks.push(chunk);
        }
        expect(chunks).toHaveLength(1);
        expect(chunks[0]?.pages[0]).toMatchObject({
            widthPoints: 612,
            heightPoints: 792,
            rotation: 90,
            dominantImageWidthPx: 2_550,
            renderBox: 'cropbox',
        });
        expect(chunks[0]?.dominantImageAnalysis).toBe('performed');
        expect(log).not.toHaveBeenCalledWith('warn', expect.any(String));
    });

    it('converts selected pages through the xlarge geometry sidecar coordinator', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-xlarge-conversion-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        await writeFile(sourcePdfPath, '%PDF-xlarge-source');
        const documentPageCount = SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1;
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: documentPageCount,
            getPage: vi.fn(async (pageNumber) => pageGeometry(pageNumber)),
            readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
                Array.from({length: lastPageNumberExclusive - firstPageNumber}, (_, index) => pageGeometry(firstPageNumber + index)),
            ),
            forEachChunk: vi.fn(async (onChunk) => {
                const chunkSize = 1_024;
                let chunkIndex = 0;
                for (let firstPageNumber = 1; firstPageNumber <= documentPageCount; firstPageNumber += chunkSize) {
                    const pages = Array.from({length: Math.min(chunkSize, documentPageCount - firstPageNumber + 1)}, (_, index) =>
                        pageGeometry(firstPageNumber + index),
                    );
                    await onChunk({
                        pageCount: documentPageCount,
                        chunkIndex,
                        firstPageNumber,
                        offset: 0,
                        byteLength: 0,
                        pages,
                    });
                    chunkIndex += 1;
                }
            }),
            close: vi.fn(async () => undefined),
        };
        const renderPagePpm = vi.fn(
            async (
                _paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
                _log: TScanCleanupLog,
                _pageNumber: number,
                _source: string,
                outputPath: string,
            ) => {
                await writeFile(outputPath, PPM);
            },
        );
        const progress: TScanCleanupProgress[] = [];
        const log = vi.fn<TScanCleanupLog>();
        const placementAnchorsByBatch: unknown[] = [];
        const runSidecar = vi.fn(async (_binaryPath, manifestPath, _signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                pages: Array<{
                    pageMetadataPath: string;
                    options?: {placementAnchors?: unknown};
                    outputs: Array<{
                        metadataPath: string;
                        outputPath: string;
                    }>;
                }>;
            };
            placementAnchorsByBatch.push(manifest.pages.map((page) => page.options?.placementAnchors));
            for (const [index, page] of manifest.pages.entries()) {
                const output = page.outputs[0]!;
                await writeFile(output.outputPath, 'composite');
                await writeFile(output.metadataPath, JSON.stringify(outputMetadata()));
                await writeFile(page.pageMetadataPath, JSON.stringify(pageMetadata()));
                onProgress({
                    stage: 'page-complete',
                    completedPages: index + 1,
                    totalPages: manifest.pages.length,
                    pageNumber: index + 1,
                });
            }
        });
        const runCommand = vi.fn(async (_command: string, args: string[]) => {
            const visibility = await rasterTextVisibilityResult(args);
            if (visibility) {
                return visibility;
            }
            if (args[0] === '--check') {
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            }
            const outputIndex = args.indexOf('--output');
            if (outputIndex >= 0) {
                await writeFile(args[outputIndex + 1]!, '%PDF-1.7\n%%EOF\n');
            }
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
            };
        });
        const sourceDpi = {
            detected: true,
            documentDpi: 300,
            getPageRaster: (pageNumber: number) => ({
                dpi: pageNumber === 1 ? 300 : 150,
                width: 300,
                height: 300,
            }),
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(async () => documentPageCount),
            getPageSizeStore: vi.fn(async () => pageSizeStore),
            detectSourceDpi: vi.fn(async () => sourceDpi),
            renderPage: vi.fn(),
            renderPagePpm,
            runSidecar,
            runCommand,
            getAvailableScratchBytes: vi.fn(async () => null),
            hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
        };

        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath,
                outputPdfPath,
                options: {
                    ...options,
                    matchPageSize: true,
                    pageAlignment: 'ink',
                },
                sourcePageNumbers: [1, 2],
                layoutByPage: {
                    '1': 'single-uncut-page',
                    '2': 'single-uncut-page',
                },
                pagePlanEvidenceByPage: {
                    '1': {
                        pageNumber: requirePageNumber(1),
                        rotationDegrees: 0,
                        layoutClassification: 'single-uncut-page',
                        outputs: {
                            full: {
                                contentBox: {
                                    xNormalized: 0.1,
                                    yNormalized: 0.1,
                                    widthNormalized: 0.8,
                                    heightNormalized: 0.7,
                                    rotationDegrees: 0,
                                },
                            },
                        },
                    },
                    '2': {
                        pageNumber: requirePageNumber(2),
                        rotationDegrees: 0,
                        layoutClassification: 'single-uncut-page',
                        outputs: {
                            full: {
                                contentBox: {
                                    xNormalized: 0.1,
                                    yNormalized: 0.3,
                                    widthNormalized: 0.8,
                                    heightNormalized: 0.7,
                                    rotationDegrees: 0,
                                },
                            },
                        },
                    },
                },
                sourcePageMetadataByPage: {
                    '1': {
                        pageNumber: requirePageNumber(1),
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 72,
                        heightPoints: 72,
                        rotation: 0,
                        sourceDpi: 300,
                    },
                    '2': {
                        pageNumber: requirePageNumber(2),
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 72,
                        heightPoints: 72,
                        rotation: 0,
                        sourceDpi: 300,
                    },
                },
                placementAnchorSummary: {
                    schemaVersion: 1,
                    sampleCount: 2,
                    referenceHeightPoints: 72,
                    toleranceNormalized: 0,
                    topEdgeNormalized: 0.1,
                    identity: {
                        documentRevision: 'revision-1',
                        detectionSignature: 'detection-1',
                        calibrationSignature: 'calibration-1',
                    },
                    clusters: [
                        {
                            startNormalized: 0.1,
                            endNormalized: 0.1,
                            valueNormalized: 0.1,
                            size: 1,
                        },
                        {
                            startNormalized: 0.3,
                            endNormalized: 0.3,
                            valueNormalized: 0.3,
                            size: 1,
                        },
                    ],
                },
            },
            {
                ...paths(root),
                pdfPageOpsBinary: '/pdf-page-ops.wasm',
            },
            new AbortController().signal,
            progress.push.bind(progress),
            policy,
            log,
            dependencies,
        );

        expect(summary).toMatchObject({
            inputPages: 2,
            outputPages: 2,
        });
        expect(await readFile(outputPdfPath, 'utf8')).toContain('%PDF-1.7');
        expect(pageSizeStore.forEachChunk).toHaveBeenCalledOnce();
        expect(pageSizeStore.close).toHaveBeenCalledOnce();
        expect(runSidecar).toHaveBeenCalledOnce();
        expect(placementAnchorsByBatch).toEqual([[{full: {yNormalized: 0}}, {full: {yNormalized: 0.19999999999999998}}]]);
        expect(renderPagePpm).toHaveBeenCalledTimes(4);
        const renderingReports = progress.filter((report) => report.stage === 'rendering');
        expect(renderingReports.length).toBeGreaterThan(0);
        expect(renderingReports.every((report) => report.completedUnits <= report.totalUnits)).toBe(true);
        // Pages finish in either order; the renderer reads completedPageNumbers as a set.
        expect(renderingReports.at(-1)).toMatchObject({
            completedUnits: 2,
            totalUnits: 2,
            completedPageNumbers: expect.arrayContaining([1, 2]),
        });
        expect(progress.at(-1)).toMatchObject({
            stage: 'handoff',
            completedUnits: 2,
            totalUnits: 2,
            completedPageNumbers: expect.arrayContaining([1, 2]),
        });
    });

    // Each independent conversion keeps the full batch boundary and the existing
    // timeout. Combining successful, canceled and corrupt runs makes fixture I/O
    // consume the budget for unrelated outcomes on Windows.
    it.each(['complete', 'insufficient scratch', 'canceled probe', 'incomplete probe', 'truncated sidecar'] as const)(
        'accumulates a bounded compact-source budget across every full Auto batch (%s)',
        {timeout: 30_000},
        async (scenario) => {
            const batchPages = 8;
            const pipeline = await loadScanCleanupPipelineWithBatchPages(batchPages);
            const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-xlarge-auto-budget-test-'));
            roots.push(root);
            const sourcePdfPath = join(root, 'source.pdf');
            const outputPdfPath = join(root, 'output.pdf');
            const evidenceDir = join(root, 'evidence');
            const documentPageCount = batchPages + 1;
            const progress: TScanCleanupProgress[] = [];
            await writeFile(sourcePdfPath, '%PDF-xlarge-auto-source');
            // Reuse identical immutable fixture bytes through hard links. Thousands
            // of repeated writes otherwise dominate this bounded-batch proof on NTFS.
            const fixturePaths = [0].map((index) => ({
                png: join(root, `fixture-${index}.png`),
                ppm: join(root, `fixture-${index}.ppm`),
                composite: join(root, `fixture-${index}-composite`),
                outputMetadata: join(root, `fixture-${index}-output.json`),
                pageMetadata: join(root, `fixture-${index}-page.json`),
            }));
            await Promise.all(
                fixturePaths.flatMap((fixture) => [
                    writeFile(fixture.png, PNG),
                    writeFile(fixture.ppm, PPM),
                    writeFile(fixture.composite, 'composite'),
                    writeFile(fixture.outputMetadata, JSON.stringify(compactOutputMetadata())),
                    writeFile(fixture.pageMetadata, JSON.stringify(pageMetadata())),
                ]),
            );

            const pageSizeStore: IPdfPageSizeStore = {
                pageCount: documentPageCount,
                getPage: vi.fn(async (pageNumber) => pageGeometry(pageNumber)),
                readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
                    Array.from({length: lastPageNumberExclusive - firstPageNumber}, (_, index) => pageGeometry(firstPageNumber + index)),
                ),
                forEachChunk: vi.fn(async (onChunk) => {
                    for (
                        let firstPageNumber = 1, chunkIndex = 0;
                        firstPageNumber <= documentPageCount;
                        firstPageNumber += batchPages, chunkIndex += 1
                    ) {
                        const pages = Array.from({length: Math.min(batchPages, documentPageCount - firstPageNumber + 1)}, (_, index) =>
                            pageGeometry(firstPageNumber + index),
                        );
                        await onChunk({
                            pageCount: documentPageCount,
                            chunkIndex,
                            firstPageNumber,
                            offset: 0,
                            byteLength: 0,
                            pages,
                        });
                    }
                }),
                close: vi.fn(async () => undefined),
            };
            // The file-backed store has dedicated coverage above. Keep this
            // conversion proof focused on the bounded xlarge read windows so the
            // full release pool does not spend its timeout budget on thousands of
            // fixture file writes.
            const detectionResultStore = createBoundedDetectionResultStore(documentPageCount);
            const sourceRasterCalls = vi.fn((pageNumber: number) => ({
                dpi: 300,
                width: 2_550,
                height: 3_300,
                hasBilevelLayer: true,
                backgroundDpi: 120,
                pageNumber,
            }));
            const sourceDpi: IScanCleanupPageRasterSource | ISourceDpiDetectionResult = {
                detected: true,
                documentDpi: 300,
                getPageRaster: sourceRasterCalls,
            };
            let didTruncateBatchSummarySidecar = false;
            let sidecarCalls = 0;
            const hashNativeBinary = vi.fn(async () => 'a'.repeat(64));
            const runSidecar = vi.fn(async (_binaryPath, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                    pages: Array<{
                        pageMetadataPath: string;
                        outputs: Array<{
                            metadataPath: string;
                            outputPath: string;
                        }>;
                    }>;
                };
                await Promise.all(
                    manifest.pages.map(async (page, index) => {
                        const fixture = fixturePaths[index % fixturePaths.length]!;
                        const output = page.outputs[0]!;
                        await Promise.all([
                            link(fixture.composite, output.outputPath),
                            link(fixture.outputMetadata, output.metadataPath),
                            link(fixture.pageMetadata, page.pageMetadataPath),
                        ]);
                    }),
                );
                for (const [index] of manifest.pages.entries()) {
                    onProgress({
                        stage: 'page-complete',
                        completedPages: index + 1,
                        totalPages: manifest.pages.length,
                        pageNumber: index + 1,
                    });
                }
                if (scenario === 'truncated sidecar' && ++sidecarCalls === 2) {
                    const sidecarPath = findScratchFile(root, 'scan-cleanup-batch-summaries.jsonl');
                    if (sidecarPath === null) {
                        throw new Error('test could not locate the coordinator batch-summary sidecar');
                    }
                    writeFileSync(sidecarPath, '{"batchIndex":0');
                    didTruncateBatchSummarySidecar = true;
                }
            });
            const runCommand = vi.fn(async (command: string, args: string[]) => {
                const visibility = await rasterTextVisibilityResult(args);
                if (visibility) {
                    return visibility;
                }
                if (args[0] === '--check') {
                    return {
                        exitCode: 0,
                        stdout: '',
                        stderr: '',
                    };
                }
                const outputIndex = args.indexOf('--output');
                const outputPath = outputIndex >= 0 ? args[outputIndex + 1] : args.at(-1);
                if (outputPath !== undefined) {
                    await writeFile(outputPath, '%PDF-1.7\n%%EOF\n');
                }
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            });
            const log = vi.fn<TScanCleanupLog>();
            const dependencies: IRunScanCleanupPipelineDependencies = {
                evidenceDirectory: evidenceDir,
                getPageCount: vi.fn(async () => documentPageCount),
                getPageSizeStore: vi.fn(async () => pageSizeStore),
                detectSourceDpi: vi.fn(async () => sourceDpi),
                renderPage: vi.fn(
                    async (
                        _paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
                        _log: TScanCleanupLog,
                        _pageNumber: number,
                        _source: string,
                        outputPath: string,
                    ) => {
                        await link(fixturePaths[_pageNumber % fixturePaths.length]!.png, outputPath);
                    },
                ),
                renderPagePpm: vi.fn(
                    async (
                        _paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
                        _log: TScanCleanupLog,
                        _pageNumber: number,
                        _source: string,
                        outputPath: string,
                    ) => {
                        await link(fixturePaths[_pageNumber % fixturePaths.length]!.ppm, outputPath);
                    },
                ),
                runSidecar,
                runCommand,
                getAvailableScratchBytes: vi.fn(async () => null),
                hashNativeBinary,
            };
            const signal = new AbortController();
            if (scenario === 'insufficient scratch') {
                dependencies.getAvailableScratchBytes = vi.fn(async () => 512 * 1024 * 1024);
            } else if (scenario === 'canceled probe') {
                dependencies.detectSourceDpi = vi.fn(async () => {
                    signal.abort(new Error('conversion canceled during the raster probe'));
                    throw signal.signal.reason;
                });
            } else if (scenario === 'incomplete probe') {
                const rasterByPage = new Map([
                    [
                        1,
                        {
                            dpi: 300,
                            width: 2_550,
                            height: 3_300,
                            hasBilevelLayer: true,
                            backgroundDpi: 120,
                        },
                    ],
                ]);
                dependencies.detectSourceDpi = vi.fn(async (...args) => {
                    const pageNumbers = args[3];
                    if (pageNumbers?.some((pageNumber: number) => pageNumber > 1)) {
                        throw new Error('test source raster probe was incomplete');
                    }
                    return {
                        detected: true,
                        documentDpi: 300,
                        getPageRaster: (pageNumber: number) => rasterByPage.get(pageNumber),
                    };
                });
            }
            try {
                const conversion = pipeline.runScanCleanupConversion(
                    {
                        sourcePdfPath,
                        outputPdfPath,
                        options: {
                            ...options,
                            outputMode: 'auto',
                        },
                        detectionResultStore,
                    },
                    {
                        ...paths(root),
                        pdfPageOpsBinary: '/pdf-page-ops.wasm',
                    },
                    signal.signal,
                    (value) => progress.push(value),
                    policy,
                    log,
                    dependencies,
                );
                if (scenario === 'insufficient scratch') {
                    await expect(conversion).rejects.toMatchObject({
                        code: 'insufficient-scratch',
                        availableBytes: 512 * 1024 * 1024,
                        requiredBytes: expect.any(Number),
                    });
                    expect(existsSync(outputPdfPath)).toBe(false);
                    expect(runSidecar).not.toHaveBeenCalled();
                    return;
                }
                if (scenario === 'canceled probe') {
                    // Every cached page rejects, including pages the caller has not
                    // awaited; the console-error guard still catches unhandled failures.
                    await expect(conversion).rejects.toThrow('conversion canceled during the raster probe');
                    return;
                }
                if (scenario === 'incomplete probe') {
                    await expect(conversion).rejects.toThrow('test source raster probe was incomplete');
                    expect(existsSync(outputPdfPath)).toBe(false);
                    return;
                }
                if (scenario === 'truncated sidecar') {
                    await expect(conversion).rejects.toMatchObject({
                        code: 'SCAN_CLEANUP_STREAMING_EVIDENCE_INVALID',
                        name: 'ScanCleanupStreamingEvidenceError',
                    });
                    expect(didTruncateBatchSummarySidecar).toBe(true);
                    expect(await readFile(join(evidenceDir, 'scan-cleanup-batch-summaries.jsonl'), 'utf8')).toContain('{"batchIndex":0');
                    expect(sourceRasterCalls).toHaveBeenCalledTimes(documentPageCount);
                    return;
                }
                const summary = await conversion;
                expect(summary).toMatchObject({
                    inputPages: documentPageCount,
                    outputPages: documentPageCount,
                });
                expect(progress.every((value, index) => index === 0 || value.percent >= progress[index - 1]!.percent)).toBe(true);
                const renderingProgress = progress.filter((value) => value.stage === 'rendering');
                expect(
                    renderingProgress.every(
                        (value, index) => index === 0 || value.completedUnits >= renderingProgress[index - 1]!.completedUnits,
                    ),
                ).toBe(true);
                expect(progress.at(-1)).toMatchObject({
                    stage: 'handoff',
                    completedUnits: documentPageCount,
                    totalUnits: documentPageCount,
                    percent: 100,
                });
                expect(hashNativeBinary).toHaveBeenCalledTimes(3);
                // The canvas pass and the batches walk the document in page order;
                // each probe covers a window of pages, not one page.
                expect(vi.mocked(dependencies.detectSourceDpi).mock.calls.length).toBeLessThanOrEqual(
                    2 * Math.ceil(documentPageCount / 256) + 2,
                );
            } finally {
                await detectionResultStore.close();
            }

            const reportPath = join(evidenceDir, 'scan-cleanup-representation-report.json');
            const report = JSON.parse(await readFile(reportPath, 'utf8')) as {
                compactSourceBudget: {
                    compactLayeredPages: number;
                    maxOutputBytes: number;
                } | null;
                pages: unknown[];
                pagesSidecarPath?: string;
            };
            expect(report.compactSourceBudget).toMatchObject({compactLayeredPages: documentPageCount});
            expect(report.compactSourceBudget?.maxOutputBytes).toBeGreaterThan(0);
            expect(report.pages).toEqual([]);
            // One page record a line, for every output page of every batch.
            expect(report.pagesSidecarPath).toBe(join(evidenceDir, 'scan-cleanup-output-pages.jsonl'));
            const sidecarLines = (await readFile(report.pagesSidecarPath!, 'utf8')).trim().split('\n');
            expect(sidecarLines).toHaveLength(documentPageCount);
            expect(sourceRasterCalls).toHaveBeenCalledTimes(documentPageCount);
        },
    );

    it('overlays source text once over the merged document, so a link can cross a batch boundary', async () => {
        // A boundary at the production batch size needs 1,025 pages, about 4,100
        // template copies per run on NTFS. Eight pages per batch cross it with nine.
        const batchPages = 8;
        const pipeline = await loadScanCleanupPipelineWithBatchPages(batchPages);
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-streamed-overlay-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        await writeFile(sourcePdfPath, '%PDF-streamed-overlay-source');
        const documentPageCount = batchPages + 1;
        const templates = {
            ppm: join(root, 'template.ppm'),
            composite: join(root, 'template-composite.bin'),
            outputMetadata: join(root, 'template-output-metadata.json'),
            pageMetadata: join(root, 'template-page-metadata.json'),
        };
        await Promise.all([
            writeFile(templates.ppm, PPM),
            writeFile(templates.composite, 'composite'),
            writeFile(templates.outputMetadata, JSON.stringify(textOutputMetadata())),
            writeFile(templates.pageMetadata, JSON.stringify(pageMetadata())),
        ]);
        const pageNumbers = Array.from({length: documentPageCount}, (_, index) => index + 1);
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: documentPageCount,
            getPage: vi.fn(async (pageNumber) => pageGeometry(pageNumber)),
            readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
                Array.from({length: lastPageNumberExclusive - firstPageNumber}, (_, index) => pageGeometry(firstPageNumber + index)),
            ),
            forEachChunk: vi.fn(async (onChunk) => {
                await onChunk({
                    pageCount: documentPageCount,
                    chunkIndex: 0,
                    firstPageNumber: 1,
                    offset: 0,
                    byteLength: 0,
                    pages: pageNumbers.map((pageNumber) => pageGeometry(pageNumber)),
                });
            }),
            close: vi.fn(async () => undefined),
        };
        const renderPagePpm = vi.fn(
            async (
                _paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
                _log: TScanCleanupLog,
                _pageNumber: number,
                _source: string,
                outputPath: string,
            ) => {
                await copyFile(templates.ppm, outputPath);
            },
        );
        const runSidecar = vi.fn(async (_binaryPath, manifestPath, _signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                pages: Array<{
                    pageMetadataPath: string;
                    outputs: Array<{
                        metadataPath: string;
                        outputPath: string;
                    }>;
                }>;
            };
            for (const [index, page] of manifest.pages.entries()) {
                const output = page.outputs[0]!;
                // Copies, not hard links: NTFS allows 1,023 links per file and this document is longer.
                await copyFile(templates.composite, output.outputPath);
                await copyFile(templates.outputMetadata, output.metadataPath);
                await copyFile(templates.pageMetadata, page.pageMetadataPath);
                onProgress({
                    stage: 'page-complete',
                    completedPages: index + 1,
                    totalPages: manifest.pages.length,
                    pageNumber: index + 1,
                });
            }
        });
        // Each overlay run reports the output pages its instructions name.
        const overlayOutputPages: number[][] = [];
        const runCommand = vi.fn(async (_command: string, args: string[]) => {
            const visibility = await rasterTextVisibilityResult(args);
            if (visibility) {
                return visibility;
            }
            if (args[0] === '--check') {
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            }
            if (args[0] === '--empty') {
                // qpdf merges batch outputs into the path after `--`, the last argument.
                await writeFile(args.at(-1)!, '%PDF-1.7\n%%EOF\n');
            }
            if (args[0] === 'overlay-text') {
                const instructions = JSON.parse(await readFile(args[args.indexOf('--instructions-file') + 1]!, 'utf8')) as {
                    pages: Array<{outputPageIndex: number}>;
                };
                overlayOutputPages.push(instructions.pages.map((page) => page.outputPageIndex));
            }
            const outputIndex = args.indexOf('--output');
            if (outputIndex >= 0) {
                await writeFile(args[outputIndex + 1]!, '%PDF-1.7\n%%EOF\n');
            }
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
            };
        });
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(async () => documentPageCount),
            getPageSizeStore: vi.fn(async () => pageSizeStore),
            detectSourceDpi: vi.fn(async () => ({
                detected: true,
                documentDpi: 72,
                getPageRaster: () => ({
                    dpi: 72,
                    width: 1,
                    height: 1,
                }),
            })),
            renderPage: vi.fn(),
            renderPagePpm,
            runSidecar,
            runCommand,
            getAvailableScratchBytes: vi.fn(async () => null),
            hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
        };

        const summary = await pipeline.runScanCleanupConversion(
            {
                sourcePdfPath,
                outputPdfPath,
                options,
                sourcePageNumbers: pageNumbers,
            },
            {
                ...paths(root),
                pdfPageOpsBinary: '/pdf-page-ops.wasm',
            },
            new AbortController().signal,
            () => undefined,
            policy,
            vi.fn<TScanCleanupLog>(),
            dependencies,
        );

        expect(summary).toMatchObject({
            inputPages: documentPageCount,
            outputPages: documentPageCount,
        });
        // The first batch holds output page 0 and the second holds the last
        // page; only one overlay run sees both, so a link between them keeps
        // its destination.
        expect(overlayOutputPages).toHaveLength(1);
        expect(overlayOutputPages[0]).toEqual(expect.arrayContaining([0, batchPages]));
    });

    it('measures the published file after the source-text overlay rewrites it', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-overlay-measure-test-'));
        roots.push(root);
        const stagedPdfPath = join(root, 'staged.pdf');
        const reportPath = join(root, 'scan-cleanup-representation-report.json');
        const writeReport = (maxOutputBytes: number) =>
            writeFile(
                reportPath,
                JSON.stringify({
                    schemaVersion: 1,
                    sourceBytes: 100,
                    outputBytes: 15,
                    outputToSourceByteRatio: 0.15,
                    compactSourceBudget: {
                        compactLayeredPages: 1,
                        maxOutputBytes,
                        sourceBytes: 100,
                    },
                    outputMappings: [],
                    pages: [],
                }),
            );
        // The overlay writes the source text into a larger file, and keeps the staged file's modification time.
        const overlayText = '%PDF-1.7\n% source text\n%%EOF\n';
        const runCommand = vi.fn(async (_command: string, args: string[]) => {
            const outputPath = args[args.indexOf('--output') + 1]!;
            await writeFile(outputPath, overlayText);
            const stagedNow = await stat(stagedPdfPath);
            await utimes(outputPath, stagedNow.atime, stagedNow.mtime);
            return {
                exitCode: 0,
                stdout: JSON.stringify({accessibilityTagsRemoved: true}),
                stderr: '',
            };
        });
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(),
            getPageSizeStore: vi.fn(),
            detectSourceDpi: vi.fn(),
            renderPage: vi.fn(),
            renderPagePpm: vi.fn(),
            runSidecar: vi.fn(),
            runCommand,
            getAvailableScratchBytes: vi.fn(async () => null),
        };
        const overlay = () =>
            overlayScanCleanupTextLayerAndMeasure(
                {
                    skippedNonAffine: [],
                    pages: [
                        {
                            sourcePageIndex: 0,
                            outputPageIndex: 0,
                            matrix: [1, 0, 0, 1, 0, 0],
                        },
                    ],
                },
                paths(root),
                join(root, 'source.pdf'),
                stagedPdfPath,
                root,
                new AbortController().signal,
                vi.fn<TScanCleanupLog>(),
                dependencies,
            );

        await writeFile(stagedPdfPath, '%PDF-1.7\n%%EOF\n');
        await writeReport(1_000);
        await expect(overlay()).resolves.toEqual({
            accessibilityTagsRemoved: true,
            stagedPdfModified: true,
            textOmittedSourcePages: [],
            omittedSourcePages: [],
        });
        const report = JSON.parse(await readFile(reportPath, 'utf8')) as {outputBytes: number};
        expect(report.outputBytes).toBe(statSync(stagedPdfPath).size);

        // A rewrite that keeps the size and the modification time is still measured.
        await writeFile(stagedPdfPath, '%PDF-1.7\n% staged text\n%%EOF\n');
        await utimes(stagedPdfPath, 1_700_000_000, 1_700_000_000);
        const staged = statSync(stagedPdfPath);
        await writeReport(1_000);
        await expect(overlay()).resolves.toEqual({
            accessibilityTagsRemoved: true,
            stagedPdfModified: true,
            textOmittedSourcePages: [],
            omittedSourcePages: [],
        });
        expect(statSync(stagedPdfPath).size).toBe(staged.size);
        expect(statSync(stagedPdfPath).mtimeMs).toBe(staged.mtimeMs);
        const sameSizeReport = JSON.parse(await readFile(reportPath, 'utf8')) as {outputBytes: number};
        expect(sameSizeReport.outputBytes).toBe(staged.size);

        // A file the overlay grew past the compact-source budget is refused.
        await writeFile(stagedPdfPath, '%PDF-1.7\n%%EOF\n');
        await writeReport(20);
        await expect(overlay()).rejects.toThrow(/refused to publish/u);
    });

    it('runs the bounded PPM handoff and publishes a color output', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-core-conversion-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        await writeFile(sourcePdfPath, '%PDF-source');
        const pageSizes = [pageGeometry(1), pageGeometry(2)];
        const pageSizeStore = createArrayBackedPdfPageSizeStore(pageSizes);
        const renderPagePpm = vi.fn(
            async (
                _paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
                _log: TScanCleanupLog,
                _pageNumber: number,
                _source: string,
                outputPath: string,
                _dpi: number,
            ) => {
                await writeFile(outputPath, PPM);
            },
        );
        const progress: TScanCleanupProgress[] = [];
        const log = vi.fn<TScanCleanupLog>();
        const sidecarInputs: Array<{
            input: Buffer;
            analysis: Buffer;
        }> = [];
        const afterRelease: Buffer[] = [];
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(async () => pageSizes.length),
            getPageSizeStore: vi.fn(async () => pageSizeStore),
            detectSourceDpi: vi.fn(async () => ({
                detected: true,
                documentDpi: 300,
                getPageRaster: (pageNumber: number) => ({
                    dpi: pageNumber === 1 ? 300 : 150,
                    width: 300,
                    height: 300,
                }),
            })),
            renderPage: vi.fn(),
            renderPagePpm,
            runSidecar: vi.fn(async (_binaryPath, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                    pages: Array<{
                        inputPath: string;
                        analysisInputPath: string;
                        pageMetadataPath: string;
                        outputs: Array<{
                            metadataPath: string;
                            outputPath: string;
                        }>;
                    }>;
                };
                for (const [index, page] of manifest.pages.entries()) {
                    sidecarInputs.push({
                        input: await readFile(page.inputPath),
                        analysis: await readFile(page.analysisInputPath),
                    });
                    const output = page.outputs[0]!;
                    await writeFile(output.outputPath, 'composite');
                    await writeFile(output.metadataPath, JSON.stringify(outputMetadata()));
                    await writeFile(page.pageMetadataPath, JSON.stringify(pageMetadata()));
                    onProgress({
                        stage: 'page-complete',
                        completedPages: index + 1,
                        totalPages: manifest.pages.length,
                        pageNumber: index + 1,
                    });
                    // Completing a page releases its distinct analysis entry; a
                    // shared equal-DPI raster reuses the working input path directly
                    // so the sidecar decodes it once and leaves it intact until chunk end.
                    if (index === 1) {
                        expect(page.analysisInputPath).toBe(page.inputPath);
                    } else {
                        expect(page.analysisInputPath).not.toBe(page.inputPath);
                        await vi.waitFor(() => expect(access(page.analysisInputPath)).rejects.toThrow());
                    }
                    afterRelease.push(await readFile(page.inputPath));
                }
            }),
            runCommand: vi.fn(async (command, args) => {
                const visibility = await rasterTextVisibilityResult(args);
                if (visibility) {
                    return visibility;
                }
                if (args[0] === '--check') {
                    return {
                        exitCode: 0,
                        stdout: '',
                        stderr: '',
                    };
                }
                const outputIndex = args.indexOf('--output');
                if (outputIndex >= 0) {
                    await writeFile(args[outputIndex + 1]!, '%PDF-1.7\n%%EOF\n');
                }
                return {
                    exitCode: command === '/qpdf' ? 0 : 0,
                    stdout: '',
                    stderr: '',
                };
            }),
            getAvailableScratchBytes: vi.fn(async () => null),
            hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
        };

        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath,
                outputPdfPath,
                options,
            },
            paths(root),
            new AbortController().signal,
            progress.push.bind(progress),
            policy,
            log,
            dependencies,
        );

        expect(summary).toMatchObject({
            inputPages: 2,
            outputPages: 2,
            spreadsSplit: 0,
            excludedPages: 0,
        });
        expect(await readFile(outputPdfPath, 'utf8')).toContain('%PDF-1.7');
        // Page 2 renders at its analysis DPI already, so its canonical
        // analysis raster is the same render; only page 1 renders twice.
        expect(renderPagePpm.mock.calls.map((call) => [call[2], call[5]]).sort()).toEqual([
            [1, 150],
            [1, 300],
            [2, 150],
        ]);
        // Native reads the same bytes either way, and the working input
        // outlives its released analysis entry.
        expect(sidecarInputs).toEqual([
            {
                input: PPM,
                analysis: PPM,
            },
            {
                input: PPM,
                analysis: PPM,
            },
        ]);
        expect(afterRelease).toEqual([PPM, PPM]);
        expect(dependencies.runSidecar).toHaveBeenCalledOnce();
        expect(progress.at(-1)).toMatchObject({
            stage: 'handoff',
            completedUnits: 2,
            totalUnits: 2,
        });
        expect(summary.sourceTextOmission).toBeUndefined();
        expect(summary.warnings).toEqual([]);
    });

    it.each([
        {
            documentPageCount: 1,
            preserveOriginalQuality: false,
        },
        {
            documentPageCount: 1,
            preserveOriginalQuality: true,
        },
        {
            documentPageCount: SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1,
            preserveOriginalQuality: false,
        },
        {
            documentPageCount: SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1,
            preserveOriginalQuality: true,
        },
    ])(
        'retains conversion inputs and scratch for a $documentPageCount-page document (lossless: $preserveOriginalQuality) until deferred recovery completes',
        async ({documentPageCount, preserveOriginalQuality}) => {
            const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-deferred-recovery-test-'));
            roots.push(root);
            const sourcePdfPath = join(root, 'source.pdf');
            const outputPdfPath = join(root, 'output.pdf');
            await writeFile(sourcePdfPath, '%PDF-source');
            const pageSizeStore = createArrayBackedPdfPageSizeStore(
                Array.from({length: documentPageCount}, (_, index) => pageGeometry(index + 1)),
            );
            let resolveRecovery!: (recovered: boolean) => void;
            const recovery = new Promise<boolean>((resolve) => {
                resolveRecovery = resolve;
            });
            let cleanupComplete!: Promise<void>;
            const renderPage = vi.fn(
                async (
                    _paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
                    _log: TScanCleanupLog,
                    _pageNumber: number,
                    _source: string,
                    outputPath: string,
                ) => {
                    await writeFile(outputPath, outputPath.endsWith('.ppm') ? PPM : PNG);
                },
            );
            const runSidecar = vi.fn(async (_binaryPath, _manifestPath, _signal, _log, _onProgress, sidecarOptions) => {
                cleanupComplete = Promise.resolve(sidecarOptions?.onRecoveryPending?.(recovery));
                throw markUnprovenNativeTermination(new Error('sidecar termination was not proven'), 'sidecar termination was not proven');
            });
            const dependencies: IRunScanCleanupPipelineDependencies = {
                getPageCount: vi.fn(async () => documentPageCount),
                getPageSizeStore: vi.fn(async () => pageSizeStore),
                detectSourceDpi: vi.fn(async () => ({
                    detected: true,
                    documentDpi: 300,
                    getPageRaster: () => ({
                        dpi: 300,
                        width: 300,
                        height: 300,
                    }),
                })),
                renderPage,
                renderPagePpm: renderPage,
                runSidecar,
                runCommand: vi.fn(async () => ({
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                })),
                getAvailableScratchBytes: vi.fn(async () => null),
                hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
            };

            await expect(
                runScanCleanupConversion(
                    {
                        sourcePdfPath,
                        outputPdfPath,
                        sourcePageNumbers: [documentPageCount],
                        options: {
                            ...options,
                            preserveOriginalQuality,
                        },
                    },
                    paths(root),
                    new AbortController().signal,
                    vi.fn(),
                    {...policy},
                    vi.fn<TScanCleanupLog>(),
                    dependencies,
                ),
            ).rejects.toThrow('sidecar termination was not proven');

            const manifestName = preserveOriginalQuality ? 'lossless-analysis-manifest-0.json' : 'cleanup-manifest-0.json';
            const manifestPath = findScratchFile(root, manifestName);
            expect(manifestPath).not.toBeNull();
            const manifest = JSON.parse(await readFile(manifestPath!, 'utf8')) as {
                pages: Array<{
                    inputPath: string;
                    analysisInputPath: string;
                }>;
            };
            expect(manifest.pages).toHaveLength(1);
            for (const page of manifest.pages) {
                const rasterBytes = page.inputPath.endsWith('.ppm') ? PPM : PNG;
                await expect(readFile(page.inputPath)).resolves.toEqual(rasterBytes);
                await expect(readFile(page.analysisInputPath)).resolves.toEqual(rasterBytes);
            }
            expect(existsSync(outputPdfPath)).toBe(false);

            resolveRecovery(true);
            await expect(recovery).resolves.toBe(true);
            await cleanupComplete;
            expect(findScratchFile(root, manifestName)).toBeNull();
            expect(await readdir(root)).toEqual(['source.pdf']);
        },
    );

    // Every supervised producer registers a termination proof when it closes,
    // so only an unproven proof may report the scratch as retained.
    it.each([true, false])('reports retained recovery scratch only when the producer proof is %s', async (proven) => {
        const log = vi.fn<TScanCleanupLog>();
        const fixture = await conversionRegressionFixture(1, log);
        // Without a supplied scratch directory the run creates and owns one.
        delete fixture.workerPaths.scratchDir;
        const runSidecar = fixture.dependencies.runSidecar;
        let runScratch: string | undefined;
        fixture.dependencies.runSidecar = async (...args) => {
            runScratch = join(fixture.root, relative(fixture.root, args[1]).split(sep)[0]!);
            await args[5]?.onRecoveryPending?.(Promise.resolve(proven));
            return runSidecar(...args);
        };
        const retentionWarnings = () =>
            log.mock.calls.filter(([level, message]) => level === 'warn' && message.startsWith('Retaining scan cleanup recovery scratch'));

        await fixture.run();

        expect(runScratch).toBeDefined();
        if (proven) {
            await vi.waitFor(() => expect(existsSync(runScratch!)).toBe(false));
            expect(retentionWarnings()).toEqual([]);
        } else {
            await vi.waitFor(() => expect(retentionWarnings()).toHaveLength(1));
            expect(retentionWarnings()[0]![1]).toContain(runScratch!);
            expect(existsSync(runScratch!)).toBe(true);
        }
    });

    it('passes the canonical CropBox ∩ MediaBox pixel slice in conversion on rotated-intersection.pdf geometry', async () => {
        const log = vi.fn<TScanCleanupLog>();
        const fixture = await conversionRegressionFixture(1, log);
        const rotatedIntersectionPage = {
            pageNumber: 1,
            xPoints: -30,
            yPoints: 0,
            widthPoints: 165,
            heightPoints: 80,
            rotation: 270,
            userUnit: 2,
            mediaXPoints: -30,
            mediaYPoints: -20,
            mediaWidthPoints: 200,
            mediaHeightPoints: 100,
            cropXPoints: -30,
            cropYPoints: 0,
            cropWidthPoints: 165,
            cropHeightPoints: 80,
            renderBox: 'cropbox' as const,
            dominantImageWidthPx: 330,
            dominantImageHeightPx: 160,
            dominantImageWidthPoints: 165,
            dominantImageHeightPoints: 80,
        };
        const pageSizeStore = createArrayBackedPdfPageSizeStore([rotatedIntersectionPage]);
        fixture.dependencies.getPageSizeStore = () => pageSizeStore;
        fixture.dependencies.detectSourceDpi = vi.fn(async () => ({
            detected: true,
            documentDpi: 144,
            getPageRaster: () => ({dpi: 144, width: 330, height: 160, hasBilevelLayer: false}),
        }));

        const observedRenders: Array<{dpi: number; crop: unknown; renderBox: unknown}> = [];
        const baseRenderPpm = fixture.dependencies.renderPagePpm;
        fixture.dependencies.renderPagePpm = vi.fn(async (...args: Parameters<typeof baseRenderPpm>) => {
            observedRenders.push({
                dpi: args[5],
                crop: args[8],
                renderBox: args[10],
            });
            return baseRenderPpm(...args);
        });
        const baseRenderPng = fixture.dependencies.renderPage;
        fixture.dependencies.renderPage = vi.fn(async (...args: Parameters<typeof baseRenderPng>) => {
            observedRenders.push({
                dpi: args[5],
                crop: args[8],
                renderBox: args[10],
            });
            return baseRenderPng(...args);
        });

        await fixture.run();

        expect(observedRenders.length).toBeGreaterThanOrEqual(1);
        expect(observedRenders).toContainEqual({
            dpi: 144,
            crop: {x: 0, y: 70, width: 160, height: 330},
            renderBox: 'mediabox',
        });
    });
});
