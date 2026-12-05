import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import type {
    IDjvuComponentDirectory,
    IDjvuDocInfo,
    IDjvuOutlineRawItem,
    IDjvuPageInfo,
    IDjvuPageLayerSummary,
    IDjvuPageTextRaw,
    IDjvuRenderedPage,
    IDjvuRenderPageOptions,
} from '@djvu-core/djvuLibreTypes';
import type {TBrowserDjvuWorkerRequest, TBrowserDjvuWorkerResponse} from '@app/platform/browser-api/browserDjvuEngine.worker';
import type {IBrowserDjvuPagePng} from '@app/platform/browser-api/encodeBrowserDjvuPagePng';
import {getErrorMessage} from '@app/utils/error';
import {BROWSER_RASTER_IO_WASM_PATH} from '@app/platform/browser-api/browserRasterIoWasm';
import {postPrecompiledWasmModules, registerPrecompiledWasmModule, resolveWasmUrl} from '@app/platform/browser/loadWasmWithDeadline';
import {isPrecompiledWasmModuleMessage, parsePrecompiledWasmModuleMessage} from '@contracts/precompiledWasmModule';
import {readWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {
    BROWSER_PARKED_LANE_FLOOR_BYTES,
    BrowserWorkerLaneMemory,
    type BrowserHeavyWorkerAdmission,
    type TBrowserHeavyWorkerPriority,
} from '@app/platform/browser-api/browserWorkerAdmission';

export type {IDjvuPageSize} from '@contracts/electronApiDjvu';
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
} from '@djvu-core/djvuLibreTypes';

/** Reads a component the DjVuLibre worker asked for by name, as a standalone `AT&T` file. */
export type TDjvuComponentReader = (name: string) => Promise<Uint8Array>;

export interface IDjvuWorker {
    readonly worker?: Worker;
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
    getPageText(pageNumber: number, options?: {includeZones?: boolean}): Promise<IDjvuPageTextRaw>;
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
}

const terminatedError = () => new DOMException('DjVu worker was terminated', 'AbortError');

/**
 * Creates a DjVuLibre WASM Web Worker client. Each command is admitted by the
 * shared heavy-worker owner in the order it was issued, before it is posted;
 * between commands the lane parks with the most its engine's memory reached,
 * so an open document holds no slot while it is only viewed. An open
 * document's lane is never ended by memory pressure: its owner closes it.
 * Component reads use their own channel and never wait for admission.
 * Terminating the client kills the worker, closes its component channel, and
 * immediately rejects every pending and queued request with `AbortError`.
 */
export function createBrowserDjvuWorker(readComponent?: TDjvuComponentReader, options: IBrowserDjvuWorkerOptions = {}): IDjvuWorker {
    if (typeof Worker === 'undefined') {
        throw new Error('Web Workers are unavailable for DjVu decoding');
    }
    const worker = new Worker(new URL('./browserDjvuEngine.worker.ts', import.meta.url), {type: 'module'});
    let terminated = false;
    let nextRequestId = 1;
    let componentChannel: MessageChannel | null = null;
    const lane = new BrowserWorkerLaneMemory({
        category: 'djvu',
        ...(options.admission ? {admission: options.admission} : {}),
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

    worker.addEventListener('message', (event: MessageEvent<TBrowserDjvuWorkerResponse>) => {
        // Keep the PNG encoder a worker compiled, so the next export's worker
        // starts with it instead of fetching and compiling it again.
        const precompiled = parsePrecompiledWasmModuleMessage(event.data);
        if (precompiled !== null) {
            if (
                precompiled.path === resolveWasmUrl(browserWasmPath('evb-djvulibre.wasm')) ||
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
        // Parked before the result settles, so the next command's turn finds the slot free.
        lane.observe(readWasmLinearMemorySample(Reflect.get(response, 'memory'), 'djvu'));
        lane.park();
        if (response.ok) {
            entry.resolve(response.data);
        } else {
            entry.reject(createWorkerError(response.error, response.errorName));
        }
    });

    const shutdown = (error: unknown) => {
        if (terminated) {
            return;
        }
        terminated = true;
        if (componentChannel) {
            componentChannel.port1.onmessage = null;
            componentChannel.port1.close();
            componentChannel = null;
        }
        worker.terminate();
        lifetime.abort(error);
        lane.terminate();
        failAll(error);
    };

    worker.addEventListener('error', (event: ErrorEvent) => {
        shutdown(new Error(event.message || 'DjVuLibre WASM worker crashed'));
    });

    const post = <T>(payload: Omit<TBrowserDjvuWorkerRequest, 'id'> | TBrowserDjvuWorkerRequest, transfer: Transferable[]): Promise<T> => {
        if (terminated) {
            return Promise.reject(terminatedError());
        }
        const id = nextRequestId++;
        return new Promise<T>((resolve, reject) => {
            pending.set(id, {
                resolve: resolve as (value: unknown) => void,
                reject,
            });
            try {
                worker.postMessage(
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

    const call = <T>(
        payload: Omit<TBrowserDjvuWorkerRequest, 'id'> | TBrowserDjvuWorkerRequest,
        transfer: Transferable[] = [],
    ): Promise<T> => {
        if (terminated) {
            return Promise.reject(terminatedError());
        }
        const turn = admissionTurn.then(async () => {
            if (terminated) {
                throw terminatedError();
            }
            // A lane that fits now starts in this turn; only a lane that must wait yields.
            const admitting = lane.admit({
                priority: options.priority ?? 'interactive',
                estimateBytes,
                signal: lifetime.signal,
                createAbortError: terminatedError,
            });
            if (admitting) {
                await admitting;
            }
            try {
                return await post<T>(payload, transfer);
            } finally {
                // A reply parked the lane; a command that never posted parks it again.
                lane.settle(!terminated);
            }
        });
        admissionTurn = turn.catch(() => undefined);
        return turn;
    };

    const terminate = () => {
        shutdown(new DOMException('DjVu worker was terminated', 'AbortError'));
    };

    postPrecompiledWasmModules(worker, [browserWasmPath('evb-djvulibre.wasm')]);

    return {
        worker,
        async open(initBytes: ArrayBuffer, hasComponents: boolean) {
            if (terminated) {
                throw terminatedError();
            }
            estimateBytes = BROWSER_PARKED_LANE_FLOOR_BYTES + initBytes.byteLength;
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
                    const {id, name} = event.data;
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
            await call<null>(
                {
                    type: 'open',
                    initBytes,
                    hasComponents,
                },
                transfer,
            );
        },
        getComponentDirectory: () => call<IDjvuComponentDirectory | null>({type: 'getComponentDirectory'}),
        getDocInfo: () => call<IDjvuDocInfo>({type: 'getDocInfo'}),
        getPageInfo: (pageNumber: number) =>
            call<IDjvuPageInfo>({
                type: 'getPageInfo',
                pageNumber,
            }),
        getPageLayerSummary: (pageNumber: number, defaultForegroundSubsample?: number) =>
            call<IDjvuPageLayerSummary>({
                type: 'getPageLayerSummary',
                pageNumber,
                ...(defaultForegroundSubsample === undefined ? {} : {defaultForegroundSubsample}),
            }),
        renderPage: (pageNumber: number, options?: IDjvuRenderPageOptions) =>
            call<IDjvuRenderedPage>({
                type: 'renderPage',
                pageNumber,
                ...(options ? {options} : {}),
            }),
        renderPageJpeg: (pageNumber: number, targetWidth: number, targetHeight: number, quality: number) =>
            call({
                type: 'renderPageJpeg',
                pageNumber,
                targetWidth,
                targetHeight,
                quality,
            }),
        renderPagePng: (pageNumber: number) => {
            postPrecompiledWasmModules(worker, [BROWSER_RASTER_IO_WASM_PATH]);
            return call<IBrowserDjvuPagePng | null>({
                type: 'renderPagePng',
                pageNumber,
            });
        },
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
                ...(options ? {options} : {}),
            }),
        getOutline: () => call<IDjvuOutlineRawItem[]>({type: 'getOutline'}),
        getPageNumberByUrl: (url: string) =>
            call<number | null>({
                type: 'getPageNumberByUrl',
                url,
            }),
        getPageText: (pageNumber: number, options?: {includeZones?: boolean}) =>
            call<IDjvuPageTextRaw>({
                type: 'getPageText',
                pageNumber,
                ...(options?.includeZones === undefined ? {} : {includeZones: options.includeZones}),
            }),
        pageHasText: (pageNumber: number) =>
            call<boolean>({
                type: 'pageHasText',
                pageNumber,
            }),
        getMetadata: () => call<Record<string, string>>({type: 'getMetadata'}),
        clearCache: () => call<void>({type: 'clearCache'}),
        terminate,
    };
}
