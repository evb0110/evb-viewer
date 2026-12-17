import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { BrowserWindow, type WebContents } from 'electron';
import { randomUUID } from 'node:crypto';
import { open, rm, stat, statfs } from 'fs/promises';
import { basename, dirname, join, parse } from 'path';
import { convertDjvuPagesToPdf } from '@electron/features/djvu/main/convertDjvuPagesToPdf';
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
import { getDjvuPageCount } from '@electron/features/djvu/main/metadata';
import { shutdownDjvuEnginePool } from '@electron/features/djvu/main/djvuEnginePool';
import { createLogger } from '@electron/utils/createLogger';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';
import { consumeAllowedDjvuWritePath } from '@electron/features/djvu/main/exportPaths';
import { allowOpenPath } from '@electron/file-access/openPathCapabilities';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';
import { atomicReplace, makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { getWorkerTaskFailureReceipt } from '@electron/utils/workerTask';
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
import { readDjvuSourceRevision } from '@electron/features/djvu/main/djvuPageSourceInfoCache';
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
const DJVU_OPTIMIZE_PROGRESS_PERCENT = 98;

function throwIfCanceled(signal: AbortSignal) {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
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

async function getDjvuConversionPageSizes(jobId: TJobId, djvuPath: string, pageCount: number, signal: AbortSignal) {
    if (pageCount > DJVU_PAGE_SIZE_ARRAY_MAX_PAGES) {
        logger.debug('Skipping dense DjVu page-size metadata and using bounded fallback metrics', { jobId, pageCount });
        return null;
    }

    try {
        return await getDjvuPageSizesForViewing(djvuPath, pageCount, {
            signal,
            memoryAdmissionTimeoutMs: null,
        });
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (signal.aborted) {
            throw signal.reason instanceof Error ? signal.reason : createAbortError('DjVu conversion canceled');
        }
        logger.debug('Failed to read display sizes for converted DjVu pages', { jobId, error: getErrorMessage(error) });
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

    if (error instanceof Error && 'code' in error && error.code === 'too-large') {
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
        result = await job.scratch.using('djvu-export-', async () => {
            const pageCount = await getDjvuPageCount(djvuPath, { signal: job.signal });
            const selectedPages = resolveDjvuPrintPages(options.pageNumbers, pageCount);
            if (selectedPages && selectedPages.length === 0) {
                return {
                    success: false,
                    jobId,
                    error: 'No printable DjVu pages selected',
                };
            }

            const convertedPdfPath = finalPdfPath;
            await convertDjvuPagesToPdf(
                djvuPath,
                convertedPdfPath,
                {
                    pdfStrategy: options.pdfStrategy === 'direct' ? 'direct' : 'compact-djvu-aware',
                    subsample: options.subsample ?? 1,
                    ...(selectedPages ? { pageNumbers: selectedPages } : {}),
                    preserveBookmarks: false,
                    reportSourceText: false,
                },
                job.signal,
                (percent) => sendProgress({ jobId, phase: 'converting', percent }),
            );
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
                                      context.sender.send(PLATFORM_FEATURE_TRANSPORTS.documentPdf.members.onNativePrintDialogOpened.event, {
                                          requestId: progressScope.requestId,
                                      });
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
            await assertDjvuExportDiskSpace(djvuPath, normalizedOutputPath);
            const source = await readDjvuSourceRevision(djvuPath);
            const report = await convertDjvuPagesToPdf(
                djvuPath,
                tempPdfPath,
                {
                    pdfStrategy: options.pdfStrategy ?? 'direct',
                    subsample: options.subsample ?? 1,
                    preserveBookmarks: options.preserveBookmarks !== false,
                    reportSourceText: true,
                },
                job.signal,
                (percent) => sendProgress({ jobId, phase: 'converting', percent }),
            );
            throwIfCanceled(job.signal);
            const pageSizes = await getDjvuConversionPageSizes(jobId, djvuPath, report.pageCount, job.signal);
            sendProgress({
                jobId,
                phase: 'optimizing' as const,
                percent: DJVU_OPTIMIZE_PROGRESS_PERCENT,
            });
            await optimizeGeneratedPdfForInteraction(tempPdfPath, { signal: job.signal });
            throwIfCanceled(job.signal);
            if ((await readDjvuSourceRevision(djvuPath)).revision !== source.revision) {
                throw new Error('DjVu source changed during conversion');
            }
            await replaceFileAtomically(tempPdfPath, normalizedOutputPath, job.signal);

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
                ...(report.sourceTextNotPreserved ? { notice: 'source-text-not-preserved' as const } : {}),
            };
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
    const jobIds = [...activeNativeJobCancels.keys()];

    if (jobIds.length > 0) {
        logger.info('Canceling active and queued DjVu conversion jobs during shutdown', { jobCount: jobIds.length });
        for (const jobId of jobIds) {
            activeNativeJobCancels.get(jobId)?.('DjVu conversion canceled during shutdown');
        }
    }

    // Each canceled job removes its export scratch as it settles; quitting
    // before then would leave the directory behind.
    const jobSettlements = jobIds.map((jobId) => activeDjvuJobSettled.get(jobId));
    activeNativeJobCancels.clear();

    await Promise.allSettled(jobSettlements);
    shutdownDjvuEnginePool();
}
