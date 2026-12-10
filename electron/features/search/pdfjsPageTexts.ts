// The legacy build evaluates `new DOMMatrix()` for canvas code that text
// extraction never runs, so the stub must load before PDF.js.
import '@electron/features/search/domPolyfill';
import {open, type FileHandle} from 'node:fs/promises';
import {getHeapStatistics} from 'node:v8';
import {getDocument, PDFDataRangeTransport, VerbosityLevel} from 'pdfjs-dist/legacy/build/pdf.mjs';
// PDF.js in Node runs its worker code in the calling thread. Handing it the
// bundled module keeps it from importing a separate pdf.worker.mjs file.
import * as pdfjsWorker from 'pdfjs-dist/legacy/build/pdf.worker.mjs';
import type {DocumentInitParameters, PDFDocumentLoadingTask, PDFDocumentProxy} from 'pdfjs-dist/types/src/display/api';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {readCheckoutPdfjsAssetRoot, resolvePdfjsNodeAssetUrls} from '@electron/pdf/pdfjsSnapshot';
import {formatExistingTextProbeFailure} from '@ocr-core/ocrPageSelection';
import {probePdfjsPageTextAndBoxes} from '@ocr-core/paintedTextBoxes';
import {readPdfjsPageText, type IPdfjsPageTextSource, type TPdfjsPageTextPurpose, type TPdfjsPageTextResult} from '@pdf-core/pdfjsPageText';
import type {IPageText} from '@electron/features/search/pageText';

(globalThis as typeof globalThis & {pdfjsWorker?: unknown}).pdfjsWorker = pdfjsWorker;

const PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES = 128 * 1024 * 1024;
const PDFJS_RANGE_CHUNK_SIZE = 1024 * 1024;
const PDFJS_CLEANUP_HEAP_RATIO = 0.5;
const PDFJS_CLEANUP_EXTERNAL_MEMORY_BYTES = 64 * 1024 * 1024;
const PDFJS_MIN_PAGES_BETWEEN_CLEANUPS = 8;

export interface IPdfjsMemoryStats {
    readonly used_heap_size: number;
    readonly heap_size_limit: number;
    readonly external_memory: number;
}

function isMemoryPressureHigh(stats: IPdfjsMemoryStats): boolean {
    return (
        stats.used_heap_size > stats.heap_size_limit * PDFJS_CLEANUP_HEAP_RATIO ||
        stats.external_memory > PDFJS_CLEANUP_EXTERNAL_MEMORY_BYTES
    );
}

/** Standard fonts and CMaps let PDF.js read text in non-embedded fonts. */
export function createPdfjsNodeDocumentOptions(assetRoot: string = readCheckoutPdfjsAssetRoot()) {
    return {
        verbosity: VerbosityLevel.ERRORS,
        ...resolvePdfjsNodeAssetUrls(assetRoot),
        cMapPacked: true,
        useSystemFonts: false,
        useWorkerFetch: false,
        canvasMaxAreaInBytes: PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES,
    } satisfies Partial<DocumentInitParameters>;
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

export type TExtractPdfjsPageTextPurpose = Exclude<TPdfjsPageTextPurpose, 'ocr-probe'>;

export interface IExtractPdfjsPageTextsOptions {
    visiblePageOnly?: boolean | undefined;
    purpose?: TExtractPdfjsPageTextPurpose | undefined;
    /** Optional sparse 1-based page numbers to read instead of every page in `range`. */
    pageNumbers?: readonly number[] | undefined;
    /** Optional single-page UTF-8 byte ceiling enforced while streaming page text. */
    maxPageBytes?: number | undefined;
    /** Optional aggregate UTF-8 byte ceiling across all emitted pages in one request. */
    maxBatchBytes?: number | undefined;
    /** Optional aggregate UTF-8 byte ceiling across the document; crossing emits a terminal `overBudget` record. */
    maxTotalTextBytes?: number | undefined;
    /** Active PDF.js snapshot directory; only direct test imports omit it. */
    pdfjsAssetRoot?: string | undefined;
    /** Optional heap/external memory reader for deterministic memory-pressure policy tests. */
    readMemoryStats?: (() => IPdfjsMemoryStats) | undefined;
}

export interface IExtractPdfjsPageTextsResult {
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

/**
 * Reads the PDF text layer page by page through the shared `readPdfjsPageText`
 * owner (`'catalog'` or `'visible-search'`). PDF.js reads the file in ranges
 * and each page is released before the next, with document-level `doc.cleanup()`
 * and clean continuation retirement triggered by V8 heap/external memory pressure
 * and optional per-page and batch UTF-8 output byte ceilings.
 */
export async function extractPdfjsPageTexts(
    pdfPath: string,
    range: IPdfPageRange,
    onPage: (page: IPageText) => void,
    signal?: AbortSignal,
    options: IExtractPdfjsPageTextsOptions = {},
): Promise<IExtractPdfjsPageTextsResult> {
    throwIfAborted(signal);
    const purpose: TExtractPdfjsPageTextPurpose = options.purpose ?? 'visible-search';
    const readMemoryStats = options.readMemoryStats ?? getHeapStatistics;
    const loadingTask: PDFDocumentLoadingTask = getDocument({
        url: pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        rangeChunkSize: PDFJS_RANGE_CHUNK_SIZE,
        ...createPdfjsNodeDocumentOptions(options.pdfjsAssetRoot),
    } satisfies DocumentInitParameters);
    try {
        const doc = await loadingTask.promise;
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
            let result: TPdfjsPageTextResult;
            try {
                result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {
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
                if (lastCleanupEmittedCount !== null && emittedCount - lastCleanupEmittedCount < PDFJS_MIN_PAGES_BETWEEN_CLEANUPS) {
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
        await loadingTask.destroy();
    }
}

/** Every page's text, collected in one array; for tests and bounded reads. */
export async function extractTextWithPdfjs(pdfPath: string, range: IPdfPageRange = {}, options: IExtractPdfjsPageTextsOptions = {}) {
    const pages: IPageText[] = [];
    let currentRange: IPdfPageRange = {...range};
    let remainingPageNumbers = options.pageNumbers && options.pageNumbers.length > 0 ? [...options.pageNumbers] : undefined;
    let remainingTotalTextBytes = options.maxTotalTextBytes;
    let lastEmittedPage = 0;
    while (true) {
        let batchEmitted = 0;
        const result = await extractPdfjsPageTexts(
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

export interface IPdfjsOcrProbeBatch {
    readonly firstPage: number;
    readonly lastPage: number;
}

export interface IPdfjsOcrProbeBatchWorkerOutput {
    readonly entries: Array<[number, TPdfjsPageTextResult]>;
    readonly warnings: string[];
}

function isPropagatedProbeError(error: unknown, signal: AbortSignal | undefined) {
    return (
        signal?.aborted === true ||
        isAbortError(error) ||
        isStaleRevisionError(error) ||
        getUnprovenNativeTerminationDetail(error) !== undefined
    );
}

/**
 * Runs one contiguous OCR-supersession text probe batch inside the `pdf-text`
 * worker thread through the shared Node range-backed PDF.js loader with
 * `stopAtErrors: true`, whole-page MediaBox, opt-in `/ActualText`, annotation
 * appearances, and incremental UTF-8 output-budget streaming.
 */
export async function probePdfjsOcrPageBatchInWorker(input: {
    pdfPath: string;
    pdfjsAssetRoot: string;
    firstPage: number;
    lastPage: number;
    maxOutputBytes: number;
    signal?: AbortSignal;
}): Promise<IPdfjsOcrProbeBatchWorkerOutput> {
    const warnings: string[] = [];
    const results = new Map<number, TPdfjsPageTextResult>();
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
    const loadingTask: PDFDocumentLoadingTask = getDocument({
        url: input.pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        rangeChunkSize: PDFJS_RANGE_CHUNK_SIZE,
        ...createPdfjsNodeDocumentOptions(input.pdfjsAssetRoot),
        stopAtErrors: true,
    } satisfies DocumentInitParameters);
    loadingTask.promise.catch(() => undefined);

    try {
        const pdfDoc: PDFDocumentProxy = await loadingTask.promise;
        throwIfAborted(input.signal);
        let batchOutputBytes = 0;
        let batchOverflowMessage: string | null = null;

        for (let pageNumber = input.firstPage; pageNumber <= input.lastPage; pageNumber += 1) {
            throwIfAborted(input.signal);
            if (pageNumber < 1 || pageNumber > pdfDoc.numPages) {
                const reason = `Requested page ${pageNumber} is outside document page count ${pdfDoc.numPages}`;
                results.set(pageNumber, {
                    status: 'unavailable',
                    reason: 'extraction-failed',
                    message: reason,
                });
                warnings.push(formatExistingTextProbeFailure(pageNumber, pageNumber, reason));
                continue;
            }

            let page: Awaited<ReturnType<PDFDocumentProxy['getPage']>>;
            try {
                page = await pdfDoc.getPage(pageNumber);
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

            let result: TPdfjsPageTextResult;
            try {
                const remainingBytes = Math.max(0, input.maxOutputBytes - batchOutputBytes);
                result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {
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
        await loadingTask.destroy().catch(() => undefined);
    }

    return {
        entries: [...results.entries()],
        warnings,
    };
}

const APPENDED_PDF_INITIAL_RANGE_BYTES = 64 * 1024;

async function readAppendedPdfRange(
    handle: FileHandle,
    fileSize: number,
    increment: Uint8Array,
    begin: number,
    end: number,
): Promise<Uint8Array> {
    const clampedEnd = Math.min(end, fileSize + increment.byteLength);
    const length = Math.max(0, clampedEnd - begin);
    const out = new Uint8Array(length);
    let offset = 0;
    if (begin < fileSize) {
        const fileBytes = Math.min(fileSize, clampedEnd) - begin;
        let readSoFar = 0;
        while (readSoFar < fileBytes) {
            const {bytesRead} = await handle.read(out, readSoFar, fileBytes - readSoFar, begin + readSoFar);
            if (bytesRead <= 0) {
                break;
            }
            readSoFar += bytesRead;
        }
        offset = readSoFar;
    }
    if (clampedEnd > fileSize) {
        const incStart = Math.max(0, begin - fileSize);
        const incEnd = clampedEnd - fileSize;
        out.set(increment.subarray(incStart, incEnd), offset);
    }
    return out;
}

/**
 * Extracts normalized displayed-page text boxes for `pageNumbers` from a
 * zero-copy PDF view formed by appending `increment` to `pdfPath`.
 */
export async function extractPdfjsAppendedPageTextBoxes(input: {
    pdfPath: string;
    pdfjsAssetRoot: string;
    increment: Uint8Array;
    pageNumbers: readonly number[];
    onPage?: (pageNumber: number, boxes: TPdfOcrNormalizedBox[]) => boolean | void;
    signal?: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    if (input.pageNumbers.length === 0) {
        return boxesByPage;
    }
    let handle: FileHandle | null = null;
    let loadingTask: PDFDocumentLoadingTask | null = null;
    let rejectRangeReadFailure: ((error: unknown) => void) | null = null;
    const rangeReadFailure = new Promise<never>((_resolve, reject) => {
        rejectRangeReadFailure = reject;
    });
    // Prevent unhandled rejections if a range error arrives after teardown.
    void rangeReadFailure.catch(() => {});
    const onAbort = () => {
        if (input.signal) {
            rejectRangeReadFailure?.(abortErrorFromSignal(input.signal));
        }
        void loadingTask?.destroy().catch(() => undefined);
    };
    input.signal?.addEventListener('abort', onAbort, {once: true});
    const raceFailure = <T>(promise: Promise<T>): Promise<T> => Promise.race([promise, rangeReadFailure]);
    try {
        throwIfAborted(input.signal);
        handle = await open(input.pdfPath, 'r');
        const {size: fileSize} = await handle.stat();
        const totalLength = fileSize + input.increment.byteLength;
        if (totalLength <= APPENDED_PDF_INITIAL_RANGE_BYTES) {
            const combined = await readAppendedPdfRange(handle, fileSize, input.increment, 0, totalLength);
            loadingTask = getDocument({data: combined, ...createPdfjsNodeDocumentOptions(input.pdfjsAssetRoot)});
        } else {
            const initialData = await readAppendedPdfRange(handle, fileSize, input.increment, 0, APPENDED_PDF_INITIAL_RANGE_BYTES);
            const activeHandle = handle;
            const activeIncrement = input.increment;
            class AppendedPdfRangeTransport extends PDFDataRangeTransport {
                private aborted = false;
                private queue = Promise.resolve();

                public constructor() {
                    super(totalLength, initialData, false);
                }

                public override requestDataRange = (begin: number, end: number) => {
                    if (this.aborted || end <= begin) {
                        return;
                    }
                    this.queue = this.queue
                        .then(async () => {
                            if (this.aborted) {
                                return;
                            }
                            const chunk = await readAppendedPdfRange(activeHandle, fileSize, activeIncrement, begin, end);
                            if (!this.aborted) {
                                this.onDataRange(begin, chunk);
                            }
                        })
                        .catch((error: unknown) => {
                            this.aborted = true;
                            rejectRangeReadFailure?.(error);
                            void loadingTask?.destroy().catch(() => undefined);
                        });
                };

                public override abort() {
                    this.aborted = true;
                }
            }
            loadingTask = getDocument({
                range: new AppendedPdfRangeTransport(),
                ...createPdfjsNodeDocumentOptions(input.pdfjsAssetRoot),
            });
        }
        const pdf = await raceFailure(loadingTask.promise);
        for (const pageNumber of new Set(input.pageNumbers)) {
            throwIfAborted(input.signal);
            const page = await raceFailure(pdf.getPage(pageNumber));
            try {
                const probe = await raceFailure(probePdfjsPageTextAndBoxes(page, ''));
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
        input.signal?.removeEventListener('abort', onAbort);
        rejectRangeReadFailure = null;
        await loadingTask?.destroy().catch(() => undefined);
        await handle?.close().catch(() => undefined);
    }
    return boxesByPage;
}
