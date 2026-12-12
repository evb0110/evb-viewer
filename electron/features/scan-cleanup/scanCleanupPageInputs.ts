import {randomUUID} from 'node:crypto';
import {mkdtemp, readFile, rm, stat} from 'node:fs/promises';
import {join} from 'node:path';
import {parseDocumentRevisionToken} from '@contracts/documentRevision';
import {isAbortError} from '@contracts/isAbortError';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import {
    PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES,
    PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES,
    PDF_RASTER_MAX_RANGE_READ_BYTES,
} from '@contracts/pdfRasterJob';
import type {
    IScanCleanupPreviewPageFactsRequest,
    IScanCleanupPreviewPageSize,
    TScanCleanupPreviewPageFactsResult,
    TScanCleanupReadPreviewSourcePlaneRequest,
    TScanCleanupReadPreviewSourcePlaneResult,
} from '@contracts/scan-cleanup/previewPageInput';
import {
    SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
    SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES,
    SCAN_CLEANUP_PREVIEW_MAX_MRC_TOTAL_BYTES,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES,
} from '@contracts/scan-cleanup/previewPageInput';
import type {TScanCleanupWarningEvent} from '@contracts/scan-cleanup/nativeProtocolV3';
import {attachScanCleanupPageOverrideDefaults} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type {IPlatformMainSenderContext} from '@contracts/platformFeature';
import {
    defaultScanCleanupDetectionDependencies,
    type IScanCleanupDetectionService,
} from '@electron/features/scan-cleanup/scanCleanupDetectionDependencies';
import {
    allocateScanCleanupHostSessionId,
    closeScanCleanupHostSession,
    resolveScanCleanupPageComplexityFromI1,
    tryRenderScanCleanupExactOp47P6,
} from '@electron/features/scan-cleanup/scanCleanupHostRaster';
import {
    readBoundedPreviewGeometry,
    runWithScanCleanupMeasurementProbeObserver,
    unwrapScanCleanupOwnerAbandonedError,
} from '@electron/features/scan-cleanup/scanCleanupRasterMeasurement';
import {
    hasBoundedMatchedRasterResample,
    isScanCleanupSignalAborted,
    type IBoundedPreviewGeometry,
    type IScanCleanupDetectionSubscriber,
    type IScanCleanupNativeDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import {logScanCleanupMessage} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionIo';
import {
    assertWorkingCopyRevisionCurrent,
    getWorkingCopyBackingEntry,
    isPinnedDocumentRevisionRef,
    onDocumentRevisionChanged,
    runWithWorkingCopyReadBacking,
} from '@electron/file-access/documentStore';
import {quarantineWorkingCopy} from '@electron/file-access/workingCopyQuarantine';
import {getCurrentMainOperationCancellationSignal, registerMainOperation} from '@electron/operation-lifecycle/mainOperationLifecycle';
import {createPdfDerivedView, type IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import type {IPdfPageSize, IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {createBoundedPdfRangeReader, type IBoundedPdfRangeReader} from '@electron/pdf/pdfRasterHost';
import {createPdfJobDecryptScope} from '@electron/pdf/sourceDpiDetection';
import {
    getActiveRendererHeavyWorkRunContext,
    type IActiveRendererHeavyWorkLease,
    type IRendererHeavyWorkFrame,
    type IRendererHeavyWorkLookupOptions,
    type IRendererHeavyWorkSender,
} from '@electron/resources/rendererHeavyWork';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {isSameFileIdentity, readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {
    resolveScanCleanupPreviewCanvasPlan,
    serializeScanCleanupDocumentCanvasAccumulator,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {
    composeScanCleanupHostRasterRoi,
    resolveScanCleanupHostPageGeometry,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import {PREVIEW_DPI, resolvePagePreviewDpi} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {
    resolveSourceMrcLayerRejection,
    resolveSourceMrcReuseRejection,
} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import {
    scaleScanCleanupSourceDpiForUserUnit,
    type IDetectedPageRaster,
    type IScanCleanupPageRasterSource,
} from '@evb/scan-cleanup/core/types';

const logger = createLogger('scan-cleanup-page-inputs');

export type TScanCleanupPageInputSender = IScanCleanupDetectionSubscriber & IRendererHeavyWorkSender;
export type TScanCleanupPageInputContext = IPlatformMainSenderContext<
    TScanCleanupPageInputSender,
    IRendererHeavyWorkFrame | null | undefined
>;

export interface IScanCleanupPageInputsDependencies {
    detection: Pick<IScanCleanupDetectionService, 'resolvePreviewPagePlan' | 'rasterRetention'>;
    nativeDependencies?: IScanCleanupNativeDependencies;
    getActiveLease?: (sender: IRendererHeavyWorkSender, options?: IRendererHeavyWorkLookupOptions) => IActiveRendererHeavyWorkLease | null;
    assertRevisionCurrent?: (sourcePdfPath: string, documentRevision: string, senderId: number) => Promise<void>;
    runWithReadBacking?: <TResult>(
        sourcePdfPath: string,
        operation: (physicalReadPath: string, assertOriginalUnchanged: () => Promise<void>) => Promise<TResult>,
        options?: {ownerWebContentsId?: number},
    ) => Promise<TResult>;
    createDerivedView?: typeof createPdfDerivedView;
    tryRenderExactOp47P6?: typeof tryRenderScanCleanupExactOp47P6;
    resolvePageComplexity?: typeof resolveScanCleanupPageComplexityFromI1;
    subscribeDocumentRevisionChanged?: typeof onDocumentRevisionChanged;
    mediaViewRangeLimits?: {
        maxRangeReadBytes?: number;
        maxAggregateReadBytes?: number;
        maxUniqueRangeBytes?: number;
    };
}

interface IActiveDerivedMediaView {
    readonly viewId: string;
    readonly view: IPdfDerivedView;
    readonly rangeReader: IBoundedPdfRangeReader;
    readonly byteLength: number;
}

interface IActiveSenderPreviewInput {
    readonly inputGeneration: number;
    readonly senderId: number;
    readonly leaseId: string;
    readonly leaseGeneration: number;
    readonly sourcePdfPath: string;
    readonly ownerId: string;
    readonly documentRevision: string;
    readonly pageNumber: number;
    readonly physicalPath: string;
    readonly sourceWitness: IFileIdentity;
    readonly pageSize: IPdfPageSize | undefined;
    readonly dominantRaster: IDetectedPageRaster | undefined;
    readonly controller: AbortController;
    readonly activeOps: Set<Promise<unknown>>;
    derivedView: IActiveDerivedMediaView | null;
    derivedViewPromise: Promise<IActiveDerivedMediaView> | null;
    scanCleanupSessionId?: number | undefined;
    scanCleanupSessionWasmPath?: string | null | undefined;
    retired: boolean;
    retirePromise: Promise<void> | null;
}

interface IInFlightFactsCall {
    readonly generation: number;
    readonly controller: AbortController;
    readonly settled: Promise<void>;
}

interface ISenderLifetimeRecord {
    readonly sender: TScanCleanupPageInputSender;
    readonly stop: () => void;
}

function linkAbortSignals(signals: ReadonlyArray<AbortSignal | undefined>): {signal: AbortSignal; dispose: () => void} {
    const controller = new AbortController();
    const cleanups: Array<() => void> = [];
    for (const source of signals) {
        if (source === undefined) {
            continue;
        }
        if (source.aborted) {
            controller.abort(source.reason);
            break;
        }
        const onAbort = () => {
            if (!controller.signal.aborted) {
                controller.abort(source.reason);
            }
        };
        source.addEventListener('abort', onAbort, {once: true});
        cleanups.push(() => source.removeEventListener('abort', onAbort));
    }
    return {
        signal: controller.signal,
        dispose: () => {
            for (const cleanup of cleanups) {
                cleanup();
            }
        },
    };
}

function toWirePageSize(pageSize: IPdfPageSize | undefined): IScanCleanupPreviewPageSize | undefined {
    if (pageSize === undefined) {
        return undefined;
    }
    return {
        pageNumber: pageSize.pageNumber,
        xPoints: pageSize.xPoints,
        yPoints: pageSize.yPoints,
        widthPoints: pageSize.widthPoints,
        heightPoints: pageSize.heightPoints,
        rotation: pageSize.rotation,
        ...(pageSize.popplerRotation === undefined ? {} : {popplerRotation: pageSize.popplerRotation}),
        ...(pageSize.userUnit === undefined ? {} : {userUnit: pageSize.userUnit}),
        ...(pageSize.mediaXPoints === undefined ? {} : {mediaXPoints: pageSize.mediaXPoints}),
        ...(pageSize.mediaYPoints === undefined ? {} : {mediaYPoints: pageSize.mediaYPoints}),
        ...(pageSize.mediaWidthPoints === undefined ? {} : {mediaWidthPoints: pageSize.mediaWidthPoints}),
        ...(pageSize.mediaHeightPoints === undefined ? {} : {mediaHeightPoints: pageSize.mediaHeightPoints}),
        ...(pageSize.cropXPoints === undefined ? {} : {cropXPoints: pageSize.cropXPoints}),
        ...(pageSize.cropYPoints === undefined ? {} : {cropYPoints: pageSize.cropYPoints}),
        ...(pageSize.cropWidthPoints === undefined ? {} : {cropWidthPoints: pageSize.cropWidthPoints}),
        ...(pageSize.cropHeightPoints === undefined ? {} : {cropHeightPoints: pageSize.cropHeightPoints}),
        ...(pageSize.renderBox === undefined ? {} : {renderBox: pageSize.renderBox}),
        ...(pageSize.allImagesPageAligned === undefined ? {} : {allImagesPageAligned: pageSize.allImagesPageAligned}),
        ...(pageSize.dominantImageWidthPx === undefined ? {} : {dominantImageWidthPx: pageSize.dominantImageWidthPx}),
        ...(pageSize.dominantImageHeightPx === undefined ? {} : {dominantImageHeightPx: pageSize.dominantImageHeightPx}),
        ...(pageSize.dominantImageWidthPoints === undefined ? {} : {dominantImageWidthPoints: pageSize.dominantImageWidthPoints}),
        ...(pageSize.dominantImageHeightPoints === undefined ? {} : {dominantImageHeightPoints: pageSize.dominantImageHeightPoints}),
    };
}

function defaultAssertRevisionCurrent(sourcePdfPath: string, documentRevision: string, senderId: number): Promise<void> {
    if (isPinnedDocumentRevisionRef(sourcePdfPath)) {
        return Promise.resolve();
    }
    if (!getWorkingCopyBackingEntry(sourcePdfPath, senderId)) {
        return Promise.reject(Object.assign(new Error('Scan cleanup working copy is not open for this sender'), {code: 'SOURCE_STALE'}));
    }
    const token = parseDocumentRevisionToken(documentRevision);
    if (token === null) {
        return Promise.reject(Object.assign(new Error('Invalid scan cleanup document revision token'), {code: 'SOURCE_STALE'}));
    }
    return assertWorkingCopyRevisionCurrent(sourcePdfPath, token, senderId);
}

function isSourceStaleError(error: unknown): boolean {
    if (!(error instanceof Error)) {
        return false;
    }
    const code = (error as {code?: unknown}).code;
    return (
        code === 'SOURCE_STALE' ||
        code === 'SOURCE_REPLACED' ||
        code === 'STALE_REVISION' ||
        code === 'DOCUMENT_REVISION_STALE' ||
        code === 'WORKING_COPY_MISSING' ||
        code === 'source-missing' ||
        error.message.includes('not managed') ||
        error.message.includes('not open') ||
        error.message.includes('stale')
    );
}

export interface IScanCleanupPageInputsService {
    getPreviewPageFacts(
        context: TScanCleanupPageInputContext,
        request: IScanCleanupPreviewPageFactsRequest,
    ): Promise<TScanCleanupPreviewPageFactsResult>;
    readPreviewSourcePlane(
        context: TScanCleanupPageInputContext,
        request: TScanCleanupReadPreviewSourcePlaneRequest,
    ): Promise<TScanCleanupReadPreviewSourcePlaneResult>;
    dispose(): Promise<void>;
}

/**
 * Thin main-process adapter for renderer-owned Scan Cleanup previews.
 * Supplies bounded per-page facts, <=4 MP exact Op 47 P6 planes, validated
 * MRC selection/background layers, and opaque generation-bound range reads
 * over transient `remove-crop` derived views. Runs every native child under
 * the window's active `rendererHeavyWork` broker run context and never invokes
 * cleanup WASM or PNG encoding in main.
 */
export function createScanCleanupPageInputsService(dependencies: IScanCleanupPageInputsDependencies): IScanCleanupPageInputsService {
    const nativeDeps = dependencies.nativeDependencies ?? defaultScanCleanupDetectionDependencies;
    const getActiveLease = dependencies.getActiveLease ?? getActiveRendererHeavyWorkRunContext;
    const assertRevisionCurrent = dependencies.assertRevisionCurrent ?? defaultAssertRevisionCurrent;
    const runWithReadBacking = dependencies.runWithReadBacking ?? runWithWorkingCopyReadBacking;
    const createDerivedView = dependencies.createDerivedView ?? createPdfDerivedView;
    const tryRenderExactOp47P6 = dependencies.tryRenderExactOp47P6 ?? tryRenderScanCleanupExactOp47P6;
    const resolvePageComplexity = dependencies.resolvePageComplexity ?? resolveScanCleanupPageComplexityFromI1;
    const subscribeRevisionChanged = dependencies.subscribeDocumentRevisionChanged ?? onDocumentRevisionChanged;

    const mediaViewRangeLimits = {
        maxRangeReadBytes: Math.min(
            dependencies.mediaViewRangeLimits?.maxRangeReadBytes ?? PDF_RASTER_MAX_RANGE_READ_BYTES,
            PDF_RASTER_MAX_RANGE_READ_BYTES,
        ),
        maxAggregateReadBytes: dependencies.mediaViewRangeLimits?.maxAggregateReadBytes ?? PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES,
        maxUniqueRangeBytes: dependencies.mediaViewRangeLimits?.maxUniqueRangeBytes ?? PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES,
    };

    const activeBySender = new Map<number, IActiveSenderPreviewInput>();
    const inFlightFactsBySender = new Map<number, IInFlightFactsCall>();
    const allInFlightFacts = new Set<IInFlightFactsCall>();
    const retiringBySender = new Map<number, Set<Promise<void>>>();
    const allRetiring = new Set<Promise<void>>();
    const senderLifetimes = new Map<number, ISenderLifetimeRecord>();
    let inputGenerationCounter = 0;
    let disposed = false;

    const trackSenderRetirement = (senderId: number, pending: Promise<void>): Promise<void> => {
        let senderSet = retiringBySender.get(senderId);
        if (senderSet === undefined) {
            senderSet = new Set();
            retiringBySender.set(senderId, senderSet);
        }
        senderSet.add(pending);
        allRetiring.add(pending);
        void pending.finally(() => {
            allRetiring.delete(pending);
            const currentSet = retiringBySender.get(senderId);
            currentSet?.delete(pending);
            if (currentSet !== undefined && currentSet.size === 0) {
                retiringBySender.delete(senderId);
            }
        });
        return pending;
    };

    const retireInput = (input: IActiveSenderPreviewInput, reason: string): Promise<void> => {
        if (input.retirePromise !== null) {
            return input.retirePromise;
        }
        input.retired = true;
        if (activeBySender.get(input.senderId) === input) {
            activeBySender.delete(input.senderId);
        }
        if (!input.controller.signal.aborted) {
            input.controller.abort(new DOMException(`Scan cleanup preview input retired: ${reason}`, 'AbortError'));
        }
        const pending = (async () => {
            if (input.activeOps.size > 0) {
                await Promise.allSettled([...input.activeOps]);
            }
            if (input.scanCleanupSessionId !== undefined) {
                const sessionIdToClose = input.scanCleanupSessionId;
                input.scanCleanupSessionId = undefined;
                await closeScanCleanupHostSession({
                    sessionId: sessionIdToClose,
                    pageOpsWasmPath: input.scanCleanupSessionWasmPath,
                });
            }
            if (input.derivedViewPromise !== null) {
                await input.derivedViewPromise.catch(() => undefined);
            }
            const derived = input.derivedView;
            input.derivedView = null;
            if (derived !== null) {
                await derived.rangeReader.close().catch(() => undefined);
                try {
                    await derived.view.dispose();
                } catch (error) {
                    const detail = getUnprovenNativeTerminationDetail(error);
                    if (detail !== undefined) {
                        quarantineWorkingCopy(input.sourcePdfPath, detail);
                    }
                    logger.warn('Failed to dispose transient scan cleanup preview derived view', {
                        pageNumber: input.pageNumber,
                        error: getErrorMessage(error),
                    });
                }
            }
        })();
        input.retirePromise = pending;
        return trackSenderRetirement(input.senderId, pending);
    };

    const joinSenderRetirements = async (senderId: number): Promise<void> => {
        for (;;) {
            const current = activeBySender.get(senderId);
            if (current !== undefined) {
                await retireInput(current, 'superseded-by-next-page-facts');
                continue;
            }
            const retiring = retiringBySender.get(senderId);
            if (retiring === undefined || retiring.size === 0) {
                return;
            }
            await Promise.allSettled([...retiring]);
        }
    };

    const retireSender = (senderId: number, reason: string) => {
        const inFlight = inFlightFactsBySender.get(senderId);
        if (inFlight !== undefined && !inFlight.controller.signal.aborted) {
            inFlight.controller.abort(new DOMException(`Scan cleanup preview facts retired: ${reason}`, 'AbortError'));
        }
        const current = activeBySender.get(senderId);
        if (current !== undefined) {
            void retireInput(current, reason);
        }
    };

    const ensureSenderLifetimeWatch = (sender: TScanCleanupPageInputSender) => {
        const existing = senderLifetimes.get(sender.id);
        if (existing?.sender === sender) {
            return;
        }
        existing?.stop();
        const stop = onSenderLifetimeEnd(
            sender,
            (end) => {
                const record = senderLifetimes.get(sender.id);
                if (record?.sender === sender && end !== 'main-frame-navigation') {
                    senderLifetimes.delete(sender.id);
                    record.stop();
                }
                retireSender(sender.id, end);
            },
            {navigation: true},
        );
        senderLifetimes.set(sender.id, {sender, stop});
        if (sender.isDestroyed()) {
            retireSender(sender.id, 'sender-destroyed');
        }
    };

    const unsubscribeRevisionChanged = subscribeRevisionChanged((event) => {
        for (const active of [...activeBySender.values()]) {
            if (active.sourcePdfPath === event.documentRef) {
                void retireInput(active, `document-revision-changed:${event.reason}`);
            }
        }
    });

    const resolveValidLease = (
        context: TScanCleanupPageInputContext,
        leaseId: string,
        leaseGeneration: number,
    ): IActiveRendererHeavyWorkLease | null => {
        if (disposed || context.sender.isDestroyed()) {
            return null;
        }
        return getActiveLease(context.sender, {
            leaseId,
            generation: leaseGeneration,
            senderFrame: context.senderFrame,
        });
    };

    const trackActiveOp = <T>(input: IActiveSenderPreviewInput, work: () => Promise<T>): Promise<T> => {
        const promise = work();
        const tracked = promise.then(
            () => undefined,
            () => undefined,
        );
        input.activeOps.add(tracked);
        void tracked.finally(() => input.activeOps.delete(tracked));
        return promise;
    };

    return {
        async getPreviewPageFacts(context, request): Promise<TScanCleanupPreviewPageFactsResult> {
            const invokeSignal = getCurrentMainOperationCancellationSignal();
            if (invokeSignal?.aborted) {
                return {status: 'unavailable', reason: 'canceled'};
            }
            const activeLease = resolveValidLease(context, request.leaseId, request.leaseGeneration);
            if (activeLease === null) {
                return {status: 'unavailable', reason: 'lease-expired'};
            }
            ensureSenderLifetimeWatch(context.sender);

            const factsSettled = Promise.withResolvers<boolean>();
            activeLease.brokerRun.onTerminationProof(factsSettled.promise);
            let factsTerminationProven = true;
            let factsFinalizerScheduled = false;

            const inputGeneration = ++inputGenerationCounter;
            const factsAdmissionController = new AbortController();
            const factsAdmissionSettled = Promise.withResolvers<void>();
            const inFlightRecord: IInFlightFactsCall = {
                generation: inputGeneration,
                controller: factsAdmissionController,
                settled: factsAdmissionSettled.promise,
            };
            // Reserve facts admission synchronously per sender before any await so concurrent
            // calls on the same sender supersede and serialize cleanly instead of racing.
            const previousFacts = inFlightFactsBySender.get(context.senderId);
            if (previousFacts !== undefined && !previousFacts.controller.signal.aborted) {
                previousFacts.controller.abort(new DOMException('Scan cleanup preview facts superseded by newer request', 'AbortError'));
            }
            inFlightFactsBySender.set(context.senderId, inFlightRecord);
            allInFlightFacts.add(inFlightRecord);

            try {
                if (previousFacts !== undefined) {
                    await previousFacts.settled.catch(() => undefined);
                }
                await joinSenderRetirements(context.senderId);

                if (
                    disposed ||
                    factsAdmissionController.signal.aborted ||
                    inFlightFactsBySender.get(context.senderId) !== inFlightRecord ||
                    invokeSignal?.aborted ||
                    activeLease.signal.aborted ||
                    !activeLease.isCurrent()
                ) {
                    return {
                        status: 'unavailable',
                        reason: activeLease.isCurrent() ? 'canceled' : 'lease-expired',
                    };
                }

                try {
                    await assertRevisionCurrent(request.sourcePdfPath, request.documentRevision, context.senderId);
                } catch (error) {
                    if (isSourceStaleError(error)) {
                        return {status: 'unavailable', reason: 'source-stale', detail: getErrorMessage(error)};
                    }
                    throw error;
                }

                const inputController = new AbortController();
                const opAbort = new AbortController();
                const mainOp = registerMainOperation({
                    kind: 'abortable-work',
                    workingCopyPath: request.sourcePdfPath,
                    cancelOnWorkingCopyClose: true,
                    cancel: () => {
                        if (!opAbort.signal.aborted) {
                            opAbort.abort(new DOMException('Working copy closed during scan cleanup preview facts', 'AbortError'));
                        }
                        const current = activeBySender.get(context.senderId);
                        if (current?.inputGeneration === inputGeneration) {
                            void retireInput(current, 'working-copy-closed');
                        }
                    },
                });
                const factsRetirement = Promise.withResolvers<void>();
                trackSenderRetirement(context.senderId, factsRetirement.promise);

                const pendingProbes = new Set<Promise<void>>();
                let probeUnprovenDetail: string | undefined;
                let deferredDocCleanup: (() => Promise<void>) | null = null;
                const trackProbe = (probePromise: Promise<unknown>) => {
                    const tracked = probePromise.then(
                        () => undefined,
                        (error: unknown) => {
                            const detail = getUnprovenNativeTerminationDetail(unwrapScanCleanupOwnerAbandonedError(error));
                            if (detail !== undefined && probeUnprovenDetail === undefined) {
                                probeUnprovenDetail = detail;
                            }
                        },
                    );
                    pendingProbes.add(tracked);
                    void tracked.finally(() => {
                        pendingProbes.delete(tracked);
                    });
                };

                const linked = linkAbortSignals([
                    invokeSignal,
                    activeLease.signal,
                    factsAdmissionController.signal,
                    inputController.signal,
                    opAbort.signal,
                ]);
                const signal = linked.signal;
                const claimId = `scan-cleanup:${String(context.senderId)}:preview-facts:${String(inputGeneration)}`;
                const normalizedOptions = {
                    ...request.options,
                    pageOverrides: {...request.options.pageOverrides},
                };
                attachScanCleanupPageOverrideDefaults(
                    normalizedOptions.pageOverrides,
                    normalizedOptions.pageOverrideDefaults,
                    normalizedOptions.marginsMm,
                );
                const normalizedRequest = {
                    ...request,
                    options: normalizedOptions,
                };

                let scratchDir: string | null = null;
                const finalizeFacts = async () => {
                    while (pendingProbes.size > 0) {
                        await Promise.allSettled([...pendingProbes]);
                    }
                    if (probeUnprovenDetail !== undefined) {
                        factsTerminationProven = false;
                        quarantineWorkingCopy(request.sourcePdfPath, probeUnprovenDetail);
                    }
                    if (deferredDocCleanup !== null) {
                        await deferredDocCleanup();
                        deferredDocCleanup = null;
                    }
                    if (scratchDir !== null && factsTerminationProven) {
                        await rm(scratchDir, {recursive: true, force: true}).catch(() => undefined);
                    }
                    linked.dispose();
                    mainOp.complete();
                    factsSettled.resolve(factsTerminationProven);
                    factsRetirement.resolve();
                };
                try {
                    return await runWithScanCleanupMeasurementProbeObserver({trackProbe}, async () => {
                        const plannedRequest = await dependencies.detection.resolvePreviewPagePlan(context.sender, normalizedRequest);
                        signal.throwIfAborted();
                        if (!activeLease.isCurrent()) {
                            return {status: 'unavailable' as const, reason: 'lease-expired' as const};
                        }

                        return await runWithReadBacking(
                            request.sourcePdfPath,
                            async (physicalPath, assertOriginalUnchanged) => {
                                signal.throwIfAborted();
                                await assertRevisionCurrent(request.sourcePdfPath, request.documentRevision, context.senderId);
                                await assertOriginalUnchanged();
                                const sourceWitness = await readFileIdentity(physicalPath);
                                if (sourceWitness === null) {
                                    return {
                                        status: 'unavailable' as const,
                                        reason: 'source-stale' as const,
                                        detail: 'Source file is missing',
                                    };
                                }

                                const document = await dependencies.detection.rasterRetention.openDocument(
                                    {
                                        sourcePdfPath: physicalPath,
                                        documentRevision: request.documentRevision,
                                    },
                                    claimId,
                                );
                                let decryptScope: ReturnType<typeof createPdfJobDecryptScope> | undefined;
                                let pageOpsBinary: string | null = null;
                                let scanCleanupSessionId: number | undefined;
                                let sessionTransferredToActiveInput = false;
                                try {
                                    pageOpsBinary = nativeDeps.resolvePageOpsBinary();
                                    scratchDir = await mkdtemp(join(nativeDeps.getTempDir(), 'scan-cleanup-facts-'));
                                    decryptScope = createPdfJobDecryptScope({
                                        sourcePath: physicalPath,
                                        scratchRoot: scratchDir,
                                        ownerId: `scan-cleanup-preview-facts:${request.requestId}`,
                                        brokerRun: activeLease.brokerRun,
                                        ...(pageOpsBinary === null ? {} : {pageOpsBinaryPath: pageOpsBinary}),
                                        log: logScanCleanupMessage,
                                    });
                                    const warningEvents: TScanCleanupWarningEvent[] = [];
                                    const totalPages = await dependencies.detection.rasterRetention.pageCount(
                                        document,
                                        signal,
                                        activeLease.brokerRun,
                                    );
                                    signal.throwIfAborted();
                                    if (request.pageNumber > totalPages) {
                                        throw new RangeError(
                                            `Scan cleanup preview page ${String(request.pageNumber)} is outside the document`,
                                        );
                                    }

                                    let pageSizeStore: IPdfPageSizeStore | null = null;
                                    let pageSize: IPdfPageSize | undefined;
                                    let boundedGeometry: IBoundedPreviewGeometry | null = null;
                                    let previewDpi = PREVIEW_DPI;
                                    let pageSourceDpi: number | undefined;
                                    let facingPair = false;

                                    try {
                                        pageSizeStore = await dependencies.detection.rasterRetention.pageSizeStore(
                                            document,
                                            signal,
                                            activeLease.brokerRun,
                                        );
                                        boundedGeometry = await readBoundedPreviewGeometry(
                                            document,
                                            pageSizeStore,
                                            totalPages,
                                            {
                                                ...plannedRequest,
                                                sourcePdfPath: request.sourcePdfPath,
                                            },
                                            signal,
                                        );
                                        pageSize =
                                            plannedRequest.sourcePageMetadata?.renderBox === 'mediabox' &&
                                            boundedGeometry.pageSize !== undefined
                                                ? {
                                                      ...boundedGeometry.pageSize,
                                                      xPoints: plannedRequest.sourcePageMetadata.xPoints,
                                                      yPoints: plannedRequest.sourcePageMetadata.yPoints,
                                                      widthPoints: plannedRequest.sourcePageMetadata.widthPoints,
                                                      heightPoints: plannedRequest.sourcePageMetadata.heightPoints,
                                                      renderBox: 'mediabox',
                                                  }
                                                : boundedGeometry.pageSize;
                                        previewDpi = boundedGeometry.previewDpi;
                                        pageSourceDpi = boundedGeometry.pageSourceDpi;
                                        facingPair = boundedGeometry.facingPair;
                                    } catch (error) {
                                        if (getUnprovenNativeTerminationDetail(error) !== undefined || isScanCleanupSignalAborted(signal)) {
                                            throw error;
                                        }
                                        if (normalizedOptions.matchPageSize) {
                                            const detail = getErrorMessage(error);
                                            warningEvents.push({
                                                code: 'matched-canvas-geometry-unmeasured',
                                                detail,
                                            });
                                            logger.warn('Scan cleanup preview dropped matched page size', {detail});
                                        } else {
                                            logger.debug('Scan cleanup preview kept the 150-DPI geometry fallback', {
                                                error: getErrorMessage(error),
                                            });
                                        }
                                    }

                                    let boundedRasterSource: IScanCleanupPageRasterSource | null = null;
                                    let dominantRaster: IDetectedPageRaster | undefined;
                                    let rasterizedByMatching = false;

                                    if (pageSizeStore !== null) {
                                        boundedRasterSource = await dependencies.detection.rasterRetention.rasterPageSource(
                                            document,
                                            signal,
                                            activeLease.brokerRun,
                                            decryptScope,
                                        );
                                        if (!normalizedOptions.matchPageSize) {
                                            dominantRaster = await boundedRasterSource.getPageRaster(request.pageNumber);
                                        }
                                    }

                                    const resolveSourceDpiCandidate = async (): Promise<number | null> => {
                                        if (dominantRaster !== undefined) {
                                            return dominantRaster.dpi;
                                        }
                                        if (boundedRasterSource?.detected === true) {
                                            return null;
                                        }
                                        const detected = await dependencies.detection.rasterRetention.sourceDpi(
                                            document,
                                            request.pageNumber,
                                            signal,
                                            activeLease.brokerRun,
                                            decryptScope,
                                        );
                                        return detected === null
                                            ? null
                                            : scaleScanCleanupSourceDpiForUserUnit(detected, pageSize?.userUnit);
                                    };

                                    let sourceDpiCandidate: number | null | undefined;
                                    if (!normalizedOptions.matchPageSize) {
                                        sourceDpiCandidate = await resolveSourceDpiCandidate();
                                        if (
                                            sourceDpiCandidate !== null &&
                                            sourceDpiCandidate !== undefined &&
                                            Number.isFinite(sourceDpiCandidate) &&
                                            sourceDpiCandidate > 0
                                        ) {
                                            previewDpi = Math.min(PREVIEW_DPI, sourceDpiCandidate);
                                            pageSourceDpi = sourceDpiCandidate;
                                        }
                                    }

                                    const pagePreviewRenderDpi =
                                        pageSize === undefined
                                            ? previewDpi
                                            : resolvePagePreviewDpi(pageSize, Math.min(PREVIEW_DPI, pageSourceDpi ?? previewDpi));
                                    const canvasPlan = resolveScanCleanupPreviewCanvasPlan({
                                        accumulator:
                                            normalizedOptions.matchPageSize && boundedGeometry !== null
                                                ? boundedGeometry.accumulator
                                                : null,
                                        previewDpi,
                                        pagePreviewRenderDpi,
                                        options: normalizedOptions,
                                        layoutEvidenceComplete: request.layoutDetectionComplete === true,
                                        rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
                                    });

                                    if (
                                        normalizedOptions.preserveOriginalQuality === true &&
                                        normalizedOptions.matchPageSize &&
                                        canvasPlan.matchingCanvas !== null &&
                                        pageSizeStore !== null &&
                                        boundedRasterSource !== null
                                    ) {
                                        rasterizedByMatching = await hasBoundedMatchedRasterResample({
                                            canvas: canvasPlan.matchingCanvas,
                                            layoutByPage: request.layoutByPage,
                                            options: normalizedOptions,
                                            pageSizeStore,
                                            rasterSource: boundedRasterSource,
                                        });
                                    }

                                    if (boundedRasterSource !== null && normalizedOptions.matchPageSize) {
                                        dominantRaster = await boundedRasterSource.getPageRaster(request.pageNumber);
                                    }
                                    if (normalizedOptions.matchPageSize) {
                                        sourceDpiCandidate = await resolveSourceDpiCandidate();
                                    }

                                    const useRealScanCleanupSession =
                                        pageOpsBinary !== null &&
                                        dependencies.resolvePageComplexity === undefined &&
                                        dependencies.tryRenderExactOp47P6 === undefined;
                                    scanCleanupSessionId = useRealScanCleanupSession ? allocateScanCleanupHostSessionId() : undefined;
                                    sessionTransferredToActiveInput = false;
                                    const complexity =
                                        pageOpsBinary === null
                                            ? undefined
                                            : await resolvePageComplexity({
                                                  sourcePdfPath: physicalPath,
                                                  sourceWitness,
                                                  pageNumber: request.pageNumber,
                                                  pagePixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
                                                  pageOpsWasmPath: pageOpsBinary,
                                                  runPageOps: (await import('@electron/native-tools/pdfPageOpsWorkerClient'))
                                                      .runDesktopPageOpsWasm,
                                                  ...(scanCleanupSessionId === undefined ? {} : {sessionId: scanCleanupSessionId}),
                                                  brokerRun: activeLease.brokerRun,
                                                  signal,
                                              });

                                    signal.throwIfAborted();
                                    await assertRevisionCurrent(request.sourcePdfPath, request.documentRevision, context.senderId);
                                    await assertOriginalUnchanged();
                                    const currentWitness = await readFileIdentity(physicalPath);
                                    if (currentWitness === null || !isSameFileIdentity(currentWitness, sourceWitness)) {
                                        return {
                                            status: 'unavailable' as const,
                                            reason: 'source-stale' as const,
                                            detail: 'Source changed during facts read',
                                        };
                                    }
                                    if (
                                        disposed ||
                                        factsAdmissionController.signal.aborted ||
                                        inFlightFactsBySender.get(context.senderId) !== inFlightRecord
                                    ) {
                                        return {status: 'unavailable' as const, reason: 'canceled' as const};
                                    }
                                    if (!activeLease.isCurrent()) {
                                        return {status: 'unavailable' as const, reason: 'lease-expired' as const};
                                    }

                                    const activeInput: IActiveSenderPreviewInput = {
                                        inputGeneration,
                                        senderId: context.senderId,
                                        leaseId: request.leaseId,
                                        leaseGeneration: request.leaseGeneration,
                                        sourcePdfPath: request.sourcePdfPath,
                                        ownerId: request.ownerId,
                                        documentRevision: request.documentRevision,
                                        pageNumber: request.pageNumber,
                                        physicalPath,
                                        sourceWitness,
                                        pageSize,
                                        dominantRaster,
                                        controller: inputController,
                                        activeOps: new Set(),
                                        derivedView: null,
                                        derivedViewPromise: null,
                                        ...(scanCleanupSessionId === undefined
                                            ? {}
                                            : {scanCleanupSessionId, scanCleanupSessionWasmPath: pageOpsBinary}),
                                        retired: false,
                                        retirePromise: null,
                                    };
                                    sessionTransferredToActiveInput = true;
                                    activeBySender.set(context.senderId, activeInput);
                                    const onLeaseAbort = () => {
                                        if (activeBySender.get(context.senderId) === activeInput) {
                                            void retireInput(activeInput, 'lease-ended');
                                        }
                                    };
                                    if (activeLease.signal.aborted) {
                                        onLeaseAbort();
                                        return {status: 'unavailable' as const, reason: 'lease-expired' as const};
                                    }
                                    activeLease.signal.addEventListener('abort', onLeaseAbort, {once: true});

                                    const selectedBox = pageSize?.renderBox === 'mediabox' ? 'mediabox' : 'cropbox';
                                    return {
                                        status: 'ok' as const,
                                        inputGeneration,
                                        totalPages,
                                        ...(pageSize === undefined ? {} : {pageSize: toWirePageSize(pageSize)}),
                                        previewDpi,
                                        ...(pageSourceDpi === undefined ? {} : {pageSourceDpi}),
                                        facingPair,
                                        ...(plannedRequest.pagePlanEvidence === undefined
                                            ? {}
                                            : {pagePlanEvidence: plannedRequest.pagePlanEvidence}),
                                        ...(plannedRequest.sourcePageMetadata === undefined
                                            ? {}
                                            : {sourcePageMetadata: plannedRequest.sourcePageMetadata}),
                                        ...(dominantRaster === undefined ? {} : {dominantRaster: {...dominantRaster}}),
                                        selectedBox,
                                        ...(normalizedOptions.matchPageSize && boundedGeometry !== null
                                            ? {
                                                  canvasAccumulator: serializeScanCleanupDocumentCanvasAccumulator(
                                                      boundedGeometry.accumulator,
                                                  ),
                                              }
                                            : {}),
                                        rasterizedByMatching,
                                        ...(sourceDpiCandidate === undefined ? {} : {sourceDpiCandidate}),
                                        sourceRasterDetected: dominantRaster !== undefined,
                                        warningEvents,
                                        ...(complexity === undefined ? {} : {complexity}),
                                    };
                                } finally {
                                    if (!sessionTransferredToActiveInput && scanCleanupSessionId !== undefined) {
                                        const sessionIdToClose = scanCleanupSessionId;
                                        scanCleanupSessionId = undefined;
                                        void closeScanCleanupHostSession({
                                            sessionId: sessionIdToClose,
                                            pageOpsWasmPath: pageOpsBinary,
                                        });
                                    }
                                    const releaseDocResources = async () => {
                                        await decryptScope?.dispose().catch(() => undefined);
                                        await dependencies.detection.rasterRetention.release(document, claimId).catch(() => undefined);
                                    };
                                    if (pendingProbes.size > 0) {
                                        deferredDocCleanup = releaseDocResources;
                                    } else {
                                        await releaseDocResources();
                                    }
                                }
                            },
                            {ownerWebContentsId: context.senderId},
                        );
                    });
                } catch (error) {
                    const unproven = getUnprovenNativeTerminationDetail(error);
                    if (unproven !== undefined) {
                        factsTerminationProven = false;
                        quarantineWorkingCopy(request.sourcePdfPath, unproven);
                        throw error;
                    }
                    if (signal.aborted || isAbortError(error)) {
                        return {
                            status: 'unavailable',
                            reason: activeLease.isCurrent() ? 'canceled' : 'lease-expired',
                        };
                    }
                    if (isSourceStaleError(error)) {
                        return {status: 'unavailable', reason: 'source-stale', detail: getErrorMessage(error)};
                    }
                    throw error;
                } finally {
                    factsFinalizerScheduled = true;
                    if (pendingProbes.size > 0) {
                        void finalizeFacts();
                    } else {
                        await finalizeFacts();
                    }
                }
            } finally {
                if (inFlightFactsBySender.get(context.senderId) === inFlightRecord) {
                    inFlightFactsBySender.delete(context.senderId);
                }
                allInFlightFacts.delete(inFlightRecord);
                factsAdmissionSettled.resolve();
                if (!factsFinalizerScheduled) {
                    factsSettled.resolve(factsTerminationProven);
                }
            }
        },

        async readPreviewSourcePlane(context, request): Promise<TScanCleanupReadPreviewSourcePlaneResult> {
            const invokeSignal = getCurrentMainOperationCancellationSignal();
            if (invokeSignal?.aborted) {
                return {kind: request.kind, status: 'unavailable', reason: 'canceled'};
            }
            const activeLease = resolveValidLease(context, request.leaseId, request.leaseGeneration);
            if (activeLease === null) {
                return {kind: request.kind, status: 'unavailable', reason: 'lease-expired'};
            }
            const activeInput = activeBySender.get(context.senderId);
            if (
                activeInput === undefined ||
                activeInput.retired ||
                activeInput.inputGeneration !== request.inputGeneration ||
                activeInput.leaseId !== request.leaseId ||
                activeInput.leaseGeneration !== request.leaseGeneration ||
                activeInput.sourcePdfPath !== request.sourcePdfPath ||
                activeInput.ownerId !== request.ownerId ||
                activeInput.documentRevision !== request.documentRevision ||
                activeInput.pageNumber !== request.pageNumber
            ) {
                return request.kind === 'mediaViewRange'
                    ? {
                          kind: 'mediaViewRange',
                          status: 'unavailable',
                          reason: 'view-retired',
                      }
                    : {
                          kind: request.kind,
                          status: 'unavailable',
                          reason: 'source-stale',
                      };
            }

            const opAbort = new AbortController();
            const mainOp = registerMainOperation({
                kind: 'abortable-work',
                workingCopyPath: request.sourcePdfPath,
                cancelOnWorkingCopyClose: true,
                cancel: () => {
                    if (!opAbort.signal.aborted) {
                        opAbort.abort(new DOMException('Working copy closed during scan cleanup preview source plane read', 'AbortError'));
                    }
                    void retireInput(activeInput, 'working-copy-closed');
                },
            });
            const planeSettled = Promise.withResolvers<boolean>();
            activeLease.brokerRun.onTerminationProof(planeSettled.promise);
            let planeTerminationProven = true;

            const linked = linkAbortSignals([invokeSignal, activeLease.signal, activeInput.controller.signal, opAbort.signal]);
            const signal = linked.signal;
            const checkFence = async (): Promise<'ok' | 'lease-expired' | 'canceled' | 'source-stale'> => {
                if (!activeLease.isCurrent()) {
                    return 'lease-expired';
                }
                if (signal.aborted || activeInput.retired || activeBySender.get(context.senderId) !== activeInput) {
                    return 'canceled';
                }
                try {
                    await assertRevisionCurrent(request.sourcePdfPath, request.documentRevision, context.senderId);
                } catch (error) {
                    if (isSourceStaleError(error)) {
                        return 'source-stale';
                    }
                    throw error;
                }
                return 'ok';
            };

            try {
                return await trackActiveOp(activeInput, async (): Promise<TScanCleanupReadPreviewSourcePlaneResult> => {
                    const initialFence = await checkFence();
                    if (initialFence !== 'ok') {
                        return {kind: request.kind, status: 'unavailable', reason: initialFence};
                    }

                    if (request.kind === 'mediaViewRange') {
                        const derived = activeInput.derivedView;
                        if (derived === null || derived.viewId !== request.viewId) {
                            return {kind: 'mediaViewRange', status: 'unavailable', reason: 'view-retired'};
                        }
                        if (request.offset >= derived.byteLength) {
                            throw new RangeError(
                                `Derived view range offset ${String(request.offset)} exceeds length ${String(derived.byteLength)}`,
                            );
                        }
                        const readLength = Math.min(
                            request.length,
                            mediaViewRangeLimits.maxRangeReadBytes,
                            derived.byteLength - request.offset,
                        );
                        const bytes = await derived.rangeReader.readRange(request.offset, readLength);
                        const postFence = await checkFence();
                        if (postFence !== 'ok' || activeInput.derivedView !== derived) {
                            return {
                                kind: 'mediaViewRange',
                                status: 'unavailable',
                                reason: postFence === 'ok' ? 'view-retired' : postFence,
                            };
                        }
                        return {
                            kind: 'mediaViewRange',
                            status: 'ok',
                            bytes,
                            offset: request.offset,
                            totalByteLength: derived.byteLength,
                        };
                    }

                    if (request.kind === 'exactRaster') {
                        if (activeInput.pageSize === undefined) {
                            return {kind: 'exactRaster', status: 'declined', reason: 'page-geometry-unavailable'};
                        }
                        const plan = resolveScanCleanupHostPageGeometry(activeInput.pageSize, request.physicalDpi, request.renderBox);
                        const composed = composeScanCleanupHostRasterRoi(plan, request.roi);
                        if (
                            composed.expectedWidthPx > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                            composed.expectedHeightPx > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                            composed.expectedWidthPx * composed.expectedHeightPx > SCAN_CLEANUP_PREVIEW_MAX_PIXELS
                        ) {
                            return {kind: 'exactRaster', status: 'declined', reason: 'exceeds-preview-pixel-cap'};
                        }

                        return await runWithReadBacking(
                            request.sourcePdfPath,
                            async (physicalPath, assertOriginalUnchanged) => {
                                await assertOriginalUnchanged();
                                const witness = await readFileIdentity(physicalPath);
                                if (witness === null || !isSameFileIdentity(witness, activeInput.sourceWitness)) {
                                    return {kind: 'exactRaster' as const, status: 'unavailable' as const, reason: 'source-stale' as const};
                                }
                                const scratchDir = await mkdtemp(join(nativeDeps.getTempDir(), 'scan-cleanup-exact-'));
                                const op47OutputPath = join(scratchDir, `page-${String(request.pageNumber)}.ppm`);
                                let keepTempForUnproven = false;
                                try {
                                    const op47 = await tryRenderExactOp47P6({
                                        sourcePdfPath: physicalPath,
                                        pageNumber: request.pageNumber,
                                        plan,
                                        composed,
                                        maxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
                                        maxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
                                        annotations: 'exclude',
                                        outputPath: op47OutputPath,
                                        pageOpsWasmPath: nativeDeps.resolvePageOpsBinary(),
                                        ...(activeInput.scanCleanupSessionId === undefined
                                            ? {}
                                            : {sessionId: activeInput.scanCleanupSessionId}),
                                        brokerRun: activeLease.brokerRun,
                                        signal,
                                        log: logScanCleanupMessage,
                                    });
                                    if (op47.status === 'rendered') {
                                        if (op47.byteLength > SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES) {
                                            return {
                                                kind: 'exactRaster' as const,
                                                status: 'declined' as const,
                                                reason: 'ppm-exceeds-byte-cap',
                                            };
                                        }
                                        const bytes = await readFile(op47OutputPath);
                                        if (bytes.byteLength !== op47.byteLength || bytes.byteLength > SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES) {
                                            return {
                                                kind: 'exactRaster' as const,
                                                status: 'declined' as const,
                                                reason: 'ppm-size-mismatch',
                                            };
                                        }
                                        await assertOriginalUnchanged();
                                        const postFence = await checkFence();
                                        if (postFence !== 'ok') {
                                            return {kind: 'exactRaster' as const, status: 'unavailable' as const, reason: postFence};
                                        }
                                        return {
                                            kind: 'exactRaster' as const,
                                            status: 'rendered' as const,
                                            ppm: new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength),
                                            width: op47.width,
                                            height: op47.height,
                                            dpi: plan.physicalDpi,
                                        };
                                    }

                                    // Op 47 declined: if this preview renders off-crop MediaBox pixels,
                                    // prepare a generation-bound `remove-crop` derived view for the raster host,
                                    // deduplicated within this input generation.
                                    if (plan.offCropMediaBox) {
                                        let activeDerived = activeInput.derivedView;
                                        if (activeDerived === null) {
                                            if (activeInput.derivedViewPromise === null) {
                                                const creationPromise = (async (): Promise<IActiveDerivedMediaView> => {
                                                    const derivedView = await createDerivedView({
                                                        kind: 'remove-crop',
                                                        sourcePath: physicalPath,
                                                        sourceWitness: activeInput.sourceWitness,
                                                        assertRevisionCurrent: async () => {
                                                            await assertRevisionCurrent(
                                                                request.sourcePdfPath,
                                                                request.documentRevision,
                                                                context.senderId,
                                                            );
                                                            await assertOriginalUnchanged();
                                                        },
                                                        pages: [request.pageNumber],
                                                        signal,
                                                        brokerRun: activeLease.brokerRun,
                                                        scratchRoot: nativeDeps.getTempDir(),
                                                        pageOpsBinaryPath: nativeDeps.resolvePageOpsBinary(),
                                                    });
                                                    const postFence = await checkFence();
                                                    if (postFence !== 'ok' || activeInput.retired || disposed) {
                                                        await derivedView.dispose().catch(() => undefined);
                                                        throw new DOMException(
                                                            `Derived media view retired during creation (${postFence})`,
                                                            'AbortError',
                                                        );
                                                    }
                                                    let rangeReader: IBoundedPdfRangeReader;
                                                    try {
                                                        rangeReader = await createBoundedPdfRangeReader({
                                                            sourcePath: derivedView.path,
                                                            expectedWitness: derivedView.witness,
                                                            assertRevisionCurrent: () => derivedView.assertCurrent(),
                                                            signal,
                                                            limits: mediaViewRangeLimits,
                                                        });
                                                    } catch (error) {
                                                        await derivedView.dispose().catch(() => undefined);
                                                        throw error;
                                                    }
                                                    const afterReaderFence = await checkFence();
                                                    if (afterReaderFence !== 'ok' || activeInput.retired || disposed) {
                                                        await rangeReader.close().catch(() => undefined);
                                                        await derivedView.dispose().catch(() => undefined);
                                                        throw new DOMException(
                                                            `Derived media view retired after reader open (${afterReaderFence})`,
                                                            'AbortError',
                                                        );
                                                    }
                                                    const created: IActiveDerivedMediaView = {
                                                        viewId: `mv-${String(activeInput.inputGeneration)}-${randomUUID()}`,
                                                        view: derivedView,
                                                        rangeReader,
                                                        byteLength: rangeReader.size,
                                                    };
                                                    activeInput.derivedView = created;
                                                    return created;
                                                })();
                                                activeInput.derivedViewPromise = creationPromise;
                                                void creationPromise.catch(() => {
                                                    if (activeInput.derivedViewPromise === creationPromise) {
                                                        activeInput.derivedViewPromise = null;
                                                    }
                                                });
                                            }
                                            activeDerived = await activeInput.derivedViewPromise;
                                            const postWaitFence = await checkFence();
                                            if (postWaitFence !== 'ok' || activeInput.derivedView !== activeDerived) {
                                                return {
                                                    kind: 'exactRaster' as const,
                                                    status: 'unavailable' as const,
                                                    reason: postWaitFence === 'ok' ? 'canceled' : postWaitFence,
                                                };
                                            }
                                        }
                                        return {
                                            kind: 'exactRaster' as const,
                                            status: 'declined' as const,
                                            reason: op47.reason,
                                            mediaView: {
                                                viewId: activeDerived.viewId,
                                                byteLength: activeDerived.byteLength,
                                            },
                                        };
                                    }

                                    return {
                                        kind: 'exactRaster' as const,
                                        status: 'declined' as const,
                                        reason: op47.reason,
                                    };
                                } catch (error) {
                                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                                        keepTempForUnproven = true;
                                    }
                                    throw error;
                                } finally {
                                    if (!keepTempForUnproven) {
                                        await rm(scratchDir, {recursive: true, force: true}).catch(() => undefined);
                                    }
                                }
                            },
                            {ownerWebContentsId: context.senderId},
                        );
                    }

                    // kind === 'mrc'
                    if (
                        activeInput.pageSize === undefined ||
                        activeInput.dominantRaster === undefined ||
                        activeInput.dominantRaster.hasBilevelLayer !== true ||
                        nativeDeps.extractMrcLayers === undefined ||
                        resolveSourceMrcReuseRejection(activeInput.pageSize, activeInput.dominantRaster) !== undefined
                    ) {
                        return {kind: 'mrc', status: 'declined', reason: 'mrc-ineligible'};
                    }

                    // Preflight decoded pixel and dimension budgets before extraction so >4 MP MRC tuples
                    // fall back cleanly to the bounded 4 MP raster preview.
                    const estimatedMaskPixels = activeInput.dominantRaster.width * activeInput.dominantRaster.height;
                    if (
                        !Number.isFinite(estimatedMaskPixels) ||
                        estimatedMaskPixels < 1 ||
                        activeInput.dominantRaster.width > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                        activeInput.dominantRaster.height > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                        estimatedMaskPixels > SCAN_CLEANUP_PREVIEW_MAX_PIXELS
                    ) {
                        return {kind: 'mrc', status: 'declined', reason: 'mrc-exceeds-preview-pixel-budget'};
                    }

                    return await runWithReadBacking(
                        request.sourcePdfPath,
                        async (physicalPath, assertOriginalUnchanged) => {
                            await assertOriginalUnchanged();
                            const witness = await readFileIdentity(physicalPath);
                            if (witness === null || !isSameFileIdentity(witness, activeInput.sourceWitness)) {
                                return {kind: 'mrc' as const, status: 'unavailable' as const, reason: 'source-stale' as const};
                            }
                            const scratchDir = await mkdtemp(join(nativeDeps.getTempDir(), 'scan-cleanup-mrc-'));
                            const selectionPath = join(scratchDir, 'source-mrc-selection.png');
                            const backgroundPath = join(scratchDir, 'source-mrc-background.png');
                            let keepScratchForUnproven = false;
                            try {
                                const extracted = await nativeDeps.extractMrcLayers!(
                                    physicalPath,
                                    request.pageNumber,
                                    selectionPath,
                                    backgroundPath,
                                    signal,
                                    logScanCleanupMessage,
                                    activeLease.brokerRun,
                                    undefined,
                                    {
                                        maxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
                                        maxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
                                        maxMemoryBytes: SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES,
                                    },
                                );
                                if (extracted === null || resolveSourceMrcLayerRejection(activeInput.pageSize!, extracted) !== undefined) {
                                    return {kind: 'mrc' as const, status: 'declined' as const, reason: 'mrc-layer-rejected'};
                                }
                                if (
                                    extracted.foregroundWidth > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                                    extracted.foregroundHeight > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                                    extracted.foregroundWidth * extracted.foregroundHeight > SCAN_CLEANUP_PREVIEW_MAX_PIXELS
                                ) {
                                    return {kind: 'mrc' as const, status: 'declined' as const, reason: 'mrc-exceeds-preview-pixel-budget'};
                                }
                                const [selectionStat, backgroundStat] = await Promise.all([
                                    stat(extracted.selectionMaskPath),
                                    stat(extracted.backgroundPath),
                                ]);
                                if (
                                    selectionStat.size < 1 ||
                                    backgroundStat.size < 1 ||
                                    selectionStat.size + backgroundStat.size > SCAN_CLEANUP_PREVIEW_MAX_MRC_TOTAL_BYTES
                                ) {
                                    return {kind: 'mrc' as const, status: 'declined' as const, reason: 'mrc-exceeds-byte-budget'};
                                }
                                // Foreground stream bytes used solely as extraction proof stay main-side.
                                const [selectionBuf, backgroundBuf] = await Promise.all([
                                    readFile(extracted.selectionMaskPath),
                                    readFile(extracted.backgroundPath),
                                ]);
                                await assertOriginalUnchanged();
                                const postFence = await checkFence();
                                if (postFence !== 'ok') {
                                    return {kind: 'mrc' as const, status: 'unavailable' as const, reason: postFence};
                                }
                                return {
                                    kind: 'mrc' as const,
                                    status: 'extracted' as const,
                                    backgroundDpi: extracted.backgroundDpi,
                                    foregroundDpi: extracted.foregroundDpi,
                                    foregroundWidth: extracted.foregroundWidth,
                                    foregroundHeight: extracted.foregroundHeight,
                                    selectionMaskDecode: extracted.selectionMaskDecode,
                                    selection: new Uint8Array(selectionBuf.buffer, selectionBuf.byteOffset, selectionBuf.byteLength),
                                    selectionEncoding: 'raster' as const,
                                    background: new Uint8Array(backgroundBuf.buffer, backgroundBuf.byteOffset, backgroundBuf.byteLength),
                                };
                            } catch (error) {
                                if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                                    keepScratchForUnproven = true;
                                }
                                throw error;
                            } finally {
                                if (!keepScratchForUnproven) {
                                    await rm(scratchDir, {recursive: true, force: true}).catch(() => undefined);
                                }
                            }
                        },
                        {ownerWebContentsId: context.senderId},
                    );
                });
            } catch (error) {
                const unproven = getUnprovenNativeTerminationDetail(error);
                if (unproven !== undefined) {
                    planeTerminationProven = false;
                    quarantineWorkingCopy(request.sourcePdfPath, unproven);
                    throw error;
                }
                if (signal.aborted || isAbortError(error)) {
                    return {
                        kind: request.kind,
                        status: 'unavailable',
                        reason: activeLease.isCurrent() ? 'canceled' : 'lease-expired',
                    };
                }
                if (isSourceStaleError(error)) {
                    return {
                        kind: request.kind,
                        status: 'unavailable',
                        reason: 'source-stale',
                        detail: getErrorMessage(error),
                    };
                }
                throw error;
            } finally {
                linked.dispose();
                mainOp.complete();
                planeSettled.resolve(planeTerminationProven);
            }
        },

        async dispose(): Promise<void> {
            disposed = true;
            unsubscribeRevisionChanged();
            for (const record of senderLifetimes.values()) {
                record.stop();
            }
            senderLifetimes.clear();
            const inFlightFacts = [...allInFlightFacts];
            for (const call of inFlightFacts) {
                if (!call.controller.signal.aborted) {
                    call.controller.abort(new DOMException('Scan cleanup preview service disposed', 'AbortError'));
                }
            }
            const activeInputs = [...activeBySender.values()];
            activeBySender.clear();
            await Promise.allSettled([
                ...activeInputs.map((input) => retireInput(input, 'service-disposed')),
                ...inFlightFacts.map((call) => call.settled),
                ...[...allRetiring],
            ]);
        },
    };
}
