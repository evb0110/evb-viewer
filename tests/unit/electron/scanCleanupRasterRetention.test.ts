import { describe, it, expect, afterEach, vi } from 'vitest';
import {
    claimRetainedAnalysisRasterFromRetention,
    getRetainedRasterProducerReceipt,
    retainScanCleanupRasterWithReceipt,
    scanCleanupRasterRetention,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import { readFileIdentity } from '@electron/utils/fileIdentity';
import { SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE } from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import { createArrayBackedPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { readFile, rm, writeFile } from 'fs/promises';
import { existsSync } from 'fs';
import { join } from 'path';
import type { IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import {
    createScanCleanupDetectionTestContext,
    createScanCleanupPageRasterSource,
    DOCUMENT_PAGE_SIZES,
    PNG,
} from '@tests/unit/electron/scanCleanupDetectionTestHarness';

const dirs: string[] = [];
const dependenciesOverride = { resolveRasterAdmissionPolicy: () => ({ rasterConcurrency: 2 }) };

async function retentionDependencies() {
    return createScanCleanupDetectionTestContext(dirs, dependenciesOverride);
}

afterEach(async () => {
    await Promise.all(
        dirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

export async function scenarioRejectsRasterFactReadsWhenTheNativeProbeFails(): Promise<void> {
    const { dir, deps } = await retentionDependencies();
    const page = {
        ...DOCUMENT_PAGE_SIZES[0]!,
        pageNumber: 1,
    };
    const store: IPdfPageSizeStore = {
        pageCount: 1,
        getPage: vi.fn(async () => page),
        readRange: vi.fn(async () => [page]),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
        fork: vi.fn(() => store),
    };
    deps.getPageCount = vi.fn(async () => 1);
    deps.getPageSizeStore = vi.fn(() => store);
    deps.isRasterDetectionAvailable = () => true;
    deps.detectRasterPages = vi
        .fn()
        .mockRejectedValueOnce(new Error('document closed during the raster probe'))
        .mockResolvedValue(
            createScanCleanupPageRasterSource({
                pages: [1],
                sourceDpiByPage: new Map([[1, 300]]),
            }),
        );
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const rasterSource = await retention.rasterPageSource(document, new AbortController().signal);

    await expect(Promise.resolve(rasterSource.getPageRaster(1))).rejects.toThrow('document closed during the raster probe');
    await expect(Promise.resolve(rasterSource.getPageRaster(1))).resolves.toMatchObject({ dpi: 300 });
    expect(deps.detectRasterPages).toHaveBeenCalledTimes(2);
    await retention.dispose();
}

export async function scenarioKeepsMeasuredRasterFactsWhenTheStructureProbeFails(): Promise<void> {
    const { dir, deps } = await retentionDependencies();
    const page = {
        ...DOCUMENT_PAGE_SIZES[0]!,
        pageNumber: 1,
        widthPoints: 612,
        heightPoints: 792,
        dominantImageWidthPx: 2_550,
        dominantImageHeightPx: 3_300,
        dominantImageWidthPoints: 612,
        dominantImageHeightPoints: 792,
    };
    const store: IPdfPageSizeStore = {
        pageCount: 1,
        getPage: vi.fn(async () => page),
        readRange: vi.fn(async () => [page]),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
        fork: vi.fn(() => store),
    };
    deps.getPageCount = vi.fn(async () => 1);
    deps.getPageSizeStore = vi.fn(() => store);
    deps.isRasterDetectionAvailable = () => true;
    deps.detectRasterPages = vi.fn(async () => {
        throw new Error('pdfimages failed');
    });
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const rasterSource = await retention.rasterPageSource(document, new AbortController().signal);

    const raster = await Promise.resolve(rasterSource.getPageRaster(1));
    expect(raster).toMatchObject({
        dpi: 300,
        width: 2_550,
        height: 3_300,
    });
    expect(raster?.hasBilevelLayer).not.toBe(true);
    await retention.dispose();
}

export async function scenarioKeepsConcurrentRasterPageWindowsIsolatedForACursorOnlyPageSizeStore(): Promise<void> {
    const { dir, deps } = await retentionDependencies();
    const pageSizes = [1, 2, 3, 4].map((pageNumber) => ({
        ...DOCUMENT_PAGE_SIZES[0]!,
        pageNumber,
        dominantImageWidthPx: pageNumber * 100,
        dominantImageHeightPx: pageNumber * 200,
        dominantImageWidthPoints: pageNumber * 100,
        dominantImageHeightPoints: pageNumber * 200,
    }));
    let currentPageNumber = 0;
    const store: IPdfPageSizeStore = {
        pageCount: pageSizes.length,
        getPage: vi.fn(async (pageNumber) => {
            currentPageNumber = pageNumber;
            await Promise.resolve();
            return pageSizes[currentPageNumber - 1]!;
        }),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
            pageSizes.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
        ),
        forEachChunk: vi.fn(async (onChunk) => {
            await onChunk({
                pageCount: pageSizes.length,
                chunkIndex: 0,
                firstPageNumber: 1,
                offset: 0,
                byteLength: 0,
                pages: pageSizes,
            });
        }),
        close: vi.fn(async () => undefined),
    };
    deps.getPageSizeStore = vi.fn(() => store);
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const source = await retention.rasterPageSource(document, new AbortController().signal);

    const [first, last] = await Promise.all([source.getPageRaster(1), source.getPageRaster(pageSizes.length)]);

    expect(first).toMatchObject({
        width: 100,
        height: 200,
    });
    expect(last).toMatchObject({
        width: 400,
        height: 800,
    });
    await retention.release(document);
    await retention.dispose();
}

export async function scenarioProtectsPageReleaseAcrossOwnerClaims(): Promise<void> {
    const { dir, deps } = await retentionDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument(
        {
            sourcePdfPath: join(dir, 'source.pdf'),
            documentRevision: 'revision-1',
        },
        'owner-1',
    );
    await retention.openDocument(
        {
            sourcePdfPath: document.sourcePdfPath,
            documentRevision: document.documentRevision,
        },
        'owner-2',
    );
    const scratchPath = await retention.rasterScratchPath(document, 1, 150);
    await writeFile(scratchPath, PNG);
    const retained = await retention.retain(
        {
            document,
            dpi: 150,
            height: 1,
            pageNumber: 1,
            scratchPath,
            sizeBytes: PNG.byteLength,
            width: 1,
        },
        'owner-2',
    );

    await retention.releaseRaster(document, 1, 150, 'owner-1');
    expect(existsSync(retained.path)).toBe(true);
    expect((await retention.retainedPaths(document, [1], 150)).size).toBe(1);
    await retention.release(document, 'owner-1');
    expect(existsSync(retained.path)).toBe(true);

    await retention.evictRaster(document, 1, 150, 'owner-2');
    expect((await retention.retainedPaths(document, [1], 150)).size).toBe(0);

    await retention.release(document, 'owner-2');
    await retention.dispose();
    expect(existsSync(retained.path)).toBe(false);
}

export async function scenarioPreservesAnotherOwnersRasterWhenPublicationIsCanceled(): Promise<void> {
    const { dir, deps } = await retentionDependencies();
    const originalPublish = deps.publishRaster;
    const publicationWritten = Promise.withResolvers<undefined>();
    const publicationContinue = Promise.withResolvers<undefined>();
    let holdPublication = false;
    deps.publishRaster = async (...args: Parameters<typeof originalPublish>) => {
        await originalPublish(...args);
        if (holdPublication) {
            publicationWritten.resolve(undefined);
            await publicationContinue.promise;
        }
    };
    const retention = scanCleanupRasterRetention(deps);
    const sourcePdfPath = join(dir, 'source.pdf');
    const documentRequest = {
        sourcePdfPath,
        documentRevision: 'revision-1',
    };
    const ownerTwo = await retention.openDocument(documentRequest, 'owner-2');
    const ownerTwoScratch = await retention.rasterScratchPath(ownerTwo, 1, 150);
    await writeFile(ownerTwoScratch, PNG);
    const ownerTwoRaster = await retention.retain(
        {
            document: ownerTwo,
            dpi: 150,
            height: 1,
            pageNumber: 1,
            scratchPath: ownerTwoScratch,
            sizeBytes: PNG.byteLength,
            width: 1,
        },
        'owner-2',
    );
    const ownerOne = await retention.openDocument(documentRequest, 'owner-1');
    const ownerOneScratch = await retention.rasterScratchPath(ownerOne, 1, 150);
    await writeFile(ownerOneScratch, PNG);
    holdPublication = true;
    const ownerOnePublication = retention.retain(
        {
            document: ownerOne,
            dpi: 150,
            height: 1,
            pageNumber: 1,
            scratchPath: ownerOneScratch,
            sizeBytes: PNG.byteLength,
            width: 1,
        },
        'owner-1',
    );

    await publicationWritten.promise;
    retention.invalidate(sourcePdfPath, 'revision-1', 'owner-1');
    publicationContinue.resolve(undefined);
    await expect(ownerOnePublication).rejects.toMatchObject({ name: 'AbortError' });

    const recycledOwnerOne = await retention.openDocument(documentRequest, 'owner-1');
    expect(retention.claimRaster(recycledOwnerOne, 1, 150, 'owner-1')).toBe(true);
    await retention.releaseRaster(recycledOwnerOne, 1, 150, 'owner-1');
    await retention.release(recycledOwnerOne, 'owner-1');

    expect(existsSync(ownerOneScratch)).toBe(false);
    expect(existsSync(ownerTwoRaster.path)).toBe(true);
    expect(await retention.retainedPaths(ownerTwo, [1], 150)).toEqual(new Map([[1, ownerTwoRaster]]));
    expect(retention.claimRaster(ownerTwo, 1, 150, 'owner-2')).toBe(true);
    await expect(readFile(ownerTwoRaster.path)).resolves.toEqual(Buffer.from(PNG));

    await retention.releaseRaster(ownerTwo, 1, 150, 'owner-2');
    await retention.release(ownerTwo, 'owner-2');
    await retention.dispose();
    expect(existsSync(ownerTwoRaster.path)).toBe(false);
}

describe('scanCleanupRasterRetentionTest', () => {
    it('settles every pending raster read when an evicted page is requested again before the batch flush', async () => {
        const { dir, deps } = await retentionDependencies();
        const pages = Array.from({ length: 96 }, (_, index) => ({
            ...DOCUMENT_PAGE_SIZES[0]!,
            pageNumber: index + 1,
        }));
        deps.getPageSizeStore = async () => createArrayBackedPdfPageSizeStore(pages);
        const retention = scanCleanupRasterRetention(deps);
        try {
            const document = await retention.openDocument({
                sourcePdfPath: join(dir, 'source.pdf'),
                documentRevision: 'pending-reads',
            });
            const source = await retention.rasterPageSource(document, new AbortController().signal);
            const settledPages: number[] = [];
            const reads = pages.map((page) =>
                Promise.resolve(source.getPageRaster(page.pageNumber)).then((raster) => {
                    settledPages.push(page.pageNumber);
                    return raster;
                }),
            );
            const replacement = await source.getPageRaster(1);
            await Promise.all(reads.slice(1));

            expect(settledPages, 'every original caller must receive its raster, including page 1').toContain(1);
            await expect(reads[0]).resolves.toEqual(replacement);
        } finally {
            await retention.dispose();
        }
    });

    it('invalidates retained rasters on paint policy change with unchanged source bytes under scan-cleanup-raster-v2', async () => {
        const { computeScanCleanupRasterRecipeDigest } = await import('@evb/scan-cleanup/core/conversionCheckpoint');
        expect(SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE).toBe('scan-cleanup-raster-v2');

        const { dir, deps } = await retentionDependencies();
        const sourcePdfPath = join(dir, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        let activePolicy = {
            intent: 'display' as const,
            annotations: 'disable' as const,
            layerPolicy: 'pdf-default' as const,
            channels: 3 as const,
            whiteRgb: [255, 255, 255] as const,
        };
        let tileWasmSha256 = 'e'.repeat(64);
        const digestForPolicy = (policy: typeof activePolicy, tileSha = tileWasmSha256) =>
            computeScanCleanupRasterRecipeDigest({
                recipeVersion: 3,
                policyVersion: 2,
                rasterProtocolVersion: 1,
                rasterHostBundleDigest: 'b'.repeat(64),
                pageOpsWasmSha256: 'c'.repeat(64),
                tileWasmSha256: tileSha,
                paintPolicy: policy,
            });
        deps.getRasterRecipeDigest = async () => digestForPolicy(activePolicy);

        const retention = scanCleanupRasterRetention(deps);
        try {
            const docA = await retention.openDocument({ sourcePdfPath, documentRevision: 'rev-1' }, 'owner-a');
            const scratchA = await retention.rasterScratchPath(docA, 1, 150);
            await writeFile(scratchA, PNG);
            await retention.retain(
                {
                    document: docA,
                    dpi: 150,
                    height: 1,
                    pageNumber: 1,
                    scratchPath: scratchA,
                    sizeBytes: PNG.byteLength,
                    width: 1,
                },
                'owner-a',
            );
            expect((await retention.retainedPaths(docA, [1], 150)).size).toBe(1);

            activePolicy = { ...activePolicy, annotations: 'enable' as unknown as 'disable' };
            const docB = await retention.openDocument({ sourcePdfPath, documentRevision: 'rev-1' }, 'owner-b');
            expect(docB.rasterRecipeDigest).not.toBe(docA.rasterRecipeDigest);
            expect((await retention.retainedPaths(docB, [1], 150)).size).toBe(0);

            const scratchB = await retention.rasterScratchPath(docB, 1, 150);
            await writeFile(scratchB, PNG);
            await retention.retain(
                {
                    document: docB,
                    dpi: 150,
                    height: 1,
                    pageNumber: 1,
                    scratchPath: scratchB,
                    sizeBytes: PNG.byteLength,
                    width: 1,
                },
                'owner-b',
            );
            expect((await retention.retainedPaths(docB, [1], 150)).size).toBe(1);

            tileWasmSha256 = 'f'.repeat(64);
            const docTileChanged = await retention.openDocument({ sourcePdfPath, documentRevision: 'rev-1' }, 'owner-tile');
            expect(docTileChanged.rasterRecipeDigest).not.toBe(docB.rasterRecipeDigest);
            expect((await retention.retainedPaths(docTileChanged, [1], 150)).size).toBe(0);
            await retention.release(docTileChanged, 'owner-tile');
        } finally {
            await retention.dispose();
        }
    });

    const scenarios = [
        ['reject raster fact reads when the native probe fails', scenarioRejectsRasterFactReadsWhenTheNativeProbeFails],
        ['keep measured raster facts when the structure probe fails', scenarioKeepsMeasuredRasterFactsWhenTheStructureProbeFails],
        ['isolate concurrent page windows', scenarioKeepsConcurrentRasterPageWindowsIsolatedForACursorOnlyPageSizeStore],
        ['protect page release across owner claims', scenarioProtectsPageReleaseAcrossOwnerClaims],
        ['preserve another owner during canceled publication', scenarioPreservesAnotherOwnersRasterWhenPublicationIsCanceled],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });

    it('claims matching retained analysis rasters via hard-link, detects P6 magic bytes despite .png filename, rejects mismatches, and releases claims idempotently', async () => {
        const { dir, deps } = await retentionDependencies();
        const sourcePdfPath = join(dir, 'receipt-source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-receipt-source');
        const witness = (await readFileIdentity(sourcePdfPath))!;
        const recipeDigest = 'recipe-digest-v2';
        deps.getRasterRecipeDigest = async () => recipeDigest;
        const pageGeometry = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 72,
            heightPoints: 72,
            rotation: 0,
            userUnit: 1,
        };
        const width = 150;
        const height = 150;
        const ppmHeader = Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii');
        const ppmPayload = Buffer.concat([ppmHeader, Buffer.alloc(width * height * 3, 0x42)]);

        const retention = scanCleanupRasterRetention(deps);
        try {
            const doc = await retention.openDocument({ sourcePdfPath, documentRevision: 'rev-1' }, 'detect-owner');
            const scratchPath = await retention.rasterScratchPath(doc, 1, 150);
            await writeFile(scratchPath, ppmPayload);
            const retained = await retainScanCleanupRasterWithReceipt(
                retention,
                {
                    document: doc,
                    dpi: 150,
                    height,
                    pageNumber: 1,
                    scratchPath,
                    sizeBytes: ppmPayload.byteLength,
                    width,
                },
                {
                    sourcePdfPath,
                    sourceRevision: 'rev-1',
                    sourceWitness: witness,
                    rasterRecipeDigest: recipeDigest,
                    backend: 'exact-scan',
                    pageNumber: 1,
                    grid: 'cropbox',
                    box: { xPoints: 0, yPoints: 0, widthPoints: 72, heightPoints: 72 },
                    rotation: 0,
                    userUnit: 1,
                    physicalDpi: 150,
                    width,
                    height,
                    annotations: 'exclude',
                    maxPixels: 1_000_000,
                    maxDimensionPx: 4_000,
                },
                'detect-owner',
            );
            // Stable path ends in .png, but magic-byte detection records P6 PPM.
            expect(retained.path.endsWith('.png')).toBe(true);
            expect(getRetainedRasterProducerReceipt(retention, doc, 1, 150)?.format).toBe('ppm');
            await retention.release(doc, 'detect-owner');
            expect(doc.pinned).toBe(0);

            const baseClaim = {
                sourcePdfPath,
                sourceRevision: 'rev-1',
                sourceWitness: witness,
                rasterRecipeDigest: recipeDigest,
                pageNumber: 1,
                physicalDpi: 150,
                pageGeometry,
                limits: {
                    expectedWidthPx: width,
                    expectedHeightPx: height,
                    maxPixels: 1_000_000,
                    maxDimensionPx: 4_000,
                },
                format: 'ppm' as const,
                annotations: 'exclude' as const,
                signal: new AbortController().signal,
                resolveExpectedBackend: vi.fn(async () => 'exact-scan' as const),
            };

            // (a) Matching receipt hits via hard-link and preserves retained file after scratch unlink.
            const linkedTarget = join(dir, 'conversion-scratch-analysis.ppm');
            const claimed = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                targetPath: linkedTarget,
            });
            expect(claimed).not.toBeNull();
            expect(claimed?.result).toMatchObject({
                backend: 'exact-scan',
                width,
                height,
                physicalDpi: 150,
                grid: 'cropbox',
                rotation: 0,
                userUnit: 1,
            });
            expect(doc.pinned).toBe(1);
            expect(await readFile(linkedTarget)).toEqual(ppmPayload);
            await rm(linkedTarget, { force: true });
            expect(existsSync(linkedTarget)).toBe(false);
            expect(existsSync(retained.path)).toBe(true);
            expect(await readFile(retained.path)).toEqual(ppmPayload);
            // Release is idempotent.
            await claimed!.release();
            await claimed!.release();
            expect(doc.pinned).toBe(0);

            // (b) Mismatched backend, witness, DPI, format, limits, and EXDEV link failure all miss cleanly.
            const mismatchedBackend = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                targetPath: join(dir, 'miss-backend.ppm'),
                resolveExpectedBackend: async () => 'host' as const,
            });
            expect(mismatchedBackend).toBeNull();

            const mismatchedWitness = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                sourceWitness: { ...witness, ino: `${witness.ino}9` },
                targetPath: join(dir, 'miss-witness.ppm'),
            });
            expect(mismatchedWitness).toBeNull();

            const mismatchedDpi = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                physicalDpi: 200,
                targetPath: join(dir, 'miss-dpi.ppm'),
            });
            expect(mismatchedDpi).toBeNull();

            const mismatchedFormat = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                format: 'png',
                targetPath: join(dir, 'miss-format.png'),
            });
            expect(mismatchedFormat).toBeNull();

            const mismatchedLimits = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                limits: {
                    expectedWidthPx: width,
                    expectedHeightPx: height,
                    maxPixels: 100,
                    maxDimensionPx: 4_000,
                },
                targetPath: join(dir, 'miss-limits.ppm'),
            });
            expect(mismatchedLimits).toBeNull();

            const exdevMiss = await claimRetainedAnalysisRasterFromRetention(
                retention,
                {
                    ...baseClaim,
                    targetPath: join(dir, 'miss-exdev.ppm'),
                },
                {
                    link: async () => {
                        throw Object.assign(new Error('cross-device link'), { code: 'EXDEV' });
                    },
                },
            );
            expect(exdevMiss).toBeNull();
            expect(doc.pinned).toBe(0);

            // (c) Plain retain without receipt clears any prior receipt and counts as a miss.
            const reDoc = await retention.openDocument({ sourcePdfPath, documentRevision: 'rev-1' }, 'preview-owner');
            const previewScratch = await retention.rasterScratchPath(reDoc, 1, 150);
            await writeFile(previewScratch, ppmPayload);
            await retention.retain(
                {
                    document: reDoc,
                    dpi: 150,
                    height,
                    pageNumber: 1,
                    scratchPath: previewScratch,
                    sizeBytes: ppmPayload.byteLength,
                    width,
                },
                'preview-owner',
            );
            await retention.release(reDoc, 'preview-owner');
            expect(getRetainedRasterProducerReceipt(retention, reDoc, 1, 150)).toBeUndefined();
            const missingReceiptMiss = await claimRetainedAnalysisRasterFromRetention(retention, {
                ...baseClaim,
                targetPath: join(dir, 'miss-no-receipt.ppm'),
            });
            expect(missingReceiptMiss).toBeNull();
            expect(reDoc.pinned).toBe(0);
        } finally {
            await retention.dispose();
        }
    });
});
