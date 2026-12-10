import {
    BROWSER_OCR_ANALYZE_LAYOUT_RESULT_SCHEMA,
    BROWSER_OCR_ANALYZE_TABLE_GRID_RESULT_SCHEMA,
    BROWSER_OCR_DETECT_ORIENTATION_RESULT_SCHEMA,
    BROWSER_OCR_ENGINE_RESULT_SCHEMA,
    BROWSER_OCR_PREPROCESS_RESULT_SCHEMA,
    readBrowserOcrResidentBytes,
    readBrowserOcrWasmMemoryBytes,
    type IBrowserOcrAnalyzeLayoutResult,
    type IBrowserOcrAnalyzeTableGridResult,
    type IBrowserOcrDetectOrientationResult,
    type IBrowserOcrEngineResult,
    type IBrowserOcrPreprocessResult,
    type TBrowserOcrAnalyzeLayoutRequest,
    type TBrowserOcrAnalyzeTableGridRequest,
    type TBrowserOcrDetectOrientationRequest,
    type TBrowserOcrEngineRequest,
    type TBrowserOcrPreprocessRequest,
    type TBrowserOcrRecognizeRequest,
} from '@contracts/browserOcrEngine';
import {getBrowserPageOpsWorkerRequestId} from '@contracts/browserPageOpsWorker';
import {OCR_LANGUAGE_MODEL_BYTES} from '@contracts/ocrLanguages';
import type {TOcrScanCleanupMode} from '@contracts/scan-cleanup/ocrPreprocessing';
import {BrowserWorkerClient, BrowserWorkerRequestOwner, BrowserWorkerResetError} from '@app/platform/browser-api/browserWorkerClient';
import {settleBrowserWorkerResult, type ITypedPendingBrowserWorkerRequest} from '@app/platform/browser-api/settleBrowserWorkerResult';
import {
    BROWSER_OCR_ENGINE_WASM_PATH,
    BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH,
    BROWSER_SCAN_CLEANUP_WASM_PATH,
} from '@app/platform/browser/browserToolWasmPaths';
import {readScanCleanupEngineWorkerThreads} from '@app/platform/browser-api/scanCleanupEngineWorkerName';
import {
    MAX_LIVE_THREADED_SCAN_CLEANUP_ENGINES,
    observeScanCleanupEngineReply,
    registerScanCleanupEnginePool,
    runWithScanCleanupEngineFailover,
    scanCleanupEngineAdmission,
    threadedScanCleanupEngineBudget,
    usesThreadedScanCleanupEngine,
} from '@app/platform/browser-api/scanCleanupEngineVariant';
import type {BrowserWorkerBudget, IBrowserWorkerAdmission} from '@app/platform/browser-api/browserWorkerClient';
import {
    browserHeavyWorkerAdmission,
    BrowserWorkerLaneMemory,
    runWithBrowserWorkerAdmission,
    type TBrowserWorkerCategoryLimit,
} from '@app/platform/browser-api/browserWorkerAdmission';
import {resolveBrowserEstimatedMemoryGiB, resolvePerformanceProfile} from '@app/utils/performanceProfile';
import {readPnmSize} from '@ocr-core/ppmRaster';
import {resolveTesseractRequestModels} from '@ocr-core/tesseractEngine';
import * as v from 'valibot';

const MIB = 1024 * 1024;
// A lane keeps its Tesseract engine and models loaded between pages for a while.
const ENGINE_IDLE_TTL_MS = 60_000;
// Reclaim a preprocessing worker's scan-cleanup WASM heap promptly once idle.
const PREPROCESS_IDLE_TTL_MS = 15_000;
// Desktop stops a Tesseract pass after three minutes. Cleanup gets the same
// bound: desktop's 30 seconds assume its multithreaded engine, while this
// single-threaded one took up to 14 s on a 300 DPI letter page and would pass
// 30 s on large pages desktop cleans.
const PASS_TIMEOUT_MS = 3 * 60 * 1000;
const PREPROCESS_BASE_WASM_BYTES = 32 * MIB;
const ENGINE_BASE_BYTES = 192 * MIB;
const ENGINE_BYTES_PER_PIXEL = 12;
const MODEL_MEMORY_MULTIPLIER = 3;

/**
 * Retained Tesseract WebAssembly linear-memory high-water caps per device tier.
 * When a completed page grows a worker's WASM heap past this cap (e.g. a large
 * foldout), the worker is cleanly recycled between pages to return the grown
 * linear memory to the browser without interrupting in-flight recognition.
 */
export const BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE = 256 * MIB;
export const BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY = 384 * MIB;
export const BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_DEFAULT = 512 * MIB;

const readNavigatorDeviceMemory = () =>
    typeof navigator === 'undefined' ? undefined : (navigator as Navigator & {deviceMemory?: number}).deviceMemory;

export function resolveBrowserOcrWasmHeapRecycleBytes(environment?: {
    mobile?: boolean;
    lowMemory?: boolean;
    deviceMemory?: number | undefined;
}): number {
    const profile = environment ? undefined : resolvePerformanceProfile();
    if (environment?.mobile ?? profile?.mobile ?? false) {
        return BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE;
    }
    const deviceMemory = environment && 'deviceMemory' in environment ? environment.deviceMemory : readNavigatorDeviceMemory();
    if (
        (environment?.lowMemory ?? profile?.lowMemory ?? false) ||
        (typeof deviceMemory === 'number' && Number.isFinite(deviceMemory) && deviceMemory <= 4)
    ) {
        return BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY;
    }
    return BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_DEFAULT;
}

type TPendingEngineRequest = ITypedPendingBrowserWorkerRequest<TBrowserOcrEngineRequest['type'], unknown>;

/**
 * The cleanup engine's WebAssembly memory per page pixel. It runs in
 * preprocessing workers separate from the Tesseract workers, so its heap is
 * paid once per preprocessing worker rather than once per recognition lane.
 */
const CLEANUP_BYTES_PER_PIXEL: Record<TOcrScanCleanupMode, number> = {
    clean: 40,
    'polarity-only': 16,
};

/**
 * The part of a page's engine time spent in preprocessing, measured on a
 * 300 DPI text page: cleaning takes about as long as recognizing, a polarity
 * check about a quarter as long. A job needs this share of its lanes as
 * preprocessing workers for none of its Tesseract lanes to wait on one.
 */
const PREPROCESS_TIME_SHARE: Record<TOcrScanCleanupMode, number> = {
    clean: 0.5,
    'polarity-only': 0.25,
};

export interface IBrowserOcrLanes {
    /** Pages in flight, each rendering, preprocessing or being recognized. */
    lanes: number;
    /** Pages preprocessed at once; zero for a job that does not preprocess. */
    preprocessLanes: number;
}

/** A page's own raster, which it keeps (RGBA tiles at most) while its engine reads a copy. */
const PAGE_OWNED_RASTER_BYTES_PER_PIXEL = 4;

/**
 * Reserve a core for interaction, a second when pages are preprocessed, and at
 * most half of reported memory for OCR. Each lane holds its Tesseract engine,
 * models (early-print rereading models included when a page may need them),
 * raster scratch, and its one page-owned raster across all script passes; each
 * preprocessing worker holds a cleanup heap.
 * Of the splits that fit, the one recognizing the most pages at once wins,
 * counting a preprocessing worker for as many lanes as it can feed.
 * Browsers omit or round deviceMemory; an unknown device gets a 4 GiB budget.
 */
export function resolveBrowserOcrLanes(pagePixels = 0, modelBytes = 0, cleanup?: TOcrScanCleanupMode): IBrowserOcrLanes {
    const cores = typeof navigator === 'undefined' ? 2 : navigator.hardwareConcurrency || 2;
    const memoryGb = readNavigatorDeviceMemory();
    const totalBudget = ((memoryGb ?? resolveBrowserEstimatedMemoryGiB()) * 1024 * MIB) / 2;
    const perLane = estimateRecognitionBytes(pagePixels, modelBytes) + pagePixels * PAGE_OWNED_RASTER_BYTES_PER_PIXEL;
    const perPreprocess = cleanup ? PREPROCESS_BASE_WASM_BYTES + pagePixels * CLEANUP_BYTES_PER_PIXEL[cleanup] : 0;
    const single: IBrowserOcrLanes = {lanes: 1, preprocessLanes: cleanup ? 1 : 0};
    if (memoryGb !== undefined && memoryGb <= 4) {
        return single;
    }
    if (!cleanup) {
        for (let lanes = Math.max(1, cores - 1); lanes >= 1; lanes -= 1) {
            if (lanes * perLane <= totalBudget) {
                return {lanes, preprocessLanes: 0};
            }
        }
        return single;
    }
    const share = PREPROCESS_TIME_SHARE[cleanup];
    let best = single;
    let bestFedLanes = 0;
    for (let lanes = cores > 2 ? cores - 2 : 1; lanes >= 1; lanes -= 1) {
        const affordable = Math.min(lanes, Math.floor((totalBudget - lanes * perLane) / perPreprocess));
        const fedLanes = Math.min(lanes, affordable / share);
        if (affordable < 1 || fedLanes <= bestFedLanes) {
            continue;
        }
        bestFedLanes = fedLanes;
        best = {lanes, preprocessLanes: Math.min(affordable, Math.ceil(lanes * share))};
    }
    return best;
}

function estimateRecognitionBytes(pagePixels: number, modelBytes: number) {
    return ENGINE_BASE_BYTES + pagePixels * ENGINE_BYTES_PER_PIXEL + modelBytes * MODEL_MEMORY_MULTIPLIER;
}

function recognitionRasterMemory(image: TBrowserOcrRecognizeRequest['payload']['image']) {
    if (!(image instanceof Uint8Array)) {
        const pixels = image.width * image.height;
        return {pixels, transferBytes: pixels * PAGE_OWNED_RASTER_BYTES_PER_PIXEL};
    }
    let pixels = image.byteLength;
    try {
        const {width, height} = readPnmSize(image);
        if (Number.isSafeInteger(width * height) && width * height <= pixels) {
            pixels = width * height;
        }
    } catch {
        // The worker still owns validation. A raster without a recognized header is estimated from its length.
    }
    return {pixels, transferBytes: image.buffer.byteLength};
}

const recognizeLaneMemory = new WeakMap<BrowserWorkerClient<TPendingEngineRequest>, BrowserWorkerLaneMemory>();

export class BrowserOcrEngineUnavailableError extends Error {
    public constructor(message: string) {
        super(message);
        this.name = 'BrowserOcrEngineUnavailableError';
    }
}

function createWorkerClient(
    createWorker: (name: string | undefined) => Worker,
    idleTtlMs: number,
    fallbackMessage: string,
    engine?: {
        budget?: BrowserWorkerBudget;
        preloadWasmPaths?: (key: string | undefined) => readonly string[];
        wasmHeapRecycleCap?: () => number;
    },
) {
    let retainedWasmBytes = 0;
    const recycleCap = engine?.wasmHeapRecycleCap;
    const lane: BrowserWorkerLaneMemory | null = recycleCap
        ? new BrowserWorkerLaneMemory({
              category: 'ocr',
              reclaim: () => client.resetWorker(),
          })
        : null;
    const client: BrowserWorkerClient<TPendingEngineRequest> = new BrowserWorkerClient<TPendingEngineRequest>({
        idleTtlMs,
        createWorker: (name) => {
            retainedWasmBytes = 0;
            return createWorker(name);
        },
        ...(engine?.budget ? {budget: engine.budget} : {}),
        ...(engine?.preloadWasmPaths ? {preloadWasmPaths: engine.preloadWasmPaths} : {}),
        createError: (event) =>
            new BrowserOcrEngineUnavailableError(event.error instanceof Error ? event.error.message : event.message || fallbackMessage),
        onWorkerReset: () => lane?.terminate(),
        handleMessage: (pendingRequests, response, onSettled) => {
            const responseId = getBrowserPageOpsWorkerRequestId(response);
            if (responseId === null || !pendingRequests.has(responseId)) {
                return;
            }
            if (engine?.budget) {
                observeScanCleanupEngineReply(response);
            }
            lane?.observeResidentBytes(readBrowserOcrResidentBytes(response));
            const reportedWasmBytes = recycleCap ? readBrowserOcrWasmMemoryBytes(response) : null;
            if (reportedWasmBytes !== null) {
                retainedWasmBytes = Math.max(retainedWasmBytes, reportedWasmBytes);
            }
            settleBrowserWorkerResult(pendingRequests, response, () => {
                if (recycleCap && retainedWasmBytes > recycleCap()) {
                    client.resetWorker();
                } else {
                    lane?.park();
                    onSettled();
                }
            });
        },
    });
    if (lane) {
        recognizeLaneMemory.set(client, lane);
    }
    return client;
}

let recognizeOwner: BrowserWorkerRequestOwner<TPendingEngineRequest> | null = null;
let preprocessOwner: BrowserWorkerRequestOwner<TPendingEngineRequest> | null = null;

function getRecognizeOwner() {
    recognizeOwner ??= new BrowserWorkerRequestOwner(
        () =>
            createWorkerClient(
                () => new Worker(new URL('./browserOcrEngine.worker.ts', import.meta.url), {type: 'module'}),
                ENGINE_IDLE_TTL_MS,
                'The OCR engine stopped',
                {
                    wasmHeapRecycleCap: resolveBrowserOcrWasmHeapRecycleBytes,
                    preloadWasmPaths: () => [BROWSER_OCR_ENGINE_WASM_PATH],
                },
            ),
        resolveBrowserOcrLanes().lanes,
    );
    return recognizeOwner;
}

function getPreprocessOwner() {
    if (preprocessOwner === null) {
        const pool = new BrowserWorkerRequestOwner(
            () =>
                createWorkerClient(
                    // The worker's name tells it which cleanup engine to run, on how many threads.
                    (name) =>
                        new Worker(new URL('./browserOcrPreprocess.worker.ts', import.meta.url), {
                            type: 'module',
                            name: name ?? '',
                        }),
                    PREPROCESS_IDLE_TTL_MS,
                    'The OCR preprocessing engine stopped',
                    {
                        budget: threadedScanCleanupEngineBudget,
                        preloadWasmPaths: (name) => [
                            readScanCleanupEngineWorkerThreads(name) !== null
                                ? BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH
                                : BROWSER_SCAN_CLEANUP_WASM_PATH,
                        ],
                    },
                ),
            // A job preprocesses on as many of these as its own page size affords.
            resolveBrowserOcrLanes().lanes,
            threadedScanCleanupEngineBudget,
        );
        registerScanCleanupEnginePool(() => {
            pool.resetIdleWorkers();
            browserHeavyWorkerAdmission.wake();
        });
        threadedScanCleanupEngineBudget.onRelease(() => browserHeavyWorkerAdmission.wake());
        preprocessOwner = pool;
    }
    return preprocessOwner;
}

/**
 * Runs one request in a free lane of `pool`. Canceling stops the worker: a lane
 * busy in Tesseract or the cleanup engine cannot read messages, so its worker ends.
 */
function runWorkerRequest<TResult>(
    pool: BrowserWorkerRequestOwner<TPendingEngineRequest>,
    request:
        | Omit<TBrowserOcrRecognizeRequest, 'id'>
        | Omit<TBrowserOcrPreprocessRequest, 'id'>
        | Omit<TBrowserOcrAnalyzeLayoutRequest, 'id'>
        | Omit<TBrowserOcrAnalyzeTableGridRequest, 'id'>
        | Omit<TBrowserOcrDetectOrientationRequest, 'id'>,
    signal: AbortSignal,
    readResult: (data: unknown) => TResult | null,
    timeout: {ms: number; message: string},
    admission: IBrowserWorkerAdmission = {},
    categoryLimit?: TBrowserWorkerCategoryLimit,
): Promise<TResult> {
    const {payload} = request;
    const finalAffinityKey = 'passes' in payload ? (payload.passes.at(-1)?.initKey ?? null) : undefined;
    const closeTiles = () => {
        if (!(payload.image instanceof Uint8Array)) {
            payload.image.tiles.forEach((tile) => tile.close());
        }
    };
    if (signal.aborted) {
        closeTiles();
    }
    signal.throwIfAborted();
    const createAbortError = () => (signal.reason instanceof Error ? signal.reason : new DOMException('OCR was canceled', 'AbortError'));
    const run = () => {
        const requestId = pool.createRequestId();
        let waitingForMemory = false;
        const onAbort = () => {
            // While weighted admission is pending its abort releases the lane before the pool can reuse the client.
            if (!waitingForMemory) {
                pool.cancel(requestId, createAbortError());
            }
        };
        signal.addEventListener('abort', onAbort, {once: true});
        return pool
            .run(
                requestId,
                async (client, isAdmitted, workerKey) => {
                    const lane = recognizeLaneMemory.get(client);
                    if (request.type === 'recognize' && lane) {
                        const {pixels, transferBytes} = recognitionRasterMemory(request.payload.image);
                        const modelBytes = resolveTesseractRequestModels(request.payload).reduce(
                            (bytes, code) => bytes + OCR_LANGUAGE_MODEL_BYTES[code],
                            0,
                        );
                        const admitting = lane.admit({
                            priority: 'batch',
                            estimateBytes:
                                Math.max(estimateRecognitionBytes(pixels, modelBytes), lane.residentBytes + modelBytes) + transferBytes,
                            signal,
                            createAbortError,
                        });
                        if (admitting) {
                            waitingForMemory = true;
                            await admitting;
                            waitingForMemory = false;
                        }
                    }
                    if (!isAdmitted() || signal.aborted) {
                        lane?.settle(client.hasWorker());
                        throw signal.aborted ? createAbortError() : new BrowserWorkerResetError();
                    }
                    return new Promise<TResult>((resolve, reject) => {
                        try {
                            const worker = client.getWorker(workerKey);
                            const updateAffinity = (nextKey: string | null) => {
                                if (finalAffinityKey !== undefined) {
                                    client.affinityKey = nextKey;
                                }
                            };
                            client.registerPendingRequest(
                                requestId,
                                {
                                    requestType: request.type,
                                    reject: (error) => {
                                        updateAffinity(null);
                                        reject(error);
                                    },
                                    resolveData: (data) => {
                                        const result = readResult(data);
                                        if (result === null) {
                                            return false;
                                        }
                                        updateAffinity(finalAffinityKey ?? null);
                                        resolve(result);
                                        return true;
                                    },
                                },
                                () => new Error(timeout.message),
                                timeout.ms,
                            );
                            worker.postMessage(
                                {...request, id: requestId},
                                payload.image instanceof Uint8Array ? [payload.image.buffer] : payload.image.tiles,
                            );
                        } catch (error) {
                            reject(error);
                            if (lane) {
                                // A failed post left a pending request; end its worker before returning the charge.
                                if (client.hasPendingRequest(requestId)) {
                                    client.resetWorker();
                                }
                                lane.settle(client.hasWorker());
                            }
                        }
                    });
                },
                admission,
            )
            .finally(() => signal.removeEventListener('abort', onAbort));
    };
    const result =
        request.type === 'recognize'
            ? run()
            : runWithBrowserWorkerAdmission(
                  {
                      category: 'ocr-preprocess',
                      priority: 'batch',
                      ...(categoryLimit === undefined ? {} : {categoryLimit}),
                      signal,
                      createAbortError,
                  },
                  run,
              );
    return result.finally(closeTiles);
}

/** Runs one page's Tesseract passes on the dedicated Tesseract worker pool. */
export function runBrowserOcrEngine(
    payload: TBrowserOcrRecognizeRequest['payload'],
    signal: AbortSignal,
): Promise<IBrowserOcrEngineResult> {
    const firstInitKey = payload.passes[0]?.initKey;
    return runWorkerRequest(
        getRecognizeOwner(),
        {type: 'recognize', payload},
        signal,
        (data) => {
            const parsed = v.safeParse(BROWSER_OCR_ENGINE_RESULT_SCHEMA, data, {abortEarly: true});
            return parsed.success && parsed.output.passes.length === payload.passes.length ? parsed.output : null;
        },
        {ms: PASS_TIMEOUT_MS * payload.passes.length, message: 'Tesseract did not finish within its time limit'},
        firstInitKey === undefined ? {} : {affinityKey: firstInitKey},
    );
}

/**
 * Cleans one rendered page for recognition in a preprocessing worker separate
 * from the Tesseract workers. Rejects when the engine stopped or ran past
 * its time limit; the caller then recognizes the rendered page, as desktop does.
 * `concurrency` is how many pages the job keeps in its engines at once, which
 * sets the cleanup engine's threads on a page that runs the threaded engine.
 */
export function preprocessBrowserOcrRaster(
    payload: TBrowserOcrPreprocessRequest['payload'],
    signal: AbortSignal,
    concurrency?: number,
): Promise<IBrowserOcrPreprocessResult> {
    const threadedKeepFree = (concurrency ?? 1) > 1 ? 1 : 0;
    const categoryLimit: TBrowserWorkerCategoryLimit = () => {
        if (!usesThreadedScanCleanupEngine()) {
            return undefined;
        }
        const threadedLimit = MAX_LIVE_THREADED_SCAN_CLEANUP_ENGINES - threadedKeepFree;
        const {activeByCategory} = browserHeavyWorkerAdmission.snapshot();
        const threadedGranted = activeByCategory['scan-cleanup'] + activeByCategory['ocr-preprocess'];
        if (!threadedScanCleanupEngineBudget.admits(threadedKeepFree) || threadedGranted >= threadedLimit) {
            return 0;
        }
        return threadedLimit;
    };
    return runWithScanCleanupEngineFailover(payload, (attempt) =>
        runWorkerRequest(
            getPreprocessOwner(),
            {
                type: 'preprocess',
                payload: attempt,
            },
            signal,
            (data) => {
                const parsed = v.safeParse(BROWSER_OCR_PREPROCESS_RESULT_SCHEMA, data, {abortEarly: true});
                return parsed.success ? parsed.output : null;
            },
            {
                ms: PASS_TIMEOUT_MS,
                message: 'OCR preprocessing did not finish within its time limit',
            },
            scanCleanupEngineAdmission(concurrency),
            categoryLimit,
        ),
    );
}

/**
 * Runs `PageLayoutNet` semantic layout analysis on one OCR page raster in the
 * dedicated scan-cleanup worker pool, independent of whether scan preprocessing
 * is enabled.
 */
export function analyzeBrowserOcrLayout(
    payload: TBrowserOcrAnalyzeLayoutRequest['payload'],
    signal: AbortSignal,
    concurrency?: number,
): Promise<IBrowserOcrAnalyzeLayoutResult> {
    return runWithScanCleanupEngineFailover(payload, (attempt) =>
        runWorkerRequest(
            getPreprocessOwner(),
            {
                type: 'analyze-layout',
                payload: attempt,
            },
            signal,
            (data) => {
                const parsed = v.safeParse(BROWSER_OCR_ANALYZE_LAYOUT_RESULT_SCHEMA, data, {abortEarly: true});
                return parsed.success ? parsed.output : null;
            },
            {
                ms: PASS_TIMEOUT_MS,
                message: 'OCR layout analysis did not finish within its time limit',
            },
            scanCleanupEngineAdmission(concurrency),
        ),
    );
}

/**
 * Runs `TableGridNet` split-and-merge structure analysis on one table region of
 * an OCR page raster in the dedicated scan-cleanup worker pool.
 */
export function analyzeBrowserOcrTableGridInWorker(
    payload: TBrowserOcrAnalyzeTableGridRequest['payload'],
    signal: AbortSignal,
    concurrency?: number,
): Promise<IBrowserOcrAnalyzeTableGridResult> {
    return runWithScanCleanupEngineFailover(payload, (attempt) =>
        runWorkerRequest(
            getPreprocessOwner(),
            {
                type: 'analyze-table-grid',
                payload: attempt,
            },
            signal,
            (data) => {
                const parsed = v.safeParse(BROWSER_OCR_ANALYZE_TABLE_GRID_RESULT_SCHEMA, data, {abortEarly: true});
                return parsed.success ? parsed.output : null;
            },
            {
                ms: PASS_TIMEOUT_MS,
                message: 'OCR table grid analysis did not finish within its time limit',
            },
            scanCleanupEngineAdmission(concurrency),
        ),
    );
}

/**
 * Runs `OrientationNet` 4-way page orientation detection on one OCR page raster
 * in the dedicated scan-cleanup worker pool.
 */
export function detectBrowserOcrOrientationInWorker(
    payload: TBrowserOcrDetectOrientationRequest['payload'],
    signal: AbortSignal,
    concurrency?: number,
): Promise<IBrowserOcrDetectOrientationResult> {
    return runWithScanCleanupEngineFailover(payload, (attempt) =>
        runWorkerRequest(
            getPreprocessOwner(),
            {
                type: 'detect-orientation',
                payload: attempt,
            },
            signal,
            (data) => {
                const parsed = v.safeParse(BROWSER_OCR_DETECT_ORIENTATION_RESULT_SCHEMA, data, {abortEarly: true});
                return parsed.success ? parsed.output : null;
            },
            {
                ms: PASS_TIMEOUT_MS,
                message: 'OCR orientation detection did not finish within its time limit',
            },
            scanCleanupEngineAdmission(concurrency),
        ),
    );
}
