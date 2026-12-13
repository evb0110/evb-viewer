import { realpathSync } from 'node:fs';
import { resolve } from 'node:path';
import { BrowserWindow, type WebContents } from 'electron';
import { prepareLanguageModelsForJob } from '@electron/features/ocr/main/prepareLanguageModelsForJob.modelPrep';
import { ensureTessdataModels } from '@electron/features/ocr/languageModels';
import { createOcrQueueFailure, type IOcrQueueStartResult } from '@electron/features/ocr/main/createOcrQueueFailure';
import type { TOcrPdfPageSelection, TWorkerLog } from '@electron/features/ocr/pipeline/types';
import { runOcrJob } from '@electron/features/ocr/pipeline/runOcrJob';
import { resolveOcrPipelinePaths } from '@electron/features/ocr/main/paths';
import { runOcrEngine, shutdownOcrEnginePool } from '@electron/features/ocr/main/ocrEnginePool';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';
import type {
    IOcrCancelResult,
    IOcrCompleteResult,
    IOcrErrorEnvelope,
    IOcrProgress,
    IOcrModelDownloadProgress,
    IOcrSearchablePdfOptions,
    TOcrTextSupersessionPolicy,
} from '@contracts/electronApiOcr';
import { OCR_COMPLETE_EVENT_CHANNEL, OCR_ERROR_ENVELOPE_SCHEMA, OCR_PROGRESS_EVENT_CHANNEL } from '@contracts/electronApiOcr';
import { parseRequestId, requireJobId, requireRequestId, type TRequestId } from '@contracts/shared';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import * as v from 'valibot';
import { runDetached } from '@electron/utils/runDetached';
import { getWorkingCopyBackingEntry, getWorkingCopyRevision } from '@electron/file-access/documentStore';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';
import { removeOcrResultArtifacts } from '@electron/features/ocr/main/removeOcrResultArtifacts';
import {
    createMainJobRegistry,
    type TMainJobErrorKind,
    type TMainJobSnapshot,
    type TMainJobTerminalSnapshot,
} from '@electron/operation-lifecycle/createMainJobRegistry';
import { buildOcrErrorEnvelope } from '@electron/features/ocr/contracts';
import { getOcrPageSelectionCount } from '@ocr-core/ocrPageSelection';
import type { IOcrEventMap } from '@contracts/ocrPlatformFeature';

const log = createLogger('ocr-ipc');
const pipelineLog: TWorkerLog = (level, message, data) => {
    if (level === 'error') {
        log.error(message, { code: 'MAIN_OCR_OPERATION_FAILED' }, data);
    } else {
        log[level](message, data);
    }
};

function getJobWindow(webContentsId: number) {
    return BrowserWindow.getAllWindows().find((window) => window.webContents.id === webContentsId);
}

function logOcrEventSendFailure(channel: string) {
    return (err: unknown) => log.debug('Failed to send IPC message', { channel, error: getErrorMessage(err) });
}

const OCR_TERMINAL_EVENT_RETENTION_MS = 30_000;
/** A finished result waits this long to be applied; then its files go. */
const OCR_TERMINAL_RECORD_RETENTION_MS = 60 * 60 * 1_000;

interface IOcrRegistryProgress extends IOcrProgress {
    projection: {
        supersessionPolicy: TOcrTextSupersessionPolicy;
        replaceAllAcknowledged: boolean;
    };
}

/** Everything the renderer needs to hear about a job that ended without a PDF. */
interface IOcrJobError extends IOcrErrorEnvelope {
    errors: string[];
    diagnostics?: IOcrCompleteResult['diagnostics'];
    omittedCount?: number;
}

interface IOcrJobOutcome {
    result: IOcrCompleteResult;
    /** Canonical document spelling, so a later apply or discard matches by content. */
    documentKey: string;
    /** The searchable PDF waiting to replace the working copy. */
    staged: {
        pdfPath: string;
        pathKey: string;
        resultSha256: string;
        sourceDocumentRevisionToken: TDocumentRevisionToken;
    } | null;
}

type TOcrJobSnapshot = TMainJobSnapshot<IOcrRegistryProgress, IOcrJobOutcome, IOcrJobError>;
type TOcrTerminalSnapshot = TMainJobTerminalSnapshot<IOcrRegistryProgress, IOcrJobOutcome, IOcrJobError>;
type TOcrCompletedSnapshot = Extract<TOcrJobSnapshot, { status: 'completed' }>;

class OcrJobFailure extends Error {
    readonly failure: IOcrJobError;

    constructor(failure: IOcrJobError) {
        super(failure.message);
        this.name = 'OcrJobFailure';
        this.failure = failure;
    }
}

interface IOcrManagerContext {
    sender: Pick<WebContents, 'id' | 'isDestroyed' | 'once' | 'on' | 'removeListener'>;
    senderId: number;
}

function toOcrActor(context: IOcrManagerContext) {
    return { sender: context.sender as WebContents };
}

function canonicalPathKey(path: string) {
    const resolved = resolve(path.trim());
    try {
        return realpathSync(resolved);
    } catch {
        return resolved;
    }
}

function isOcrErrorEnvelope(cause: unknown): cause is IOcrErrorEnvelope {
    return v.safeParse(OCR_ERROR_ENVELOPE_SCHEMA, cause, { abortEarly: true }).success;
}

function createOcrJobError(
    envelope: IOcrErrorEnvelope,
    errors: string[],
    diagnostics?: IOcrCompleteResult['diagnostics'],
    omittedCount?: number,
): IOcrJobError {
    return {
        ...envelope,
        errors,
        ...(diagnostics === undefined ? {} : { diagnostics }),
        ...(omittedCount === undefined ? {} : { omittedCount }),
    };
}

function toOcrJobError(cause: unknown, kind: TMainJobErrorKind): IOcrJobError {
    if (cause instanceof OcrJobFailure) {
        return cause.failure;
    }
    if (kind === 'canceled') {
        const message = 'OCR job was cancelled';
        return createOcrJobError(buildOcrErrorEnvelope('OCR_INTERNAL_ERROR', message, { details: getErrorMessage(cause) }), [message]);
    }
    const envelope = isOcrErrorEnvelope(cause)
        ? cause
        : buildOcrErrorEnvelope(
              kind === 'duplicate-job-id' ? 'OCR_QUEUE_BACKPRESSURE' : 'OCR_INTERNAL_ERROR',
              getErrorMessage(cause) || 'OCR job failed',
              { retryable: kind === 'duplicate-job-id' },
          );
    return createOcrJobError(envelope, [envelope.message]);
}

function toPublicOcrProgress(progress: IOcrRegistryProgress): IOcrProgress {
    const { projection: _projection, ...publicProgress } = progress;
    return publicProgress;
}

function toCompleteResult(snapshot: TOcrTerminalSnapshot): IOcrCompleteResult {
    if (snapshot.status === 'completed') {
        return snapshot.result.result;
    }
    const { errors, diagnostics, omittedCount, ...errorEnvelope } = snapshot.error;
    return {
        requestId: requireRequestId(snapshot.jobId),
        success: false,
        errors,
        ...(diagnostics === undefined ? {} : { diagnostics }),
        ...(omittedCount === undefined ? {} : { omittedCount }),
        errorEnvelope,
    };
}

function removeResultFiles(snapshot: TOcrJobSnapshot) {
    if (snapshot.status !== 'completed' || !snapshot.result.staged) {
        return Promise.resolve(true);
    }
    return removeOcrResultArtifacts(snapshot.result.staged.pdfPath, log);
}

const ocrJobs = createMainJobRegistry<IOcrRegistryProgress, IOcrJobOutcome, IOcrJobError>({
    retention: {
        eventReplayTtlMs: OCR_TERMINAL_EVENT_RETENTION_MS,
        terminalRecordTtlMs: OCR_TERMINAL_RECORD_RETENTION_MS,
    },
    progress: {
        channel: OCR_PROGRESS_EVENT_CHANNEL,
        getEventKey: (progress) => progress.requestId,
        send: (sender, _channel, progress) => {
            sendPlatformEvent<IOcrEventMap, typeof OCR_PROGRESS_EVENT_CHANNEL>(
                getJobWindow(sender.id),
                OCR_PROGRESS_EVENT_CHANNEL,
                toPublicOcrProgress(progress),
                logOcrEventSendFailure(OCR_PROGRESS_EVENT_CHANNEL),
            );
        },
    },
    toError: toOcrJobError,
    terminalProgress: {
        completed: (latest) => ({
            ...latest,
            processedCount: latest.totalPages,
            phaseProgress: 100,
            status: 'success',
        }),
        canceled: (latest, error) => ({
            ...latest,
            status: 'canceled',
            error: error.message,
        }),
        failed: (latest, error) => ({
            ...latest,
            status: 'failed',
            error: error.message,
        }),
    },
    onEvict: (snapshot) =>
        runDetached(() => removeResultFiles(snapshot), {
            label: `remove unapplied OCR result ${snapshot.jobId}`,
            logger: log,
        }),
});

function getFirstRequestedPage(pages: TOcrPdfPageSelection) {
    if (Array.isArray(pages)) {
        return pages[0]?.pageNumber ?? 0;
    }
    switch (pages.kind) {
        case 'all':
            return 1;
        case 'range':
            return pages.firstPage;
        case 'ranges':
            return pages.ranges[0]?.firstPage ?? 0;
        case 'pages':
            return pages.pages[0]?.pageNumber ?? 0;
    }
}

export async function handleOcrCreateSearchablePdfAsync(
    context: IOcrManagerContext,
    sourcePdfPath: string,
    pages: TOcrPdfPageSelection,
    requestId: TRequestId,
    options: IOcrSearchablePdfOptions = {},
    cancellation?: AbortSignal,
): Promise<IOcrQueueStartResult> {
    log.debug('OCR requested', {
        sourcePdfPath,
        pageCount: getOcrPageSelectionCount(pages),
        requestId,
        dpi: options.renderDpi ?? 'default',
        profile: options.qualityProfile ?? 'balanced',
        preprocessing: options.preprocessingMode ?? 'off',
    });
    if (context.sender.isDestroyed()) {
        return createOcrQueueFailure(requestId, 'Renderer disconnected before OCR request could be queued');
    }
    try {
        const documentRevision = await getWorkingCopyRevision(sourcePdfPath, context.senderId);
        // A cancel that arrived while the revision was read has no job to stop yet.
        if (cancellation?.aborted) {
            return createOcrQueueFailure(requestId, 'OCR job was cancelled before it started');
        }
        const projection = {
            supersessionPolicy: options.supersessionPolicy ?? 'missing-only',
            replaceAllAcknowledged: options.replaceAllAcknowledged === true,
        };
        // The renderer learns that the job started once its selected pages'
        // language models are ready, or once it found no page that needs
        // them. A job that ends before then, failed or canceled, reports
        // through this result rather than through a completion event.
        const started = Promise.withResolvers<IOcrQueueStartResult>();
        const markStarted = () =>
            started.resolve({
                started: true,
                jobId: requireJobId(requestId),
            });
        const handle = ocrJobs.start({
            jobId: requestId,
            owner: toOcrActor(context),
            operation: {
                kind: 'abortable-work',
                // The document, not the file it reads, so closing the document stops the job.
                workingCopyPath: documentRevision.documentRef,
                keepsAppAwake: true,
            },
            ownerLifecycle: {
                destroyed: 'detach',
                renderProcessGone: 'detach',
                mainFrameNavigation: 'detach',
            },
            initialProgress: {
                requestId,
                currentPage: getFirstRequestedPage(pages),
                processedCount: 0,
                totalPages: getOcrPageSelectionCount(pages),
                phase: 'pdf-prep',
                projection,
            },
            run: async (registry) => {
                const onModelDownloadProgress = (modelDownload: IOcrModelDownloadProgress) => {
                    const latest = ocrJobs.get(requestId, toOcrActor(context))?.progress;
                    if (latest) {
                        registry.publish({
                            ...latest,
                            phase: 'model-prep',
                            phaseProgress: undefined,
                            modelDownload,
                        });
                    }
                };
                const prepareLanguageModels = async (languages: readonly string[], signal: AbortSignal) => {
                    await prepareLanguageModelsForJob(languages, signal, onModelDownloadProgress);
                    markStarted();
                };
                const result = await runOcrJob({
                    jobId: requestId,
                    sourcePdfPath,
                    documentRevision,
                    pages,
                    options,
                    paths: resolveOcrPipelinePaths(),
                    runEngine: (request, engineSignal) => runOcrEngine(request, engineSignal, `ocr:${requestId}`),
                    engineChargesBroker: true,
                    prepareLanguageModels,
                    prepareEarlyPrintModels: (codes, signal) =>
                        ensureTessdataModels(codes, {
                            signal,
                            onProgress: onModelDownloadProgress,
                        }),
                    signal: registry.signal,
                    log: pipelineLog,
                    publish: (progress) =>
                        registry.publish({
                            requestId,
                            ...progress,
                            projection,
                        }),
                });
                // A run that wrote nothing without an error, such as one that read
                // every page without words, completes; its diagnostics say why.
                // A failed run that never got its models, such as a model
                // download or a text probe that failed, fails its start instead.
                if (!result.success && result.outcome === undefined && (result.errors.length > 0 || result.errorEnvelope !== undefined)) {
                    throw new OcrJobFailure(
                        createOcrJobError(
                            result.errorEnvelope ??
                                buildOcrErrorEnvelope('OCR_INTERNAL_ERROR', result.errors[0] ?? 'OCR failed without an error message'),
                            result.errors,
                            result.diagnostics,
                            result.omittedCount,
                        ),
                    );
                }
                // A job whose pages all kept their text never installed a model.
                markStarted();
                const outcome = {
                    result: result.success
                        ? {
                              ...result,
                              requestId,
                              pdfPath: result.pdfPath as TDocumentRef,
                          }
                        : {
                              ...result,
                              requestId,
                          },
                    documentKey: canonicalPathKey(documentRevision.documentRef),
                    staged: result.success
                        ? {
                              pdfPath: result.pdfPath,
                              pathKey: canonicalPathKey(result.pdfPath),
                              resultSha256: result.resultSha256,
                              sourceDocumentRevisionToken: result.sourceDocumentRevisionToken,
                          }
                        : null,
                };
                if (result.success && registry.signal.aborted) {
                    await removeOcrResultArtifacts(result.pdfPath, log);
                }
                if (!registry.terminal.complete(outcome) && result.success) {
                    await removeOcrResultArtifacts(result.pdfPath, log);
                }
                return outcome;
            },
        });
        void handle.terminal.then(async (snapshot) => {
            // A job that ended before it started reports how it ended through
            // its start result: its own failure, such as a text probe or model
            // download that failed, or its cancellation.
            started.resolve(
                snapshot.status === 'failed'
                    ? createOcrQueueFailure(requestId, snapshot.error.message, snapshot.error.code)
                    : createOcrQueueFailure(requestId, 'OCR job was cancelled before it started'),
            );
            if ((await started.promise).started) {
                sendPlatformEvent<IOcrEventMap, typeof OCR_COMPLETE_EVENT_CHANNEL>(
                    getJobWindow(context.senderId),
                    OCR_COMPLETE_EVENT_CHANNEL,
                    toCompleteResult(snapshot),
                    logOcrEventSendFailure(OCR_COMPLETE_EVENT_CHANNEL),
                );
            }
        });
        return await started.promise;
    } catch (error) {
        const message = getErrorMessage(error);
        log.error(
            'Failed to start OCR job',
            {
                code: 'MAIN_OCR_OPERATION_FAILED',
                cause: error,
            },
            { message },
        );
        return createOcrQueueFailure(requestId, message, isOcrErrorEnvelope(error) ? error.code : 'OCR_INTERNAL_ERROR');
    }
}

type TStagedOcrResult = NonNullable<IOcrJobOutcome['staged']>;

function findStagedResults(predicate: (staged: TStagedOcrResult, snapshot: TOcrCompletedSnapshot) => boolean) {
    return ocrJobs
        .list()
        .filter(
            (snapshot): snapshot is TOcrCompletedSnapshot =>
                snapshot.status === 'completed' && snapshot.result.staged !== null && predicate(snapshot.result.staged, snapshot),
        );
}

/**
 * The completed OCR job whose staged PDF may replace this working copy at
 * this revision. Any owner of the document may apply it: its tab can have
 * moved to another window since the job started.
 */
export function findOcrResultForDocument(pdfPath: string, documentRef: TDocumentRef, sourceDocumentRevisionToken: TDocumentRevisionToken) {
    const pathKey = canonicalPathKey(pdfPath);
    const documentKey = canonicalPathKey(documentRef);
    const [snapshot] = findStagedResults(
        (staged, candidate) =>
            staged.pathKey === pathKey &&
            candidate.result.documentKey === documentKey &&
            staged.sourceDocumentRevisionToken === sourceDocumentRevisionToken,
    );
    return snapshot?.result.staged
        ? {
              requestId: requireRequestId(snapshot.jobId),
              resultSha256: snapshot.result.staged.resultSha256,
          }
        : null;
}

export async function discardOcrResultsForDocument(documentRef: TDocumentRef) {
    const documentKey = canonicalPathKey(documentRef);
    await Promise.all(findStagedResults((_staged, snapshot) => snapshot.result.documentKey === documentKey).map(removeResultFiles));
}

export async function handleOcrAcknowledgeResultFile(
    context: IOcrManagerContext,
    requestIdPayload: unknown,
    pdfPathPayload?: unknown,
    documentRefPayload?: unknown,
    sourceDocumentRevisionTokenPayload?: unknown,
): Promise<{
    cleaned: boolean;
    error?: string;
}> {
    const requestId = typeof requestIdPayload === 'string' ? parseRequestId(requestIdPayload) : null;
    if (requestId === null) {
        return {
            cleaned: false,
            error: 'requestId must be a non-empty string',
        };
    }
    const documentRef = documentRefPayload === undefined ? undefined : parseDocumentRef(documentRefPayload);
    const sourceDocumentRevisionToken =
        sourceDocumentRevisionTokenPayload === undefined ? undefined : parseDocumentRevisionToken(sourceDocumentRevisionTokenPayload);
    if (documentRefPayload !== undefined && documentRef === null) {
        return {
            cleaned: false,
            error: 'documentRef must be an absolute document path',
        };
    }
    if (sourceDocumentRevisionTokenPayload !== undefined && sourceDocumentRevisionToken === null) {
        return {
            cleaned: false,
            error: 'sourceDocumentRevisionToken must be a non-empty string',
        };
    }
    if (documentRef && sourceDocumentRevisionToken && !getWorkingCopyBackingEntry(documentRef, context.senderId)) {
        return {
            cleaned: false,
            error: 'Document owner is not authorized to discard this OCR result',
        };
    }
    // The job's own renderer, or the current owner of its document.
    const owned = ocrJobs.get(requestId, toOcrActor(context));
    const snapshot =
        owned?.status === 'completed' && owned.result.staged
            ? owned
            : documentRef && sourceDocumentRevisionToken
              ? findStagedResults(
                    (staged, candidate) =>
                        candidate.jobId === requestId &&
                        candidate.result.documentKey === canonicalPathKey(documentRef) &&
                        staged.sourceDocumentRevisionToken === sourceDocumentRevisionToken,
                )[0]
              : undefined;
    if (!snapshot?.result.staged) {
        return {
            cleaned: false,
            error: `No pending OCR result file for requestId "${requestId}"`,
        };
    }
    if (
        typeof pdfPathPayload === 'string' &&
        pdfPathPayload.trim().length > 0 &&
        canonicalPathKey(pdfPathPayload) !== snapshot.result.staged.pathKey
    ) {
        return {
            cleaned: false,
            error: 'Acknowledged OCR result path does not match pending result path',
        };
    }
    if (!(await removeResultFiles(snapshot))) {
        return {
            cleaned: false,
            error: 'Failed to delete pending OCR result file',
        };
    }
    return { cleaned: true };
}

export function handleOcrCancel(context: IOcrManagerContext, requestId: TRequestId): IOcrCancelResult {
    log.info('Cancel requested', { requestId });
    if (ocrJobs.cancel(requestId, toOcrActor(context), 'explicit cancel request')) {
        return { canceled: true };
    }
    return {
        canceled: false,
        reason: 'not-found',
    };
}

export function cancelOcrJobsForWorkingCopy(workingCopyPath: string, reason: string) {
    const pathKey = normalizePathForLookup(workingCopyPath) || workingCopyPath;
    return ocrJobs.cancelWhere(
        (snapshot) =>
            snapshot.workingCopyPath !== undefined &&
            (normalizePathForLookup(snapshot.workingCopyPath) || snapshot.workingCopyPath) === pathKey,
        reason,
    );
}

/** Stops running jobs after repeated failures; finished results stay applicable. */
export function recoverOcrJobManager() {
    ocrJobs.cancelWhere(() => true, 'OCR job manager recovery');
    return Promise.resolve();
}

export async function shutdownOcrJobManager() {
    await ocrJobs.dispose();
    shutdownOcrEnginePool();
}

export function subscribeManagedOcrProgress(context: IOcrManagerContext) {
    return ocrJobs.subscribeOwner(toOcrActor(context));
}
