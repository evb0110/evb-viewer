import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import {quarantineWorkingCopy} from '@electron/file-access/workingCopyQuarantine';
import {isAbsolute} from 'path';
import type {
    IScanCleanupDetectionRequest,
    IScanCleanupPreviewRequest,
    IScanCleanupDetectionResult,
    IScanCleanupOwnerContext,
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPlacementAnchorCalibrationRequest,
    TScanCleanupDetectionJobState,
    TScanCleanupDetectionStartResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {TJobId} from '@contracts/shared';
import {projectScanCleanupDetectionStateForRenderer} from '@contracts/scan-cleanup/projectScanCleanupDetectionStateForRenderer';
import {attachScanCleanupPageOverrideDefaults} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    runScanCleanupDetection,
    type IScanCleanupDetectionDependencies,
    type IScanCleanupDetectionRetention,
} from '@evb/scan-cleanup/core/detection';
import {
    completeScanCleanupDetectionJobState,
    queuedScanCleanupDetectionJobState,
    runningScanCleanupDetectionJobState,
    selectUndeliveredScanCleanupDetectionResults,
} from '@evb/scan-cleanup/core/scanCleanupDetectionJobState';
import {SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@contracts/scan-cleanup/inputLimits';
import {
    SCAN_CLEANUP_JOB_RETENTION_POLICY,
    classifyScanCleanupNativeError as classifyScanCleanupError,
    scanCleanupScratchShortfall,
} from '@electron/features/scan-cleanup/scanCleanupNativeJobPolicy';
import {SCAN_CLEANUP_PLATFORM_FEATURE} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {getErrorMessage} from '@electron/utils/error';
import {createStableJobBrokerOwnerId} from '@electron/resources/jobBroker';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {createPdfJobDecryptScope, runWithOwnedDecryptScope} from '@electron/pdf/sourceDpiDetection';
import {
    releaseScanCleanupDetectionResultStoreOwner,
    releaseScanCleanupDetectionResultStoreForOwner,
    registerScanCleanupDetectionResultStore,
    retainScanCleanupDetectionResultStoreOwner,
    claimScanCleanupDetectionResultStore,
    claimCurrentScanCleanupDetectionResultStore,
    isScanCleanupDetectionResultStoreRegistered,
} from '@electron/features/scan-cleanup/detectionResultStoreRegistry';
import {
    createMainJobRegistry,
    RENDERER_DESTROYED_CANCELLATION_REASON,
    RENDER_PROCESS_GONE_CANCELLATION_REASON,
} from '@electron/operation-lifecycle/createMainJobRegistry';
import {createJobId} from '@contracts/shared';
import {createEpochMs} from '@contracts/timestamps';
import {runtimeConfig} from '@electron/runtimeConfig';
import {
    bindScanCleanupTerminationProof,
    type IRetainedDocument,
    type IScanCleanupDetectionSubscriber,
    type IScanCleanupDetectionOwnerDependencies,
    type IScanCleanupDetectionRetentionView,
    type IDetectionResult,
    type TDetectionError,
    type TDetectionSnapshot,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import type {IScanCleanupDetectionResultStore} from '@evb/scan-cleanup/core/types';
import {createLogger} from '@electron/utils/createLogger';
import {registerMainOperation, type IRegisteredMainOperation} from '@electron/operation-lifecycle/mainOperationLifecycle';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {createScanCleanupDetectionSignature} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {createScanCleanupPlacementAnchorCalibrations} from '@evb/scan-cleanup/core/createScanCleanupPlacementAnchorCalibrations';
import {
    createScanCleanupHostRasterBatchRenderer,
    type IScanCleanupHostRasterBatchPageReceipt,
} from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import {createScanCleanupHostRenderers} from '@electron/features/scan-cleanup/scanCleanupHostRaster';
import {retainScanCleanupRasterWithReceipt} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import {createScanCleanupSharedHostJobPool} from '@electron/features/scan-cleanup/scanCleanupSharedHostJobPool';
import {readFileIdentity} from '@electron/utils/fileIdentity';

const logger = createLogger('scan-cleanup-detection');
function logScanCleanupMessage(level: 'debug' | 'error' | 'info' | 'warn', message: string) {
    if (level === 'error') {
        logger.error(message, {code: 'MAIN_SCAN_CLEANUP_FAILED'});
        return;
    }
    logger[level](message);
}

export interface IScanCleanupActiveDetectionJob {
    readonly jobId: TJobId;
    readonly request: IScanCleanupDetectionRequest;
    readonly signature: string;
}

/**
 * Owns detection results after the detection job has handed them off. The job
 * registry owns job state. This owner owns the file-backed result stores and
 * the renderer delivery cursors that must outlive one progress callback.
 */
export interface IScanCleanupDetectionLifecycle {
    resetDelivery(deliveryKey: string): void;
    selectUndelivered(deliveryKey: string, results: readonly IScanCleanupDetectionResult[]): IScanCleanupDetectionResult[];
    ownResultStore(jobId: string, store: IScanCleanupDetectionResultStore): void;
    getResultStore(jobId: string): IScanCleanupDetectionResultStore | undefined;
    takeResultStore(jobId: string): IScanCleanupDetectionResultStore | undefined;
    releaseJob(jobId: string): Promise<void>;
    activeJob(ownerId: string): IScanCleanupActiveDetectionJob | undefined;
    setActiveJob(ownerId: string, job: IScanCleanupActiveDetectionJob): void;
    clearActiveJob(ownerId: string, jobId: string): void;
    dispose(): Promise<void>;
}

function createScanCleanupDetectionLifecycle(): IScanCleanupDetectionLifecycle {
    const deliveredResults = new Map<string, Map<number, number | string>>();
    const ownedResultStores = new Map<string, IScanCleanupDetectionResultStore>();
    const activeJobs = new Map<string, IScanCleanupActiveDetectionJob>();
    return {
        resetDelivery(deliveryKey) {
            deliveredResults.delete(deliveryKey);
        },
        selectUndelivered(deliveryKey, results) {
            const delivered = deliveredResults.get(deliveryKey) ?? new Map<number, number | string>();
            deliveredResults.set(deliveryKey, delivered);
            return selectUndeliveredScanCleanupDetectionResults(delivered, results);
        },
        ownResultStore(jobId, store) {
            ownedResultStores.set(jobId, store);
        },
        getResultStore(jobId) {
            return ownedResultStores.get(jobId);
        },
        takeResultStore(jobId) {
            const store = ownedResultStores.get(jobId);
            ownedResultStores.delete(jobId);
            return store;
        },
        releaseJob(jobId) {
            const store = ownedResultStores.get(jobId);
            ownedResultStores.delete(jobId);
            return store?.close().catch(() => undefined) ?? Promise.resolve();
        },
        activeJob(ownerId) {
            return activeJobs.get(ownerId);
        },
        setActiveJob(ownerId, job) {
            activeJobs.set(ownerId, job);
        },
        clearActiveJob(ownerId, jobId) {
            if (activeJobs.get(ownerId)?.jobId === jobId) {
                activeJobs.delete(ownerId);
            }
        },
        async dispose() {
            const stores = [...ownedResultStores.values()];
            ownedResultStores.clear();
            await Promise.allSettled(stores.map((store) => store.close()));
            deliveredResults.clear();
            activeJobs.clear();
        },
    };
}

export interface IScanCleanupDetectionOwner extends IScanCleanupDetectionLifecycle {
    resolvePreviewPagePlan<
        TRequest extends Pick<
            IScanCleanupPreviewRequest,
            'sourcePdfPath' | 'ownerId' | 'documentRevision' | 'pageNumber' | 'options' | 'pagePlanEvidence' | 'sourcePageMetadata'
        >,
    >(
        sender: IScanCleanupDetectionSubscriber,
        request: TRequest,
    ): Promise<TRequest>;
    detectAll: (
        sender: IScanCleanupDetectionSubscriber,
        request: IScanCleanupDetectionRequest,
    ) => Promise<TScanCleanupDetectionStartResult>;
    cancelDetection: (sender: IScanCleanupDetectionSubscriber, jobId: string, owner: IScanCleanupOwnerContext) => boolean;
    getDetectionJobState: (
        sender: IScanCleanupDetectionSubscriber,
        jobId: string,
        owner: IScanCleanupOwnerContext,
    ) => TScanCleanupDetectionJobState | null;
    subscribeDetectionJob: (
        sender: IScanCleanupDetectionSubscriber,
        jobId: string,
        owner: IScanCleanupOwnerContext,
    ) => TScanCleanupDetectionJobState | null;
    resolvePlacementAnchorCalibration: (
        sender: IScanCleanupDetectionSubscriber,
        request: IScanCleanupPlacementAnchorCalibrationRequest,
    ) => Promise<IScanCleanupPlacementAnchorCalibration>;
}

export function scanCleanupDetectionOwner(
    dependencies: IScanCleanupDetectionOwnerDependencies,
    rawRasterRetention: IScanCleanupDetectionRetentionView,
): IScanCleanupDetectionOwner {
    const detectionLifecycle = createScanCleanupDetectionLifecycle();
    interface IResultStoreOwnerBinding {
        close: () => Promise<void>;
    }
    const resultStoreOwnerBindings = new Map<string, IResultStoreOwnerBinding>();
    const placementCalibrations = createScanCleanupPlacementAnchorCalibrations();
    // A completed store is evidence about one open document, so the document's
    // working-copy close retires it. The close reaches it the way it reaches
    // every working-copy dependent: as a registered operation it cancels.
    const workingCopyCloseRetirements = new Map<string, IRegisteredMainOperation>();
    const retireOnWorkingCopyClose = (ownerKey: string, workingCopyPath: string) => {
        workingCopyCloseRetirements.get(ownerKey)?.complete();
        try {
            workingCopyCloseRetirements.set(
                ownerKey,
                registerMainOperation({
                    kind: 'resource-cleanup',
                    workingCopyPath,
                    cancelOnWorkingCopyClose: true,
                    cancel: () => retireOwnerResultStore(ownerKey),
                }),
            );
        } catch {
            // Shutdown refuses new operations and disposes every store anyway.
            workingCopyCloseRetirements.delete(ownerKey);
        }
    };
    // A calibration belongs to its store: once the store is retired, no run
    // can claim it, so its build and cached summary go with it.
    const retireOwnerResultStore = async (ownerKey: string) => {
        const closeRetirement = workingCopyCloseRetirements.get(ownerKey);
        workingCopyCloseRetirements.delete(ownerKey);
        await releaseScanCleanupDetectionResultStoreForOwner(ownerKey).finally(() => closeRetirement?.complete());
        placementCalibrations.retireUnless(isScanCleanupDetectionResultStoreRegistered);
    };
    const rendererDetectionState = (state: TScanCleanupDetectionJobState | null) =>
        state === null ? null : projectScanCleanupDetectionStateForRenderer(state);
    const detectionDeliveryKey = (senderId: number, jobId: string) => `${senderId}\u0000${jobId}`;
    const detectionJobs = createMainJobRegistry<
        TScanCleanupDetectionJobState,
        IDetectionResult,
        TDetectionError,
        IScanCleanupDetectionSubscriber
    >({
        retention: SCAN_CLEANUP_JOB_RETENTION_POLICY,
        unbindOnSettlement: true,
        progress: {
            channel: SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState,
            getEventKey: (state) => state.jobId,
            send: (subscriber, channel, state) => {
                const deliveryKey = detectionDeliveryKey(subscriber.id, state.jobId);
                if (state.status === 'queued' || state.status === 'running' || state.status === 'canceling') {
                    if (state.progress.totalUnits > SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
                        // Large runs already publish a bounded batch from core.
                        // The renderer needs only the newest classifications it
                        // can display. Full page plans remain in the file-backed
                        // result store for persistence and final cleanup.
                        detectionLifecycle.resetDelivery(deliveryKey);
                        subscriber.send(channel, rendererDetectionState(state));
                        return;
                    }
                    const changed = detectionLifecycle.selectUndelivered(deliveryKey, state.results);
                    subscriber.send(channel, {
                        ...state,
                        results: changed,
                    });
                    return;
                }
                detectionLifecycle.resetDelivery(deliveryKey);
                // Terminal states can be reconstructed from the file-backed
                // result store after a restart. Project them through the same
                // bounded window as live xlarge progress before they cross
                // into the renderer.
                subscriber.send(channel, rendererDetectionState(state));
            },
        },
        toError: (cause, kind) => ({
            code: classifyScanCleanupError(cause, kind === 'canceled'),
            message: getErrorMessage(cause),
            ...scanCleanupScratchShortfall(cause),
        }),
        terminalProgress: {
            completed: completeScanCleanupDetectionJobState,
            canceled: (latest) => ({
                ...latest,
                status: 'canceled',
                updatedAtMs: createEpochMs(),
            }),
            failed: (latest, error) => ({
                ...latest,
                status: 'failed',
                error: error.message,
                errorCode: error.code,
                // The renderer states this refusal in the user's language, so
                // the figures behind it travel typed rather than in the
                // English message.
                ...(error.details?.scratchShortfall === undefined ? {} : {scratchShortfall: error.details.scratchShortfall}),
                updatedAtMs: createEpochMs(),
            }),
        },
    });
    const detectionActor = (sender: IScanCleanupDetectionSubscriber, owner: IScanCleanupOwnerContext) => ({
        sender,
        ownerId: owner.ownerId,
        documentRevision: owner.documentRevision,
    });
    const publicDetectionState = (snapshot: TDetectionSnapshot | null) => snapshot?.progress ?? null;
    const subscribeDetection = (sender: IScanCleanupDetectionSubscriber, jobId: string, owner: IScanCleanupOwnerContext) => {
        // The registry pumps every state change to the job owner, so subscribing
        // only has to authorize the sender and restart its result cursor: the
        // caller is handed the whole state and must be able to rebuild from it.
        if (!detectionJobs.get(jobId, detectionActor(sender, owner))) {
            return false;
        }
        detectionLifecycle.resetDelivery(detectionDeliveryKey(sender.id, jobId));
        return true;
    };

    const brokerOwnerId = (sender: IScanCleanupDetectionSubscriber, owner: IScanCleanupOwnerContext) =>
        createStableJobBrokerOwnerId('scan-cleanup', sender.id, owner.ownerId);
    const bindResultStoreOwner = (sender: IScanCleanupDetectionSubscriber, owner: IScanCleanupOwnerContext) => {
        const ownerKey = brokerOwnerId(sender, owner);
        if (resultStoreOwnerBindings.has(ownerKey)) {
            return;
        }
        let closed = false;
        const close = async () => {
            if (closed) {
                return;
            }
            closed = true;
            resultStoreOwnerBindings.delete(ownerKey);
            stop();
            await releaseScanCleanupDetectionResultStoreOwner(owner.ownerId);
        };
        const stop = onSenderLifetimeEnd(sender, () => void close(), {navigation: true});
        resultStoreOwnerBindings.set(ownerKey, {close});
        if (sender.isDestroyed()) {
            void close();
        }
    };
    const resolvePlacementAnchorCalibration = async (
        _sender: IScanCleanupDetectionSubscriber,
        request: IScanCleanupPlacementAnchorCalibrationRequest,
    ): Promise<IScanCleanupPlacementAnchorCalibration> => {
        if (!isAbsolute(request.sourcePdfPath)) {
            throw new Error('Source must be an absolute path');
        }
        attachScanCleanupPageOverrideDefaults(
            request.options.pageOverrides,
            request.options.pageOverrideDefaults,
            request.options.marginsMm,
        );
        const lease = claimScanCleanupDetectionResultStore(request.detectionResultStoreId, {
            detectionSignature: createScanCleanupDetectionSignature(request.options),
            documentRevision: request.documentRevision,
            ownerId: request.ownerId,
            sourcePdfPath: request.sourcePdfPath,
        });
        if (lease === null) {
            placementCalibrations.retire(request.detectionResultStoreId);
            throw new Error('Detection results are no longer available for this document');
        }
        try {
            return await placementCalibrations.resolve(request.detectionResultStoreId, lease.resultStore, request);
        } finally {
            await lease.release();
        }
    };
    const ownerMethods: Pick<
        IScanCleanupDetectionOwner,
        'detectAll' | 'cancelDetection' | 'getDetectionJobState' | 'subscribeDetectionJob' | 'resolvePlacementAnchorCalibration'
    > = {
        async detectAll(sender, request) {
            const jobId = createJobId('scan-cleanup-detect');
            if (!isAbsolute(request.sourcePdfPath)) {
                return {
                    started: false,
                    jobId,
                    error: '',
                    errorCode: 'invalid-request',
                };
            }
            const ownerId = brokerOwnerId(sender, request);
            retainScanCleanupDetectionResultStoreOwner(request.ownerId);
            bindResultStoreOwner(sender, request);
            const signature = JSON.stringify(request);
            const previous = detectionLifecycle.activeJob(ownerId);
            if (previous) {
                const previousState = publicDetectionState(detectionJobs.get(previous.jobId, detectionActor(sender, previous.request)));
                if (
                    previousState &&
                    (previousState.status === 'queued' || previousState.status === 'running' || previousState.status === 'canceling')
                ) {
                    if (previous.signature === signature && previousState.status !== 'canceling') {
                        subscribeDetection(sender, previous.jobId, request);
                        return {
                            started: true,
                            jobId: previous.jobId,
                        };
                    }
                    if (previous.signature !== signature) {
                        detectionJobs.cancel(
                            previous.jobId,
                            detectionActor(sender, previous.request),
                            'Superseded scan cleanup detection request',
                        );
                    }
                }
            }
            const handle = detectionJobs.start({
                jobId,
                owner: detectionActor(sender, request),
                operation: {
                    kind: 'abortable-work',
                    workingCopyPath: request.sourcePdfPath,
                },
                initialProgress: queuedScanCleanupDetectionJobState(jobId),
                ownerLifecycle: {
                    destroyed: 'cancel',
                    renderProcessGone: 'cancel',
                    mainFrameNavigation: 'cancel',
                },
                onCancel: (reason) => {
                    if (reason === RENDERER_DESTROYED_CANCELLATION_REASON || reason === RENDER_PROCESS_GONE_CANCELLATION_REASON) {
                        rawRasterRetention.invalidateSender(sender.id);
                    }
                },
                run: async (job) => {
                    let sourcePdfPath = request.sourcePdfPath;
                    try {
                        const runWithLease = dependencies.runWithDetectionLease;
                        if (!runWithLease) {
                            throw new Error('Scan cleanup detection requires injected admission capability');
                        }
                        const rasterPolicy = dependencies.resolveRasterAdmissionPolicy(request.options);
                        return await runWithLease(
                            brokerOwnerId(sender, request),
                            job.signal,
                            rasterPolicy,
                            request.options,
                            async (brokerRun) => {
                                const materializedRequest = await dependencies.materializeRequest(
                                    request,
                                    sender.id,
                                    job.signal,
                                    dependencies,
                                );
                                sourcePdfPath = materializedRequest.sourcePdfPath;
                                attachScanCleanupPageOverrideDefaults(
                                    materializedRequest.options.pageOverrides,
                                    materializedRequest.options.pageOverrideDefaults,
                                    materializedRequest.options.marginsMm,
                                );
                                const fileSystem = dependencies.fileSystem;
                                if (fileSystem === undefined) {
                                    throw new Error('Scan cleanup detection requires injected filesystem capabilities');
                                }
                                const sourceWitness = await readFileIdentity(materializedRequest.sourcePdfPath).catch(() => null);
                                const pendingReceiptsByScratchPath = new Map<string, IScanCleanupHostRasterBatchPageReceipt>();
                                let activeDocument: IRetainedDocument | null = null;
                                const usesHostRaster = dependencies.renderScanPage !== undefined;
                                const resolvePageGeometry = async (_sourcePath: string, pageNumber: number, sig?: AbortSignal) => {
                                    if (activeDocument === null) {
                                        return undefined;
                                    }
                                    try {
                                        const store = await rawRasterRetention.pageSizeStore(activeDocument, sig ?? job.signal, brokerRun);
                                        return await store.getPage(pageNumber);
                                    } catch {
                                        return undefined;
                                    }
                                };
                                const leasedNativeProcesses = rasterPolicy.nativeProcesses ?? rasterPolicy.rasterConcurrency;
                                // Pooling keeps one hidden Chromium renderer open across pages alongside
                                // Scan Cleanup analysis and any Op 47 worker, so only enable it when the
                                // broker lease allows at least 3 concurrent native processes.
                                const allowSharedHostJobPool =
                                    usesHostRaster && rasterPolicy.serializeStages !== true && leasedNativeProcesses >= 3;
                                const sharedHostJobPool = allowSharedHostJobPool
                                    ? createScanCleanupSharedHostJobPool({signal: job.signal})
                                    : undefined;
                                const hostDetectionRenderers = usesHostRaster
                                    ? createScanCleanupHostRenderers({
                                          getBrokerRun: () => brokerRun,
                                          resolvePageGeometry,
                                          legacyPositionalDpiIncludesUserUnit: true,
                                          ...(sharedHostJobPool === undefined ? {} : {openRasterJob: sharedHostJobPool.openRasterJob}),
                                      })
                                    : null;
                                const hostDetectionBatchRenderer =
                                    usesHostRaster && dependencies.renderPageBatch !== undefined
                                        ? createScanCleanupHostRasterBatchRenderer({
                                              fileSystem,
                                              resolvePageGeometry,
                                              legacyDpiIncludesUserUnit: true,
                                              defaultSourcePdfPath: materializedRequest.sourcePdfPath,
                                              defaultSourceRevision: materializedRequest.documentRevision,
                                              ...(sourceWitness === null ? {} : {defaultSourceWitness: sourceWitness}),
                                              onPageRenderedReceipt: (receipt) => {
                                                  pendingReceiptsByScratchPath.set(receipt.outputPath, receipt);
                                              },
                                              ...(allowSharedHostJobPool ? {} : {disableHostJobPool: true}),
                                              ...(sharedHostJobPool === undefined
                                                  ? {}
                                                  : {hostOptions: {openRasterJob: sharedHostJobPool.openRasterJob}}),
                                          })
                                        : dependencies.renderPageBatch;
                                const detectionDependencies: IScanCleanupDetectionDependencies = bindScanCleanupTerminationProof(
                                    {
                                        evidenceDirectory: runtimeConfig.test.scanCleanupEvidenceDirectory,
                                        fileSystem,
                                        ...(dependencies.getAvailableScratchBytes === undefined
                                            ? {}
                                            : {getAvailableScratchBytes: dependencies.getAvailableScratchBytes}),
                                        getTempDir: dependencies.getTempDir,
                                        getPdftoppmBinary: dependencies.getPdftoppmBinary,
                                        ...(!usesHostRaster && dependencies.getQpdfBinary !== undefined
                                            ? {getQpdfBinary: dependencies.getQpdfBinary}
                                            : {}),
                                        ...(dependencies.runQpdf === undefined ? {} : {runQpdf: dependencies.runQpdf}),
                                        resolveBinary: dependencies.resolveBinary,
                                        renderPage: hostDetectionRenderers?.renderPage ?? dependencies.renderPage,
                                        renderPagePpm: hostDetectionRenderers?.renderPagePpm ?? dependencies.renderPagePpm,
                                        ...(hostDetectionBatchRenderer === undefined ? {} : {renderPageBatch: hostDetectionBatchRenderer}),
                                        ...(dependencies.isPreviewPending === undefined
                                            ? {}
                                            : {isPreviewPending: dependencies.isPreviewPending}),
                                        runSidecar: dependencies.runSidecar,
                                    },
                                    brokerRun,
                                );
                                const pageOpsBinaryPath = resolveNativePageOpsPath();
                                const detectDecryptScope = createPdfJobDecryptScope({
                                    sourcePath: materializedRequest.sourcePdfPath,
                                    scratchRoot: dependencies.getTempDir(),
                                    ownerId: `scan-cleanup-detect:${jobId}`,
                                    ...(brokerRun === undefined ? {} : {brokerRun}),
                                    ...(pageOpsBinaryPath === null ? {} : {pageOpsBinaryPath}),
                                    log: logScanCleanupMessage,
                                });
                                // Preview and detection share the retained document's
                                // bounded stores. Keep this view narrow so detection
                                // reuses their ownership without taking a
                                // document-sized snapshot.
                                const detectionRetention: IScanCleanupDetectionRetention<IRetainedDocument> = {
                                    openDocument: async (openReq) => {
                                        const opened = await rawRasterRetention.openDocument(openReq, ownerId);
                                        activeDocument = opened;
                                        return opened;
                                    },
                                    pageCount: (doc, sig) => rawRasterRetention.pageCount(doc, sig, brokerRun),
                                    pageSizeStore: (doc, sig) => rawRasterRetention.pageSizeStore(doc, sig, brokerRun),
                                    rasterPages: (doc, sig) => rawRasterRetention.rasterPageSource(doc, sig, brokerRun, detectDecryptScope),
                                    retainedPaths: rawRasterRetention.retainedPaths,
                                    claimRaster: (document, pageNumber, dpi) =>
                                        rawRasterRetention.claimRaster(document, pageNumber, dpi, ownerId),
                                    rasterScratchPath: rawRasterRetention.rasterScratchPath,
                                    stagedRasterPath: rawRasterRetention.stagedRasterPath,
                                    retain: (rendered, claimId = ownerId) => {
                                        const pendingReceipt = pendingReceiptsByScratchPath.get(rendered.scratchPath);
                                        pendingReceiptsByScratchPath.delete(rendered.scratchPath);
                                        if (
                                            pendingReceipt !== undefined &&
                                            pendingReceipt.sourcePdfPath === rendered.document.sourcePdfPath &&
                                            pendingReceipt.sourceRevision === rendered.document.documentRevision &&
                                            pendingReceipt.sourceWitness !== undefined &&
                                            pendingReceipt.pageNumber === rendered.pageNumber &&
                                            pendingReceipt.width === rendered.width &&
                                            pendingReceipt.height === rendered.height &&
                                            rendered.document.rasterRecipeDigest !== undefined &&
                                            rendered.document.rasterRecipeDigest.length > 0
                                        ) {
                                            return retainScanCleanupRasterWithReceipt(
                                                rawRasterRetention,
                                                rendered,
                                                {
                                                    sourcePdfPath: pendingReceipt.sourcePdfPath,
                                                    sourceRevision: pendingReceipt.sourceRevision,
                                                    sourceWitness: pendingReceipt.sourceWitness,
                                                    rasterRecipeDigest: rendered.document.rasterRecipeDigest,
                                                    backend: pendingReceipt.backend,
                                                    pageNumber: pendingReceipt.pageNumber,
                                                    grid: pendingReceipt.grid,
                                                    box: pendingReceipt.box,
                                                    ...(pendingReceipt.roi === undefined ? {} : {roi: pendingReceipt.roi}),
                                                    rotation: pendingReceipt.rotation,
                                                    userUnit: pendingReceipt.userUnit,
                                                    physicalDpi: pendingReceipt.physicalDpi,
                                                    width: pendingReceipt.width,
                                                    height: pendingReceipt.height,
                                                    annotations: pendingReceipt.annotations,
                                                    maxPixels: pendingReceipt.limits.maxPixels,
                                                    maxDimensionPx: pendingReceipt.limits.maxDimensionPx,
                                                },
                                                claimId,
                                            );
                                        }
                                        return rawRasterRetention.retain(rendered, claimId);
                                    },
                                    releaseRaster: (document, pageNumber, dpi) =>
                                        rawRasterRetention.evictRaster(document, pageNumber, dpi, ownerId),
                                    release: (document) => rawRasterRetention.release(document, ownerId),
                                };
                                let detection: Awaited<ReturnType<typeof runScanCleanupDetection>> | undefined;
                                let detectionError: unknown;
                                let hasDetectionError = false;
                                let disposeError: unknown;
                                let hasDisposeError = false;
                                try {
                                    detection = await runWithOwnedDecryptScope(
                                        detectDecryptScope,
                                        () =>
                                            runScanCleanupDetection(
                                                materializedRequest,
                                                job.signal,
                                                detectionRetention,
                                                {
                                                    ...detectionDependencies,
                                                    ...(sharedHostJobPool === undefined
                                                        ? {}
                                                        : {
                                                              finalizeRasterSession: () =>
                                                                  sharedHostJobPool.dispose('Scan cleanup detection finished'),
                                                          }),
                                                    onResultStoreReady: (store) => detectionLifecycle.ownResultStore(jobId, store),
                                                },
                                                {
                                                    rasterConcurrency: rasterPolicy.rasterConcurrency,
                                                    ...(rasterPolicy.sidecarThreads === undefined
                                                        ? {}
                                                        : {sidecarThreads: rasterPolicy.sidecarThreads}),
                                                    ...(rasterPolicy.cpuTokens === undefined ? {} : {cpuTokens: rasterPolicy.cpuTokens}),
                                                    ...(rasterPolicy.serializeStages === undefined
                                                        ? {}
                                                        : {serializeStages: rasterPolicy.serializeStages}),
                                                    ...(rasterPolicy.rasterMaxPixels === undefined
                                                        ? {}
                                                        : {rasterMaxPixels: rasterPolicy.rasterMaxPixels}),
                                                    ...(rasterPolicy.totalRamBytes === undefined
                                                        ? {}
                                                        : {totalRamBytes: rasterPolicy.totalRamBytes}),
                                                },
                                                (nextResults, progress, documentCanvasSignature) => {
                                                    job.publish(
                                                        runningScanCleanupDetectionJobState(
                                                            jobId,
                                                            nextResults,
                                                            progress,
                                                            documentCanvasSignature,
                                                        ),
                                                    );
                                                },
                                                logScanCleanupMessage,
                                            ),
                                        'Scan cleanup detection decrypt derived view disposal reported unproven termination',
                                    );
                                } catch (error) {
                                    detectionError = error;
                                    hasDetectionError = true;
                                } finally {
                                    pendingReceiptsByScratchPath.clear();
                                    if (sharedHostJobPool !== undefined) {
                                        try {
                                            await sharedHostJobPool.dispose('Scan cleanup detection finished');
                                        } catch (error) {
                                            disposeError = error;
                                            hasDisposeError = true;
                                        }
                                    }
                                }
                                if (hasDetectionError) {
                                    if (
                                        hasDisposeError &&
                                        getUnprovenNativeTerminationDetail(disposeError) !== undefined &&
                                        getUnprovenNativeTerminationDetail(detectionError) === undefined
                                    ) {
                                        throw disposeError;
                                    }
                                    throw detectionError;
                                }
                                if (hasDisposeError) {
                                    throw disposeError;
                                }
                                if (detection === undefined) {
                                    throw new Error('Scan cleanup detection completed without a result');
                                }
                                if (detection.resultStore.pageCount > SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
                                    if (job.signal.aborted || detectionLifecycle.activeJob(ownerId)?.jobId !== jobId) {
                                        await detection.resultStore.close().catch(() => undefined);
                                        return detection;
                                    }
                                    const resultStoreId = registerScanCleanupDetectionResultStore({
                                        detectionSignature: createScanCleanupDetectionSignature(request.options),
                                        documentRevision: request.documentRevision,
                                        ownerId: request.ownerId,
                                        ownerKey: ownerId,
                                        resultStore: detection.resultStore,
                                        sourcePdfPath: request.sourcePdfPath,
                                    });
                                    detectionLifecycle.takeResultStore(jobId);
                                    retireOnWorkingCopyClose(ownerId, request.sourcePdfPath);
                                    return {
                                        ...detection,
                                        resultStoreId,
                                    };
                                }
                                return detection;
                            },
                        );
                    } catch (error) {
                        const detail = getUnprovenNativeTerminationDetail(error);
                        if (detail !== undefined) {
                            quarantineWorkingCopy(sourcePdfPath, detail);
                        }
                        throw error;
                    }
                },
            });
            subscribeDetection(sender, jobId, request);
            // States reach the owner through the pump; the registry's close
            // cause follows them on the same channel.
            detectionJobs.subscribe(
                jobId,
                detectionActor(sender, request),
                () => undefined,
                (closure) => {
                    if (closure && !sender.isDestroyed()) {
                        sender.send(SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onDetectionJobState, {jobId, status: closure});
                    }
                },
            );
            const activeEntry = {
                jobId,
                request,
                signature,
            };
            detectionLifecycle.setActiveJob(ownerId, activeEntry);
            await retireOwnerResultStore(ownerId);
            void handle.settled
                .finally(async () => {
                    // A destroyed sender makes the progress pump drop the
                    // terminal frame before the delivery callback can clear its
                    // per-job result cursor. Release it at job settlement as the
                    // lifecycle owner, while keeping terminal delivery idempotent.
                    detectionLifecycle.resetDelivery(detectionDeliveryKey(sender.id, jobId));
                    await detectionLifecycle.releaseJob(jobId);
                    detectionLifecycle.clearActiveJob(ownerId, jobId);
                })
                .catch(() => undefined);
            return {
                started: true,
                jobId,
            };
        },
        cancelDetection(sender, jobId, owner) {
            const actor = detectionActor(sender, owner);
            const state = publicDetectionState(detectionJobs.get(jobId, actor));
            if (!state) {
                return false;
            }
            if (['completed', 'failed', 'canceled'].includes(state.status)) {
                return false;
            }
            const canceled = detectionJobs.cancel(jobId, actor, 'Scan cleanup detection canceled');
            if (canceled) {
                const ownerId = brokerOwnerId(sender, owner);
                if (detectionLifecycle.activeJob(ownerId)?.jobId === jobId) {
                    // The registry exposes canceling on its envelope while the
                    // detection progress payload still carries its last
                    // queued/running status. Remove the join candidate at the
                    // same boundary that acknowledges cancellation, so a new
                    // identical request cannot inherit the retiring job.
                    detectionLifecycle.clearActiveJob(ownerId, jobId);
                }
            }
            return canceled;
        },
        getDetectionJobState(sender, jobId, owner) {
            return rendererDetectionState(publicDetectionState(detectionJobs.get(jobId, detectionActor(sender, owner))));
        },
        subscribeDetectionJob(sender, jobId, owner) {
            return subscribeDetection(sender, jobId, owner)
                ? rendererDetectionState(publicDetectionState(detectionJobs.get(jobId, detectionActor(sender, owner))))
                : null;
        },
        resolvePlacementAnchorCalibration,
    };
    const disposeResultStoreOwnerBindings = async () => {
        await Promise.all([...resultStoreOwnerBindings.values()].map((binding) => binding.close()));
        resultStoreOwnerBindings.clear();
        for (const closeRetirement of workingCopyCloseRetirements.values()) {
            closeRetirement.complete();
        }
        workingCopyCloseRetirements.clear();
    };
    return {
        ...detectionLifecycle,
        async resolvePreviewPagePlan(sender, request) {
            const ownerKey = brokerOwnerId(sender, request);
            const detectionSignature = createScanCleanupDetectionSignature(request.options);
            const active = detectionLifecycle.activeJob(ownerKey);
            const store =
                active !== undefined &&
                active.request.sourcePdfPath === request.sourcePdfPath &&
                active.request.documentRevision === request.documentRevision &&
                createScanCleanupDetectionSignature(active.request.options) === detectionSignature
                    ? detectionLifecycle.getResultStore(active.jobId)
                    : undefined;
            const lease =
                store === undefined
                    ? claimCurrentScanCleanupDetectionResultStore(ownerKey, {
                          detectionSignature,
                          documentRevision: request.documentRevision,
                          ownerId: request.ownerId,
                          sourcePdfPath: request.sourcePdfPath,
                      })
                    : null;
            try {
                const result = await (store ?? lease?.resultStore)?.getPage(request.pageNumber);
                // The plan travels with the page view it was measured on.
                return result?.pagePlanEvidence === undefined
                    ? request
                    : {
                          ...request,
                          pagePlanEvidence: result.pagePlanEvidence,
                          ...(result.sourcePageMetadata?.renderBox === 'mediabox' ? {sourcePageMetadata: result.sourcePageMetadata} : {}),
                      };
            } finally {
                await lease?.release();
            }
        },
        ...ownerMethods,
        async dispose() {
            await detectionJobs.dispose();
            await disposeResultStoreOwnerBindings();
            await detectionLifecycle.dispose();
            placementCalibrations.dispose();
        },
    };
}
