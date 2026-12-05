import type {
    IBrowserPdfCombineFileInput,
    IBrowserPdfCombineInput,
    IBrowserPdfCombineWorkerRequest,
    IBrowserPdfCombineWorkerRequestMap,
    IBrowserPdfCombineWorkerResultMap,
    TBrowserPdfCombineWorkerRequest,
    TBrowserPdfCombineWorkerRequestType,
} from '@contracts/browserPdfCombineWorker';
import {BROWSER_PDF_COMBINE_WORKER_RESULT_SCHEMAS, parseBrowserPdfCombineProgressMessage} from '@contracts/browserPdfCombineWorker';
import {isAbortError} from '@contracts/isAbortError';
import {isNativeErrorEnvelope} from '@contracts/nativeErrors';
import {isPdfCombineOutputTooLargeError} from '@contracts/pdfCombineOutputPolicy';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {settleBrowserWorkerResult} from '@app/platform/browser-api/settleBrowserWorkerResult';
import type {IPendingBrowserWorkerRequest} from '@app/platform/browser-api/settleBrowserWorkerResult';
import {
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    canUseBrowserWorker,
    resolveBrowserPageLanes,
} from '@app/platform/browser-api/browserWorkerClient';
import {PDF_IMAGE_COMBINE_WASM_PATH} from '@app/platform/browser-api/tryCombineImageInputsWithWasm';
import {PDF_IMAGE_COMBINE_HOST_WASM_PATH} from '@app/platform/browser-api/browserPdfImageCombineHost';
import {getErrorMessage} from '@app/utils/error';
import {captureRendererFailure} from '@app/utils/failureReporter';
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import * as v from 'valibot';

const BROWSER_PDF_COMBINE_WORKER_IDLE_TTL_MS = 15_000;
// Desktop's native image combiner gets five minutes. The browser build runs
// it on one wasm32 thread, so a combine nobody can cancel waits that long plus
// a second per MiB of input; one with an abort signal has no deadline, since
// canceling it ends the worker.
const DESKTOP_NATIVE_IMAGE_COMBINE_TIMEOUT_MS = 5 * 60 * 1000;
const ENGINE_DEADLINE_MS_PER_MIB = 1000;

function getCombineInputBytes(payload: IBrowserPdfCombineWorkerRequestMap[TBrowserPdfCombineWorkerRequestType]) {
    if ('output' in payload) {
        return payload.inputs.reduce((total, input) => total + input.blob.size, 0);
    }
    const specInputs = payload.wasmImagePreprocessing?.pageSpecs?.flatMap((spec) => [spec.image, spec.background, spec.mask]) ?? [];
    return [...payload.inputs, ...specInputs].reduce((total, input) => total + (input?.data.byteLength ?? 0), 0);
}

function getCombineDeadlineMs(
    payload: IBrowserPdfCombineWorkerRequestMap[TBrowserPdfCombineWorkerRequestType],
    signal: AbortSignal | undefined,
) {
    if (signal) {
        return undefined;
    }
    return DESKTOP_NATIVE_IMAGE_COMBINE_TIMEOUT_MS + Math.ceil(getCombineInputBytes(payload) / (1024 * 1024)) * ENGINE_DEADLINE_MS_PER_MIB;
}

/** A pending request, which a file-backed combine also reports page progress to. */
interface IPendingBrowserPdfCombineRequest extends IPendingBrowserWorkerRequest {
    onProgress?: ((processed: number, total: number) => void) | undefined;
}

export class BrowserPdfCombineWorkerUnavailableError extends Error {
    public constructor(message: string) {
        super(message);
        this.name = 'BrowserPdfCombineWorkerUnavailableError';
    }
}

interface IBrowserPdfCombineWorkerFailure extends Error {
    failure?: FailureReceipt;
}

function getWorkerFailureReceipt(error: unknown) {
    if (!(error instanceof Error)) {
        return undefined;
    }
    return (error as IBrowserPdfCombineWorkerFailure).failure;
}

function isExpectedWorkerFailure(error: Error) {
    return (
        isAbortError(error) ||
        isPdfCombineOutputTooLargeError(error) ||
        error.message === 'ERR_BROWSER_PDF_COMBINE_WASM_UNAVAILABLE' ||
        error.message === 'ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_INPUT'
    );
}

function reportWorkerFailure(error: Error) {
    if (isExpectedWorkerFailure(error)) {
        return error;
    }
    const existingReceipt = getWorkerFailureReceipt(error);
    if (existingReceipt) {
        return error;
    }

    const receipt = captureRendererFailure({
        code: 'RENDERER_PDF_COMBINE_OPERATION_FAILED',
        local: {
            source: 'browser-pdf-combine-worker-parent',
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

function buildWorkerRequestWithTransfers(request: TBrowserPdfCombineWorkerRequest) {
    // File inputs are Blobs, which reach the worker by reference.
    if (request.type === 'combineImageFiles') {
        return {request, transfer: []};
    }
    const transfer: Transferable[] = [];
    const transferredBuffers = new Set<ArrayBuffer>();
    const cloneInput = (input: IBrowserPdfCombineInput) => {
        let data = toTransferableUint8Array(input.data);
        if (transferredBuffers.has(data.buffer)) {
            data = data.slice();
        }
        transferredBuffers.add(data.buffer);
        const cloned = {
            ...input,
            data,
        };
        transfer.push(cloned.data.buffer);
        return cloned;
    };
    const inputs = request.payload.inputs.map((input) => ({...cloneInput(input)}));
    const preprocessing = request.payload.wasmImagePreprocessing;
    const wasmImagePreprocessing = preprocessing?.pageSpecs
        ? {
              ...preprocessing,
              pageSpecs: preprocessing.pageSpecs.map((spec) => ({
                  ...spec,
                  ...(spec.image ? {image: cloneInput(spec.image)} : {}),
                  ...(spec.background ? {background: cloneInput(spec.background)} : {}),
                  ...(spec.mask ? {mask: cloneInput(spec.mask)} : {}),
              })),
          }
        : preprocessing;

    return {
        request: {
            ...request,
            payload: {
                ...request.payload,
                inputs,
                ...(wasmImagePreprocessing ? {wasmImagePreprocessing} : {}),
            },
        },
        transfer,
    };
}

export function canUseBrowserPdfCombineWorker() {
    return canUseBrowserWorker();
}

function createBrowserPdfCombineWorkerClient() {
    return new BrowserWorkerClient<IPendingBrowserPdfCombineRequest>({
        idleTtlMs: BROWSER_PDF_COMBINE_WORKER_IDLE_TTL_MS,
        preloadWasmPaths: () => [PDF_IMAGE_COMBINE_WASM_PATH, PDF_IMAGE_COMBINE_HOST_WASM_PATH],
        createWorker: () => {
            try {
                return new Worker(new URL('./browserPdfCombine.worker.ts', import.meta.url), {type: 'module'});
            } catch (error) {
                throw reportWorkerFailure(new BrowserPdfCombineWorkerUnavailableError(getErrorMessage(error)));
            }
        },
        createError: (event) =>
            reportWorkerFailure(
                new BrowserPdfCombineWorkerUnavailableError(event.error instanceof Error ? getErrorMessage(event.error) : event.message),
            ),
        handleMessage: (pendingRequests, response, onSettled) => {
            const progress = parseBrowserPdfCombineProgressMessage(response);
            if (progress !== null) {
                pendingRequests.get(progress.id)?.onProgress?.(progress.processed, progress.total);
                return;
            }
            settleBrowserWorkerResult(pendingRequests, response, onSettled, isNativeErrorEnvelope);
        },
    });
}

let owner: BrowserWorkerRequestOwner<IPendingBrowserPdfCombineRequest> | null = null;

/**
 * A combine engine per page lane: the engine is single-threaded WASM, so a
 * job's pages combine at once only on separate workers. Each worker starts
 * when a request first needs it and ends when it idles.
 */
function getOwner() {
    owner ??= new BrowserWorkerRequestOwner(createBrowserPdfCombineWorkerClient, resolveBrowserPageLanes().producerConcurrency);
    return owner;
}

export async function runBrowserPdfCombineWorkerRequest<K extends TBrowserPdfCombineWorkerRequestType>(
    type: K,
    payload: IBrowserPdfCombineWorkerRequestMap[K],
    signal?: AbortSignal,
    options: {
        timeoutMs?: number;
        /** Receives the digest of the engine module the worker combined with. */
        onEngineIdentity?: (sha256: string) => void;
        /** Receives a file-backed combine's page progress. */
        onProgress?: (processed: number, total: number) => void;
    } = {},
): Promise<IBrowserPdfCombineWorkerResultMap[K]> {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new DOMException('PDF combine was canceled.', 'AbortError');
    }
    const browserPdfCombineWorkerOwner = getOwner();
    const request: IBrowserPdfCombineWorkerRequest<K> = {
        id: browserPdfCombineWorkerOwner.createRequestId(),
        type,
        payload,
    } as IBrowserPdfCombineWorkerRequest<K>;

    const abort = () =>
        browserPdfCombineWorkerOwner.cancel(
            request.id,
            signal?.reason instanceof Error ? signal.reason : new DOMException('PDF combine was canceled.', 'AbortError'),
        );
    signal?.addEventListener('abort', abort, {once: true});
    const deadlineMs = options.timeoutMs ?? getCombineDeadlineMs(payload, signal);
    try {
        return await browserPdfCombineWorkerOwner.run(request.id, (client) => {
            const worker = client.getWorker();
            return new Promise<IBrowserPdfCombineWorkerResultMap[K]>((resolve, reject) => {
                client.registerPendingRequest(
                    request.id,
                    {
                        requestType: type,
                        ...(options.onEngineIdentity === undefined ? {} : {onEngineIdentity: options.onEngineIdentity}),
                        ...(options.onProgress === undefined ? {} : {onProgress: options.onProgress}),
                        resolveData: (value) => {
                            const result = v.safeParse(BROWSER_PDF_COMBINE_WORKER_RESULT_SCHEMAS[type], {data: value}, {abortEarly: true});
                            if (!result.success) {
                                return false;
                            }
                            // The schema indexed by `type` parses exactly `K`'s result.
                            resolve(result.output as IBrowserPdfCombineWorkerResultMap[K]);
                            return true;
                        },
                        // A caller that aborted names its own reason; that is not a combine failure.
                        reject: (error) => {
                            // A file-backed failure can mean close itself failed. End that writer before store cleanup.
                            if (type === 'combineImageFiles' && client.getCurrentWorker() === worker) {
                                client.resetWorker();
                            }
                            reject(signal?.aborted ? error : reportWorkerFailure(error));
                        },
                    },
                    () =>
                        reportWorkerFailure(
                            new BrowserPdfCombineWorkerUnavailableError(
                                `Browser PDF combine worker request timed out after ${String(deadlineMs)}ms`,
                            ),
                        ),
                    deadlineMs,
                );
                try {
                    const workerRequest = buildWorkerRequestWithTransfers(request);
                    worker.postMessage(workerRequest.request, workerRequest.transfer);
                } catch (error) {
                    client.cancelPendingRequest(request.id, reportWorkerFailure(error instanceof Error ? error : new Error(String(error))));
                }
            });
        });
    } finally {
        signal?.removeEventListener('abort', abort);
    }
}

export function cloneCombineWorkerInput(fileName: string, data: Uint8Array): IBrowserPdfCombineInput {
    return {
        fileName,
        data: toTransferableUint8Array(data),
    };
}

/**
 * Combines stored images into a PDF written into the store file at `output` (`opfsFileHandle`), which the caller
 * owns and no other context opens until this settles. Inputs are read by range where they are stored, so their
 * total and the output may pass what one wasm32 request holds. `unavailable` means this browser cannot run the
 * file-backed engine and the caller combines in memory instead. After cancellation the caller must prove
 * that the browser released the worker's access handle before touching the file.
 */
export async function combineBrowserImageFilesIntoStoreFile(
    inputs: IBrowserPdfCombineFileInput[],
    output: string,
    options: {signal?: AbortSignal; onProgress?: (processed: number, total: number) => void; timeoutMs?: number} = {},
) {
    const result = await runBrowserPdfCombineWorkerRequest('combineImageFiles', {inputs, output}, options.signal, {
        ...(options.onProgress === undefined ? {} : {onProgress: options.onProgress}),
        ...(options.timeoutMs === undefined ? {} : {timeoutMs: options.timeoutMs}),
    });
    return result.data;
}
