import {loadBrowserPdfDocument} from '@app/platform/browser-api/loadBrowserPdfDocument';
import {getPdfPageWithAbort} from '@app/platform/browser-api/pdfPageAbort';
import * as pageOpsWorkerClient from '@app/platform/browser-api/browserPageOpsWorkerClient';
import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {getErrorMessage} from '@app/utils/error';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import type {IPdfOcrPageTextVisibility, TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import {probePdfPageTextAndBoxes} from '@ocr-core/paintedTextBoxes';

/** Bounded window size for browser visibility requests so large selections stay bounded and partial results are retained. */
export const BROWSER_OCR_VISIBILITY_BATCH_PAGES = 256;

let nextBrowserOcrVisibilitySessionId = 1;

/** Allocates a unique positive session ID for job-scoped OCR visibility inspection. */
export function allocateBrowserOcrVisibilitySessionId(): number {
    const id = nextBrowserOcrVisibilitySessionId;
    nextBrowserOcrVisibilitySessionId += 1;
    return id;
}

/** Closes a job-scoped OCR visibility session on any worker holding it. */
export function closeBrowserOcrVisibilitySession(sessionId: number): void {
    try {
        if (
            'closeBrowserOcrVisibilitySession' in pageOpsWorkerClient &&
            typeof pageOpsWorkerClient.closeBrowserOcrVisibilitySession === 'function'
        ) {
            pageOpsWorkerClient.closeBrowserOcrVisibilitySession(sessionId);
        }
    } catch {
        // Partial module mocks in unit tests may omit optional session-close helpers.
    }
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new DOMException('OCR was canceled', 'AbortError');
    }
}

function decodeBase64Bytes(encoded: string): Uint8Array {
    if (encoded.length === 0) {
        return new Uint8Array(0);
    }
    const binary = atob(encoded);
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
        bytes[index] = binary.charCodeAt(index);
    }
    return bytes;
}

/**
 * Inspects existing-text visibility for `pageNumbers` in bounded windows,
 * retaining results from every successful window.
 */
export async function readBrowserOcrVisibility(
    source: Blob,
    pageNumbers: readonly number[],
    signal: AbortSignal,
    sessionId?: number,
): Promise<{
    visibility: Map<number, IPdfOcrPageTextVisibility>;
    warning?: string;
}> {
    const uniquePages = [...new Set(pageNumbers)];
    const visibility = new Map<number, IPdfOcrPageTextVisibility>();
    let warning: string | undefined;
    const ownedSessionId = sessionId === undefined ? allocateBrowserOcrVisibilitySessionId() : undefined;
    const effectiveSessionId = sessionId ?? ownedSessionId!;
    try {
        for (let offset = 0; offset < uniquePages.length; offset += BROWSER_OCR_VISIBILITY_BATCH_PAGES) {
            throwIfAborted(signal);
            const batchPages = uniquePages.slice(offset, offset + BROWSER_OCR_VISIBILITY_BATCH_PAGES);
            try {
                const report = await pageOpsWorkerClient.runBrowserPageOpsWorkerRequest(
                    'ocrTextVisibility',
                    {
                        source,
                        pages: batchPages,
                        withEvbOcrText: false,
                    },
                    {
                        signal,
                        admissionPriority: 'batch',
                        ocrVisibilitySessionId: effectiveSessionId,
                    },
                );
                if (isBrowserPageOpsWasmFailure(report)) {
                    warning ??= `Existing-text inspection was unavailable: ${report.error.message}`;
                    continue;
                }
                for (const page of report.pages) {
                    visibility.set(page.pageNumber, page);
                }
            } catch (error) {
                throwIfAborted(signal);
                warning ??= `Existing-text inspection was unavailable: ${getErrorMessage(error)}`;
            }
        }
    } finally {
        if (ownedSessionId !== undefined) {
            closeBrowserOcrVisibilitySession(ownedSessionId);
        }
    }
    return warning === undefined ? {visibility} : {visibility, warning};
}

/**
 * Opens a zero-copy PDF view over `source` with marked EVB OCR streams
 * omitted on `pageNumbers` via an incremental append so repeat runs can probe
 * painted text boxes directly without prior EVB text interfering.
 */
export async function openBrowserEvbStrippedPdf(
    source: Blob,
    pageNumbers: readonly number[],
    signal: AbortSignal,
    sessionId?: number,
): Promise<IPdfDocument | null> {
    const uniquePages = [...new Set(pageNumbers)];
    if (uniquePages.length === 0) {
        return null;
    }
    throwIfAborted(signal);
    try {
        const report = await pageOpsWorkerClient.runBrowserPageOpsWorkerRequest(
            'ocrTextVisibility',
            {
                source,
                pages: uniquePages,
                withEvbOcrText: false,
                stripEvbOcrIncrement: true,
            },
            {
                signal,
                admissionPriority: 'batch',
                ...(sessionId === undefined ? {} : {ocrVisibilitySessionId: sessionId}),
            },
        );
        if (isBrowserPageOpsWasmFailure(report) || report.stripIncrementBase64 === undefined) {
            return null;
        }
        const incrementBytes = decodeBase64Bytes(report.stripIncrementBase64);
        if (incrementBytes.byteLength === 0) {
            return null;
        }
        const strippedBlob = new Blob([source, incrementBytes as BlobPart], {type: 'application/pdf'});
        return await loadBrowserPdfDocument(strippedBlob, {signal});
    } catch {
        throwIfAborted(signal);
        return null;
    }
}

export function isRepeatHybridVisibility(pageVisibility: IPdfOcrPageTextVisibility | undefined): boolean {
    return pageVisibility?.evbOcrLayer === true && pageVisibility.paintedText && pageVisibility.unsupported === null;
}

/**
 * Opens an EVB-stripped PDF view when any page in `pages` is a repeat hybrid
 * page (`evbOcrLayer && paintedText`), returning `null` otherwise or on failure.
 */
export async function openBrowserEvbStrippedPdfForPages(
    source: Blob,
    pages: readonly {pageNumber: number}[],
    visibility: ReadonlyMap<number, IPdfOcrPageTextVisibility>,
    signal: AbortSignal,
    sessionId?: number,
): Promise<IPdfDocument | null> {
    const repeatPages = pages.filter((page) => isRepeatHybridVisibility(visibility.get(page.pageNumber))).map((page) => page.pageNumber);
    return repeatPages.length > 0 ? openBrowserEvbStrippedPdf(source, repeatPages, signal, sessionId) : null;
}

/**
 * Resolves painted-text boxes for `pageNumber`: fresh pages reuse `fallbackBoxes`
 * from their initial probe, while repeat hybrid pages read from `strippedPdf`
 * so prior EVB text cannot obscure overlapping painted folios.
 */
export async function resolveBrowserPagePaintedBoxes(
    pageVisibility: IPdfOcrPageTextVisibility | undefined,
    strippedPdf: IPdfDocument | null,
    pageNumber: number,
    fallbackBoxes: TPdfOcrNormalizedBox[] | undefined,
    signal: AbortSignal,
): Promise<TPdfOcrNormalizedBox[] | undefined> {
    if (!isRepeatHybridVisibility(pageVisibility)) {
        return fallbackBoxes;
    }
    if (strippedPdf === null) {
        return undefined;
    }
    let strippedPage: IPdfPage | null = null;
    try {
        strippedPage = await getPdfPageWithAbort(strippedPdf, pageNumber, signal);
        return (await awaitWithAbort(probePdfPageTextAndBoxes(strippedPage, ''), signal)).boxes;
    } catch {
        throwIfAborted(signal);
        return undefined;
    } finally {
        strippedPage?.cleanup();
    }
}
