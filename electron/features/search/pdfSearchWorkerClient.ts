import { readWasmFileIdentity } from '@node-runtime/verifiedWasmLoader';
import { randomUUID } from 'node:crypto';
import { renameSync, rmSync, statSync } from 'node:fs';
import { lstat, mkdtemp, open, rm, type FileHandle } from 'node:fs/promises';
import { join } from 'node:path';
import { isConstrainedHostMemory, resolveConstrainedIdleStatefulLaneTtlMs } from '@contracts/hostResourceProfile';
import { isAbortError } from '@contracts/isAbortError';
import { NATIVE_ERROR_CODES, type TNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_SEARCH_WASM_MAX_INDEX_BYTES } from '@contracts/searchIndexWire';
import { PdfSearchNativeError } from '@electron/features/search/pdfSearchNativeError';
import { resolvePdfSearchWasmPath } from '@electron/features/search/pdfSearchWasmArtifact';
import type {
    IPdfSearchStagedIndexResult,
    IPdfSearchStagedResponseResult,
    IWorkerIndexFileStamp,
    TPdfSearchWorkerCommand,
} from '@electron/features/search/pdfSearchWorkerOps';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import { getAppTempDir } from '@electron/utils/appTempDir';
import {
    notifyDesktopEngineFamilyLaneIdle,
    openDesktopEngineLane,
    registerDesktopEngineFamilyIdleLanePolicy,
    type IDesktopEngineLane,
    type IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import { isDesktopEngineHostError, type IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { isSameFileIdentity, readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import { WasmJob } from '@wasm-runtime/wasmJobTelemetry';

const MAX_WARM_WORKERS = 2;
const WORKER_IDLE_TTL_MS = 30_000;

function readHostTotalRamBytes(): number {
    try {
        return getHostResourceProfileSnapshot().totalRamBytes ?? 0;
    } catch {
        return 0;
    }
}

export function resolvePdfSearchMaxWarmWorkers(totalRamBytes = readHostTotalRamBytes()): number {
    return isConstrainedHostMemory(totalRamBytes) ? 1 : MAX_WARM_WORKERS;
}

export function resolvePdfSearchWorkerIdleTtlMs(totalRamBytes = readHostTotalRamBytes()): number {
    return resolveConstrainedIdleStatefulLaneTtlMs(totalRamBytes, WORKER_IDLE_TTL_MS);
}
// Matches DEFAULT_NATIVE_COMMAND_TIMEOUT_MS in runNativeCommand.ts (15 minutes).
const DEFAULT_SEARCH_WORKER_TIMEOUT_MS = 15 * 60 * 1_000;
// Maximum delay supported by Node.js setTimeout (32-bit signed integer ms).
const MAX_TIMER_DELAY_MS = 2_147_483_647;
const SEARCH_MAX_STAGED_RESPONSE_BYTES = 64 * 1024 * 1024;
const RESPONSE_READ_CHUNK_BYTES = 1024 * 1024;

export type TPdfSearchLaneFactory = (
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
) => IDesktopEngineLane;

export interface IRunPdfSearchWorkerOptions {
    /**
     * Execution deadline in milliseconds once dispatched to a search lane
     * (defaults to 15 minutes; `0` disables the deadline).
     */
    timeoutMs?: number;
    /** Optional sink notified with the lane exit-proof promise if execution terminates the lane. */
    onTerminationProof?: (proof: Promise<void>) => void;
}

interface IWorkerReply {
    id: number;
    ok: boolean;
    data?: unknown;
    error?: string;
    nativeErrorCode?: TNativeErrorCode;
    telemetry?: unknown;
}

interface IWarmSearchWorker {
    lane: IDesktopEngineLane;
    busy: boolean;
    closed: boolean;
    slotReleased: boolean;
    idleTimer: NodeJS.Timeout | null;
    exitConfirmed: Promise<void>;
    resolveExitConfirmed: () => void;
    terminationStarted: boolean;
    cancelActiveTask: ((reason: unknown) => void) | null;
    lastIndexPath: string | null;
}

interface IQueuedTask {
    command: TPdfSearchWorkerCommand;
    signal: AbortSignal | undefined;
    timeoutMs: number | undefined;
    onTerminationProof: ((proof: Promise<void>) => void) | undefined;
    resolve: (value: unknown) => void;
    reject: (reason: unknown) => void;
    onAbort?: (() => void) | undefined;
    job: WasmJob;
}

function getAbortReason(signal: AbortSignal) {
    return signal.reason ?? new DOMException('The operation was aborted', 'AbortError');
}

function validateTimeoutMs(timeoutMs: number | undefined): number {
    if (timeoutMs === undefined) {
        return DEFAULT_SEARCH_WORKER_TIMEOUT_MS;
    }
    if (typeof timeoutMs !== 'number' || !Number.isFinite(timeoutMs) || timeoutMs < 0 || timeoutMs > MAX_TIMER_DELAY_MS) {
        throw new RangeError(`Invalid search worker timeoutMs: ${String(timeoutMs)}`);
    }
    return timeoutMs;
}

function decodeWorkerError(reply: IWorkerReply) {
    const message = typeof reply.error === 'string' && reply.error.length > 0 ? reply.error : 'evb-pdf-search worker failed';
    if (typeof reply.nativeErrorCode === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(reply.nativeErrorCode)) {
        return new PdfSearchNativeError(reply.nativeErrorCode, message);
    }
    return new Error(message);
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

function isStagedIndexResult(value: unknown): value is IPdfSearchStagedIndexResult {
    if (typeof value !== 'object' || value === null) {
        return false;
    }
    const candidate = value as Record<string, unknown>;
    return (
        candidate.staged === true &&
        typeof candidate.stagedIndexPath === 'string' &&
        typeof candidate.stageBytes === 'number' &&
        Number.isSafeInteger(candidate.stageBytes) &&
        candidate.stageBytes >= 0 &&
        isValidFileIdentity(candidate.stageIdentity) &&
        'coverage' in candidate
    );
}

function isStagedResponseResult(value: unknown): value is IPdfSearchStagedResponseResult {
    if (typeof value !== 'object' || value === null) {
        return false;
    }
    const candidate = value as Record<string, unknown>;
    return (
        candidate.stagedResponse === true &&
        typeof candidate.responsePath === 'string' &&
        typeof candidate.bytes === 'number' &&
        Number.isSafeInteger(candidate.bytes) &&
        candidate.bytes >= 0 &&
        isValidFileIdentity(candidate.identity)
    );
}

async function readAuthorizedStagedSearchResponse(
    expectedPath: string,
    maxBytes: number,
    staged: IPdfSearchStagedResponseResult,
): Promise<unknown> {
    if (staged.responsePath !== expectedPath) {
        throw new PdfSearchNativeError('invalid-request', 'Search worker returned an unauthorized response path');
    }
    if (staged.bytes > maxBytes) {
        throw new PdfSearchNativeError('too-large', `Search staged response (${staged.bytes} bytes) exceeds the ${maxBytes}-byte limit`);
    }
    let handle: FileHandle | null = null;
    try {
        const entryStat = await lstat(expectedPath, { bigint: true });
        if (entryStat.isSymbolicLink() || !entryStat.isFile()) {
            throw new PdfSearchNativeError('io', 'Search staged response path is not a regular file');
        }
        handle = await open(expectedPath, 'r');
        const fdStat = await handle.stat({ bigint: true });
        if (!fdStat.isFile()) {
            throw new PdfSearchNativeError('io', 'Search staged response handle is not a regular file');
        }
        const actualIdentity: IFileIdentity = {
            dev: fdStat.dev.toString(),
            ino: fdStat.ino.toString(),
            size: fdStat.size.toString(),
            mtimeNs: fdStat.mtimeNs.toString(),
        };
        if (!isSameFileIdentity(actualIdentity, staged.identity) || fdStat.size !== BigInt(staged.bytes)) {
            throw new PdfSearchNativeError('io', 'Search staged response witness mismatch');
        }
        const buffer = Buffer.allocUnsafe(staged.bytes);
        let offset = 0;
        while (offset < staged.bytes) {
            const toRead = Math.min(RESPONSE_READ_CHUNK_BYTES, staged.bytes - offset);
            const { bytesRead } = await handle.read(buffer, offset, toRead, offset);
            if (bytesRead <= 0) {
                throw new PdfSearchNativeError('io', 'Search staged response ended unexpectedly');
            }
            offset += bytesRead;
        }
        return JSON.parse(buffer.toString('utf8')) as unknown;
    } finally {
        await handle?.close().catch(() => undefined);
        await rm(expectedPath, { force: true }).catch(() => undefined);
    }
}

function readPublishedFileStampSync(indexPath: string): IWorkerIndexFileStamp | undefined {
    try {
        const info = statSync(indexPath);
        if (!info.isFile()) {
            return undefined;
        }
        return {
            size: info.size,
            mtimeMs: typeof info.mtimeMs === 'number' && Number.isFinite(info.mtimeMs) ? info.mtimeMs : 0,
            ctimeMs: typeof info.ctimeMs === 'number' && Number.isFinite(info.ctimeMs) ? info.ctimeMs : 0,
            ino: typeof info.ino === 'number' && Number.isFinite(info.ino) ? info.ino : 0,
        };
    } catch {
        return undefined;
    }
}

function defaultOpenSearchLane(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane {
    return openDesktopEngineLane('search', start, options);
}

let customSearchLaneFactory: TPdfSearchLaneFactory | null = null;

function createSearchWorkerPool() {
    const workers = new Set<IWarmSearchWorker>();
    const pendingTeardowns = new Set<Promise<void>>();
    const pendingStagedIndexPaths = new Set<string>();
    const pathCommitSeq = new Map<string, number>();
    let globalCommitSeq = 0;
    let startingWorkers = 0;
    const activeStartupCancels = new Set<(reason: unknown) => void>();
    const queue: IQueuedTask[] = [];
    let nextRequestId = 0;
    let exitHookRegistered = false;
    let unregisterFamilyIdlePolicy: (() => void) | null = null;
    let responseDirPromise: Promise<string> | null = null;
    let responseDirPath: string | null = null;

    function ensureFamilyIdlePolicyRegistered() {
        if (unregisterFamilyIdlePolicy !== null) {
            return;
        }
        unregisterFamilyIdlePolicy = registerDesktopEngineFamilyIdleLanePolicy('search', {
            hasProtectedLanes: () => startingWorkers > 0 || queue.length > 0 || [...workers].some((entry) => !entry.closed && entry.busy),
            hasReclaimableIdleLanes: () => [...workers].some((entry) => !entry.closed && !entry.busy),
            reclaimIdleLanes: () => {
                for (const entry of [...workers]) {
                    if (!entry.closed && !entry.busy) {
                        void destroyWorker(entry);
                    }
                }
            },
        });
    }

    const cleanupPendingStagedPathsOnProcessExit = () => {
        if (pendingStagedIndexPaths.size === 0) {
            exitHookRegistered = false;
            return;
        }
        for (const stagedPath of pendingStagedIndexPaths) {
            try {
                rmSync(stagedPath, { force: true });
            } catch {
                // Best-effort synchronous cleanup during process exit.
            }
        }
        pendingStagedIndexPaths.clear();
        exitHookRegistered = false;
    };

    function trackPendingStagedPath(stagedPath: string) {
        pendingStagedIndexPaths.add(stagedPath);
        if (!exitHookRegistered) {
            exitHookRegistered = true;
            process.once('exit', cleanupPendingStagedPathsOnProcessExit);
        }
    }

    function untrackPendingStagedPath(stagedPath: string) {
        pendingStagedIndexPaths.delete(stagedPath);
        if (pendingStagedIndexPaths.size === 0 && exitHookRegistered) {
            exitHookRegistered = false;
            process.off('exit', cleanupPendingStagedPathsOnProcessExit);
        }
    }

    function trackTeardown(promise: Promise<void>): Promise<void> {
        pendingTeardowns.add(promise);
        void promise.finally(() => {
            pendingTeardowns.delete(promise);
        });
        return promise;
    }

    function ensureResponseDir(): Promise<string> {
        if (responseDirPromise === null) {
            const pending = mkdtemp(join(getAppTempDir(), 'evb-search-reply-'))
                .then((dir) => {
                    responseDirPath = dir;
                    return dir;
                })
                .catch((error: unknown) => {
                    if (responseDirPromise === pending) {
                        responseDirPromise = null;
                    }
                    throw error;
                });
            responseDirPromise = pending;
        }
        return responseDirPromise;
    }

    // Defined outside dispatchToWorker so the cleanup continuation captures only
    // path strings and never retains dispatched command references.
    function scheduleStagedPathCleanup(exitConfirmed: Promise<void>, stagedPath: string, trackedStagedIndex: boolean): Promise<void> {
        return trackTeardown(
            exitConfirmed
                .then(() => rm(stagedPath, { force: true }).catch(() => undefined))
                .finally(() => {
                    if (trackedStagedIndex) {
                        untrackPendingStagedPath(stagedPath);
                    }
                }),
        );
    }

    function bumpPathCommitSeq(indexPath?: string): { globalSeq: number; pathSeq: number } {
        if (indexPath === undefined) {
            globalCommitSeq += 1;
            pathCommitSeq.clear();
            return { globalSeq: globalCommitSeq, pathSeq: 0 };
        }
        const nextSeq = (pathCommitSeq.get(indexPath) ?? 0) + 1;
        pathCommitSeq.set(indexPath, nextSeq);
        return { globalSeq: globalCommitSeq, pathSeq: nextSeq };
    }

    function isCommitSeqCurrent(indexPath: string, snapshot: { globalSeq: number; pathSeq: number }) {
        return snapshot.globalSeq === globalCommitSeq && snapshot.pathSeq === (pathCommitSeq.get(indexPath) ?? 0);
    }

    function clearIdleTimer(entry: IWarmSearchWorker) {
        if (entry.idleTimer !== null) {
            clearTimeout(entry.idleTimer);
            entry.idleTimer = null;
        }
    }

    function releaseWorkerSlotOnConfirmedExit(entry: IWarmSearchWorker) {
        if (entry.slotReleased) {
            return;
        }
        entry.slotReleased = true;
        entry.closed = true;
        entry.busy = true;
        clearIdleTimer(entry);
        workers.delete(entry);
        entry.resolveExitConfirmed();
        pumpQueue();
    }

    function destroyWorker(entry: IWarmSearchWorker, alreadyExited = false): Promise<void> {
        entry.closed = true;
        entry.busy = true;
        clearIdleTimer(entry);
        if (alreadyExited || entry.lane.exited) {
            releaseWorkerSlotOnConfirmedExit(entry);
            return entry.exitConfirmed;
        }
        if (!entry.terminationStarted) {
            entry.terminationStarted = true;
            trackTeardown(entry.exitConfirmed);
            // Keep the entry in `workers` until exit is confirmed (either `terminate()`
            // resolving with an exit code or the lane emitting `exit`). If `terminate()`
            // rejects, keep the slot reserved until `exit` actually fires.
            void Promise.resolve()
                .then(() => entry.lane.terminate())
                .then(
                    () => {
                        releaseWorkerSlotOnConfirmedExit(entry);
                    },
                    () => undefined,
                );
        }
        return entry.exitConfirmed;
    }

    function scheduleIdleEviction(entry: IWarmSearchWorker) {
        clearIdleTimer(entry);
        if (entry.closed || entry.busy) {
            return;
        }
        entry.idleTimer = setTimeout(() => {
            if (!entry.busy) {
                void destroyWorker(entry);
            }
        }, resolvePdfSearchWorkerIdleTtlMs());
        entry.idleTimer.unref();
        notifyDesktopEngineFamilyLaneIdle('search');
    }

    function commandIndexPath(command: TPdfSearchWorkerCommand): string | undefined {
        return command.op === 'index' || command.op === 'stat' || command.op === 'search' ? command.indexPath : undefined;
    }

    function postControlMessage(entry: IWarmSearchWorker, message: Record<string, unknown>) {
        if (entry.closed || entry.lane.exited) {
            return;
        }
        try {
            entry.lane.postMessage(message);
        } catch {
            // Ignore post failures on a closing lane.
        }
    }

    function sendEvictControlToWorkers(indexPath: string | undefined, exclude?: IWarmSearchWorker) {
        const message = indexPath === undefined ? { control: 'evict' as const } : { control: 'evict' as const, indexPath };
        for (const entry of workers) {
            if (entry === exclude || entry.closed) {
                continue;
            }
            if (indexPath === undefined || entry.lastIndexPath === indexPath) {
                entry.lastIndexPath = null;
            }
            postControlMessage(entry, message);
        }
    }

    function selectIdleWorker(indexPath: string | undefined) {
        const idleWorkers = [...workers].filter((entry) => !entry.busy && !entry.closed && !entry.lane.exited);
        if (idleWorkers.length === 0) {
            return undefined;
        }
        if (indexPath !== undefined) {
            const affine = idleWorkers.find((entry) => entry.lastIndexPath === indexPath);
            if (affine) {
                return affine;
            }
        }
        return idleWorkers[0];
    }

    function pumpQueue() {
        while (queue.length > 0) {
            const candidate = queue[0]!;
            const idle = selectIdleWorker(commandIndexPath(candidate.command));
            if (!idle && workers.size + startingWorkers >= resolvePdfSearchMaxWarmWorkers()) {
                return;
            }
            const next = queue.shift()!;
            if (next.onAbort) {
                next.signal?.removeEventListener('abort', next.onAbort);
                next.onAbort = undefined;
            }
            if (next.signal?.aborted) {
                next.reject(getAbortReason(next.signal));
                continue;
            }
            if (idle) {
                dispatchToWorker(idle, next);
                continue;
            }
            // Reserve the slot synchronously before awaiting hosted lane readiness so a
            // burst of cold-start calls never exceeds the active worker cap.
            ensureFamilyIdlePolicyRegistered();
            startingWorkers += 1;
            startWorkerAndDispatch(next);
        }
    }

    function startWorkerAndDispatch(initialTask: IQueuedTask) {
        const { job } = initialTask;
        job.end('queueMs');
        // Hold the pending task in a single clearable cell so canceling during
        // startup releases references immediately.
        let pendingTask: IQueuedTask | null = initialTask;
        let slotReleased = false;
        let createdLane: IDesktopEngineLane | null = null;

        const releaseStartupSlot = () => {
            if (!slotReleased) {
                slotReleased = true;
                startingWorkers = Math.max(0, startingWorkers - 1);
            }
        };

        const cleanupStartupCancel = (task: IQueuedTask) => {
            activeStartupCancels.delete(cancelDuringStartup);
            task.signal?.removeEventListener('abort', onStartupAbort);
        };

        const cancelDuringStartup = (reason: unknown) => {
            const task = pendingTask;
            if (!task) {
                return;
            }
            pendingTask = null;
            cleanupStartupCancel(task);
            if (createdLane !== null) {
                const lane = createdLane;
                createdLane = null;
                const exitPromise = Promise.resolve()
                    .then(() => lane.terminate())
                    .then(
                        () => undefined,
                        () => undefined,
                    );
                trackTeardown(exitPromise);
                task.onTerminationProof?.(exitPromise);
                void exitPromise.finally(() => {
                    releaseStartupSlot();
                    pumpQueue();
                });
                task.reject(reason);
                return;
            }
            releaseStartupSlot();
            task.reject(reason);
            pumpQueue();
        };

        const onStartupAbort = () => {
            const task = pendingTask;
            if (!task?.signal) {
                return;
            }
            cancelDuringStartup(getAbortReason(task.signal));
        };

        activeStartupCancels.add(cancelDuringStartup);
        if (pendingTask.signal) {
            if (pendingTask.signal.aborted) {
                onStartupAbort();
                return;
            }
            pendingTask.signal.addEventListener('abort', onStartupAbort, { once: true });
        }

        const openLane = customSearchLaneFactory ?? defaultOpenSearchLane;
        const wasmPath = resolvePdfSearchWasmPath();
        job.begin('compileReadyMs');
        void readWasmFileIdentity(wasmPath)
            .catch(() => null)
            .then((expectedFileIdentity) => {
                const task = pendingTask;
                if (!task) {
                    return;
                }
                if (task.signal?.aborted) {
                    cancelDuringStartup(getAbortReason(task.signal));
                    return;
                }
                const startDescriptor: IDesktopEngineLaneStartDescriptor = {
                    kind: 'pdf-search',
                    wasm: {
                        role: 'search',
                        filePath: wasmPath,
                        ...(expectedFileIdentity !== null ? { expectedFileIdentity } : {}),
                        cache: true,
                    },
                };
                const lane = openLane(startDescriptor, {
                    ...(task.signal === undefined ? {} : { signal: task.signal }),
                    ...(task.timeoutMs !== undefined && task.timeoutMs > 0 ? { startupTimeoutMs: task.timeoutMs } : {}),
                });
                createdLane = lane;
                return lane.ready.then(() => lane);
            })
            .then(
                (lane) => {
                    if (!lane) {
                        return;
                    }
                    job.end('compileReadyMs');
                    const task = pendingTask;
                    if (!task) {
                        void lane.terminate().catch(() => undefined);
                        return;
                    }
                    if (task.signal?.aborted) {
                        cancelDuringStartup(getAbortReason(task.signal));
                        return;
                    }
                    const exitDeferred = Promise.withResolvers<void>();
                    const entry: IWarmSearchWorker = {
                        lane,
                        busy: true,
                        closed: false,
                        slotReleased: false,
                        idleTimer: null,
                        exitConfirmed: exitDeferred.promise,
                        resolveExitConfirmed: exitDeferred.resolve,
                        terminationStarted: false,
                        cancelActiveTask: null,
                        lastIndexPath: null,
                    };
                    lane.on('error', () => {
                        if (!entry.busy && !entry.closed) {
                            void destroyWorker(entry);
                        }
                    });
                    lane.once('exit', () => {
                        if (!entry.busy || entry.closed) {
                            releaseWorkerSlotOnConfirmedExit(entry);
                        }
                    });
                    createdLane = null;
                    pendingTask = null;
                    cleanupStartupCancel(task);
                    workers.add(entry);
                    releaseStartupSlot();
                    dispatchToWorker(entry, task);
                },
                (error: unknown) => {
                    job.end('compileReadyMs');
                    job.markFailure('startup-error');
                    cancelDuringStartup(error);
                },
            );
    }

    function dispatchToWorker(entry: IWarmSearchWorker, task: IQueuedTask) {
        entry.busy = true;
        clearIdleTimer(entry);
        const { job } = task;
        job.end('queueMs');
        job.setIfUnset('compileReadyMs', 0);
        const targetIndexPath = commandIndexPath(task.command);
        if (targetIndexPath !== undefined) {
            entry.lastIndexPath = targetIndexPath;
        }
        const commitSeqSnapshot = task.command.op === 'index' ? bumpPathCommitSeq(task.command.indexPath) : null;
        if (task.command.op === 'index') {
            sendEvictControlToWorkers(task.command.indexPath, entry);
        }
        const requestId = ++nextRequestId;
        let settled = false;
        let timeoutHandle: NodeJS.Timeout | null = null;
        const { signal, timeoutMs, onTerminationProof, resolve, reject } = task;
        const stagedIndexPath = task.command.op === 'index' ? `${task.command.indexPath}.tmp-${process.pid}-${randomUUID()}` : null;
        const pendingCacheToken = task.command.op === 'index' ? randomUUID() : null;
        if (stagedIndexPath !== null) {
            trackPendingStagedPath(stagedIndexPath);
        }
        let responsePath: string | null = null;

        const cleanup = () => {
            if (timeoutHandle !== null) {
                clearTimeout(timeoutHandle);
                timeoutHandle = null;
            }
            entry.cancelActiveTask = null;
            entry.lane.off('message', onMessage);
            entry.lane.off('error', onError);
            entry.lane.off('exit', onExit);
            signal?.removeEventListener('abort', onAbort);
        };

        const finishSuccess = (data: unknown) => {
            if (settled) {
                return;
            }
            settled = true;
            job.begin('releaseMs');
            cleanup();
            if (stagedIndexPath !== null) {
                untrackPendingStagedPath(stagedIndexPath);
            }
            entry.busy = false;
            job.end('releaseMs');
            resolve(data);
            if (queue.length > 0) {
                pumpQueue();
            } else {
                scheduleIdleEviction(entry);
            }
        };

        const finishError = (error: unknown, terminateWorker: boolean, alreadyExited = false) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            if (terminateWorker) {
                // Reject the caller promptly at the deadline/abort/shutdown while
                // keeping the pool slot reserved until lane exit is confirmed.
                const exitConfirmed = destroyWorker(entry, alreadyExited);
                job.releaseAfter(exitConfirmed);
                onTerminationProof?.(exitConfirmed);
                if (stagedIndexPath !== null) {
                    void scheduleStagedPathCleanup(exitConfirmed, stagedIndexPath, true);
                }
                if (responsePath !== null) {
                    void scheduleStagedPathCleanup(exitConfirmed, responsePath, false);
                }
                reject(error);
                return;
            }
            job.begin('releaseMs');
            if (stagedIndexPath !== null) {
                const pathToClean = stagedIndexPath;
                untrackPendingStagedPath(pathToClean);
                void rm(pathToClean, { force: true }).catch(() => undefined);
            }
            if (responsePath !== null) {
                const replyPathToClean = responsePath;
                void rm(replyPathToClean, { force: true }).catch(() => undefined);
            }
            if (pendingCacheToken !== null) {
                postControlMessage(entry, { control: 'discardPending', pendingCacheToken });
            }
            entry.busy = false;
            job.end('releaseMs');
            scheduleIdleEviction(entry);
            reject(error);
            pumpQueue();
        };

        const commitStagedIndex = async (staged: IPdfSearchStagedIndexResult, indexPath: string) => {
            if (staged.stagedIndexPath !== stagedIndexPath) {
                throw new PdfSearchNativeError('invalid-request', 'Search worker returned an unauthorized staged index path');
            }
            if (staged.stageBytes > PDF_SEARCH_WASM_MAX_INDEX_BYTES) {
                throw new PdfSearchNativeError(
                    'too-large',
                    `Search staged index (${staged.stageBytes} bytes) exceeds the ${PDF_SEARCH_WASM_MAX_INDEX_BYTES}-byte limit`,
                );
            }
            if (signal?.aborted) {
                throw getAbortReason(signal);
            }
            if (commitSeqSnapshot !== null && !isCommitSeqCurrent(indexPath, commitSeqSnapshot)) {
                throw new PdfSearchNativeError('io', 'Search index commit superseded by eviction');
            }
            const actualIdentity = await readFileIdentity(stagedIndexPath);
            if (
                actualIdentity === null ||
                !isSameFileIdentity(actualIdentity, staged.stageIdentity) ||
                Number(actualIdentity.size) !== staged.stageBytes
            ) {
                throw new PdfSearchNativeError('io', 'Search staged index witness mismatch');
            }
            // Perform generation verification, destination rename, and cache handoff
            // in one synchronous turn so no eviction or revision bump can interleave
            // before publication overwrites `indexPath`.
            if (settled) {
                throw new PdfSearchNativeError('io', 'Search index commit aborted after settlement');
            }
            if (signal?.aborted) {
                throw getAbortReason(signal);
            }
            if (commitSeqSnapshot !== null && !isCommitSeqCurrent(indexPath, commitSeqSnapshot)) {
                throw new PdfSearchNativeError('io', 'Search index commit superseded by eviction');
            }
            try {
                renameSync(stagedIndexPath, indexPath);
            } catch (error) {
                throw new PdfSearchNativeError(
                    'io',
                    `Search index could not be published: ${error instanceof Error ? error.message : String(error)}`,
                );
            }
            const fileStamp = readPublishedFileStampSync(indexPath);
            if (pendingCacheToken !== null) {
                postControlMessage(entry, {
                    control: 'commitPending',
                    pendingCacheToken,
                    indexPath,
                    ...(fileStamp !== undefined ? { fileStamp } : {}),
                });
            }
            return staged.coverage;
        };

        const onMessage = (rawReply: unknown) => {
            const reply = rawReply as IWorkerReply | null | undefined;
            if (!reply || typeof reply !== 'object' || reply.id !== requestId) {
                return;
            }
            job.merge(reply.telemetry);
            if (!reply.ok) {
                job.markFailure(job.didTrap ? 'trap' : 'native-error');
                finishError(decodeWorkerError(reply), false);
                return;
            }
            if (task.command.op === 'index') {
                if (!isStagedIndexResult(reply.data)) {
                    job.markFailure('native-error');
                    finishError(
                        new PdfSearchNativeError('invalid-request', 'Search worker did not return a valid staged index witness'),
                        false,
                    );
                    return;
                }
                const targetPath = task.command.indexPath;
                void commitStagedIndex(reply.data, targetPath).then(
                    (coverage) => finishSuccess(coverage),
                    (error: unknown) => {
                        job.markFailure(isAbortError(error) ? 'canceled' : 'native-error');
                        finishError(error, false);
                    },
                );
                return;
            }
            if (isStagedResponseResult(reply.data)) {
                if (responsePath === null) {
                    job.markFailure('native-error');
                    finishError(new PdfSearchNativeError('invalid-request', 'Search worker returned an unexpected staged response'), false);
                    return;
                }
                const expectedReplyPath = responsePath;
                void readAuthorizedStagedSearchResponse(expectedReplyPath, SEARCH_MAX_STAGED_RESPONSE_BYTES, reply.data).then(
                    (decoded) => finishSuccess(decoded),
                    (error: unknown) => {
                        job.markFailure('native-error');
                        finishError(error, false);
                    },
                );
                return;
            }
            finishSuccess(reply.data);
        };

        const onError = (error: Error) => {
            job.markFailure('worker-exit');
            finishError(error, true);
        };

        const onExit = (code: number) => {
            job.markFailure('worker-exit');
            const hostFailure = entry.lane.failure;
            finishError(
                hostFailure && isDesktopEngineHostError(hostFailure)
                    ? hostFailure
                    : new Error(
                          `evb-pdf-search worker exited unexpectedly with code ${code}`,
                          hostFailure ? { cause: hostFailure } : undefined,
                      ),
                true,
                true,
            );
        };

        const onAbort = () => {
            // Terminating the busy lane interrupts synchronous WASM execution immediately.
            finishError(getAbortReason(signal!), true);
        };

        entry.cancelActiveTask = (reason: unknown) => {
            job.markFailure('canceled');
            finishError(reason, true);
        };
        entry.lane.on('message', onMessage);
        entry.lane.on('error', onError);
        entry.lane.on('exit', onExit);
        if (signal) {
            if (signal.aborted) {
                finishError(getAbortReason(signal), false);
                return;
            }
            signal.addEventListener('abort', onAbort, { once: true });
        }
        const effectiveTimeoutMs = timeoutMs ?? DEFAULT_SEARCH_WORKER_TIMEOUT_MS;
        if (effectiveTimeoutMs > 0) {
            timeoutHandle = setTimeout(() => {
                job.markFailure('timeout');
                finishError(new Error(`evb-pdf-search timed out after ${effectiveTimeoutMs}ms`), true);
            }, effectiveTimeoutMs);
            timeoutHandle.unref();
        }

        const postCommand = (resolvedResponsePath: string | null) => {
            if (settled) {
                return;
            }
            if (entry.lane.failure !== undefined) {
                onError(entry.lane.failure);
                return;
            }
            if (entry.lane.exited) {
                onExit(1);
                return;
            }
            let dispatchPayload: TPdfSearchWorkerCommand;
            if (task.command.op === 'index') {
                dispatchPayload = {
                    ...task.command,
                    stagedIndexPath: stagedIndexPath!,
                    stageOnly: true,
                    pendingCacheToken: pendingCacheToken!,
                };
            } else if ((task.command.op === 'search' || task.command.op === 'searchPages') && resolvedResponsePath !== null) {
                dispatchPayload = {
                    ...task.command,
                    responsePath: resolvedResponsePath,
                    responseMaxBytes: SEARCH_MAX_STAGED_RESPONSE_BYTES,
                };
            } else {
                dispatchPayload = task.command;
            }
            try {
                entry.lane.postMessage(
                    {
                        id: requestId,
                        command: dispatchPayload,
                    },
                    { requestId },
                );
            } catch (error) {
                finishError(error, true);
            }
        };

        if (task.command.op === 'search' || task.command.op === 'searchPages') {
            void ensureResponseDir().then(
                (dir) => {
                    responsePath = join(dir, `search-reply-${requestId}-${randomUUID()}.json`);
                    postCommand(responsePath);
                },
                (error: unknown) => {
                    finishError(
                        new PdfSearchNativeError('io', `Failed to prepare search response directory: ${getErrorMessage(error)}`),
                        false,
                    );
                },
            );
            return;
        }
        postCommand(null);
    }

    function run(command: TPdfSearchWorkerCommand, signal?: AbortSignal, options: IRunPdfSearchWorkerOptions = {}): Promise<unknown> {
        const job = new WasmJob('search', 'desktop');
        job.begin('queueMs');
        const pending = runJob(command, signal, options, job);
        void pending.then(
            () => job.finish('ok'),
            (error: unknown) => job.finish(job.failureOutcome(isAbortError(error) ? 'canceled' : 'startup-error')),
        );
        return pending;
    }

    function runJob(command: TPdfSearchWorkerCommand, signal: AbortSignal | undefined, options: IRunPdfSearchWorkerOptions, job: WasmJob) {
        if (signal?.aborted) {
            return Promise.reject(getAbortReason(signal));
        }
        let validatedTimeoutMs: number;
        try {
            validatedTimeoutMs = validateTimeoutMs(options.timeoutMs);
        } catch (error) {
            return Promise.reject(error);
        }
        return new Promise<unknown>((resolve, reject) => {
            const task: IQueuedTask = {
                command,
                signal,
                timeoutMs: validatedTimeoutMs,
                onTerminationProof: options.onTerminationProof,
                resolve,
                reject,
                job,
            };
            if (signal) {
                task.onAbort = () => {
                    const index = queue.indexOf(task);
                    if (index >= 0) {
                        queue.splice(index, 1);
                        reject(getAbortReason(signal));
                    }
                };
                signal.addEventListener('abort', task.onAbort, { once: true });
            }
            queue.push(task);
            pumpQueue();
        });
    }

    function shutdown(): Promise<void> {
        unregisterFamilyIdlePolicy?.();
        unregisterFamilyIdlePolicy = null;
        const shutdownError = new Error('Search worker pool shut down');
        bumpPathCommitSeq(undefined);
        for (const task of queue.splice(0)) {
            task.job.markFailure('canceled');
            if (task.onAbort) {
                task.signal?.removeEventListener('abort', task.onAbort);
            }
            task.reject(shutdownError);
        }
        for (const cancelStartup of [...activeStartupCancels]) {
            cancelStartup(shutdownError);
        }
        for (const entry of [...workers]) {
            if (entry.cancelActiveTask) {
                entry.cancelActiveTask(shutdownError);
            } else {
                void destroyWorker(entry);
            }
        }
        const dirToRemove = responseDirPath;
        const pendingDir = responseDirPromise;
        responseDirPath = null;
        responseDirPromise = null;
        return Promise.allSettled([...pendingTeardowns]).then(async () => {
            const resolvedDir = dirToRemove ?? (pendingDir ? await pendingDir.catch(() => null) : null);
            if (resolvedDir !== null) {
                await rm(resolvedDir, { recursive: true, force: true }).catch(() => undefined);
            }
        });
    }

    function evictCache(indexPath?: string) {
        bumpPathCommitSeq(indexPath);
        sendEvictControlToWorkers(indexPath);
    }

    return {
        run,
        shutdown,
        evictCache,
    };
}

const searchWorkerPool = createSearchWorkerPool();

/** Test-only seam to inject a hosted search lane factory without mocking Electron internals. */
export function setPdfSearchLaneFactoryForTests(factory: TPdfSearchLaneFactory | null) {
    customSearchLaneFactory = factory;
}

export function runPdfSearchWorkerCommand(
    command: TPdfSearchWorkerCommand,
    signal?: AbortSignal,
    options: IRunPdfSearchWorkerOptions = {},
) {
    return searchWorkerPool.run(command, signal, options);
}

export function evictPdfSearchWorkerIndexCache(indexPath?: string) {
    searchWorkerPool.evictCache(indexPath);
}

export function shutdownPdfSearchWorkers(): Promise<void> {
    return searchWorkerPool.shutdown();
}
