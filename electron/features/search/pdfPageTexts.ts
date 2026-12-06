import {existsSync} from 'node:fs';
import {mkdtemp, open, rm, stat, type FileHandle} from 'node:fs/promises';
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
// WASM load), independent of the 32-page PDF.js text-worker lifetime.
const VISIBILITY_PAGE_WINDOW_SIZE = 256;
// One native visibility load inspects the pages of this many windows. Loading
// a large scan takes most of a second and up to twice its size in memory, and
// the report of 1,024 densely recognized pages stays within its byte limit.
const VISIBILITY_WINDOWS_PER_LOAD = 4;
const PDFJS_WORKER_MAX_PAGES = 32;
const PDFJS_WORKER_RESOURCE_LIMITS = {
    maxOldGenerationSizeMb: 48,
    maxYoungGenerationSizeMb: 8,
} as const;
const PDF_TEXT_STREAM_MAX_BUFFERED_BYTES = 32 * 1024 * 1024;
const WINDOW_STAGE_MAX_MEMORY_BYTES = 16 * 1024 * 1024;
// Measured worst-case incremental RSS in Electron main across book256, mixed512
// (catalog + visible-search), and densepage100k is 159.69 MiB (mixed512 catalog);
// 159.69 * 1.10 = 175.66 MiB -> 176 MiB.
const PDF_TEXT_WORKER_ESTIMATED_RESIDENT_BYTES = 176 * 1024 * 1024;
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
    /** Optional aggregate catalog text-length ceiling checked during window staging to stop remaining worker batches early. */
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
    return isTestRuntime && totalRequestedPages !== undefined && totalRequestedPages >= 1 && totalRequestedPages <= PDFJS_WORKER_MAX_PAGES;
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
    /** Optional queue ceiling before starting another worker. Defaults to 32 MiB. */
    maxBufferedBytes?: number | undefined;
    /** Optional source witness validator run before and after each worker batch before publishing. */
    assertSource?: (() => Promise<void>) | undefined;
}

/**
 * Streams the requested pages through the shared `readPdfjsPageText` owner in
 * isolated worker threads, partitioning by at most 32 requested pages per
 * worker with bounded V8 heap limits (48 MiB old / 8 MiB young). A worker OOM
 * propagates as an extraction failure and never turns into empty text. When a
 * worker hits its batch transport cap after emitting at least one page, a fresh
 * worker resumes at `nextPage`. Both worker launch and staged-page admission
 * enforce the queue budget (32 MiB by default), with direct single-item
 * handoff if an individually permitted page exceeds the queue cap.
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
    const workerMaxBatchBytes = options.maxBatchBytes ?? PDF_TEXT_STREAM_MAX_BUFFERED_BYTES;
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
            const admitStagedPages = async (stagedPages: Array<IPageText | undefined>) => {
                for (let index = 0; index < stagedPages.length; index += 1) {
                    const staged = stagedPages[index]!;
                    stagedPages[index] = undefined;
                    await waitForDrain(measurePageTextBytes(staged));
                    workerSignal.throwIfAborted();
                    emittedAny = true;
                    emit(staged);
                }
            };

            while (true) {
                await waitForDrain();
                workerSignal.throwIfAborted();

                let slicePageNumbers: number[] | undefined;
                let sliceFirstPage: number;
                let sliceLastPage: number;
                let sliceExpectedCount: number;
                if (remainingPages !== undefined) {
                    if (remainingPages.length === 0) {
                        break;
                    }
                    slicePageNumbers = remainingPages.slice(0, PDFJS_WORKER_MAX_PAGES);
                    sliceFirstPage = slicePageNumbers[0]!;
                    sliceLastPage = slicePageNumbers.at(-1)!;
                    sliceExpectedCount = slicePageNumbers.length;
                } else {
                    if (rangeInput.lastPage !== undefined && currentFirstPage > rangeInput.lastPage) {
                        break;
                    }
                    sliceFirstPage = currentFirstPage;
                    sliceLastPage =
                        rangeInput.lastPage === undefined
                            ? sliceFirstPage + PDFJS_WORKER_MAX_PAGES - 1
                            : Math.min(rangeInput.lastPage, sliceFirstPage + PDFJS_WORKER_MAX_PAGES - 1);
                    sliceExpectedCount = sliceLastPage - sliceFirstPage + 1;
                }
                const sliceAllowedPages = slicePageNumbers !== undefined ? new Set(slicePageNumbers) : null;

                let batchEmitted = 0;
                let sawOverBudget = false;
                let batchResult: {batchLimitReached: boolean; nextPage?: number | undefined} | undefined;
                let batchStagedPages: Array<IPageText | undefined> = [];

                try {
                    const batchOutcome = await mainJobBroker.run(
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
                            const stagedPages: Array<IPageText | undefined> = [];
                            let batchLastPage = lastPageNumber;
                            const rawResult = await runResultWorkerTask({
                                workerPath,
                                workerData: {
                                    pdfPath,
                                    pdfjsAssetRoot,
                                    firstPage: sliceFirstPage,
                                    lastPage: sliceLastPage,
                                    visiblePageOnly,
                                    purpose: options.purpose,
                                    ...(slicePageNumbers !== undefined ? {pageNumbers: slicePageNumbers} : {}),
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
                                        page.pageNumber > batchLastPage &&
                                        page.pageNumber >= sliceFirstPage &&
                                        page.pageNumber <= sliceLastPage &&
                                        (sliceAllowedPages === null || sliceAllowedPages.has(page.pageNumber));
                                    if (!inBounds) {
                                        return false;
                                    }
                                    batchLastPage = page.pageNumber;
                                    batchEmitted += 1;
                                    if (page.overBudget === true) {
                                        sawOverBudget = true;
                                    }
                                    stagedPages.push({
                                        pageNumber: page.pageNumber,
                                        text: page.text,
                                        ...(page.overBudget === true ? {overBudget: true as const} : {}),
                                    });
                                    return true;
                                },
                                signal: workerSignal,
                            });
                            const parsedResult = v.safeParse(PDF_TEXT_WORKER_RESULT_SCHEMA, rawResult);
                            if (!parsedResult.success) {
                                throw new Error('PDF text worker returned an invalid payload');
                            }
                            if (options.assertSource) {
                                await options.assertSource();
                            }
                            lastPageNumber = batchLastPage;
                            return {
                                result: parsedResult.output,
                                stagedPages,
                            };
                        },
                    );
                    batchResult = batchOutcome.result;
                    batchStagedPages = batchOutcome.stagedPages;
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
                        let fallbackFirstPage = sliceFirstPage;
                        let fallbackPages = remainingPages;
                        while (true) {
                            await waitForDrain();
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
                                    let fallbackEmitted = 0;
                                    let fallbackOverBudget = false;
                                    const stagedFallback: Array<IPageText | undefined> = [];
                                    const extractResult = await extractPdfjsPageTexts(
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
                                            stagedFallback.push(page);
                                        },
                                        workerSignal,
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
                                    if (options.assertSource) {
                                        await options.assertSource();
                                    }
                                    return {
                                        extractResult,
                                        stagedFallback,
                                        fallbackEmitted,
                                        fallbackOverBudget,
                                    };
                                },
                            );
                            await admitStagedPages(fallbackOutcome.stagedFallback);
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

                await admitStagedPages(batchStagedPages);

                if (sawOverBudget) {
                    break;
                }
                if (batchResult?.batchLimitReached === true) {
                    const nextPage = batchResult.nextPage;
                    if (
                        batchEmitted === 0 ||
                        nextPage === undefined ||
                        nextPage <= lastPageNumber ||
                        nextPage < sliceFirstPage ||
                        nextPage > sliceLastPage ||
                        (sliceAllowedPages !== null && !sliceAllowedPages.has(nextPage))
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
                if (batchEmitted < sliceExpectedCount) {
                    break;
                }
                if (remainingPages !== undefined) {
                    remainingPages = remainingPages.slice(slicePageNumbers!.length);
                    if (remainingPages.length === 0) {
                        break;
                    }
                } else {
                    if (rangeInput.lastPage !== undefined && sliceLastPage >= rangeInput.lastPage) {
                        break;
                    }
                    currentFirstPage = sliceLastPage + 1;
                }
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

async function writeFull(handle: FileHandle, buffer: Buffer) {
    let offset = 0;
    while (offset < buffer.byteLength) {
        const {bytesWritten} = await handle.write(buffer, offset, buffer.byteLength - offset);
        if (bytesWritten <= 0) {
            throw new Error('Failed to write staged PDF page text record');
        }
        offset += bytesWritten;
    }
}

async function readExact(handle: FileHandle, buffer: Buffer, position: number): Promise<number> {
    let offset = 0;
    while (offset < buffer.byteLength) {
        const {bytesRead} = await handle.read(buffer, offset, buffer.byteLength - offset, position + offset);
        if (bytesRead === 0) {
            return offset;
        }
        offset += bytesRead;
    }
    return offset;
}

async function writeStagedPageRecord(handle: FileHandle, page: IPageText) {
    const payload = Buffer.from(JSON.stringify(page), 'utf8');
    const header = Buffer.allocUnsafe(4);
    header.writeUInt32LE(payload.byteLength, 0);
    await writeFull(handle, header);
    await writeFull(handle, payload);
}

/**
 * Holds one visibility window's extracted pages until every worker batch for
 * that window passes source-witness validation, spilling to a scratch file
 * under `getAppTempDir()` if the window exceeds its in-memory staging cap.
 */
function createWindowPageStager(maxMemoryBytes: number) {
    const inMemoryPages: Array<IPageText | undefined> = [];
    let inMemoryBytes = 0;
    let spillDir: string | null = null;
    let spillHandle: FileHandle | null = null;

    async function ensureSpillHandle(): Promise<FileHandle> {
        if (spillHandle !== null) {
            return spillHandle;
        }
        spillDir = await mkdtemp(join(getAppTempDir(), 'evb-pdf-text-stage-'));
        spillHandle = await open(join(spillDir, 'window.bin'), 'w+');
        for (let index = 0; index < inMemoryPages.length; index += 1) {
            const bufferedPage = inMemoryPages[index]!;
            inMemoryPages[index] = undefined;
            await writeStagedPageRecord(spillHandle, bufferedPage);
        }
        inMemoryPages.length = 0;
        inMemoryBytes = 0;
        return spillHandle;
    }

    return {
        async push(page: IPageText) {
            const pageBytes = measurePageTextBytes(page);
            if (spillHandle !== null || inMemoryBytes + pageBytes > maxMemoryBytes) {
                const handle = await ensureSpillHandle();
                await writeStagedPageRecord(handle, page);
                return;
            }
            inMemoryPages.push(page);
            inMemoryBytes += pageBytes;
        },
        async *drain(signal?: AbortSignal): AsyncGenerator<IPageText> {
            if (spillHandle === null) {
                for (let index = 0; index < inMemoryPages.length; index += 1) {
                    signal?.throwIfAborted();
                    const page = inMemoryPages[index]!;
                    inMemoryPages[index] = undefined;
                    yield page;
                }
                inMemoryPages.length = 0;
                inMemoryBytes = 0;
                return;
            }
            let position = 0;
            const header = Buffer.allocUnsafe(4);
            while (true) {
                signal?.throwIfAborted();
                const headerBytes = await readExact(spillHandle, header, position);
                if (headerBytes === 0) {
                    break;
                }
                if (headerBytes < 4) {
                    throw new Error('Truncated staged PDF page text record header');
                }
                position += 4;
                const payloadLength = header.readUInt32LE(0);
                const payload = Buffer.allocUnsafe(payloadLength);
                const payloadBytes = await readExact(spillHandle, payload, position);
                if (payloadBytes < payloadLength) {
                    throw new Error('Truncated staged PDF page text record payload');
                }
                position += payloadLength;
                yield JSON.parse(payload.toString('utf8')) as IPageText;
            }
        },
        async dispose() {
            inMemoryPages.length = 0;
            inMemoryBytes = 0;
            const handle = spillHandle;
            spillHandle = null;
            if (handle !== null) {
                await handle.close().catch(() => undefined);
            }
            const dir = spillDir;
            spillDir = null;
            if (dir !== null) {
                await rm(dir, {recursive: true, force: true}).catch(() => undefined);
            }
        },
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
    let stagedTotalTextLength = 0;
    const exceedsTotalTextBudget = (page: IPageText) => {
        if (maxTotalTextLength === undefined) {
            return false;
        }
        stagedTotalTextLength += measureCatalogPageTextLength(page);
        return stagedTotalTextLength > maxTotalTextLength;
    };
    const assertSource = pinnedAssertSource ?? (await createPdfSourceWitness(pdfPath));
    let inspection: TOcrPdfTextVisibilityAnalysis = {
        status: 'available',
        visibility: new Map(),
    };
    let inspectedWindows = 0;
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
        for (const [index, window] of windows.entries()) {
            signal?.throwIfAborted();
            await assertSource();
            // Starting a window reports its first page so progress advances while
            // grouped visibility inspection runs ahead of text extraction.
            reportProgress(window.firstPage);
            if (index >= inspectedWindows) {
                inspectedWindows = index + VISIBILITY_WINDOWS_PER_LOAD;
                inspection = await visibilitySession.inspectPages(
                    windows
                        .slice(index, inspectedWindows)
                        .flatMap((later) => (later.pages ? [...later.pages] : range(later.firstPage, later.lastPage + 1))),
                    signal,
                );
                if (inspection.status === 'degraded') {
                    log.warn('OCR visibility unavailable, reading pages through PDF.js', {message: inspection.message});
                    if (inspection.reason !== 'native-tool-failed') {
                        inspectedWindows = windows.length;
                        void visibilitySession.close().catch(() => undefined);
                    }
                }
            }
            const windowPages = window.pages ? [...window.pages] : range(window.firstPage, window.lastPage + 1);
            const evbCandidatePages = windowPages.filter((pageNumber) => {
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
            const undecodedPages = windowPages.filter(
                (pageNumber) =>
                    !decoded.has(pageNumber) && (firstDecodedOverBudgetPage === null || pageNumber < firstDecodedOverBudgetPage),
            );

            if (undecodedPages.length === 0) {
                await assertSource();
                for (const page of decodedPages) {
                    signal?.throwIfAborted();
                    reportProgress(page.pageNumber);
                    const crossedTotalBudget = exceedsTotalTextBudget(page);
                    yield page;
                    if (page.overBudget === true || crossedTotalBudget) {
                        return;
                    }
                }
                continue;
            }

            const stager = createWindowPageStager(WINDOW_STAGE_MAX_MEMORY_BYTES);
            try {
                const useSparsePageNumbers = window.pages !== undefined || decoded.size > 0 || firstDecodedOverBudgetPage !== null;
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
                        const decodedPage = decodedPages[decodedIndex]!;
                        decodedIndex += 1;
                        await stager.push(decodedPage);
                        reportProgress(decodedPage.pageNumber);
                        if (decodedPage.overBudget === true || exceedsTotalTextBudget(decodedPage)) {
                            stoppedOverBudget = true;
                            break;
                        }
                    }
                    if (stoppedOverBudget) {
                        break;
                    }
                    signal?.throwIfAborted();
                    await stager.push(page);
                    reportProgress(page.pageNumber);
                    emittedFromPdfjs += 1;
                    if (page.overBudget === true || exceedsTotalTextBudget(page)) {
                        stoppedOverBudget = true;
                        break;
                    }
                }
                if (!stoppedOverBudget) {
                    while (decodedIndex < decodedPages.length) {
                        signal?.throwIfAborted();
                        const decodedPage = decodedPages[decodedIndex]!;
                        decodedIndex += 1;
                        await stager.push(decodedPage);
                        reportProgress(decodedPage.pageNumber);
                        if (decodedPage.overBudget === true || exceedsTotalTextBudget(decodedPage)) {
                            stoppedOverBudget = true;
                            break;
                        }
                    }
                }
                signal?.throwIfAborted();
                await assertSource();
                for await (const stagedPage of stager.drain(signal)) {
                    signal?.throwIfAborted();
                    yield stagedPage;
                    if (stagedPage.overBudget === true) {
                        return;
                    }
                }
                if (stoppedOverBudget || emittedFromPdfjs < undecodedPages.length) {
                    return;
                }
            } finally {
                await stager.dispose();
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
    const failClosed = (firstPage: number, lastPage: number, reason: string) => {
        for (let pageNumber = firstPage; pageNumber <= lastPage; pageNumber += 1) {
            probeResults.set(pageNumber, {
                status: 'unavailable',
                reason: 'extraction-failed',
                message: reason,
            });
        }
        input.onWarning(`Existing-text probe failed for pages ${firstPage}-${lastPage}; they were left untouched: ${reason}`);
    };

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
            failClosed(batch.firstPage, batch.lastPage, getErrorMessage(err));
        }
    }

    return probeResults;
}
