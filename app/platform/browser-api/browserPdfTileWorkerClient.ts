import type { TBrowserPdfTileWorkerMessage } from '@app/platform/browser-api/browserPdfTile.worker';
import { BrowserPageOpsWorkerUnavailableError } from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';
import {
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    resolveInteractiveWorkerPoolSize,
} from '@app/platform/browser-api/browserWorkerClient';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { getErrorMessage } from '@app/utils/error';
import { assertNever } from '@contracts/assertNever';
import { NATIVE_ERROR_CODES, type TNativeErrorCode } from '@contracts/nativeErrors';
import type { TPdfPageTileRequest } from '@contracts/pdfPageImage';
import * as v from 'valibot';

const TILE_WORKER_IDLE_TTL_MS = 15_000;

const TILE_WORKER_REPLY_SCHEMA = v.variant('status', [
    v.strictObject({
        requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
        status: v.literal('ok'),
        pixels: v.instance(Uint8Array),
        retained: v.boolean(),
    }),
    v.strictObject({
        requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
        status: v.literal('miss'),
    }),
    v.strictObject({
        requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
        status: v.literal('failed'),
        code: v.picklist(NATIVE_ERROR_CODES),
        message: v.string(),
    }),
]);

export type TBrowserPdfTileWorkerOutcome =
    | { status: 'ok'; pixels: Uint8Array; retained: boolean }
    | { status: 'miss' }
    | { status: 'failed'; error: { code: TNativeErrorCode; message: string } };

interface IPendingTileWorkerRequest {
    resolve: (result: TBrowserPdfTileWorkerOutcome) => void;
    reject: (error: Error) => void;
    timeoutTimer?: ReturnType<typeof setTimeout> | null;
}

export interface IRenderPdfPageTileInWorkerOptions {
    slice?: Blob | undefined;
    retain?: { key: string; id?: number | undefined } | undefined;
    signal?: AbortSignal | undefined;
}

let tileWorkerOwner: BrowserWorkerRequestOwner<IPendingTileWorkerRequest> | null = null;

function createAbortError(reason: unknown): Error {
    if (reason instanceof Error) {
        return reason;
    }
    return new DOMException(typeof reason === 'string' && reason.length > 0 ? reason : 'The operation was aborted', 'AbortError');
}

function getTileWorkerOwner() {
    if (!tileWorkerOwner) {
        tileWorkerOwner = new BrowserWorkerRequestOwner<IPendingTileWorkerRequest>(
            () =>
                new BrowserWorkerClient<IPendingTileWorkerRequest>({
                    createWorker: () =>
                        new Worker(new URL('./browserPdfTile.worker.ts', import.meta.url), {
                            type: 'module',
                            name: 'PDF page tile',
                        }),
                    preloadWasmPaths: () => [browserWasmPath('evb-pdf-tile.wasm')],
                    idleTtlMs: TILE_WORKER_IDLE_TTL_MS,
                    handleMessage: (pendingRequests, response, scheduleIdleWorkerTermination) => {
                        const parsed = v.safeParse(TILE_WORKER_REPLY_SCHEMA, response, { abortEarly: true });
                        if (!parsed.success) {
                            return;
                        }
                        const pending = pendingRequests.get(parsed.output.requestId);
                        if (!pending) {
                            return;
                        }
                        pendingRequests.delete(parsed.output.requestId);
                        if (pending.timeoutTimer !== undefined && pending.timeoutTimer !== null) {
                            clearTimeout(pending.timeoutTimer);
                            pending.timeoutTimer = null;
                        }
                        scheduleIdleWorkerTermination();
                        switch (parsed.output.status) {
                            case 'ok':
                                pending.resolve({
                                    status: 'ok',
                                    pixels: parsed.output.pixels,
                                    retained: parsed.output.retained,
                                });
                                return;
                            case 'miss':
                                pending.resolve({ status: 'miss' });
                                return;
                            case 'failed':
                                pending.resolve({
                                    status: 'failed',
                                    error: {
                                        code: parsed.output.code,
                                        message: parsed.output.message,
                                    },
                                });
                                return;
                            default:
                                return assertNever(parsed.output);
                        }
                    },
                    createError: (event) =>
                        new BrowserPageOpsWorkerUnavailableError(event.message || 'The browser PDF tile worker stopped'),
                }),
            resolveInteractiveWorkerPoolSize(3),
        );
    }
    return tileWorkerOwner;
}

export function releasePdfPageTileWorkerSession(id?: number) {
    if (!tileWorkerOwner) {
        return;
    }
    const message: TBrowserPdfTileWorkerMessage = id === undefined ? { type: 'release' } : { type: 'release', id };
    tileWorkerOwner.postToActiveWorkers(message);
}

export async function renderPdfPageTileInWorker(
    request: TPdfPageTileRequest,
    options: IRenderPdfPageTileInWorkerOptions = {},
): Promise<TBrowserPdfTileWorkerOutcome> {
    options.signal?.throwIfAborted();
    const owner = getTileWorkerOwner();
    const requestId = owner.createRequestId();
    const onAbort = () => {
        owner.cancel(requestId, createAbortError(options.signal?.reason));
    };
    options.signal?.addEventListener('abort', onAbort, { once: true });
    try {
        return await owner.run(
            requestId,
            (client, isAdmitted) => {
                if (!isAdmitted() || options.signal?.aborted) {
                    return Promise.reject(createAbortError(options.signal?.reason));
                }
                let worker: Worker;
                try {
                    worker = client.getWorker();
                } catch (error) {
                    return Promise.reject(
                        error instanceof BrowserPageOpsWorkerUnavailableError
                            ? error
                            : new BrowserPageOpsWorkerUnavailableError(
                                  `Could not start the browser PDF tile worker: ${getErrorMessage(error)}`,
                              ),
                    );
                }
                const retain = options.retain
                    ? {
                          key: options.retain.key,
                          ...(options.retain.id === undefined ? {} : { id: options.retain.id }),
                      }
                    : undefined;
                const message: TBrowserPdfTileWorkerMessage = {
                    type: 'render',
                    requestId,
                    request,
                    ...(options.slice === undefined ? {} : { slice: options.slice }),
                    ...(retain === undefined ? {} : { retain }),
                };
                return new Promise<TBrowserPdfTileWorkerOutcome>((resolve, reject) => {
                    client.registerPendingRequest(
                        requestId,
                        { resolve, reject },
                        () => new BrowserPageOpsWorkerUnavailableError('The browser PDF tile worker timed out'),
                    );
                    try {
                        worker.postMessage(message);
                    } catch (error) {
                        client.cancelPendingRequest(
                            requestId,
                            new BrowserPageOpsWorkerUnavailableError(
                                `Could not post to the browser PDF tile worker: ${getErrorMessage(error)}`,
                            ),
                            { resetWorker: true },
                        );
                    }
                });
            },
            options.retain ? { affinityKey: options.retain.key } : {},
        );
    } finally {
        options.signal?.removeEventListener('abort', onAbort);
    }
}
