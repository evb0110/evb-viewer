import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import type {
    IDjvuComponentDirectory,
    IDjvuDocInfo,
    IDjvuOutlineRawItem,
    IDjvuPageInfo,
    IDjvuPageLayerSummary,
    IDjvuPageTextRaw,
    IDjvuRenderedPage,
    IDjvuRenderPageOptions,
} from '@djvu-core/djvuTypes';
import type { TBrowserDjvuWorkerRequest, TBrowserDjvuWorkerResponse } from '@app/platform/browser-api/browserDjvuEngine.worker';
import type { IBrowserDjvuPagePng } from '@app/platform/browser-api/encodeBrowserDjvuPagePng';
import { getErrorMessage } from '@app/utils/error';
import { BROWSER_RASTER_IO_WASM_PATH } from '@app/platform/browser-api/browserRasterIoWasm';
import { postPrecompiledWasmModules, registerPrecompiledWasmModule, resolveWasmUrl } from '@app/platform/browser/loadWasmWithDeadline';
import { isPrecompiledWasmModuleMessage, parsePrecompiledWasmModuleMessage } from '@contracts/precompiledWasmModule';
import { readWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import {
    BROWSER_PARKED_LANE_FLOOR_BYTES,
    BrowserWorkerLaneMemory,
    type BrowserHeavyWorkerAdmission,
    type TBrowserHeavyWorkerPriority,
} from '@app/platform/browser-api/browserWorkerAdmission';
import { rendererHeavyWorkClient, type RendererHeavyWorkClient } from '@app/platform/browser-api/rendererHeavyWork';

export type { IDjvuPageSize } from '@contracts/electronApiDjvu';
export type {
    IDjvuComponentDirectory,
    IDjvuComponentRequest,
    IDjvuDocInfo,
    IDjvuOutlineRawItem,
    IDjvuPageInfo,
    IDjvuPageLayerSummary,
    IDjvuPageTextRaw,
    IDjvuRenderedPage,
    IDjvuRenderPageOptions,
} from '@djvu-core/djvuTypes';

/** Reads a component the DjVu worker asked for by name, as a standalone `AT&T` file. */
export type TDjvuComponentReader = (name: string) => Promise<Uint8Array>;

type TWorkerCommand<T = TBrowserDjvuWorkerRequest> = T extends unknown ? Omit<T, 'id'> : never;

export interface IDjvuWorker {
    readonly worker?: Worker | undefined;
    open(initBytes: ArrayBuffer, hasComponents: boolean): Promise<void>;
    getComponentDirectory(): Promise<IDjvuComponentDirectory | null>;
    getDocInfo(): Promise<IDjvuDocInfo>;
    getPageInfo(pageNumber: number): Promise<IDjvuPageInfo>;
    getPageLayerSummary(pageNumber: number, defaultForegroundSubsample?: number): Promise<IDjvuPageLayerSummary>;
    renderPage(pageNumber: number, options?: IDjvuRenderPageOptions): Promise<IDjvuRenderedPage>;
    renderPageJpeg(
        pageNumber: number,
        targetWidth: number,
        targetHeight: number,
        quality: number,
    ): Promise<{
        bytes: Uint8Array;
        width: number;
        height: number;
    } | null>;
    /** Full-resolution PNG encoded in the worker, or `null` when the caller must encode through Canvas. */
    renderPagePng(pageNumber: number): Promise<IBrowserDjvuPagePng | null>;
    renderMaskPbm(pageNumber: number): Promise<Uint8Array | null>;
    renderBackgroundRgb(pageNumber: number): Promise<{
        width: number;
        height: number;
        rgb: Uint8Array;
    } | null>;
    renderPagePpm(
        pageNumber: number,
        options?: Omit<IDjvuRenderPageOptions, 'pixelFormat'>,
    ): Promise<{
        width: number;
        height: number;
        ppm: Uint8Array;
    } | null>;
    getOutline(): Promise<IDjvuOutlineRawItem[]>;
    getPageNumberByUrl(url: string): Promise<number | null>;
    getPageText(pageNumber: number, options?: { includeZones?: boolean }): Promise<IDjvuPageTextRaw>;
    pageHasText(pageNumber: number): Promise<boolean>;
    getMetadata(): Promise<Record<string, string>>;
    clearCache(): Promise<void>;
    terminate(): void;
}

function createWorkerError(message: string, name?: string) {
    if (name === 'RangeError') {
        return new RangeError(message);
    }
    if (name === 'AbortError') {
        return new DOMException(message, 'AbortError');
    }
    const error = new Error(message);
    if (name) {
        error.name = name;
    }
    return error;
}

export interface IBrowserDjvuWorkerOptions {
    /** Viewing is `interactive`; conversion and export pass `batch`. */
    priority?: TBrowserHeavyWorkerPriority | undefined;
    admission?: BrowserHeavyWorkerAdmission;
    /** Desktop window lease client for retained-decoder residency and pressure reclaim; pass `null` for browser-only refs. */
    desktopLease?: RendererHeavyWorkClient | null;
    /** Reopen a parked browser decoder from the same immutable source snapshot. */
    reopen?: () => { initBytes: ArrayBuffer; hasComponents: boolean };
    /** Invoked after global memory pressure terminates this idle desktop worker so its owner can reopen lazily. */
    onReclaimed?: (() => void) | undefined;
}

const DJVU_WORKER_RECLAIMED_ERROR_MESSAGE = 'DjVu worker was reclaimed under memory pressure';
const terminatedError = () => new DOMException('DjVu worker was terminated', 'AbortError');
const reclaimedError = () => new DOMException(DJVU_WORKER_RECLAIMED_ERROR_MESSAGE, 'AbortError');

export function isDjvuWorkerReclaimedError(error: unknown): boolean {
    return (
        (error instanceof Error || (typeof DOMException !== 'undefined' && error instanceof DOMException)) &&
        error.name === 'AbortError' &&
        error.message === DJVU_WORKER_RECLAIMED_ERROR_MESSAGE
    );
}

/**
 * Creates a DjVu WASM Web Worker client. Each command is admitted by the
 * shared heavy-worker owner in the order it was issued, before it is posted;
 * between commands the lane parks with the most its engine's memory reached,
 * so an open document holds no slot while it is only viewed. An open
 * document stays pinned unless its source supports reopening the same revision.
 * On desktop Electron, worker creation and precompiled module handoff wait
 * until the window broker lease is admitted, and retained idle decoders report
 * residency to the window lease client so global pressure can evict them.
 * Component reads use their own channel and never wait for admission.
 * Terminating the client kills the worker, closes its component channel, and
 * immediately rejects every pending and queued request with `AbortError`.
 */
export function createBrowserDjvuWorker(readComponent?: TDjvuComponentReader, options: IBrowserDjvuWorkerOptions = {}): IDjvuWorker {
    if (typeof Worker === 'undefined') {
        throw new Error('Web Workers are unavailable for DjVu decoding');
    }
    const resolvedDesktopLease =
        options.desktopLease !== undefined ? options.desktopLease : options.admission !== undefined ? null : rendererHeavyWorkClient;
    const isDesktopLeased = () => resolvedDesktopLease !== null && resolvedDesktopLease.isEnabled();
    const desktopLeased = isDesktopLeased();
    let worker: Worker | null = null;
    let unregisterRetainedDecoder: (() => void) | null = null;
    let terminated = false;
    let shutdownError: Error | null = null;
    let nextRequestId = 1;
    let componentChannel: MessageChannel | null = null;
    const getTerminationError = () => shutdownError ?? terminatedError();
    const lane = new BrowserWorkerLaneMemory({
        category: 'djvu',
        ...(options.admission ? { admission: options.admission } : {}),
        ...(desktopLeased || options.reopen ? { reclaim: () => reclaimWorker() } : {}),
    });
    const lifetime = new AbortController();
    // The open command sets the estimate from the document's initial bytes.
    let estimateBytes = BROWSER_PARKED_LANE_FLOOR_BYTES;
    let admissionTurn: Promise<unknown> = Promise.resolve();
    const pending = new Map<
        number,
        {
            resolve: (value: unknown) => void;
            reject: (error: unknown) => void;
        }
    >();

    const failAll = (error: unknown) => {
        for (const entry of pending.values()) {
            entry.reject(error);
        }
        pending.clear();
    };

    const handleWorkerMessage = (event: MessageEvent<TBrowserDjvuWorkerResponse>) => {
        // Keep the PNG encoder a worker compiled, so the next export's worker
        // starts with it instead of fetching and compiling it again.
        const precompiled = parsePrecompiledWasmModuleMessage(event.data);
        if (precompiled !== null) {
            if (
                precompiled.path === resolveWasmUrl(browserWasmPath('evb-djvu.wasm')) ||
                precompiled.path === resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH)
            ) {
                registerPrecompiledWasmModule(precompiled.path, precompiled.module, precompiled.digest);
            }
            return;
        }
        if (isPrecompiledWasmModuleMessage(event.data)) {
            return;
        }
        const response = event.data;
        if (!response || typeof response !== 'object' || typeof response.id !== 'number') {
            return;
        }
        const entry = pending.get(response.id);
        if (!entry) {
            return;
        }
        pending.delete(response.id);
        lane.observe(readWasmLinearMemorySample(Reflect.get(response, 'memory'), 'djvu'));
        if (response.ok) {
            entry.resolve(response.data);
        } else {
            entry.reject(createWorkerError(response.error, response.errorName));
        }
    };

    const stopWorker = () => {
        if (componentChannel) {
            componentChannel.port1.onmessage = null;
            componentChannel.port1.close();
            componentChannel = null;
        }
        worker?.terminate();
        worker = null;
    };

    const shutdown = (error: unknown) => {
        if (terminated) {
            return;
        }
        terminated = true;
        shutdownError =
            error instanceof Error || (typeof DOMException !== 'undefined' && error instanceof DOMException)
                ? (error as Error)
                : terminatedError();
        stopWorker();
        lifetime.abort(error);
        // Unregister retained decoder before releasing the lane so an active
        // desktop hold immediately reports retainDjvuDecoder: false.
        const unregister = unregisterRetainedDecoder;
        unregisterRetainedDecoder = null;
        unregister?.();
        lane.terminate();
        failAll(error);
    };

    const reclaimWorker = () => {
        if (terminated) {
            return;
        }
        if (!desktopLeased && options.reopen) {
            stopWorker();
            lane.terminate();
            return;
        }
        shutdown(reclaimedError());
        options.onReclaimed?.();
    };

    const ensureWorkerStarted = (): Worker => {
        if (terminated) {
            throw getTerminationError();
        }
        if (worker !== null) {
            return worker;
        }
        const created = new Worker(new URL('./browserDjvuEngine.worker.ts', import.meta.url), { type: 'module' });
        created.addEventListener('message', handleWorkerMessage);
        created.addEventListener('error', (event: ErrorEvent) => {
            if (worker === created) {
                shutdown(new Error(event.message || 'DjVu WASM worker crashed'));
            }
        });
        postPrecompiledWasmModules(created, [browserWasmPath('evb-djvu.wasm')]);
        worker = created;
        if (isDesktopLeased() && unregisterRetainedDecoder === null) {
            unregisterRetainedDecoder = resolvedDesktopLease!.registerRetainedDjvuDecoder({
                terminate: reclaimWorker,
            });
        }
        return created;
    };

    // Browser mode keeps synchronous worker creation; desktop delays worker
    // creation until after main-broker admission succeeds.
    if (!desktopLeased) {
        ensureWorkerStarted();
    }

    const post = <T>(activeWorker: Worker, payload: TWorkerCommand, transfer: Transferable[]): Promise<T> => {
        if (terminated) {
            return Promise.reject(getTerminationError());
        }
        const id = nextRequestId++;
        return new Promise<T>((resolve, reject) => {
            pending.set(id, {
                resolve: resolve as (value: unknown) => void,
                reject,
            });
            try {
                activeWorker.postMessage(
                    {
                        ...payload,
                        id,
                    },
                    transfer,
                );
            } catch (error) {
                pending.delete(id);
                reject(error);
            }
        });
    };

    const openWorker = <T>(activeWorker: Worker, initBytes: ArrayBuffer, hasComponents: boolean) => {
        const transfer: Transferable[] = [initBytes];
        if (hasComponents && readComponent) {
            const channel = new MessageChannel();
            componentChannel = channel;
            channel.port1.onmessage = (
                event: MessageEvent<{
                    id: number;
                    name: string;
                }>,
            ) => {
                const { id, name } = event.data;
                void Promise.resolve()
                    .then(() => readComponent(name))
                    .then(
                        (bytes) => {
                            if (terminated || componentChannel !== channel) {
                                return;
                            }
                            // Always transfer a fresh copy so transferring never detaches a cached/shared buffer.
                            const buffer = bytes.slice().buffer;
                            channel.port1.postMessage(
                                {
                                    id,
                                    ok: true,
                                    buffer,
                                },
                                [buffer],
                            );
                        },
                        (error: unknown) => {
                            if (terminated || componentChannel !== channel) {
                                return;
                            }
                            channel.port1.postMessage({
                                id,
                                ok: false,
                                error: getErrorMessage(error),
                            });
                        },
                    );
            };
            transfer.push(channel.port2);
        }
        return post<T>(activeWorker, { type: 'open', initBytes, hasComponents }, transfer);
    };

    const call = <T>(payload: TWorkerCommand, preloadWasmPaths?: readonly string[]): Promise<T> => {
        if (terminated) {
            return Promise.reject(getTerminationError());
        }
        const turn = admissionTurn.then(async () => {
            if (terminated) {
                throw getTerminationError();
            }
            // A lane that fits now starts in this turn; only a lane that must wait yields.
            const admitting = lane.admit({
                priority: options.priority ?? 'interactive',
                estimateBytes,
                signal: lifetime.signal,
                createAbortError: getTerminationError,
            });
            if (admitting) {
                await admitting;
            }
            try {
                const resume = worker === null && payload.type !== 'open' ? options.reopen?.() : undefined;
                const activeWorker = ensureWorkerStarted();
                if (resume) {
                    // Reopen and the original request share one admission. Other
                    // work cannot evict this worker between the two messages.
                    await openWorker(activeWorker, resume.initBytes, resume.hasComponents);
                }
                if (payload.type === 'open') {
                    return await openWorker<T>(activeWorker, payload.initBytes, payload.hasComponents);
                }
                if (preloadWasmPaths !== undefined && preloadWasmPaths.length > 0) {
                    postPrecompiledWasmModules(activeWorker, preloadWasmPaths);
                }
                return await post<T>(activeWorker, payload, []);
            } finally {
                // Release only after the complete command, including any reopen.
                lane.settle(!terminated && worker !== null);
            }
        });
        admissionTurn = turn.then(
            () => undefined,
            () => undefined,
        );
        return turn;
    };

    const terminate = () => {
        shutdown(new DOMException('DjVu worker was terminated', 'AbortError'));
    };

    return {
        get worker() {
            return worker ?? undefined;
        },
        async open(initBytes: ArrayBuffer, hasComponents: boolean) {
            if (terminated) {
                throw getTerminationError();
            }
            estimateBytes = BROWSER_PARKED_LANE_FLOOR_BYTES + initBytes.byteLength;
            await call<null>({ type: 'open', initBytes, hasComponents });
        },
        getComponentDirectory: () => call<IDjvuComponentDirectory | null>({ type: 'getComponentDirectory' }),
        getDocInfo: () => call<IDjvuDocInfo>({ type: 'getDocInfo' }),
        getPageInfo: (pageNumber: number) =>
            call<IDjvuPageInfo>({
                type: 'getPageInfo',
                pageNumber,
            }),
        getPageLayerSummary: (pageNumber: number, defaultForegroundSubsample?: number) =>
            call<IDjvuPageLayerSummary>({
                type: 'getPageLayerSummary',
                pageNumber,
                ...(defaultForegroundSubsample === undefined ? {} : { defaultForegroundSubsample }),
            }),
        renderPage: (pageNumber: number, options?: IDjvuRenderPageOptions) =>
            call<IDjvuRenderedPage>({
                type: 'renderPage',
                pageNumber,
                ...(options ? { options } : {}),
            }),
        renderPageJpeg: (pageNumber: number, targetWidth: number, targetHeight: number, quality: number) =>
            call({
                type: 'renderPageJpeg',
                pageNumber,
                targetWidth,
                targetHeight,
                quality,
            }),
        renderPagePng: (pageNumber: number) =>
            call<IBrowserDjvuPagePng | null>(
                {
                    type: 'renderPagePng',
                    pageNumber,
                },
                [BROWSER_RASTER_IO_WASM_PATH],
            ),
        renderMaskPbm: (pageNumber: number) =>
            call<Uint8Array | null>({
                type: 'renderMaskPbm',
                pageNumber,
            }),
        renderBackgroundRgb: (pageNumber: number) =>
            call<{
                width: number;
                height: number;
                rgb: Uint8Array;
            } | null>({
                type: 'renderBackgroundRgb',
                pageNumber,
            }),
        renderPagePpm: (pageNumber: number, options?: Omit<IDjvuRenderPageOptions, 'pixelFormat'>) =>
            call<{
                width: number;
                height: number;
                ppm: Uint8Array;
            } | null>({
                type: 'renderPagePpm',
                pageNumber,
                ...(options ? { options } : {}),
            }),
        getOutline: () => call<IDjvuOutlineRawItem[]>({ type: 'getOutline' }),
        getPageNumberByUrl: (url: string) =>
            call<number | null>({
                type: 'getPageNumberByUrl',
                url,
            }),
        getPageText: (pageNumber: number, options?: { includeZones?: boolean }) =>
            call<IDjvuPageTextRaw>({
                type: 'getPageText',
                pageNumber,
                ...(options?.includeZones === undefined ? {} : { includeZones: options.includeZones }),
            }),
        pageHasText: (pageNumber: number) =>
            call<boolean>({
                type: 'pageHasText',
                pageNumber,
            }),
        getMetadata: () => call<Record<string, string>>({ type: 'getMetadata' }),
        clearCache: () => call<void>({ type: 'clearCache' }),
        terminate,
    };
}
