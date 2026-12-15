/**
 * One desktop OCR job: select the pages that need recognition, install only
 * their languages' models, run the shared page job (`recognizeOcrPages`) with
 * batched Poppler rasters and the engine pool, checkpoint every recognized
 * page, write the searchable PDF in one pdf-page-ops pass, and stage the
 * result. The job runs in the main process inside a job-registry record;
 * recognition runs in worker threads.
 */

import { randomUUID } from 'node:crypto';
import { readdir, readFile, rm, stat } from 'node:fs/promises';
import { join, sep } from 'node:path';
import { createAbortError } from '@contracts/isAbortError';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { IOcrDiagnostic, IOcrSearchablePdfOptions, TOcrProgressPhase } from '@contracts/electronApiOcr';
import type { TOcrLanguageCode, TOcrModelCode } from '@contracts/ocrLanguages';
import { getOcrScanCleanupMode } from '@contracts/scan-cleanup/ocrPreprocessing';
import { uniq } from 'es-toolkit/array';
import { getMultilingualPassPlanKey, planMultilingualScriptPasses } from '@ocr-core/multilingualFusion';
import { getOcrPageSelectionCount, iterateOcrPageRequestBatches } from '@ocr-core/ocrPageSelection';
import {
    OCR_RASTER_BATCH_CHUNK_SIZE,
    OCR_RASTER_FIRST_BATCH_MAX_PAGES,
    OCR_RASTER_STEADY_BATCH_MAX_PAGES,
    planOcrRasterBatches,
} from '@ocr-core/ocrRasterBatches';
import { resolveOcrExtractionDpi, resolveOcrPageDpi } from '@ocr-core/ocrRenderDpi';
import type { ITraineddataLexicon } from '@ocr-core/readTraineddataWordList';
import {
    isOcrFatalJobError,
    OcrFatalJobError,
    OcrJobMessages,
    recognizeOcrPages,
    type IOcrRenderPageOptions,
} from '@ocr-core/recognizeOcrPages';
import { resolveTesseractRequestModels, type IOcrEngineResult } from '@ocr-core/tesseractEngine';
import { getOcrEngineLaneExitPromise } from '@electron/features/ocr/main/ocrEnginePool';
import {
    isOcrEngineImageFile,
    type IOcrEngineImageFile,
    type TDesktopOcrEngineRequest,
} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import type { IOcrPipelinePaths, TOcrJobResult, TOcrPdfPageSelection, TWorkerLog } from '@electron/features/ocr/pipeline/types';
import { createPdfJobDecryptScope, detectSourceDpiDetails } from '@electron/pdf/sourceDpiDetection';
import {
    cropOcrPnmFile,
    prepareOcrPageRasterFile,
    rotateOcrPnmFile,
    tryAnalyzeOcrPageLayout,
    tryAnalyzeOcrTableGrid,
    tryDetectOcrPageOrientation,
    withOcrScanCleanupSession,
} from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import { writeSearchablePdf } from '@electron/features/ocr/pipeline/writeSearchablePdf';
import {
    canUsePdfRasterHost,
    OCR_RASTER_LOOKAHEAD_MAX_BYTES,
    OCR_UNMEASURED_RASTER_BYTES,
    planOcrPageRaster,
    renderOcrPagesWithPdfRasterHost,
    splitOcrHostRasterBatches,
    type IOcrHostRasterPageFailure,
    type TOcrHostRasterTarget,
} from '@electron/features/ocr/pipeline/popplerStage';
import { createPdfDerivedView, PdfDerivedViewError, type IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import {
    estimatePdfRasterScratchBytes,
    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
    PdfRasterHostError,
    type openPdfRasterJob,
} from '@electron/pdf/pdfRasterHost';
import { readAvailableScratchBytes, resolveRasterBudgetBytes } from '@evb/scan-cleanup/core/resolveRasterHandoff';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { isAbortError, raceWithAbortSignal } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { readFileIdentity } from '@electron/utils/fileIdentity';
import { getOcrConcurrency } from '@electron/utils/concurrency';
import { selectOcrPagesForSupersession } from '@electron/features/ocr/pipeline/selectOcrPagesForSupersession';
import { hashFileSha256 } from '@electron/utils/hashFileSha256';
import { createOcrPageSizeSource, readPhysicalOcrSourceDpi } from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import { getScanCleanupEngineIdentity } from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {
    claimOcrCheckpointDir,
    createOcrCheckpointFingerprint,
    iterateOcrPageCheckpoints,
    listOcrPageCheckpointPages,
    persistOcrPageCheckpoint,
    resolveOcrRasterRecipeIdentity,
    restoreOcrPageCheckpoint,
    type IOcrRasterRecipeIdentity,
    type TOcrRasterBackend,
} from '@electron/features/ocr/pipeline/ocrPageCheckpoints';
import { getLastOcrSelectionPage } from '@contracts/ocrRequestValidation';
import {
    createOcrModelBytesReader,
    getOcrRuntimePolicy,
    resolveOcrLaneResources,
    resolveOcrPageConcurrency,
    sumOcrModelBytes,
} from '@electron/features/ocr/main/ocrRuntimePolicy';
import { holdScanCleanupEngineHostKeepalive } from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import { mainJobBroker } from '@electron/resources/jobBroker';

interface IOcrJobProgress {
    currentPage: number;
    processedCount: number;
    totalPages: number;
    phase?: TOcrProgressPhase;
    phaseProgress?: number;
    activePages?: number[];
}

export interface IOcrJob {
    jobId: string;
    sourcePdfPath: string;
    documentRevision: IDocumentRevisionInfo;
    pages: TOcrPdfPageSelection;
    options: IOcrSearchablePdfOptions;
    paths: IOcrPipelinePaths;
    signal: AbortSignal;
    publish: (progress: IOcrJobProgress) => void;
    log: TWorkerLog;
    /** The engine pool that runs one page's Tesseract passes. */
    runEngine: (request: TDesktopOcrEngineRequest, signal: AbortSignal) => Promise<IOcrEngineResult>;
    /**
     * The engine charges the main broker for its workers itself, as the app's
     * pool does; otherwise the job charges each page's passes.
     */
    engineChargesBroker?: boolean;
    /**
     * Installs these languages' models into `paths.tessdataPath`. Called once
     * selection has found pages that need them, so a job whose pages all keep
     * their text downloads nothing.
     */
    prepareLanguageModels: (languages: readonly string[], signal: AbortSignal) => Promise<void>;
    /** Installs the needed early-print models into `paths.tessdataPath`; called once per model when first needed. */
    prepareEarlyPrintModels: (codes: readonly TOcrModelCode[], signal: AbortSignal) => Promise<void>;
    /** Optional raster-host opener override for plain-Node unit harnesses. */
    openRasterJob?: typeof openPdfRasterJob;
    /** Optional raster recipe identity override for checkpoint invalidation tests. */
    rasterRecipeIdentity?: IOcrRasterRecipeIdentity;
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw signal.reason instanceof Error ? signal.reason : createAbortError('OCR job aborted');
    }
}

/** A page's planned Primary-first script pass key, which decides its passes' `initKey`s and chunk grouping. */
function getOcrEngineLanguageKey(languages: readonly string[]) {
    return getMultilingualPassPlanKey(planMultilingualScriptPasses(languages as readonly TOcrLanguageCode[]));
}

/**
 * Stably groups pages strictly within one OCR checkpoint batch by normalized
 * Tesseract language order, so warm WASM engine instances stay hot instead
 * of re-instantiating on alternating languages. Resolution is a per-call
 * parameter and does not split them, so pages keep document order within a
 * language set. Poppler batches never span two language sets, so the pages
 * a batch renders are read one after another. Checkpoints and merged PDF
 * output remain keyed and ordered by original `pageNumber`.
 */
function orderOcrBatchPagesByEngineRecipe<TPage extends { pageNumber: number; languages: readonly string[] }>(
    pages: readonly TPage[],
): readonly TPage[] {
    if (pages.length <= 1) {
        return pages;
    }
    const groups = new Map<string, TPage[]>();
    for (const page of pages) {
        const key = getOcrEngineLanguageKey(page.languages);
        let group = groups.get(key);
        if (!group) {
            group = [];
            groups.set(key, group);
        }
        group.push(page);
    }
    if (groups.size <= 1) {
        return pages;
    }
    const ordered: TPage[] = [];
    for (const group of groups.values()) {
        ordered.push(...group);
    }
    return ordered;
}

/**
 * Pages one job recognizes at once, and the threads each page's native
 * cleanup may use: desktop's page slots, within the CPU the job broker grants.
 */
function getOcrPageConcurrency(
    pageCount: number,
    _paths: IOcrPipelinePaths,
    options: IOcrSearchablePdfOptions,
    maxConcurrentPassesPerPage = 1,
) {
    const globalPageSlots = getOcrRuntimePolicy().globalPageSlots;
    const cpuTokens = mainJobBroker.getSnapshot().capacity.cpuTokens;
    const resolved = resolveOcrPageConcurrency({
        globalPageSlots,
        cpuTokens,
        maxPageConcurrency: getOcrConcurrency(pageCount),
        maxConcurrentPassesPerPage,
        preprocessingMode: options.preprocessingMode,
    });
    const enginePoolLanes = resolveOcrPageConcurrency({
        globalPageSlots,
        cpuTokens,
        maxPageConcurrency: getOcrConcurrency(Math.max(pageCount, globalPageSlots)),
        preprocessingMode: options.preprocessingMode,
    }).lanes;
    return {
        ...resolved,
        enginePoolLanes,
    };
}

/**
 * Runs each page's engine passes under a main broker lease when the engine does
 * not charge the broker itself. Page raster files stay owned by the page across
 * all Early Print passes and are unlinked once the page settles.
 */
function createJobOcrEngine(job: Pick<IOcrJob, 'jobId' | 'paths' | 'runEngine' | 'engineChargesBroker'>) {
    const readModelBytes = job.engineChargesBroker ? null : createOcrModelBytesReader(job.paths.tessdataPath);
    return async (request: TDesktopOcrEngineRequest, signal: AbortSignal) => {
        if (!readModelBytes) {
            return await job.runEngine(request, signal);
        }
        const modelBytes = sumOcrModelBytes(await readModelBytes(resolveTesseractRequestModels(request)));
        return await mainJobBroker.run(
            {
                ownerId: `ocr:${job.jobId}`,
                kind: 'ocr-engine-pass',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: resolveOcrLaneResources(modelBytes, request.image, mainJobBroker.getSnapshot().capacity, request.threads),
                signal,
            },
            () => job.runEngine(request, signal),
        );
    };
}

async function removeSessionFiles(tempDir: string, sessionId: string, keepPath?: string) {
    const entries = await readdir(tempDir).catch(() => []);
    await Promise.all(
        entries
            .filter((name) => name.startsWith(`${sessionId}-`) && join(tempDir, name) !== keepPath)
            .map((name) => rm(join(tempDir, name), { recursive: true, force: true }).catch(() => undefined)),
    );
}

type TPublishOcrProgress = (
    currentPage: number,
    processedCount: number,
    extra: Omit<IOcrJobProgress, 'currentPage' | 'processedCount' | 'totalPages'>,
) => void;

function isTemporaryEagerScratchCode(code: IOcrHostRasterPageFailure['code']): boolean {
    return code === 'SCRATCH_BUDGET_EXCEEDED' || code === 'STAGING_DISK_BUDGET';
}

function isOcrFatalRasterError(error: unknown): boolean {
    if (error instanceof PdfRasterHostError) {
        return (
            error.code === 'DEADLINE_EXCEEDED' ||
            error.code === 'SOURCE_REPLACED' ||
            error.code === 'TERMINATION_UNPROVEN' ||
            error.code === 'EXCLUSIVE_RENDERER_UNPROVEN' ||
            error.code === 'RENDERER_CRASHED' ||
            error.code === 'VERIFICATION_FAILED' ||
            error.code === 'DOWNLOAD_FAILED'
        );
    }
    if (error instanceof PdfDerivedViewError) {
        return error.code === 'SOURCE_REPLACED' || error.code === 'TERMINATION_UNPROVEN';
    }
    return false;
}

/**
 * Runs supersession selection, DPI/geometry probing, D26 raster preparation,
 * and checkpointed page recognition across all batches.
 */
async function recognizeOcrJobPages(stage: {
    job: IOcrJob;
    checkpointDir: string;
    activeRasterBackend: TOcrRasterBackend;
    requestedSelection: TOcrPdfPageSelection;
    supersessionPolicy: NonNullable<IOcrSearchablePdfOptions['supersessionPolicy']>;
    jobAbort: AbortController;
    jobSignal: AbortSignal;
    recordUnprovenTermination: (error: unknown) => void;
    publish: TPublishOcrProgress;
}) {
    const {
        job,
        checkpointDir,
        activeRasterBackend,
        requestedSelection,
        supersessionPolicy,
        jobAbort,
        jobSignal,
        recordUnprovenTermination,
        publish,
    } = stage;
    const { paths, sourcePdfPath, options, log } = job;
    const warnings = new OcrJobMessages<string>();
    const errors = new OcrJobMessages<string>();
    const diagnostics = new OcrJobMessages<IOcrDiagnostic>();
    const runEngine = createJobOcrEngine(job);
    const pageSizeSource = createOcrPageSizeSource({
        ...(paths.pdfPageOpsBinary ? { pdfPageOpsBinary: paths.pdfPageOpsBinary } : {}),
        tempDir: paths.tempDir,
        signal: jobSignal,
        log,
    });
    const initialSourceWitness = await readFileIdentity(sourcePdfPath);
    const hasRasterHost = job.openRasterJob !== undefined || canUsePdfRasterHost();
    const abortForUnproven = (error: unknown, kind: 'native' | 'engine') => {
        recordUnprovenTermination(error);
        jobAbort.abort(createAbortError(`OCR job stopped after unproven ${kind} termination`));
    };
    const cleanupMode = options.preprocessingMode === undefined ? undefined : getOcrScanCleanupMode(options.preprocessingMode);
    const earlyPrintModels = new Map<TOcrModelCode, Promise<void>>();
    const earlyPrintDictionaries = new Map<string, Promise<ReadonlySet<string>>>();
    const fusionLexicons = new Map<TOcrModelCode, Promise<ITraineddataLexicon | null>>();
    const preparedLanguages = new Set<string>();
    let processedPageCount = 0;
    /** The pages this run restored or recognized and checkpointed: exactly the pages it writes. */
    const acceptedPages = new Set<number>();
    let hadTargetPages = false;
    let pageSizeWarningReported = false;
    let removeCropDerivedView: IPdfDerivedView | null = null;
    const removeCropViewPages = new Set<number>();
    let removeCropViewFailureMessage: string | null = null;
    /**
     * True until the job enqueues its first raster-host run, batch or single
     * page. That run renders at most `OCR_RASTER_FIRST_BATCH_MAX_PAGES` pages;
     * restored, refused and omitted pages never enqueue one.
     */
    let firstRasterDispatchPending = true;
    const dpiDecryptScope =
        options.renderDpi === undefined
            ? createPdfJobDecryptScope({
                  sourcePath: sourcePdfPath,
                  ...(initialSourceWitness === null ? {} : { sourceWitness: initialSourceWitness }),
                  scratchRoot: paths.tempDir,
                  ownerId: `ocr:${job.jobId}:dpi`,
                  ...(paths.pdfPageOpsBinary ? { pageOpsBinaryPath: paths.pdfPageOpsBinary } : {}),
                  log,
              })
            : null;
    let recognizeFailure: unknown;
    let hasRecognizeFailure = false;
    let disposeError: unknown;

    try {
        for (const requestBatch of iterateOcrPageRequestBatches(requestedSelection)) {
            throwIfAborted(jobSignal);
            const selection = await selectOcrPagesForSupersession({
                sourcePdfPath,
                pages: requestBatch,
                supersessionPolicy,
                ...(paths.pdfPageOpsBinary ? { pdfPageOpsBinary: paths.pdfPageOpsBinary } : {}),
                log,
                signal: jobSignal,
            });
            warnings.push(...selection.warnings);
            diagnostics.push(...selection.diagnostics);
            const targetPages = selection.pages;
            const batchOffset = processedPageCount;
            const batchFirstPage = targetPages[0]?.pageNumber ?? requestBatch[0]?.pageNumber ?? 0;
            processedPageCount += requestBatch.length;
            if (targetPages.length === 0) {
                publish(requestBatch.at(-1)?.pageNumber ?? 0, processedPageCount, { phase: 'processing' });
                continue;
            }
            hadTargetPages = true;
            const pageNumbers = targetPages.map((page) => page.pageNumber);
            // Restore checkpoints before model prep so offline resumes need no models or rasters.
            const targetPageNumbers = new Set(pageNumbers);
            const restorablePages = new Set<number>();
            for (const pageNumber of await listOcrPageCheckpointPages(checkpointDir)) {
                if (
                    targetPageNumbers.has(pageNumber) &&
                    (await restoreOcrPageCheckpoint(checkpointDir, pageNumber, activeRasterBackend)) !== null
                ) {
                    restorablePages.add(pageNumber);
                }
            }
            const pagesToRecognize = targetPages.filter((page) => !restorablePages.has(page.pageNumber));
            const missingLanguages = uniq(pagesToRecognize.flatMap((page) => page.languages)).filter(
                (language) => !preparedLanguages.has(language),
            );
            if (missingLanguages.length > 0) {
                publish(batchFirstPage, batchOffset, { phase: 'model-prep' });
                await job.prepareLanguageModels(missingLanguages, jobSignal);
                for (const language of missingLanguages) {
                    preparedLanguages.add(language);
                }
            }

            publish(batchFirstPage, batchOffset, { phase: 'dpi-inspection' });
            // Overlap the two independent read-only PDF probes while keeping progress phase order.
            const pageSizeProbePromise = pageSizeSource.read(sourcePdfPath, pageNumbers);
            void pageSizeProbePromise.catch(() => undefined);
            const sourceDpi =
                options.renderDpi === undefined
                    ? await detectSourceDpiDetails(sourcePdfPath, log, jobSignal, pageNumbers, undefined, undefined, undefined, {
                          ...(dpiDecryptScope === null ? {} : { decryptScope: dpiDecryptScope }),
                          ...(paths.pdfPageOpsBinary ? { pdfPageOpsBinary: paths.pdfPageOpsBinary } : {}),
                      }).catch((error: unknown) => {
                          if (jobSignal.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
                              throw error;
                          }
                          if (error instanceof PdfDerivedViewError && error.code === 'SOURCE_REPLACED') {
                              throw new OcrFatalJobError(error.message, { cause: error });
                          }
                          log('warn', 'Source DPI inspection failed; using default OCR resolution', { error: getErrorMessage(error) });
                          return null;
                      })
                    : null;
            publish(batchFirstPage, batchOffset, { phase: 'page-size-probing' });
            const pageSizeProbe = await pageSizeProbePromise;
            if (pageSizeProbe.status === 'degraded' && !pageSizeWarningReported) {
                warnings.push(pageSizeProbe.message);
                pageSizeWarningReported = true;
            }
            const { pageSizes } = pageSizeProbe;
            const { sourceDpiByPage, documentDpi } = await readPhysicalOcrSourceDpi(sourceDpi, pageSizes, pageNumbers);
            const maxConcurrentPassesPerPage = pagesToRecognize.reduce(
                (max, page) => Math.max(max, planMultilingualScriptPasses(page.languages as readonly TOcrLanguageCode[]).passes.length),
                1,
            );
            const { lanes, cleanupThreads, engineThreads, enginePoolLanes } = getOcrPageConcurrency(
                Math.max(1, pagesToRecognize.length),
                paths,
                options,
                maxConcurrentPassesPerPage,
            );
            const extractionDpi = resolveOcrExtractionDpi(documentDpi ?? options.renderDpi);

            const batchOffCropPages = pagesToRecognize
                .filter((page) => {
                    const dpi = resolveOcrPageDpi(extractionDpi, sourceDpiByPage.get(page.pageNumber));
                    return planOcrPageRaster(pageSizes.get(page.pageNumber), dpi).hostPlan?.requiresRemoveCrop === true;
                })
                .map((page) => page.pageNumber);
            if (batchOffCropPages.some((pageNumber) => !removeCropViewPages.has(pageNumber)) && removeCropViewFailureMessage === null) {
                if (removeCropDerivedView !== null) {
                    const previousView = removeCropDerivedView;
                    removeCropDerivedView = null;
                    await previousView.dispose();
                }
                const combinedOffCropPages = uniq([...removeCropViewPages, ...batchOffCropPages]).sort((left, right) => left - right);
                try {
                    removeCropDerivedView = await createPdfDerivedView({
                        kind: 'remove-crop',
                        sourcePath: sourcePdfPath,
                        ...(initialSourceWitness === null ? {} : { sourceWitness: initialSourceWitness }),
                        pages: combinedOffCropPages,
                        scratchRoot: paths.tempDir,
                        ownerId: `ocr:${job.jobId}`,
                        priority: 'user',
                        ...(paths.pdfPageOpsBinary ? { pageOpsBinaryPath: paths.pdfPageOpsBinary } : {}),
                        signal: jobSignal,
                    });
                    for (const pageNumber of combinedOffCropPages) {
                        removeCropViewPages.add(pageNumber);
                    }
                } catch (viewError) {
                    if (getUnprovenNativeTerminationDetail(viewError) !== undefined) {
                        abortForUnproven(viewError, 'native');
                        throw new OcrFatalJobError(getErrorMessage(viewError), { cause: viewError });
                    }
                    if (jobSignal.aborted || isAbortError(viewError)) {
                        throw viewError;
                    }
                    if (viewError instanceof PdfDerivedViewError && viewError.code === 'SOURCE_REPLACED') {
                        throw new OcrFatalJobError(viewError.message, { cause: viewError });
                    }
                    removeCropViewFailureMessage = getErrorMessage(viewError);
                    log('warn', 'Failed to stage remove-crop derived view for off-crop OCR pages', {
                        pages: combinedOffCropPages,
                        error: removeCropViewFailureMessage,
                    });
                }
            }
            const retainedUnprovenRasterPaths = new Set<string>();
            const pendingRasterRemovals = new Set<Promise<void>>();

            interface IHostStagedBatchCleanup {
                stagedDir: string;
                remainingPages: Set<number>;
                cleanup: () => Promise<void>;
                cleaned: boolean;
            }
            const hostBatchCleanupByPage = new Map<number, IHostStagedBatchCleanup>();
            const activeHostBatchCleanups = new Set<IHostStagedBatchCleanup>();
            const hasRetainedPathInStagedDir = (stagedDir: string) => {
                if (stagedDir.length === 0) {
                    return retainedUnprovenRasterPaths.size > 0;
                }
                const prefix = stagedDir.endsWith(sep) ? stagedDir : `${stagedDir}${sep}`;
                for (const retainedPath of retainedUnprovenRasterPaths) {
                    if (retainedPath === stagedDir || retainedPath.startsWith(prefix)) {
                        return true;
                    }
                }
                return false;
            };
            const registerHostBatchCleanup = (
                pageNumbersInBatch: readonly number[],
                stagedDir: string | undefined,
                cleanup: (() => Promise<void>) | undefined,
            ) => {
                if (cleanup === undefined || pageNumbersInBatch.length === 0) {
                    return;
                }
                const tracker: IHostStagedBatchCleanup = {
                    stagedDir: stagedDir ?? '',
                    remainingPages: new Set(pageNumbersInBatch),
                    cleanup,
                    cleaned: false,
                };
                activeHostBatchCleanups.add(tracker);
                for (const pageNo of pageNumbersInBatch) {
                    hostBatchCleanupByPage.set(pageNo, tracker);
                }
            };
            const releaseHostBatchPage = async (pageNumber: number) => {
                const tracker = hostBatchCleanupByPage.get(pageNumber);
                if (tracker === undefined) {
                    return;
                }
                hostBatchCleanupByPage.delete(pageNumber);
                tracker.remainingPages.delete(pageNumber);
                if (tracker.remainingPages.size === 0 && !tracker.cleaned && !hasRetainedPathInStagedDir(tracker.stagedDir)) {
                    tracker.cleaned = true;
                    activeHostBatchCleanups.delete(tracker);
                    await tracker.cleanup().catch(() => undefined);
                }
            };
            let heldRasterBytes = 0;
            const heldRasterByPage = new Map<number, number>();
            const scratchReleaseWaiters = new Set<() => void>();
            const notifyScratchWaiters = () => {
                for (const wake of [...scratchReleaseWaiters]) {
                    scratchReleaseWaiters.delete(wake);
                    wake();
                }
            };
            const holdRasterBytes = (pageNumber: number, bytes: number) => {
                heldRasterBytes += bytes;
                heldRasterByPage.set(pageNumber, (heldRasterByPage.get(pageNumber) ?? 0) + bytes);
            };
            const setHeldHostRasterBytes = (pageNumber: number, bytes: number) => {
                const previousBytes = heldRasterByPage.get(pageNumber) ?? 0;
                const delta = bytes - previousBytes;
                heldRasterBytes += delta;
                if (bytes <= 0) {
                    heldRasterByPage.delete(pageNumber);
                } else {
                    heldRasterByPage.set(pageNumber, bytes);
                }
                if (delta < 0) {
                    notifyScratchWaiters();
                }
            };
            const releaseRasterBytes = (pageNumber: number) => {
                const existing = heldRasterByPage.get(pageNumber);
                if (existing === undefined) {
                    return;
                }
                heldRasterBytes -= existing;
                heldRasterByPage.delete(pageNumber);
                notifyScratchWaiters();
            };
            const holdTransientHostScratchBytes = (bytes: number) => {
                if (bytes > 0) {
                    heldRasterBytes += bytes;
                }
            };
            const releaseTransientHostScratchBytes = (bytes: number) => {
                if (bytes > 0) {
                    heldRasterBytes -= bytes;
                }
                notifyScratchWaiters();
            };
            const waitForScratchRelease = (pageSignal: AbortSignal) => {
                throwIfAborted(pageSignal);
                return new Promise<void>((resolve, reject) => {
                    const onRelease = () => {
                        pageSignal.removeEventListener('abort', onAbort);
                        resolve();
                    };
                    const onAbort = () => {
                        scratchReleaseWaiters.delete(onRelease);
                        reject(pageSignal.reason instanceof Error ? pageSignal.reason : createAbortError('OCR job aborted'));
                    };
                    scratchReleaseWaiters.add(onRelease);
                    pageSignal.addEventListener('abort', onAbort, { once: true });
                });
            };

            let draining = false;
            let activeLaneSignal: AbortSignal | null = null;
            let maybeStartEagerRasterPrefetch = () => {};
            const removeRasterFile = (
                pageNumber: number,
                path: string,
                removeOptions?: { triggerEagerPrefetch?: boolean },
            ): Promise<void> | undefined => {
                if (retainedUnprovenRasterPaths.has(path)) {
                    return undefined;
                }
                const removal = rm(path, { force: true })
                    .catch(() => undefined)
                    .then(async () => {
                        const hadScratchWaiters = scratchReleaseWaiters.size > 0;
                        releaseRasterBytes(pageNumber);
                        await releaseHostBatchPage(pageNumber);
                        if (
                            removeOptions?.triggerEagerPrefetch === true &&
                            !hadScratchWaiters &&
                            scratchReleaseWaiters.size === 0 &&
                            !draining
                        ) {
                            maybeStartEagerRasterPrefetch();
                        }
                    })
                    .finally(() => {
                        pendingRasterRemovals.delete(removal);
                    });
                pendingRasterRemovals.add(removal);
                return removal;
            };

            const scratchBudgetBytes = resolveRasterBudgetBytes(await readAvailableScratchBytes(paths.tempDir));
            const scheduledPages = orderOcrBatchPagesByEngineRecipe(targetPages);

            const renderPlans = pagesToRecognize.map((page) => {
                const dpi = resolveOcrPageDpi(extractionDpi, sourceDpiByPage.get(page.pageNumber));
                const raster = planOcrPageRaster(pageSizes.get(page.pageNumber), dpi);
                const languageKey = getOcrEngineLanguageKey(page.languages);
                let batchRenderKey: string | null = null;
                if (raster.hostRefusal === undefined) {
                    if (raster.hostPlan !== undefined) {
                        if (!raster.hostPlan.requiresRemoveCrop || removeCropDerivedView !== null) {
                            batchRenderKey = `pdf-raster-host:${raster.hostPlan.requiresRemoveCrop ? 'uncropped' : 'direct'}:${languageKey}`;
                        }
                    } else if (raster.hostProbeReason !== undefined) {
                        batchRenderKey = `pdf-raster-host:probe:${languageKey}`;
                    }
                }
                return {
                    pageNumber: page.pageNumber,
                    dpi,
                    ...raster,
                    renderKey: batchRenderKey,
                };
            });
            type TRenderPlan = (typeof renderPlans)[number];
            const lookaheadBudgetBytes = Math.min(scratchBudgetBytes, OCR_RASTER_LOOKAHEAD_MAX_BYTES);
            const hostMaxScratchBytes = Math.min(lookaheadBudgetBytes, PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES);
            /**
             * Each page's chunk: consecutive pages sharing a render key. Pages of
             * known geometry form one chunk per key segment; pages the host must
             * probe keep chunks of `OCR_RASTER_BATCH_CHUNK_SIZE`. On its first
             * demand a chunk is cut to the run that renders the demanded page
             * (see `renderRasterBatch`), so runs start where recognition needs
             * them. A page left alone renders on the single-page path.
             */
            const rasterBatchByPage = new Map<number, TRenderPlan[]>();
            const mapRasterChunk = (chunk: readonly TRenderPlan[]) => {
                if (chunk.length > 1) {
                    const mapped = [...chunk];
                    for (const plan of mapped) {
                        rasterBatchByPage.set(plan.pageNumber, mapped);
                    }
                    return;
                }
                for (const plan of chunk) {
                    rasterBatchByPage.delete(plan.pageNumber);
                }
            };
            const knownGeometryPlans = renderPlans.filter((plan) => plan.hostPlan !== undefined);
            const probedGeometryPlans = renderPlans.filter((plan) => plan.hostPlan === undefined);
            // Known geometry is sized at dispatch against the lookahead budget then available.
            // Splitting before the two-page first run could strand a fitting follow-up
            // across a boundary that assumed those first pages were still staged.
            for (const chunk of planOcrRasterBatches(knownGeometryPlans, Number.POSITIVE_INFINITY, Number.POSITIVE_INFINITY)) {
                mapRasterChunk(chunk);
            }
            for (const chunk of planOcrRasterBatches(probedGeometryPlans, lookaheadBudgetBytes)) {
                for (const subBatch of splitOcrHostRasterBatches(chunk, hostMaxScratchBytes)) {
                    mapRasterChunk(subBatch);
                }
            }
            type TRasterBatchStatus = 'rendered' | 'skipped-for-scratch';
            interface IPrefetchedRaster {
                path: string;
                dpi: number;
                rasterBackend: TOcrRasterBackend;
            }
            interface IPrefetchedFailure {
                dpi: number;
                failure: IOcrHostRasterPageFailure;
            }
            const rasterBatchRuns = new Map<readonly unknown[], Promise<TRasterBatchStatus>>();
            const prefetchedRasters = new Map<number, IPrefetchedRaster>();
            const prefetchedFailures = new Map<number, IPrefetchedFailure>();
            const claimedRenderPages = new Set<number>();
            const demandedRenderPages = new Set<number>();
            const reclaimedPrefetchedPages = new Set<number>();
            const failureRecoveryPages = new Set<number>();
            let activeHostRenderCount = 0;
            const rasterBackendByPage = new Map<number, TOcrRasterBackend>();
            const takePrefetchedRaster = (pageNumber: number, requestedDpi?: number) => {
                const prefetched = prefetchedRasters.get(pageNumber);
                if (prefetched === undefined) {
                    return undefined;
                }
                if (requestedDpi !== undefined && prefetched.dpi !== requestedDpi) {
                    return undefined;
                }
                prefetchedRasters.delete(pageNumber);
                return prefetched;
            };
            const takePrefetchedFailure = (pageNumber: number, requestedDpi?: number) => {
                const prefetched = prefetchedFailures.get(pageNumber);
                if (prefetched === undefined) {
                    return undefined;
                }
                if (requestedDpi !== undefined && prefetched.dpi !== requestedDpi) {
                    return undefined;
                }
                prefetchedFailures.delete(pageNumber);
                return prefetched.failure;
            };
            const reclaimUnconsumedPrefetchedRasters = async () => {
                const entries = [...prefetchedRasters.entries()].filter(([prefetchedPage]) => !claimedRenderPages.has(prefetchedPage));
                if (entries.length === 0) {
                    return false;
                }
                for (const [prefetchedPage] of entries) {
                    prefetchedRasters.delete(prefetchedPage);
                    reclaimedPrefetchedPages.add(prefetchedPage);
                }
                await Promise.all(
                    entries.map(([prefetchedPage, prefetched]) => removeRasterFile(prefetchedPage, prefetched.path) ?? Promise.resolve()),
                );
                return true;
            };
            const buildHostTarget = (plan: (typeof renderPlans)[number]): TOcrHostRasterTarget =>
                plan.hostPlan !== undefined
                    ? {
                          kind: 'render',
                          pageNumber: plan.pageNumber,
                          hostPlan: plan.hostPlan,
                      }
                    : {
                          kind: 'probe',
                          pageNumber: plan.pageNumber,
                          dpi: plan.dpi,
                          probeReason: plan.hostProbeReason ?? 'missing-geometry',
                      };
            /**
             * Scratch that runs with unmeasured pages may take beyond what they
             * reserved: the host admits each probed page up to the run's
             * `maxScratchBytes`, so an estimate can undercount. A run longer
             * than `OCR_RASTER_BATCH_CHUNK_SIZE` is admitted only with this
             * charged as well.
             */
            let unmeasuredRasterShortfallBytes = 0;
            const resolveRangeLimitSuffix = (
                rasterBatch: readonly TRenderPlan[],
                hostResult: Awaited<ReturnType<typeof renderOcrPagesWithPdfRasterHost>>,
            ): TRenderPlan[] => {
                if (rasterBatch.length <= OCR_RASTER_BATCH_CHUNK_SIZE || hostResult.renderedPages.length === 0) {
                    return [];
                }
                const failureByPage = new Map(hostResult.failedPages.map((failure) => [failure.pageNumber, failure]));
                const firstRangeIndex = rasterBatch.findIndex((plan) => {
                    const failure = failureByPage.get(plan.pageNumber);
                    // Protocol v2 uses the same code for a single oversized span.
                    // Only a cumulative aggregate or unique cap resets on reopen.
                    return failure?.code === 'RANGE_LIMIT_EXCEEDED' && /^(?:Aggregate|Unique) /u.test(failure.message);
                });
                if (firstRangeIndex <= 0) {
                    return [];
                }
                const suffix = rasterBatch.slice(firstRangeIndex);
                return suffix.every((plan) => failureByPage.get(plan.pageNumber)?.code === 'RANGE_LIMIT_EXCEEDED') ? suffix : [];
            };
            /**
             * A page no run owns yet. A lane may already wait on it: every lane
             * that reaches a chunk page renders it through this map.
             */
            const isUnclaimedChunkPage = (plan: TRenderPlan, chunk: readonly TRenderPlan[]) =>
                rasterBatchByPage.get(plan.pageNumber) === chunk &&
                !prefetchedRasters.has(plan.pageNumber) &&
                !prefetchedFailures.has(plan.pageNumber);
            const renderRasterBatch = (
                pageNumber: number,
                chunk: TRenderPlan[],
                pageSignal: AbortSignal,
                mode: 'demand' | 'eager' = 'demand',
            ): Promise<TRasterBatchStatus> => {
                const isEager = mode === 'eager';
                const existingRun = rasterBatchRuns.get(chunk);
                if (existingRun !== undefined) {
                    return existingRun;
                }
                if (!hasRasterHost) {
                    if (isEager) {
                        return Promise.resolve('skipped-for-scratch');
                    }
                    throw new OcrFatalJobError('PDF raster host is unavailable before Electron app is ready');
                }
                // Cut the run from the demanded page forward, within the page
                // cap, through pages no other run or lane owns, while its peak
                // fits the scratch left beside every live and reserved raster.
                const startIndex = chunk.findIndex((plan) => plan.pageNumber === pageNumber);
                if (startIndex < 0) {
                    if (!isEager) {
                        rasterBatchByPage.delete(pageNumber);
                    }
                    return Promise.resolve('skipped-for-scratch');
                }
                if (isEager && chunk[startIndex]!.hostPlan === undefined) {
                    return Promise.resolve('skipped-for-scratch');
                }
                const steadyMaxPages =
                    chunk[startIndex]!.hostPlan !== undefined ? OCR_RASTER_STEADY_BATCH_MAX_PAGES : OCR_RASTER_BATCH_CHUNK_SIZE;
                const maxPages = firstRasterDispatchPending ? OCR_RASTER_FIRST_BATCH_MAX_PAGES : steadyMaxPages;
                const remainingLookaheadBudgetBytes = Math.max(0, lookaheadBudgetBytes - heldRasterBytes);
                let hostBatchMaxScratchBytes = Math.min(PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES, remainingLookaheadBudgetBytes);
                let expandedBatchMaxScratchBytes = Math.min(
                    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                    Math.max(0, remainingLookaheadBudgetBytes - unmeasuredRasterShortfallBytes),
                );
                const rasterBatch: TRenderPlan[] = [];
                let stoppedForScratch = false;
                let batchRetainedBytes = 0;
                let batchScratchBytes = 0;
                let maxEagerPageBytes = 0;
                for (let index = startIndex; index < chunk.length && rasterBatch.length < maxPages; index += 1) {
                    const plan = chunk[index]!;
                    if (isEager) {
                        if (
                            plan.hostPlan === undefined ||
                            reclaimedPrefetchedPages.has(plan.pageNumber) ||
                            failureRecoveryPages.has(plan.pageNumber) ||
                            demandedRenderPages.has(plan.pageNumber) ||
                            !isUnclaimedChunkPage(plan, chunk)
                        ) {
                            break;
                        }
                    } else if (index !== startIndex && !isUnclaimedChunkPage(plan, chunk)) {
                        break;
                    }
                    const candidateScratchBytes = Math.max(
                        batchScratchBytes,
                        estimatePdfRasterScratchBytes(plan.rasterBytes, batchRetainedBytes),
                    );
                    let iterHostMaxScratchBytes = hostBatchMaxScratchBytes;
                    let iterExpandedMaxScratchBytes = expandedBatchMaxScratchBytes;
                    if (isEager) {
                        const candidateMaxPageBytes = Math.max(maxEagerPageBytes, plan.hostPlan!.pnmBytes);
                        const laneReserveBytes = estimatePdfRasterScratchBytes(
                            candidateMaxPageBytes,
                            Math.max(0, lanes - 1) * candidateMaxPageBytes,
                        );
                        const effectiveEagerBudgetBytes = Math.min(
                            lookaheadBudgetBytes,
                            Math.max(0, scratchBudgetBytes - laneReserveBytes),
                        );
                        const remainingEagerBudgetBytes = Math.max(0, effectiveEagerBudgetBytes - heldRasterBytes);
                        iterHostMaxScratchBytes = Math.min(PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES, remainingEagerBudgetBytes);
                        iterExpandedMaxScratchBytes = Math.min(
                            PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                            Math.max(0, remainingEagerBudgetBytes - unmeasuredRasterShortfallBytes),
                        );
                    }
                    const candidateMaxScratchBytes =
                        rasterBatch.length >= OCR_RASTER_BATCH_CHUNK_SIZE ? iterExpandedMaxScratchBytes : iterHostMaxScratchBytes;
                    if (candidateScratchBytes > candidateMaxScratchBytes) {
                        stoppedForScratch = true;
                        break;
                    }
                    if (isEager) {
                        maxEagerPageBytes = Math.max(maxEagerPageBytes, plan.hostPlan!.pnmBytes);
                        hostBatchMaxScratchBytes = iterHostMaxScratchBytes;
                        expandedBatchMaxScratchBytes = iterExpandedMaxScratchBytes;
                    }
                    batchRetainedBytes += plan.rasterBytes;
                    batchScratchBytes = candidateScratchBytes;
                    rasterBatch.push(plan);
                }
                // Eager prefetch commits only an untrimmed multi-page chunk;
                // leave trimmed or singleton candidates untouched for demand.
                if (isEager && (stoppedForScratch || rasterBatch.length <= 1)) {
                    return Promise.resolve('skipped-for-scratch');
                }
                const runPages = new Set(rasterBatch.length > 1 ? rasterBatch.map((plan) => plan.pageNumber) : [pageNumber]);
                const isLeftInChunk = (plan: TRenderPlan) =>
                    !runPages.has(plan.pageNumber) && rasterBatchByPage.get(plan.pageNumber) === chunk;
                mapRasterChunk(chunk.slice(0, startIndex).filter(isLeftInChunk));
                mapRasterChunk(chunk.slice(startIndex).filter(isLeftInChunk));
                if (rasterBatch.length <= 1) {
                    rasterBatchByPage.delete(pageNumber);
                    if (stoppedForScratch) {
                        log('debug', 'OCR page batch would exceed scratch space; rendering its page alone', { pageNumber });
                    }
                    return Promise.resolve('skipped-for-scratch');
                }
                for (const plan of rasterBatch) {
                    rasterBatchByPage.set(plan.pageNumber, rasterBatch);
                }

                const runMaxScratchBytes =
                    rasterBatch.length > OCR_RASTER_BATCH_CHUNK_SIZE ? expandedBatchMaxScratchBytes : hostBatchMaxScratchBytes;
                const planByPage = new Map(rasterBatch.map((plan) => [plan.pageNumber, plan]));
                const batchOverheadBytes = Math.max(0, batchScratchBytes - batchRetainedBytes);
                const batchShortfallBytes = rasterBatch.some((plan) => plan.hostPlan === undefined)
                    ? Math.max(0, runMaxScratchBytes - batchScratchBytes)
                    : 0;
                for (const plan of rasterBatch) {
                    holdRasterBytes(plan.pageNumber, plan.rasterBytes);
                }
                holdTransientHostScratchBytes(batchOverheadBytes);
                unmeasuredRasterShortfallBytes += batchShortfallBytes;
                activeHostRenderCount += 1;
                const firstDispatch = firstRasterDispatchPending;
                firstRasterDispatchPending = false;
                const targets = rasterBatch.map(buildHostTarget);
                const usesDerivedView =
                    removeCropDerivedView !== null && rasterBatch.some((plan) => plan.hostPlan?.requiresRemoveCrop === true);
                log('debug', 'OCR raster batch enqueued', {
                    firstPage: rasterBatch[0]!.pageNumber,
                    lastPage: rasterBatch.at(-1)!.pageNumber,
                    pages: rasterBatch.length,
                    firstDispatch,
                    eager: isEager,
                    peakScratchBytes: batchScratchBytes,
                    maxScratchBytes: runMaxScratchBytes,
                });
                const deferEagerScratchRefusal = (detail?: Record<string, unknown>): TRasterBatchStatus => {
                    for (const plan of rasterBatch) {
                        releaseRasterBytes(plan.pageNumber);
                        failureRecoveryPages.add(plan.pageNumber);
                    }
                    // Map a fresh chunk reference so any lane that joined this eager run
                    // follows the replacement chunk as a normal demand batch instead of
                    // hitting the settled eager entry or fragmenting into single pages.
                    mapRasterChunk([...rasterBatch]);
                    log('debug', 'Eager OCR raster prefetch deferred after temporary scratch refusal', {
                        firstPage: rasterBatch[0]!.pageNumber,
                        lastPage: rasterBatch.at(-1)!.pageNumber,
                        ...detail,
                    });
                    return 'skipped-for-scratch';
                };
                // The host call enqueues on its FIFO queue before the first await,
                // so no later run opens ahead of this one.
                const run = (async (): Promise<TRasterBatchStatus> => {
                    let scratchUncertain = false;
                    try {
                        const hostResult = await renderOcrPagesWithPdfRasterHost({
                            sourcePdfPath,
                            ...(usesDerivedView ? { derivedView: removeCropDerivedView } : {}),
                            expectedSourceWitness: initialSourceWitness,
                            scratchRoot: paths.tempDir,
                            targets,
                            brokerOwnerId: `ocr:${job.jobId}`,
                            maxScratchBytes: runMaxScratchBytes,
                            ...(job.openRasterJob === undefined ? {} : { openRasterJob: job.openRasterJob }),
                            onUnprovenTermination: (error) => abortForUnproven(error, 'native'),
                            log,
                            signal: pageSignal,
                        });
                        // A scratch refusal on an unclaimed eager attempt with no
                        // rendered pages leaves the chunk to normal demand without
                        // turning temporary contention into published page errors.
                        if (
                            isEager &&
                            hostResult.renderedPages.length === 0 &&
                            hostResult.failedPages.length > 0 &&
                            hostResult.failedPages.every((failedPage) => isTemporaryEagerScratchCode(failedPage.code))
                        ) {
                            return deferEagerScratchRefusal({ code: hostResult.failedPages[0]!.code });
                        }
                        // A long run can spend the host session's cumulative range
                        // budget where shorter runs succeed: its pages that never
                        // rendered go back to chunks of the incumbent size, each on
                        // a fresh host job once demanded. Remapped chunks never
                        // exceed that size, so this happens once per page.
                        const rangeLimitSuffix = resolveRangeLimitSuffix(rasterBatch, hostResult);
                        const rangeLimitPageNumbers = new Set(rangeLimitSuffix.map((plan) => plan.pageNumber));
                        const eagerScratchDeferred = isEager
                            ? rasterBatch.filter((plan) => {
                                  if (rangeLimitPageNumbers.has(plan.pageNumber)) {
                                      return false;
                                  }
                                  const failure = hostResult.failedPages.find((entry) => entry.pageNumber === plan.pageNumber);
                                  return failure !== undefined && isTemporaryEagerScratchCode(failure.code);
                              })
                            : [];
                        const remappedPages = new Set([...rangeLimitPageNumbers, ...eagerScratchDeferred.map((plan) => plan.pageNumber)]);
                        for (const failedPage of hostResult.failedPages) {
                            releaseRasterBytes(failedPage.pageNumber);
                            if (remappedPages.has(failedPage.pageNumber)) {
                                continue;
                            }
                            prefetchedFailures.set(failedPage.pageNumber, {
                                dpi: planByPage.get(failedPage.pageNumber)!.dpi,
                                failure: failedPage,
                            });
                        }
                        if (eagerScratchDeferred.length > 0) {
                            log('debug', 'Eager OCR raster prefetch deferred scratch-refused pages after verified prefix', {
                                firstPage: eagerScratchDeferred[0]!.pageNumber,
                                lastPage: eagerScratchDeferred.at(-1)!.pageNumber,
                                deferredPages: eagerScratchDeferred.length,
                            });
                            for (const plan of eagerScratchDeferred) {
                                rasterBatchByPage.delete(plan.pageNumber);
                                failureRecoveryPages.add(plan.pageNumber);
                            }
                            for (const remapped of planOcrRasterBatches(eagerScratchDeferred)) {
                                mapRasterChunk(remapped);
                            }
                        }
                        if (rangeLimitSuffix.length > 0) {
                            log('debug', 'OCR raster batch reached the host range budget; re-planning its remaining pages', {
                                firstPage: rangeLimitSuffix[0]!.pageNumber,
                                lastPage: rangeLimitSuffix.at(-1)!.pageNumber,
                            });
                            for (const plan of rangeLimitSuffix) {
                                rasterBatchByPage.delete(plan.pageNumber);
                                failureRecoveryPages.add(plan.pageNumber);
                            }
                            for (const remapped of planOcrRasterBatches(rangeLimitSuffix)) {
                                mapRasterChunk(remapped);
                            }
                        }
                        const settledPages = new Set([
                            ...hostResult.renderedPages.map((page) => page.pageNumber),
                            ...hostResult.failedPages.map((page) => page.pageNumber),
                        ]);
                        const unrenderedSuffix = rasterBatch.filter((plan) => !settledPages.has(plan.pageNumber));
                        if (unrenderedSuffix.length > 0) {
                            for (const plan of unrenderedSuffix) {
                                releaseRasterBytes(plan.pageNumber);
                                rasterBatchByPage.delete(plan.pageNumber);
                                failureRecoveryPages.add(plan.pageNumber);
                            }
                            for (const remapped of planOcrRasterBatches(unrenderedSuffix)) {
                                mapRasterChunk(remapped);
                            }
                        }
                        if (hostResult.renderedPages.length > 0) {
                            registerHostBatchCleanup(
                                hostResult.renderedPages.map((page) => page.pageNumber),
                                hostResult.stagedDir,
                                hostResult.cleanupStagedOutputs,
                            );
                            for (const rendered of hostResult.renderedPages) {
                                setHeldHostRasterBytes(rendered.pageNumber, rendered.bytes);
                                prefetchedRasters.set(rendered.pageNumber, {
                                    path: rendered.outputPath,
                                    dpi: planByPage.get(rendered.pageNumber)!.dpi,
                                    rasterBackend: activeRasterBackend,
                                });
                            }
                        }
                        return 'rendered';
                    } catch (error) {
                        // Scratch of a renderer whose exit is unproven stays charged.
                        scratchUncertain = getUnprovenNativeTerminationDetail(error) !== undefined;
                        if (!scratchUncertain) {
                            for (const plan of rasterBatch) {
                                releaseRasterBytes(plan.pageNumber);
                            }
                        }
                        if (
                            isEager &&
                            !scratchUncertain &&
                            !pageSignal.aborted &&
                            !isAbortError(error) &&
                            error instanceof PdfRasterHostError &&
                            isTemporaryEagerScratchCode(error.code)
                        ) {
                            return deferEagerScratchRefusal({ code: error.code });
                        }
                        throw error;
                    } finally {
                        activeHostRenderCount = Math.max(0, activeHostRenderCount - 1);
                        if (scratchUncertain) {
                            notifyScratchWaiters();
                        } else {
                            unmeasuredRasterShortfallBytes -= batchShortfallBytes;
                            releaseTransientHostScratchBytes(batchOverheadBytes);
                        }
                    }
                })();
                rasterBatchRuns.set(rasterBatch, run);
                if (isEager) {
                    // Observe unjoined eager rejections immediately so no rejection escapes
                    // unhandled and job-fatal host errors still abort the job.
                    void run.catch((error: unknown) => {
                        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                            abortForUnproven(error, 'native');
                            return;
                        }
                        if (isOcrFatalRasterError(error)) {
                            if (!jobSignal.aborted) {
                                jobAbort.abort(new OcrFatalJobError(getErrorMessage(error), { cause: error }));
                            }
                            return;
                        }
                        if (isOcrFatalJobError(error) && !jobSignal.aborted) {
                            jobAbort.abort(error);
                        }
                    });
                }
                return run;
            };

            maybeStartEagerRasterPrefetch = () => {
                if (
                    draining ||
                    firstRasterDispatchPending ||
                    activeHostRenderCount > 0 ||
                    prefetchedRasters.size > 0 ||
                    scratchReleaseWaiters.size > 0 ||
                    activeLaneSignal === null ||
                    activeLaneSignal.aborted ||
                    jobSignal.aborted
                ) {
                    return;
                }
                const nextPage = scheduledPages.find(
                    (page) =>
                        !restorablePages.has(page.pageNumber) &&
                        !demandedRenderPages.has(page.pageNumber) &&
                        !prefetchedRasters.has(page.pageNumber),
                );
                if (
                    nextPage === undefined ||
                    reclaimedPrefetchedPages.has(nextPage.pageNumber) ||
                    failureRecoveryPages.has(nextPage.pageNumber) ||
                    prefetchedFailures.has(nextPage.pageNumber)
                ) {
                    return;
                }
                const chunk = rasterBatchByPage.get(nextPage.pageNumber);
                if (chunk === undefined || chunk.length <= 1 || rasterBatchRuns.has(chunk)) {
                    return;
                }
                const plannedEntry = chunk.find((entry) => entry.pageNumber === nextPage.pageNumber);
                const plannedDpi = resolveOcrPageDpi(extractionDpi, sourceDpiByPage.get(nextPage.pageNumber));
                if (plannedEntry === undefined || plannedEntry.hostPlan === undefined || plannedEntry.dpi !== plannedDpi) {
                    return;
                }
                void renderRasterBatch(nextPage.pageNumber, chunk, activeLaneSignal, 'eager');
            };

            const renderPage = async (pageNumber: number, dpi: number, pageSignal: AbortSignal, renderOptions?: IOcrRenderPageOptions) => {
                let renderedPath: string | undefined;
                let heldSinglePage = false;
                let tookPrefetchedRaster = false;
                activeLaneSignal = pageSignal;
                claimedRenderPages.add(pageNumber);
                demandedRenderPages.add(pageNumber);
                try {
                    const prefetched = takePrefetchedRaster(pageNumber, dpi);
                    if (prefetched !== undefined) {
                        renderedPath = prefetched.path;
                        tookPrefetchedRaster = true;
                    } else {
                        const prefetchedFailure = takePrefetchedFailure(pageNumber, dpi);
                        if (prefetchedFailure !== undefined) {
                            throw new Error(prefetchedFailure.message);
                        }
                    }

                    const plan = planOcrPageRaster(pageSizes.get(pageNumber), dpi);
                    if (renderedPath === undefined && plan.hostRefusal !== undefined) {
                        throw new RangeError(plan.hostRefusal.message);
                    }
                    if (renderedPath === undefined && plan.hostPlan?.requiresRemoveCrop && removeCropDerivedView === null) {
                        throw new Error(removeCropViewFailureMessage ?? 'Off-crop MediaBox derived view is unavailable');
                    }

                    const wasReclaimed = reclaimedPrefetchedPages.delete(pageNumber);
                    let hostBatchAttempted = false;
                    // A run that re-plans this page (range budget) maps it to a
                    // new chunk; follow the map until a run settles the page.
                    while (renderedPath === undefined && !wasReclaimed) {
                        const rasterBatch = rasterBatchByPage.get(pageNumber);
                        const plannedBatchEntry = rasterBatch?.find((entry) => entry.pageNumber === pageNumber);
                        if (rasterBatch === undefined || plannedBatchEntry === undefined || plannedBatchEntry.dpi !== dpi) {
                            break;
                        }
                        const batchStatus = await renderRasterBatch(pageNumber, rasterBatch, pageSignal);
                        if (batchStatus === 'skipped-for-scratch') {
                            const replacementBatch = rasterBatchByPage.get(pageNumber);
                            if (replacementBatch !== undefined && replacementBatch !== rasterBatch) {
                                continue;
                            }
                            break;
                        }
                        hostBatchAttempted = true;
                        const batchPrefetched = takePrefetchedRaster(pageNumber, dpi);
                        if (batchPrefetched !== undefined) {
                            renderedPath = batchPrefetched.path;
                            tookPrefetchedRaster = true;
                            break;
                        }
                        const batchFailure = takePrefetchedFailure(pageNumber, dpi);
                        if (batchFailure !== undefined) {
                            throw new Error(batchFailure.message);
                        }
                        if (reclaimedPrefetchedPages.delete(pageNumber)) {
                            // Another lane reclaimed this prefetched PPM for scratch headroom before we took it;
                            // fall through to single-page host rendering instead of failing the page.
                            hostBatchAttempted = false;
                            break;
                        }
                        if (rasterBatchByPage.get(pageNumber) === rasterBatch) {
                            break;
                        }
                        hostBatchAttempted = false;
                    }

                    if (renderedPath === undefined && !hostBatchAttempted) {
                        if (!hasRasterHost) {
                            throw new OcrFatalJobError('PDF raster host is unavailable before Electron app is ready');
                        }
                        const knownPageBytes = plan.hostPlan?.pnmBytes;
                        const estimatedPageBytes = knownPageBytes ?? Math.min(plan.rasterBytes, OCR_UNMEASURED_RASTER_BYTES);
                        const requiredScratchBytes = estimatePdfRasterScratchBytes(estimatedPageBytes, 0);
                        if (
                            estimatePdfRasterScratchBytes(estimatedPageBytes, heldRasterBytes) > scratchBudgetBytes &&
                            prefetchedRasters.size > 0
                        ) {
                            await reclaimUnconsumedPrefetchedRasters();
                            throwIfAborted(pageSignal);
                        }
                        while (
                            (activeHostRenderCount > 0 || (heldRasterBytes > 0 && requiredScratchBytes <= scratchBudgetBytes)) &&
                            estimatePdfRasterScratchBytes(estimatedPageBytes, heldRasterBytes) > scratchBudgetBytes
                        ) {
                            await waitForScratchRelease(pageSignal);
                            if (
                                estimatePdfRasterScratchBytes(estimatedPageBytes, heldRasterBytes) > scratchBudgetBytes &&
                                prefetchedRasters.size > 0
                            ) {
                                await reclaimUnconsumedPrefetchedRasters();
                            }
                        }
                        throwIfAborted(pageSignal);

                        const remainingOcrBudgetBytes = Math.max(0, scratchBudgetBytes - heldRasterBytes);
                        const singlePageMaxScratchBytes = Math.min(PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES, remainingOcrBudgetBytes);
                        if (
                            knownPageBytes !== undefined &&
                            (estimatePdfRasterScratchBytes(knownPageBytes, heldRasterBytes) > scratchBudgetBytes ||
                                requiredScratchBytes > singlePageMaxScratchBytes)
                        ) {
                            log('warn', 'OCR page raster exceeds remaining scratch budget', {
                                pageNumber,
                                requiredScratchBytes,
                                heldRasterBytes,
                                scratchBudgetBytes,
                                maxScratchBytes: singlePageMaxScratchBytes,
                            });
                            throw new Error(
                                `OCR page ${pageNumber} raster scratch requirement (${requiredScratchBytes} B) exceeds remaining scratch budget (${singlePageMaxScratchBytes} B)`,
                            );
                        }

                        const holdBytes = knownPageBytes !== undefined ? requiredScratchBytes : plan.rasterBytes;
                        const singlePageHostMaxScratchBytes = Math.max(1, singlePageMaxScratchBytes);
                        const singlePageShortfallBytes =
                            knownPageBytes === undefined ? Math.max(0, singlePageHostMaxScratchBytes - holdBytes) : 0;
                        holdRasterBytes(pageNumber, holdBytes);
                        heldSinglePage = true;
                        unmeasuredRasterShortfallBytes += singlePageShortfallBytes;
                        activeHostRenderCount += 1;
                        firstRasterDispatchPending = false;
                        const singleTarget: TOcrHostRasterTarget =
                            plan.hostPlan !== undefined
                                ? { kind: 'render', pageNumber, hostPlan: plan.hostPlan }
                                : { kind: 'probe', pageNumber, dpi, probeReason: plan.hostProbeReason ?? 'missing-geometry' };
                        const usesDerivedView = removeCropDerivedView !== null && plan.hostPlan?.requiresRemoveCrop === true;
                        let hostResult: Awaited<ReturnType<typeof renderOcrPagesWithPdfRasterHost>>;
                        let singlePageScratchUncertain = false;
                        try {
                            hostResult = await renderOcrPagesWithPdfRasterHost({
                                sourcePdfPath,
                                ...(usesDerivedView ? { derivedView: removeCropDerivedView } : {}),
                                expectedSourceWitness: initialSourceWitness,
                                scratchRoot: paths.tempDir,
                                targets: [singleTarget],
                                brokerOwnerId: `ocr:${job.jobId}`,
                                maxScratchBytes: singlePageHostMaxScratchBytes,
                                ...(job.openRasterJob === undefined ? {} : { openRasterJob: job.openRasterJob }),
                                onUnprovenTermination: (error) => abortForUnproven(error, 'native'),
                                log,
                                signal: pageSignal,
                            });
                        } catch (singlePageError) {
                            singlePageScratchUncertain = getUnprovenNativeTerminationDetail(singlePageError) !== undefined;
                            throw singlePageError;
                        } finally {
                            activeHostRenderCount = Math.max(0, activeHostRenderCount - 1);
                            if (!singlePageScratchUncertain) {
                                unmeasuredRasterShortfallBytes -= singlePageShortfallBytes;
                            }
                            notifyScratchWaiters();
                        }
                        const rendered = hostResult.renderedPages[0];
                        if (rendered !== undefined) {
                            setHeldHostRasterBytes(pageNumber, rendered.bytes);
                            registerHostBatchCleanup([pageNumber], hostResult.stagedDir, hostResult.cleanupStagedOutputs);
                            renderedPath = rendered.outputPath;
                        } else {
                            releaseRasterBytes(pageNumber);
                            heldSinglePage = false;
                            const failed = hostResult.failedPages[0];
                            throw new Error(failed?.message ?? `PDF raster host failed to render page ${pageNumber}`);
                        }
                    }

                    if (renderedPath === undefined) {
                        throw new Error(`PDF raster host did not produce a raster for page ${pageNumber}`);
                    }
                    rasterBackendByPage.set(pageNumber, activeRasterBackend);
                    if (tookPrefetchedRaster && prefetchedRasters.size === 0) {
                        maybeStartEagerRasterPrefetch();
                    }
                    return await prepareOcrPageRasterFile({
                        renderedPath,
                        pageNumber,
                        dpi,
                        cleanupMode,
                        cleanupThreads,
                        detectOrientation: renderOptions?.detectOrientation === true,
                        analyzeLayout: renderOptions?.analyzeLayout === true,
                        brokerOwnerId: `ocr:${job.jobId}`,
                        log,
                        signal: pageSignal,
                    });
                } catch (error) {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        if (renderedPath !== undefined) {
                            retainedUnprovenRasterPaths.add(renderedPath);
                        }
                        abortForUnproven(error, 'native');
                        throw new OcrFatalJobError(getErrorMessage(error), { cause: error });
                    }
                    if (renderedPath !== undefined) {
                        await removeRasterFile(pageNumber, renderedPath);
                    } else if (heldSinglePage) {
                        releaseRasterBytes(pageNumber);
                    }
                    if (isOcrFatalRasterError(error)) {
                        throw new OcrFatalJobError(getErrorMessage(error), { cause: error });
                    }
                    throw error;
                } finally {
                    claimedRenderPages.delete(pageNumber);
                }
            };

            const runPageEngine = async (request: TDesktopOcrEngineRequest, engineSignal: AbortSignal) => {
                const requestWithThreads: TDesktopOcrEngineRequest =
                    engineThreads > 1 && request.threads === undefined ? { ...request, threads: engineThreads } : request;
                try {
                    return await runEngine(requestWithThreads, engineSignal);
                } catch (error) {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        if (isOcrEngineImageFile(request.image)) {
                            const rasterPath = request.image.path;
                            retainedUnprovenRasterPaths.add(rasterPath);
                            const lateLaneExit = getOcrEngineLaneExitPromise(error);
                            if (lateLaneExit) {
                                void lateLaneExit.then(() => rm(rasterPath, { force: true }).catch(() => undefined));
                            }
                        }
                        abortForUnproven(error, 'engine');
                        throw new OcrFatalJobError(getErrorMessage(error), { cause: error });
                    }
                    throw error;
                }
            };

            const runNativeOcrAnalyzer = async <T>(rasterPath: string, run: () => Promise<T>): Promise<T> => {
                try {
                    return await run();
                } catch (error) {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        retainedUnprovenRasterPaths.add(rasterPath);
                        abortForUnproven(error, 'native');
                        throw new OcrFatalJobError(getErrorMessage(error), { cause: error });
                    }
                    throw error;
                }
            };

            let batch: Awaited<ReturnType<typeof recognizeOcrPages<IOcrEngineImageFile>>>;
            try {
                publish(batchFirstPage, batchOffset, { phase: 'processing' });
                batch = await withOcrScanCleanupSession(() =>
                    recognizeOcrPages({
                        pages: scheduledPages,
                        extractionDpi,
                        sourceDpiByPage,
                        options,
                        lanes,
                        enginePoolLanes,
                        overlapLayoutAnalysis: enginePoolLanes > 1,
                        signal: jobSignal,
                        renderPage,
                        releaseRaster: (pageNumber, raster) =>
                            removeRasterFile(pageNumber, raster.image.path, { triggerEagerPrefetch: true }),
                        detectOrientation: (pageNumber, raster, orientationSignal) =>
                            runNativeOcrAnalyzer(raster.image.path, () =>
                                tryDetectOcrPageOrientation(raster.image.path, pageNumber, log, orientationSignal, `ocr:${job.jobId}`),
                            ),
                        rotateRaster: async (_pageNumber, raster, clockwiseDegrees) => {
                            const rotatedPath = `${raster.image.path}-rot${clockwiseDegrees}-${randomUUID()}.pnm`;
                            const rotated = await rotateOcrPnmFile(raster.image.path, clockwiseDegrees, rotatedPath).catch(() => null);
                            if (rotated === null) {
                                await rm(rotatedPath, { force: true }).catch(() => undefined);
                                return null;
                            }
                            return {
                                ...rotated,
                                release: () => {
                                    if (retainedUnprovenRasterPaths.has(rotatedPath)) {
                                        return undefined;
                                    }
                                    return rm(rotatedPath, { force: true }).catch(() => undefined);
                                },
                            };
                        },
                        analyzeLayout: (pageNumber, raster, layoutSignal) =>
                            runNativeOcrAnalyzer(raster.image.path, () =>
                                tryAnalyzeOcrPageLayout(raster.image.path, pageNumber, log, layoutSignal, `ocr:${job.jobId}`),
                            ),
                        analyzeTableGrid: (pageNumber, raster, tableBbox, words, tableSignal) =>
                            runNativeOcrAnalyzer(raster.image.path, () =>
                                tryAnalyzeOcrTableGrid(
                                    raster.image.path,
                                    pageNumber,
                                    tableBbox,
                                    words,
                                    log,
                                    tableSignal,
                                    `ocr:${job.jobId}`,
                                ),
                            ),
                        cropRaster: async (_pageNumber, raster, cropPx) => {
                            const cropPath = `${raster.image.path}-col-${randomUUID()}.pnm`;
                            const cropped = await cropOcrPnmFile(raster.image.path, cropPx, cropPath).catch(() => null);
                            if (cropped === null) {
                                await rm(cropPath, { force: true }).catch(() => undefined);
                                return null;
                            }
                            return {
                                ...cropped,
                                width: cropped.image.width,
                                height: cropped.image.height,
                                release: () => {
                                    if (retainedUnprovenRasterPaths.has(cropPath)) {
                                        return undefined;
                                    }
                                    return rm(cropPath, { force: true }).catch(() => undefined);
                                },
                            };
                        },
                        runEngine: runPageEngine,
                        prepareEarlyPrintModels: (codes, signal) => job.prepareEarlyPrintModels(codes, signal ?? jobSignal),
                        earlyPrintModels,
                        earlyPrintDictionaries,
                        fusionLexicons,
                        readModel: (code: TOcrModelCode) => readFile(join(paths.tessdataPath, `${code}.traineddata`)),
                        restorePage: async (pageNumber) =>
                            restorablePages.has(pageNumber)
                                ? await restoreOcrPageCheckpoint(checkpointDir, pageNumber, activeRasterBackend)
                                : null,
                        acceptPage: (page) =>
                            persistOcrPageCheckpoint(checkpointDir, page, {
                                rasterBackend: rasterBackendByPage.get(page.pageNumber) ?? activeRasterBackend,
                            }),
                        onPageDone: (pageNumber, activePages, processed) => {
                            publish(pageNumber, batchOffset + processed, {
                                phase: 'processing',
                                activePages: [...activePages],
                            });
                        },
                    }),
                );
            } finally {
                draining = true;
                // A settling run can start another (a re-planned range suffix);
                // drain until no run is in flight before removing any file.
                for (let drainedRuns = -1; drainedRuns !== rasterBatchRuns.size;) {
                    drainedRuns = rasterBatchRuns.size;
                    await Promise.allSettled([...rasterBatchRuns.values()]);
                }
                for (const pageNumber of [...prefetchedRasters.keys()]) {
                    const leftover = takePrefetchedRaster(pageNumber);
                    if (leftover !== undefined) {
                        removeRasterFile(pageNumber, leftover.path);
                    }
                }
                for (const tracker of [...activeHostBatchCleanups]) {
                    if (!tracker.cleaned && !hasRetainedPathInStagedDir(tracker.stagedDir)) {
                        tracker.cleaned = true;
                        activeHostBatchCleanups.delete(tracker);
                        const cleanupPromise = tracker
                            .cleanup()
                            .catch(() => undefined)
                            .finally(() => {
                                pendingRasterRemovals.delete(cleanupPromise);
                            });
                        pendingRasterRemovals.add(cleanupPromise);
                    }
                }
                await Promise.all(pendingRasterRemovals);
            }
            throwIfAborted(jobSignal);
            errors.push(...batch.errors.items);
            diagnostics.push(...batch.diagnostics.items);
            for (const pageNumber of batch.acceptedPages) {
                acceptedPages.add(pageNumber);
            }
            publish(requestBatch.at(-1)?.pageNumber ?? batchFirstPage, processedPageCount, { phase: 'processing' });
        }
    } catch (error) {
        recognizeFailure = error;
        hasRecognizeFailure = true;
    } finally {
        earlyPrintDictionaries.clear();
        fusionLexicons.clear();
        earlyPrintModels.clear();
        await pageSizeSource.close().catch(() => undefined);
        if (removeCropDerivedView !== null) {
            try {
                await removeCropDerivedView.dispose();
            } catch (error) {
                disposeError = error;
            }
            removeCropDerivedView = null;
        }
        if (dpiDecryptScope !== null) {
            try {
                await dpiDecryptScope.dispose();
            } catch (error) {
                if (disposeError === undefined || getUnprovenNativeTerminationDetail(error) !== undefined) {
                    disposeError = error;
                }
            }
        }
    }
    if (disposeError !== undefined) {
        if (getUnprovenNativeTerminationDetail(disposeError) !== undefined) {
            abortForUnproven(disposeError, 'native');
            throw disposeError;
        }
        if (!hasRecognizeFailure) {
            throw disposeError;
        }
    }
    if (hasRecognizeFailure) {
        throw recognizeFailure;
    }

    return { acceptedPages, hadTargetPages, warnings, errors, diagnostics };
}

export async function runOcrJob(job: IOcrJob): Promise<TOcrJobResult> {
    const { paths, signal, sourcePdfPath, documentRevision, options, log } = job;
    const sessionId = `ocr-${randomUUID()}`;
    // A native process whose end is unproven stops the job and keeps its files.
    const jobAbort = new AbortController();
    const jobSignal = AbortSignal.any([signal, jobAbort.signal]);
    // Admission normalized the selection: explicit pages ascend and appear once.
    const requestedSelection = job.pages;
    const requestedPageCount = getOcrPageSelectionCount(requestedSelection);
    const firstPage = iterateOcrPageRequestBatches(requestedSelection, 1).next().value?.[0]?.pageNumber ?? 0;
    const publish: TPublishOcrProgress = (currentPage, processedCount, extra) =>
        job.publish({
            currentPage,
            processedCount,
            totalPages: requestedPageCount,
            ...extra,
        });
    let releaseCheckpointDir: (() => void) | undefined;
    let releaseScanCleanupKeepalive: (() => void) | undefined;
    let unprovenTerminationFailure: unknown;
    let jobFailure: unknown;
    let resultPath: string | undefined;
    let omittedCount = 0;
    const recordUnprovenTermination = (error: unknown) => {
        unprovenTerminationFailure ??= error;
    };

    try {
        const sourceStat = await stat(sourcePdfPath);
        if (sourceStat.size <= 0) {
            throw new Error(`Source PDF is empty: ${sourcePdfPath}`);
        }
        log('debug', 'Processing OCR job', {
            jobId: job.jobId,
            sourcePath: sourcePdfPath,
            pdfBytes: sourceStat.size,
            pages: requestedPageCount,
        });
        const supersessionPolicy = options.supersessionPolicy ?? 'missing-only';
        if (supersessionPolicy === 'replace-all' && options.replaceAllAcknowledged !== true) {
            throw new Error('replace-all OCR requires explicit acknowledgement');
        }

        const activeRasterBackend: TOcrRasterBackend = 'rust-scan-with-rust-host-fallback';
        throwIfAborted(jobSignal);
        const scanCleanup = await raceWithAbortSignal(getScanCleanupEngineIdentity(), jobSignal);
        throwIfAborted(jobSignal);
        const checkpoint = await claimOcrCheckpointDir(
            join(paths.tempDir, 'ocr-checkpoints'),
            createOcrCheckpointFingerprint({
                ...job,
                pages: requestedSelection,
                raster:
                    job.rasterRecipeIdentity ??
                    resolveOcrRasterRecipeIdentity({
                        ...(paths.pdfPageOpsBinary === undefined ? {} : { pageOpsWasmPath: paths.pdfPageOpsBinary }),
                    }),
                scanCleanup,
            }),
        );
        releaseCheckpointDir = checkpoint.release;
        releaseScanCleanupKeepalive = holdScanCleanupEngineHostKeepalive();
        const checkpointDir = checkpoint.dir;
        publish(firstPage, 0, { phase: 'pdf-prep' });

        const { acceptedPages, hadTargetPages, warnings, errors, diagnostics } = await recognizeOcrJobPages({
            job,
            checkpointDir,
            activeRasterBackend,
            requestedSelection,
            supersessionPolicy,
            jobAbort,
            jobSignal,
            recordUnprovenTermination,
            publish,
        });

        const omitted = warnings.omitted + errors.omitted;
        omittedCount = omitted + diagnostics.omitted;
        const omittedReport = omittedCount > 0 ? { omittedCount } : {};
        const completionMessages = [
            ...warnings.items,
            ...errors.items,
            ...(omitted > 0 ? [`${omitted} OCR diagnostic message(s) omitted from the completion payload`] : []),
        ];
        log('debug', 'OCR recognition finished', {
            successfulPages: acceptedPages.size,
            requestedPages: requestedPageCount,
            errors: errors.items.length,
        });
        const lastPage = getLastOcrSelectionPage(requestedSelection);

        if (acceptedPages.size === 0) {
            // A page skipped because its text could not be inspected still
            // needs OCR; only pages classified as text-bearing do not.
            if (!hadTargetPages && !diagnostics.items.some((diagnostic) => diagnostic.severity === 'warning')) {
                return {
                    success: false,
                    errors: [],
                    outcome: 'no-pages-to-process',
                    ...(diagnostics.items.length === 0 ? {} : { diagnostics: diagnostics.items }),
                    ...omittedReport,
                };
            }
            // No page failed: every target page was read without words and keeps
            // its text. Not a failure, even beside a non-fatal warning; the
            // diagnostics say why nothing was written.
            if (
                errors.items.length === 0 &&
                errors.omitted === 0 &&
                diagnostics.items.some((diagnostic) => diagnostic.code === 'OCR_NO_TEXT_RECOGNIZED')
            ) {
                log('warn', 'OCR recognized no text; existing text layers were kept', { warnings: completionMessages });
                return { success: false, errors: [], diagnostics: diagnostics.items, ...omittedReport };
            }
            log('error', 'OCR failed to produce searchable output', { errors: completionMessages });
            return {
                success: false,
                errors: completionMessages.length > 0 ? completionMessages : ['No page was recognized'],
                ...(diagnostics.items.length === 0 ? {} : { diagnostics: diagnostics.items }),
                ...omittedReport,
            };
        }

        throwIfAborted(jobSignal);
        publish(firstPage, 0, { phase: 'merging' });
        try {
            if (!paths.pdfPageOpsBinary) {
                throw new Error('evb-pdf-page-ops is unavailable');
            }
            resultPath = await writeSearchablePdf({
                pdfPageOpsBinary: paths.pdfPageOpsBinary,
                sourcePdfPath,
                pages: iterateOcrPageCheckpoints(acceptedPages, checkpointDir, jobSignal),
                tempDir: paths.tempDir,
                sessionId,
                signal: jobSignal,
                onInputsRetained: (exitProof) => {
                    // Keep the checkpoint claim, which a rerun and the stale
                    // sweep both respect, until the page engine is proven gone.
                    const release = releaseCheckpointDir;
                    releaseCheckpointDir = undefined;
                    void exitProof.then((proven) => proven && release?.());
                },
            });
        } catch (mergeError) {
            if (getUnprovenNativeTerminationDetail(mergeError) !== undefined) {
                recordUnprovenTermination(mergeError);
                throw mergeError;
            }
            if (isAbortError(mergeError) || jobSignal.aborted) {
                throw mergeError;
            }
            return {
                success: false,
                errors: [...completionMessages, `Failed to merge OCR'd pages with original PDF: ${getErrorMessage(mergeError)}`],
                ...omittedReport,
            };
        }
        const resultSha256 = await hashFileSha256(resultPath, jobSignal);
        publish(lastPage, requestedPageCount, { phase: 'indexing', phaseProgress: 100 });
        return {
            success: true,
            pdfPath: resultPath,
            sourceDocumentRevisionToken: documentRevision.token,
            resultSha256,
            requiresCleanupAck: true,
            errors: completionMessages,
            diagnostics: diagnostics.items,
            ...omittedReport,
        };
    } catch (caughtError) {
        resultPath = undefined;
        const error = unprovenTerminationFailure ?? (jobAbort.signal.aborted ? jobAbort.signal.reason : caughtError);
        jobFailure = error;
        if (getUnprovenNativeTerminationDetail(error) !== undefined || signal.aborted || isOcrFatalJobError(error)) {
            throw error;
        }
        const errMsg = getErrorMessage(error);
        log('error', 'Critical OCR job failure', { jobId: job.jobId, error: errMsg });
        return { success: false, errors: [`Critical error: ${errMsg}`], ...(omittedCount > 0 ? { omittedCount } : {}) };
    } finally {
        releaseScanCleanupKeepalive?.();
        releaseCheckpointDir?.();
        if (getUnprovenNativeTerminationDetail(jobFailure) === undefined) {
            await removeSessionFiles(paths.tempDir, sessionId, resultPath);
        }
    }
}
