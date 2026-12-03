// The legacy build evaluates `new DOMMatrix()` for canvas code that text
// extraction never runs, so the stub must load before PDF.js.
import '@electron/features/search/domPolyfill';
import {existsSync} from 'fs';
import {join, sep} from 'path';
import {getDocument, VerbosityLevel} from 'pdfjs-dist/legacy/build/pdf.mjs';
// PDF.js in Node runs its worker code in the calling thread. Handing it the
// bundled module keeps it from importing a separate pdf.worker.mjs file.
import * as pdfjsWorker from 'pdfjs-dist/legacy/build/pdf.worker.mjs';
import type {DocumentInitParameters, PDFDocumentLoadingTask, PDFDocumentProxy} from 'pdfjs-dist/types/src/display/api';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {readPdfjsPageText, type IPdfjsPageTextSource, type TPdfjsPageTextPurpose, type TPdfjsPageTextResult} from '@pdf-core/pdfjsPageText';
import type {IPageText} from '@electron/features/search/pageText';

(globalThis as typeof globalThis & {pdfjsWorker?: unknown}).pdfjsWorker = pdfjsWorker;

const PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES = 128 * 1024 * 1024;
const PDFJS_RANGE_CHUNK_SIZE = 1024 * 1024;

function getPdfjsAssetRootCandidates() {
    const candidates: string[] = [];
    const resourcesPath = (process as NodeJS.Process & {resourcesPath?: unknown}).resourcesPath;
    if (typeof resourcesPath === 'string' && resourcesPath.length > 0) {
        candidates.push(
            join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'pdf'),
            join(resourcesPath, 'app', 'nuxt-output', 'public', 'pdf'),
        );
    }
    candidates.push(join(process.cwd(), 'nuxt-output', 'public', 'pdf'), join(process.cwd(), 'public', 'pdf'));
    return candidates;
}

let pdfjsAssetRoot: string | null = null;

function resolvePdfjsAssetRoot() {
    pdfjsAssetRoot ??= getPdfjsAssetRootCandidates().find((candidate) => existsSync(join(candidate, 'standard_fonts'))) ?? null;
    if (pdfjsAssetRoot === null) {
        throw new Error(`PDF.js asset root is missing. Checked: ${getPdfjsAssetRootCandidates().join(', ')}`);
    }
    return pdfjsAssetRoot;
}

// PDF.js in Node reads these assets with fs.readFile(`${directory}${name}`),
// and fs does not open a `file://` string, so the value stays a filesystem
// path. PDF.js still requires the trailing '/', which Windows fs also accepts.
function resolvePdfjsAssetDirectory(directoryName: string) {
    const assetDir = join(resolvePdfjsAssetRoot(), directoryName);
    if (!existsSync(assetDir)) {
        throw new Error(`PDF.js asset directory is missing: ${assetDir}`);
    }
    return assetDir.endsWith(sep) ? `${assetDir.slice(0, -1)}/` : `${assetDir}/`;
}

/** Standard fonts and CMaps let PDF.js read text in non-embedded fonts. */
export function createPdfjsNodeDocumentOptions() {
    return {
        verbosity: VerbosityLevel.ERRORS,
        standardFontDataUrl: resolvePdfjsAssetDirectory('standard_fonts'),
        cMapUrl: resolvePdfjsAssetDirectory('cmaps'),
        cMapPacked: true,
        wasmUrl: resolvePdfjsAssetDirectory('wasm'),
        iccUrl: resolvePdfjsAssetDirectory('iccs'),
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
}

export interface IExtractPdfjsPageTextsResult {
    /** True when extraction stopped before emitting a valid next page to stay within `maxBatchBytes`. */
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
 * and each page is released before the next, with optional per-page and batch
 * UTF-8 output byte ceilings so extreme pages never allocate unbounded text.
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
    const loadingTask: PDFDocumentLoadingTask = getDocument({
        url: pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        rangeChunkSize: PDFJS_RANGE_CHUNK_SIZE,
        ...createPdfjsNodeDocumentOptions(),
    } satisfies DocumentInitParameters);
    try {
        const doc = await loadingTask.promise;
        const requestedPages = resolveRequestedPageNumbers(range, doc.numPages, options.pageNumbers);
        let batchBytes = 0;
        let emittedCount = 0;
        for (const pageNumber of requestedPages) {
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
            await doc.cleanup();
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
            if (options.maxPageBytes !== undefined && pageBytes > options.maxPageBytes) {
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
        }
        return {batchLimitReached: false};
    } finally {
        await loadingTask.destroy();
    }
}

/** Every page's text, collected in one array; for tests and bounded reads. */
export async function extractTextWithPdfjs(pdfPath: string, range: IPdfPageRange = {}, options: IExtractPdfjsPageTextsOptions = {}) {
    const pages: IPageText[] = [];
    await extractPdfjsPageTexts(pdfPath, range, (page) => pages.push(page), undefined, options);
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
        warnings.push(`Existing-text probe failed for pages ${firstPage}-${lastPage}; they were left untouched: ${reason}`);
    };

    throwIfAborted(input.signal);
    const loadingTask: PDFDocumentLoadingTask = getDocument({
        url: input.pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        rangeChunkSize: PDFJS_RANGE_CHUNK_SIZE,
        ...createPdfjsNodeDocumentOptions(),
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
                warnings.push(`Existing-text probe failed for pages ${pageNumber}-${pageNumber}; they were left untouched: ${reason}`);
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
                warnings.push(`Existing-text probe failed for pages ${pageNumber}-${pageNumber}; they were left untouched: ${reason}`);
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
                warnings.push(
                    `Existing-text probe failed for pages ${pageNumber}-${pageNumber}; they were left untouched: ${result.message}`,
                );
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
