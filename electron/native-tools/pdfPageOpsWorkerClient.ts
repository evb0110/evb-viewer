import {statSync} from 'node:fs';
import {lstat, rename, rm, truncate, unlink} from 'node:fs/promises';
import {dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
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
import {registerCommandCancelHandler} from '@electron/native-tools/commandCancellationScope';
import type {IJobResourceVector} from '@electron/resources/jobBroker';
import {
    createDesktopWasmWorkerPool,
    DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
    getDesktopWasmAbortReason,
    resolveDesktopWasmWorkerScript,
    runWasmJob,
    type IDesktopWasmExchange,
    type IDesktopWasmLane,
    type IDesktopWasmRunOptions,
    type IDesktopWasmTask,
} from '@electron/native-tools/desktopWasmWorkerPool';
import {createAbortError} from '@electron/utils/abort';
import {attachUnprovenTerminationMarker, getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {runResultWorkerTask} from '@electron/utils/workerTask';
import type {WasmJob} from '@wasm-runtime/wasmJobTelemetry';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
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

export interface IRunDesktopPageOpsWasmOptions extends IDesktopWasmRunOptions {
    /** Largest guest JSON or report accepted before decoding; over it the request fails `too-large`. */
    maxResponseBytes?: number;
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
function toWorkerRequest(task: IPageOpsTask, rollback: IAbortedWriteRollback): TDesktopPageOpsRequest {
    if (
        rollback.deferredCommit !== undefined &&
        (task.request.kind === 'renderScanCleanupRaster' || task.request.kind === 'extractMrcDecoded')
    ) {
        return {...task.request, keepPartials: true};
    }
    return task.request;
}

function toHostOptions(
    task: Pick<IPageOpsTask, 'maxResponseBytes' | 'appendExtents'>,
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

interface IPageOpsTask extends IDesktopWasmTask<unknown> {
    /** Structured snapshot of the caller's request, without its password bytes. */
    request: TDesktopPageOpsRequest;
    /** The caller's password bytes; the client copies them only when it posts the request. */
    passwordBytes: Uint8Array | undefined;
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
    maxResponseBytes: number | undefined;
    appendExtents: IDesktopPageOpsAppendExtentsOption | undefined;
}

function openPageOpsExchange(lane: IDesktopWasmLane, task: IPageOpsTask): IDesktopWasmExchange<unknown> {
    if (task.sessionKey !== undefined) {
        lane.sessions.add(task.sessionKey);
    }
    const rollback = prepareAbortedWriteRollback(task.request);
    let host = toHostOptions(task, rollback);
    return {
        post(id) {
            // The worker gets its own copy of the password, transferred so no clone stays behind; it zeros it when done.
            const passwordCopy = task.passwordBytes === undefined ? undefined : new Uint8Array(task.passwordBytes);
            const workerRequest = toWorkerRequest(task, rollback);
            try {
                lane.worker.postMessage(
                    {id, request: passwordCopy === undefined ? workerRequest : {...workerRequest, passwordBytes: passwordCopy}, host},
                    passwordCopy === undefined ? [] : [passwordCopy.buffer],
                );
            } catch (error) {
                passwordCopy?.fill(0);
                throw error;
            }
        },
        rollback: () => rollbackAbortedWrite(rollback),
        discard: () => cleanupStagedPartials(rollback),
        onReply(reply: TWorkerReply, dispatch) {
            const {job} = task;
            if (reply.kind !== task.request.kind) {
                void dispatch.fail(new Error(`evb-pdf-page-ops worker answered ${String(reply.kind)} for ${task.request.kind}`), true);
                return;
            }
            const memory = readWasmLinearMemorySample(reply, 'page-ops');
            const overBudget =
                memory !== null &&
                (task.accountMemory?.(
                    lane,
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
                if (task.closeSessionKey !== undefined) {
                    lane.sessions.delete(task.closeSessionKey);
                }
                const data = withoutDeferredPartial(reply.data, rollback);
                const {appendExtent} = reply;
                dispatch.commit(shouldRetire, async () => {
                    await commitDeferredStagedOutput(rollback, dispatch.assertCurrent);
                    // A sealed tail is accepted only while the request is still current, and handed over before the reply resolves.
                    if (appendExtent !== undefined) {
                        dispatch.assertCurrent();
                        if (task.appendExtents === undefined) {
                            throw new PdfPageOpsNativeError(
                                'io',
                                'evb-pdf-page-ops returned an append extent this request did not ask for',
                            );
                        }
                        task.appendExtents.onSealed(bindSealedAppendExtent(appendExtent, rollback.stagedOutputPath));
                    }
                    return data;
                });
            } else if (reply.appendReplayReady === true && host.appendExtents?.allowTail && !shouldRetire && !job.didTrap) {
                try {
                    dispatch.assertCurrent();
                    host = {...host, appendExtents: {...host.appendExtents, allowTail: false}};
                    dispatch.repost();
                } catch (error) {
                    void dispatch.fail(error, true);
                }
            } else {
                job.markFailure(job.didTrap ? 'trap' : 'native-error');
                void dispatch.fail(decodeWorkerError(reply), shouldRetire, false);
            }
        },
    };
}

const inlineRunners = new Map<string, Promise<IPdfPageOpsWasmRunner>>();

const pageOpsWorkerPool = createDesktopWasmWorkerPool<IPageOpsTask, unknown>({
    kind: 'pdf-page-ops',
    label: 'evb-pdf-page-ops',
    workerName: 'evb-pdf-page-ops worker',
    shutdownMessage: 'PDF page-ops worker pool shut down',
    // A close pinned to a busy session holder must not block other requests.
    order: 'scan',
    targetGoneResult: {closed: true},
    resources: (task) => resolvePageOpsWasmResources(task.request),
    assertHeldLease(task, lease) {
        const required = resolvePageOpsWasmResources(task.request).estimatedResidentBytes;
        if (isPixelSizedRequest(task.request) && lease.resources.estimatedResidentBytes < required) {
            throw new RangeError(
                `Enclosing JobBroker lease resident budget (${lease.resources.estimatedResidentBytes} bytes) is insufficient for ${task.request.kind} (requires ${required} bytes)`,
            );
        }
    },
    preferLane(task, lanes) {
        const key = task.sessionKey ?? task.closeSessionKey;
        return key === undefined ? undefined : lanes.find((lane) => lane.sessions.has(key));
    },
    isLaneBound: (task) => task.sessionKey !== undefined || task.closeSessionKey !== undefined,
    loadModule: (task) => loadPdfPageOpsWasmModule(task.wasmPath),
    workerData: (_task, wasmModule) => ({wasmModule}),
    open: openPageOpsExchange,
    onShutdown() {
        for (const runnerPromise of inlineRunners.values()) {
            void runnerPromise.then((runner) => runner.dispose()).catch(() => undefined);
        }
        inlineRunners.clear();
    },
});

async function runInlineFallback(task: IPageOpsTask): Promise<unknown> {
    const {job, signal, wasmPath} = task;
    signal?.throwIfAborted();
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
    signal?.throwIfAborted();
    const passwordCopy = task.passwordBytes === undefined ? undefined : new Uint8Array(task.passwordBytes);
    runner.attachRequestTelemetry?.(job);
    job.begin('executeMs');
    try {
        const appendOutcome: IDesktopPageOpsAppendOutcome = {sealed: null};
        const result = executeDesktopPageOpsRequest(
            runner,
            task.request.kind === 'decrypt' && passwordCopy !== undefined ? {...task.request, passwordBytes: passwordCopy} : task.request,
            toHostOptions(task, {}),
            appendOutcome,
        );
        signal?.throwIfAborted();
        if (appendOutcome.sealed !== null) {
            task.appendExtents?.onSealed(appendOutcome.sealed);
        }
        return result;
    } finally {
        job.end('executeMs');
        runner.attachRequestTelemetry?.(null);
        passwordCopy?.fill(0);
    }
}

function runPageOpsJob(
    wasmPath: string,
    request: TDesktopPageOpsRequest,
    options: IRunDesktopPageOpsWasmOptions,
    job: WasmJob,
): Promise<unknown> {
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
    const startedAt = Date.now();
    const createTask = (targetLane?: IDesktopWasmLane): IPageOpsTask => ({
        ...pageOpsWorkerPool.createTaskLease(wasmPath, options, job, startedAt),
        ...(targetLane === undefined ? {} : {targetLane}),
        request: requestSnapshot,
        passwordBytes,
        sessionKey,
        closeSessionKey,
        maxResponseBytes: options.maxResponseBytes,
        appendExtents,
    });
    // Unbuilt Vitest unit runs execute the exact same WASM module inline when
    // dist-electron/pdf-page-ops-worker.js has not been bundled yet.
    const workerScript = resolveDesktopWasmWorkerScript();
    if (!workerScript.exists) {
        if (__dirname.includes('app.asar')) {
            return Promise.reject(new Error(`evb-pdf-page-ops worker is missing: ${workerScript.path}`));
        }
        const task = createTask();
        return pageOpsWorkerPool.run(task, () => runInlineFallback(task));
    }
    if (closeSessionKey === undefined) {
        return pageOpsWorkerPool.run(createTask());
    }
    const broker = pageOpsWorkerPool.resolveLaneBroker(options.brokerRun);
    const holders = [...pageOpsWorkerPool.lanes].filter(
        (lane) => lane.memory.broker === broker && !lane.closed && lane.wasmPath === wasmPath && lane.sessions.has(closeSessionKey),
    );
    return holders.length === 0 ? Promise.resolve({closed: true}) : closeSessionHolders(holders, closeSessionKey, options, createTask);
}

/**
 * Closes holders one at a time so every holder settles, and reports its exit
 * proof, even after an earlier one fails. Stops advancing on abort, group
 * cancellation or the shared deadline.
 */
async function closeSessionHolders(
    holders: readonly IDesktopWasmLane[],
    closeSessionKey: string,
    options: IRunDesktopPageOpsWasmOptions,
    createTask: (targetLane: IDesktopWasmLane) => IPageOpsTask,
): Promise<unknown> {
    let failure: {error: unknown} | undefined;
    let groupCanceled = false;
    const unregister =
        options.cancelGroup === undefined
            ? undefined
            : registerCommandCancelHandler(options.cancelGroup, () => {
                  groupCanceled = true;
                  return Promise.resolve(true);
              });
    try {
        for (const holder of holders) {
            if (holder.closed || !pageOpsWorkerPool.lanes.has(holder) || !holder.sessions.has(closeSessionKey)) {
                continue;
            }
            if (options.signal?.aborted || groupCanceled) {
                failure ??= {
                    error: options.signal?.aborted ? getDesktopWasmAbortReason(options.signal) : createAbortError('Operation canceled'),
                };
                break;
            }
            const task = createTask(holder);
            try {
                await pageOpsWorkerPool.run(task);
            } catch (error) {
                if (failure === undefined) {
                    failure = {error};
                } else {
                    const unproven = getUnprovenNativeTerminationDetail(error);
                    if (unproven !== undefined) {
                        failure.error = attachUnprovenTerminationMarker(failure.error, unproven);
                    }
                }
                if (task.timedOut) {
                    break;
                }
            }
        }
    } finally {
        unregister?.();
    }
    if (failure !== undefined) {
        throw failure.error;
    }
    return {closed: true};
}

/**
 * Runs one typed Desktop PageOps request in a pooled worker and resolves its
 * decoded result after every check and the deferred commit.
 */
export function runDesktopPageOpsWasm<K extends TDesktopPageOpsKind>(
    wasmPath: string,
    request: TDesktopPageOpsRequest<K>,
    options: IRunDesktopPageOpsWasmOptions = {},
): Promise<IDesktopPageOpsReplyMap[K]> {
    return runWasmJob('page-ops', (job) => runPageOpsJob(wasmPath, request as TDesktopPageOpsRequest, options, job)) as Promise<
        IDesktopPageOpsReplyMap[K]
    >;
}

/**
 * Runs the Scan Cleanup raster witnesses against the PageOps artifact at
 * `wasmPath` inside a one-shot PageOps worker. `identity` pins the bytes the
 * caller selected; a replaced file rejects instead of probing other bytes.
 * Resolves `false` when a witness fails and rejects on transport or I/O
 * failures, including a missing built worker.
 */
export async function probeDesktopPageOpsRasterCapabilities(wasmPath: string, identity: string): Promise<boolean> {
    const {path: workerPath} = resolveDesktopWasmWorkerScript();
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

export function shutdownPdfPageOpsWorkers(): Promise<void> {
    return pageOpsWorkerPool.shutdown();
}
