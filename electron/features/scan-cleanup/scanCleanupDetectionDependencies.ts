import {copyFile, mkdir, mkdtemp, open, readdir, readFile, rename, rm, stat, writeFile} from 'fs/promises';
import {isErrnoException} from '@contracts/runtimeGuards';
import type {IScanCleanupDetectionRequest} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {createScanCleanupHostRasterBatchRenderer} from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import {runScanCleanupEngineManifest} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {runScanCleanupQpdf} from '@electron/features/scan-cleanup/runScanCleanupQpdf';
import {scanCleanupDetectionOwner, type IScanCleanupDetectionOwner} from '@electron/features/scan-cleanup/scanCleanupDetectionLifecycle';
import {
    createScanCleanupHostRenderers,
    resolveScanCleanupHostRasterProducerIdentity,
} from '@electron/features/scan-cleanup/scanCleanupHostRaster';
import {resolveScanCleanupEnginePath} from '@electron/features/scan-cleanup/scanCleanupNativeJobPolicy';
import {
    resolveScanCleanupHostLeaseResidentBytes,
    resolveScanCleanupHostRasterAdmissionPolicy,
    type IScanCleanupRasterAdmissionPolicy,
} from '@electron/features/scan-cleanup/scanCleanupRasterAdmission';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import type {
    IScanCleanupDetectionOwnerDependencies,
    IScanCleanupDetectionSubscriber,
    IScanCleanupNativeDependencies,
    IScanCleanupRasterRetention,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import {logScanCleanupMessage} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionIo';
import {ensureWorkingCopyMaterialized, getWorkingCopyBackingEntry, isWorkingCopyDocumentPath} from '@electron/file-access/documentStore';
import {runDesktopPageOpsWasm, type TRunDesktopPageOps} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {resolveDesktopQpdfPath} from '@electron/native-tools/qpdfWasmWorkerClient';
import {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import {createPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {createPdfJobDecryptScope, detectSourceDpiDetails, verifyPdfPageOpsRasterCapabilities} from '@electron/pdf/sourceDpiDetection';
import {getHostResourceProfileSnapshot} from '@electron/resources/hostResourceProfile';
import {chainJobBrokerRunContext, mainJobBroker, resolveBatchLeaseCeiling} from '@electron/resources/jobBroker';
import {hasActiveRendererHeavyWork} from '@electron/resources/rendererHeavyWork';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {atomicReplace} from '@electron/utils/atomicReplace';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {extractPdfMrcLayers} from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import {computeScanCleanupRasterRecipeDigest} from '@evb/scan-cleanup/core/conversionCheckpoint';
import {readAvailableScratchBytes} from '@evb/scan-cleanup/core/resolveRasterHandoff';
import {SCAN_CLEANUP_HOST_RASTER_SENTINEL} from '@evb/scan-cleanup/core/types';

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

const defaultHostRenderers = createScanCleanupHostRenderers();

export async function materializeScanCleanupDetectionRequest<T extends Pick<IScanCleanupDetectionRequest, 'sourcePdfPath'>>(
    request: T,
    senderId: number,
    signal: AbortSignal,
    dependencies: Pick<IScanCleanupNativeDependencies, 'materializeWorkingCopy'>,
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

export const defaultScanCleanupDetectionDependencies: IScanCleanupNativeDependencies = {
    fileSystem,
    readFile,
    open,
    stat,
    getAvailableScratchBytes: readAvailableScratchBytes,
    resolveRasterAdmissionPolicy: (options) => {
        const profile = getHostResourceProfileSnapshot();
        const policy = resolveScanCleanupHostRasterAdmissionPolicy(
            mainJobBroker.getSnapshot().capacity,
            options,
            profile.logicalCpus,
            profile.totalRamBytes,
        );
        // Detection renders lightweight 150-DPI analysis rasters while WASM page
        // analysis dominates CPU time. Cap overlapping raster producers at 2
        // (1 active while the engine runs) and assign the remaining leased CPU
        // tokens to concurrent WASM analysis workers without exceeding the lease.
        const totalCpuTokens = policy.cpuTokens ?? policy.rasterConcurrency;
        if (policy.serializeStages === true || totalCpuTokens <= 2) {
            return policy;
        }
        const rasterConcurrency = Math.min(2, policy.rasterConcurrency);
        const sidecarThreads = Math.max(policy.sidecarThreads ?? 1, totalCpuTokens - 1);
        return {
            ...policy,
            rasterConcurrency,
            sidecarThreads,
        };
    },
    getPageCount: getPdfPageCount,
    getPageSizeStore: createPdfPageSizeStore,
    publishRaster: atomicReplace,
    renderPage: defaultHostRenderers.renderPage,
    renderPagePpm: defaultHostRenderers.renderPagePpm,
    renderScanPage: defaultHostRenderers.renderScanPage,
    probeScanPageGeometry: defaultHostRenderers.probePageGeometry,
    getRasterRecipeDigest: async () => computeScanCleanupRasterRecipeDigest(await resolveScanCleanupHostRasterProducerIdentity()),
    renderPageBatch: createScanCleanupHostRasterBatchRenderer({
        fileSystem,
        legacyDpiIncludesUserUnit: true,
    }),
    runSidecar: runScanCleanupEngineManifest,
    isPreviewPending: () => hasActiveRendererHeavyWork('scan-cleanup-preview'),
    resolveBinary: resolveScanCleanupEnginePath,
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
        limits,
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
                        ...(limits?.maxPixels === undefined ? {} : {maxPixels: limits.maxPixels}),
                        ...(limits?.maxDimensionPx === undefined ? {} : {maxDimensionPx: limits.maxDimensionPx}),
                        ...(limits?.maxMemoryBytes === undefined ? {} : {maxMemoryBytes: limits.maxMemoryBytes}),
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
        const capacity = mainJobBroker.getSnapshot().capacity;
        const capacityBytes = capacity.estimatedResidentBytes;
        const slotBytes = resolveScanCleanupHostLeaseResidentBytes({
            capacityBytes,
            options,
            rasterMaxPixels: rasterPolicy.rasterMaxPixels,
        });
        const totalSlots = Math.max(1, rasterPolicy.rasterConcurrency, rasterPolicy.cpuTokens ?? rasterPolicy.rasterConcurrency);
        const batchCeiling = resolveBatchLeaseCeiling(capacity);
        const maxBulkResidentBytes = Math.max(slotBytes, Math.min(batchCeiling.estimatedResidentBytes, capacityBytes - slotBytes));
        const estimatedResidentBytes = Math.min(capacityBytes, Math.min(maxBulkResidentBytes, totalSlots * slotBytes));
        return mainJobBroker.run(
            {
                ownerId,
                kind: 'scan-cleanup-detect-all',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: {
                    cpuTokens: rasterPolicy.cpuTokens ?? rasterPolicy.rasterConcurrency,
                    estimatedResidentBytes,
                    nativeProcesses: rasterPolicy.nativeProcesses ?? rasterPolicy.rasterConcurrency,
                    ioWeight: Math.min(2, rasterPolicy.ioWeight ?? 1),
                },
                perOwnerLimit: 1,
                signal,
            },
            (brokerRun) => work(brokerRun),
        );
    },
    getSourceStatIdentity: async (sourcePdfPath) => {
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
    materializeRequest: materializeScanCleanupDetectionRequest,
};

export interface IScanCleanupDetectionService extends IScanCleanupDetectionOwner {
    readonly rasterRetention: IScanCleanupRasterRetention;
    watchSender(sender: IScanCleanupDetectionSubscriber): void;
}

export function createScanCleanupDetectionService(
    dependencies: IScanCleanupNativeDependencies = defaultScanCleanupDetectionDependencies,
): IScanCleanupDetectionService {
    interface IWatchedSender {
        sender: IScanCleanupDetectionSubscriber;
        handleGone: () => void;
        stop: () => void;
    }
    const watchedSenders = new Map<number, IWatchedSender>();
    const detectionDependencies: IScanCleanupDetectionOwnerDependencies = {
        ...dependencies,
        isPreviewPending: dependencies.isPreviewPending ?? (() => hasActiveRendererHeavyWork('scan-cleanup-preview')),
    };
    const rawRasterRetention = scanCleanupRasterRetention(dependencies);
    const detection = scanCleanupDetectionOwner(detectionDependencies, rawRasterRetention);
    let disposed = false;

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

    return {
        ...detection,
        rasterRetention: rawRasterRetention,
        watchSender,
        detectAll(sender, request) {
            watchSender(sender);
            return detection.detectAll(sender, request);
        },
        async dispose() {
            disposed = true;
            for (const {stop} of watchedSenders.values()) {
                stop();
            }
            watchedSenders.clear();
            await detection.dispose();
            await rawRasterRetention.dispose();
        },
    };
}
