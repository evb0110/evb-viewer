import {rm} from 'fs/promises';
import {dirname, isAbsolute, join, normalize, resolve} from 'path';
import type {WebContents} from 'electron';
import type {TDocumentRef} from '@contracts/documentRef';
import type {
    IScanCleanupStartRequest,
    IScanCleanupOwnerContext,
    TScanCleanupProgress,
    TScanCleanupSummary,
    TScanCleanupStartResult,
    TScanCleanupJobState,
    TScanCleanupJobClosure,
    IScanCleanupErrorEnvelope,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IHostResourceProfileSnapshot} from '@contracts/hostResourceProfile';
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import type {IScanCleanupRuntimePolicy} from '@contracts/resourcePolicies';
import {createStableJobBrokerOwnerId, mainJobBroker} from '@electron/resources/jobBroker';
import {readSystemMemoryInfo} from '@electron/resources/systemMemoryInfo';
import {getHostResourceProfileSnapshot} from '@electron/resources/hostResourceProfile';
import {createPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {resolveHostImageCombineWasmPath} from '@electron/image/tryCreatePdfWithNativeImageCombiner';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {getErrorMessage} from '@electron/utils/error';
import {createLogger} from '@electron/utils/createLogger';
import {readFileIdentity} from '@electron/utils/fileIdentity';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {getWorkerTaskFailureReceipt} from '@electron/utils/workerTask';
import {SCAN_CLEANUP_PLATFORM_FEATURE} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {resolveDesktopQpdfPath} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runScanCleanupWorkerTask} from '@electron/features/scan-cleanup/runScanCleanupWorkerTask';
import {runWithScanCleanupConversionPhaseBroker} from '@electron/features/scan-cleanup/worker/runScanCleanupPipeline';
import {
    acknowledgeScanCleanupCompletedOutputs,
    createScanCleanupGeneratedOutputPath,
    getPendingScanCleanupCompletedOutputs,
    pruneScanCleanupGeneratedOutputs,
    recordScanCleanupCompletedOutput,
} from '@electron/features/scan-cleanup/public/generatedOutputs';
import {allowOpenPath, MAX_ALLOWED_OPEN_PATHS, OPEN_PATH_CAPABILITY_TTL_MS} from '@electron/file-access/openPathCapabilities';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {createMainJobRegistry, type IMainJobRegistry, type TMainJobSnapshot} from '@electron/operation-lifecycle/createMainJobRegistry';
import {
    ensureWorkingCopyMaterialized,
    getWorkingCopyBackingEntry,
    isWorkingCopyOriginalPathRegistered,
} from '@electron/file-access/documentStore';
import {quarantineWorkingCopy} from '@electron/file-access/workingCopyQuarantine';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {
    SCAN_CLEANUP_PDF_VALIDATION_ERROR_CODE,
    SCAN_CLEANUP_STREAMING_EVIDENCE_ERROR_CODE,
    ScanCleanupNativeToolUnavailableError,
} from '@evb/scan-cleanup/core/errors';
import {createScanCleanupScratchDir} from '@evb/scan-cleanup/core/scratchCleanup';
import {reclaimScanCleanupCheckpoint} from '@evb/scan-cleanup/core/conversionCheckpoint';
import {registerScanCleanupRetainedAnalysisRasterClaimer} from '@evb/scan-cleanup/core/runScanCleanupConversion';
import {claimRetainedAnalysisRasterFromRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import type {IScanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import {
    SCAN_CLEANUP_JOB_RETENTION_POLICY,
    classifyScanCleanupNativeError as classifyPreviewError,
    scanCleanupScratchShortfall,
} from '@electron/features/scan-cleanup/scanCleanupNativeJobPolicy';
import {
    resolveScanCleanupHostLeaseResidentBytes,
    resolveScanCleanupLiveBulkHeadroomBytes,
    resolveScanCleanupRasterAdmissionPolicy as resolvePreviewRasterAdmissionPolicy,
    resolveScanCleanupRasterMaxPixels as resolveScanCleanupPreviewRasterMaxPixels,
    resolveScanCleanupRasterSlotResidentBytes as resolveScanCleanupPreviewRasterSlotResidentBytes,
} from '@electron/features/scan-cleanup/scanCleanupRasterAdmission';
import {
    getScanCleanupEngineIdentity,
    recoverAndSweepAbandonedScanCleanupScratchDirs,
    resolveScanCleanupConversionLeaseResidentBytes,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';

export {recoverAndSweepAbandonedScanCleanupScratchDirs};
import {SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES} from '@contracts/scan-cleanup/inputLimits';
import {createEpochMs} from '@contracts/timestamps';
import {createJobId, requireJobId, type TJobId} from '@contracts/shared';
import {attachScanCleanupPageOverrideDefaults, getScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {usesScanCleanupInkAlignment} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import {
    resolveScanCleanupDocumentGuardrail,
    resolveScanCleanupPipelineMaxPixels,
    resolveScanCleanupPlannedDpi,
} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {resolveScanCleanupPageRasterPixels} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {normalizeScanCleanupUserUnit, SCAN_CLEANUP_HOST_RASTER_SENTINEL} from '@evb/scan-cleanup/core/types';
import {
    claimScanCleanupDetectionResultStore,
    isScanCleanupDetectionResultStoreRegistered,
} from '@electron/features/scan-cleanup/detectionResultStoreRegistry';
import {
    createScanCleanupDetectionSignature,
    createScanCleanupPlacementAnchorCalibrationSignature,
} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {isScanCleanupOutputMode, isScanCleanupOutputModeRecommendationReason} from '@contracts/scan-cleanup/outputModeGuards';
import {requirePageNumber} from '@contracts/pageNumbers';

interface IScanCleanupJobResult {
    completedPageNumbers: number[];
    completedPageNumbersTruncated?: boolean;
    outputPdfPath: string;
    partial: boolean;
    summary: TScanCleanupSummary;
}

type TScanCleanupJobError = IScanCleanupErrorEnvelope & {failure?: FailureReceipt};
type TScanCleanupJobRegistry = IMainJobRegistry<TScanCleanupJobState, IScanCleanupJobResult, TScanCleanupJobError>;
const scanCleanupJobLogger = createLogger('scan-cleanup-job');

const SCAN_CLEANUP_OUTPUT_PRUNE_MIN_INTERVAL_MS = 60_000;
export function grantScanCleanupOutputAccess(outputPdfPath: string, subscribers: Iterable<WebContents>) {
    for (const subscriber of subscribers) {
        registerScanCleanupOutputAccess(outputPdfPath, subscriber);
    }
}

interface IScanCleanupOutputAccessRegistration {
    paths: Map<string, number>;
    sender: WebContents;
    stop: () => void;
}

interface IScanCleanupProgressSubscription {
    unsubscribe: (() => void) | null;
}

const outputAccessRegistrations = new Map<number, IScanCleanupOutputAccessRegistration>();

function normalizedOutputAccessPath(outputPath: string) {
    const normalized = normalize(resolve(outputPath));
    return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

function removeOutputAccessRegistration(senderId: number, expected?: IScanCleanupOutputAccessRegistration) {
    const registration = outputAccessRegistrations.get(senderId);
    if (!registration || (expected && registration !== expected)) {
        return;
    }
    registration.stop();
    outputAccessRegistrations.delete(senderId);
}

function createOutputAccessRegistration(sender: WebContents) {
    const senderId = sender.id;
    const registration: IScanCleanupOutputAccessRegistration = {
        paths: new Map(),
        sender,
        stop: onSenderLifetimeEnd(sender, () => removeOutputAccessRegistration(senderId, registration), {navigation: true}),
    };
    outputAccessRegistrations.set(senderId, registration);
    return registration;
}

function registerScanCleanupOutputAccess(outputPath: string, sender: WebContents) {
    if (sender.isDestroyed()) {
        removeOutputAccessRegistration(sender.id);
        return;
    }
    let registration = outputAccessRegistrations.get(sender.id);
    if (registration?.sender !== sender) {
        removeOutputAccessRegistration(sender.id, registration);
        registration = undefined;
    }
    registration ??= createOutputAccessRegistration(sender);
    const now = Date.now();
    for (const [path, expiresAtMs] of registration.paths) {
        if (expiresAtMs <= now) {
            registration.paths.delete(path);
        }
    }
    const normalizedPath = normalizedOutputAccessPath(outputPath);
    if (registration.paths.has(normalizedPath)) {
        return;
    }
    if (allowOpenPath(outputPath, sender)) {
        registration.paths.set(normalizedPath, now + OPEN_PATH_CAPABILITY_TTL_MS);
        while (registration.paths.size > MAX_ALLOWED_OPEN_PATHS) {
            const oldestPath = registration.paths.keys().next().value;
            if (oldestPath === undefined) {
                break;
            }
            registration.paths.delete(oldestPath);
        }
    }
}

function sendScanCleanupState(sender: WebContents, state: TScanCleanupJobState | TScanCleanupJobClosure) {
    if (sender.isDestroyed()) {
        return;
    }
    if (state.status === 'completed') {
        grantScanCleanupOutputAccess(state.outputPdfPath, [sender]);
    }
    sender.send(SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onJobState, state);
}

function publicState(snapshot: TMainJobSnapshot<TScanCleanupJobState, IScanCleanupJobResult, TScanCleanupJobError> | null) {
    if (!snapshot) {
        return null;
    }
    if (snapshot.status === 'canceling' || snapshot.status === 'committing') {
        return {
            jobId: snapshot.progress.jobId,
            status: snapshot.status,
            progress: snapshot.progress.progress,
            updatedAtMs: createEpochMs(snapshot.updatedAtMs),
        } satisfies TScanCleanupJobState;
    }
    return snapshot.progress;
}

function ownerActor(sender: WebContents, owner: IScanCleanupOwnerContext) {
    return {
        sender,
        ownerId: owner.ownerId,
        documentRevision: owner.documentRevision,
    };
}

function omitStageMetadata(progress: TScanCleanupProgress): TScanCleanupProgress {
    const {stageIndex: _stageIndex, stageCount: _stageCount, ...rest} = progress;
    return rest;
}

function omitCompletedPageMetadata(progress: TScanCleanupProgress): TScanCleanupProgress {
    const {
        completedPageNumbers: _completedPageNumbers,
        completedPageNumbersTruncated: _completedPageNumbersTruncated,
        activePageNumbers: _activePageNumbers,
        activeSubPageStage: _activeSubPageStage,
        ...rest
    } = progress;
    return rest;
}

function resolveCompletedPageMetadata(request: IScanCleanupStartRequest, inputPages: number) {
    if (request.sourcePageNumbers !== undefined) {
        return {completedPageNumbers: [...request.sourcePageNumbers]};
    }
    const firstPageNumber = request.sourcePageRange?.startPageNumber ?? 1;
    const completedPageNumbers = [] as number[];
    const retainedCount = Math.min(inputPages, SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES);
    for (let index = 0; index < retainedCount; index += 1) {
        completedPageNumbers.push(firstPageNumber + index);
    }
    return {
        completedPageNumbers,
        ...(inputPages > retainedCount ? {completedPageNumbersTruncated: true} : {}),
    };
}

function scanCleanupStorePageNumbers(request: IScanCleanupStartRequest) {
    if (request.sourcePageNumbers !== undefined) {
        return request.sourcePageNumbers;
    }
    if (request.sourcePageRange !== undefined) {
        return request.sourcePageRange;
    }
    return null;
}

function validateScanCleanupDetectionRecord(result: unknown, expectedPageNumber: number) {
    if (typeof result !== 'object' || result === null || (result as {pageNumber?: unknown}).pageNumber !== expectedPageNumber) {
        throw new Error(`Scan cleanup detection store is missing page ${String(expectedPageNumber)}`);
    }
    const record = result as {
        recommendedOutputMode?: unknown;
        recommendedOutputModeConfidence?: unknown;
        recommendedOutputModeReason?: unknown;
        softAlphaForegroundRecommendation?: unknown;
    };
    if (record.recommendedOutputMode !== undefined && !isScanCleanupOutputMode(record.recommendedOutputMode)) {
        throw new Error(`Scan cleanup detection store has an invalid recommendation for page ${String(expectedPageNumber)}`);
    }
    if (
        record.recommendedOutputModeConfidence !== undefined &&
        (typeof record.recommendedOutputModeConfidence !== 'number' ||
            !Number.isFinite(record.recommendedOutputModeConfidence) ||
            record.recommendedOutputModeConfidence < 0 ||
            record.recommendedOutputModeConfidence > 1)
    ) {
        throw new Error(`Scan cleanup detection store has an invalid recommendation confidence for page ${String(expectedPageNumber)}`);
    }
    if (
        record.recommendedOutputModeReason !== undefined &&
        !isScanCleanupOutputModeRecommendationReason(record.recommendedOutputModeReason)
    ) {
        throw new Error(`Scan cleanup detection store has an invalid recommendation reason for page ${String(expectedPageNumber)}`);
    }
    if (record.softAlphaForegroundRecommendation !== undefined && typeof record.softAlphaForegroundRecommendation !== 'boolean') {
        throw new Error(`Scan cleanup detection store has an invalid foreground recommendation for page ${String(expectedPageNumber)}`);
    }
    if (
        record.recommendedOutputMode === undefined &&
        (record.recommendedOutputModeConfidence !== undefined || record.recommendedOutputModeReason !== undefined)
    ) {
        throw new Error(`Scan cleanup detection store has incomplete recommendation data for page ${String(expectedPageNumber)}`);
    }
    return record;
}

async function admitScanCleanupDetectionStore(
    request: IScanCleanupStartRequest,
    store: NonNullable<ReturnType<typeof claimScanCleanupDetectionResultStore>>['resultStore'],
) {
    if (!Number.isSafeInteger(store.pageCount) || store.pageCount < 1 || store.resultCount !== store.pageCount) {
        throw new Error('Scan cleanup detection store is incomplete');
    }
    const selectedPages = scanCleanupStorePageNumbers(request);
    if (
        selectedPages !== null &&
        (Array.isArray(selectedPages)
            ? selectedPages.some((page) => page < 1 || page > store.pageCount)
            : selectedPages.startPageNumber < 1 || selectedPages.endPageNumber > store.pageCount)
    ) {
        throw new Error('Scan cleanup source page is outside the detected document');
    }
    const pageOverride = (pageNumber: number) =>
        getScanCleanupPageOverride(
            request.options.pageOverrides,
            requirePageNumber(pageNumber),
            request.options.pageOverrideDefaults,
            request.options.marginsMm,
        );
    const validate = async (pageNumber: number) => {
        const record = validateScanCleanupDetectionRecord(await store.getPage(pageNumber), pageNumber);
        const override = pageOverride(pageNumber);
        const automatic =
            request.options.preserveOriginalQuality !== true &&
            !override.excluded &&
            (override.outputModeOverride ?? request.options.outputMode) === 'auto';
        if (automatic && record.recommendedOutputMode === undefined) {
            throw new Error(`Scan cleanup detection store has no automatic recommendation for page ${String(pageNumber)}`);
        }
    };
    if (selectedPages !== null) {
        if (Array.isArray(selectedPages)) {
            for (const pageNumber of selectedPages) {
                await validate(pageNumber);
            }
        } else {
            for (let pageNumber = selectedPages.startPageNumber; pageNumber <= selectedPages.endPageNumber; pageNumber += 1) {
                await validate(pageNumber);
            }
        }
        return;
    }
    let expectedPageNumber = 1;
    await store.forEachChunk((results) => {
        for (const result of results) {
            validateScanCleanupDetectionRecord(result, expectedPageNumber);
            const override = pageOverride(expectedPageNumber);
            const automatic =
                request.options.preserveOriginalQuality !== true &&
                !override.excluded &&
                (override.outputModeOverride ?? request.options.outputMode) === 'auto';
            if (automatic && (result as {recommendedOutputMode?: unknown}).recommendedOutputMode === undefined) {
                throw new Error(`Scan cleanup detection store has no automatic recommendation for page ${String(expectedPageNumber)}`);
            }
            expectedPageNumber += 1;
        }
    });
    if (expectedPageNumber !== store.pageCount + 1) {
        throw new Error('Scan cleanup detection store is incomplete');
    }
}

function completedProgress(latest: TScanCleanupJobState, result: IScanCleanupJobResult): TScanCleanupJobState {
    const completedPageMetadata =
        result.completedPageNumbersTruncated === true
            ? {
                  completedPageNumbers: result.completedPageNumbers,
                  completedPageNumbersTruncated: true as const,
              }
            : {completedPageNumbers: result.completedPageNumbers};
    return {
        jobId: latest.jobId,
        status: 'completed',
        outputPdfPath: result.outputPdfPath,
        summary: result.summary,
        partial: result.partial,
        progress: {
            ...omitCompletedPageMetadata(omitStageMetadata(latest.progress)),
            stage: 'handoff',
            completedUnits: result.summary.inputPages,
            totalUnits: result.summary.inputPages,
            percent: 100,
            ...(latest.progress.stageCount === undefined
                ? {}
                : {
                      stageIndex: latest.progress.stageCount,
                      stageCount: latest.progress.stageCount,
                  }),
            ...completedPageMetadata,
        },
        updatedAtMs: createEpochMs(),
    };
}

function terminalProgress(latest: TScanCleanupJobState, status: 'canceled' | 'failed', error: TScanCleanupJobError): TScanCleanupJobState {
    const base = {
        jobId: latest.jobId,
        progress: latest.progress,
        updatedAtMs: createEpochMs(),
    };
    return status === 'canceled'
        ? {
              ...base,
              status,
          }
        : {
              ...base,
              status,
              error: error.message,
              errorCode: error.code,
              ...(error.details?.scratchShortfall === undefined ? {} : {scratchShortfall: error.details.scratchShortfall}),
              ...(error.failure === undefined ? {} : {failure: error.failure}),
          };
}

function createScanCleanupJobRegistry(): TScanCleanupJobRegistry {
    return createMainJobRegistry({
        retention: SCAN_CLEANUP_JOB_RETENTION_POLICY,
        toError: (cause, kind) => {
            const message = getErrorMessage(cause);
            if (kind === 'canceled') {
                return {
                    code: classifyPreviewError(cause, true),
                    message,
                    ...scanCleanupScratchShortfall(cause),
                };
            }
            const existingFailure = getWorkerTaskFailureReceipt(cause);
            const failure =
                existingFailure ??
                scanCleanupJobLogger.error(
                    'Scan cleanup job failed',
                    {
                        code: 'MAIN_SCAN_CLEANUP_FAILED',
                        cause,
                    },
                    {message},
                );
            return {
                code: classifyPreviewError(cause, false),
                message,
                ...scanCleanupScratchShortfall(cause),
                ...(failure === undefined ? {} : {failure}),
            };
        },
        terminalProgress: {
            completed: completedProgress,
            canceled: (latest, error) => terminalProgress(latest, 'canceled', error),
            failed: (latest, error) => terminalProgress(latest, 'failed', error),
        },
    });
}

export async function materializeScanCleanupSourcePath(sourcePdfPath: string, senderWebContentsId: number, signal?: AbortSignal) {
    if (!getWorkingCopyBackingEntry(sourcePdfPath, senderWebContentsId)) {
        throw new Error('Scan cleanup source is not a managed working copy');
    }
    const materialized = await ensureWorkingCopyMaterialized(sourcePdfPath, {
        ownerWebContentsId: senderWebContentsId,
        reason: 'scan-cleanup',
        ...(signal ? {signal} : {}),
    });
    return materialized.physicalWorkingCopyPath;
}

export interface IScanCleanupService {
    start: (sender: WebContents, request: IScanCleanupStartRequest) => Promise<TScanCleanupStartResult>;
    cancel: (sender: WebContents, jobId: string, owner: IScanCleanupOwnerContext) => boolean;
    getState: (sender: WebContents, jobId: string, owner: IScanCleanupOwnerContext) => TScanCleanupJobState | null;
    subscribe: (sender: WebContents, jobId: string, owner: IScanCleanupOwnerContext) => TScanCleanupJobState | null;
    pruneGeneratedOutputs: () => Promise<number>;
    getPendingCompletedOutputs: (sender: WebContents) => Promise<readonly TDocumentRef[]>;
    acknowledgeCompletedOutputs: (outputPaths: readonly TDocumentRef[]) => Promise<void>;
}

function mayScanCleanupOptionsProduceLayeredFinalOutput(options: IScanCleanupStartRequest['options']): boolean {
    if (options.preserveOriginalQuality === true) {
        return false;
    }
    const configuredModes = [
        options.outputMode,
        ...(options.pageOverrideDefaults?.outputModeOverride === undefined ? [] : [options.pageOverrideDefaults.outputModeOverride]),
        ...Object.values(options.pageOverrides ?? {}).flatMap((override) =>
            override.outputModeOverride === undefined ? [] : [override.outputModeOverride],
        ),
    ];
    return configuredModes.some((mode) => mode === 'mixed' || mode === 'auto');
}

const DEFAULT_PLANNED_SCAN_SOURCE_DPI = 300;
const LOSSLESS_ANALYSIS_DPI = 150;

/**
 * Estimates the peak planned raster pixel count for a conversion job from the
 * PDF's page geometry and dominant-image metadata before taking the conversion
 * broker lease, so small jobs are not held behind mode-maximum worst-case caps.
 * Falls back to `fallbackMaxPixels` when geometry cannot be probed ahead of time.
 */
export interface IScanCleanupConversionPlanMetrics {
    peakPixels: number;
    inspectedPages: number;
}

const MATCHED_CANVAS_DESKEW_HEADROOM = 1.1;

export async function estimateScanCleanupConversionPlanMetrics(input: {
    sourcePdfPath: string;
    options: IScanCleanupStartRequest['options'];
    sourcePageNumbers?: readonly number[];
    sourcePageRange?: {startPageNumber: number; endPageNumber: number};
    fallbackMaxPixels: number;
    pdfPageOpsBinary: string | null;
    tempDir: string;
    signal?: AbortSignal;
}): Promise<IScanCleanupConversionPlanMetrics> {
    const fallback = Math.max(1, Math.floor(input.fallbackMaxPixels));
    if (!input.pdfPageOpsBinary) {
        return {peakPixels: fallback, inspectedPages: 0};
    }
    const selectedSet = input.sourcePageNumbers !== undefined ? new Set(input.sourcePageNumbers) : null;
    const range = input.sourcePageRange;
    const isLossless = input.options.preserveOriginalQuality === true;
    const matchPageSize = input.options.matchPageSize === true;
    let peakPixels = 0;
    let maxMatchedWidthPx = 0;
    let maxMatchedHeightPx = 0;
    let inspectedPages = 0;
    const store = createPdfPageSizeStore(input.sourcePdfPath, {
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        tempDir: input.tempDir,
        ...(input.signal === undefined ? {} : {signal: input.signal}),
    });
    try {
        await store.forEachChunk((chunk) => {
            for (const pageSize of chunk.pages) {
                if (selectedSet !== null && !selectedSet.has(pageSize.pageNumber)) {
                    continue;
                }
                if (range !== undefined && (pageSize.pageNumber < range.startPageNumber || pageSize.pageNumber > range.endPageNumber)) {
                    continue;
                }
                const pageOverride = getScanCleanupPageOverride(
                    input.options.pageOverrides,
                    requirePageNumber(pageSize.pageNumber),
                    input.options.pageOverrideDefaults,
                    input.options.marginsMm,
                );
                if (pageOverride.excluded) {
                    continue;
                }
                inspectedPages += 1;
                const configuredMode = pageOverride.outputModeOverride ?? input.options.outputMode;
                const pageMaxPixels = resolveScanCleanupPipelineMaxPixels(configuredMode === 'auto' ? undefined : configuredMode, fallback);
                const userUnit = normalizeScanCleanupUserUnit(pageSize.userUnit);
                let plannedDpi = LOSSLESS_ANALYSIS_DPI;
                if (!isLossless) {
                    const hasDominantImage =
                        pageSize.dominantImageWidthPx !== undefined &&
                        pageSize.dominantImageHeightPx !== undefined &&
                        pageSize.dominantImageWidthPoints !== undefined &&
                        pageSize.dominantImageHeightPoints !== undefined &&
                        pageSize.dominantImageWidthPx > 0 &&
                        pageSize.dominantImageHeightPx > 0 &&
                        pageSize.dominantImageWidthPoints > 0 &&
                        pageSize.dominantImageHeightPoints > 0;
                    const sourceDpi = hasDominantImage
                        ? Math.max(
                              72,
                              Math.min(
                                  1200,
                                  Math.round(
                                      Math.max(
                                          (pageSize.dominantImageWidthPx! / (pageSize.dominantImageWidthPoints! * userUnit)) * 72,
                                          (pageSize.dominantImageHeightPx! / (pageSize.dominantImageHeightPoints! * userUnit)) * 72,
                                      ),
                                  ),
                              ),
                          )
                        : DEFAULT_PLANNED_SCAN_SOURCE_DPI;
                    const outputCarriesBinaryLayer = configuredMode === 'auto' || configuredMode === 'bw' || configuredMode === 'mixed';
                    const guardrail = resolveScanCleanupDocumentGuardrail(undefined, undefined, pageSize);
                    const planned = resolveScanCleanupPlannedDpi({
                        sourceDpi,
                        outputCarriesBinaryLayer,
                        sourceRasterDetected: hasDominantImage,
                        maxPixels: pageMaxPixels,
                        guardrail,
                    });
                    plannedDpi = planned.dpi;
                }
                const pixels = resolveScanCleanupPageRasterPixels(pageSize, plannedDpi, pageMaxPixels);
                if (pixels > peakPixels) {
                    peakPixels = pixels;
                }
                if (matchPageSize && !isLossless) {
                    const rawWidthPx = Math.max(1, Math.round((pageSize.widthPoints * userUnit * plannedDpi) / 72));
                    const rawHeightPx = Math.max(1, Math.round((pageSize.heightPoints * userUnit * plannedDpi) / 72));
                    const rawPixels = rawWidthPx * rawHeightPx;
                    const scale = rawPixels > pageMaxPixels ? Math.sqrt(pageMaxPixels / rawPixels) : 1;
                    const boundedWidthPx = Math.max(1, Math.ceil(rawWidthPx * scale));
                    const boundedHeightPx = Math.max(1, Math.ceil(rawHeightPx * scale));
                    const rotation = pageOverride.rotationDegrees ?? 0;
                    const orientedWidthPx = rotation === 90 || rotation === 270 ? boundedHeightPx : boundedWidthPx;
                    const orientedHeightPx = rotation === 90 || rotation === 270 ? boundedWidthPx : boundedHeightPx;
                    const margins = pageOverride.marginsMm ?? input.options.marginsMm;
                    const horizontalMarginPx = Math.ceil(((margins.leftMm + margins.rightMm) / 25.4) * plannedDpi);
                    const verticalMarginPx = Math.ceil(((margins.topMm + margins.bottomMm) / 25.4) * plannedDpi);
                    maxMatchedWidthPx = Math.max(maxMatchedWidthPx, orientedWidthPx + horizontalMarginPx);
                    maxMatchedHeightPx = Math.max(maxMatchedHeightPx, orientedHeightPx + verticalMarginPx);
                }
            }
        });
    } catch (error) {
        if (input.signal?.aborted || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        return {peakPixels: fallback, inspectedPages: 0};
    } finally {
        await store.close().catch(() => undefined);
    }
    if (matchPageSize && !isLossless && maxMatchedWidthPx > 0 && maxMatchedHeightPx > 0) {
        const matchedCanvasPixels = Math.ceil(maxMatchedWidthPx * maxMatchedHeightPx * MATCHED_CANVAS_DESKEW_HEADROOM);
        if (matchedCanvasPixels > peakPixels) {
            peakPixels = matchedCanvasPixels;
        }
    }
    return {
        peakPixels: inspectedPages > 0 && peakPixels > 0 ? Math.min(fallback, peakPixels) : fallback,
        inspectedPages,
    };
}

function resolveScanCleanupRuntimePolicy(
    profile: IHostResourceProfileSnapshot,
    options: IScanCleanupStartRequest['options'],
): IScanCleanupRuntimePolicy & {
    sidecarThreads?: number;
    cpuTokens?: number;
    nativeProcesses?: number;
    ioWeight?: number;
    serializeStages?: boolean;
    overlappingProducerResidentBytes?: number;
} {
    const rasterPolicy = resolvePreviewRasterAdmissionPolicy(mainJobBroker.getSnapshot().capacity, options, profile.logicalCpus, {
        overlapSidecarProcess: false,
        preferComputeLanes: true,
    });
    return {
        ...rasterPolicy,
        logicalCpus: profile.logicalCpus,
        totalRamBytes: profile.totalRamBytes,
    };
}

export interface ICreateScanCleanupServiceOptions {
    rasterRetention?: IScanCleanupRasterRetention | undefined;
}

export function createScanCleanupService(
    jobs: TScanCleanupJobRegistry = createScanCleanupJobRegistry(),
    serviceOptions?: ICreateScanCleanupServiceOptions,
): IScanCleanupService {
    const activeJobsByBrokerOwner = new Map<
        string,
        {
            jobId: TJobId;
            outputPdfPath: string;
            request: IScanCleanupStartRequest;
            signature: string;
        }
    >();
    const startReservationsByBrokerOwner = new Map<string, Promise<void>>();
    const progressSubscriptions = new Map<number, Map<string, IScanCleanupProgressSubscription>>();
    let pruneOutputsInFlight: Promise<number> | null = null;
    let pruneOutputsStartedAt: number | null = null;
    let abandonedScratchRecoveryPromise: Promise<void> | null = null;
    const ensureAbandonedScratchRecovered = () => {
        abandonedScratchRecoveryPromise ??= recoverAndSweepAbandonedScanCleanupScratchDirs(getAppTempDir(), {
            log: (level, message) => scanCleanupJobLogger[level](message),
        })
            .then(() => undefined)
            .catch((error) => {
                scanCleanupJobLogger.warn('Could not recover abandoned scan-cleanup scratch directories', {error: getErrorMessage(error)});
            });
        return abandonedScratchRecoveryPromise;
    };
    function forgetProgressSubscription(senderId: number, jobId: string, expected: IScanCleanupProgressSubscription) {
        const subscriptions = progressSubscriptions.get(senderId);
        if (subscriptions?.get(jobId) !== expected) {
            return;
        }
        subscriptions.delete(jobId);
        if (subscriptions.size === 0) {
            progressSubscriptions.delete(senderId);
        }
    }
    function releaseProgressSubscription(senderId: number, jobId: string, subscription: IScanCleanupProgressSubscription) {
        forgetProgressSubscription(senderId, jobId, subscription);
        subscription.unsubscribe?.();
    }
    return {
        async start(sender, request) {
            const jobId = createJobId('scan-cleanup');
            const brokerOwnerId = createStableJobBrokerOwnerId('scan-cleanup', sender.id, request.ownerId);
            if (!isAbsolute(request.sourcePdfPath)) {
                return {
                    started: false,
                    jobId,
                    error: '',
                    errorCode: 'invalid-request',
                };
            }
            const signature = JSON.stringify(request);
            const pendingStart = startReservationsByBrokerOwner.get(brokerOwnerId);
            if (pendingStart) {
                await pendingStart;
                return this.start(sender, request);
            }
            let releaseStartReservation!: () => void;
            const reservation = new Promise<void>((resolve) => {
                releaseStartReservation = resolve;
            });
            startReservationsByBrokerOwner.set(brokerOwnerId, reservation);
            const releaseReservation = () => {
                releaseStartReservation();
                if (startReservationsByBrokerOwner.get(brokerOwnerId) === reservation) {
                    startReservationsByBrokerOwner.delete(brokerOwnerId);
                }
            };
            let startedHandle: ReturnType<TScanCleanupJobRegistry['start']> | null = null;
            let detectionResultStoreLease: ReturnType<typeof claimScanCleanupDetectionResultStore> = null;
            let runScratchPath: string | null = null;
            // A job can be canceled by its owner before the registry invokes
            // run(). Keep the claimed store owned by this start attempt until
            // that boundary; once run() begins, its finally block owns the
            // release after every worker read has settled.
            let runStarted = false;
            try {
                const previous = activeJobsByBrokerOwner.get(brokerOwnerId);
                if (previous) {
                    const previousState = publicState(jobs.get(previous.jobId, ownerActor(sender, previous.request)));
                    // A job whose cancel was accepted is retiring: it stays
                    // owned until it settles, but a new start never joins it.
                    if (previousState && !['canceling', 'completed', 'failed', 'canceled'].includes(previousState.status)) {
                        if (previous.signature === signature) {
                            return {
                                started: true,
                                jobId: previous.jobId,
                                outputPdfPath: previous.outputPdfPath,
                            };
                        }
                        jobs.cancel(previous.jobId, ownerActor(sender, previous.request), 'Superseded scan cleanup request');
                    }
                }
                const partial = request.sourcePageNumbers !== undefined || request.sourcePageRange !== undefined;
                attachScanCleanupPageOverrideDefaults(
                    request.options.pageOverrides,
                    request.options.pageOverrideDefaults,
                    request.options.marginsMm,
                );
                const detectionSignature = createScanCleanupDetectionSignature(request.options);
                if (
                    request.detectionResultStoreId !== undefined &&
                    usesScanCleanupInkAlignment(request.options) &&
                    request.placementAnchorSummary !== undefined
                ) {
                    const identity = request.placementAnchorSummary.identity;
                    const calibrationSignature = createScanCleanupPlacementAnchorCalibrationSignature(request.options);
                    if (
                        identity.documentRevision !== request.documentRevision ||
                        identity.detectionSignature !== detectionSignature ||
                        identity.calibrationSignature !== calibrationSignature
                    ) {
                        return {
                            started: false,
                            jobId,
                            error: '',
                            errorCode: 'invalid-request',
                        };
                    }
                }
                detectionResultStoreLease =
                    request.detectionResultStoreId === undefined
                        ? null
                        : claimScanCleanupDetectionResultStore(request.detectionResultStoreId, {
                              detectionSignature,
                              documentRevision: request.documentRevision,
                              ownerId: request.ownerId,
                              sourcePdfPath: request.sourcePdfPath,
                          });
                if (request.detectionResultStoreId !== undefined && detectionResultStoreLease === null) {
                    return {
                        started: false,
                        jobId,
                        error: '',
                        errorCode: isScanCleanupDetectionResultStoreRegistered(request.detectionResultStoreId)
                            ? 'invalid-request'
                            : 'detection-results-unavailable',
                    };
                }
                if (
                    detectionResultStoreLease !== null &&
                    detectionResultStoreLease.resultStore.pageCount > SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES &&
                    usesScanCleanupInkAlignment(request.options) &&
                    request.placementAnchorSummary === undefined
                ) {
                    // The renderer keeps only a bounded result window. A
                    // completed detection must carry the document-wide
                    // bounded calibration before an xlarge ink run starts.
                    await detectionResultStoreLease.release();
                    detectionResultStoreLease = null;
                    return {
                        started: false,
                        jobId,
                        error: '',
                        errorCode: 'too-large',
                    };
                }
                if (detectionResultStoreLease !== null) {
                    try {
                        await admitScanCleanupDetectionStore(request, detectionResultStoreLease.resultStore);
                    } catch {
                        await detectionResultStoreLease.release();
                        detectionResultStoreLease = null;
                        return {
                            started: false,
                            jobId,
                            error: '',
                            errorCode: 'invalid-request',
                        };
                    }
                }
                // The request path is the private working copy (pdf-work-<uuid>/document.pdf);
                // the user's file name lives with its registered original.
                const outputPdfPath = await createScanCleanupGeneratedOutputPath(
                    getWorkingCopyBackingEntry(request.sourcePdfPath, sender.id)?.originalPath ?? request.sourcePdfPath,
                    partial,
                );
                // Allocate the run-owned scratch before handing the job to the
                // registry. Replay any abandoned publication recovery journals
                // from dead prior runs once per service lifetime first.
                await ensureAbandonedScratchRecovered();
                const scratchPath = await createScanCleanupScratchDir(getAppTempDir());
                runScratchPath = scratchPath;
                const {detectionResultStoreId: _detectionResultStoreId, ...requestWithoutDetectionStoreId} = request;
                const workerRequest = {
                    ...requestWithoutDetectionStoreId,
                    outputPdfPath,
                };
                const runtimePolicy = resolveScanCleanupRuntimePolicy(getHostResourceProfileSnapshot(), request.options);
                const progress: TScanCleanupProgress = {
                    stage: 'queued' as const,
                    completedUnits: 0,
                    totalUnits: 0,
                    percent: 0,
                    completedPageNumbers: [],
                };
                const handle = jobs.start({
                    jobId,
                    owner: ownerActor(sender, request),
                    operation: {
                        // The worker may have atomically published its generated
                        // PDF immediately before its result reaches main. Main is
                        // the terminal-state authority: cancellation that arrived
                        // first removes that publication, while a result handled
                        // first enters a non-cancelable commit state.
                        kind: 'critical-write',
                        workingCopyPath: request.sourcePdfPath,
                        // Before that commit boundary the job is reading the
                        // source working copy, so closing the document tab is a
                        // cancellation request the close path must be able to
                        // make and then wait on.
                        cancelOnWorkingCopyClose: true,
                    },
                    initialProgress: {
                        jobId,
                        status: 'queued',
                        progress,
                        updatedAtMs: createEpochMs(),
                    },
                    ownerLifecycle: {
                        // A destroyed or crashed renderer can never present this
                        // job again: authorization is bound to the original
                        // WebContents and a replacement renderer cannot adopt it,
                        // so the work would run to completion for nobody. Only a
                        // same-WebContents navigation can reconnect (getJobState/
                        // reconnectJob), so only it detaches.
                        destroyed: 'cancel',
                        renderProcessGone: 'cancel',
                        mainFrameNavigation: 'detach',
                    },
                    onCancel: async () => {
                        if (runStarted) {
                            return;
                        }
                        await detectionResultStoreLease?.release();
                        detectionResultStoreLease = null;
                        if (runScratchPath !== null) {
                            await rm(runScratchPath, {
                                recursive: true,
                                force: true,
                            }).catch(() => undefined);
                        }
                        await rm(dirname(outputPdfPath), {
                            recursive: true,
                            force: true,
                        }).catch(() => undefined);
                    },
                    run: async (job) => {
                        runStarted = true;
                        let retainRunArtifacts = false;
                        try {
                            const materializedSourcePdfPath = await materializeScanCleanupSourcePath(
                                request.sourcePdfPath,
                                sender.id,
                                job.signal,
                            );
                            const sourceWitness = await readFileIdentity(materializedSourcePdfPath).catch(() => null);
                            const fallbackMaxPixels =
                                runtimePolicy.rasterMaxPixels ?? resolveScanCleanupPreviewRasterMaxPixels(request.options);
                            const planMetrics = await estimateScanCleanupConversionPlanMetrics({
                                sourcePdfPath: materializedSourcePdfPath,
                                options: request.options,
                                ...(request.sourcePageNumbers === undefined ? {} : {sourcePageNumbers: request.sourcePageNumbers}),
                                ...(request.sourcePageRange === undefined ? {} : {sourcePageRange: request.sourcePageRange}),
                                fallbackMaxPixels,
                                pdfPageOpsBinary: resolveNativePageOpsPath(),
                                tempDir: scratchPath,
                                signal: job.signal,
                            });
                            const plannedPeakPixels = planMetrics.peakPixels;
                            const effectivePageCount = planMetrics.inspectedPages > 0 ? planMetrics.inspectedPages : undefined;
                            const effectiveRasterConcurrency =
                                effectivePageCount !== undefined
                                    ? Math.min(Math.max(1, Math.floor(runtimePolicy.rasterConcurrency)), effectivePageCount)
                                    : Math.max(1, Math.floor(runtimePolicy.rasterConcurrency));
                            const plannedRasterSlotResidentBytes = resolveScanCleanupPreviewRasterSlotResidentBytes(
                                request.options,
                                plannedPeakPixels,
                            );
                            const conversionRuntimePolicy = {
                                ...runtimePolicy,
                                overlappingProducerResidentBytes:
                                    runtimePolicy.serializeStages === true
                                        ? 0
                                        : effectiveRasterConcurrency * plannedRasterSlotResidentBytes,
                            };
                            const conversionCapacity = mainJobBroker.getSnapshot().capacity;
                            const plannedHostRasterSlotResidentBytes = resolveScanCleanupHostLeaseResidentBytes({
                                capacityBytes: conversionCapacity.estimatedResidentBytes,
                                options: request.options,
                                rasterMaxPixels: plannedPeakPixels,
                            });
                            const liveMemoryHeadroomBytes = resolveScanCleanupLiveBulkHeadroomBytes(readSystemMemoryInfo());
                            return await runWithScanCleanupConversionPhaseBroker(
                                {
                                    broker: mainJobBroker,
                                    ownerId: brokerOwnerId,
                                    conversionResources: {
                                        cpuTokens: conversionRuntimePolicy.cpuTokens ?? conversionRuntimePolicy.rasterConcurrency,
                                        estimatedResidentBytes: resolveScanCleanupConversionLeaseResidentBytes({
                                            capacity: conversionCapacity,
                                            rasterConcurrency: effectiveRasterConcurrency,
                                            rasterSlotResidentBytes: plannedRasterSlotResidentBytes,
                                            hostRasterSlotResidentBytes: plannedHostRasterSlotResidentBytes,
                                            rasterMaxPixels: plannedPeakPixels,
                                            wasmLanes: conversionRuntimePolicy.sidecarThreads ?? 1,
                                            mayProduceLayeredFinalOutput: mayScanCleanupOptionsProduceLayeredFinalOutput(request.options),
                                            serializeStages: conversionRuntimePolicy.serializeStages === true,
                                            ...(effectivePageCount === undefined ? {} : {pageCount: effectivePageCount}),
                                            ...(liveMemoryHeadroomBytes === undefined ? {} : {liveMemoryHeadroomBytes}),
                                        }),
                                        nativeProcesses:
                                            conversionRuntimePolicy.nativeProcesses ?? conversionRuntimePolicy.rasterConcurrency,
                                        ioWeight: conversionRuntimePolicy.ioWeight ?? 3,
                                    },
                                    logicalCpus: conversionRuntimePolicy.logicalCpus,
                                    signal: job.signal,
                                },
                                async (phaseBroker) => {
                                    const scanCleanupEngineIdentity = await getScanCleanupEngineIdentity();
                                    const scanCleanupBinary =
                                        scanCleanupEngineIdentity === null ? null : resolveScanCleanupSingleWasmPath();
                                    const scanCleanupThreadsBinary =
                                        scanCleanupEngineIdentity === null ? null : resolveScanCleanupThreadsWasmPath();
                                    const pdfImageCombineBinary = resolveHostImageCombineWasmPath();
                                    const pdfPageOpsBinary = resolveNativePageOpsPath();
                                    if (!pdfPageOpsBinary) {
                                        throw new ScanCleanupNativeToolUnavailableError('evb-pdf-page-ops');
                                    }
                                    const missingTools = [
                                        scanCleanupBinary ? null : 'evb-scan-cleanup',
                                        pdfImageCombineBinary ? null : 'evb-pdf-image-combine',
                                    ].filter((name): name is string => name !== null);
                                    if (missingTools.length > 0 || !scanCleanupBinary || !pdfImageCombineBinary) {
                                        throw new ScanCleanupNativeToolUnavailableError(
                                            missingTools[0] ?? 'unknown scan-cleanup native tool',
                                        );
                                    }
                                    const checkpointDir = join(getAppTempDir(), 'scan-cleanup-checkpoints');
                                    let completedCheckpointEntryDir: string | null = null;
                                    const unregisterRetainedAnalysisClaimer =
                                        serviceOptions?.rasterRetention === undefined
                                            ? undefined
                                            : registerScanCleanupRetainedAnalysisRasterClaimer(scratchPath, (claimInput) =>
                                                  claimRetainedAnalysisRasterFromRetention(serviceOptions.rasterRetention!, claimInput),
                                              );
                                    let summary: TScanCleanupSummary;
                                    try {
                                        summary = await runScanCleanupWorkerTask(
                                            {
                                                ...workerRequest,
                                                ...(detectionResultStoreLease === null
                                                    ? {}
                                                    : {detectionResultStore: detectionResultStoreLease.resultStore}),
                                                sourcePdfPath: materializedSourcePdfPath,
                                                sourceRevision: request.documentRevision,
                                                ...(sourceWitness === null ? {} : {sourceWitness}),
                                            },
                                            {
                                                qpdfBinary: resolveDesktopQpdfPath(),
                                                pdftoppmBinary: SCAN_CLEANUP_HOST_RASTER_SENTINEL,
                                                scanCleanupBinary,
                                                ...(scanCleanupThreadsBinary ? {scanCleanupThreadsBinary} : {}),
                                                pdfImageCombineBinary,
                                                pdfPageOpsBinary,
                                                tempDir: getAppTempDir(),
                                                scratchDir: scratchPath,
                                                checkpointDir,
                                                deferCheckpointCleanup: true,
                                            },
                                            conversionRuntimePolicy,
                                            job.signal,
                                            (nextProgress) => {
                                                job.publish({
                                                    jobId,
                                                    status: nextProgress.stage === 'handoff' ? 'handoff' : 'running',
                                                    progress: nextProgress,
                                                    updatedAtMs: createEpochMs(),
                                                });
                                            },
                                            jobId,
                                            {
                                                onCheckpointReady: (entryDir) => {
                                                    completedCheckpointEntryDir = entryDir;
                                                },
                                                // The worker's native children run under the
                                                // active phase lease (conversion or combine),
                                                // so an unproven stop keeps that lease charged.
                                                phaseBroker,
                                            },
                                        );
                                    } finally {
                                        unregisterRetainedAnalysisClaimer?.();
                                    }
                                    // Resolve the cancel-vs-publish race in the same main
                                    // process that owns the job state. If cancel won while
                                    // the worker was publishing, the catch path removes the
                                    // generated-output directory and leaves any resumable
                                    // checkpoint intact for the next run. Otherwise later
                                    // cancel requests are rejected as soon as commit begins
                                    // and the completed checkpoint is reclaimed here.
                                    job.signal.throwIfAborted();
                                    job.markCommitStarted();
                                    if (completedCheckpointEntryDir !== null) {
                                        await reclaimScanCleanupCheckpoint(checkpointDir, completedCheckpointEntryDir).catch((error) => {
                                            scanCleanupJobLogger.warn('Could not remove completed scan-cleanup checkpoint', {
                                                error: getErrorMessage(error),
                                            });
                                        });
                                    }
                                    await recordScanCleanupCompletedOutput(outputPdfPath).catch((error) => {
                                        scanCleanupJobLogger.warn('Could not journal completed scan-cleanup output', {
                                            error: getErrorMessage(error),
                                        });
                                    });
                                    const completedPageMetadata = resolveCompletedPageMetadata(request, summary.inputPages);
                                    return {
                                        outputPdfPath,
                                        summary,
                                        partial,
                                        ...completedPageMetadata,
                                    };
                                },
                            );
                        } catch (error) {
                            // The run stopped, but its native tree may not have.
                            // Whoever closes this document next must not delete
                            // the source bytes a surviving Poppler child could
                            // still be reading, so the unprovable stop is
                            // recorded against the path rather than dropped with
                            // the rejection.
                            const unprovenTermination = getUnprovenNativeTerminationDetail(error);
                            if (unprovenTermination !== undefined) {
                                retainRunArtifacts = true;
                                quarantineWorkingCopy(request.sourcePdfPath, unprovenTermination);
                            }
                            // Core keeps an invalid staged PDF in the scratch it
                            // was given and names it in the error; this service
                            // owns that scratch, so it keeps it too.
                            const errorCode = (error as {code?: unknown} | null)?.code;
                            if (
                                errorCode === SCAN_CLEANUP_PDF_VALIDATION_ERROR_CODE ||
                                errorCode === SCAN_CLEANUP_STREAMING_EVIDENCE_ERROR_CODE
                            ) {
                                retainRunArtifacts = true;
                                scanCleanupJobLogger.warn('Retaining invalid scan-cleanup output for diagnostics', {scratchPath});
                            }
                            if (!retainRunArtifacts) {
                                await rm(dirname(outputPdfPath), {
                                    recursive: true,
                                    force: true,
                                }).catch(() => undefined);
                            } else {
                                scanCleanupJobLogger.warn('Retaining scan-cleanup output artifacts', {outputDir: dirname(outputPdfPath)});
                            }
                            throw error;
                        } finally {
                            if (!retainRunArtifacts) {
                                await rm(scratchPath, {
                                    recursive: true,
                                    force: true,
                                }).catch((error) => {
                                    scanCleanupJobLogger.warn('Could not remove scan-cleanup run scratch', {error: getErrorMessage(error)});
                                });
                            }
                            await detectionResultStoreLease?.release();
                        }
                    },
                });
                startedHandle = handle;
                const activeEntry = {
                    jobId,
                    outputPdfPath,
                    request,
                    signature,
                };
                activeJobsByBrokerOwner.set(brokerOwnerId, activeEntry);
                void handle.settled
                    .finally(() => {
                        if (activeJobsByBrokerOwner.get(brokerOwnerId) === activeEntry) {
                            activeJobsByBrokerOwner.delete(brokerOwnerId);
                        }
                    })
                    .catch(() => undefined);
                return {
                    started: true,
                    jobId,
                    outputPdfPath,
                };
            } catch (error) {
                if (startedHandle === null) {
                    await detectionResultStoreLease?.release();
                    if (runScratchPath !== null) {
                        await rm(runScratchPath, {
                            recursive: true,
                            force: true,
                        }).catch(() => undefined);
                    }
                }
                throw error;
            } finally {
                releaseReservation();
            }
        },
        cancel(sender, jobId, owner) {
            const actor = ownerActor(sender, owner);
            const state = publicState(jobs.get(jobId, actor));
            if (!state) {
                return false;
            }
            if (['completed', 'failed', 'canceled'].includes(state.status)) {
                return true;
            }
            return jobs.cancel(jobId, actor, 'Scan cleanup canceled');
        },
        getState(sender, jobId, owner) {
            return publicState(jobs.get(jobId, ownerActor(sender, owner)));
        },
        subscribe(sender, jobId, owner) {
            const actor = ownerActor(sender, owner);
            const subscriptions = progressSubscriptions.get(sender.id) ?? new Map<string, IScanCleanupProgressSubscription>();
            const previous = subscriptions.get(jobId);
            if (previous) {
                releaseProgressSubscription(sender.id, jobId, previous);
            }
            progressSubscriptions.set(sender.id, subscriptions);
            const subscription: IScanCleanupProgressSubscription = {unsubscribe: null};
            subscriptions.set(jobId, subscription);
            const unsubscribe = jobs.subscribe(
                jobId,
                actor,
                (state) => {
                    const publicProgress = publicState(state);
                    if (publicProgress) {
                        sendScanCleanupState(sender, publicProgress);
                    }
                },
                (closure) => {
                    forgetProgressSubscription(sender.id, jobId, subscription);
                    // A replacement subscription closes its predecessor silently.
                    if (closure) {
                        sendScanCleanupState(sender, {jobId: requireJobId(jobId), status: closure});
                    }
                },
            );
            subscription.unsubscribe = unsubscribe;
            const state = publicState(jobs.get(jobId, actor));
            if (!unsubscribe || !state) {
                releaseProgressSubscription(sender.id, jobId, subscription);
                return null;
            }
            return state;
        },
        pruneGeneratedOutputs() {
            const now = Date.now();
            if (pruneOutputsInFlight !== null) {
                return pruneOutputsInFlight;
            }
            if (pruneOutputsStartedAt !== null && now - pruneOutputsStartedAt < SCAN_CLEANUP_OUTPUT_PRUNE_MIN_INTERVAL_MS) {
                return Promise.resolve(0);
            }
            pruneOutputsStartedAt = now;
            pruneOutputsInFlight = pruneScanCleanupGeneratedOutputs({isOutputLive: isWorkingCopyOriginalPathRegistered}).finally(() => {
                pruneOutputsInFlight = null;
            });
            return pruneOutputsInFlight;
        },
        // The renderer that asks reopens these outputs, as it opens one that
        // completes while it is listening.
        async getPendingCompletedOutputs(sender) {
            const outputPaths = await getPendingScanCleanupCompletedOutputs();
            for (const outputPath of outputPaths) {
                grantScanCleanupOutputAccess(outputPath, [sender]);
            }
            return outputPaths;
        },
        acknowledgeCompletedOutputs(outputPaths) {
            return acknowledgeScanCleanupCompletedOutputs(outputPaths);
        },
    };
}
