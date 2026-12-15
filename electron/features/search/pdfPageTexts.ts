import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { join } from 'path';
import { range } from 'es-toolkit/math';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';
import { createPdfDerivedView, type IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import { createPdfPageSizeStore, type IPdfPageSize, type IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import { normalizeExtractedPageText } from '@pdf-core/pdfSearchAlgorithms';
import { openPdfPageTextVisibilitySession, type TOcrPdfTextVisibilityAnalysis } from '@electron/pdf/inspectPdfPageTextVisibility';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { isStaleRevisionError } from '@contracts/documentMutationErrors';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import type { IPdfOcrPageTextVisibility, TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import {
    openDesktopEngineLane,
    type IDesktopEngineLane,
    type IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import {
    DesktopEngineHostProtocolError,
    isDesktopEngineHostError,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { runResultWorkerTask } from '@electron/utils/workerTask';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    createAuthorizedPdfTextExtractReader,
    PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES,
    PDF_TEXT_WORKER_APPENDED_BOXES_RESULT_SCHEMA,
    PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA,
    PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA,
    PDF_TEXT_WORKER_PROGRESS_MESSAGE_SCHEMA,
    readAuthorizedPdfTextAppendedBoxesBatch,
    readAuthorizedPdfTextOcrProbeBatch,
    type IAuthorizedPdfTextExtractReader,
} from '@electron/features/search/pdfTextWorkerProtocol';
import { streamItems } from '@electron/features/search/streamItems';
import { mainJobBroker, type TTerminationProofSink } from '@electron/resources/jobBroker';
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
import * as v from 'valibot';

export type TPdfTextLaneFactory = (start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions) => IDesktopEngineLane;

const PDF_TEXT_WORKER_FILENAME = WORKER_BUNDLES_BY_ID['pdf-text'].fileName;
// Visibility scheduling stays on 256-page windows (4 windows = 1,024 pages per
// inspection group and WASM load).
const VISIBILITY_PAGE_WINDOW_SIZE = 256;
// One native visibility load inspects the pages of this many windows. Loading
// a large scan takes most of a second and up to twice its size in memory, and
// the report of 1,024 densely recognized pages stays within its byte limit.
const VISIBILITY_WINDOWS_PER_LOAD = 4;
const PDF_TEXT_WORKER_RESOURCE_LIMITS = {
    maxOldGenerationSizeMb: 96,
    maxYoungGenerationSizeMb: 8,
} as const;
const PDF_TEXT_STREAM_MAX_BUFFERED_BYTES = 32 * 1024 * 1024;
// Measured fresh-process incremental RSS with 96 MiB old-gen / 8 MiB young-gen
// limits across a 198-page vector PDF (118.75 MiB visible-search, 122.08 MiB
// catalog), a 1,000-page PDF (142.06 MiB visible-search, 126.80 MiB catalog),
// and a dense-page PDF (99.66 MiB): worst case 142.06 * 1.10 = 156.27 MiB,
// conservatively reserved at 256 MiB to cover 96 MiB heap + 64 MiB external
// pressure ceiling plus V8 and WebAssembly overhead.
const PDF_TEXT_WORKER_ESTIMATED_RESIDENT_BYTES = 256 * 1024 * 1024;
const EVB_BYPASS_SENTINEL_ERROR = 'EVB_OCR_BYPASS_NOT_ADMITTED';
const log = createLogger('search-page-text');

let customPdfTextLaneFactory: TPdfTextLaneFactory | null = null;

function defaultOpenPdfTextLane(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane {
    return openDesktopEngineLane('page-ops', start, options);
}

/** Test-only seam to inject a hosted `pdf-text` lane factory without mocking Electron internals. */
export function setPdfTextLaneFactoryForTests(factory: TPdfTextLaneFactory | null) {
    customPdfTextLaneFactory = factory;
}

function openPdfTextLane(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane {
    return (customPdfTextLaneFactory ?? defaultOpenPdfTextLane)(start, options);
}

function cleanupBatchDirAfterLaneExit(batchDir: string, lane: IDesktopEngineLane | null) {
    const removeDir = () => rm(batchDir, { recursive: true, force: true }).catch(() => undefined);
    if (lane === null || lane.exited) {
        return removeDir();
    }
    void lane.exitProof.then(removeDir, removeDir);
    return Promise.resolve();
}

function hasDesktopEngineHostErrorCause(error: unknown): boolean {
    let current: unknown = error;
    for (let depth = 0; depth < 4 && current !== undefined && current !== null; depth += 1) {
        if (isDesktopEngineHostError(current)) {
            return true;
        }
        current = current instanceof Error ? current.cause : undefined;
    }
    return false;
}

type TStreamPdfPageTextsPriority = 'user' | 'background';

type TStreamPdfPageTextsOptions = IPdfPageRange & {
    signal?: AbortSignal | undefined;
    /** Leaves out text a page's CropBox hides, as the viewer does. */
    visiblePageOnly?: boolean;
    /** Explicit projection purpose (`'catalog'` or `'visible-search'`). Defaults from `visiblePageOnly`. */
    purpose?: TExtractPdfPageTextPurpose | undefined;
    /** Optional job-broker priority (`'user'` for search index builds; defaults to `'background'`). */
    priority?: TStreamPdfPageTextsPriority | undefined;
    /** Optional single-page UTF-8 byte ceiling enforced inside the text worker before posting. */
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

interface IStreamPdfWorkerPageTextsOptions {
    purpose: TExtractPdfPageTextPurpose;
    /** Optional job-broker priority (`'user'` for search index builds; defaults to `'background'`). */
    priority?: TStreamPdfPageTextsPriority | undefined;
    pageNumbers?: readonly number[] | undefined;
    maxPageBytes?: number | undefined;
    maxTotalTextBytes?: number | undefined;
    maxBatchBytes?: number | undefined;
    /** Optional queue ceiling before pausing admission or starting a continuation lane. Defaults to 32 MiB. */
    maxBufferedBytes?: number | undefined;
    /** Optional source witness validator run before starting, while streaming pages, and after each lane. */
    assertSource?: (() => Promise<void>) | undefined;
    onTerminationProof?: TTerminationProofSink;
    /** Optional predicate checked before starting a continuation lane after a verified batch finishes. */
    shouldContinueAfterBatch?: (() => boolean) | undefined;
}

function createAuthorizedPagePump(params: {
    reader: IAuthorizedPdfTextExtractReader;
    maxResultBytes: number;
    assertSource: (() => Promise<void>) | undefined;
    waitForDrain: (nextItemBytes?: number, waitSignal?: AbortSignal) => Promise<void>;
    batchAbortController: AbortController;
    batchSignal: AbortSignal;
    onEmit: (page: IPageText) => void;
}) {
    let targetBytes = 0;
    let pumpedTargetBytes = 0;
    let pumpPromise: Promise<void> | null = null;
    let canceled = false;
    let hasPumpError = false;
    let pumpError: unknown = null;

    const recordPumpError = (error: unknown) => {
        if (!hasPumpError) {
            hasPumpError = true;
            pumpError = error;
        }
        if (!params.batchAbortController.signal.aborted) {
            params.batchAbortController.abort(error);
        }
    };

    const runPump = async () => {
        try {
            while (targetBytes > pumpedTargetBytes) {
                if (canceled || params.batchSignal.aborted) {
                    return;
                }
                const nextTargetBytes = targetBytes;
                if (params.assertSource) {
                    try {
                        await params.assertSource();
                    } catch (error) {
                        if (!canceled) {
                            recordPumpError(error);
                        }
                        return;
                    }
                }
                if (canceled || params.batchSignal.aborted) {
                    return;
                }
                let pages: IPageText[];
                try {
                    pages = await params.reader.readUpTo(nextTargetBytes);
                } catch (error) {
                    if (!canceled) {
                        recordPumpError(error);
                    }
                    return;
                }
                pumpedTargetBytes = nextTargetBytes;
                if (canceled || params.batchSignal.aborted) {
                    return;
                }
                for (const page of pages) {
                    try {
                        await params.waitForDrain(measurePageTextBytes(page), params.batchSignal);
                    } catch {
                        // `waitForDrain` rejects when the consumer, caller, or batch lane aborts;
                        // let the lane settle with the authoritative abort or exit outcome.
                        return;
                    }
                    if (canceled || params.batchSignal.aborted) {
                        return;
                    }
                    params.onEmit(page);
                }
            }
        } finally {
            pumpPromise = null;
            if (!canceled && !hasPumpError && !params.batchSignal.aborted && targetBytes > pumpedTargetBytes) {
                startPump();
            }
        }
    };

    const startPump = () => {
        if (pumpPromise === null && !canceled && !hasPumpError && !params.batchSignal.aborted) {
            pumpPromise = runPump();
        }
    };

    return {
        notifyBytesWritten(bytesWritten: number) {
            if (canceled || hasPumpError || params.batchSignal.aborted) {
                return;
            }
            if (!Number.isSafeInteger(bytesWritten) || bytesWritten < 0 || bytesWritten > params.maxResultBytes) {
                recordPumpError(
                    new DesktopEngineHostProtocolError(
                        'search',
                        `PDF text worker reported an out-of-bounds progress byte count (${bytesWritten} > ${params.maxResultBytes})`,
                    ),
                );
                return;
            }
            if (bytesWritten < targetBytes) {
                recordPumpError(
                    new DesktopEngineHostProtocolError(
                        'search',
                        `PDF text worker reported a decreasing progress byte count (${bytesWritten} < ${targetBytes})`,
                    ),
                );
                return;
            }
            if (bytesWritten === targetBytes) {
                return;
            }
            targetBytes = bytesWritten;
            startPump();
        },
        getHighestReportedBytes() {
            return targetBytes;
        },
        cancel() {
            canceled = true;
        },
        async drain() {
            while (pumpPromise !== null) {
                await pumpPromise;
            }
        },
        rethrowErrorIfAny() {
            if (hasPumpError) {
                throw pumpError;
            }
        },
    };
}

/**
 * Streams the requested pages through the shared `readPdfPageText` owner in
 * a hosted `pdf-text` utility-process lane with bounded V8 heap limits (96 MiB
 * old / 8 MiB young). A single lane handles the entire requested range unless
 * it hits `maxBatchBytes` or memory-pressure retirement (`doc.cleanup()` failed
 * to reclaim enough headroom), in which case it returns `{batchLimitReached:
 * true, nextPage}` and a fresh lane resumes at `nextPage`. Pages stream live
 * from the main-owned batch file as the worker reports `bytesWritten` progress
 * through a serialized source-witness-checked pump bounded by the queue budget
 * (32 MiB by default, with direct single-item handoff for individually
 * permitted larger pages). A worker OOM propagates as an extraction failure and
 * never turns into empty text.
 */
export function streamPdfWorkerPageTexts(
    pdfPath: string,
    rangeInput: IPdfPageRange,
    signal: AbortSignal | undefined,
    options: IStreamPdfWorkerPageTextsOptions,
) {
    const visiblePageOnly = options.purpose === 'visible-search';
    const brokerPriority: TStreamPdfPageTextsPriority = options.priority ?? 'background';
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
    return streamItems<IPageText>(
        async (emit, workerSignal, waitForDrain) => {
            if (normalizedSparsePages !== undefined && normalizedSparsePages.length === 0) {
                return;
            }
            if (totalRequestedPages === 0) {
                return;
            }
            const pageOpsWasmPath = resolvePageOpsBinary();
            let lastPageNumber = 0;
            let currentFirstPage = minAllowedPage;
            let remainingPages = normalizedSparsePages;
            let emittedTotalTextBytes = 0;

            while (true) {
                await waitForDrain(workerMaxBatchBytes);
                workerSignal.throwIfAborted();

                let batchPageNumbers: number[] | undefined;
                let batchFirstPage: number;
                let batchLastPage: number | undefined;
                let batchExpectedCount: number;
                if (remainingPages !== undefined) {
                    if (remainingPages.length === 0) {
                        break;
                    }
                    batchPageNumbers = remainingPages;
                    batchFirstPage = remainingPages[0]!;
                    batchLastPage = remainingPages.at(-1)!;
                    batchExpectedCount = remainingPages.length;
                } else {
                    if (rangeInput.lastPage !== undefined && currentFirstPage > rangeInput.lastPage) {
                        break;
                    }
                    batchFirstPage = currentFirstPage;
                    batchLastPage = rangeInput.lastPage;
                    batchExpectedCount =
                        batchLastPage === undefined ? Number.POSITIVE_INFINITY : Math.max(0, batchLastPage - batchFirstPage + 1);
                }
                const batchAllowedPages = batchPageNumbers !== undefined ? new Set(batchPageNumbers) : null;
                const remainingTotalTextBytes =
                    options.maxTotalTextBytes === undefined ? undefined : Math.max(0, options.maxTotalTextBytes - emittedTotalTextBytes);

                const batchOutcome = await mainJobBroker.run(
                    {
                        ownerId: 'pdf-text',
                        kind: 'pdf-text',
                        priority: brokerPriority,
                        memoryAdmissionTimeoutMs: null,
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
                        const batchDir = await mkdtemp(join(getAppTempDir(), 'evb-pdf-text-batch-'));
                        const outputPath = join(batchDir, 'extract.bin');
                        const maxResultBytes =
                            Math.max(workerMaxBatchBytes, options.maxPageBytes ?? 0) * 2 + PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES;
                        let lane: IDesktopEngineLane | null = null;
                        const batchAbortController = new AbortController();
                        const batchSignal = AbortSignal.any([workerSignal, batchAbortController.signal]);
                        const reader = createAuthorizedPdfTextExtractReader(outputPath, maxResultBytes, {
                            lastPageNumber,
                            sliceFirstPage: batchFirstPage,
                            sliceLastPage: batchLastPage ?? Number.POSITIVE_INFINITY,
                            sliceAllowedPages: batchAllowedPages,
                            sliceExpectedCount: batchExpectedCount,
                            ...(options.maxPageBytes === undefined ? {} : { maxPageBytes: options.maxPageBytes }),
                            ...(remainingTotalTextBytes === undefined ? {} : { maxTotalTextBytes: remainingTotalTextBytes }),
                        });
                        const pump = createAuthorizedPagePump({
                            reader,
                            maxResultBytes,
                            assertSource: options.assertSource,
                            waitForDrain,
                            batchAbortController,
                            batchSignal,
                            onEmit: emit,
                        });
                        let progressLastPage = lastPageNumber;
                        const abortPumpAndDrain = async (reason?: unknown) => {
                            pump.cancel();
                            if (!batchAbortController.signal.aborted) {
                                batchAbortController.abort(reason);
                            }
                            await pump.drain();
                        };
                        try {
                            lane = openPdfTextLane(
                                {
                                    kind: 'pdf-text',
                                    resourceLimits: PDF_TEXT_WORKER_RESOURCE_LIMITS,
                                    workerData: {
                                        op: 'extract-pages',
                                        pdfPath,
                                        ...(pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath }),
                                        outputPath,
                                        maxResultBytes,
                                        firstPage: batchFirstPage,
                                        ...(batchLastPage === undefined ? {} : { lastPage: batchLastPage }),
                                        visiblePageOnly,
                                        purpose: options.purpose,
                                        ...(batchPageNumbers !== undefined ? { pageNumbers: batchPageNumbers } : {}),
                                        ...(options.maxPageBytes === undefined ? {} : { maxPageBytes: options.maxPageBytes }),
                                        ...(remainingTotalTextBytes === undefined ? {} : { maxTotalTextBytes: remainingTotalTextBytes }),
                                        maxBatchBytes: workerMaxBatchBytes,
                                    },
                                },
                                { signal: batchSignal },
                            );
                            options.onTerminationProof?.(
                                lane.exitProof.then(
                                    () => true,
                                    () => false,
                                ),
                            );
                            let rawResult: unknown;
                            try {
                                rawResult = await runResultWorkerTask({
                                    workerPath: PDF_TEXT_WORKER_FILENAME,
                                    endpoint: lane,
                                    invalidPayloadMessage: 'PDF text worker returned an invalid payload',
                                    createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
                                    onProgressMessage(message) {
                                        const parsed = v.safeParse(PDF_TEXT_WORKER_PROGRESS_MESSAGE_SCHEMA, message);
                                        if (!parsed.success) {
                                            return false;
                                        }
                                        const { pageNumber, bytesWritten } = parsed.output;
                                        const inBounds =
                                            pageNumber > progressLastPage &&
                                            pageNumber >= batchFirstPage &&
                                            (batchLastPage === undefined || pageNumber <= batchLastPage) &&
                                            (batchAllowedPages === null || batchAllowedPages.has(pageNumber));
                                        if (!inBounds) {
                                            return false;
                                        }
                                        progressLastPage = pageNumber;
                                        if (bytesWritten !== undefined) {
                                            pump.notifyBytesWritten(bytesWritten);
                                        }
                                        return true;
                                    },
                                    signal: batchSignal,
                                });
                            } catch (workerError) {
                                await abortPumpAndDrain(workerError);
                                pump.rethrowErrorIfAny();
                                throw workerError;
                            }
                            const parsedResult = v.safeParse(PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA, rawResult, { abortEarly: true });
                            if (!parsedResult.success) {
                                const invalidPayloadError = new Error('PDF text worker returned an invalid payload');
                                await abortPumpAndDrain(invalidPayloadError);
                                pump.rethrowErrorIfAny();
                                throw invalidPayloadError;
                            }
                            if (parsedResult.output.resultPath !== outputPath) {
                                const pathError = new DesktopEngineHostProtocolError(
                                    'search',
                                    'PDF text worker returned an unauthorized result path',
                                );
                                await abortPumpAndDrain(pathError);
                                pump.rethrowErrorIfAny();
                                throw pathError;
                            }
                            if (
                                !Number.isSafeInteger(parsedResult.output.resultBytes) ||
                                parsedResult.output.resultBytes < 0 ||
                                parsedResult.output.resultBytes > maxResultBytes
                            ) {
                                const boundsError = new DesktopEngineHostProtocolError(
                                    'search',
                                    `PDF text worker returned an out-of-bounds result length (${parsedResult.output.resultBytes} > ${maxResultBytes})`,
                                );
                                await abortPumpAndDrain(boundsError);
                                pump.rethrowErrorIfAny();
                                throw boundsError;
                            }
                            if (parsedResult.output.resultBytes < pump.getHighestReportedBytes()) {
                                const watermarkError = new DesktopEngineHostProtocolError(
                                    'search',
                                    'PDF text worker returned a result length smaller than reported bytes written',
                                );
                                await abortPumpAndDrain(watermarkError);
                                pump.rethrowErrorIfAny();
                                throw watermarkError;
                            }
                            await pump.drain();
                            pump.rethrowErrorIfAny();
                            workerSignal.throwIfAborted();
                            const finishedBatch = await reader.finish(parsedResult.output);
                            if (options.assertSource) {
                                await options.assertSource();
                            }
                            for (const page of finishedBatch.remainingPages) {
                                await waitForDrain(measurePageTextBytes(page));
                                workerSignal.throwIfAborted();
                                emit(page);
                            }
                            lastPageNumber = finishedBatch.lastPageNumber;
                            emittedTotalTextBytes += finishedBatch.totalTextBytes;
                            return {
                                result: parsedResult.output,
                                sawOverBudget: finishedBatch.sawOverBudget,
                                batchEmitted: finishedBatch.recordCount,
                            };
                        } finally {
                            await abortPumpAndDrain();
                            await reader.close();
                            await cleanupBatchDirAfterLaneExit(batchDir, lane);
                        }
                    },
                );

                const { result: batchResult, sawOverBudget, batchEmitted } = batchOutcome;

                if (sawOverBudget) {
                    break;
                }
                if (options.shouldContinueAfterBatch && !options.shouldContinueAfterBatch()) {
                    break;
                }
                if (batchResult.batchLimitReached === true) {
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
                    await waitForDrain(workerMaxBatchBytes);
                    workerSignal.throwIfAborted();
                    if (options.shouldContinueAfterBatch && !options.shouldContinueAfterBatch()) {
                        break;
                    }
                    continue;
                }
                break;
            }
        },
        signal,
        {
            maxBufferedBytes,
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
 * through the shared `readPdfPageText` owner without launching a text
 * worker for admitted pages. Returns `null` when the shared owner declines the
 * bypass (for example, a cropped or unknown-crop visible-search page) so the
 * page stays in the text worker list.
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
    let needsPageExtraction = false;
    const result = await readPdfPageText(
        {
            getTextContent() {
                needsPageExtraction = true;
                return Promise.reject(new Error(EVB_BYPASS_SENTINEL_ERROR));
            },
        },
        {
            purpose,
            visibility,
            evbLayer,
            ...(cropStatus === undefined ? {} : { cropStatus }),
            ...(maxPageBytes === undefined ? {} : { maxOutputBytes: maxPageBytes }),
            ...(signal === undefined ? {} : { signal }),
        },
    );
    if (needsPageExtraction) {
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
    const {
        signal,
        visiblePageOnly = false,
        purpose,
        priority,
        maxPageBytes,
        maxTotalTextBytes,
        maxTotalTextLength,
        ...pageRange
    } = options;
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
                priority,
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
    priority: TStreamPdfPageTextsPriority = 'background',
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
    // Working copies are normally decrypted at open. Direct path reads can
    // encounter an encrypted original, before the worker emits any pages.
    let decrypted: IPdfDerivedView | undefined;
    async function* readWorkerPages(rangeInput: IPdfPageRange, options: IStreamPdfWorkerPageTextsOptions) {
        if (!decrypted) {
            try {
                yield* streamPdfWorkerPageTexts(pdfPath, rangeInput, signal, { ...options, assertSource });
                return;
            } catch (error) {
                if (
                    maxReportedProgressPage > 0 ||
                    !hasNativeErrorCode(error) ||
                    error.code !== 'encrypted' ||
                    getUnprovenNativeTerminationDetail(error) !== undefined
                ) {
                    throw error;
                }
                decrypted = await createPdfDerivedView({
                    kind: 'decrypt-empty-password',
                    sourcePath: pdfPath,
                    assertRevisionCurrent: assertSource,
                    ownerId: 'pdf-text',
                    priority,
                    ...(signal ? { signal } : {}),
                });
            }
        }
        yield* streamPdfWorkerPageTexts(decrypted.path, rangeInput, signal, {
            ...options,
            assertSource: decrypted.assertCurrent,
            onTerminationProof: decrypted.trackConsumerTerminationProof,
        });
    }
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
            const groupWindows = groups[groupIndex]!;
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
                    log.warn('OCR visibility unavailable, reading pages through the Rust text worker', { message: inspection.message });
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
            // bypass candidates. The text worker handles CropBox clipping directly for all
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
                        log.warn('Visible-page crop geometry unavailable for EVB OCR bypass, using the Rust text worker', {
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

            const decodedPages = [...decoded.values()]
                .filter((page) => firstDecodedOverBudgetPage === null || page.pageNumber <= firstDecodedOverBudgetPage)
                .sort((left, right) => left.pageNumber - right.pageNumber);
            const undecodedPages = groupPages.filter(
                (pageNumber) =>
                    !decoded.has(pageNumber) && (firstDecodedOverBudgetPage === null || pageNumber < firstDecodedOverBudgetPage),
            );

            if (firstDecodedOverBudgetPage === null && inspectionAvailable && groupIndex + 1 < groups.length) {
                prefetchedIndex = groupIndex + 1;
                prefetchedInspection = startGroupInspection(groupIndex + 1);
            }

            if (undecodedPages.length === 0) {
                for (const page of decodedPages) {
                    signal?.throwIfAborted();
                    await assertSource();
                    const checked = consumeTotalTextBytes(page);
                    const crossedTotalBudget = exceedsTotalTextBudget(checked.page);
                    reportProgress(checked.page.pageNumber);
                    yield checked.page;
                    if (checked.exceeded || crossedTotalBudget) {
                        return;
                    }
                }
                continue;
            }

            let decodedIndex = 0;
            const firstUndecodedPage = undecodedPages[0]!;
            while (decodedIndex < decodedPages.length && decodedPages[decodedIndex]!.pageNumber < firstUndecodedPage) {
                signal?.throwIfAborted();
                await assertSource();
                const checked = consumeTotalTextBytes(decodedPages[decodedIndex]!);
                decodedIndex += 1;
                const crossedTotalBudget = exceedsTotalTextBudget(checked.page);
                reportProgress(checked.page.pageNumber);
                yield checked.page;
                if (checked.exceeded || crossedTotalBudget) {
                    return;
                }
            }

            const useSparsePageNumbers =
                groupWindows.some((window) => window.pages !== undefined) || decoded.size > 0 || firstDecodedOverBudgetPage !== null;
            const remainingTotalTextBytes = maxTotalTextBytes === undefined ? undefined : Math.max(0, maxTotalTextBytes - totalTextBytes);
            let emittedFromWorker = 0;
            let stoppedOverBudget = false;
            let deferredOverBudgetPage: IPageText | null = null;
            for await (const page of readWorkerPages(
                {
                    firstPage: firstUndecodedPage,
                    lastPage: undecodedPages.at(-1)!,
                },
                {
                    purpose,
                    priority,
                    ...(useSparsePageNumbers ? { pageNumbers: undecodedPages } : {}),
                    ...(maxPageBytes === undefined ? {} : { maxPageBytes }),
                    ...(remainingTotalTextBytes === undefined ? {} : { maxTotalTextBytes: remainingTotalTextBytes }),
                    shouldContinueAfterBatch: () => deferredOverBudgetPage === null,
                },
            )) {
                if (deferredOverBudgetPage !== null) {
                    // Drain the active lane so its batch witness is verified before emitting a
                    // deferred budget stop triggered by an interleaved decoded or aggregate limit.
                    continue;
                }
                while (decodedIndex < decodedPages.length && decodedPages[decodedIndex]!.pageNumber < page.pageNumber) {
                    signal?.throwIfAborted();
                    await assertSource();
                    const checked = consumeTotalTextBytes(decodedPages[decodedIndex]!);
                    decodedIndex += 1;
                    if (checked.exceeded && checked.page.overBudget === true) {
                        deferredOverBudgetPage = checked.page;
                        break;
                    }
                    const crossedTotalBudget = exceedsTotalTextBudget(checked.page);
                    reportProgress(checked.page.pageNumber);
                    yield checked.page;
                    if (checked.exceeded || crossedTotalBudget) {
                        stoppedOverBudget = true;
                        break;
                    }
                }
                if (deferredOverBudgetPage !== null) {
                    continue;
                }
                if (stoppedOverBudget) {
                    break;
                }
                signal?.throwIfAborted();
                await assertSource();
                emittedFromWorker += 1;
                const checked = consumeTotalTextBytes(page);
                if (checked.exceeded && page.overBudget !== true) {
                    deferredOverBudgetPage = checked.page;
                    continue;
                }
                const crossedTotalBudget = exceedsTotalTextBudget(checked.page);
                reportProgress(checked.page.pageNumber);
                yield checked.page;
                if (checked.exceeded || crossedTotalBudget) {
                    stoppedOverBudget = true;
                    break;
                }
            }
            if (deferredOverBudgetPage !== null) {
                signal?.throwIfAborted();
                await assertSource();
                reportProgress(deferredOverBudgetPage.pageNumber);
                yield deferredOverBudgetPage;
                return;
            }
            if (stoppedOverBudget) {
                return;
            }
            while (decodedIndex < decodedPages.length) {
                signal?.throwIfAborted();
                await assertSource();
                const checked = consumeTotalTextBytes(decodedPages[decodedIndex]!);
                decodedIndex += 1;
                const crossedTotalBudget = exceedsTotalTextBudget(checked.page);
                reportProgress(checked.page.pageNumber);
                yield checked.page;
                if (checked.exceeded || crossedTotalBudget) {
                    return;
                }
            }
            if (emittedFromWorker < undecodedPages.length) {
                return;
            }
        }
    } finally {
        prefetchController.abort();
        await pageSizeStore?.close().catch(() => undefined);
        // Release any worker-cached visibility session asynchronously so a
        // completed or canceled search never stalls behind an unrelated
        // long-running page operation on the worker that held the session.
        void visibilitySession.close().catch(() => undefined);
        await decrypted?.dispose();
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

function isPropagatedOcrProbeError(error: unknown, signal: AbortSignal) {
    return (
        signal.aborted ||
        isAbortError(error) ||
        isStaleRevisionError(error) ||
        getUnprovenNativeTerminationDetail(error) !== undefined ||
        hasDesktopEngineHostErrorCause(error)
    );
}

/**
 * Probes OCR-supersession text across caller-batched contiguous page windows
 * inside the hosted `pdf-text` lane (`op: 'probe-ocr-batch'`) on the Search
 * utility process, keeping text extraction off the Electron main event loop
 * and enforcing parent-side cancellation and per-batch deadlines by terminating
 * the lane on cancel or timeout. Fails closed per batch on probe/timeout errors
 * without conflating them with empty pages, and propagates abort, stale-revision,
 * unproven-termination, and typed host-loss/protocol errors.
 */
export async function probePdfOcrPageBatches(input: {
    pdfPath: string;
    batches: readonly IPdfOcrProbeBatch[];
    timeoutMs: number;
    maxOutputBytes: number;
    signal: AbortSignal;
    onWarning: (message: string) => void;
}): Promise<Map<number, TPdfPageTextResult>> {
    const probeResults = new Map<number, TPdfPageTextResult>();
    if (input.batches.length === 0) {
        return probeResults;
    }

    const pageOpsWasmPath = resolvePageOpsBinary();

    for (const batch of input.batches) {
        if (input.signal.aborted) {
            throw abortErrorFromSignal(input.signal);
        }
        const batchDir = await mkdtemp(join(getAppTempDir(), 'evb-pdf-text-probe-'));
        const outputPath = join(batchDir, 'probe.bin');
        const maxResultBytes = input.maxOutputBytes * 2 + PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES;
        let lane: IDesktopEngineLane | null = null;
        try {
            lane = openPdfTextLane(
                {
                    kind: 'pdf-text',
                    workerData: {
                        op: 'probe-ocr-batch',
                        pdfPath: input.pdfPath,
                        ...(pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath }),
                        outputPath,
                        maxResultBytes,
                        firstPage: batch.firstPage,
                        lastPage: batch.lastPage,
                        maxOutputBytes: input.maxOutputBytes,
                    },
                },
                {
                    signal: input.signal,
                    startupTimeoutMs: input.timeoutMs,
                },
            );
            const batchMeta = await runResultWorkerTask({
                workerPath: PDF_TEXT_WORKER_FILENAME,
                endpoint: lane,
                timeoutMs: input.timeoutMs,
                signal: input.signal,
                invalidPayloadMessage: 'PDF text worker returned an invalid OCR probe payload',
                invalidResultMessage: 'PDF text worker returned an invalid OCR probe result',
                createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
                decodeResult(data) {
                    const parsed = v.safeParse(PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA, data, { abortEarly: true });
                    return parsed.success ? parsed.output : null;
                },
            });
            const batchOutput = await readAuthorizedPdfTextOcrProbeBatch(outputPath, maxResultBytes, batchMeta, {
                firstPage: batch.firstPage,
                lastPage: batch.lastPage,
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
                probeResults.set(pageNumber, { status: 'unavailable', reason: 'extraction-failed', message: reason });
            }
            input.onWarning(formatExistingTextProbeFailure(batch.firstPage, batch.lastPage, reason));
        } finally {
            await cleanupBatchDirAfterLaneExit(batchDir, lane);
        }
    }

    return probeResults;
}

const APPENDED_TEXT_BOXES_DEFAULT_TIMEOUT_MS = 2 * 60 * 1000;
const APPENDED_TEXT_BOXES_MAX_RESULT_BYTES = 32 * 1024 * 1024;

/**
 * Extracts normalized painted-text boxes for `pageNumbers` inside the hosted
 * `pdf-text` worker lane to keep extraction off the main event loop.
 */
export async function extractPdfAppendedPageTextBoxes(input: {
    pdfPath: string;
    increment: Uint8Array;
    pageNumbers: readonly number[];
    timeoutMs?: number;
    maxResultBytes?: number;
    signal?: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    const orderedPages = Array.from(new Set(input.pageNumbers)).sort((left, right) => left - right);
    if (orderedPages.length === 0) {
        return boxesByPage;
    }

    const pageOpsWasmPath = resolvePageOpsBinary();
    const timeoutMs = input.timeoutMs ?? APPENDED_TEXT_BOXES_DEFAULT_TIMEOUT_MS;
    const maxResultBytes = input.maxResultBytes ?? APPENDED_TEXT_BOXES_MAX_RESULT_BYTES;

    let pendingPages = orderedPages;
    while (pendingPages.length > 0) {
        if (input.signal?.aborted) {
            throw abortErrorFromSignal(input.signal);
        }
        const batchPages = pendingPages.slice(0, VISIBILITY_PAGE_WINDOW_SIZE);
        const batchDir = await mkdtemp(join(getAppTempDir(), 'evb-pdf-text-boxes-'));
        const outputPath = join(batchDir, 'boxes.bin');
        let lane: IDesktopEngineLane | null = null;
        try {
            let incrementPath: string | undefined;
            if (input.increment.byteLength > 0) {
                incrementPath = join(batchDir, 'increment.bin');
                await writeFile(incrementPath, input.increment, { mode: 0o600 });
            }
            lane = openPdfTextLane(
                {
                    kind: 'pdf-text',
                    resourceLimits: PDF_TEXT_WORKER_RESOURCE_LIMITS,
                    workerData: {
                        op: 'extract-appended-text-boxes',
                        pdfPath: input.pdfPath,
                        ...(pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath }),
                        outputPath,
                        maxResultBytes,
                        pageNumbers: batchPages,
                        ...(incrementPath === undefined ? {} : { incrementPath }),
                    },
                },
                {
                    ...(input.signal === undefined ? {} : { signal: input.signal }),
                    startupTimeoutMs: timeoutMs,
                },
            );
            const batchMeta = await runResultWorkerTask({
                workerPath: PDF_TEXT_WORKER_FILENAME,
                endpoint: lane,
                timeoutMs,
                ...(input.signal === undefined ? {} : { signal: input.signal }),
                invalidPayloadMessage: 'PDF text worker returned an invalid appended text-box payload',
                invalidResultMessage: 'PDF text worker returned an invalid appended text-box result',
                createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
                decodeResult(data) {
                    const parsed = v.safeParse(PDF_TEXT_WORKER_APPENDED_BOXES_RESULT_SCHEMA, data, { abortEarly: true });
                    return parsed.success ? parsed.output : null;
                },
            });
            const batchBoxes = await readAuthorizedPdfTextAppendedBoxesBatch(outputPath, maxResultBytes, batchMeta, new Set(batchPages));
            for (const [pageNumber, boxes] of batchBoxes) {
                boxesByPage.set(pageNumber, boxes);
            }
            if (batchMeta.nextPage !== undefined) {
                const resumeIndex = batchPages.indexOf(batchMeta.nextPage);
                if (resumeIndex <= 0 || batchBoxes.size === 0 || batchBoxes.has(batchMeta.nextPage)) {
                    throw new DesktopEngineHostProtocolError(
                        'search',
                        `PDF appended text-box worker returned an invalid continuation page (${batchMeta.nextPage})`,
                    );
                }
                pendingPages = pendingPages.slice(resumeIndex);
            } else {
                pendingPages = pendingPages.slice(batchPages.length);
            }
        } finally {
            await cleanupBatchDirAfterLaneExit(batchDir, lane);
        }
    }

    if (input.signal?.aborted) {
        throw abortErrorFromSignal(input.signal);
    }

    return boxesByPage;
}
