import { clamp } from 'es-toolkit/math';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import type { ISystemMemoryInfo } from '@contracts/systemPlatformFeature';
import { readSystemMemoryInfo } from '@electron/resources/systemMemoryInfo';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('job-broker');

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
const DEFAULT_AGING_INTERVAL_MS = 5_000;
const DEFAULT_MEMORY_PRESSURE_POLL_INTERVAL_MS = 500;
const DEFAULT_PENDING_ALLOCATION_SETTLE_MS = 2_000;
const DEFAULT_JOB_BROKER_MAX_QUEUED_JOBS = 256;
const DEFAULT_JOB_BROKER_MAX_QUEUED_JOBS_PER_OWNER = 64;
const LIVE_MEMORY_RESERVE_MIN_BYTES = 512 * MIB;
const LIVE_MEMORY_RESERVE_MAX_BYTES = 1 * GIB;

export const JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS = 20_000;
export const JOB_BROKER_LOW_MEMORY_ADMISSION_ERROR_CODE = 'JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT';

export class JobBrokerLowMemoryAdmissionError extends Error {
    readonly code = JOB_BROKER_LOW_MEMORY_ADMISSION_ERROR_CODE;
    readonly kind: string;
    readonly timeoutMs: number;
    readonly requiredBytes: number;
    readonly availableBytes: number | null;

    constructor(options: {
        kind: string;
        timeoutMs: number;
        requiredBytes: number;
        availableBytes: number | null;
    }) {
        super(
            `Job ${options.kind} could not be admitted within ${options.timeoutMs}ms due to insufficient available memory`,
        );
        this.name = 'JobBrokerLowMemoryAdmissionError';
        this.kind = options.kind;
        this.timeoutMs = options.timeoutMs;
        this.requiredBytes = options.requiredBytes;
        this.availableBytes = options.availableBytes;
    }
}

export function isJobBrokerLowMemoryAdmissionError(error: unknown): error is JobBrokerLowMemoryAdmissionError {
    return (
        error instanceof JobBrokerLowMemoryAdmissionError
        || (error instanceof Error && Reflect.get(error, 'code') === JOB_BROKER_LOW_MEMORY_ADMISSION_ERROR_CODE)
    );
}

export const MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 512 * MIB,
    nativeProcesses: 1,
    ioWeight: 4,
};

export const MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 256 * MIB,
    nativeProcesses: 1,
    ioWeight: 1,
};

// Bulk capacity remains the sustained-throughput budget. Two bounded burst
// slots let one tab keep its visible work while another opens and renders a
// document, without turning the reserve into unbounded per-tab overcommit.
export const MAIN_JOB_BROKER_INTERACTIVE_RESERVE: Readonly<IJobResourceVector> = {
    cpuTokens: 2 * MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES.cpuTokens,
    estimatedResidentBytes: 2 * MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES.estimatedResidentBytes,
    nativeProcesses: 2 * MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES.nativeProcesses,
    ioWeight: 2 * MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES.ioWeight,
};

export type TJobBrokerPriority = 'visible' | 'foreground' | 'user' | 'background';
/**
 * `bulk` work shares the sustained capacity, `interactive` work may also use
 * the bounded reserve. A `leaf` never waits for another lease while it holds
 * its own, as a single native command does. Its caller may already hold a
 * lease the broker cannot see, so a leaf is admitted like bulk work, or,
 * while some other lease is running and no other leaf is, past the capacity:
 * waiting for capacity that its own caller holds would never end. That
 * escape needs the processes charged to be within the process budget, so
 * leaves kept charged for children not proven gone overrun it by at most one.
 */
export type TJobBrokerAdmissionClass = 'bulk' | 'interactive' | 'leaf';

export interface IJobResourceVector {
    cpuTokens: number;
    estimatedResidentBytes: number;
    nativeProcesses: number;
    ioWeight: number;
}

export interface IJobBrokerRequest {
    ownerId: string;
    kind: string;
    priority: TJobBrokerPriority;
    admissionClass?: TJobBrokerAdmissionClass;
    resources: IJobResourceVector;
    perOwnerLimit?: number;
    signal?: AbortSignal;
    /**
     * Queue-admission deadline (ms) while blocked on memory (live OS memory or
     * static memory capacity). Pass a positive finite number for bounded
     * interactive waits (rejects with `JobBrokerLowMemoryAdmissionError`
     * instead of waiting indefinitely before execution starts), or `null` for
     * an explicit unbounded wait (background/batch work). Canceled on grant,
     * abort, or owner cancel.
     */
    memoryAdmissionTimeoutMs: number | null;
    /**
     * A standalone parked charge of the lane this work reactivates. Static
     * fit counts only growth above the carried bytes, and live memory is
     * checked only for that growth. On grant the token is consumed and the
     * lease charges at least the carried bytes. While queued the token stays
     * charged with its lane; a lane that exits meanwhile releases it, and the
     * request then admits as cold work.
     */
    resumeParked?: IJobBrokerParkedMemory;
}

/**
 * Memory a warm execution lane keeps between operations, issued by the broker
 * that admitted its last operation. It charges static memory only: no native
 * process, CPU or I/O slot, and no pending live allocation. A token is either
 * standalone or attached to an enclosing run's covered budget. The lane's
 * owner releases it when the lane's worker has actually exited.
 */
export interface IJobBrokerParkedMemory {
    /** Bytes this lane keeps resident, whether charged standalone or under a parent. */
    readonly bytes: number;
    /** Whether the token is still live (neither released, consumed by resume nor never parked). */
    readonly live: boolean;
    /** Whether the lane's charge rides on an enclosing run's covered budget. */
    readonly attached: boolean;
    /** Whether a queued resume holds this token; pressure eviction must leave it alone. */
    readonly pinned: boolean;
    /**
     * Whether the lane retained more than its covered budget could carry. The
     * excess stays charged until exit, and the owner retires the lane.
     */
    readonly overBudget: boolean;
    /** Removes the charge once the lane's worker has exited. Idempotent. */
    release: () => boolean;
}

export interface IJobBrokerLaneAttachmentRequest {
    /** Stable identity of the execution lane; one attachment per lane per parent. */
    laneId: string;
    /**
     * The part of the parent's reservation that covers its leaves' retained
     * memory, such as a PageOps allowance. Attachments never sum above it.
     */
    coveredBudgetBytes: number;
    /** Retained bytes the lane keeps after this leaf. */
    bytes: number;
    /** The lane's existing token, standalone or attached to another parent, to move under this parent. */
    parked?: IJobBrokerParkedMemory;
}

export interface IJobBrokerLease {
    readonly token: string;
    readonly resources: IJobResourceVector;
    release: () => boolean;
    /**
     * Lowers the charge to a smaller vector without a moment uncharged, as a
     * worker that keeps its memory but gives back its core does.
     */
    shrink: (resources: IJobResourceVector) => boolean;
}

export type TTerminationProofSink = (proof: Promise<boolean>) => void;

export interface IJobBrokerRunContext {
    /**
     * Keeps the lease charged until every recorded native child is proven
     * gone. Passing this context to a native command also tells the command
     * that it runs under `lease`, so it does not ask the broker for another.
     */
    onTerminationProof: TTerminationProofSink;
    /**
     * Raw broker lease-accounting proof sink without caller-specific observers
     * or transformations, for internal probes (such as `--build-id`) that run
     * under `lease` without touching caller scratch files.
     */
    readonly leaseTerminationProof?: TTerminationProofSink;
    readonly lease: IJobBrokerLease;
    readonly broker: JobBroker;
}

/**
 * Returns `brokerRun.lease` only when `brokerRun.broker` is a real `JobBroker`
 * (matching `expectedBroker` when given) and that exact lease is currently
 * running (not released and not merely retained for an unproven child).
 */
export function getActiveJobBrokerLease(
    brokerRun: IJobBrokerRunContext | undefined,
    expectedBroker?: JobBroker,
): IJobBrokerLease | undefined {
    if (brokerRun === undefined || !(brokerRun.broker instanceof JobBroker)) {
        return undefined;
    }
    if (expectedBroker !== undefined && brokerRun.broker !== expectedBroker) {
        return undefined;
    }
    return brokerRun.broker.isRunningLease(brokerRun.lease)
        ? brokerRun.lease
        : undefined;
}

/**
 * Combines two termination-proof sinks without invoking the same callback
 * twice when both point to the same function. Invokes `outer` first so a
 * throwing local observer cannot prevent the owning broker from recording the
 * proof.
 */
export function mergeTerminationProofSinks(
    outer: TTerminationProofSink | undefined,
    own: TTerminationProofSink | undefined,
): TTerminationProofSink | undefined {
    if (outer === undefined) {
        return own;
    }
    if (own === undefined || own === outer) {
        return outer;
    }
    return (proof) => {
        try {
            outer(proof);
        } finally {
            own(proof);
        }
    };
}

/**
 * Returns a run context with the same `broker` and `lease` as `outer`,
 * forwarding each proof to `outer.onTerminationProof` first and also recording
 * it with `own` even if `own` throws.
 */
export function chainJobBrokerRunContext(
    outer: IJobBrokerRunContext,
    own: TTerminationProofSink | undefined,
): IJobBrokerRunContext;
export function chainJobBrokerRunContext(
    outer: IJobBrokerRunContext | undefined,
    own: TTerminationProofSink | undefined,
): IJobBrokerRunContext | undefined;
export function chainJobBrokerRunContext(
    outer: IJobBrokerRunContext | undefined,
    own: TTerminationProofSink | undefined,
): IJobBrokerRunContext | undefined {
    if (outer === undefined || own === undefined || own === outer.onTerminationProof) {
        return outer;
    }
    return {
        broker: outer.broker,
        lease: outer.lease,
        leaseTerminationProof: outer.leaseTerminationProof ?? outer.onTerminationProof,
        onTerminationProof: (proof) => {
            try {
                outer.onTerminationProof(proof);
            } finally {
                own(proof);
            }
        },
    };
}

/**
 * Returns a run context with the same `broker` and `lease` as `outer`,
 * replacing `onTerminationProof` with the sink produced by `wrap`.
 */
export function mapJobBrokerRunTerminationProof(
    outer: IJobBrokerRunContext,
    wrap: (outerSink: TTerminationProofSink) => TTerminationProofSink,
): IJobBrokerRunContext;
export function mapJobBrokerRunTerminationProof(
    outer: IJobBrokerRunContext | undefined,
    wrap: (outerSink: TTerminationProofSink) => TTerminationProofSink,
): IJobBrokerRunContext | undefined;
export function mapJobBrokerRunTerminationProof(
    outer: IJobBrokerRunContext | undefined,
    wrap: (outerSink: TTerminationProofSink) => TTerminationProofSink,
): IJobBrokerRunContext | undefined {
    if (outer === undefined) {
        return undefined;
    }
    return {
        broker: outer.broker,
        lease: outer.lease,
        leaseTerminationProof: outer.leaseTerminationProof ?? outer.onTerminationProof,
        onTerminationProof: wrap(outer.onTerminationProof),
    };
}

// Broker ownership is an admission/fairness identity, not a work identifier.
// Features that create a fresh UUID for every request must derive this from
// their stable renderer and logical-owner identities instead, otherwise a
// per-owner limit silently becomes a per-request limit.
export function createStableJobBrokerOwnerId(
    feature: string,
    senderId: number,
    logicalOwnerId: string,
) {
    return `${feature}:${senderId}:${logicalOwnerId}`;
}

interface IActiveJob extends IJobBrokerRequest {
    token: string;
    lease: IJobBrokerLease;
    grantedAt: number;
    pendingResidentBytes: number;
    /** A requested parked charge that replaces this lease's working charge when it settles. */
    stagedPark?: IParkedEntry | undefined;
    /** Retained leaf allocations riding on this lease's covered budget, by lane identity. */
    attachments?: Map<string, IParkedEntry> | undefined;
}

type TParkedState =
    | { kind: 'staged'; lease: IActiveJob }
    | { kind: 'standalone'; token: string }
    | { kind: 'attached'; parent: IActiveJob; laneId: string; excessToken: string | null }
    | { kind: 'released' };

interface IParkedEntry {
    handle: IJobBrokerParkedMemory;
    bytes: number;
    state: TParkedState;
    /** Queued resume request ids holding this token. */
    pinnedBy: Set<number>;
}

interface IQueuedJob {
    id: number;
    preserveOnAbort: boolean;
    enqueuedAt: number;
    request: IJobBrokerRequest;
    resolve: (lease: IJobBrokerLease) => void;
    reject: (reason: Error) => void;
    removeAbortListener: () => void;
    memoryAdmissionTimer: ReturnType<typeof setTimeout> | null;
    blockedByMemory: boolean;
    clearMemoryAdmissionTimer: () => void;
}

interface IJobBrokerOptions {
    agingIntervalMs?: number;
    now?: () => number;
    maxQueuedJobs?: number;
    maxQueuedJobsPerOwner?: number;
    maxInteractiveJobResources?: IJobResourceVector;
    interactiveReserve?: IJobResourceVector;
    readSystemMemoryInfo?: () => ISystemMemoryInfo | null;
    liveMemoryReserveBytes?: number;
    memoryPressurePollIntervalMs?: number;
    pendingAllocationSettleMs?: number;
}

const ZERO_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 0,
    estimatedResidentBytes: 0,
    nativeProcesses: 0,
    ioWeight: 0,
};

const PRIORITY_RANK: Record<TJobBrokerPriority, number> = {
    visible: 0,
    foreground: 1,
    user: 2,
    background: 3,
};

export function resolveLiveMemoryReserveBytes(totalBytes: number) {
    if (!Number.isFinite(totalBytes) || totalBytes <= 0) {
        return 0;
    }
    return Math.round(
        clamp(
            totalBytes * 0.1,
            Math.min(totalBytes / 4, LIVE_MEMORY_RESERVE_MIN_BYTES),
            LIVE_MEMORY_RESERVE_MAX_BYTES,
        ),
    );
}

function addResources(left: IJobResourceVector, right: IJobResourceVector): IJobResourceVector {
    return {
        cpuTokens: left.cpuTokens + right.cpuTokens,
        estimatedResidentBytes: left.estimatedResidentBytes + right.estimatedResidentBytes,
        nativeProcesses: left.nativeProcesses + right.nativeProcesses,
        ioWeight: left.ioWeight + right.ioWeight,
    };
}

function subtractResources(left: IJobResourceVector, right: IJobResourceVector): IJobResourceVector {
    return {
        cpuTokens: left.cpuTokens - right.cpuTokens,
        estimatedResidentBytes: left.estimatedResidentBytes - right.estimatedResidentBytes,
        nativeProcesses: left.nativeProcesses - right.nativeProcesses,
        ioWeight: left.ioWeight - right.ioWeight,
    };
}

function isNonNegativeFinite(value: number) {
    return Number.isFinite(value) && value >= 0;
}

function validateResourceVector(resources: IJobResourceVector) {
    if (
        !isNonNegativeFinite(resources.cpuTokens)
        || !isNonNegativeFinite(resources.estimatedResidentBytes)
        || !isNonNegativeFinite(resources.nativeProcesses)
        || !isNonNegativeFinite(resources.ioWeight)
    ) {
        throw new TypeError('Job resource values must be non-negative finite numbers');
    }
}

function validateParkedBytes(bytes: number) {
    if (!Number.isSafeInteger(bytes) || bytes < 0) {
        throw new TypeError('Parked memory bytes must be a non-negative safe integer');
    }
}

function memoryOnlyResources(bytes: number): IJobResourceVector {
    return { cpuTokens: 0, estimatedResidentBytes: bytes, nativeProcesses: 0, ioWeight: 0 };
}

function createAbortError(signal: AbortSignal) {
    return signal.reason instanceof Error
        ? signal.reason
        : new DOMException('The resource request was aborted.', 'AbortError');
}

export class JobBroker {
    private readonly active = new Map<string, IActiveJob>();
    // Leases whose work has ended but whose native children are not yet
    // proven gone. They stay charged and wait for no one.
    private readonly retained = new Set<string>();
    private readonly memoryReclaimers = new Set<() => void>();
    private readonly queue: IQueuedJob[] = [];
    private counter = 0;
    private readonly agingIntervalMs: number;
    private readonly now: () => number;
    private readonly maxQueuedJobs: number;
    private readonly maxQueuedJobsPerOwner: number;
    private readonly maxInteractiveJobResources: IJobResourceVector;
    private readonly interactiveReserve: IJobResourceVector;
    private readonly readSystemMemoryInfo: (() => ISystemMemoryInfo | null) | undefined;
    private readonly liveMemoryReserveBytes: number | undefined;
    private readonly memoryPressurePollIntervalMs: number;
    private readonly pendingAllocationSettleMs: number;
    private lastObservedAvailableBytes: number | null = null;
    private memoryPressureTimer: ReturnType<typeof setTimeout> | null = null;
    private lastDispatchMemoryInfo: ISystemMemoryInfo | null = null;
    private reclaimingMemory = false;
    private dispatching = false;
    private dispatchRequested = false;
    // Live parked tokens this broker issued, by the exact handle object.
    private readonly parkedEntries = new Map<IJobBrokerParkedMemory, IParkedEntry>();
    private usedResources: IJobResourceVector = { ...ZERO_RESOURCES };
    private usedBulkResources: IJobResourceVector = { ...ZERO_RESOURCES };

    constructor(
        private capacity: IJobResourceVector,
        options: IJobBrokerOptions = {},
    ) {
        this.agingIntervalMs = options.agingIntervalMs ?? DEFAULT_AGING_INTERVAL_MS;
        this.now = options.now ?? Date.now;
        this.maxQueuedJobs = options.maxQueuedJobs ?? DEFAULT_JOB_BROKER_MAX_QUEUED_JOBS;
        this.maxQueuedJobsPerOwner = options.maxQueuedJobsPerOwner
            ?? DEFAULT_JOB_BROKER_MAX_QUEUED_JOBS_PER_OWNER;
        this.interactiveReserve = { ...(options.interactiveReserve ?? ZERO_RESOURCES) };
        this.maxInteractiveJobResources = { ...(
            options.maxInteractiveJobResources
            ?? options.interactiveReserve
            ?? ZERO_RESOURCES
        ) };
        this.readSystemMemoryInfo = options.readSystemMemoryInfo;
        this.liveMemoryReserveBytes = options.liveMemoryReserveBytes;
        this.memoryPressurePollIntervalMs = options.memoryPressurePollIntervalMs
            ?? DEFAULT_MEMORY_PRESSURE_POLL_INTERVAL_MS;
        this.pendingAllocationSettleMs = options.pendingAllocationSettleMs
            ?? DEFAULT_PENDING_ALLOCATION_SETTLE_MS;
        validateResourceVector(capacity);
        validateResourceVector(this.maxInteractiveJobResources);
        validateResourceVector(this.interactiveReserve);
        if (!Number.isSafeInteger(this.maxQueuedJobs) || this.maxQueuedJobs < 1) {
            throw new TypeError('Job broker queue limit must be a positive safe integer');
        }
        if (!Number.isSafeInteger(this.maxQueuedJobsPerOwner) || this.maxQueuedJobsPerOwner < 1) {
            throw new TypeError('Job broker per-owner queue limit must be a positive safe integer');
        }
        if (this.liveMemoryReserveBytes !== undefined && !isNonNegativeFinite(this.liveMemoryReserveBytes)) {
            throw new TypeError('Job broker live memory reserve must be a non-negative finite number');
        }
        if (!isNonNegativeFinite(this.memoryPressurePollIntervalMs)) {
            throw new TypeError('Job broker memory pressure poll interval must be a non-negative finite number');
        }
        if (!isNonNegativeFinite(this.pendingAllocationSettleMs)) {
            throw new TypeError('Job broker pending allocation settle window must be a non-negative finite number');
        }
    }

    reconfigureCapacity(capacity: IJobResourceVector) {
        if (this.active.size > 0 || this.queue.length > 0) {
            throw new Error('Job broker capacity cannot be reconfigured after work is admitted');
        }
        validateResourceVector(capacity);
        this.capacity = capacity;
    }

    acquire(request: IJobBrokerRequest): Promise<IJobBrokerLease> {
        return this.enqueue(request, false);
    }

    private enqueue(request: IJobBrokerRequest, preserveOnAbort: boolean): Promise<IJobBrokerLease> {
        validateResourceVector(request.resources);
        if (
            request.memoryAdmissionTimeoutMs !== null
            && (!Number.isFinite(request.memoryAdmissionTimeoutMs) || request.memoryAdmissionTimeoutMs <= 0)
        ) {
            return Promise.reject(new TypeError('Job memory admission timeout must be a positive finite number or null'));
        }
        let resumeEntry: IParkedEntry | undefined;
        if (request.resumeParked !== undefined) {
            resumeEntry = this.parkedEntries.get(request.resumeParked);
            if (resumeEntry === undefined || !resumeEntry.handle.live || (!preserveOnAbort && resumeEntry.handle.attached)) {
                return Promise.reject(new TypeError(
                    `Job ${request.kind} can only resume a standalone parked token this broker issued`,
                ));
            }
        }
        if (request.admissionClass === 'interactive') {
            const exceedsInteractiveNonMemoryLimit =
                request.resources.cpuTokens > this.maxInteractiveJobResources.cpuTokens
                || request.resources.nativeProcesses > this.maxInteractiveJobResources.nativeProcesses
                || request.resources.ioWeight > this.maxInteractiveJobResources.ioWeight;
            const disallowsInteractiveMemory =
                this.maxInteractiveJobResources.estimatedResidentBytes === 0
                && request.resources.estimatedResidentBytes > 0;
            if (exceedsInteractiveNonMemoryLimit || disallowsInteractiveMemory) {
                return Promise.reject(new RangeError(
                    `Interactive job ${request.kind} exceeds broker interactive job limit`,
                ));
            }
        }
        if (!this.fitsWithin(request.resources, this.capacity)) {
            return Promise.reject(new RangeError(`Job ${request.kind} exceeds broker capacity`));
        }
        if (request.signal?.aborted) {
            return Promise.reject(createAbortError(request.signal));
        }
        if (this.queue.length >= this.maxQueuedJobs) {
            return Promise.reject(new RangeError(`Job broker queue is full (${this.maxQueuedJobs} jobs)`));
        }
        let ownerQueuedJobs = 0;
        for (const queued of this.queue) {
            if (queued.request.ownerId === request.ownerId) {
                ownerQueuedJobs += 1;
            }
        }
        if (ownerQueuedJobs >= this.maxQueuedJobsPerOwner) {
            return Promise.reject(new RangeError(
                `Job broker owner queue is full (${this.maxQueuedJobsPerOwner} jobs for ${request.ownerId})`,
            ));
        }
        return new Promise<IJobBrokerLease>((resolve, reject) => {
            const id = ++this.counter;
            const handleAbort = () => {
                const index = this.queue.findIndex(item => item.id === id);
                if (index < 0) {
                    return;
                }
                const [queued] = this.queue.splice(index, 1);
                queued?.removeAbortListener();
                reject(createAbortError(request.signal!));
                // A blocked head that leaves may have held back runnable work.
                this.dispatch();
            };
            request.signal?.addEventListener('abort', handleAbort, { once: true });
            // A queued resume pins its token so pressure eviction leaves the
            // lane alone; cancellation leaves the token charged with its lane.
            resumeEntry?.pinnedBy.add(id);
            const queuedItem: IQueuedJob = {
                id,
                enqueuedAt: this.now(),
                request,
                preserveOnAbort,
                resolve,
                reject,
                memoryAdmissionTimer: null,
                blockedByMemory: false,
                clearMemoryAdmissionTimer: () => {
                    if (queuedItem.memoryAdmissionTimer !== null) {
                        clearTimeout(queuedItem.memoryAdmissionTimer);
                        queuedItem.memoryAdmissionTimer = null;
                    }
                },
                removeAbortListener: () => {
                    queuedItem.clearMemoryAdmissionTimer();
                    resumeEntry?.pinnedBy.delete(id);
                    request.signal?.removeEventListener('abort', handleAbort);
                },
            };
            this.queue.push(queuedItem);
            this.dispatch();
        });
    }

    async run<T>(
        request: IJobBrokerRequest,
        work: (context: IJobBrokerRunContext) => Promise<T>,
    ): Promise<T> {
        const lease = await (request.resumeParked === undefined ? this.acquire(request) : this.enqueue(request, true));
        let pendingProofs = 0;
        let hasUnprovenProof = false;
        let workSettled = false;
        const onTerminationProof: TTerminationProofSink = (proof) => {
            pendingProofs += 1;
            void proof.catch(() => false).then((proven) => {
                pendingProofs -= 1;
                if (!proven) {
                    hasUnprovenProof = true;
                }
                if (workSettled && pendingProofs === 0 && !hasUnprovenProof) {
                    lease.release();
                }
            });
        };
        let workStarted = false;
        try {
            request.signal?.throwIfAborted();
            workStarted = true;
            return await work({
                broker: this,
                onTerminationProof,
                leaseTerminationProof: onTerminationProof,
                lease,
            });
        } finally {
            workSettled = true;
            const hasOutstandingOrFailedProof = pendingProofs > 0 || hasUnprovenProof;
            // Only a lease whose own native child has a pending or unprovable
            // proof stays charged for it. A sibling abort reason without any
            // recorded child proof releases immediately.
            if (!workStarted || !hasOutstandingOrFailedProof) {
                lease.release();
            } else if (this.active.has(lease.token)) {
                this.retained.add(lease.token);
                this.dispatch();
            }
        }
    }

    /**
     * Called when queued work waits for memory, so owners of idle caches,
     * such as warm OCR workers, can end them and release what they hold.
     */
    registerMemoryReclaimer(reclaim: () => void) {
        this.memoryReclaimers.add(reclaim);
        return () => {
            this.memoryReclaimers.delete(reclaim);
        };
    }

    /**
     * Stages the memory `lease`'s lane keeps after this operation. When the
     * lease settles with every native child proven gone, its working charge
     * is replaced by a memory-only parked charge of `bytes` in one step,
     * before any queued work is admitted. Zero bytes releases as usual. A
     * repeat call replaces the staged bytes. Reported bytes are the lane's
     * actual retained capacity and are charged even above the lease's
     * estimate or the static capacity; owners evict such lanes under pressure.
     * An unresolved or false termination proof keeps the working charge and
     * never parks.
     */
    stageParkedMemory(lease: IJobBrokerLease, bytes: number): IJobBrokerParkedMemory {
        validateParkedBytes(bytes);
        if (!this.isRunningLease(lease)) {
            throw new TypeError('Only a running lease issued by this broker can stage parked memory');
        }
        const active = this.active.get(lease.token)!;
        if (bytes > active.resources.estimatedResidentBytes) {
            this.reconcilePendingMemory(this.readCurrentSystemMemoryInfo(), active.token);
            this.accountLease(active, subtractResources);
            active.resources.estimatedResidentBytes = bytes;
            this.accountLease(active, addResources);
        }
        if (active.stagedPark !== undefined) {
            active.stagedPark.bytes = bytes;
            return active.stagedPark.handle;
        }
        const entry = this.createParkedEntry(bytes, { kind: 'staged', lease: active });
        active.stagedPark = entry;
        return entry.handle;
    }

    /**
     * Records that the lane `laneId` keeps `bytes` after a leaf that ran under
     * `parentLease`'s covered budget, without a second grant. One attachment
     * per lane per parent; a repeat replaces its bytes. Given a lane's
     * existing token, standalone or attached to another parent, its charge
     * moves under this parent atomically. Attachments never sum above
     * `coveredBudgetBytes`: excess stays charged standalone until the lane
     * exits, and `overBudget` tells the owner to retire the lane. When the
     * parent settles, still-attached lanes become standalone parked tokens in
     * the same step as the parent's release.
     */
    attachLaneMemory(parentLease: IJobBrokerLease, request: IJobBrokerLaneAttachmentRequest): IJobBrokerParkedMemory {
        validateParkedBytes(request.bytes);
        validateParkedBytes(request.coveredBudgetBytes);
        if (!this.isRunningLease(parentLease)) {
            throw new TypeError('Only a running lease issued by this broker can cover lane memory');
        }
        const parent = this.active.get(parentLease.token)!;
        if (request.coveredBudgetBytes > parent.resources.estimatedResidentBytes) {
            throw new RangeError(
                `Job ${parent.kind} reserves ${parent.resources.estimatedResidentBytes} bytes, `
                + `less than its covered lane budget of ${request.coveredBudgetBytes}`,
            );
        }
        let entry: IParkedEntry | undefined;
        if (request.parked !== undefined) {
            entry = this.parkedEntries.get(request.parked);
            if (entry === undefined || (entry.state.kind !== 'standalone' && entry.state.kind !== 'attached')) {
                throw new TypeError('Only a live parked token this broker issued can move under a parent');
            }
            if (entry.pinnedBy.size > 0) {
                throw new TypeError('A parked token a queued request resumes cannot move under a parent');
            }
        }
        parent.attachments ??= new Map();
        const current = parent.attachments.get(request.laneId);
        if (entry === undefined) {
            entry = current ?? this.createParkedEntry(request.bytes, { kind: 'released' });
        } else if (current !== undefined && current !== entry) {
            // A lane has one attachment; a replaced handle for it ends here.
            this.detachEntry(current);
        }
        this.detachEntry(entry);
        let attachedBytes = 0;
        for (const [laneId, other] of parent.attachments) {
            if (laneId !== request.laneId && other.state.kind === 'attached') {
                attachedBytes += other.bytes - this.getExcessBytes(other);
            }
        }
        const coveredBytes = Math.min(request.bytes, Math.max(0, request.coveredBudgetBytes - attachedBytes));
        const excessBytes = request.bytes - coveredBytes;
        entry.bytes = request.bytes;
        entry.state = {
            kind: 'attached',
            parent,
            laneId: request.laneId,
            excessToken: excessBytes > 0 ? this.addMemoryCharge(parent, excessBytes) : null,
        };
        parent.attachments.set(request.laneId, entry);
        this.parkedEntries.set(entry.handle, entry);
        this.dispatch();
        return entry.handle;
    }

    isActive(lease: Pick<IJobBrokerLease, 'token'>) {
        return this.active.has(lease.token);
    }

    /**
     * Whether `lease` is the exact, currently-running lease object issued by
     * this broker (not released and not merely retained for an unproven child).
     */
    isRunningLease(lease: IJobBrokerLease) {
        const active = this.active.get(lease.token);
        return active !== undefined && active.lease === lease && !this.retained.has(lease.token);
    }

    /**
     * Runs admission again, for an owner whose idle cache became reclaimable
     * without any lease changing, so queued work short of memory can reclaim it.
     */
    recheck() {
        this.dispatch();
    }

    /** Whether this request still waits in the queue; false once granted, rejected or removed. */
    isQueued(request: IJobBrokerRequest) {
        return this.queue.some(queued => queued.request === request);
    }

    release(token: string) {
        const active = this.active.get(token);
        if (!active) {
            return false;
        }
        // Reconcile any OS memory drop against this lease first before removing
        // it so its own allocation is not misattributed to a sibling's pending
        // reservation regardless of grant order.
        if (active.pendingResidentBytes > 0) {
            this.reconcilePendingMemory(this.readCurrentSystemMemoryInfo(), token);
        }
        this.active.delete(token);
        this.retained.delete(token);
        this.accountLease(active, subtractResources);
        // The staged and attached lane charges replace the working charge in
        // the same step, before any queued work can see the freed room.
        this.settleParkedMemory(active);
        this.dispatch();
        return true;
    }

    private createParkedEntry(bytes: number, state: TParkedState): IParkedEntry {
        const entry: IParkedEntry = {
            handle: undefined as unknown as IJobBrokerParkedMemory,
            bytes,
            state,
            pinnedBy: new Set(),
        };
        entry.handle = {
            get bytes() {
                return entry.bytes;
            },
            get live() {
                return entry.state.kind === 'standalone' || entry.state.kind === 'attached';
            },
            get attached() {
                return entry.state.kind === 'attached';
            },
            get pinned() {
                return entry.pinnedBy.size > 0;
            },
            get overBudget() {
                return entry.state.kind === 'attached' && entry.state.excessToken !== null;
            },
            release: () => this.releaseParked(entry),
        };
        return entry;
    }

    private releaseParked(entry: IParkedEntry) {
        const state = entry.state;
        if (state.kind === 'released') {
            return false;
        }
        if (state.kind === 'staged') {
            // The lane exited before its operation settled: nothing to park.
            if (state.lease.stagedPark === entry) {
                state.lease.stagedPark = undefined;
            }
            entry.state = { kind: 'released' };
            return true;
        }
        this.detachEntry(entry);
        entry.state = { kind: 'released' };
        this.dispatch();
        return true;
    }

    /** Removes `entry`'s own charge or attachment without admitting anything. */
    private detachEntry(entry: IParkedEntry) {
        const state = entry.state;
        if (state.kind === 'standalone') {
            this.removeMemoryCharge(state.token);
        } else if (state.kind === 'attached') {
            if (state.excessToken !== null) {
                this.removeMemoryCharge(state.excessToken);
            }
            if (state.parent.attachments?.get(state.laneId) === entry) {
                state.parent.attachments.delete(state.laneId);
            }
        } else {
            return;
        }
        entry.state = { kind: 'released' };
        this.parkedEntries.delete(entry.handle);
    }

    private getExcessBytes(entry: IParkedEntry) {
        if (entry.state.kind !== 'attached' || entry.state.excessToken === null) {
            return 0;
        }
        return this.active.get(entry.state.excessToken)?.resources.estimatedResidentBytes ?? 0;
    }

    /**
     * A memory-only charge for a parked lane. It counts against the bulk
     * static memory budget, takes no process, CPU or I/O slot, has no pending
     * live allocation (the memory is already resident) and is kept apart from
     * its owner's working-job limits.
     */
    private addMemoryCharge(source: Pick<IActiveJob, 'ownerId' | 'kind' | 'priority'>, bytes: number) {
        const token = `parked-${++this.counter}`;
        const charge: IActiveJob = {
            ownerId: source.ownerId,
            kind: `parked:${source.kind}`,
            priority: source.priority,
            admissionClass: 'bulk',
            memoryAdmissionTimeoutMs: null,
            resources: memoryOnlyResources(bytes),
            token,
            lease: undefined as unknown as IJobBrokerLease,
            grantedAt: this.now(),
            pendingResidentBytes: 0,
        };
        charge.lease = {
            token,
            get resources() {
                return { ...charge.resources };
            },
            release: () => false,
            shrink: () => false,
        };
        this.active.set(token, charge);
        this.accountLease(charge, addResources);
        return token;
    }

    private removeMemoryCharge(token: string) {
        const charge = this.active.get(token);
        if (charge === undefined) {
            return;
        }
        this.active.delete(token);
        this.accountLease(charge, subtractResources);
    }

    private settleParkedMemory(active: IActiveJob) {
        const staged = active.stagedPark;
        active.stagedPark = undefined;
        if (staged?.state.kind === 'staged') {
            if (staged.bytes > 0) {
                staged.state = { kind: 'standalone', token: this.addMemoryCharge(active, staged.bytes) };
                this.parkedEntries.set(staged.handle, staged);
            } else {
                staged.state = { kind: 'released' };
            }
        }
        const attachments = active.attachments;
        active.attachments = undefined;
        for (const entry of attachments?.values() ?? []) {
            if (entry.state.kind !== 'attached' || entry.state.parent !== active) {
                continue;
            }
            if (entry.state.excessToken !== null) {
                this.removeMemoryCharge(entry.state.excessToken);
            }
            entry.state = entry.bytes > 0
                ? { kind: 'standalone', token: this.addMemoryCharge(active, entry.bytes) }
                : { kind: 'released' };
            if (entry.state.kind === 'released') {
                this.parkedEntries.delete(entry.handle);
            }
        }
    }

    /** Resident bytes of a live standalone token a queued request resumes, else zero. */
    private getCarriedBytes(request: Pick<IJobBrokerRequest, 'resumeParked'>) {
        if (request.resumeParked === undefined) {
            return 0;
        }
        const entry = this.parkedEntries.get(request.resumeParked);
        return entry?.state.kind === 'standalone' ? entry.bytes : 0;
    }

    /**
     * The queued request as admission sees it: a resume asks only for growth
     * above the bytes its lane already holds, statically and in live memory.
     */
    private toAdmissionView(queued: IQueuedJob): IQueuedJob {
        const carried = this.getCarriedBytes(queued.request);
        const attached = queued.request.resumeParked;
        const bytes = queued.request.resources.estimatedResidentBytes;
        const staticBytes = attached?.attached ? Math.max(bytes, attached.bytes) : Math.max(0, bytes - carried);
        if (staticBytes === bytes) {
            return queued;
        }
        return {
            ...queued,
            request: {
                ...queued.request,
                resources: {
                    ...queued.request.resources,
                    estimatedResidentBytes: staticBytes,
                },
            },
        };
    }

    // Active leases represent live OS resources that remain charged until their
    // holder exits or proves native termination and calls `lease.release()`.
    // Cancelling an owner therefore rejects only queued requests so active
    // native children cannot be under-accounted before they exit.
    cancelOwner(ownerId: string, reason = `Resource requests canceled for owner ${ownerId}`) {
        for (let index = this.queue.length - 1; index >= 0; index -= 1) {
            const queued = this.queue[index];
            if (queued?.request.ownerId !== ownerId) {
                continue;
            }
            this.queue.splice(index, 1);
            queued.removeAbortListener();
            queued.reject(new Error(reason));
        }
        // A blocked head that leaves may have held back runnable work.
        this.dispatch();
    }

    getSnapshot() {
        return {
            capacity: { ...this.capacity },
            maxInteractiveJobResources: { ...this.maxInteractiveJobResources },
            interactiveReserve: { ...this.interactiveReserve },
            active: this.active.size,
            queued: this.queue.length,
            used: { ...this.usedResources },
            usedBulk: { ...this.usedBulkResources },
            parked: this.getParkedSnapshot(),
        };
    }

    private getParkedSnapshot() {
        let standaloneBytes = 0;
        let attachedBytes = 0;
        let tokens = 0;
        for (const entry of this.parkedEntries.values()) {
            tokens += 1;
            if (entry.state.kind === 'standalone') {
                standaloneBytes += entry.bytes;
            } else if (entry.state.kind === 'attached') {
                attachedBytes += entry.bytes;
            }
        }
        return { tokens, standaloneBytes, attachedBytes };
    }

    private shrink(token: string, resources: IJobResourceVector) {
        const active = this.active.get(token);
        if (!active) {
            return false;
        }
        validateResourceVector(resources);
        if (!this.fitsWithin(resources, active.resources)) {
            throw new RangeError(`Lease ${token} can only shrink`);
        }
        // Reconcile any OS memory drop against this lease first BEFORE clearing
        // or clamping its pending allocation so its own allocation is not
        // credited to another still-pending sibling lease regardless of grant order.
        if (active.pendingResidentBytes > 0) {
            this.reconcilePendingMemory(this.readCurrentSystemMemoryInfo(), token);
        }
        this.accountLease(active, subtractResources);
        active.resources = { ...resources };
        if (this.isParkedMemoryLease(resources)) {
            // Parked memory-only leases (such as warm idle OCR workers) hold
            // already-resident memory that the OS snapshot already deducts.
            active.pendingResidentBytes = 0;
        } else {
            active.pendingResidentBytes = Math.min(active.pendingResidentBytes, resources.estimatedResidentBytes);
        }
        this.accountLease(active, addResources);
        this.dispatch();
        return true;
    }

    // A release or reclaimer that runs while admission is already deciding
    // only asks for one more pass, so admission never runs inside itself.
    private dispatch() {
        if (this.dispatching) {
            this.dispatchRequested = true;
            return;
        }
        this.dispatching = true;
        try {
            do {
                this.dispatchRequested = false;
                this.dispatchPass();
            } while (this.dispatchRequested);
        } finally {
            this.dispatching = false;
        }
    }

    private dispatchPass() {
        while (this.queue.length > 0) {
            const memoryInfo = this.readCurrentSystemMemoryInfo();
            const pendingBytes = this.reconcilePendingMemory(memoryInfo);
            const selection = this.findNextGrantable(memoryInfo, pendingBytes);
            if (selection.index < 0) {
                let shouldPollLiveMemory = selection.shouldPollLiveMemory;
                let finalMemoryInfo = memoryInfo;
                let finalPendingBytes = pendingBytes;
                if (!this.reclaimingMemory && this.memoryReclaimers.size > 0 && selection.shortOfMemory) {
                    const usedBeforeReclaim = this.usedResources;
                    this.reclaimingMemory = true;
                    try {
                        for (const reclaim of Array.from(this.memoryReclaimers)) {
                            try {
                                reclaim();
                            } catch (error) {
                                let message = 'Unknown error';
                                try {
                                    message = getErrorMessage(error);
                                } catch {
                                    // Null-prototype or hostile thrown objects must not abort broker dispatch.
                                }
                                logger.warn('Job broker memory reclaimer failed', { error: message });
                            }
                        }
                    } finally {
                        this.reclaimingMemory = false;
                    }
                    // The recheck below covers what the reclaimers released.
                    this.dispatchRequested = false;
                    if (this.queue.length === 0) {
                        this.clearMemoryPressureTimer();
                        return;
                    }
                    // A reclaimer that released a parked charge synchronously
                    // changed static usage, which matters even without OS
                    // memory information.
                    if (memoryInfo !== null || this.usedResources !== usedBeforeReclaim) {
                        const updatedMemoryInfo = this.readCurrentSystemMemoryInfo();
                        const updatedPendingBytes = this.reconcilePendingMemory(updatedMemoryInfo);
                        const rechecked = this.findNextGrantable(updatedMemoryInfo, updatedPendingBytes);
                        shouldPollLiveMemory = rechecked.shouldPollLiveMemory;
                        finalMemoryInfo = updatedMemoryInfo;
                        finalPendingBytes = updatedPendingBytes;
                        if (rechecked.index >= 0) {
                            continue;
                        }
                    }
                }
                this.lastDispatchMemoryInfo = finalMemoryInfo;
                this.syncMemoryAdmissionTimers(finalMemoryInfo, finalPendingBytes);
                this.syncMemoryPressureTimer(shouldPollLiveMemory);
                return;
            }
            const [next] = this.queue.splice(selection.index, 1);
            if (!next) {
                this.clearMemoryPressureTimer();
                return;
            }
            next.removeAbortListener();
            const token = `job-${next.id}`;
            let released = false;
            const { resumeParked, ...request } = next.request;
            const active: IActiveJob = {
                ...request,
                resources: { ...next.request.resources },
                token,
                lease: undefined as unknown as IJobBrokerLease,
                grantedAt: this.now(),
                pendingResidentBytes: next.request.resources.estimatedResidentBytes,
            };
            const resumeEntry = resumeParked === undefined ? undefined : this.parkedEntries.get(resumeParked);
            if (resumeEntry?.handle.live) {
                // The parked charge becomes part of the working charge in this
                // step; only growth above it is a new pending allocation.
                const carried = resumeEntry.bytes;
                this.detachEntry(resumeEntry);
                if (next.preserveOnAbort) {
                    resumeEntry.state = { kind: 'staged', lease: active };
                    active.stagedPark = resumeEntry;
                }
                active.resources.estimatedResidentBytes = Math.max(active.resources.estimatedResidentBytes, carried);
                active.pendingResidentBytes = Math.max(0, next.request.resources.estimatedResidentBytes - carried);
            }
            const lease: IJobBrokerLease = {
                token,
                get resources() {
                    return { ...active.resources };
                },
                release: () => {
                    if (released) {
                        return false;
                    }
                    released = true;
                    return this.release(token);
                },
                shrink: resources => !released && this.shrink(token, resources),
            };
            active.lease = lease;
            this.active.set(token, active);
            this.accountLease(active, addResources);
            next.resolve(lease);
        }
        this.clearMemoryPressureTimer();
    }

    private syncMemoryAdmissionTimers(memoryInfo: ISystemMemoryInfo | null, pendingBytes: number) {
        if (this.queue.length === 0) {
            return;
        }
        let hasTimedItem = false;
        for (const item of this.queue) {
            if (item.request.memoryAdmissionTimeoutMs !== null) {
                hasTimedItem = true;
                break;
            }
        }
        if (!hasTimedItem) {
            return;
        }
        const views = this.queue.map(queued => this.toAdmissionView(queued));
        let waiting: IQueuedJob | undefined;
        for (const candidate of views) {
            if (this.isOwnerLimited(candidate.request) || this.isHeavyInteractiveBurstLimited(candidate.request)) {
                continue;
            }
            if (!waiting || this.compareQueued(candidate, waiting) < 0) {
                waiting = candidate;
            }
        }
        for (let index = 0; index < this.queue.length; index += 1) {
            const queued = this.queue[index]!;
            const timeoutMs = queued.request.memoryAdmissionTimeoutMs;
            if (timeoutMs === null) {
                continue;
            }
            const view = views[index]!;
            const grant = this.evaluateGrant(view.request, memoryInfo, pendingBytes);
            let blockedByMemory = grant.shortOfMemory;
            if (!blockedByMemory && grant.grantable && waiting !== undefined && waiting.id !== queued.id) {
                const runAhead = this.evaluateRunAhead(view, waiting, memoryInfo, pendingBytes);
                blockedByMemory = runAhead.blockedByLiveMemory || runAhead.blockedByStaticMemory;
            }
            if (!blockedByMemory) {
                queued.blockedByMemory = false;
                queued.clearMemoryAdmissionTimer();
                continue;
            }
            queued.blockedByMemory = true;
            if (queued.memoryAdmissionTimer !== null) {
                continue;
            }
            const timer = setTimeout(() => {
                queued.memoryAdmissionTimer = null;
                if (!this.queue.some(item => item.id === queued.id)) {
                    return;
                }
                // Re-evaluate admission against fresh OS memory and existing
                // safety margins (including reclaimers) before rejecting.
                this.dispatch();
                const currentIndex = this.queue.findIndex(item => item.id === queued.id);
                if (currentIndex < 0) {
                    return;
                }
                if (!queued.blockedByMemory) {
                    return;
                }
                const [expired] = this.queue.splice(currentIndex, 1);
                expired?.clearMemoryAdmissionTimer();
                expired?.removeAbortListener();
                const currentView = this.toAdmissionView(queued);
                queued.reject(
                    new JobBrokerLowMemoryAdmissionError({
                        kind: queued.request.kind,
                        timeoutMs,
                        requiredBytes: currentView.request.resources.estimatedResidentBytes,
                        availableBytes: this.lastDispatchMemoryInfo?.availableBytes ?? null,
                    }),
                );
                this.dispatch();
            }, timeoutMs);
            timer.unref?.();
            queued.memoryAdmissionTimer = timer;
        }
    }

    private clearMemoryPressureTimer() {
        if (this.memoryPressureTimer !== null) {
            clearTimeout(this.memoryPressureTimer);
            this.memoryPressureTimer = null;
        }
    }

    private syncMemoryPressureTimer(stalledByLiveMemory: boolean) {
        if (this.queue.length === 0 || !stalledByLiveMemory || this.memoryPressurePollIntervalMs <= 0) {
            this.clearMemoryPressureTimer();
            return;
        }
        if (this.memoryPressureTimer !== null) {
            return;
        }
        const timer = setTimeout(() => {
            this.memoryPressureTimer = null;
            if (this.queue.length > 0) {
                this.dispatch();
            }
        }, this.memoryPressurePollIntervalMs);
        timer.unref?.();
        this.memoryPressureTimer = timer;
    }

    private readCurrentSystemMemoryInfo(): ISystemMemoryInfo | null {
        if (!this.readSystemMemoryInfo) {
            return null;
        }
        try {
            const info = this.readSystemMemoryInfo();
            if (
                info === null
                || !Number.isFinite(info.totalBytes)
                || info.totalBytes <= 0
                || !Number.isFinite(info.availableBytes)
                || info.availableBytes < 0
            ) {
                return null;
            }
            return info;
        } catch {
            return null;
        }
    }

    /**
     * Tracks only outstanding (unobserved) allocations from recently granted
     * leases against live OS available memory so resident/parked leases are not
     * double-counted while same-turn bursts (including leaf escapes) cannot
     * overcommit past available RAM.
     */
    private reconcilePendingMemory(memoryInfo: ISystemMemoryInfo | null, preferredToken?: string) {
        const now = this.now();
        for (const active of this.active.values()) {
            if (active.pendingResidentBytes > 0 && now - active.grantedAt >= this.pendingAllocationSettleMs) {
                active.pendingResidentBytes = 0;
            }
        }
        if (memoryInfo === null) {
            this.lastObservedAvailableBytes = null;
            return 0;
        }
        if (this.lastObservedAvailableBytes !== null && memoryInfo.availableBytes < this.lastObservedAvailableBytes) {
            let drop = this.lastObservedAvailableBytes - memoryInfo.availableBytes;
            if (preferredToken !== undefined) {
                const preferred = this.active.get(preferredToken);
                if (preferred && preferred.pendingResidentBytes > 0) {
                    const absorbed = Math.min(preferred.pendingResidentBytes, drop);
                    preferred.pendingResidentBytes -= absorbed;
                    drop -= absorbed;
                }
            }
            for (const active of this.active.values()) {
                if (drop <= 0) {
                    break;
                }
                if (active.token === preferredToken || active.pendingResidentBytes <= 0) {
                    continue;
                }
                const absorbed = Math.min(active.pendingResidentBytes, drop);
                active.pendingResidentBytes -= absorbed;
                drop -= absorbed;
            }
        }
        this.lastObservedAvailableBytes = memoryInfo.availableBytes;
        let pendingBytes = 0;
        for (const active of this.active.values()) {
            pendingBytes += active.pendingResidentBytes;
        }
        return pendingBytes;
    }

    private isParkedMemoryLease(resources: IJobResourceVector) {
        return resources.cpuTokens === 0 && resources.nativeProcesses === 0 && resources.ioWeight === 0;
    }

    private hasActiveWork() {
        for (const active of this.active.values()) {
            if (!this.isParkedMemoryLease(active.resources)) {
                return true;
            }
        }
        return false;
    }

    private getIdleLiveMemoryHeadroomBytes(memoryInfo: ISystemMemoryInfo | null) {
        if (memoryInfo === null) {
            return Number.POSITIVE_INFINITY;
        }
        const bulkReserve = this.liveMemoryReserveBytes ?? resolveLiveMemoryReserveBytes(memoryInfo.totalBytes);
        // On an otherwise idle broker (no active work running), keep a tighter
        // OOM safety floor (1/4 of the bulk reserve, e.g. 128 MiB on 4 GiB,
        // 256 MiB on >=10 GiB) so single fitting operations (such as 128 MiB
        // pdfinfo probes at 380 MiB available or 512 MiB conformance at 900 MiB)
        // always make forward progress instead of stalling indefinitely.
        const idleOomFloorReserve = Math.floor(bulkReserve / 4);
        return Math.max(0, memoryInfo.availableBytes - idleOomFloorReserve);
    }

    private getLiveMemoryHeadroomBytes(
        request: Pick<IJobBrokerRequest, 'admissionClass' | 'resources' | 'resumeParked'>,
        memoryInfo: ISystemMemoryInfo | null,
        forLeafEscape = false,
    ) {
        if (memoryInfo === null) {
            return Number.POSITIVE_INFINITY;
        }
        if (!this.hasActiveWork()) {
            return this.getIdleLiveMemoryHeadroomBytes(memoryInfo);
        }
        const bulkReserve = this.liveMemoryReserveBytes ?? resolveLiveMemoryReserveBytes(memoryInfo.totalBytes);
        const interactiveReserve = Math.floor(bulkReserve / 2);
        const useInteractiveReserve = forLeafEscape || !this.usesBulkMemoryAndIoBudget(request);
        const reserve = useInteractiveReserve ? interactiveReserve : bulkReserve;
        return Math.max(0, memoryInfo.availableBytes - reserve);
    }

    private fitsLiveMemory(request: IJobBrokerRequest, memoryInfo: ISystemMemoryInfo | null, pendingBytes: number) {
        const bytes = request.resources.estimatedResidentBytes - (request.resumeParked?.attached ? request.resumeParked.bytes : 0);
        if (bytes <= 0 || memoryInfo === null) {
            return true;
        }
        return pendingBytes + bytes <= this.getLiveMemoryHeadroomBytes(request, memoryInfo);
    }

    private fitsLeafLiveMemory(request: IJobBrokerRequest, memoryInfo: ISystemMemoryInfo | null, pendingBytes: number) {
        const bytes = request.resources.estimatedResidentBytes - (request.resumeParked?.attached ? request.resumeParked.bytes : 0);
        if (bytes <= 0 || memoryInfo === null) {
            return true;
        }
        return pendingBytes + bytes <= this.getLiveMemoryHeadroomBytes(request, memoryInfo, true);
    }

    private isHeavyInteractiveRequest(request: Pick<IJobBrokerRequest, 'admissionClass' | 'resources' | 'resumeParked'>) {
        return request.admissionClass === 'interactive'
            // The queue uses incremental bytes for fit but the whole working set sets the memory class.
            && request.resources.estimatedResidentBytes + this.getCarriedBytes(request)
                > this.maxInteractiveJobResources.estimatedResidentBytes;
    }

    /**
     * Small interactive jobs (`<= maxInteractiveJobResources.estimatedResidentBytes`)
     * may burst across all dimensions of `interactiveReserve` and use the
     * interactive live-memory reserve. Heavier interactive jobs (such as a
     * full-canvas visible Scan Cleanup preview) burst only CPU and native-process
     * slots from `interactiveReserve` while staying within the bulk static
     * memory/I/O budgets (`capacity`) and the bulk live-memory floor.
     */
    private usesBulkMemoryAndIoBudget(request: Pick<IJobBrokerRequest, 'admissionClass' | 'resources' | 'resumeParked'>) {
        return request.admissionClass !== 'interactive' || this.isHeavyInteractiveRequest(request);
    }

    private hasActiveHeavyInteractiveLease() {
        for (const active of this.active.values()) {
            if (this.isHeavyInteractiveRequest(active)) {
                return true;
            }
        }
        return false;
    }

    /**
     * At most one memory-heavier interactive job may burst CPU/process slots into
     * `interactiveReserve` at a time, so at least one interactive burst slot
     * remains free for lightweight document-open / preview work.
     */
    private isHeavyInteractiveBurstLimited(request: IJobBrokerRequest) {
        if (!this.isHeavyInteractiveRequest(request) || !this.hasActiveHeavyInteractiveLease()) {
            return false;
        }
        return !this.fitsWithin(addResources(this.usedResources, request.resources), this.capacity);
    }

    private accountLease(
        lease: Pick<IJobBrokerRequest, 'admissionClass' | 'resources'>,
        apply: (left: IJobResourceVector, right: IJobResourceVector) => IJobResourceVector,
    ) {
        this.usedResources = apply(this.usedResources, lease.resources);
        if (lease.admissionClass !== 'interactive') {
            this.usedBulkResources = apply(this.usedBulkResources, lease.resources);
        } else if (this.isHeavyInteractiveRequest(lease)) {
            this.usedBulkResources = apply(this.usedBulkResources, {
                cpuTokens: 0,
                estimatedResidentBytes: lease.resources.estimatedResidentBytes,
                nativeProcesses: 0,
                ioWeight: lease.resources.ioWeight,
            });
        }
    }

    /**
     * The best queued request runs as soon as it fits. While it does not, a
     * smaller one may run ahead only when the best has neither aged nor a
     * better priority, when it takes nothing the best needs (interactive work
     * counted against the total it shares with the best, bulk work also
     * against the bulk budget), when the best cannot fit in current live OS
     * memory even when idle, or when it is a leaf escaping a lease that
     * may be waiting for it. A stream of small jobs, interactive or not,
     * therefore cannot keep a large one waiting once that one has aged and
     * live headroom permits it to run.
     */
    private findNextGrantable(memoryInfo: ISystemMemoryInfo | null, pendingBytes: number) {
        const queue = this.queue.map(queued => this.toAdmissionView(queued));
        let waitingIndex = -1;
        for (let index = 0; index < queue.length; index += 1) {
            const candidate = queue[index];
            if (!candidate || this.isOwnerLimited(candidate.request) || this.isHeavyInteractiveBurstLimited(candidate.request)) {
                continue;
            }
            const waiting = waitingIndex >= 0 ? queue[waitingIndex] : undefined;
            if (!waiting || this.compareQueued(candidate, waiting) < 0) {
                waitingIndex = index;
            }
        }
        let shouldPollLiveMemory = false;
        let shortOfMemory = false;
        const waiting = waitingIndex >= 0 ? queue[waitingIndex] : undefined;
        if (waiting) {
            const waitingGrant = this.evaluateGrant(waiting.request, memoryInfo, pendingBytes);
            if (waitingGrant.grantable) {
                return { index: waitingIndex, shouldPollLiveMemory: false, shortOfMemory: false };
            }
            shouldPollLiveMemory ||= waitingGrant.blockedByLiveMemory;
            shortOfMemory ||= waitingGrant.shortOfMemory;
        }
        let bestIndex = -1;
        for (let index = 0; index < queue.length; index += 1) {
            const candidate = queue[index];
            if (!candidate || index === waitingIndex) {
                continue;
            }
            const candidateGrant = this.evaluateGrant(candidate.request, memoryInfo, pendingBytes);
            if (!candidateGrant.grantable) {
                shouldPollLiveMemory ||= candidateGrant.blockedByLiveMemory;
                shortOfMemory ||= candidateGrant.shortOfMemory;
                continue;
            }
            if (waiting !== undefined) {
                const runAhead = this.evaluateRunAhead(candidate, waiting, memoryInfo, pendingBytes);
                if (!runAhead.allowed) {
                    shouldPollLiveMemory ||= runAhead.dependsOnLiveMemory;
                    shortOfMemory ||= runAhead.blockedByLiveMemory;
                    continue;
                }
            }
            const best = bestIndex >= 0 ? queue[bestIndex] : undefined;
            if (!best || this.compareQueued(candidate, best) < 0) {
                bestIndex = index;
            }
        }
        return {
            index: bestIndex,
            shouldPollLiveMemory,
            shortOfMemory,
        };
    }

    private evaluateRunAhead(
        candidate: IQueuedJob,
        waiting: IQueuedJob,
        memoryInfo: ISystemMemoryInfo | null,
        pendingBytes: number,
    ) {
        const waitingIsProtected = this.getAgeSteps(waiting) >= 1
            || this.getEffectivePriorityRank(waiting) < this.getEffectivePriorityRank(candidate);
        if (!waitingIsProtected) {
            return { allowed: true, blockedByLiveMemory: false, blockedByStaticMemory: false, dependsOnLiveMemory: false };
        }
        if (this.canEscapeAsLeaf(candidate.request, memoryInfo, pendingBytes)) {
            return { allowed: true, blockedByLiveMemory: false, blockedByStaticMemory: false, dependsOnLiveMemory: false };
        }
        // When `waiting` cannot fit until a currently active multi-slot batch
        // lease finishes, holding back a bounded single-job candidate does not
        // help `waiting` run sooner. Protection resumes immediately once the
        // blocking batch lease releases, so `waiting` cannot starve.
        if (
            this.fitsWithin(candidate.request.resources, MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES)
            && this.isWaitingBlockedByActiveBatch(waiting.request)
        ) {
            return { allowed: true, blockedByLiveMemory: false, blockedByStaticMemory: false, dependsOnLiveMemory: false };
        }
        const waitingDependsOnLiveHeadroom = memoryInfo !== null && waiting.request.resources.estimatedResidentBytes > 0;
        const waitingIdleLiveHeadroom = waitingDependsOnLiveHeadroom
            ? this.getIdleLiveMemoryHeadroomBytes(memoryInfo)
            : Number.POSITIVE_INFINITY;
        // If `waiting` cannot fit in current live OS headroom even once the
        // broker drains to idle, holding back a fitting job cannot help
        // `waiting` run and would stall all fitting work behind external memory
        // pressure.
        if (waitingDependsOnLiveHeadroom && waiting.request.resources.estimatedResidentBytes > waitingIdleLiveHeadroom) {
            return { allowed: true, blockedByLiveMemory: false, blockedByStaticMemory: false, dependsOnLiveMemory: false };
        }
        const staticOverlap = this.classifyStaticResourcesWaitingNeeds(candidate.request, waiting.request);
        if (staticOverlap.memory || staticOverlap.nonMemory) {
            // Even when static fairness denies run-ahead today, a future drop
            // in live OS headroom below `waiting`'s requirement would make this
            // grantable candidate eligible to run ahead, so keep polling armed.
            return {
                allowed: false,
                blockedByLiveMemory: false,
                blockedByStaticMemory: staticOverlap.memory && !staticOverlap.nonMemory,
                dependsOnLiveMemory: waitingDependsOnLiveHeadroom,
            };
        }
        // Only reserve live OS memory (and idle-drain opportunity) for `waiting`
        // when `waiting` is not already blocked by an independent non-memory
        // resource (such as CPU, process, or bulk I/O slots) that `candidate`
        // does not touch. An unaged heavy interactive job waiting for the bulk
        // live-memory floor also yields to lightweight interactive work so
        // document opens are not delayed behind it.
        if (
            waitingDependsOnLiveHeadroom
            && this.fitsNonMemoryStatic(waiting.request)
            && !(
                this.isHeavyInteractiveRequest(waiting.request)
                && this.getAgeSteps(waiting) === 0
                && !this.usesBulkMemoryAndIoBudget(candidate.request)
            )
        ) {
            const waitingLiveHeadroom = this.getLiveMemoryHeadroomBytes(waiting.request, memoryInfo);
            const candidatePreventsIdleDrain =
                waiting.request.resources.estimatedResidentBytes > waitingLiveHeadroom
                && !this.isParkedMemoryLease(candidate.request.resources);
            const candidateExceedsLiveHeadroom =
                candidate.request.resources.estimatedResidentBytes > 0
                && pendingBytes
                    + candidate.request.resources.estimatedResidentBytes
                    + waiting.request.resources.estimatedResidentBytes
                    > waitingLiveHeadroom;
            if (candidatePreventsIdleDrain || candidateExceedsLiveHeadroom) {
                return { allowed: false, blockedByLiveMemory: true, blockedByStaticMemory: false, dependsOnLiveMemory: true };
            }
        }
        return { allowed: true, blockedByLiveMemory: false, blockedByStaticMemory: false, dependsOnLiveMemory: false };
    }

    private isMultiSlotBatchLease(lease: Pick<IJobBrokerRequest, 'resources'>) {
        return (
            !this.isParkedMemoryLease(lease.resources)
            && !this.fitsWithin(lease.resources, MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES)
        );
    }

    private isWaitingBlockedByActiveBatch(waiting: IJobBrokerRequest) {
        let hasBatchLease = false;
        let batchTotal: IJobResourceVector = { ...ZERO_RESOURCES };
        let batchBulk: IJobResourceVector = { ...ZERO_RESOURCES };
        for (const active of this.active.values()) {
            if (!this.isMultiSlotBatchLease(active)) {
                continue;
            }
            hasBatchLease = true;
            batchTotal = addResources(batchTotal, active.resources);
            if (active.admissionClass !== 'interactive') {
                batchBulk = addResources(batchBulk, active.resources);
            } else if (this.isHeavyInteractiveRequest(active)) {
                batchBulk = addResources(batchBulk, {
                    cpuTokens: 0,
                    estimatedResidentBytes: active.resources.estimatedResidentBytes,
                    nativeProcesses: 0,
                    ioWeight: active.resources.ioWeight,
                });
            }
        }
        if (!hasBatchLease) {
            return false;
        }
        const totalLimit = addResources(this.capacity, this.interactiveReserve);
        if (!this.fitsWithin(addResources(batchTotal, waiting.resources), totalLimit)) {
            return true;
        }
        if (
            this.usesBulkMemoryAndIoBudget(waiting)
            && (
                batchBulk.estimatedResidentBytes + waiting.resources.estimatedResidentBytes > this.capacity.estimatedResidentBytes
                || batchBulk.ioWeight + waiting.resources.ioWeight > this.capacity.ioWeight
            )
        ) {
            return true;
        }
        if (
            waiting.admissionClass !== 'interactive'
            && (
                batchBulk.cpuTokens + waiting.resources.cpuTokens > this.capacity.cpuTokens
                || batchBulk.nativeProcesses + waiting.resources.nativeProcesses > this.capacity.nativeProcesses
            )
        ) {
            return true;
        }
        return false;
    }

    private fitsNonMemoryStatic(request: IJobBrokerRequest) {
        if (
            this.usedResources.cpuTokens + request.resources.cpuTokens
                > this.capacity.cpuTokens + this.interactiveReserve.cpuTokens
            || this.usedResources.nativeProcesses + request.resources.nativeProcesses
                > this.capacity.nativeProcesses + this.interactiveReserve.nativeProcesses
            || this.usedResources.ioWeight + request.resources.ioWeight
                > this.capacity.ioWeight + this.interactiveReserve.ioWeight
        ) {
            return false;
        }
        if (
            this.usesBulkMemoryAndIoBudget(request)
            && this.usedBulkResources.ioWeight + request.resources.ioWeight > this.capacity.ioWeight
        ) {
            return false;
        }
        if (request.admissionClass === 'interactive') {
            return true;
        }
        return this.usedBulkResources.cpuTokens + request.resources.cpuTokens <= this.capacity.cpuTokens
            && this.usedBulkResources.nativeProcesses + request.resources.nativeProcesses
                <= this.capacity.nativeProcesses;
    }

    // Whether running the candidate uses any static dimension the waiting
    // request would then no longer find room in. Lightweight interactive work
    // is charged to the total only, heavy interactive work also to bulk memory
    // and I/O, and bulk work to all bulk dimensions.
    private classifyStaticResourcesWaitingNeeds(candidate: IJobBrokerRequest, waiting: IJobBrokerRequest) {
        const checkBulk = waiting.admissionClass !== 'interactive' && candidate.admissionClass !== 'interactive';
        const checkBulkMemoryAndIo =
            this.usesBulkMemoryAndIoBudget(waiting) && this.usesBulkMemoryAndIoBudget(candidate);
        const memory =
            candidate.resources.estimatedResidentBytes > 0 && (
                this.usedResources.estimatedResidentBytes
                    + candidate.resources.estimatedResidentBytes + waiting.resources.estimatedResidentBytes
                    > this.capacity.estimatedResidentBytes + this.interactiveReserve.estimatedResidentBytes
                || (checkBulkMemoryAndIo && this.usedBulkResources.estimatedResidentBytes
                    + candidate.resources.estimatedResidentBytes + waiting.resources.estimatedResidentBytes
                    > this.capacity.estimatedResidentBytes)
            );
        const nonMemory =
            (candidate.resources.cpuTokens > 0 && (
                this.usedResources.cpuTokens + candidate.resources.cpuTokens + waiting.resources.cpuTokens
                    > this.capacity.cpuTokens + this.interactiveReserve.cpuTokens
                || (checkBulk && this.usedBulkResources.cpuTokens
                    + candidate.resources.cpuTokens + waiting.resources.cpuTokens > this.capacity.cpuTokens)
            ))
            || (candidate.resources.nativeProcesses > 0 && (
                this.usedResources.nativeProcesses
                    + candidate.resources.nativeProcesses + waiting.resources.nativeProcesses
                    > this.capacity.nativeProcesses + this.interactiveReserve.nativeProcesses
                || (checkBulk && this.usedBulkResources.nativeProcesses
                    + candidate.resources.nativeProcesses + waiting.resources.nativeProcesses
                    > this.capacity.nativeProcesses)
            ))
            || (candidate.resources.ioWeight > 0 && (
                this.usedResources.ioWeight + candidate.resources.ioWeight + waiting.resources.ioWeight
                    > this.capacity.ioWeight + this.interactiveReserve.ioWeight
                || (checkBulkMemoryAndIo && this.usedBulkResources.ioWeight
                    + candidate.resources.ioWeight + waiting.resources.ioWeight > this.capacity.ioWeight)
            ));
        return { memory, nonMemory };
    }

    private isOwnerLimited(request: IJobBrokerRequest) {
        return request.perOwnerLimit !== undefined
            && this.getOwnerActiveCount(request.ownerId, request.kind) >= request.perOwnerLimit;
    }

    private isShortOfStaticMemory(request: IJobBrokerRequest) {
        const bytes = request.resources.estimatedResidentBytes;
        if (bytes <= 0) {
            return false;
        }
        return this.usedResources.estimatedResidentBytes + bytes
            > this.capacity.estimatedResidentBytes + this.interactiveReserve.estimatedResidentBytes
            || (this.usesBulkMemoryAndIoBudget(request)
                && this.usedBulkResources.estimatedResidentBytes + bytes > this.capacity.estimatedResidentBytes);
    }

    private canEscapeAsLeafWithoutLiveMemory(request: IJobBrokerRequest) {
        const maxLeafMemoryOverrun = Math.min(
            this.capacity.estimatedResidentBytes,
            MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes,
        );
        if (
            request.admissionClass !== 'leaf'
            || request.resources.nativeProcesses > 1
            || this.usedResources.nativeProcesses + request.resources.nativeProcesses
                > this.capacity.nativeProcesses + this.interactiveReserve.nativeProcesses + 1
            || this.usedResources.estimatedResidentBytes + request.resources.estimatedResidentBytes
                > this.capacity.estimatedResidentBytes
                    + this.interactiveReserve.estimatedResidentBytes
                    + maxLeafMemoryOverrun
        ) {
            return false;
        }
        let runningNonLeaves = 0;
        for (const active of this.active.values()) {
            if (this.retained.has(active.token)) {
                continue;
            }
            if (active.admissionClass === 'leaf') {
                return false;
            }
            if (
                active.resources.cpuTokens === 0
                && active.resources.nativeProcesses === 0
                && active.resources.ioWeight === 0
            ) {
                continue;
            }
            runningNonLeaves += 1;
        }
        return runningNonLeaves > 0;
    }

    // A leaf may pass the capacity + interactive reserve only while a lease
    // that may be waiting for it runs and no other leaf runs, and only by one
    // process and one bounded single-job memory slice, never into live OOM
    // pressure or pending-allocation overcommit.
    private canEscapeAsLeaf(request: IJobBrokerRequest, memoryInfo: ISystemMemoryInfo | null, pendingBytes: number) {
        return this.canEscapeAsLeafWithoutLiveMemory(request)
            && this.fitsLeafLiveMemory(request, memoryInfo, pendingBytes);
    }

    private compareQueued(left: IQueuedJob, right: IQueuedJob) {
        const leftRank = this.getEffectivePriorityRank(left);
        const rightRank = this.getEffectivePriorityRank(right);
        if (leftRank !== rightRank) {
            return leftRank - rightRank;
        }
        const leftOwnerLoad = this.getOwnerActiveCount(left.request.ownerId, left.request.kind);
        const rightOwnerLoad = this.getOwnerActiveCount(right.request.ownerId, right.request.kind);
        return leftOwnerLoad - rightOwnerLoad || left.id - right.id;
    }

    private getAgeSteps(item: IQueuedJob) {
        return this.agingIntervalMs > 0
            ? Math.floor(Math.max(0, this.now() - item.enqueuedAt) / this.agingIntervalMs)
            : 0;
    }

    private getEffectivePriorityRank(item: IQueuedJob) {
        return Math.max(0, PRIORITY_RANK[item.request.priority] - this.getAgeSteps(item));
    }

    private evaluateGrant(request: IJobBrokerRequest, memoryInfo: ISystemMemoryInfo | null, pendingBytes: number) {
        if (this.isOwnerLimited(request)) {
            return { grantable: false, blockedByLiveMemory: false, shortOfMemory: false };
        }
        if (this.isHeavyInteractiveBurstLimited(request)) {
            const fitsLive = this.fitsLiveMemory(request, memoryInfo, pendingBytes);
            const memoryBlockedBurst =
                !fitsLive
                || this.isShortOfStaticMemory(request)
                || (request.resources.estimatedResidentBytes > 0
                    && this.usedResources.estimatedResidentBytes + request.resources.estimatedResidentBytes
                        > this.capacity.estimatedResidentBytes);
            const nonMemoryBlockedBurst =
                this.usedResources.cpuTokens + request.resources.cpuTokens > this.capacity.cpuTokens
                || this.usedResources.nativeProcesses + request.resources.nativeProcesses > this.capacity.nativeProcesses
                || this.usedResources.ioWeight + request.resources.ioWeight > this.capacity.ioWeight;
            return {
                grantable: false,
                blockedByLiveMemory: !fitsLive,
                shortOfMemory: memoryBlockedBurst && !nonMemoryBlockedBurst,
            };
        }
        if (this.canEscapeAsLeafWithoutLiveMemory(request)) {
            if (this.fitsLeafLiveMemory(request, memoryInfo, pendingBytes)) {
                return { grantable: true, blockedByLiveMemory: false, shortOfMemory: false };
            }
            return { grantable: false, blockedByLiveMemory: true, shortOfMemory: true };
        }
        const shortOfStaticMemory = this.isShortOfStaticMemory(request);
        const fitsStatic = !shortOfStaticMemory && this.fitsNonMemoryStatic(request);
        const fitsLive = this.fitsLiveMemory(request, memoryInfo, pendingBytes);
        if (fitsStatic && fitsLive) {
            return { grantable: true, blockedByLiveMemory: false, shortOfMemory: false };
        }
        return {
            grantable: false,
            blockedByLiveMemory: !fitsLive,
            shortOfMemory: shortOfStaticMemory || !fitsLive,
        };
    }

    private fitsWithin(resources: IJobResourceVector, capacity: IJobResourceVector) {
        return resources.cpuTokens <= capacity.cpuTokens
            && resources.estimatedResidentBytes <= capacity.estimatedResidentBytes
            && resources.nativeProcesses <= capacity.nativeProcesses
            && resources.ioWeight <= capacity.ioWeight;
    }

    private getOwnerActiveCount(ownerId: string, kind: string) {
        let count = 0;
        for (const active of this.active.values()) {
            // A lease retained solely for an unproven native exit keeps its
            // resource charge in `usedResources` so global capacity stays honest,
            // but is no longer an active running job for per-owner serialization.
            if (this.retained.has(active.token)) {
                continue;
            }
            if (active.ownerId === ownerId && active.kind === kind) {
                count += 1;
            }
        }
        return count;
    }

}

// The system, the renderer and the app's own heap keep 2 GiB until 15 % is
// more, at about 13.3 GiB of RAM; from there they keep 15 %, at most 4 GiB
// (reached at about 26.7 GiB). A 4 GiB host keeps 2 GiB and gives 2 GiB to
// jobs, an 8 GiB host keeps 2 GiB and gives 6 GiB. Hosts below 4 GiB keep half.
const SMALL_HOST_FREE_RESERVE_BYTES = 2 * GIB;
const MAX_FREE_RESERVE_BYTES = 4 * GIB;
// The memory one concurrent native process is budgeted, as for the largest
// single job.
const NATIVE_PROCESS_MEMORY_BUDGET_BYTES = MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes;

export function resolveMainJobBrokerCapacity(
    profile: IHostResourceProfileSnapshot,
): IJobResourceVector {
    const cpuCount = Math.max(1, profile.logicalCpus);
    const totalMemoryBytes = Math.max(0, profile.totalRamBytes);
    const freeReserveBytes = clamp(
        totalMemoryBytes * 0.15,
        Math.min(totalMemoryBytes / 2, SMALL_HOST_FREE_RESERVE_BYTES),
        MAX_FREE_RESERVE_BYTES,
    );
    const estimatedResidentBytes = Math.max(
        MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes,
        totalMemoryBytes - freeReserveBytes,
    );
    const cpuTokens = Math.max(
        MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.cpuTokens,
        Math.floor(cpuCount * 0.75),
    );
    // Native processes scale with both cores and the memory each is budgeted.
    // An unknown memory size leaves the CPU bound alone.
    const memoryProcessBound = totalMemoryBytes > 0
        ? Math.floor(estimatedResidentBytes / NATIVE_PROCESS_MEMORY_BUDGET_BYTES)
        : Number.POSITIVE_INFINITY;
    const nativeProcesses = Math.max(
        MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.nativeProcesses,
        Math.min(Math.floor(cpuCount / 2), memoryProcessBound),
    );
    const tierNativeProcesses = profile.tier === 'low'
        ? Math.min(nativeProcesses, 2)
        : Math.max(nativeProcesses, profile.tier === 'medium' ? 2 : 3);
    return {
        cpuTokens: profile.performanceMode === 'low'
            ? Math.min(cpuTokens, 2)
            : cpuTokens,
        estimatedResidentBytes,
        // DjVu export/print nests a conversion lease inside an output-slot
        // lease with an all-zero resource vector. The outer lease still owns
        // the workflow and counts toward its per-owner limit, but consumes no
        // capacity, so nested admission cannot deadlock below any process
        // capacity.
        nativeProcesses: tierNativeProcesses,
        // A weight of four is used by supported bulk save and combine jobs.
        // Medium and high tiers keep a floor of five so a long-lived batch
        // lease holding one I/O unit still leaves full weight-4 single-job
        // headroom for saves, opens, crops, and raster-host jobs (OCR/print).
        ioWeight: profile.tier === 'low'
            ? MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.ioWeight
            : Math.max(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.ioWeight + 1, tierNativeProcesses),
    };
}

/**
 * Upper bound on resources a long-lived batch lease may hold so at least one
 * maximum single job (`MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES`) can still be
 * admitted concurrently without waiting for the batch to finish.
 */
export function resolveBatchLeaseCeiling(
    capacity: Readonly<IJobResourceVector>,
): IJobResourceVector {
    return {
        cpuTokens: Math.max(1, Math.floor(capacity.cpuTokens) - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.cpuTokens),
        estimatedResidentBytes: Math.max(
            0,
            Math.floor(capacity.estimatedResidentBytes) - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.estimatedResidentBytes,
        ),
        nativeProcesses: Math.max(
            1,
            Math.floor(capacity.nativeProcesses) - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.nativeProcesses,
        ),
        ioWeight: Math.max(1, Math.floor(capacity.ioWeight) - MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.ioWeight),
    };
}

let mainJobBrokerConfigured = false;

export function configureMainJobBroker(profile: IHostResourceProfileSnapshot) {
    mainJobBroker.reconfigureCapacity(resolveMainJobBrokerCapacity(profile));
    mainJobBrokerConfigured = true;
}

/**
 * The main broker once the host profile has sized it. Worker threads and
 * utility processes never configure their copy: the work they run was
 * admitted by the lease the main process holds for it.
 */
export function getConfiguredMainJobBroker() {
    return mainJobBrokerConfigured ? mainJobBroker : null;
}

export const mainJobBroker = new JobBroker(MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES, {
    maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    readSystemMemoryInfo,
});
