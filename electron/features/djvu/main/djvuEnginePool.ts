import { readWasmFileIdentity, WasmIntegrityError, isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { lstat, mkdtemp, open, rm, type FileHandle } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as electron from 'electron';
import {
    DJVU_RENDER_MIN_RESIDENT_BYTES,
    DJVU_RENDER_SERIALIZE_THRESHOLD_BYTES,
    estimateDjvuRenderResidentBytes,
} from '@contracts/djvuEngine';
import { resolveConstrainedIdleStatefulLaneTtlMs, type IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    mergeTerminationProofSinks,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { abortErrorFromSignal, raceWithAbortSignal } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import {
    notifyDesktopEngineFamilyLaneIdle,
    openDesktopEngineLane,
    registerDesktopEngineFamilyIdleLanePolicy,
    type IDesktopEngineLane,
    type IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import { isDesktopEngineHostError, type IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { isSameFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import { captureManagedScratchTerminationProofSink } from '@electron/utils/managedScratchTemp';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import {
    DJVU_ENGINE_MAX_RESPONSE_BYTES,
    type IDjvuEngineStagedResponse,
    type IDjvuEngineResultMap,
    type TDjvuEngineWireRequest,
    type TDjvuEngineWorkerReply,
    type TDjvuEngineWorkerRequest,
} from '@electron/features/djvu/main/djvuEngineProtocol';

const logger = createLogger('djvu-engine-pool');
const __dirname = dirname(fileURLToPath(import.meta.url));
const ENGINE_IDLE_TTL_MS = 60_000;
const ENGINE_TASK_TIMEOUT_MS = 3 * 60 * 1000;

function tryReadTotalRamBytes(): number {
    try {
        return getHostResourceProfileSnapshot().totalRamBytes;
    } catch {
        return 0;
    }
}

export function resolveDjvuEngineIdleTtlMs(totalRamBytes = tryReadTotalRamBytes()): number {
    return resolveConstrainedIdleStatefulLaneTtlMs(totalRamBytes, ENGINE_IDLE_TTL_MS);
}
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
export const DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST = 4_096;
const RESPONSE_READ_CHUNK_BYTES = 1024 * 1024;

const STAGEABLE_RESPONSE_TYPES: ReadonlySet<TDjvuEngineWorkerRequest['type']> = new Set([
    'getDocInfo',
    'getPageSizes',
    'getPageStructures',
    'getOutline',
    'getMetadata',
    'getPageText',
]);

interface IDjvuPageDimensions {
    width: number;
    height: number;
}

type TDjvuEngineRequestPayloadMap = {
    [TRequest in TDjvuEngineWorkerRequest as TRequest['type']]: Omit<TRequest, 'id'>;
};
type TDjvuEngineRequestPayload = TDjvuEngineRequestPayloadMap[TDjvuEngineWorkerRequest['type']];

export type TDjvuEngineLaneFactory = (
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
) => IDesktopEngineLane;

interface IRunDjvuEngineBaseOptions {
    signal?: AbortSignal;
    timeoutMs?: number;
    /** Receives worker termination proof before a canceled/errored request rejects. */
    onTerminationProof?: TTerminationProofSink;
    /** Optional intrinsic page dimensions when already known by the caller for K7 render sizing. */
    sourcePageSize?: IDjvuPageDimensions;
}

export type TRunDjvuEngineOptions =
    | (IRunDjvuEngineBaseOptions & {
          /**
           * Owning broker run context (`broker`, `lease`, `onTerminationProof`).
           * While `broker.isRunningLease(lease)` holds, the engine runs under that
           * lease instead of taking a fresh `leaf` lease, and forwards worker
           * termination proofs to `brokerRun.onTerminationProof`.
           */
          brokerRun: IJobBrokerRunContext;
          /** Optional fallback admission timeout if `brokerRun` is no longer active when executed. */
          memoryAdmissionTimeoutMs?: number | null;
      })
    | (IRunDjvuEngineBaseOptions & {
          brokerRun?: undefined;
          /**
           * Explicit broker admission deadline (ms) while memory-blocked before execution begins:
           * positive finite ms for bounded interactive waits, or `null` for unbounded batch/background waits.
           */
          memoryAdmissionTimeoutMs: number | null;
      });

interface IDjvuPoolWorker {
    lane: IDesktopEngineLane;
    busy: boolean;
    ending: boolean;
    exited: boolean;
    lastDjvuPath: string | null;
    /** Resolves `true` only once the lane has actually exited (used for broker lease accounting). */
    exitProof: Promise<boolean>;
    resolveExitProof: () => void;
    /** Resolves `true` if exit was confirmed during `terminate()`, or `false` if `terminate()` rejected while still alive. */
    terminationAttempt?: Promise<boolean>;
    heapBytes: number;
    idleTimer?: NodeJS.Timeout;
}

/** The DjVuLibre WASM engine bundled beside the renderer (unpacked from ASAR in packaged builds). */
export function resolveDjvuEngineDir() {
    if ((electron as { app?: { isPackaged?: boolean } }).app?.isPackaged === true) {
        return join(process.resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm');
    }
    const candidates = [
        join(__dirname, '..', 'public', 'wasm'),
        join(process.cwd(), 'public', 'wasm'),
        join(__dirname, '..', '..', '..', '..', 'public', 'wasm'),
    ];
    return candidates.find((dir) => existsSync(join(dir, 'evb-djvulibre.wasm'))) ?? candidates[0]!;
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

function isValidFileIdentity(value: unknown): value is IFileIdentity {
    if (typeof value !== 'object' || value === null) {
        return false;
    }
    const candidate = value as Record<string, unknown>;
    return (
        typeof candidate.dev === 'string' &&
        typeof candidate.ino === 'string' &&
        typeof candidate.size === 'string' &&
        typeof candidate.mtimeNs === 'string'
    );
}

function isValidStagedResponse(value: unknown): value is IDjvuEngineStagedResponse {
    if (typeof value !== 'object' || value === null) {
        return false;
    }
    const candidate = value as Record<string, unknown>;
    return (
        typeof candidate.path === 'string' &&
        candidate.path.length > 0 &&
        typeof candidate.bytes === 'number' &&
        Number.isSafeInteger(candidate.bytes) &&
        candidate.bytes >= 0 &&
        isValidFileIdentity(candidate.identity)
    );
}

async function readAuthorizedStagedJsonResponse(
    expectedPath: string,
    maxBytes: number,
    staged: unknown,
    cancelSignal?: AbortSignal,
): Promise<unknown> {
    let handle: FileHandle | null = null;
    let deferredCleanup = false;
    try {
        if (!isValidStagedResponse(staged)) {
            throw new Error('DjVu engine returned an invalid staged response descriptor');
        }
        if (staged.path !== expectedPath) {
            throw new Error('DjVu engine returned an unauthorized staged response path');
        }
        if (staged.bytes > maxBytes) {
            throw new RangeError(`DjVu staged response (${staged.bytes} bytes) exceeds the ${maxBytes}-byte limit`);
        }
        if (cancelSignal?.aborted) {
            throw abortErrorFromSignal(cancelSignal);
        }
        const entryStat = await raceWithAbortSignal(lstat(expectedPath, { bigint: true }), cancelSignal);
        if (entryStat.isSymbolicLink() || !entryStat.isFile()) {
            throw new Error('DjVu staged response path is not a regular file');
        }
        if (cancelSignal?.aborted) {
            throw abortErrorFromSignal(cancelSignal);
        }
        const openPromise = open(expectedPath, 'r');
        try {
            handle = await raceWithAbortSignal(openPromise, cancelSignal);
        } catch (error) {
            deferredCleanup = true;
            void openPromise
                .then((opened) => opened.close().catch(() => undefined))
                .catch(() => undefined)
                .then(() => rm(expectedPath, { force: true }).catch(() => undefined));
            throw error;
        }
        const fdStatPromise = handle.stat({ bigint: true });
        let fdStat;
        try {
            fdStat = await raceWithAbortSignal(fdStatPromise, cancelSignal);
        } catch (error) {
            const handleToClose = handle;
            handle = null;
            deferredCleanup = true;
            void fdStatPromise
                .catch(() => undefined)
                .then(() => handleToClose.close().catch(() => undefined))
                .then(() => rm(expectedPath, { force: true }).catch(() => undefined));
            throw error;
        }
        if (!fdStat.isFile()) {
            throw new Error('DjVu staged response handle is not a regular file');
        }
        const actualIdentity: IFileIdentity = {
            dev: fdStat.dev.toString(),
            ino: fdStat.ino.toString(),
            size: fdStat.size.toString(),
            mtimeNs: fdStat.mtimeNs.toString(),
        };
        if (!isSameFileIdentity(actualIdentity, staged.identity) || fdStat.size !== BigInt(staged.bytes)) {
            throw new Error('DjVu staged response witness mismatch');
        }
        const buffer = Buffer.allocUnsafe(staged.bytes);
        let offset = 0;
        while (offset < staged.bytes) {
            if (cancelSignal?.aborted) {
                throw abortErrorFromSignal(cancelSignal);
            }
            const toRead = Math.min(RESPONSE_READ_CHUNK_BYTES, staged.bytes - offset);
            const readPromise = handle.read(buffer, offset, toRead, offset);
            let bytesRead: number;
            try {
                ({ bytesRead } = await raceWithAbortSignal(readPromise, cancelSignal));
            } catch (error) {
                const handleToClose = handle;
                handle = null;
                deferredCleanup = true;
                void readPromise
                    .catch(() => undefined)
                    .then(() => handleToClose.close().catch(() => undefined))
                    .then(() => rm(expectedPath, { force: true }).catch(() => undefined));
                throw error;
            }
            if (bytesRead <= 0) {
                throw new Error('DjVu staged response ended unexpectedly');
            }
            offset += bytesRead;
        }
        if (cancelSignal?.aborted) {
            throw abortErrorFromSignal(cancelSignal);
        }
        const parsed = JSON.parse(buffer.toString('utf8')) as unknown;
        if (cancelSignal?.aborted) {
            throw abortErrorFromSignal(cancelSignal);
        }
        return parsed;
    } finally {
        if (handle !== null) {
            await handle.close().catch(() => undefined);
        }
        if (!deferredCleanup) {
            await rm(expectedPath, { force: true }).catch(() => undefined);
        }
    }
}

function defaultOpenDjvuLane(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane {
    return openDesktopEngineLane('djvu', start, options);
}

class DjvuEnginePool {
    private readonly workers = new Set<IDjvuPoolWorker>();
    private readonly waiters: Array<() => void> = [];
    private readonly registeredReclaimBrokers = new WeakSet<NonNullable<ReturnType<typeof getConfiguredMainJobBroker>>>();
    private readonly unregisterReclaimers: Array<() => void> = [];
    private unregisterFamilyIdlePolicy: (() => void) | null = null;
    private readonly pageSizeCache = new Map<string, Map<number, IDjvuPageDimensions>>();
    private readonly pendingResponseCleanups = new Set<Promise<void>>();
    private responseDirPromise: Promise<string> | null = null;
    private responseDirPath: string | null = null;
    private nextId = 1;
    private pendingStarts = 0;
    private largeRenderActive = false;
    private closed = false;

    private readonly openLane: TDjvuEngineLaneFactory;
    private readonly resolveEngineDirFn: () => string;

    public constructor(openLane: TDjvuEngineLaneFactory = defaultOpenDjvuLane, resolveEngineDirFn: () => string = resolveDjvuEngineDir) {
        this.openLane = openLane;
        this.resolveEngineDirFn = resolveEngineDirFn;
        this.unregisterFamilyIdlePolicy = registerDesktopEngineFamilyIdleLanePolicy('djvu', {
            hasProtectedLanes: () =>
                this.pendingStarts > 0 ||
                this.waiters.length > 0 ||
                [...this.workers].some((entry) => !entry.ending && !entry.exited && entry.busy),
            hasReclaimableIdleLanes: () => [...this.workers].some((entry) => !entry.ending && !entry.exited && !entry.busy),
            reclaimIdleLanes: () => {
                for (const entry of [...this.workers]) {
                    if (!entry.ending && !entry.exited && !entry.busy) {
                        void this.endWorker(entry);
                    }
                }
            },
        });
    }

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

    private ensureResponseDir(): Promise<string> {
        if (this.responseDirPromise === null) {
            const pending = mkdtemp(join(getAppTempDir(), 'evb-djvu-reply-'))
                .then((dir) => {
                    if (this.responseDirPromise === pending && !this.closed) {
                        this.responseDirPath = dir;
                    }
                    return dir;
                })
                .catch((error: unknown) => {
                    if (this.responseDirPromise === pending) {
                        this.responseDirPromise = null;
                    }
                    throw error;
                });
            this.responseDirPromise = pending;
        }
        return this.responseDirPromise;
    }

    private scheduleResponseCleanupAfterExit(exitProof: Promise<boolean>, responsePath: string) {
        const cleanup = exitProof
            .then(() => rm(responsePath, { force: true }).catch(() => undefined))
            .finally(() => {
                this.pendingResponseCleanups.delete(cleanup);
            });
        this.pendingResponseCleanups.add(cleanup);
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
        docPages.set(pageNumber, { width, height });
    }

    private getCachedPageSize(djvuPath: string, pageNumber: number): IDjvuPageDimensions | undefined {
        return this.pageSizeCache.get(djvuPath)?.get(pageNumber);
    }

    private recordResultPageSizes(payload: TDjvuEngineRequestPayload, result: unknown) {
        if (payload.type === 'getPageInfo' && result && typeof result === 'object') {
            const info = result as { width?: unknown; height?: unknown };
            if (typeof info.width === 'number' && typeof info.height === 'number') {
                this.recordPageSize(payload.djvuPath, payload.pageNumber, info.width, info.height);
            }
            return;
        }
        if (payload.type === 'getPageSizes' && Array.isArray(result)) {
            const pageNumbers = payload.pageNumbers;
            for (let index = 0; index < result.length; index += 1) {
                const item = result[index] as { width?: unknown; height?: unknown } | undefined;
                const pageNumber = pageNumbers ? pageNumbers[index] : index + 1;
                if (pageNumber !== undefined && item && typeof item.width === 'number' && typeof item.height === 'number') {
                    this.recordPageSize(payload.djvuPath, pageNumber, item.width, item.height);
                }
            }
            return;
        }
        if (payload.type === 'getPageStructures' && Array.isArray(result)) {
            for (const item of result as Array<{ pageNumber?: unknown; info?: { width?: unknown; height?: unknown } | null }>) {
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

    private endWorker(entry: IDjvuPoolWorker): { terminationAttempt: Promise<boolean>; exitProof: Promise<boolean> } {
        if (entry.terminationAttempt) {
            return {
                terminationAttempt: entry.terminationAttempt,
                exitProof: entry.exitProof,
            };
        }
        entry.ending = true;
        entry.busy = true;
        clearTimeout(entry.idleTimer);
        if (entry.exited || entry.lane.exited) {
            entry.exited = true;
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
                entry.lane.off('exit', onLaneExit);
                if (proven) {
                    entry.exited = true;
                    entry.resolveExitProof();
                    if (this.workers.delete(entry)) {
                        this.wakeWaiters();
                    }
                }
                resolveAttempt(proven);
            };
            const onLaneExit = () => settle(true);
            entry.lane.once('exit', onLaneExit);
            if (entry.exited || entry.lane.exited) {
                settle(true);
                return;
            }
            Promise.resolve()
                .then(() => entry.lane.terminate())
                .then(
                    () => {
                        if (entry.exited || entry.lane.exited) {
                            settle(true);
                        }
                    },
                    (error) => {
                        logger.warn('DjVu engine lane termination failed', {
                            error: getErrorMessage(error),
                        });
                        settle(entry.exited || entry.lane.exited);
                    },
                );
        });
        return {
            terminationAttempt: entry.terminationAttempt,
            exitProof: entry.exitProof,
        };
    }

    private parkWorker(entry: IDjvuPoolWorker): { terminationAttempt: Promise<boolean>; exitProof: Promise<boolean> } | null {
        if (entry.ending || entry.exited || entry.lane.exited || this.closed || entry.heapBytes > ENGINE_HIGH_WATER_HEAP_BYTES) {
            return this.endWorker(entry);
        }
        entry.busy = false;
        entry.idleTimer = setTimeout(() => {
            void this.endWorker(entry);
        }, resolveDjvuEngineIdleTtlMs());
        entry.idleTimer.unref();
        notifyDesktopEngineFamilyLaneIdle('djvu');
        this.wakeWaiters();
        return null;
    }

    private async buildLaneStartDescriptor(): Promise<IDesktopEngineLaneStartDescriptor> {
        const engineDir = this.resolveEngineDirFn();
        const wasmPath = join(engineDir, 'evb-djvulibre.wasm');
        const expectedFileIdentity = await readWasmFileIdentity(wasmPath).catch(() => null);
        return {
            kind: 'djvu',
            wasm: {
                role: 'djvu',
                filePath: wasmPath,
                ...(expectedFileIdentity !== null ? { expectedFileIdentity } : {}),
                cache: true,
            },
            resourceLimits: WORKER_RESOURCE_LIMITS,
            workerData: { engineDir },
        };
    }

    private createPoolEntry(lane: IDesktopEngineLane): IDjvuPoolWorker {
        const exitDeferred = Promise.withResolvers<boolean>();
        const entry: IDjvuPoolWorker = {
            lane,
            busy: true,
            ending: false,
            exited: lane.exited,
            lastDjvuPath: null,
            exitProof: exitDeferred.promise,
            resolveExitProof: () => exitDeferred.resolve(true),
            heapBytes: 0,
        };
        lane.on('error', () => {
            void this.endWorker(entry);
        });
        lane.on('exit', () => {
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
        if (entry.exited) {
            entry.resolveExitProof();
        }
        this.workers.add(entry);
        return entry;
    }

    private selectIdleWorker(djvuPath: string): IDjvuPoolWorker | undefined {
        let fallback: IDjvuPoolWorker | undefined;
        for (const entry of this.workers) {
            if (entry.busy || entry.ending || entry.exited || entry.lane.exited) {
                continue;
            }
            if (entry.lastDjvuPath === djvuPath) {
                return entry;
            }
            fallback ??= entry;
        }
        return fallback;
    }

    private async acquire(
        djvuPath: string,
        signal: AbortSignal | undefined,
        serializeLargeRender: boolean,
        onTerminationProof?: TTerminationProofSink,
        scratchProofSink?: TTerminationProofSink,
    ): Promise<IDjvuPoolWorker> {
        let startingSlot = false;
        let reservedPlaceholder: IDjvuPoolWorker | null = null;
        try {
            for (;;) {
                if (signal?.aborted) {
                    throw abortErrorFromSignal(signal);
                }
                if (this.closed) {
                    throw new Error('The DjVu engine pool was shut down');
                }
                if (!serializeLargeRender || !this.largeRenderActive) {
                    const idle = this.selectIdleWorker(djvuPath);
                    if (idle) {
                        clearTimeout(idle.idleTimer);
                        idle.busy = true;
                        idle.lastDjvuPath = djvuPath;
                        if (serializeLargeRender) {
                            this.largeRenderActive = true;
                        }
                        return idle;
                    }
                    if (this.workers.size + this.pendingStarts < getPoolSize()) {
                        this.pendingStarts += 1;
                        if (serializeLargeRender) {
                            this.largeRenderActive = true;
                        }
                        let entry: IDjvuPoolWorker;
                        let promoted = false;
                        try {
                            const startDescriptor = await raceWithAbortSignal(this.buildLaneStartDescriptor(), signal);
                            if (signal?.aborted) {
                                throw abortErrorFromSignal(signal);
                            }
                            if (this.closed) {
                                throw new Error('The DjVu engine pool was shut down');
                            }
                            const lane = this.openLane(startDescriptor, {
                                ...(signal === undefined ? {} : { signal }),
                            });
                            entry = this.createPoolEntry(lane);
                            promoted = true;
                        } finally {
                            this.pendingStarts -= 1;
                            if (!promoted) {
                                if (serializeLargeRender) {
                                    this.largeRenderActive = false;
                                }
                                this.wakeWaiters();
                            }
                        }
                        entry.lastDjvuPath = djvuPath;
                        reservedPlaceholder = entry;
                        startingSlot = true;
                        try {
                            await raceWithAbortSignal(entry.lane.ready, signal);
                        } catch (error) {
                            const { terminationAttempt, exitProof } = this.endWorker(entry);
                            if (serializeLargeRender) {
                                void exitProof.then(() => {
                                    this.largeRenderActive = false;
                                    this.wakeWaiters();
                                });
                            }
                            onTerminationProof?.(exitProof);
                            const proven = await terminationAttempt;
                            if (!proven) {
                                scratchProofSink?.(exitProof);
                            }
                            const resolvedError = signal?.aborted
                                ? abortErrorFromSignal(signal)
                                : isWasmIntegrityError(error) || isDesktopEngineHostError(error)
                                  ? error
                                  : error instanceof Error
                                    ? error
                                    : new Error(getErrorMessage(error));
                            throw proven
                                ? resolvedError
                                : markUnprovenNativeTermination(resolvedError, 'DjVu engine lane termination could not be confirmed');
                        }
                        if (this.closed) {
                            const { exitProof } = this.endWorker(entry);
                            if (serializeLargeRender) {
                                void exitProof.then(() => {
                                    this.largeRenderActive = false;
                                    this.wakeWaiters();
                                });
                            }
                            throw new Error('The DjVu engine pool was shut down');
                        }
                        reservedPlaceholder = null;
                        startingSlot = false;
                        return entry;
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
                    signal?.addEventListener('abort', wake, { once: true });
                });
            }
        } catch (error) {
            if (startingSlot && reservedPlaceholder !== null) {
                void this.endWorker(reservedPlaceholder);
            }
            throw error;
        }
    }

    public async request<TType extends TDjvuEngineWorkerRequest['type']>(
        payload: TDjvuEngineRequestPayloadMap[TType] & { type: TType },
        options: {
            signal?: AbortSignal;
            timeoutMs?: number;
            onTerminationProof?: TTerminationProofSink;
            serializeLargeRender?: boolean;
        } = {},
    ): Promise<IDjvuEngineResultMap[TType]> {
        const typedPayload = payload as TDjvuEngineRequestPayload;
        if (
            (typedPayload.type === 'getPageSizes' || typedPayload.type === 'getPageStructures') &&
            typedPayload.pageNumbers !== undefined &&
            typedPayload.pageNumbers.length > DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST
        ) {
            const { pageNumbers } = typedPayload;
            const timeoutMs = options.timeoutMs ?? ENGINE_TASK_TIMEOUT_MS;
            const started = performance.now();
            const combined: unknown[] = [];
            for (let offset = 0; offset < pageNumbers.length; offset += DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST) {
                if (options.signal?.aborted) {
                    throw abortErrorFromSignal(options.signal);
                }
                const remainingTimeoutMs = Math.max(0, timeoutMs - (performance.now() - started));
                if (offset > 0 && remainingTimeoutMs === 0) {
                    throw new Error('DjVuLibre engine timed out');
                }
                const pageSlice = pageNumbers.slice(offset, offset + DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST);
                const sliceOptions = {
                    ...options,
                    timeoutMs: remainingTimeoutMs,
                };
                const sliceResult =
                    typedPayload.type === 'getPageSizes'
                        ? await this.requestSingle<'getPageSizes'>({ ...typedPayload, pageNumbers: pageSlice }, sliceOptions)
                        : await this.requestSingle<'getPageStructures'>({ ...typedPayload, pageNumbers: pageSlice }, sliceOptions);
                combined.push(...sliceResult);
            }
            return combined as IDjvuEngineResultMap[TType];
        }
        return this.requestSingle<TType>(payload, options);
    }

    private async requestSingle<TType extends TDjvuEngineWorkerRequest['type']>(
        payload: TDjvuEngineRequestPayloadMap[TType] & { type: TType },
        options: {
            signal?: AbortSignal;
            timeoutMs?: number;
            onTerminationProof?: TTerminationProofSink;
            serializeLargeRender?: boolean;
        } = {},
    ): Promise<IDjvuEngineResultMap[TType]> {
        const { signal, timeoutMs = ENGINE_TASK_TIMEOUT_MS, onTerminationProof, serializeLargeRender = false } = options;
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        if (this.closed) {
            throw new Error('The DjVu engine pool was shut down');
        }
        const scratchProofSink = captureManagedScratchTerminationProofSink();
        const started = performance.now();
        const deadline = new AbortController();
        const acquisitionTimer = setTimeout(() => deadline.abort(new Error('DjVuLibre engine timed out')), timeoutMs);
        acquisitionTimer.unref();
        let entry: IDjvuPoolWorker;
        let responseDir: string | undefined;
        try {
            const combinedSignal = signal ? AbortSignal.any([signal, deadline.signal]) : deadline.signal;
            // Create the staged response directory before reserving a lane so a
            // directory setup failure (e.g. ENOSPC) never strands a busy lane.
            if (STAGEABLE_RESPONSE_TYPES.has(payload.type)) {
                responseDir = await raceWithAbortSignal(this.ensureResponseDir(), combinedSignal);
            }
            entry = await this.acquire(payload.djvuPath, combinedSignal, serializeLargeRender, onTerminationProof, scratchProofSink);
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
        const { lane } = entry;
        const responsePath = responseDir !== undefined ? join(responseDir, `djvu-reply-${id}-${randomUUID()}.json`) : undefined;

        return new Promise<IDjvuEngineResultMap[TType]>((resolvePromise, rejectPromise) => {
            let settled = false;
            let terminating = false;
            let replyReceived = false;
            let readingStagedResponse = false;
            let pendingAbortError: Error | null = null;
            let abortGraceTimer: NodeJS.Timeout | null = null;
            const stagedReadAbort = new AbortController();
            const detachLaneListeners = () => {
                if (abortGraceTimer !== null) {
                    clearTimeout(abortGraceTimer);
                    abortGraceTimer = null;
                }
                lane.off('message', onMessage);
                lane.off('error', onError);
                lane.off('exit', onExit);
            };
            const cleanup = () => {
                clearTimeout(timer);
                signal?.removeEventListener('abort', onAbort);
                detachLaneListeners();
            };
            const finish = (error: Error | null, result?: IDjvuEngineResultMap[TType]) => {
                if (settled) {
                    return;
                }
                settled = true;
                cleanup();
                if (error) {
                    rejectPromise(error);
                } else {
                    resolvePromise(result as IDjvuEngineResultMap[TType]);
                }
            };
            const failAfterExit = (baseError: Error) => {
                if (settled || terminating) {
                    return;
                }
                terminating = true;
                cleanup();
                const { terminationAttempt, exitProof } = this.endWorker(entry);
                if (responsePath !== undefined) {
                    this.scheduleResponseCleanupAfterExit(exitProof, responsePath);
                }
                void exitProof.then(() => {
                    releaseLargeRender();
                });
                // Keep the broker lease charged until the lane actually exits (even after a late exit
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
            const onMessage = (rawReply: unknown) => {
                const reply = rawReply as TDjvuEngineWorkerReply | null | undefined;
                if (!reply || typeof reply !== 'object' || reply.id !== id) {
                    return;
                }
                replyReceived = true;
                // The retained capacity decides the lane's retirement at parking.
                entry.heapBytes = reply.memory?.retainedLinearBytes ?? reply.heapBytes;
                // Detach lane listeners before parking or retiring the lane, while keeping
                // the abort listener and deadline timer active through staged response read.
                detachLaneListeners();
                const settleReply = async (provenRetirement: boolean) => {
                    if (settled) {
                        if (responsePath !== undefined) {
                            await rm(responsePath, { force: true }).catch(() => undefined);
                        }
                        return;
                    }
                    const cancelError = pendingAbortError ?? (signal?.aborted ? abortErrorFromSignal(signal) : null);
                    if (cancelError !== null) {
                        if (responsePath !== undefined) {
                            await rm(responsePath, { force: true }).catch(() => undefined);
                        }
                        const abortErr = provenRetirement
                            ? cancelError
                            : markUnprovenNativeTermination(cancelError, 'DjVu engine worker termination could not be confirmed');
                        finish(abortErr);
                        return;
                    }
                    if (reply.ok) {
                        if (!provenRetirement) {
                            if (responsePath !== undefined) {
                                await rm(responsePath, { force: true }).catch(() => undefined);
                            }
                            finish(
                                markUnprovenNativeTermination(
                                    new Error('DjVu engine worker high-water retirement could not be confirmed'),
                                    'DjVu engine worker termination could not be confirmed',
                                ),
                            );
                            return;
                        }
                        let resolvedResult: unknown;
                        try {
                            if (reply.stagedResult !== undefined) {
                                if (responsePath === undefined) {
                                    throw new Error('DjVu engine returned an unexpected staged response');
                                }
                                readingStagedResponse = true;
                                resolvedResult = await readAuthorizedStagedJsonResponse(
                                    responsePath,
                                    DJVU_ENGINE_MAX_RESPONSE_BYTES,
                                    reply.stagedResult,
                                    stagedReadAbort.signal,
                                );
                            } else {
                                resolvedResult = reply.result;
                            }
                        } catch (error) {
                            finish(
                                pendingAbortError ??
                                    (signal?.aborted
                                        ? abortErrorFromSignal(signal)
                                        : error instanceof Error
                                          ? error
                                          : new Error(getErrorMessage(error))),
                            );
                            return;
                        } finally {
                            readingStagedResponse = false;
                        }
                        if (settled) {
                            return;
                        }
                        const postReadCancelError = pendingAbortError ?? (signal?.aborted ? abortErrorFromSignal(signal) : null);
                        if (postReadCancelError !== null) {
                            finish(postReadCancelError);
                            return;
                        }
                        this.recordResultPageSizes(payload as TDjvuEngineRequestPayload, resolvedResult);
                        finish(null, resolvedResult as IDjvuEngineResultMap[TType]);
                    } else {
                        if (responsePath !== undefined) {
                            await rm(responsePath, { force: true }).catch(() => undefined);
                        }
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
                    void settleReply(true);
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
                    void settleReply(proven);
                });
            };
            const onError = (error: Error) => {
                const cause = isDesktopEngineHostError(error) || isWasmIntegrityError(error) ? error : error;
                failAfterExit(
                    pendingAbortError ??
                        (isWasmIntegrityError(cause) ? cause : new Error(`DjVu engine worker failed: ${cause.message}`, { cause })),
                );
            };
            const onExit = (code: number) => {
                entry.exited = true;
                const hostFailure = lane.failure;
                failAfterExit(
                    pendingAbortError ??
                        (hostFailure
                            ? isWasmIntegrityError(hostFailure)
                                ? hostFailure
                                : new Error(`DjVu engine worker exited with code ${code}: ${hostFailure.message}`, { cause: hostFailure })
                            : new Error(`DjVu engine worker exited with code ${code}`)),
                );
            };
            const onAbort = () => {
                if (settled) {
                    return;
                }
                const abortError = signal ? abortErrorFromSignal(signal) : new DOMException('DjVu operation canceled', 'AbortError');
                if (replyReceived) {
                    pendingAbortError ??= abortError;
                    if (readingStagedResponse) {
                        stagedReadAbort.abort(abortError);
                        finish(abortError);
                    }
                    return;
                }
                if (terminating || pendingAbortError !== null) {
                    return;
                }
                pendingAbortError = abortError;
                clearTimeout(timer);
                try {
                    lane.cancel({ requestId: id, reason: abortError.message });
                } catch {
                    // Lane may already be closing.
                }
                const graceMs = Math.min(DJVU_ENGINE_ABORT_GRACE_MS, Math.max(0, timeoutMs));
                if (this.closed || entry.ending || entry.exited || graceMs === 0) {
                    failAfterExit(abortError);
                    return;
                }
                // Let fast in-flight decode steps finish and return the warm WASM lane to
                // the pool; escalate to forced lane end only if it does not settle in time.
                abortGraceTimer = setTimeout(() => {
                    failAfterExit(abortError);
                }, graceMs);
                abortGraceTimer.unref();
            };
            const timer = setTimeout(() => {
                const timeoutError = new Error('DjVuLibre engine timed out');
                if (replyReceived) {
                    pendingAbortError ??= timeoutError;
                    if (readingStagedResponse) {
                        stagedReadAbort.abort(timeoutError);
                        finish(timeoutError);
                    }
                    return;
                }
                failAfterExit(timeoutError);
            }, remainingMs);
            timer.unref();

            lane.on('message', onMessage);
            lane.on('error', onError);
            lane.on('exit', onExit);
            signal?.addEventListener('abort', onAbort, { once: true });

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
            if (lane.failure !== undefined) {
                onError(lane.failure);
                return;
            }
            if (lane.exited) {
                onExit(1);
                return;
            }
            try {
                const wireRequest: TDjvuEngineWireRequest = {
                    ...payload,
                    id,
                    ...(responsePath !== undefined
                        ? {
                              responsePath,
                              responseMaxBytes: DJVU_ENGINE_MAX_RESPONSE_BYTES,
                          }
                        : {}),
                } as TDjvuEngineWireRequest;
                lane.postMessage(wireRequest, { requestId: id });
            } catch (error) {
                failAfterExit(error instanceof Error ? error : new Error(getErrorMessage(error)));
            }
        });
    }

    public shutdown() {
        this.closed = true;
        this.largeRenderActive = false;
        this.pageSizeCache.clear();
        this.unregisterFamilyIdlePolicy?.();
        this.unregisterFamilyIdlePolicy = null;
        for (const unregister of this.unregisterReclaimers.splice(0)) {
            unregister();
        }
        const exitProofs: Promise<unknown>[] = [];
        for (const entry of [...this.workers]) {
            exitProofs.push(this.endWorker(entry).exitProof);
        }
        this.wakeWaiters();
        const dirToRemove = this.responseDirPath;
        const pendingDir = this.responseDirPromise;
        this.responseDirPath = null;
        this.responseDirPromise = null;
        if (dirToRemove !== null || pendingDir !== null) {
            void Promise.allSettled([...exitProofs, ...this.pendingResponseCleanups]).then(async () => {
                const resolvedDir = dirToRemove ?? (pendingDir ? await pendingDir.catch(() => null) : null);
                if (resolvedDir !== null) {
                    await rm(resolvedDir, { recursive: true, force: true }).catch(() => undefined);
                }
            });
        }
    }
}

let customLaneFactory: TDjvuEngineLaneFactory | null = null;
let sharedPool: DjvuEnginePool | null = null;

function getPool() {
    sharedPool ??= new DjvuEnginePool(customLaneFactory ?? defaultOpenDjvuLane);
    return sharedPool;
}

/** Test-only seam to inject a controlled hosted lane factory without mocking Electron internals. */
export function setDjvuEngineLaneFactoryForTests(factory: TDjvuEngineLaneFactory | null) {
    sharedPool?.shutdown();
    sharedPool = null;
    customLaneFactory = factory;
}

export async function runDjvuEngine<TType extends TDjvuEngineWorkerRequest['type']>(
    payload: TDjvuEngineRequestPayloadMap[TType] & { type: TType },
    options: TRunDjvuEngineOptions,
): Promise<IDjvuEngineResultMap[TType]> {
    const signal = options.signal;
    const timeoutMs = options.timeoutMs;
    const pool = getPool();
    const configuredBroker = getConfiguredMainJobBroker();
    if (configuredBroker !== null) {
        pool.ensureBrokerReclaimer(configuredBroker);
    }
    const requiredResidentBytes = pool.resolveRequestResidentBytes(payload as TDjvuEngineRequestPayload, options.sourcePageSize);
    const serializeLargeRender = payload.type === 'renderPageToFile' && requiredResidentBytes > DJVU_RENDER_SERIALIZE_THRESHOLD_BYTES;
    const heldLease = getActiveJobBrokerLease(options.brokerRun, configuredBroker ?? undefined);
    const callerTerminationProof =
        heldLease === undefined
            ? options.onTerminationProof
            : mergeTerminationProofSinks(options.brokerRun?.onTerminationProof, options.onTerminationProof);

    if (heldLease !== undefined || configuredBroker === null) {
        return pool.request<TType>(payload, {
            ...(signal === undefined ? {} : { signal }),
            ...(timeoutMs === undefined ? {} : { timeoutMs }),
            ...(callerTerminationProof === undefined ? {} : { onTerminationProof: callerTerminationProof }),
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
                memoryAdmissionTimeoutMs: options.memoryAdmissionTimeoutMs === undefined ? null : options.memoryAdmissionTimeoutMs,
                ...(signal === undefined ? {} : { signal }),
            },
            ({ onTerminationProof }) => {
                admitted = true;
                const mergedProof = mergeTerminationProofSinks(onTerminationProof, options.onTerminationProof);
                return pool.request<TType>(payload, {
                    ...(signal === undefined ? {} : { signal }),
                    ...(timeoutMs === undefined ? {} : { timeoutMs }),
                    ...(mergedProof === undefined ? {} : { onTerminationProof: mergedProof }),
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
