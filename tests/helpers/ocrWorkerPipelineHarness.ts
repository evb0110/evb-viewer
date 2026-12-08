import {randomUUID} from 'node:crypto';
import {EventEmitter} from 'node:events';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {vi} from 'vitest';
import type {TOcrJobResult} from '@electron/features/ocr/pipeline/types';
import type {TDesktopOcrEngineRequest} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import type {IOcrRasterRecipeIdentity} from '@electron/features/ocr/pipeline/ocrPageCheckpoints';
import {setPdfTextLaneFactoryForTests, type TPdfTextLaneFactory} from '@electron/features/search/pdfPageTexts';
import {probePdfjsOcrPageBatchInWorker} from '@electron/features/search/pdfjsPageTexts';
import {createPdfTextBatchWriter, type TPdfTextOcrProbeBatchRecord} from '@electron/features/search/pdfTextWorkerProtocol';
import {setDesktopWasmOpenLaneForTests} from '@electron/native-tools/desktopWasmWorkerPool';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runDesktopQpdfWasm, shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
import type {IOpenPdfRasterJobOptions, IPdfRasterJob} from '@electron/pdf/pdfRasterHost';
import type {IDesktopEngineLane} from '@electron/utils/desktopEngineHostClient';
import {getErrorMessage} from '@electron/utils/error';
import {createWorkerTaskErrorFrame} from '@electron/utils/workerTask';
import {encodePnm, readPnmSize} from '@ocr-core/ppmRaster';
import {resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';
import {createPageOpsQpdfTestLane} from '@tests/helpers/pageOpsQpdfTestLane';
import {tesseractHocrLine} from '@tests/helpers/tesseractHocr';
import {requirePageNumber} from '@contracts/pageNumbers';

export interface IOcrWorkerPipelineHarness {
    /** The pages this harness's engine recognized, in order. */
    calls: number[];
    close: () => Promise<void>;
    root: string;
    sourcePdfPath: string;
    start: (jobId?: string) => Promise<{result: TOcrJobResult}>;
    /** The word the engine reads before "page N"; change it to tell a fresh recognition from a restored one. */
    word: string;
    /** Optional raster recipe identity override to test checkpoint invalidation on raster policy/asset changes. */
    rasterRecipeIdentity?: IOcrRasterRecipeIdentity;
}

// Page N is 600 + 10 N points wide, so its 72 DPI raster tells the engine which page it reads.
const PAGE_WIDTH = (pageNumber: number) => 600 + 10 * pageNumber;
const PAGE_HEIGHT = 800;

let activePipelineHarnessCount = 0;
let installedPipelineTestLanes = false;

function createNodePdfTextOcrProbeLaneFactory(): TPdfTextLaneFactory {
    return (start, options): IDesktopEngineLane => {
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;
        const wd = (start.workerData ?? {}) as {
            op?: string;
            pdfPath?: string;
            pdfjsAssetRoot?: string;
            outputPath?: string;
            maxResultBytes?: number;
            firstPage?: number;
            lastPage?: number;
            maxOutputBytes?: number;
        };
        const lane: IDesktopEngineLane = Object.assign(emitter, {
            id: 1,
            family: 'search' as const,
            kind: 'pdf-text' as const,
            ready: Promise.resolve({}),
            failure: undefined,
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage() {},
            cancel() {},
            terminate() {
                if (!exited) {
                    exited = true;
                    exitDeferred.resolve(0);
                    emitter.emit('exit', 0);
                }
                return exitDeferred.promise;
            },
        });
        queueMicrotask(() => {
            void (async () => {
                if (exited || options?.signal?.aborted) {
                    return;
                }
                try {
                    if (wd.op !== 'probe-ocr-batch' || typeof wd.outputPath !== 'string' || typeof wd.pdfjsAssetRoot !== 'string') {
                        throw new Error(`Unsupported pdf-text harness op: ${String(wd.op)}`);
                    }
                    const data = await probePdfjsOcrPageBatchInWorker({
                        pdfPath: wd.pdfPath!,
                        pdfjsAssetRoot: wd.pdfjsAssetRoot,
                        firstPage: wd.firstPage!,
                        lastPage: wd.lastPage!,
                        maxOutputBytes: wd.maxOutputBytes!,
                        ...(options?.signal === undefined ? {} : {signal: options.signal}),
                    });
                    if (exited || options?.signal?.aborted) {
                        return;
                    }
                    const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes ?? 128 * 1024 * 1024);
                    try {
                        for (const [pageNumber, result] of data.entries) {
                            const record: TPdfTextOcrProbeBatchRecord = {
                                kind: 'entry',
                                pageNumber,
                                result,
                            };
                            writer.writeRecord(record);
                        }
                        for (const message of data.warnings) {
                            const record: TPdfTextOcrProbeBatchRecord = {
                                kind: 'warning',
                                message,
                            };
                            writer.writeRecord(record);
                        }
                        const witness = writer.closeAndWitness();
                        emitter.emit('message', {
                            type: 'result',
                            ok: true,
                            data: {
                                resultPath: witness.resultPath,
                                resultBytes: witness.resultBytes,
                                resultIdentity: witness.resultIdentity,
                                entryCount: data.entries.length,
                                warningCount: data.warnings.length,
                            },
                        });
                    } catch (writeError) {
                        writer.abortAndCleanup();
                        throw writeError;
                    }
                } catch (error) {
                    if (exited) {
                        return;
                    }
                    emitter.emit('message', {
                        type: 'result',
                        ok: false,
                        error: getErrorMessage(error),
                        errorFrame: createWorkerTaskErrorFrame(error, {source: 'search:pdf-text-worker'}),
                    });
                }
            })();
        });
        return lane;
    };
}

function ensureOcrWorkerPipelineTestLanes() {
    if (installedPipelineTestLanes) {
        return;
    }
    setDesktopWasmOpenLaneForTests(createPageOpsQpdfTestLane());
    setPdfTextLaneFactoryForTests(createNodePdfTextOcrProbeLaneFactory());
    installedPipelineTestLanes = true;
}

async function teardownOcrWorkerPipelineTestLanes() {
    if (!installedPipelineTestLanes) {
        return;
    }
    installedPipelineTestLanes = false;
    await Promise.allSettled([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    setDesktopWasmOpenLaneForTests(null);
    setPdfTextLaneFactoryForTests(null);
}

function createInProcessRasterHostOpener(pageCount: number, fallbackRoot: string) {
    return async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
        options.signal?.throwIfAborted();
        const jobDir = join(options.scratchRoot ?? fallbackRoot, `harness-raster-${randomUUID()}`);
        const stagedDir = join(jobDir, 'staged');
        await mkdir(stagedDir, {recursive: true});
        let seq = 0;
        let pagesRendered = 0;

        return {
            jobId: `harness-job-${randomUUID()}`,
            revisionId: 'harness-rev-1',
            numPages: pageCount,
            rendererPid: process.pid,
            rendererStartTime: '0',
            engineIdentity: 'harness-pdf-raster-host',
            stagedDir,
            sourceWitness: options.expectedSourceWitness ?? {dev: '0', ino: '0', size: '1', mtimeNs: '0'},
            probePage: async (request) => {
                options.signal?.throwIfAborted();
                request.signal?.throwIfAborted();
                seq += 1;
                return {
                    seq,
                    page: request.page,
                    view: [0, 0, PAGE_WIDTH(request.page), PAGE_HEIGHT],
                    userUnit: 1,
                    rotate: 0,
                };
            },
            renderPage: async (request) => {
                options.signal?.throwIfAborted();
                request.signal?.throwIfAborted();
                seq += 1;
                pagesRendered += 1;
                const dims = resolvePdfRasterDimensions(
                    {
                        widthPoints: request.box.widthPoints,
                        heightPoints: request.box.heightPoints,
                        rotation: request.rotation,
                        userUnit: request.userUnit,
                    },
                    request.dpi,
                );
                const channels = request.channels ?? 3;
                const pixels = new Uint8Array(dims.widthPx * dims.heightPx * channels).fill(255);
                const pnm = encodePnm(dims.widthPx, dims.heightPx, channels, pixels);
                const outputPath = join(stagedDir, `page-${request.page}-seq${seq}.${channels === 1 ? 'pgm' : 'ppm'}`);
                await writeFile(outputPath, pnm);
                return {
                    seq,
                    page: request.page,
                    outputPath,
                    width: dims.widthPx,
                    height: dims.heightPx,
                    channels,
                    format: channels === 1 ? 'P5' : 'P6',
                    bytes: pnm.byteLength,
                    headerBytes: pnm.byteLength - pixels.byteLength,
                    renderDurationMs: 1,
                    downloadDurationMs: 1,
                    verifyDurationMs: 1,
                    totalDurationMs: 3,
                    rendererWorkingSetKb: 1024,
                };
            },
            getMetrics: () => ({
                jobId: 'harness-job',
                rendererPid: process.pid,
                rendererStartTime: '0',
                engineIdentity: 'harness-pdf-raster-host',
                rangeRequests: 1,
                aggregateReadBytes: 1024,
                uniqueReadBytes: 1024,
                pagesRendered,
                peakScratchReservedBytes: 4096,
                peakRendererWorkingSetKb: 1024,
                openDurationMs: 1,
                closeDurationMs: 1,
                terminationProven: true,
            }),
            close: async (closeOptions) => {
                if (!closeOptions?.keepStagedOutputs) {
                    await rm(jobDir, {recursive: true, force: true}).catch(() => undefined);
                }
                return {
                    terminationProven: true,
                    closeDurationMs: 1,
                    scratchRemoved: !closeOptions?.keepStagedOutputs,
                    stagedDir,
                };
            },
            cleanupStagedOutputs: async () => {
                await rm(jobDir, {recursive: true, force: true}).catch(() => undefined);
            },
        };
    };
}

/**
 * Runs the real desktop OCR job in plain Node with an injected in-process
 * `pdfRasterHost` mock (zero `pdftoppm` fallback) and a scripted engine in
 * place of the worker pool.
 */
export async function createOcrWorkerPipelineHarness(
    options: {
        concurrency?: number;
        pageCount?: number;
        stallPage?: number;
        tempRoot?: string;
        /** Sees each engine request while the job's engine runs it. */
        onEngineRequest?: (request: TDesktopOcrEngineRequest) => void;
    } = {},
): Promise<IOcrWorkerPipelineHarness> {
    const root = options.tempRoot ?? (await mkdtemp(join(tmpdir(), 'evb-ocr-worker-pipeline-')));
    ensureOcrWorkerPipelineTestLanes();
    activePipelineHarnessCount += 1;
    let harnessClosed = false;
    const sourcePdfPath = join(root, 'source.pdf');
    const document = await PDFDocument.create();
    const pages = Array.from({length: options.pageCount ?? 3}, (_, index) => index + 1);
    for (const pageNumber of pages) {
        document.addPage([PAGE_WIDTH(pageNumber), PAGE_HEIGHT]);
    }
    await writeFile(sourcePdfPath, await document.save());

    const env: Record<string, string> = {
        OCR_CONCURRENCY: String(options.concurrency ?? 1),
        // The low-memory Windows guest defaults to one page per job. Keep the
        // requested fixture concurrency.
        OCR_GLOBAL_PAGE_SLOTS: String(options.concurrency ?? 1),
    };
    for (const [name, value] of Object.entries(env)) {
        vi.stubEnv(name, value);
    }
    const {runOcrJob} = await import('@electron/features/ocr/pipeline/runOcrJob');
    const {getHostResourceProfileSnapshot, initializeHostResourceProfile} = await import('@electron/resources/hostResourceProfile');
    const {configureMainJobBroker} = await import('@electron/resources/jobBroker');
    try {
        getHostResourceProfileSnapshot();
    } catch {
        // Main configures both at startup; the job sizes its lanes from them.
        configureMainJobBroker(
            initializeHostResourceProfile({
                app: {getGPUFeatureStatus: () => ({})} as never,
                performanceMode: 'auto',
            }),
        );
    }
    let active: {
        controller: AbortController;
        settled: Promise<unknown>;
    } | null = null;
    const openRasterJob = createInProcessRasterHostOpener(pages.length, root);

    const harness: IOcrWorkerPipelineHarness = {
        calls: [],
        word: 'checkpoint',
        close: async () => {
            if (active) {
                active.controller.abort(new Error('OCR pipeline harness closed'));
                await active.settled;
                active = null;
            }
            if (!harnessClosed) {
                harnessClosed = true;
                activePipelineHarnessCount = Math.max(0, activePipelineHarnessCount - 1);
                if (activePipelineHarnessCount === 0) {
                    await teardownOcrWorkerPipelineTestLanes();
                }
            }
        },
        root,
        sourcePdfPath,
        start: async (jobId = 'ocr-pipeline-test') => {
            for (const [name, value] of Object.entries(env)) {
                vi.stubEnv(name, value);
            }
            const controller = new AbortController();
            const runEngine = async (request: TDesktopOcrEngineRequest, signal: AbortSignal) => {
                const {width, height} = request.image instanceof Uint8Array ? readPnmSize(request.image) : request.image;
                const pageNumber = (width - 600) / 10;
                options.onEngineRequest?.(request);
                if (pageNumber === options.stallPage) {
                    await new Promise((_resolve, reject) => {
                        signal.addEventListener('abort', () => reject(signal.reason), {once: true});
                    });
                }
                harness.calls.push(pageNumber);
                const hocr = tesseractHocrLine(width, height, [harness.word, 'page', String(pageNumber)]);
                return {
                    passes: [
                        {
                            stderr: '',
                            outputs: [new TextEncoder().encode(hocr)],
                        },
                    ],
                };
            };
            const run = runOcrJob({
                jobId,
                sourcePdfPath,
                documentRevision: {
                    version: 1,
                    documentRef: sourcePdfPath,
                    authority: 'electron-working-copy',
                    token: 'ocr-pipeline-revision',
                    contentRevision: 1,
                    mintedAt: 1,
                } as Parameters<typeof runOcrJob>[0]['documentRevision'],
                pages: pages.map((pageNumber) => ({
                    pageNumber: requirePageNumber(pageNumber),
                    languages: ['eng'],
                })),
                options: {
                    // Checkpoint semantics do not need a high-resolution blank raster.
                    renderDpi: 72,
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                },
                paths: {
                    tessdataPath: root,
                    tempDir: root,
                },
                openRasterJob,
                ...(harness.rasterRecipeIdentity === undefined ? {} : {rasterRecipeIdentity: harness.rasterRecipeIdentity}),
                runEngine,
                prepareLanguageModels: async () => {},
                prepareEarlyPrintModels: async () => {},
                signal: controller.signal,
                publish: () => undefined,
                log: () => undefined,
            });
            active = {
                controller,
                settled: run.catch(() => undefined),
            };
            try {
                return {result: await run};
            } catch (error) {
                return {
                    result: {
                        success: false,
                        errors: [getErrorMessage(error)],
                    } satisfies TOcrJobResult,
                };
            }
        },
    };
    return harness;
}

/** Probe Wasm tool readiness for pipeline tests (zero Poppler requirement). */
export async function hasOcrWorkerPipelineTools() {
    ensureOcrWorkerPipelineTestLanes();
    try {
        return await runDesktopQpdfWasm(
            {command: 'inspect', inspect: {kind: 'version'}},
            {
                timeoutMs: 10_000,
                commandLabel: 'qpdf(ocr-harness-probe)',
            },
        )
            .then(() => true)
            .catch(() => false);
    } finally {
        if (activePipelineHarnessCount === 0) {
            await teardownOcrWorkerPipelineTestLanes();
        }
    }
}
