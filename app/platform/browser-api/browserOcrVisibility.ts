import {loadBrowserPdfjsDocument} from '@app/platform/browser-api/loadBrowserPdfjsDocument';
import {getPdfPageWithAbort} from '@app/platform/browser-api/pdfjsAbort';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {getErrorMessage} from '@app/utils/error';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import type {IPdfOcrPageTextVisibility, TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import {probePdfjsPageTextAndBoxes} from '@ocr-core/paintedTextBoxes';
import {OCR_TEXT_PROBE_UNAVAILABLE} from '@ocr-core/selectOcrPagesByExistingText';

/** Bounded window size for browser visibility requests so large selections stay bounded and partial results are retained. */
export const BROWSER_OCR_VISIBILITY_BATCH_PAGES = 256;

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
): Promise<{
    visibility: Map<number, IPdfOcrPageTextVisibility>;
    warning?: string;
}> {
    const uniquePages = [...new Set(pageNumbers)];
    const visibility = new Map<number, IPdfOcrPageTextVisibility>();
    let warning: string | undefined;
    for (let offset = 0; offset < uniquePages.length; offset += BROWSER_OCR_VISIBILITY_BATCH_PAGES) {
        throwIfAborted(signal);
        const batchPages = uniquePages.slice(offset, offset + BROWSER_OCR_VISIBILITY_BATCH_PAGES);
        try {
            const report = await runBrowserPageOpsWorkerRequest(
                'ocrTextVisibility',
                {
                    source,
                    pages: batchPages,
                    withEvbOcrText: false,
                },
                {
                    signal,
                    admissionPriority: 'batch',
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
    return warning === undefined ? {visibility} : {visibility, warning};
}

/**
 * Opens a zero-copy PDF.js view over `source` with marked EVB OCR streams
 * omitted on `pageNumbers` via an incremental append so repeat runs can probe
 * painted text boxes directly without prior EVB text interfering.
 */
export async function openBrowserEvbStrippedPdf(
    source: Blob,
    pageNumbers: readonly number[],
    signal: AbortSignal,
): Promise<IPdfDocument | null> {
    const uniquePages = [...new Set(pageNumbers)];
    if (uniquePages.length === 0) {
        return null;
    }
    throwIfAborted(signal);
    try {
        const report = await runBrowserPageOpsWorkerRequest(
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
        return await loadBrowserPdfjsDocument(strippedBlob, {signal});
    } catch {
        throwIfAborted(signal);
        return null;
    }
}

export function isRepeatHybridVisibility(pageVisibility: IPdfOcrPageTextVisibility | undefined): boolean {
    return pageVisibility?.evbOcrLayer === true && pageVisibility.paintedText && pageVisibility.unsupported === null;
}

/**
 * Opens an EVB-stripped PDF.js view when any page in `pages` is a repeat hybrid
 * page (`evbOcrLayer && paintedText`), returning `null` otherwise or on failure.
 */
export async function openBrowserEvbStrippedPdfForPages(
    source: Blob,
    pages: readonly {pageNumber: number}[],
    visibility: ReadonlyMap<number, IPdfOcrPageTextVisibility>,
    signal: AbortSignal,
): Promise<IPdfDocument | null> {
    const repeatPages = pages.filter((page) => isRepeatHybridVisibility(visibility.get(page.pageNumber))).map((page) => page.pageNumber);
    return repeatPages.length > 0 ? openBrowserEvbStrippedPdf(source, repeatPages, signal) : null;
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
        return (await awaitWithAbort(probePdfjsPageTextAndBoxes(strippedPage, OCR_TEXT_PROBE_UNAVAILABLE), signal)).boxes;
    } catch {
        throwIfAborted(signal);
        return undefined;
    } finally {
        strippedPage?.cleanup();
    }
}
