import {describe, it, expect, vi, afterEach} from 'vitest';
import type * as TInputLimits from '@contracts/scan-cleanup/inputLimits';
import type {
    IScanCleanupDetectionResult,
    IScanCleanupOptions,
    IScanCleanupPlacementAnchorCalibrationRequest,
    IScanCleanupDetectionRequest,
    TScanCleanupDetectionJobState,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IScanCleanupDetectionResultStore} from '@evb/scan-cleanup/core/types';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createScanCleanupDetectionSignature} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {defaultDependencies, scanCleanupPreviewLifecycle} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import type {
    IScanCleanupDetectionSubscriber,
    IScanCleanupPreviewDependencies,
} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {scanCleanupDetectionOwner, type IScanCleanupDetectionOwner} from '@electron/features/scan-cleanup/scanCleanupDetectionLifecycle';
import {
    registerScanCleanupDetectionResultStore,
    claimScanCleanupDetectionResultStore,
    releaseScanCleanupDetectionResultStoreOwner,
} from '@electron/features/scan-cleanup/detectionResultStoreRegistry';
import {link, readdir, readFile, rm, stat, truncate, writeFile} from 'fs/promises';
import {join, normalize, sep} from 'path';
import {writeScanCleanupDetectionMetadata as writeDetectionMetadata} from '@tests/unit/electron/writeScanCleanupDetectionMetadata';
import type {IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {resolveScanCleanupPreviewRasterAdmissionPolicy as resolveScanCleanupRasterAdmissionPolicy} from '@electron/features/scan-cleanup/scanCleanupPreviewPolicy';
import {SCAN_CLEANUP_PLATFORM_FEATURE} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {
    createScanCleanupPreviewTestContext,
    DOCUMENT_PAGE_SIZES,
    lifecycleSender,
    PNG,
    pngWithDimensions,
    previewOf,
    request,
    detectionRequest,
    documentPrior,
    sender,
} from '@tests/unit/electron/scanCleanupPreviewHarness';
import {createStableJobBrokerOwnerId, mainJobBroker} from '@electron/resources/jobBroker';
import {atomicReplace} from '@electron/utils/atomicReplace';
import {SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@contracts/scan-cleanup/inputLimits';

// Streaming starts above one batch, so the xlarge case needs batch + 1 pages.
// The product batch is 1,024 pages, which made that case about 5,000 small
// file operations. A 320-page batch still exceeds the 256-page renderer result
// window, which is what the case bounds, at a third of the work.
vi.mock('@contracts/scan-cleanup/inputLimits', async (importOriginal) => ({
    ...(await importOriginal<typeof TInputLimits>()),
    SCAN_CLEANUP_STREAMING_BATCH_PAGES: 320,
}));

function createDetectionScenarioOwner(deps: IScanCleanupPreviewDependencies): IScanCleanupDetectionOwner {
    const retention = scanCleanupRasterRetention(deps);
    const owner = scanCleanupDetectionOwner(deps, retention);
    return {
        ...owner,
        async dispose() {
            await owner.dispose();
            await retention.dispose();
        },
    };
}

async function retainedRasterCount(dir: string) {
    const entries = await readdir(dir, {recursive: true});
    return entries.filter((entry) => entry.split(sep)[0]?.startsWith('scan-cleanup-rasters-') === true && entry.endsWith('.png')).length;
}

const dirs: string[] = [];

async function previewDependencies() {
    return createScanCleanupPreviewTestContext(dirs);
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

export async function scenarioPublishesProvisionalPageResultsBeforeDocumentReconciliationCompletes(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const remainingRasters = Promise.withResolvers<undefined>();
    // Analysis starts as soon as the first page image exists, so every render
    // is held to observe the state before any page has been read.
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        await remainingRasters.promise;
        await originalRenderPage(...args);
    });
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    const analysisEntered = Promise.withResolvers<undefined>();
    const remainingAnalysis = Promise.withResolvers<undefined>();
    const reconciliationEntered = Promise.withResolvers<undefined>();
    const finishReconciliation = Promise.withResolvers<undefined>();
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        await onProgress({
            stage: 'page-analyzed',
            completedPages: 1,
            totalPages: 3,
            pageNumber: 1,
            classification: 'single-uncut-page',
            confidence: 0.8,
            reconciled: false,
        });
        analysisEntered.resolve(undefined);
        await remainingAnalysis.promise;
        for (const pageNumber of [2, 3]) {
            await onProgress({
                stage: 'page-analyzed',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.8,
                reconciled: false,
            });
        }
        const {pages} = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
        const metadataPath = pages[0]!.pageMetadataPath;
        const metadata = JSON.parse(await readFile(metadataPath, 'utf8')) as {outputs: Array<{contentBox: {xPx: number}}>};
        metadata.outputs[0]!.contentBox.xPx = 8;
        await writeFile(metadataPath, JSON.stringify(metadata));
        for (const pageNumber of [1, 2, 3]) {
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
        reconciliationEntered.resolve(undefined);
        await finishReconciliation.promise;
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const completed = Promise.withResolvers<undefined>();
    owner.send.mockImplementation((channel: string, state: {status?: string}) => {
        if (channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState && state.status === 'completed') {
            completed.resolve(undefined);
        }
    });
    const started = await service.detectAll(owner, detectionRequest);
    service.subscribeDetectionJob(owner, started.jobId, detectionRequest);

    await vi.waitFor(() =>
        expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.progress).toMatchObject({
            stage: 'rasterizing',
            completedUnits: 0,
            totalUnits: 3,
        }),
    );
    expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.results).toEqual([]);

    remainingRasters.resolve(undefined);
    await analysisEntered.promise;
    await vi.waitFor(() =>
        expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.progress).toMatchObject({
            stage: 'detecting',
            completedUnits: 1,
            totalUnits: 3,
        }),
    );
    const analyzing = service.getDetectionJobState(owner, started.jobId, detectionRequest);
    expect(analyzing?.results).toEqual([
        expect.objectContaining({
            pageNumber: 1,
            classification: 'single-uncut-page',
            confidence: 0.8,
            reconciled: false,
        }),
    ]);
    const previewRequest = await service.resolvePreviewPagePlan(owner, {
        ...request,
        pageNumber: requirePageNumber(1),
    });
    expect(previewRequest.pagePlanEvidence).toEqual(analyzing?.results[0]?.pagePlanEvidence);
    expect(previewRequest.pagePlanEvidence?.outputs.full?.contentBox).toEqual({
        xNormalized: 0.05,
        yNormalized: 0.03,
        widthNormalized: 0.95 - 0.05,
        heightNormalized: 0.94,
        rotationDegrees: 0,
    });

    remainingAnalysis.resolve(undefined);
    await reconciliationEntered.promise;
    const reconciledPreview = await service.resolvePreviewPagePlan(owner, previewRequest);
    expect(reconciledPreview.pagePlanEvidence?.outputs.full?.contentBox?.xNormalized).toBe(0.08);

    await vi.waitFor(() =>
        expect(
            owner.send.mock.calls
                .filter(([channel]) => channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState)
                .map(([_channel, state]) => state as TScanCleanupDetectionJobState | null)
                .flatMap((state) => state?.results ?? [])
                .filter((result) => result.pageNumber === 1)
                .map((result) => result.confidence),
        ).toContain(0.9),
    );
    finishReconciliation.resolve(undefined);
    await completed.promise;
    expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)).toMatchObject({
        status: 'completed',
        progress: {
            stage: 'detecting',
            completedUnits: 3,
            totalUnits: 3,
        },
        results: [{pageNumber: 1}, {pageNumber: 2}, {pageNumber: 3}],
    });
    const streamedPageOneRevisions = owner.send.mock.calls
        .filter(([channel]) => channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState)
        .map(([_channel, state]) => state as TScanCleanupDetectionJobState | null)
        .flatMap((state) => state?.results ?? [])
        .filter((result) => result.pageNumber === 1)
        .map((result) => result.confidence);
    expect(streamedPageOneRevisions).toContain(0.9);
}

export async function scenarioStagesEveryReplayableDetectionRasterBeforeNativeAnalysisBegins(): Promise<void> {
    const {deps} = await previewDependencies();
    const firstRasterStarted = Promise.withResolvers<undefined>();
    const remainingRasters = Promise.withResolvers<undefined>();
    const rasterOutputPaths = new Map<number, string>();
    const deliveredPageNumbers: number[] = [];
    let activeRasterizers = 0;
    let peakActiveRasterizers = 0;
    deps.renderPage = vi.fn(async (_paths, _log, pageNumber, _source, outputPath) => {
        activeRasterizers += 1;
        peakActiveRasterizers = Math.max(peakActiveRasterizers, activeRasterizers);
        rasterOutputPaths.set(pageNumber, outputPath);
        try {
            if (pageNumber === 1) {
                await writeFile(outputPath, pngWithDimensions(1, 1));
                firstRasterStarted.resolve(undefined);
                return;
            }
            await remainingRasters.promise;
            await writeFile(outputPath, pngWithDimensions(1, 1));
        } finally {
            activeRasterizers -= 1;
        }
    });
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    let analysisFields: Array<{
        analysisInputPath: string | undefined;
        analysisDpi: number | undefined;
    }> = [];
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await firstRasterStarted.promise;
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                analysisInputPath?: string;
                analysisDpi?: number;
                inputPath: string;
                sourcePageIndex: number;
            }>;
        };
        analysisFields = manifest.pages.map(({analysisInputPath, analysisDpi}) => ({
            analysisInputPath,
            analysisDpi,
        }));
        await writeDetectionMetadata(manifestPath);
        const waitForDelivery = async (page: (typeof manifest.pages)[number]) => {
            await vi.waitFor(async () => {
                const bytes = await readFile(page.inputPath);
                expect(bytes.byteLength).toBeGreaterThan(0);
            });
            deliveredPageNumbers.push(page.sourcePageIndex + 1);
        };
        await waitForDelivery(manifest.pages[0]!);
        await onProgress({
            stage: 'page-analyzed',
            completedPages: 1,
            totalPages: 3,
            pageNumber: 1,
            classification: 'single-uncut-page',
            confidence: 0.8,
            reconciled: false,
        });
        await remainingRasters.promise;
        for (const pageNumber of [2, 3]) {
            await waitForDelivery(manifest.pages[pageNumber - 1]!);
            await onProgress({
                stage: 'page-analyzed',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.8,
                reconciled: false,
            });
        }
        for (const pageNumber of [1, 2, 3]) {
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    remainingRasters.resolve(undefined);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));
    expect(peakActiveRasterizers).toBeGreaterThan(1);
    expect(deps.renderPage).toHaveBeenCalledTimes(3);
    expect(deliveredPageNumbers).toEqual([1, 2, 3]);
    expect(rasterOutputPaths.size).toBe(3);
    expect(analysisFields).toHaveLength(3);
    expect(analysisFields.every((page) => page.analysisInputPath === undefined && page.analysisDpi === undefined)).toBe(true);
}

export async function scenarioRemovesTemporaryDetectionRasterPathsWhenNativeAnalysisFails(): Promise<void> {
    const {deps} = await previewDependencies();
    const stagedPaths: string[] = [];
    deps.renderPage = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
        stagedPaths.push(outputPath);
        await writeFile(outputPath, pngWithDimensions(1, 1));
    });
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    deps.runSidecar = vi.fn(async () => {
        await vi.waitFor(() => expect(stagedPaths.length).toBeGreaterThan(0));
        throw new Error('native consumer failed');
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('failed'));
    await Promise.all(
        stagedPaths.map(async (path) => {
            await expect(stat(path)).rejects.toMatchObject({code: 'ENOENT'});
        }),
    );
}

export async function scenarioDoesNotHangWhenDetectionAbortsDuringNativeAnalysis(): Promise<void> {
    const {deps} = await previewDependencies();
    const sidecarEntered = Promise.withResolvers<undefined>();
    const rasterFinished = Promise.withResolvers<undefined>();
    deps.renderPage = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
        await writeFile(outputPath, pngWithDimensions(1, 1));
        rasterFinished.resolve(undefined);
    });
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    deps.runSidecar = vi.fn(async (_binary, _manifestPath, signal) => {
        sidecarEntered.resolve(undefined);
        await new Promise<void>((_resolve, reject) => {
            const onAbort = () => {
                signal.removeEventListener('abort', onAbort);
                reject(signal.reason);
            };
            signal.addEventListener('abort', onAbort, {once: true});
            if (signal.aborted) {
                onAbort();
            }
        });
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    await sidecarEntered.promise;
    await rasterFinished.promise;
    await new Promise<void>((resolve) => setImmediate(resolve));
    expect(service.cancelDetection(owner, started.jobId, detectionRequest)).toBe(true);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('canceled'));
    const stagedPath = vi.mocked(deps.renderPage).mock.calls[0]?.[4];
    expect(stagedPath).toBeDefined();
    await expect(stat(stagedPath!)).rejects.toMatchObject({code: 'ENOENT'});
}

export async function scenarioReconcilesEveryDetectionClassificationAgainstTheWholeDocumentNotAWindowOfIt(): Promise<void> {
    const {deps} = await previewDependencies();
    const totalPages = 8;
    deps.getPageCount = vi.fn(async () => totalPages);
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    // Stands in for reconcile_classification_batch: the cluster consensus a
    // page is judged against, and the cutter the sidecar then publishes, are
    // derived from the pages that share its manifest.
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                sourcePageIndex: number;
                pageMetadataPath: string;
            }>;
        };
        await writeDetectionMetadata(manifestPath, () => ({cutterXPx: 8}));
        const reconciledPages = manifest.pages.map((page) => page.sourcePageIndex + 1);
        const clusterAgreement = reconciledPages.length / totalPages;
        const cutterXPx = Math.max(...reconciledPages);
        for (const [index, pageNumber] of reconciledPages.entries()) {
            await onProgress({
                stage: 'page-complete',
                completedPages: index + 1,
                totalPages: reconciledPages.length,
                pageNumber,
                classification: 'two-page-spread',
                confidence: 0.9,
                cutterXPx,
                clusterAgreement,
                documentPrior: {
                    ...documentPrior,
                    agreementStrength: clusterAgreement,
                },
            });
        }
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));

    const results = service.getDetectionJobState(owner, started.jobId, detectionRequest)?.results ?? [];
    expect(results.map((result) => result.pageNumber)).toEqual(Array.from({length: totalPages}, (_value, index) => index + 1));
    expect([...new Set(results.map((result) => result.clusterAgreement))]).toEqual([1]);
    expect([...new Set(results.map((result) => result.cutterXPx))]).toEqual([totalPages]);
    expect([...new Set(results.map((result) => result.documentPrior?.agreementStrength))]).toEqual([1]);
}

export async function scenarioRasterizesDetectionPagesStraightToDiskInsteadOfBufferingThem(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    deps.renderPage = vi.fn(async (_paths, _log, _page, _source, outputPath) => {
        await writeFile(outputPath, pngWithDimensions(883, 1335));
        // Sparse padding well past what the preview path is willing to hold
        // in memory: detection must never read a rendered page back.
        await truncate(outputPath, 48 * 1024 * 1024);
    });
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        for (const pageNumber of [1, 2, 3]) {
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));
    expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.results).toHaveLength(3);
}

export async function scenarioAnalyzesEveryPageOnTheCanonicalGridFinalRenderingUses(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageSizes = vi.fn(async () =>
        DOCUMENT_PAGE_SIZES.map((page, index) => {
            const sourceDpi = [100, 300, 150][index]!;
            return {
                ...page,
                dominantImageWidthPx: Math.round((page.widthPoints / 72) * sourceDpi),
                dominantImageHeightPx: Math.round((page.heightPoints / 72) * sourceDpi),
                dominantImageWidthPoints: page.widthPoints,
                dominantImageHeightPoints: page.heightPoints,
            };
        }),
    );
    const renderedDpiByPage = new Map<number, number>();
    deps.renderPage = vi.fn(async (_paths, _log, pageNumber, _source, outputPath, dpi) => {
        renderedDpiByPage.set(pageNumber, dpi);
        await writeFile(`${outputPath.replace(/\.png$/u, '')}.png`, PNG);
    });
    let manifestDpiByPage = new Map<
        number,
        {
            dpi: number;
            sourceDpi: number;
            hasSeparateCanonicalInput: boolean;
        }
    >();
    const hasSeparateCanonicalInput = (page: {inputPath: string; analysisInputPath?: string; analysisDpi?: number}): boolean =>
        page.analysisInputPath !== undefined &&
        page.analysisDpi !== undefined &&
        normalize(page.analysisInputPath) !== normalize(page.inputPath);
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                options: {
                    dpi: number;
                    sourceDpi: number;
                };
                analysisInputPath?: string;
                analysisDpi?: number;
                inputPath: string;
                sourcePageIndex: number;
            }>;
        };
        manifestDpiByPage = new Map(
            manifest.pages.map((page) => [
                page.sourcePageIndex + 1,
                {
                    dpi: page.options.dpi,
                    sourceDpi: page.options.sourceDpi,
                    hasSeparateCanonicalInput: hasSeparateCanonicalInput(page),
                },
            ]),
        );
        await writeDetectionMetadata(manifestPath);
        for (const pageNumber of [1, 2, 3]) {
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });

    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));

    // The canonical grid is 150 DPI, never finer than the page's own scan:
    // the 100-DPI page is analyzed on its own pixels, as final rendering does.
    expect(Object.fromEntries(renderedDpiByPage)).toEqual({
        1: 100,
        2: 150,
        3: 150,
    });
    expect(Object.fromEntries(manifestDpiByPage)).toEqual({
        1: {
            dpi: 100,
            sourceDpi: 100,
            hasSeparateCanonicalInput: false,
        },
        2: {
            dpi: 150,
            sourceDpi: 300,
            hasSeparateCanonicalInput: false,
        },
        3: {
            dpi: 150,
            sourceDpi: 150,
            hasSeparateCanonicalInput: false,
        },
    });
}

export async function scenarioPreviewsAPageDetectionRasterizedWithoutARendererAndWithoutASecondPageCount(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        for (const pageNumber of [1, 2, 3]) {
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages: 3,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));
    expect(deps.renderPage).toHaveBeenCalledTimes(3);
    expect(deps.getPageCount).toHaveBeenCalledOnce();

    const pageRequest = (pageNumber: number, documentRevision = request.documentRevision) => ({
        ...request,
        documentRevision,
        pageNumber: requirePageNumber(pageNumber),
    });
    for (const pageNumber of [1, 2, 3]) {
        await expect(previewOf(service, sender(), pageRequest(pageNumber))).resolves.toMatchObject({
            pageNumber,
            totalPages: 3,
            rawWidthPx: 1,
            rawHeightPx: 1,
        });
    }
    // Detection and final Auto analysis share the 150-DPI evidence scale,
    // so the retained detection rasters are also the visible previews.
    expect(deps.renderPage).toHaveBeenCalledTimes(3);
    expect(deps.getPageCount).toHaveBeenCalledOnce();

    await previewOf(service, sender(), pageRequest(1, 'revision-2'));
    expect(deps.renderPage).toHaveBeenCalledTimes(4);
    expect(deps.getPageCount).toHaveBeenCalledTimes(2);

    service.cancel(sender(), {
        ...request,
        documentRevision: 'revision-2',
    });
    await vi.waitFor(async () => expect(await retainedRasterCount(dir)).toBe(0));
}

export async function scenarioStreamsABrokeredDetectAllLifecycleAndHandsItsRastersToLaterPreviewRequests(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalSidecar = deps.runSidecar;
    const originalRenderPage = deps.renderPage;
    const rasterGate = Promise.withResolvers<undefined>();
    let detectionRastersEntered = 0;
    let activeRasters = 0;
    let peakRasters = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        activeRasters += 1;
        peakRasters = Math.max(peakRasters, activeRasters);
        try {
            if (args[2] > 1) {
                detectionRastersEntered += 1;
                if (detectionRastersEntered === 2) {
                    rasterGate.resolve(undefined);
                }
                await rasterGate.promise;
            }
            await originalRenderPage(...args);
        } finally {
            activeRasters -= 1;
        }
    });
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    let analysisManifest: {
        analysisPurpose: string | undefined;
        pageDpis: number[];
        outputsAreEmpty: boolean;
        secondPageLayout: string | undefined;
    } | null = null;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            operation?: string;
            analysisPurpose?: string;
            pages: Array<{
                sourcePageIndex: number;
                options: {
                    dpi: number;
                    layout: string;
                };
                outputs?: unknown;
            }>;
        };
        if (manifest.operation !== 'analyze') {
            await originalSidecar(binary, manifestPath, signal, log, onProgress);
            return;
        }
        await writeDetectionMetadata(manifestPath, (pageNumber) => ({
            layoutClassification: pageNumber <= 2 ? 'two-page-spread' : 'single-uncut-page',
            cutterXPx: pageNumber <= 2 ? 0.5 : null,
        }));
        analysisManifest = {
            analysisPurpose: manifest.analysisPurpose,
            pageDpis: manifest.pages.map((page) => page.options.dpi),
            outputsAreEmpty: manifest.pages.every((page) => Array.isArray(page.outputs) && page.outputs.length === 0),
            secondPageLayout: manifest.pages[1]?.options.layout,
        };
        for (const page of manifest.pages) {
            const spread = page.sourcePageIndex <= 1;
            const nativeProgress = {
                stage: 'page-complete',
                completedPages: page.sourcePageIndex + 1,
                pageNumber: page.sourcePageIndex + 1,
                totalPages: manifest.pages.length,
                classification: spread ? 'two-page-spread' : 'single-uncut-page',
                confidence: page.sourcePageIndex === 0 ? 0.86 : page.sourcePageIndex === 1 ? 1 : 0.95,
                ...(spread ? {cutterXPx: 0.5} : {}),
                tier1Verdict: page.sourcePageIndex === 0 ? 'single-uncut-page' : spread ? 'two-page-spread' : 'single-uncut-page',
                reconciled: page.sourcePageIndex === 0,
                clusterAgreement: page.sourcePageIndex === 1 ? 0 : 0.8,
                ...(page.sourcePageIndex === 1 ? {} : {documentPrior}),
                ...(page.sourcePageIndex === 0
                    ? {
                          textAxis: {
                              sideways: true,
                              confidence: 0.98,
                          },
                      }
                    : {}),
            } as const;
            await onProgress(nativeProgress);
        }
    });
    const service = scanCleanupPreviewLifecycle(deps);
    await previewOf(service, sender(), request);
    const started = await service.detectAll(sender(), {
        ...detectionRequest,
        options: {
            ...detectionRequest.options,
            pageOverrides: {
                '2': {
                    rotationDegrees: 0,
                    layoutOverride: 'spread',
                    excluded: false,
                    manualSplit: null,
                },
            },
        },
    });
    await vi.waitFor(() => expect(service.getDetectionJobState(sender(), started.jobId, request)?.status).toBe('completed'));

    expect(analysisManifest).toEqual({
        analysisPurpose: 'page-plan',
        pageDpis: [150, 150, 150],
        outputsAreEmpty: true,
        secondPageLayout: 'force-two-page',
    });
    const state = service.getDetectionJobState(sender(), started.jobId, request);
    expect(state).toMatchObject({
        status: 'completed',
        progress: {
            stage: 'detecting',
            completedUnits: 3,
            totalUnits: 3,
            percent: 100,
            completedPageNumbers: [1, 2, 3],
        },
        results: [
            {
                pageNumber: 1,
                classification: 'two-page-spread',
                confidence: 0.86,
                cutterXPx: 0.5,
                tier1Verdict: 'single-uncut-page',
                reconciled: true,
                clusterAgreement: 0.8,
                documentPrior,
                textAxis: {
                    sideways: true,
                    confidence: 0.98,
                },
            },
            {
                pageNumber: 2,
                classification: 'two-page-spread',
                confidence: 1,
                cutterXPx: 0.5,
                tier1Verdict: 'two-page-spread',
                reconciled: false,
                clusterAgreement: 0,
                documentPrior: null,
            },
            {
                pageNumber: 3,
                classification: 'single-uncut-page',
                confidence: 0.95,
                cutterXPx: null,
                tier1Verdict: 'single-uncut-page',
                reconciled: false,
                clusterAgreement: 0.8,
                documentPrior,
            },
        ],
    });
    expect(deps.runWithDetectionLease).toHaveBeenCalledWith(
        'scan-cleanup:1:preview-owner',
        expect.any(AbortSignal),
        expect.objectContaining({rasterConcurrency: 4}),
        expect.objectContaining({outputMode: 'bw'}),
        expect.any(Function),
    );
    // The visible page-1 raster is reused by 150-DPI detection; only pages
    // 2 and 3 need additional renders.
    expect(deps.renderPage).toHaveBeenCalledTimes(3);
    expect(peakRasters).toBe(2);

    await previewOf(service, sender(), {
        ...request,
        pageNumber: requirePageNumber(2),
    });
    await previewOf(service, sender(), request);
    expect(deps.renderPage).toHaveBeenCalledTimes(3);
}

export async function scenarioRasterizesDetectionPagesAsWideAsThe11CoreHostAllowsAndLeasesThatWidth(): Promise<void> {
    const {deps} = await previewDependencies();
    const acquire = vi.fn((_ownerId, _signal, _policy, _options, work: () => Promise<unknown>) => work());
    deps.runWithDetectionLease = acquire as NonNullable<IScanCleanupPreviewDependencies['runWithDetectionLease']>;
    deps.getPageCount = vi.fn(async () => 8);
    const originalRenderPage = deps.renderPage;
    const rasterBatchReady = Promise.withResolvers<undefined>();
    let startedRasters = 0;
    let activeRasters = 0;
    let peakRasters = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        startedRasters += 1;
        if (startedRasters === resolveScanCleanupRasterAdmissionPolicy(mainJobBroker.getSnapshot().capacity).rasterConcurrency) {
            rasterBatchReady.resolve(undefined);
        }
        activeRasters += 1;
        peakRasters = Math.max(peakRasters, activeRasters);
        try {
            await rasterBatchReady.promise;
            await originalRenderPage(...args);
        } finally {
            activeRasters -= 1;
        }
    });
    deps.runSidecar = vi.fn(async () => {
        throw new Error('detection stopped once every page was rasterized');
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('failed'));
    expect(deps.renderPage).toHaveBeenCalledTimes(8);
    const policy = resolveScanCleanupRasterAdmissionPolicy(mainJobBroker.getSnapshot().capacity);
    expect(peakRasters).toBe(policy.rasterConcurrency);
    expect(acquire).toHaveBeenCalledWith(
        'scan-cleanup:1:preview-owner',
        expect.any(AbortSignal),
        expect.objectContaining({rasterConcurrency: policy.rasterConcurrency}),
        expect.objectContaining({outputMode: 'bw'}),
        expect.any(Function),
    );
}

export async function scenarioIncludesTheClassifierSidecarInStreamingDetectionAdmission(): Promise<void> {
    const {deps} = await previewDependencies();
    const acquire = vi.fn((_ownerId, _signal, _policy, _options, work: () => Promise<unknown>) => work());
    deps.runWithDetectionLease = acquire as NonNullable<IScanCleanupPreviewDependencies['runWithDetectionLease']>;
    deps.runSidecar = vi.fn(async () => {
        throw new Error('stop after non-streaming admission');
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('failed'));
    const policy = resolveScanCleanupRasterAdmissionPolicy(mainJobBroker.getSnapshot().capacity);
    expect(acquire).toHaveBeenCalledWith(
        'scan-cleanup:1:preview-owner',
        expect.any(AbortSignal),
        expect.objectContaining({rasterConcurrency: policy.rasterConcurrency}),
        expect.objectContaining({outputMode: 'bw'}),
        expect.any(Function),
    );
}

export async function scenarioStreamsEveryDetectionClassificationToTheSubscriberExactlyOnce(): Promise<void> {
    const {deps} = await previewDependencies();
    const totalPages = 40;
    deps.getPageCount = vi.fn(async () => totalPages);
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    const batches = [
        {
            lastPage: 20,
            entered: Promise.withResolvers<undefined>(),
            released: Promise.withResolvers<undefined>(),
        },
        {
            lastPage: 30,
            entered: Promise.withResolvers<undefined>(),
            released: Promise.withResolvers<undefined>(),
        },
        {
            lastPage: totalPages,
            entered: Promise.withResolvers<undefined>(),
            released: Promise.withResolvers<undefined>(),
        },
    ];
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        const analyzePage = async (pageNumber: number) => {
            await onProgress({
                stage: 'page-analyzed',
                completedPages: pageNumber,
                totalPages,
                pageNumber,
            });
            await onProgress({
                stage: 'page-complete',
                completedPages: pageNumber,
                totalPages,
                pageNumber,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        };
        let nextPage = 1;
        for (const batch of batches) {
            for (; nextPage <= batch.lastPage; nextPage += 1) {
                await analyzePage(nextPage);
            }
            batch.entered.resolve(undefined);
            await batch.released.promise;
        }
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const streamedStates = () =>
        owner.send.mock.calls
            .filter(([channel]) => channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState)
            .map(([_channel, state]) => state as TScanCleanupDetectionJobState);
    const started = await service.detectAll(owner, detectionRequest);
    service.subscribeDetectionJob(owner, started.jobId, detectionRequest);

    for (const batch of batches) {
        await batch.entered.promise;
        await vi.waitFor(() => expect(streamedStates().flatMap((state) => state.results)).toHaveLength(batch.lastPage));
        batch.released.resolve(undefined);
    }
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));

    const streamed = streamedStates();
    const streamedPages = streamed
        .filter((state) => state.status !== 'completed')
        .flatMap((state) => state.results.map((result) => result.pageNumber));
    const rankedPhases = streamed.map((state) => ['queued', 'rasterizing', 'detecting'].indexOf(state.progress.stage));

    // Every classification reaches the renderer once: nothing is replayed
    // while the job runs, nothing is dropped by coalescing.
    expect(streamedPages).toEqual(Array.from({length: totalPages}, (_, index) => index + 1));
    expect(streamed.length).toBeLessThan(totalPages);
    expect(rankedPhases).toEqual([...rankedPhases].sort((left, right) => left - right));
    expect(streamed.at(-1)).toMatchObject({
        status: 'completed',
        progress: {
            completedUnits: totalPages,
            totalUnits: totalPages,
        },
    });
    expect(streamed.at(-1)?.results).toHaveLength(totalPages);
}

export async function scenarioKeepsXlargeDetectionEventPayloadsWithinTheRendererPageWindow(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const totalPages = SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1;
    // The raster bytes are identical. Reuse immutable fixtures rather than
    // rewriting a PNG per page on NTFS; multiple seeds leave room for retention links.
    const rasterFixtures = [0, 1, 2, 3].map((index) => join(dir, `fixture-${index}.png`));
    await Promise.all(rasterFixtures.map((path) => writeFile(path, PNG)));
    deps.renderPage = vi.fn(async (_paths, _log, pageNumber, _source, outputPath) => {
        await link(rasterFixtures[pageNumber % rasterFixtures.length]!, outputPath);
    });
    const pageSize = (pageNumber: number) => ({
        ...DOCUMENT_PAGE_SIZES[0]!,
        pageNumber,
    });
    const store: IPdfPageSizeStore = {
        pageCount: totalPages,
        getPage: vi.fn(async (pageNumber) => pageSize(pageNumber)),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) =>
            Array.from({length: lastPageNumberExclusive - firstPageNumber}, (_unused, index) => pageSize(firstPageNumber + index)),
        ),
        forEachChunk: vi.fn(async (onChunk) => {
            for (let firstPageNumber = 1; firstPageNumber <= totalPages; firstPageNumber += SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
                const pages = await store.readRange(
                    firstPageNumber,
                    Math.min(totalPages + 1, firstPageNumber + SCAN_CLEANUP_STREAMING_BATCH_PAGES),
                );
                await onChunk({
                    pageCount: totalPages,
                    chunkIndex: Math.floor((firstPageNumber - 1) / SCAN_CLEANUP_STREAMING_BATCH_PAGES),
                    firstPageNumber,
                    offset: 0,
                    byteLength: 0,
                    pages,
                });
            }
        }),
        close: vi.fn(async () => undefined),
    };
    deps.getPageCount = vi.fn(async () => totalPages);
    deps.getPageSizeStore = vi.fn(() => store);
    deps.getPageSizes = vi.fn(async () => {
        throw new Error('xlarge detection must use the bounded page-size store');
    });
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    const firstBatchPublished = Promise.withResolvers<undefined>();
    const releaseFirstBatch = Promise.withResolvers<undefined>();
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{sourcePageIndex: number}>};
        for (const [index] of manifest.pages.entries()) {
            await onProgress({
                stage: 'page-complete',
                completedPages: index + 1,
                totalPages: manifest.pages.length,
                pageNumber: index + 1,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
        if (manifest.pages.length === SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
            firstBatchPublished.resolve(undefined);
            await releaseFirstBatch.promise;
        }
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);
    service.subscribeDetectionJob(owner, started.jobId, detectionRequest);

    await firstBatchPublished.promise;
    try {
        const resolved = await service.resolvePreviewPagePlan(owner, {
            ...request,
            pageNumber: requirePageNumber(1),
        });
        expect(resolved.pagePlanEvidence?.outputs.full?.contentBox).toEqual({
            xNormalized: 0.05,
            yNormalized: 0.03,
            widthNormalized: 0.95 - 0.05,
            heightNormalized: 0.94,
            rotationDegrees: 0,
        });

        for (const state of [
            service.getDetectionJobState(owner, started.jobId, detectionRequest),
            service.subscribeDetectionJob(owner, started.jobId, detectionRequest),
        ]) {
            expect(state?.results.length).toBeLessThanOrEqual(256);
            expect(state?.progress.completedPageNumbers).toEqual([]);
            expect(state?.progress.completedPageNumbersTruncated).toBe(true);
            expect(state?.results).toEqual(
                expect.not.arrayContaining([
                    expect.objectContaining({sourcePageMetadata: expect.anything()}),
                    expect.objectContaining({splitDiagnostics: expect.anything()}),
                ]),
            );
        }
    } finally {
        releaseFirstBatch.resolve(undefined);
    }
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'), {
        timeout: 30_000,
    });
    const xlargeStates = owner.send.mock.calls
        .filter(([channel]) => channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState)
        .map(([_channel, state]) => state as TScanCleanupDetectionJobState)
        .filter((state) => state.progress.totalUnits === totalPages);

    expect(xlargeStates.length).toBeGreaterThan(0);
    expect(xlargeStates.at(-1)?.status).toBe('completed');
    expect(Math.max(...xlargeStates.map((state) => state.results.length))).toBeLessThanOrEqual(256);
    expect(xlargeStates.every((state) => state.progress.completedPageNumbers?.length === 0)).toBe(true);
    expect(xlargeStates.every((state) => state.progress.completedPageNumbersTruncated === true)).toBe(true);
    const resolved = await service.resolvePreviewPagePlan(owner, {
        ...request,
        pageNumber: requirePageNumber(1),
    });
    expect(resolved.pagePlanEvidence?.outputs.full?.contentBox?.xNormalized).toBe(0.05);
    expect(xlargeStates.every((state) => Buffer.byteLength(JSON.stringify(state)) < 256 * 1024)).toBe(true);

    expect(xlargeStates.flatMap((state) => state.results)).toEqual(
        expect.not.arrayContaining([
            expect.objectContaining({sourcePageMetadata: expect.anything()}),
            expect.objectContaining({splitDiagnostics: expect.anything()}),
        ]),
    );
}

export async function scenarioReDetectsAChangedPageOverTheRastersItAlreadyHoldsPageForPage(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    deps.renderPage = vi.fn(async (_paths, _log, pageNumber, _source, outputPath) => {
        await writeFile(outputPath, pngWithDimensions(pageNumber, 1));
    });
    // The producer prefetches staged pages in the background, so `prime()`
    // resolves once only the first page is published. The sidecar waits for
    // each input it reads to be published, as the lease protocol requires.
    const publishedRasters = new Map<string, PromiseWithResolvers<undefined>>();
    const rasterPublished = (path: string) => {
        const published = publishedRasters.get(path) ?? Promise.withResolvers<undefined>();
        publishedRasters.set(path, published);
        return published;
    };
    deps.publishRaster = async (scratchPath, path, options) => {
        await atomicReplace(scratchPath, path, options);
        rasterPublished(path).resolve(undefined);
    };
    const manifests: Array<
        Array<{
            pageNumber: number;
            inputPath: string;
            rasterWidthPx: number;
        }>
    > = [];
    // The classification each page gets is read out of the pixels the
    // manifest points at, so a run that rasterized a page differently — or
    // left it out of the batch the sidecar reconciles over — cannot produce
    // the same results as the run before it.
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                inputPath: string;
                sourcePageIndex: number;
            }>;
        };
        const pages = await Promise.all(
            manifest.pages.map(async (page) => {
                await rasterPublished(page.inputPath).promise;
                const raster = await readFile(page.inputPath);
                return {
                    pageNumber: page.sourcePageIndex + 1,
                    inputPath: page.inputPath,
                    rasterWidthPx: raster.readUInt32BE(16),
                };
            }),
        );
        manifests.push(pages);
        for (const [index, page] of pages.entries()) {
            await onProgress({
                stage: 'page-complete',
                completedPages: index + 1,
                totalPages: pages.length,
                pageNumber: page.pageNumber,
                classification: page.rasterWidthPx > 1 ? 'two-page-spread' : 'single-uncut-page',
                confidence: 0.5 + page.rasterWidthPx / 10,
            });
        }
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const detect = async (request_: IScanCleanupDetectionRequest) => {
        const started = await service.detectAll(owner, request_);
        await vi.waitFor(() => {
            const state = service.getDetectionJobState(owner, started.jobId, request_);
            expect(
                state?.status,
                JSON.stringify({
                    jobId: started.jobId,
                    pageOverrides: request_.options.pageOverrides,
                    error: state?.status === 'failed' ? state.error : undefined,
                }),
            ).toBe('completed');
        });
        return service.getDetectionJobState(owner, started.jobId, request_)!;
    };

    const cold = await detect(detectionRequest);
    expect(deps.renderPage).toHaveBeenCalledTimes(3);

    const rotated: IScanCleanupDetectionRequest = {
        ...detectionRequest,
        options: {
            ...detectionRequest.options,
            pageOverrides: {
                '2': {
                    rotationDegrees: 90,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                },
            },
        },
    };
    const scoped = await detect(rotated);

    // The page override never reaches pdftoppm, so re-detecting after it
    // spawns nothing: every page comes out of retention.
    expect(deps.renderPage).toHaveBeenCalledTimes(3);
    expect(manifests).toHaveLength(2);
    expect(manifests[1]).toEqual(manifests[0]);
    expect(manifests[1]?.map((page) => page.pageNumber)).toEqual([1, 2, 3]);
    expect(scoped.results).toEqual(cold.results);
}

export async function scenarioRasterizesOnlyThePagesRetentionNoLongerHoldsAndStillReconcilesOverTheWholeDocument(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    deps.runWithDetectionLease = vi.fn((_ownerId, _signal, _policy, _options, work) => work());
    const manifestPageCounts: number[] = [];
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{sourcePageIndex: number}>};
        manifestPageCounts.push(manifest.pages.length);
        for (const [index, page] of manifest.pages.entries()) {
            await onProgress({
                stage: 'page-complete',
                completedPages: index + 1,
                totalPages: manifest.pages.length,
                pageNumber: page.sourcePageIndex + 1,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));
    expect(deps.renderPage).toHaveBeenCalledTimes(3);

    const rasters = (await readdir(dir, {recursive: true})).filter((entry) => entry.endsWith('.png')).map((entry) => join(dir, entry));
    expect(rasters).toHaveLength(3);
    await rm(rasters[0]!);

    const resumed = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, resumed.jobId, detectionRequest)?.status).toBe('completed'));

    expect(deps.renderPage).toHaveBeenCalledTimes(4);
    expect(manifestPageCounts).toEqual([3, 3]);
}

export async function scenarioCancelsDetectAllThroughItsSignalAndRemovesItsScratchArtifacts(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<string>();
    const releaseLease = vi.fn(() => true);
    deps.runWithDetectionLease = vi.fn(async (_ownerId, _signal, _policy, _options, work) => {
        try {
            return await work();
        } finally {
            releaseLease();
        }
    });
    deps.runSidecar = vi.fn(async (_binary, manifestPath, signal) => {
        entered.resolve(manifestPath);
        await new Promise<void>((_resolve, reject) => signal.addEventListener('abort', () => reject(signal.reason), {once: true}));
    });
    const service = createDetectionScenarioOwner(deps);
    const started = await service.detectAll(sender(), detectionRequest);
    const manifestPath = await entered.promise;

    expect(service.cancelDetection(sender(2), started.jobId, request)).toBe(false);
    expect(
        service.cancelDetection(sender(), started.jobId, {
            ...request,
            documentRevision: 'stale-revision',
        }),
    ).toBe(false);
    expect(service.cancelDetection(sender(), started.jobId, request)).toBe(true);
    await vi.waitFor(() => expect(service.getDetectionJobState(sender(), started.jobId, request)?.status).toBe('canceled'));
    expect(releaseLease).toHaveBeenCalledOnce();
    await expect(stat(join(manifestPath, '..'))).rejects.toMatchObject({code: 'ENOENT'});
    expect(service.cancelDetection(sender(), started.jobId, request)).toBe(false);
}

export async function scenarioJoinsIdenticalDetectionWorkAndReplacesAChangedRequestForTheSameOwner(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<AbortSignal>();
    deps.runWithDetectionLease = vi
        .fn()
        .mockImplementationOnce(async (_ownerId, signal) => {
            entered.resolve(signal);
            return new Promise((_, reject) => {
                signal.addEventListener('abort', () => reject(signal.reason), {once: true});
            });
        })
        .mockImplementation((_ownerId, _signal, _policy, _options, work: () => Promise<unknown>) => work());
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const first = await service.detectAll(owner, detectionRequest);
    const signal = await entered.promise;

    await expect(service.detectAll(owner, detectionRequest)).resolves.toEqual(first);
    expect(deps.runWithDetectionLease).toHaveBeenCalledOnce();

    const replacement = await service.detectAll(owner, {
        ...detectionRequest,
        options: {
            ...detectionRequest.options,
            thickness: 1,
        },
    });
    expect(replacement.jobId).not.toBe(first.jobId);
    expect(signal.aborted).toBe(true);
    await vi.waitFor(() => expect(deps.runWithDetectionLease).toHaveBeenCalledTimes(2));
    await service.dispose();
}

export async function scenarioCoalescesBackToBackIdenticalDetectionRequestsBeforeStart(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.runWithDetectionLease = vi.fn(
        (_ownerId, signal) =>
            new Promise<never>((_resolve, reject) => {
                if (signal.aborted) {
                    reject(signal.reason);
                    return;
                }
                signal.addEventListener('abort', () => reject(signal.reason), {once: true});
            }),
    );
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const firstPromise = service.detectAll(owner, detectionRequest);
    const secondPromise = service.detectAll(owner, detectionRequest);
    try {
        const [first, second] = await Promise.all([firstPromise, secondPromise]);
        expect(second).toEqual(first);
        expect(deps.runWithDetectionLease).toHaveBeenCalledOnce();
    } finally {
        await service.dispose();
    }
}

export async function scenarioStartsFreshIdenticalDetectionAfterCancellationIsAcknowledgedButNotTerminal(): Promise<void> {
    const {deps} = await previewDependencies();
    const firstEntered = Promise.withResolvers<undefined>();
    const settleFirstCancellation = Promise.withResolvers<undefined>();
    deps.runWithDetectionLease = vi
        .fn()
        .mockImplementationOnce(async (_ownerId, signal) => {
            firstEntered.resolve(undefined);
            await new Promise<void>((resolve) => {
                if (signal.aborted) {
                    resolve();
                    return;
                }
                signal.addEventListener('abort', () => resolve(), {once: true});
            });
            await settleFirstCancellation.promise;
            throw signal.reason;
        })
        .mockImplementationOnce(
            async (_ownerId, signal) =>
                new Promise((_, reject) => {
                    signal.addEventListener('abort', () => reject(signal.reason), {once: true});
                }),
        );
    const service = createDetectionScenarioOwner(deps);
    const owner = sender();
    const first = await service.detectAll(owner, detectionRequest);
    await firstEntered.promise;

    expect(service.cancelDetection(owner, first.jobId, detectionRequest)).toBe(true);
    // Detection's public progress remains queued until terminal even
    // though the registry envelope has accepted cancellation. Join
    // eligibility must not be inferred from this stale surface status.
    expect(service.getDetectionJobState(owner, first.jobId, detectionRequest)?.status).toBe('queued');

    const replacement = await service.detectAll(owner, detectionRequest);

    expect(replacement.jobId).not.toBe(first.jobId);
    expect(service.getDetectionJobState(owner, replacement.jobId, detectionRequest)?.status).toBe('queued');
    settleFirstCancellation.resolve(undefined);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, first.jobId, detectionRequest)?.status).toBe('canceled'));
    expect(service.getDetectionJobState(owner, replacement.jobId, detectionRequest)?.status).not.toBe('canceled');
    await service.dispose();
}

export async function scenarioCancelsDetectAllWhenTheOwningRendererIsDestroyed(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    deps.runSidecar = vi.fn(async (_binary, manifestPath, signal) => {
        entered.resolve(undefined);
        await new Promise<void>((_resolve, reject) => {
            const abort = () => reject(signal.reason);
            if (signal.aborted) {
                abort();
                return;
            }
            signal.addEventListener('abort', abort, {once: true});
        });
        void manifestPath;
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = lifecycleSender();
    const started = await service.detectAll(owner, detectionRequest);
    await entered.promise;

    owner.emit('destroyed');

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('canceled'));
}

export async function scenarioDoesNotDeliverTerminalDetectionStateAfterARendererIsDestroyed(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    deps.runSidecar = vi.fn(async (_binary, manifestPath, signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        await onProgress({
            stage: 'page-complete',
            completedPages: 1,
            totalPages: 3,
            pageNumber: 1,
            classification: 'single-uncut-page',
            confidence: 0.9,
        });
        entered.resolve(undefined);
        await new Promise<void>((_resolve, reject) => {
            if (signal.aborted) {
                reject(signal.reason);
                return;
            }
            signal.addEventListener('abort', () => reject(signal.reason), {once: true});
        });
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = lifecycleSender();
    const started = await service.detectAll(owner, detectionRequest);
    await entered.promise;

    const sendsBeforeDestroy = owner.send.mock.calls.length;
    owner.destroyed = true;
    owner.emit('destroyed');

    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('canceled'));
    expect(owner.send.mock.calls.length).toBe(sendsBeforeDestroy);
    await service.dispose();
}

export async function scenarioRetainsBorrowedCompletedEvidenceUntilTheRendererOwnerCloses(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    deps.runSidecar = vi.fn(async (_binary, _manifestPath, signal) => {
        entered.resolve(undefined);
        await new Promise<void>((_resolve, reject) => {
            if (signal.aborted) {
                reject(signal.reason);
                return;
            }
            signal.addEventListener('abort', () => reject(signal.reason), {once: true});
        });
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = lifecycleSender();
    const started = await service.detectAll(owner, detectionRequest);
    await entered.promise;

    const createResultStore = (close: () => Promise<void>): IScanCleanupDetectionResultStore => ({
        pageCount: 1_025,
        resultCount: 1_025,
        append: async () => undefined,
        replace: async () => undefined,
        getPage: async () => undefined,
        readRange: async () => [],
        forEachChunk: async () => undefined,
        close,
    });
    const close = vi.fn(async () => undefined);
    const oldStoreId = registerScanCleanupDetectionResultStore({
        detectionSignature: createScanCleanupDetectionSignature(detectionRequest.options),
        documentRevision: detectionRequest.documentRevision,
        ownerId: detectionRequest.ownerId,
        ownerKey: 'owner-key',
        resultStore: createResultStore(close),
        sourcePdfPath: detectionRequest.sourcePdfPath,
    });
    const borrow = claimScanCleanupDetectionResultStore(oldStoreId, {
        detectionSignature: createScanCleanupDetectionSignature(detectionRequest.options),
        documentRevision: detectionRequest.documentRevision,
        ownerId: detectionRequest.ownerId,
        sourcePdfPath: detectionRequest.sourcePdfPath,
    });
    expect(borrow).not.toBeNull();

    const freshClose = vi.fn(async () => undefined);
    registerScanCleanupDetectionResultStore({
        detectionSignature: createScanCleanupDetectionSignature(detectionRequest.options),
        documentRevision: detectionRequest.documentRevision,
        ownerId: detectionRequest.ownerId,
        ownerKey: 'owner-key',
        resultStore: createResultStore(freshClose),
        sourcePdfPath: detectionRequest.sourcePdfPath,
    });
    expect(close).not.toHaveBeenCalled();

    owner.emit('destroyed');

    await vi.waitFor(() => expect(freshClose).toHaveBeenCalledOnce());
    expect(close).not.toHaveBeenCalled();
    await borrow!.release();
    expect(close).toHaveBeenCalledOnce();
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('canceled'));
    await service.dispose();
}

export async function scenarioDoesNotReleaseCompletedEvidenceWhenCancelIsRepeated(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
        await writeDetectionMetadata(manifestPath);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{sourcePageIndex: number}>};
        for (const [index, page] of manifest.pages.entries()) {
            await onProgress({
                stage: 'page-complete',
                completedPages: index + 1,
                totalPages: manifest.pages.length,
                pageNumber: page.sourcePageIndex + 1,
                classification: 'single-uncut-page',
                confidence: 0.9,
            });
        }
    });
    const service = createDetectionScenarioOwner(deps);
    const owner = lifecycleSender();
    const started = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));

    const close = vi.fn(async () => undefined);
    const storeId = registerScanCleanupDetectionResultStore({
        detectionSignature: createScanCleanupDetectionSignature(detectionRequest.options),
        documentRevision: detectionRequest.documentRevision,
        ownerId: detectionRequest.ownerId,
        ownerKey: `${detectionRequest.ownerId}-cancel`,
        resultStore: {
            pageCount: 1_025,
            resultCount: 1_025,
            append: async () => undefined,
            replace: async () => undefined,
            getPage: async () => undefined,
            readRange: async () => [],
            forEachChunk: async () => undefined,
            close,
        },
        sourcePdfPath: detectionRequest.sourcePdfPath,
    });

    expect(service.cancelDetection(owner, started.jobId, detectionRequest)).toBe(false);
    await Promise.resolve();
    expect(close).not.toHaveBeenCalled();
    const borrow = claimScanCleanupDetectionResultStore(storeId, {
        detectionSignature: createScanCleanupDetectionSignature(detectionRequest.options),
        documentRevision: detectionRequest.documentRevision,
        ownerId: detectionRequest.ownerId,
        sourcePdfPath: detectionRequest.sourcePdfPath,
    });
    expect(borrow).not.toBeNull();
    await borrow!.release();
    await releaseScanCleanupDetectionResultStoreOwner(detectionRequest.ownerId);
    expect(close).toHaveBeenCalledOnce();
    await service.dispose();
}
describe('scanCleanupDetectionLifecycleTest', () => {
    it('carries the accepted MediaBox view together with its preview page plan', async () => {
        const {deps} = await previewDependencies();
        const service = createDetectionScenarioOwner(deps);
        const subscriber = sender();
        const pageNumber = requirePageNumber(1);
        const sourcePageMetadata = {
            pageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 841.89,
            heightPoints: 633.89,
            rotation: 0 as const,
            sourceDpi: 150,
            renderBox: 'mediabox' as const,
        };
        const pagePlanEvidence = {
            pageNumber,
            rotationDegrees: 0 as const,
            layoutClassification: 'two-page-spread' as const,
            automaticSplit: {
                xNormalized: 0.5,
                rotationDegrees: 0 as const,
            },
            outputs: {},
        };
        const record: IScanCleanupDetectionResult = {
            pageNumber,
            classification: 'two-page-spread',
            confidence: 1,
            cutterXPx: 877,
            tier1Verdict: 'two-page-spread',
            reconciled: false,
            clusterAgreement: 1,
            documentPrior: null,
            pagePlanEvidence,
            sourcePageMetadata,
        };
        registerScanCleanupDetectionResultStore({
            detectionSignature: createScanCleanupDetectionSignature(request.options),
            documentRevision: request.documentRevision,
            ownerId: request.ownerId,
            ownerKey: createStableJobBrokerOwnerId('scan-cleanup', subscriber.id, request.ownerId),
            sourcePdfPath: request.sourcePdfPath,
            resultStore: {
                pageCount: 1,
                resultCount: 1,
                append: async () => undefined,
                replace: async () => undefined,
                close: async () => undefined,
                getPage: async () => record,
                readRange: async () => [record],
                forEachChunk: async (onChunk) => {
                    await onChunk([record], 1);
                },
            },
        });
        try {
            const resolved = await service.resolvePreviewPagePlan(subscriber, {
                ...request,
                pageNumber,
            });
            // A normalized split measured on a wider source view must never be
            // replayed against the original portrait CropBox raster.
            expect(resolved.pagePlanEvidence).toEqual(pagePlanEvidence);
            const decoded = SCAN_CLEANUP_PLATFORM_FEATURE.ipcCodecs[SCAN_CLEANUP_PLATFORM_FEATURE.invokeChannels.preview].decodeArgs([
                resolved,
            ])[0];
            expect(decoded).toMatchObject({sourcePageMetadata});
        } finally {
            await releaseScanCleanupDetectionResultStoreOwner(request.ownerId);
            await service.dispose();
        }
    });

    it('coalesces store calibration and rebuilds it for current placement options', async () => {
        const options: IScanCleanupOptions = {
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'bw',
            readingOrder: 'ltr',
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'ink',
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
        const pageNumber = requirePageNumber(1);
        const record: IScanCleanupDetectionResult = {
            pageNumber,
            classification: 'single-uncut-page',
            confidence: 1,
            cutterXPx: null,
            documentPrior: null,
            tier1Verdict: 'single-uncut-page',
            reconciled: true,
            clusterAgreement: 1,
            sourcePageMetadata: {
                pageNumber,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                sourceDpi: 300,
            },
            pagePlanEvidence: {
                pageNumber,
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
        };
        let chunkReads = 0;
        const firstChunk = Promise.withResolvers<undefined>();
        const store: IScanCleanupDetectionResultStore = {
            pageCount: 1,
            resultCount: 1,
            append: async () => undefined,
            replace: async () => undefined,
            getPage: async (requestedPage) => (requestedPage === 1 ? record : undefined),
            readRange: async () => [record],
            forEachChunk: async (onChunk) => {
                chunkReads += 1;
                if (chunkReads === 1) {
                    await firstChunk.promise;
                }
                await onChunk([record], 1);
            },
            close: vi.fn(async () => undefined),
        };
        const ownerId = 'calibration-owner';
        const documentRevision = 'calibration-revision';
        const sourcePdfPath = '/document.pdf';
        // Frozen signature for these settings from 9188fc657, before the
        // acquisition ownership and clean-crop recipe became authoritative.
        const legacyOwnerId = 'pre-clean-crop-owner';
        const legacyId = registerScanCleanupDetectionResultStore({
            detectionSignature: 'ad99f85b3658d790',
            documentRevision,
            ownerId: legacyOwnerId,
            ownerKey: legacyOwnerId,
            resultStore: {...store, close: async () => undefined},
            sourcePdfPath,
        });
        expect(
            claimScanCleanupDetectionResultStore(legacyId, {
                detectionSignature: createScanCleanupDetectionSignature(options),
                documentRevision,
                ownerId: legacyOwnerId,
                sourcePdfPath,
            }),
        ).toBeNull();
        await releaseScanCleanupDetectionResultStoreOwner(legacyOwnerId);

        const storeId = registerScanCleanupDetectionResultStore({
            detectionSignature: createScanCleanupDetectionSignature(options),
            documentRevision,
            ownerId,
            ownerKey: ownerId,
            resultStore: store,
            sourcePdfPath,
        });
        const retention = scanCleanupRasterRetention(defaultDependencies);
        const owner = scanCleanupDetectionOwner(defaultDependencies, retention);
        const calibrationSender = {
            id: 1,
            isDestroyed: () => false,
            on: vi.fn(),
            once: vi.fn(),
            removeListener: vi.fn(),
            send: vi.fn(),
        } satisfies IScanCleanupDetectionSubscriber;
        const request = {
            ownerId,
            documentRevision,
            sourcePdfPath,
            detectionResultStoreId: storeId,
            options,
            pageNumber,
        } satisfies IScanCleanupPlacementAnchorCalibrationRequest;
        try {
            const first = owner.resolvePlacementAnchorCalibration(calibrationSender, request);
            const second = owner.resolvePlacementAnchorCalibration(calibrationSender, request);
            await vi.waitFor(() => expect(chunkReads).toBe(1));
            const changedOptions = structuredClone(options);
            changedOptions.pageOverrides['1'] = {
                rotationDegrees: 0,
                layoutOverride: 'auto',
                excluded: false,
                manualSplit: null,
                manualContentBoxes: {
                    full: {
                        xNormalized: 0.1,
                        yNormalized: 0.3,
                        widthNormalized: 0.8,
                        heightNormalized: 0.7,
                        rotationDegrees: 0,
                    },
                },
            };
            const changedRequest = {
                ...request,
                options: changedOptions,
            } satisfies IScanCleanupPlacementAnchorCalibrationRequest;
            const changed = owner.resolvePlacementAnchorCalibration(calibrationSender, changedRequest);
            await vi.waitFor(() => expect(chunkReads).toBe(3));
            firstChunk.resolve(undefined);
            const [firstCalibration, secondCalibration, changedCalibration] = await Promise.all([first, second, changed]);
            expect(firstCalibration).toEqual(secondCalibration);
            expect(firstCalibration.summary.topEdgeNormalized).toBe(0.1);
            expect(changedCalibration.summary.topEdgeNormalized).toBe(0.3);
            expect(chunkReads).toBe(4);
            const rtl = await owner.resolvePlacementAnchorCalibration(calibrationSender, {
                ...changedRequest,
                options: {...changedOptions, readingOrder: 'rtl'},
            });
            expect(rtl).toEqual(changedCalibration);
            expect(chunkReads).toBe(4);
            await owner.resolvePlacementAnchorCalibration(calibrationSender, changedRequest);
            expect(chunkReads).toBe(4);
        } finally {
            await owner.dispose();
            await retention.dispose();
        }
    });

    it('uses the detection owner boundary for registry disposal', async () => {
        const retention = scanCleanupRasterRetention(defaultDependencies);
        const owner = scanCleanupDetectionOwner(defaultDependencies, retention);
        expect(owner).toHaveProperty('detectAll');
        await expect(owner.dispose()).resolves.toBeUndefined();
        await retention.dispose();
    });

    it.each(['retired', 'disconnected'] as const)('publishes a %s detection closure on the job channel', async (status) => {
        const {deps} = await previewDependencies();
        const service = createDetectionScenarioOwner(deps);
        const subscriber = lifecycleSender();
        const started = await service.detectAll(subscriber, detectionRequest);
        try {
            expect(started.started).toBe(true);
            expect(service.subscribeDetectionJob(subscriber, started.jobId, detectionRequest)).toMatchObject({jobId: started.jobId});
            if (status === 'disconnected') {
                subscriber.emit('did-start-navigation', {}, 'about:blank', false, true);
            }
        } finally {
            await service.dispose();
        }

        expect(subscriber.send).toHaveBeenCalledWith(SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState, {
            jobId: started.jobId,
            status,
        });
    });

    it('returns completed detection evidence on first subscribe and same-owner re-subscribe', async () => {
        const {deps} = await previewDependencies();
        deps.runSidecar = async (_binary, manifestPath, _signal, _log, onProgress) => {
            await writeDetectionMetadata(manifestPath);
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{sourcePageIndex: number}>};
            for (const [index, page] of manifest.pages.entries()) {
                await onProgress({
                    stage: 'page-complete',
                    completedPages: index + 1,
                    totalPages: manifest.pages.length,
                    pageNumber: requirePageNumber(page.sourcePageIndex + 1),
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                });
            }
        };
        const service = createDetectionScenarioOwner(deps);
        const subscriber = lifecycleSender();
        const terminal = Promise.withResolvers<TScanCleanupDetectionJobState>();
        // Observe the owner's event at the transport boundary while the
        // renderer has yet to ask for its first subscription snapshot.
        subscriber.send.mockImplementation((channel: string, state: TScanCleanupDetectionJobState) => {
            if (
                channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState &&
                (state.status === 'completed' || state.status === 'failed' || state.status === 'canceled')
            ) {
                terminal.resolve(state);
            }
        });
        try {
            const started = await service.detectAll(subscriber, detectionRequest);
            expect(started.started).toBe(true);
            await expect(terminal.promise).resolves.toMatchObject({status: 'completed'});

            const subscribe = () => service.subscribeDetectionJob(subscriber, started.jobId, detectionRequest);
            const expected = {
                jobId: started.jobId,
                status: 'completed',
                progress: {completedUnits: 3},
                results: expect.arrayContaining([
                    expect.objectContaining({
                        pageNumber: 3,
                        classification: 'single-uncut-page',
                    }),
                ]),
            };
            expect(subscribe()).toMatchObject(expected);
            expect(subscribe()).toMatchObject(expected);
        } finally {
            await service.dispose();
        }
    });

    const scenarios = [
        ['publish provisional results before reconciliation', scenarioPublishesProvisionalPageResultsBeforeDocumentReconciliationCompletes],
        ['stage replayable rasters before native analysis', scenarioStagesEveryReplayableDetectionRasterBeforeNativeAnalysisBegins],
        ['remove temporary rasters after native failure', scenarioRemovesTemporaryDetectionRasterPathsWhenNativeAnalysisFails],
        ['settle abort during native analysis', scenarioDoesNotHangWhenDetectionAbortsDuringNativeAnalysis],
        ['reconcile the whole document', scenarioReconcilesEveryDetectionClassificationAgainstTheWholeDocumentNotAWindowOfIt],
        ['rasterize detection pages to disk', scenarioRasterizesDetectionPagesStraightToDiskInsteadOfBufferingThem],
        ['use the canonical detection grid', scenarioAnalyzesEveryPageOnTheCanonicalGridFinalRenderingUses],
        [
            'reuse a detection raster without a second page count',
            scenarioPreviewsAPageDetectionRasterizedWithoutARendererAndWithoutASecondPageCount,
        ],
        ['hand brokered rasters to later previews', scenarioStreamsABrokeredDetectAllLifecycleAndHandsItsRastersToLaterPreviewRequests],
        ['lease the host-wide raster width', scenarioRasterizesDetectionPagesAsWideAsThe11CoreHostAllowsAndLeasesThatWidth],
        ['admit the classifier sidecar', scenarioIncludesTheClassifierSidecarInStreamingDetectionAdmission],
        ['emit each detection classification once', scenarioStreamsEveryDetectionClassificationToTheSubscriberExactlyOnce],
        ['bound xlarge renderer payloads', scenarioKeepsXlargeDetectionEventPayloadsWithinTheRendererPageWindow],
        ['redetect changed pages over held rasters', scenarioReDetectsAChangedPageOverTheRastersItAlreadyHoldsPageForPage],
        [
            'rasterize only pages retention released',
            scenarioRasterizesOnlyThePagesRetentionNoLongerHoldsAndStillReconcilesOverTheWholeDocument,
        ],
        ['cancel and remove detection scratch', scenarioCancelsDetectAllThroughItsSignalAndRemovesItsScratchArtifacts],
        ['join and replace same-owner work', scenarioJoinsIdenticalDetectionWorkAndReplacesAChangedRequestForTheSameOwner],
        ['coalesce identical work before start', scenarioCoalescesBackToBackIdenticalDetectionRequestsBeforeStart],
        ['start fresh after acknowledged cancellation', scenarioStartsFreshIdenticalDetectionAfterCancellationIsAcknowledgedButNotTerminal],
        ['cancel on renderer destruction', scenarioCancelsDetectAllWhenTheOwningRendererIsDestroyed],
        ['suppress terminal delivery after destruction', scenarioDoesNotDeliverTerminalDetectionStateAfterARendererIsDestroyed],
        ['retain completed evidence until owner close', scenarioRetainsBorrowedCompletedEvidenceUntilTheRendererOwnerCloses],
        ['keep repeated cancellation idempotent', scenarioDoesNotReleaseCompletedEvidenceWhenCancelIsRepeated],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });

    it('invalidates the CLI detection cache when host raster paint policy changes without invoking pdftoppm -v', async () => {
        const {createScanCleanupDetectionCacheKey, readScanCleanupDetectionCache, writeScanCleanupDetectionCache} =
            await import('../../../scripts/scanCleanupDetectionCache');
        const {mkdtemp, rm, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');
        const dir = await mkdtemp(join(tmpdir(), 'p210-det-cache-'));
        const pdfPath = join(dir, 'doc.pdf');
        const toolPath = join(dir, 'fake-tool');
        const cacheDir = join(dir, 'cache');
        await writeFile(pdfPath, '%PDF-1.7\n');
        await writeFile(toolPath, 'tool');
        try {
            const baseRaster = {
                recipeVersion: 2 as const,
                policyVersion: 2 as const,
                rasterProtocolVersion: 1 as const,
                pdfjsVersion: '5.5.207',
                pdfjsAssetDigest: 'a'.repeat(64),
                rasterHostBundleDigest: 'b'.repeat(64),
                pageOpsWasmSha256: 'c'.repeat(64),
                paintPolicy: {
                    intent: 'display' as const,
                    annotations: 'disable' as const,
                    layerPolicy: 'pdf-default' as const,
                    channels: 3 as const,
                    whiteRgb: [255, 255, 255] as const,
                },
            };
            const keyA = await createScanCleanupDetectionCacheKey(pdfPath, detectionRequest.options, {
                scanCleanupBinaryPath: toolPath,
                pdfPageOpsBinaryPath: toolPath,
                rasterIdentity: baseRaster,
            });
            const keyB = await createScanCleanupDetectionCacheKey(pdfPath, detectionRequest.options, {
                scanCleanupBinaryPath: toolPath,
                pdfPageOpsBinaryPath: toolPath,
                rasterIdentity: {
                    ...baseRaster,
                    paintPolicy: {
                        ...baseRaster.paintPolicy,
                        annotations: 'enable' as unknown as 'disable',
                    },
                },
            });
            expect(keyA.key).not.toBe(keyB.key);
            await writeScanCleanupDetectionCache(cacheDir, keyA, [
                {
                    pageNumber: requirePageNumber(1),
                    classification: 'single-uncut-page',
                    confidence: 0.99,
                    cutterXPx: null,
                    tier1Verdict: 'single-uncut-page',
                    reconciled: true,
                    clusterAgreement: 1,
                    documentPrior: null,
                },
            ]);
            expect(await readScanCleanupDetectionCache(cacheDir, keyA)).not.toBeNull();
            expect(await readScanCleanupDetectionCache(cacheDir, keyB)).toBeNull();
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('partitions 16 x 36-inch-square pages at 150 DPI into <= 1 GiB host raster batches and succeeds without scratch rejection (S4)', async () => {
        const {partitionScanCleanupBatchRunsByByteCeiling, runScanCleanupDetection} = await import('@evb/scan-cleanup/core/detection');
        const {SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES, SCAN_CLEANUP_HOST_RASTER_SENTINEL} = await import('@evb/scan-cleanup/core/types');
        const {createScanCleanupHostRasterBatchRenderer} =
            await import('@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer');
        const {mkdtemp, readFile, rm, stat, writeFile, mkdir, rename, readdir, open, copyFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');

        // 16 x 36" x 36" (2592 x 2592 pt) @ 150 DPI = 5,400 x 5,400 px each (~87.48 MB P6, ~1.40 GB total).
        const pageNumbers = Array.from({length: 16}, (_, idx) => idx + 1);
        const pageBytes = 5_400 * 5_400 * 3 + 64;
        expect(pageBytes * 16).toBeGreaterThan(SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES);
        const runs = partitionScanCleanupBatchRunsByByteCeiling(
            pageNumbers,
            () => 'same-36x36',
            () => pageBytes,
            SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES,
        );
        expect(runs.map((run) => run.length)).toEqual([12, 4]);
        for (const run of runs) {
            expect(run.length * pageBytes).toBeLessThanOrEqual(SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES);
        }

        // End-to-end detection pre-staging through real createScanCleanupHostRasterBatchRenderer (1 GiB cap enforced).
        const dir = await mkdtemp(join(tmpdir(), 'p210-s4-large-format-'));
        const sourcePdfPath = join(dir, 'large-format.pdf');
        const retentionDir = join(dir, 'retained');
        await mkdir(retentionDir, {recursive: true});
        await writeFile(sourcePdfPath, '%PDF-1.7\n');
        const batchTargetCounts: number[] = [];
        const batchPlannedBytes: number[] = [];
        const tinyPpm = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([255, 255, 255])]);
        const realHostBatch = createScanCleanupHostRasterBatchRenderer({
            getAvailableScratchBytes: async () => 50 * 1024 * 1024 * 1024,
            renderHostPage: vi.fn(async (req) => {
                await writeFile(req.outputPath, tinyPpm);
                return {
                    backend: 'exact-scan' as const,
                    grid: 'cropbox' as const,
                    box: {xPoints: 0, yPoints: 0, widthPoints: 2_592, heightPoints: 2_592},
                    rotation: 0 as const,
                    userUnit: 1,
                    physicalDpi: 150,
                    width: 5_400,
                    height: 5_400,
                };
            }),
        });
        const pages = pageNumbers.map((pageNumber) => ({
            pageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 2_592,
            heightPoints: 2_592,
            rotation: 0 as const,
            userUnit: 1,
        }));
        const pageSizeStore = {
            pageCount: 16,
            getPage: async (pageNumber: number) => pages[pageNumber - 1],
            forEachChunk: async (visit: (chunk: {pageCount: number; pages: typeof pages}) => Promise<void> | void) => {
                await visit({pageCount: 16, pages});
            },
            close: async () => undefined,
        };
        const stagedPath = (pageNumber: number) => join(retentionDir, `page-${String(pageNumber)}.ppm`);
        const retention = {
            openDocument: async () => ({
                sourcePdfPath,
                documentRevision: 'rev-s4',
            }),
            pageCount: async () => 16,
            pageSizeStore: async () => pageSizeStore,
            rasterPages: async () => ({
                detected: true,
                documentDpi: 150,
                getPageRaster: () => ({dpi: 150, widthPx: 5_400, heightPx: 5_400}),
            }),
            retainedPaths: async () => new Map(),
            stagedRasterPath: async (_doc: unknown, pageNumber: number) => stagedPath(pageNumber),
            rasterScratchPath: async (_doc: unknown, pageNumber: number) => join(retentionDir, `scratch-${String(pageNumber)}.ppm`),
            retain: async (entry: {
                pageNumber: number;
                scratchPath: string;
                width: number;
                height: number;
                dpi: number;
                sizeBytes: number;
            }) => {
                const dest = stagedPath(entry.pageNumber);
                await rename(entry.scratchPath, dest);
                return {...entry, path: dest};
            },
            releaseRaster: async () => undefined,
            release: async () => undefined,
        };
        try {
            const result = await runScanCleanupDetection(
                {
                    ...detectionRequest,
                    sourcePdfPath,
                },
                new AbortController().signal,
                retention as never,
                {
                    fileSystem: {
                        copyFile,
                        mkdir,
                        mkdtemp,
                        open,
                        readFile: readFile as never,
                        readdir: (p, opts) => readdir(p, opts),
                        rename,
                        rm,
                        stat,
                        writeFile,
                    },
                    getAvailableScratchBytes: async () => 50 * 1024 * 1024 * 1024,
                    getPdftoppmBinary: () => SCAN_CLEANUP_HOST_RASTER_SENTINEL,
                    getTempDir: () => dir,
                    resolveBinary: () => '/fake/evb-scan-cleanup',
                    renderPage: vi.fn(),
                    renderPagePpm: vi.fn(),
                    renderPageBatch: async (batchInput) => {
                        batchTargetCounts.push(batchInput.targets.length);
                        batchPlannedBytes.push(
                            batchInput.targets.reduce((sum, t) => sum + t.limits.expectedWidthPx * t.limits.expectedHeightPx * 3 + 64, 0),
                        );
                        return realHostBatch(batchInput);
                    },
                    runCommand: vi.fn(),
                    runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                        await writeDetectionMetadata(manifestPath);
                        for (let pageNumber = 1; pageNumber <= 16; pageNumber += 1) {
                            await onProgress({
                                stage: 'page-analyzed',
                                completedPages: pageNumber,
                                totalPages: 16,
                                pageNumber,
                                classification: 'single-uncut-page',
                                confidence: 0.99,
                                reconciled: true,
                            });
                        }
                    }),
                },
                {
                    rasterConcurrency: 1,
                    serializeStages: true,
                    rasterMaxPixels: 160_000_000,
                    totalRamBytes: 16 * 1024 * 1024 * 1024,
                } as Parameters<typeof runScanCleanupDetection>[4],
                () => undefined,
                () => undefined,
            );
            expect(result.results).toHaveLength(16);
            expect(batchTargetCounts).toEqual([12, 4]);
            for (const bytes of batchPlannedBytes) {
                expect(bytes).toBeLessThanOrEqual(SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES);
            }
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });
});
