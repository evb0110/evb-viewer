import type {IPdfDocument, IPdfPage, IPdfViewport} from '@app/types/pdfDocument';
import type {TBrowserOcrImage, TBrowserOcrRecognizeImagePayload} from '@contracts/browserOcrEngine';
import {limitAsync} from 'es-toolkit/promise';
import {assembleBrowserPdfRasterPpm} from '@app/platform/browser-api/assembleBrowserPdfRasterPpm';
import {
    analyzeBrowserOcrLayout,
    analyzeBrowserOcrTableGridInWorker,
    BrowserOcrCanonicalRasterLostError,
    BrowserOcrEngineUnavailableError,
    detectBrowserOcrOrientationInWorker,
    getBrowserOcrRecognizeLaneCount,
    preprocessBrowserOcrRaster,
    releaseBrowserOcrCanonicalRaster,
    resolveBrowserOcrLanes,
    runBrowserOcrEngine,
    takeBrowserOcrCanonicalRaster,
} from '@app/platform/browser-api/browserOcrEngineClient';
import {cropPnmBytes, rotatePnmQuarterTurns} from '@ocr-core/ppmRaster';
import {createBrowserOcrCheckpointStore} from '@app/platform/browser-api/browserOcrCheckpoints';
import {ensureBrowserOcrModel, isBrowserOcrStorageFullError, readCachedOcrModel} from '@app/platform/browser-api/browserOcrModels';
import {getBrowserOcrRasterSize, readBrowserOcrPageSourceDpi, renderBrowserOcrRaster} from '@app/platform/browser-api/browserOcrRaster';
import {openBrowserPdfRevision} from '@app/platform/browser-api/browserPdfRevision';
import {
    allocateBrowserOcrRustRasterSessionId,
    closeBrowserOcrRustRasterSession,
    tryRenderBrowserOcrRustRaster,
} from '@app/platform/browser-api/browserOcrRustRaster';
import {
    allocateBrowserOcrVisibilitySessionId,
    closeBrowserOcrVisibilitySession,
    isRepeatHybridVisibility,
    openBrowserEvbStrippedPdfForPages,
    readBrowserOcrVisibility,
    resolveBrowserPagePaintedBoxes,
} from '@app/platform/browser-api/browserOcrVisibility';
import {loadBrowserPdfDocument} from '@app/platform/browser-api/loadBrowserPdfDocument';
import {getPdfPageWithAbort} from '@app/platform/browser-api/pdfPageAbort';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {appendPdfMutationsToStoreFile} from '@app/platform/browser/browserStorePort';
import {sha256Hex} from '@app/platform/browser/browserStagedArtifact';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getErrorMessage} from '@app/utils/error';
import {resolvePerformanceProfile} from '@app/utils/performanceProfile';
import {isBrowserPageOpsWasmFailure, type IOcrTextLayerInstructions} from '@contracts/browserPageOpsWorker';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import type {
    IOcrDiagnostic,
    IOcrModelDownloadProgress,
    IOcrProgress,
    IOcrSearchablePdfOptions,
    IOcrSearchablePdfPage,
    TOcrProgressPhase,
    TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import {
    EARLY_PRINT_MODEL_CODES,
    OCR_LANGUAGE_MODEL_BYTES,
    type TOcrLanguageCode,
    type TOcrModelCode,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';
import {ocrAffineFromMatrix} from '@contracts/ocrStructuredPageLayer';
import {requirePageNumber} from '@contracts/pageNumbers';
import {assertOcrPageSelectionWithinDocument} from '@contracts/ocrRequestValidation';
import {getOcrPageSelectionCount, iterateOcrPageRequestBatches} from '@ocr-core/ocrPageSelection';
import {createOcrPreprocessingGeometryDiagnostic, getOcrScanCleanupMode} from '@contracts/scan-cleanup/ocrPreprocessing';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import {canReadEarlyPrintForSelection} from '@ocr-core/multilingualFusion';
import {resolveOcrExtractionDpi, resolveOcrPageDpi} from '@ocr-core/ocrRenderDpi';
import {probePdfPageTextAndBoxes} from '@ocr-core/paintedTextBoxes';
import {
    OcrFatalJobError,
    OcrJobMessages,
    recognizeOcrPages,
    type IOcrPageRaster,
    type IOcrRenderPageOptions,
} from '@ocr-core/recognizeOcrPages';
import {selectOcrPagesByExistingText} from '@ocr-core/selectOcrPagesByExistingText';
import {readPdfPageText, type TPdfPageTextResult} from '@pdf-core/pdfPageText';

export interface IBrowserOcrJobInput {
    sourceRef: TDocumentRef;
    /** The normalized selection; it expands into pages only once the document holds them all. */
    selection: TOcrSearchablePdfPages;
    options: IOcrSearchablePdfOptions;
    signal: AbortSignal;
    emit: (progress: Omit<IOcrProgress, 'requestId'>) => void;
}

export type TBrowserOcrJobOutcome =
    | {
          /** The text layer appended to the document's file, uncommitted, under `lease`. */
          kind: 'written';
          lease: string;
          /**
           * The document's length with the layer, and the SHA-256 digest of the
           * appended layer (raw revision bytes for a single chunk, or the composite
           * SHA-256 over colon-joined per-chunk SHA-256 digests when streamed across
           * multiple chunks).
           */
          length: number;
          sha256: string;
          sourceRevisionToken: TDocumentRevisionToken;
          errors: string[];
          diagnostics: IOcrDiagnostic[];
          /** Errors and diagnostics dropped past the job's collector bound. */
          omittedCount: number;
      }
    | {
          kind: 'nothing-written';
          targeted: boolean;
          errors: string[];
          diagnostics: IOcrDiagnostic[];
          omittedCount: number;
      };

/** A failure the workspace explains in the user's language, by its code. */
export class BrowserOcrJobError extends Error {
    public constructor(
        public readonly code: 'OCR_MODEL_DOWNLOAD_FAILED' | 'OCR_STORAGE_QUOTA_EXCEEDED',
        message: string,
    ) {
        super(message);
        this.name = 'BrowserOcrJobError';
    }
}

/**
 * A full site store stays full for every page, so a model a page could not
 * keep ends the job instead of failing that page or its early-print reread.
 */
function endJobWhenStorageFull<TArgs extends unknown[], TResult>(run: (...args: TArgs) => Promise<TResult>) {
    return async (...args: TArgs): Promise<TResult> => {
        try {
            return await run(...args);
        } catch (error) {
            throw isBrowserOcrStorageFullError(error)
                ? new OcrFatalJobError(getErrorMessage(error), {code: 'OCR_STORAGE_QUOTA_EXCEEDED', cause: error})
                : error;
        }
    };
}

const MIN_BROWSER_OCR_PREP_CONCURRENCY = 2;
const MAX_BROWSER_OCR_PREP_CONCURRENCY = 4;

/**
 * Bounds browser OCR page probing and model downloads to 2–4 concurrent tasks:
 * 2 on constrained/low-memory hosts (mobile, low tier, <= 4 GiB, or <= 4 cores),
 * scaling up to 4 on higher-tier hosts to prevent memory and connection spikes.
 */
export function resolveBrowserOcrPrepConcurrency(environment?: {
    mobile?: boolean;
    lowMemory?: boolean;
    deviceMemory?: number | undefined;
    hardwareConcurrency?: number | undefined;
}): number {
    const profile = environment ? undefined : resolvePerformanceProfile();
    const mobile = environment?.mobile ?? profile?.mobile ?? false;
    const lowMemory = environment?.lowMemory ?? profile?.lowMemory ?? false;
    const deviceMemory =
        environment && 'deviceMemory' in environment
            ? environment.deviceMemory
            : typeof navigator === 'undefined'
              ? undefined
              : (navigator as Navigator & {deviceMemory?: number}).deviceMemory;
    const cores =
        environment && 'hardwareConcurrency' in environment
            ? (environment.hardwareConcurrency ?? 2)
            : typeof navigator === 'undefined'
              ? 2
              : navigator.hardwareConcurrency || 2;
    if (mobile || lowMemory || (typeof deviceMemory === 'number' && Number.isFinite(deviceMemory) && deviceMemory <= 4) || cores <= 4) {
        return MIN_BROWSER_OCR_PREP_CONCURRENCY;
    }
    return Math.min(MAX_BROWSER_OCR_PREP_CONCURRENCY, Math.max(MIN_BROWSER_OCR_PREP_CONCURRENCY, Math.floor(cores / 2)));
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new DOMException('OCR was canceled', 'AbortError');
    }
}

/**
 * Runs `worker` over `items` with at most `concurrency` active tasks,
 * preserving exact input ordering in the returned array and stopping sibling
 * lanes cleanly on abort or first error.
 */
async function runBounded<TItem, TResult>(
    items: readonly TItem[],
    concurrency: number,
    signal: AbortSignal,
    worker: (item: TItem, index: number, workerSignal: AbortSignal) => Promise<TResult>,
): Promise<TResult[]> {
    throwIfAborted(signal);
    if (items.length === 0) {
        return [];
    }
    const results = new Array<TResult>(items.length);
    const localAbort = new AbortController();
    const workerSignal = AbortSignal.any([signal, localAbort.signal]);
    let nextIndex = 0;
    let firstError: unknown;
    let hasError = false;
    const laneCount = Math.max(1, Math.min(Math.floor(concurrency), items.length));

    await Promise.all(
        Array.from({length: laneCount}, async () => {
            while (!hasError && !workerSignal.aborted) {
                const index = nextIndex;
                if (index >= items.length) {
                    return;
                }
                nextIndex += 1;
                try {
                    results[index] = await worker(items[index]!, index, workerSignal);
                } catch (error) {
                    if (!hasError) {
                        hasError = true;
                        firstError = error;
                        localAbort.abort(error);
                    }
                    return;
                }
            }
        }),
    );

    throwIfAborted(signal);
    if (hasError) {
        throw firstError;
    }
    return results;
}

/**
 * Use the job resolution if the page's image inventory is incomplete.
 */
async function probePageSourceDpi(page: IPdfPage, pageNumber: number, signal: AbortSignal) {
    try {
        return await awaitWithAbort(readBrowserOcrPageSourceDpi(page), signal);
    } catch (error) {
        throwIfAborted(signal);
        BrowserLogger.warn('ocr', 'Source DPI inspection failed for a page; using the job resolution', {
            pageNumber,
            error: getErrorMessage(error),
        });
        return undefined;
    }
}

/**
 * Reads whole-page text (`textBox: 'media'` + opt-in `/ActualText`) through
 * the shared OCR text probe so browser and extension OCR follow the
 * desktop whole-page baseline. Cropped-only authored text now keeps its page
 * out of browser/extension OCR across all supersession policies (including
 * `replace-all`), matching desktop. Failure is returned as a discriminated
 * `unavailable` status and never treated as an empty page.
 */
function probePageTextForOcr(page: IPdfPage, signal: AbortSignal): Promise<TPdfPageTextResult> {
    return awaitWithAbort(
        readPdfPageText(page, {
            purpose: 'ocr-probe',
            signal,
        }),
        signal,
    );
}
function releaseBrowserOcrImage(image: TBrowserOcrImage) {
    if (!(image instanceof Uint8Array)) {
        for (const tile of image.tiles) {
            tile.close();
        }
    }
}

/**
 * One browser OCR job: existing-text selection, then the models of the pages
 * that need recognition, then for each page a range-backed Rust scan raster
 * (with general Rust page rendering as a fallback) read by WebAssembly Tesseract with the desktop's
 * arguments, and one Rust pass that appends the searchable layer to the
 * document as an incremental revision. A job whose pages all keep their text
 * downloads no model. The document is pinned to one revision; the result is
 * rejected if the document changes meanwhile.
 */
export async function runBrowserOcrJob(input: IBrowserOcrJobInput): Promise<TBrowserOcrJobOutcome> {
    const {signal, emit} = input;
    const errors = new OcrJobMessages<string>();
    const diagnostics = new OcrJobMessages<IOcrDiagnostic>();
    let totalPages = getOcrPageSelectionCount(input.selection);
    let processedCount = 0;
    let lastPhase: TOcrProgressPhase = 'preparing';
    const stage = (phase: TOcrProgressPhase, extra: Partial<IOcrProgress> = {}) => {
        lastPhase = phase;
        emit({
            currentPage: 0,
            processedCount,
            totalPages,
            phase,
            status: 'running',
            ...extra,
        });
    };

    stage('preparing');
    // The document is read by range, from the revision read now; the layer is appended to that revision.
    const pinnedSource = await openBrowserPdfRevision(input.sourceRef);
    throwIfAborted(signal);

    const prepConcurrency = resolveBrowserOcrPrepConcurrency();
    const maxConcurrentDownloads = Math.max(1, Math.floor(prepConcurrency));
    let runningDownloads = 0;
    const waitingDownloads: Array<() => void> = [];
    let focusedDownload: symbol | null = null;
    const activeDownloads = new Map<symbol, {code: TOcrModelCode; progress: IOcrModelDownloadProgress}>();

    const acquireDownloadSlot = async (downloadSignal: AbortSignal) => {
        throwIfAborted(downloadSignal);
        if (runningDownloads < maxConcurrentDownloads) {
            runningDownloads += 1;
            return;
        }
        await new Promise<void>((resolve, reject) => {
            const onAbort = () => {
                const index = waitingDownloads.indexOf(grant);
                if (index >= 0) {
                    waitingDownloads.splice(index, 1);
                }
                reject(downloadSignal.reason instanceof Error ? downloadSignal.reason : new DOMException('OCR was canceled', 'AbortError'));
            };
            const grant = () => {
                downloadSignal.removeEventListener('abort', onAbort);
                runningDownloads += 1;
                resolve();
            };
            waitingDownloads.push(grant);
            downloadSignal.addEventListener('abort', onAbort, {once: true});
        });
    };

    const releaseDownloadSlot = () => {
        runningDownloads -= 1;
        const next = waitingDownloads.shift();
        if (next) {
            next();
        }
    };

    const ensureSingleModelBounded = async (code: TOcrModelCode, downloadSignal: AbortSignal) => {
        await acquireDownloadSlot(downloadSignal);
        const token = Symbol(code);
        try {
            await ensureBrowserOcrModel(code, {
                signal: downloadSignal,
                onProgress: (modelDownload) => {
                    activeDownloads.set(token, {code, progress: modelDownload});
                    if (focusedDownload === null) {
                        focusedDownload = token;
                    }
                    if (focusedDownload === token) {
                        stage('model-prep', {
                            languageCode: code,
                            modelDownload,
                        });
                    }
                },
            });
        } finally {
            releaseDownloadSlot();
            activeDownloads.delete(token);
            if (focusedDownload === token) {
                const nextEntry = activeDownloads.entries().next().value;
                if (nextEntry) {
                    focusedDownload = nextEntry[0];
                    if (!signal.aborted && !downloadSignal.aborted) {
                        stage('model-prep', {
                            languageCode: nextEntry[1].code,
                            modelDownload: nextEntry[1].progress,
                        });
                    }
                } else {
                    focusedDownload = null;
                }
            }
        }
    };

    /**
     * Ensures `codes` through the job-scoped download coordinator so concurrent
     * calls (initial model prep or per-code early-print downloads) share one
     * `prepConcurrency` budget and keep `model-prep` progress focused on one
     * active download at a time without interleaving language labels.
     */
    const ensureModelsBounded = async (
        codes: readonly TOcrModelCode[],
        downloadSignal: AbortSignal,
        {announceStart = true}: {announceStart?: boolean} = {},
    ) => {
        if (codes.length === 0) {
            return;
        }
        if (announceStart) {
            stage('model-prep', {languageCode: codes[0]!});
        }
        await runBounded(codes, prepConcurrency, downloadSignal, (code, _index, laneSignal) => ensureSingleModelBounded(code, laneSignal));
    };

    // Keep one PDF document handle across probe, DPI inspection, and rendering
    // instead of destroying and immediately reopening the same revision.
    const pdfDocument = await loadBrowserPdfDocument(pinnedSource, {signal});
    let stagedLease: string | null = null;
    let outcome: TBrowserOcrJobOutcome;
    const renderDpi = input.options.renderDpi;
    const sourceDpiByPage = new Map<number, number>();
    const queue: Array<IOcrSearchablePdfPage & {paintedTextBoxes?: readonly TPdfOcrNormalizedBox[]}> = [];
    let finestSourceDpi: number | null = null;
    const pageViewports = new Map<number, IPdfViewport>();
    let rustRasterSessionId: number | undefined;
    try {
        // A page past the document's end is refused before the selection expands
        // or any model downloads for it.
        assertOcrPageSelectionWithinDocument(input.selection, pdfDocument.numPages);
        const pages = [...iterateOcrPageRequestBatches(input.selection)].flat();

        stage('pdf-prep');
        const visibilitySessionId = allocateBrowserOcrVisibilitySessionId();
        let visibility: Awaited<ReturnType<typeof readBrowserOcrVisibility>>;
        let strippedPdf: IPdfDocument | null = null;
        try {
            visibility = await readBrowserOcrVisibility(
                pinnedSource.getBlob(),
                pages.map((page) => page.pageNumber),
                signal,
                visibilitySessionId,
            );
            if (visibility.warning) {
                errors.push(visibility.warning);
            }
            strippedPdf = await openBrowserEvbStrippedPdfForPages(
                pinnedSource.getBlob(),
                pages,
                visibility.visibility,
                signal,
                visibilitySessionId,
            );
        } finally {
            closeBrowserOcrVisibilitySession(visibilitySessionId);
        }
        let probedPages;
        try {
            probedPages = await runBounded(pages, prepConcurrency, signal, async (request, _index, probeSignal) => {
                throwIfAborted(probeSignal);
                // A page the reader cannot open reads as unknown text, never as an empty page.
                let page: IPdfPage | null = null;
                try {
                    page = await getPdfPageWithAbort(pdfDocument, request.pageNumber, probeSignal);
                } catch {
                    throwIfAborted(probeSignal);
                }
                try {
                    throwIfAborted(probeSignal);
                    const textProbe: TPdfPageTextResult = page
                        ? await probePageTextForOcr(page, probeSignal)
                        : {
                              status: 'unavailable',
                              reason: 'extraction-failed',
                              message: 'Could not open the page for text extraction',
                          };
                    throwIfAborted(probeSignal);
                    const pageVisibility = visibility.visibility.get(request.pageNumber);
                    let paintedBoxes: TPdfOcrNormalizedBox[] | undefined;
                    if (pageVisibility?.paintedText === true && pageVisibility.unsupported === null) {
                        const fallbackBoxes =
                            page !== null && !isRepeatHybridVisibility(pageVisibility)
                                ? (await awaitWithAbort(probePdfPageTextAndBoxes(page, ''), probeSignal)).boxes
                                : undefined;
                        paintedBoxes = await resolveBrowserPagePaintedBoxes(
                            pageVisibility,
                            strippedPdf,
                            request.pageNumber,
                            fallbackBoxes,
                            probeSignal,
                        );
                    }
                    const viewport = page?.getViewport({scale: 1});
                    if (viewport) {
                        pageViewports.set(request.pageNumber, viewport);
                    }
                    return {request, text: textProbe.status === 'available' ? textProbe.text : undefined, paintedBoxes};
                } finally {
                    page?.cleanup();
                }
            });
        } finally {
            await strippedPdf?.loadingTask.destroy().catch(() => {});
        }
        // One selection over every page reports runs of pages once, not page by page.
        const selection = selectOcrPagesByExistingText({
            pages,
            supersessionPolicy: input.options.supersessionPolicy ?? 'missing-only',
            visibility: visibility.visibility,
            texts: new Map(probedPages.flatMap(({request, text}) => (text === undefined ? [] : [[request.pageNumber, text] as const]))),
            textBoxes: new Map(probedPages.map(({request, paintedBoxes}) => [request.pageNumber, paintedBoxes])),
        });
        errors.push(...selection.warnings);
        diagnostics.push(...selection.diagnostics);
        queue.push(...selection.pages);

        // Progress counts the pages being recognized, perhaps none: a kept page is not one.
        if (totalPages !== queue.length) {
            totalPages = queue.length;
            stage(lastPhase);
        }
        throwIfAborted(signal);
        const getRenderPdf = (loadSignal: AbortSignal) => {
            throwIfAborted(loadSignal);
            return Promise.resolve(pdfDocument);
        };
        // Inspect queued pages' dominant image DPI on the shared document so
        // non-fatal Form/shading errors do not truncate operator lists before
        // calculating render resolution and lane sizing.
        if (queue.length > 0 && renderDpi === undefined) {
            stage('dpi-inspection');
            const dpiPdf = await getRenderPdf(signal);
            const inspectedDpis = await runBounded(queue, prepConcurrency, signal, async (request, _index, probeSignal) => {
                throwIfAborted(probeSignal);
                let page: IPdfPage | null = null;
                try {
                    page = await getPdfPageWithAbort(dpiPdf, request.pageNumber, probeSignal);
                } catch {
                    throwIfAborted(probeSignal);
                }
                try {
                    throwIfAborted(probeSignal);
                    if (!page) {
                        return {pageNumber: request.pageNumber, sourceDpi: undefined};
                    }
                    const viewport = page.getViewport({scale: 1});
                    if (!pageViewports.has(request.pageNumber)) {
                        pageViewports.set(request.pageNumber, viewport);
                    }
                    const sourceDpi = await probePageSourceDpi(page, request.pageNumber, probeSignal);
                    return {pageNumber: request.pageNumber, sourceDpi};
                } finally {
                    page?.cleanup();
                }
            });
            for (const inspected of inspectedDpis) {
                if (inspected.sourceDpi !== undefined) {
                    sourceDpiByPage.set(inspected.pageNumber, inspected.sourceDpi);
                    finestSourceDpi = Math.max(finestSourceDpi ?? 0, inspected.sourceDpi);
                }
            }
        }
        // Only the pages left to recognize need models; none, and nothing downloads.
        const modelCodes = withOcrModelSublanguages(queue.flatMap((page) => page.languages) as TOcrModelCode[]);
        try {
            await ensureModelsBounded(modelCodes, signal);
        } catch (error) {
            throwIfAborted(signal);
            throw new BrowserOcrJobError(
                isBrowserOcrStorageFullError(error) ? 'OCR_STORAGE_QUOTA_EXCEEDED' : 'OCR_MODEL_DOWNLOAD_FAILED',
                getErrorMessage(error),
            );
        }
        throwIfAborted(signal);
        const extractionDpi = resolveOcrExtractionDpi(renderDpi ?? finestSourceDpi);
        const cleanupMode =
            input.options.preprocessingMode === undefined ? undefined : getOcrScanCleanupMode(input.options.preprocessingMode);
        // Each page renders at its own resolution, so the largest raster is the
        // largest area times its own DPI squared, not the job's.
        let maxPagePixels = 0;
        for (const {pageNumber} of queue) {
            const pageDpi = resolveOcrPageDpi(extractionDpi, sourceDpiByPage.get(pageNumber));
            const viewport = pageViewports.get(pageNumber);
            maxPagePixels = Math.max(maxPagePixels, (viewport ? viewport.width * viewport.height : 0) * (pageDpi / 72) ** 2);
        }
        // A lane may read an all-Latin early-print page again with its rereading
        // models; each lane holds at most one page-owned raster across all of
        // its passes.
        const laneModelCodes = queue.some((page) => canReadEarlyPrintForSelection(page.languages as readonly TOcrLanguageCode[]))
            ? withOcrModelSublanguages([...modelCodes, ...EARLY_PRINT_MODEL_CODES])
            : modelCodes;
        const {lanes, preprocessLanes} = resolveBrowserOcrLanes(
            maxPagePixels,
            laneModelCodes.reduce((bytes, code) => bytes + OCR_LANGUAGE_MODEL_BYTES[code], 0),
            cleanupMode,
        );
        // On the 1-lane path (single job lane + single recognition worker), give that worker
        // ownership of one canonical page raster and reuse it across recognition passes on the
        // page without cloning/re-packing full-page bitmaps/PNMs on every pass. Multi-lane
        // scheduling and worker affinity remain completely unchanged when >1 worker lane is active.
        const useCanonicalWorkerRaster = lanes === 1 && getBrowserOcrRecognizeLaneCount() === 1;
        interface ICanonicalPageRaster {
            rasterId: string;
            pageNumber: number;
            dpi: number;
            mode: 'raw' | 'cleaned';
            widthPx: number;
            heightPx: number;
            preprocessInverseKey: string;
            originallyPnm: boolean;
            localImage: TBrowserOcrImage | null;
            inWorker: boolean;
        }
        let nextCanonicalRasterSeq = 0;
        const canonicalJobPrefix = `ocr-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
        const canonicalRasters = new WeakMap<TBrowserOcrImage, ICanonicalPageRaster>();
        const registerPageRaster = (
            pageNumber: number,
            dpi: number,
            mode: 'raw' | 'cleaned',
            raster: IOcrPageRaster<TBrowserOcrImage>,
        ): IOcrPageRaster<TBrowserOcrImage> => {
            if (useCanonicalWorkerRaster) {
                canonicalRasters.set(raster.image, {
                    rasterId: `${canonicalJobPrefix}-p${pageNumber}-r${++nextCanonicalRasterSeq}`,
                    pageNumber,
                    dpi,
                    mode,
                    widthPx: raster.width,
                    heightPx: raster.height,
                    preprocessInverseKey: JSON.stringify(raster.preprocessInverse ?? null),
                    originallyPnm: raster.image instanceof Uint8Array,
                    localImage: raster.image,
                    inWorker: false,
                });
            }
            return raster;
        };
        // Lanes share the preprocessing workers this job's memory affords. A
        // threaded cleanup engine splits the cores among the pages in flight:
        // each lane renders, preprocesses and recognizes its page in turn.
        const pagesInFlight = Math.min(lanes, queue.length);
        const preprocess = limitAsync(
            (payload: Parameters<typeof preprocessBrowserOcrRaster>[0], preprocessSignal: AbortSignal) =>
                preprocessBrowserOcrRaster(payload, preprocessSignal, pagesInFlight),
            Math.max(1, preprocessLanes),
        );
        // Canonical recovery must repeat the first paint at each resolution.
        const engines = new Map<string, 'scan' | 'tile'>();
        const renderRawPageRaster = async (
            pageNumber: number,
            dpi: number,
            pageSignal: AbortSignal,
        ): Promise<{width: number; height: number; image: TBrowserOcrImage}> => {
            throwIfAborted(pageSignal);
            const key = `${pageNumber}:${dpi}`;
            const engine = engines.get(key);
            const viewport = pageViewports.get(pageNumber);
            if (engine !== 'tile' && viewport?.clone) {
                rustRasterSessionId ??= allocateBrowserOcrRustRasterSessionId();
                const raster = await tryRenderBrowserOcrRustRaster(
                    pinnedSource,
                    pageNumber,
                    dpi,
                    viewport.clone({scale: dpi / 72}),
                    pageSignal,
                    rustRasterSessionId,
                );
                if (raster) {
                    engines.set(key, 'scan');
                    return raster;
                }
                if (engine === 'scan') {
                    throw new Error('Canonical Rust OCR raster could not be reproduced');
                }
            }
            engines.set(key, 'tile');
            throwIfAborted(pageSignal);
            const pdf = await getRenderPdf(pageSignal);
            const page = await getPdfPageWithAbort(pdf, pageNumber, pageSignal);
            try {
                const size = getBrowserOcrRasterSize(page, dpi);
                return {
                    ...size,
                    image: (await renderBrowserOcrRaster(page, dpi, pageSignal)).image,
                };
            } finally {
                page.cleanup();
            }
        };
        /**
         * Renders the page and, when the run sets a preprocessing mode, cleans
         * it as desktop does: 'off' still normalizes polarity. A cleaned page
         * of the rendered size is recognized and its words are mapped back
         * through the inverse transform; otherwise the rendered page is, with
         * a diagnostic.
         */
        const renderPageInternal = async (
            pageNumber: number,
            dpi: number,
            pageSignal: AbortSignal,
            options?: {modeOverride?: 'raw' | 'cleaned'; detectOrientation?: boolean},
        ): Promise<IOcrPageRaster<TBrowserOcrImage>> => {
            throwIfAborted(pageSignal);
            const rendered = await renderRawPageRaster(pageNumber, dpi, pageSignal);
            const size = {width: rendered.width, height: rendered.height};
            const effectiveCleanupMode = options?.modeOverride === 'raw' ? undefined : cleanupMode;
            if (effectiveCleanupMode === undefined) {
                return registerPageRaster(pageNumber, dpi, 'raw', rendered);
            }
            const failed = (reason: string): IOcrDiagnostic => ({
                code: 'OCR_PREPROCESSING_FAILED',
                severity: 'warning',
                pageNumber: requirePageNumber(pageNumber),
                message: `OCR preprocessing failed; using raw page render: ${reason}`,
            });
            const detectOrientation = options?.detectOrientation === true;
            let cleaned;
            try {
                cleaned = await preprocess(
                    {
                        image: rendered.image,
                        mode: effectiveCleanupMode,
                        dpi,
                        ...(detectOrientation ? {detectOrientation: true} : {}),
                    },
                    pageSignal,
                );
            } catch (error) {
                throwIfAborted(pageSignal);
                if (options?.modeOverride === 'cleaned') {
                    throw error;
                }
                // The engine stopped or ran out of time with the raster; render it again.
                const fallbackRendered = await renderRawPageRaster(pageNumber, dpi, pageSignal);
                return registerPageRaster(pageNumber, dpi, 'raw', {
                    ...fallbackRendered,
                    diagnostic: failed(getErrorMessage(error)),
                });
            }
            if (cleaned.failure !== undefined) {
                if (options?.modeOverride === 'cleaned') {
                    releaseBrowserOcrImage(cleaned.image);
                    throw new Error(`Canonical preprocessed OCR raster could not be reproduced: ${cleaned.failure}`);
                }
                return registerPageRaster(pageNumber, dpi, 'raw', {
                    ...size,
                    image: cleaned.image,
                    diagnostic: failed(cleaned.failure),
                });
            }
            if (cleaned.preprocessedSize !== undefined) {
                if (options?.modeOverride === 'cleaned') {
                    releaseBrowserOcrImage(cleaned.image);
                    throw new Error('Canonical preprocessed OCR raster geometry diverged during recovery');
                }
                return registerPageRaster(pageNumber, dpi, 'raw', {
                    ...size,
                    image: cleaned.image,
                    diagnostic: createOcrPreprocessingGeometryDiagnostic(requirePageNumber(pageNumber), cleaned, cleaned.preprocessedSize),
                });
            }
            return registerPageRaster(pageNumber, dpi, 'cleaned', {
                ...size,
                image: cleaned.image,
                ...(cleaned.inverseMatrix ? {preprocessInverse: ocrAffineFromMatrix(cleaned.inverseMatrix)} : {}),
                ...(detectOrientation && cleaned.orientation !== undefined ? {orientation: cleaned.orientation} : {}),
            });
        };
        const renderPage = (pageNumber: number, dpi: number, pageSignal: AbortSignal, renderOptions?: IOcrRenderPageOptions) =>
            renderPageInternal(pageNumber, dpi, pageSignal, {
                detectOrientation: renderOptions?.detectOrientation === true,
            });
        const refreshCanonicalRaster = async (entry: ICanonicalPageRaster, refreshSignal: AbortSignal) => {
            // Re-render in the EXACT same coordinate space (raw vs cleaned) that pass 1 used;
            // never silently fall back to raw for a cleaned page or clean a previously raw page.
            const fresh = await renderPageInternal(entry.pageNumber, entry.dpi, refreshSignal, {
                modeOverride: entry.mode,
                detectOrientation: false,
            });
            canonicalRasters.delete(fresh.image);
            const freshInverseKey = JSON.stringify(fresh.preprocessInverse ?? null);
            if (fresh.width !== entry.widthPx || fresh.height !== entry.heightPx || freshInverseKey !== entry.preprocessInverseKey) {
                releaseBrowserOcrImage(fresh.image);
                throw new Error('Canonical OCR raster geometry changed during recovery');
            }
            let recoveredImage: TBrowserOcrImage = fresh.image;
            if (entry.originallyPnm && !(recoveredImage instanceof Uint8Array)) {
                // Preserve PNM representation so downstream `cropRaster` column rereads stay eligible
                // after recovering a raw-fallback PNM page.
                recoveredImage = assembleBrowserPdfRasterPpm(recoveredImage);
            }
            if (entry.localImage !== null) {
                releaseBrowserOcrImage(entry.localImage);
            }
            entry.rasterId = `${canonicalJobPrefix}-p${entry.pageNumber}-r${++nextCanonicalRasterSeq}`;
            entry.localImage = recoveredImage;
            entry.inWorker = false;
        };
        const durablePort =
            typeof browserDocumentStore.stores === 'function'
                ? ((await browserDocumentStore.stores().catch(() => null))?.durable?.port ?? null)
                : null;
        const checkpoints = await createBrowserOcrCheckpointStore(durablePort);
        try {
            let lastProcessingPage = 0;
            let lastProcessingActive: readonly number[] = [];
            let earlyPrintDownloadsInFlight = 0;
            const progress = (currentPage: number, active: readonly number[]) => {
                lastProcessingPage = currentPage;
                lastProcessingActive = [...active];
                // Keep an active Early Print model download visible while sibling pages report progress.
                if (earlyPrintDownloadsInFlight > 0 && lastPhase === 'model-prep') {
                    return;
                }
                stage('processing', {
                    currentPage,
                    activePages: [...active],
                });
            };
            const targeted = queue.length > 0;
            const result = await recognizeOcrPages({
                pages: queue,
                extractionDpi,
                sourceDpiByPage,
                options: input.options,
                lanes,
                signal,
                renderPage,
                detectOrientation: async (pageNumber, raster, orientationSignal) => {
                    const entry = useCanonicalWorkerRaster ? canonicalRasters.get(raster.image) : undefined;
                    const image = entry?.localImage ?? raster.image;
                    const orientationResult = await detectBrowserOcrOrientationInWorker(
                        {image, sourcePageIndex: Math.max(0, pageNumber - 1)},
                        orientationSignal,
                        pagesInFlight,
                        {copyImage: true},
                    );
                    return orientationResult.prediction;
                },
                rotateRaster: async (_pageNumber, raster, clockwiseDegrees) => {
                    const entry = useCanonicalWorkerRaster ? canonicalRasters.get(raster.image) : undefined;
                    const sourceImage = entry?.localImage ?? raster.image;
                    let pnm: Uint8Array;
                    if (sourceImage instanceof Uint8Array) {
                        pnm = sourceImage;
                    } else {
                        const copiedTiles = await Promise.all(sourceImage.tiles.map((tile) => createImageBitmap(tile)));
                        pnm = assembleBrowserPdfRasterPpm({
                            width: sourceImage.width,
                            height: sourceImage.height,
                            tiles: copiedTiles,
                        });
                    }
                    const rotated = rotatePnmQuarterTurns(pnm, clockwiseDegrees);
                    return rotated === null ? null : {image: rotated.bytes, width: rotated.width, height: rotated.height};
                },
                analyzeLayout: async (pageNumber, raster, layoutSignal) => {
                    const entry = useCanonicalWorkerRaster ? canonicalRasters.get(raster.image) : undefined;
                    if (!entry) {
                        const layoutResult = await analyzeBrowserOcrLayout(
                            {image: raster.image, sourcePageIndex: Math.max(0, pageNumber - 1)},
                            layoutSignal,
                            pagesInFlight,
                            {copyImage: true},
                        );
                        return layoutResult.analysis;
                    }
                    if (entry.inWorker) {
                        const reclaimed = await takeBrowserOcrCanonicalRaster(entry.rasterId, layoutSignal);
                        entry.inWorker = false;
                        if (reclaimed !== null) {
                            entry.localImage = reclaimed;
                        } else {
                            await refreshCanonicalRaster(entry, layoutSignal);
                        }
                    }
                    if (entry.localImage === null) {
                        await refreshCanonicalRaster(entry, layoutSignal);
                    }
                    const layoutImage = entry.localImage!;
                    // Originally-tiled pages do not run `cropRaster`, so transfer the reclaimed
                    // canonical PPM directly to layout analysis without copying.
                    const keepForCrop = entry.originallyPnm;
                    try {
                        const layoutResult = await analyzeBrowserOcrLayout(
                            {image: layoutImage, sourcePageIndex: Math.max(0, pageNumber - 1)},
                            layoutSignal,
                            pagesInFlight,
                            {
                                copyImage: keepForCrop,
                                ...(keepForCrop
                                    ? {}
                                    : {
                                          onImageTransferred: () => {
                                              entry.localImage = null;
                                          },
                                      }),
                            },
                        );
                        return layoutResult.analysis;
                    } finally {
                        if (!keepForCrop) {
                            entry.localImage = null;
                        }
                    }
                },
                analyzeTableGrid: async (pageNumber, raster, tableBbox, words, tableSignal) => {
                    const entry = useCanonicalWorkerRaster ? canonicalRasters.get(raster.image) : undefined;
                    let tableImage: TBrowserOcrImage = raster.image;
                    if (entry) {
                        if (entry.inWorker) {
                            const reclaimed = await takeBrowserOcrCanonicalRaster(entry.rasterId, tableSignal);
                            entry.inWorker = false;
                            if (reclaimed !== null) {
                                entry.localImage = reclaimed;
                            } else {
                                await refreshCanonicalRaster(entry, tableSignal);
                            }
                        }
                        if (entry.localImage === null) {
                            await refreshCanonicalRaster(entry, tableSignal);
                        }
                        tableImage = entry.localImage!;
                    }
                    const gridResult = await analyzeBrowserOcrTableGridInWorker(
                        {
                            image: tableImage,
                            sourcePageIndex: Math.max(0, pageNumber - 1),
                            tableBbox: [tableBbox[0], tableBbox[1], tableBbox[2], tableBbox[3]],
                            words: words.map((w) => ({bbox: [w.bbox[0], w.bbox[1], w.bbox[2], w.bbox[3]]})),
                        },
                        tableSignal,
                        pagesInFlight,
                        {copyImage: true},
                    );
                    return gridResult.grid;
                },
                cropRaster: async (_pageNumber, raster, cropPx) => {
                    const entry = useCanonicalWorkerRaster ? canonicalRasters.get(raster.image) : undefined;
                    if (entry) {
                        if (!entry.originallyPnm || !(entry.localImage instanceof Uint8Array)) {
                            return null;
                        }
                        const cropped = cropPnmBytes(entry.localImage, cropPx);
                        return cropped === null ? null : {image: cropped.bytes, left: cropped.left, top: cropped.top};
                    }
                    if (!(raster.image instanceof Uint8Array)) {
                        return null;
                    }
                    const cropped = cropPnmBytes(raster.image, cropPx);
                    return cropped === null ? null : {image: cropped.bytes, left: cropped.left, top: cropped.top};
                },
                // Multi-lane and non-canonical requests defer image copying behind worker admission;
                // 1-lane page rasters transfer canonical ownership once and reuse it across passes.
                runEngine: endJobWhenStorageFull(
                    async (
                        request: {image: TBrowserOcrImage; passes: TBrowserOcrRecognizeImagePayload['passes']},
                        engineSignal: AbortSignal,
                    ) => {
                        const entry = useCanonicalWorkerRaster ? canonicalRasters.get(request.image) : undefined;
                        if (!entry) {
                            return await runBrowserOcrEngine(request, engineSignal, {copyImage: true});
                        }
                        if (entry.inWorker) {
                            try {
                                return await runBrowserOcrEngine({cachedRasterId: entry.rasterId, passes: request.passes}, engineSignal);
                            } catch (error) {
                                const recoverableWorkerLoss =
                                    (typeof BrowserOcrCanonicalRasterLostError === 'function' &&
                                        error instanceof BrowserOcrCanonicalRasterLostError) ||
                                    (!engineSignal.aborted &&
                                        typeof BrowserOcrEngineUnavailableError === 'function' &&
                                        error instanceof BrowserOcrEngineUnavailableError);
                                if (!recoverableWorkerLoss) {
                                    throw error;
                                }
                                entry.inWorker = false;
                                await refreshCanonicalRaster(entry, engineSignal);
                            }
                        }
                        if (entry.localImage === null) {
                            await refreshCanonicalRaster(entry, engineSignal);
                        }
                        const imageToTransfer = entry.localImage!;
                        let transferred = false;
                        try {
                            return await runBrowserOcrEngine(
                                {
                                    image: imageToTransfer,
                                    retainRasterId: entry.rasterId,
                                    passes: request.passes,
                                },
                                engineSignal,
                                {
                                    copyImage: false,
                                    onImageTransferred: () => {
                                        transferred = true;
                                        entry.localImage = null;
                                        entry.inWorker = true;
                                    },
                                },
                            );
                        } catch (error) {
                            if (transferred) {
                                entry.inWorker = false;
                            } else if (entry.localImage === imageToTransfer) {
                                // `runBrowserOcrEngine` with `copyImage: false` closes tiles on abort/failure.
                                entry.localImage = null;
                            }
                            throw error;
                        }
                    },
                ),
                releaseRaster: (_pageNumber, raster) => {
                    const entry = useCanonicalWorkerRaster ? canonicalRasters.get(raster.image) : undefined;
                    if (entry) {
                        canonicalRasters.delete(raster.image);
                        if (entry.inWorker) {
                            entry.inWorker = false;
                            releaseBrowserOcrCanonicalRaster(entry.rasterId);
                        }
                        if (entry.localImage !== null) {
                            releaseBrowserOcrImage(entry.localImage);
                            entry.localImage = null;
                        }
                        return;
                    }
                    releaseBrowserOcrImage(raster.image);
                },
                prepareEarlyPrintModels: endJobWhenStorageFull(
                    async (codes: readonly TOcrModelCode[], earlyPrintSignal: AbortSignal = signal) => {
                        // Only switch to `model-prep` if a model actually downloads; restore
                        // `processing` immediately once downloads settle (success or fallback)
                        // so the reread never stays stuck showing model preparation.
                        earlyPrintDownloadsInFlight += 1;
                        try {
                            await ensureModelsBounded(codes, earlyPrintSignal, {announceStart: false});
                        } finally {
                            earlyPrintDownloadsInFlight -= 1;
                            if (earlyPrintDownloadsInFlight === 0 && lastPhase === 'model-prep' && !earlyPrintSignal.aborted) {
                                progress(lastProcessingPage, lastProcessingActive);
                            }
                        }
                    },
                ),
                readModel: endJobWhenStorageFull((code: TOcrModelCode) => readCachedOcrModel(code, signal)),
                acceptPage: (page) => checkpoints.stagePage(page),
                onPageStart: progress,
                onPageDone: (pageNumber, active, processed) => {
                    processedCount = processed;
                    progress(pageNumber, active);
                },
            });
            errors.push(...result.errors.items);
            diagnostics.push(...result.diagnostics.items);
            // Messages dropped here or already by recognition's own bounded collectors.
            const omittedCount = errors.omitted + diagnostics.omitted + result.errors.omitted + result.diagnostics.omitted;

            if (checkpoints.getPageCount() === 0) {
                outcome = {
                    kind: 'nothing-written',
                    targeted,
                    errors: errors.items,
                    diagnostics: diagnostics.items,
                    omittedCount,
                };
            } else {
                stage('merging');
                throwIfAborted(signal);
                let writtenLength: number | undefined;
                let writtenSha256: string | undefined;
                let failure: string | undefined;
                const lease = await browserDocumentStore.stageAppend(input.sourceRef, pinnedSource.token, async (file, base) => {
                    let currentLength = base;
                    const chunkHashes: string[] = [];
                    for await (const chunk of checkpoints.iterateChunks({signal, consume: true})) {
                        throwIfAborted(signal);
                        const instructions: IOcrTextLayerInstructions = {
                            pages: chunk.pageNumbers.map((pageNumber, source) => ({pageNumber, source})),
                        };
                        const appendResult = await appendPdfMutationsToStoreFile(
                            file,
                            currentLength,
                            {
                                instructions,
                                pageLayers: chunk.pageLayers,
                            },
                            signal,
                        );
                        throwIfAborted(signal);
                        if (isBrowserPageOpsWasmFailure(appendResult)) {
                            failure = appendResult.error.message;
                            return null;
                        }
                        currentLength = appendResult.length;
                        chunkHashes.push(appendResult.sha256);
                    }
                    if (chunkHashes.length === 0 || currentLength <= base) {
                        return null;
                    }
                    writtenLength = currentLength;
                    writtenSha256 =
                        chunkHashes.length === 1 ? chunkHashes[0]! : await sha256Hex(new TextEncoder().encode(chunkHashes.join(':')));
                    throwIfAborted(signal);
                    return currentLength;
                });
                stagedLease = lease;
                if (lease === null || writtenLength === undefined || writtenSha256 === undefined) {
                    throw new Error(`Writing the searchable layer failed: ${failure ?? 'nothing was written'}`);
                }
                outcome = {
                    kind: 'written',
                    lease,
                    length: writtenLength,
                    sha256: writtenSha256,
                    sourceRevisionToken: pinnedSource.token,
                    errors: errors.items,
                    diagnostics: diagnostics.items,
                    omittedCount,
                };
            }
        } finally {
            await checkpoints.cleanup().catch(async (cleanupError: unknown) => {
                if (stagedLease !== null) {
                    const leaseToDiscard = stagedLease;
                    stagedLease = null;
                    await browserDocumentStore.discardAppend(input.sourceRef, leaseToDiscard).catch(() => undefined);
                }
                return Promise.reject(cleanupError);
            });
        }
    } finally {
        if (rustRasterSessionId !== undefined) {
            await closeBrowserOcrRustRasterSession(rustRasterSessionId);
        }
        await pdfDocument.loadingTask.destroy().catch(() => {});
    }
    if (signal.aborted) {
        if (stagedLease !== null) {
            const leaseToDiscard = stagedLease;
            stagedLease = null;
            await browserDocumentStore.discardAppend(input.sourceRef, leaseToDiscard).catch(() => undefined);
        }
        throwIfAborted(signal);
    }
    return outcome;
}
