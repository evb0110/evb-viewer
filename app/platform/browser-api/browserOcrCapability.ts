import { storeEngineResult, type IEngineHold } from '@contracts/engine';
import { assertNever } from '@contracts/assertNever';
import type {
    IOcrCompleteResult,
    IOcrDiagnostic,
    IOcrErrorEnvelope,
    IOcrJobStartResult,
    IOcrProgress,
    IOcrSearchablePdfOptions,
    TOcrErrorCode,
    TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import { isAbortError } from '@contracts/isAbortError';
import { getOcrPageSelectionCount } from '@contracts/ocrJob';
import type { IOcrCapability } from '@contracts/ocrPlatformFeature';
import {
    AVAILABLE_OCR_LANGUAGES,
    getEarlyPrintModelCodes,
    type IOcrLanguage,
    type TOcrModelCode,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';
import { createJobId, type TRequestId } from '@contracts/shared';
import { isBrowserLegacyDocumentRef, requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { createEpochMs } from '@contracts/timestamps';
import { normalizeOcrPageSelection, normalizeOcrSearchablePdfOptions, OcrPayloadValidationError } from '@contracts/ocrRequestValidation';
import { hasCachedOcrModel } from '@app/platform/browser-api/browserOcrModels';
import type { TBrowserOcrStagedOutput } from '@app/platform/browser-api/browserOcrJob';
import { onBrowserWorkingCopyClose } from '@app/platform/browser-api/browserWorkingCopyClose';
import { canUseBrowserOcr, findBrowserOcrUnsupportedReason } from '@app/utils/browserOcrSupport';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { getErrorMessage } from '@app/utils/error';
import { markSearchablePdf } from '@app/utils/managedDocuments';
import { isStorageQuotaError } from '@app/utils/storageQuotaError';

export { canUseBrowserOcr };

type TProgressListener = (progress: IOcrProgress) => void;
type TCompleteListener = (result: IOcrCompleteResult) => void;

interface IBrowserOcrStagedResult {
    requestId: TRequestId;
    /** Unique per-result receipt returned as `pdfPath`, binding apply and ack to this exact staged output. */
    resultRef: TDocumentRef;
    sourceRef: TDocumentRef;
    stage: TBrowserOcrStagedOutput;
    sourceRevisionToken: TDocumentRevisionToken;
    /** Kept until the result is in the document; a failure to apply it leaves it with the host, which delivers it again. */
    hold?: IEngineHold | undefined;
    committed?: boolean;
    discarding?: Promise<void>;
}

const progressListeners = new Set<TProgressListener>();
const completeListeners = new Set<TCompleteListener>();
// OCR jobs and document text catalog reads, which a caller cancels by request id, as on desktop.
const activeRequests = new Map<TRequestId, AbortController>();
// Per-document admission guard while a job is running; `stagedResults` continues the guard through apply/ack.
const activeJobsByDocument = new Map<TDocumentRef, { requestId: TRequestId; close: AbortController; hasFinishedPage: boolean }>();
// Results waiting to be applied, indexed by owning document (each record also carries its unique receipt).
const stagedResults = new Map<TDocumentRef, IBrowserOcrStagedResult>();

function createOcrResultReceiptRef(sourceRef: TDocumentRef, stage: TBrowserOcrStagedOutput): TDocumentRef {
    const token = stage.kind === 'append' ? stage.lease : stage.stagedRef;
    return requireDocumentRef(`${sourceRef}#ocr-result=${encodeURIComponent(token)}`);
}

async function releaseStagedOutput(sourceRef: TDocumentRef, stage: TBrowserOcrStagedOutput) {
    switch (stage.kind) {
        case 'append':
            await browserDocumentStore.discardAppend(sourceRef, stage.lease);
            return;
        case 'document':
            await browserDocumentStore.remove(stage.stagedRef);
            return;
        default:
            return assertNever(stage);
    }
}

/** The workspace localizes these codes; the message stays the code so the user sees only that text. */
const LOCALIZED_BROWSER_ERROR_CODES = new Set<TOcrErrorCode>([
    'OCR_BROWSER_UNSUPPORTED',
    'OCR_MODEL_DOWNLOAD_FAILED',
    'OCR_STORAGE_QUOTA_EXCEEDED',
]);

function errorEnvelope(code: TOcrErrorCode, message: string, retryable = false): IOcrErrorEnvelope {
    return {
        code,
        message: LOCALIZED_BROWSER_ERROR_CODES.has(code) ? code : message,
        retryable,
        details: { timestamp: createEpochMs() },
    };
}

function refusedStart(code: TOcrErrorCode, message: string, retryable = false): IOcrJobStartResult {
    return {
        started: false,
        jobId: createJobId('ocr-refused'),
        installed: [],
        error: message,
        errors: [message],
        errorEnvelope: errorEnvelope(code, message, retryable),
    };
}

function emitProgress(progress: IOcrProgress) {
    for (const listener of progressListeners) {
        listener(progress);
    }
}

function emitComplete(result: IOcrCompleteResult) {
    for (const listener of completeListeners) {
        listener(result);
    }
}

/** Validates the request with the desktop's rules; the engine expands its pages once the document bounds them. */
function prepareRequest(selection: unknown, renderDpiOrOptions: unknown) {
    return {
        selection: normalizeOcrPageSelection(selection),
        options: normalizeOcrSearchablePdfOptions(renderDpiOrOptions),
    };
}

/**
 * Ends a staged result: its staged output goes unless a commit took it. `failed`: it was wanted but is not in the
 * document, so the host that kept it delivers it again as a document of its own.
 */
async function endStagedResult(ref: TDocumentRef, { failed }: { failed: boolean }) {
    const staged = stagedResults.get(ref);
    if (!staged) {
        return;
    }
    if (staged.discarding) {
        await staged.discarding;
        return;
    }
    const discarding = (async () => {
        try {
            await releaseStagedOutput(ref, staged.stage);
        } finally {
            if (failed && !staged.committed) {
                staged.hold?.keep();
            } else {
                await staged.hold?.release(staged.committed ? { stored: ref } : 'discard');
            }
            if (stagedResults.get(ref) === staged) {
                stagedResults.delete(ref);
            }
        }
    })();
    staged.discarding = discarding;
    await discarding;
}

onBrowserWorkingCopyClose(async (ref) => {
    const activeJob = activeJobsByDocument.get(ref);
    if (activeJob !== undefined) {
        activeJob.close.abort(new DOMException('OCR was canceled', 'AbortError'));
        activeRequests.get(activeJob.requestId)?.abort(activeJob.close.signal.reason);
    }
    await endStagedResult(ref, { failed: false }).catch(() => undefined);
});

function nothingWrittenResult(
    requestId: TRequestId,
    outcome: {
        targeted: boolean;
        errors: string[];
        diagnostics: IOcrDiagnostic[];
        omittedCount: number;
    },
): IOcrCompleteResult {
    // The engine reports an empty page as information; it still explains why nothing was written.
    const warned = outcome.diagnostics.some(
        (diagnostic) => diagnostic.severity === 'warning' || diagnostic.code === 'OCR_NO_TEXT_RECOGNIZED',
    );
    const omittedReport = outcome.omittedCount > 0 ? { omittedCount: outcome.omittedCount } : {};
    if (!outcome.targeted && outcome.errors.length === 0 && !warned) {
        return {
            requestId,
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: outcome.diagnostics,
            ...omittedReport,
        };
    }
    return {
        requestId,
        success: false,
        errors: outcome.errors.length > 0 || warned ? outcome.errors : ['No page was recognized'],
        ...(outcome.diagnostics.length > 0 ? { diagnostics: outcome.diagnostics } : {}),
        ...omittedReport,
    };
}

function classifyBrowserOcrErrorCode(error: unknown): TOcrErrorCode {
    if (error instanceof OcrPayloadValidationError) {
        return error.code;
    }
    if (error instanceof Error && 'code' in error) {
        const code = error.code;
        if (
            error.name === 'BrowserOcrJobError' &&
            (code === 'OCR_BROWSER_UNSUPPORTED' || code === 'OCR_MODEL_DOWNLOAD_FAILED' || code === 'OCR_STORAGE_QUOTA_EXCEEDED')
        ) {
            return code;
        }
        if (code === 'storage-full' || code === 'OCR_STORAGE_QUOTA_EXCEEDED') {
            return 'OCR_STORAGE_QUOTA_EXCEEDED';
        }
        if (code === 'OCR_DOCUMENT_TOO_LARGE') {
            return 'OCR_DOCUMENT_TOO_LARGE';
        }
        if (code === 'invalid-request') {
            return 'OCR_INVALID_PAYLOAD';
        }
    }
    if (isStorageQuotaError(error)) {
        return 'OCR_STORAGE_QUOTA_EXCEEDED';
    }
    return 'OCR_INTERNAL_ERROR';
}

async function runJob(
    requestId: TRequestId,
    sourceRef: TDocumentRef,
    selection: TOcrSearchablePdfPages,
    options: IOcrSearchablePdfOptions,
    controller: AbortController,
    activeJob: { requestId: TRequestId; close: AbortController; hasFinishedPage: boolean },
) {
    const counts = {
        processedCount: 0,
        totalPages: getOcrPageSelectionCount(selection),
    };
    let terminal: IOcrCompleteResult;
    try {
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');
        const outcome = await runBrowserOcrJob({
            sourceRef,
            selection,
            options,
            signal: controller.signal,
            closeSignal: activeJob.close.signal,
            onFinishedPage: () => {
                activeJob.hasFinishedPage = true;
            },
            emit: (progress) => {
                counts.processedCount = progress.processedCount;
                counts.totalPages = progress.totalPages;
                emitProgress({
                    requestId,
                    ...progress,
                });
            },
        });
        if (outcome.kind === 'nothing-written') {
            terminal = nothingWrittenResult(requestId, outcome);
        } else {
            if ((controller.signal.aborted && !outcome.stopped) || activeJob.close.signal.aborted) {
                await releaseStagedOutput(sourceRef, outcome.stage).catch(() => undefined);
                await outcome.hold?.release('discard');
                (activeJob.close.signal.aborted ? activeJob.close.signal : controller.signal).throwIfAborted();
            }
            // `createSearchablePdf` admits no run while the document has a result.
            const resultRef = createOcrResultReceiptRef(sourceRef, outcome.stage);
            stagedResults.set(sourceRef, {
                requestId,
                resultRef,
                sourceRef,
                stage: outcome.stage,
                sourceRevisionToken: outcome.sourceRevisionToken,
                hold: outcome.hold,
            });
            terminal = {
                requestId,
                success: true,
                pdfPath: resultRef,
                sourceDocumentRevisionToken: outcome.sourceRevisionToken,
                resultSha256: outcome.sha256,
                requiresCleanupAck: true,
                errors: outcome.errors,
                ...(outcome.stopped ? { stopped: outcome.stopped } : {}),
                ...(outcome.diagnostics.length > 0 ? { diagnostics: outcome.diagnostics } : {}),
                ...(outcome.omittedCount > 0 ? { omittedCount: outcome.omittedCount } : {}),
            };
        }
    } catch (error) {
        const canceled = controller.signal.aborted || isAbortError(error);
        const message = canceled ? 'OCR was canceled' : getErrorMessage(error);
        const code = classifyBrowserOcrErrorCode(error);
        terminal = {
            requestId,
            success: false,
            errors: [message],
            ...(canceled ? {} : { errorEnvelope: errorEnvelope(code, message, code === 'OCR_MODEL_DOWNLOAD_FAILED') }),
        };
    } finally {
        activeRequests.delete(requestId);
        if (activeJobsByDocument.get(sourceRef)?.requestId === requestId) {
            activeJobsByDocument.delete(sourceRef);
        }
    }
    emitProgress({
        requestId,
        currentPage: 0,
        ...counts,
        status: terminal.success ? 'success' : controller.signal.aborted ? 'canceled' : 'failed',
    });
    emitComplete(terminal);
}

/** Runs a text catalog read that `cancel(requestId)` stops, when the caller gave a request id. */
async function readCatalog<T>(requestId: TRequestId | undefined, read: (signal: AbortSignal) => Promise<T>): Promise<T> {
    const controller = new AbortController();
    if (requestId === undefined) {
        return read(controller.signal);
    }
    if (activeRequests.has(requestId)) {
        throw new Error('A request with this id is already running');
    }
    activeRequests.set(requestId, controller);
    try {
        return await read(controller.signal);
    } finally {
        activeRequests.delete(requestId);
    }
}

async function applyStagedOutput(
    workingCopyPath: TDocumentRef,
    stage: TBrowserOcrStagedOutput,
    expectedDocumentRevisionToken: TDocumentRevisionToken,
) {
    switch (stage.kind) {
        case 'append':
            await browserDocumentStore.commitAppend(workingCopyPath, expectedDocumentRevisionToken, stage.lease, {
                ocrApplied: true,
            });
            break;
        case 'document': {
            const output = await browserDocumentStore.readableBlob(stage.stagedRef);
            await browserDocumentStore.write(workingCopyPath, output, { expectedDocumentRevisionToken });
            markSearchablePdf(workingCopyPath, true);
            break;
        }
        default:
            return assertNever(stage);
    }
}

/**
 * Applies a completed OCR result to the document it was recognized from,
 * verifying that the document is still at the revision OCR read.
 */
export async function commitBrowserOcrResult(
    workingCopyPath: TDocumentRef,
    resultPath: TDocumentRef,
    expectedDocumentRevisionToken: TDocumentRevisionToken | undefined,
) {
    const staged = stagedResults.get(workingCopyPath);
    if (!staged || staged.resultRef !== resultPath || staged.discarding !== undefined || staged.committed === true) {
        throw new Error('The OCR result does not belong to this document');
    }
    if (expectedDocumentRevisionToken === undefined || expectedDocumentRevisionToken !== staged.sourceRevisionToken) {
        throw new Error('The document changed after OCR read it');
    }
    await storeEngineResult(staged.hold, undefined, () => applyStagedOutput(workingCopyPath, staged.stage, expectedDocumentRevisionToken));
    staged.committed = true;
    await staged.hold?.release({ stored: workingCopyPath });

    return true;
}

export const browserOcrCapability: IOcrCapability = {
    cancel(requestId) {
        const controller = activeRequests.get(requestId);
        if (!controller) {
            return Promise.resolve({
                canceled: false,
                reason: 'not-found',
            });
        }
        const stopping = [...activeJobsByDocument.values()].some(
            (entry) => entry.requestId === requestId && entry.hasFinishedPage && !entry.close.signal.aborted,
        );
        controller.abort(new DOMException('OCR was canceled', 'AbortError'));
        return Promise.resolve({ canceled: true, ...(stopping ? { stopping: true } : {}) });
    },
    async getLanguages() {
        if (findBrowserOcrUnsupportedReason() !== null) {
            return [];
        }
        const cached = new Map<TOcrModelCode, Promise<boolean>>();
        const stateOf = async (models: readonly TOcrModelCode[]) => {
            const present = await Promise.all(
                models.map((code) => {
                    let check = cached.get(code);
                    if (!check) {
                        check = hasCachedOcrModel(code).catch(() => false);
                        cached.set(code, check);
                    }
                    return check;
                }),
            );
            return present.every(Boolean) ? ('installed' as const) : ('missing' as const);
        };
        return Promise.all(
            AVAILABLE_OCR_LANGUAGES.map(async (language): Promise<IOcrLanguage> => {
                const earlyPrintModels = getEarlyPrintModelCodes(language.code);
                return {
                    code: language.code,
                    script: language.script,
                    direction: language.direction,
                    modelState: await stateOf(withOcrModelSublanguages([language.code])),
                    ...(earlyPrintModels.length > 0 ? { earlyPrintModelState: await stateOf(earlyPrintModels) } : {}),
                };
            }),
        );
    },
    resolveDocumentTextCatalog(workingCopyPath, documentRevision, pageCount?: number, requestId?: TRequestId) {
        return readCatalog(requestId, async (signal) => {
            const { readBrowserDocumentTextSnapshot } = await import('@app/platform/browser-api/browserOcrTextCatalog');
            return readBrowserDocumentTextSnapshot(workingCopyPath, documentRevision, pageCount, signal);
        });
    },
    resolveDocumentTextCatalogWindow(workingCopyPath, documentRevision, firstPage, lastPage, pageCount = lastPage, requestId?: TRequestId) {
        return readCatalog(requestId, async (signal) => {
            const { readBrowserDocumentTextWindow } = await import('@app/platform/browser-api/browserOcrTextCatalog');
            return readBrowserDocumentTextWindow(
                workingCopyPath,
                documentRevision,
                {
                    firstPage,
                    lastPage,
                    pageCount,
                },
                signal,
            );
        });
    },
    async acknowledgeResultFile(
        requestId,
        pdfPath?: TDocumentRef,
        documentRef?: TDocumentRef,
        _sourceDocumentRevisionToken?: TDocumentRevisionToken,
    ) {
        const staged =
            pdfPath === undefined
                ? undefined
                : documentRef !== undefined
                  ? stagedResults.get(documentRef)
                  : [...stagedResults.values()].find((entry) => entry.resultRef === pdfPath);
        if (
            pdfPath === undefined ||
            staged === undefined ||
            staged.resultRef !== pdfPath ||
            staged.discarding !== undefined ||
            staged.requestId !== requestId ||
            (documentRef !== undefined && staged.sourceRef !== documentRef)
        ) {
            return { cleaned: false };
        }
        // Only the caller that applies a result names its document; one released without it came after a cancellation.
        await endStagedResult(staged.sourceRef, { failed: documentRef !== undefined });
        return { cleaned: true };
    },
    createSearchablePdf(sourcePdfPath, selection, requestId, renderDpiOrOptions?: number | IOcrSearchablePdfOptions) {
        const unsupported = findBrowserOcrUnsupportedReason();
        if (unsupported !== null) {
            return Promise.resolve(refusedStart('OCR_BROWSER_UNSUPPORTED', unsupported));
        }
        if (!isBrowserLegacyDocumentRef(sourcePdfPath)) {
            return Promise.resolve(refusedStart('OCR_INVALID_PAYLOAD', 'OCR needs a document opened in this browser workspace'));
        }
        if (activeRequests.has(requestId)) {
            return Promise.resolve(refusedStart('OCR_INVALID_PAYLOAD', 'A request with this id is already running'));
        }
        if (activeJobsByDocument.has(sourcePdfPath) || stagedResults.has(sourcePdfPath)) {
            return Promise.resolve(refusedStart('OCR_QUEUE_BACKPRESSURE', 'An OCR job is already running for this document', true));
        }
        let request: ReturnType<typeof prepareRequest>;
        try {
            request = prepareRequest(selection, renderDpiOrOptions);
        } catch (error) {
            return Promise.resolve(refusedStart('OCR_INVALID_PAYLOAD', getErrorMessage(error)));
        }
        const controller = new AbortController();
        const activeJob = { requestId, close: new AbortController(), hasFinishedPage: false };
        activeRequests.set(requestId, controller);
        activeJobsByDocument.set(sourcePdfPath, activeJob);
        void runJob(requestId, sourcePdfPath, request.selection, request.options, controller, activeJob);
        return Promise.resolve({
            started: true,
            jobId: createJobId('browser-ocr'),
            installed: [],
        });
    },
    onProgress(listener) {
        progressListeners.add(listener);
        return () => progressListeners.delete(listener);
    },
    onComplete(listener) {
        completeListeners.add(listener);
        return () => completeListeners.delete(listener);
    },
};
