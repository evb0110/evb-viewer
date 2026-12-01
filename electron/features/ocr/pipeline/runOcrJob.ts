/**
 * One desktop OCR job: select the pages that need recognition, install only
 * their languages' models, run the shared page job (`recognizeOcrPages`) with
 * batched Poppler rasters and the engine pool, checkpoint every recognized
 * page, write the searchable PDF in one pdf-page-ops pass, and stage the
 * result. The job runs in the main process inside a job-registry record;
 * recognition runs in worker threads.
 */

import {randomUUID} from 'node:crypto';
import {readdir, readFile, rm, stat} from 'node:fs/promises';
import {join} from 'node:path';
import {createAbortError} from '@contracts/isAbortError';
import type {IDocumentRevisionInfo} from '@contracts/documentRevision';
import type {IOcrDiagnostic, IOcrSearchablePdfOptions, TOcrProgressPhase} from '@contracts/electronApiOcr';
import type {TOcrLanguageCode, TOcrModelCode} from '@contracts/ocrLanguages';
import {getOcrScanCleanupMode} from '@contracts/scan-cleanup/ocrPreprocessing';
import {uniq} from 'es-toolkit/array';
import {getMultilingualPassPlanKey, planMultilingualScriptPasses} from '@ocr-core/multilingualFusion';
import {getOcrPageSelectionCount, iterateOcrPageRequestBatches} from '@ocr-core/ocrPageSelection';
import {planOcrRasterBatches} from '@ocr-core/ocrRasterBatches';
import {resolveOcrExtractionDpi, resolveOcrPageDpi} from '@ocr-core/ocrRenderDpi';
import {OcrJobMessages, planMultilingualChunkIds, recognizeOcrPages} from '@ocr-core/recognizeOcrPages';
import {resolveTesseractRequestModels, type IOcrEngineResult} from '@ocr-core/tesseractEngine';
import {getOcrEngineLaneExitPromise} from '@electron/features/ocr/main/ocrEnginePool';
import {
    isOcrEngineImageFile,
    type IOcrEngineImageFile,
    type TDesktopOcrEngineRequest,
} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import type {IOcrPipelinePaths, TOcrJobResult, TOcrPdfPageSelection, TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {detectSourceDpiDetails} from '@electron/pdf/sourceDpiDetection';
import {prepareOcrPageRasterFile} from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import {writeSearchablePdf} from '@electron/features/ocr/pipeline/writeSearchablePdf';
import {
    buildPopplerEnv,
    createOcrRasterRenderLimits,
    estimateOcrRasterBytes,
    OCR_UNMEASURED_RASTER_BYTES,
    preparePdfForPoppler,
    renderOcrPageBatchToPpm,
    renderOcrPageToPpm,
    resolveOcrRasterRenderKey,
    type IPreparedPopplerPdf,
} from '@electron/features/ocr/pipeline/popplerStage';
import {readAvailableScratchBytes, resolveRasterBudgetBytes} from '@evb/scan-cleanup/core/resolveRasterHandoff';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {getOcrConcurrency} from '@electron/utils/concurrency';
import {selectOcrPagesForSupersession} from '@electron/features/ocr/pipeline/selectOcrPagesForSupersession';
import {hashFileSha256} from '@electron/utils/hashFileSha256';
import {createOcrPageSizeSource} from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import {
    claimOcrCheckpointDir,
    createOcrCheckpointFingerprint,
    iterateOcrPageCheckpoints,
    listOcrPageCheckpointPages,
    persistOcrPageCheckpoint,
    restoreOcrPageCheckpoint,
} from '@electron/features/ocr/pipeline/ocrPageCheckpoints';
import {getLastOcrSelectionPage} from '@contracts/ocrRequestValidation';
import {
    createOcrModelBytesReader,
    getOcrRuntimePolicy,
    resolveOcrLaneResources,
    resolveOcrPageConcurrency,
    sumOcrModelBytes,
} from '@electron/features/ocr/main/ocrRuntimePolicy';
import {mainJobBroker} from '@electron/resources/jobBroker';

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
function orderOcrBatchPagesByEngineRecipe<TPage extends {pageNumber: number; languages: readonly string[]}>(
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
function getOcrPageConcurrency(pageCount: number, paths: IOcrPipelinePaths, options: IOcrSearchablePdfOptions) {
    return resolveOcrPageConcurrency({
        globalPageSlots: getOcrRuntimePolicy().globalPageSlots,
        cpuTokens: mainJobBroker.getSnapshot().capacity.cpuTokens,
        maxPageConcurrency: getOcrConcurrency(pageCount),
        hasScanCleanupBinary: Boolean(paths.scanCleanupBinary),
        preprocessingMode: options.preprocessingMode,
    });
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
                resources: resolveOcrLaneResources(modelBytes, request.image, mainJobBroker.getSnapshot().capacity),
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
            .map((name) => rm(join(tempDir, name), {recursive: true, force: true}).catch(() => undefined)),
    );
}

type TPublishOcrProgress = (
    currentPage: number,
    processedCount: number,
    extra: Omit<IOcrJobProgress, 'currentPage' | 'processedCount' | 'totalPages'>,
) => void;

/**
 * Runs supersession selection, DPI/geometry probing, lazy Poppler repair,
 * raster preparation, and checkpointed page recognition across all batches.
 */
async function recognizeOcrJobPages(stage: {
    job: IOcrJob;
    sessionId: string;
    checkpointDir: string;
    requestedSelection: TOcrPdfPageSelection;
    supersessionPolicy: NonNullable<IOcrSearchablePdfOptions['supersessionPolicy']>;
    jobAbort: AbortController;
    jobSignal: AbortSignal;
    recordUnprovenTermination: (error: unknown) => void;
    publish: TPublishOcrProgress;
}) {
    const {job, sessionId, checkpointDir, requestedSelection, supersessionPolicy, jobAbort, jobSignal, recordUnprovenTermination, publish} =
        stage;
    const {paths, sourcePdfPath, options, log} = job;
    const warnings = new OcrJobMessages<string>();
    const errors = new OcrJobMessages<string>();
    const diagnostics = new OcrJobMessages<IOcrDiagnostic>();
    const runEngine = createJobOcrEngine(job);
    const pageSizeSource = createOcrPageSizeSource({
        ...(paths.pdfPageOpsBinary ? {pdfPageOpsBinary: paths.pdfPageOpsBinary} : {}),
        tempDir: paths.tempDir,
        signal: jobSignal,
        log,
    });
    let popplerSourcePdfPath = sourcePdfPath;
    let popplerFallback: Promise<IPreparedPopplerPdf> | undefined;
    // Most PDFs render directly; a qpdf rewrite repairs the rest, once per job.
    const preparePopplerFallback = () =>
        (popplerFallback ??= (async () => {
            const prepared = await preparePdfForPoppler(paths, log, sourcePdfPath, sessionId, (path) => path, jobSignal);
            warnings.push(...prepared.warnings);
            popplerSourcePdfPath = prepared.pdfPath;
            return prepared;
        })());
    const popplerEnv = buildPopplerEnv(paths);
    const cleanupMode = options.preprocessingMode === undefined ? undefined : getOcrScanCleanupMode(options.preprocessingMode);
    const earlyPrintModels = new Map<TOcrModelCode, Promise<void>>();
    const earlyPrintDictionaries = new Map<string, Promise<ReadonlySet<string>>>();
    const preparedLanguages = new Set<string>();
    let processedPageCount = 0;
    /** The pages this run restored or recognized and checkpointed: exactly the pages it writes. */
    const acceptedPages = new Set<number>();
    let hadTargetPages = false;
    let pageSizeWarningReported = false;

    try {
        for (const requestBatch of iterateOcrPageRequestBatches(requestedSelection)) {
            throwIfAborted(jobSignal);
            const selection = await selectOcrPagesForSupersession({
                sourcePdfPath,
                pages: requestBatch,
                supersessionPolicy,
                ...(paths.pdftotextBinary ? {pdftotextBinary: paths.pdftotextBinary} : {}),
                ...(paths.pdfPageOpsBinary ? {pdfPageOpsBinary: paths.pdfPageOpsBinary} : {}),
                tempDir: paths.tempDir,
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
                publish(requestBatch.at(-1)?.pageNumber ?? 0, processedPageCount, {phase: 'processing'});
                continue;
            }
            hadTargetPages = true;
            const pageNumbers = targetPages.map((page) => page.pageNumber);
            // Pages an earlier run recognized restore from their checkpoints,
            // read before models are installed: they need neither a model nor
            // a raster, so a resume that only restores works offline.
            const targetPageNumbers = new Set(pageNumbers);
            const restorablePages = new Set<number>();
            for (const pageNumber of await listOcrPageCheckpointPages(checkpointDir)) {
                if (targetPageNumbers.has(pageNumber) && (await restoreOcrPageCheckpoint(checkpointDir, pageNumber)) !== null) {
                    restorablePages.add(pageNumber);
                }
            }
            const pagesToRecognize = targetPages.filter((page) => !restorablePages.has(page.pageNumber));
            const missingLanguages = uniq(pagesToRecognize.flatMap((page) => page.languages)).filter(
                (language) => !preparedLanguages.has(language),
            );
            if (missingLanguages.length > 0) {
                publish(batchFirstPage, batchOffset, {phase: 'model-prep'});
                await job.prepareLanguageModels(missingLanguages, jobSignal);
                for (const language of missingLanguages) {
                    preparedLanguages.add(language);
                }
            }

            publish(batchFirstPage, batchOffset, {phase: 'dpi-inspection'});
            const sourceDpi =
                options.renderDpi === undefined
                    ? await detectSourceDpiDetails(
                          popplerSourcePdfPath,
                          paths.pdfimagesBinary,
                          log,
                          popplerEnv,
                          jobSignal,
                          pageNumbers,
                      ).catch((error: unknown) => {
                          if (jobSignal.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
                              throw error;
                          }
                          log('warn', 'Source DPI inspection failed; using default OCR resolution', {error: getErrorMessage(error)});
                          return null;
                      })
                    : null;
            const sourceDpiByPage = new Map<number, number>();
            for (const pageNumber of pageNumbers) {
                const raster = await sourceDpi?.getPageRaster(pageNumber);
                if (raster !== undefined) {
                    sourceDpiByPage.set(pageNumber, raster.dpi);
                }
            }
            publish(batchFirstPage, batchOffset, {phase: 'page-size-probing'});
            let pageSizeProbe = await pageSizeSource.read(popplerSourcePdfPath, pageNumbers);
            if (
                pageSizeProbe.status === 'degraded' &&
                pageSizeProbe.reason === 'native-tool-failed' &&
                (await preparePopplerFallback()).pdfPath !== sourcePdfPath
            ) {
                pageSizeProbe = await pageSizeSource.read(popplerSourcePdfPath, pageNumbers);
            }
            if (pageSizeProbe.status === 'degraded' && !pageSizeWarningReported) {
                warnings.push(pageSizeProbe.message);
                pageSizeWarningReported = true;
            }
            const {pageSizes} = pageSizeProbe;
            const {lanes, cleanupThreads} = getOcrPageConcurrency(targetPages.length, paths, options);
            const extractionDpi = resolveOcrExtractionDpi(sourceDpi?.documentDpi ?? options.renderDpi);
            const retainedUnprovenRasterPaths = new Set<string>();
            const pendingRasterRemovals = new Set<Promise<void>>();

            /**
             * Scratch held by page rasters, batched or rendered alone, from
             * the moment their render starts until their file is deleted; a
             * batch that would take it past the budget renders its pages one
             * at a time.
             */
            let heldRasterBytes = 0;
            const heldRasterBytesByPage = new Map<number, number>();
            const holdRasterBytes = (pageNumber: number, bytes: number) => {
                heldRasterBytes += bytes;
                heldRasterBytesByPage.set(pageNumber, (heldRasterBytesByPage.get(pageNumber) ?? 0) + bytes);
            };
            const releaseRasterBytes = (pageNumber: number) => {
                heldRasterBytes -= heldRasterBytesByPage.get(pageNumber) ?? 0;
                heldRasterBytesByPage.delete(pageNumber);
            };

            const removeRasterFile = (pageNumber: number, path: string): Promise<void> | undefined => {
                if (retainedUnprovenRasterPaths.has(path)) {
                    return undefined;
                }
                const removal = rm(path, {force: true})
                    .catch(() => undefined)
                    .finally(() => {
                        releaseRasterBytes(pageNumber);
                        pendingRasterRemovals.delete(removal);
                    });
                pendingRasterRemovals.add(removal);
                return removal;
            };

            const estimatePageRasterBytes = (pageNumber: number) => {
                const dpi = resolveOcrPageDpi(extractionDpi, sourceDpiByPage.get(pageNumber));
                const pageSize = pageSizes.get(pageNumber);
                const limits = pageSize === undefined ? undefined : createOcrRasterRenderLimits(pageSize, dpi);
                // A page of unknown size holds the largest raster it may become.
                return limits === undefined ? OCR_UNMEASURED_RASTER_BYTES : estimateOcrRasterBytes(limits);
            };
            const scratchBudgetBytes = resolveRasterBudgetBytes(await readAvailableScratchBytes(paths.tempDir));
            const scheduledPages = orderOcrBatchPagesByEngineRecipe(targetPages);
            const scheduledPagesToRecognize = scheduledPages.filter((page) => !restorablePages.has(page.pageNumber));
            const multilingualChunkIds = planMultilingualChunkIds(scheduledPagesToRecognize, {
                maxChunkRasterBytes: scratchBudgetBytes,
                estimatePageRasterBytes,
            });

            // Batches form from the pages left to render. A batch holds one
            // language set (and, for multi-script pages, one scratch-bounded
            // chunk), which the schedule reads in document order, so its pages
            // are taken one after another rather than waiting on disk while
            // other languages or chunks run.
            const renderPlans = pagesToRecognize.map((page) => {
                const dpi = resolveOcrPageDpi(extractionDpi, sourceDpiByPage.get(page.pageNumber));
                const pageSize = pageSizes.get(page.pageNumber);
                const limits = pageSize === undefined ? undefined : createOcrRasterRenderLimits(pageSize, dpi);
                const renderKey = resolveOcrRasterRenderKey(limits, dpi);
                const chunkId = multilingualChunkIds.get(page.pageNumber);
                const chunkSuffix = chunkId === undefined ? '' : ` chunk:${chunkId}`;
                return {
                    pageNumber: page.pageNumber,
                    dpi,
                    limits,
                    renderKey: renderKey === null ? null : `${renderKey} ${getOcrEngineLanguageKey(page.languages)}${chunkSuffix}`,
                    rasterBytes: limits === undefined || renderKey === null ? 0 : estimateOcrRasterBytes(limits),
                };
            });
            const rasterBatchByPage = new Map<number, (typeof renderPlans)[number][]>();
            for (const rasterBatch of planOcrRasterBatches(renderPlans, scratchBudgetBytes)) {
                if (rasterBatch.length > 1) {
                    for (const plan of rasterBatch) {
                        rasterBatchByPage.set(plan.pageNumber, rasterBatch);
                    }
                }
            }
            /** Each batch renders once, when a lane first asks for one of its pages; false when it fell back. */
            const rasterBatchRuns = new Map<readonly unknown[], Promise<boolean>>();
            /** Rendered batch pages no lane has taken yet. */
            const prefetchedRasters = new Map<number, string>();
            const takePrefetchedRaster = (pageNumber: number) => {
                const path = prefetchedRasters.get(pageNumber);
                prefetchedRasters.delete(pageNumber);
                return path;
            };
            const renderRasterBatch = (rasterBatch: (typeof renderPlans)[number][], pageSignal: AbortSignal) => {
                let run = rasterBatchRuns.get(rasterBatch);
                const batchBytes = rasterBatch.reduce((sum, plan) => sum + plan.rasterBytes, 0);
                if (!run && heldRasterBytes + batchBytes > scratchBudgetBytes) {
                    log('debug', 'OCR page batch would exceed scratch space; rendering its pages one at a time', {
                        firstPage: rasterBatch[0]!.pageNumber,
                        lastPage: rasterBatch.at(-1)!.pageNumber,
                    });
                    run = Promise.resolve(false);
                    rasterBatchRuns.set(rasterBatch, run);
                }
                if (!run) {
                    for (const plan of rasterBatch) {
                        holdRasterBytes(plan.pageNumber, plan.rasterBytes);
                    }
                    const targets = rasterBatch.map((plan) => ({
                        pageNumber: plan.pageNumber,
                        limits: plan.limits!,
                        outputPath: join(paths.tempDir, `${sessionId}-page-${plan.pageNumber}-${randomUUID()}.ppm`),
                    }));
                    run = renderOcrPageBatchToPpm({
                        paths,
                        log,
                        sourcePdfPath: popplerSourcePdfPath,
                        dpi: rasterBatch[0]!.dpi,
                        popplerEnv,
                        targets,
                        brokerOwnerId: `ocr:${job.jobId}`,
                        signal: pageSignal,
                    }).then(
                        () => {
                            for (const target of targets) {
                                prefetchedRasters.set(target.pageNumber, target.outputPath);
                            }
                            return true;
                        },
                        (error: unknown) => {
                            for (const plan of rasterBatch) {
                                releaseRasterBytes(plan.pageNumber);
                            }
                            if (pageSignal.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
                                throw error;
                            }
                            // Each page renders on its own, with the qpdf repair a single page may use.
                            log('warn', 'Batched OCR page render failed; rendering its pages one at a time', {
                                firstPage: targets[0]!.pageNumber,
                                lastPage: targets.at(-1)!.pageNumber,
                                error: getErrorMessage(error),
                            });
                            return false;
                        },
                    );
                    rasterBatchRuns.set(rasterBatch, run);
                }
                return run;
            };

            /**
             * Renders the page with Poppler, in its batch when it has one,
             * and, when the run sets a preprocessing mode, cleans it as the
             * browser does: 'off' still normalizes polarity. The shared page
             * job renders each page once and releases its raster file when
             * the page settles, so early-print rereads reuse it.
             */
            const renderPage = async (pageNumber: number, dpi: number, pageSignal: AbortSignal) => {
                let renderedPath: string | undefined;
                try {
                    const rasterBatch = rasterBatchByPage.get(pageNumber);
                    if (rasterBatch && rasterBatch[0]!.dpi === dpi && (await renderRasterBatch(rasterBatch, pageSignal))) {
                        renderedPath = takePrefetchedRaster(pageNumber);
                    }
                    if (renderedPath === undefined) {
                        renderedPath = join(paths.tempDir, `${sessionId}-page-${pageNumber}-${randomUUID()}.ppm`);
                        const pageSize = pageSizes.get(pageNumber);
                        const limits = pageSize === undefined ? undefined : createOcrRasterRenderLimits(pageSize, dpi);
                        // A page of unknown size holds the largest raster it may become.
                        holdRasterBytes(pageNumber, limits === undefined ? OCR_UNMEASURED_RASTER_BYTES : estimateOcrRasterBytes(limits));
                        await renderOcrPageToPpm(
                            [paths, log, pageNumber, popplerSourcePdfPath, renderedPath, dpi, popplerEnv, pageSignal, undefined, limits],
                            preparePopplerFallback,
                        );
                    }
                    return await prepareOcrPageRasterFile({
                        renderedPath,
                        pageNumber,
                        dpi,
                        cleanupMode,
                        scanCleanupBinary: paths.scanCleanupBinary,
                        cleanupThreads,
                        brokerOwnerId: `ocr:${job.jobId}`,
                        log,
                        signal: pageSignal,
                    });
                } catch (error) {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        if (renderedPath !== undefined) {
                            retainedUnprovenRasterPaths.add(renderedPath);
                        }
                        recordUnprovenTermination(error);
                        // Abort siblings with an unmarked AbortError so they never
                        // mistake this page's termination proof for their own.
                        jobAbort.abort(createAbortError('OCR job stopped after unproven native termination'));
                    } else if (renderedPath !== undefined) {
                        await rm(renderedPath, {force: true}).catch(() => undefined);
                        releaseRasterBytes(pageNumber);
                    }
                    throw error;
                }
            };

            const runPageEngine = async (request: TDesktopOcrEngineRequest, engineSignal: AbortSignal) => {
                try {
                    return await runEngine(request, engineSignal);
                } catch (error) {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        if (isOcrEngineImageFile(request.image)) {
                            const rasterPath = request.image.path;
                            retainedUnprovenRasterPaths.add(rasterPath);
                            const lateLaneExit = getOcrEngineLaneExitPromise(error);
                            if (lateLaneExit) {
                                void lateLaneExit.then(() => rm(rasterPath, {force: true}).catch(() => undefined));
                            }
                        }
                        recordUnprovenTermination(error);
                        jobAbort.abort(createAbortError('OCR job stopped after unproven engine termination'));
                    }
                    throw error;
                }
            };

            publish(batchFirstPage, batchOffset, {phase: 'processing'});
            let batch: Awaited<ReturnType<typeof recognizeOcrPages<IOcrEngineImageFile>>>;
            try {
                batch = await recognizeOcrPages({
                    pages: scheduledPages,
                    extractionDpi,
                    sourceDpiByPage,
                    options,
                    lanes,
                    signal: jobSignal,
                    renderPage,
                    releaseRaster: (pageNumber, raster) => removeRasterFile(pageNumber, raster.image.path),
                    maxChunkRasterBytes: () => Math.max(0, scratchBudgetBytes - heldRasterBytes),
                    estimatePageRasterBytes,
                    runEngine: runPageEngine,
                    prepareEarlyPrintModels: (codes, signal) => job.prepareEarlyPrintModels(codes, signal ?? jobSignal),
                    earlyPrintModels,
                    earlyPrintDictionaries,
                    readModel: (code: TOcrModelCode) => readFile(join(paths.tessdataPath, `${code}.traineddata`)),
                    restorePage: async (pageNumber) =>
                        restorablePages.has(pageNumber) ? await restoreOcrPageCheckpoint(checkpointDir, pageNumber) : null,
                    acceptPage: (page) => persistOcrPageCheckpoint(checkpointDir, page),
                    onPageDone: (pageNumber, activePages, processed) => {
                        publish(pageNumber, batchOffset + processed, {
                            phase: 'processing',
                            activePages: [...activePages],
                        });
                    },
                });
            } finally {
                // A batch whose pages a failed or canceled run never took.
                await Promise.allSettled(rasterBatchRuns.values());
                for (const pageNumber of [...prefetchedRasters.keys()]) {
                    removeRasterFile(pageNumber, takePrefetchedRaster(pageNumber)!);
                }
                await Promise.all(pendingRasterRemovals);
            }
            errors.push(...batch.errors.items);
            diagnostics.push(...batch.diagnostics.items);
            for (const pageNumber of batch.acceptedPages) {
                acceptedPages.add(pageNumber);
            }
            publish(requestBatch.at(-1)?.pageNumber ?? batchFirstPage, processedPageCount, {phase: 'processing'});
        }
    } finally {
        earlyPrintDictionaries.clear();
        earlyPrintModels.clear();
        await pageSizeSource.close();
    }

    return {acceptedPages, hadTargetPages, warnings, errors, diagnostics};
}

export async function runOcrJob(job: IOcrJob): Promise<TOcrJobResult> {
    const {paths, signal, sourcePdfPath, documentRevision, options, log} = job;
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
    let unprovenTerminationFailure: unknown;
    let jobFailure: unknown;
    let resultPath: string | undefined;
    // What the bounded collectors dropped, so the run's report can still count it,
    // even when the job fails after recognition.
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

        const checkpoint = await claimOcrCheckpointDir(
            join(paths.tempDir, 'ocr-checkpoints'),
            createOcrCheckpointFingerprint({...job, pages: requestedSelection}),
        );
        releaseCheckpointDir = checkpoint.release;
        const checkpointDir = checkpoint.dir;
        publish(firstPage, 0, {phase: 'pdf-prep'});

        const {acceptedPages, hadTargetPages, warnings, errors, diagnostics} = await recognizeOcrJobPages({
            job,
            sessionId,
            checkpointDir,
            requestedSelection,
            supersessionPolicy,
            jobAbort,
            jobSignal,
            recordUnprovenTermination,
            publish,
        });

        const omitted = warnings.omitted + errors.omitted;
        omittedCount = omitted + diagnostics.omitted;
        const omittedReport = omittedCount > 0 ? {omittedCount} : {};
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
                    ...(diagnostics.items.length === 0 ? {} : {diagnostics: diagnostics.items}),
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
                log('warn', 'OCR recognized no text; existing text layers were kept', {warnings: completionMessages});
                return {success: false, errors: [], diagnostics: diagnostics.items, ...omittedReport};
            }
            log('error', 'OCR failed to produce searchable output', {errors: completionMessages});
            return {
                success: false,
                errors: completionMessages.length > 0 ? completionMessages : ['No page was recognized'],
                ...(diagnostics.items.length === 0 ? {} : {diagnostics: diagnostics.items}),
                ...omittedReport,
            };
        }

        throwIfAborted(jobSignal);
        publish(firstPage, 0, {phase: 'merging'});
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
        publish(lastPage, requestedPageCount, {phase: 'indexing', phaseProgress: 100});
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
        if (getUnprovenNativeTerminationDetail(error) !== undefined || signal.aborted) {
            throw error;
        }
        const errMsg = getErrorMessage(error);
        log('error', 'Critical OCR job failure', {jobId: job.jobId, error: errMsg});
        return {success: false, errors: [`Critical error: ${errMsg}`], ...(omittedCount > 0 ? {omittedCount} : {})};
    } finally {
        releaseCheckpointDir?.();
        if (getUnprovenNativeTerminationDetail(jobFailure) === undefined) {
            await removeSessionFiles(paths.tempDir, sessionId, resultPath);
        }
    }
}
