import type {
    IBrowserPageOpsWorkerRequest,
    IBrowserPageOpsWorkerRequestMap,
    IBrowserPageOpsWorkerResultMap,
    TBrowserPageOpsWorkerRequest,
    TBrowserPageOpsWorkerRequestType,
} from '@contracts/browserPageOpsWorker';
import {BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS, EVICT_BROWSER_PAGE_OPS_DOCUMENT_MESSAGE_TYPE} from '@contracts/browserPageOpsWorker';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {PDF_PAGE_OPS_WASM_PATH} from '@app/platform/browser/pdfPageEngine';
import {stopPrefetchingBrowserPdfOpenEngines} from '@app/platform/browser-api/warmBrowserPdfOpenEngines';
import {settleBrowserWorkerResult} from '@app/platform/browser-api/settleBrowserWorkerResult';
import type {IPendingBrowserWorkerRequest} from '@app/platform/browser-api/settleBrowserWorkerResult';
import {
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    BrowserWorkerResetError,
    canUseBrowserWorker,
} from '@app/platform/browser-api/browserWorkerClient';
import {runWithBrowserWorkerAdmission, type TBrowserHeavyWorkerPriority} from '@app/platform/browser-api/browserWorkerAdmission';
import {BrowserPageOpsWorkerUnavailableError} from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';
import {onBrowserWorkingCopyClose} from '@app/platform/browser-api/browserWorkingCopyClose';
import {getErrorMessage} from '@app/utils/error';
import {captureRendererFailure} from '@app/utils/failureReporter';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';
import {evictCachedBrowserPageOpsDocument, tryRunBrowserPageOpsWithWasm} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import * as v from 'valibot';

const BROWSER_PAGE_OPS_WORKER_IDLE_TTL_MS = 15_000;
// Desktop gives its native page tools two minutes (qpdf, native crop and
// mutation saves). The browser engine is that tool built for one wasm32
// thread and cannot report progress, and its parse time grows with its input,
// so a request nobody can cancel waits that long plus a second per MiB.
const DESKTOP_NATIVE_PAGE_OP_TIMEOUT_MS = 2 * 60 * 1000;
const ENGINE_DEADLINE_MS_PER_MIB = 1000;
const WORKER_INPUT_COPY_CHUNK_BYTES = 512 * 1024;

export {BrowserPageOpsWorkerUnavailableError} from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';

function reportWorkerFailure(error: Error & {failure?: FailureReceipt}) {
    if (error.failure) {
        return error;
    }

    const receipt = captureRendererFailure({
        code: 'RENDERER_PDF_PAGE_OPERATION_FAILED',
        local: {
            source: 'browser-page-ops-worker-parent',
            message: error.message,
            cause: error,
        },
    });
    Object.defineProperty(error, 'failure', {
        configurable: true,
        value: receipt,
    });
    return error;
}

interface IBuildWorkerRequestWithTransfersOptions {
    preserveInputOwnership?: boolean;
    signal?: AbortSignal;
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
    // Blobs are posted by reference; the engine reads them by range or caches the parsed Document.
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

    if (request.type === 'replacePageImages') {
        // The base and every attachment get their own buffer, so a caller's
        // base survives and no backing buffer is transferred twice.
        const transferredBuffers = new Set<ArrayBuffer>();
        const ownBuffer = async (source: Uint8Array) => {
            let data = await toTransferableRequestData(source);
            if (transferredBuffers.has(data.buffer)) {
                data = data.slice();
            }
            transferredBuffers.add(data.buffer);
            transfer.push(data.buffer);
            return data;
        };
        const data = await ownBuffer(request.payload.data);
        const replacementPdfs: Uint8Array[] = [];
        for (const replacement of request.payload.replacementPdfs) {
            replacementPdfs.push(await ownBuffer(replacement));
        }
        return {
            request: {
                ...request,
                payload: {
                    ...request.payload,
                    data,
                    replacementPdfs,
                },
            },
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
                    payload: {source: transferableSource},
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

const inspectSessionHolders = new Map<string, Set<Worker>>();
const inspectWorkerClients = new WeakMap<Worker, BrowserWorkerClient<IPendingBrowserWorkerRequest>>();

function recordInspectSessionHolder(sessionKey: string, client: BrowserWorkerClient<IPendingBrowserWorkerRequest>, worker: Worker) {
    let holders = inspectSessionHolders.get(sessionKey);
    if (!holders) {
        holders = new Set();
        inspectSessionHolders.set(sessionKey, holders);
    }
    holders.add(worker);
    inspectWorkerClients.set(worker, client);
}

function removeWorkerFromInspectSessions(worker: Worker) {
    for (const [sessionKey, holders] of inspectSessionHolders) {
        holders.delete(worker);
        if (holders.size === 0) {
            inspectSessionHolders.delete(sessionKey);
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
                return new Worker(new URL('./browserPageOps.worker.ts', import.meta.url), {type: 'module'});
            } catch (error) {
                throw reportWorkerFailure(new BrowserPageOpsWorkerUnavailableError(getErrorMessage(error)));
            }
        },
        createError: (event) =>
            reportWorkerFailure(
                new BrowserPageOpsWorkerUnavailableError(event.error instanceof Error ? event.error.message : event.message),
            ),
        handleMessage: settleBrowserWorkerResult,
        onWorkerReset: removeWorkerFromInspectSessions,
    });
}

const browserPageOpsWorkerClient = createBrowserPageOpsWorkerClient();
const PAGE_OPS_OWNER_CONCURRENCY = 2;
// Two reusable workers admit isolated and CPU-bound operations; the rest wait their turn.
const pageOpsWorkerOwner = new BrowserWorkerRequestOwner(createBrowserPageOpsWorkerClient, PAGE_OPS_OWNER_CONCURRENCY);

/**
 * Evicts any parsed PDF `Document` cached inside active page-ops workers whose
 * cache key starts with `keyPrefix` (or all cached documents when omitted).
 */
export function evictBrowserPageOpsDocumentCache(keyPrefix?: string) {
    const message = {
        type: EVICT_BROWSER_PAGE_OPS_DOCUMENT_MESSAGE_TYPE,
        ...(keyPrefix === undefined ? {} : {keyPrefix}),
    };
    browserPageOpsWorkerClient.postControlMessage(message);
    pageOpsWorkerOwner.postToActiveWorkers(message, keyPrefix);
    evictCachedBrowserPageOpsDocument(keyPrefix);
}

onBrowserWorkingCopyClose((ref) => {
    evictBrowserPageOpsDocumentCache(`${ref}\u0000`);
});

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
            signal?.addEventListener('abort', abort, {once: true});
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
                        ...(affinityKey === undefined ? {} : {affinityKey}),
                        ...(preferWorker === undefined ? {} : {preferWorker}),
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
}

function abortErrorFromSignal(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new Error('Browser page operation request was aborted');
}

async function runBrowserPageOpsWorkerRequestWithClient<K extends TBrowserPageOpsWorkerRequestType>(
    client: BrowserWorkerClient<IPendingBrowserWorkerRequest>,
    requestId: number,
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: Pick<IRunBrowserPageOpsWorkerRequestOptions, 'signal' | 'timeoutMs' | 'onEngineIdentity'> & {
        preserveInputOwnership?: boolean;
    } = {},
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const request = {
        id: requestId,
        type,
        payload,
    } as IBrowserPageOpsWorkerRequest<K>;

    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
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
                resolveData: (value) => {
                    if (settled) {
                        return false;
                    }
                    const decoded = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], value, {abortEarly: true});
                    if (!decoded.success) {
                        return false;
                    }
                    finish();
                    resolve(decoded.output as IBrowserPageOpsWorkerResultMap[K]);
                    return true;
                },
                reject: (error) => rejectRequest(reportWorkerFailure(error)),
            },
            () =>
                reportWorkerFailure(
                    new BrowserPageOpsWorkerUnavailableError(
                        `Browser page operation worker request timed out after ${String(deadlineMs)}ms`,
                    ),
                ),
            deadlineMs,
        );

        if (options.signal) {
            const handleAbort = () => client.cancelPendingRequest(request.id, abortErrorFromSignal(options.signal!), {resetWorker: true});
            options.signal.addEventListener('abort', handleAbort, {once: true});
            removeAbortListener = () => options.signal?.removeEventListener('abort', handleAbort);
            if (options.signal.aborted) {
                handleAbort();
                return;
            }
        }

        void buildWorkerRequestWithTransfers(request, options)
            .then((workerRequest) => {
                if (!settled) {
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
        type === 'appendAdmission' ||
        type === 'repairPageTree' ||
        type === 'ocrTextVisibility' ||
        type === 'classifyPageImages' ||
        type === 'inspectPdfOptimize' ||
        type === 'sha256SourceFile' ||
        type === 'inspectScanCleanupPdf' ||
        type === 'splitPages' ||
        type === 'renderScanCleanupRaster' ||
        type === 'overlayText' ||
        type === 'recompressImages' ||
        type === 'replacePageImages'
    );
}

async function runBrowserPageOpsWithoutWorker<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    yieldAdmitted: () => Promise<void>,
    requireWorker = false,
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    if (type === 'textBoxAppearance') {
        throw new BrowserPageOpsWorkerUnavailableError('Text appearance generation requires a worker');
    }
    // Host-file writers read their files synchronously, which only a worker can.
    if (requireWorker || type === 'pageStructure' || type === 'printAppearances') {
        throw new BrowserPageOpsWorkerUnavailableError(`The browser page operation ${type} requires a worker`);
    }
    // Without a worker the engine runs on this thread as one long task, with
    // the same request ceiling as the worker.
    const result = await tryRunBrowserPageOpsWithWasm(
        type as Exclude<K, 'pageStructure' | 'printAppearances'>,
        payload as never,
        yieldAdmitted,
    );
    await yieldAdmitted();
    return result as IBrowserPageOpsWorkerResultMap[K];
}

function closeInspectSessionHolders(
    closeSessionKey: string,
    payload: IBrowserPageOpsWorkerRequestMap['inspectScanCleanupPdf'],
    options: IRunBrowserPageOpsWorkerRequestOptions,
): Promise<IBrowserPageOpsWorkerResultMap['inspectScanCleanupPdf']> {
    const {signal} = options;
    if (signal?.aborted) {
        return Promise.reject(abortErrorFromSignal(signal));
    }
    const holders = inspectSessionHolders.get(closeSessionKey);
    inspectSessionHolders.delete(closeSessionKey);
    const targetWorkers = holders ? [...holders] : [];
    if (targetWorkers.length === 0) {
        return Promise.resolve({pageCount: 0, pages: []});
    }
    // Close already-idle holders first so we do not stall behind a busy unrelated operation.
    targetWorkers.sort((left, right) => {
        const leftIdle = inspectWorkerClients.get(left)?.idle ? 0 : 1;
        const rightIdle = inspectWorkerClients.get(right)?.idle ? 0 : 1;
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
            let lastResult: IBrowserPageOpsWorkerResultMap['inspectScanCleanupPdf'] = {pageCount: 0, pages: []};
            for (const targetWorker of targetWorkers) {
                if (signal?.aborted) {
                    throw abortErrorFromSignal(signal);
                }
                const targetClient = inspectWorkerClients.get(targetWorker);
                if (!targetClient || targetClient.getCurrentWorker() !== targetWorker) {
                    continue;
                }
                const requestId = pageOpsWorkerOwner.createRequestId();
                const abort = () => pageOpsWorkerOwner.cancel(requestId, abortErrorFromSignal(signal!));
                signal?.addEventListener('abort', abort, {once: true});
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
                                return {pageCount: 0, pages: []};
                            }
                            if (client.affinityKey === closeSessionKey) {
                                client.affinityKey = null;
                            }
                            return runBrowserPageOpsWorkerRequestWithClient(client, requestId, 'inspectScanCleanupPdf', payload, {
                                ...options,
                                preserveInputOwnership: !options.transferInput,
                            });
                        },
                        {targetClient},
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

function runAdmittedBrowserPageOpsWorkerRequest<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: IRunBrowserPageOpsWorkerRequestOptions,
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const {signal} = options;
    const inspectPayload =
        type === 'inspectScanCleanupPdf' ? (payload as IBrowserPageOpsWorkerRequestMap['inspectScanCleanupPdf']) : undefined;
    const closeSessionKey =
        inspectPayload?.closeSession === undefined ? undefined : `scan-cleanup-inspect:${String(inspectPayload.closeSession)}`;
    if (closeSessionKey !== undefined && inspectPayload !== undefined) {
        return closeInspectSessionHolders(closeSessionKey, inspectPayload, options) as Promise<IBrowserPageOpsWorkerResultMap[K]>;
    }
    const openSessionKey = inspectPayload?.sessionId === undefined ? undefined : `scan-cleanup-inspect:${String(inspectPayload.sessionId)}`;
    const affinityKey =
        type === 'renderScanCleanupRaster'
            ? (payload as IBrowserPageOpsWorkerRequestMap['renderScanCleanupRaster']).cacheKey
            : openSessionKey;
    const preferWorker =
        openSessionKey === undefined
            ? undefined
            : (worker: Worker) => {
                  const holders = inspectSessionHolders.get(openSessionKey);
                  return holders !== undefined && holders.has(worker);
              };
    return runAdmittedPageOperation(
        signal,
        async (client, requestId, yieldAdmitted) => {
            if (isCpuPageOperation(type)) {
                // Worker startup and the ownership-preserving copy must not extend
                // the input event's task. Use the same scheduler as the fallback.
                await yieldAdmitted();
                try {
                    client.getWorker();
                } catch (error) {
                    if (!(error instanceof BrowserPageOpsWorkerUnavailableError)) {
                        throw error;
                    }
                    return runBrowserPageOpsWithoutWorker(type, payload, yieldAdmitted, options.requireWorker);
                }
                await yieldAdmitted();
            }
            if (openSessionKey !== undefined) {
                recordInspectSessionHolder(openSessionKey, client, client.getWorker());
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

export async function runBrowserPageOpsWorkerRequest<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: IRunBrowserPageOpsWorkerRequestOptions = {},
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const admissionPriority = options.admissionPriority ?? 'interactive';
    if (isCpuPageOperation(type)) {
        if (canUseBrowserPageOpsWorker()) {
            return runAdmittedBrowserPageOpsWorkerRequest(type, payload, options);
        }
        return runAdmittedPageOperation(
            options.signal,
            (_client, _requestId, yieldAdmitted) => runBrowserPageOpsWithoutWorker(type, payload, yieldAdmitted, options.requireWorker),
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
