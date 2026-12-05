import {describe, it, expect, afterEach, vi} from 'vitest';
import {scanCleanupPreviewLifecycle, type IScanCleanupPreviewService} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';
import {readdir, readFile, rm, stat, truncate, writeFile} from 'fs/promises';
import {existsSync} from 'fs';
import {join, sep} from 'path';
import {requireRequestId} from '@contracts/shared';
import {writeScanCleanupDetectionMetadata as writeDetectionMetadata} from '@tests/unit/electron/writeScanCleanupDetectionMetadata';
import type {IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {
    createScanCleanupPreviewTestContext,
    createScanCleanupPageRasterSource,
    detectionRequest,
    DOCUMENT_PAGE_SIZES,
    PNG,
    previewOf,
    request,
    SETTLED_SINGLE_LAYOUT_BY_PAGE,
    sender,
} from '@tests/unit/electron/scanCleanupPreviewHarness';

// pdftoppm rasterizes the same pixels whichever container it is asked for, so
// the fake renderers write one deterministic pattern in either format.
const dirs: string[] = [];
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
        ['surface corrupt path-only rasters', scenarioSurfacesACorruptRetainedPathOnlyRasterWithoutSilentlyRerenderingIt],
        ['remove a canceled path-only raster', scenarioRemovesAPathOnlyRasterCanceledAfterRenderingAndBeforeRetention],
        ['preserve adopted rasters across slot release', scenarioNeverUnlinksAnAdoptedRasterHoweverOftenItsSlotIsGivenBack],
        ['reject raster fact reads when the native probe fails', scenarioRejectsRasterFactReadsWhenTheNativeProbeFails],
        ['keep measured raster facts when the structure probe fails', scenarioKeepsMeasuredRasterFactsWhenTheStructureProbeFails],
        ['isolate concurrent page windows', scenarioKeepsConcurrentRasterPageWindowsIsolatedForACursorOnlyPageSizeStore],
        ['stop protecting forgotten adopted rasters', scenarioStopsProtectingAnAdoptedRasterOnceTheIndexHasForgottenIt],
        ['preserve a preview-adopted staged raster', scenarioKeepsAStagedRasterAPreviewAdoptedWhileDetectionRecyclesItsSlot],
        ['protect page release across owner claims', scenarioProtectsPageReleaseAcrossOwnerClaimsAndHeldReads],
        ['preserve another owner during canceled publication', scenarioPreservesAnotherOwnersRasterWhenPublicationIsCanceled],
        ['release claims after byte-read failure', scenarioReleasesClaimAfterExceptionalRetainedByteRead],
        ['release claims after metadata-read failure', scenarioReleasesClaimAfterExceptionalRetainedMetadataRead],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });
});
