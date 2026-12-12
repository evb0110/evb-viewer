import {getHeapStatistics} from 'node:v8';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {isWasmIntegrityError} from '@node-runtime/verifiedWasmLoader';
import {formatExistingTextProbeFailure} from '@ocr-core/ocrPageSelection';
import {probePdfPageTextAndBoxes} from '@ocr-core/paintedTextBoxes';
import {readPdfPageText, type IPdfPageTextSource, type TPdfPageTextPurpose, type TPdfPageTextResult} from '@pdf-core/pdfPageText';
import type {IPageText} from '@electron/features/search/pageText';
import {
    isRustPdfViewerCompatibilityError,
    openRustPdfViewerDocument,
    PDF_SOURCE_CHANGED_ERROR_MESSAGE,
    type IRustPdfViewerDocument,
    type IRustPdfViewerPage,
    type RustPdfViewerCompatibilityError,
} from '@electron/features/search/rustPdfViewerSource';

const PDF_TEXT_CLEANUP_HEAP_RATIO = 0.5;
const PDF_TEXT_CLEANUP_EXTERNAL_MEMORY_BYTES = 64 * 1024 * 1024;
const PDF_TEXT_MIN_PAGES_BETWEEN_CLEANUPS = 8;

export interface IPdfTextMemoryStats {
    readonly used_heap_size: number;
    readonly heap_size_limit: number;
    readonly external_memory: number;
}

function isMemoryPressureHigh(stats: IPdfTextMemoryStats): boolean {
    return (
        stats.used_heap_size > stats.heap_size_limit * PDF_TEXT_CLEANUP_HEAP_RATIO ||
        stats.external_memory > PDF_TEXT_CLEANUP_EXTERNAL_MEMORY_BYTES
    );
}

export interface IPdfPageRange {
    firstPage?: number;
    lastPage?: number;
}

function throwIfAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

export type TExtractPdfPageTextPurpose = Exclude<TPdfPageTextPurpose, 'ocr-probe'>;

export interface IExtractPdfPageTextsOptions {
    visiblePageOnly?: boolean | undefined;
    purpose?: TExtractPdfPageTextPurpose | undefined;
    /** Optional sparse 1-based page numbers to read instead of every page in `range`. */
    pageNumbers?: readonly number[] | undefined;
    /** Optional single-page UTF-8 byte ceiling enforced while streaming page text. */
    maxPageBytes?: number | undefined;
    /** Optional aggregate UTF-8 byte ceiling across all emitted pages in one request. */
    maxBatchBytes?: number | undefined;
    /** Optional aggregate UTF-8 byte ceiling across the document; crossing emits a terminal `overBudget` record. */
    maxTotalTextBytes?: number | undefined;
    /** Optional explicit path to staged `evb-pdf-page-ops.wasm`. */
    pageOpsWasmPath?: string | undefined;
    /** Optional expected file identity witness for `evb-pdf-page-ops.wasm`. */
    pageOpsWasmIdentity?: string | undefined;
    /** Optional expected SHA-256 hex digest for `evb-pdf-page-ops.wasm`. */
    pageOpsWasmSha256?: string | undefined;
    /** Optional heap/external memory reader for deterministic memory-pressure policy tests. */
    readMemoryStats?: (() => IPdfTextMemoryStats) | undefined;
}

export interface IExtractPdfPageTextsResult {
    /** True when extraction stopped before emitting a valid next page to stay within `maxBatchBytes` or worker memory pressure bounds. */
    readonly batchLimitReached: boolean;
    /** First unemitted requested page number when `batchLimitReached` is true. */
    readonly nextPage?: number;
}

function resolveRequestedPageNumbers(range: IPdfPageRange, numPages: number, sparsePageNumbers: readonly number[] | undefined): number[] {
    if (sparsePageNumbers !== undefined && sparsePageNumbers.length > 0) {
        return Array.from(new Set(sparsePageNumbers.filter((page) => Number.isInteger(page) && page >= 1 && page <= numPages))).sort(
            (left, right) => left - right,
        );
    }
    const firstPage = Math.max(1, range.firstPage ?? 1);
    const lastPage = Math.min(range.lastPage ?? numPages, numPages);
    const pages: number[] = [];
    for (let pageNumber = firstPage; pageNumber <= lastPage; pageNumber += 1) {
        pages.push(pageNumber);
    }
    return pages;
}

function wrapPageWithCompatibilityCapture(
    page: IRustPdfViewerPage,
    onCompatibilityError: (error: RustPdfViewerCompatibilityError) => void,
): IPdfPageTextSource {
    return {
        view: page.view,
        async getTextContent(textOptions) {
            try {
                return await page.getTextContent(textOptions);
            } catch (error) {
                if (isRustPdfViewerCompatibilityError(error)) {
                    onCompatibilityError(error);
                }
                throw error;
            }
        },
        async getStructTree() {
            return page.getStructTree();
        },
    };
}

/**
 * Reads the PDF text layer page by page through the shared `readPdfPageText`
 * owner (`'catalog'` or `'visible-search'`) backed directly by verified Rust
 * `evb-pdf-page-ops.wasm` op54 (`readViewerData`) range queries. Each page is
 * released before the next, with document-level `doc.cleanup()` and clean
 * continuation retirement triggered by V8 heap/external/WASM memory pressure
 * and optional per-page and batch UTF-8 output byte ceilings.
 */
export async function extractPdfPageTexts(
    pdfPath: string,
    range: IPdfPageRange,
    onPage: (page: IPageText) => void,
    signal?: AbortSignal,
    options: IExtractPdfPageTextsOptions = {},
): Promise<IExtractPdfPageTextsResult> {
    throwIfAborted(signal);
    const purpose: TExtractPdfPageTextPurpose = options.purpose ?? 'visible-search';
    const doc: IRustPdfViewerDocument = await openRustPdfViewerDocument({
        pdfPath,
        wasmPath: options.pageOpsWasmPath,
        expectedWasmIdentity: options.pageOpsWasmIdentity,
        expectedWasmSha256: options.pageOpsWasmSha256,
        signal,
    });
    const readMemoryStats =
        options.readMemoryStats ??
        (() => {
            const stats = getHeapStatistics();
            return {
                used_heap_size: stats.used_heap_size,
                heap_size_limit: stats.heap_size_limit,
                external_memory: Math.max(stats.external_memory, doc.memoryBytes()),
            };
        });
    try {
        const requestedPages = resolveRequestedPageNumbers(range, doc.numPages, options.pageNumbers);
        let batchBytes = 0;
        let emittedCount = 0;
        let lastCleanupEmittedCount: number | null = null;
        for (let index = 0; index < requestedPages.length; index += 1) {
            const pageNumber = requestedPages[index]!;
            throwIfAborted(signal);
            const remainingBatchBytes = options.maxBatchBytes === undefined ? undefined : Math.max(0, options.maxBatchBytes - batchBytes);
            if (remainingBatchBytes === 0 && emittedCount > 0) {
                return {
                    batchLimitReached: true,
                    nextPage: pageNumber,
                };
            }
            // Always permit the first page of a batch up to `maxPageBytes` so a valid page
            // larger than `maxBatchBytes` still occupies its own batch instead of failing `overBudget`.
            // Keep `maxTotalTextBytes` on normalized output below so hyphenation/whitespace
            // normalization cannot prematurely truncate text that fits within the document budget.
            const cappedByBatch =
                emittedCount > 0 &&
                remainingBatchBytes !== undefined &&
                (options.maxPageBytes === undefined || remainingBatchBytes < options.maxPageBytes);
            const effectiveMaxBytes = cappedByBatch ? remainingBatchBytes : options.maxPageBytes;
            const page = await doc.getPage(pageNumber);
            let compatibilityError: RustPdfViewerCompatibilityError | null = null;
            let result: TPdfPageTextResult;
            try {
                const source = wrapPageWithCompatibilityCapture(page, (error) => {
                    compatibilityError = error;
                });
                result = await readPdfPageText(source, {
                    purpose,
                    ...(effectiveMaxBytes === undefined ? {} : {maxOutputBytes: effectiveMaxBytes}),
                    ...(signal === undefined ? {} : {signal}),
                });
            } finally {
                page.cleanup();
            }
            if (result.status === 'unavailable') {
                if (result.reason === 'output-budget-exceeded') {
                    if (emittedCount > 0 && cappedByBatch) {
                        // This page hit the batch transport cap rather than `maxPageBytes`;
                        // stop cleanly so the parent can resume from `pageNumber` in a fresh batch.
                        return {
                            batchLimitReached: true,
                            nextPage: pageNumber,
                        };
                    }
                    onPage({
                        pageNumber,
                        text: '',
                        overBudget: true,
                    });
                    return {batchLimitReached: false};
                }
                if (compatibilityError !== null) {
                    throw compatibilityError;
                }
                throw new Error(result.message);
            }
            const pageBytes = Buffer.byteLength(result.text, 'utf8');
            if (
                (options.maxPageBytes !== undefined && pageBytes > options.maxPageBytes) ||
                (options.maxTotalTextBytes !== undefined && batchBytes + pageBytes > options.maxTotalTextBytes)
            ) {
                onPage({
                    pageNumber,
                    text: '',
                    overBudget: true,
                });
                return {batchLimitReached: false};
            }
            if (emittedCount > 0 && options.maxBatchBytes !== undefined && batchBytes + pageBytes > options.maxBatchBytes) {
                return {
                    batchLimitReached: true,
                    nextPage: pageNumber,
                };
            }
            batchBytes += pageBytes;
            emittedCount += 1;
            onPage({
                pageNumber,
                text: result.text,
            });
            const nextPage = requestedPages[index + 1];
            if (nextPage !== undefined && isMemoryPressureHigh(readMemoryStats())) {
                if (lastCleanupEmittedCount !== null && emittedCount - lastCleanupEmittedCount < PDF_TEXT_MIN_PAGES_BETWEEN_CLEANUPS) {
                    return {
                        batchLimitReached: true,
                        nextPage,
                    };
                }
                await doc.cleanup();
                lastCleanupEmittedCount = emittedCount;
                if (isMemoryPressureHigh(readMemoryStats())) {
                    return {
                        batchLimitReached: true,
                        nextPage,
                    };
                }
            }
        }
        return {batchLimitReached: false};
    } finally {
        await doc.destroy();
    }
}

/** Every page's text, collected in one array; for tests and bounded reads. */
export async function extractPdfDocumentText(pdfPath: string, range: IPdfPageRange = {}, options: IExtractPdfPageTextsOptions = {}) {
    const pages: IPageText[] = [];
    let currentRange: IPdfPageRange = {...range};
    let remainingPageNumbers = options.pageNumbers && options.pageNumbers.length > 0 ? [...options.pageNumbers] : undefined;
    let remainingTotalTextBytes = options.maxTotalTextBytes;
    let lastEmittedPage = 0;
    while (true) {
        let batchEmitted = 0;
        const result = await extractPdfPageTexts(
            pdfPath,
            currentRange,
            (page) => {
                lastEmittedPage = page.pageNumber;
                batchEmitted += 1;
                if (remainingTotalTextBytes !== undefined && page.overBudget !== true) {
                    remainingTotalTextBytes = Math.max(0, remainingTotalTextBytes - Buffer.byteLength(page.text, 'utf8'));
                }
                pages.push(page);
            },
            undefined,
            {
                ...options,
                pageNumbers: remainingPageNumbers,
                ...(remainingTotalTextBytes === undefined ? {} : {maxTotalTextBytes: remainingTotalTextBytes}),
            },
        );
        if (!result.batchLimitReached || result.nextPage === undefined || batchEmitted === 0 || result.nextPage <= lastEmittedPage) {
            break;
        }
        currentRange = {...currentRange, firstPage: result.nextPage};
        if (remainingPageNumbers !== undefined) {
            remainingPageNumbers = remainingPageNumbers.filter((pageNumber) => pageNumber >= result.nextPage!);
            if (remainingPageNumbers.length === 0) {
                break;
            }
        }
    }
    return pages;
}

export interface IPdfOcrProbeBatch {
    readonly firstPage: number;
    readonly lastPage: number;
}

export interface IPdfOcrProbeBatchWorkerOutput {
    readonly entries: Array<[number, TPdfPageTextResult]>;
    readonly warnings: string[];
}

function isPropagatedProbeError(error: unknown, signal: AbortSignal | undefined) {
    return (
        signal?.aborted === true ||
        isAbortError(error) ||
        isStaleRevisionError(error) ||
        getUnprovenNativeTerminationDetail(error) !== undefined ||
        isWasmIntegrityError(error)
    );
}

/**
 * Runs one contiguous OCR-supersession text probe batch inside the `pdf-text`
 * worker thread through verified Rust `evb-pdf-page-ops.wasm` op54 range
 * queries with whole-page MediaBox, opt-in `/ActualText`, explicit fail-closed
 * reporting for unsupported pages/annotations, and incremental UTF-8 output
 * budgeting.
 */
export async function probePdfOcrPageBatchInWorker(input: {
    pdfPath: string;
    pageOpsWasmPath?: string;
    pageOpsWasmIdentity?: string;
    pageOpsWasmSha256?: string;
    firstPage: number;
    lastPage: number;
    maxOutputBytes: number;
    signal?: AbortSignal;
}): Promise<IPdfOcrProbeBatchWorkerOutput> {
    const warnings: string[] = [];
    const results = new Map<number, TPdfPageTextResult>();
    const failClosed = (firstPage: number, lastPage: number, reason: string) => {
        results.clear();
        for (let pageNumber = firstPage; pageNumber <= lastPage; pageNumber += 1) {
            results.set(pageNumber, {
                status: 'unavailable',
                reason: 'extraction-failed',
                message: reason,
            });
        }
        warnings.push(formatExistingTextProbeFailure(firstPage, lastPage, reason));
    };

    throwIfAborted(input.signal);
    let doc: IRustPdfViewerDocument | null = null;
    try {
        doc = await openRustPdfViewerDocument({
            pdfPath: input.pdfPath,
            wasmPath: input.pageOpsWasmPath,
            expectedWasmIdentity: input.pageOpsWasmIdentity,
            expectedWasmSha256: input.pageOpsWasmSha256,
            signal: input.signal,
        });
        throwIfAborted(input.signal);
        let batchOutputBytes = 0;
        let batchOverflowMessage: string | null = null;

        for (let pageNumber = input.firstPage; pageNumber <= input.lastPage; pageNumber += 1) {
            throwIfAborted(input.signal);
            if (pageNumber < 1 || pageNumber > doc.numPages) {
                const reason = `Requested page ${pageNumber} is outside document page count ${doc.numPages}`;
                results.set(pageNumber, {
                    status: 'unavailable',
                    reason: 'extraction-failed',
                    message: reason,
                });
                warnings.push(formatExistingTextProbeFailure(pageNumber, pageNumber, reason));
                continue;
            }

            let page: IRustPdfViewerPage;
            try {
                page = await doc.getPage(pageNumber);
            } catch (pageError) {
                if (isPropagatedProbeError(pageError, input.signal)) {
                    throw pageError;
                }
                const reason = getErrorMessage(pageError);
                results.set(pageNumber, {
                    status: 'unavailable',
                    reason: 'extraction-failed',
                    message: reason,
                });
                warnings.push(formatExistingTextProbeFailure(pageNumber, pageNumber, reason));
                continue;
            }

            let result: TPdfPageTextResult;
            try {
                const remainingBytes = Math.max(0, input.maxOutputBytes - batchOutputBytes);
                result = await readPdfPageText(page, {
                    purpose: 'ocr-probe',
                    maxOutputBytes: remainingBytes,
                    ...(input.signal === undefined ? {} : {signal: input.signal}),
                });
            } finally {
                page.cleanup();
            }

            if (result.status === 'unavailable') {
                if (result.reason === 'output-budget-exceeded') {
                    batchOverflowMessage = `Existing-text probe output exceeded ${input.maxOutputBytes} bytes`;
                    break;
                }
                results.set(pageNumber, result);
                warnings.push(formatExistingTextProbeFailure(pageNumber, pageNumber, result.message));
                continue;
            }

            batchOutputBytes += Buffer.byteLength(result.text, 'utf8');
            if (batchOutputBytes > input.maxOutputBytes) {
                batchOverflowMessage = `Existing-text probe output exceeded ${input.maxOutputBytes} bytes`;
                break;
            }
            results.set(pageNumber, result);
        }

        if (batchOverflowMessage !== null) {
            failClosed(input.firstPage, input.lastPage, batchOverflowMessage);
        }
    } catch (err) {
        if (isPropagatedProbeError(err, input.signal)) {
            throw err;
        }
        failClosed(input.firstPage, input.lastPage, getErrorMessage(err));
    } finally {
        await doc?.destroy().catch(() => undefined);
    }

    return {
        entries: [...results.entries()],
        warnings,
    };
}

function isFatalAppendedBoxesError(error: unknown, signal: AbortSignal | undefined): boolean {
    return (
        signal?.aborted === true ||
        isAbortError(error) ||
        isStaleRevisionError(error) ||
        getUnprovenNativeTerminationDetail(error) !== undefined ||
        isWasmIntegrityError(error) ||
        (error instanceof Error && error.message === PDF_SOURCE_CHANGED_ERROR_MESSAGE)
    );
}

/**
 * Extracts normalized displayed-page text boxes for `pageNumbers` from a
 * zero-copy PDF view formed by appending `increment` to `pdfPath`, backed by
 * verified Rust `evb-pdf-page-ops.wasm` op54 geometry and text queries.
 */
export async function extractPdfAppendedPageTextBoxes(input: {
    pdfPath: string;
    pageOpsWasmPath?: string;
    pageOpsWasmIdentity?: string;
    pageOpsWasmSha256?: string;
    increment: Uint8Array;
    pageNumbers: readonly number[];
    onPage?: (pageNumber: number, boxes: TPdfOcrNormalizedBox[]) => boolean | void;
    signal?: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    if (input.pageNumbers.length === 0) {
        return boxesByPage;
    }
    throwIfAborted(input.signal);
    const doc = await openRustPdfViewerDocument({
        pdfPath: input.pdfPath,
        increment: input.increment,
        wasmPath: input.pageOpsWasmPath,
        expectedWasmIdentity: input.pageOpsWasmIdentity,
        expectedWasmSha256: input.pageOpsWasmSha256,
        signal: input.signal,
    });
    try {
        for (const pageNumber of new Set(input.pageNumbers)) {
            throwIfAborted(input.signal);
            const page = await doc.getPage(pageNumber);
            let fatalError: unknown = null;
            try {
                const guardedPage: Pick<IRustPdfViewerPage, 'getViewport' | 'getTextContent'> = {
                    getViewport: (params) => page.getViewport(params),
                    async getTextContent(textOptions) {
                        try {
                            return await page.getTextContent(textOptions);
                        } catch (error) {
                            if (isFatalAppendedBoxesError(error, input.signal)) {
                                fatalError = error;
                            }
                            throw error;
                        }
                    },
                };
                const probe = await probePdfPageTextAndBoxes(guardedPage, '');
                if (fatalError !== null) {
                    throw fatalError;
                }
                throwIfAborted(input.signal);
                if (probe.boxes !== undefined) {
                    if (input.onPage) {
                        if (input.onPage(pageNumber, probe.boxes) === false) {
                            break;
                        }
                    } else {
                        boxesByPage.set(pageNumber, probe.boxes);
                    }
                }
            } finally {
                page.cleanup();
            }
        }
    } finally {
        await doc.destroy().catch(() => undefined);
    }
    return boxesByPage;
}
