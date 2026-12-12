import { canUseBrowserWorker } from '@app/platform/browser-api/browserWorkerClient';
import { BROWSER_RASTER_IO_WASM_PATH } from '@app/platform/browser-api/browserRasterIoWasm';
import {
    BROWSER_TIFF_STAGE_COPY_CHUNK_BYTES,
    BROWSER_TIFF_STAGE_ROOT_DIR,
    BrowserTiffPageBudgetError,
    BrowserTiffSinglePageLimitError,
    BrowserTiffStageCloseError,
    DEFAULT_BROWSER_TIFF_PAGE_WORKSPACE_BUDGET_BYTES,
    removeOpfsTiffStageSession,
    type ISeekableOpfsDirectoryHandle,
    type IStagedTiffPageInput,
    type IStagedTiffPart,
} from '@app/platform/browser-api/browserTiffStage';
import type { TBrowserTiffExportWorkerRequest, TBrowserTiffExportWorkerResponse } from '@app/platform/browser-api/browserTiffExport.worker';
import type { IBrowserOutputSink } from '@app/platform/browser-api/browserFilePickerAdapter';
import { handlePrecompiledWasmModuleMessage, postPrecompiledWasmModules } from '@app/platform/browser/loadWasmWithDeadline';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { resolveBrowserEstimatedMemoryGiB } from '@app/utils/performanceProfile';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import { getErrorMessage } from '@app/utils/error';

export interface IBrowserTiffStageClient {
    readonly sessionId: string;
    appendPage(page: IStagedTiffPageInput): Promise<{ completedPart: IStagedTiffPart | null }>;
    finish(): Promise<{ completedPart: IStagedTiffPart | null }>;
    copyStagedPartToSink(fileName: string, sink: IBrowserOutputSink, signal?: AbortSignal): Promise<number>;
    removePart(fileName: string): Promise<void>;
    dispose(): Promise<void>;
}

export interface IOpenBrowserTiffStageClientOptions {
    signal?: AbortSignal;
    maxPartByteLength?: number;
    maxPageWorkspaceBytes?: number;
}

function createSessionId() {
    if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
        return `session-${crypto.randomUUID()}`;
    }
    return `session-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

function resolveDefaultPageWorkspaceBudgetBytes() {
    const quarterMem = Math.floor((resolveBrowserEstimatedMemoryGiB() * 1024 ** 3) / 4);
    return Math.max(32 * 1024 * 1024, Math.min(DEFAULT_BROWSER_TIFF_PAGE_WORKSPACE_BUDGET_BYTES, quarterMem));
}

function abortError(signal?: AbortSignal) {
    if (signal?.reason instanceof Error) {
        return signal.reason;
    }
    return new DOMException('Multi-page TIFF export was canceled.', 'AbortError');
}

function deserializeWorkerError(response: Extract<TBrowserTiffExportWorkerResponse, { ok: false }>): Error {
    if (response.errorCode === 'tiff-page-workspace-budget-exceeded') {
        const error = new BrowserTiffPageBudgetError(1, 1);
        error.message = response.error;
        return error;
    }
    if (response.errorCode === 'tiff-single-page-classic-limit') {
        return new BrowserTiffSinglePageLimitError();
    }
    if (response.errorCode === 'tiff-stage-close-failed') {
        return new BrowserTiffStageCloseError(new Error(response.error));
    }
    if (response.errorName === 'QuotaExceededError') {
        return new DOMException(response.error, 'QuotaExceededError');
    }
    if (response.errorName === 'AbortError') {
        return new DOMException(response.error, 'AbortError');
    }
    const error = new Error(response.error);
    if (response.errorName) {
        error.name = response.errorName;
    }
    return error;
}

/**
 * Copies a finalized OPFS staged TIFF part into an output sink in bounded
 * 1 MiB chunks without holding the full file in memory.
 */
export async function copyOpfsStagedTiffPartToSink(
    rootDirectory: ISeekableOpfsDirectoryHandle,
    sessionId: string,
    fileName: string,
    sink: IBrowserOutputSink,
    signal?: AbortSignal,
): Promise<number> {
    signal?.throwIfAborted();
    const stageRoot = await rootDirectory.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR, { create: false });
    const sessionDir = await stageRoot.getDirectoryHandle(sessionId, { create: false });
    const fileHandle = await sessionDir.getFileHandle(fileName, { create: false });
    const file = await fileHandle.getFile();
    const totalSize = file.size;

    for (let offset = 0; offset < totalSize; offset += BROWSER_TIFF_STAGE_COPY_CHUNK_BYTES) {
        signal?.throwIfAborted();
        const end = Math.min(totalSize, offset + BROWSER_TIFF_STAGE_COPY_CHUNK_BYTES);
        const buffer = await file.slice(offset, end).arrayBuffer();
        signal?.throwIfAborted();
        await sink.write(new Uint8Array(buffer));
        if (offset > 0) {
            await yieldToBrowser();
        }
    }
    signal?.throwIfAborted();
    return totalSize;
}

/**
 * Opens a dedicated worker hosting seekable OPFS Classic Deflate TIFF staging.
 * Returns `null` when the host lacks WebAssembly, dedicated Web Workers,
 * seekable OPFS `FileSystemSyncAccessHandle`, or cannot load `evb-raster-io.wasm`,
 * allowing the caller to fall back cleanly to the forward uncompressed writer.
 */
export async function openBrowserTiffStageClient(
    options: IOpenBrowserTiffStageClientOptions = {},
): Promise<IBrowserTiffStageClient | null> {
    const { signal } = options;
    signal?.throwIfAborted();
    if (
        typeof WebAssembly === 'undefined' ||
        !canUseBrowserWorker() ||
        typeof navigator === 'undefined' ||
        typeof navigator.storage?.getDirectory !== 'function'
    ) {
        return null;
    }

    let worker: Worker;
    try {
        worker = new Worker(new URL('./browserTiffExport.worker.ts', import.meta.url), {
            type: 'module',
            name: 'evb-browser-tiff-export',
        });
    } catch {
        return null;
    }

    const sessionId = createSessionId();
    let nextRequestId = 1;
    let terminated = false;
    let hasCreatedScratch = false;
    let cleanupPromise: Promise<void> | null = null;
    const pending = new Map<
        number,
        {
            resolve: (response: Extract<TBrowserTiffExportWorkerResponse, { ok: true }>) => void;
            reject: (error: Error) => void;
        }
    >();

    const rejectAllPending = (error: Error) => {
        const entries = [...pending.values()];
        pending.clear();
        for (const entry of entries) {
            entry.reject(error);
        }
    };

    const terminateWorker = (error?: Error) => {
        if (terminated) {
            return;
        }
        terminated = true;
        worker.removeEventListener('message', onMessage);
        worker.removeEventListener('error', onError);
        worker.terminate();
        if (error) {
            rejectAllPending(error);
        }
    };

    const onMessage = (event: MessageEvent<unknown>) => {
        if (handlePrecompiledWasmModuleMessage(event.data)) {
            return;
        }
        const response = event.data as TBrowserTiffExportWorkerResponse | null;
        if (!response || typeof response !== 'object' || typeof response.id !== 'number') {
            return;
        }
        const entry = pending.get(response.id);
        if (!entry) {
            return;
        }
        pending.delete(response.id);
        if (response.ok) {
            entry.resolve(response);
        } else {
            entry.reject(deserializeWorkerError(response));
        }
    };

    const onError = (event: ErrorEvent) => {
        const error = new Error(
            event.error instanceof Error ? getErrorMessage(event.error) : event.message || 'TIFF staging worker crashed',
        );
        terminateWorker(error);
    };

    worker.addEventListener('message', onMessage);
    worker.addEventListener('error', onError);
    postPrecompiledWasmModules(worker, [BROWSER_RASTER_IO_WASM_PATH]);

    const send = (
        request:
            | Omit<Extract<TBrowserTiffExportWorkerRequest, { type: 'start' }>, 'id'>
            | Omit<Extract<TBrowserTiffExportWorkerRequest, { type: 'append-page' }>, 'id'>
            | Omit<Extract<TBrowserTiffExportWorkerRequest, { type: 'finish' }>, 'id'>
            | Omit<Extract<TBrowserTiffExportWorkerRequest, { type: 'remove-part' }>, 'id'>
            | Omit<Extract<TBrowserTiffExportWorkerRequest, { type: 'cleanup' }>, 'id'>,
        transfer: Transferable[] = [],
    ) => {
        if (terminated) {
            return Promise.reject(signal?.aborted ? abortError(signal) : new Error('TIFF staging worker has been terminated'));
        }
        const id = nextRequestId++;
        return new Promise<Extract<TBrowserTiffExportWorkerResponse, { ok: true }>>((resolve, reject) => {
            pending.set(id, { resolve, reject });
            try {
                worker.postMessage({ ...request, id }, transfer);
            } catch (error) {
                pending.delete(id);
                reject(error instanceof Error ? error : new Error(String(error)));
            }
        });
    };

    const ensureHostOpfsCleanup = async () => {
        const rootDirectory = (await navigator.storage.getDirectory()) as unknown as ISeekableOpfsDirectoryHandle;
        await removeOpfsTiffStageSession(rootDirectory, sessionId);
    };

    const dispose = () => {
        if (cleanupPromise !== null) {
            return cleanupPromise;
        }
        cleanupPromise = (async () => {
            signal?.removeEventListener('abort', onAbort);
            let closeError: unknown = null;
            if (!terminated) {
                try {
                    await send({ type: 'cleanup' });
                } catch (error) {
                    closeError = error;
                } finally {
                    terminateWorker(new Error('TIFF staging worker disposed'));
                }
            }
            // Always verify K1 OPFS handle release and directory deletion from the
            // host after the worker exits once this session has created scratch
            // (especially after forced termination or a failed sync-handle close).
            if (hasCreatedScratch) {
                try {
                    await ensureHostOpfsCleanup();
                } catch (cleanupError) {
                    if (closeError === null) {
                        closeError = cleanupError;
                    }
                }
            }
            if (closeError !== null) {
                throw closeError;
            }
        })();
        return cleanupPromise;
    };

    const onAbort = () => {
        hasCreatedScratch = true;
        terminateWorker(abortError(signal));
        void dispose().catch(() => undefined);
    };

    if (signal) {
        signal.addEventListener('abort', onAbort, { once: true });
    }

    let started: Extract<TBrowserTiffExportWorkerResponse, { ok: true }>;
    try {
        started = await send({
            type: 'start',
            payload: {
                sessionId,
                ...(options.maxPartByteLength === undefined ? {} : { maxPartByteLength: options.maxPartByteLength }),
                maxPageWorkspaceBytes: options.maxPageWorkspaceBytes ?? resolveDefaultPageWorkspaceBudgetBytes(),
            },
        });
    } catch (error) {
        // Any staging/quota/crash error may have created OPFS scratch before
        // failing; verify cleanup and propagate instead of silently falling back.
        hasCreatedScratch = true;
        await dispose().catch(() => undefined);
        throw error;
    }

    hasCreatedScratch = started.available === true || started.createdScratch === true;
    if (started.available === false) {
        await dispose();
        return null;
    }
    if (started.available !== true) {
        hasCreatedScratch = true;
        await dispose();
        throw new Error('TIFF staging worker returned an invalid start response');
    }

    return {
        sessionId,
        async appendPage(page) {
            signal?.throwIfAborted();
            const transferableRgba = toTransferableUint8Array(page.rgba);
            const response = await send(
                {
                    type: 'append-page',
                    payload: {
                        width: page.width,
                        height: page.height,
                        ...(page.dpiX === undefined ? {} : { dpiX: page.dpiX }),
                        ...(page.dpiY === undefined ? {} : { dpiY: page.dpiY }),
                        rgba: transferableRgba,
                    },
                },
                [transferableRgba.buffer],
            );
            return { completedPart: response.completedPart ?? null };
        },
        async finish() {
            signal?.throwIfAborted();
            const response = await send({ type: 'finish' });
            return { completedPart: response.completedPart ?? null };
        },
        async copyStagedPartToSink(fileName, sink, copySignal) {
            const effectiveSignal = signal && copySignal ? AbortSignal.any([signal, copySignal]) : (copySignal ?? signal);
            const rootDirectory = (await navigator.storage.getDirectory()) as unknown as ISeekableOpfsDirectoryHandle;
            return copyOpfsStagedTiffPartToSink(rootDirectory, sessionId, fileName, sink, effectiveSignal);
        },
        async removePart(fileName) {
            await send({
                type: 'remove-part',
                payload: { fileName },
            });
        },
        dispose,
    };
}
