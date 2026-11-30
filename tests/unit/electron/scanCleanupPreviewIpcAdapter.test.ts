import {describe, it, expect, vi, afterEach} from 'vitest';
import type {IpcMainInvokeEvent} from 'electron';
import type {TFeatureMainBindings} from '@contracts/platformFeature';
import {SCAN_CLEANUP_PLATFORM_FEATURE} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {registerPlatformFeatureHandlers} from '@electron/platform-ipc/validatedIpcRegistrar';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import {
    createFeatureRegistrarCases,
    createValidatedRegistrarHarness,
    getCapturedIpcHandler,
    createHarnessEvent,
} from '@tests/unit/electron/helpers/validatedIpcRegistrarHarness';
import {mkdtemp, readFile, rm, writeFile} from 'fs/promises';
import {tmpdir} from 'os';
import {join} from 'path';
import {discardOpenDocument, openDocumentFromFile, setDocumentStoreRootForTests} from '@electron/file-access/documentStore';
import {reactive} from 'vue';
import type {IScanCleanupPreviewRequest} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireRequestId} from '@contracts/shared';
import {findSerializableErrorEnvelope} from '@contracts/serializableError';
import {SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA} from '@contracts/scan-cleanup/ipc';
import {toPlainScanCleanupOptions} from '@contracts/scan-cleanup/scanCleanupSettings';
import {defaultDependencies, scanCleanupPreviewLifecycle} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {NativeScanCleanupError} from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';
import type {TScanCleanupPreviewWireResult} from '@contracts/scan-cleanup/ipc';
import {
    createScanCleanupPreviewDependencies,
    createScanCleanupPreviewTestContext,
    lifecycleSender,
    pngWithDimensions,
    previewOf,
    request,
    sender,
    waitForRelease,
} from '@tests/unit/electron/scanCleanupPreviewHarness';

const trustedSender = vi.hoisted(() => ({
    isTrustedIpcInvokeSender: vi.fn(() => true),
    isTrustedWebContentsSender: vi.fn(() => true),
}));

vi.mock('@electron/platform-ipc/trustedIpcSender', () => trustedSender);
const SCAN_CLEANUP_CHANNELS = SCAN_CLEANUP_PLATFORM_FEATURE.invokeChannels;
const SCAN_CLEANUP_IPC_CODECS = SCAN_CLEANUP_PLATFORM_FEATURE.ipcCodecs;
const dirs: string[] = [];
const dependenciesOverride = {resolveRasterAdmissionPolicy: () => ({rasterConcurrency: 2})};

async function previewDependencies() {
    return createScanCleanupPreviewTestContext(dirs, dependenciesOverride);
}

function platformPreviewResultFixture(): TScanCleanupPreviewWireResult {
    return {
        pageNumber: requirePageNumber(1),
        totalPages: 1,
        rawWidthPx: 1,
        rawHeightPx: 1,
        pageMetadata: {
            layoutClassification: 'single-uncut-page',
            cutterXPx: null,
            rotationDegrees: 0,
            canvasScope: 'page',
            excluded: false,
            blankOutputsSkipped: 0,
            layoutConfidence: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 0,
        },
        outputs: [],
    };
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

export async function scenarioPreservesFoldClippingThroughNativeArtifactAndIPCCodecBoundaries(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                outputs: Array<{
                    metadataPath: string;
                    outputPath: string;
                }>;
            }>;
        };
        const output = manifest.pages[0]!.outputs[0]!;
        const metadata = JSON.parse(await readFile(output.metadataPath, 'utf8')) as Record<string, unknown>;
        await writeFile(output.outputPath, pngWithDimensions(4, 1));
        await writeFile(
            output.metadataPath,
            JSON.stringify({
                ...metadata,
                outputWidthPx: 4,
                canvasWidthPx: 4,
                matchedCanvasContentWidthPx: 4,
                foldClipLeftPx: 1,
                foldClipRightPx: 1,
            }),
        );
    });

    const result = await previewOf(scanCleanupPreviewLifecycle(deps), sender(), request);
    expect(result.outputs[0]?.metadata).toMatchObject({
        foldClipLeftPx: 1,
        foldClipRightPx: 1,
    });
}

export async function scenarioAcceptsFourInRangeMarginsAndRejectsInvalidOrIncompleteMarginShapes(): Promise<void> {
    const validRequest = {
        ...request,
        options: {
            ...request.options,
            marginsMm: {
                leftMm: 0,
                topMm: 6.5,
                rightMm: 12,
                bottomMm: 25,
            },
            pageOverrides: {
                '1': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                    marginsMm: {
                        leftMm: 1,
                        topMm: 2,
                        rightMm: 3,
                        bottomMm: 4,
                    },
                },
            },
        },
    };
    const codec = SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.preview];
    expect(codec.decodeArgs([validRequest])).toEqual([validRequest]);

    const invalidMargins = [
        {
            leftMm: -1,
            topMm: 2,
            rightMm: 3,
            bottomMm: 4,
        },
        {
            leftMm: 1,
            topMm: Number.NaN,
            rightMm: 3,
            bottomMm: 4,
        },
        {
            leftMm: 1,
            topMm: 2,
            rightMm: 26,
            bottomMm: 4,
        },
        {
            leftMm: 1,
            topMm: 2,
            rightMm: 3,
        },
    ];
    for (const marginsMm of invalidMargins) {
        expect(() =>
            codec.decodeArgs([
                {
                    ...request,
                    options: {
                        ...request.options,
                        marginsMm,
                    },
                },
            ]),
        ).toThrow('invalid scan-cleanup margins');
    }

    const legacyMarginKey = `margin${'Mm'}`;
    const {marginsMm: _marginsMm, ...optionsWithoutMargins} = request.options;
    expect(() =>
        codec.decodeArgs([
            {
                ...request,
                options: {
                    ...optionsWithoutMargins,
                    [legacyMarginKey]: 5,
                },
            },
        ]),
    ).toThrow('invalid scan-cleanup margins');
}

export async function scenarioRoundTripsNormalizedOverrideGeometryThroughTheIPCCodec(): Promise<void> {
    const normalizedRequest: IScanCleanupPreviewRequest = {
        ...request,
        outputModeRecommendation: 'bw',
        options: {
            ...request.options,
            pageOverrides: {
                '2': {
                    rotationDegrees: 270,
                    layoutOverride: 'spread',
                    excluded: false,
                    manualSplit: {
                        xNormalized: 0.375,
                        rotationDegrees: 270,
                    },
                    manualContentBoxes: {
                        right: {
                            xNormalized: 0.04,
                            yNormalized: 0.12,
                            widthNormalized: 0.42,
                            heightNormalized: 0.7,
                            rotationDegrees: 270,
                        },
                    },
                    manualZones: {
                        picture: [
                            {
                                polygon: {
                                    points: [
                                        {
                                            xNormalized: 0.1,
                                            yNormalized: 0.2,
                                        },
                                        {
                                            xNormalized: 0.8,
                                            yNormalized: 0.2,
                                        },
                                        {
                                            xNormalized: 0.8,
                                            yNormalized: 0.9,
                                        },
                                    ],
                                    rotationDegrees: 270,
                                },
                                layer: 'painter2',
                            },
                        ],
                        fill: [],
                    },
                },
            },
        },
    };

    expect(SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.preview].decodeArgs([normalizedRequest])).toEqual([normalizedRequest]);
}

export async function scenarioValidatesHighDetailViewportRequests(): Promise<void> {
    const detailRequest: IScanCleanupPreviewRequest = {
        ...request,
        detail: {
            basePreviewId: 'base-1',
            viewports: {
                left: {
                    xNormalized: 0.125,
                    yNormalized: 0.25,
                    widthNormalized: 0.5,
                    heightNormalized: 0.4,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    };

    expect(SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.preview].decodeArgs([detailRequest])).toEqual([detailRequest]);
    expect(() =>
        SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.preview].decodeArgs([
            {
                ...detailRequest,
                detail: {
                    ...detailRequest.detail!,
                    viewports: {},
                },
            },
        ]),
    ).toThrow('invalid scan-cleanup detail preview request');
    expect(() =>
        SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.preview].decodeArgs([
            {
                ...detailRequest,
                detail: {
                    ...detailRequest.detail!,
                    viewports: {left: undefined},
                },
            },
        ]),
    ).toThrow('invalid scan-cleanup detail preview request');
}

export async function scenarioValidatesTheRetainedNavigationWindowOnAPreviewCancellation(): Promise<void> {
    const codec = SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.cancelPreview];
    const cancelRequest = {
        sourcePdfPath: request.sourcePdfPath,
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        invalidateRawCache: false,
        retainPages: [199, 200, 201],
    };

    expect(codec.decodeArgs([cancelRequest])).toEqual([cancelRequest]);
    for (const retainPages of [[0], [1.5], ['200'], Array.from({length: 17}, (_unused, index) => index + 1), 'all']) {
        expect(() =>
            codec.decodeArgs([
                {
                    ...cancelRequest,
                    retainPages,
                },
            ]),
        ).toThrow('invalid scan-cleanup retained preview pages');
    }
}

export async function scenarioSerializesNestedReactivePageOverridesForEveryIPCRequest(): Promise<void> {
    const reactiveOptions = reactive({
        ...request.options,
        outputMode: 'auto' as const,
        pageOverrides: {
            '2': {
                rotationDegrees: 90 as const,
                layoutOverride: 'spread' as const,
                excluded: false,
                outputModeOverride: 'mixed' as const,
                manualSplit: {
                    xNormalized: 0.4,
                    rotationDegrees: 90 as const,
                },
                manualContentBoxes: {
                    left: {
                        xNormalized: 0.01,
                        yNormalized: 0.02,
                        widthNormalized: 0.32,
                        heightNormalized: 0.54,
                        rotationDegrees: 90 as const,
                    },
                },
                placementOverrides: {left: 'bottom-right' as const},
            },
            '3': {
                rotationDegrees: 0 as const,
                layoutOverride: 'auto' as const,
                excluded: false,
                outputModeOverride: 'color' as const,
                manualSplit: null,
            },
        },
    });
    const options = toPlainScanCleanupOptions(reactiveOptions);
    const previewRequest = {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        requestId: request.requestId,
        sourcePdfPath: request.sourcePdfPath,
        pageNumber: request.pageNumber,
        options,
    };
    const startRequest = {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        sourcePdfPath: request.sourcePdfPath,
        options,
        sourcePageNumbers: [1, 3],
    };

    expect(() => structuredClone(previewRequest)).not.toThrow();
    expect(() => structuredClone(startRequest)).not.toThrow();
    expect(SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.preview].decodeArgs([previewRequest])).toEqual([previewRequest]);
    expect(
        SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.cancelPreview].decodeArgs([
            {
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                sourcePdfPath: request.sourcePdfPath,
                invalidateRawCache: false,
            },
        ]),
    ).toEqual([
        {
            ownerId: request.ownerId,
            documentRevision: request.documentRevision,
            sourcePdfPath: request.sourcePdfPath,
            invalidateRawCache: false,
        },
    ]);
    expect(SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.start].decodeArgs([startRequest])).toEqual([startRequest]);
    expect(
        SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.detectAll].decodeArgs([
            {
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                sourcePdfPath: request.sourcePdfPath,
                options,
            },
        ]),
    ).toEqual([
        {
            ownerId: request.ownerId,
            documentRevision: request.documentRevision,
            sourcePdfPath: request.sourcePdfPath,
            options,
        },
    ]);
}

export async function scenarioDemandMaterializesLazyOriginalInputBeforeScanCleanupPreview(): Promise<void> {
    const {deps} = await previewDependencies();
    vi.mocked(deps.materializeWorkingCopy).mockResolvedValue({physicalWorkingCopyPath: '/managed/document.pdf'});

    await previewOf(scanCleanupPreviewLifecycle(deps), sender(), request);

    expect(deps.materializeWorkingCopy).toHaveBeenCalledWith(request.sourcePdfPath, {
        ownerWebContentsId: 1,
        reason: 'scan-cleanup',
        signal: expect.any(AbortSignal),
    });
    expect(deps.renderPage).toHaveBeenCalledWith(
        expect.anything(),
        expect.any(Function),
        1,
        '/managed/document.pdf',
        expect.any(String),
        expect.any(Number),
        undefined,
        expect.any(AbortSignal),
        undefined,
        expect.objectContaining({
            maxDimensionPx: 40_000,
            maxPixels: 45_000_000,
        }),
        'cropbox',
        'exclude',
    );
}

export async function scenarioCancelsPreviewWorkWhoseWorkingCopyRegistrationWasRetired(): Promise<void> {
    // The document was closed: the ref the store gave it names no open document any more.
    const storeRoot = await mkdtemp(join(tmpdir(), 'scan-cleanup-closed-source-'));
    await setDocumentStoreRootForTests(join(storeRoot, 'store'));
    try {
        const source = join(storeRoot, 'source.pdf');
        await writeFile(source, '%PDF-1.7\n');
        const document = await openDocumentFromFile(source, {ownerWebContentsId: sender().id});
        await discardOpenDocument(document);
        const service = scanCleanupPreviewLifecycle(defaultDependencies);

        await expect(service.preview(sender(), {...request, sourcePdfPath: document.ref})).resolves.toEqual({canceled: true});
    } finally {
        await setDocumentStoreRootForTests(null);
        await rm(storeRoot, {recursive: true, force: true});
    }
}

export async function scenarioReportsPreviewWorkForASourceThisOwnerNeverHeldAsAFailure(): Promise<void> {
    const service = scanCleanupPreviewLifecycle(defaultDependencies);

    // A path nothing registered is not a page the user navigated away from:
    // reporting it as a cancellation would leave the renderer spinning on a
    // request that will never be answered.
    const error = await service.preview(sender(), request).catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(Error);
    expect(findSerializableErrorEnvelope(error, SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA)).toMatchObject({
        code: 'internal',
        message: expect.stringMatching(/not managed by this owner/u),
    });
}

export async function scenarioSerializesNativePreviewErrorCodesThroughTheMessageOnlyIPCBoundary(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.runSidecar = vi.fn(async () => {
        throw new NativeScanCleanupError('too-large', 'Preview exceeds native limits');
    });
    const service = scanCleanupPreviewLifecycle(deps);

    const error = await previewOf(service, sender(), request).catch((caught: unknown) => caught);

    expect(findSerializableErrorEnvelope(error, SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA)).toEqual({
        code: 'too-large',
        message: 'Preview exceeds native limits',
    });
}

export async function scenarioSkipsMaterializationForQueuedPreviewWorkCanceledBeforeItDequeues(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalRenderPage = deps.renderPage;
    const firstEntered = Promise.withResolvers<undefined>();
    const releaseFirst = Promise.withResolvers<undefined>();
    deps.renderPage = vi.fn(async (...args: Parameters<typeof originalRenderPage>) => {
        firstEntered.resolve(undefined);
        await waitForRelease(releaseFirst.promise, args[7]!);
        await originalRenderPage(...args);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const previewSender = sender();

    const first = previewOf(service, previewSender, request);
    await firstEntered.promise;
    const queued = previewOf(service, previewSender, {
        ...request,
        pageNumber: requirePageNumber(2),
    });
    service.cancel(previewSender, {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        sourcePdfPath: request.sourcePdfPath,
    });
    releaseFirst.resolve(undefined);

    await expect(first).rejects.toMatchObject({name: 'AbortError'});
    await expect(queued).rejects.toMatchObject({name: 'AbortError'});
    expect(deps.materializeWorkingCopy).toHaveBeenCalledTimes(1);
}

export async function scenarioKeepsEagerScanCleanupPreviewPathsUnchanged(): Promise<void> {
    const {deps} = await previewDependencies();

    await previewOf(scanCleanupPreviewLifecycle(deps), sender(), request);

    expect(deps.renderPage).toHaveBeenCalledWith(
        expect.anything(),
        expect.any(Function),
        1,
        request.sourcePdfPath,
        expect.any(String),
        expect.any(Number),
        undefined,
        expect.any(AbortSignal),
        undefined,
        expect.objectContaining({
            maxDimensionPx: 40_000,
            maxPixels: 45_000_000,
        }),
        'cropbox',
        'exclude',
    );
}

export async function scenarioAcceptsUnboundedNonnegativeSkewEvidence(): Promise<void> {
    const {deps} = await previewDependencies();
    const result = await previewOf(scanCleanupPreviewLifecycle(deps), sender(), request);
    expect(result).toMatchObject({
        outputs: [{metadata: {skewConfidence: 2.4}}],
        pageMetadata: {skewConfidence: 2.4},
    });
}

export async function scenarioKeepsTheOwnerListenersUntilItsLastPreviewJobEnds(): Promise<void> {
    const {deps} = await previewDependencies();
    const entered = new Map<number, PromiseWithResolvers<undefined>>([
        [1, Promise.withResolvers<undefined>()],
        [2, Promise.withResolvers<undefined>()],
    ]);
    const releases = new Map<number, PromiseWithResolvers<undefined>>([
        [1, Promise.withResolvers<undefined>()],
        [2, Promise.withResolvers<undefined>()],
    ]);
    const originalSidecar = deps.runSidecar;
    deps.runWithPreviewLease = vi.fn((_ownerId, _visibility, _signal, _options, _rasterMaxPixels, work) => work());
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{sourcePageIndex: number}>};
        const pageNumber = (manifest.pages[0]?.sourcePageIndex ?? 0) + 1;
        entered.get(pageNumber)?.resolve(undefined);
        await waitForRelease(releases.get(pageNumber)!.promise, signal);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = lifecycleSender();
    const first = previewOf(service, owner, {
        ...request,
        requestId: requireRequestId('preview-page-1'),
        pageNumber: requirePageNumber(1),
    });
    const second = previewOf(service, owner, {
        ...request,
        requestId: requireRequestId('preview-page-2'),
        pageNumber: requirePageNumber(2),
    });
    await Promise.all([entered.get(1)!.promise, entered.get(2)!.promise]);

    expect(owner.listenerCount('destroyed')).toBe(1);
    expect(owner.listenerCount('render-process-gone')).toBe(1);

    releases.get(1)!.resolve(undefined);
    await first;
    expect(owner.listenerCount('destroyed')).toBe(1);
    expect(owner.listenerCount('render-process-gone')).toBe(1);
    releases.get(2)!.resolve(undefined);
    await second;
    expect(owner.listenerCount('destroyed')).toBe(1);
    expect(owner.listenerCount('render-process-gone')).toBe(1);

    owner.destroyed = true;
    owner.emit('destroyed');
    expect(owner.listenerCount('destroyed')).toBe(0);
    expect(owner.listenerCount('render-process-gone')).toBe(0);
}

export async function scenarioCancelsAPreviewImmediatelyWhenItsWebContentsIsAlreadyDestroyed(): Promise<void> {
    const deps = createScanCleanupPreviewDependencies('/unused', dependenciesOverride);
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = lifecycleSender();
    owner.destroyed = true;

    await expect(service.preview(owner, request)).resolves.toEqual({canceled: true});
    expect(deps.materializeWorkingCopy).not.toHaveBeenCalled();
    expect(owner.listenerCount('destroyed')).toBe(0);
    expect(owner.listenerCount('render-process-gone')).toBe(0);
}
describe('scanCleanupPreviewIpcAdapterTest', () => {
    it('crosses the descriptor-built Electron platform fixture with scan-cleanup methods', async () => {
        const preview = vi.fn();
        const cancelPreview = vi.fn();
        const api = createElectronPlatformApiFixture({
            scanCleanup: {
                preview,
                cancelPreview,
            },
        });
        const cases = createFeatureRegistrarCases(SCAN_CLEANUP_PLATFORM_FEATURE);
        const previewArgs = cases.find((testCase) => testCase.channel === SCAN_CLEANUP_PLATFORM_FEATURE.methods.preview.channel)!.validArgs;
        const cancelArgs = cases.find(
            (testCase) => testCase.channel === SCAN_CLEANUP_PLATFORM_FEATURE.methods.cancelPreview.channel,
        )!.validArgs;
        const expectedPreview = platformPreviewResultFixture();
        preview.mockResolvedValue(expectedPreview);
        cancelPreview.mockResolvedValue(true);

        await expect(api.scanCleanup!.preview(...previewArgs)).resolves.toEqual(expectedPreview);
        await expect(api.scanCleanup!.cancelPreview(...cancelArgs)).resolves.toBe(true);
        expect(preview).toHaveBeenCalledWith(...previewArgs);
        expect(cancelPreview).toHaveBeenCalledWith(...cancelArgs);
    });

    it('invokes the captured scan-cleanup handlers through the validated boundary', async () => {
        const previewResult = platformPreviewResultFixture();
        const cancelResult = true;
        type TScanCleanupBindings = TFeatureMainBindings<typeof SCAN_CLEANUP_PLATFORM_FEATURE, IpcMainInvokeEvent>;
        const preview = vi.fn<TScanCleanupBindings['preview']>(async () => previewResult);
        const cancelPreview = vi.fn<TScanCleanupBindings['cancelPreview']>(async () => cancelResult);
        const bindings: TScanCleanupBindings = {
            preview,
            cancelPreview,
            resolvePlacementAnchorCalibration: vi.fn(),
            detectAll: vi.fn(),
            cancelDetection: vi.fn(),
            getDetectionJobState: vi.fn(),
            subscribeDetectionJob: vi.fn(),
            start: vi.fn(),
            cancel: vi.fn(),
            getJobState: vi.fn(),
            subscribeJob: vi.fn(),
            reconnectJob: vi.fn(),
            pruneGeneratedOutputs: vi.fn(),
            getPendingCompletedOutputs: vi.fn(),
            acknowledgeCompletedOutputs: vi.fn(),
            getSettings: vi.fn(),
            updateSettings: vi.fn(),
        };
        const handlers = createValidatedRegistrarHarness({
            channels: SCAN_CLEANUP_PLATFORM_FEATURE.invokeChannels,
            codecs: SCAN_CLEANUP_PLATFORM_FEATURE.ipcCodecs,
            register: (registrar, service) => {
                const registrarAdapter: Parameters<typeof registerPlatformFeatureHandlers>[0] = {
                    handle: (channel, handler) => {
                        Reflect.apply(registrar.handle, registrar, [channel, handler]);
                    },
                };
                registerPlatformFeatureHandlers(registrarAdapter, SCAN_CLEANUP_PLATFORM_FEATURE, service);
            },
            service: bindings,
        });

        const previewChannel = SCAN_CLEANUP_PLATFORM_FEATURE.methods.preview.channel;
        const cancelChannel = SCAN_CLEANUP_PLATFORM_FEATURE.methods.cancelPreview.channel;
        const previewHandler = getCapturedIpcHandler(handlers, previewChannel);
        const cancelHandler = getCapturedIpcHandler(handlers, cancelChannel);
        expect(previewHandler).toBeTypeOf('function');
        expect(cancelHandler).toBeTypeOf('function');
        const previewCase = createFeatureRegistrarCases(SCAN_CLEANUP_PLATFORM_FEATURE).find(
            (testCase) => testCase.channel === previewChannel,
        )!;
        const cancelCase = createFeatureRegistrarCases(SCAN_CLEANUP_PLATFORM_FEATURE).find(
            (testCase) => testCase.channel === cancelChannel,
        )!;
        const event = createHarnessEvent(41);
        trustedSender.isTrustedIpcInvokeSender.mockReturnValue(true);
        await expect(previewHandler(event, ...previewCase.validArgs)).resolves.toEqual(previewResult);
        await expect(cancelHandler(event, ...cancelCase.validArgs)).resolves.toEqual(cancelResult);
        expect(preview).toHaveBeenCalledWith(
            {
                sender: event.sender,
                senderId: event.sender.id,
            },
            ...previewCase.validArgs,
        );
        expect(cancelPreview).toHaveBeenCalledWith(
            {
                sender: event.sender,
                senderId: event.sender.id,
            },
            ...cancelCase.validArgs,
        );
        expect(preview.mock.calls[0]?.[0].sender).toBe(event.sender);
        expect(cancelPreview.mock.calls[0]?.[0].sender).toBe(event.sender);

        preview.mockClear();
        cancelPreview.mockClear();
        await expect(previewHandler(event, Symbol('malformed'))).rejects.toThrow(`Invalid IPC arguments for ${previewChannel}`);
        await expect(cancelHandler(event, Symbol('malformed'))).rejects.toThrow(`Invalid IPC arguments for ${cancelChannel}`);
        await expect(previewHandler(event, ...previewCase.validArgs, Symbol('trailing'))).rejects.toThrow(
            `Invalid IPC arguments for ${previewChannel}`,
        );
        await expect(cancelHandler(event, ...cancelCase.validArgs, Symbol('trailing'))).rejects.toThrow(
            `Invalid IPC arguments for ${cancelChannel}`,
        );
        expect(preview).not.toHaveBeenCalled();
        expect(cancelPreview).not.toHaveBeenCalled();

        trustedSender.isTrustedIpcInvokeSender.mockReturnValue(false);
        await expect(previewHandler(createHarnessEvent(99), ...previewCase.validArgs)).rejects.toThrow('IPC sender is not trusted');
        await expect(cancelHandler(createHarnessEvent(99), ...cancelCase.validArgs)).rejects.toThrow('IPC sender is not trusted');
        expect(preview).not.toHaveBeenCalled();
        expect(cancelPreview).not.toHaveBeenCalled();
    });

    it('preserves fold clipping through native artifact and IPC codec boundaries', async () => {
        await scenarioPreservesFoldClippingThroughNativeArtifactAndIPCCodecBoundaries();
    });
    it('accepts four in-range margins and rejects invalid or incomplete margin shapes', async () => {
        await scenarioAcceptsFourInRangeMarginsAndRejectsInvalidOrIncompleteMarginShapes();
    });
    it('round-trips normalized override geometry through the IPC codec', async () => {
        await scenarioRoundTripsNormalizedOverrideGeometryThroughTheIPCCodec();
    });
    it('validates high-detail viewport requests', async () => {
        await scenarioValidatesHighDetailViewportRequests();
    });
    it('validates the retained navigation window on a preview cancellation', async () => {
        await scenarioValidatesTheRetainedNavigationWindowOnAPreviewCancellation();
    });
    it('serializes nested reactive page overrides for every IPC request', async () => {
        await scenarioSerializesNestedReactivePageOverridesForEveryIPCRequest();
    });
    it('demand-materializes lazy-original input before scan-cleanup preview', async () => {
        await scenarioDemandMaterializesLazyOriginalInputBeforeScanCleanupPreview();
    });
    it('cancels preview work whose working copy registration was retired', async () => {
        await scenarioCancelsPreviewWorkWhoseWorkingCopyRegistrationWasRetired();
    });
    it('reports preview work for a source this owner never held as a failure', async () => {
        await scenarioReportsPreviewWorkForASourceThisOwnerNeverHeldAsAFailure();
    });
    it('serializes native preview error codes through the message-only IPC boundary', async () => {
        await scenarioSerializesNativePreviewErrorCodesThroughTheMessageOnlyIPCBoundary();
    });
    it('skips materialization for queued preview work canceled before it dequeues', async () => {
        await scenarioSkipsMaterializationForQueuedPreviewWorkCanceledBeforeItDequeues();
    });
    it('keeps eager scan-cleanup preview paths unchanged', async () => {
        await scenarioKeepsEagerScanCleanupPreviewPathsUnchanged();
    });
    it('carries unbounded nonnegative skew evidence', async () => {
        await scenarioAcceptsUnboundedNonnegativeSkewEvidence();
    });
    it('keeps the owner listeners until its last preview job ends', async () => {
        await scenarioKeepsTheOwnerListenersUntilItsLastPreviewJobEnds();
    });
    it('cancels a preview immediately when its webContents is already destroyed', async () => {
        await scenarioCancelsAPreviewImmediatelyWhenItsWebContentsIsAlreadyDestroyed();
    });
});
