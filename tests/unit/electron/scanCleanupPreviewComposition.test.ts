import {describe, it, expect, afterEach, vi} from 'vitest';
import {readFile, rm, readdir} from 'fs/promises';
import {join} from 'path';
import {existsSync} from 'node:fs';
import {defaultDependencies, scanCleanupPreviewLifecycle} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {SCAN_CLEANUP_PLATFORM_FEATURE} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {
    resolveScanCleanupPreviewRasterAdmissionPolicy,
    resolveScanCleanupPreviewRasterSlotResidentBytes,
} from '@electron/features/scan-cleanup/scanCleanupPreviewPolicy';
import type {TPreviewVisibility} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {
    createScanCleanupPreviewTestContext,
    createScanCleanupPageRasterSource,
    detectionRequest,
    DOCUMENT_PAGE_SIZES,
    lifecycleSender,
    previewOf,
    request,
    sender,
    waitForRelease,
} from '@tests/unit/electron/scanCleanupPreviewHarness';
import {getActiveJobBrokerLease, mainJobBroker, type IJobBrokerRunContext} from '@electron/resources/jobBroker';
import {cancelMainOperationsForClosingWorkingCopy} from '@electron/operation-lifecycle/mainOperationLifecycle';
import {clearWorkingCopyQuarantinesForTests, isWorkingCopyQuarantined} from '@electron/file-access/workingCopyQuarantine';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';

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

export async function scenarioDestroyedInFlightCancellation(): Promise<void> {
    await runRendererCancellation('destroyed');
}

describe('scanCleanupPreviewCompositionTest', () => {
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

    const scenarios = [
        ['fence invalidated raw raster publication', scenarioDoesNotRepublishAnInvalidatedRawRasterAfterItsRendererIgnoresCancellation],
        ['abort when the source path changes', scenarioAbortsACleanedRequestWhenTheSameOwnerMovesToAnotherSourcePath],
        ['publish raw raster before cleaned failure', scenarioHasAlreadyPublishedTheRawPageWhenCleanedRenderingFails],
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
        ['cancel active work on destroyed', scenarioDestroyedInFlightCancellation],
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
