import {
    isBrowserScanCleanupWorkerResult,
    parseBrowserScanCleanupWorkerProgressEvent,
    type IBrowserScanCleanupWorkerRequestMap,
    type IBrowserScanCleanupWorkerResultMap,
    type TBrowserScanCleanupWorkerRequestType,
} from '@contracts/scan-cleanup/browserScanCleanupWorker';
import {
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    canUseBrowserWorker,
    resolveBrowserPageLanes,
} from '@app/platform/browser-api/browserWorkerClient';
import {browserHeavyWorkerAdmission, type TBrowserHeavyWorkerPriority} from '@app/platform/browser-api/browserWorkerAdmission';
import {settleBrowserWorkerResult, type IPendingBrowserWorkerRequest} from '@app/platform/browser-api/settleBrowserWorkerResult';
import {BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH, BROWSER_SCAN_CLEANUP_WASM_PATH} from '@app/platform/browser/browserToolWasmPaths';
import {type IScanCleanupWasmSubPageProgress} from '@contracts/scan-cleanup/browserScanCleanupWasm';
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
import {BROWSER_RASTER_IO_WASM_PATH, compileBrowserRasterIoWasmOnce} from '@app/platform/browser-api/browserRasterIoWasm';
import {
    PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
    resolveWasmUrl,
    type IPrecompiledWasmModuleMessage,
} from '@app/platform/browser/loadWasmWithDeadline';
import {getErrorMessage} from '@app/utils/error';

// A cleanup operation runs its engine calls back to back; keep the engine and
// its compiled module between them, and release both once the workspace idles.
const BROWSER_SCAN_CLEANUP_WORKER_IDLE_TTL_MS = 30_000;
// Far past the slowest page seen: an 80 MP final render took 30 s on six
// threads. It ends a request whose engine thread died without a trace, which
// would otherwise wait for it forever.
const BROWSER_SCAN_CLEANUP_REQUEST_TIMEOUT_MS = 10 * 60 * 1000;

export class BrowserScanCleanupWorkerUnavailableError extends Error {
    public constructor(message: string) {
        super(message);
        this.name = 'BrowserScanCleanupWorkerUnavailableError';
    }
}

/** The cleanup engine is synchronous WASM: it runs only where a worker can hold it. */
export function canUseBrowserScanCleanupWorker() {
    return (
        typeof WebAssembly !== 'undefined' &&
        canUseBrowserWorker() &&
        typeof OffscreenCanvas !== 'undefined' &&
        typeof createImageBitmap === 'function'
    );
}

interface IPendingScanCleanupWorkerRequest extends IPendingBrowserWorkerRequest {
    onProgress?: ((progress: IScanCleanupWasmSubPageProgress) => void) | undefined;
}

const deferDrainSlotReleaseByClient = new WeakMap<BrowserWorkerClient<IPendingScanCleanupWorkerRequest>, (release: () => void) => void>();

function createClient() {
    let pendingDrainSlotRelease: (() => void) | null = null;
    const flushDrainSlotRelease = () => {
        const release = pendingDrainSlotRelease;
        pendingDrainSlotRelease = null;
        release?.();
    };

    const client = new BrowserWorkerClient<IPendingScanCleanupWorkerRequest>({
        idleTtlMs: BROWSER_SCAN_CLEANUP_WORKER_IDLE_TTL_MS,
        requestTimeoutMs: BROWSER_SCAN_CLEANUP_REQUEST_TIMEOUT_MS,
        // The worker's name tells it which engine to run, on how many threads;
        // one started for a request that runs no engine has no name.
        budget: threadedScanCleanupEngineBudget,
        preloadWasmPaths: (name) => {
            if (readScanCleanupEngineWorkerThreads(name) !== null) {
                return [BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH, BROWSER_RASTER_IO_WASM_PATH];
            }
            return name !== undefined ? [BROWSER_SCAN_CLEANUP_WASM_PATH, BROWSER_RASTER_IO_WASM_PATH] : [BROWSER_RASTER_IO_WASM_PATH];
        },
        createWorker: (name) => {
            try {
                const worker = new Worker(new URL('./browserScanCleanup.worker.ts', import.meta.url), {
                    type: 'module',
                    name: name ?? '',
                });
                const originalTerminate = worker.terminate.bind(worker);
                try {
                    worker.terminate = () => {
                        flushDrainSlotRelease();
                        return originalTerminate();
                    };
                } catch {
                    // Non-writable terminate on a frozen test double; onDrainedMessage still fires.
                }
                return worker;
            } catch (error) {
                throw new BrowserScanCleanupWorkerUnavailableError(getErrorMessage(error));
            }
        },
        createError: (event) =>
            new BrowserScanCleanupWorkerUnavailableError(event.error instanceof Error ? getErrorMessage(event.error) : event.message),
        onDrainedMessage: (response) => {
            flushDrainSlotRelease();
            observeScanCleanupEngineReply(response);
        },
        isProgressMessage: (response) => parseBrowserScanCleanupWorkerProgressEvent(response) !== null,
        handleMessage: (pendingRequests, response, onSettled) => {
            const progressEvent = parseBrowserScanCleanupWorkerProgressEvent(response);
            if (progressEvent !== null) {
                pendingRequests.get(progressEvent.id)?.onProgress?.({
                    stage: progressEvent.stage,
                    completed: progressEvent.completed,
                    total: progressEvent.total,
                });
                return;
            }
            observeScanCleanupEngineReply(response);
            settleBrowserWorkerResult(pendingRequests, response, onSettled);
        },
    });
    deferDrainSlotReleaseByClient.set(client, (release) => {
        if (!client.draining) {
            release();
            return;
        }
        flushDrainSlotRelease();
        pendingDrainSlotRelease = release;
    });
    return client;
}

const ENGINE_BASE_WASM_BYTES = 32 * 1024 * 1024;

/**
 * Linear-memory high-water per pixel of B&W leaves enlarged before
 * thresholding: measured at most 9.9 (02 Whish on four threads), padded by half.
 */
const ENGINE_ENLARGED_BILEVEL_BYTES_PER_PIXEL = 15;

/**
 * The memory one page of `pixels` takes in its lane: the engine's linear
 * memory at its high-water mark and the worker's own copies of the request.
 * Measured on 300 dpi pages, an analysis takes 34 bytes a pixel, a color
 * render 29 and a bilevel or grayscale render 20; each class is padded by
 * half. Every analysis decodes color. A page whose B&W leaves are enlarged
 * before thresholding also holds their `enlargedPixels`.
 */
export function estimateBrowserScanCleanupEngineBytes(pixels: number, decodesColor: boolean, enlargedPixels = 0) {
    return (
        ENGINE_BASE_WASM_BYTES +
        Math.ceil(pixels) * (decodesColor ? 50 : 30) +
        Math.ceil(enlargedPixels) * ENGINE_ENLARGED_BILEVEL_BYTES_PER_PIXEL
    );
}

let owner: BrowserWorkerRequestOwner<IPendingScanCleanupWorkerRequest> | null = null;
let ownerMaxSlots = 1;

/**
 * A worker and engine instance per page lane, and one more so a preview never
 * waits behind a document's pages. Each worker starts when a request first
 * needs it.
 */
function getOwner() {
    if (owner === null) {
        const pageLanes = resolveBrowserPageLanes().producerConcurrency;
        ownerMaxSlots = pageLanes === 1 ? 1 : pageLanes + 1;
        const engines = new BrowserWorkerRequestOwner(createClient, ownerMaxSlots, threadedScanCleanupEngineBudget);
        registerScanCleanupEnginePool(() => {
            engines.resetIdleWorkers();
            browserHeavyWorkerAdmission.wake();
        });
        threadedScanCleanupEngineBudget.onRelease(() => browserHeavyWorkerAdmission.wake());
        owner = engines;
    }
    return owner;
}

/** Immediately terminates any warm-canceled preview/detection workers still draining. */
export function resetDrainingBrowserScanCleanupWorkers() {
    owner?.resetDrainingWorkers();
}

/** Terminates idle and draining engine workers while preserving the compiled module cache. */
export function retireIdleBrowserScanCleanupWorkers() {
    owner?.resetDrainingWorkers();
    owner?.resetIdleWorkers();
}

/**
 * Starts fetching and compiling `evb-raster-io.wasm` in the background so
 * preview PNG encoding can use it synchronously when ready without delaying
 * first draw on slow networks or cache misses.
 */
export function warmBrowserRasterIoPngWasm() {
    void compileBrowserRasterIoWasmOnce().then((compiled) => {
        if (!compiled || owner === null) {
            return;
        }
        owner.postToActiveWorkers({
            type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
            path: resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH),
            module: compiled.module,
            digest: compiled.digest,
        } satisfies IPrecompiledWasmModuleMessage);
    });
}

/** The buffers and bitmaps a request owns; the worker takes them over. */
function transferablesOf(value: unknown, found = new Set<Transferable>()): Set<Transferable> {
    if (value instanceof Uint8Array) {
        if (value.buffer instanceof ArrayBuffer) {
            found.add(value.buffer);
        }
    } else if (typeof ImageBitmap !== 'undefined' && value instanceof ImageBitmap) {
        found.add(value);
    } else if (Array.isArray(value)) {
        for (const entry of value) {
            transferablesOf(entry, found);
        }
    } else if (typeof value === 'object' && value !== null) {
        for (const entry of Object.values(value)) {
            transferablesOf(entry, found);
        }
    }
    return found;
}

function abortError(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new DOMException('Scan cleanup was canceled.', 'AbortError');
}

/**
 * The stamp role of the engine module a request ran, as desktop names them: today's single-threaded
 * engine (Host A, `evb-scan-cleanup.wasm`) or the threaded one (Host B, `evb-scan-cleanup-threads.wasm`).
 */
export type TBrowserScanCleanupEngineRole = 'scanCleanup' | 'scanCleanupThreads';

/** Which module a worker of this name runs: its name says whether it runs the threaded engine. */
function engineRoleOfWorker(workerName: string | undefined): TBrowserScanCleanupEngineRole {
    return readScanCleanupEngineWorkerThreads(workerName) === null ? 'scanCleanup' : 'scanCleanupThreads';
}

/** Requests that only move pixels; they run on any cleanup worker, whatever its engine. */
const ENGINELESS_REQUESTS: ReadonlySet<TBrowserScanCleanupWorkerRequestType> = new Set(['assemble-raster', 'encode-png']);

/**
 * Runs one request on the cleanup worker. Every buffer and bitmap in the
 * payload is transferred, so a caller that still needs a raster afterwards
 * passes a copy. Aborting terminates the worker, which is the only way to stop
 * a synchronous engine call; the next request starts a fresh engine.
 *
 * `concurrency` is how many such requests the caller runs at once: an
 * interactive request runs alone and says 1, a batch says its page lanes. On a
 * page that runs the threaded engine it sets the request's threads; a request
 * that says nothing gets one thread. `onEngineIdentity` names the module that
 * answered and its role, so a caller stamps the engine it actually ran.
 */
export interface IRunBrowserScanCleanupWorkerRequestOptions {
    /** Disable warm drain on cancellation (used by desktop preview under its coarse window lease). */
    keepWarmOnCancel?: boolean | undefined;
}

export function runBrowserScanCleanupWorkerRequest<K extends TBrowserScanCleanupWorkerRequestType>(
    type: K,
    payload: IBrowserScanCleanupWorkerRequestMap[K],
    signal: AbortSignal,
    onEngineIdentity?: (sha256: string, role: TBrowserScanCleanupEngineRole) => void,
    concurrency?: number,
    onProgress?: (progress: IScanCleanupWasmSubPageProgress) => void,
    options?: IRunBrowserScanCleanupWorkerRequestOptions,
): Promise<IBrowserScanCleanupWorkerResultMap[K]> {
    return runWithScanCleanupEngineFailover(payload, (attempt) =>
        runOnWorker(type, attempt, signal, onEngineIdentity, concurrency, onProgress, options),
    );
}

function runOnWorker<K extends TBrowserScanCleanupWorkerRequestType>(
    type: K,
    payload: IBrowserScanCleanupWorkerRequestMap[K],
    signal: AbortSignal,
    onEngineIdentity: ((sha256: string, role: TBrowserScanCleanupEngineRole) => void) | undefined,
    concurrency: number | undefined,
    onProgress: ((progress: IScanCleanupWasmSubPageProgress) => void) | undefined,
    options: IRunBrowserScanCleanupWorkerRequestOptions | undefined,
): Promise<IBrowserScanCleanupWorkerResultMap[K]> {
    if (signal.aborted) {
        return Promise.reject(abortError(signal));
    }
    const engines = getOwner();
    // Final page conversion preempts retiring preview/detection workers immediately
    // so it never waits out a 5-second drain window for an aggregate batch slot.
    const requireEngineIdentity = onEngineIdentity !== undefined && !ENGINELESS_REQUESTS.has(type);
    if (type === 'render-page') {
        engines.resetDrainingWorkers();
    }
    const dispatch = (onRelease?: (client: BrowserWorkerClient<IPendingScanCleanupWorkerRequest> | null) => void) => {
        const id = engines.createRequestId();
        const abort = () => engines.cancel(id, abortError(signal));
        signal.addEventListener('abort', abort, {once: true});
        let assignedClient: BrowserWorkerClient<IPendingScanCleanupWorkerRequest> | null = null;
        return engines
            .run(
                id,
                (client, _isAdmitted, workerName) => {
                    assignedClient = client;
                    return new Promise<IBrowserScanCleanupWorkerResultMap[K]>((resolve, reject) => {
                        const worker = client.getWorker(workerName);
                        client.registerPendingRequest(
                            id,
                            {
                                requestType: type,
                                onEngineIdentity: requireEngineIdentity
                                    ? (sha256: string) => onEngineIdentity(sha256, engineRoleOfWorker(workerName))
                                    : undefined,
                                onProgress,
                                resolveData: (data) => {
                                    if (!isBrowserScanCleanupWorkerResult(type, data)) {
                                        return false;
                                    }
                                    resolve(data);
                                    return true;
                                },
                                reject,
                            },
                            () => new BrowserScanCleanupWorkerUnavailableError('Scan cleanup worker request timed out'),
                        );
                        try {
                            worker.postMessage(
                                {
                                    id,
                                    type,
                                    payload,
                                    ...(requireEngineIdentity ? {requireEngineIdentity: true} : {}),
                                },
                                [...transferablesOf(payload)],
                            );
                        } catch (error) {
                            client.cancelPendingRequest(id, error instanceof Error ? error : new Error(String(error)));
                        }
                    });
                },
                {
                    ...(ENGINELESS_REQUESTS.has(type) ? {} : scanCleanupEngineAdmission(concurrency)),
                    // Keep the warm preview/detection worker pool alive across superseding cancels;
                    // only heavy final page renders tear down the worker on cancel and immediately
                    // preempt any retiring preview worker on the same threaded key.
                    keepWarmOnCancel: options?.keepWarmOnCancel ?? type !== 'render-page',
                    terminateDrainingSameKey: type === 'render-page',
                    terminateDrainingWhenFull: type === 'render-page' || type === 'assemble-raster',
                },
            )
            .finally(() => {
                signal.removeEventListener('abort', abort);
                onRelease?.(assignedClient);
            });
    };
    if (ENGINELESS_REQUESTS.has(type)) {
        return dispatch();
    }
    const admissionPriority: TBrowserHeavyWorkerPriority = type === 'render-preview' ? 'interactive' : 'batch';
    const releaseSlotWhenSettled = (client: BrowserWorkerClient<IPendingScanCleanupWorkerRequest> | null, release: () => void) => {
        if (client?.draining) {
            const defer = deferDrainSlotReleaseByClient.get(client);
            if (defer) {
                defer(release);
                return;
            }
        }
        release();
    };
    const threadedKeepFree = admissionPriority === 'batch' && (concurrency ?? 1) > 1 ? 1 : 0;
    const categoryLimit = () => {
        if (!usesThreadedScanCleanupEngine()) {
            return ownerMaxSlots;
        }
        const threadedLimit = MAX_LIVE_THREADED_SCAN_CLEANUP_ENGINES - threadedKeepFree;
        const {activeByCategory} = browserHeavyWorkerAdmission.snapshot();
        const threadedGranted = activeByCategory['scan-cleanup'] + activeByCategory['ocr-preprocess'];
        if (!threadedScanCleanupEngineBudget.admits(threadedKeepFree) || threadedGranted >= threadedLimit) {
            return 0;
        }
        return Math.min(ownerMaxSlots, threadedLimit);
    };
    return browserHeavyWorkerAdmission.runDeferred(
        {
            category: 'scan-cleanup',
            priority: admissionPriority,
            categoryLimit,
            signal,
            createAbortError: () => abortError(signal),
        },
        (release) => dispatch((client) => releaseSlotWhenSettled(client, release)),
    );
}
