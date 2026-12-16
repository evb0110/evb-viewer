import { createWasmIdentityObserver, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { assertNever } from '@contracts/assertNever';
import type {
    IBrowserPageOpsWorkerRequest,
    IBrowserPageOpsWorkerRequestMap,
    IBrowserPageOpsWorkerResultMap,
    TBrowserPageOpsWorkerRequest,
    TBrowserPageOpsWorkerRequestType,
} from '@contracts/browserPageOpsWorker';
import { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS, isBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import { isMatchingPdfViewerDataResult, type TPdfViewerData } from '@contracts/pdfViewerData';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { WASM_MEMORY_HIGH_WATER_HIGH_BYTES, wasmMemoryHighWaterBytes } from '@app/platform/browser/loadWasmWithDeadline';
import { PDF_PAGE_OPS_WASM_PATH } from '@app/platform/browser/pdfPageEngine';
import { stopPrefetchingBrowserPdfOpenEngines } from '@app/platform/browser-api/warmBrowserPdfOpenEngines';
import { settleBrowserWorkerResult } from '@app/platform/browser-api/settleBrowserWorkerResult';
import type { IPendingBrowserWorkerRequest } from '@app/platform/browser-api/settleBrowserWorkerResult';
import {
    attachBrowserWorkerFailureReceipt,
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    BrowserWorkerResetError,
    canUseBrowserWorker,
} from '@app/platform/browser-api/browserWorkerClient';
import { runWithBrowserWorkerAdmission, type TBrowserHeavyWorkerPriority } from '@app/platform/browser-api/browserWorkerAdmission';
import { BrowserPageOpsWorkerUnavailableError } from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';
import { getErrorMessage } from '@app/utils/error';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import { tryRunBrowserPageOpsWithWasm } from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import { isAbortError } from '@contracts/isAbortError';
import { WasmJob } from '@wasm-runtime/wasmJobTelemetry';
import * as v from 'valibot';

const BROWSER_PAGE_OPS_WORKER_IDLE_TTL_MS = 15_000;
// Desktop gives its native page tools two minutes (qpdf, native crop and
// mutation saves). The browser engine is that tool built for one wasm32
// thread and cannot report progress, and its parse time grows with its input,
// so a request nobody can cancel waits that long plus a second per MiB.
const DESKTOP_NATIVE_PAGE_OP_TIMEOUT_MS = 2 * 60 * 1000;
const ENGINE_DEADLINE_MS_PER_MIB = 1000;
const WORKER_INPUT_COPY_CHUNK_BYTES = 512 * 1024;

export { BrowserPageOpsWorkerUnavailableError } from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';

function reportWorkerFailure(error: Error) {
    return attachBrowserWorkerFailureReceipt(error, 'RENDERER_PDF_PAGE_OPERATION_FAILED', 'browser-page-ops-worker-parent');
}

interface IBuildWorkerRequestWithTransfersOptions {
    preserveInputOwnership?: boolean;
    signal?: AbortSignal;
}

// Structured clone gives each request a new Blob in the worker. Only the sender
// can identify the exact immutable source. The pool's request IDs never repeat.
const viewerSourceIds = new WeakMap<Blob, number>();

function getViewerSourceId(source: Blob) {
    const id = viewerSourceIds.get(source) ?? pageOpsWorkerOwner.createRequestId();
    viewerSourceIds.set(source, id);
    return id;
}

async function buildWorkerRequestWithTransfers(
    request: TBrowserPageOpsWorkerRequest,
    options: IBuildWorkerRequestWithTransfersOptions = {},
) {
    const toTransferableRequestData = async (data: Uint8Array) => {
        if (!options.preserveInputOwnership) {
            return toTransferableUint8Array(data);
        }
        const copy = new Uint8Array(data.byteLength);
        for (let offset = 0; offset < data.byteLength; offset += WORKER_INPUT_COPY_CHUNK_BYTES) {
            if (options.signal?.aborted) {
                throw abortErrorFromSignal(options.signal);
            }
            copy.set(data.subarray(offset, offset + WORKER_INPUT_COPY_CHUNK_BYTES), offset);
            await yieldToBrowser();
        }
        return copy;
    };
    const transfer: Transferable[] = [];
    if (
        request.type === 'readViewerData' ||
        request.type === 'readPageDisplayList' ||
        request.type === 'decodePageImage' ||
        request.type === 'ocrTextVisibility'
    ) {
        return { request: { ...request, viewerSourceId: getViewerSourceId(request.payload.source) }, transfer };
    }
    // Blobs are posted by reference; the engine reads them by range.
    if (
        request.type === 'textBoxAppearance' ||
        request.type === 'pageStructure' ||
        ('source' in request.payload && request.payload.source instanceof Blob)
    ) {
        return {
            request,
            transfer,
        };
    }

    if (request.type === 'appendAdmission') {
        if (request.payload.source instanceof Uint8Array) {
            const transferableSource = await toTransferableRequestData(request.payload.source);
            transfer.push(transferableSource.buffer);
            return {
                request: {
                    ...request,
                    payload: { source: transferableSource },
                },
                transfer,
            };
        }
        return {
            request,
            transfer,
        };
    }

    const inputData = 'data' in request.payload ? request.payload.data : undefined;
    if (!(inputData instanceof Uint8Array)) {
        return {
            request,
            transfer,
        };
    }
    const transferableData = await toTransferableRequestData(inputData);
    transfer.push(transferableData.buffer);
    return {
        request: {
            ...request,
            payload: {
                ...request.payload,
                data: transferableData,
            },
        },
        transfer,
    };
}

/**
 * A request whose caller holds an abort signal has no deadline: its owner
 * stops it, and stopping it ends the worker. Others get the size-scaled one.
 */
function getEngineDeadlineMs(payload: object, signal: AbortSignal | undefined) {
    if (signal) {
        return undefined;
    }
    let inputBytes = 0;
    for (const value of Object.values(payload)) {
        for (const item of Array.isArray(value) ? value : [value]) {
            if (item instanceof Uint8Array) {
                inputBytes += item.byteLength;
            } else if (item instanceof Blob) {
                inputBytes += item.size;
            }
        }
    }
    return DESKTOP_NATIVE_PAGE_OP_TIMEOUT_MS + Math.ceil(inputBytes / (1024 * 1024)) * ENGINE_DEADLINE_MS_PER_MIB;
}

export function canUseBrowserPageOpsWorker() {
    return canUseBrowserWorker();
}

/**
 * The workers whose engine holds each scan-cleanup session: a source a revision's inspection
 * (`inspectScanCleanupPdf`), raster (`renderScanCleanupRaster`) or decoded MRC layer (`extractMrcDecoded`)
 * parsed under one `sessionId`. Requests of a session prefer its holders, and its `closeSession` reaches
 * every one of them.
 */
const scanCleanupSessionHolders = new Map<string, Set<Worker>>();
const scanCleanupSessionWorkerClients = new WeakMap<Worker, BrowserWorkerClient<IPendingBrowserWorkerRequest>>();

function scanCleanupSessionKey(sessionId: number) {
    return `scan-cleanup-session:${String(sessionId)}`;
}

function recordScanCleanupSessionHolder(sessionKey: string, client: BrowserWorkerClient<IPendingBrowserWorkerRequest>, worker: Worker) {
    let holders = scanCleanupSessionHolders.get(sessionKey);
    if (!holders) {
        holders = new Set();
        scanCleanupSessionHolders.set(sessionKey, holders);
    }
    holders.add(worker);
    scanCleanupSessionWorkerClients.set(worker, client);
}

function removeWorkerFromScanCleanupSessions(worker: Worker) {
    for (const [sessionKey, holders] of scanCleanupSessionHolders) {
        holders.delete(worker);
        if (holders.size === 0) {
            scanCleanupSessionHolders.delete(sessionKey);
        }
    }
}

function createBrowserPageOpsWorkerClient() {
    return new BrowserWorkerClient<IPendingBrowserWorkerRequest>({
        idleTtlMs: BROWSER_PAGE_OPS_WORKER_IDLE_TTL_MS,
        preloadWasmPaths: () => [PDF_PAGE_OPS_WASM_PATH],
        createWorker: () => {
            try {
                // The worker downloads the engine itself, so a download started ahead of an open gives it the network.
                stopPrefetchingBrowserPdfOpenEngines();
                return new Worker(new URL('./browserPageOps.worker.ts', import.meta.url), { type: 'module' });
            } catch (error) {
                throw reportWorkerFailure(new BrowserPageOpsWorkerUnavailableError(getErrorMessage(error)));
            }
        },
        createError: (event) =>
            reportWorkerFailure(
                new BrowserPageOpsWorkerUnavailableError(event.error instanceof Error ? event.error.message : event.message),
            ),
        handleMessage: settleBrowserWorkerResult,
        onWorkerReset: removeWorkerFromScanCleanupSessions,
    });
}

const browserPageOpsWorkerClient = createBrowserPageOpsWorkerClient();
const PAGE_OPS_OWNER_CONCURRENCY = 2;
// Two reusable workers admit isolated and CPU-bound operations; the rest wait their turn.
const pageOpsWorkerOwner = new BrowserWorkerRequestOwner(createBrowserPageOpsWorkerClient, PAGE_OPS_OWNER_CONCURRENCY);

async function runAdmittedPageOperation<TResult>(
    signal: AbortSignal | undefined,
    run: (
        client: BrowserWorkerClient<IPendingBrowserWorkerRequest>,
        requestId: number,
        yieldAdmitted: () => Promise<void>,
    ) => Promise<TResult>,
    affinityKey?: string,
    admissionPriority: TBrowserHeavyWorkerPriority = 'interactive',
    preferWorker?: (worker: Worker) => boolean,
) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
    return runWithBrowserWorkerAdmission(
        {
            category: 'page-ops',
            priority: admissionPriority,
            categoryLimit: PAGE_OPS_OWNER_CONCURRENCY,
            signal,
            createAbortError: () => abortErrorFromSignal(signal!),
        },
        async () => {
            const requestId = pageOpsWorkerOwner.createRequestId();
            const abort = () => pageOpsWorkerOwner.cancel(requestId, abortErrorFromSignal(signal!));
            signal?.addEventListener('abort', abort, { once: true });
            try {
                // An operation aborted or reset during a yield starts no more work.
                return await pageOpsWorkerOwner.run(
                    requestId,
                    (client, isAdmitted) =>
                        run(client, requestId, async () => {
                            await yieldToBrowser();
                            if (signal?.aborted) {
                                throw abortErrorFromSignal(signal);
                            }
                            if (!isAdmitted()) {
                                throw new BrowserWorkerResetError();
                            }
                        }),
                    {
                        ...(affinityKey === undefined ? {} : { affinityKey }),
                        ...(preferWorker === undefined ? {} : { preferWorker }),
                    },
                );
            } finally {
                signal?.removeEventListener('abort', abort);
            }
        },
    );
}

export interface IRunBrowserPageOpsWorkerRequestOptions {
    signal?: AbortSignal;
    dedicated?: boolean;
    /** Aggregate browser worker admission priority; background batch work passes `'batch'`. */
    admissionPriority?: TBrowserHeavyWorkerPriority;
    /** Replaces the default deadline: none with a signal, else size-scaled. */
    timeoutMs?: number;
    /**
     * Refuses the main-thread fallback, which runs as one synchronous task
     * that neither an abort nor a deadline can stop.
     */
    requireWorker?: boolean;
    onEngineIdentity?: (sha256: string) => void;
    // A dedicated request copies its input so the caller keeps it; a caller
    // that reads its input again after a failure transfers it instead.
    transferInput?: boolean;
    /** signal is the unique lifetime of one multi-region render. */
    multiRegion?: boolean;
}

function abortErrorFromSignal(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new Error('Browser page operation request was aborted');
}

/** Internal request options: the job that measures this request locally. */
interface IPageOpsJobOptions extends IRunBrowserPageOpsWorkerRequestOptions {
    job?: WasmJob;
    tileRenderId?: number;
}

async function runBrowserPageOpsWorkerRequestWithClient<K extends TBrowserPageOpsWorkerRequestType>(
    client: BrowserWorkerClient<IPendingBrowserWorkerRequest>,
    requestId: number,
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: Pick<IPageOpsJobOptions, 'signal' | 'timeoutMs' | 'onEngineIdentity' | 'job' | 'tileRenderId'> & {
        preserveInputOwnership?: boolean;
    } = {},
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const request = {
        id: requestId,
        type,
        payload,
        ...(options.tileRenderId ? { tileRenderId: options.tileRenderId } : {}),
        ...(options.onEngineIdentity ? { requireEngineIdentity: true } : {}),
    } as IBrowserPageOpsWorkerRequest<K>;

    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
    const { job } = options;
    job?.end('queueMs');
    const worker = client.getWorker();

    const deadlineMs = options.timeoutMs ?? getEngineDeadlineMs(payload, options.signal);
    return new Promise<IBrowserPageOpsWorkerResultMap[K]>((resolve, reject) => {
        let removeAbortListener: () => void = () => undefined;
        let settled = false;
        const finish = () => {
            if (settled) {
                return false;
            }
            settled = true;
            removeAbortListener();
            return true;
        };
        const rejectRequest = (error: Error) => {
            if (finish()) {
                reject(error);
            }
        };
        client.registerPendingRequest(
            request.id,
            {
                requestType: type,
                onEngineIdentity: options.onEngineIdentity,
                job,
                resolveData: (value) => {
                    if (settled) {
                        return false;
                    }
                    const decoded = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], value, { abortEarly: true });
                    if (!decoded.success) {
                        return false;
                    }
                    if (
                        type === 'readViewerData' &&
                        !isBrowserPageOpsWasmFailure(decoded.output) &&
                        !isMatchingPdfViewerDataResult(
                            (payload as IBrowserPageOpsWorkerRequestMap['readViewerData']).query,
                            decoded.output as TPdfViewerData,
                        )
                    ) {
                        return false;
                    }
                    finish();
                    resolve(decoded.output as IBrowserPageOpsWorkerResultMap[K]);
                    return true;
                },
                reject: (error) => rejectRequest(reportWorkerFailure(error)),
            },
            () => {
                job?.markFailure('timeout');
                return reportWorkerFailure(
                    new BrowserPageOpsWorkerUnavailableError(
                        `Browser page operation worker request timed out after ${String(deadlineMs)}ms`,
                    ),
                );
            },
            deadlineMs,
        );

        let postedToWorker = false;
        if (options.signal) {
            const handleAbort = () =>
                client.cancelPendingRequest(request.id, abortErrorFromSignal(options.signal!), {
                    resetWorker: postedToWorker,
                });
            options.signal.addEventListener('abort', handleAbort, { once: true });
            removeAbortListener = () => options.signal?.removeEventListener('abort', handleAbort);
            if (options.signal.aborted) {
                handleAbort();
                return;
            }
        }

        void buildWorkerRequestWithTransfers(request, options)
            .then((workerRequest) => {
                if (!settled) {
                    postedToWorker = true;
                    worker.postMessage(workerRequest.request, workerRequest.transfer);
                }
            })
            .catch((error: unknown) => {
                if (settled) {
                    return;
                }
                client.cancelPendingRequest(request.id, reportWorkerFailure(error instanceof Error ? error : new Error(String(error))));
            });
    });
}

function isCpuPageOperation(type: TBrowserPageOpsWorkerRequestType) {
    return (
        type === 'textBoxAppearance' ||
        type === 'decrypt' ||
        type === 'printLayout' ||
        type === 'printAppearances' ||
        type === 'readPageSizes' ||
        type === 'readPageCropStatuses' ||
        type === 'readPageDisplayList' ||
        type === 'decodePageImage' ||
        type === 'readViewerData' ||
        type === 'appendAdmission' ||
        type === 'repairPageTree' ||
        type === 'ocrTextVisibility' ||
        type === 'classifyPageImages' ||
        type === 'inspectPdfOptimize' ||
        type === 'sha256SourceFile' ||
        type === 'inspectScanCleanupPdf' ||
        type === 'splitPages' ||
        type === 'splitPagesFile' ||
        type === 'overlayTextFile' ||
        type === 'renderScanCleanupRaster' ||
        type === 'extractMrcLayer' ||
        type === 'extractMrcDecoded' ||
        type === 'overlayText' ||
        type === 'recompressImages' ||
        type === 'replacePageImages'
    );
}

type TBrowserPageOpsWorkerRequestPair = {
    [K in TBrowserPageOpsWorkerRequestType]: { type: K; payload: IBrowserPageOpsWorkerRequestMap[K] };
}[TBrowserPageOpsWorkerRequestType];

function dispatchBrowserPageOpsWithoutWorker(
    request: TBrowserPageOpsWorkerRequestPair,
    yieldAdmitted: () => Promise<void>,
    observeIdentity?: TObserveWasmIdentity,
) {
    switch (request.type) {
        case 'textBoxAppearance':
            throw new BrowserPageOpsWorkerUnavailableError('Text appearance generation requires a worker');
        // Host-file writers and range-backed display-list/image reads need a worker for synchronous range I/O.
        case 'pageStructure':
        case 'printAppearances':
        case 'printLayoutFile':
        case 'recompressImages':
        case 'replacePageImages':
        case 'splitPagesFile':
        case 'overlayTextFile':
        case 'readPageDisplayList':
        case 'decodePageImage':
        case 'readViewerData':
            throw new BrowserPageOpsWorkerUnavailableError(`The browser page operation ${request.type} requires a worker`);
        case 'decrypt':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'printLayout':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'repairPageTree':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'splitPages':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'renderScanCleanupRaster':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'extractMrcLayer':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'extractMrcDecoded':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'overlayText':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'readPageSizes':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'readPageCropStatuses':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'appendAdmission':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'ocrTextVisibility':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'classifyPageImages':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'inspectPdfOptimize':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'sha256SourceFile':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'inspectScanCleanupPdf':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'getPageGeometry':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'parseAnnotations':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'readCatalog':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        case 'conformance':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, yieldAdmitted, observeIdentity);
        default:
            return assertNever(request);
    }
}

async function runBrowserPageOpsWithoutWorker<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    yieldAdmitted: () => Promise<void>,
    { requireWorker = false, onEngineIdentity }: Pick<IRunBrowserPageOpsWorkerRequestOptions, 'requireWorker' | 'onEngineIdentity'>,
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    if (type === 'textBoxAppearance') {
        throw new BrowserPageOpsWorkerUnavailableError('Text appearance generation requires a worker');
    }
    if (requireWorker) {
        throw new BrowserPageOpsWorkerUnavailableError(`The browser page operation ${type} requires a worker`);
    }
    // Without a worker the engine runs on this thread as one long task, with
    // the same request ceiling as the worker.
    const identity = createWasmIdentityObserver(onEngineIdentity !== undefined);
    const result = await dispatchBrowserPageOpsWithoutWorker(
        { type, payload } as TBrowserPageOpsWorkerRequestPair,
        yieldAdmitted,
        identity.observe,
    );
    await yieldAdmitted();
    const digest = identity.finish(result);
    if (digest !== undefined) {
        onEngineIdentity?.(digest);
    }
    return result as IBrowserPageOpsWorkerResultMap[K];
}

function closeScanCleanupSessionHolders(
    closeSessionKey: string,
    payload: IBrowserPageOpsWorkerRequestMap['inspectScanCleanupPdf'],
    options: IPageOpsJobOptions,
): Promise<IBrowserPageOpsWorkerResultMap['inspectScanCleanupPdf']> {
    const { signal } = options;
    if (signal?.aborted) {
        return Promise.reject(abortErrorFromSignal(signal));
    }
    const holders = scanCleanupSessionHolders.get(closeSessionKey);
    scanCleanupSessionHolders.delete(closeSessionKey);
    const targetWorkers = holders ? [...holders] : [];
    if (targetWorkers.length === 0) {
        return Promise.resolve({ pageCount: 0, pages: [] });
    }
    // Close already-idle holders first so we do not stall behind a busy unrelated operation.
    targetWorkers.sort((left, right) => {
        const leftIdle = scanCleanupSessionWorkerClients.get(left)?.idle ? 0 : 1;
        const rightIdle = scanCleanupSessionWorkerClients.get(right)?.idle ? 0 : 1;
        return leftIdle - rightIdle;
    });
    return runWithBrowserWorkerAdmission(
        {
            category: 'page-ops',
            priority: options.admissionPriority ?? 'interactive',
            categoryLimit: PAGE_OPS_OWNER_CONCURRENCY,
            signal,
            createAbortError: () => abortErrorFromSignal(signal!),
        },
        async () => {
            let firstError: unknown;
            let hasError = false;
            let lastResult: IBrowserPageOpsWorkerResultMap['inspectScanCleanupPdf'] = { pageCount: 0, pages: [] };
            for (const targetWorker of targetWorkers) {
                if (signal?.aborted) {
                    throw abortErrorFromSignal(signal);
                }
                const targetClient = scanCleanupSessionWorkerClients.get(targetWorker);
                if (!targetClient || targetClient.getCurrentWorker() !== targetWorker) {
                    continue;
                }
                const requestId = pageOpsWorkerOwner.createRequestId();
                const abort = () => pageOpsWorkerOwner.cancel(requestId, abortErrorFromSignal(signal!));
                signal?.addEventListener('abort', abort, { once: true });
                try {
                    lastResult = await pageOpsWorkerOwner.run(
                        requestId,
                        async (client, isAdmitted) => {
                            await yieldToBrowser();
                            if (signal?.aborted) {
                                throw abortErrorFromSignal(signal);
                            }
                            if (!isAdmitted()) {
                                throw new BrowserWorkerResetError();
                            }
                            if (client.getCurrentWorker() !== targetWorker) {
                                return { pageCount: 0, pages: [] };
                            }
                            if (client.affinityKey === closeSessionKey) {
                                client.affinityKey = null;
                            }
                            return runBrowserPageOpsWorkerRequestWithClient(client, requestId, 'inspectScanCleanupPdf', payload, {
                                ...options,
                                preserveInputOwnership: !options.transferInput,
                            });
                        },
                        { targetClient },
                    );
                } catch (error) {
                    if (signal?.aborted) {
                        throw error;
                    }
                    if (!hasError) {
                        firstError = error;
                        hasError = true;
                    }
                } finally {
                    signal?.removeEventListener('abort', abort);
                }
            }
            if (hasError) {
                throw firstError;
            }
            return lastResult;
        },
    );
}

// Blob identity survives only on this side of structured clone. Reuse the
// first request's id for the same source on the same worker during this render.
const tileRenders = new WeakMap<AbortSignal, { source: Blob; worker: Worker; id: number; release: () => void }>();

function bindTileRender(signal: AbortSignal, source: Blob, client: BrowserWorkerClient<IPendingBrowserWorkerRequest>, requestId: number) {
    const current = tileRenders.get(signal);
    const worker = client.getWorker();
    if (current?.source === source && current.worker === worker) {
        return current.id;
    }
    current?.release();
    const release = () => {
        signal.removeEventListener('abort', release);
        tileRenders.delete(signal);
        if (client.getCurrentWorker() === worker) {
            client.postControlMessage({ type: 'releaseTileRender', id: requestId });
        }
    };
    tileRenders.set(signal, { source, worker, id: requestId, release });
    signal.addEventListener('abort', release, { once: true });
    return requestId;
}

function runAdmittedBrowserPageOpsWorkerRequest<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: IPageOpsJobOptions,
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const { signal } = options;
    const inspectPayload =
        type === 'inspectScanCleanupPdf' ? (payload as IBrowserPageOpsWorkerRequestMap['inspectScanCleanupPdf']) : undefined;
    if (inspectPayload?.closeSession !== undefined) {
        return closeScanCleanupSessionHolders(scanCleanupSessionKey(inspectPayload.closeSession), inspectPayload, options) as Promise<
            IBrowserPageOpsWorkerResultMap[K]
        >;
    }
    const sessionId =
        inspectPayload?.sessionId ??
        (type === 'renderScanCleanupRaster' || type === 'extractMrcDecoded'
            ? (payload as IBrowserPageOpsWorkerRequestMap['renderScanCleanupRaster' | 'extractMrcDecoded']).sessionId
            : undefined);
    const openSessionKey = sessionId === undefined ? undefined : scanCleanupSessionKey(sessionId);
    const tileSignal = type === 'decodePageImage' && options.multiRegion ? signal : undefined;
    const preferredTileWorker = tileSignal && tileRenders.get(tileSignal)?.worker;
    const preferWorker = preferredTileWorker
        ? (worker: Worker) => worker === preferredTileWorker
        : openSessionKey === undefined
          ? undefined
          : (worker: Worker) => {
                const holders = scanCleanupSessionHolders.get(openSessionKey);
                return holders !== undefined && holders.has(worker);
            };
    const isViewerRead =
        type === 'readViewerData' ||
        type === 'readPageDisplayList' ||
        type === 'decodePageImage' ||
        (type === 'ocrTextVisibility' && (payload as IBrowserPageOpsWorkerRequestMap['ocrTextVisibility']).evbOcrTextOnly === true);
    // Prefer a warm worker across tab switches without waiting behind it.
    // Small devices continue to favor one worker for sequential requests.
    const affinityKey =
        isViewerRead &&
        'source' in payload &&
        payload.source instanceof Blob &&
        wasmMemoryHighWaterBytes() === WASM_MEMORY_HIGH_WATER_HIGH_BYTES
            ? `viewer:${getViewerSourceId(payload.source)}`
            : openSessionKey;
    return runAdmittedPageOperation(
        signal,
        async (client, requestId, yieldAdmitted) => {
            if (isCpuPageOperation(type)) {
                // Worker startup and the ownership-preserving copy must not extend
                // the input event's task. Viewer reads pass a lightweight Blob
                // reference and skip the double macrotask stall.
                if (!isViewerRead) {
                    await yieldAdmitted();
                }
                try {
                    client.getWorker();
                } catch (error) {
                    if (!(error instanceof BrowserPageOpsWorkerUnavailableError)) {
                        throw error;
                    }
                    return runBrowserPageOpsWithoutWorker(type, payload, yieldAdmitted, options);
                }
                if (!isViewerRead) {
                    await yieldAdmitted();
                }
            }
            if (openSessionKey !== undefined) {
                recordScanCleanupSessionHolder(openSessionKey, client, client.getWorker());
            }
            if (tileSignal) {
                const { source, request } = payload as IBrowserPageOpsWorkerRequestMap['decodePageImage'];
                if (!('resource' in request)) {
                    options.tileRenderId = bindTileRender(tileSignal, source, client, requestId);
                }
            }
            return runBrowserPageOpsWorkerRequestWithClient(client, requestId, type, payload, {
                ...options,
                preserveInputOwnership: !options.transferInput,
            });
        },
        affinityKey,
        options.admissionPriority ?? 'interactive',
        preferWorker,
    );
}

export function runBrowserPageOpsWorkerRequest<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: IRunBrowserPageOpsWorkerRequestOptions = {},
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const job = new WasmJob('page-ops', 'browser');
    job.begin('queueMs');
    const pending = runBrowserPageOpsJob(type, payload, { ...options, job });
    void pending.then(
        (data) => job.finish(job.didTrap ? 'trap' : isBrowserPageOpsWasmFailure(data) ? 'native-error' : 'ok'),
        (error: unknown) => job.finish(job.failureOutcome(options.signal?.aborted || isAbortError(error) ? 'canceled' : 'worker-exit')),
    );
    return pending;
}

async function runBrowserPageOpsJob<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: IPageOpsJobOptions,
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const admissionPriority = options.admissionPriority ?? 'interactive';
    if (isCpuPageOperation(type)) {
        if (canUseBrowserPageOpsWorker()) {
            return runAdmittedBrowserPageOpsWorkerRequest(type, payload, options);
        }
        return runAdmittedPageOperation(
            options.signal,
            (_client, _requestId, yieldAdmitted) => runBrowserPageOpsWithoutWorker(type, payload, yieldAdmitted, options),
            undefined,
            admissionPriority,
        );
    }
    if (options.dedicated) {
        return runAdmittedBrowserPageOpsWorkerRequest(type, payload, options);
    }

    return runWithBrowserWorkerAdmission(
        {
            category: 'page-ops',
            priority: admissionPriority,
            signal: options.signal,
            createAbortError: () => abortErrorFromSignal(options.signal!),
        },
        () =>
            runBrowserPageOpsWorkerRequestWithClient(
                browserPageOpsWorkerClient,
                browserPageOpsWorkerClient.createRequestId(),
                type,
                payload,
                options,
            ),
    );
}
