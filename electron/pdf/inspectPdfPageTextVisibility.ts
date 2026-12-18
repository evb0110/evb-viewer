import { stat } from 'node:fs/promises';
import { getUnprovenNativeTerminationDetail, hasNativeErrorCode, type TNativeErrorCode } from '@contracts/nativeErrors';
import { decodePdfOcrTextVisibilityReport, type IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import { runDesktopEngine } from '@electron/engine';
import { isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';

const OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES = 256;
const DOCUMENT_FAILURE = /qpdf (?:structure|structural|object)|Failed to parse PDF structure/u;
const DOCUMENT_FAILURE_CODES: ReadonlySet<TNativeErrorCode> = new Set(['encrypted', 'needs-password', 'corrupt-xref']);
const PERSISTENT_DOCUMENT_FAILURE = /qpdf (?:structure|structural|object)\b.*\b(?:exceeds|overflow)\b/u;
const PERSISTENT_DOCUMENT_FAILURE_CODES: ReadonlySet<TNativeErrorCode> = new Set(['encrypted', 'needs-password']);
const UNREADABLE_DOCUMENTS_REMEMBERED = 8;
const unreadableDocuments = new Map<string, string>();

async function readDocumentIdentity(pdfPath: string) {
    const fileStat = await stat(pdfPath, { bigint: true }).catch(() => null);
    return fileStat ? `${pdfPath}\0${fileStat.dev}:${fileStat.ino}:${fileStat.size}:${fileStat.mtimeNs}:${fileStat.ctimeNs}` : null;
}

export type TOcrPdfTextVisibilityAnalysis =
    | {
          status: 'available';
          visibility: Map<number, IPdfOcrPageTextVisibility>;
      }
    | {
          status: 'degraded';
          reason: 'native-tool-unavailable' | 'native-tool-failed' | 'document-unreadable';
          message: string;
          visibility: Map<number, IPdfOcrPageTextVisibility>;
      };

export interface IPdfPageTextVisibilitySession {
    inspectPages(pageNumbers: readonly number[], signal?: AbortSignal): Promise<TOcrPdfTextVisibilityAnalysis>;
    close(): Promise<void>;
}

/**
 * Opens a visibility inspection session for multi-window reads of one PDF.
 * Each window runs statelessly through the warm desktop document engine.
 */
export function openPdfPageTextVisibilitySession(input: {
    pdfPath: string;
    pdfPageOpsBinary?: string | undefined;
    withEvbOcrText?: boolean;
    reuseSession?: boolean;
}): IPdfPageTextVisibilitySession {
    return {
        inspectPages(pageNumbers, signal) {
            return inspectPdfPageTextVisibilityBatch({
                pdfPath: input.pdfPath,
                pageNumbers,
                ...(signal === undefined ? {} : { signal }),
                ...(input.withEvbOcrText === undefined ? {} : { withEvbOcrText: input.withEvbOcrText }),
            });
        },
        async close() {
            // Engine requests are stateless (session ID 0); nothing to close.
        },
    };
}

/**
 * Reads the existing text of the requested pages with the scan the OCR writer
 * replaces text through, in bounded page windows.
 */
export async function inspectPdfPageTextVisibility(input: {
    pdfPath: string;
    pageNumbers: readonly number[];
    pdfPageOpsBinary?: string | undefined;
    signal?: AbortSignal;
    withEvbOcrText?: boolean;
}): Promise<TOcrPdfTextVisibilityAnalysis> {
    const uniquePages = [...new Set(input.pageNumbers)];
    if (input.withEvbOcrText === true || uniquePages.length <= OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES) {
        return inspectPdfPageTextVisibilityBatch({
            pdfPath: input.pdfPath,
            pageNumbers: uniquePages,
            ...(input.signal === undefined ? {} : { signal: input.signal }),
            ...(input.withEvbOcrText === undefined ? {} : { withEvbOcrText: input.withEvbOcrText }),
        });
    }
    const visibility = new Map<number, IPdfOcrPageTextVisibility>();
    let firstDegraded: Extract<TOcrPdfTextVisibilityAnalysis, { status: 'degraded' }> | null = null;
    for (let offset = 0; offset < uniquePages.length; offset += OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES) {
        const batchPages = uniquePages.slice(offset, offset + OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES);
        const batch = await inspectPdfPageTextVisibilityBatch({
            pdfPath: input.pdfPath,
            pageNumbers: batchPages,
            ...(input.signal === undefined ? {} : { signal: input.signal }),
        });
        for (const [pageNumber, pageVisibility] of batch.visibility) {
            visibility.set(pageNumber, pageVisibility);
        }
        if (batch.status === 'degraded') {
            firstDegraded ??= batch;
            if (batch.reason === 'document-unreadable' || batch.reason === 'native-tool-unavailable') {
                break;
            }
        }
    }
    if (firstDegraded !== null) {
        return {
            status: 'degraded',
            reason: firstDegraded.reason,
            message: firstDegraded.message,
            visibility,
        };
    }
    return {
        status: 'available',
        visibility,
    };
}

/**
 * Produces the incremental PDF append bytes that omit marked EVB OCR streams
 * from `pageNumbers` so repeat OCR runs can probe painted text boxes directly
 * without copying the source PDF. Returns `null` when unavailable or failed.
 */
export async function readEvbOcrStripIncrement(input: {
    pdfPath: string;
    pageNumbers: readonly number[];
    pdfPageOpsBinary?: string | undefined;
    signal?: AbortSignal;
}): Promise<Uint8Array | null> {
    const uniquePages = [...new Set(input.pageNumbers)];
    if (uniquePages.length === 0) {
        return null;
    }
    try {
        const { report: engineReport } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextVisibility',
                    afterPage: 0,
                    pages: uniquePages,
                    payload: 'strip-evb-ocr-increment',
                },
            },
            [input.pdfPath],
            { signal: input.signal },
        );
        const report = decodePdfOcrTextVisibilityReport(engineReport.data);
        if (report.stripIncrementBase64 === undefined) {
            return null;
        }
        return Uint8Array.from(Buffer.from(report.stripIncrementBase64, 'base64'));
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined || isAbortError(error) || input.signal?.aborted) {
            throw error;
        }
        return null;
    }
}

async function inspectPdfPageTextVisibilityBatch(input: {
    pdfPath: string;
    pageNumbers: readonly number[];
    signal?: AbortSignal;
    withEvbOcrText?: boolean;
}): Promise<TOcrPdfTextVisibilityAnalysis> {
    if (input.pageNumbers.length === 0) {
        return {
            status: 'available',
            visibility: new Map(),
        };
    }
    const identity = await readDocumentIdentity(input.pdfPath);
    const knownFailure = identity === null ? undefined : unreadableDocuments.get(identity);
    if (knownFailure !== undefined) {
        return {
            status: 'degraded',
            reason: 'document-unreadable',
            message: knownFailure,
            visibility: new Map(),
        };
    }
    try {
        const { report: engineReport } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextVisibility',
                    afterPage: 0,
                    pages: [...new Set(input.pageNumbers)],
                    ...(input.withEvbOcrText === true ? { payload: 'with-evb-ocr-text' } : {}),
                },
            },
            [input.pdfPath],
            { signal: input.signal },
        );
        const report = decodePdfOcrTextVisibilityReport(engineReport.data);
        return {
            status: 'available',
            visibility: new Map(report.pages.map((page) => [page.pageNumber, page])),
        };
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined || isAbortError(error) || input.signal?.aborted) {
            throw error;
        }
        const message = `Existing OCR layers could not be inspected: ${getErrorMessage(error)}`;
        const documentUnreadable =
            (hasNativeErrorCode(error) && DOCUMENT_FAILURE_CODES.has(error.code)) || DOCUMENT_FAILURE.test(getErrorMessage(error));
        const persistent =
            (hasNativeErrorCode(error) && PERSISTENT_DOCUMENT_FAILURE_CODES.has(error.code)) ||
            PERSISTENT_DOCUMENT_FAILURE.test(getErrorMessage(error));
        if (persistent && identity !== null) {
            unreadableDocuments.delete(identity);
            unreadableDocuments.set(identity, message);
            for (const oldest of unreadableDocuments.keys()) {
                if (unreadableDocuments.size <= UNREADABLE_DOCUMENTS_REMEMBERED) {
                    break;
                }
                unreadableDocuments.delete(oldest);
            }
        }
        return {
            status: 'degraded',
            reason: documentUnreadable ? 'document-unreadable' : 'native-tool-failed',
            message,
            visibility: new Map(),
        };
    }
}
