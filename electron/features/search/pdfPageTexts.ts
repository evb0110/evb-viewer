import {existsSync} from 'node:fs';
import {stat} from 'node:fs/promises';
import {dirname, join} from 'path';
import {range} from 'es-toolkit/math';
import {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import {getBundledPdfjsSnapshot} from '@electron/pdf/pdfjsAssets';
import {createPdfPageSizeStore, type IPdfPageSize, type IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {normalizeExtractedPageText} from '@pdf-core/pdfSearchAlgorithms';
import {fileURLToPath} from 'url';
import {openPdfPageTextVisibilitySession, type TOcrPdfTextVisibilityAnalysis} from '@electron/pdf/inspectPdfPageTextVisibility';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import type {IPdfOcrPageTextVisibility} from '@contracts/pdfOcrTextVisibility';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {resolveUnpackedWorkerPath, runResultWorkerTask} from '@electron/utils/workerTask';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {streamItems} from '@electron/features/search/streamItems';
import {mainJobBroker} from '@electron/resources/jobBroker';
import type {IPageText} from '@electron/features/search/pageText';
import {formatExistingTextProbeFailure} from '@ocr-core/ocrPageSelection';
import {readOcrLayerLayout} from '@ocr-core/readOcrLayerLayout';
import {
    isPureEvbOcrVisibility,
    readPdfjsPageText,
    resolvePdfjsPageCropStatus,
    type TPdfjsPageCropStatus,
    type TPdfjsPageTextResult,
} from '@pdf-core/pdfjsPageText';
import type {IPdfPageRange, IPdfjsOcrProbeBatch, TExtractPdfjsPageTextPurpose} from '@electron/features/search/pdfjsPageTexts';
import * as v from 'valibot';

const PDF_TEXT_WORKER_FILENAME = WORKER_BUNDLES_BY_ID['pdf-text'].fileName;
// Visibility scheduling stays on 256-page windows (4 windows = 1,024 pages per
// inspection group and WASM load).
const VISIBILITY_PAGE_WINDOW_SIZE = 256;
// One native visibility load inspects the pages of this many windows. Loading
// a large scan takes most of a second and up to twice its size in memory, and
// the report of 1,024 densely recognized pages stays within its byte limit.
const VISIBILITY_WINDOWS_PER_LOAD = 4;
const BOUNDED_TEST_IN_PROCESS_FALLBACK_MAX_PAGES = 32;
const PDFJS_WORKER_RESOURCE_LIMITS = {
    maxOldGenerationSizeMb: 96,
    maxYoungGenerationSizeMb: 8,
} as const;
const PDF_TEXT_STREAM_MAX_BUFFERED_BYTES = 32 * 1024 * 1024;
// Measured fresh-process incremental RSS with 96 MiB old-gen / 8 MiB young-gen
// limits across a 198-page vector PDF (118.75 MiB visible-search, 122.08 MiB
// catalog), a 1,000-page PDF (142.06 MiB visible-search, 126.80 MiB catalog),
// and a dense-page PDF (99.66 MiB): worst case 142.06 * 1.10 = 156.27 MiB,
// conservatively reserved at 256 MiB to cover 96 MiB heap + 64 MiB external
// pressure ceiling plus V8/PDF.js overhead.
const PDF_TEXT_WORKER_ESTIMATED_RESIDENT_BYTES = 256 * 1024 * 1024;
const EVB_BYPASS_SENTINEL_ERROR = 'EVB_OCR_BYPASS_NOT_ADMITTED';
const log = createLogger('search-page-text');

const PDF_TEXT_WORKER_PAGE_MESSAGE_SCHEMA = v.object({
    type: v.literal('page'),
    page: v.object({
        pageNumber: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
        text: v.string(),
        overBudget: v.optional(v.literal(true)),
    }),
});

const PDF_TEXT_WORKER_RESULT_SCHEMA = v.optional(
    v.object({
        batchLimitReached: v.boolean(),
        nextPage: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
    }),
);

const PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA = v.object({
    entries: v.array(
        v.tuple([
            v.number(),
            v.union([
                v.object({
                    status: v.literal('available'),
                    text: v.string(),
                }),
                v.object({
                    status: v.literal('unavailable'),
                    reason: v.union([
                        v.literal('extraction-failed'),
                        v.literal('unsupported-actual-text'),
                        v.literal('output-budget-exceeded'),
                    ]),
                    message: v.string(),
                }),
            ]),
        ]),
    ),
    warnings: v.array(v.string()),
});

type TStreamPdfPageTextsOptions = IPdfPageRange & {
    signal?: AbortSignal | undefined;
    /** Leaves out text a page's CropBox hides, as the viewer does. */
    visiblePageOnly?: boolean;
    /** Explicit projection purpose (`'catalog'` or `'visible-search'`). Defaults from `visiblePageOnly`. */
    purpose?: TExtractPdfjsPageTextPurpose | undefined;
    /** Optional single-page UTF-8 byte ceiling enforced inside the PDF.js worker before posting. */
    maxPageBytes?: number | undefined;
    /** Optional aggregate catalog text-length ceiling checked while streaming pages to stop extraction early. */
    maxTotalTextLength?: number | undefined;
};

interface IPageTextWindow {
    readonly firstPage: number;
    readonly lastPage: number;
    readonly pages?: readonly number[] | undefined;
}

function cropStatusFromPageSize(page: IPdfPageSize): TPdfjsPageCropStatus {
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
    return resolvePdfjsPageCropStatus(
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

function resolvePdfTextWorkerPath() {
    const baseDir = dirname(fileURLToPath(import.meta.url));
    const primary = resolveUnpackedWorkerPath(baseDir, PDF_TEXT_WORKER_FILENAME);
    if (existsSync(primary) || baseDir.includes('app.asar')) {
        return primary;
    }
    const devBundle = join(process.cwd(), 'dist-electron', PDF_TEXT_WORKER_FILENAME);
    return existsSync(devBundle) ? devBundle : primary;
}

function isMissingWorkerScriptError(error: unknown) {
    if (typeof error === 'object' && error !== null && 'code' in error) {
        const code = (error as {code?: unknown}).code;
        if (code === 'ERR_MODULE_NOT_FOUND' || code === 'ENOENT') {
            return true;
        }
    }
    return /Cannot find module|ENOENT/u.test(getErrorMessage(error));
}

function isBoundedTestInProcessFallbackAllowed(totalRequestedPages: number | undefined) {
    const isTestRuntime = process.env.VITEST === 'true' || process.env.NODE_ENV === 'test';
    return (
        isTestRuntime &&
        totalRequestedPages !== undefined &&
        totalRequestedPages >= 1 &&
        totalRequestedPages <= BOUNDED_TEST_IN_PROCESS_FALLBACK_MAX_PAGES
    );
}

function measurePageTextBytes(page: IPageText): number {
    let bytes = Buffer.byteLength(page.text, 'utf8');
    if (page.layout) {
        for (const region of page.layout.regions) {
            for (const column of region.columns) {
                for (const paragraph of column) {
                    bytes += Buffer.byteLength(paragraph, 'utf8');
                }
            }
        }
    }
    return bytes;
}

interface IStreamPdfjsPageTextsOptions {
    purpose: TExtractPdfjsPageTextPurpose;
    pageNumbers?: readonly number[] | undefined;
    maxPageBytes?: number | undefined;
    maxBatchBytes?: number | undefined;
    /** Optional queue ceiling before pausing admission or starting a continuation worker. Defaults to 32 MiB. */
    maxBufferedBytes?: number | undefined;
    /** Optional source witness validator run before starting, while streaming pages, and after each worker batch. */
    assertSource?: (() => Promise<void>) | undefined;
}

function createValidatedPagePump(params: {
    assertSource: (() => Promise<void>) | undefined;
    waitForDrain: (nextItemBytes?: number) => Promise<void>;
    batchAbortController: AbortController;
    batchSignal: AbortSignal;
    onEmit: (page: IPageText) => void;
}) {
    const pendingPages: IPageText[] = [];
    let pumpPromise: Promise<void> | null = null;
    let canceled = false;
    let hasSourceError = false;
    let sourceError: unknown = null;

    const runPump = async () => {
        try {
            while (pendingPages.length > 0) {
                if (canceled || params.batchSignal.aborted) {
                    pendingPages.length = 0;
                    return;
                }
                const batch = pendingPages.splice(0, pendingPages.length);
                if (params.assertSource) {
                    try {
                        await params.assertSource();
                    } catch (error) {
                        if (!hasSourceError) {
                            hasSourceError = true;
                            sourceError = error;
                        }
                        pendingPages.length = 0;
                        if (!params.batchAbortController.signal.aborted) {
                            params.batchAbortController.abort(error);
                        }
                        return;
                    }
                }
                if (canceled || params.batchSignal.aborted) {
                    pendingPages.length = 0;
                    return;
                }
                for (const page of batch) {
                    try {
                        await params.waitForDrain(measurePageTextBytes(page));
                    } catch {
                        // `waitForDrain` rejects only when the consumer/caller aborts;
                        // let the worker settle with the authoritative abort or exit outcome.
                        pendingPages.length = 0;
                        return;
                    }
                    if (canceled || params.batchSignal.aborted) {
                        pendingPages.length = 0;
                        return;
                    }
                    params.onEmit(page);
                }
            }
        } finally {
            pumpPromise = null;
            if (!canceled && !hasSourceError && !params.batchSignal.aborted && pendingPages.length > 0) {
                startPump();
            }
        }
    };

    const startPump = () => {
        if (pumpPromise === null && !canceled && !hasSourceError && !params.batchSignal.aborted) {
            pumpPromise = runPump();
        }
    };

    return {
        enqueue(page: IPageText) {
            if (canceled || hasSourceError || params.batchSignal.aborted) {
                return;
            }
            pendingPages.push(page);
            startPump();
        },
        cancel() {
            canceled = true;
            pendingPages.length = 0;
        },
        async drain() {
            while (pumpPromise !== null) {
                await pumpPromise;
            }
        },
        rethrowSourceErrorIfAny() {
            if (hasSourceError) {
                throw sourceError;
            }
        },
    };
}

/**
 * Streams the requested pages through the shared `readPdfjsPageText` owner in
 * an isolated worker thread with bounded V8 heap limits (96 MiB old / 8 MiB
 * young). A single worker handles the entire requested range unless it hits
 * `maxBatchBytes` or memory-pressure retirement (`doc.cleanup()` failed to
 * reclaim enough headroom), in which case it returns `{batchLimitReached: true,
 * nextPage}` and a fresh worker resumes at `nextPage`. Pages stream out as they
 * arrive through a serialized source-witness-checked pump bounded by the queue
 * budget (32 MiB by default, with direct single-item handoff for individually
 * permitted larger pages). A worker OOM propagates as an extraction failure and
 * never turns into empty text.
 */
export function streamPdfjsPageTexts(
    pdfPath: string,
    rangeInput: IPdfPageRange,
    signal: AbortSignal | undefined,
    options: IStreamPdfjsPageTextsOptions,
) {
    const visiblePageOnly = options.purpose === 'visible-search';
    const minAllowedPage = rangeInput.firstPage ?? 1;
    const maxAllowedPage = rangeInput.lastPage ?? Number.POSITIVE_INFINITY;
    const normalizedSparsePages =
        options.pageNumbers && options.pageNumbers.length > 0
            ? Array.from(
                  new Set(
                      options.pageNumbers.filter(
                          (pageNumber) => Number.isInteger(pageNumber) && pageNumber >= minAllowedPage && pageNumber <= maxAllowedPage,
                      ),
                  ),
              ).sort((left, right) => left - right)
            : undefined;
    const totalRequestedPages =
        normalizedSparsePages !== undefined
            ? normalizedSparsePages.length
            : rangeInput.lastPage !== undefined
              ? Math.max(0, rangeInput.lastPage - minAllowedPage + 1)
              : undefined;
    const maxBufferedBytes = options.maxBufferedBytes ?? PDF_TEXT_STREAM_MAX_BUFFERED_BYTES;
    const workerMaxBatchBytes = Math.min(options.maxBatchBytes ?? maxBufferedBytes, maxBufferedBytes);
    const batchLaunchReservationBytes = workerMaxBatchBytes;
    return streamItems<IPageText>(
        async (emit, workerSignal, waitForDrain) => {
            if (normalizedSparsePages !== undefined && normalizedSparsePages.length === 0) {
                return;
            }
            if (totalRequestedPages === 0) {
                return;
            }
            const workerPath = resolvePdfTextWorkerPath();
            const pdfjsAssetRoot = getBundledPdfjsSnapshot().assetRoot;
            const isPackaged = dirname(fileURLToPath(import.meta.url)).includes('app.asar');
            let emittedAny = false;
            let lastPageNumber = 0;
            let currentFirstPage = minAllowedPage;
            let remainingPages = normalizedSparsePages;

            while (true) {
                await waitForDrain(batchLaunchReservationBytes);
                workerSignal.throwIfAborted();

                let batchPageNumbers: number[] | undefined;
                let batchFirstPage: number;
                let batchLastPage: number | undefined;
                if (remainingPages !== undefined) {
                    if (remainingPages.length === 0) {
                        break;
                    }
                    batchPageNumbers = remainingPages;
                    batchFirstPage = remainingPages[0]!;
                    batchLastPage = remainingPages.at(-1)!;
                } else {
                    if (rangeInput.lastPage !== undefined && currentFirstPage > rangeInput.lastPage) {
                        break;
                    }
                    batchFirstPage = currentFirstPage;
                    batchLastPage = rangeInput.lastPage;
                }
                const batchAllowedPages = batchPageNumbers !== undefined ? new Set(batchPageNumbers) : null;

                let batchEmitted = 0;
                let sawOverBudget = false;
                let batchResult: {batchLimitReached: boolean; nextPage?: number | undefined} | undefined;

                try {
                    batchResult = await mainJobBroker.run(
                        {
                            ownerId: 'pdf-text',
                            kind: 'pdf-text',
                            priority: 'background',
                            resources: {
                                cpuTokens: 1,
                                estimatedResidentBytes: PDF_TEXT_WORKER_ESTIMATED_RESIDENT_BYTES,
                                nativeProcesses: 0,
                                ioWeight: 1,
                            },
                            signal: workerSignal,
                        },
                        async () => {
                            if (options.assertSource) {
                                await options.assertSource();
                            }
                            const batchAbortController = new AbortController();
                            const batchSignal = AbortSignal.any([workerSignal, batchAbortController.signal]);
                            const pump = createValidatedPagePump({
                                assertSource: options.assertSource,
                                waitForDrain,
                                batchAbortController,
                                batchSignal,
                                onEmit: (page) => {
                                    emittedAny = true;
                                    emit(page);
                                },
                            });
                            let batchLastPageSeen = lastPageNumber;
                            let rawResult: unknown;
                            try {
                                rawResult = await runResultWorkerTask({
                                    workerPath,
                                    workerData: {
                                        pdfPath,
                                        pdfjsAssetRoot,
                                        firstPage: batchFirstPage,
                                        ...(batchLastPage === undefined ? {} : {lastPage: batchLastPage}),
                                        visiblePageOnly,
                                        purpose: options.purpose,
                                        ...(batchPageNumbers !== undefined ? {pageNumbers: batchPageNumbers} : {}),
                                        ...(options.maxPageBytes === undefined ? {} : {maxPageBytes: options.maxPageBytes}),
                                        maxBatchBytes: workerMaxBatchBytes,
                                    },
                                    resourceLimits: PDFJS_WORKER_RESOURCE_LIMITS,
                                    invalidPayloadMessage: 'PDF text worker returned an invalid payload',
                                    createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
                                    onProgressMessage(message) {
                                        const parsed = v.safeParse(PDF_TEXT_WORKER_PAGE_MESSAGE_SCHEMA, message);
                                        if (!parsed.success) {
                                            return false;
                                        }
                                        const page = parsed.output.page;
                                        const inBounds =
                                            page.pageNumber > batchLastPageSeen &&
                                            page.pageNumber >= batchFirstPage &&
                                            (batchLastPage === undefined || page.pageNumber <= batchLastPage) &&
                                            (batchAllowedPages === null || batchAllowedPages.has(page.pageNumber));
                                        if (!inBounds) {
                                            return false;
                                        }
                                        batchLastPageSeen = page.pageNumber;
                                        batchEmitted += 1;
                                        if (page.overBudget === true) {
                                            sawOverBudget = true;
                                        }
                                        pump.enqueue({
                                            pageNumber: page.pageNumber,
                                            text: page.text,
                                            ...(page.overBudget === true ? {overBudget: true as const} : {}),
                                        });
                                        return true;
                                    },
                                    signal: batchSignal,
                                });
                            } catch (workerError) {
                                pump.cancel();
                                if (!batchAbortController.signal.aborted) {
                                    batchAbortController.abort(workerError);
                                }
                                await pump.drain();
                                pump.rethrowSourceErrorIfAny();
                                throw workerError;
                            }
                            const parsedResult = v.safeParse(PDF_TEXT_WORKER_RESULT_SCHEMA, rawResult);
                            if (!parsedResult.success) {
                                pump.cancel();
                                await pump.drain();
                                pump.rethrowSourceErrorIfAny();
                                throw new Error('PDF text worker returned an invalid payload');
                            }
                            await pump.drain();
                            pump.rethrowSourceErrorIfAny();
                            workerSignal.throwIfAborted();
                            if (options.assertSource) {
                                await options.assertSource();
                            }
                            lastPageNumber = batchLastPageSeen;
                            return parsedResult.output;
                        },
                    );
                } catch (error) {
                    if (
                        !emittedAny &&
                        !workerSignal.aborted &&
                        !isPackaged &&
                        !existsSync(workerPath) &&
                        isMissingWorkerScriptError(error) &&
                        isBoundedTestInProcessFallbackAllowed(totalRequestedPages)
                    ) {
                        const {extractPdfjsPageTexts} = await import('@electron/features/search/pdfjsPageTexts');
                        let fallbackFirstPage = batchFirstPage;
                        let fallbackPages = remainingPages;
                        while (true) {
                            await waitForDrain(batchLaunchReservationBytes);
                            workerSignal.throwIfAborted();
                            const fallbackOutcome = await mainJobBroker.run(
                                {
                                    ownerId: 'pdf-text',
                                    kind: 'pdf-text',
                                    priority: 'background',
                                    resources: {
                                        cpuTokens: 1,
                                        estimatedResidentBytes: PDF_TEXT_WORKER_ESTIMATED_RESIDENT_BYTES,
                                        nativeProcesses: 0,
                                        ioWeight: 1,
                                    },
                                    signal: workerSignal,
                                },
                                async () => {
                                    if (options.assertSource) {
                                        await options.assertSource();
                                    }
                                    const fallbackAbortController = new AbortController();
                                    const fallbackSignal = AbortSignal.any([workerSignal, fallbackAbortController.signal]);
                                    const pump = createValidatedPagePump({
                                        assertSource: options.assertSource,
                                        waitForDrain,
                                        batchAbortController: fallbackAbortController,
                                        batchSignal: fallbackSignal,
                                        onEmit: (page) => {
                                            emittedAny = true;
                                            emit(page);
                                        },
                                    });
                                    let fallbackEmitted = 0;
                                    let fallbackOverBudget = false;
                                    let extractResult;
                                    try {
                                        extractResult = await extractPdfjsPageTexts(
                                            pdfPath,
                                            {
                                                firstPage: fallbackFirstPage,
                                                ...(rangeInput.lastPage === undefined ? {} : {lastPage: rangeInput.lastPage}),
                                            },
                                            (page) => {
                                                lastPageNumber = page.pageNumber;
                                                fallbackEmitted += 1;
                                                if (page.overBudget === true) {
                                                    fallbackOverBudget = true;
                                                }
                                                pump.enqueue(page);
                                            },
                                            fallbackSignal,
                                            {
                                                visiblePageOnly,
                                                purpose: options.purpose,
                                                ...(fallbackPages !== undefined && fallbackPages.length > 0
                                                    ? {pageNumbers: fallbackPages}
                                                    : {}),
                                                ...(options.maxPageBytes === undefined ? {} : {maxPageBytes: options.maxPageBytes}),
                                                maxBatchBytes: workerMaxBatchBytes,
                                                pdfjsAssetRoot,
                                            },
                                        );
                                    } catch (fallbackError) {
                                        pump.cancel();
                                        if (!fallbackAbortController.signal.aborted) {
                                            fallbackAbortController.abort(fallbackError);
                                        }
                                        await pump.drain();
                                        pump.rethrowSourceErrorIfAny();
                                        throw fallbackError;
                                    }
                                    await pump.drain();
                                    pump.rethrowSourceErrorIfAny();
                                    workerSignal.throwIfAborted();
                                    if (options.assertSource) {
                                        await options.assertSource();
                                    }
                                    return {
                                        extractResult,
                                        fallbackEmitted,
                                        fallbackOverBudget,
                                    };
                                },
                            );
                            if (fallbackOutcome.fallbackOverBudget || !fallbackOutcome.extractResult.batchLimitReached) {
                                break;
                            }
                            const nextPage = fallbackOutcome.extractResult.nextPage;
                            if (fallbackOutcome.fallbackEmitted === 0 || nextPage === undefined || nextPage <= lastPageNumber) {
                                break;
                            }
                            fallbackFirstPage = nextPage;
                            if (fallbackPages !== undefined) {
                                fallbackPages = fallbackPages.filter((pageNumber) => pageNumber >= nextPage);
                                if (fallbackPages.length === 0) {
                                    break;
                                }
                            }
                        }
                        return;
                    }
                    throw error;
                }

                if (sawOverBudget) {
                    break;
                }
                if (batchResult?.batchLimitReached === true) {
                    const nextPage = batchResult.nextPage;
                    if (
                        batchEmitted === 0 ||
                        nextPage === undefined ||
                        nextPage <= lastPageNumber ||
                        nextPage < batchFirstPage ||
                        (batchLastPage !== undefined && nextPage > batchLastPage) ||
                        (batchAllowedPages !== null && !batchAllowedPages.has(nextPage))
                    ) {
                        throw new Error('PDF text worker returned an invalid continuation page');
                    }
                    currentFirstPage = nextPage;
                    if (remainingPages !== undefined) {
                        remainingPages = remainingPages.filter((pageNumber) => pageNumber >= nextPage);
                        if (remainingPages.length === 0) {
                            break;
                        }
                    }
                    continue;
                }
                break;
            }
        },
        signal,
        {
            maxBufferedBytes: options.maxBufferedBytes ?? PDF_TEXT_STREAM_MAX_BUFFERED_BYTES,
            measureItemBytes: measurePageTextBytes,
        },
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
 * through the shared `readPdfjsPageText` owner without launching a PDF.js
 * worker for admitted pages. Returns `null` when the shared owner declines the
 * bypass (for example, a cropped or unknown-crop visible-search page) so the
 * page stays in the PDF.js worker list.
 */
async function tryReadDecodedEvbPage(
    pageNumber: number,
    purpose: TExtractPdfjsPageTextPurpose,
    visibility: IPdfOcrPageTextVisibility | undefined,
    cropStatus: TPdfjsPageCropStatus | undefined,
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
    let fellThroughToPdfjs = false;
    const result = await readPdfjsPageText(
        {
            getTextContent() {
                fellThroughToPdfjs = true;
                return Promise.reject(new Error(EVB_BYPASS_SENTINEL_ERROR));
            },
        },
        {
            purpose,
            visibility,
            evbLayer,
            ...(cropStatus === undefined ? {} : {cropStatus}),
            ...(maxPageBytes === undefined ? {} : {maxOutputBytes: maxPageBytes}),
            ...(signal === undefined ? {} : {signal}),
        },
    );
    if (fellThroughToPdfjs) {
        return null;
    }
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
        ...(result.layout === undefined ? {} : {layout: result.layout}),
    };
}

async function createPdfSourceWitness(pdfPath: string): Promise<() => Promise<void>> {
    const source = await stat(pdfPath, {bigint: true});
    return async () => {
        const current = await stat(pdfPath, {bigint: true});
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
 * Streams PDF text through the shared PDF.js projections (`'catalog'` or
 * `'visible-search'`), bypassing PDF.js only where the shared owner admits
 * decoded pure-EVB OCR lines.
 */
export function streamPdfPageTexts(
    pdfPath: string,
    options: TStreamPdfPageTextsOptions = {},
    onProgress?: (pageNumber: number) => void,
): AsyncGenerator<IPageText> {
    const {signal, visiblePageOnly = false, purpose, maxPageBytes, maxTotalTextLength, ...pageRange} = options;
    const effectivePurpose: TExtractPdfjsPageTextPurpose = purpose ?? (visiblePageOnly ? 'visible-search' : 'catalog');
    const cancellation = new AbortController();
    const iterator = (async function* () {
        try {
            const effectiveSignal = signal ? AbortSignal.any([signal, cancellation.signal]) : cancellation.signal;
            effectiveSignal.throwIfAborted();
            const assertSource = await createPdfSourceWitness(pdfPath);
            const lastPage = pageRange.lastPage ?? (await getPdfPageCount(pdfPath, {signal: effectiveSignal}));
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

async function* streamPdfPageTextWindows(
    pdfPath: string,
    windows: readonly IPageTextWindow[],
    signal?: AbortSignal,
    onProgress?: (pageNumber: number) => void,
    purpose: TExtractPdfjsPageTextPurpose = 'catalog',
    maxPageBytes?: number,
    pinnedAssertSource?: () => Promise<void>,
    maxTotalTextLength?: number,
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
    const assertSource = pinnedAssertSource ?? (await createPdfSourceWitness(pdfPath));
    let inspectionAvailable = true;
    let pageSizeStore: IPdfPageSizeStore | null = null;
    let pageSizeStoreFailed = false;
    const pdfPageOpsBinary = resolvePageOpsBinary();
    const visibilitySession = openPdfPageTextVisibilitySession({
        pdfPath,
        pdfPageOpsBinary,
        withEvbOcrText: true,
        reuseSession: windows.length > VISIBILITY_WINDOWS_PER_LOAD,
    });
    try {
        for (let groupStart = 0; groupStart < windows.length; groupStart += VISIBILITY_WINDOWS_PER_LOAD) {
            signal?.throwIfAborted();
            await assertSource();
            const groupWindows = windows.slice(groupStart, groupStart + VISIBILITY_WINDOWS_PER_LOAD);
            const groupPages = groupWindows.flatMap((window) =>
                window.pages ? [...window.pages] : range(window.firstPage, window.lastPage + 1),
            );
            if (groupPages.length === 0) {
                continue;
            }
            let inspection: TOcrPdfTextVisibilityAnalysis = {
                status: 'available',
                visibility: new Map(),
            };
            if (inspectionAvailable) {
                inspection = await visibilitySession.inspectPages(groupPages, signal);
                if (inspection.status === 'degraded') {
                    log.warn('OCR visibility unavailable, reading pages through PDF.js', {message: inspection.message});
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
            // bypass candidates; PDF.js handles CropBox clipping directly for all
            // non-bypassed pages.
            const cropStatuses = new Map<number, TPdfjsPageCropStatus>();
            if (visiblePageOnly && evbCandidatePages.length > 0) {
                if (!pageSizeStoreFailed && pdfPageOpsBinary !== undefined) {
                    pageSizeStore ??= createPdfPageSizeStore(pdfPath, {
                        pdfPageOpsBinary,
                        tempDir: getAppTempDir(),
                        nativeMetadataOnly: true,
                        ...(signal === undefined ? {} : {signal}),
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
                        log.warn('Visible-page crop geometry unavailable for EVB OCR bypass; using PDF.js', {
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
                const cropStatus: TPdfjsPageCropStatus | undefined = visiblePageOnly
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

            const decodedPages = [...decoded.values()]
                .filter((page) => firstDecodedOverBudgetPage === null || page.pageNumber <= firstDecodedOverBudgetPage)
                .sort((left, right) => left.pageNumber - right.pageNumber);
            const undecodedPages = groupPages.filter(
                (pageNumber) =>
                    !decoded.has(pageNumber) && (firstDecodedOverBudgetPage === null || pageNumber < firstDecodedOverBudgetPage),
            );

            if (undecodedPages.length === 0) {
                for (const page of decodedPages) {
                    signal?.throwIfAborted();
                    await assertSource();
                    const crossedTotalBudget = exceedsTotalTextBudget(page);
                    reportProgress(page.pageNumber);
                    yield page;
                    if (page.overBudget === true || crossedTotalBudget) {
                        return;
                    }
                }
                continue;
            }

            const useSparsePageNumbers =
                groupWindows.some((window) => window.pages !== undefined) || decoded.size > 0 || firstDecodedOverBudgetPage !== null;
            let decodedIndex = 0;
            let emittedFromPdfjs = 0;
            let stoppedOverBudget = false;
            for await (const page of streamPdfjsPageTexts(
                pdfPath,
                {
                    firstPage: undecodedPages[0]!,
                    lastPage: undecodedPages.at(-1)!,
                },
                signal,
                {
                    purpose,
                    ...(useSparsePageNumbers ? {pageNumbers: undecodedPages} : {}),
                    ...(maxPageBytes === undefined ? {} : {maxPageBytes}),
                    assertSource,
                },
            )) {
                while (decodedIndex < decodedPages.length && decodedPages[decodedIndex]!.pageNumber < page.pageNumber) {
                    signal?.throwIfAborted();
                    await assertSource();
                    const decodedPage = decodedPages[decodedIndex]!;
                    decodedIndex += 1;
                    const crossedTotalBudget = exceedsTotalTextBudget(decodedPage);
                    reportProgress(decodedPage.pageNumber);
                    yield decodedPage;
                    if (decodedPage.overBudget === true || crossedTotalBudget) {
                        stoppedOverBudget = true;
                        break;
                    }
                }
                if (stoppedOverBudget) {
                    break;
                }
                signal?.throwIfAborted();
                await assertSource();
                emittedFromPdfjs += 1;
                const crossedTotalBudget = exceedsTotalTextBudget(page);
                reportProgress(page.pageNumber);
                yield page;
                if (page.overBudget === true || crossedTotalBudget) {
                    stoppedOverBudget = true;
                    break;
                }
            }
            if (stoppedOverBudget) {
                return;
            }
            while (decodedIndex < decodedPages.length) {
                signal?.throwIfAborted();
                await assertSource();
                const decodedPage = decodedPages[decodedIndex]!;
                decodedIndex += 1;
                const crossedTotalBudget = exceedsTotalTextBudget(decodedPage);
                reportProgress(decodedPage.pageNumber);
                yield decodedPage;
                if (decodedPage.overBudget === true || crossedTotalBudget) {
                    return;
                }
            }
            if (emittedFromPdfjs < undecodedPages.length) {
                return;
            }
        }
    } finally {
        await pageSizeStore?.close().catch(() => undefined);
        // Release any worker-cached visibility session asynchronously so a
        // completed or canceled search never stalls behind an unrelated
        // long-running page operation on the worker that held the session.
        void visibilitySession.close().catch(() => undefined);
    }
}

/** Reads the text of the requested pages in ascending order, partitioned into bounded windows. */
export async function readPdfPageTexts(
    pdfPath: string,
    pageNumbers: readonly number[],
    signal?: AbortSignal,
    options: {
        visiblePageOnly?: boolean;
        purpose?: TExtractPdfjsPageTextPurpose;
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
    const effectivePurpose: TExtractPdfjsPageTextPurpose = options.purpose ?? (options.visiblePageOnly ? 'visible-search' : 'catalog');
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

function isPropagatedOcrProbeError(error: unknown, signal: AbortSignal) {
    return signal.aborted || isAbortError(error) || isStaleRevisionError(error) || getUnprovenNativeTerminationDetail(error) !== undefined;
}

/**
 * Probes OCR-supersession text across caller-batched contiguous page windows
 * inside the `pdf-text` worker thread (`op: 'probe-ocr-batch'`), keeping PDF.js
 * CPU work off the Electron main event loop and enforcing parent-side
 * cancellation and per-batch deadlines by terminating the worker on cancel or
 * timeout. Fails closed per batch on probe/timeout errors without conflating
 * them with empty pages, and propagates abort, stale-revision, and
 * unproven-termination errors.
 */
export async function probePdfjsOcrPageBatches(input: {
    pdfPath: string;
    batches: readonly IPdfjsOcrProbeBatch[];
    timeoutMs: number;
    maxOutputBytes: number;
    signal: AbortSignal;
    onWarning: (message: string) => void;
    workerPath?: string | undefined;
}): Promise<Map<number, TPdfjsPageTextResult>> {
    const probeResults = new Map<number, TPdfjsPageTextResult>();
    if (input.batches.length === 0) {
        return probeResults;
    }

    const workerPath = input.workerPath ?? resolvePdfTextWorkerPath();
    const pdfjsAssetRoot = getBundledPdfjsSnapshot().assetRoot;

    for (const batch of input.batches) {
        if (input.signal.aborted) {
            throw abortErrorFromSignal(input.signal);
        }
        try {
            const batchOutput = await runResultWorkerTask({
                workerPath,
                workerData: {
                    op: 'probe-ocr-batch',
                    pdfPath: input.pdfPath,
                    pdfjsAssetRoot,
                    firstPage: batch.firstPage,
                    lastPage: batch.lastPage,
                    maxOutputBytes: input.maxOutputBytes,
                },
                timeoutMs: input.timeoutMs,
                signal: input.signal,
                invalidPayloadMessage: 'PDF text worker returned an invalid OCR probe payload',
                invalidResultMessage: 'PDF text worker returned an invalid OCR probe result',
                createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
                decodeResult(data) {
                    const parsed = v.safeParse(PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA, data);
                    return parsed.success ? parsed.output : null;
                },
            });
            for (const warning of batchOutput.warnings) {
                input.onWarning(warning);
            }
            for (const [pageNumber, result] of batchOutput.entries) {
                probeResults.set(pageNumber, result);
            }
        } catch (err) {
            if (isPropagatedOcrProbeError(err, input.signal)) {
                throw err;
            }
            const reason = getErrorMessage(err);
            for (let pageNumber = batch.firstPage; pageNumber <= batch.lastPage; pageNumber += 1) {
                probeResults.set(pageNumber, {status: 'unavailable', reason: 'extraction-failed', message: reason});
            }
            input.onWarning(formatExistingTextProbeFailure(batch.firstPage, batch.lastPage, reason));
        }
    }

    return probeResults;
}
