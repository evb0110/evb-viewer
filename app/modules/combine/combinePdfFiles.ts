import type { IDocumentsBatchProgress, TOpenFileResult } from '@contracts/electronApiDocuments';
import type { TPageOpsLossKey } from '@contracts/electronApiPageOps';
import { getDocumentPickerCapability, getDocumentWorkingCopyCapability } from '@app/utils/platformDocuments';
import { getErrorMessage } from '@app/utils/error';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getFailureReceipt, type IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { findSerializableErrorEnvelope } from '@contracts/serializableError';
import { DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA } from '@contracts/documentOpenErrors';
import { hasNativeErrorCode, NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';

export type TCombinePdfErrorCode = 'canceled' | 'invalid-input' | 'limit' | 'unsupported' | 'open-failed';

export class CombinePdfError extends Error {
    public readonly code: TCombinePdfErrorCode;
    public readonly failure: IFailureReceipt | undefined;

    public constructor(
        code: TCombinePdfErrorCode,
        options?: {
            cause?: unknown;
            failure?: IFailureReceipt;
        },
    ) {
        super(`PDF combine failed (${code})`, options);
        this.name = 'CombinePdfError';
        this.code = code;
        this.failure = options?.failure;
    }
}

function getCombineAbortReason(signal: AbortSignal): Error {
    return signal.reason instanceof Error ? signal.reason : new DOMException('PDF combine was canceled.', 'AbortError');
}

function throwIfCombineAborted(signal?: AbortSignal): void {
    if (signal?.aborted) {
        throw getCombineAbortReason(signal);
    }
}

function classifyCombineError(error: unknown, signal?: AbortSignal): TCombinePdfErrorCode {
    if (signal?.aborted) {
        return 'canceled';
    }
    // The browser engine's request ceiling is a limit of the inputs, not a fault.
    if (findSerializableErrorEnvelope(error, DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA)?.code === 'browser-byte-limit') {
        return 'limit';
    }
    const envelope = findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA);
    const code = envelope?.code ?? (hasNativeErrorCode(error) ? error.code : undefined);
    switch (code) {
        case 'too-large':
            return 'limit';
        case 'unsupported-filter':
            return 'unsupported';
        case 'corrupt-xref':
        case 'damaged-image':
        case 'no-pages':
        case 'invalid-request':
            return 'invalid-input';
        case undefined:
        case 'encrypted':
        case 'needs-password':
        case 'io':
        case 'timeout':
        case 'panic':
        case 'native-failure':
            return 'open-failed';
    }
}

interface ICombinePdfInputFile {
    file: File;
}

export interface ICombinePdfCapabilities {
    supportedExtensions: readonly string[];
}

const COMBINE_PDF_EXTENSIONS = [
    '.pdf',
    '.djvu',
    '.djv',
    '.png',
    '.jpg',
    '.jpeg',
    '.jp2',
    '.tif',
    '.tiff',
    '.bmp',
    '.webp',
    '.gif',
] as const;

// Neither platform has a renderer count or byte ceiling: desktop's native
// writer admits the paths it is given, and the browser's combine checks its
// inputs against the request its engine can take.
export function getCombinePdfCapabilities(): ICombinePdfCapabilities {
    return { supportedExtensions: COMBINE_PDF_EXTENSIONS };
}

export function isCombineCancellationSupported() {
    return true;
}

function assertCombineInputsWithinCapabilities(options: ICombinePdfFilesOptions) {
    if (options.files.length === 0) {
        throw new CombinePdfError('limit');
    }
    if (options.files.some(({ file }) => file.size <= 0)) {
        throw new CombinePdfError('invalid-input');
    }
}

export interface ICombinePdfFilesOptions {
    files: readonly ICombinePdfInputFile[];
    outputName: string;
    openErrorMessage: string;
    onProgress?: (progress: IDocumentsBatchProgress) => void;
    onLosses?: (losses: readonly TPageOpsLossKey[]) => void;
    signal?: AbortSignal;
    matchImagePageWidths?: boolean;
}

function emitCompleteProgress(options: ICombinePdfFilesOptions, previousProgress?: IDocumentsBatchProgress | null) {
    options.onProgress?.({
        processed: options.files.length,
        total: options.files.length,
        percent: 100,
        elapsedMs: previousProgress?.elapsedMs ?? 0,
        estimatedRemainingMs: null,
    });
}

function toMonotonicInProgress(next: IDocumentsBatchProgress, previous: IDocumentsBatchProgress | null) {
    return {
        ...next,
        processed: Math.max(previous?.processed ?? 0, next.processed),
        percent: Math.min(95, Math.max(previous?.percent ?? 0, next.percent)),
        elapsedMs: Math.max(previous?.elapsedMs ?? 0, next.elapsedMs),
    };
}

async function combineBrowserFiles(options: ICombinePdfFilesOptions): Promise<TOpenFileResult> {
    let latestProgress: IDocumentsBatchProgress | null = null;
    const documentPicker = getDocumentPickerCapability();
    if (!documentPicker.createCombinedPdfWorkingCopyFromFiles) {
        throw new Error(options.openErrorMessage);
    }

    let losses: readonly TPageOpsLossKey[] | undefined;
    const captureLosses = (next: readonly TPageOpsLossKey[]) => {
        losses = next;
    };
    const workingPath = await documentPicker.createCombinedPdfWorkingCopyFromFiles(
        options.files.map((entry) => entry.file),
        options.outputName,
        {
            onProgress: (nextProgress) => {
                latestProgress = toMonotonicInProgress(nextProgress, latestProgress);
                options.onProgress?.(latestProgress);
            },
            ...(options.onLosses ? { onLosses: captureLosses } : {}),
            ...(options.signal ? { signal: options.signal } : {}),
            ...(options.matchImagePageWidths ? { matchImagePageWidths: true } : {}),
        },
    );
    if (options.signal?.aborted) {
        await getDocumentWorkingCopyCapability()
            .cleanupFile(workingPath)
            .catch(() => undefined);
        throw getCombineAbortReason(options.signal);
    }
    emitCompleteProgress(options, latestProgress);
    if (losses) {
        options.onLosses?.(losses);
    }
    return {
        kind: 'pdf',
        workingPath,
        originalPath: workingPath,
        isGenerated: true,
    };
}

export async function combinePdfFiles(options: ICombinePdfFilesOptions): Promise<TOpenFileResult> {
    assertCombineInputsWithinCapabilities(options);
    throwIfCombineAborted(options.signal);
    try {
        return await combineBrowserFiles(options);
    } catch (error) {
        if (error instanceof CombinePdfError) {
            throw error;
        }
        const code = classifyCombineError(error, options.signal);
        if (code === 'canceled' || code === 'invalid-input' || code === 'limit' || code === 'unsupported') {
            throw new CombinePdfError(code, { cause: error });
        }
        const failure =
            getFailureReceipt(error) ??
            BrowserLogger.error(
                'pdf-combine',
                'PDF combine operation failed',
                {
                    code,
                    detail: getErrorMessage(error),
                },
                { code: 'RENDERER_PDF_COMBINE_OPERATION_FAILED' },
            );
        throw new CombinePdfError(code, {
            cause: error,
            failure,
        });
    }
}
