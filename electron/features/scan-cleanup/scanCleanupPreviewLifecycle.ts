import type {
    IScanCleanupDetectionRequest,
    IScanCleanupOptions,
    IScanCleanupOwnerContext,
    IScanCleanupPreviewCancelRequest,
    IScanCleanupPreviewRequest,
    TScanCleanupDetectionJobState,
    TScanCleanupDetectionStartResult,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {SCAN_CLEANUP_MAX_BILEVEL_PIXELS, SCAN_CLEANUP_MAX_DIMENSION_PX} from '@contracts/scan-cleanup/inputLimits';
import {copyFile, mkdir, mkdtemp, readFile, open, readdir, rename, rm, stat, writeFile} from 'fs/promises';
import {isErrnoException} from '@contracts/runtimeGuards';
import {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import {createPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {estimatePdfRasterPageResources, resolvePdfRasterOpenLimits, type IPdfRasterPageComplexity} from '@electron/pdf/pdfRasterHost';
import {atomicReplace} from '@electron/utils/atomicReplace';
import {runDesktopPageOpsWasm, type TRunDesktopPageOps} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runScanCleanupQpdf} from '@electron/features/scan-cleanup/runScanCleanupQpdf';
import {runScanCleanupEngineManifest} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {createScanCleanupHostRasterBatchRenderer} from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import {
    createScanCleanupHostRenderers,
    resolveScanCleanupHostRasterProducerIdentity,
} from '@electron/features/scan-cleanup/scanCleanupHostRaster';
import {computeScanCleanupRasterRecipeDigest} from '@evb/scan-cleanup/core/conversionCheckpoint';
import {SCAN_CLEANUP_HOST_RASTER_SENTINEL} from '@evb/scan-cleanup/core/types';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {ensureWorkingCopyMaterialized, getWorkingCopyBackingEntry, isWorkingCopyDocumentPath} from '@electron/file-access/documentStore';
import {resolveDesktopQpdfPath} from '@electron/native-tools/qpdfWasmWorkerClient';
import {createPdfJobDecryptScope, detectSourceDpiDetails, verifyPdfPageOpsRasterCapabilities} from '@electron/pdf/sourceDpiDetection';
import {extractPdfMrcLayers} from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {chainJobBrokerRunContext, mainJobBroker, type IJobResourceVector} from '@electron/resources/jobBroker';
import {getHostResourceProfileSnapshot} from '@electron/resources/hostResourceProfile';
import {partitionScanCleanupCpuBudget, readAvailableScratchBytes} from '@evb/scan-cleanup/core/resolveRasterHandoff';
import type {
    IScanCleanupDetectionSubscriber,
    IScanCleanupDetectionOwnerDependencies,
    IScanCleanupPreviewDependencies,
} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {scanCleanupDetectionOwner, type IScanCleanupDetectionOwner} from '@electron/features/scan-cleanup/scanCleanupDetectionLifecycle';
import {
    scanCleanupPreviewRenderingOwner,
    type IScanCleanupPreviewRenderingOwner,
} from '@electron/features/scan-cleanup/scanCleanupPreviewRenderingOwner';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import {
    RENDERER_DESTROYED_CANCELLATION_REASON,
    RENDER_PROCESS_GONE_CANCELLATION_REASON,
} from '@electron/operation-lifecycle/createMainJobRegistry';
import {
    createScanCleanupPreviewBrokerRequest,
    type IScanCleanupRasterAdmissionPolicy,
    resolveScanCleanupPreviewRasterAdmissionPolicy,
    resolveScanCleanupPreviewRasterMaxPixels,
    resolveScanCleanupPreviewRasterSlotResidentBytes,
    resolveScanCleanupPreviewPath,
} from '@electron/features/scan-cleanup/scanCleanupPreviewPolicy';
import {logScanCleanupMessage} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionIo';

const fileSystem = {
    copyFile,
    mkdir,
    mkdtemp,
    open,
    readFile,
    readdir: async (path: string, options: {withFileTypes: true}) => readdir(path, options),
    rename,
    rm,
    stat,
    writeFile,
};

const HOST_RASTER_MAX_DECODED_IMAGE_SURCHARGE_BYTES = 128 * 1024 * 1024;
const defaultPreviewHostRenderers = createScanCleanupHostRenderers();

/**
 * Estimates resident memory for one Scan Cleanup host raster page using the
 * shared `estimatePdfRasterPageResources` model from `pdfRasterHost.ts` (and
 * I1 complexity when available). Without a pre-inspected complexity snapshot,
 * reserves room for a transparent/soft-masked scan with two full-resolution
 * images (e.g., 600-DPI letter + full-size 8-bit soft mask) so enclosing leases
 * do not reject valid pages before painting when the host has capacity.
 */
export function estimateScanCleanupPreviewHostPageResidentBytes(input: {
    rasterMaxPixels: number;
    complexity?: IPdfRasterPageComplexity | undefined;
}): number {
    const normalizedMaxPixels = Math.max(1, Math.min(Math.trunc(input.rasterMaxPixels), SCAN_CLEANUP_MAX_BILEVEL_PIXELS));
    const limits = resolvePdfRasterOpenLimits({
        maxPixels: normalizedMaxPixels,
        maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
    });
    const effectiveComplexity: IPdfRasterPageComplexity = input.complexity ?? {
        pagePixels: normalizedMaxPixels,
        hasTransparencyGroup: true,
        inventoryComplete: false,
        largestImagesDecodedBytes: [HOST_RASTER_MAX_DECODED_IMAGE_SURCHARGE_BYTES, HOST_RASTER_MAX_DECODED_IMAGE_SURCHARGE_BYTES],
    };
    return estimatePdfRasterPageResources(limits, effectiveComplexity).estimatedResidentBytes;
}

export function resolveScanCleanupPreviewHostLeaseResidentBytes(input: {
    capacityBytes: number;
    options?: IScanCleanupOptions | undefined;
    rasterMaxPixels?: number | undefined;
    complexity?: IPdfRasterPageComplexity | undefined;
}): number {
    const effectiveRasterMaxPixels =
        input.rasterMaxPixels ??
        resolveScanCleanupPreviewRasterAdmissionPolicy(
            {...mainJobBroker.getSnapshot().capacity, estimatedResidentBytes: input.capacityBytes},
            input.options,
        ).rasterMaxPixels ??
        resolveScanCleanupPreviewRasterMaxPixels(input.options);
    const hostPageBytes = estimateScanCleanupPreviewHostPageResidentBytes({
        rasterMaxPixels: effectiveRasterMaxPixels,
        complexity: input.complexity,
    });
    const slotBytes = Math.max(resolveScanCleanupPreviewRasterSlotResidentBytes(input.options, effectiveRasterMaxPixels), hostPageBytes);
    return Math.min(input.capacityBytes, slotBytes);
}

export function resolveScanCleanupHostRasterAdmissionPolicy(
    capacity: IJobResourceVector,
    options?: IScanCleanupOptions,
    logicalCpus?: number,
    totalRamBytes?: number,
    complexity?: IPdfRasterPageComplexity,
): IScanCleanupRasterAdmissionPolicy {
    const base = resolveScanCleanupPreviewRasterAdmissionPolicy(capacity, options, logicalCpus, {
        overlapSidecarProcess: true,
    });
    const effectiveRasterMaxPixels = base.rasterMaxPixels ?? resolveScanCleanupPreviewRasterMaxPixels(options);
    const hostSlotBytes = Math.max(
        resolveScanCleanupPreviewRasterSlotResidentBytes(options, effectiveRasterMaxPixels),
        estimateScanCleanupPreviewHostPageResidentBytes({
            rasterMaxPixels: effectiveRasterMaxPixels,
            complexity,
        }),
    );
    const boundedSlotBytes = Math.min(capacity.estimatedResidentBytes, hostSlotBytes);
    const brokerResidentBytesBudget = Math.max(boundedSlotBytes, capacity.estimatedResidentBytes - boundedSlotBytes);
    const memoryProducerCap = Math.max(1, Math.floor(brokerResidentBytesBudget / Math.max(1, boundedSlotBytes)));
    const boundedConcurrency = Math.max(1, Math.min(base.rasterConcurrency, memoryProducerCap));
    if (boundedConcurrency === base.rasterConcurrency) {
        const effectiveProcesses = Math.min(capacity.nativeProcesses, base.nativeProcesses ?? base.rasterConcurrency);
        return {
            ...base,
            nativeProcesses: effectiveProcesses,
            serializeStages: base.serializeStages === true || effectiveProcesses < 2,
            ...(totalRamBytes === undefined ? {} : {totalRamBytes}),
        };
    }
    const cpuBudget = Math.max(1, base.cpuTokens ?? base.rasterConcurrency);
    const partition = partitionScanCleanupCpuBudget(cpuBudget, boundedConcurrency);
    const desiredProcesses = base.serializeStages === true ? partition.producerConcurrency : partition.producerConcurrency + 1;
    const effectiveProcesses = Math.min(capacity.nativeProcesses, base.nativeProcesses ?? desiredProcesses, desiredProcesses);
    return {
        ...base,
        rasterConcurrency: partition.producerConcurrency,
        sidecarThreads: partition.sidecarMaxThreads,
        cpuTokens: Math.min(capacity.cpuTokens, partition.totalCpuTokens),
        nativeProcesses: effectiveProcesses,
        serializeStages: base.serializeStages === true || effectiveProcesses < 2,
        ...(totalRamBytes === undefined ? {} : {totalRamBytes}),
    };
}

export const defaultDependencies: IScanCleanupPreviewDependencies = {
    fileSystem,
    readFile,
    open,
    stat,
    getAvailableScratchBytes: readAvailableScratchBytes,
    resolveRasterAdmissionPolicy: (options) => {
        const profile = getHostResourceProfileSnapshot();
        return resolveScanCleanupHostRasterAdmissionPolicy(
            mainJobBroker.getSnapshot().capacity,
            options,
            profile.logicalCpus,
            profile.totalRamBytes,
        );
    },
    getPageCount: getPdfPageCount,
    getPageSizeStore: createPdfPageSizeStore,
    publishRaster: atomicReplace,
    renderPage: defaultPreviewHostRenderers.renderPage,
    renderPagePpm: defaultPreviewHostRenderers.renderPagePpm,
    renderScanPage: defaultPreviewHostRenderers.renderScanPage,
    probeScanPageGeometry: defaultPreviewHostRenderers.probePageGeometry,
    getRasterRecipeDigest: async () => computeScanCleanupRasterRecipeDigest(await resolveScanCleanupHostRasterProducerIdentity()),
    renderPageBatch: createScanCleanupHostRasterBatchRenderer({
        fileSystem,
        legacyDpiIncludesUserUnit: true,
    }),
    runSidecar: runScanCleanupEngineManifest,
    resolveBinary: resolveScanCleanupPreviewPath,
    resolvePageOpsBinary: resolveNativePageOpsPath,
    getTempDir: getAppTempDir,
    getPdftoppmBinary: () => SCAN_CLEANUP_HOST_RASTER_SENTINEL,
    getQpdfBinary: resolveDesktopQpdfPath,
    runQpdf: runScanCleanupQpdf,
    detectSourceDpi: async (sourcePdfPath, pageNumber, signal, brokerRun, decryptScope) => {
        const result = await detectSourceDpiDetails(
            sourcePdfPath,
            logScanCleanupMessage,
            signal,
            [pageNumber],
            undefined,
            undefined,
            brokerRun,
            decryptScope !== undefined && sourcePdfPath === decryptScope.sourcePath ? {decryptScope} : undefined,
        );
        return (await result.getPageRaster(pageNumber))?.dpi ?? null;
    },
    detectRasterPages: async (sourcePdfPath, signal, pageNumbers, brokerRun, decryptScope) => {
        return detectSourceDpiDetails(
            sourcePdfPath,
            logScanCleanupMessage,
            signal,
            pageNumbers,
            undefined,
            undefined,
            brokerRun,
            decryptScope !== undefined && sourcePdfPath === decryptScope.sourcePath ? {decryptScope} : undefined,
        );
    },
    isRasterDetectionAvailable: () => verifyPdfPageOpsRasterCapabilities(resolveNativePageOpsPath()),
    extractMrcLayers: async (
        sourcePdfPath,
        pageNumber,
        selectionMaskOutputPath,
        backgroundOutputPath,
        signal,
        log,
        brokerRun,
        sharedDecryptScope,
    ) => {
        const pageOpsBinary = resolveNativePageOpsPath();
        const ownsScope = sharedDecryptScope === undefined || sharedDecryptScope.sourcePath !== sourcePdfPath;
        const decryptScope = ownsScope
            ? createPdfJobDecryptScope({
                  sourcePath: sourcePdfPath,
                  scratchRoot: getAppTempDir(),
                  ownerId: `scan-cleanup-preview-mrc:${String(pageNumber)}`,
                  ...(brokerRun === undefined ? {} : {brokerRun}),
                  ...(pageOpsBinary === null ? {} : {pageOpsBinaryPath: pageOpsBinary}),
                  log,
              })
            : sharedDecryptScope;
        try {
            const outcome = await decryptScope.run(
                (effectivePdfPath, trackProof) => {
                    const runPageOps: TRunDesktopPageOps = (wasmPath, request, options) => {
                        const {onTerminationProof: innerProof, ...restOptions} = options ?? {};
                        const combinedProof = (proof: Promise<boolean>) => {
                            trackProof(proof);
                            innerProof?.(proof);
                        };
                        return runDesktopPageOpsWasm(wasmPath, request, {
                            ...restOptions,
                            ...(brokerRun === undefined
                                ? {onTerminationProof: combinedProof}
                                : {brokerRun: chainJobBrokerRunContext(brokerRun, combinedProof)}),
                        });
                    };
                    return extractPdfMrcLayers({
                        pdfPath: effectivePdfPath,
                        pageNumber,
                        selectionMaskOutputPath,
                        backgroundOutputPath,
                        foregroundOutputPath: `${backgroundOutputPath}.foreground.jp2`,
                        pdfPageOpsBinary: pageOpsBinary,
                        runPageOps,
                        log,
                        signal,
                    });
                },
                {
                    signal,
                    ...(brokerRun === undefined ? {} : {brokerRun}),
                },
            );
            return outcome.ok ? outcome.value : null;
        } finally {
            if (ownsScope) {
                await decryptScope.dispose();
            }
        }
    },
    runWithDetectionLease: (ownerId, signal, rasterPolicy: IScanCleanupRasterAdmissionPolicy, options, work) => {
        const capacityBytes = mainJobBroker.getSnapshot().capacity.estimatedResidentBytes;
        const slotBytes = resolveScanCleanupPreviewHostLeaseResidentBytes({
            capacityBytes,
            options,
            rasterMaxPixels: rasterPolicy.rasterMaxPixels,
        });
        const estimatedResidentBytes = Math.min(capacityBytes, Math.max(1, rasterPolicy.rasterConcurrency) * slotBytes);
        return mainJobBroker.run(
            {
                ownerId,
                kind: 'scan-cleanup-detect-all',
                priority: 'user',
                resources: {
                    cpuTokens: rasterPolicy.cpuTokens ?? rasterPolicy.rasterConcurrency,
                    estimatedResidentBytes,
                    nativeProcesses: rasterPolicy.nativeProcesses ?? rasterPolicy.rasterConcurrency,
                    ioWeight: Math.min(2, rasterPolicy.ioWeight ?? 2),
                },
                perOwnerLimit: 1,
                signal,
            },
            (brokerRun) => work(brokerRun),
        );
    },
    runWithPreviewLease: (ownerId, visibility, signal, options, rasterMaxPixels, work) => {
        const capacity = mainJobBroker.getSnapshot().capacity;
        const effectiveRasterMaxPixels =
            rasterMaxPixels ?? resolveScanCleanupPreviewRasterAdmissionPolicy(capacity, options).rasterMaxPixels;
        const estimatedResidentBytes = resolveScanCleanupPreviewHostLeaseResidentBytes({
            capacityBytes: capacity.estimatedResidentBytes,
            options,
            rasterMaxPixels: effectiveRasterMaxPixels,
        });
        return mainJobBroker.run(
            createScanCleanupPreviewBrokerRequest({
                ownerId,
                visibility,
                estimatedResidentBytes,
                signal,
            }),
            (brokerRun) => work(brokerRun),
        );
    },
    getSourceStatIdentity: async (sourcePdfPath) => {
        // A source gone from its path is the reader's file, not a missing
        // tool: name it before the broad ENOENT fallback can.
        const sourceStat = await stat(sourcePdfPath, {bigint: true}).catch((cause: unknown) => {
            if (!isErrnoException(cause) || cause.code !== 'ENOENT') {
                throw cause;
            }
            throw Object.assign(new Error('Scan cleanup source PDF is missing', {cause}), {code: 'source-missing'});
        });
        return `${sourceStat.size}:${sourceStat.mtimeNs}`;
    },
    materializeWorkingCopy: (logicalRef, options) => {
        if (!getWorkingCopyBackingEntry(logicalRef, options.ownerWebContentsId) && isWorkingCopyDocumentPath(logicalRef)) {
            return Promise.reject(new DOMException('Scan cleanup source is no longer available', 'AbortError'));
        }
        return ensureWorkingCopyMaterialized(logicalRef, options);
    },
    materializeRequest: materializeScanCleanupPreviewRequest,
};

export async function materializeScanCleanupPreviewRequest<T extends IScanCleanupPreviewRequest | IScanCleanupDetectionRequest>(
    request: T,
    senderId: number,
    signal: AbortSignal,
    dependencies: Pick<IScanCleanupPreviewDependencies, 'materializeWorkingCopy'>,
): Promise<T> {
    signal.throwIfAborted();
    const materialized = await dependencies.materializeWorkingCopy(request.sourcePdfPath, {
        ownerWebContentsId: senderId,
        reason: 'scan-cleanup',
        signal,
    });
    return {
        ...request,
        sourcePdfPath: materialized.physicalWorkingCopyPath,
    };
}

export interface IScanCleanupPreviewService extends IScanCleanupPreviewRenderingOwner, IScanCleanupDetectionOwner {
    preview: (sender: IScanCleanupDetectionSubscriber, request: IScanCleanupPreviewRequest) => Promise<TScanCleanupPreviewWireResult>;
    cancel: (sender: IScanCleanupDetectionSubscriber, request: IScanCleanupPreviewCancelRequest) => boolean;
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
}

export function scanCleanupPreviewLifecycle(dependencies: IScanCleanupPreviewDependencies): IScanCleanupPreviewService {
    interface IWatchedSender {
        sender: IScanCleanupDetectionSubscriber;
        handleGone: () => void;
        stop: () => void;
    }
    const watchedSenders = new Map<number, IWatchedSender>();
    const pendingPreviews = new Map<number, Set<Promise<unknown>>>();
    const detectionDependencies: IScanCleanupDetectionOwnerDependencies = {
        ...dependencies,
        isPreviewPending: dependencies.isPreviewPending ?? (() => pendingPreviews.size > 0),
    };
    const rawRasterRetention = scanCleanupRasterRetention(dependencies);
    const detection = scanCleanupDetectionOwner(detectionDependencies, rawRasterRetention);
    const rendering = scanCleanupPreviewRenderingOwner(dependencies, rawRasterRetention, detection.resolvePreviewPagePlan);
    let disposed = false;
    const isRendererGoneError = (error: unknown) =>
        error instanceof Error &&
        (error.message === RENDERER_DESTROYED_CANCELLATION_REASON || error.message === RENDER_PROCESS_GONE_CANCELLATION_REASON);
    const watchSender = (sender: IScanCleanupDetectionSubscriber) => {
        if (disposed) {
            return;
        }
        const previous = watchedSenders.get(sender.id);
        if (previous?.sender === sender) {
            return;
        }
        previous?.stop();
        const handleGone = () => {
            const watched = watchedSenders.get(sender.id);
            if (watched?.handleGone !== handleGone) {
                return;
            }
            watchedSenders.delete(sender.id);
            watched.stop();
            rendering.invalidateSender?.(sender.id);
            rawRasterRetention.invalidateSender(sender.id);
        };
        watchedSenders.set(sender.id, {
            sender,
            handleGone,
            stop: onSenderLifetimeEnd(sender, handleGone),
        });
        if (sender.isDestroyed()) {
            handleGone();
        }
    };
    const watchSenderAfterPreviewsSettle = (sender: IScanCleanupDetectionSubscriber, preview: Promise<unknown>) => {
        const previews = pendingPreviews.get(sender.id) ?? new Set<Promise<unknown>>();
        previews.add(preview);
        pendingPreviews.set(sender.id, previews);
        const settle = (watch: boolean) => {
            const current = pendingPreviews.get(sender.id);
            if (current === undefined) {
                return;
            }
            current.delete(preview);
            if (current.size > 0) {
                return;
            }
            pendingPreviews.delete(sender.id);
            if (watch) {
                watchSender(sender);
            }
        };
        void preview
            .then(
                () => settle(true),
                (error) => settle(!isRendererGoneError(error)),
            )
            .catch(() => undefined);
    };

    return {
        ...rendering,
        ...detection,
        preview(sender, request) {
            const preview = rendering.preview(sender, request);
            watchSenderAfterPreviewsSettle(sender, preview);
            return preview;
        },
        detectAll(sender, request) {
            watchSender(sender);
            return detection.detectAll(sender, request);
        },
        async dispose() {
            disposed = true;
            pendingPreviews.clear();
            for (const {stop} of watchedSenders.values()) {
                stop();
            }
            watchedSenders.clear();
            await rendering.dispose();
            await detection.dispose();
            await rawRasterRetention.dispose();
        },
    };
}
