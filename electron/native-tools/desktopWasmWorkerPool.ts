import { availableParallelism } from 'node:os';
import { isConstrainedHostMemory, resolveConstrainedIdleStatefulLaneTtlMs } from '@contracts/hostResourceProfile';
import { isAbortError } from '@contracts/isAbortError';
import { getConfiguredHostTotalRamBytes } from '@electron/resources/hostMemoryPressureMonitor';
import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    mergeTerminationProofSinks,
    type IJobBrokerLease,
    type IJobBrokerParkedMemory,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type JobBroker,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {
    isCommandCancelGroupCanceled,
    registerCommandCancelBatchHook,
    registerCommandCancelHandler,
    trackCommandExitProof,
} from '@electron/native-tools/commandCancellationScope';
import { createAbortError } from '@electron/utils/abort';
import {
    notifyDesktopEngineFamilyLaneIdle,
    openDesktopEngineLane,
    registerDesktopEngineFamilyIdleLanePolicy,
    type IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import {
    DesktopEngineHostExitError,
    isDesktopEngineHostError,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { attachUnprovenTerminationMarker, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { WasmJob } from '@wasm-runtime/wasmJobTelemetry';

const MAX_LANES = 2;
const HIGH_SPEC_MAX_LANES = 4;
const HIGH_SPEC_MIN_RAM_BYTES = 16 * 1024 ** 3;
const HIGH_SPEC_MIN_CPUS = 8;
const LANE_IDLE_TTL_MS = 30_000;
const DEFAULT_TIMEOUT_MS = 15 * 60 * 1_000;
const MAX_DEAD_SESSIONS = 512;

export function resolveDesktopWasmMaxLanes(totalRamBytes = getConfiguredHostTotalRamBytes(), cpuCount = availableParallelism()): number {
    if (isConstrainedHostMemory(totalRamBytes)) {
        return 1;
    }
    if (totalRamBytes >= HIGH_SPEC_MIN_RAM_BYTES && cpuCount >= HIGH_SPEC_MIN_CPUS) {
        return HIGH_SPEC_MAX_LANES;
    }
    return MAX_LANES;
}

export function resolveDesktopWasmLaneIdleTtlMs(totalRamBytes = getConfiguredHostTotalRamBytes()): number {
    return resolveConstrainedIdleStatefulLaneTtlMs(totalRamBytes, LANE_IDLE_TTL_MS);
}

export const DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES = 64 * 1024 * 1024;

export type TDesktopWasmEngineFamily = 'page-ops' | 'qpdf';

/**
 * Structural hosted lane contract satisfied by `IDesktopEngineLane` and by
 * test-injected lane harnesses.
 */
export interface IDesktopWasmLaneHandle {
    readonly ready: Promise<unknown>;
    readonly failure?: Error | undefined;
    readonly exited?: boolean | undefined;
    readonly exitProof?: Promise<number> | undefined;
    postMessage(message: unknown, options?: { requestId?: number | undefined }): void;
    terminate(): Promise<unknown>;
    on(event: 'message', listener: (message: unknown) => void): unknown;
    on(event: 'error', listener: (error: Error) => void): unknown;
    on(event: 'exit', listener: (code: number) => void): unknown;
    once(event: 'message', listener: (message: unknown) => void): unknown;
    once(event: 'error', listener: (error: Error) => void): unknown;
    once(event: 'exit', listener: (code: number) => void): unknown;
    off(event: 'message', listener: (message: unknown) => void): unknown;
    off(event: 'error', listener: (error: Error) => void): unknown;
    off(event: 'exit', listener: (code: number) => void): unknown;
    removeAllListeners(event?: 'message' | 'online' | 'exit' | 'error'): unknown;
    ref?(): unknown;
    unref?(): unknown;
}

export type TDesktopWasmOpenLane = (
    family: TDesktopWasmEngineFamily,
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
) => IDesktopWasmLaneHandle;

let testOpenLaneOverride: TDesktopWasmOpenLane | null = null;

/**
 * Test-only seam allowing Node unit and integration tests to inject a fake
 * utility lane or a Node worker/runner harness without any production inline
 * fallback.
 */
export function setDesktopWasmOpenLaneForTests(openLane: TDesktopWasmOpenLane | null): void {
    testOpenLaneOverride = openLane;
}

/** Opens one hosted desktop utility lane for the PageOps or QPDF family. */
export function openDesktopWasmLane(
    family: TDesktopWasmEngineFamily,
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
): IDesktopWasmLaneHandle {
    if (testOpenLaneOverride !== null) {
        return testOpenLaneOverride(family, start, options);
    }
    return openDesktopEngineLane(family, start, options);
}

function resolveLaneBroker(context: IJobBrokerRunContext | undefined) {
    const configured = getConfiguredMainJobBroker();
    return context !== undefined && getActiveJobBrokerLease(context, configured ?? undefined) !== undefined ? context.broker : configured;
}

let nextLaneId = 0;

/** Owns one hosted lane's retained allocation until its exit is proven. */
class DesktopWasmLaneMemory {
    private readonly id = `desktop-wasm-${++nextLaneId}`;
    private parked: IJobBrokerParkedMemory | undefined;
    public bytes = 0;

    public readonly broker: JobBroker | null;

    public constructor(broker: JobBroker | null) {
        this.broker = broker;
    }

    public get token() {
        return this.parked?.live ? this.parked : undefined;
    }

    public attach(context: IJobBrokerRunContext, budget: number, bytes: number) {
        this.parked = context.broker.attachLaneMemory(context.lease, {
            laneId: this.id,
            coveredBudgetBytes: budget,
            bytes,
            ...(this.token === undefined ? {} : { parked: this.token }),
        });
        return this.parked.overBudget;
    }

    public stage(context: IJobBrokerRunContext, budget: number, enclosed: boolean, bytes: number) {
        this.bytes = bytes;
        // A reply can outlive the lease that admitted it: a restarted owner
        // settles while its leaf is still in flight. A settled lease takes no
        // charge, so retire the lane; its exit releases what it still holds.
        if (!context.broker.isRunningLease(context.lease)) {
            return true;
        }
        if (enclosed) {
            return this.attach(context, budget, bytes);
        }
        this.parked = context.broker.stageParkedMemory(context.lease, bytes);
        return false;
    }

    public release() {
        this.parked?.release();
        this.parked = undefined;
    }
}

/** One warm hosted lane. A closed lane is never dispatched again. */
export interface IDesktopWasmLane {
    readonly wasmPath: string;
    readonly worker: IDesktopWasmLaneHandle;
    readonly memory: DesktopWasmLaneMemory;
    /** Session keys whose guest state lives in this lane (PageOps only). */
    readonly sessions: Set<string>;
    /** Soft cache-affinity hints (e.g. recently read viewer documents); never block eviction or poison deadSessions. */
    readonly affinityKeys: Set<string>;
    busy: boolean;
    detachedForCommit: boolean;
    closed: boolean;
    exited: boolean;
    retireWhenIdle: boolean;
    hostFailure: Error | undefined;
    idleTimer: NodeJS.Timeout | null;
    exitProof: Promise<boolean> | null;
}

export interface IDesktopWasmRunOptions {
    signal?: AbortSignal;
    timeoutMs?: number;
    cancelGroup?: string;
    commandLabel?: string;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

type TPhaseCancel = (reason: unknown) => Promise<boolean>;

/**
 * One request's lease, from enqueue to settlement. Its abort, group-cancel
 * and deadline listeners are armed once and forward to the current phase.
 */
export interface IDesktopWasmTask<TResult> {
    readonly wasmPath: string;
    readonly signal: AbortSignal | undefined;
    readonly cancelGroup: string | undefined;
    readonly commandLabel: string | undefined;
    readonly brokerRun: IJobBrokerRunContext | undefined;
    readonly job: WasmJob;
    readonly deadlineMs: number | null;
    readonly effectiveTimeoutMs: number;
    /** Runs only on this lane; resolves the engine's `targetGoneResult` if the lane closes first. */
    readonly targetLane?: IDesktopWasmLane;
    onTerminationProof: TTerminationProofSink | undefined;
    timedOut: boolean;
    canceled: boolean;
    cancelReason: unknown;
    phase: TPhaseCancel | null;
    laneBroker: JobBroker | null;
    lane: IDesktopWasmLane | undefined;
    accountMemory: ((lane: IDesktopWasmLane, bytes: number) => boolean) | undefined;
    settled: boolean;
    /** Settle the current run: the caller's promise, or the admitted execution while one runs. */
    resolve: (value: TResult) => void;
    reject: (reason: unknown) => void;
}

/** What a reply handler may do with the dispatched request. */
export interface IDesktopWasmDispatch<TResult> {
    /** Throws the reason this request may no longer publish: cancel, abort, group cancel, deadline or shutdown. */
    assertCurrent(): void;
    /** Posts the request again under a fresh id; replies to the earlier id are ignored. */
    repost(): void;
    /** Accepts a reply: retires the lane first when asked, then publishes while the request is current. */
    commit(retire: boolean, publish: () => TResult | Promise<TResult>): void;
    /** Fails the request; `terminate` retires the lane and waits for its exit proof before `rollback` runs. */
    fail(error: unknown, terminate: boolean, rollback?: boolean): Promise<boolean>;
}

/** One request's engine protocol on one lane. */
export interface IDesktopWasmExchange<TResult> {
    post(requestId: number): void;
    onReply(reply: { id: number }, dispatch: IDesktopWasmDispatch<TResult>): void;
    /** Undoes partial writes of a failed or canceled request, once its lane is proven gone. */
    rollback(): Promise<void>;
    /** Removes staged output of a reply that will not be published. */
    discard(): Promise<void>;
}

export interface IDesktopWasmEngine<TTask extends IDesktopWasmTask<TResult>, TResult> {
    /** Utility-process family selected for every lane opened by this pool. */
    readonly family: TDesktopWasmEngineFamily;
    /** Broker job kind and owner prefix. */
    readonly kind: 'pdf-page-ops' | 'qpdf';
    /** Default command label in timeout errors. */
    readonly label: string;
    /** Worker name in exit and termination errors. */
    readonly workerName: string;
    readonly shutdownMessage: string;
    /**
     * `fifo` stops at the first task that has no lane; `scan` lets later
     * tasks pass it, so a task pinned to a busy lane cannot block others.
     */
    readonly order: 'fifo' | 'scan';
    readonly targetGoneResult?: TResult;
    resources(task: TTask): Readonly<IJobResourceVector>;
    /** Throws when an enclosing lease cannot cover `task`. */
    assertHeldLease?(task: TTask, lease: IJobBrokerLease): void;
    /** Picks among idle lanes with the task's broker and WASM path, else the first is used. */
    preferLane?(task: TTask, lanes: readonly IDesktopWasmLane[]): IDesktopWasmLane | undefined;
    /** A task whose guest state lives in its warm lane fails rather than move to a fresh one. */
    isLaneBound?(task: TTask): boolean;
    /** Session key bound to an open lane (non-close requests); invalidated if its holder dies. */
    sessionKey?(task: TTask): string | undefined;
    /** Builds the wire-safe utility-host lane start descriptor (no WebAssembly.Module). */
    startDescriptor(task: TTask): IDesktopEngineLaneStartDescriptor;
    open(lane: IDesktopWasmLane, task: TTask): IDesktopWasmExchange<TResult>;
    onShutdown?(): void;
}

export function getDesktopWasmAbortReason(signal: AbortSignal) {
    return signal.reason instanceof Error
        ? signal.reason
        : createAbortError(typeof signal.reason === 'string' ? signal.reason : 'The operation was aborted');
}

/** Runs `run` as one telemetry job and records its outcome once. */
export function runWasmJob<T>(engine: 'page-ops' | 'qpdf', run: (job: WasmJob) => Promise<T>): Promise<T> {
    const job = new WasmJob(engine, 'desktop');
    job.begin('queueMs');
    const pending = run(job);
    void pending.then(
        () => job.finish('ok'),
        (error: unknown) => job.finish(job.failureOutcome(isAbortError(error) ? 'canceled' : 'startup-error')),
    );
    return pending;
}

/**
 * The desktop WASM worker pool shared by PageOps and qpdf: admission under
 * the JobBroker, hosted utility-process lane reuse and idle eviction, dead
 * session invalidation, and the exit lease every phase of a request settles
 * through.
 *
 * - A request is canceled the same way in every phase (queued, admission,
 *   startup, run, commit); each phase reports a termination proof.
 * - A retired lane is closed at once and never reused. It holds its pool
 *   slot and its memory charge until its exit is proven. A lane whose exit
 *   proof is lost stays quarantined, slot charged, until its lane emits
 *   `exit`; the request fails with the unproven-termination marker and the
 *   broker keeps the lease charged.
 * - A dead session holder invalidates its open session keys with a typed error
 *   so subsequent session requests fail instead of moving transparently to a
 *   new process.
 */
export function createDesktopWasmWorkerPool<TTask extends IDesktopWasmTask<TResult>, TResult>(engine: IDesktopWasmEngine<TTask, TResult>) {
    const lanes = new Set<IDesktopWasmLane>();
    const retiring = new Set<IDesktopWasmLane>();
    const deadSessions = new Map<string, Error>();
    const queue: TTask[] = [];
    const live = new Set<TTask>();
    const pendingCleanups = new Set<Promise<unknown>>();
    const reclaimers = new Map<JobBroker, () => void>();
    let unregisterFamilyIdlePolicy: (() => void) | null = null;
    let startingLanes = 0;
    let shuttingDown = false;
    let suspendPumpDepth = 0;
    let nextRequestId = 0;

    function isLaneProtected(lane: IDesktopWasmLane) {
        return lane.busy || lane.sessions.size > 0 || lane.memory.token?.pinned === true;
    }

    function ensureFamilyIdlePolicyRegistered() {
        if (unregisterFamilyIdlePolicy !== null) {
            return;
        }
        unregisterFamilyIdlePolicy = registerDesktopEngineFamilyIdleLanePolicy(engine.family, {
            hasProtectedLanes: () =>
                startingLanes > 0 || queue.length > 0 || [...lanes].some((lane) => !lane.closed && isLaneProtected(lane)),
            hasReclaimableIdleLanes: () => [...lanes].some((lane) => !lane.closed && !isLaneProtected(lane)),
            reclaimIdleLanes: () => {
                for (const lane of [...lanes]) {
                    if (!lane.closed && !isLaneProtected(lane)) {
                        void retireLane(lane);
                    }
                }
            },
        });
    }

    // One group cancellation runs all its handlers before anything queued behind them starts.
    registerCommandCancelBatchHook({
        begin: () => {
            suspendPumpDepth += 1;
        },
        end: () => {
            suspendPumpDepth -= 1;
            if (suspendPumpDepth === 0) {
                pump();
            }
        },
    });

    function trackCleanup<T>(promise: Promise<T>): Promise<T> {
        pendingCleanups.add(promise);
        void promise.finally(() => pendingCleanups.delete(promise)).catch(() => undefined);
        return promise;
    }

    function timeoutError(task: TTask) {
        return new Error(`${task.commandLabel ?? engine.label} timed out after ${task.effectiveTimeoutMs}ms`);
    }

    function createUnexpectedExitError(code: number): DesktopEngineHostExitError {
        return new DesktopEngineHostExitError({
            family: engine.family,
            generation: 0,
            pid: undefined,
            exitCode: code,
            lanes: 1,
            diagnostic: `${engine.workerName} exited unexpectedly`,
        });
    }

    function hasLiveSessionHolder(sessionKey: string, excluding?: IDesktopWasmLane): boolean {
        for (const candidate of lanes) {
            if (candidate !== excluding && !candidate.closed && !candidate.exited && candidate.sessions.has(sessionKey)) {
                return true;
            }
        }
        return false;
    }

    function invalidateLaneSessions(lane: IDesktopWasmLane, cause: unknown) {
        if (lane.sessions.size === 0) {
            return;
        }
        const error = cause instanceof Error ? cause : new Error(String(cause));
        for (const sessionKey of lane.sessions) {
            if (hasLiveSessionHolder(sessionKey, lane)) {
                continue;
            }
            deadSessions.delete(sessionKey);
            if (deadSessions.size >= MAX_DEAD_SESSIONS) {
                const oldest = deadSessions.keys().next().value;
                if (oldest !== undefined) {
                    deadSessions.delete(oldest);
                }
            }
            deadSessions.set(sessionKey, error);
        }
    }

    function getDeadSessionError(task: TTask): Error | undefined {
        const key = engine.sessionKey?.(task);
        if (key === undefined) {
            return undefined;
        }
        const recorded = deadSessions.get(key);
        if (recorded === undefined || hasLiveSessionHolder(key)) {
            return undefined;
        }
        return recorded;
    }

    function clearDeadSession(sessionKey: string) {
        deadSessions.delete(sessionKey);
    }

    /** The reason `task` must stop now, if any. */
    function pendingReason(task: TTask): unknown {
        if (task.canceled) {
            return task.cancelReason;
        }
        if (task.timedOut || (task.deadlineMs !== null && Date.now() >= task.deadlineMs)) {
            task.timedOut = true;
            return timeoutError(task);
        }
        if (task.signal?.aborted) {
            return getDesktopWasmAbortReason(task.signal);
        }
        if (isCommandCancelGroupCanceled(task.cancelGroup)) {
            return createAbortError('Operation canceled');
        }
        return shuttingDown ? new Error(engine.shutdownMessage) : undefined;
    }

    function cancel(task: TTask, reason: unknown): Promise<boolean> {
        if (!task.canceled) {
            task.canceled = true;
            task.cancelReason = reason;
        }
        return task.phase === null ? Promise.resolve(true) : task.phase(task.cancelReason);
    }

    /** Makes `phase` the task's cancel handler, replaying a reason that arrived between phases. */
    function enterPhase(task: TTask, phase: TPhaseCancel) {
        task.phase = phase;
        const reason = pendingReason(task);
        if (reason === undefined) {
            return true;
        }
        void phase(reason);
        return false;
    }

    /** Sends `proof` to the caller's and the broker's sinks and to the cancel group. */
    function publishProof(task: TTask, proof: Promise<boolean>) {
        trackCommandExitProof(task.cancelGroup, proof);
        task.onTerminationProof?.(proof);
    }

    function clearIdleTimer(lane: IDesktopWasmLane) {
        if (lane.idleTimer !== null) {
            clearTimeout(lane.idleTimer);
            lane.idleTimer = null;
        }
    }

    function freeSlot(lane: IDesktopWasmLane) {
        if (retiring.delete(lane)) {
            pump();
        }
    }

    /** Closes `lane` for good and resolves whether its hosted lane is proven gone. */
    function retireLane(lane: IDesktopWasmLane, invalidationCause?: unknown): Promise<boolean> {
        if (invalidationCause !== undefined) {
            invalidateLaneSessions(lane, invalidationCause);
        }
        if (lane.closed) {
            return lane.exitProof ?? Promise.resolve(true);
        }
        lane.closed = true;
        lane.sessions.clear();
        lane.affinityKeys.clear();
        clearIdleTimer(lane);
        lanes.delete(lane);
        if (!lane.exited) {
            retiring.add(lane);
        }
        lane.exitProof = trackCleanup(
            lane.worker.terminate().then(
                () => {
                    lane.memory.release();
                    freeSlot(lane);
                    return true;
                },
                // Quarantined: the slot and memory stay charged until the lane emits `exit`.
                () => false,
            ),
        );
        return lane.exitProof;
    }

    function ownLaneMemory(broker: JobBroker) {
        if (reclaimers.has(broker)) {
            return;
        }
        reclaimers.set(
            broker,
            broker.registerMemoryReclaimer(() => {
                const oldest = [...lanes].find(
                    (lane) =>
                        lane.memory.broker === broker && !lane.busy && lane.sessions.size === 0 && lane.memory.token?.pinned === false,
                );
                if (oldest !== undefined) {
                    void retireLane(oldest);
                }
            }),
        );
    }

    function chooseLane(task: TTask): IDesktopWasmLane | 'cold' | 'wait' | 'gone' | { deadSession: Error } {
        const target = task.targetLane;
        if (target !== undefined) {
            if (target.closed || !lanes.has(target)) {
                return 'gone';
            }
            return target.busy ? 'wait' : target;
        }
        const deadError = getDeadSessionError(task);
        if (deadError !== undefined) {
            return { deadSession: deadError };
        }
        const broker = resolveLaneBroker(task.brokerRun);
        const idle = [...lanes].filter((lane) => !lane.busy && !lane.closed);
        const matching = idle.filter((lane) => lane.memory.broker === broker && lane.wasmPath === task.wasmPath);
        const warm = engine.preferLane?.(task, matching) ?? matching[0];
        if (warm !== undefined) {
            return warm;
        }
        if (lanes.size + retiring.size + startingLanes < resolveDesktopWasmMaxLanes()) {
            return 'cold';
        }
        // The evicted lane keeps its slot until its exit is proven; that proof pumps again.
        const oldest = idle[0];
        if (oldest !== undefined) {
            void retireLane(oldest);
        }
        return 'wait';
    }

    function pump() {
        if (shuttingDown || suspendPumpDepth > 0) {
            return;
        }
        let index = 0;
        while (!shuttingDown && suspendPumpDepth === 0 && index < queue.length) {
            const task = queue[index]!;
            const choice = chooseLane(task);
            if (choice === 'wait') {
                if (engine.order === 'fifo') {
                    return;
                }
                index += 1;
                continue;
            }
            queue.splice(index, 1);
            task.phase = null;
            const reason = pendingReason(task);
            if (reason !== undefined) {
                task.reject(reason);
            } else if (choice === 'gone') {
                task.resolve(engine.targetGoneResult as TResult);
            } else if (typeof choice === 'object' && 'deadSession' in choice) {
                task.reject(choice.deadSession);
            } else {
                launch(task, choice === 'cold' ? undefined : choice);
            }
        }
    }

    /** Waits for broker admission unless an enclosing lease already covers the task, then runs `execute`. */
    async function admit<T>(
        task: TTask,
        execute: (context?: IJobBrokerRunContext) => Promise<T>,
        resumeParked?: IJobBrokerParkedMemory,
    ): Promise<T> {
        const configured = getConfiguredMainJobBroker();
        const held = getActiveJobBrokerLease(task.brokerRun, configured ?? undefined);
        const callerSink =
            held === undefined
                ? task.onTerminationProof
                : mergeTerminationProofSinks(task.brokerRun?.onTerminationProof, task.onTerminationProof);
        task.onTerminationProof = callerSink;
        if (held !== undefined) {
            engine.assertHeldLease?.(task, held);
            return execute(task.brokerRun);
        }
        if (configured === null) {
            return execute();
        }
        const admission = new AbortController();
        let admitted = false;
        enterPhase(task, (reason) => {
            const proof = Promise.resolve(true);
            if (!admission.signal.aborted) {
                admission.abort(reason);
                callerSink?.(proof);
            }
            return proof;
        });
        try {
            return await configured.run(
                {
                    ownerId: `${engine.kind}:${task.cancelGroup ?? task.commandLabel ?? 'wasm'}`,
                    kind: engine.kind,
                    priority: 'user',
                    admissionClass: 'leaf',
                    memoryAdmissionTimeoutMs: null,
                    resources: engine.resources(task),
                    signal: admission.signal,
                    ...(resumeParked === undefined ? {} : { resumeParked }),
                },
                (context) => {
                    admitted = true;
                    task.phase = null;
                    task.onTerminationProof = mergeTerminationProofSinks(context.onTerminationProof, callerSink);
                    return execute(context);
                },
            );
        } catch (error) {
            if (!admitted && admission.signal.aborted) {
                throw admission.signal.reason instanceof Error ? admission.signal.reason : createAbortError('Operation canceled');
            }
            throw error;
        } finally {
            if (!admitted) {
                task.phase = null;
            }
        }
    }

    function launch(task: TTask, warm?: IDesktopWasmLane) {
        ensureFamilyIdlePolicyRegistered();
        // Reserve the slot synchronously so a burst of cold starts never exceeds the active lane cap.
        let holdsSlot = false;
        const takeSlot = () => {
            holdsSlot = true;
            startingLanes += 1;
        };
        const releaseSlot = () => {
            if (holdsSlot) {
                holdsSlot = false;
                startingLanes -= 1;
            }
        };
        if (warm === undefined) {
            takeSlot();
        } else {
            task.lane = warm;
            warm.busy = true;
            clearIdleTimer(warm);
        }
        const broker = resolveLaneBroker(task.brokerRun);
        const { resolve: finishResolve, reject: finishReject } = task;
        const pending = admit(
            task,
            (context) => {
                const reason = pendingReason(task);
                if (reason !== undefined) {
                    throw reason;
                }
                task.laneBroker = context?.broker ?? null;
                let retiringWarm: Promise<boolean> | undefined;
                if (context !== undefined) {
                    ownLaneMemory(context.broker);
                    const enclosed = context === task.brokerRun;
                    const budget = enclosed
                        ? context.lease.resources.estimatedResidentBytes
                        : Math.min(engine.resources(task).estimatedResidentBytes, context.lease.resources.estimatedResidentBytes);
                    // A covered owner can take an idle lane directly, even
                    // when its previous parent still holds its own reservation.
                    if (
                        enclosed &&
                        warm !== undefined &&
                        !warm.closed &&
                        !warm.exited &&
                        warm.memory.attach(context, budget, warm.memory.bytes)
                    ) {
                        const overBudgetError = new Error('Warm WASM lane exceeds the enclosing resident budget');
                        retiringWarm = retireLane(warm, engine.isLaneBound?.(task) ? overBudgetError : undefined);
                        publishProof(task, retiringWarm);
                        if (engine.isLaneBound?.(task)) {
                            return retiringWarm.then((terminated) => {
                                throw terminated
                                    ? overBudgetError
                                    : markUnprovenNativeTermination(overBudgetError, 'WASM worker termination could not be confirmed');
                            });
                        }
                    }
                    task.accountMemory = (lane, bytes) => lane.memory.stage(context, budget, enclosed, bytes);
                }
                return new Promise<TResult>((resolve, reject) => {
                    task.resolve = resolve;
                    task.reject = reject;
                    if (warm !== undefined && !warm.closed && !warm.exited) {
                        dispatch(warm, task);
                        return;
                    }
                    if (warm !== undefined) {
                        lanes.delete(warm);
                        warm.closed = true;
                        if (task.targetLane !== undefined) {
                            resolve(engine.targetGoneResult as TResult);
                            return;
                        }
                        if (engine.isLaneBound?.(task)) {
                            reject(getDeadSessionError(task) ?? warm.worker.failure ?? createUnexpectedExitError(1));
                            return;
                        }
                        // The token was released on exit. Use this admission
                        // for a cold replacement within the same deadline.
                        takeSlot();
                    }
                    const deadError = getDeadSessionError(task);
                    if (deadError !== undefined) {
                        releaseSlot();
                        reject(deadError);
                        return;
                    }
                    void startLane(task, releaseSlot, retiringWarm);
                });
            },
            warm?.memory.token,
        );
        const releaseLane = () => {
            releaseSlot();
            const lane = task.lane;
            if (lane !== undefined) {
                if (
                    !lane.closed &&
                    !lane.exited &&
                    lane.worker.exited !== true &&
                    lane.worker.failure === undefined &&
                    lane.hostFailure === undefined
                ) {
                    lane.busy = false;
                    lane.detachedForCommit = false;
                    if (lane.retireWhenIdle && lane.sessions.size === 0) {
                        void retireLane(lane);
                    } else {
                        // Reclaim the lane that has been idle longest first.
                        lanes.delete(lane);
                        lanes.add(lane);
                        scheduleIdleEviction(lane);
                        notifyDesktopEngineFamilyLaneIdle(engine.family);
                    }
                    broker?.recheck();
                } else {
                    lane.closed = true;
                    lane.sessions.clear();
                    clearIdleTimer(lane);
                    lanes.delete(lane);
                }
            }
        };
        void pending.then(
            (value) => {
                releaseLane();
                finishResolve(value);
                pump();
            },
            (error: unknown) => {
                releaseLane();
                finishReject(error);
                pump();
            },
        );
    }

    function scheduleIdleEviction(lane: IDesktopWasmLane) {
        clearIdleTimer(lane);
        if (lane.closed || lane.busy) {
            return;
        }
        lane.worker.unref?.();
        if (lane.sessions.size > 0) {
            return;
        }
        lane.idleTimer = setTimeout(() => {
            lane.idleTimer = null;
            if (lane.closed || lane.busy || lane.sessions.size > 0) {
                return;
            }
            if (lane.memory.token?.pinned === true) {
                scheduleIdleEviction(lane);
                return;
            }
            void retireLane(lane);
        }, resolveDesktopWasmLaneIdleTtlMs());
        lane.idleTimer.unref();
    }

    async function startLane(task: TTask, releaseSlot: () => void, retiringWarm?: Promise<boolean>) {
        const { job } = task;
        job.end('queueMs');
        let done = false;
        let openingLane: IDesktopWasmLane | undefined;
        const stop = (error: unknown): Promise<boolean> => {
            done = true;
            task.phase = null;
            releaseSlot();
            if (openingLane !== undefined) {
                const lane = openingLane;
                openingLane = undefined;
                const exit = retireLane(lane, error);
                publishProof(task, exit);
                task.reject(error);
                return exit;
            }
            const proof = retiringWarm ?? Promise.resolve(true);
            task.onTerminationProof?.(proof);
            task.reject(error);
            return proof;
        };
        const entered = enterPhase(task, (reason) => {
            if (done) {
                return Promise.resolve(true);
            }
            return stop(reason);
        });
        if (!entered) {
            return;
        }
        try {
            if (retiringWarm !== undefined && !(await retiringWarm)) {
                throw markUnprovenNativeTermination(
                    new Error(`Warm ${engine.workerName} termination could not be confirmed`),
                    'WASM worker termination could not be confirmed',
                );
            }
            if (done) {
                return;
            }
            job.begin('compileReadyMs');
            const laneHandle = openDesktopWasmLane(engine.family, engine.startDescriptor(task));
            const lane: IDesktopWasmLane = {
                wasmPath: task.wasmPath,
                worker: laneHandle,
                memory: new DesktopWasmLaneMemory(task.laneBroker),
                sessions: new Set(),
                affinityKeys: new Set(),
                busy: true,
                detachedForCommit: false,
                closed: false,
                exited: laneHandle.exited === true,
                retireWhenIdle: false,
                hostFailure: laneHandle.failure,
                idleTimer: null,
                exitProof: null,
            };
            // A lifetime error listener keeps late errors after a request detached from becoming uncaught
            // and retains host failures during commit.
            laneHandle.on('error', (error: Error) => {
                if (lane.hostFailure === undefined && isDesktopEngineHostError(error)) {
                    lane.hostFailure = error;
                }
            });
            openingLane = lane;
            laneHandle.once('exit', (code: number) => {
                lane.exited = true;
                lane.memory.release();
                freeSlot(lane);
                const wasClosed = lane.closed;
                const deathError = laneHandle.failure ?? lane.hostFailure ?? createUnexpectedExitError(code);
                if (!wasClosed) {
                    lane.hostFailure ??= deathError;
                    invalidateLaneSessions(lane, deathError);
                    if (!lane.busy || lane.detachedForCommit) {
                        lane.closed = true;
                        lane.sessions.clear();
                        clearIdleTimer(lane);
                        if (lanes.delete(lane)) {
                            pump();
                        }
                    }
                } else if (laneHandle.failure !== undefined) {
                    lane.hostFailure ??= laneHandle.failure;
                }
            });
            await laneHandle.ready;
            job.end('compileReadyMs');
            const reason = done ? undefined : pendingReason(task);
            if (reason !== undefined) {
                void task.phase?.(reason);
            }
            if (done) {
                return;
            }
            openingLane = undefined;
            done = true;
            task.phase = null;
            task.lane = lane;
            lanes.add(lane);
            releaseSlot();
            dispatch(lane, task);
        } catch (error) {
            if (!done) {
                job.markFailure('startup-error');
                void stop(error);
            }
        }
    }

    function dispatch(lane: IDesktopWasmLane, task: TTask) {
        lane.busy = true;
        lane.detachedForCommit = false;
        lane.worker.ref?.();
        clearIdleTimer(lane);
        const { job } = task;
        job.end('queueMs');
        job.setIfUnset('compileReadyMs', 0);
        let requestId = 0;
        let settled = false;
        let committing = false;
        let retiringForCommit = false;
        let proof: Promise<boolean> | null = null;
        let exchange: IDesktopWasmExchange<TResult>;

        const detachWorker = () => {
            lane.worker.off('message', onMessage);
            lane.worker.off('error', onError);
            lane.worker.off('exit', onExit);
        };

        const assertCurrent = () => {
            const reason = pendingReason(task);
            if (reason !== undefined) {
                throw reason;
            }
            if (lane.worker.failure !== undefined) {
                throw lane.worker.failure;
            }
            if (lane.hostFailure !== undefined) {
                throw lane.hostFailure;
            }
            if (!retiringForCommit && (lane.exited || lane.worker.exited === true)) {
                throw createUnexpectedExitError(1);
            }
        };

        const fail = (error: unknown, terminate: boolean, rollback = true): Promise<boolean> => {
            if (settled) {
                return proof ?? Promise.resolve(true);
            }
            settled = true;
            detachWorker();
            if (!terminate) {
                job.begin('releaseMs');
                job.end('releaseMs');
                proof = rollback ? trackCleanup(exchange.rollback().then(() => true)) : Promise.resolve(true);
                void proof.then(() => task.reject(error));
                return proof;
            }
            // Wait for the lane to stop writing before rolling back its partial output and rejecting.
            const exit = retireLane(lane, error);
            job.releaseAfter(exit);
            proof = trackCleanup(
                exit.then(async (terminated) => {
                    if (terminated && rollback) {
                        await exchange.rollback();
                    }
                    return terminated;
                }),
            );
            publishProof(task, proof);
            // Without proof of exit the lane may still hold the stage and its inputs: the marker keeps scratch quarantined.
            void proof.then(
                (terminated) =>
                    task.reject(
                        terminated
                            ? error
                            : attachUnprovenTerminationMarker(error, `${engine.workerName} termination could not be confirmed`),
                    ),
                (proofError: unknown) =>
                    task.reject(
                        attachUnprovenTerminationMarker(
                            error,
                            `${engine.workerName} termination check failed: ${proofError instanceof Error ? proofError.message : String(proofError)}`,
                        ),
                    ),
            );
            return proof;
        };

        const commit = (retire: boolean, publish: () => TResult | Promise<TResult>) => {
            if (settled) {
                return;
            }
            settled = true;
            committing = true;
            retiringForCommit = retire;
            lane.detachedForCommit = true;
            detachWorker();
            const settle = async () => {
                if (retire) {
                    // A reply settles the command; only the retirement proof can fail it now, and cancellation can still block publication.
                    const exit = retireLane(lane);
                    job.releaseAfter(exit);
                    let stopped: { reason: unknown } | undefined;
                    proof = exit.then(async (terminated) => {
                        const reason = terminated ? pendingReason(task) : undefined;
                        if (reason !== undefined) {
                            stopped = { reason };
                            await exchange.discard();
                        }
                        return terminated;
                    });
                    publishProof(task, proof);
                    if (!(await proof.catch(() => false))) {
                        const message = `${engine.workerName} retirement termination could not be confirmed`;
                        task.reject(markUnprovenNativeTermination(new Error(message), message));
                        return;
                    }
                    if (stopped !== undefined) {
                        task.reject(stopped.reason);
                        return;
                    }
                } else {
                    job.begin('releaseMs');
                }
                try {
                    assertCurrent();
                    const published = await publish();
                    assertCurrent();
                    task.resolve(published);
                } catch (error) {
                    await exchange.discard();
                    task.reject(error);
                }
                if (!retire) {
                    job.end('releaseMs');
                }
            };
            void trackCleanup(settle());
        };

        const onMessage = (rawReply: unknown) => {
            const reply = rawReply as { id: number } | null;
            if (lane.closed || !reply || typeof reply !== 'object' || reply.id !== requestId) {
                return;
            }
            exchange.onReply(reply, control);
        };
        const onError = (error: Error) => {
            job.markFailure('worker-exit');
            void fail(error, true);
        };
        const onExit = (code: number) => {
            job.markFailure('worker-exit');
            void fail(lane.worker.failure ?? createUnexpectedExitError(code), true);
        };
        const post = () => {
            requestId = ++nextRequestId;
            exchange.post(requestId);
        };
        const control: IDesktopWasmDispatch<TResult> = {
            assertCurrent,
            repost: post,
            commit,
            fail,
        };

        try {
            exchange = engine.open(lane, task);
        } catch (error) {
            task.phase = null;
            task.reject(error);
            return;
        }
        lane.worker.on('message', onMessage);
        lane.worker.on('error', onError);
        lane.worker.on('exit', onExit);
        if (lane.worker.failure !== undefined) {
            onError(lane.worker.failure);
            return;
        }
        if (lane.exited || lane.worker.exited === true) {
            onExit(1);
            return;
        }
        if (!enterPhase(task, (reason) => (committing ? (proof ?? Promise.resolve(true)) : fail(reason, true)))) {
            return;
        }
        try {
            post();
        } catch (error) {
            void fail(error, true);
        }
    }

    /** Builds the lease fields of a task; the engine adds its own request fields. */
    function createTaskLease(
        wasmPath: string,
        options: IDesktopWasmRunOptions,
        job: WasmJob,
        startedAt = Date.now(),
    ): IDesktopWasmTask<TResult> {
        const effectiveTimeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
        return {
            wasmPath,
            signal: options.signal,
            cancelGroup: options.cancelGroup,
            commandLabel: options.commandLabel,
            brokerRun: options.brokerRun,
            job,
            deadlineMs: effectiveTimeoutMs > 0 ? startedAt + effectiveTimeoutMs : null,
            effectiveTimeoutMs,
            onTerminationProof: options.onTerminationProof,
            timedOut: false,
            canceled: false,
            cancelReason: undefined,
            phase: null,
            laneBroker: null,
            lane: undefined,
            accountMemory: undefined,
            settled: false,
            resolve: () => undefined,
            reject: () => undefined,
        };
    }

    /** Runs `task` to settlement on a hosted utility-process lane. */
    function run(task: TTask): Promise<TResult> {
        const early = pendingReason(task);
        if (early !== undefined) {
            if (task.timedOut) {
                task.job.markFailure('timeout');
            }
            return Promise.reject(early);
        }
        const deadError = getDeadSessionError(task);
        if (deadError !== undefined) {
            return Promise.reject(deadError);
        }
        return new Promise<TResult>((resolve, reject) => {
            let deadlineTimer: NodeJS.Timeout | null = null;
            const onAbort = () => void cancel(task, getDesktopWasmAbortReason(task.signal!));
            const unregisterGroup =
                task.cancelGroup === undefined
                    ? undefined
                    : registerCommandCancelHandler(task.cancelGroup, () => cancel(task, createAbortError('Operation canceled')));
            const settle = (finish: () => void) => {
                if (task.settled) {
                    return;
                }
                task.settled = true;
                task.phase = null;
                live.delete(task);
                if (deadlineTimer !== null) {
                    clearTimeout(deadlineTimer);
                }
                task.signal?.removeEventListener('abort', onAbort);
                unregisterGroup?.();
                finish();
            };
            task.resolve = (value) => settle(() => resolve(value));
            task.reject = (error) =>
                settle(() => {
                    if (task.timedOut) {
                        task.job.markFailure('timeout');
                    }
                    reject(error);
                });
            live.add(task);
            if (task.deadlineMs !== null) {
                deadlineTimer = setTimeout(
                    () => {
                        task.timedOut = true;
                        void cancel(task, timeoutError(task));
                    },
                    Math.max(1, task.deadlineMs - Date.now()),
                );
                deadlineTimer.unref();
            }
            task.signal?.addEventListener('abort', onAbort, { once: true });
            queue.push(task);
            enterPhase(task, (reason) => {
                const index = queue.indexOf(task);
                if (index >= 0) {
                    queue.splice(index, 1);
                    const proof = Promise.resolve(true);
                    task.onTerminationProof?.(proof);
                    task.reject(reason);
                    pump();
                }
                return Promise.resolve(true);
            });
            pump();
        });
    }

    /**
     * Cancels every request and retires every lane, then waits for their exit
     * proofs and rollbacks. New requests are refused only during the sweep
     * itself; one that arrives while proofs settle starts on a fresh lane.
     */
    async function shutdown(): Promise<void> {
        shuttingDown = true;
        unregisterFamilyIdlePolicy?.();
        unregisterFamilyIdlePolicy = null;
        for (const unregister of reclaimers.values()) {
            unregister();
        }
        reclaimers.clear();
        deadSessions.clear();
        const shutdownError = new Error(engine.shutdownMessage);
        const cleanups: Array<Promise<unknown>> = [];
        // Drain queued waiters before canceling admitted work so nothing waiting can be promoted.
        const waiting = new Set(queue);
        for (const task of [...waiting, ...[...live].filter((task) => !waiting.has(task))]) {
            cleanups.push(cancel(task, shutdownError));
        }
        for (const lane of [...lanes]) {
            cleanups.push(retireLane(lane));
        }
        engine.onShutdown?.();
        const quarantined = [...retiring];
        shuttingDown = false;
        while (cleanups.length > 0 || pendingCleanups.size > 0) {
            await Promise.allSettled([...cleanups.splice(0), ...pendingCleanups]);
        }
        // The pool's lifetime ends here: lanes still unproven keep only their broker charge.
        for (const lane of quarantined) {
            freeSlot(lane);
        }
    }

    /**
     * Unpins a session whose close timed out or failed before reaching the
     * lane and marks the lane to retire as soon as no live sessions or busy
     * work remain, preventing abandoned WASM guest state from sticking forever.
     */
    function abandonSession(lane: IDesktopWasmLane, sessionKey: string) {
        if (lane.closed || !lane.sessions.delete(sessionKey)) {
            return;
        }
        lane.retireWhenIdle = true;
        if (!lane.busy && lane.sessions.size === 0) {
            scheduleIdleEviction(lane);
        }
    }

    return {
        lanes: lanes as ReadonlySet<IDesktopWasmLane>,
        resolveLaneBroker,
        clearDeadSession,
        abandonSession,
        createTaskLease,
        run,
        shutdown,
    };
}
