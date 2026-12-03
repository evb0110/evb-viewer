import {describe, it, expect, afterEach, vi} from 'vitest';
import {
    defaultDependencies,
    scanCleanupPreviewLifecycle,
    type IScanCleanupPreviewService,
} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';
import {readdir, readFile, rm, stat, truncate, writeFile} from 'fs/promises';
import {existsSync} from 'fs';
import {join, sep} from 'path';
import type {IScanCleanupPreviewRequest} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requireRequestId} from '@contracts/shared';
import {requirePageNumber} from '@contracts/pageNumbers';
import {writeScanCleanupDetectionMetadata as writeDetectionMetadata} from '@tests/unit/electron/writeScanCleanupDetectionMetadata';
import type {IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {
    createScanCleanupPreviewTestContext,
    createScanCleanupPageRasterSource,
    detectionRequest,
    DOCUMENT_PAGE_SIZES,
    PNG,
    ppmWithDimensions,
    previewOf,
    request,
    SETTLED_SINGLE_LAYOUT_BY_PAGE,
    sender,
} from '@tests/unit/electron/scanCleanupPreviewHarness';

// pdftoppm rasterizes the same pixels whichever container it is asked for, so
// the fake renderers write one deterministic pattern in either format.
const dirs: string[] = [];
interface ICapturedPreviewManifest {
    operation: string;
    documentCanvas?: {
        widthPoints: number;
        heightPoints: number;
    };
    pages: Array<{
        options: {
            sourceDpi: number;
            dpi: number;
        };
    }>;
}

function isCapturedPreviewManifest(value: unknown): value is ICapturedPreviewManifest {
    if (typeof value !== 'object' || value === null) {
        return false;
    }
    const candidate = value as {
        operation?: unknown;
        pages?: unknown;
    };
    return typeof candidate.operation === 'string' && Array.isArray(candidate.pages);
}

const dependenciesOverride = {resolveRasterAdmissionPolicy: () => ({rasterConcurrency: 2})};

async function previewDependencies() {
    return createScanCleanupPreviewTestContext(dirs, dependenciesOverride);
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

export async function scenarioDoesNotReadTheFullRetainedPNGWhenAProcessingRasterIsPathOnly(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectRasterPages = vi.fn(async () =>
        createScanCleanupPageRasterSource({
            pages: [1],
            sourceDpiByPage: new Map([[1, 300]]),
        }),
    );
    let processingPath: string | undefined;
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (...args: Parameters<typeof originalSidecar>) => {
        const manifest = JSON.parse(await readFile(args[1], 'utf8')) as {pages: Array<{inputPath: string}>};
        processingPath = manifest.pages[0]?.inputPath;
        await originalSidecar(...args);
    });
    {
        const service = scanCleanupPreviewLifecycle(deps);
        await previewOf(service, sender(), {
            ...request,
            layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
            layoutDetectionComplete: true,
        });
        const retainedProcessingPath = processingPath;
        expect(retainedProcessingPath).toMatch(/page-1-300\.png$/u);
        await rm(retainedProcessingPath!);
        vi.mocked(deps.readFile!).mockClear();

        const rerendered = await previewOf(service, sender(), {
            ...request,
            requestId: requireRequestId('path-only-repeat'),
            layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
            layoutDetectionComplete: true,
        });

        expect(rerendered).toMatchObject({
            pageNumber: 1,
            outputs: [{metadata: expect.any(Object)}],
        });
        expect(vi.mocked(deps.renderPage).mock.calls.map((call) => call[5])).toEqual([150]);
        expect(vi.mocked(deps.renderPagePpm).mock.calls.map((call) => call[5])).toEqual([300, 300]);
        expect(processingPath).toBe(retainedProcessingPath);
        await expect(stat(retainedProcessingPath!)).resolves.toMatchObject({size: ppmWithDimensions(1, 1).byteLength});
        expect(vi.mocked(deps.readFile!).mock.calls.some(([path]) => path === retainedProcessingPath)).toBe(false);
    }
}

export async function scenarioSurfacesACorruptRetainedPathOnlyRasterWithoutSilentlyRerenderingIt(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectRasterPages = vi.fn(async () =>
        createScanCleanupPageRasterSource({
            pages: [1],
            sourceDpiByPage: new Map([[1, 300]]),
        }),
    );
    let processingPath: string | undefined;
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (...args: Parameters<typeof originalSidecar>) => {
        const manifest = JSON.parse(await readFile(args[1], 'utf8')) as {pages: Array<{inputPath: string}>};
        processingPath = manifest.pages[0]?.inputPath;
        await originalSidecar(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    await previewOf(service, sender(), {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
        layoutDetectionComplete: true,
    });
    expect(processingPath).toMatch(/page-1-300\.png$/u);
    await truncate(processingPath!, 8);
    const renderCallsBeforeRetry = vi.mocked(deps.renderPage).mock.calls.length;
    vi.mocked(deps.readFile!).mockClear();

    {
        await expect(
            previewOf(service, sender(), {
                ...request,
                requestId: requireRequestId('path-only-corrupt-repeat'),
                layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
                layoutDetectionComplete: true,
            }),
        ).rejects.toThrow();

        expect(deps.renderPage).toHaveBeenCalledTimes(renderCallsBeforeRetry);
        expect(vi.mocked(deps.readFile!).mock.calls.some(([path]) => path === processingPath)).toBe(false);
    }
}

export async function scenarioRemovesAPathOnlyRasterCanceledAfterRenderingAndBeforeRetention(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectRasterPages = vi.fn(async () =>
        createScanCleanupPageRasterSource({
            pages: [1],
            sourceDpiByPage: new Map([[1, 300]]),
        }),
    );
    const previewSender = sender();
    let canceled = false;
    let canceledScratchPath: string | undefined;
    const originalRenderPagePpm = deps.renderPagePpm;
    deps.renderPagePpm = vi.fn(async (...args: Parameters<typeof originalRenderPagePpm>) => {
        args[1]('debug', 'path-only render completed');
        await originalRenderPagePpm(...args);
        if (args[5] === 300) {
            canceledScratchPath = args[4];
            canceled = service.cancel(previewSender, {
                ...request,
                invalidateRawCache: false,
            });
        }
    });
    const service: IScanCleanupPreviewService = scanCleanupPreviewLifecycle(deps);

    await expect(
        service.preview(previewSender, {
            ...request,
            layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
            layoutDetectionComplete: true,
        }),
    ).resolves.toEqual({canceled: true});

    expect(canceled).toBe(true);
    expect(canceledScratchPath).toBeDefined();
    await vi.waitFor(async () => {
        await expect(stat(canceledScratchPath!)).rejects.toMatchObject({code: 'ENOENT'});
    });
}

export async function scenarioNeverUnlinksAnAdoptedRasterHoweverOftenItsSlotIsGivenBack(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    // What detection's bounded window does for one page: render into a
    // private scratch file, then publish it at the page's stable path.
    const stagePageOne = async () => {
        const scratchPath = await retention.rasterScratchPath(document, 1, 150);
        await writeFile(scratchPath, PNG);
        return retention.retain({
            document,
            dpi: 150,
            height: 1,
            pageNumber: 1,
            scratchPath,
            sizeBytes: PNG.byteLength,
            width: 1,
        });
    };
    const staged = await stagePageOne();
    expect(staged.path).toBe(await retention.stagedRasterPath(document, 1, 150));
    // A preview adopts that exact file: from here it is named in a manifest
    // of its own and fed to a sidecar, so it belongs to that consumer.
    expect(await retention.readPath(document, 1, 150)).toMatchObject({path: staged.path});

    // The window gives the slot back more than once -- a retried eviction,
    // then the rollback that drops whatever it still had admitted -- and
    // the file the other consumer is reading survives every one of them.
    await retention.releaseRaster(document, 1, 150);
    await retention.releaseRaster(document, 1, 150);
    await retention.releaseRaster(document, 1, 150);
    expect(existsSync(staged.path)).toBe(true);
    expect([...(await retention.retainedPaths(document, [1], 150)).keys()]).toEqual([1]);

    // Republishing the page is what returns it to the window: the raster at
    // that path is the one this render produced, so the next release drops
    // it exactly as an unadopted page would be dropped.
    await stagePageOne();
    await retention.releaseRaster(document, 1, 150);
    expect(existsSync(staged.path)).toBe(false);
    expect((await retention.retainedPaths(document, [1], 150)).size).toBe(0);
    await retention.dispose();
}

export async function scenarioServesRasterPageReadsFromAForkedPageSizeStoreWithoutTouchingTheParentCursor(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const pageSizes = [
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            dominantImageWidthPx: 1_275,
            dominantImageHeightPx: 1_650,
            dominantImageWidthPoints: 306,
            dominantImageHeightPoints: 396,
        },
        DOCUMENT_PAGE_SIZES[1]!,
    ];
    const createStore = (): IPdfPageSizeStore => ({
        pageCount: pageSizes.length,
        getPage: vi.fn(async (pageNumber) => pageSizes[pageNumber - 1]!),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
            pageSizes.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
        ),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
    });
    const parent = createStore();
    const forkedStore = createStore();
    const store: IPdfPageSizeStore = {
        ...parent,
        fork: vi.fn(() => forkedStore),
    };
    deps.getPageSizeStore = vi.fn(() => store);
    deps.getPageSizes = vi.fn(async () => {
        throw new Error('legacy page-size array reader must not be used');
    });
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });

    const rasterSource = await retention.rasterPageSource(document, new AbortController().signal);
    const [first, second] = await Promise.all([rasterSource.getPageRaster(1), rasterSource.getPageRaster(2)]);
    expect(first).toMatchObject({dpi: 300});
    expect(second).toBeUndefined();
    expect(store.fork).toHaveBeenCalledOnce();
    expect(forkedStore.getPage).toHaveBeenCalledTimes(2);
    expect(parent.getPage).not.toHaveBeenCalled();
    await retention.dispose();
}

export async function scenarioSerializesConcurrentRasterPageReadsOnACursorOnlyPageSizeStore(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const pageSizes = [
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            dominantImageWidthPx: 1_275,
            dominantImageHeightPx: 1_650,
            dominantImageWidthPoints: 306,
            dominantImageHeightPoints: 396,
        },
        DOCUMENT_PAGE_SIZES[1]!,
    ];
    const order: string[] = [];
    let releaseFirstRead: (() => void) | undefined;
    const store: IPdfPageSizeStore = {
        pageCount: pageSizes.length,
        getPage: vi.fn(async (pageNumber) => {
            order.push(`start ${pageNumber}`);
            if (pageNumber === 1) {
                await new Promise<void>((resolve) => {
                    releaseFirstRead = resolve;
                });
            }
            order.push(`end ${pageNumber}`);
            return pageSizes[pageNumber - 1]!;
        }),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
            pageSizes.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
        ),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
    };
    deps.getPageSizeStore = vi.fn(() => store);
    deps.getPageSizes = vi.fn(async () => {
        throw new Error('legacy page-size array reader must not be used');
    });
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });

    const rasterSource = await retention.rasterPageSource(document, new AbortController().signal);
    const reads = Promise.all([rasterSource.getPageRaster(1), rasterSource.getPageRaster(2)]);
    await vi.waitFor(() => {
        expect(releaseFirstRead).toBeDefined();
    });
    // The second read must not start while the first holds the shared cursor.
    expect(order).toEqual(['start 1']);
    releaseFirstRead!();
    const [first, second] = await reads;
    expect(first).toMatchObject({dpi: 300});
    expect(second).toBeUndefined();
    expect(order).toEqual(['start 1', 'end 1', 'start 2', 'end 2']);
    await retention.dispose();
}

export async function scenarioCoalescesSerializedRasterFactsIntoBoundedNativeBatches(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const pageCount = 96;
    const pages = Array.from({length: pageCount}, (_, index) => ({
        ...DOCUMENT_PAGE_SIZES[0]!,
        pageNumber: index + 1,
    }));
    let readTail = Promise.resolve();
    const store: IPdfPageSizeStore = {
        pageCount,
        getPage: vi.fn((pageNumber) => {
            const read = readTail.then(() => pages[pageNumber - 1]!);
            readTail = read.then(
                () => undefined,
                () => undefined,
            );
            return read;
        }),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) => pages.slice(firstPageNumber - 1, lastPageNumberExclusive - 1)),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
        fork: vi.fn(() => store),
    };
    deps.getPageCount = vi.fn(async () => pageCount);
    deps.getPageSizeStore = vi.fn(() => store);
    deps.isRasterDetectionAvailable = () => true;
    deps.detectRasterPages = vi.fn(async () => createScanCleanupPageRasterSource({detected: true}));
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const rasterSource = await retention.rasterPageSource(document, new AbortController().signal);

    await Promise.all(pages.map((page) => Promise.resolve(rasterSource.getPageRaster(page.pageNumber))));

    expect(deps.detectRasterPages).toHaveBeenCalledOnce();
    expect(vi.mocked(deps.detectRasterPages).mock.calls[0]?.[2]).toEqual(pages.map((page) => page.pageNumber));
    await retention.dispose();
}

export async function scenarioRejectsRasterFactReadsWhenTheNativeProbeFails(): Promise<void> {
    const {dir, deps} = await previewDependencies();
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
    // A document closed while its raster facts are probed rejects the probe.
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
    // The failed read leaves the cache, so asking again probes again.
    await expect(Promise.resolve(rasterSource.getPageRaster(1))).resolves.toMatchObject({dpi: 300});
    expect(deps.detectRasterPages).toHaveBeenCalledTimes(2);
    await retention.dispose();
}

export async function scenarioKeepsMeasuredRasterFactsWhenTheStructureProbeFails(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    // 2,550 px across 612 pt is a measured 300 dpi page image.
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

export async function scenarioOpensBoundedPageGeometryAndRasterFactsWithoutTheLegacyArrays(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const pageSizes = [
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            dominantImageWidthPx: 1_275,
            dominantImageHeightPx: 1_650,
            dominantImageWidthPoints: 306,
            dominantImageHeightPoints: 396,
        },
        DOCUMENT_PAGE_SIZES[1]!,
    ];
    const close = vi.fn(async () => undefined);
    const store: IPdfPageSizeStore = {
        pageCount: pageSizes.length,
        getPage: vi.fn(async (pageNumber) => pageSizes[pageNumber - 1]!),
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
                pages: [...pageSizes],
            });
        }),
        close,
    };
    deps.getPageSizeStore = vi.fn(() => store);
    deps.getPageSizes = vi.fn(async () => {
        throw new Error('legacy page-size array reader must not be used');
    });
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });

    const pageSizeStore = await retention.pageSizeStore(document, new AbortController().signal);
    expect(deps.getPageSizeStore).toHaveBeenCalledOnce();
    expect(deps.getPageSizes).not.toHaveBeenCalled();
    expect(await pageSizeStore.getPage(1)).toMatchObject({pageNumber: 1});
    await pageSizeStore.close();

    const rasterSource = await retention.rasterPageSource(document, new AbortController().signal);
    expect(rasterSource.detected).toBe(false);
    expect(await rasterSource.getPageRaster(1)).toMatchObject({
        dpi: 300,
        width: 1_275,
        height: 1_650,
    });
    expect(rasterSource.documentDpi).toBe(300);
    expect(await rasterSource.getPageRaster(2)).toBeUndefined();
    await retention.release(document);
    expect(close).toHaveBeenCalled();
    await retention.dispose();
}

export async function scenarioBoundsSourceDPIMeasurementsWhilePreservingRecentPageValues(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const detectSourceDpi = vi.fn(async (_sourcePdfPath: string, pageNumber: number) => pageNumber);
    deps.detectSourceDpi = detectSourceDpi;
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const signal = new AbortController().signal;

    for (let pageNumber = 1; pageNumber <= 300; pageNumber += 1) {
        await retention.sourceDpi(document, pageNumber, signal);
    }
    await retention.sourceDpi(document, 1, signal);

    expect(detectSourceDpi).toHaveBeenCalledTimes(301);
    await expect(retention.sourceDpi(document, 300, signal)).resolves.toBe(300);
    expect(detectSourceDpi).toHaveBeenCalledTimes(301);
    await retention.release(document);
    await retention.dispose();
}

export async function scenarioReadsDocumentGeometryOncePerSettingsAcrossPreviews(): Promise<void> {
    const {deps} = await previewDependencies();
    const pageSizes = DOCUMENT_PAGE_SIZES.map((page) => ({
        ...page,
        dominantImageWidthPx: 2_550,
        dominantImageHeightPx: 3_300,
        dominantImageWidthPoints: page.widthPoints,
        dominantImageHeightPoints: page.heightPoints,
    }));
    let documentPasses = 0;
    const store: IPdfPageSizeStore = {
        pageCount: pageSizes.length,
        getPage: vi.fn(async (pageNumber) => pageSizes[pageNumber - 1]!),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
            pageSizes.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
        ),
        forEachChunk: vi.fn(async (onChunk) => {
            documentPasses += 1;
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
        fork: vi.fn(() => store),
    };
    deps.getPageCount = vi.fn(async () => pageSizes.length);
    deps.getPageSizeStore = vi.fn(() => store);
    deps.isRasterDetectionAvailable = () => false;
    const service = scanCleanupPreviewLifecycle(deps);
    const matched = {
        ...request,
        options: {
            ...request.options,
            matchPageSize: true,
        },
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
        layoutDetectionComplete: true,
    };

    await previewOf(service, sender(), matched);
    const passesAfterFirstPreview = documentPasses;
    expect(passesAfterFirstPreview).toBeGreaterThan(0);
    // Another page with the same settings and layouts needs no new pass over
    // the whole document: its facts and canvas summary are revision facts.
    const second = await previewOf(service, sender(), {
        ...matched,
        pageNumber: requirePageNumber(2),
    });

    expect(second.pageNumber).toBe(2);
    expect(documentPasses).toBe(passesAfterFirstPreview);
    await service.dispose();
}

export async function scenarioPlansABoundedMatchedPreviewFromChunkedGeometryAndPageRasterMetadata(): Promise<void> {
    const {deps} = await previewDependencies();
    const pageSizes = [
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            dominantImageWidthPx: 2_550,
            dominantImageHeightPx: 3_300,
            dominantImageWidthPoints: 612,
            dominantImageHeightPoints: 792,
        },
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            pageNumber: 2,
            widthPoints: 1_224,
            dominantImageWidthPx: 5_100,
            dominantImageHeightPx: 3_300,
            dominantImageWidthPoints: 1_224,
            dominantImageHeightPoints: 792,
        },
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            pageNumber: 3,
            dominantImageWidthPx: 2_550,
            dominantImageHeightPx: 3_300,
            dominantImageWidthPoints: 612,
            dominantImageHeightPoints: 792,
        },
        {
            ...DOCUMENT_PAGE_SIZES[0]!,
            pageNumber: 4,
            widthPoints: 100,
            heightPoints: 100,
            dominantImageWidthPx: 417,
            dominantImageHeightPx: 417,
            dominantImageWidthPoints: 100,
            dominantImageHeightPoints: 100,
        },
    ];
    const stores: IPdfPageSizeStore[] = [];
    const createStore = (): IPdfPageSizeStore => {
        const store: IPdfPageSizeStore = {
            pageCount: pageSizes.length,
            getPage: vi.fn(async (pageNumber) => pageSizes[pageNumber - 1]!),
            readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
                pageSizes.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
            ),
            forEachChunk: vi.fn(async (onChunk) => {
                for (const [chunkIndex, page] of pageSizes.entries()) {
                    await onChunk({
                        pageCount: pageSizes.length,
                        chunkIndex,
                        firstPageNumber: page.pageNumber,
                        offset: chunkIndex,
                        byteLength: 0,
                        pages: [page],
                    });
                }
            }),
            close: vi.fn(async () => undefined),
        };
        stores.push(store);
        return store;
    };
    deps.getPageCount = vi.fn(async () => pageSizes.length);
    deps.getPageSizeStore = vi.fn(createStore);
    deps.getPageSizes = vi.fn(async () => {
        throw new Error('legacy page-size array reader must not be used');
    });
    // Keep the bounded raster source on its page accessor. With no
    // pdfimages evidence, the matcher must conservatively check every page.
    deps.isRasterDetectionAvailable = () => false;
    let capturedManifest: ICapturedPreviewManifest | undefined;
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (...args: Parameters<typeof originalSidecar>) => {
        const parsed: unknown = JSON.parse(await readFile(args[1], 'utf8'));
        if (!isCapturedPreviewManifest(parsed)) {
            throw new Error('sidecar manifest has an invalid shape');
        }
        capturedManifest = parsed;
        await originalSidecar(...args);
    });
    const options: IScanCleanupPreviewRequest['options'] = {
        ...request.options,
        crop: false,
        preserveOriginalQuality: true,
        pageOverrides: {
            '1': {
                rotationDegrees: 0,
                layoutOverride: 'spread' as const,
                excluded: false,
                manualSplit: null,
            },
            '2': {
                rotationDegrees: 0,
                layoutOverride: 'single' as const,
                excluded: false,
                manualSplit: null,
            },
            '3': {
                rotationDegrees: 0,
                layoutOverride: 'auto' as const,
                excluded: false,
                manualSplit: {
                    xNormalized: 0.5,
                    rotationDegrees: 0,
                },
            },
        },
    };
    const service = scanCleanupPreviewLifecycle(deps);
    const result = await previewOf(service, sender(), {
        ...request,
        options,
        layoutByPage: {
            ...SETTLED_SINGLE_LAYOUT_BY_PAGE,
            '4': 'single-uncut-page',
        },
        layoutDetectionComplete: true,
    });

    expect(result.pageNumber).toBe(1);
    expect(deps.getPageSizeStore).toHaveBeenCalledTimes(1);
    expect(deps.getPageSizes).not.toHaveBeenCalled();
    expect(deps.runSidecar).toHaveBeenCalledOnce();
    expect(capturedManifest?.documentCanvas?.widthPoints).toBe(1_224);
    expect(capturedManifest?.documentCanvas?.heightPoints).toBe(792);
    // Page four is smaller than the shared spread canvas, so matching
    // requires the same rasterized fallback the final lossless run uses.
    expect(capturedManifest?.operation).toBe('render');
    expect(capturedManifest?.pages[0]?.options).toMatchObject({
        dpi: 150,
        sourceDpi: 300,
    });
    await service.dispose();
    expect(stores.every((store) => vi.mocked(store.close).mock.calls.length === 1)).toBe(true);
}

export async function scenarioCoalescesFallbackRasterProbesIntoBoundedStreamingWindows(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const pageSizes = Array.from({length: 1_025}, (_, index) => ({
        ...DOCUMENT_PAGE_SIZES[0]!,
        pageNumber: index + 1,
    }));
    const store: IPdfPageSizeStore = {
        pageCount: pageSizes.length,
        getPage: vi.fn(async (pageNumber) => pageSizes[pageNumber - 1]!),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
            pageSizes.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
        ),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
    };
    const probeCalls: number[][] = [];
    deps.getPageSizeStore = vi.fn(() => store);
    deps.isRasterDetectionAvailable = () => true;
    deps.detectRasterPages = vi.fn(async (_sourcePdfPath: string, _signal: AbortSignal, pageNumbers: readonly number[] = []) => {
        probeCalls.push([...pageNumbers]);
        return createScanCleanupPageRasterSource({
            pages: pageNumbers,
            sourceDpiByPage: new Map(pageNumbers.map((pageNumber) => [pageNumber, 280] as const)),
        });
    });
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const source = await retention.rasterPageSource(document, new AbortController().signal);
    const rasters = await Promise.all(
        Array.from({length: pageSizes.length}, (_, index) => Promise.resolve(source.getPageRaster(index + 1))),
    );

    expect(rasters.every((raster) => raster?.dpi === 280)).toBe(true);
    expect(source.documentDpi).toBe(280);
    expect(probeCalls).toHaveLength(2);
    expect(probeCalls.every((pageNumbers) => pageNumbers.length <= 1_024)).toBe(true);
    const probedPages = probeCalls.flat().sort((left, right) => left - right);
    expect(new Set(probedPages).size).toBe(pageSizes.length);
    expect(probedPages).toEqual(pageSizes.map((page) => page.pageNumber));
    await retention.release(document);
    await retention.dispose();
}

export async function scenarioKeepsConcurrentRasterPageWindowsIsolatedForACursorOnlyPageSizeStore(): Promise<void> {
    const {dir, deps} = await previewDependencies();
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
        // This models a bounded reader that keeps one mutable current
        // chunk but predates the optional fork() capability. Two windows
        // must not observe whichever page resumed last.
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

export async function scenarioUsesBoundedGeometryWithoutTheLegacyArrayReaderForMillionPagePreviews(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageCount = vi.fn(async () => 1_000_000);
    deps.getPageSizes = vi.fn(async () => {
        throw new Error('legacy page-size array reader must not be used');
    });
    deps.getPageSizeStore = vi.fn(async () => ({
        pageCount: 1_000_000,
        getPage: vi.fn(async () => DOCUMENT_PAGE_SIZES[0]!),
        readRange: vi.fn(async () => []),
        forEachChunk: vi.fn(async () => undefined),
        close: vi.fn(async () => undefined),
    }));
    const service = scanCleanupPreviewLifecycle(deps);

    await expect(previewOf(service, sender(), request)).resolves.toMatchObject({pageNumber: 1});
    expect(deps.getPageSizes).not.toHaveBeenCalled();
    await service.dispose();
}

export async function scenarioStopsProtectingAnAdoptedRasterOnceTheIndexHasForgottenIt(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument({
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    });
    const scratchPath = await retention.rasterScratchPath(document, 2, 150);
    await writeFile(scratchPath, PNG);
    const staged = await retention.retain({
        document,
        dpi: 150,
        height: 1,
        pageNumber: 2,
        scratchPath,
        sizeBytes: PNG.byteLength,
        width: 1,
    });
    expect(await retention.readPath(document, 2, 150)).toMatchObject({path: staged.path});

    // Something outside this index removed the file, so the entry and the
    // adoption that went with it are dropped when the index next looks.
    await rm(staged.path);
    expect((await retention.retainedPaths(document, [2], 150)).size).toBe(0);

    // A stale adoption would make this page permanently unreclaimable: a
    // leftover at its path would survive every release the window makes.
    await writeFile(staged.path, PNG);
    await retention.releaseRaster(document, 2, 150);
    expect(existsSync(staged.path)).toBe(false);
    await retention.dispose();
}

export async function scenarioKeepsAStagedRasterAPreviewAdoptedWhileDetectionRecyclesItsSlot(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const pageCount = 12;
    deps.getPageCount = vi.fn(async () => pageCount);
    deps.getPageSizes = vi.fn(async () =>
        Array.from({length: pageCount}, (_, index) => ({
            pageNumber: index + 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
        })),
    );
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    const previewSidecar = deps.runSidecar;
    const pageOneAdopted = Promise.withResolvers<undefined>();
    const pageOneHeld = Promise.withResolvers<undefined>();
    // The await further down is what reports a failed handover; this only
    // stops an early one from being seen as an unhandled rejection before
    // that await exists.
    void pageOneHeld.promise.catch(() => undefined);
    let observedWindow: number | undefined;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress, options) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            operation: string;
            stagedInputWindow?: number;
            pages: Array<{
                inputPath: string;
                sourcePageIndex: number;
            }>;
        };
        if (manifest.operation !== 'analyze') {
            await previewSidecar(binary, manifestPath, signal, log, onProgress, options);
            return;
        }
        // Recorded rather than asserted here: an assertion that throws
        // inside the fake sidecar would leave the test awaiting a handover
        // that can no longer happen, reported as a timeout instead of as
        // the window it disagreed with.
        observedWindow = manifest.stagedInputWindow;
        try {
            await writeDetectionMetadata(manifestPath);
            for (const page of manifest.pages) {
                const pageNumber = page.sourcePageIndex + 1;
                await onProgress({
                    stage: 'page-input-required',
                    completedPages: 0,
                    totalPages: pageCount,
                    pageNumber,
                });
                await vi.waitFor(() => expect(existsSync(page.inputPath)).toBe(true));
                await onProgress({
                    stage: 'page-analyzed',
                    completedPages: pageNumber,
                    totalPages: pageCount,
                    pageNumber,
                    classification: 'single-uncut-page',
                    confidence: 0.8,
                });
                if (pageNumber === 1) {
                    // Hand the run over to a preview of the page detection
                    // just staged while detection still holds it; only then
                    // release the input so the window needs that slot back.
                    pageOneHeld.resolve(undefined);
                    await pageOneAdopted.promise;
                }
                await onProgress({
                    stage: 'page-input-released',
                    completedPages: pageNumber,
                    totalPages: pageCount,
                    pageNumber,
                });
            }
            for (const page of manifest.pages) {
                await onProgress({
                    stage: 'page-complete',
                    completedPages: pageCount,
                    totalPages: pageCount,
                    pageNumber: page.sourcePageIndex + 1,
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                });
            }
        } catch (error) {
            // A failure before the handover is a failure the test has to
            // see: without this the analysis dies and the test blocks on a
            // promise nothing will ever settle. Settling it after the
            // handover already happened is a no-op.
            pageOneHeld.reject(error);
            throw error;
        }
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    // Renders of page 1 only: detection keeps staging later pages while the
    // preview runs, and those are not what this assertion is about.
    const pageOneRenders = () => vi.mocked(deps.renderPage).mock.calls.filter((call) => call[2] === 1).length;
    await pageOneHeld.promise;
    let adopted: string[] = [];
    try {
        const renderedBeforePreview = pageOneRenders();
        // Detection staged page 1, so the comparison below is about a page
        // that was rendered once and must not be rendered again.
        expect(renderedBeforePreview).toBe(1);
        await previewOf(service, sender(), request);
        // The preview read the raster detection staged rather than making one.
        expect(pageOneRenders()).toBe(renderedBeforePreview);
        adopted = (await readdir(dir, {recursive: true})).filter((entry) => entry.endsWith(`${sep}page-1-150.png`));
        expect(adopted).toHaveLength(1);
    } finally {
        // The sidecar is parked on this promise, so a failure above has to
        // let the run finish rather than strand it until the test times out.
        pageOneAdopted.resolve(undefined);
    }

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));

    // The whole point of the run: detection staged a window narrower than
    // the document rather than every page at once.
    expect(observedWindow).toBeDefined();
    expect(observedWindow!).toBeLessThan(pageCount);
    // Detection recycled that slot for later pages, but the file stays:
    // a preview named it in a manifest of its own.
    expect((await readdir(dir, {recursive: true})).filter((entry) => entry.endsWith(`${sep}page-1-150.png`))).toEqual(adopted);
}

export async function scenarioKeepsARasterItsSidecarIsReadingWhenTheSamePageIsRetainedAgain(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageCount = vi.fn(async () => 2);
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    // Preview and detection both reach page 1 while neither has retained
    // it yet, so both render it and both publish it under the same key.
    const bothRendering = Promise.withResolvers<undefined>();
    let coldRenders = 0;
    const originalRenderPage = deps.renderPage;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        if (args[2] === 1) {
            coldRenders += 1;
            if (coldRenders >= 2) {
                bothRendering.resolve(undefined);
            }
            await bothRendering.promise;
        }
        await originalRenderPage(...args);
    });
    // Neither sidecar opens its manifest until both rasters have been
    // published, which is exactly when one used to unlink the other's.
    const bothPublished = Promise.withResolvers<undefined>();
    let entered = 0;
    const readable: Record<string, boolean> = {};
    const originalSidecar = deps.runSidecar;
    const allExist = async (paths: readonly string[]) => {
        const found = await Promise.all(
            paths.map(async (path) => {
                try {
                    await stat(path);
                    return true;
                } catch {
                    return false;
                }
            }),
        );
        return found.every(Boolean);
    };
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{inputPath: string}>};
        const detecting = manifest.pages.length > 1;
        entered += 1;
        if (entered >= 2) {
            bothPublished.resolve(undefined);
        }
        await bothPublished.promise;
        readable[detecting ? 'detection' : 'preview'] = await allExist(manifest.pages.map((page) => page.inputPath));
        if (!detecting) {
            await originalSidecar(binary, manifestPath, signal, log, onProgress);
            return;
        }
        await writeDetectionMetadata(manifestPath);
        for (const pageNumber of [1, 2]) {
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages: 2,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();

    const previewed = previewOf(service, owner, request);
    const started = await service.detectAll(owner, detectionRequest);
    await previewed;
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));

    expect(coldRenders).toBe(2);
    expect(readable).toEqual({
        detection: true,
        preview: true,
    });
}

export async function scenarioProtectsPageReleaseAcrossOwnerClaimsAndHeldReads(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const readGate = Promise.withResolvers<Uint8Array>();
    const readStarted = Promise.withResolvers<undefined>();
    const sourceRead = deps.readFile!;
    async function delayedReadFile(path: string): Promise<Uint8Array>;
    async function delayedReadFile(path: string, encoding: 'utf8'): Promise<string>;
    async function delayedReadFile(path: string, encoding?: 'utf8') {
        if (encoding === undefined) {
            readStarted.resolve(undefined);
            await readGate.promise;
        }
        return encoding === 'utf8' ? sourceRead(path, 'utf8') : sourceRead(path);
    }
    deps.readFile = delayedReadFile;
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
    await retention.release(document, 'owner-1');
    const read = retention.read(document, 1, 150);
    await readStarted.promise;
    await retention.releaseRaster(document, 1, 150, 'owner-2');
    readGate.resolve(PNG);
    await expect(read).resolves.toBeNull();
    expect((await retention.retainedPaths(document, [1], 150)).size).toBe(0);

    await retention.release(document, 'owner-2');
    await retention.dispose();
    expect(existsSync(retained.path)).toBe(false);
}

export async function scenarioEvictsEachStagedRasterWhenItsOwnerIsTheOnlyHolder(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const document = await retention.openDocument(
        {
            sourcePdfPath: join(dir, 'source.pdf'),
            documentRevision: 'revision-1',
        },
        'detection-owner',
    );
    const pageCount = 300;
    for (let pageNumber = 1; pageNumber <= pageCount; pageNumber++) {
        const scratchPath = await retention.rasterScratchPath(document, pageNumber, 150);
        await writeFile(scratchPath, PNG);
        await retention.retain(
            {
                document,
                dpi: 150,
                height: 1,
                pageNumber,
                scratchPath,
                sizeBytes: PNG.byteLength,
                width: 1,
            },
            'detection-owner',
        );
        await retention.evictRaster(document, pageNumber, 150, 'detection-owner');
        expect((await retention.retainedPaths(document, [pageNumber], 150)).size).toBe(0);
    }
    expect(await readdir(await document.dir)).toEqual([]);
    await retention.release(document, 'detection-owner');
    await retention.dispose();
}

export async function scenarioProtectsDetectionClaimFromUnscopedInvalidation(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const sourcePdfPath = join(dir, 'source.pdf');
    const document = await retention.openDocument(
        {
            sourcePdfPath,
            documentRevision: 'revision-1',
        },
        'detection-owner',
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
        'detection-owner',
    );

    retention.invalidate(sourcePdfPath, 'revision-1');

    expect(document.removeWhenIdle).toBe(false);
    expect(retention.claimRaster(document, 1, 150, 'detection-owner')).toBe(true);
    await retention.releaseRaster(document, 1, 150, 'detection-owner');
    await retention.release(document, 'detection-owner');
    await retention.dispose();
    expect(existsSync(retained.path)).toBe(false);
}

export async function scenarioPreservesAnotherOwnersRasterWhenPublicationIsCanceled(): Promise<void> {
    const {dir, deps} = await previewDependencies();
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
    await expect(ownerOnePublication).rejects.toMatchObject({name: 'AbortError'});

    // The late publication fence is reclaimed after settlement. The same
    // owner identity can claim the current raster again through the public API.
    const recycledOwnerOne = await retention.openDocument(documentRequest, 'owner-1');
    expect(retention.claimRaster(recycledOwnerOne, 1, 150, 'owner-1')).toBe(true);
    await retention.releaseRaster(recycledOwnerOne, 1, 150, 'owner-1');
    await retention.release(recycledOwnerOne, 'owner-1');

    expect(existsSync(ownerOneScratch)).toBe(false);
    expect(existsSync(ownerTwoRaster.path)).toBe(true);
    expect(await retention.retainedPaths(ownerTwo, [1], 150)).toEqual(new Map([[1, ownerTwoRaster]]));
    expect(retention.claimRaster(ownerTwo, 1, 150, 'owner-2')).toBe(true);
    expect(await retention.readPath(ownerTwo, 1, 150)).toMatchObject({path: ownerTwoRaster.path});
    await expect(readFile(ownerTwoRaster.path)).resolves.toEqual(Buffer.from(PNG));

    await retention.releaseRaster(ownerTwo, 1, 150, 'owner-2');
    await retention.release(ownerTwo, 'owner-2');
    await retention.dispose();
    expect(existsSync(ownerTwoRaster.path)).toBe(false);
}

export async function scenarioRetiresSupersededDocumentsForSameSourcePath(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const sourcePdfPath = join(dir, 'source.pdf');
    const unpinned = await retention.openDocument(
        {
            sourcePdfPath,
            documentRevision: 'revision-1',
        },
        'owner-1',
    );
    await retention.release(unpinned, 'owner-1');

    const current = await retention.openDocument(
        {
            sourcePdfPath,
            documentRevision: 'revision-2',
        },
        'owner-2',
    );
    expect(unpinned.lifetime.signal.aborted).toBe(true);

    const pinned = await retention.openDocument(
        {
            sourcePdfPath,
            documentRevision: 'revision-3',
        },
        'owner-3',
    );
    const pinnedScratch = await retention.rasterScratchPath(pinned, 1, 150);
    await writeFile(pinnedScratch, PNG);
    const pinnedRaster = await retention.retain(
        {
            document: pinned,
            dpi: 150,
            height: 1,
            pageNumber: 1,
            scratchPath: pinnedScratch,
            sizeBytes: PNG.byteLength,
            width: 1,
        },
        'owner-3',
    );

    const replacement = await retention.openDocument(
        {
            sourcePdfPath,
            documentRevision: 'revision-4',
        },
        'owner-4',
    );
    expect(pinned.removeWhenIdle).toBe(true);
    expect(pinned.lifetime.signal.aborted).toBe(false);
    expect(existsSync(pinnedRaster.path)).toBe(true);

    await retention.release(pinned, 'owner-3');
    expect(pinned.lifetime.signal.aborted).toBe(true);
    await retention.release(current, 'owner-2');
    await retention.release(replacement, 'owner-4');
    await retention.dispose();
    expect(existsSync(pinnedRaster.path)).toBe(false);
}

async function scenarioReleasesClaimAfterExceptionalRetainedRead(mode: 'bytes' | 'metadata'): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const retention = scanCleanupRasterRetention(deps);
    const documentRequest = {
        sourcePdfPath: join(dir, 'source.pdf'),
        documentRevision: 'revision-1',
    };
    const ownerTwo = await retention.openDocument(documentRequest, 'owner-2');
    const scratchPath = await retention.rasterScratchPath(ownerTwo, 1, 150);
    await writeFile(scratchPath, PNG);
    const retained = await retention.retain(
        {
            document: ownerTwo,
            dpi: 150,
            height: 1,
            pageNumber: 1,
            scratchPath,
            sizeBytes: PNG.byteLength,
            width: 1,
        },
        'owner-2',
    );
    const ownerOne = await retention.openDocument(documentRequest, 'owner-1');
    const failure = new Error(`forced retained ${mode} read failure`);

    if (mode === 'bytes') {
        const sourceRead = deps.fileSystem?.readFile ?? deps.readFile;
        if (sourceRead === undefined) {
            throw new Error('fixture readFile is unavailable');
        }
        const readFile = sourceRead;
        async function throwingReadFile(path: string): Promise<Uint8Array>;
        async function throwingReadFile(path: string, encoding: 'utf8'): Promise<string>;
        async function throwingReadFile(path: string, encoding?: 'utf8') {
            if (path === retained.path && encoding === undefined) {
                throw failure;
            }
            return encoding === 'utf8' ? readFile(path, 'utf8') : readFile(path);
        }
        deps.readFile = throwingReadFile;
    } else {
        const sourceOpen = deps.open;
        if (sourceOpen === undefined) {
            throw new Error('fixture open is unavailable');
        }
        deps.open = async (path, flags) => {
            if (path === retained.path) {
                throw failure;
            }
            return sourceOpen(path, flags);
        };
    }

    const releaseEvents: string[] = [];
    const releaseRaster = retention.releaseRaster;
    retention.releaseRaster = async (...args: Parameters<typeof releaseRaster>) => {
        if (args[0] === ownerOne) {
            releaseEvents.push('raster');
        }
        return releaseRaster(...args);
    };
    const releaseDocument = retention.release;
    retention.release = async (...args: Parameters<typeof releaseDocument>) => {
        if (args[0] === ownerOne) {
            releaseEvents.push('document');
        }
        return releaseDocument(...args);
    };

    const exceptionalRead =
        mode === 'bytes'
            ? retention.materializeRawRaster(ownerOne, 1, new AbortController().signal, deps, 1, 150, undefined, 'owner-1')
            : retention.materializeRawRasterPath(ownerOne, 1, new AbortController().signal, deps, 1, 150, undefined, 'owner-1');
    await expect(exceptionalRead).rejects.toBe(failure);

    // The first failed materialization has settled its read lifecycle and
    // released its claim before the document release. Owner two can still
    // inspect and release the raster.
    await retention.release(ownerOne, 'owner-1');
    expect(releaseEvents).toEqual(['raster', 'document']);
    expect(await retention.retainedPaths(ownerTwo, [1], 150)).toEqual(new Map([[1, retained]]));
    expect(existsSync(retained.path)).toBe(true);
    await retention.releaseRaster(ownerTwo, 1, 150, 'owner-2');
    await retention.release(ownerTwo, 'owner-2');
    await retention.dispose();
    expect(existsSync(retained.path)).toBe(false);
}

export async function scenarioReleasesClaimAfterExceptionalRetainedByteRead(): Promise<void> {
    await scenarioReleasesClaimAfterExceptionalRetainedRead('bytes');
}

export async function scenarioReleasesClaimAfterExceptionalRetainedMetadataRead(): Promise<void> {
    await scenarioReleasesClaimAfterExceptionalRetainedRead('metadata');
}
describe('scanCleanupRasterRetentionTest', () => {
    it('settles every pending raster read when an evicted page is requested again before the batch flush', async () => {
        const {dir, deps} = await previewDependencies();
        const pages = Array.from({length: 96}, (_, index) => ({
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
            // Both consumers enter in one turn, before the scheduled batch
            // flush. Page 1 is already outside the completed-fact cache size.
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

    it('exposes its retention boundary as the live raw-raster owner', async () => {
        const owner = scanCleanupRasterRetention(defaultDependencies);
        expect(owner).toHaveProperty('retain');
        await expect(owner.dispose()).resolves.toBeUndefined();
    });

    it('invalidates retained rasters on paint policy change with unchanged source bytes under scan-cleanup-raster-v2, re-renders, and hits on subsequent read', async () => {
        const {SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE} = await import('@electron/features/scan-cleanup/scanCleanupPreviewShared');
        const {computeScanCleanupRasterRecipeDigest} = await import('@evb/scan-cleanup/core/conversionCheckpoint');
        expect(SCAN_CLEANUP_RASTER_RETENTION_NAMESPACE).toBe('scan-cleanup-raster-v2');

        const {dir, deps} = await previewDependencies();
        const sourcePdfPath = join(dir, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        let activePolicy = {
            intent: 'display' as const,
            annotations: 'disable' as const,
            layerPolicy: 'pdf-default' as const,
            channels: 3 as const,
            whiteRgb: [255, 255, 255] as const,
        };
        const digestForPolicy = (policy: typeof activePolicy) =>
            computeScanCleanupRasterRecipeDigest({
                recipeVersion: 2,
                policyVersion: 2,
                rasterProtocolVersion: 1,
                pdfjsVersion: '5.5.207',
                pdfjsAssetDigest: 'a'.repeat(64),
                rasterHostBundleDigest: 'b'.repeat(64),
                pageOpsWasmSha256: 'c'.repeat(64),
                paintPolicy: policy,
            });
        let renderCount = 0;
        deps.renderScanPage = vi.fn(async (req) => {
            renderCount += 1;
            await writeFile(req.outputPath, PNG);
            return {
                backend: 'host' as const,
                grid: 'cropbox' as const,
                box: {xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10},
                rotation: 0 as const,
                userUnit: 1,
                physicalDpi: req.physicalDpi,
                width: 1,
                height: 1,
                format: 'png' as const,
            };
        });
        deps.getRasterRecipeDigest = async () => digestForPolicy(activePolicy);

        const retention = scanCleanupRasterRetention(deps);
        try {
            // 1. Seed retained raster under policy A.
            const docA = await retention.openDocument({sourcePdfPath, documentRevision: 'rev-1'});
            await retention.materializeRawRasterPath(docA, 1, new AbortController().signal, deps, 1, 150, undefined, 'owner-a');
            expect(renderCount).toBe(1);
            // Second read with same policy A hits cache (no re-render).
            await retention.materializeRawRasterPath(docA, 1, new AbortController().signal, deps, 1, 150, undefined, 'owner-a');
            expect(renderCount).toBe(1);

            // 2. Change paint policy (annotations: 'enable') with UNCHANGED source bytes & revision -> real miss & re-render!
            activePolicy = {...activePolicy, annotations: 'enable' as unknown as 'disable'};
            const docB = await retention.openDocument({sourcePdfPath, documentRevision: 'rev-1'});
            expect(docB.rasterRecipeDigest).not.toBe(docA.rasterRecipeDigest);
            await retention.materializeRawRasterPath(docB, 1, new AbortController().signal, deps, 1, 150, undefined, 'owner-b');
            expect(renderCount).toBe(2);

            // 3. Subsequent read under policy B hits the newly seeded cache.
            await retention.materializeRawRasterPath(docB, 1, new AbortController().signal, deps, 1, 150, undefined, 'owner-b');
            expect(renderCount).toBe(2);
        } finally {
            await retention.dispose();
        }
    });
    const scenarios = [
        ['avoid reading path-only processing PNGs', scenarioDoesNotReadTheFullRetainedPNGWhenAProcessingRasterIsPathOnly],
        ['surface corrupt path-only rasters', scenarioSurfacesACorruptRetainedPathOnlyRasterWithoutSilentlyRerenderingIt],
        ['remove a canceled path-only raster', scenarioRemovesAPathOnlyRasterCanceledAfterRenderingAndBeforeRetention],
        ['preserve adopted rasters across slot release', scenarioNeverUnlinksAnAdoptedRasterHoweverOftenItsSlotIsGivenBack],
        ['read document geometry once per settings across previews', scenarioReadsDocumentGeometryOncePerSettingsAcrossPreviews],
        ['reject raster fact reads when the native probe fails', scenarioRejectsRasterFactReadsWhenTheNativeProbeFails],
        ['keep measured raster facts when the structure probe fails', scenarioKeepsMeasuredRasterFactsWhenTheStructureProbeFails],
        ['serve forked page-size reads', scenarioServesRasterPageReadsFromAForkedPageSizeStoreWithoutTouchingTheParentCursor],
        ['serialize cursor-only page reads', scenarioSerializesConcurrentRasterPageReadsOnACursorOnlyPageSizeStore],
        ['coalesce bounded native raster batches', scenarioCoalescesSerializedRasterFactsIntoBoundedNativeBatches],
        ['open bounded geometry without legacy arrays', scenarioOpensBoundedPageGeometryAndRasterFactsWithoutTheLegacyArrays],
        ['bound source-DPI measurements', scenarioBoundsSourceDPIMeasurementsWhilePreservingRecentPageValues],
        ['plan bounded matched previews', scenarioPlansABoundedMatchedPreviewFromChunkedGeometryAndPageRasterMetadata],
        ['coalesce fallback raster probes', scenarioCoalescesFallbackRasterProbesIntoBoundedStreamingWindows],
        ['isolate concurrent page windows', scenarioKeepsConcurrentRasterPageWindowsIsolatedForACursorOnlyPageSizeStore],
        ['use bounded geometry for a million-page preview', scenarioUsesBoundedGeometryWithoutTheLegacyArrayReaderForMillionPagePreviews],
        ['stop protecting forgotten adopted rasters', scenarioStopsProtectingAnAdoptedRasterOnceTheIndexHasForgottenIt],
        ['preserve a preview-adopted staged raster', scenarioKeepsAStagedRasterAPreviewAdoptedWhileDetectionRecyclesItsSlot],
        ['preserve a raster held by a sidecar', scenarioKeepsARasterItsSidecarIsReadingWhenTheSamePageIsRetainedAgain],
        ['protect page release across owner claims', scenarioProtectsPageReleaseAcrossOwnerClaimsAndHeldReads],
        ['protect a detection claim from unscoped invalidation', scenarioProtectsDetectionClaimFromUnscopedInvalidation],
        ['evict each staged raster when its owner is the only holder', scenarioEvictsEachStagedRasterWhenItsOwnerIsTheOnlyHolder],
        ['preserve another owner during canceled publication', scenarioPreservesAnotherOwnersRasterWhenPublicationIsCanceled],
        ['retire superseded documents for one source path', scenarioRetiresSupersededDocumentsForSameSourcePath],
        ['release claims after byte-read failure', scenarioReleasesClaimAfterExceptionalRetainedByteRead],
        ['release claims after metadata-read failure', scenarioReleasesClaimAfterExceptionalRetainedMetadataRead],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });
});
