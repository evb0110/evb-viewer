import {existsSync, statSync} from 'node:fs';
import {lstat, rename, rm, truncate, unlink} from 'node:fs/promises';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker} from 'node:worker_threads';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {isAbortError} from '@contracts/isAbortError';
import {
    getDesktopPageOpsSessionAffinity,
    type IDesktopPageOpsReplyMap,
    type TDesktopPageOpsKind,
    type TDesktopPageOpsReply,
    type TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import {readWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {NATIVE_ERROR_CODES} from '@contracts/nativeErrors';
import {
    createPdfPageOpsWasmRunner,
    createTempSiblingPath,
    executeDesktopPageOpsRequest,
    getCloneStagingDirPath,
    getDesktopPageOpsWriteTarget,
    loadPdfPageOpsWasmModule,
    PdfPageOpsNativeError,
    type IDesktopPageOpsAppendExtents,
    type IDesktopPageOpsAppendOutcome,
    type IDesktopPageOpsHostOptions,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import {readExtentWitness, sameExtentWitness, type IExtentSegment} from '@node-runtime/pdfAppendExtents';
import {
    isCommandCancelGroupCanceled,
    registerCommandCancelHandler,
    trackCommandExitProof,
} from '@electron/native-tools/commandCancellationScope';
import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    mergeTerminationProofSinks,
    type IJobBrokerParkedMemory,
    type IJobBrokerRunContext,
    type JobBroker,
    type IJobResourceVector,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {
    DesktopWasmLaneMemory,
    DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
    resolveDesktopWasmLaneBroker,
} from '@electron/native-tools/desktopWasmLaneMemory';
import {createAbortError} from '@electron/utils/abort';
import {
    attachUnprovenTerminationMarker,
    getUnprovenNativeTerminationDetail,
    markUnprovenNativeTermination,
} from '@electron/utils/nativeTerminationProof';
import {resolveUnpackedWorkerPath, runResultWorkerTask} from '@electron/utils/workerTask';
import {WasmJob} from '@wasm-runtime/wasmJobTelemetry';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
const MAX_WARM_WORKERS = 2;
const WORKER_IDLE_TTL_MS = 30_000;
const PAGE_OPS_RASTER_BASE_RESIDENT_BYTES = 64 * MIB;
// Measured 8,000 x 6,000 grayscale scan at 72 DPI: 324 MiB Wasm linear memory, 394 MiB RSS peak (~8.5 B/px).
const PAGE_OPS_OP47_BYTES_PER_PIXEL = 9;
const PAGE_OPS_OP47_FALLBACK_MAX_PIXELS = 48_000_000;
const PAGE_OPS_OP47_MAX_BOUND_PIXELS = 1_000_000_000;
const PAGE_OPS_OP48_BYTES_PER_PIXEL = 9;
const PAGE_OPS_OP48_DEFAULT_MAX_PIXELS = 160_000_000;
const PAGE_OPS_OP48_DEFAULT_MAX_MEMORY_BYTES = 512 * MIB;
const PAGE_OPS_OP48_HARD_MAX_MEMORY_BYTES = 1024 * MIB;
// Matches DEFAULT_NATIVE_COMMAND_TIMEOUT_MS in runNativeCommand.ts (15 minutes).
const DEFAULT_PAGE_OPS_TIMEOUT_MS = 15 * 60 * 1_000;
export const PAGE_OPS_WASM_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 128 * MIB,
    nativeProcesses: 0,
    ioWeight: 1,
};

interface IAbortedWriteRollback {
    stagedOutputPath?: string;
    stagedOutputPaths?: readonly [string, string, string];
    deferredCommit?: {
        stagedPath: string;
        finalPath: string;
    };
    inPlaceTarget?: {
        path: string;
        originalLen: number;
    };
}

type TWorkerReply = TDesktopPageOpsReply & {telemetry?: unknown; appendExtent?: unknown; appendReplayReady?: boolean};

interface IWarmPageOpsWorker {
    wasmPath: string;
    worker: Worker;
    busy: boolean;
    closed: boolean;
    exited: boolean;
    memory: DesktopWasmLaneMemory;
    idleTimer: NodeJS.Timeout | null;
    terminationPromise: Promise<boolean> | null;
    sessions: Set<string>;
}

interface IQueuedTask {
    wasmPath: string;
    laneBroker?: JobBroker | null;
    lane?: IWarmPageOpsWorker;
    brokerRun?: IJobBrokerRunContext | undefined;
    accountMemory?: (entry: IWarmPageOpsWorker, bytes: number) => boolean;
    /** Structured snapshot of the caller's request, without its password bytes. */
    request: TDesktopPageOpsRequest;
    /** The caller's password bytes; the client copies them only when it posts the request. */
    passwordBytes: Uint8Array | undefined;
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
    targetWorker?: IWarmPageOpsWorker;
    signal: AbortSignal | undefined;
    deadlineMs: number | null;
    effectiveTimeoutMs: number;
    deadlineTimer: NodeJS.Timeout | null;
    timedOut: boolean;
    cancelActive: ((reason: unknown) => Promise<boolean>) | null;
    cancelGroup: string | undefined;
    commandLabel: string | undefined;
    maxResponseBytes: number | undefined;
    appendExtents: IDesktopPageOpsAppendExtentsOption | undefined;
    onTerminationProof: TTerminationProofSink | undefined;
    resolve: (value: unknown) => void;
    reject: (reason: unknown) => void;
    onAbort?: () => void;
    onCancelGroup?: () => Promise<boolean>;
    job: WasmJob;
}

function resolveWorkerScriptPath() {
    const fileName = WORKER_BUNDLES_BY_ID['pdf-page-ops'].fileName;
    const primary = resolveUnpackedWorkerPath(__dirname, fileName);
    if (existsSync(primary)) {
        return {path: primary, exists: true};
    }
    if (!__dirname.includes('app.asar')) {
        const devBundle = join(process.cwd(), 'dist-electron', fileName);
        if (existsSync(devBundle)) {
            return {path: devBundle, exists: true};
        }
    }
    return {path: primary, exists: false};
}

function getWorkerSessionKeys(request: TDesktopPageOpsRequest): {
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
} {
    const affinity = getDesktopPageOpsSessionAffinity(request);
    if (affinity === null || !Number.isSafeInteger(affinity.sessionId) || affinity.sessionId <= 0) {
        return {sessionKey: undefined, closeSessionKey: undefined};
    }
    const key = `${affinity.namespace}:${String(affinity.sessionId)}`;
    return affinity.closes ? {sessionKey: undefined, closeSessionKey: key} : {sessionKey: key, closeSessionKey: undefined};
}

export interface IRunDesktopPageOpsWasmOptions {
    signal?: AbortSignal;
    timeoutMs?: number;
    cancelGroup?: string;
    commandLabel?: string;
    /** Largest guest JSON or report accepted before decoding; over it the request fails `too-large`. */
    maxResponseBytes?: number;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
    /** Desktop Optimize's private append-extent pilot, for `replacePageImages` and `recompressImages` only. */
    appendExtents?: IDesktopPageOpsAppendExtentsOption;
}

/** The pilot request plus where the accepted tail goes, before the reply resolves. */
export interface IDesktopPageOpsAppendExtentsOption extends IDesktopPageOpsAppendExtents {
    onSealed: (segment: IExtentSegment) => void;
}

/** The tail a worker sealed must be the staged file this owner chose, with the identity the worker reported. */
function bindSealedAppendExtent(reply: unknown, stagedOutputPath: string | undefined): IExtentSegment {
    const segment = reply as Partial<IExtentSegment> | null;
    if (stagedOutputPath === undefined || segment?.path !== stagedOutputPath || typeof segment.witness !== 'object') {
        throw new PdfPageOpsNativeError('io', 'evb-pdf-page-ops returned an append extent this request did not stage');
    }
    const witness = readExtentWitness(stagedOutputPath);
    if (segment.witness === null || !sameExtentWitness(witness, segment.witness)) {
        throw new PdfPageOpsNativeError('io', `Append extent changed after the worker sealed it: ${stagedOutputPath}`);
    }
    return {path: stagedOutputPath, witness};
}

/** A typed PageOps runner: `runDesktopPageOpsWasm`, or a test or E2E stand-in with the same contract. */
export type TRunDesktopPageOps = <K extends TDesktopPageOpsKind>(
    wasmPath: string,
    request: TDesktopPageOpsRequest<K>,
    options?: IRunDesktopPageOpsWasmOptions,
) => Promise<IDesktopPageOpsReplyMap[K]>;

function getAbortReason(signal: AbortSignal) {
    return signal.reason instanceof Error
        ? signal.reason
        : createAbortError(typeof signal.reason === 'string' ? signal.reason : 'The operation was aborted');
}

function readPositiveFiniteNumber(value: unknown): number | undefined {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : undefined;
}

function withResidentBytes(estimatedResidentBytes: number): Readonly<IJobResourceVector> {
    return {
        ...PAGE_OPS_WASM_RESOURCES,
        estimatedResidentBytes: Math.max(PAGE_OPS_WASM_RESOURCES.estimatedResidentBytes, Math.ceil(estimatedResidentBytes)),
    };
}

function resolveDecodedMrcResources(bounds: {maxPixels?: number; maxMemoryBytes?: number} | undefined) {
    const boundedPixels = Math.min(
        readPositiveFiniteNumber(bounds?.maxPixels) ?? PAGE_OPS_OP48_DEFAULT_MAX_PIXELS,
        PAGE_OPS_OP48_DEFAULT_MAX_PIXELS,
    );
    const boundedMemory = Math.min(
        readPositiveFiniteNumber(bounds?.maxMemoryBytes) ?? PAGE_OPS_OP48_DEFAULT_MAX_MEMORY_BYTES,
        PAGE_OPS_OP48_HARD_MAX_MEMORY_BYTES,
    );
    return withResidentBytes(PAGE_OPS_RASTER_BASE_RESIDENT_BYTES + Math.min(boundedMemory, boundedPixels * PAGE_OPS_OP48_BYTES_PER_PIXEL));
}

/** The resources a request leases: raster renders and decoded MRC extraction are sized by their pixel and memory bounds. */
export function resolvePageOpsWasmResources(request: TDesktopPageOpsRequest): Readonly<IJobResourceVector> {
    switch (request.kind) {
        case 'renderScanCleanupRaster': {
            const requestedMaxPixels = readPositiveFiniteNumber(request.instructions.maxPixels) ?? PAGE_OPS_OP47_FALLBACK_MAX_PIXELS;
            return withResidentBytes(
                PAGE_OPS_RASTER_BASE_RESIDENT_BYTES +
                    Math.min(requestedMaxPixels, PAGE_OPS_OP47_MAX_BOUND_PIXELS) * PAGE_OPS_OP47_BYTES_PER_PIXEL,
            );
        }
        case 'extractMrcDecoded':
            // Single-layer foreground copy streams unaltered JP2 bytes without pixel decode.
            return request.instructions.layer === 'foreground' ? PAGE_OPS_WASM_RESOURCES : resolveDecodedMrcResources(request.instructions);
        case 'extractMrcDecodedTuple':
            return resolveDecodedMrcResources(request.instructions);
        default:
            return PAGE_OPS_WASM_RESOURCES;
    }
}

function isPixelSizedRequest(request: TDesktopPageOpsRequest) {
    return request.kind === 'renderScanCleanupRaster' || request.kind === 'extractMrcDecoded' || request.kind === 'extractMrcDecodedTuple';
}

function decodeWorkerError(reply: Extract<TWorkerReply, {ok: false}>) {
    const message = typeof reply.error === 'string' && reply.error.length > 0 ? reply.error : 'evb-pdf-page-ops worker failed';
    if (typeof reply.nativeErrorCode === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(reply.nativeErrorCode)) {
        return new PdfPageOpsNativeError(reply.nativeErrorCode, message);
    }
    return new Error(message);
}

function prepareAbortedWriteRollback(request: TDesktopPageOpsRequest): IAbortedWriteRollback {
    const target = getDesktopPageOpsWriteTarget(request);
    if (!target) {
        return {};
    }
    if (target.kind === 'in-place') {
        try {
            const st = statSync(target.path);
            if (st.isFile()) {
                return {
                    inPlaceTarget: {
                        path: target.path,
                        originalLen: st.size,
                    },
                };
            }
        } catch {
            // File may not exist or be unreadable; worker will fail cleanly.
        }
        return {};
    }
    if (target.kind === 'staged-tuple') {
        const [bg, fg, mask] = target.outputPaths;
        return {stagedOutputPaths: [createTempSiblingPath(bg), createTempSiblingPath(fg), createTempSiblingPath(mask)]};
    }
    const stagedOutputPath = createTempSiblingPath(target.outputPath);
    return target.deferCommit
        ? {
              stagedOutputPath,
              deferredCommit: {
                  stagedPath: stagedOutputPath,
                  finalPath: target.outputPath,
              },
          }
        : {stagedOutputPath};
}

/** The request the worker runs: a deferred commit keeps the staged file so this owner renames it last. */
function toWorkerRequest(task: IQueuedTask, rollback: IAbortedWriteRollback): TDesktopPageOpsRequest {
    if (
        rollback.deferredCommit !== undefined &&
        (task.request.kind === 'renderScanCleanupRaster' || task.request.kind === 'extractMrcDecoded')
    ) {
        return {...task.request, keepPartials: true};
    }
    return task.request;
}

function toHostOptions(
    task: Pick<IQueuedTask, 'maxResponseBytes' | 'appendExtents'>,
    rollback: IAbortedWriteRollback,
): IDesktopPageOpsHostOptions {
    return {
        ...(rollback.stagedOutputPath === undefined ? {} : {stagedOutputPath: rollback.stagedOutputPath}),
        ...(rollback.stagedOutputPaths === undefined ? {} : {stagedOutputPaths: rollback.stagedOutputPaths}),
        ...(task.maxResponseBytes === undefined ? {} : {maxResponseBytes: task.maxResponseBytes}),
        ...(task.appendExtents === undefined ? {} : {appendExtents: toAppendExtentsHost(task.appendExtents)}),
    };
}

function toAppendExtentsHost({onSealed: _onSealed, ...host}: IDesktopPageOpsAppendExtentsOption): IDesktopPageOpsAppendExtents {
    return host;
}

/** A deferred commit kept the staged file; the reply names it as a partial the caller never asked for. */
function withoutDeferredPartial(data: unknown, rollback: IAbortedWriteRollback): unknown {
    if (rollback.deferredCommit === undefined || typeof data !== 'object' || data === null || !('partialPath' in data)) {
        return data;
    }
    const {partialPath: _partialPath, ...rest} = data as {partialPath?: string};
    return rest;
}

async function commitDeferredStagedOutput(rollback: IAbortedWriteRollback, assertCurrent: () => void) {
    const commit = rollback.deferredCommit;
    if (!commit) {
        return;
    }
    assertCurrent();
    try {
        await lstat(commit.stagedPath);
    } catch (error) {
        if ((error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
            assertCurrent();
            return;
        }
        await cleanupStagedPartials(rollback);
        throw error;
    }
    try {
        const destStat = await lstat(commit.finalPath);
        if (destStat.isSymbolicLink()) {
            await cleanupStagedPartials(rollback);
            throw new PdfPageOpsNativeError('invalid-request', `Refusing to write through symbolic link: ${commit.finalPath}`);
        }
    } catch (error) {
        if ((error as NodeJS.ErrnoException | undefined)?.code !== 'ENOENT') {
            await cleanupStagedPartials(rollback);
            throw error;
        }
    }
    const retryable = new Set(['EPERM', 'EBUSY', 'EACCES']);
    for (let attempt = 0; attempt < 5; attempt += 1) {
        assertCurrent();
        try {
            await rename(commit.stagedPath, commit.finalPath);
            return;
        } catch (error) {
            const code = (error as NodeJS.ErrnoException | undefined)?.code;
            if (!code || !retryable.has(code) || attempt === 4) {
                await cleanupStagedPartials(rollback);
                throw error;
            }
            await new Promise((resolve) => setTimeout(resolve, 25 * (attempt + 1)));
        }
    }
}

async function cleanupStagedPartials(rollback: IAbortedWriteRollback) {
    if (rollback.stagedOutputPath) {
        try {
            await unlink(rollback.stagedOutputPath);
        } catch {
            // Staging file may not have been created or already renamed.
        }
        try {
            await rm(getCloneStagingDirPath(rollback.stagedOutputPath), {recursive: true, force: true});
        } catch {
            // Clone staging directory may not have been created or already removed.
        }
    }
    if (rollback.stagedOutputPaths) {
        for (const stagedPath of rollback.stagedOutputPaths) {
            try {
                await unlink(stagedPath);
            } catch {
                // Staging file may not have been created or already renamed.
            }
        }
    }
}

async function rollbackAbortedWrite(rollback: IAbortedWriteRollback) {
    if (rollback.inPlaceTarget) {
        try {
            await truncate(rollback.inPlaceTarget.path, rollback.inPlaceTarget.originalLen);
        } catch {
            // Best-effort rollback of interrupted in-place append.
        }
    }
    await cleanupStagedPartials(rollback);
}

function createPageOpsWorkerPool() {
    const workers = new Set<IWarmPageOpsWorker>();
    const unregisterReclaimers = new Map<JobBroker, () => void>();

    function ownWorkerMemory(broker: JobBroker) {
        if (!unregisterReclaimers.has(broker)) {
            unregisterReclaimers.set(
                broker,
                broker.registerMemoryReclaimer(() => {
                    const oldest = [...workers].find(
                        (entry) =>
                            entry.memory.broker === broker &&
                            !entry.busy &&
                            entry.sessions.size === 0 &&
                            entry.memory.token?.pinned === false,
                    );
                    if (oldest !== undefined) {
                        void destroyWorker(oldest);
                    }
                }),
            );
        }
    }

    let startingWorkers = 0;
    const activeAdmissionCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const activeStartupCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const queue: IQueuedTask[] = [];
    const cancelRegistrations = new Map<() => Promise<boolean>, () => void>();
    const inlineRunners = new Map<string, Promise<IPdfPageOpsWasmRunner>>();
    let nextRequestId = 0;

    function trackPendingGroupProof(cancelGroup: string | undefined, proof: Promise<boolean>) {
        trackCommandExitProof(cancelGroup, proof);
    }

    function registerCancel(cancelGroup: string | undefined, handler: () => Promise<boolean>) {
        if (!cancelGroup) {
            return;
        }
        cancelRegistrations.get(handler)?.();
        cancelRegistrations.set(
            handler,
            registerCommandCancelHandler(cancelGroup, () => handler()),
        );
    }

    function unregisterCancel(_cancelGroup: string | undefined, handler: () => Promise<boolean>) {
        cancelRegistrations.get(handler)?.();
        cancelRegistrations.delete(handler);
    }

    function clearTaskDeadline(task: IQueuedTask) {
        if (task.deadlineTimer !== null) {
            clearTimeout(task.deadlineTimer);
            task.deadlineTimer = null;
        }
    }

    function isTaskExpired(task: IQueuedTask): boolean {
        return task.timedOut || (task.deadlineMs !== null && Date.now() >= task.deadlineMs);
    }

    function createTaskTimeoutError(task: Pick<IQueuedTask, 'commandLabel' | 'effectiveTimeoutMs'>) {
        return new Error(`${task.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${task.effectiveTimeoutMs}ms`);
    }

    function clearIdleTimer(entry: IWarmPageOpsWorker) {
        if (entry.idleTimer !== null) {
            clearTimeout(entry.idleTimer);
            entry.idleTimer = null;
        }
    }

    function destroyWorker(entry: IWarmPageOpsWorker): Promise<boolean> {
        if (entry.closed) {
            return entry.terminationPromise ?? Promise.resolve(true);
        }
        entry.closed = true;
        entry.sessions.clear();
        clearIdleTimer(entry);
        workers.delete(entry);
        const termination = entry.worker.terminate().then(
            () => {
                entry.memory.release();
                return true;
            },
            () => false,
        );
        entry.terminationPromise = termination;
        return termination;
    }

    function scheduleIdleEviction(entry: IWarmPageOpsWorker) {
        clearIdleTimer(entry);
        if (entry.closed || entry.busy) {
            return;
        }
        entry.idleTimer = setTimeout(() => {
            if (!entry.busy) {
                void destroyWorker(entry);
            }
        }, WORKER_IDLE_TTL_MS);
        entry.idleTimer.unref();
    }

    function pumpQueue() {
        let index = 0;
        while (index < queue.length) {
            const next = queue[index]!;
            const broker = resolveDesktopWasmLaneBroker(next.brokerRun);
            if (next.targetWorker !== undefined) {
                const target = next.targetWorker;
                if (target.closed || !workers.has(target)) {
                    queue.splice(index, 1);
                    clearTaskDeadline(next);
                    next.cancelActive = null;
                    if (next.onAbort) {
                        next.signal?.removeEventListener('abort', next.onAbort);
                    }
                    if (next.onCancelGroup) {
                        unregisterCancel(next.cancelGroup, next.onCancelGroup);
                    }
                    if (next.timedOut) {
                        continue;
                    }
                    if (isTaskExpired(next)) {
                        next.timedOut = true;
                        next.reject(createTaskTimeoutError(next));
                        continue;
                    }
                    next.resolve({closed: true});
                    continue;
                }
                if (target.busy) {
                    index += 1;
                    continue;
                }
                queue.splice(index, 1);
                next.cancelActive = null;
                if (next.onAbort) {
                    next.signal?.removeEventListener('abort', next.onAbort);
                }
                if (next.onCancelGroup) {
                    unregisterCancel(next.cancelGroup, next.onCancelGroup);
                }
                if (next.timedOut) {
                    continue;
                }
                if (isTaskExpired(next)) {
                    next.timedOut = true;
                    clearTaskDeadline(next);
                    next.reject(createTaskTimeoutError(next));
                    continue;
                }
                if (next.signal?.aborted) {
                    clearTaskDeadline(next);
                    next.reject(getAbortReason(next.signal));
                    continue;
                }
                launch(next, target);
                continue;
            }
            const targetSessionKey = next.sessionKey ?? next.closeSessionKey;
            const idleSameSession =
                targetSessionKey === undefined
                    ? undefined
                    : [...workers].find(
                          (entry) =>
                              entry.memory.broker === broker &&
                              !entry.busy &&
                              !entry.closed &&
                              entry.wasmPath === next.wasmPath &&
                              entry.sessions.has(targetSessionKey),
                      );
            const idleSamePath =
                idleSameSession ??
                [...workers].find(
                    (entry) => entry.memory.broker === broker && !entry.busy && !entry.closed && entry.wasmPath === next.wasmPath,
                );
            const idleAny = idleSamePath ?? [...workers].find((entry) => !entry.busy && !entry.closed);
            const activeSlots = workers.size + startingWorkers;
            if (!idleSamePath && activeSlots >= MAX_WARM_WORKERS) {
                if (idleAny) {
                    void destroyWorker(idleAny);
                } else {
                    index += 1;
                    continue;
                }
            }
            queue.splice(index, 1);
            next.cancelActive = null;
            if (next.onAbort) {
                next.signal?.removeEventListener('abort', next.onAbort);
            }
            if (next.onCancelGroup) {
                unregisterCancel(next.cancelGroup, next.onCancelGroup);
            }
            if (next.timedOut) {
                continue;
            }
            if (isTaskExpired(next)) {
                next.timedOut = true;
                clearTaskDeadline(next);
                next.reject(createTaskTimeoutError(next));
                continue;
            }
            if (next.signal?.aborted) {
                clearTaskDeadline(next);
                next.reject(getAbortReason(next.signal));
                continue;
            }
            if (idleSamePath) {
                launch(next, idleSamePath);
                continue;
            }
            // Reserve the slot synchronously before awaiting WASM compilation so a
            // burst of cold-start calls never exceeds MAX_WARM_WORKERS.
            launch(next);
        }
    }

    function launch(task: IQueuedTask, warm?: IWarmPageOpsWorker) {
        if (warm === undefined) {
            startingWorkers += 1;
        } else {
            task.lane = warm;
            warm.busy = true;
            clearIdleTimer(warm);
        }
        const options = {
            ...(task.signal === undefined ? {} : {signal: task.signal}),
            ...(task.cancelGroup === undefined ? {} : {cancelGroup: task.cancelGroup}),
            ...(task.commandLabel === undefined ? {} : {commandLabel: task.commandLabel}),
            ...(task.brokerRun === undefined ? {} : {brokerRun: task.brokerRun}),
            ...(task.onTerminationProof === undefined ? {} : {onTerminationProof: task.onTerminationProof}),
        };
        const {resolve, reject} = task;
        let started = false;
        const broker = resolveDesktopWasmLaneBroker(options.brokerRun);
        const pending = runWithBrokerAdmission(
            task.request,
            options,
            task.effectiveTimeoutMs,
            task.deadlineMs,
            task.job,
            (proof, context) => {
                if (isTaskExpired(task)) {
                    task.timedOut = true;
                    throw createTaskTimeoutError(task);
                }
                task.onTerminationProof = proof;
                task.laneBroker = context?.broker ?? null;
                let retiring: Promise<boolean> | undefined;
                if (context !== undefined) {
                    ownWorkerMemory(context.broker);
                    const enclosed = context === options.brokerRun;
                    const budget = Math.min(
                        resolvePageOpsWasmResources(task.request).estimatedResidentBytes,
                        context.lease.resources.estimatedResidentBytes,
                    );
                    // A covered owner can take an idle lane directly, even
                    // when its previous parent still holds its own reservation.
                    if (
                        enclosed &&
                        warm !== undefined &&
                        !warm.closed &&
                        !warm.exited &&
                        warm.memory.attach(context, budget, warm.memory.bytes)
                    ) {
                        const exit = destroyWorker(warm);
                        proof?.(exit);
                        trackPendingGroupProof(task.cancelGroup, exit);
                        if (task.sessionKey !== undefined || task.closeSessionKey !== undefined) {
                            return exit.then((terminated) => {
                                const error = new Error('Warm WASM lane exceeds the enclosing resident budget');
                                if (!terminated) {
                                    markUnprovenNativeTermination(error, 'WASM worker termination could not be confirmed');
                                }
                                throw error;
                            });
                        }
                        retiring = exit;
                    }
                    task.accountMemory = (entry, bytes) => entry.memory.stage(context, budget, enclosed, bytes);
                }
                return new Promise<unknown>((complete, fail) => {
                    task.resolve = complete;
                    task.reject = fail;
                    started = true;
                    if (warm !== undefined && !warm.closed && !warm.exited) {
                        dispatchToWorker(warm, task);
                        return;
                    }
                    if (warm !== undefined) {
                        workers.delete(warm);
                        warm.closed = true;
                        if (task.targetWorker !== undefined) {
                            complete({closed: true});
                            return;
                        }
                        // The token was released on exit. Use this admission
                        // for a cold replacement within the same deadline.
                        startingWorkers += 1;
                    }
                    void startWorkerAndDispatch(task, retiring);
                });
            },
            warm?.memory.token,
        );
        const releaseLane = () => {
            clearTaskDeadline(task);
            if (!started && warm === undefined) {
                startingWorkers -= 1;
            }
            const entry = task.lane;
            if (entry !== undefined && !entry.closed && !entry.exited) {
                entry.busy = false;
                // Reclaim the worker that has been idle longest first.
                workers.delete(entry);
                workers.add(entry);
                scheduleIdleEviction(entry);
                broker?.recheck();
            }
            pumpQueue();
        };
        void pending.then(
            (value) => {
                releaseLane();
                resolve(value);
            },
            (error: unknown) => {
                releaseLane();
                reject(error);
            },
        );
    }

    async function startWorkerAndDispatch(task: IQueuedTask, retiring?: Promise<boolean>) {
        const {job} = task;
        job.end('queueMs');
        const {path: workerPath} = resolveWorkerScriptPath();
        let entry: IWarmPageOpsWorker | null = null;
        let slotReleased = false;
        let startupSettled = false;

        const releaseStartupSlot = () => {
            if (!slotReleased) {
                slotReleased = true;
                startingWorkers = Math.max(0, startingWorkers - 1);
            }
        };

        const cleanupStartupCancel = () => {
            activeStartupCancels.delete(cancelDuringStartup);
            if (task.cancelActive === cancelDuringStartup) {
                task.cancelActive = null;
            }
            task.signal?.removeEventListener('abort', onStartupAbort);
            unregisterCancel(task.cancelGroup, onStartupCancelGroup);
        };

        const cancelDuringStartup = (reason: unknown): Promise<boolean> => {
            if (startupSettled) {
                return Promise.resolve(true);
            }
            startupSettled = true;
            clearTaskDeadline(task);
            cleanupStartupCancel();
            releaseStartupSlot();
            const proof = retiring ?? Promise.resolve(true);
            task.onTerminationProof?.(proof);
            task.reject(reason);
            pumpQueue();
            return proof;
        };

        const onStartupAbort = () => {
            void cancelDuringStartup(getAbortReason(task.signal!));
        };

        const onStartupCancelGroup = () => cancelDuringStartup(createAbortError('Operation canceled'));

        task.cancelActive = cancelDuringStartup;
        activeStartupCancels.add(cancelDuringStartup);
        registerCancel(task.cancelGroup, onStartupCancelGroup);
        if (isTaskExpired(task)) {
            task.timedOut = true;
            void cancelDuringStartup(createTaskTimeoutError(task));
            return;
        }
        if (task.signal) {
            if (task.signal.aborted) {
                onStartupAbort();
                return;
            }
            task.signal.addEventListener('abort', onStartupAbort, {once: true});
        }

        try {
            if (retiring !== undefined) {
                if (!(await retiring)) {
                    throw markUnprovenNativeTermination(
                        new Error('Warm PageOps worker termination could not be confirmed'),
                        'WASM worker termination could not be confirmed',
                    );
                }
                if (startupSettled) {
                    return;
                }
            }
            job.begin('compileReadyMs');
            const wasmModule = await loadPdfPageOpsWasmModule(task.wasmPath);
            job.end('compileReadyMs');
            if (startupSettled || isTaskExpired(task)) {
                if (!startupSettled) {
                    task.timedOut = true;
                    void cancelDuringStartup(createTaskTimeoutError(task));
                }
                return;
            }
            if (task.signal?.aborted) {
                onStartupAbort();
                return;
            }
            const worker = new Worker(workerPath, {workerData: {wasmModule}});
            entry = {
                wasmPath: task.wasmPath,
                worker,
                busy: true,
                closed: false,
                exited: false,
                idleTimer: null,
                terminationPromise: null,
                memory: new DesktopWasmLaneMemory(task.laneBroker ?? null),
                sessions: new Set(),
            };
            task.lane = entry;
            const lane = entry;
            worker.once('exit', () => {
                lane.exited = true;
                lane.memory.release();
                if (!lane.busy && !lane.closed) {
                    lane.closed = true;
                    clearIdleTimer(lane);
                    workers.delete(lane);
                    pumpQueue();
                }
            });
            startupSettled = true;
            cleanupStartupCancel();
            workers.add(entry);
            releaseStartupSlot();
            dispatchToWorker(entry, task);
        } catch (error) {
            if (startupSettled) {
                if (entry) {
                    void destroyWorker(entry);
                }
                return;
            }
            startupSettled = true;
            job.markFailure('startup-error');
            clearTaskDeadline(task);
            cleanupStartupCancel();
            releaseStartupSlot();
            if (entry) {
                void destroyWorker(entry);
            }
            task.reject(error);
            pumpQueue();
        }
    }

    function dispatchToWorker(entry: IWarmPageOpsWorker, task: IQueuedTask) {
        entry.busy = true;
        clearIdleTimer(entry);
        const {job} = task;
        job.end('queueMs');
        job.setIfUnset('compileReadyMs', 0);
        if (task.sessionKey !== undefined) {
            entry.sessions.add(task.sessionKey);
        }
        let requestId = ++nextRequestId;
        const rollback = prepareAbortedWriteRollback(task.request);
        let host = toHostOptions(task, rollback);
        let settled = false;
        let retiringOrPublishing = false;
        let canceledAfterReply = false;
        let cancellationReason: unknown;
        let terminationProofPromise: Promise<boolean> | null = null;

        const cleanupWorkerListeners = () => {
            entry.worker.off('message', onMessage);
            entry.worker.off('error', onError);
            entry.worker.off('exit', onExit);
        };

        const cleanupCancelAndDeadline = () => {
            clearTaskDeadline(task);
            if (task.cancelActive === cancelDispatched) {
                task.cancelActive = null;
            }
            task.signal?.removeEventListener('abort', onAbort);
            unregisterCancel(task.cancelGroup, onCancelGroup);
        };

        const cleanup = () => {
            cleanupWorkerListeners();
            cleanupCancelAndDeadline();
        };

        const recordReplyCancellation = (reason: unknown): Promise<boolean> => {
            if (!canceledAfterReply) {
                canceledAfterReply = true;
                cancellationReason = reason;
            }
            return terminationProofPromise ?? Promise.resolve(true);
        };

        const assertPublicationCurrent = () => {
            if (canceledAfterReply) {
                throw cancellationReason;
            }
            task.signal?.throwIfAborted();
            if (isCommandCancelGroupCanceled(task.cancelGroup)) {
                throw createAbortError('Operation canceled');
            }
            if (isTaskExpired(task)) {
                throw createTaskTimeoutError(task);
            }
        };

        /** A sealed tail is accepted only while the request is still current, and handed over before the reply resolves. */
        const acceptAppendExtent = (appendExtent: unknown) => {
            if (appendExtent === undefined) {
                return;
            }
            assertPublicationCurrent();
            if (task.appendExtents === undefined) {
                throw new PdfPageOpsNativeError('io', 'evb-pdf-page-ops returned an append extent this request did not ask for');
            }
            task.appendExtents.onSealed(bindSealedAppendExtent(appendExtent, rollback.stagedOutputPath));
        };

        const finishSuccess = (rawData: unknown, retireWorker: boolean, appendExtent?: unknown) => {
            const data = withoutDeferredPartial(rawData, rollback);
            if (settled) {
                return;
            }
            settled = true;
            if (task.closeSessionKey !== undefined) {
                entry.sessions.delete(task.closeSessionKey);
            }
            if (retireWorker) {
                // High-water retirement: detach worker message/error/exit listeners, but keep
                // cancellation and deadline listeners active until worker exit is confirmed.
                retiringOrPublishing = true;
                cleanupWorkerListeners();
                if (task.signal?.aborted) {
                    recordReplyCancellation(getAbortReason(task.signal));
                } else if (isTaskExpired(task)) {
                    task.timedOut = true;
                    recordReplyCancellation(createTaskTimeoutError(task));
                }
                let retirementCancelled = false;
                let finalRetirementCancelError: unknown = null;
                const exitProof = destroyWorker(entry);
                job.releaseAfter(exitProof);
                const proof = exitProof.then(async (terminated) => {
                    if (terminated) {
                        if (canceledAfterReply) {
                            retirementCancelled = true;
                            finalRetirementCancelError = cancellationReason;
                        } else if (task.signal?.aborted) {
                            retirementCancelled = true;
                            finalRetirementCancelError = getAbortReason(task.signal);
                        } else if (isTaskExpired(task)) {
                            task.timedOut = true;
                            retirementCancelled = true;
                            finalRetirementCancelError = createTaskTimeoutError(task);
                        }
                        if (retirementCancelled) {
                            await cleanupStagedPartials(rollback);
                        }
                    }
                    return terminated;
                });
                terminationProofPromise = proof;
                trackPendingGroupProof(task.cancelGroup, proof);
                task.onTerminationProof?.(proof);
                void proof.then(
                    async (terminated) => {
                        if (!terminated) {
                            cleanupCancelAndDeadline();
                            task.reject(
                                attachUnprovenTerminationMarker(
                                    new Error('evb-pdf-page-ops worker high-water retirement termination could not be confirmed'),
                                    'evb-pdf-page-ops worker high-water retirement termination could not be confirmed',
                                ),
                            );
                            pumpQueue();
                            return;
                        }
                        if (retirementCancelled) {
                            cleanupCancelAndDeadline();
                            task.reject(finalRetirementCancelError);
                            pumpQueue();
                            return;
                        }
                        try {
                            await commitDeferredStagedOutput(rollback, assertPublicationCurrent);
                            acceptAppendExtent(appendExtent);
                            task.resolve(data);
                        } catch (error) {
                            await cleanupStagedPartials(rollback);
                            task.reject(error);
                        } finally {
                            cleanupCancelAndDeadline();
                        }
                        pumpQueue();
                    },
                    (proofError) => {
                        cleanupCancelAndDeadline();
                        task.reject(
                            attachUnprovenTerminationMarker(
                                new Error(
                                    `evb-pdf-page-ops worker high-water retirement check failed: ${proofError instanceof Error ? proofError.message : String(proofError)}`,
                                ),
                                'evb-pdf-page-ops worker high-water retirement termination could not be confirmed',
                            ),
                        );
                        pumpQueue();
                    },
                );
                return;
            }
            const releaseWarmWorker = () => {
                job.begin('releaseMs');
                cleanupCancelAndDeadline();
                job.end('releaseMs');
            };
            cleanupWorkerListeners();
            if (rollback.deferredCommit !== undefined || appendExtent !== undefined) {
                retiringOrPublishing = true;
                void (async () => {
                    try {
                        await commitDeferredStagedOutput(rollback, assertPublicationCurrent);
                        acceptAppendExtent(appendExtent);
                        task.resolve(data);
                    } catch (error) {
                        await cleanupStagedPartials(rollback);
                        task.reject(error);
                    } finally {
                        releaseWarmWorker();
                    }
                })();
                return;
            }
            task.resolve(data);
            releaseWarmWorker();
        };

        const finishError = (error: unknown, terminateWorker: boolean, rollbackOnTerminate = true): Promise<boolean> => {
            if (settled) {
                return terminationProofPromise ?? Promise.resolve(true);
            }
            settled = true;
            cleanup();
            if (terminateWorker) {
                // Keep termination and rollback under this main-thread owner:
                // wait for the worker to actually stop writing before rolling
                // back any in-place append or staging sibling and rejecting.
                const exitProof = destroyWorker(entry);
                job.releaseAfter(exitProof);
                const proof = exitProof.then(async (terminated) => {
                    if (terminated && rollbackOnTerminate) {
                        await rollbackAbortedWrite(rollback);
                    }
                    return terminated;
                });
                terminationProofPromise = proof;
                trackPendingGroupProof(task.cancelGroup, proof);
                task.onTerminationProof?.(proof);
                void proof.then(
                    (terminated) => {
                        const finalError = terminated
                            ? error
                            : attachUnprovenTerminationMarker(error, 'evb-pdf-page-ops worker termination could not be confirmed');
                        task.reject(finalError);
                        pumpQueue();
                    },
                    (proofError) => {
                        const finalError = attachUnprovenTerminationMarker(
                            error,
                            `evb-pdf-page-ops worker termination check failed: ${proofError instanceof Error ? proofError.message : String(proofError)}`,
                        );
                        task.reject(finalError);
                        pumpQueue();
                    },
                );
                return proof;
            }
            job.begin('releaseMs');
            job.end('releaseMs');
            task.reject(error);
            return Promise.resolve(true);
        };

        const cancelDispatched = (reason: unknown) => {
            if (retiringOrPublishing) {
                return recordReplyCancellation(reason);
            }
            return finishError(reason, true);
        };

        const onMessage = (reply: TWorkerReply) => {
            if (!reply || typeof reply !== 'object' || reply.id !== requestId) {
                return;
            }
            if (reply.kind !== task.request.kind) {
                void finishError(new Error(`evb-pdf-page-ops worker answered ${String(reply.kind)} for ${task.request.kind}`), true);
                return;
            }
            const memory = readWasmLinearMemorySample(reply, 'page-ops');
            const overBudget =
                memory !== null &&
                (task.accountMemory?.(
                    entry,
                    Math.max(
                        DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
                        memory.retainedLinearBytes,
                        reply.retireWorker ? memory.peakLinearBytes : 0,
                    ),
                ) ??
                    false);
            const limit = reply.retirementLimitBytes;
            const shouldRetire =
                overBudget ||
                reply.retireWorker === true ||
                memory === null ||
                typeof limit !== 'number' ||
                !Number.isSafeInteger(limit) ||
                limit <= 0 ||
                memory.retainedLinearBytes > limit;
            job.merge(reply.telemetry);
            if (reply.ok) {
                finishSuccess(reply.data, shouldRetire, reply.appendExtent);
            } else if (reply.appendReplayReady === true && host.appendExtents?.allowTail && !shouldRetire && !job.didTrap) {
                try {
                    assertPublicationCurrent();
                    host = {...host, appendExtents: {...host.appendExtents, allowTail: false}};
                    requestId = ++nextRequestId;
                    entry.worker.postMessage({id: requestId, request: task.request, host});
                } catch (error) {
                    void finishError(error, true);
                }
            } else {
                job.markFailure(job.didTrap ? 'trap' : 'native-error');
                void finishError(decodeWorkerError(reply), shouldRetire, false);
            }
        };

        const onError = (error: Error) => {
            job.markFailure('worker-exit');
            void finishError(error, true);
        };

        const onExit = (code: number) => {
            job.markFailure('worker-exit');
            void finishError(new Error(`evb-pdf-page-ops worker exited unexpectedly with code ${code}`), true);
        };

        const onAbort = () => {
            void cancelDispatched(getAbortReason(task.signal!));
        };

        const onCancelGroup = () => cancelDispatched(createAbortError('Operation canceled'));

        task.cancelActive = cancelDispatched;
        entry.worker.on('message', onMessage);
        entry.worker.on('error', onError);
        entry.worker.on('exit', onExit);
        registerCancel(task.cancelGroup, onCancelGroup);
        if (isTaskExpired(task)) {
            task.timedOut = true;
            void finishError(createTaskTimeoutError(task), true);
            return;
        }
        if (task.signal) {
            if (task.signal.aborted) {
                onAbort();
                return;
            }
            task.signal.addEventListener('abort', onAbort, {once: true});
        }

        // The worker gets its own copy of the password, transferred so no clone stays behind; it zeros it when done.
        const passwordCopy = task.passwordBytes === undefined ? undefined : new Uint8Array(task.passwordBytes);
        const workerRequest = toWorkerRequest(task, rollback);
        try {
            entry.worker.postMessage(
                {
                    id: requestId,
                    request: passwordCopy === undefined ? workerRequest : {...workerRequest, passwordBytes: passwordCopy},
                    host,
                },
                passwordCopy === undefined ? [] : [passwordCopy.buffer],
            );
        } catch (error) {
            passwordCopy?.fill(0);
            void finishError(error, true);
        }
    }

    async function runInlineFallback(
        wasmPath: string,
        request: TDesktopPageOpsRequest,
        passwordBytes: Uint8Array | undefined,
        options: IRunDesktopPageOpsWasmOptions,
        job: WasmJob,
    ): Promise<unknown> {
        options.signal?.throwIfAborted();
        job.end('queueMs');
        job.begin('compileReadyMs');
        let runnerPromise = inlineRunners.get(wasmPath);
        if (!runnerPromise) {
            runnerPromise = loadPdfPageOpsWasmModule(wasmPath)
                .then((mod) => createPdfPageOpsWasmRunner(mod))
                .catch((error: unknown) => {
                    if (inlineRunners.get(wasmPath) === runnerPromise) {
                        inlineRunners.delete(wasmPath);
                    }
                    throw error;
                });
            inlineRunners.set(wasmPath, runnerPromise);
        }
        const runner = await runnerPromise;
        job.end('compileReadyMs');
        options.signal?.throwIfAborted();
        const passwordCopy = passwordBytes === undefined ? undefined : new Uint8Array(passwordBytes);
        runner.attachRequestTelemetry?.(job);
        job.begin('executeMs');
        try {
            const appendOutcome: IDesktopPageOpsAppendOutcome = {sealed: null};
            const result = executeDesktopPageOpsRequest(
                runner,
                request.kind === 'decrypt' && passwordCopy !== undefined ? {...request, passwordBytes: passwordCopy} : request,
                toHostOptions({maxResponseBytes: options.maxResponseBytes, appendExtents: options.appendExtents}, {}),
                appendOutcome,
            );
            options.signal?.throwIfAborted();
            if (appendOutcome.sealed !== null) {
                options.appendExtents?.onSealed(appendOutcome.sealed);
            }
            return result;
        } finally {
            job.end('executeMs');
            runner.attachRequestTelemetry?.(null);
            passwordCopy?.fill(0);
        }
    }

    async function runWithBrokerAdmission(
        request: TDesktopPageOpsRequest,
        options: IRunDesktopPageOpsWasmOptions,
        effectiveTimeoutMs: number,
        deadlineMs: number | null,
        job: WasmJob,
        execute: (effectiveTerminationProof: TTerminationProofSink | undefined, context?: IJobBrokerRunContext) => Promise<unknown>,
        resumeParked?: IJobBrokerParkedMemory,
    ): Promise<unknown> {
        const requiredResources = resolvePageOpsWasmResources(request);
        const configuredBroker = getConfiguredMainJobBroker();
        const heldLease = getActiveJobBrokerLease(options.brokerRun, configuredBroker ?? undefined);
        const callerTerminationProof =
            heldLease === undefined
                ? options.onTerminationProof
                : mergeTerminationProofSinks(options.brokerRun?.onTerminationProof, options.onTerminationProof);
        if (heldLease !== undefined) {
            if (isPixelSizedRequest(request) && heldLease.resources.estimatedResidentBytes < requiredResources.estimatedResidentBytes) {
                throw new RangeError(
                    `Enclosing JobBroker lease resident budget (${heldLease.resources.estimatedResidentBytes} bytes) is insufficient for ${request.kind} (requires ${requiredResources.estimatedResidentBytes} bytes)`,
                );
            }
            return execute(callerTerminationProof, options.brokerRun);
        }
        if (configuredBroker === null) {
            return execute(callerTerminationProof);
        }
        if (options.signal?.aborted) {
            throw getAbortReason(options.signal);
        }
        const admissionController = new AbortController();
        let admitted = false;
        let admissionSettled = false;
        let admissionTimer: NodeJS.Timeout | null = null;
        const onExternalAbort = () => {
            if (!admissionSettled) {
                admissionController.abort(getAbortReason(options.signal!));
            }
        };
        const cleanupAdmission = () => {
            if (admissionTimer !== null) {
                clearTimeout(admissionTimer);
                admissionTimer = null;
            }
            activeAdmissionCancels.delete(cancelDuringAdmission);
            options.signal?.removeEventListener('abort', onExternalAbort);
            unregisterCancel(options.cancelGroup, onCancelGroup);
        };
        const cancelDuringAdmission = (reason: unknown): Promise<boolean> => {
            if (admissionSettled) {
                return Promise.resolve(true);
            }
            admissionSettled = true;
            cleanupAdmission();
            admissionController.abort(reason);
            const proof = Promise.resolve(true);
            callerTerminationProof?.(proof);
            return proof;
        };
        const onCancelGroup = () => cancelDuringAdmission(createAbortError('Operation canceled'));
        activeAdmissionCancels.add(cancelDuringAdmission);
        registerCancel(options.cancelGroup, onCancelGroup);
        options.signal?.addEventListener('abort', onExternalAbort, {once: true});
        if (deadlineMs !== null) {
            const waitMs = Math.max(0, deadlineMs - Date.now());
            admissionTimer = setTimeout(() => {
                job.markFailure('timeout');
                void cancelDuringAdmission(
                    new Error(`${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`),
                );
            }, waitMs);
            admissionTimer.unref();
        }
        try {
            return await configuredBroker.run(
                {
                    ownerId: `pdf-page-ops:${options.cancelGroup ?? options.commandLabel ?? 'wasm'}`,
                    kind: 'pdf-page-ops',
                    priority: 'user',
                    admissionClass: 'leaf',
                    resources: requiredResources,
                    signal: admissionController.signal,
                    ...(resumeParked === undefined ? {} : {resumeParked}),
                },
                (context) => {
                    admitted = true;
                    admissionSettled = true;
                    cleanupAdmission();
                    return execute(mergeTerminationProofSinks(context.onTerminationProof, callerTerminationProof), context);
                },
            );
        } catch (error) {
            if (!admitted) {
                admissionSettled = true;
                cleanupAdmission();
                if (options.signal?.aborted) {
                    throw getAbortReason(options.signal);
                }
                if (admissionController.signal.aborted) {
                    throw admissionController.signal.reason instanceof Error
                        ? admissionController.signal.reason
                        : createAbortError('Operation canceled');
                }
            }
            throw error;
        }
    }

    function run(wasmPath: string, request: TDesktopPageOpsRequest, options: IRunDesktopPageOpsWasmOptions = {}): Promise<unknown> {
        const job = new WasmJob('page-ops', 'desktop');
        job.begin('queueMs');
        const pending = runJob(wasmPath, request, options, job);
        void pending.then(
            () => job.finish('ok'),
            (error: unknown) => job.finish(job.failureOutcome(isAbortError(error) ? 'canceled' : 'startup-error')),
        );
        return pending;
    }

    function runJob(
        wasmPath: string,
        request: TDesktopPageOpsRequest,
        options: IRunDesktopPageOpsWasmOptions,
        job: WasmJob,
    ): Promise<unknown> {
        if (options.signal?.aborted) {
            return Promise.reject(getAbortReason(options.signal));
        }
        if (isCommandCancelGroupCanceled(options.cancelGroup)) {
            return Promise.reject(createAbortError('Operation canceled'));
        }
        // The password stays the caller's; only the posted request carries a copy of it.
        const passwordBytes = request.kind === 'decrypt' ? request.passwordBytes : undefined;
        let requestSnapshot: TDesktopPageOpsRequest;
        try {
            requestSnapshot = structuredClone(
                request.kind === 'decrypt' ? {kind: request.kind, inputPath: request.inputPath, outputPath: request.outputPath} : request,
            );
        } catch (error) {
            return Promise.reject(error);
        }
        let appendExtents: IDesktopPageOpsAppendExtentsOption | undefined;
        if (options.appendExtents !== undefined) {
            if (request.kind !== 'replacePageImages' && request.kind !== 'recompressImages') {
                return Promise.reject(new PdfPageOpsNativeError('invalid-request', `${request.kind} cannot write append extents`));
            }
            appendExtents = {...structuredClone(toAppendExtentsHost(options.appendExtents)), onSealed: options.appendExtents.onSealed};
        }
        const {sessionKey, closeSessionKey} = getWorkerSessionKeys(requestSnapshot);
        const broker = resolveDesktopWasmLaneBroker(options.brokerRun);
        if (closeSessionKey !== undefined && resolveWorkerScriptPath().exists) {
            const hasHolders = [...workers].some(
                (entry) =>
                    entry.memory.broker === broker && !entry.closed && entry.wasmPath === wasmPath && entry.sessions.has(closeSessionKey),
            );
            if (!hasHolders) {
                return Promise.resolve({closed: true});
            }
        }
        const effectiveTimeoutMs = options.timeoutMs === undefined ? DEFAULT_PAGE_OPS_TIMEOUT_MS : options.timeoutMs;
        const deadlineMs = effectiveTimeoutMs > 0 ? Date.now() + effectiveTimeoutMs : null;
        if (options.signal?.aborted) {
            return Promise.reject(getAbortReason(options.signal));
        }
        if (deadlineMs !== null && Date.now() >= deadlineMs) {
            job.markFailure('timeout');
            return Promise.reject(new Error(`${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`));
        }
        // Unbuilt Vitest unit runs execute the exact same WASM module inline when
        // dist-electron/pdf-page-ops-worker.js has not been bundled yet.
        const workerScript = resolveWorkerScriptPath();
        if (!workerScript.exists) {
            if (__dirname.includes('app.asar')) {
                return Promise.reject(new Error(`evb-pdf-page-ops worker is missing: ${workerScript.path}`));
            }
            return runWithBrokerAdmission(requestSnapshot, options, effectiveTimeoutMs, deadlineMs, job, () =>
                runInlineFallback(
                    wasmPath,
                    requestSnapshot,
                    passwordBytes,
                    {...options, ...(appendExtents === undefined ? {} : {appendExtents})},
                    job,
                ),
            );
        }
        const enqueueTask = (targetWorker?: IWarmPageOpsWorker) => {
            if (options.signal?.aborted) {
                return Promise.reject(getAbortReason(options.signal));
            }
            if (deadlineMs !== null && Date.now() >= deadlineMs) {
                job.markFailure('timeout');
                return Promise.reject(new Error(`${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`));
            }
            return new Promise<unknown>((resolve, rejectJob) => {
                const reject = (reason: unknown) => {
                    if (task.timedOut) {
                        job.markFailure('timeout');
                    }
                    rejectJob(reason);
                };
                const task: IQueuedTask = {
                    wasmPath,
                    request: requestSnapshot,
                    passwordBytes,
                    sessionKey,
                    closeSessionKey,
                    ...(targetWorker === undefined ? {} : {targetWorker}),
                    signal: options.signal,
                    deadlineMs,
                    effectiveTimeoutMs,
                    deadlineTimer: null,
                    timedOut: false,
                    cancelActive: null,
                    cancelGroup: options.cancelGroup,
                    commandLabel: options.commandLabel,
                    maxResponseBytes: options.maxResponseBytes,
                    appendExtents,
                    brokerRun: options.brokerRun,
                    onTerminationProof: options.onTerminationProof,
                    resolve,
                    reject,
                    job,
                };
                const removeFromQueue = (reason: unknown): Promise<boolean> => {
                    const index = queue.indexOf(task);
                    if (index >= 0) {
                        queue.splice(index, 1);
                        clearTaskDeadline(task);
                        task.cancelActive = null;
                        if (task.onAbort) {
                            task.signal?.removeEventListener('abort', task.onAbort);
                        }
                        if (task.onCancelGroup) {
                            unregisterCancel(task.cancelGroup, task.onCancelGroup);
                        }
                        const proof = Promise.resolve(true);
                        task.onTerminationProof?.(proof);
                        reject(reason);
                        return proof;
                    }
                    return Promise.resolve(true);
                };
                task.cancelActive = removeFromQueue;
                if (deadlineMs !== null) {
                    const remainingMs = Math.max(1, deadlineMs - Date.now());
                    task.deadlineTimer = setTimeout(() => {
                        task.timedOut = true;
                        task.deadlineTimer = null;
                        void task.cancelActive?.(createTaskTimeoutError(task));
                    }, remainingMs);
                    task.deadlineTimer.unref();
                }
                if (options.signal) {
                    task.onAbort = () => {
                        void removeFromQueue(getAbortReason(options.signal!));
                    };
                    options.signal.addEventListener('abort', task.onAbort, {once: true});
                }
                if (options.cancelGroup) {
                    task.onCancelGroup = () => removeFromQueue(createAbortError('Operation canceled'));
                    registerCancel(options.cancelGroup, task.onCancelGroup);
                }
                queue.push(task);
                pumpQueue();
            });
        };

        if (closeSessionKey !== undefined) {
            const holders = [...workers].filter(
                (entry) =>
                    entry.memory.broker === broker && !entry.closed && entry.wasmPath === wasmPath && entry.sessions.has(closeSessionKey),
            );
            if (holders.length === 0) {
                return Promise.resolve({closed: true});
            }
            // Close holders sequentially under the single-worker lease so every holder settles
            // before the lease releases even if an earlier holder fails. Stop advancing on
            // signal abort, group cancellation, or deadline expiration.
            return (async () => {
                let firstError: unknown;
                let hasError = false;
                let canceledByGroup = false;
                const markGroupCanceled = () => {
                    canceledByGroup = true;
                    return Promise.resolve(true);
                };
                registerCancel(options.cancelGroup, markGroupCanceled);
                try {
                    for (const holder of holders) {
                        if (holder.closed || !workers.has(holder) || !holder.sessions.has(closeSessionKey)) {
                            continue;
                        }
                        if (options.signal?.aborted) {
                            if (!hasError) {
                                hasError = true;
                                firstError = getAbortReason(options.signal);
                            }
                            break;
                        }
                        if (canceledByGroup) {
                            if (!hasError) {
                                hasError = true;
                                firstError = createAbortError('Operation canceled');
                            }
                            break;
                        }
                        if (deadlineMs !== null && Date.now() >= deadlineMs) {
                            job.markFailure('timeout');
                            const timeoutError = new Error(
                                `${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`,
                            );
                            if (!hasError) {
                                hasError = true;
                                firstError = timeoutError;
                            }
                            break;
                        }
                        try {
                            await enqueueTask(holder);
                        } catch (error) {
                            if (!hasError) {
                                hasError = true;
                                firstError = error;
                            } else {
                                const unproven = getUnprovenNativeTerminationDetail(error);
                                if (unproven !== undefined) {
                                    firstError = attachUnprovenTerminationMarker(firstError, unproven);
                                }
                            }
                        }
                    }
                } finally {
                    unregisterCancel(options.cancelGroup, markGroupCanceled);
                }
                if (hasError) {
                    throw firstError;
                }
                return {closed: true};
            })();
        }
        return enqueueTask();
    }

    function shutdown() {
        for (const unregister of unregisterReclaimers.values()) {
            unregister();
        }
        unregisterReclaimers.clear();
        const shutdownError = new Error('PDF page-ops worker pool shut down');
        for (const cancelAdmission of [...activeAdmissionCancels]) {
            void cancelAdmission(shutdownError);
        }
        for (const cancelStartup of [...activeStartupCancels]) {
            void cancelStartup(shutdownError);
        }
        for (const task of queue.splice(0)) {
            clearTaskDeadline(task);
            task.cancelActive = null;
            if (task.onAbort) {
                task.signal?.removeEventListener('abort', task.onAbort);
            }
            if (task.onCancelGroup) {
                unregisterCancel(task.cancelGroup, task.onCancelGroup);
            }
            task.reject(shutdownError);
        }
        for (const entry of [...workers]) {
            void destroyWorker(entry);
        }
        for (const runnerPromise of inlineRunners.values()) {
            void runnerPromise.then((runner) => runner.dispose()).catch(() => undefined);
        }
        inlineRunners.clear();
    }

    return {
        run,
        shutdown,
    };
}

const pageOpsWorkerPool = createPageOpsWorkerPool();

/**
 * Runs one typed Desktop PageOps request in a pooled worker and resolves its
 * decoded result after every check and the deferred commit.
 */
export function runDesktopPageOpsWasm<K extends TDesktopPageOpsKind>(
    wasmPath: string,
    request: TDesktopPageOpsRequest<K>,
    options: IRunDesktopPageOpsWasmOptions = {},
): Promise<IDesktopPageOpsReplyMap[K]> {
    return pageOpsWorkerPool.run(wasmPath, request as TDesktopPageOpsRequest, options) as Promise<IDesktopPageOpsReplyMap[K]>;
}

/**
 * Runs the Scan Cleanup raster witnesses against the PageOps artifact at
 * `wasmPath` inside a one-shot PageOps worker. `identity` pins the bytes the
 * caller selected; a replaced file rejects instead of probing other bytes.
 * Resolves `false` when a witness fails and rejects on transport or I/O
 * failures, including a missing built worker.
 */
export async function probeDesktopPageOpsRasterCapabilities(wasmPath: string, identity: string): Promise<boolean> {
    const {path: workerPath} = resolveWorkerScriptPath();
    const wasmModule = await loadPdfPageOpsWasmModule(wasmPath, identity);
    return runResultWorkerTask<boolean>({
        workerPath,
        workerData: {
            kind: 'page-ops-raster-capability',
            wasmModule,
        },
        timeoutMs: DEFAULT_PAGE_OPS_TIMEOUT_MS,
        invalidPayloadMessage: 'evb-pdf-page-ops worker returned an invalid raster capability payload',
        invalidResultMessage: 'evb-pdf-page-ops worker returned an invalid raster capability result',
        createStartupError: (message) => new Error(`evb-pdf-page-ops worker failed to start: ${message}`),
        createWorkerExitError: (code) => new Error(`evb-pdf-page-ops worker exited unexpectedly with code ${code}`),
        decodeResult: (data) => (typeof data === 'boolean' ? data : null),
    });
}

export function shutdownPdfPageOpsWorkers() {
    pageOpsWorkerPool.shutdown();
}
