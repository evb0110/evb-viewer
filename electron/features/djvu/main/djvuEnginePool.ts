import {loadVerifiedWasmModule, WasmIntegrityError, isWasmIntegrityError} from '@node-runtime/verifiedWasmLoader';
import {existsSync} from 'node:fs';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker} from 'node:worker_threads';
import * as electron from 'electron';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {resolveUnpackedWorkerPath} from '@electron/utils/workerTask';
import {
    DJVU_RENDER_MIN_RESIDENT_BYTES,
    DJVU_RENDER_SERIALIZE_THRESHOLD_BYTES,
    estimateDjvuRenderResidentBytes,
} from '@contracts/djvuEngine';
import type {IHostResourceProfileSnapshot} from '@contracts/hostResourceProfile';
import {getHostResourceProfileSnapshot} from '@electron/resources/hostResourceProfile';
import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    mergeTerminationProofSinks,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {abortErrorFromSignal, raceWithAbortSignal} from '@electron/utils/abort';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {captureManagedScratchTerminationProofSink} from '@electron/utils/managedScratchTemp';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import type {
    IDjvuEngineWorkerData,
    TDjvuEngineResultMap,
    TDjvuEngineWorkerReply,
    TDjvuEngineWorkerRequest,
} from '@electron/features/djvu/main/djvuEngineProtocol';

const logger = createLogger('djvu-engine-pool');
const __dirname = dirname(fileURLToPath(import.meta.url));
const ENGINE_IDLE_TTL_MS = 60_000;
const ENGINE_TASK_TIMEOUT_MS = 3 * 60 * 1000;
export const DJVU_ENGINE_ABORT_GRACE_MS = 250;
const ENGINE_HIGH_WATER_HEAP_BYTES = 256 * 1024 * 1024;
const GIB = 1024 ** 3;
const WORKER_RESOURCE_LIMITS = {
    maxOldGenerationSizeMb: 256,
    maxYoungGenerationSizeMb: 64,
    stackSizeMb: 4,
};
const DJVU_ENGINE_LEAF_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: DJVU_RENDER_MIN_RESIDENT_BYTES,
    nativeProcesses: 0,
    ioWeight: 1,
};
const MAX_CACHED_PAGE_SIZE_DOCS = 64;
const MAX_CACHED_PAGE_SIZES_PER_DOC = 4_096;

interface IDjvuPageDimensions {
    width: number;
    height: number;
}

type TDjvuEngineRequestPayloadMap = {
    [TRequest in TDjvuEngineWorkerRequest as TRequest['type']]: Omit<TRequest, 'id'>;
};
type TDjvuEngineRequestPayload = TDjvuEngineRequestPayloadMap[TDjvuEngineWorkerRequest['type']];

export interface IRunDjvuEngineOptions {
    signal?: AbortSignal;
    timeoutMs?: number;
    /**
     * Owning broker run context (`broker`, `lease`, `onTerminationProof`).
     * While `broker.isRunningLease(lease)` holds, the engine runs under that
     * lease instead of taking a fresh `leaf` lease, and forwards worker
     * termination proofs to `brokerRun.onTerminationProof`.
     */
    brokerRun?: IJobBrokerRunContext;
    /** Receives worker termination proof before a canceled/errored request rejects. */
    onTerminationProof?: TTerminationProofSink;
    /** Optional intrinsic page dimensions when already known by the caller for K7 render sizing. */
    sourcePageSize?: IDjvuPageDimensions;
}

interface IDjvuPoolWorker {
    worker: Worker;
    busy: boolean;
    ending: boolean;
    exited: boolean;
    /** Resolves `true` only once the worker has actually exited (used for broker lease accounting). */
    exitProof: Promise<boolean>;
    resolveExitProof: () => void;
    /** Resolves `true` if exit was confirmed during `terminate()`, or `false` if `terminate()` rejected while still alive. */
    terminationAttempt?: Promise<boolean>;
    heapBytes: number;
    idleTimer?: NodeJS.Timeout;
}

/** The DjVuLibre WASM engine bundled beside the renderer (unpacked from ASAR in packaged builds). */
export function resolveDjvuEngineDir() {
    if ((electron as {app?: {isPackaged?: boolean}}).app?.isPackaged === true) {
        return join(process.resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm');
    }
    const candidates = [
        join(__dirname, '..', 'public', 'wasm'),
        join(process.cwd(), 'public', 'wasm'),
        join(__dirname, '..', '..', '..', '..', 'public', 'wasm'),
    ];
    return candidates.find((dir) => existsSync(join(dir, 'evb-djvulibre.wasm'))) ?? candidates[0]!;
}

function resolveDjvuEngineWorkerPath() {
    const primary = resolveUnpackedWorkerPath(__dirname, WORKER_BUNDLES_BY_ID['djvu-engine'].fileName);
    if (existsSync(primary) || (electron as {app?: {isPackaged?: boolean}}).app?.isPackaged === true) {
        return primary;
    }
    const fallback = join(process.cwd(), 'dist-electron', WORKER_BUNDLES_BY_ID['djvu-engine'].fileName);
    return existsSync(fallback) ? fallback : primary;
}

export function resolveDjvuEnginePoolSize(profile: Pick<IHostResourceProfileSnapshot, 'tier' | 'logicalCpus' | 'totalRamBytes'>) {
    if (
        profile.tier === 'low' ||
        (profile.logicalCpus > 0 && profile.logicalCpus <= 2) ||
        (profile.totalRamBytes > 0 && profile.totalRamBytes <= 8 * GIB)
    ) {
        return 1;
    }
    if (profile.tier === 'high' && profile.logicalCpus >= 12 && profile.totalRamBytes >= 32 * GIB) {
        return 4;
    }
    if (profile.tier === 'high' && profile.logicalCpus >= 8 && profile.totalRamBytes >= 16 * GIB) {
        return 3;
    }
    return 2;
}

function getPoolSize() {
    return resolveDjvuEnginePoolSize(getHostResourceProfileSnapshot());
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

class DjvuEnginePool {
    private readonly workers = new Set<IDjvuPoolWorker>();
    private readonly waiters: Array<() => void> = [];
    private readonly registeredReclaimBrokers = new WeakSet<NonNullable<ReturnType<typeof getConfiguredMainJobBroker>>>();
    private readonly unregisterReclaimers: Array<() => void> = [];
    private readonly pageSizeCache = new Map<string, Map<number, IDjvuPageDimensions>>();
    private engineStartup: Promise<IDjvuEngineWorkerData> | null = null;
    private nextId = 1;
    private largeRenderActive = false;
    private closed = false;

    public ensureBrokerReclaimer(broker: NonNullable<ReturnType<typeof getConfiguredMainJobBroker>>) {
        if (this.closed || this.registeredReclaimBrokers.has(broker)) {
            return;
        }
        this.registeredReclaimBrokers.add(broker);
        this.unregisterReclaimers.push(
            broker.registerMemoryReclaimer(() => {
                for (const entry of [...this.workers]) {
                    if (!entry.busy && !entry.ending) {
                        void this.endWorker(entry);
                    }
                }
            }),
        );
    }

    private wakeWaiters() {
        for (const wake of this.waiters.splice(0)) {
            wake();
        }
    }

    private recordPageSize(djvuPath: string, pageNumber: number, width: number, height: number) {
        if (
            !Number.isSafeInteger(pageNumber) ||
            pageNumber < 1 ||
            !Number.isFinite(width) ||
            !Number.isFinite(height) ||
            width <= 0 ||
            height <= 0
        ) {
            return;
        }
        let docPages = this.pageSizeCache.get(djvuPath);
        if (docPages) {
            this.pageSizeCache.delete(djvuPath);
        } else {
            while (this.pageSizeCache.size >= MAX_CACHED_PAGE_SIZE_DOCS) {
                const oldestDoc = this.pageSizeCache.keys().next().value;
                if (oldestDoc === undefined) {
                    break;
                }
                this.pageSizeCache.delete(oldestDoc);
            }
            docPages = new Map();
        }
        this.pageSizeCache.set(djvuPath, docPages);
        if (docPages.has(pageNumber)) {
            docPages.delete(pageNumber);
        } else {
            while (docPages.size >= MAX_CACHED_PAGE_SIZES_PER_DOC) {
                const oldestPage = docPages.keys().next().value;
                if (oldestPage === undefined) {
                    break;
                }
                docPages.delete(oldestPage);
            }
        }
        docPages.set(pageNumber, {width, height});
    }

    private getCachedPageSize(djvuPath: string, pageNumber: number): IDjvuPageDimensions | undefined {
        return this.pageSizeCache.get(djvuPath)?.get(pageNumber);
    }

    private recordResultPageSizes(payload: TDjvuEngineRequestPayload, result: unknown) {
        if (payload.type === 'getPageInfo' && result && typeof result === 'object') {
            const info = result as {width?: unknown; height?: unknown};
            if (typeof info.width === 'number' && typeof info.height === 'number') {
                this.recordPageSize(payload.djvuPath, payload.pageNumber, info.width, info.height);
            }
            return;
        }
        if (payload.type === 'getPageSizes' && Array.isArray(result)) {
            const pageNumbers = payload.pageNumbers;
            for (let index = 0; index < result.length; index += 1) {
                const item = result[index] as {width?: unknown; height?: unknown} | undefined;
                const pageNumber = pageNumbers ? pageNumbers[index] : index + 1;
                if (pageNumber !== undefined && item && typeof item.width === 'number' && typeof item.height === 'number') {
                    this.recordPageSize(payload.djvuPath, pageNumber, item.width, item.height);
                }
            }
            return;
        }
        if (payload.type === 'getPageStructures' && Array.isArray(result)) {
            for (const item of result as Array<{pageNumber?: unknown; info?: {width?: unknown; height?: unknown} | null}>) {
                if (
                    typeof item?.pageNumber === 'number' &&
                    item.info &&
                    typeof item.info.width === 'number' &&
                    typeof item.info.height === 'number'
                ) {
                    this.recordPageSize(payload.djvuPath, item.pageNumber, item.info.width, item.info.height);
                }
            }
        }
    }

    public resolveRequestResidentBytes(payload: TDjvuEngineRequestPayload, sourcePageSize?: IDjvuPageDimensions): number {
        if (payload.type !== 'renderPageToFile') {
            return DJVU_ENGINE_LEAF_RESOURCES.estimatedResidentBytes;
        }
        const renderOptions = payload.options;
        if (
            renderOptions.targetWidthPx !== undefined &&
            renderOptions.targetHeightPx !== undefined &&
            Number.isFinite(renderOptions.targetWidthPx) &&
            Number.isFinite(renderOptions.targetHeightPx) &&
            renderOptions.targetWidthPx > 0 &&
            renderOptions.targetHeightPx > 0
        ) {
            return estimateDjvuRenderResidentBytes(Math.max(1, renderOptions.targetWidthPx) * Math.max(1, renderOptions.targetHeightPx));
        }
        const pageSize = this.getCachedPageSize(payload.djvuPath, payload.pageNumber) ?? sourcePageSize;
        if (pageSize && pageSize.width > 0 && pageSize.height > 0) {
            const sub =
                renderOptions.subsample !== undefined && renderOptions.subsample > 1 ? Math.max(1, Math.trunc(renderOptions.subsample)) : 1;
            const targetWidth = Math.max(1, Math.ceil(pageSize.width / sub));
            const targetHeight = Math.max(1, Math.ceil(pageSize.height / sub));
            return estimateDjvuRenderResidentBytes(targetWidth * targetHeight);
        }
        return DJVU_RENDER_MIN_RESIDENT_BYTES;
    }

    private endWorker(entry: IDjvuPoolWorker): {terminationAttempt: Promise<boolean>; exitProof: Promise<boolean>} {
        if (entry.terminationAttempt) {
            return {
                terminationAttempt: entry.terminationAttempt,
                exitProof: entry.exitProof,
            };
        }
        entry.ending = true;
        entry.busy = true;
        clearTimeout(entry.idleTimer);
        if (entry.exited) {
            entry.resolveExitProof();
            this.workers.delete(entry);
            this.wakeWaiters();
            entry.terminationAttempt = Promise.resolve(true);
            return {
                terminationAttempt: entry.terminationAttempt,
                exitProof: entry.exitProof,
            };
        }
        entry.terminationAttempt = new Promise<boolean>((resolveAttempt) => {
            let done = false;
            const settle = (proven: boolean) => {
                if (done) {
                    return;
                }
                done = true;
                entry.worker.off('exit', onWorkerExit);
                if (proven) {
                    entry.exited = true;
                    entry.resolveExitProof();
                    if (this.workers.delete(entry)) {
                        this.wakeWaiters();
                    }
                }
                resolveAttempt(proven);
            };
            const onWorkerExit = () => settle(true);
            entry.worker.once('exit', onWorkerExit);
            if (entry.exited) {
                settle(true);
                return;
            }
            Promise.resolve()
                .then(() => entry.worker.terminate())
                .then(
                    () => {
                        if (entry.exited) {
                            settle(true);
                        }
                    },
                    (error) => {
                        logger.warn('DjVu engine worker termination failed', {
                            error: getErrorMessage(error),
                        });
                        settle(entry.exited);
                    },
                );
        });
        return {
            terminationAttempt: entry.terminationAttempt,
            exitProof: entry.exitProof,
        };
    }

    private parkWorker(entry: IDjvuPoolWorker): {terminationAttempt: Promise<boolean>; exitProof: Promise<boolean>} | null {
        if (entry.ending || this.closed || entry.heapBytes > ENGINE_HIGH_WATER_HEAP_BYTES) {
            return this.endWorker(entry);
        }
        entry.busy = false;
        entry.idleTimer = setTimeout(() => {
            void this.endWorker(entry);
        }, ENGINE_IDLE_TTL_MS);
        entry.idleTimer.unref();
        this.wakeWaiters();
        return null;
    }

    private getEngineStartup(): Promise<IDjvuEngineWorkerData> {
        if (!this.engineStartup) {
            const engineDir = resolveDjvuEngineDir();
            const startup = loadVerifiedWasmModule({role: 'djvu', filePath: join(engineDir, 'evb-djvulibre.wasm')})
                .then(({module}) => module)
                .then((wasmModule): IDjvuEngineWorkerData => ({engineDir, wasmModule}))
                .catch((error: unknown): IDjvuEngineWorkerData => {
                    if (this.engineStartup === startup) {
                        this.engineStartup = null;
                    }
                    if (isWasmIntegrityError(error)) {
                        throw error;
                    }
                    return {engineDir};
                });
            this.engineStartup = startup;
        }
        return this.engineStartup;
    }

    private spawnWorker(workerData: IDjvuEngineWorkerData): IDjvuPoolWorker {
        const workerPath = resolveDjvuEngineWorkerPath();
        let worker: Worker;
        try {
            worker = new Worker(workerPath, {workerData, resourceLimits: WORKER_RESOURCE_LIMITS});
        } catch (error) {
            if (!workerData.wasmModule || !(error instanceof Error) || error.name !== 'DataCloneError') {
                throw error;
            }
            worker = new Worker(workerPath, {
                workerData: {engineDir: workerData.engineDir},
                resourceLimits: WORKER_RESOURCE_LIMITS,
            });
        }
        const exitDeferred = Promise.withResolvers<boolean>();
        const entry: IDjvuPoolWorker = {
            worker,
            busy: true,
            ending: false,
            exited: false,
            exitProof: exitDeferred.promise,
            resolveExitProof: () => exitDeferred.resolve(true),
            heapBytes: 0,
        };
        worker.on('error', () => {
            void this.endWorker(entry);
        });
        worker.on('exit', () => {
            entry.exited = true;
            entry.resolveExitProof();
            if (entry.ending) {
                if (this.workers.delete(entry)) {
                    this.wakeWaiters();
                }
            } else {
                void this.endWorker(entry);
            }
        });
        this.workers.add(entry);
        return entry;
    }

    private async acquire(signal?: AbortSignal, serializeLargeRender = false): Promise<IDjvuPoolWorker> {
        let startup: IDjvuEngineWorkerData | undefined;
        for (;;) {
            if (signal?.aborted) {
                throw abortErrorFromSignal(signal);
            }
            if (this.closed) {
                throw new Error('The DjVu engine pool was shut down');
            }
            if (!serializeLargeRender || !this.largeRenderActive) {
                const idle = [...this.workers].find((entry) => !entry.busy && !entry.ending);
                if (idle) {
                    clearTimeout(idle.idleTimer);
                    idle.busy = true;
                    if (serializeLargeRender) {
                        this.largeRenderActive = true;
                    }
                    return idle;
                }
                if (this.workers.size < getPoolSize()) {
                    if (startup === undefined) {
                        startup = await raceWithAbortSignal(this.getEngineStartup(), signal);
                        continue;
                    }
                    const spawned = this.spawnWorker(startup);
                    if (serializeLargeRender) {
                        this.largeRenderActive = true;
                    }
                    return spawned;
                }
            }
            await new Promise<void>((resolveWaiter) => {
                const wake = () => {
                    signal?.removeEventListener('abort', wake);
                    const idx = this.waiters.indexOf(wake);
                    if (idx >= 0) {
                        this.waiters.splice(idx, 1);
                    }
                    resolveWaiter();
                };
                this.waiters.push(wake);
                signal?.addEventListener('abort', wake, {once: true});
            });
        }
    }

    public async request<TType extends TDjvuEngineWorkerRequest['type']>(
        payload: TDjvuEngineRequestPayloadMap[TType] & {type: TType},
        options: {
            signal?: AbortSignal;
            timeoutMs?: number;
            onTerminationProof?: TTerminationProofSink;
            serializeLargeRender?: boolean;
        } = {},
    ): Promise<TDjvuEngineResultMap[TType]> {
        const {signal, timeoutMs = ENGINE_TASK_TIMEOUT_MS, onTerminationProof, serializeLargeRender = false} = options;
        const scratchProofSink = captureManagedScratchTerminationProofSink();
        const started = performance.now();
        const deadline = new AbortController();
        const acquisitionTimer = setTimeout(() => deadline.abort(new Error('DjVuLibre engine timed out')), timeoutMs);
        acquisitionTimer.unref();
        let entry: IDjvuPoolWorker;
        try {
            entry = await this.acquire(signal ? AbortSignal.any([signal, deadline.signal]) : deadline.signal, serializeLargeRender);
        } finally {
            clearTimeout(acquisitionTimer);
        }
        const remainingMs = Math.max(0, timeoutMs - (performance.now() - started));
        let holdsLargeRender = serializeLargeRender;
        const releaseLargeRender = () => {
            if (!holdsLargeRender) {
                return;
            }
            holdsLargeRender = false;
            this.largeRenderActive = false;
            this.wakeWaiters();
        };
        const id = this.nextId++;
        const {worker} = entry;

        return new Promise<TDjvuEngineResultMap[TType]>((resolvePromise, rejectPromise) => {
            let settled = false;
            let terminating = false;
            let pendingAbortError: Error | null = null;
            let abortGraceTimer: NodeJS.Timeout | null = null;
            const cleanup = () => {
                clearTimeout(timer);
                if (abortGraceTimer !== null) {
                    clearTimeout(abortGraceTimer);
                    abortGraceTimer = null;
                }
                signal?.removeEventListener('abort', onAbort);
                worker.off('message', onMessage);
                worker.off('error', onError);
                worker.off('exit', onExit);
            };
            const finish = (error: Error | null, result?: TDjvuEngineResultMap[TType]) => {
                if (settled) {
                    return;
                }
                settled = true;
                cleanup();
                if (error) {
                    rejectPromise(error);
                } else {
                    resolvePromise(result as TDjvuEngineResultMap[TType]);
                }
            };
            const failAfterExit = (baseError: Error) => {
                if (settled || terminating) {
                    return;
                }
                terminating = true;
                cleanup();
                const {terminationAttempt, exitProof} = this.endWorker(entry);
                void exitProof.then(() => {
                    releaseLargeRender();
                });
                // Keep the broker lease charged until the worker actually exits (even after a late exit
                // following a rejected terminate()), while settling the caller once the termination attempt completes.
                void terminationAttempt.then((proven) => {
                    if (proven) {
                        releaseLargeRender();
                        finish(baseError);
                        return;
                    }
                    scratchProofSink?.(exitProof);
                    finish(markUnprovenNativeTermination(baseError, 'DjVu engine worker termination could not be confirmed'));
                });
                try {
                    onTerminationProof?.(exitProof);
                } catch (error) {
                    logger.warn('DjVu engine termination proof callback failed', {
                        error: getErrorMessage(error),
                    });
                }
            };
            const onMessage = (reply: TDjvuEngineWorkerReply) => {
                if (!reply || reply.id !== id) {
                    return;
                }
                // The retained capacity decides the lane's retirement at parking.
                entry.heapBytes = reply.memory?.retainedLinearBytes ?? reply.heapBytes;
                cleanup();
                const settleReply = (provenRetirement: boolean) => {
                    if (pendingAbortError !== null) {
                        const abortErr = provenRetirement
                            ? pendingAbortError
                            : markUnprovenNativeTermination(pendingAbortError, 'DjVu engine worker termination could not be confirmed');
                        finish(abortErr);
                        return;
                    }
                    if (reply.ok) {
                        if (!provenRetirement) {
                            finish(
                                markUnprovenNativeTermination(
                                    new Error('DjVu engine worker high-water retirement could not be confirmed'),
                                    'DjVu engine worker termination could not be confirmed',
                                ),
                            );
                            return;
                        }
                        this.recordResultPageSizes(payload as TDjvuEngineRequestPayload, reply.result);
                        finish(null, reply.result as TDjvuEngineResultMap[TType]);
                    } else {
                        const workerError =
                            reply.errorCode === 'wasm-integrity'
                                ? new WasmIntegrityError('djvu', 'worker rejected the artifact')
                                : createWorkerError(reply.error, reply.errorName);
                        finish(
                            provenRetirement
                                ? workerError
                                : markUnprovenNativeTermination(workerError, 'DjVu engine worker termination could not be confirmed'),
                        );
                    }
                };
                const retirement = this.parkWorker(entry);
                if (retirement === null) {
                    releaseLargeRender();
                    settleReply(true);
                    return;
                }
                terminating = true;
                void retirement.exitProof.then(() => {
                    releaseLargeRender();
                });
                try {
                    onTerminationProof?.(retirement.exitProof);
                } catch (error) {
                    logger.warn('DjVu engine termination proof callback failed', {
                        error: getErrorMessage(error),
                    });
                }
                void retirement.terminationAttempt.then((proven) => {
                    if (proven) {
                        releaseLargeRender();
                    } else {
                        scratchProofSink?.(retirement.exitProof);
                    }
                    settleReply(proven);
                });
            };
            const onError = (error: Error) => {
                failAfterExit(pendingAbortError ?? new Error(`DjVu engine worker failed: ${error.message}`, {cause: error}));
            };
            const onExit = (code: number) => {
                entry.exited = true;
                failAfterExit(pendingAbortError ?? new Error(`DjVu engine worker exited with code ${code}`));
            };
            const onAbort = () => {
                if (settled || terminating || pendingAbortError !== null) {
                    return;
                }
                const abortError = signal ? abortErrorFromSignal(signal) : new DOMException('DjVu operation canceled', 'AbortError');
                pendingAbortError = abortError;
                clearTimeout(timer);
                const graceMs = Math.min(DJVU_ENGINE_ABORT_GRACE_MS, Math.max(0, timeoutMs));
                if (this.closed || entry.ending || entry.exited || graceMs === 0) {
                    failAfterExit(abortError);
                    return;
                }
                // Let fast in-flight decode steps finish and return the warm WASM worker to
                // the pool; escalate to hard termination only if the worker does not settle in time.
                abortGraceTimer = setTimeout(() => {
                    failAfterExit(abortError);
                }, graceMs);
                abortGraceTimer.unref();
            };
            const timer = setTimeout(() => {
                failAfterExit(new Error('DjVuLibre engine timed out'));
            }, remainingMs);
            timer.unref();

            worker.on('message', onMessage);
            worker.on('error', onError);
            worker.on('exit', onExit);
            signal?.addEventListener('abort', onAbort, {once: true});

            if (signal?.aborted) {
                const retirement = this.parkWorker(entry);
                if (retirement === null) {
                    releaseLargeRender();
                    finish(abortErrorFromSignal(signal));
                } else {
                    void retirement.exitProof.then(() => {
                        releaseLargeRender();
                    });
                    scratchProofSink?.(retirement.exitProof);
                    try {
                        onTerminationProof?.(retirement.exitProof);
                    } catch (error) {
                        logger.warn('DjVu engine termination proof callback failed', {
                            error: getErrorMessage(error),
                        });
                    }
                    void retirement.terminationAttempt.then((proven) => {
                        if (proven) {
                            releaseLargeRender();
                        }
                        const abortErr = abortErrorFromSignal(signal);
                        finish(
                            proven
                                ? abortErr
                                : markUnprovenNativeTermination(abortErr, 'DjVu engine worker termination could not be confirmed'),
                        );
                    });
                }
                return;
            }
            try {
                worker.postMessage({
                    ...payload,
                    id,
                });
            } catch (error) {
                failAfterExit(error instanceof Error ? error : new Error(getErrorMessage(error)));
            }
        });
    }

    public shutdown() {
        this.closed = true;
        this.largeRenderActive = false;
        this.pageSizeCache.clear();
        for (const unregister of this.unregisterReclaimers.splice(0)) {
            unregister();
        }
        for (const entry of [...this.workers]) {
            void this.endWorker(entry);
        }
        this.wakeWaiters();
    }
}

let sharedPool: DjvuEnginePool | null = null;

function getPool() {
    sharedPool ??= new DjvuEnginePool();
    return sharedPool;
}

export async function runDjvuEngine<TType extends TDjvuEngineWorkerRequest['type']>(
    payload: TDjvuEngineRequestPayloadMap[TType] & {type: TType},
    options?: IRunDjvuEngineOptions,
): Promise<TDjvuEngineResultMap[TType]> {
    const signal = options?.signal;
    const timeoutMs = options?.timeoutMs;
    const pool = getPool();
    const configuredBroker = getConfiguredMainJobBroker();
    if (configuredBroker !== null) {
        pool.ensureBrokerReclaimer(configuredBroker);
    }
    const requiredResidentBytes = pool.resolveRequestResidentBytes(payload as TDjvuEngineRequestPayload, options?.sourcePageSize);
    const serializeLargeRender = payload.type === 'renderPageToFile' && requiredResidentBytes > DJVU_RENDER_SERIALIZE_THRESHOLD_BYTES;
    const heldLease = getActiveJobBrokerLease(options?.brokerRun, configuredBroker ?? undefined);
    const callerTerminationProof =
        heldLease === undefined
            ? options?.onTerminationProof
            : mergeTerminationProofSinks(options?.brokerRun?.onTerminationProof, options?.onTerminationProof);

    if (heldLease !== undefined || configuredBroker === null) {
        return pool.request<TType>(payload, {
            ...(signal === undefined ? {} : {signal}),
            ...(timeoutMs === undefined ? {} : {timeoutMs}),
            ...(callerTerminationProof === undefined ? {} : {onTerminationProof: callerTerminationProof}),
            serializeLargeRender,
        });
    }

    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }

    const leafResources: IJobResourceVector = {
        ...DJVU_ENGINE_LEAF_RESOURCES,
        estimatedResidentBytes: requiredResidentBytes,
    };

    let admitted = false;
    try {
        return await configuredBroker.run(
            {
                ownerId: 'djvu-engine',
                kind: 'djvu-engine',
                priority: 'user',
                admissionClass: 'leaf',
                resources: leafResources,
                ...(signal === undefined ? {} : {signal}),
            },
            ({onTerminationProof}) => {
                admitted = true;
                const mergedProof = mergeTerminationProofSinks(onTerminationProof, options?.onTerminationProof);
                return pool.request<TType>(payload, {
                    ...(signal === undefined ? {} : {signal}),
                    ...(timeoutMs === undefined ? {} : {timeoutMs}),
                    ...(mergedProof === undefined ? {} : {onTerminationProof: mergedProof}),
                    serializeLargeRender,
                });
            },
        );
    } catch (error) {
        throw !admitted && signal?.aborted ? abortErrorFromSignal(signal) : error;
    }
}

export function shutdownDjvuEnginePool() {
    sharedPool?.shutdown();
    sharedPool = null;
}
