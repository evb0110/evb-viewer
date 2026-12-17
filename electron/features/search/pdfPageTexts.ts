import { stat } from 'node:fs/promises';
import { probePdfPageTextAndBoxes } from '@ocr-core/paintedTextBoxes';
import { readNativeTextPages, extractPages } from '@electron/features/search/pdfTextExtraction';
import { range } from 'es-toolkit/math';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';
import { createPdfPageSizeStore, type IPdfPageSize, type IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import { normalizeExtractedPageText } from '@pdf-core/pdfSearchAlgorithms';
import { openPdfPageTextVisibilitySession, type TOcrPdfTextVisibilityAnalysis } from '@electron/pdf/inspectPdfPageTextVisibility';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { isStaleRevisionError } from '@contracts/documentMutationErrors';
import type { IPdfOcrPageTextVisibility, TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import { isAbortError } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import type { IPageText } from '@electron/features/search/pageText';
import { formatExistingTextProbeFailure } from '@ocr-core/ocrPageSelection';
import { readOcrLayerLayout } from '@ocr-core/readOcrLayerLayout';
import {
    isPureEvbOcrVisibility,
    readPdfPageText,
    resolvePdfPageCropStatus,
    type TPdfPageCropStatus,
    type TPdfPageTextResult,
} from '@pdf-core/pdfPageText';
import type { IPdfPageRange, IPdfOcrProbeBatch, TExtractPdfPageTextPurpose } from '@electron/features/search/pdfTextExtraction';
const VISIBILITY_PAGE_WINDOW_SIZE = 256;
const VISIBILITY_WINDOWS_PER_LOAD = 4;
const log = createLogger('search-page-text');

type TStreamPdfPageTextsOptions = IPdfPageRange & {
    signal?: AbortSignal | undefined;
    /** Leaves out text a page's CropBox hides, as the viewer does. */
    visiblePageOnly?: boolean;
    /** Explicit projection purpose (`'catalog'` or `'visible-search'`). Defaults from `visiblePageOnly`. */
    purpose?: TExtractPdfPageTextPurpose | undefined;
    /** Optional single-page UTF-8 byte ceiling enforced during projection. */
    maxPageBytes?: number | undefined;
    /** Optional aggregate UTF-8 byte ceiling across all extracted pages; crossing emits a witnessed `overBudget` record. */
    maxTotalTextBytes?: number | undefined;
    /** Optional aggregate catalog text-length ceiling checked while streaming pages to stop extraction early. */
    maxTotalTextLength?: number | undefined;
};

interface IPageTextWindow {
    readonly firstPage: number;
    readonly lastPage: number;
    readonly pages?: readonly number[] | undefined;
}

function cropStatusFromPageSize(page: IPdfPageSize): TPdfPageCropStatus {
    if (
        page.mediaXPoints === undefined ||
        page.mediaYPoints === undefined ||
        page.mediaWidthPoints === undefined ||
        page.mediaHeightPoints === undefined
    ) {
        return 'unknown';
    }
    const hasAnyCropField =
        page.cropXPoints !== undefined ||
        page.cropYPoints !== undefined ||
        page.cropWidthPoints !== undefined ||
        page.cropHeightPoints !== undefined;
    const hasAllCropFields =
        page.cropXPoints !== undefined &&
        page.cropYPoints !== undefined &&
        page.cropWidthPoints !== undefined &&
        page.cropHeightPoints !== undefined;
    if (hasAnyCropField && !hasAllCropFields) {
        return 'unknown';
    }
    return resolvePdfPageCropStatus(
        {
            x: page.mediaXPoints,
            y: page.mediaYPoints,
            width: page.mediaWidthPoints,
            height: page.mediaHeightPoints,
        },
        hasAllCropFields
            ? {
                  x: page.cropXPoints!,
                  y: page.cropYPoints!,
                  width: page.cropWidthPoints!,
                  height: page.cropHeightPoints!,
              }
            : null,
    );
}

function resolvePageOpsBinary() {
    try {
        return resolveNativePageOpsPath() ?? undefined;
    } catch {
        return undefined;
    }
}

/**
 * Routes pure-EVB OCR bypass admission and single-page budget enforcement
 * through the shared `readPdfPageText` owner without launching a text
 * job for admitted pages. Returns `null` when the shared owner declines the
 * bypass (for example, a cropped or unknown-crop visible-search page) so the
 * page stays in the engine list.
 */
async function tryReadDecodedEvbPage(
    pageNumber: number,
    purpose: TExtractPdfPageTextPurpose,
    visibility: IPdfOcrPageTextVisibility | undefined,
    cropStatus: TPdfPageCropStatus | undefined,
    maxPageBytes: number | undefined,
    signal: AbortSignal | undefined,
): Promise<IPageText | null> {
    if (!isPureEvbOcrVisibility(visibility) || visibility?.evbOcrLines == null) {
        return null;
    }
    const evbLayer = {
        text: normalizeExtractedPageText(visibility.evbOcrLines.map((line) => line.text).join('\n')),
        layout: readOcrLayerLayout(visibility.evbOcrLines),
    };
    if (purpose === 'visible-search' && cropStatus !== 'uncropped') {
        return null;
    }
    const result = await readPdfPageText(
        {
            async getTextContent() {
                return { items: [] };
            },
        },
        {
            purpose,
            visibility,
            evbLayer,
            ...(cropStatus ? { cropStatus } : {}),
            maxOutputBytes: maxPageBytes,
            ...(signal ? { signal } : {}),
        },
    );
    if (result.status === 'unavailable') {
        if (result.reason === 'output-budget-exceeded') {
            return {
                pageNumber,
                text: '',
                overBudget: true,
            };
        }
        return null;
    }
    return {
        pageNumber,
        text: result.text,
        ...(result.layout === undefined ? {} : { layout: result.layout }),
    };
}

async function createPdfSourceWitness(pdfPath: string): Promise<() => Promise<void>> {
    const source = await stat(pdfPath, { bigint: true });
    return async () => {
        const current = await stat(pdfPath, { bigint: true });
        if (
            current.dev !== source.dev ||
            current.ino !== source.ino ||
            current.size !== source.size ||
            current.mtimeNs !== source.mtimeNs ||
            current.ctimeNs !== source.ctimeNs
        ) {
            throw new Error('PDF source changed during text extraction');
        }
    };
}

function measureCatalogPageTextLength(page: IPageText) {
    if (!page.text.trim()) {
        return 0;
    }
    const layoutLength =
        page.layout?.regions.reduce(
            (regionSum, region) =>
                regionSum +
                region.columns.reduce(
                    (columnSum, column) => columnSum + column.reduce((paraSum, paragraph) => paraSum + paragraph.length, 0),
                    0,
                ),
            0,
        ) ?? 0;
    return page.text.length + layoutLength;
}

/**
 * Streams PDF text through the shared projections (`'catalog'` or
 * `'visible-search'`), bypassing extraction only where the shared owner admits
 * decoded pure-EVB OCR lines.
 */
export function streamPdfPageTexts(
    pdfPath: string,
    options: TStreamPdfPageTextsOptions = {},
    onProgress?: (pageNumber: number) => void,
): AsyncGenerator<IPageText> {
    const { signal, visiblePageOnly = false, purpose, maxPageBytes, maxTotalTextBytes, maxTotalTextLength, ...pageRange } = options;
    const effectivePurpose: TExtractPdfPageTextPurpose = purpose ?? (visiblePageOnly ? 'visible-search' : 'catalog');
    const cancellation = new AbortController();
    const iterator = (async function* () {
        try {
            const effectiveSignal = signal ? AbortSignal.any([signal, cancellation.signal]) : cancellation.signal;
            effectiveSignal.throwIfAborted();
            const assertSource = await createPdfSourceWitness(pdfPath);
            const lastPage = pageRange.lastPage ?? (await getPdfPageCount(pdfPath, { signal: effectiveSignal }));
            if (pageRange.lastPage === undefined) {
                effectiveSignal.throwIfAborted();
                await assertSource();
            }
            const firstPage = Math.max(1, pageRange.firstPage ?? 1);
            const windows: IPageTextWindow[] = [];
            for (const windowStart of range(firstPage, lastPage + 1, VISIBILITY_PAGE_WINDOW_SIZE)) {
                windows.push({
                    firstPage: windowStart,
                    lastPage: Math.min(windowStart + VISIBILITY_PAGE_WINDOW_SIZE - 1, lastPage),
                });
            }
            yield* streamPdfPageTextWindows(
                pdfPath,
                windows,
                effectiveSignal,
                onProgress,
                effectivePurpose,
                maxPageBytes,
                assertSource,
                maxTotalTextLength,
                maxTotalTextBytes,
            );
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) !== undefined || !cancellation.signal.aborted || signal?.aborted) {
                throw error;
            }
        }
    })();
    const finish = iterator.return.bind(iterator);
    iterator.return = (value) => {
        // Async generators queue return behind next, so abort admission before queuing it.
        cancellation.abort();
        return finish(value);
    };
    return iterator;
}

function partitionVisibilityGroups(windows: readonly IPageTextWindow[]): Array<readonly IPageTextWindow[]> {
    if (windows.length === 0) {
        return [];
    }
    if (windows.length <= 2) {
        return [windows];
    }
    const groups: Array<readonly IPageTextWindow[]> = [windows.slice(0, 1)];
    for (let start = 1; start < windows.length; start += VISIBILITY_WINDOWS_PER_LOAD) {
        groups.push(windows.slice(start, start + VISIBILITY_WINDOWS_PER_LOAD));
    }
    return groups;
}

async function* streamPdfPageTextWindows(
    pdfPath: string,
    windows: readonly IPageTextWindow[],
    signal?: AbortSignal,
    onProgress?: (pageNumber: number) => void,
    purpose: TExtractPdfPageTextPurpose = 'catalog',
    maxPageBytes?: number,
    pinnedAssertSource?: () => Promise<void>,
    maxTotalTextLength?: number,
    maxTotalTextBytes?: number,
): AsyncGenerator<IPageText> {
    const visiblePageOnly = purpose === 'visible-search';
    signal?.throwIfAborted();
    if (windows.length === 0) {
        return;
    }
    let maxReportedProgressPage = 0;
    const reportProgress = (pageNumber: number) => {
        if (pageNumber > maxReportedProgressPage) {
            maxReportedProgressPage = pageNumber;
            onProgress?.(pageNumber);
        }
    };
    let totalTextLength = 0;
    const exceedsTotalTextBudget = (page: IPageText) => {
        if (maxTotalTextLength === undefined) {
            return false;
        }
        totalTextLength += measureCatalogPageTextLength(page);
        return totalTextLength > maxTotalTextLength;
    };
    let totalTextBytes = 0;
    const consumeTotalTextBytes = (page: IPageText): { page: IPageText; exceeded: boolean } => {
        if (maxTotalTextBytes === undefined || page.overBudget === true) {
            return { page, exceeded: page.overBudget === true };
        }
        const textBytes = Buffer.byteLength(page.text, 'utf8');
        if (totalTextBytes + textBytes > maxTotalTextBytes) {
            return {
                page: {
                    pageNumber: page.pageNumber,
                    text: '',
                    overBudget: true,
                },
                exceeded: true,
            };
        }
        totalTextBytes += textBytes;
        return { page, exceeded: false };
    };
    const assertSource = pinnedAssertSource ?? (await createPdfSourceWitness(pdfPath));
    const groups = partitionVisibilityGroups(windows);
    const groupPagesByIndex = groups.map((groupWindows) =>
        groupWindows.flatMap((window) => (window.pages ? [...window.pages] : range(window.firstPage, window.lastPage + 1))),
    );
    let inspectionAvailable = true;
    let prefetchedIndex: number | null = null;
    let prefetchedInspection: Promise<TOcrPdfTextVisibilityAnalysis> | null = null;
    let pageSizeStore: IPdfPageSizeStore | null = null;
    let pageSizeStoreFailed = false;
    const prefetchController = new AbortController();
    const prefetchSignal = signal ? AbortSignal.any([signal, prefetchController.signal]) : prefetchController.signal;
    const pdfPageOpsBinary = resolvePageOpsBinary();
    const visibilitySession = openPdfPageTextVisibilitySession({
        pdfPath,
        pdfPageOpsBinary,
        withEvbOcrText: true,
        reuseSession: true,
    });
    const startGroupInspection = (groupIndex: number): Promise<TOcrPdfTextVisibilityAnalysis> | null => {
        if (!inspectionAvailable || groupIndex >= groups.length) {
            return null;
        }
        const pages = groupPagesByIndex[groupIndex]!;
        if (pages.length === 0) {
            return null;
        }
        const promise = visibilitySession.inspectPages(pages, prefetchSignal);
        // Prevent unhandled rejections if the stream stops early before awaiting the prefetched group.
        void promise.catch(() => undefined);
        return promise;
    };
    try {
        for (let groupIndex = 0; groupIndex < groups.length; groupIndex += 1) {
            signal?.throwIfAborted();
            await assertSource();
            const groupPages = groupPagesByIndex[groupIndex]!;
            if (groupPages.length === 0) {
                continue;
            }
            let inspection: TOcrPdfTextVisibilityAnalysis = {
                status: 'available',
                visibility: new Map(),
            };
            if (inspectionAvailable) {
                const inspectionPromise =
                    prefetchedIndex === groupIndex && prefetchedInspection !== null
                        ? prefetchedInspection
                        : visibilitySession.inspectPages(groupPages, signal);
                prefetchedIndex = null;
                prefetchedInspection = null;
                inspection = await inspectionPromise;
                if (inspection.status === 'degraded') {
                    log.warn('OCR visibility unavailable, reading pages through the Rust engine', { message: inspection.message });
                    if (inspection.reason !== 'native-tool-failed') {
                        inspectionAvailable = false;
                        void visibilitySession.close().catch(() => undefined);
                    }
                }
            }
            const evbCandidatePages = groupPages.filter((pageNumber) => {
                const visibility = inspection.visibility.get(pageNumber);
                return isPureEvbOcrVisibility(visibility) && visibility?.evbOcrLines != null;
            });
            // Visible-search geometry is only needed to classify pure-EVB OCR
            // bypass candidates. The engine handles CropBox clipping directly for all
            // non-bypassed pages.
            const cropStatuses = new Map<number, TPdfPageCropStatus>();
            if (visiblePageOnly && evbCandidatePages.length > 0) {
                if (!pageSizeStoreFailed && pdfPageOpsBinary !== undefined) {
                    pageSizeStore ??= createPdfPageSizeStore(pdfPath, {
                        pdfPageOpsBinary,
                        tempDir: getAppTempDir(),
                        nativeMetadataOnly: true,
                        ...(signal === undefined ? {} : { signal }),
                        log: (level, message) => (level === 'error' ? log.warn(message) : log[level](message)),
                    });
                    try {
                        for (const pageNumber of evbCandidatePages) {
                            signal?.throwIfAborted();
                            if (pageSizeStore.pageCount !== null && pageNumber > pageSizeStore.pageCount) {
                                cropStatuses.set(pageNumber, 'unknown');
                                continue;
                            }
                            const pageSize = await pageSizeStore.getPage(pageNumber);
                            cropStatuses.set(pageNumber, cropStatusFromPageSize(pageSize));
                        }
                    } catch (error) {
                        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
                            throw error;
                        }
                        pageSizeStoreFailed = true;
                        cropStatuses.clear();
                        log.warn('Visible-page crop geometry unavailable for EVB OCR bypass, using the Rust engine', {
                            error: getErrorMessage(error),
                        });
                        await pageSizeStore.close().catch(() => undefined);
                        pageSizeStore = null;
                    }
                }
            }

            const decoded = new Map<number, IPageText>();
            let firstDecodedOverBudgetPage: number | null = null;
            for (const pageNumber of evbCandidatePages) {
                signal?.throwIfAborted();
                const cropStatus: TPdfPageCropStatus | undefined = visiblePageOnly
                    ? (cropStatuses.get(pageNumber) ?? 'unknown')
                    : undefined;
                const decodedPage = await tryReadDecodedEvbPage(
                    pageNumber,
                    purpose,
                    inspection.visibility.get(pageNumber),
                    cropStatus,
                    maxPageBytes,
                    signal,
                );
                if (decodedPage !== null) {
                    decoded.set(pageNumber, decodedPage);
                    if (decodedPage.overBudget === true && firstDecodedOverBudgetPage === null) {
                        firstDecodedOverBudgetPage = pageNumber;
                    }
                }
            }

            const undecodedPages = groupPages.filter(
                (pageNumber) =>
                    !decoded.has(pageNumber) && (firstDecodedOverBudgetPage === null || pageNumber < firstDecodedOverBudgetPage),
            );

            if (firstDecodedOverBudgetPage === null && inspectionAvailable && groupIndex + 1 < groups.length) {
                prefetchedIndex = groupIndex + 1;
                prefetchedInspection = startGroupInspection(groupIndex + 1);
            }

            const native = extractPages(pdfPath, undecodedPages, purpose, signal, maxPageBytes, onProgress ? reportProgress : undefined);
            try {
                for (const number of groupPages) {
                    signal?.throwIfAborted();
                    const page = decoded.get(number) ?? (await native.next()).value;
                    if (!page) {
                        return;
                    }
                    await assertSource();
                    const checked = consumeTotalTextBytes(page);
                    const crossedTotalBudget = exceedsTotalTextBudget(checked.page);
                    reportProgress(number);
                    yield checked.page;
                    if (checked.exceeded || crossedTotalBudget) {
                        return;
                    }
                }
            } finally {
                await native.return(undefined);
            }
        }
    } finally {
        prefetchController.abort();
        await pageSizeStore?.close().catch(() => undefined);
        await visibilitySession.close();
    }
}

/** Reads the text of the requested pages in ascending order, partitioned into bounded windows. */
export async function readPdfPageTexts(
    pdfPath: string,
    pageNumbers: readonly number[],
    signal?: AbortSignal,
    options: {
        visiblePageOnly?: boolean;
        purpose?: TExtractPdfPageTextPurpose;
        maxPageBytes?: number;
    } = {},
): Promise<IPageText[]> {
    const texts: IPageText[] = [];
    const sortedUniquePages = Array.from(new Set(pageNumbers.filter((page) => Number.isInteger(page) && page >= 1))).sort(
        (left, right) => left - right,
    );
    if (sortedUniquePages.length === 0) {
        return texts;
    }
    const effectivePurpose: TExtractPdfPageTextPurpose = options.purpose ?? (options.visiblePageOnly ? 'visible-search' : 'catalog');
    const windows: IPageTextWindow[] = [];
    for (let offset = 0; offset < sortedUniquePages.length; offset += VISIBILITY_PAGE_WINDOW_SIZE) {
        const slice = sortedUniquePages.slice(offset, offset + VISIBILITY_PAGE_WINDOW_SIZE);
        windows.push({
            firstPage: slice[0]!,
            lastPage: slice.at(-1)!,
            pages: slice,
        });
    }
    for await (const page of streamPdfPageTextWindows(pdfPath, windows, signal, undefined, effectivePurpose, options.maxPageBytes)) {
        texts.push(page);
    }
    return texts;
}

export async function probePdfOcrPageBatches(input: {
    pdfPath: string;
    batches: readonly IPdfOcrProbeBatch[];
    timeoutMs: number;
    maxOutputBytes: number;
    signal: AbortSignal;
    onWarning: (message: string) => void;
}): Promise<Map<number, TPdfPageTextResult>> {
    const probeResults = new Map<number, TPdfPageTextResult>();
    for (const { firstPage, lastPage } of input.batches) {
        input.signal.throwIfAborted();
        const signal = AbortSignal.any([input.signal, AbortSignal.timeout(input.timeoutMs)]);
        try {
            let remaining = input.maxOutputBytes;
            for await (const page of readNativeTextPages(input.pdfPath, 'ocr-probe', range(firstPage, lastPage + 1), signal)) {
                const result = await readPdfPageText(page, { purpose: 'ocr-probe', signal, maxOutputBytes: remaining });
                if (result.status === 'available') {
                    remaining -= Buffer.byteLength(result.text);
                }
                if (remaining < 0 || (result.status === 'unavailable' && result.reason === 'output-budget-exceeded')) {
                    throw new Error(`Existing-text probe output exceeded ${input.maxOutputBytes} bytes`);
                }
                probeResults.set(page.pageNumber, result);
            }
            signal.throwIfAborted();
            for (let number = firstPage; number <= lastPage; number++) {
                const result = probeResults.get(number);
                if (!result) {
                    const message = `Requested page ${number} is outside document page count`;
                    probeResults.set(number, { status: 'unavailable', reason: 'extraction-failed', message });
                    input.onWarning(formatExistingTextProbeFailure(number, number, message));
                } else if (result.status === 'unavailable') {
                    input.onWarning(formatExistingTextProbeFailure(number, number, result.message));
                }
            }
        } catch (error) {
            input.signal.throwIfAborted();
            if (isStaleRevisionError(error) || isAbortError(error)) {
                throw error;
            }
            const message = getErrorMessage(error);
            for (let number = firstPage; number <= lastPage; number++) {
                probeResults.set(number, { status: 'unavailable', reason: 'extraction-failed', message });
            }
            input.onWarning(formatExistingTextProbeFailure(firstPage, lastPage, message));
        }
    }
    return probeResults;
}

export async function extractPdfAppendedPageTextBoxes(input: {
    pdfPath: string;
    increment: Uint8Array;
    pageNumbers: readonly number[];
    timeoutMs?: number;
    signal?: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    const orderedPages = Array.from(new Set(input.pageNumbers)).sort((left, right) => left - right);
    if (orderedPages.length === 0) {
        return boxesByPage;
    }

    const timeout = AbortSignal.timeout(input.timeoutMs ?? 120_000);
    const signal = input.signal ? AbortSignal.any([timeout, input.signal]) : timeout;
    const assertSource = await createPdfSourceWitness(input.pdfPath);
    for await (const page of readNativeTextPages(input.pdfPath, 'appended-boxes', orderedPages, signal, input.increment)) {
        const { boxes } = await probePdfPageTextAndBoxes(page, '');
        if (boxes) {
            boxesByPage.set(page.pageNumber, boxes);
        }
    }
    signal.throwIfAborted();
    await assertSource();
    return boxesByPage;
}
