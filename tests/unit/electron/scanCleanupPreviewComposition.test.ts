import {describe, it, expect, afterEach, vi} from 'vitest';
import {mkdtemp, readFile, rm, writeFile, readdir, stat} from 'fs/promises';
import {tmpdir} from 'os';
import {join} from 'path';
import {existsSync} from 'node:fs';
import {isPathWithinRoot} from '@tests/helpers/isPathWithinRoot';
import {probeDesktopPageOpsRasterCapabilities} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {defaultDependencies, scanCleanupPreviewLifecycle} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import type {IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireRequestId} from '@contracts/shared';
import {writeScanCleanupDetectionMetadata as writeDetectionMetadata} from '@tests/unit/electron/writeScanCleanupDetectionMetadata';
import {SCAN_CLEANUP_PLATFORM_FEATURE} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {
    resolveScanCleanupPreviewRasterAdmissionPolicy,
    resolveScanCleanupPreviewRasterSlotResidentBytes,
    type TScanCleanupRasterBudgetOptions,
} from '@electron/features/scan-cleanup/scanCleanupPreviewPolicy';
import type {TPreviewVisibility} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {
    createScanCleanupPreviewTestContext,
    createScanCleanupPageRasterSource,
    detectionRequest,
    DOCUMENT_CANVAS,
    DOCUMENT_PAGE_SIZES,
    lifecycleSender,
    PNG,
    previewOf,
    request,
    SETTLED_SINGLE_LAYOUT_BY_PAGE,
    sender,
    waitForRelease,
} from '@tests/unit/electron/scanCleanupPreviewHarness';
import {getActiveJobBrokerLease, mainJobBroker, type IJobBrokerRunContext} from '@electron/resources/jobBroker';
import {cancelMainOperationsForClosingWorkingCopy} from '@electron/operation-lifecycle/mainOperationLifecycle';
import {clearWorkingCopyQuarantinesForTests, isWorkingCopyQuarantined} from '@electron/file-access/workingCopyQuarantine';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';

const HOST_RAM_BYTES = 16 * 1024 * 1024 * 1024;
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@electron/native-tools/pdfPageOpsWorkerClient')>()),
    probeDesktopPageOpsRasterCapabilities: vi.fn(),
}));
vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({
        logicalCpus: 8,
        totalRamBytes: 16 * 1024 * 1024 * 1024,
        safeMode: false,
        detectedTier: 'medium',
        performanceMode: 'auto',
        tier: 'medium',
    }),
}));

// pdftoppm rasterizes the same pixels whichever container it is asked for, so
// the fake renderers write one deterministic pattern in either format.
const dirs: string[] = [];
const scanCleanupPreviewRasterSlotResidentBytes = resolveScanCleanupPreviewRasterSlotResidentBytes();
const dependenciesOverride = {
    runWithPreviewLease: <T>(
        ownerId: string,
        visibility: TPreviewVisibility,
        signal: AbortSignal,
        _options: unknown,
        _rasterMaxPixels: number | undefined,
        work: (brokerRun?: IJobBrokerRunContext) => Promise<T>,
    ) =>
        mainJobBroker.run(
            {
                ownerId,
                kind: 'scan-cleanup-preview',
                priority: visibility === 'prefetch' ? ('background' as const) : ('visible' as const),
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: scanCleanupPreviewRasterSlotResidentBytes,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
                signal,
            },
            (brokerRun) => work(brokerRun),
        ),
    runWithDetectionLease: <T>(
        ownerId: string,
        signal: AbortSignal,
        policy: {rasterConcurrency: number},
        _options: unknown,
        work: (brokerRun?: IJobBrokerRunContext) => Promise<T>,
    ) =>
        mainJobBroker.run(
            {
                ownerId,
                kind: 'scan-cleanup-detect-all',
                priority: 'user' as const,
                resources: {
                    cpuTokens: policy.rasterConcurrency,
                    estimatedResidentBytes: policy.rasterConcurrency * scanCleanupPreviewRasterSlotResidentBytes,
                    nativeProcesses: policy.rasterConcurrency,
                    ioWeight: 2,
                },
                perOwnerLimit: 1,
                signal,
            },
            (brokerRun) => work(brokerRun),
        ),
};

async function previewFixture() {
    const {dir, deps} = await createScanCleanupPreviewTestContext(dirs, dependenciesOverride);
    const service = scanCleanupPreviewLifecycle(deps);
    return {
        dir,
        deps,
        service,
    };
}

async function previewDependencies() {
    return createScanCleanupPreviewTestContext(dirs, dependenciesOverride);
}

afterEach(async () => {
    clearWorkingCopyQuarantinesForTests();
    await Promise.all(
        dirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

it.each(['close', 'cancel', 'render-process-gone'] as const)(
    'preserves preview inputs when %s cannot prove native termination',
    async (action) => {
        const {dir, deps} = await previewDependencies();
        const entered = Promise.withResolvers<string>();
        deps.runSidecar = async (_binary, manifestPath, signal) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{inputPath: string}>};
            entered.resolve(manifest.pages[0]!.inputPath);
            await new Promise<never>((_resolve, reject) => {
                signal.addEventListener(
                    'abort',
                    () =>
                        reject(
                            markUnprovenNativeTermination(
                                new DOMException('Preview reader may still be alive', 'AbortError'),
                                'Preview native tree was not proven stopped',
                            ),
                        ),
                    {once: true},
                );
            });
        };
        const service = scanCleanupPreviewLifecycle(deps);
        const owner = lifecycleSender(731);
        const previewRequest = {
            ...request,
            sourcePdfPath: join(dir, 'source.pdf'),
            options: {
                ...request.options,
                matchPageSize: false,
            },
        };
        const pending = service.preview(owner, previewRequest).catch((error: unknown) => error);
        try {
            const inputPath = await entered.promise;
            const inputBytes = await readFile(inputPath);
            if (action === 'close') {
                const operations = cancelMainOperationsForClosingWorkingCopy(
                    previewRequest.sourcePdfPath,
                    'Document closed during preview',
                    {isRegistrationCurrent: () => true},
                );
                expect(operations).toHaveLength(1);
                await Promise.all(operations!.map((operation) => operation.settled));
            } else if (action === 'cancel') {
                expect(service.cancel(owner, previewRequest)).toBe(true);
            } else {
                owner.emit(action);
            }
            await pending;

            expect
                .soft(isWorkingCopyQuarantined(previewRequest.sourcePdfPath), 'close must preserve a source with an unproven native reader')
                .toBe(true);
            expect.soft(existsSync(inputPath), 'the unproven reader must retain its raster input').toBe(true);
            if (existsSync(inputPath)) {
                await expect(readFile(inputPath)).resolves.toEqual(inputBytes);
            }
        } finally {
            await service.dispose();
            await pending;
        }
    },
);

it('retires document geometry after close requested while detection still holds the document', async () => {
    const {dir, deps} = await previewDependencies();
    const geometry = createArrayBackedPdfPageSizeStore(DOCUMENT_PAGE_SIZES);
    deps.getPageSizeStore = async () => geometry;
    const entered = Promise.withResolvers<undefined>();
    deps.runSidecar = async (_binary, _manifestPath, signal) => {
        entered.resolve(undefined);
        await new Promise<never>((_resolve, reject) => {
            signal.addEventListener('abort', () => reject(signal.reason), {once: true});
        });
    };
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = lifecycleSender(732);
    const detection = {
        ...detectionRequest,
        sourcePdfPath: join(dir, 'source.pdf'),
    };
    try {
        const started = await service.detectAll(owner, detection);
        await entered.promise;
        await expect(geometry.getPage(1)).resolves.toMatchObject({pageNumber: 1});

        // Document close reaches preview cancellation before the registered
        // detection operation unwinds. Its live geometry claim must defer
        // retirement, rather than discard the close intent.
        service.cancel(owner, detection);
        await expect(geometry.getPage(1)).resolves.toMatchObject({pageNumber: 1});
        const operations = cancelMainOperationsForClosingWorkingCopy(detection.sourcePdfPath, 'Document closed during detection', {
            isRegistrationCurrent: () => true,
        });
        expect(operations).toHaveLength(1);
        await Promise.all(operations!.map((operation) => operation.settled));

        expect(service.getDetectionJobState(owner, started.jobId, detection)?.status).toBe('canceled');
        await expect
            .soft(
                Promise.resolve().then(() => geometry.getPage(1)),
                'closed documents must release their geometry reader',
            )
            .rejects.toThrow(/closed/iu);
        const rasterRoots = (await readdir(dir)).filter((name) => name.startsWith('scan-cleanup-rasters-'));
        const retainedDocuments = (await Promise.all(rasterRoots.map((root) => readdir(join(dir, root))))).flat();
        expect(retainedDocuments, 'document close must retire the document directory once detection releases it').toEqual([]);
    } finally {
        await service.dispose();
    }
});

async function runTrustedMrcPreview(outputMode: 'auto' | 'bw', outputModeRecommendation: 'mixed' | undefined): Promise<void> {
    const {deps} = await previewDependencies();
    // Reuse is proven as conversion requires: page 1's 1000x1400 px, 150 DPI
    // image fills its zero-origin page, and the extracted 300 DPI foreground
    // covers the same 480x672 pt.
    const provenPages = DOCUMENT_PAGE_SIZES.map((page) =>
        page.pageNumber !== 1
            ? page
            : {
                  ...page,
                  widthPoints: 480,
                  heightPoints: 672,
                  mediaXPoints: 0,
                  mediaYPoints: 0,
                  mediaWidthPoints: 480,
                  mediaHeightPoints: 672,
                  allImagesPageAligned: true,
                  dominantImageWidthPx: 1_000,
                  dominantImageHeightPx: 1_400,
                  dominantImageWidthPoints: 480,
                  dominantImageHeightPoints: 672,
              },
    );
    deps.getPageSizes = vi.fn(async () => provenPages);
    deps.getPageSizeStore = vi.fn(async () => createArrayBackedPdfPageSizeStore(provenPages));
    deps.detectRasterPages = vi.fn(async () =>
        createScanCleanupPageRasterSource({
            pages: [1],
            bilevelLayerPages: [1],
            backgroundDpiByPage: new Map([[1, 100]]),
        }),
    );
    deps.extractMrcLayers = vi.fn(async (_sourcePdfPath, _pageNumber, selectionMaskOutputPath, backgroundOutputPath) => {
        const foregroundPath = `${backgroundOutputPath}.foreground.jp2`;
        await Promise.all([
            writeFile(selectionMaskOutputPath, PNG),
            writeFile(backgroundOutputPath, PNG),
            writeFile(foregroundPath, 'JP2-SOURCE'),
        ]);
        return {
            backgroundDpi: 100,
            backgroundPath: backgroundOutputPath,
            foregroundDpi: 300,
            foregroundHeight: 2_800,
            foregroundPath,
            foregroundWidth: 2_000,
            selectionMaskDecode: 'default' as const,
            selectionMaskPath: selectionMaskOutputPath,
        };
    });
    const originalSidecar = deps.runSidecar;
    let trustedPaths: {
        trustedForegroundMaskPath?: string;
        trustedMrcBackgroundPath?: string;
    } | null = null;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                trustedForegroundMaskPath?: string;
                trustedMrcBackgroundPath?: string;
            }>;
        };
        trustedPaths = manifest.pages[0] ?? null;
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    await previewOf(scanCleanupPreviewLifecycle(deps), sender(), {
        ...request,
        options: {
            ...request.options,
            outputMode,
        },
        ...(outputModeRecommendation === undefined ? {} : {outputModeRecommendation}),
    });

    expect(deps.extractMrcLayers).toHaveBeenCalledTimes(1);
    expect(trustedPaths).toMatchObject({
        trustedForegroundMaskPath: expect.stringMatching(/source-mrc-selection\.png$/u),
        trustedMrcBackgroundPath: expect.stringMatching(/source-mrc-background\.png$/u),
    });
}

async function runCanvasCacheOrderPreview(lossless: boolean): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageCount = vi.fn(async () => 2);
    const originalSidecar = deps.runSidecar;
    const previewManifests: Array<{
        canvasScope: string;
        documentCanvas?: unknown;
    }> = [];
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            operation: string;
            canvasScope: string;
            documentCanvas?: {
                widthPoints: number;
                heightPoints: number;
            };
            pages: Array<{
                sourcePageIndex: number;
                pageMetadataPath: string;
                outputs: Array<{
                    outputPath: string;
                    metadataPath: string;
                }>;
            }>;
        };
        if (manifest.pages.length === 2) {
            for (const page of manifest.pages) {
                const pageNumber = page.sourcePageIndex + 1;
                const widthPx = pageNumber === 1 ? 60 : 100;
                const heightPx = pageNumber === 1 ? 120 : 140;
                const sourceRegion = {
                    xPx: 0,
                    yPx: 0,
                    widthPx,
                    heightPx,
                };
                await writeFile(
                    page.pageMetadataPath,
                    JSON.stringify({
                        canvasScope: 'page',
                        layoutClassification: 'single-uncut-page',
                        layoutConfidence: 0.9,
                        cutterXPx: null,
                        rotationDegrees: 0,
                        excluded: false,
                        blankOutputsSkipped: 0,
                        outputCount: 1,
                        outputs: [
                            {
                                half: 'full',
                                sourceRegion,
                                contentBox: null,
                                cropRect: sourceRegion,
                                appliedMargins: {
                                    leftPx: 0,
                                    topPx: 0,
                                    rightPx: 0,
                                    bottomPx: 0,
                                },
                                inputWidthPx: widthPx,
                                inputHeightPx: heightPx,
                            },
                        ],
                    }),
                );
                await onProgress({
                    stage: 'page-complete',
                    completedPages: pageNumber,
                    totalPages: 2,
                    pageNumber,
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                });
            }
            return;
        }
        previewManifests.push({
            canvasScope: manifest.canvasScope,
            documentCanvas: manifest.documentCanvas,
        });
        const page = manifest.pages[0]!;
        const intrinsicWidth = page.sourcePageIndex === 0 ? 60 : 100;
        const intrinsicHeight = page.sourcePageIndex === 0 ? 120 : 140;
        if (lossless) {
            await writeFile(
                page.pageMetadataPath,
                JSON.stringify({
                    canvasScope: 'page',
                    layoutClassification: 'single-uncut-page',
                    layoutConfidence: 0.9,
                    cutterXPx: null,
                    rotationDegrees: 0,
                    excluded: false,
                    blankOutputsSkipped: 0,
                    outputCount: 1,
                    outputs: [
                        {
                            half: 'full',
                            sourceRegion: {
                                xPx: 0,
                                yPx: 0,
                                widthPx: intrinsicWidth,
                                heightPx: intrinsicHeight,
                            },
                            contentBox: null,
                            cropRect: {
                                xPx: 0,
                                yPx: 0,
                                widthPx: intrinsicWidth,
                                heightPx: intrinsicHeight,
                            },
                            appliedMargins: {
                                leftPx: 0,
                                topPx: 0,
                                rightPx: 0,
                                bottomPx: 0,
                            },
                            inputWidthPx: intrinsicWidth,
                            inputHeightPx: intrinsicHeight,
                        },
                    ],
                }),
            );
            return;
        }
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
        const output = page.outputs[0]!;
        const metadata = JSON.parse(await readFile(output.metadataPath, 'utf8'));
        await writeFile(
            output.metadataPath,
            JSON.stringify({
                ...metadata,
                outputWidthPx: intrinsicWidth,
                outputHeightPx: intrinsicHeight,
                canvasWidthPx: 100,
                canvasHeightPx: 140,
                matchedCanvasTargetWidthPx: 100,
                matchedCanvasTargetHeightPx: 140,
                canvasPolicy: 'strict-maximum',
            }),
        );
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const detectRequest = {
        ...detectionRequest,
        options: {
            ...detectionRequest.options,
            preserveOriginalQuality: lossless,
        },
    };
    const started = await service.detectAll(owner, detectRequest);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectRequest)?.status).toBe('completed'));

    const second = await previewOf(service, owner, {
        ...request,
        pageNumber: requirePageNumber(2),
        options: detectRequest.options,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });
    const first = await previewOf(service, owner, {
        ...request,
        pageNumber: requirePageNumber(1),
        options: detectRequest.options,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });

    // Both paths report the placement the sidecar planned for this page.
    const matchedCanvas = lossless
        ? {}
        : {
              canvasWidthPx: 100,
              canvasHeightPx: 140,
          };
    expect([first.outputs[0]?.metadata, second.outputs[0]?.metadata]).toEqual([
        expect.objectContaining({
            ...matchedCanvas,
            canvasScope: 'page',
        }),
        expect.objectContaining({
            ...matchedCanvas,
            canvasScope: 'page',
        }),
    ]);
    expect(previewManifests).toEqual([
        {
            canvasScope: 'page',
            documentCanvas: DOCUMENT_CANVAS,
        },
        {
            canvasScope: 'page',
            documentCanvas: DOCUMENT_CANVAS,
        },
    ]);
}

async function runRendererCancellation(eventName: 'destroyed' | 'render-process-gone'): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    const releaseLease = vi.fn(() => true);
    deps.runWithPreviewLease = vi.fn(async (_ownerId, _visibility, _signal, _options, _rasterMaxPixels, work) => {
        try {
            return await work();
        } finally {
            releaseLease();
        }
    });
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
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = lifecycleSender();
    const pending = previewOf(service, owner, request);
    await entered.promise;

    expect(owner.listenerCount('destroyed')).toBe(1);
    expect(owner.listenerCount('render-process-gone')).toBe(1);
    owner.emit(eventName);

    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    expect(releaseLease).toHaveBeenCalledOnce();
    expect(owner.listenerCount('destroyed')).toBe(0);
    expect(owner.listenerCount('render-process-gone')).toBe(0);
    await vi.waitFor(async () => {
        const entries = await readdir(dir, {recursive: true});
        expect(entries.filter((entry) => entry.endsWith('.png'))).toHaveLength(0);
    });
    await service.dispose();
    await expect(readdir(dir)).resolves.toHaveLength(0);
}

export async function scenarioReleasesPreviewArtifactsAfterExplicitCancellation(retainRawCache = false): Promise<void> {
    const {dir, deps} = await previewDependencies();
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
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = lifecycleSender();
    const pending = previewOf(service, owner, request);
    await entered.promise;

    expect(
        service.cancel(owner, {
            ...request,
            invalidateRawCache: !retainRawCache,
        }),
    ).toBe(true);
    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    await vi.waitFor(async () => {
        const entries = await readdir(dir, {recursive: true});
        if (retainRawCache) {
            expect(entries.some((entry) => entry.endsWith('.png'))).toBe(true);
        } else {
            expect(entries.filter((entry) => entry.endsWith('.png'))).toHaveLength(0);
        }
        expect(entries.some((entry) => entry.includes('scan-cleanup-preview-'))).toBe(false);
    });
    await service.dispose();
    await expect(readdir(dir)).resolves.toHaveLength(0);
}

export async function scenarioReleasesPreviewArtifactsWhenItsWorkingCopyCloses(): Promise<void> {
    const {dir, deps} = await previewDependencies();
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
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = lifecycleSender();
    const pending = previewOf(service, owner, request);
    await entered.promise;

    const canceled = cancelMainOperationsForClosingWorkingCopy(request.sourcePdfPath, 'Scan cleanup working copy closed', {
        isRegistrationCurrent: () => true,
    });
    expect(canceled).toHaveLength(1);
    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    await expect(canceled?.[0]?.settled).resolves.toBeUndefined();
    await vi.waitFor(async () => {
        const entries = await readdir(dir, {recursive: true});
        expect(entries.filter((entry) => entry.endsWith('.png'))).toHaveLength(0);
        expect(entries.some((entry) => entry.includes('scan-cleanup-preview-'))).toBe(false);
    });
    await service.dispose();
    await expect(readdir(dir)).resolves.toHaveLength(0);
}

export async function scenarioLetsAVisibleRequestRunBesideTheAdjacentPrefetchInsteadOfAbortingIt(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    const releasePrefetch = Promise.withResolvers<undefined>();
    const originalRenderPage = deps.renderPage;
    let calls = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        calls += 1;
        if (calls === 1) {
            entered.resolve(undefined);
            await waitForRelease(releasePrefetch.promise, args[7]!);
        }
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const prefetch = previewOf(service, previewSender, {
        ...request,
        pageNumber: requirePageNumber(2),
    });
    await entered.promise;
    const visible = previewOf(service, previewSender, {
        ...request,
        options: {
            ...request.options,
            thickness: 1,
        },
    });

    // The visible page does not queue behind the neighbour's raster.
    await expect(visible).resolves.toMatchObject({pageNumber: 1});
    releasePrefetch.resolve(undefined);
    await expect(prefetch).resolves.toMatchObject({pageNumber: 2});
}

export async function scenarioAdoptsAnIdenticalInFlightPreviewInsteadOfRenderingThePageASecondTime(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    const release = Promise.withResolvers<undefined>();
    const originalRenderPage = deps.renderPage;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        entered.resolve(undefined);
        await release.promise;
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const prefetch = previewOf(service, previewSender, {
        ...request,
        pageNumber: requirePageNumber(2),
    });
    await entered.promise;
    const navigatedTo = previewOf(service, previewSender, {
        ...request,
        pageNumber: requirePageNumber(2),
    });

    release.resolve(undefined);
    await expect(prefetch).resolves.toMatchObject({pageNumber: 2});
    await expect(navigatedTo).resolves.toMatchObject({pageNumber: 2});
}

export async function scenarioSupersedesAnInFlightAutoPreviewWhenDetectionResolvesAnotherOutputMode(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    const originalRenderPage = deps.renderPage;
    let calls = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        calls += 1;
        if (calls === 1) {
            entered.resolve(undefined);
            await waitForRelease(Promise.withResolvers<never>().promise, args[7]!);
            return;
        }
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const stale = previewOf(service, previewSender, {
        ...request,
        options: {
            ...request.options,
            outputMode: 'auto',
        },
        outputModeRecommendation: 'bw',
    });
    await entered.promise;
    const current = previewOf(service, previewSender, {
        ...request,
        options: {
            ...request.options,
            outputMode: 'auto',
        },
        outputModeRecommendation: 'color',
    });

    await expect(stale).rejects.toMatchObject({name: 'AbortError'});
    await expect(current).resolves.toMatchObject({
        pageNumber: 1,
        outputs: [{metadata: {outputMode: 'color'}}],
    });
}

export async function scenarioSupersedesAStaleOptionsGenerationForThePageItIsRendering(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    const originalRenderPage = deps.renderPage;
    let calls = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        calls += 1;
        if (calls === 1) {
            entered.resolve(undefined);
            await waitForRelease(Promise.withResolvers<never>().promise, args[7]!);
            return;
        }
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const stale = previewOf(service, previewSender, request);
    await entered.promise;
    const current = previewOf(service, previewSender, {
        ...request,
        options: {
            ...request.options,
            thickness: 1,
        },
    });

    await expect(stale).rejects.toMatchObject({name: 'AbortError'});
    await expect(current).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioCancelsOnlyThePreviewPagesANavigationNoLongerWants(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered: Array<Promise<undefined>> = [];
    const enteredPages = new Map<number, PromiseWithResolvers<undefined>>();
    deps.renderPage = vi.fn(async (_paths, _log, pageNumber, _source, _outputPath, _dpi, _env, signal) => {
        enteredPages.get(pageNumber)?.resolve(undefined);
        await waitForRelease(Promise.withResolvers<never>().promise, signal!);
    });
    for (const pageNumber of [1, 2, 3]) {
        const resolvers = Promise.withResolvers<undefined>();
        enteredPages.set(pageNumber, resolvers);
        entered.push(resolvers.promise);
    }
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const pages = [1, 2, 3].map((pageNumber) =>
        previewOf(service, previewSender, {
            ...request,
            pageNumber: requirePageNumber(pageNumber),
        }),
    );
    await Promise.all(entered);

    expect(
        service.cancel(previewSender, {
            ...request,
            invalidateRawCache: false,
            retainPages: [2, 3],
        }),
    ).toBe(true);

    await expect(pages[0]).rejects.toMatchObject({name: 'AbortError'});
    expect(
        await Promise.race([
            pages[1]!.then(
                () => 'settled',
                () => 'settled',
            ),
            Promise.resolve('pending'),
        ]),
    ).toBe('pending');
    expect(service.cancel(previewSender, request)).toBe(true);
    await expect(pages[1]).rejects.toMatchObject({name: 'AbortError'});
    await expect(pages[2]).rejects.toMatchObject({name: 'AbortError'});
}

export async function scenarioLeavesTheRasterOfARetainedNavigationAloneAndRetiresItOnAFullCancellation(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = Promise.withResolvers<undefined>();
    deps.renderPage = vi.fn(async (_paths, _log, _page, _source, _outputPath, _dpi, _env, signal) => {
        entered.resolve(undefined);
        await waitForRelease(Promise.withResolvers<never>().promise, signal!);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const raw = previewOf(service, previewSender, {
        ...request,
        visible: true,
    });
    await entered.promise;

    service.cancel(previewSender, {
        ...request,
        invalidateRawCache: false,
        retainPages: [1],
    });
    expect(
        await Promise.race([
            raw.then(
                () => 'settled',
                () => 'settled',
            ),
            Promise.resolve('pending'),
        ]),
    ).toBe('pending');

    expect(service.cancel(previewSender, request)).toBe(true);
    await expect(raw).rejects.toMatchObject({name: 'AbortError'});
}

export async function scenarioRunsDetailTilesInASeparateLaneThatNeverCancelsTheVisibleBasePreview(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectSourceDpi = vi.fn(async () => 300);
    const baseRenderEntered = Promise.withResolvers<undefined>();
    const releaseBaseRender = Promise.withResolvers<undefined>();
    const originalSidecar = deps.runSidecar;
    let sidecarCalls = 0;
    const pendingBaseSignals: AbortSignal[] = [];
    deps.runSidecar = vi.fn(async (...args: Parameters<typeof originalSidecar>) => {
        sidecarCalls += 1;
        if (sidecarCalls === 2) {
            pendingBaseSignals.push(args[2]);
            baseRenderEntered.resolve(undefined);
            await waitForRelease(releaseBaseRender.promise, args[2]);
        }
        await originalSidecar(...args);
    });
    const originalRenderPage = deps.renderPage;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        if (args[5] !== 150) {
            throw new Error('detail lane executed');
        }
        await originalRenderPage(...args);
    });
    deps.renderPagePpm = vi.fn(async () => {
        throw new Error('detail lane executed');
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();

    const {basePreviewId} = await previewOf(service, previewSender, request);
    const pendingBase = previewOf(service, previewSender, {
        ...request,
        options: {
            ...request.options,
            thickness: 1,
        },
    });
    await baseRenderEntered.promise;
    const detail = previewOf(service, previewSender, {
        ...request,
        detail: {
            basePreviewId: basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.25,
                    yNormalized: 0.2,
                    widthNormalized: 0.5,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });

    await expect(detail).rejects.toThrow('detail lane executed');
    expect(pendingBaseSignals[0]?.aborted).toBe(false);
    releaseBaseRender.resolve(undefined);
    await expect(pendingBase).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioDoesNotRepublishAnInvalidatedRawRasterAfterItsRendererIgnoresCancellation(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const rasterEntered = Promise.withResolvers<undefined>();
    const releaseRaster = Promise.withResolvers<undefined>();
    let renderCalls = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        renderCalls += 1;
        if (renderCalls === 1) {
            rasterEntered.resolve(undefined);
            await releaseRaster.promise;
        }
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const pending = previewOf(service, previewSender, request);
    await rasterEntered.promise;

    expect(service.cancel(previewSender, request)).toBe(true);
    releaseRaster.resolve(undefined);
    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    await expect(previewOf(service, previewSender, request)).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioDoesNotRepublishInvalidatedBaseGeometryAfterItsSidecarIgnoresCancellation(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalSidecar = deps.runSidecar;
    const sidecarEntered = Promise.withResolvers<undefined>();
    const releaseSidecar = Promise.withResolvers<undefined>();
    deps.runSidecar = vi.fn(async (...args: Parameters<typeof originalSidecar>) => {
        sidecarEntered.resolve(undefined);
        await releaseSidecar.promise;
        await originalSidecar(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const pending = previewOf(service, previewSender, request);
    await sidecarEntered.promise;

    expect(service.cancel(previewSender, request)).toBe(true);
    releaseSidecar.resolve(undefined);
    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    // The canceled base never named itself, so no detail can refine it.
    await expect(
        service.preview(previewSender, {
            ...request,
            detail: {
                basePreviewId: 'never-published',
                viewports: {
                    full: {
                        xNormalized: 0,
                        yNormalized: 0,
                        widthNormalized: 1,
                        heightNormalized: 1,
                        rotationDegrees: 0,
                    },
                },
                outputMode: 'bw',
            },
        }),
    ).resolves.toEqual({canceled: true, staleBase: true});
}

export async function scenarioAbortsACleanedRequestWhenTheSameOwnerMovesToAnotherSourcePath(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const staleEntered = Promise.withResolvers<undefined>();
    const currentEntered = Promise.withResolvers<undefined>();
    const releaseCurrent = Promise.withResolvers<undefined>();
    const currentSignals: AbortSignal[] = [];
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        const signal = args[7]!;
        if (args[3] === request.sourcePdfPath) {
            staleEntered.resolve(undefined);
            await waitForRelease(Promise.withResolvers<never>().promise, signal);
            return;
        }
        currentSignals.push(signal);
        currentEntered.resolve(undefined);
        await waitForRelease(releaseCurrent.promise, signal);
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const stale = previewOf(service, previewSender, request);
    await staleEntered.promise;
    const currentRequest = {
        ...request,
        sourcePdfPath: '/replacement.pdf',
    };
    const current = previewOf(service, previewSender, currentRequest);
    await currentEntered.promise;

    await expect(stale).rejects.toMatchObject({name: 'AbortError'});
    expect(service.cancel(previewSender, request)).toBe(false);
    expect(currentSignals[0]?.aborted).toBe(false);
    releaseCurrent.resolve(undefined);
    await expect(current).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioAbortsAnInFlightRequestWhenTheSameOwnerMovesToAnotherDocumentRevision(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const staleEntered = Promise.withResolvers<undefined>();
    let renderCalls = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        renderCalls += 1;
        if (renderCalls === 1) {
            staleEntered.resolve(undefined);
            await waitForRelease(Promise.withResolvers<never>().promise, args[7]!);
            return;
        }
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();
    const stale = previewOf(service, previewSender, request);
    await staleEntered.promise;
    const current = previewOf(service, previewSender, {
        ...request,
        documentRevision: 'revision-2',
    });

    await expect(stale).rejects.toMatchObject({name: 'AbortError'});
    await expect(current).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioReusesTheRawPageRasterAcrossOptionChangesUntilTheDialogSessionIsInvalidated(): Promise<void> {
    const {service} = await previewFixture();
    const previewSender = sender();

    await expect(previewOf(service, previewSender, request)).resolves.toMatchObject({pageNumber: 1});
    service.cancel(previewSender, {
        ...request,
        invalidateRawCache: false,
    });
    await expect(
        previewOf(service, previewSender, {
            ...request,
            options: {
                ...request.options,
                thickness: 1,
            },
        }),
    ).resolves.toMatchObject({pageNumber: 1});

    service.cancel(previewSender, request);
    await expect(
        previewOf(service, previewSender, {
            ...request,
            options: {
                ...request.options,
                thickness: 2,
            },
        }),
    ).resolves.toMatchObject({pageNumber: 1});
    const rawEvents = previewSender.send.mock.calls
        .filter(([channel]) => channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onPreviewRaw)
        .map(([, event]) => event);
    expect(rawEvents).toEqual([
        expect.objectContaining({
            pageNumber: 1,
            totalPages: 3,
            rawWidthPx: 1,
            rawHeightPx: 1,
        }),
        expect.objectContaining({
            pageNumber: 1,
            totalPages: 3,
            rawWidthPx: 1,
            rawHeightPx: 1,
        }),
        expect.objectContaining({
            pageNumber: 1,
            totalPages: 3,
            rawWidthPx: 1,
            rawHeightPx: 1,
        }),
    ]);
}

export async function scenarioHasAlreadyPublishedTheRawPageWhenCleanedRenderingFails(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.runSidecar = vi.fn(async () => {
        throw new Error('invalid cleaned preview');
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();

    await expect(
        previewOf(service, previewSender, {
            ...request,
            visible: true,
        }),
    ).rejects.toThrow('invalid cleaned preview');
    expect(previewSender.send).toHaveBeenCalledWith(
        SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onPreviewRaw,
        expect.objectContaining({
            pageNumber: 1,
            totalPages: 3,
            rawWidthPx: 1,
            rawHeightPx: 1,
        }),
    );
}

export async function scenarioInvalidatesAStaleRawRasterWhenTheDocumentRevisionChanges(): Promise<void> {
    const {service} = await previewFixture();

    await expect(previewOf(service, sender(), request)).resolves.toMatchObject({pageNumber: 1});
    await expect(
        previewOf(service, sender(), {
            ...request,
            documentRevision: 'revision-2',
        }),
    ).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioInvalidatesAStaleRawRasterWhenTheSourceBytesChangeUnderAnUnchangedRevision(): Promise<void> {
    const {deps} = await previewDependencies();
    const statIdentities = ['100:1000', '100:1000', '100:2000'];
    deps.getSourceStatIdentity = vi.fn(async () => statIdentities.shift() ?? '100:2000');
    const service = scanCleanupPreviewLifecycle(deps);

    const previewSender = sender();
    await expect(previewOf(service, previewSender, request)).resolves.toMatchObject({pageNumber: 1});
    await expect(previewOf(service, previewSender, request)).resolves.toMatchObject({pageNumber: 1});

    await expect(previewOf(service, previewSender, request)).resolves.toMatchObject({pageNumber: 1});
    expect(
        previewSender.send.mock.calls.filter(([channel]) => channel === SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onPreviewRaw),
    ).toHaveLength(3);
}

export async function scenarioDoesNotCrossCancelPreviewsFromTwoWindowsOnTheSameDocument(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const firstEntered = Promise.withResolvers<undefined>();
    const secondEntered = Promise.withResolvers<undefined>();
    const releaseSecond = Promise.withResolvers<undefined>();
    let callCount = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        callCount += 1;
        if (callCount === 1) {
            firstEntered.resolve(undefined);
            await new Promise<void>((_resolve, reject) => args[7]?.addEventListener('abort', () => reject(args[7]?.reason), {once: true}));
            return;
        }
        secondEntered.resolve(undefined);
        await releaseSecond.promise;
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const firstSender = sender(1);
    const secondSender = sender(2);
    const first = previewOf(service, firstSender, request);
    await firstEntered.promise;
    const second = previewOf(service, secondSender, {
        ...request,
        ownerId: 'preview-owner-2',
    });
    await secondEntered.promise;

    expect(service.cancel(firstSender, request)).toBe(true);
    await expect(first).rejects.toMatchObject({name: 'AbortError'});
    releaseSecond.resolve(undefined);
    await expect(second).resolves.toMatchObject({pageNumber: 1});
}

export async function scenarioKeepsALiveReplacementReachableWhenAnOlderGenerationRetiresLate(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const gate = Promise.withResolvers<undefined>();
    let renders = 0;
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        renders += 1;
        await gate.promise;
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const previewWith = (thickness: number) =>
        previewOf(service, owner, {
            ...request,
            options: {
                ...request.options,
                thickness,
            },
        });

    // Three lingering keys for the same page, each superseding the ones
    // before it, and then a replacement that reuses the second key. The
    // lane now holds an older entry carrying the generation a counter taken
    // from the superseded list would hand to the live one.
    const first = previewWith(0);
    const second = previewWith(1);
    const third = previewWith(2);
    const replacement = previewWith(1);
    await expect(first).rejects.toMatchObject({name: 'AbortError'});
    await expect(second).rejects.toMatchObject({name: 'AbortError'});
    await expect(third).rejects.toMatchObject({name: 'AbortError'});
    await vi.waitFor(() => expect(renders).toBe(1));

    // The retired generation must not have taken the live replacement out
    // of the registry with it: an identical request adopts the run in
    // flight instead of starting a second render of the same page.
    const adopting = previewWith(1);
    expect(renders).toBe(1);
    gate.resolve(undefined);
    await expect(replacement).resolves.toMatchObject({pageNumber: 1});
    await expect(adopting).resolves.toMatchObject({pageNumber: 1});
    expect(renders).toBe(1);
}

export async function scenarioReadmitsAnAdoptedPrefetchAsTheVisiblePageAndDropsOneNothingCanAdmit(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.prefetchLeaseTimeoutMs = 30_000;
    const admissions: Array<{
        visibility: string;
        granted: boolean;
    }> = [];
    const granted = Promise.withResolvers<undefined>();
    // One native process is free, which is what a detection run at
    // capacity-1 leaves behind: a visible request fits, a prefetch does not.
    deps.runWithPreviewLease = vi.fn(async (ownerId, visibility, signal, _options, _rasterMaxPixels, work) => {
        expect(ownerId).toBe('scan-cleanup:1:preview-owner');
        const admission = {
            visibility,
            granted: false,
        };
        admissions.push(admission);
        if (visibility === 'prefetch') {
            return await new Promise<never>((_resolve, reject) => {
                signal.addEventListener(
                    'abort',
                    () => reject(signal.reason instanceof Error ? signal.reason : new DOMException('aborted', 'AbortError')),
                    {once: true},
                );
            });
        }
        admission.granted = true;
        granted.resolve(undefined);
        return await work();
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();

    // Page 1 is what the user is looking at, so page 2 is a prefetch.
    await previewOf(service, owner, {
        ...request,
        visible: true,
    });
    const prefetch = previewOf(service, owner, {
        ...request,
        pageNumber: requirePageNumber(2),
    });
    await vi.waitFor(() => expect(admissions).toHaveLength(2));
    // Navigating onto the prefetched page adopts its run, which is then
    // readmitted as the page the user is waiting on rather than left in a
    // queue behind detection.
    const navigated = previewOf(service, owner, {
        ...request,
        pageNumber: requirePageNumber(2),
        visible: true,
    });
    await granted.promise;

    await expect(prefetch).resolves.toMatchObject({pageNumber: 2});
    await expect(navigated).resolves.toMatchObject({pageNumber: 2});
    expect(admissions.map((admission) => admission.visibility)).toEqual(['visible', 'prefetch', 'visible']);
}

export async function scenarioDropsAPrefetchNothingAdmitsInsteadOfLeavingThePageCommittedToIt(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.prefetchLeaseTimeoutMs = 20;
    deps.runWithPreviewLease = vi.fn((_ownerId, visibility, signal, _options, _rasterMaxPixels, work) => {
        if (visibility === 'prefetch') {
            return new Promise<never>((_resolve, reject) => {
                signal.addEventListener(
                    'abort',
                    () => reject(signal.reason instanceof Error ? signal.reason : new DOMException('aborted', 'AbortError')),
                    {once: true},
                );
            });
        }
        return work();
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();

    await previewOf(service, owner, {
        ...request,
        visible: true,
    });
    const prefetch = service.preview(owner, {
        ...request,
        pageNumber: requirePageNumber(2),
    });

    await expect(prefetch).resolves.toEqual({canceled: true});
    // The dropped run is not adopted by the page turn that follows it: the
    // visible request renders page 2 for itself.
    await expect(
        previewOf(service, owner, {
            ...request,
            pageNumber: requirePageNumber(2),
            visible: true,
        }),
    ).resolves.toMatchObject({pageNumber: 2});
}

export async function scenarioDoesNotQueueForAPreviewLeaseWhenTheRunIsCanceledWhileItsWorkingCopyMaterializes(): Promise<void> {
    const {deps} = await previewDependencies();
    const materializing = Promise.withResolvers<undefined>();
    const finishMaterializing = Promise.withResolvers<undefined>();
    // Materialization is the one await between the run's abort check and the
    // lease it queues for, so a cancellation that lands here is the one the
    // lease has to see.
    deps.materializeWorkingCopy = vi.fn(async (sourcePdfPath: string) => {
        materializing.resolve(undefined);
        await finishMaterializing.promise;
        return {
            logicalRef: sourcePdfPath,
            physicalWorkingCopyPath: sourcePdfPath,
            sourceFingerprint: '',
        };
    });
    const runWithPreviewLease = vi.fn((_ownerId, _visibility, _signal, _options, _rasterMaxPixels, work: () => Promise<unknown>) => work());
    deps.runWithPreviewLease = runWithPreviewLease as NonNullable<typeof deps.runWithPreviewLease>;
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();

    const pending = service.preview(owner, {
        ...request,
        visible: true,
    });
    await materializing.promise;
    expect(service.cancel(owner, request)).toBe(true);
    finishMaterializing.resolve(undefined);

    await expect(pending).resolves.toEqual({canceled: true});
    expect(runWithPreviewLease).not.toHaveBeenCalled();
}

export async function scenarioSettlesACanceledPreviewWhenItsWorkingCopyRegistrationDisappearsDuringMaterialization(): Promise<void> {
    const {deps} = await previewDependencies();
    const materializing = Promise.withResolvers<undefined>();
    const finishMaterializing = Promise.withResolvers<undefined>();
    deps.materializeWorkingCopy = vi.fn(async () => {
        materializing.resolve(undefined);
        await finishMaterializing.promise;
        throw new Error('Working copy path is not managed by this owner');
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();

    const pending = service.preview(owner, {
        ...request,
        visible: true,
    });
    await materializing.promise;
    expect(service.cancel(owner, request)).toBe(true);
    finishMaterializing.resolve(undefined);

    await expect(pending).resolves.toEqual({canceled: true});
}

export async function scenarioSchedulesAPageSwitchDuringDetectionInsteadOfPilingNativeProcessesOntoTheHost(): Promise<void> {
    const {deps} = await previewDependencies();
    const {capacity} = mainJobBroker.getSnapshot();
    deps.getPageCount = vi.fn(async () => 8);
    deps.getPageSizes = vi.fn(async () =>
        Array.from({length: 8}, (_, index) => ({
            ...DOCUMENT_PAGE_SIZES[0]!,
            pageNumber: index + 1,
        })),
    );
    let liveNatives = 0;
    let peakNatives = 0;
    const trackNative = async <T>(run: () => Promise<T>) => {
        liveNatives += 1;
        peakNatives = Math.max(peakNatives, liveNatives);
        try {
            return await run();
        } finally {
            liveNatives -= 1;
        }
    };
    // Detection parks on the pages the previews never ask for, so its lease
    // is held by exactly `rasterConcurrency` live rasterisers while the page
    // switch arrives.
    const heldDetectionRasters = Promise.withResolvers<undefined>();
    const originalRenderPage = deps.renderPage;
    deps.renderPage = vi.fn((...args) =>
        trackNative(async () => {
            if (args[2] > 3) {
                await heldDetectionRasters.promise;
            }
            await originalRenderPage(args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7]);
        }),
    );
    const originalRunSidecar = deps.runSidecar;
    const heldPreviewSidecars = Promise.withResolvers<undefined>();
    let previewSidecars = 0;
    deps.runSidecar = vi.fn((...args) =>
        trackNative(async () => {
            const manifestPath = args[1];
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                operation: string;
                pages: unknown[];
            };
            if (manifest.operation !== 'analyze') {
                previewSidecars += 1;
                await heldPreviewSidecars.promise;
                await originalRunSidecar(args[0], args[1], args[2], args[3], args[4]);
                return;
            }
            await writeDetectionMetadata(manifestPath);
            for (let pageNumber = 1; pageNumber <= manifest.pages.length; pageNumber += 1) {
                args[4]({
                    stage: 'page-complete',
                    completedPages: pageNumber,
                    totalPages: manifest.pages.length,
                    pageNumber,
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                });
            }
        }),
    );
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const started = await service.detectAll(owner, detectionRequest);
    await vi.waitFor(() => expect(liveNatives).toBe(capacity.nativeProcesses - 1));

    const previewPage = (pageNumber: number, visible = false) =>
        previewOf(service, owner, {
            ...request,
            pageNumber: requirePageNumber(pageNumber),
            ...(visible ? {visible: true} : {}),
        });
    const visiblePreview = previewPage(1, true);
    // The page the user navigates onto is served while detection still holds
    // its lease: its raw raster reaches the renderer without waiting for the
    // job, and a whole sidecar run before the cleaned outputs.
    await vi.waitFor(() =>
        expect(owner.send).toHaveBeenCalledWith(
            SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onPreviewRaw,
            expect.objectContaining({pageNumber: 1}),
        ),
    );
    const prefetched = [previewPage(2), previewPage(3)];
    // The visible page reaches its sidecar; the two prefetches are scheduled
    // behind the machine rather than added to it.
    // Detection's own analysis may already be running: it starts as soon as
    // its first page image exists rather than after a whole batch.
    await vi.waitFor(() => expect(previewSidecars).toBe(1));
    expect(liveNatives).toBe(capacity.nativeProcesses);
    expect(peakNatives).toBe(capacity.nativeProcesses);
    expect(service.getDetectionJobState(owner, started.jobId, request)?.status).toBe('running');

    heldPreviewSidecars.resolve(undefined);
    expect((await visiblePreview).pageNumber).toBe(1);
    expect(service.getDetectionJobState(owner, started.jobId, request)?.status).toBe('running');
    heldDetectionRasters.resolve(undefined);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, request)?.status).toBe('completed'));
    expect((await Promise.all(prefetched)).map((result) => result.pageNumber)).toEqual([2, 3]);
    expect(peakNatives).toBe(capacity.nativeProcesses);
}

export async function scenarioLeasesAVisiblePreviewAheadOfAPrefetchOfTheSameDocument(): Promise<void> {
    const {deps} = await previewDependencies();
    const acquire = vi.spyOn(mainJobBroker, 'acquire');
    try {
        const service = scanCleanupPreviewLifecycle(deps);
        const owner = sender();
        await previewOf(service, owner, {
            ...request,
            visible: true,
        });
        await previewOf(service, owner, {
            ...request,
            pageNumber: requirePageNumber(2),
        });

        const priorities = acquire.mock.calls
            .filter(([request_]) => request_.kind === 'scan-cleanup-preview')
            .map(([request_]) => ({
                admissionClass: request_.admissionClass,
                ownerId: request_.ownerId,
                perOwnerLimit: request_.perOwnerLimit,
                priority: request_.priority,
                nativeProcesses: request_.resources.nativeProcesses,
            }));
        expect(priorities).toEqual([
            {
                admissionClass: undefined,
                ownerId: 'scan-cleanup:1:preview-owner',
                perOwnerLimit: undefined,
                priority: 'visible',
                nativeProcesses: 1,
            },
            {
                admissionClass: undefined,
                ownerId: 'scan-cleanup:1:preview-owner',
                perOwnerLimit: undefined,
                priority: 'background',
                nativeProcesses: 1,
            },
        ]);
    } finally {
        acquire.mockRestore();
    }
}

export async function scenarioTrustedMrcAutomaticBwPreview(): Promise<void> {
    await runTrustedMrcPreview('auto', 'mixed');
}

export async function scenarioTrustedMrcExplicitBwPreview(): Promise<void> {
    await runTrustedMrcPreview('bw', undefined);
}

export async function scenarioRasterCanvasCacheOrderIndependence(): Promise<void> {
    await runCanvasCacheOrderPreview(false);
}

export async function scenarioLosslessCanvasCacheOrderIndependence(): Promise<void> {
    await runCanvasCacheOrderPreview(true);
}

export async function scenarioDestroyedInFlightCancellation(): Promise<void> {
    await runRendererCancellation('destroyed');
}

export async function scenarioRenderProcessGoneInFlightCancellation(): Promise<void> {
    await runRendererCancellation('render-process-gone');
}

export async function scenarioPreservesComposedResourcesAcrossTwoOwnersAndDisposesThem(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const owner1 = lifecycleSender(101);
    const owner2 = lifecycleSender(202);
    const stores: Array<{
        store: IPdfPageSizeStore;
        closed: boolean;
        reads: number;
    }> = [];
    const handles = new Set<{close: () => Promise<void>}>();
    let activeLeases = 0;
    const detailEntered = Promise.withResolvers<undefined>();
    const detailRelease = Promise.withResolvers<undefined>();
    const detectionEntered = Promise.withResolvers<undefined>();
    const detectionRelease = Promise.withResolvers<undefined>();
    const ownerOneEntered = Promise.withResolvers<undefined>();
    const ownerOneRelease = Promise.withResolvers<undefined>();
    const originalOpen = deps.fileSystem!.open;
    const originalLegacyOpen = deps.open;
    const originalSidecar = deps.runSidecar;
    let ownerOneActive = false;
    let detailMetadataPath: string | undefined;
    let detailRasterPath: string | undefined;
    let detailBasePath: string | undefined;
    let detailResultPath: string | undefined;
    let ownerTwoRasterPath: string | undefined;

    deps.detectSourceDpi = vi.fn(async () => 300);

    deps.getPageSizeStore = async () => {
        const closed = {value: false};
        let reads = 0;
        const assertOpen = () => {
            if (closed.value) {
                throw new Error('page-size store is closed');
            }
        };
        const store: IPdfPageSizeStore = {
            pageCount: DOCUMENT_PAGE_SIZES.length,
            getPage: async (pageNumber) => {
                assertOpen();
                reads += 1;
                return DOCUMENT_PAGE_SIZES[pageNumber - 1]!;
            },
            readRange: async (first, last) => {
                assertOpen();
                reads += 1;
                return DOCUMENT_PAGE_SIZES.slice(first - 1, last - 1);
            },
            forEachChunk: async (onChunk) => {
                assertOpen();
                reads += 1;
                await onChunk({
                    chunkIndex: 0,
                    firstPageNumber: 1,
                    pageCount: DOCUMENT_PAGE_SIZES.length,
                    offset: 0,
                    byteLength: DOCUMENT_PAGE_SIZES.length,
                    pages: DOCUMENT_PAGE_SIZES,
                });
            },
            close: async () => {
                closed.value = true;
            },
        };
        stores.push({
            store,
            get closed() {
                return closed.value;
            },
            get reads() {
                return reads;
            },
        });
        return store;
    };
    const trackHandle = async <T extends {close: () => Promise<void>}>(handle: T) => {
        const close = handle.close.bind(handle);
        let closed = false;
        handles.add(handle);
        handle.close = async () => {
            if (!closed) {
                closed = true;
                handles.delete(handle);
                await close();
            }
        };
        return handle;
    };
    deps.fileSystem = {
        ...deps.fileSystem!,
        open: async (...args) => trackHandle(await originalOpen(...args)),
    };
    deps.open = async (...args) => trackHandle(await originalLegacyOpen!(...args));
    deps.runWithPreviewLease = async (_ownerId, _visibility, _signal, _options, _rasterMaxPixels, work) => {
        activeLeases += 1;
        try {
            return await work();
        } finally {
            activeLeases = Math.max(0, activeLeases - 1);
        }
    };
    deps.runWithDetectionLease = async (_ownerId, _signal, _policy, _options, work) => {
        activeLeases += 1;
        try {
            return await work();
        } finally {
            activeLeases = Math.max(0, activeLeases - 1);
        }
    };
    deps.runSidecar = vi.fn(async (binaryPath, manifestPath, signal, log, onProgress, options) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            operation?: string;
            pages: Array<{
                inputPath?: string;
                detailRenderPlan?: {
                    baseMetadataPath?: string;
                    baseRasterPath?: string;
                    baseCleanedRasterPath?: string;
                };
                outputs: Array<{outputPath: string}>;
            }>;
        };
        const page = manifest.pages[0]!;
        if (manifest.operation === 'analyze') {
            await writeDetectionMetadata(manifestPath);
            detectionEntered.resolve(undefined);
            await waitForRelease(detectionRelease.promise, signal);
        } else if (ownerOneActive) {
            ownerOneEntered.resolve(undefined);
            await waitForRelease(ownerOneRelease.promise, signal);
        } else if (page.detailRenderPlan !== undefined) {
            const plan = page.detailRenderPlan;
            for (const path of [plan.baseMetadataPath, plan.baseRasterPath, plan.baseCleanedRasterPath]) {
                if (path !== undefined) {
                    expect(isPathWithinRoot(path, dir)).toBe(true);
                }
            }
            detailMetadataPath = plan.baseMetadataPath;
            detailRasterPath = plan.baseRasterPath;
            detailBasePath = plan.baseCleanedRasterPath;
            detailEntered.resolve(undefined);
            await waitForRelease(detailRelease.promise, signal);
        } else {
            ownerTwoRasterPath = page.inputPath;
        }
        detailResultPath = page.outputs[0]?.outputPath;
        await originalSidecar(binaryPath, manifestPath, signal, log, onProgress, options);
    });

    const service = scanCleanupPreviewLifecycle(deps);
    const composedRequest = {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
        layoutDetectionComplete: true,
    };
    const {basePreviewId} = await previewOf(service, owner2, composedRequest);
    const detail = previewOf(service, owner2, {
        ...composedRequest,
        requestId: requireRequestId('preview-detail-request'),
        detail: {
            basePreviewId: basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.25,
                    yNormalized: 0.2,
                    widthNormalized: 0.5,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });
    await detailEntered.promise;
    ownerOneActive = true;
    const ownerOnePreview = previewOf(service, owner1, {
        ...composedRequest,
        ownerId: 'owner-1',
        pageNumber: requirePageNumber(2),
    });
    await ownerOneEntered.promise;
    expect(
        service.cancel(owner1, {
            ownerId: 'owner-1',
            documentRevision: request.documentRevision,
            sourcePdfPath: request.sourcePdfPath,
        }),
    ).toBe(true);
    await expect(ownerOnePreview).rejects.toMatchObject({name: 'AbortError'});
    const detection = await service.detectAll(owner2, detectionRequest);
    await detectionEntered.promise;
    expect(detailBasePath).toBeDefined();
    expect(ownerTwoRasterPath).toBeDefined();
    await expect(stat(ownerTwoRasterPath!)).resolves.toBeDefined();
    await expect(stat(detailMetadataPath!)).resolves.toBeDefined();
    await expect(stat(detailRasterPath!)).resolves.toBeDefined();
    await expect(stat(detailBasePath!)).resolves.toBeDefined();
    const resultStorePaths = (await readdir(dir)).filter((name) => name.startsWith('scan-cleanup-results-'));
    expect(resultStorePaths).not.toHaveLength(0);
    expect(stores.some((entry) => entry.reads > 0)).toBe(true);
    expect(stores.some((entry) => !entry.closed)).toBe(true);
    expect(service.getDetectionJobState(owner2, detection.jobId, detectionRequest)?.status).toBe('running');
    detailRelease.resolve(undefined);
    await expect(detail).resolves.toMatchObject({pageNumber: 1});
    await service.dispose();
    expect(activeLeases).toBe(0);
    expect(handles.size).toBe(0);
    expect(stores.every((entry) => entry.closed)).toBe(true);
    expect(owner1.listenerCount('destroyed')).toBe(0);
    expect(owner1.listenerCount('render-process-gone')).toBe(0);
    expect(owner2.listenerCount('destroyed')).toBe(0);
    expect(owner2.listenerCount('render-process-gone')).toBe(0);
    expect(detailResultPath).toContain(dir);
    await expect(readdir(dir)).resolves.toHaveLength(0);
}
describe('scanCleanupPreviewCompositionTest', () => {
    it('composes the public owners and exposes their disposal handoff', async () => {
        const composition = scanCleanupPreviewLifecycle(defaultDependencies);
        expect(composition).toHaveProperty('preview');
        expect(composition).toHaveProperty('detectAll');
        await expect(composition.dispose()).resolves.toBeUndefined();
    });
    it('keeps the native, filesystem, and policy capabilities composed at one boundary', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-preview-defaults-test-'));
        try {
            const sourcePath = join(scratch, 'source.pdf');
            await writeFile(sourcePath, 'fixture');
            const entries = await defaultDependencies.fileSystem!.readdir(scratch, {withFileTypes: true});
            expect(entries.map((entry) => entry.name)).toEqual(['source.pdf']);
            await expect(defaultDependencies.getSourceStatIdentity!(sourcePath)).resolves.toMatch(/^\d+:\d+$/u);
            expect(defaultDependencies.getPageSizeStore).toBeDefined();
            const rasterPolicy = defaultDependencies.resolveRasterAdmissionPolicy();
            expect(rasterPolicy.rasterConcurrency).toBeGreaterThan(0);
            // Native detection sizes its page workers from host memory.
            expect(rasterPolicy.totalRamBytes).toBe(HOST_RAM_BYTES);
            const signal = new AbortController().signal;
            await expect(
                defaultDependencies.runWithDetectionLease!(
                    'scan-cleanup-defaults-test',
                    signal,
                    rasterPolicy,
                    undefined,
                    async (brokerRun) => {
                        expect(getActiveJobBrokerLease(brokerRun)).toBeDefined();
                        return 'detection-ok';
                    },
                ),
            ).resolves.toBe('detection-ok');
            await expect(
                defaultDependencies.runWithPreviewLease!(
                    'scan-cleanup-defaults-test',
                    'visible',
                    signal,
                    undefined,
                    undefined,
                    async (brokerRun) => {
                        expect(getActiveJobBrokerLease(brokerRun)).toBeDefined();
                        return 'preview-ok';
                    },
                ),
            ).resolves.toBe('preview-ok');
            expect(defaultDependencies.resolvePageOpsBinary()).toSatisfy((value) => value === null || typeof value === 'string');
            expect(defaultDependencies.getPdftoppmBinary()).toEqual(expect.any(String));
            const probe = vi.mocked(probeDesktopPageOpsRasterCapabilities);
            probe.mockResolvedValueOnce(true);
            await expect(defaultDependencies.isRasterDetectionAvailable!()).resolves.toBe(true);
            expect(probe).toHaveBeenCalledWith(defaultDependencies.resolvePageOpsBinary(), expect.any(String));
            await expect(readFile(sourcePath, 'utf8')).resolves.toBe('fixture');
        } finally {
            await rm(scratch, {
                recursive: true,
                force: true,
            });
        }
    });
    it('derives raster residency from the configured canvas pixel budget', () => {
        const bilevel: TScanCleanupRasterBudgetOptions = {
            preserveOriginalQuality: false,
            outputMode: 'bw',
            pageOverrides: {},
        };
        expect(resolveScanCleanupPreviewRasterSlotResidentBytes(bilevel)).toBe(640_000_000);
        expect(
            resolveScanCleanupPreviewRasterSlotResidentBytes({
                ...bilevel,
                outputMode: 'color',
            }),
        ).toBe(320_000_000);
        expect(
            resolveScanCleanupPreviewRasterSlotResidentBytes({
                ...bilevel,
                preserveOriginalQuality: true,
            }),
        ).toBe(320_000_000);
        expect(
            resolveScanCleanupPreviewRasterSlotResidentBytes({
                ...bilevel,
                outputMode: 'auto',
            }),
        ).toBe(640_000_000);
        expect(
            resolveScanCleanupPreviewRasterSlotResidentBytes({
                ...bilevel,
                outputMode: 'color',
                pageOverrides: {
                    '1': {
                        rotationDegrees: 0,
                        layoutOverride: 'auto',
                        excluded: false,
                        manualSplit: null,
                        outputModeOverride: 'bw',
                    },
                },
            }),
        ).toBe(640_000_000);
    });
    it('caps the admitted raster budget to a low-memory broker capacity', () => {
        const capacity = {
            cpuTokens: 2,
            estimatedResidentBytes: 256 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 4,
        };
        const policy = resolveScanCleanupPreviewRasterAdmissionPolicy(capacity, {
            preserveOriginalQuality: false,
            outputMode: 'color',
            pageOverrides: {},
        });
        expect(policy.rasterConcurrency).toBe(1);
        expect(policy.rasterMaxPixels).toBe(67_108_864);
        expect(resolveScanCleanupPreviewRasterSlotResidentBytes(undefined, policy.rasterMaxPixels)).toBe(capacity.estimatedResidentBytes);
    });
    it('admits a low-memory preview lease with its reduced raster reservation', async () => {
        const previousCapacity = mainJobBroker.getSnapshot().capacity;
        const capacity = {
            cpuTokens: 2,
            estimatedResidentBytes: 256 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 4,
        };
        mainJobBroker.reconfigureCapacity(capacity);
        try {
            const signal = new AbortController().signal;
            const rasterPolicy = defaultDependencies.resolveRasterAdmissionPolicy!();
            await expect(
                defaultDependencies.runWithDetectionLease!(
                    'scan-cleanup-low-memory-test',
                    signal,
                    rasterPolicy,
                    undefined,
                    async (brokerRun) => {
                        expect(getActiveJobBrokerLease(brokerRun)).toBeDefined();
                        return 'detection-ok';
                    },
                ),
            ).resolves.toBe('detection-ok');
            await expect(
                defaultDependencies.runWithPreviewLease!(
                    'scan-cleanup-low-memory-test',
                    'visible',
                    signal,
                    undefined,
                    undefined,
                    async (brokerRun) => {
                        expect(getActiveJobBrokerLease(brokerRun)).toBeDefined();
                        return 'preview-ok';
                    },
                ),
            ).resolves.toBe('preview-ok');
        } finally {
            mainJobBroker.reconfigureCapacity(previousCapacity);
        }
    });
    it('binds broker proof sinks across concurrent detection and preview under full bulk capacity', async () => {
        const previousCapacity = mainJobBroker.getSnapshot().capacity;
        const lowTierCapacity = {
            cpuTokens: 2,
            estimatedResidentBytes: 12 * 1024 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 4,
        };
        mainJobBroker.reconfigureCapacity(lowTierCapacity);
        try {
            const {deps} = await createScanCleanupPreviewTestContext(dirs, {
                runWithDetectionLease: defaultDependencies.runWithDetectionLease!,
                runWithPreviewLease: defaultDependencies.runWithPreviewLease!,
            });
            const originalRenderPage = deps.renderPage;
            const originalSidecar = deps.runSidecar;
            const previewEntered = Promise.withResolvers<undefined>();
            const releasePreview = Promise.withResolvers<undefined>();
            const observedLeaseTokens = {
                detectionSidecar: [] as string[],
                detectionBatch: [] as string[],
                previewRender: [] as string[],
                previewSidecar: [] as string[],
            };
            let observedDetectionBatchPages = 0;
            const runUnderBrokerLikeNativeCommand = async <T>(
                brokerRun: IJobBrokerRunContext | undefined,
                work: () => Promise<T>,
            ): Promise<T> => {
                if (getActiveJobBrokerLease(brokerRun) !== undefined) {
                    return work();
                }
                return mainJobBroker.run(
                    {
                        ownerId: 'native-command:test',
                        kind: 'native-command',
                        priority: 'user',
                        admissionClass: 'leaf',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 128 * 1024 * 1024,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    },
                    work,
                );
            };
            deps.renderPageBatch = vi.fn(async (input) =>
                runUnderBrokerLikeNativeCommand(input.brokerRun, async () => {
                    const held = getActiveJobBrokerLease(input.brokerRun);
                    if (held) {
                        observedLeaseTokens.detectionBatch.push(held.token);
                        observedDetectionBatchPages += input.targets.length;
                    }
                    const results = [];
                    for (const target of input.targets) {
                        await writeFile(target.outputPath, PNG);
                        input.onPageRendered?.(target.pageNumber);
                        results.push({
                            pageNumber: target.pageNumber,
                            width: 1,
                            height: 1,
                        });
                    }
                    return results;
                }),
            );
            deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) =>
                runUnderBrokerLikeNativeCommand(args[13], async () => {
                    const held = getActiveJobBrokerLease(args[13]);
                    if (held) {
                        observedLeaseTokens.previewRender.push(held.token);
                    }
                    await originalRenderPage(...args);
                }),
            );
            deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress, options) =>
                runUnderBrokerLikeNativeCommand(options?.brokerRun, async () => {
                    const held = getActiveJobBrokerLease(options?.brokerRun);
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                        operation?: string;
                        pages: Array<{
                            inputPath: string;
                            sourcePageIndex: number;
                        }>;
                    };
                    if (manifest.operation !== 'analyze') {
                        if (held) {
                            observedLeaseTokens.previewSidecar.push(held.token);
                        }
                        previewEntered.resolve(undefined);
                        await releasePreview.promise;
                        await originalSidecar(binary, manifestPath, signal, log, onProgress, options);
                        return;
                    }
                    if (held) {
                        observedLeaseTokens.detectionSidecar.push(held.token);
                    }
                    // Wait until preview also holds its bulk slot so bulk capacity is 100% full,
                    // then demand pages 2 and 3 while the detection sidecar stays running.
                    await previewEntered.promise;
                    await writeDetectionMetadata(manifestPath);
                    for (const page of manifest.pages) {
                        const pageNumber = page.sourcePageIndex + 1;
                        await onProgress({
                            stage: 'page-input-required',
                            completedPages: pageNumber - 1,
                            totalPages: manifest.pages.length,
                            pageNumber,
                        });
                        await vi.waitFor(async () => {
                            expect((await stat(page.inputPath)).isFile()).toBe(true);
                        });
                        await onProgress({
                            stage: 'page-input-released',
                            completedPages: pageNumber - 1,
                            totalPages: manifest.pages.length,
                            pageNumber,
                        });
                        await onProgress({
                            stage: 'page-complete',
                            completedPages: pageNumber,
                            totalPages: manifest.pages.length,
                            pageNumber,
                            classification: 'single-uncut-page',
                            confidence: 0.9,
                        });
                    }
                }),
            );
            const service = scanCleanupPreviewLifecycle(deps);
            const owner = sender();
            try {
                const previewPromise = previewOf(service, owner, {
                    ...request,
                    visible: true,
                });
                const started = await service.detectAll(owner, detectionRequest);
                await vi.waitFor(() =>
                    expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'),
                );
                releasePreview.resolve(undefined);
                await expect(previewPromise).resolves.toMatchObject({pageNumber: 1});
            } finally {
                await service.dispose();
            }
            expect(observedLeaseTokens.detectionSidecar).toHaveLength(1);
            expect(observedLeaseTokens.detectionBatch.length).toBeGreaterThanOrEqual(1);
            expect(observedDetectionBatchPages).toBeGreaterThanOrEqual(2);
            expect(new Set([...observedLeaseTokens.detectionSidecar, ...observedLeaseTokens.detectionBatch]).size).toBe(1);
            expect(observedLeaseTokens.previewSidecar).toHaveLength(1);
            expect(observedLeaseTokens.previewSidecar[0]).not.toBe(observedLeaseTokens.detectionSidecar[0]);
            expect(observedLeaseTokens.previewRender.length).toBeGreaterThan(0);
            expect(observedLeaseTokens.previewRender.every((token) => token === observedLeaseTokens.previewSidecar[0])).toBe(true);
            expect(mainJobBroker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
            });
        } finally {
            mainJobBroker.reconfigureCapacity(previousCapacity);
        }
    });

    it('delivers termination proofs once to the owner when bindScanCleanupTerminationProof is nested on the same context', async () => {
        const {bindScanCleanupTerminationProof} = await import('@electron/features/scan-cleanup/scanCleanupPreviewShared');
        const ownerProofs: Array<Promise<boolean>> = [];
        const localSidecarProofs: Array<Promise<boolean>> = [];
        const localBatchProofs: Array<Promise<boolean>> = [];
        const proof = Promise.resolve(true);

        await mainJobBroker.run(
            {
                ownerId: 'nested-bind-test',
                kind: 'scan-cleanup-preview',
                priority: 'visible',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                const trackedBrokerRun: IJobBrokerRunContext = {
                    ...brokerRun,
                    onTerminationProof: (p) => {
                        ownerProofs.push(p);
                        brokerRun.onTerminationProof(p);
                    },
                };
                const baseDeps = {
                    getTempDir: () => '/tmp',
                    renderPage: vi.fn(async () => undefined),
                    renderPagePpm: vi.fn(async () => undefined),
                    renderPageBatch: vi.fn(async (input) => {
                        input.brokerRun?.onTerminationProof(proof);
                        return [];
                    }),
                    runSidecar: vi.fn(async (_b, _m, _s, _l, _p, options) => {
                        options?.brokerRun?.onTerminationProof(proof);
                    }),
                };
                const boundOnce = bindScanCleanupTerminationProof(baseDeps, trackedBrokerRun);
                const boundTwice = bindScanCleanupTerminationProof(boundOnce, trackedBrokerRun);

                const signal = new AbortController().signal;
                await boundTwice.runSidecar(
                    '/bin/sidecar',
                    '/tmp/m.json',
                    signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: '/tmp',
                        onTerminationProof: (p: Promise<boolean>) => {
                            localSidecarProofs.push(p);
                        },
                    },
                );
                await boundTwice.renderPageBatch!({
                    dpi: 150,
                    log: () => undefined,
                    pdftoppmBinary: '/bin/pdftoppm',
                    signal,
                    sourcePdfPath: '/tmp/source.pdf',
                    targets: [],
                    onTerminationProof: (p: Promise<boolean>) => {
                        localBatchProofs.push(p);
                    },
                });
            },
        );

        expect(localSidecarProofs).toEqual([proof]);
        expect(localBatchProofs).toEqual([proof]);
        expect(ownerProofs).toEqual([proof, proof]);
    });

    it('forwards the owning brokerRun lease into shared detectRasterPages probes', async () => {
        const {deps} = await createScanCleanupPreviewTestContext(dirs, {
            runWithDetectionLease: defaultDependencies.runWithDetectionLease!,
            runWithPreviewLease: defaultDependencies.runWithPreviewLease!,
        });
        const observedProbeLeases: string[] = [];
        deps.isRasterDetectionAvailable = () => true;
        deps.detectRasterPages = vi.fn(async (_sourcePdfPath, _signal, pageNumbers: readonly number[] = [], brokerRun) => {
            const activeLease = getActiveJobBrokerLease(brokerRun, mainJobBroker);
            if (activeLease) {
                observedProbeLeases.push(activeLease.token);
            }
            return createScanCleanupPageRasterSource({
                pages: pageNumbers,
                sourceDpiByPage: new Map(pageNumbers.map((pageNumber: number) => [pageNumber, 300] as const)),
            });
        });
        const service = scanCleanupPreviewLifecycle(deps);
        const owner = sender();
        try {
            await expect(
                previewOf(service, owner, {
                    ...request,
                    visible: true,
                }),
            ).resolves.toMatchObject({pageNumber: 1});
        } finally {
            await service.dispose();
        }
        expect(observedProbeLeases.length).toBeGreaterThan(0);
    });

    it('reports raster detection unavailable when the asynchronous capability check resolves false', async () => {
        const {scanCleanupRasterRetention} = await import('@electron/features/scan-cleanup/scanCleanupRasterRetention');
        const {dir, deps} = await createScanCleanupPreviewTestContext(dirs);
        const capability = Promise.withResolvers<boolean>();
        deps.isRasterDetectionAvailable = () => capability.promise;
        const retention = scanCleanupRasterRetention(deps);
        const doc = await retention.openDocument({sourcePdfPath: join(dir, 'source.pdf'), documentRevision: 'rev-1'});
        try {
            const source = retention.rasterPageSource(doc, new AbortController().signal);
            capability.resolve(false);
            await expect(source).resolves.toMatchObject({detected: false});
        } finally {
            await retention.release(doc);
            await retention.dispose();
        }
    });

    it('serves both a sibling preview and an immediate replacement cleanly when the starting preview cancels during sourceDpi', async () => {
        const {scanCleanupRasterRetention} = await import('@electron/features/scan-cleanup/scanCleanupRasterRetention');
        const {dir, deps} = await createScanCleanupPreviewTestContext(dirs);
        const firstProbeStarted = Promise.withResolvers<AbortSignal>();
        const finishFirstProbeTermination = Promise.withResolvers<void>();
        let callCount = 0;
        deps.detectSourceDpi = vi.fn(async (_pdfPath, _pageNumber, probeSignal) => {
            callCount += 1;
            if (callCount === 1) {
                firstProbeStarted.resolve(probeSignal);
                // Simulate a child process that takes time to finish terminating after abort.
                await finishFirstProbeTermination.promise;
                throw probeSignal.reason ?? new DOMException('Aborted', 'AbortError');
            }
            expect(probeSignal.aborted).toBe(false);
            return 300;
        });
        const retention = scanCleanupRasterRetention(deps);
        const doc = await retention.openDocument({
            sourcePdfPath: join(dir, 'source.pdf'),
            documentRevision: 'rev-1',
        });
        const firstController = new AbortController();
        const siblingController = new AbortController();
        const replacementController = new AbortController();

        try {
            await mainJobBroker.run(
                {
                    ownerId: 'preview-1',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 128 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                },
                async (run1) => {
                    const firstRead = retention.sourceDpi(doc, 1, firstController.signal, run1);
                    const probeSignal = await firstProbeStarted.promise;
                    const siblingRead = retention.sourceDpi(doc, 1, siblingController.signal, run1);

                    firstController.abort(new DOMException('First canceled', 'AbortError'));
                    await expect(firstRead).rejects.toMatchObject({name: 'AbortError'});
                    expect(probeSignal.aborted).toBe(true);

                    // Replacement arrives BEFORE the canceled probe has finished terminating.
                    const replacementRead = retention.sourceDpi(doc, 1, replacementController.signal, run1);
                    await expect(replacementRead).resolves.toBe(300);

                    finishFirstProbeTermination.resolve();
                    await expect(siblingRead).resolves.toBe(300);
                },
            );
        } finally {
            await retention.release(doc);
            await retention.dispose();
        }
    });

    it('retains only one owning lease when a shared sourceDpi probe fails with unproven termination', async () => {
        const {scanCleanupRasterRetention} = await import('@electron/features/scan-cleanup/scanCleanupRasterRetention');
        const {dir, deps} = await createScanCleanupPreviewTestContext(dirs);
        const probeStarted = Promise.withResolvers<IJobBrokerRunContext | undefined>();
        const releaseUnproven = Promise.withResolvers<void>();
        const unprovenProof = Promise.withResolvers<boolean>();
        deps.detectSourceDpi = vi.fn(async (_pdfPath, _pageNumber, _probeSignal, brokerRun) => {
            probeStarted.resolve(brokerRun);
            await releaseUnproven.promise;
            brokerRun?.onTerminationProof(unprovenProof.promise);
            throw markUnprovenNativeTermination(new Error('pdfimages hung'), 'pdfimages still alive');
        });
        const retention = scanCleanupRasterRetention(deps);
        const doc = await retention.openDocument({
            sourcePdfPath: join(dir, 'source.pdf'),
            documentRevision: 'rev-unproven',
        });
        const prevCap = mainJobBroker.getSnapshot().capacity;
        mainJobBroker.reconfigureCapacity({
            cpuTokens: 2,
            estimatedResidentBytes: 4 * 1024 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 4,
        });
        try {
            const firstDone = mainJobBroker
                .run(
                    {
                        ownerId: 'preview-owner-1',
                        kind: 'scan-cleanup-preview',
                        priority: 'visible',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 128 * 1024 * 1024,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    },
                    (run1) => retention.sourceDpi(doc, 1, new AbortController().signal, run1),
                )
                .catch(() => 'failed-1');
            await probeStarted.promise;
            const secondDone = mainJobBroker
                .run(
                    {
                        ownerId: 'preview-owner-2',
                        kind: 'scan-cleanup-preview',
                        priority: 'visible',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 128 * 1024 * 1024,
                            nativeProcesses: 1,
                            ioWeight: 1,
                        },
                    },
                    (run2) => retention.sourceDpi(doc, 1, new AbortController().signal, run2),
                )
                .catch(() => 'failed-2');
            releaseUnproven.resolve();
            await expect(firstDone).resolves.toBe('failed-1');
            await expect(secondDone).resolves.toBe('failed-2');
            // Only the single probe-owning reservation stays retained; the second slot is free.
            expect(mainJobBroker.getSnapshot()).toMatchObject({
                active: 1,
                used: {nativeProcesses: 1},
            });
            unprovenProof.resolve(true);
            await vi.waitFor(() => expect(mainJobBroker.getSnapshot().active).toBe(0));
        } finally {
            await retention.release(doc);
            await retention.dispose();
            mainJobBroker.reconfigureCapacity(prevCap);
        }
    });

    it('bounds concurrent I1 probes to the brokerRun lease nativeProcesses reservation and refuses queued ranges after unproven termination', async () => {
        const {detectSourceDpiDetails} = await import('@electron/pdf/sourceDpiDetection');
        const runNativeCommandModule = await import('@electron/native-tools/runNativeToolCommand');
        let inFlight = 0;
        let maxInFlight = 0;
        const firstEntered = Promise.withResolvers<void>();
        const releaseFirst = Promise.withResolvers<void>();
        const spy = vi.spyOn(runNativeCommandModule, 'runNativeToolCommand').mockImplementation(async (_command, args) => {
            if (args.includes('--close-session')) {
                return {exitCode: 0, stdout: '{"closed":true}', stderr: ''};
            }
            inFlight += 1;
            maxInFlight = Math.max(maxInFlight, inFlight);
            if (maxInFlight === 1) {
                firstEntered.resolve();
                await releaseFirst.promise;
            }
            inFlight -= 1;
            const requested = (args[args.indexOf('--pages') + 1] ?? '1').split(',').map(Number);
            return {
                exitCode: 0,
                stdout: JSON.stringify({
                    pageCount: 300,
                    pages: requested.map((pageNumber) => ({
                        pageNumber,
                        rasterInventoryComplete: true,
                        hasAnnotations: false,
                        rasterUses: [],
                    })),
                }),
                stderr: '',
            };
        });
        try {
            const pagesAcrossTwoWindows = Array.from({length: 257}, (_unused, idx) => idx + 1);
            await mainJobBroker.run(
                {
                    ownerId: 'single-slot-probe',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 128 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                },
                async (brokerRun) => {
                    const probePromise = detectSourceDpiDetails(
                        '/tmp/source.pdf',
                        () => undefined,
                        new AbortController().signal,
                        pagesAcrossTwoWindows,
                        undefined,
                        undefined,
                        brokerRun,
                    );
                    await firstEntered.promise;
                    for (let tick = 0; tick < 5; tick += 1) {
                        await Promise.resolve();
                    }
                    expect(inFlight).toBe(1);
                    expect(maxInFlight).toBe(1);
                    releaseFirst.resolve();
                    await probePromise;
                },
            );
            const inspectCalls = spy.mock.calls.filter(([, args]) => !(args as string[]).includes('--close-session'));
            expect(inspectCalls).toHaveLength(2);
            expect(maxInFlight).toBe(1);

            // When window 1 rejects with unproven termination, window 2 and close-session must NOT start.
            spy.mockReset();
            const unproven = markUnprovenNativeTermination(new Error('window 1 hung'), 'page-ops worker still alive');
            spy.mockRejectedValueOnce(unproven);
            await mainJobBroker.run(
                {
                    ownerId: 'single-slot-unproven-probe',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 128 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                },
                async (brokerRun) => {
                    await expect(
                        detectSourceDpiDetails(
                            '/tmp/source.pdf',
                            () => undefined,
                            new AbortController().signal,
                            pagesAcrossTwoWindows,
                            undefined,
                            undefined,
                            brokerRun,
                        ),
                    ).rejects.toBe(unproven);
                },
            );
            expect(spy).toHaveBeenCalledTimes(1);
        } finally {
            spy.mockRestore();
        }
    });
    const scenarios = [
        ['visible beside adjacent prefetch', scenarioLetsAVisibleRequestRunBesideTheAdjacentPrefetchInsteadOfAbortingIt],
        ['adopt identical in-flight preview', scenarioAdoptsAnIdenticalInFlightPreviewInsteadOfRenderingThePageASecondTime],
        ['supersede Auto preview after detection', scenarioSupersedesAnInFlightAutoPreviewWhenDetectionResolvesAnotherOutputMode],
        ['supersede stale options generation', scenarioSupersedesAStaleOptionsGenerationForThePageItIsRendering],
        ['cancel pages outside navigation window', scenarioCancelsOnlyThePreviewPagesANavigationNoLongerWants],
        [
            'retain navigation raster until full cancellation',
            scenarioLeavesTheRasterOfARetainedNavigationAloneAndRetiresItOnAFullCancellation,
        ],
        ['keep detail in its own lane', scenarioRunsDetailTilesInASeparateLaneThatNeverCancelsTheVisibleBasePreview],
        ['fence invalidated raw raster publication', scenarioDoesNotRepublishAnInvalidatedRawRasterAfterItsRendererIgnoresCancellation],
        ['fence invalidated base geometry publication', scenarioDoesNotRepublishInvalidatedBaseGeometryAfterItsSidecarIgnoresCancellation],
        ['abort when the source path changes', scenarioAbortsACleanedRequestWhenTheSameOwnerMovesToAnotherSourcePath],
        ['abort when the revision changes', scenarioAbortsAnInFlightRequestWhenTheSameOwnerMovesToAnotherDocumentRevision],
        [
            'reuse raw raster until session invalidation',
            scenarioReusesTheRawPageRasterAcrossOptionChangesUntilTheDialogSessionIsInvalidated,
        ],
        ['publish raw raster before cleaned failure', scenarioHasAlreadyPublishedTheRawPageWhenCleanedRenderingFails],
        ['invalidate stale raster on revision change', scenarioInvalidatesAStaleRawRasterWhenTheDocumentRevisionChanges],
        ['invalidate stale raster on source change', scenarioInvalidatesAStaleRawRasterWhenTheSourceBytesChangeUnderAnUnchangedRevision],
        ['isolate two windows on one document', scenarioDoesNotCrossCancelPreviewsFromTwoWindowsOnTheSameDocument],
        ['keep a late replacement reachable', scenarioKeepsALiveReplacementReachableWhenAnOlderGenerationRetiresLate],
        ['readmit adopted prefetch', scenarioReadmitsAnAdoptedPrefetchAsTheVisiblePageAndDropsOneNothingCanAdmit],
        ['drop a prefetch that cannot be admitted', scenarioDropsAPrefetchNothingAdmitsInsteadOfLeavingThePageCommittedToIt],
        [
            'cancel during working-copy materialization',
            scenarioDoesNotQueueForAPreviewLeaseWhenTheRunIsCanceledWhileItsWorkingCopyMaterializes,
        ],
        [
            'settle after working-copy retirement',
            scenarioSettlesACanceledPreviewWhenItsWorkingCopyRegistrationDisappearsDuringMaterialization,
        ],
        ['schedule a page switch during detection', scenarioSchedulesAPageSwitchDuringDetectionInsteadOfPilingNativeProcessesOntoTheHost],
        ['admit visible preview ahead of prefetch', scenarioLeasesAVisiblePreviewAheadOfAPrefetchOfTheSameDocument],
        ['preserve two-owner resources through cancellation', scenarioPreservesComposedResourcesAcrossTwoOwnersAndDisposesThem],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });

    it('derives detail preview extents from explicit host page geometry with 256px B&W/mixed apron and 8px tonal apron', async () => {
        const {planScanCleanupDetailPreview} = await import('@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy');
        const pageSize = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 300,
            heightPoints: 400,
            rotation: 0,
            userUnit: 2,
        };
        const baseMeta = {
            half: 'full' as const,
            inputWidthPx: 1250,
            inputHeightPx: 1667,
            sourceWidthPx: 1250,
            sourceHeightPx: 1667,
            outputWidthPx: 1250,
            outputHeightPx: 1667,
            renderDpi: 150,
            targetDpi: 300,
            resolvedOutputMode: 'bw' as const,
            pageRotation: 0 as const,
            rotationDegrees: 0 as const,
            deskewAngleDegrees: 0,
            splitActive: false,
            warnings: [],
            inverseTransform: {
                matrix: [
                    [1, 0, 0],
                    [0, 1, 0],
                ],
            },
        };
        const detailViewport = {
            xNormalized: 0.25,
            yNormalized: 0.25,
            widthNormalized: 0.2,
            heightNormalized: 0.2,
            rotationDegrees: 0 as const,
        };
        const bwPlan = planScanCleanupDetailPreview({
            request: {
                ...request,
                detail: {
                    basePreviewId: 'base-1',
                    outputMode: 'bw',
                    viewports: {full: detailViewport},
                },
            },
            baseRaw: {dpi: 150, width: 1250, height: 1667},
            baseOutputs: {full: baseMeta as never},
            baseRenderDpi: 150,
            sourceDpiCandidate: 300,
            sourceRasterDetected: true,
            pageSize,
        });
        const tonalPlan = planScanCleanupDetailPreview({
            request: {
                ...request,
                detail: {
                    basePreviewId: 'base-1',
                    outputMode: 'grayscale',
                    viewports: {full: detailViewport},
                },
            },
            baseRaw: {dpi: 150, width: 1250, height: 1667},
            baseOutputs: {full: {...baseMeta, resolvedOutputMode: 'grayscale'} as never},
            baseRenderDpi: 150,
            sourceDpiCandidate: 300,
            sourceRasterDetected: true,
            pageSize,
        });
        expect(bwPlan.kind).toBe('render');
        expect(tonalPlan.kind).toBe('render');
        if (bwPlan.kind !== 'render' || tonalPlan.kind !== 'render') {
            return;
        }
        // Full physical extent at 300 DPI with UserUnit 2: ceil(300*2*300/72)=2500 x ceil(400*2*300/72)=3334.
        expect(bwPlan.fullSourceWidthPx).toBe(2500);
        expect(bwPlan.fullSourceHeightPx).toBe(3334);
        // B&W apron (256px each side) produces a larger sampled crop than tonal apron (8px each side) for the same region.
        expect(bwPlan.halves[0]!.sourceCrop.width - tonalPlan.halves[0]!.sourceCrop.width).toBeGreaterThanOrEqual(400);
        expect(bwPlan.halves[0]!.sourceCrop.height - tonalPlan.halves[0]!.sourceCrop.height).toBeGreaterThanOrEqual(400);
        // Never allocates a full page for a detail tile.
        expect(bwPlan.halves[0]!.sourceCrop.width).toBeLessThan(bwPlan.fullSourceWidthPx);
        expect(bwPlan.halves[0]!.sourceCrop.height).toBeLessThan(bwPlan.fullSourceHeightPx);
    });
});

describe('parameterized fixture executions', () => {
    const scenarios = [
        ['forward trusted MRC layers for automatic B/W', scenarioTrustedMrcAutomaticBwPreview],
        ['forward trusted MRC layers for explicit B/W', scenarioTrustedMrcExplicitBwPreview],
        ['keep raster canvas cache order independent', scenarioRasterCanvasCacheOrderIndependence],
        ['keep lossless canvas cache order independent', scenarioLosslessCanvasCacheOrderIndependence],
        ['cancel active work on destroyed', scenarioDestroyedInFlightCancellation],
        ['cancel active work on render-process-gone', scenarioRenderProcessGoneInFlightCancellation],
        ['release artifacts after explicit cancellation', () => scenarioReleasesPreviewArtifactsAfterExplicitCancellation()],
        ['retain raw pixels after navigation cancellation', () => scenarioReleasesPreviewArtifactsAfterExplicitCancellation(true)],
        ['release artifacts when working copy closes', scenarioReleasesPreviewArtifactsWhenItsWorkingCopyCloses],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });

    it('quarantines the working copy when runScanCleanupWorkerTask rejects with K1 unproven termination', async () => {
        const {clearWorkingCopyQuarantinesForTests, describeWorkingCopyQuarantine, isWorkingCopyQuarantined} =
            await import('@electron/file-access/workingCopyQuarantine');
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
        const {runScanCleanupWorkerTask} = await import('@electron/features/scan-cleanup/runScanCleanupWorkerTask');
        const pipelineMod = await import('@electron/features/scan-cleanup/worker/runScanCleanupPipeline');
        const {mkdtemp, rm, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');

        clearWorkingCopyQuarantinesForTests();
        const dir = await mkdtemp(join(tmpdir(), 'p210-quarantine-'));
        const sourcePdfPath = join(dir, 'working-copy.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');
        const unprovenErr = markUnprovenNativeTermination(new Error('host raster abort unproven'), 'host teardown unproven');
        const spy = vi.spyOn(pipelineMod, 'runScanCleanupPipeline').mockRejectedValueOnce(unprovenErr);
        try {
            await expect(
                runScanCleanupWorkerTask(
                    {
                        sourcePdfPath,
                        outputPdfPath: join(dir, 'out.pdf'),
                        options: request.options,
                    },
                    {
                        scanCleanupBinary: '/scan-cleanup',
                        pdfImageCombineBinary: '/combine',
                        pdftoppmBinary: '/pdftoppm',
                        qpdfBinary: '/qpdf',
                        tempDir: dir,
                    },
                    {
                        rasterMaxPixels: 160_000_000,
                        maxSidecarThreads: 2,
                    } as never,
                    new AbortController().signal,
                    () => undefined,
                    'job-k1-quarantine',
                ),
            ).rejects.toBe(unprovenErr);
            expect(isWorkingCopyQuarantined(sourcePdfPath)).toBe(true);
            expect(describeWorkingCopyQuarantine(sourcePdfPath)).toContain('host teardown unproven');
        } finally {
            spy.mockRestore();
            clearWorkingCopyQuarantinesForTests();
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('rethrows K1 unproven termination from preview extractMrcLayers before abort substitution or fallback and quarantines working copy (S1)', async () => {
        const {clearWorkingCopyQuarantinesForTests, describeWorkingCopyQuarantine, isWorkingCopyQuarantined} =
            await import('@electron/file-access/workingCopyQuarantine');
        const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
        const {scanCleanupPreviewLifecycle} = await import('@electron/features/scan-cleanup/scanCleanupPreviewLifecycle');

        clearWorkingCopyQuarantinesForTests();
        const dirs: string[] = [];
        try {
            for (const abortBeforeThrow of [false, true]) {
                clearWorkingCopyQuarantinesForTests();
                const {dir, deps} = await createScanCleanupPreviewTestContext(dirs);
                const sourcePdfPath = join(dir, 'source.pdf');
                const provenPages = DOCUMENT_PAGE_SIZES.map((page) =>
                    page.pageNumber !== 1
                        ? page
                        : {
                              ...page,
                              widthPoints: 480,
                              heightPoints: 672,
                              mediaXPoints: 0,
                              mediaYPoints: 0,
                              mediaWidthPoints: 480,
                              mediaHeightPoints: 672,
                              allImagesPageAligned: true,
                              dominantImageWidthPx: 1_000,
                              dominantImageHeightPx: 1_400,
                              dominantImageWidthPoints: 480,
                              dominantImageHeightPoints: 672,
                          },
                );
                deps.getPageSizes = vi.fn(async () => provenPages);
                deps.getPageSizeStore = vi.fn(async () => createArrayBackedPdfPageSizeStore(provenPages));
                deps.detectRasterPages = vi.fn(async () =>
                    createScanCleanupPageRasterSource({
                        pages: [1],
                        bilevelLayerPages: [1],
                        backgroundDpiByPage: new Map([[1, 100]]),
                    }),
                );
                const sidecarCalls: string[] = [];
                deps.runSidecar = vi.fn(async (_binary, manifestPath) => {
                    sidecarCalls.push(manifestPath);
                });
                const service = scanCleanupPreviewLifecycle(deps);
                const owner = lifecycleSender(abortBeforeThrow ? 902 : 901);
                const mrcRequest = {
                    ...request,
                    sourcePdfPath,
                    options: {
                        ...request.options,
                        outputMode: 'bw' as const,
                        thickness: 0,
                        autoDewarp: false,
                    },
                };
                deps.extractMrcLayers = vi.fn(async () => {
                    if (abortBeforeThrow) {
                        service.cancel(owner, {
                            ownerId: mrcRequest.ownerId,
                            sourcePdfPath: mrcRequest.sourcePdfPath,
                            documentRevision: mrcRequest.documentRevision,
                        });
                    }
                    throw markUnprovenNativeTermination(
                        new Error('preview mrc op47 unproven'),
                        `preview mrc teardown unproven (aborted=${String(abortBeforeThrow)})`,
                    );
                });

                const outcome = await service.preview(owner, mrcRequest).catch((error: unknown) => error);
                if (!abortBeforeThrow) {
                    expect(outcome).toBeInstanceOf(Error);
                }
                // Must NEVER fall back to whole-page sidecar reconstruction.
                expect(sidecarCalls).toEqual([]);
                // Must propagate K1 marker all the way to working-copy quarantine.
                expect(isWorkingCopyQuarantined(sourcePdfPath)).toBe(true);
                expect(describeWorkingCopyQuarantine(sourcePdfPath)).toContain(
                    `preview mrc teardown unproven (aborted=${String(abortBeforeThrow)})`,
                );
                await service.dispose();
            }
        } finally {
            clearWorkingCopyQuarantinesForTests();
            await Promise.all(dirs.map((dir) => rm(dir, {recursive: true, force: true})));
        }
    });

    it('sizes preview enclosing lease and concurrent raster slots from shared estimatePdfRasterPageResources so a 600-DPI letter scan with full-size 8-bit soft mask is admitted without rejection (S3)', async () => {
        const {estimatePdfRasterPageResources, resolvePdfRasterOpenLimits} = await import('@electron/pdf/pdfRasterHost');
        const {
            estimateScanCleanupPreviewHostPageResidentBytes,
            resolveScanCleanupHostRasterAdmissionPolicy,
            resolveScanCleanupPreviewHostLeaseResidentBytes,
        } = await import('@electron/features/scan-cleanup/scanCleanupPreviewLifecycle');

        // 600-DPI letter scan (5,100 x 6,600 = 33.66 MP) with full-size 8-bit soft mask:
        // Op 47 declines the 8-bit mask and I1 charges both 5,100 x 6,600 images (~654 MiB).
        const letter600SoftMaskComplexity = {
            pagePixels: 5_100 * 6_600,
            hasTransparencyGroup: true,
            inventoryComplete: true,
            largestImagesDecodedBytes: [5_100 * 6_600 * 4, 5_100 * 6_600 * 4] as const,
        };
        const tonalLimits = resolvePdfRasterOpenLimits({maxPixels: 45_000_000, maxDimensionPx: 40_000});
        const requiredByPdfRasterHost = estimatePdfRasterPageResources(tonalLimits, letter600SoftMaskComplexity).estimatedResidentBytes;
        // ~654 MiB (exceeded the old 448–610 MiB preview lease!).
        expect(requiredByPdfRasterHost).toBeGreaterThan(640 * 1024 * 1024);

        const previousCapacity = mainJobBroker.getSnapshot().capacity;
        const desktopCapacity = {
            cpuTokens: 8,
            estimatedResidentBytes: 2 * 1024 * 1024 * 1024,
            nativeProcesses: 8,
            ioWeight: 8,
        };
        mainJobBroker.reconfigureCapacity(desktopCapacity);
        try {
            // 1. Both tonal and auto preview enclosing leases admit the 600-DPI letter + 8-bit soft mask page.
            for (const mode of ['color', 'auto'] as const) {
                const modeOptions = {...request.options, outputMode: mode};
                let observedLeaseBytes = 0;
                await defaultDependencies.runWithPreviewLease!(
                    `s3-preview-${mode}`,
                    'visible',
                    new AbortController().signal,
                    modeOptions,
                    undefined,
                    async (brokerRun) => {
                        const lease = getActiveJobBrokerLease(brokerRun);
                        expect(lease).toBeDefined();
                        observedLeaseBytes = lease!.resources.estimatedResidentBytes;
                    },
                );
                expect(observedLeaseBytes).toBeGreaterThanOrEqual(requiredByPdfRasterHost);
                expect(observedLeaseBytes).toBeLessThanOrEqual(desktopCapacity.estimatedResidentBytes);
            }

            // 2. Shared estimate matches pdfRasterHost exactly when I1 complexity is supplied.
            expect(
                estimateScanCleanupPreviewHostPageResidentBytes({
                    rasterMaxPixels: 45_000_000,
                    complexity: letter600SoftMaskComplexity,
                }),
            ).toBe(requiredByPdfRasterHost);

            // 3. Concurrent raster slots shrink cleanly to fit the host page estimate inside 2 GiB (leaving preview room).
            const admission = resolveScanCleanupHostRasterAdmissionPolicy(
                desktopCapacity,
                {...request.options, outputMode: 'color'},
                8,
                desktopCapacity.estimatedResidentBytes,
                letter600SoftMaskComplexity,
            );
            expect(admission.rasterConcurrency).toBe(2);
            expect(admission.rasterConcurrency * requiredByPdfRasterHost).toBeLessThanOrEqual(
                desktopCapacity.estimatedResidentBytes - requiredByPdfRasterHost + 64 * 1024 * 1024,
            );

            // 4. Low-memory capacity still clamps cleanly without exceeding broker capacity.
            const tightCapacityBytes = 512 * 1024 * 1024;
            expect(
                resolveScanCleanupPreviewHostLeaseResidentBytes({
                    capacityBytes: tightCapacityBytes,
                    options: {...request.options, outputMode: 'color'},
                    complexity: letter600SoftMaskComplexity,
                }),
            ).toBe(tightCapacityBytes);
        } finally {
            mainJobBroker.reconfigureCapacity(previousCapacity);
        }
    });

    it('never overlaps Detect All raster producer and analysis sidecar under a 1-process lease on a 2 GiB broker with default Auto settings (S9)', async () => {
        const {resolveScanCleanupHostRasterAdmissionPolicy} = await import('@electron/features/scan-cleanup/scanCleanupPreviewLifecycle');

        const autoOptions = {...request.options, outputMode: 'auto' as const};
        const twoGibBytes = 2 * 1024 * 1024 * 1024;

        // 1. 2 GiB broker + default Auto settings + sufficient CPU/process capacity (8 processes):
        //    host memory reduces rasterConcurrency from 2 to 1, and MUST reserve 2 nativeProcesses
        //    (1 raster producer + 1 overlapping analysis sidecar) rather than 1 with serializeStages: false.
        const desktopTwoGib = resolveScanCleanupHostRasterAdmissionPolicy(
            {
                cpuTokens: 8,
                estimatedResidentBytes: twoGibBytes,
                nativeProcesses: 8,
                ioWeight: 8,
            },
            autoOptions,
            8,
            twoGibBytes,
        );
        expect(desktopTwoGib.rasterConcurrency).toBe(1);
        expect(desktopTwoGib.nativeProcesses).toBe(2);
        expect(desktopTwoGib.serializeStages).toBe(false);

        // 2. 3-process broker (2 bulk slots after 1-process preview reserve) still reserves 2 slots for overlapping stages.
        const threeProcessTwoGib = resolveScanCleanupHostRasterAdmissionPolicy(
            {
                cpuTokens: 8,
                estimatedResidentBytes: twoGibBytes,
                nativeProcesses: 3,
                ioWeight: 8,
            },
            autoOptions,
            8,
            twoGibBytes,
        );
        expect(threeProcessTwoGib.rasterConcurrency).toBe(1);
        expect(threeProcessTwoGib.nativeProcesses).toBe(2);
        expect(threeProcessTwoGib.serializeStages).toBe(false);

        // 3. 1-process broker (or 2-process broker leaving 1 bulk slot after preview reserve):
        //    MUST set serializeStages: true so stages never overlap under a 1-process lease.
        for (const tightProcesses of [1, 2] as const) {
            const tightPolicy = resolveScanCleanupHostRasterAdmissionPolicy(
                {
                    cpuTokens: 8,
                    estimatedResidentBytes: twoGibBytes,
                    nativeProcesses: tightProcesses,
                    ioWeight: 8,
                },
                autoOptions,
                8,
                twoGibBytes,
            );
            expect(tightPolicy.rasterConcurrency).toBe(1);
            expect(tightPolicy.nativeProcesses).toBe(1);
            expect(tightPolicy.serializeStages).toBe(true);
        }

        // 4. Invariant across memory & process budgets: whenever serializeStages is false,
        //    nativeProcesses covers both all raster producers AND the concurrent analysis sidecar.
        for (const memGib of [1, 2, 4] as const) {
            for (const nativeProcesses of [1, 2, 3, 4, 8] as const) {
                const policy = resolveScanCleanupHostRasterAdmissionPolicy(
                    {
                        cpuTokens: 8,
                        estimatedResidentBytes: memGib * 1024 * 1024 * 1024,
                        nativeProcesses,
                        ioWeight: 8,
                    },
                    autoOptions,
                    8,
                    memGib * 1024 * 1024 * 1024,
                );
                if (policy.serializeStages !== true) {
                    expect(policy.nativeProcesses).toBeGreaterThanOrEqual(Math.max(2, policy.rasterConcurrency + 1));
                }
            }
        }
    });
});
