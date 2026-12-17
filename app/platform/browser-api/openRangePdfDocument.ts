import { createPdfEngineDocument } from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfEngineDocument';
import {
    createRangePdfAbortError,
    isAbortLikeError,
    parseRangePdfWorkerToMainMessage,
    RANGE_PDF_TILE_REQUEST_SCHEMA,
    requireWasmJspiApi,
    type TRangePdfMainToWorkerMessage,
    type TRangePdfWorkerToMainMessage,
} from '@app/platform/browser-api/rangePdfProtocol';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { handlePrecompiledWasmModuleMessage, postPrecompiledWasmModules } from '@app/platform/browser/loadWasmWithDeadline';
import { PDF_PAGE_OPS_WASM_PATH } from '@app/platform/browser/pdfPageEngine';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import type { IPdfDocument } from '@app/types/pdfDocument';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { getErrorMessage } from '@app/utils/error';
import type { TPdfPageImageResult, TPdfPageTileRequest } from '@contracts/pdfPageImage';
import {
    isMatchingPdfViewerDataResult,
    PDF_VIEWER_QUERY_SCHEMA,
    type TPdfViewerData,
    type TPdfViewerQuery,
} from '@contracts/pdfViewerData';
import * as v from 'valibot';

const PDF_TILE_WASM_PATH = browserWasmPath('evb-pdf-tile.wasm');

function hasControlCharacter(value: string): boolean {
    for (let index = 0; index < value.length; index += 1) {
        const code = value.charCodeAt(index);
        if (code <= 0x1f || code === 0x7f) {
            return true;
        }
    }
    return false;
}

export interface IOpenRangePdfDocumentOptions {
    length: number;
    readRange: (offset: number, length: number, signal: AbortSignal) => Promise<Uint8Array>;
    maxRangeBytes: number;
    signal: AbortSignal;
    workerUrl?: string | undefined;
}

type TQueuedOperation =
    | {
          kind: 'query';
          id: number;
          query: TPdfViewerQuery;
          resolve: (value: TPdfViewerData) => void;
          reject: (error: Error) => void;
          cancelled: boolean;
      }
    | {
          kind: 'tile';
          id: number;
          request: TPdfPageTileRequest;
          signal: AbortSignal;
          onAbort: () => void;
          resolve: (value: TPdfPageImageResult) => void;
          reject: (error: Error) => void;
          cancelled: boolean;
      }
    | {
          kind: 'cleanup';
          id: number;
          pageNumber?: number;
          resolve: () => void;
          reject: (error: Error) => void;
          cancelled: boolean;
      };

interface IActiveRangeFlight {
    readonly rangeId: number;
    readonly opId: number;
    readonly controller: AbortController;
}

function assertPositiveSafeInteger(value: number, label: string) {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw new RangeError(`${label} must be a positive safe integer`);
    }
}

function resolveValidatedWorkerUrl(workerUrl: string | undefined): URL | null {
    if (workerUrl === undefined) {
        return null;
    }
    if (typeof workerUrl !== 'string' || workerUrl.length === 0 || hasControlCharacter(workerUrl)) {
        throw new RangeError('Invalid range PDF worker URL');
    }
    const baseHref = globalThis.location?.href ?? import.meta.url;
    const resolved = new URL(workerUrl, baseHref);
    const currentOrigin = globalThis.location?.origin;
    if (typeof currentOrigin === 'string' && currentOrigin.length > 0 && currentOrigin !== 'null' && resolved.origin !== currentOrigin) {
        throw new RangeError('Range PDF worker URL must stay same-origin');
    }
    return resolved;
}

/**
 * Opens a range-backed PDF document in a dedicated module Worker using WebAssembly JSPI
 * (`WebAssembly.Suspending` / `WebAssembly.promising`) over `evb-pdf-page-ops.wasm` (op 54/55)
 * and `evb-pdf-tile.wasm`. Never reads the whole file or blocks the renderer UI thread.
 */
export async function openRangePdfDocument(options: IOpenRangePdfDocumentOptions): Promise<IPdfDocument> {
    options.signal.throwIfAborted();
    assertPositiveSafeInteger(options.length, 'PDF length');
    assertPositiveSafeInteger(options.maxRangeBytes, 'PDF maxRangeBytes');
    if (typeof options.readRange !== 'function') {
        throw new TypeError('PDF readRange must be a function');
    }
    const resolvedWorkerUrl = resolveValidatedWorkerUrl(options.workerUrl);
    requireWasmJspiApi();
    if (typeof Worker !== 'function') {
        throw new Error('Range-backed PDF loading requires dedicated Web Workers');
    }

    const controller = new AbortController();
    const { signal: lifetimeSignal } = controller;
    let terminated = false;
    let nextOperationId = 1;
    let activeOp: TQueuedOperation | null = null;
    let activeRange: IActiveRangeFlight | null = null;
    const pendingQueue: TQueuedOperation[] = [];

    const worker =
        resolvedWorkerUrl !== null
            ? new Worker(resolvedWorkerUrl, { type: 'module' })
            : new Worker(new URL('./rangePdf.worker.ts', import.meta.url), { type: 'module' });

    function postToWorker(message: TRangePdfMainToWorkerMessage, transfer?: Transferable[]) {
        if (terminated) {
            return;
        }
        if (transfer && transfer.length > 0) {
            worker.postMessage(message, transfer);
        } else {
            worker.postMessage(message);
        }
    }

    function detachTileAbort(op: TQueuedOperation) {
        if (op.kind === 'tile') {
            op.signal.removeEventListener('abort', op.onAbort);
        }
    }

    function teardown(reason?: unknown) {
        if (terminated) {
            return;
        }
        terminated = true;
        const abortError = createRangePdfAbortError(reason);

        options.signal.removeEventListener('abort', onParentAbort);
        lifetimeSignal.removeEventListener('abort', onLifetimeAbort);
        worker.removeEventListener('message', onWorkerMessage);
        worker.removeEventListener('error', onWorkerError);
        worker.removeEventListener('messageerror', onWorkerMessageError);

        if (!lifetimeSignal.aborted) {
            controller.abort(abortError);
        }

        const inflightRange = activeRange;
        activeRange = null;
        if (inflightRange !== null && !inflightRange.controller.signal.aborted) {
            inflightRange.controller.abort(abortError);
        }

        const current = activeOp;
        activeOp = null;
        if (current !== null) {
            detachTileAbort(current);
            if (!current.cancelled) {
                current.cancelled = true;
                current.reject(abortError);
            }
        }

        while (pendingQueue.length > 0) {
            const queued = pendingQueue.shift()!;
            detachTileAbort(queued);
            if (!queued.cancelled) {
                queued.cancelled = true;
                queued.reject(abortError);
            }
        }

        try {
            worker.terminate();
        } catch {
            // Worker may already be terminated.
        }
    }

    function failFatal(error: Error) {
        teardown(error);
    }

    function onParentAbort() {
        teardown(options.signal.reason);
    }

    function onLifetimeAbort() {
        teardown(lifetimeSignal.reason);
    }

    function pumpQueue() {
        if (terminated || activeOp !== null) {
            return;
        }
        while (pendingQueue.length > 0) {
            const next = pendingQueue.shift()!;
            if (next.cancelled) {
                detachTileAbort(next);
                continue;
            }
            activeOp = next;
            try {
                if (next.kind === 'query') {
                    postToWorker({ type: 'query', id: next.id, query: next.query });
                } else if (next.kind === 'tile') {
                    postToWorker({ type: 'tile', id: next.id, request: next.request });
                } else {
                    postToWorker({
                        type: 'cleanup',
                        id: next.id,
                        ...(next.pageNumber === undefined ? {} : { pageNumber: next.pageNumber }),
                    });
                }
            } catch (error) {
                failFatal(error instanceof Error ? error : new Error(getErrorMessage(error), { cause: error }));
            }
            return;
        }
    }

    async function handleRangeRequest(message: Extract<TRangePdfWorkerToMainMessage, { type: 'range-request' }>) {
        if (terminated) {
            return;
        }
        if (
            activeOp === null ||
            activeRange !== null ||
            message.length > options.maxRangeBytes ||
            message.offset + message.length > options.length
        ) {
            failFatal(new Error('Range PDF worker sent an invalid or concurrent range request'));
            return;
        }

        const rangeController = new AbortController();
        const flight: IActiveRangeFlight = {
            rangeId: message.rangeId,
            opId: activeOp.id,
            controller: rangeController,
        };
        activeRange = flight;

        if (activeOp.cancelled) {
            activeRange = null;
            postToWorker({
                type: 'range-result',
                rangeId: message.rangeId,
                ok: false,
                aborted: true,
                error: 'The operation was canceled',
            });
            return;
        }

        try {
            const bytes = await options.readRange(message.offset, message.length, rangeController.signal);
            if (activeRange === flight) {
                activeRange = null;
            }
            if (terminated) {
                return;
            }
            if (rangeController.signal.aborted) {
                postToWorker({
                    type: 'range-result',
                    rangeId: message.rangeId,
                    ok: false,
                    aborted: true,
                    error: getErrorMessage(rangeController.signal.reason) || 'The operation was canceled',
                });
                return;
            }
            if (!(bytes instanceof Uint8Array) || bytes.byteLength !== message.length) {
                postToWorker({
                    type: 'range-result',
                    rangeId: message.rangeId,
                    ok: false,
                    aborted: false,
                    error: 'Range reader returned unexpected byte length',
                });
                return;
            }
            const transferable = toTransferableUint8Array(bytes);
            postToWorker(
                {
                    type: 'range-result',
                    rangeId: message.rangeId,
                    ok: true,
                    data: transferable,
                },
                [transferable.buffer],
            );
        } catch (error) {
            if (activeRange === flight) {
                activeRange = null;
            }
            if (terminated) {
                return;
            }
            const aborted = rangeController.signal.aborted || isAbortLikeError(error);
            postToWorker({
                type: 'range-result',
                rangeId: message.rangeId,
                ok: false,
                aborted,
                error: getErrorMessage(error) || 'Range read failed',
            });
        }
    }

    function onWorkerMessage(event: MessageEvent<unknown>) {
        if (terminated) {
            return;
        }
        if (handlePrecompiledWasmModuleMessage(event.data)) {
            return;
        }
        const message = parseRangePdfWorkerToMainMessage(event.data);
        if (message === null) {
            failFatal(new Error('Range PDF worker sent an invalid protocol message'));
            return;
        }
        if (message.type === 'range-request') {
            void handleRangeRequest(message);
            return;
        }
        if (message.type === 'query-result') {
            if (activeOp === null || activeOp.kind !== 'query' || activeOp.id !== message.id) {
                failFatal(new Error('Range PDF worker sent an unexpected query reply'));
                return;
            }
            const op = activeOp;
            activeOp = null;
            if (!op.cancelled) {
                if (!message.ok) {
                    op.reject(message.aborted ? createRangePdfAbortError(message.error) : new Error(message.error));
                } else if (!isMatchingPdfViewerDataResult(op.query, message.data)) {
                    op.reject(new Error('Range PDF worker returned mismatched viewer data'));
                } else {
                    op.resolve(message.data);
                }
            }
            pumpQueue();
            return;
        }
        if (message.type === 'tile-result') {
            if (activeOp === null || activeOp.kind !== 'tile' || activeOp.id !== message.id) {
                failFatal(new Error('Range PDF worker sent an unexpected tile reply'));
                return;
            }
            const op = activeOp;
            activeOp = null;
            detachTileAbort(op);
            if (!op.cancelled) {
                if (!message.ok) {
                    op.reject(message.aborted ? createRangePdfAbortError(message.error) : new Error(message.error));
                } else if (message.pixels.byteLength !== op.request.width * op.request.height * 4) {
                    op.reject(new Error('Range PDF worker returned incomplete tile pixels'));
                } else {
                    op.resolve({ pixels: message.pixels });
                }
            }
            pumpQueue();
            return;
        }
        if (activeOp === null || activeOp.kind !== 'cleanup' || activeOp.id !== message.id) {
            failFatal(new Error('Range PDF worker sent an unexpected cleanup reply'));
            return;
        }
        const op = activeOp;
        activeOp = null;
        if (!op.cancelled) {
            op.resolve();
        }
        pumpQueue();
    }

    function onWorkerError(event: ErrorEvent) {
        failFatal(new Error(event.message || 'Range PDF worker failed'));
    }

    function onWorkerMessageError() {
        failFatal(new Error('Range PDF worker message deserialization failed'));
    }

    options.signal.addEventListener('abort', onParentAbort, { once: true });
    lifetimeSignal.addEventListener('abort', onLifetimeAbort, { once: true });
    worker.addEventListener('message', onWorkerMessage);
    worker.addEventListener('error', onWorkerError);
    worker.addEventListener('messageerror', onWorkerMessageError);

    function read(query: TPdfViewerQuery): Promise<TPdfViewerData> {
        if (terminated || lifetimeSignal.aborted) {
            return Promise.reject(createRangePdfAbortError(lifetimeSignal.reason));
        }
        const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, query, { abortEarly: true });
        if (!parsedQuery.success) {
            return Promise.reject(new RangeError('Invalid PDF viewer query'));
        }
        const id = nextOperationId;
        nextOperationId += 1;
        return new Promise<TPdfViewerData>((resolve, reject) => {
            pendingQueue.push({
                kind: 'query',
                id,
                query: parsedQuery.output,
                resolve,
                reject,
                cancelled: false,
            });
            pumpQueue();
        });
    }

    function readTile(request: TPdfPageTileRequest, tileSignal: AbortSignal): Promise<TPdfPageImageResult> {
        if (terminated || lifetimeSignal.aborted) {
            return Promise.reject(createRangePdfAbortError(lifetimeSignal.reason));
        }
        if (tileSignal.aborted) {
            return Promise.reject(createRangePdfAbortError(tileSignal.reason));
        }
        const parsedRequest = v.safeParse(RANGE_PDF_TILE_REQUEST_SCHEMA, request, { abortEarly: true });
        if (!parsedRequest.success) {
            return Promise.reject(new RangeError('Invalid PDF page tile request'));
        }
        const id = nextOperationId;
        nextOperationId += 1;
        return new Promise<TPdfPageImageResult>((resolve, reject) => {
            const op: Extract<TQueuedOperation, { kind: 'tile' }> = {
                kind: 'tile',
                id,
                request: parsedRequest.output,
                signal: tileSignal,
                onAbort: () => {
                    if (op.cancelled) {
                        return;
                    }
                    op.cancelled = true;
                    detachTileAbort(op);
                    const abortError = createRangePdfAbortError(tileSignal.reason);
                    const queuedIndex = pendingQueue.indexOf(op);
                    if (queuedIndex !== -1) {
                        pendingQueue.splice(queuedIndex, 1);
                    } else if (activeOp === op) {
                        postToWorker({ type: 'cancel', id: op.id });
                        if (activeRange !== null && activeRange.opId === op.id && !activeRange.controller.signal.aborted) {
                            activeRange.controller.abort(abortError);
                        }
                    }
                    reject(abortError);
                },
                resolve,
                reject,
                cancelled: false,
            };
            tileSignal.addEventListener('abort', op.onAbort, { once: true });
            pendingQueue.push(op);
            pumpQueue();
        });
    }

    function runCleanup(pageNumber?: number): Promise<void> {
        if (terminated || lifetimeSignal.aborted) {
            return Promise.resolve();
        }
        const id = nextOperationId;
        nextOperationId += 1;
        return new Promise<void>((resolve, reject) => {
            pendingQueue.push({
                kind: 'cleanup',
                id,
                ...(pageNumber === undefined ? {} : { pageNumber }),
                resolve,
                reject,
                cancelled: false,
            });
            pumpQueue();
        });
    }

    try {
        postPrecompiledWasmModules(worker, [PDF_PAGE_OPS_WASM_PATH, PDF_TILE_WASM_PATH]);
        postToWorker({
            type: 'init',
            length: options.length,
            maxRangeBytes: options.maxRangeBytes,
        });

        const info = await awaitWithAbort(read({ kind: 'document' }), lifetimeSignal);
        lifetimeSignal.throwIfAborted();
        if (info.kind !== 'document') {
            throw new Error('Cannot read the PDF page tree');
        }

        const baseDocument = createPdfEngineDocument({
            info,
            controller,
            read,
            readTile,
            onPageCleanup(pageNumber) {
                // Ordered after the last tile. Teardown can supersede this release.
                void runCleanup(pageNumber).catch(() => undefined);
            },
        });

        return {
            numPages: baseDocument.numPages,
            get destroyed() {
                return Boolean(baseDocument.destroyed);
            },
            loadingTask: baseDocument.loadingTask,
            getPage: baseDocument.getPage,
            getPageLabels: baseDocument.getPageLabels,
            ...(baseDocument.getPageLabelRanges ? { getPageLabelRanges: baseDocument.getPageLabelRanges } : {}),
            getDestination: baseDocument.getDestination,
            getPageIndex: baseDocument.getPageIndex,
            async cleanup() {
                await baseDocument.cleanup();
                if (!terminated && !lifetimeSignal.aborted) {
                    await runCleanup().catch(() => undefined);
                }
            },
        };
    } catch (error) {
        teardown(error);
        throw error;
    }
}
