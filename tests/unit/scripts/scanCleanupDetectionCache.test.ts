import {copyFile, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import type {IScanCleanupDetectionResult, IScanCleanupOptions} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createFileBackedScanCleanupDetectionResultStore} from '@evb/scan-cleanup/core/fileBackedResultStore';
import {readDetectionResultsForPageNumbers} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import {buildScanCleanupPlacementAnchorSummary} from '@evb/scan-cleanup/core/placementAnchors';
import {PDFDocument, PDFHexString, PDFName} from 'pdf-lib';
import * as cliAdapters from '@scripts/scanCleanupCliAdapters';
import * as detectionCache from '@scripts/scanCleanupDetectionCache';
import * as conversion from '@evb/scan-cleanup/core/runScanCleanupConversion';
import {ScanCleanupPdfValidationError} from '@evb/scan-cleanup/core/errors';
import {assembleWithCompactSourcePages} from '@evb/scan-cleanup/core/assembleCompactScanCleanupPages';
import {main, buildScanCleanupCliDetectionRequestFields} from '@scripts/scan-cleanup-convert';
import {
    createScanCleanupDetectionCacheKey,
    openScanCleanupDetectionCacheStore,
    readScanCleanupDetectionCache,
    writeScanCleanupDetectionCacheStore,
    writeScanCleanupDetectionCache,
} from '@scripts/scanCleanupDetectionCache';
import type {IScanCleanupDetectionResultStore} from '@evb/scan-cleanup/core/types';
import {afterEach, describe, expect, it, vi} from 'vitest';

const temporaryDirectories: string[] = [];

function detectorPaths(scanCleanupBinaryPath: string) {
    return {
        pdftoppmBinaryPath: process.execPath,
        scanCleanupBinaryPath,
    };
}

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    binarization: 'auto',
    normalizeIllumination: true,
    readingOrder: 'ltr',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    despeckleLevel: 'normal',
    autoDewarp: false,
    autoDewarpDepth: undefined,
    skipBlankPages: false,
    pageOverrides: {},
};

const result: IScanCleanupDetectionResult = {
    pageNumber: requirePageNumber(1),
    classification: 'single-uncut-page',
    confidence: 0.9,
    cutterXPx: null,
    documentPrior: null,
    tier1Verdict: 'single-uncut-page',
    reconciled: true,
    clusterAgreement: 1,
};

async function runCliRegression(converter: typeof conversion.runScanCleanupConversion) {
    const directory = await mkdtemp(join(tmpdir(), 'scan-cleanup-cli-report-regression-'));
    temporaryDirectories.push(directory);
    const source = join(directory, 'source.pdf');
    const output = join(directory, 'output.pdf');
    await writeFile(source, '%PDF-source');
    const argv = process.argv;
    try {
        process.argv = [
            'node',
            'scan-cleanup-convert.ts',
            '--source',
            source,
            '--out',
            output,
            '--no-crop-content',
            '--no-match-page-size',
        ];
        vi.spyOn(cliAdapters, 'resolveCliNativeToolPath').mockImplementation((binary) => `/native/${binary}`);
        vi.spyOn(cliAdapters, 'runCliNativeToolCommand').mockResolvedValue({
            exitCode: 0,
            stdout: '1',
            stderr: '',
        });
        vi.spyOn(detectionCache, 'runScanCleanupDetectionWithCache').mockResolvedValue({results: [result]});
        vi.spyOn(conversion, 'runScanCleanupConversion').mockImplementation(converter);
        await main();
        return {
            directory,
            output,
        };
    } finally {
        process.argv = argv;
        vi.restoreAllMocks();
    }
}

afterEach(async () => {
    await Promise.all(
        temporaryDirectories.splice(0).map((directory) =>
            rm(directory, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('scan-cleanup detection cache', () => {
    it('keeps the invalid staged PDF named by a core validation failure after CLI settlement', async () => {
        let failure: ScanCleanupPdfValidationError | undefined;
        try {
            await expect(
                runCliRegression(async (_request, paths) => {
                    const scratch = await mkdtemp(join(paths.tempDir, 'evb-scan-cleanup-'));
                    const stagedPdfPath = join(scratch, 'cleaned.pdf');
                    await writeFile(stagedPdfPath, '%PDF-invalid-xref-diagnostic');
                    failure = new ScanCleanupPdfValidationError(stagedPdfPath, 'malformed xref');
                    throw failure;
                }),
            ).rejects.toMatchObject({code: 'SCAN_CLEANUP_PDF_VALIDATION_FAILED'});

            expect(failure).toBeDefined();
            // The core error's path is the diagnostic contract supplied to the
            // outer owner. It must still be readable once that owner settles.
            await expect(readFile(failure!.stagedPdfPath, 'utf8')).resolves.toBe('%PDF-invalid-xref-diagnostic');
        } finally {
            if (failure !== undefined) {
                await rm(dirname(dirname(failure.stagedPdfPath)), {
                    recursive: true,
                    force: true,
                });
            }
        }
    });

    it('includes streaming sidecar mappings and page records in the CLI machine summary', async () => {
        const mapping = {
            sourcePage: 1,
            outputOrdinal: 1,
            half: 'full',
            rotationDegrees: 0,
            excluded: false,
            blank: false,
        };
        const page = {
            sourcePageNumber: 1,
            outputPageNumber: 1,
            outputOrdinal: 1,
            representation: 'color',
        };
        const fixture = await runCliRegression(async (request, _paths, _signal, _progress, _policy, _log, dependencies) => {
            await writeFile(request.outputPdfPath, '%PDF-output');
            const evidence = dependencies.evidenceDirectory!;
            const outputMappingsSidecarPath = join(evidence, 'output-mappings.jsonl');
            const pagesSidecarPath = join(evidence, 'pages.jsonl');
            await writeFile(outputMappingsSidecarPath, `${JSON.stringify(mapping)}\n`);
            await writeFile(pagesSidecarPath, `${JSON.stringify(page)}\n`);
            await writeFile(
                join(evidence, 'scan-cleanup-representation-report.json'),
                JSON.stringify({
                    schemaVersion: 1,
                    outputBytes: 11,
                    outputToSourceByteRatio: 1,
                    pages: [],
                    outputMappings: [],
                    outputMappingsSidecarPath,
                    pagesSidecarPath,
                }),
            );
            await writeFile(
                join(evidence, 'scan-cleanup-provenance-stamp.json'),
                JSON.stringify({
                    buildIds: {
                        assemblerBackend: 'native',
                        transportMode: 'path',
                    },
                    resolvedPlanSha256: 'a'.repeat(64),
                }),
            );
            return {
                inputPages: 1,
                outputPages: 1,
                spreadsSplit: 0,
                offcutsDiscarded: 0,
                deskewSkipped: 0,
                cropSkipped: 0,
                excludedPages: 0,
                blankPagesSkipped: 0,
                warnings: [],
            };
        });
        const summary = JSON.parse(await readFile(`${fixture.output}.summary.json`, 'utf8'));
        expect(summary.sourcePageToOutputPages).toEqual([
            {
                sourcePage: 1,
                outputPages: [1],
            },
        ]);
        expect(summary.perPageStreamSizes).toEqual([page]);
        expect(summary.representation.outputMappings).toEqual([mapping]);
    });

    it.each([false, true])('assembles a non-parity affine CLI output (annotated: %s)', async (annotated) => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-cli-affine-'));
        temporaryDirectories.push(directory);
        const source = join(directory, 'source.pdf');
        const output = join(directory, 'output.pdf');
        const document = await PDFDocument.create();
        const page = document.addPage([200, 200]);
        if (annotated) {
            page.node.set(
                PDFName.of('Annots'),
                document.context.obj([
                    {
                        Type: 'Annot',
                        Subtype: 'Text',
                        Rect: [20, 20, 40, 40],
                        Contents: PDFHexString.fromText('Retained note'),
                    },
                ]),
            );
        }
        await writeFile(source, await document.save());
        const argv = process.argv;
        try {
            process.argv = [
                'node',
                'scan-cleanup-convert.ts',
                '--source',
                source,
                '--out',
                output,
                '--no-crop-content',
                '--no-match-page-size',
            ];
            vi.spyOn(cliAdapters, 'resolveCliNativeToolPath').mockImplementation((binary) => `/native/${binary}`);
            vi.spyOn(cliAdapters, 'runCliNativeToolCommand').mockResolvedValue({
                exitCode: 0,
                stdout: '1',
                stderr: '',
            });
            vi.spyOn(cliAdapters, 'runCliPageOps').mockImplementation(async (_wasmPath, request) => {
                if (request.kind !== 'overlayText') {
                    throw new Error(`unexpected PageOps request ${request.kind}`);
                }
                await copyFile(request.sourcePath, request.outputPath);
                return {written: true, report: {textOmittedSourcePages: []}} as never;
            });
            vi.spyOn(detectionCache, 'runScanCleanupDetectionWithCache').mockResolvedValue({results: [result]});
            vi.spyOn(conversion, 'runScanCleanupConversion').mockImplementation(
                async (request, paths, signal, _progress, _policy, log, dependencies) => {
                    const raster = join(paths.tempDir, 'raster.pdf');
                    await copyFile(source, raster);
                    await assembleWithCompactSourcePages(
                        [],
                        paths,
                        source,
                        raster,
                        request.outputPdfPath,
                        paths.tempDir,
                        signal,
                        log ?? vi.fn(),
                        dependencies,
                        undefined,
                        {
                            pages: [
                                {
                                    sourcePageIndex: 0,
                                    outputPageIndex: 0,
                                    matrix: [1, 0, 0, 1, 5, 5],
                                },
                            ],
                            alreadyPreserved: [],
                            skippedNonAffine: [],
                        },
                    );
                    await writeFile(
                        join(dependencies.evidenceDirectory!, 'scan-cleanup-representation-report.json'),
                        JSON.stringify({
                            pages: [],
                            outputMappings: [],
                        }),
                    );
                    await writeFile(
                        join(dependencies.evidenceDirectory!, 'scan-cleanup-provenance-stamp.json'),
                        JSON.stringify({
                            buildIds: {
                                assemblerBackend: 'native',
                                transportMode: 'path',
                            },
                        }),
                    );
                    return {
                        inputPages: 1,
                        outputPages: 1,
                        spreadsSplit: 0,
                        offcutsDiscarded: 0,
                        deskewSkipped: 0,
                        cropSkipped: 0,
                        excludedPages: 0,
                        blankPagesSkipped: 0,
                        warnings: [],
                    };
                },
            );
            await main();
            const saved = await PDFDocument.load(await readFile(output));
            expect(saved.getPageCount()).toBe(1);
            expect(saved.getPage(0).node.Annots()?.size() ?? 0).toBe(annotated ? 1 : 0);
        } finally {
            process.argv = argv;
            vi.restoreAllMocks();
        }
    });

    it('keeps centered ink below the body text in a small CLI conversion', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-cli-ink-placement-'));
        temporaryDirectories.push(directory);
        const inkOptions: IScanCleanupOptions = {
            ...options,
            pageAlignment: 'ink',
        };
        const records: IScanCleanupDetectionResult[] = [0.1, 0.1, 0.5].map((yNormalized, index) => {
            const pageNumber = requirePageNumber(index + 1);
            return {
                ...result,
                pageNumber,
                sourcePageMetadata: {
                    pageNumber,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    sourceDpi: 144,
                },
                pagePlanEvidence: {
                    pageNumber,
                    rotationDegrees: 0,
                    layoutClassification: 'single-uncut-page',
                    outputs: {
                        full: {
                            contentBox: {
                                xNormalized: 0.1,
                                yNormalized,
                                widthNormalized: 0.8,
                                heightNormalized: 0.2,
                                rotationDegrees: 0,
                            },
                        },
                    },
                },
            };
        });
        const store = await createFileBackedScanCleanupDetectionResultStore({
            rootDir: directory,
            pageCount: records.length,
        });
        try {
            for (const record of records) {
                await store.append(record);
            }
            const placementAnchorSummary = await buildScanCleanupPlacementAnchorSummary({
                options: inkOptions,
                resultStore: store,
                signal: new AbortController().signal,
                identity: {
                    documentRevision: 'revision',
                    detectionSignature: 'detection',
                    calibrationSignature: 'calibration',
                },
            });
            const fields = buildScanCleanupCliDetectionRequestFields(
                {
                    results: records,
                    resultStore: store,
                    placementAnchorSummary,
                },
                inkOptions,
            );
            expect(fields.placementAnchorsByPage).toEqual({
                '1': {full: {yNormalized: 0}},
                '2': {full: {yNormalized: 0}},
                '3': {full: {yNormalized: expect.closeTo(0.4)}},
            });
        } finally {
            await store.close();
        }
    });

    it('uses the bounded Y calibration from preview when a CLI conversion exceeds 256 outputs', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-cli-ink-full-set-'));
        temporaryDirectories.push(directory);
        const inkOptions: IScanCleanupOptions = {
            ...options,
            pageAlignment: 'ink',
        };
        // The bounded calibration keeps 256 evenly spaced outputs; the 44 it
        // skips start higher. The unsampled sheets cannot set a different
        // top edge in export from what was already shown in preview.
        const calibrated = new Set(Array.from({length: 256}, (_, index) => Math.floor((index * 299) / 255)));
        const records: IScanCleanupDetectionResult[] = Array.from({length: 300}, (_, index) => {
            const pageNumber = requirePageNumber(index + 1);
            return {
                ...result,
                pageNumber,
                sourcePageMetadata: {
                    pageNumber,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    sourceDpi: 144,
                },
                pagePlanEvidence: {
                    pageNumber,
                    rotationDegrees: 0,
                    layoutClassification: 'single-uncut-page',
                    outputs: {
                        full: {
                            contentBox: {
                                xNormalized: 0.1,
                                yNormalized: calibrated.has(index) ? 0.2 : 0.05,
                                widthNormalized: 0.8,
                                heightNormalized: 0.2,
                                rotationDegrees: 0,
                            },
                        },
                    },
                },
            };
        });
        const store = await createFileBackedScanCleanupDetectionResultStore({
            rootDir: directory,
            pageCount: records.length,
        });
        try {
            for (const record of records) {
                await store.append(record);
            }
            const placementAnchorSummary = await buildScanCleanupPlacementAnchorSummary({
                options: inkOptions,
                resultStore: store,
                signal: new AbortController().signal,
                identity: {
                    documentRevision: 'revision',
                    detectionSignature: 'detection',
                    calibrationSignature: 'calibration',
                },
            });
            const fields = buildScanCleanupCliDetectionRequestFields(
                {
                    results: records,
                    resultStore: store,
                    placementAnchorSummary,
                },
                inkOptions,
            );
            expect(placementAnchorSummary.topEdgeNormalized).toBe(0.2);
            expect(fields.placementAnchorsByPage?.['1']).toEqual({full: {yNormalized: 0}});
            const skippedPage = Array.from({length: 300}, (_, index) => index).find((index) => !calibrated.has(index))! + 1;
            expect(fields.placementAnchorsByPage?.[String(skippedPage)]).toEqual({full: {yNormalized: 0}});
        } finally {
            await store.close();
        }
    });

    it('keys source bytes and every detection option canonically', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-detection-cache-key-'));
        temporaryDirectories.push(directory);
        const sourcePath = join(directory, 'source.pdf');
        const scanCleanupBinaryPath = join(directory, 'evb-scan-cleanup');
        await writeFile(sourcePath, 'source-a', 'utf8');
        await writeFile(scanCleanupBinaryPath, 'detector-a', 'utf8');

        const initial = await createScanCleanupDetectionCacheKey(sourcePath, options, detectorPaths(scanCleanupBinaryPath));
        const reorderedOptions = {
            ...options,
            pageOverrides: {},
        };
        expect(await createScanCleanupDetectionCacheKey(sourcePath, reorderedOptions, detectorPaths(scanCleanupBinaryPath))).toEqual(
            initial,
        );
        expect(
            await createScanCleanupDetectionCacheKey(
                sourcePath,
                {
                    ...options,
                    matchPageSize: false,
                },
                detectorPaths(scanCleanupBinaryPath),
            ),
        ).not.toEqual(initial);

        await writeFile(sourcePath, 'source-b', 'utf8');
        expect(await createScanCleanupDetectionCacheKey(sourcePath, options, detectorPaths(scanCleanupBinaryPath))).not.toEqual(initial);

        await writeFile(sourcePath, 'source-a', 'utf8');
        await writeFile(scanCleanupBinaryPath, 'detector-b-with-changed-bytes', 'utf8');
        expect(await createScanCleanupDetectionCacheKey(sourcePath, options, detectorPaths(scanCleanupBinaryPath))).not.toEqual(initial);
    });

    it('round-trips results and rejects a cache entry for another key', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-detection-cache-file-'));
        temporaryDirectories.push(directory);
        const sourcePath = join(directory, 'source.pdf');
        const scanCleanupBinaryPath = join(directory, 'evb-scan-cleanup');
        const cachePath = join(directory, 'cache');
        await writeFile(sourcePath, 'source', 'utf8');
        await writeFile(scanCleanupBinaryPath, 'detector', 'utf8');
        const key = await createScanCleanupDetectionCacheKey(sourcePath, options, detectorPaths(scanCleanupBinaryPath));

        await writeScanCleanupDetectionCache(cachePath, key, [result]);
        expect(await readScanCleanupDetectionCache(cachePath, key)).toEqual([result]);

        const cacheEntryPath = join(cachePath, `${key.key}.json`);
        const cacheFile = JSON.parse(await readFile(cacheEntryPath, 'utf8')) as Record<string, unknown>;
        cacheFile.key = 'wrong-key';
        await writeFile(cacheEntryPath, JSON.stringify(cacheFile), 'utf8');
        expect(await readScanCleanupDetectionCache(cachePath, key)).toBeNull();
    });

    it('hands a million-page CLI detection store through and reads only bounded ranges', async () => {
        const pageCount = 1_000_000;
        const readRange = vi.fn(async (firstPageNumber: number, _lastPageNumberExclusive: number) => [
            {
                ...result,
                pageNumber: requirePageNumber(firstPageNumber),
            },
        ]);
        const store: IScanCleanupDetectionResultStore = {
            append: vi.fn(async () => undefined),
            close: vi.fn(async () => undefined),
            forEachChunk: vi.fn(async () => undefined),
            getPage: vi.fn(async () => undefined),
            pageCount,
            readRange,
            replace: vi.fn(async () => undefined),
            resultCount: pageCount,
        };
        const fromEntries = vi.spyOn(Object, 'fromEntries');
        try {
            const fields = buildScanCleanupCliDetectionRequestFields(
                {
                    resultStore: store,
                    results: [],
                },
                options,
            );
            expect(fields).toEqual({detectionResultStore: store});
            expect(fromEntries).not.toHaveBeenCalled();

            const pageNumbers = Array.from({length: 2_049}, (_, index) => index + 1);
            await readDetectionResultsForPageNumbers(store, pageNumbers, new AbortController().signal);
            const calls = readRange.mock.calls.map((call) => ({
                firstPageNumber: call[0],
                pageCount: call[1] - call[0],
            }));
            expect(calls).toEqual([
                {
                    firstPageNumber: 1,
                    pageCount: 1_024,
                },
                {
                    firstPageNumber: 1_025,
                    pageCount: 1_024,
                },
                {
                    firstPageNumber: 2_049,
                    pageCount: 1,
                },
            ]);
            expect(Math.max(...calls.map((call) => call.pageCount))).toBeLessThanOrEqual(1_024);
        } finally {
            fromEntries.mockRestore();
        }
    });

    it.each([
        [1_024, false],
        [1_025, true],
        [2_646, true],
    ])('uses the bounded result-store seam above the %s-page compatibility boundary', (pageCount, expectsStore) => {
        const store: IScanCleanupDetectionResultStore = {
            append: vi.fn(async () => undefined),
            close: vi.fn(async () => undefined),
            forEachChunk: vi.fn(async () => undefined),
            getPage: vi.fn(async () => undefined),
            pageCount,
            readRange: vi.fn(async () => []),
            replace: vi.fn(async () => undefined),
            resultCount: pageCount,
        };
        const fields = buildScanCleanupCliDetectionRequestFields(
            {
                resultStore: store,
                // A real small run has a compatibility snapshot. The xlarge
                // result store remains authoritative even if a caller supplies a
                // partial snapshot while migrating an older detector.
                results: [result],
            },
            options,
        );
        expect('detectionResultStore' in fields).toBe(expectsStore);
        if (expectsStore) {
            expect(fields).toEqual({detectionResultStore: store});
        }
    });

    it('round-trips an xlarge detection cache through its JSONL sidecar', {timeout: 30_000}, async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-detection-cache-stream-'));
        temporaryDirectories.push(directory);
        const cachePath = join(directory, 'cache');
        const key = {
            key: 'streaming-key',
            sourceSha256: 'streaming-source',
        };
        const pageCount = 20_001;
        const store = await createFileBackedScanCleanupDetectionResultStore({
            pageCount,
            rootDir: directory,
        });
        for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
            await store.append({
                ...result,
                pageNumber: requirePageNumber(pageNumber),
            });
        }
        await writeScanCleanupDetectionCacheStore(cachePath, key, store);
        await store.close();

        const reopened = await openScanCleanupDetectionCacheStore(cachePath, key);
        expect(reopened).not.toBeNull();
        expect(reopened?.pageCount).toBe(pageCount);
        expect(reopened?.resultCount).toBe(pageCount);
        expect(await reopened?.readRange(20_000, 20_002)).toEqual([
            {
                ...result,
                pageNumber: requirePageNumber(20_000),
            },
            {
                ...result,
                pageNumber: requirePageNumber(20_001),
            },
        ]);
        await reopened?.close();
    });
});
