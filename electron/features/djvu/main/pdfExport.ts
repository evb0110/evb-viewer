import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { BrowserWindow, type WebContents } from 'electron';
import { randomUUID } from 'node:crypto';
import { uniq } from 'es-toolkit/array';
import { open, rm, stat, statfs } from 'fs/promises';
import { basename, dirname, join, parse } from 'path';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { syncFileHandleForDurability } from '@electron/utils/syncFileHandleForDurability';
import type {
    IDjvuConvertOptions,
    IDjvuConvertResult,
    IDjvuOpenResult,
    IDjvuPrintOptions,
    IDjvuPrintResult,
    IDjvuProgress,
    TDocumentOutputJobState,
    TDocumentOutputOperation,
} from '@contracts/electronApiDjvu';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import {
    getFailureReceipt,
    isExpectedOutcome,
    type IExpectedOutcome,
    type TExpectedOutcomeCode,
    type IFailureReceipt,
} from '@contracts/diagnostics/failureReceipt';
import { DJVU_PLATFORM_FEATURE, type IDjvuEventMap } from '@contracts/djvuPlatformFeature';
import { PLATFORM_FEATURE_TRANSPORTS } from '@contracts/platformFeatureTransport';
import type { IPlatformMainSenderContext } from '@contracts/platformFeature';
import { cancelConversion, convertDjvuToPdfFile, withDjvuNativeResourceLease } from '@electron/features/djvu/main/ddjvuConversion';
import { buildCompactDjvuAwarePdfFromDjvu } from '@electron/features/djvu/main/buildCompactDjvuAwarePdfFromDjvu';
import { getDjvuOutlineBookmarks, getDjvuPageCount, getDjvuResolution } from '@electron/features/djvu/main/metadata';
import { shutdownDjvuEnginePool } from '@electron/features/djvu/main/djvuEnginePool';
import { getCachedDjvuHasText } from '@electron/features/djvu/main/getCachedDjvuHasText';
import {
    estimateDjvuPdfConversionSource,
    evaluateDjvuPdfConversionPolicy,
    resolveDjvuCompactFidelityPreset,
    resolveDjvuPdfExportStrategy,
    type IDjvuConversionPageMetrics,
    type IDjvuPdfConversionPolicyDecision,
    type TDjvuPdfExportStrategy,
    type TDjvuPdfResolvedExportStrategy,
} from '@contracts/djvuConversionPolicy';
import { isPdfCombineOutputTooLargeError } from '@contracts/pdfCombineOutputPolicy';
import { createLogger } from '@electron/utils/createLogger';
import { measureElectronPerfAsync } from '@electron/utils/measureElectronPerfAsync';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';
import { embedBookmarksIntoPdfFile } from '@electron/features/djvu/main/embedBookmarksIntoPdfFile';
import { consumeAllowedDjvuWritePath } from '@electron/features/djvu/main/exportPaths';
import { allowOpenPath } from '@electron/file-access/openPathCapabilities';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';
import { atomicReplace, makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { getWorkerTaskFailureReceipt } from '@electron/utils/workerTask';
import { PdfCombineCapabilityError } from '@contracts/pdfCombineErrors';
import { getErrorMessage } from '@electron/utils/error';
import { abortErrorFromSignal, createAbortError } from '@electron/utils/abort';
import { optimizeGeneratedPdfForInteraction } from '@electron/features/documents/public/pdfSaveAsOptimization';
import { PRINT_DJVU_TEMP_PREFIX, printManagedTempPdfPath } from '@electron/utils/printHandoff';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { DJVU_PAGE_SIZE_ARRAY_MAX_PAGES, getDjvuPageSizesForViewing } from '@electron/features/djvu/main/pagePreview';
import { normalizePrintPageNumbers } from '@pdf-core';
import { buildPrintablePdfPath } from '@electron/features/documents/public/buildPrintablePdfPath';
import { normalizeOptionalIpcRequestId } from '@electron/utils/ipcLimits';
import { createMainJobRegistry, type IMainJobRunContext, type TMainJobSnapshot } from '@electron/operation-lifecycle/createMainJobRegistry';
import type { ISerializableErrorEnvelope } from '@contracts/serializableError';
import { mainJobBroker } from '@electron/resources/jobBroker';
import { adoptDjvuViewingPath } from '@electron/features/djvu/main/viewing';
import { parseRequestId, requireJobId, type TJobId, type TRequestId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import { writeFileHandleFully } from '@electron/file-access/writeFileHandleFully';

const logger = createLogger('djvu-pdfExport');

function logDjvuEventSendFailure(channel: string) {
    return (error: unknown) => logger.debug('Failed to send IPC message', { channel, error: String(error) });
}

interface IDjvuOperationContext extends IPlatformMainSenderContext<WebContents> {}
const activeNativeJobCancels = new Map<TJobId, (reason: string) => boolean>();
const activeDjvuJobSettled = new Map<TJobId, Promise<void>>();
const DJVU_TERMINAL_RECORD_RETENTION_MS = 60 * 60 * 1_000;
const DJVU_MAX_TERMINAL_RECORDS = 64;
const djvuProgressReplay = DJVU_PLATFORM_FEATURE.events.onProgress.subscription.replay;
const DJVU_SUBSAMPLE_MAX = 16;
const DJVU_CONVERT_PROGRESS_CAP = 94;
const DJVU_BOOKMARK_PROGRESS_PERCENT = 95;
const DJVU_OPTIMIZE_PROGRESS_PERCENT = 98;

function scaleDjvuConversionProgress(percent: number) {
    if (!Number.isFinite(percent)) {
        return 0;
    }
    return Math.max(0, Math.min(DJVU_CONVERT_PROGRESS_CAP, Math.round((percent / 100) * DJVU_CONVERT_PROGRESS_CAP)));
}

function resolveSubsample(rawSubsample: number | undefined) {
    if (rawSubsample === undefined) {
        return 1;
    }
    if (!Number.isFinite(rawSubsample)) {
        throw new Error('Invalid DjVu subsample value');
    }
    const subsample = Math.floor(rawSubsample);
    if (subsample < 1 || subsample > DJVU_SUBSAMPLE_MAX) {
        throw new Error(`Invalid DjVu subsample value (expected 1-${DJVU_SUBSAMPLE_MAX})`);
    }
    return subsample;
}

function throwIfCanceled(signal: AbortSignal) {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

async function runDjvuConversionJobWithSlot<T>(jobId: TJobId, signal: AbortSignal, run: () => Promise<T>): Promise<T> {
    throwIfCanceled(signal);
    const lease = await mainJobBroker.acquire({
        ownerId: jobId,
        kind: 'djvu-output',
        priority: 'user',
        perOwnerLimit: 1,
        memoryAdmissionTimeoutMs: null,
        resources: {
            cpuTokens: 0,
            estimatedResidentBytes: 0,
            nativeProcesses: 0,
            ioWeight: 0,
        },
        signal,
    });
    try {
        throwIfCanceled(signal);
        return await run();
    } finally {
        lease.release();
    }
}

function runDjvuMetadataWithSlot<T>(
    jobId: TJobId,
    signal: AbortSignal,
    run: (onTerminationProof: (proof: Promise<boolean>) => void) => Promise<T>,
) {
    return withDjvuNativeResourceLease({
        jobId,
        kind: 'metadata',
        signal,
        memoryAdmissionTimeoutMs: null,
        task: run,
    });
}

async function requestDjvuNativeCancel(jobId: TJobId) {
    // Reject queued stages immediately while keeping active native charges
    // accounted until the child processes exit or prove termination.
    mainJobBroker.cancelOwner(jobId, 'DjVu conversion canceled');
    await cancelConversion(jobId);
}

function formatEffectivePixels(pixels: number) {
    if (pixels >= 1_000_000_000) {
        return `${(pixels / 1_000_000_000).toFixed(1)}B`;
    }
    if (pixels >= 1_000_000) {
        return `${Math.round(pixels / 1_000_000)}M`;
    }
    return String(Math.max(0, Math.round(pixels)));
}

function describeRecommendedSubsample(subsample: number) {
    if (subsample <= 1) {
        return 'Full Quality';
    }
    if (subsample === 2) {
        return 'Good Quality';
    }
    if (subsample === 4) {
        return 'Compact';
    }
    return `subsample ${subsample}`;
}

function createDjvuConversionPolicyError(decision: IDjvuPdfConversionPolicyDecision) {
    return `Selected DjVu PDF quality is blocked because direct conversion would preserve about ${formatEffectivePixels(
        decision.effectivePixels,
    )} effective pixels. Choose ${describeRecommendedSubsample(decision.recommendedSubsample)} or higher.`;
}

interface IDjvuPdfDispatchOptions {
    jobId: TJobId;
    djvuPath: TOpenPath;
    outputPath: string;
    tempDir: string;
    strategy: TDjvuPdfResolvedExportStrategy;
    subsample: number | undefined;
    pageCount: number;
    sourceDpi: number;
    pageSizes: IDjvuConversionPageMetrics[] | null;
    // Undefined converts every page. Print passes its selected subset.
    pages?: number[] | undefined;
    signal: AbortSignal;
    onProgress: (percent: number) => void;
}

// Shared by print and file export. The caller resolves the route's strategy
// default, owns page metadata and maps progress to its phase.
function convertDjvuPagesToPdf(options: IDjvuPdfDispatchOptions) {
    if (options.strategy === 'compact-djvu-aware') {
        return buildCompactDjvuAwarePdfFromDjvu({
            jobId: options.jobId,
            djvuPath: options.djvuPath,
            outputPath: options.outputPath,
            tempDir: options.tempDir,
            pageCount: options.pageCount,
            sourceDpi: options.sourceDpi,
            pageSizes: options.pageSizes,
            qualityPreset: resolveDjvuCompactFidelityPreset(options.subsample),
            signal: options.signal,
            ...(options.pages ? { pages: options.pages } : {}),
            onProgress: options.onProgress,
        });
    }

    const subsample = resolveSubsample(options.subsample);
    const policy = evaluateDjvuPdfConversionPolicy(
        estimateDjvuPdfConversionSource({
            pageCount: options.pages?.length ?? options.pageCount,
            sourceDpi: options.sourceDpi,
            pageSizes: options.pageSizes,
        }),
        subsample,
    );
    if (!policy.isAllowed) {
        return {
            success: false as const,
            outputPath: options.outputPath,
            fileSize: 0,
            error: createDjvuConversionPolicyError(policy),
            expected: createDjvuExpectedOutcome('validation-rejected'),
        };
    }

    return convertDjvuToPdfFile(options.djvuPath, options.outputPath, options.jobId, {
        ...(subsample > 1 ? { subsample } : {}),
        ...(options.pages ? { pages: formatDjvuPageSelection(options.pages) } : {}),
        pageCount: options.pageCount,
        signal: options.signal,
        onProgress: (percent: number) => options.onProgress(scaleDjvuConversionProgress(percent)),
    });
}

function resolveDjvuPrintPdfExportStrategy(strategy: TDjvuPdfExportStrategy | undefined) {
    return strategy === 'direct' ? 'direct' : 'compact-djvu-aware';
}

function resolveDjvuPrintJobId(requestId: unknown): TJobId {
    const normalizedRequestId = normalizeOptionalIpcRequestId(requestId);
    return requireJobId(`djvu-print-${normalizedRequestId ?? randomUUID()}`);
}

function resolveDjvuPrintPages(pageNumbers: number[] | undefined, pageCount: number) {
    if (!pageNumbers || pageNumbers.length === 0) {
        return undefined;
    }
    return normalizePrintPageNumbers(pageNumbers, pageCount);
}

function formatDjvuPageSelection(pages: number[]) {
    const ranges: string[] = [];
    let rangeStart: number | null = null;
    let previousPage: number | null = null;

    for (const page of pages) {
        if (rangeStart === null || previousPage === null) {
            rangeStart = page;
            previousPage = page;
            continue;
        }

        if (page === previousPage + 1) {
            previousPage = page;
            continue;
        }

        ranges.push(rangeStart === previousPage ? String(rangeStart) : `${rangeStart}-${previousPage}`);
        rangeStart = page;
        previousPage = page;
    }

    if (rangeStart !== null && previousPage !== null) {
        ranges.push(rangeStart === previousPage ? String(rangeStart) : `${rangeStart}-${previousPage}`);
    }

    return ranges.join(',');
}

function resolveDjvuPrintDocumentTitle(djvuPath: string, fileName: string | undefined, selectedPages: number[] | undefined) {
    const rawName = typeof fileName === 'string' && fileName.trim() ? fileName.trim() : djvuPath;
    const baseName = basename(rawName) || 'document';
    const title = parse(baseName).name || baseName || 'document';
    if (!selectedPages || selectedPages.length === 0) {
        return title;
    }

    return `${title} p${formatDjvuPageSelection(selectedPages)}`;
}

async function getDjvuConversionPageSizes(
    jobId: TJobId,
    djvuPath: string,
    pageCount: number,
    signal: AbortSignal,
    onTerminationProof?: (proof: Promise<boolean>) => void,
) {
    if (pageCount > DJVU_PAGE_SIZE_ARRAY_MAX_PAGES) {
        logger.debug('Skipping dense DjVu page-size metadata and using bounded fallback metrics', { jobId, pageCount });
        return null;
    }

    try {
        return await getDjvuPageSizesForViewing(djvuPath, pageCount, {
            signal,
            memoryAdmissionTimeoutMs: null,
            ...(onTerminationProof ? { onTerminationProof } : {}),
        });
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (signal.aborted) {
            throw signal.reason instanceof Error ? signal.reason : createAbortError('DjVu conversion canceled');
        }
        logger.debug('Failed to read DjVu page sizes before conversion policy check', { jobId, error: getErrorMessage(error) });
        return null;
    }
}

async function assertDjvuExportDiskSpace(sourcePath: string, targetPath: string) {
    const [source, fileSystem] = await Promise.all([stat(sourcePath), statfs(dirname(targetPath))]);
    const availableBytes = fileSystem.bavail * fileSystem.bsize;
    const requiredBytes = Math.max(128 * 1024 * 1024, source.size * 4);
    if (availableBytes < requiredBytes) {
        throw new Error(`Not enough disk space for DjVu export: ${requiredBytes} bytes required, ${availableBytes} available`);
    }
}

async function copyFileCancellable(sourcePath: string, targetPath: string, signal: AbortSignal) {
    const source = await open(sourcePath, 'r');
    const buffer = Buffer.allocUnsafe(4 * 1024 * 1024);
    let position = 0;
    let target: Awaited<ReturnType<typeof open>> | null = null;
    try {
        target = await open(targetPath, 'wx');
        for (;;) {
            if (signal.aborted) {
                throw abortErrorFromSignal(signal);
            }
            const { bytesRead } = await source.read(buffer, 0, buffer.byteLength, position);
            if (bytesRead === 0) {
                break;
            }
            await writeFileHandleFully(target, buffer.subarray(0, bytesRead), position, signal);
            position += bytesRead;
        }
        await syncFileHandleForDurability(target);
    } finally {
        await Promise.allSettled([source.close(), target?.close()]);
    }
}

async function replaceFileAtomically(sourcePath: string, targetPath: string, signal: AbortSignal) {
    const stagedPath = makeSiblingTempPath(targetPath);
    let replaced = false;
    try {
        await copyFileCancellable(sourcePath, stagedPath, signal);
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        await atomicReplace(stagedPath, targetPath);
        replaced = true;
    } finally {
        if (!replaced) {
            await rm(stagedPath, { force: true }).catch(() => undefined);
        }
    }
}

type TDjvuProgressScope = Pick<IDjvuProgress, 'documentRef' | 'requestId'>;
type TDjvuPublicJobResult = IDjvuConvertResult | IDjvuOpenResult | IDjvuPrintResult;
type TDjvuJobError = ISerializableErrorEnvelope<'canceled' | 'failed' | 'duplicate-job-id' | 'not-found-or-unauthorized'> & {
    failure?: IFailureReceipt;
    expected?: IExpectedOutcome;
};
type TDjvuJobSnapshot = TMainJobSnapshot<IDjvuProgress, TDjvuPublicJobResult, TDjvuJobError>;
type TDjvuRegistryContext = IMainJobRunContext<IDjvuProgress, TDjvuPublicJobResult, TDjvuJobError>;
interface IDjvuJobRunContext {
    signal: AbortSignal;
    scratch: TDjvuRegistryContext['scratch'];
    publish: TDjvuRegistryContext['publish'];
    handoff: (artifactPath: TDocumentRef, progress?: IDjvuProgress) => void;
}

function isDjvuCancellationError(error: unknown) {
    return getErrorMessage(error).trim().toLowerCase() === 'djvu conversion canceled';
}

function createDjvuExpectedOutcome(code: TExpectedOutcomeCode): IExpectedOutcome {
    return {
        kind: 'expected',
        code,
    };
}

function getDjvuFailureReceipt(value: unknown) {
    if (value instanceof Error) {
        const workerFailure = getWorkerTaskFailureReceipt(value);
        if (workerFailure !== undefined) {
            return workerFailure;
        }
    }
    return getFailureReceipt(value);
}

function getDjvuExpectedOutcome(value: unknown) {
    if (typeof value !== 'object' || value === null || !('expected' in value)) {
        return undefined;
    }
    return isExpectedOutcome(value.expected) ? value.expected : undefined;
}

function classifyDjvuConversionExpectedOutcome(error: unknown): IExpectedOutcome | undefined {
    if (isDjvuCancellationError(error)) {
        return createDjvuExpectedOutcome('canceled');
    }

    if (error instanceof PdfCombineCapabilityError && error.code === 'native-unavailable') {
        return createDjvuExpectedOutcome('temporarily-unavailable');
    }

    if (isPdfCombineOutputTooLargeError(error)) {
        return createDjvuExpectedOutcome('validation-rejected');
    }
    return undefined;
}

function getOptionalResultError(value: unknown) {
    if (typeof value !== 'object' || value === null || !('error' in value)) {
        return undefined;
    }
    const errorValue = (value as { error?: unknown }).error;
    return typeof errorValue === 'string' ? errorValue : undefined;
}

function createDjvuProgressScope(requestId: unknown, documentRef: unknown): TDjvuProgressScope {
    const normalizedRequestId = parseRequestId(normalizeOptionalIpcRequestId(requestId));
    const normalizedDocumentRef = parseDocumentRef(documentRef);
    return {
        ...(normalizedRequestId ? { requestId: normalizedRequestId } : {}),
        ...(normalizedDocumentRef ? { documentRef: normalizedDocumentRef } : {}),
    };
}

function requireDocumentRef(value: unknown): TDocumentRef {
    const documentRef = parseDocumentRef(value);
    if (documentRef === null) {
        throw new Error('Expected an absolute path or browser document ref');
    }
    return documentRef;
}

function getDjvuOperation(jobId: TJobId): TDocumentOutputOperation {
    if (jobId.startsWith('djvu-print-')) {
        return 'djvu-print';
    }
    if (jobId.startsWith('djvu-open-')) {
        return 'djvu-open';
    }
    return 'djvu-convert';
}

const djvuJobs = createMainJobRegistry<IDjvuProgress, TDjvuPublicJobResult, TDjvuJobError>({
    retention: {
        eventReplayTtlMs: djvuProgressReplay.terminalRetentionMs,
        terminalRecordTtlMs: DJVU_TERMINAL_RECORD_RETENTION_MS,
        maxTerminalRecords: DJVU_MAX_TERMINAL_RECORDS,
    },
    progress: {
        channel: DJVU_PLATFORM_FEATURE.eventChannels.onProgress,
        intervalMs: djvuProgressReplay.intervalMs,
        getEventKey: djvuProgressReplay.key,
        send: (sender, _channel, progress) => {
            sendPlatformEvent<IDjvuEventMap, typeof DJVU_PLATFORM_FEATURE.eventChannels.onProgress>(
                BrowserWindow.fromWebContents(sender),
                DJVU_PLATFORM_FEATURE.eventChannels.onProgress,
                progress,
                logDjvuEventSendFailure(DJVU_PLATFORM_FEATURE.eventChannels.onProgress),
            );
        },
    },
    toError: (cause, kind) => {
        const expected = kind === 'canceled' ? createDjvuExpectedOutcome('canceled') : getDjvuExpectedOutcome(cause);
        const failure = kind === 'canceled' || expected !== undefined ? undefined : getDjvuFailureReceipt(cause);
        return {
            code: kind === 'canceled' ? 'canceled' : kind,
            message: cause instanceof Error ? getErrorMessage(cause) : (getOptionalResultError(cause) ?? 'DjVu operation failed'),
            ...(failure === undefined ? {} : { failure }),
            ...(expected === undefined ? {} : { expected }),
        };
    },
    terminalProgress: {
        completed: (latest, result) =>
            result.success
                ? {
                      ...latest,
                      percent: 100,
                      status: 'success',
                  }
                : getDjvuExpectedOutcome(result)?.code === 'canceled'
                  ? {
                        ...latest,
                        percent: 100,
                        status: 'canceled',
                        error: result.error ?? 'DjVu operation canceled',
                    }
                  : {
                        ...latest,
                        percent: 100,
                        status: 'failed',
                        error: result.error ?? 'DjVu operation failed',
                    },
        canceled: (latest, error) => ({
            ...latest,
            percent: 100,
            status: 'canceled',
            error: error.message,
        }),
        failed: (latest, error) => ({
            ...latest,
            percent: 100,
            status: 'failed',
            error: error.message,
        }),
    },
});

function projectDjvuJob(snapshot: TDjvuJobSnapshot): TDocumentOutputJobState {
    const jobId = requireJobId(snapshot.jobId);
    const base = {
        jobId,
        operation: getDjvuOperation(jobId),
        progress: snapshot.progress,
        updatedAtMs: requireEpochMs(snapshot.updatedAtMs),
    };
    const handoffPath =
        snapshot.status === 'handoff' || snapshot.status === 'completed'
            ? snapshot.handoffResult && 'pdfPath' in snapshot.handoffResult
                ? snapshot.handoffResult.pdfPath
                : undefined
            : undefined;
    if (snapshot.status === 'handoff' && handoffPath) {
        return {
            ...base,
            status: 'handoff',
            artifactPath: handoffPath,
        };
    }
    if (snapshot.progress.status === 'canceled' || snapshot.status === 'canceled') {
        const resultFailure = snapshot.status === 'completed' ? getDjvuFailureReceipt(snapshot.result) : undefined;
        const resultExpected = snapshot.status === 'completed' ? getDjvuExpectedOutcome(snapshot.result) : undefined;
        const expected = snapshot.status === 'canceled' ? snapshot.error.expected : resultExpected;
        const failure = expected !== undefined ? undefined : snapshot.status === 'canceled' ? snapshot.error.failure : resultFailure;
        return {
            ...base,
            status: 'canceled',
            ...(snapshot.progress.error ? { error: snapshot.progress.error } : {}),
            ...(failure === undefined ? {} : { failure }),
            ...(expected === undefined ? {} : { expected }),
        };
    }
    if (snapshot.progress.status === 'failed' || snapshot.status === 'failed') {
        const resultFailure = snapshot.status === 'completed' ? getDjvuFailureReceipt(snapshot.result) : undefined;
        const resultExpected = snapshot.status === 'completed' ? getDjvuExpectedOutcome(snapshot.result) : undefined;
        const expected = snapshot.status === 'failed' ? snapshot.error.expected : resultExpected;
        const failure = expected !== undefined ? undefined : snapshot.status === 'failed' ? snapshot.error.failure : resultFailure;
        return {
            ...base,
            status: 'failed',
            ...(snapshot.progress.error ? { error: snapshot.progress.error } : {}),
            ...(failure === undefined ? {} : { failure }),
            ...(expected === undefined ? {} : { expected }),
        };
    }
    if (snapshot.progress.status === 'success' || snapshot.status === 'completed') {
        return {
            ...base,
            status: 'completed',
            ...(handoffPath ? { artifactPath: handoffPath } : {}),
        };
    }
    return {
        ...base,
        status: snapshot.status === 'queued' ? 'queued' : 'running',
    };
}

function startDjvuJob(
    context: IDjvuOperationContext,
    options: {
        jobId: TJobId;
        workingCopyPath: string;
        initialProgress: IDjvuProgress;
        durable?: boolean;
        nativeCancellation?: boolean;
        run: (job: IDjvuJobRunContext) => Promise<TDjvuPublicJobResult>;
    },
) {
    const handle = djvuJobs.start({
        jobId: options.jobId,
        owner: { sender: context.sender },
        operation: {
            kind: 'abortable-work',
            workingCopyPath: options.workingCopyPath,
            keepsAppAwake: true,
        },
        initialProgress: options.initialProgress,
        duplicate: options.durable ? 'join' : 'reject',
        ownerLifecycle: options.durable
            ? {
                  destroyed: 'detach',
                  renderProcessGone: 'detach',
                  mainFrameNavigation: 'detach',
              }
            : {
                  destroyed: 'cancel',
                  renderProcessGone: 'cancel',
                  mainFrameNavigation: 'cancel',
              },
        ...(options.nativeCancellation ? { onCancel: () => requestDjvuNativeCancel(options.jobId) } : {}),
        run: (job) =>
            options.run({
                signal: job.signal,
                scratch: job.scratch,
                publish: job.publish,
                handoff: (path, progress) =>
                    job.handoff(
                        {
                            success: true,
                            jobId: options.jobId,
                            pdfPath: requireDocumentRef(path),
                        },
                        progress,
                    ),
            }),
    });
    if (options.nativeCancellation) {
        activeNativeJobCancels.set(options.jobId, (reason) => handle.cancel(reason));
        void handle.settled.finally(() => {
            activeNativeJobCancels.delete(options.jobId);
        });
    }
    activeDjvuJobSettled.set(options.jobId, handle.settled);
    void handle.settled.finally(() => {
        activeDjvuJobSettled.delete(options.jobId);
    });
    return handle;
}

async function awaitDjvuJob(context: IDjvuOperationContext, jobId: TJobId, kind: 'convert' | 'open') {
    let terminal;
    try {
        terminal = await djvuJobs.await(jobId, { sender: context.sender });
    } catch {
        throw new Error(`Unknown or expired DjVu ${kind === 'open' ? 'open' : 'conversion'} job: ${jobId}`);
    }
    if (terminal.status === 'completed') {
        return terminal.result;
    }
    const baseResult = {
        success: false,
        jobId,
        ...(terminal.progress.requestId ? { requestId: terminal.progress.requestId } : {}),
        ...(terminal.progress.documentRef ? { documentRef: terminal.progress.documentRef } : {}),
        error: terminal.error.message,
        ...(terminal.error.failure === undefined ? {} : { failure: terminal.error.failure }),
        ...(terminal.error.expected === undefined ? {} : { expected: terminal.error.expected }),
    };
    return kind === 'convert' ? (baseResult satisfies IDjvuConvertResult) : (baseResult satisfies IDjvuOpenResult);
}

export function subscribeDjvuProgress(context: IDjvuOperationContext) {
    djvuJobs.subscribeOwner({ sender: context.sender });
}

export function getDjvuOutputJobState(context: IDjvuOperationContext, jobId: TJobId) {
    const snapshot = djvuJobs.get(jobId, { sender: context.sender });
    return snapshot ? projectDjvuJob(snapshot) : null;
}

async function embedPdfBookmarks(
    jobId: TJobId,
    inputPdfPath: string,
    outputPdfPath: string,
    bookmarks: IPdfBookmarkEntry[],
    signal: AbortSignal,
) {
    if (bookmarks.length === 0) {
        return;
    }

    return measureElectronPerfAsync(
        'djvu:embed-bookmarks',
        async () => {
            await mainJobBroker.run(
                {
                    ownerId: jobId,
                    kind: 'djvu-bookmarks',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 256 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 3,
                    },
                    signal,
                },
                async (brokerRun) => {
                    try {
                        await embedBookmarksIntoPdfFile(inputPdfPath, outputPdfPath, bookmarks, signal, brokerRun);
                    } catch (error) {
                        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                            throw error;
                        }
                        if (signal.aborted) {
                            throw abortErrorFromSignal(signal);
                        }
                        throw error;
                    }
                },
            );
        },
        {
            thresholdMs: 25,
            details: {
                jobId,
                bookmarkCount: bookmarks.length,
            },
        },
    );
}

async function runDjvuPrintPath(
    context: IDjvuOperationContext,
    djvuPath: TOpenPath,
    options: IDjvuPrintOptions,
    jobId: TJobId,
    progressScope: TDjvuProgressScope,
    job: IDjvuJobRunContext,
): Promise<IDjvuPrintResult> {
    const finalPdfPath = join(getAppTempDir(), `${PRINT_DJVU_TEMP_PREFIX}${jobId}.pdf`);
    const composedPdfPath = join(getAppTempDir(), `${PRINT_DJVU_TEMP_PREFIX}${jobId}-layout.pdf`);
    let finalPdfHandedToPrint = false;
    const requiresPrintLayout = options.viewMode !== 'single' || options.orientation !== 'auto';

    logger.info('Preparing DjVu for print', { jobId, djvuPath });
    const sendProgress = (progress: IDjvuProgress) => {
        const scopedProgress = {
            ...progress,
            ...progressScope,
        };
        job.publish(scopedProgress);
    };
    sendProgress({
        jobId,
        phase: 'converting' as const,
        percent: 0,
    });

    let result: IDjvuPrintResult;
    try {
        result = await job.scratch.using('djvu-export-', async (tempDir) => {
            const preparedResult = await runDjvuConversionJobWithSlot(jobId, job.signal, async () => {
                const [pageCount, sourceDpi] = await Promise.all([
                    runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                        getDjvuPageCount(djvuPath, {
                            signal: job.signal,
                            onTerminationProof,
                        }),
                    ),
                    runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                        getDjvuResolution(djvuPath, {
                            signal: job.signal,
                            onTerminationProof,
                        }),
                    ),
                ]);
                throwIfCanceled(job.signal);

                const selectedPages = resolveDjvuPrintPages(options.pageNumbers, pageCount);
                if (selectedPages && selectedPages.length === 0) {
                    return {
                        success: false,
                        jobId,
                        error: 'No printable DjVu pages selected',
                    };
                }

                // A selected print job only needs metadata for the selected output
                // pages. The compact builder resolves those pages directly, and
                // the legacy converter falls back to bounded page-count metrics.
                // Do not scan a full document into a dense page-size array first.
                const pageSizes = selectedPages
                    ? null
                    : await runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                          getDjvuConversionPageSizes(jobId, djvuPath, pageCount, job.signal, onTerminationProof),
                      );
                throwIfCanceled(job.signal);

                const convertedPdfPath = finalPdfPath;
                const convertResult = await convertDjvuPagesToPdf({
                    jobId,
                    djvuPath,
                    outputPath: convertedPdfPath,
                    tempDir,
                    strategy: resolveDjvuPrintPdfExportStrategy(options.pdfStrategy),
                    subsample: options.subsample,
                    pageCount,
                    sourceDpi,
                    pageSizes,
                    pages: selectedPages,
                    signal: job.signal,
                    onProgress: (percent) =>
                        sendProgress({
                            jobId,
                            phase: 'converting' as const,
                            percent,
                        }),
                });

                if (!convertResult.success) {
                    if ('cause' in convertResult && getUnprovenNativeTerminationDetail(convertResult.cause) !== undefined) {
                        throw convertResult.cause;
                    }
                    return {
                        success: false,
                        jobId,
                        error: convertResult.error ?? 'DjVu print preparation failed',
                    };
                }
                throwIfCanceled(job.signal);

                sendProgress({
                    jobId,
                    phase: 'optimizing' as const,
                    percent: DJVU_OPTIMIZE_PROGRESS_PERCENT,
                });
                await optimizeGeneratedPdfForInteraction(convertedPdfPath, { signal: job.signal });
                throwIfCanceled(job.signal);
                const printablePdfPath = requiresPrintLayout ? composedPdfPath : convertedPdfPath;
                if (requiresPrintLayout) {
                    await buildPrintablePdfPath({
                        inputPath: convertedPdfPath,
                        outputPath: composedPdfPath,
                        printOptions: {
                            viewMode: options.viewMode,
                            orientation: options.orientation,
                        },
                        signal: job.signal,
                    });
                    throwIfCanceled(job.signal);
                }
                sendProgress({
                    jobId,
                    phase: 'printing' as const,
                    percent: 100,
                });
                const printResult = await printManagedTempPdfPath(
                    { window: BrowserWindow.fromWebContents(context.sender) },
                    printablePdfPath,
                    resolveDjvuPrintDocumentTitle(djvuPath, options.fileName, selectedPages),
                    {
                        signal: job.signal,
                        ...(progressScope.requestId === undefined
                            ? {}
                            : {
                                  onNativeDialogOpened: () => {
                                      if (!context.sender.isDestroyed()) {
                                          context.sender.send(
                                              PLATFORM_FEATURE_TRANSPORTS.documentPdf.members.onNativePrintDialogOpened.event,
                                              { requestId: progressScope.requestId },
                                          );
                                      }
                                  },
                              }),
                    },
                );
                if (job.signal.aborted) {
                    return {
                        success: false,
                        canceled: true,
                        jobId,
                        error: 'DjVu print preparation canceled',
                    };
                }
                finalPdfHandedToPrint = printResult.success;
                logger.info('DjVu print handoff complete', {
                    jobId,
                    success: printResult.success,
                    canceled: printResult.canceled === true,
                });
                if (printResult.success) {
                    job.handoff(requireDocumentRef(printablePdfPath), {
                        jobId,
                        ...progressScope,
                        phase: 'printing',
                        percent: 100,
                        status: 'running',
                    });
                }
                return {
                    ...printResult,
                    jobId,
                };
            });
            if (!preparedResult.success) {
                const canceled = preparedResult.canceled === true || job.signal.aborted || isDjvuCancellationError(preparedResult.error);
                if (canceled) {
                    throw job.signal.reason ?? createAbortError('DjVu print preparation canceled');
                }
            }
            return preparedResult;
        });
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        const errorMessage = getErrorMessage(error);
        const canceled =
            job.signal.aborted ||
            isDjvuCancellationError(error) ||
            errorMessage.includes('DjVu conversion canceled') ||
            errorMessage.includes('Print handoff canceled');
        if (canceled) {
            logger.info('DjVu print preparation canceled', { jobId });
        } else {
            logger.error('DjVu print preparation failed', { code: 'MAIN_DJVU_EXPORT_FAILED' }, { jobId, errorMessage });
        }
        result = {
            success: false,
            ...(canceled ? { canceled: true } : {}),
            jobId,
            error: canceled ? 'DjVu print preparation canceled' : errorMessage,
        };
    }
    if (requiresPrintLayout || !finalPdfHandedToPrint) {
        await rm(finalPdfPath, { force: true }).catch(() => undefined);
    }
    if (!finalPdfHandedToPrint) {
        await rm(composedPdfPath, { force: true }).catch(() => undefined);
    }
    return result;
}

export async function handleDjvuPrintPath(
    context: IDjvuOperationContext,
    djvuPath: TOpenPath,
    options: IDjvuPrintOptions,
): Promise<IDjvuPrintResult> {
    const progressScope = createDjvuProgressScope(options.requestId, djvuPath);
    const jobId = resolveDjvuPrintJobId(progressScope.requestId);
    const handle = startDjvuJob(context, {
        jobId,
        workingCopyPath: djvuPath,
        initialProgress: {
            jobId,
            ...progressScope,
            phase: 'converting',
            percent: 0,
        },
        nativeCancellation: true,
        run: (job) => runDjvuPrintPath(context, djvuPath, options, jobId, progressScope, job),
    });
    const terminal = await handle.terminal;
    await handle.settled;
    return terminal.status === 'completed'
        ? terminal.result
        : {
              success: false,
              canceled: terminal.status === 'canceled',
              jobId,
              error: terminal.status === 'canceled' ? 'DjVu print preparation canceled' : terminal.error.message,
          };
}

async function runDjvuConvertToPdf(
    context: IDjvuOperationContext,
    djvuPath: TOpenPath,
    normalizedOutputPath: string,
    options: IDjvuConvertOptions,
    conversionId: string,
    jobId: TJobId,
    progressScope: TDjvuProgressScope,
    job: IDjvuJobRunContext,
): Promise<IDjvuConvertResult> {
    logger.info('Converting DjVu to PDF', { jobId, djvuPath, outputPath: normalizedOutputPath });
    const sendProgress = (progress: IDjvuProgress) => {
        const scopedProgress = {
            ...progress,
            ...progressScope,
        };
        job.publish(scopedProgress);
    };
    sendProgress({
        jobId,
        phase: 'converting' as const,
        percent: 0,
    });

    try {
        return await job.scratch.using('djvu-export-', async (exportTempDir) => {
            const tempPdfPath = join(exportTempDir, `${conversionId}.convert.pdf`);
            const tempBookmarkedPdfPath = join(exportTempDir, `${conversionId}.bookmarks.pdf`);
            await assertDjvuExportDiskSpace(djvuPath, normalizedOutputPath);
            return runDjvuConversionJobWithSlot(jobId, job.signal, async () => {
                const strategy = resolveDjvuPdfExportStrategy(options.pdfStrategy);
                const [pageCount, sourceDpi] = await Promise.all([
                    runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                        getDjvuPageCount(djvuPath, {
                            signal: job.signal,
                            onTerminationProof,
                        }),
                    ),
                    runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                        getDjvuResolution(djvuPath, {
                            signal: job.signal,
                            onTerminationProof,
                        }),
                    ),
                ]);

                throwIfCanceled(job.signal);
                const pageSizes = await runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                    getDjvuConversionPageSizes(jobId, djvuPath, pageCount, job.signal, onTerminationProof),
                );
                throwIfCanceled(job.signal);

                const convertResult = await convertDjvuPagesToPdf({
                    jobId,
                    djvuPath,
                    outputPath: tempPdfPath,
                    tempDir: exportTempDir,
                    strategy,
                    subsample: options.subsample,
                    pageCount,
                    sourceDpi,
                    pageSizes,
                    signal: job.signal,
                    onProgress: (percent) =>
                        sendProgress({
                            jobId,
                            phase: 'converting' as const,
                            percent,
                        }),
                });

                if (!convertResult.success) {
                    if ('cause' in convertResult && getUnprovenNativeTerminationDetail(convertResult.cause) !== undefined) {
                        throw convertResult.cause;
                    }
                    const conversionFailure = getDjvuFailureReceipt(convertResult);
                    const conversionExpected = getDjvuExpectedOutcome(convertResult);
                    throw Object.assign(new Error(convertResult.error ?? 'DjVu conversion failed'), {
                        ...(conversionFailure !== undefined && conversionExpected === undefined ? { failure: conversionFailure } : {}),
                        ...(conversionExpected === undefined ? {} : { expected: conversionExpected }),
                    });
                }
                throwIfCanceled(job.signal);

                // Neither strategy writes the source text layer, so any export
                // of a DjVu that carries text tells the user it was left out.
                // The versioned cache answers again for an unchanged file. The
                // output holds only page images either way, so a probe that
                // cannot rule text out keeps the notice rather than dropping it.
                const hasSourceText = await runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                    getCachedDjvuHasText(djvuPath, job.signal, onTerminationProof, { memoryAdmissionTimeoutMs: null }),
                ).catch((error: unknown) => {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        throw error;
                    }
                    throwIfCanceled(job.signal);
                    logger.warn('Source text notice probe failed', { jobId, error: getErrorMessage(error) });
                    return true;
                });
                throwIfCanceled(job.signal);

                const bookmarks =
                    options.preserveBookmarks !== false
                        ? await runDjvuMetadataWithSlot(jobId, job.signal, (onTerminationProof) =>
                              getDjvuOutlineBookmarks(djvuPath, {
                                  signal: job.signal,
                                  onTerminationProof,
                              }),
                          )
                        : [];
                if (bookmarks.length > 0) {
                    throwIfCanceled(job.signal);
                    sendProgress({
                        jobId,
                        phase: 'bookmarks' as const,
                        percent: DJVU_BOOKMARK_PROGRESS_PERCENT,
                    });
                    await embedPdfBookmarks(jobId, tempPdfPath, tempBookmarkedPdfPath, bookmarks, job.signal);
                }

                throwIfCanceled(job.signal);
                const finalTempPdfPath = bookmarks.length > 0 ? tempBookmarkedPdfPath : tempPdfPath;
                sendProgress({
                    jobId,
                    phase: 'optimizing' as const,
                    percent: DJVU_OPTIMIZE_PROGRESS_PERCENT,
                });
                await optimizeGeneratedPdfForInteraction(finalTempPdfPath, { signal: job.signal });
                throwIfCanceled(job.signal);
                await replaceFileAtomically(finalTempPdfPath, normalizedOutputPath, job.signal);

                job.handoff(requireDocumentRef(normalizedOutputPath), {
                    jobId,
                    ...progressScope,
                    phase: 'optimizing',
                    percent: 100,
                    status: 'running',
                });

                logger.info('Conversion to PDF complete', { jobId, outputPath: normalizedOutputPath });
                allowOpenPath(normalizedOutputPath, context.sender);
                return {
                    success: true,
                    pdfPath: requireDocumentRef(normalizedOutputPath),
                    jobId,
                    ...progressScope,
                    ...(pageSizes ? { pageSizes } : {}),
                    ...(hasSourceText ? { notice: 'source-text-not-preserved' as const } : {}),
                };
            });
        });
    } catch (error) {
        const canceled = job.signal.aborted || isDjvuCancellationError(error);
        if (canceled) {
            logger.info('Conversion canceled', { jobId });
            return {
                success: false,
                jobId,
                ...progressScope,
                error: 'DjVu conversion canceled',
                expected: createDjvuExpectedOutcome('canceled'),
            };
        }

        const expected = getDjvuExpectedOutcome(error) ?? classifyDjvuConversionExpectedOutcome(error);
        if (expected !== undefined) {
            logger.warn('DjVu conversion ended with an expected outcome', { jobId, error: getErrorMessage(error) });
            return {
                success: false,
                jobId,
                ...progressScope,
                error: getErrorMessage(error),
                expected,
            };
        }

        const errorMessage = getErrorMessage(error);
        const failure =
            getDjvuFailureReceipt(error) ??
            logger.error(
                'Conversion failed',
                {
                    code: 'MAIN_DJVU_EXPORT_FAILED',
                    cause: error,
                },
                { jobId, errorMessage },
            );
        return {
            success: false,
            jobId,
            ...progressScope,
            error: errorMessage,
            ...(failure === undefined ? {} : { failure }),
        };
    }
}

function startDjvuConvertJob(
    context: IDjvuOperationContext,
    djvuPath: TOpenPath,
    outputPath: string,
    options: IDjvuConvertOptions,
    durable: boolean,
) {
    const conversionId = randomUUID();
    const jobId = options.jobId ?? requireJobId(`djvu-convert-${conversionId}`);
    const progressScope = createDjvuProgressScope(options.requestId, options.documentRef ?? djvuPath);
    return startDjvuJob(context, {
        jobId,
        workingCopyPath: djvuPath,
        initialProgress: {
            jobId,
            ...progressScope,
            phase: 'converting',
            percent: 0,
        },
        durable,
        nativeCancellation: true,
        run: async (job) => {
            let normalizedOutputPath: string | null = null;
            try {
                normalizedOutputPath = consumeAllowedDjvuWritePath(outputPath, context.senderId);
            } catch {
                return {
                    success: false,
                    jobId,
                    ...progressScope,
                    error: 'Invalid output path',
                    expected: createDjvuExpectedOutcome('validation-rejected'),
                };
            }
            if (!normalizedOutputPath) {
                return {
                    success: false,
                    jobId,
                    ...progressScope,
                    error: 'Invalid output path: please use Save dialog before converting DjVu to PDF',
                    expected: createDjvuExpectedOutcome('validation-rejected'),
                };
            }
            return runDjvuConvertToPdf(context, djvuPath, normalizedOutputPath, options, conversionId, jobId, progressScope, job);
        },
    });
}

export async function handleDjvuConvertToPdf(
    context: IDjvuOperationContext,
    djvuPath: TOpenPath,
    outputPath: string,
    options: IDjvuConvertOptions,
): Promise<IDjvuConvertResult> {
    const handle = startDjvuConvertJob(context, djvuPath, outputPath, options, false);
    const terminal = await handle.terminal;
    await handle.settled;
    return terminal.status === 'completed'
        ? terminal.result
        : {
              success: false,
              jobId: requireJobId(handle.jobId),
              ...(terminal.progress.requestId ? { requestId: terminal.progress.requestId } : {}),
              ...(terminal.progress.documentRef ? { documentRef: terminal.progress.documentRef } : {}),
              error: terminal.status === 'canceled' ? 'DjVu conversion canceled' : terminal.error.message,
              ...(terminal.error.failure === undefined ? {} : { failure: terminal.error.failure }),
              ...(terminal.error.expected === undefined
                  ? terminal.status === 'canceled'
                      ? { expected: createDjvuExpectedOutcome('canceled') }
                      : {}
                  : { expected: terminal.error.expected }),
          };
}

/** Starts a conversion that survives its renderer and reports one terminal result on `onConvertComplete`. */
export function startDurableDjvuConvertJob(
    context: IDjvuOperationContext,
    djvuPath: TOpenPath,
    outputPath: string,
    options: IDjvuConvertOptions,
) {
    const handle = startDjvuConvertJob(context, djvuPath, outputPath, options, true);
    void awaitDjvuJob(context, requireJobId(handle.jobId), 'convert').then(
        (result) => {
            const value = result as IDjvuConvertResult;
            if (value.success && value.pdfPath) {
                allowOpenPath(value.pdfPath, context.sender);
            }
            sendPlatformEvent<IDjvuEventMap, typeof DJVU_PLATFORM_FEATURE.eventChannels.onConvertComplete>(
                BrowserWindow.fromWebContents(context.sender),
                DJVU_PLATFORM_FEATURE.eventChannels.onConvertComplete,
                {
                    ...value,
                    ...(options.requestId === undefined ? {} : { requestId: options.requestId }),
                },
                logDjvuEventSendFailure(DJVU_PLATFORM_FEATURE.eventChannels.onConvertComplete),
            );
        },
        (error: unknown) => {
            logger.warn('DjVu conversion result was not delivered', { jobId: handle.jobId, error: getErrorMessage(error) });
        },
    );
    return handle;
}

export function startDurableDjvuOpenJob(
    context: IDjvuOperationContext,
    jobId: TJobId,
    path: TOpenPath,
    requestId: TRequestId,
    run: (signal: AbortSignal) => Promise<IDjvuOpenResult>,
) {
    const handle = startDjvuJob(context, {
        jobId,
        workingCopyPath: path,
        initialProgress: {
            jobId,
            requestId,
            documentRef: requireDocumentRef(path),
            phase: 'loading',
            percent: 0,
        },
        durable: true,
        run: async (job) => ({
            ...(await run(job.signal)),
            jobId,
        }),
    });
    void awaitDjvuJob(context, jobId, 'open').then(
        (result) => {
            const value = result as IDjvuOpenResult;
            const snapshot = djvuJobs.get(jobId, { sender: context.sender });
            if (value.success && snapshot?.progress.documentRef) {
                adoptDjvuViewingPath(context, snapshot.progress.documentRef, value.source ?? null);
            }
            sendPlatformEvent<IDjvuEventMap, typeof DJVU_PLATFORM_FEATURE.eventChannels.onOpenComplete>(
                BrowserWindow.fromWebContents(context.sender),
                DJVU_PLATFORM_FEATURE.eventChannels.onOpenComplete,
                {
                    ...value,
                    requestId,
                },
                logDjvuEventSendFailure(DJVU_PLATFORM_FEATURE.eventChannels.onOpenComplete),
            );
        },
        (error: unknown) => {
            logger.warn('DjVu open result was not delivered', { jobId, error: getErrorMessage(error) });
        },
    );
    return handle;
}

export async function handleDjvuCancel(context: IDjvuOperationContext, jobId: TJobId): Promise<{ canceled: boolean }> {
    logger.info('Cancel requested', { jobId });
    const canceled = djvuJobs.cancel(
        jobId,
        { sender: context.sender },
        jobId.startsWith('djvu-open-') ? 'DjVu operation canceled' : 'DjVu conversion canceled',
    );
    if (canceled) {
        await activeDjvuJobSettled.get(jobId);
    }
    logger.info('Cancel result', { jobId, canceled });
    return { canceled };
}

export async function shutdownDjvuConversions() {
    const jobIds = uniq([...activeNativeJobCancels.keys()]);

    if (jobIds.length > 0) {
        logger.info('Canceling active and queued DjVu conversion jobs during shutdown', { jobCount: jobIds.length });
        for (const jobId of jobIds) {
            activeNativeJobCancels.get(jobId)?.('DjVu conversion canceled during shutdown');
            await requestDjvuNativeCancel(jobId);
        }
    }

    // Each canceled job removes its export scratch as it settles; quitting
    // before then would leave the directory behind.
    const jobSettlements = jobIds.map((jobId) => activeDjvuJobSettled.get(jobId));
    activeNativeJobCancels.clear();

    await Promise.allSettled(jobSettlements);
    shutdownDjvuEnginePool();
}
