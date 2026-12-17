import { BrowserWorkerClientLifecycle, BrowserWorkerResetError } from '@app/platform/browser-api/browserWorkerClientLifecycle';
import {
    DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES,
    rendererHeavyWorkClient,
    type IRendererHeavyWorkHold,
    type RendererHeavyWorkClient,
} from '@app/platform/browser-api/rendererHeavyWork';
import {
    detectBrowserEngine,
    isMobileBrowserUserAgent,
    readNavigatorBrowserMemoryEnvironment,
    type IBrowserMemoryEnvironment,
} from '@app/utils/browserEngine';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { HOST_TIER_LOW_CPU_MAX } from '@contracts/hostResourceProfile';
import type { TRendererHeavyWorkload } from '@contracts/systemPlatformFeature';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';

/** Lanes admitted by resident bytes, including parked WebAssembly memory or compiled modules. */
export type TBrowserWeightedWorkerCategory = 'ocr' | 'qpdf' | 'pdf-image-combine' | 'djvu' | 'panel-prewarm';
export type TBrowserHeavyWorkerCategory = 'ocr-preprocess' | 'scan-cleanup' | 'search' | 'page-ops' | TBrowserWeightedWorkerCategory;
export type TBrowserHeavyWorkerPriority = 'interactive' | 'batch';

export type TBrowserWorkerCategoryLimit = number | (() => number | undefined);

export interface IBrowserWorkerAdmissionOptions {
    category: TBrowserHeavyWorkerCategory;
    priority?: TBrowserHeavyWorkerPriority;
    /** Optional per-category concurrency ceiling matching a pool's local worker cap so queued requests never hoard aggregate slots. */
    categoryLimit?: TBrowserWorkerCategoryLimit;
    signal?: AbortSignal | undefined;
    createAbortError?: () => Error;
}

export interface IBrowserWeightedLaneRequest extends Omit<IBrowserWorkerAdmissionOptions, 'category'> {
    category: TBrowserWeightedWorkerCategory;
    /** Resident bytes the operation may reach. A batch estimate is clamped to the batch ceiling. */
    estimateBytes: number;
    /** The lane's parked lease, reactivated in place: only growth above its bytes is new. */
    resume?: IBrowserWeightedLaneLease | undefined;
}

export type TBrowserWeightedLaneState = 'active' | 'parked' | 'released';

/**
 * One worker lane's resident memory as the aggregate owner charges it. An
 * active lane holds a slot and its estimate (or more, once it reports more);
 * a parked lane holds only the bytes it keeps between operations. The lane's
 * owner releases it when the worker ends.
 */
export interface IBrowserWeightedLaneLease {
    readonly category: TBrowserWeightedWorkerCategory;
    readonly state: TBrowserWeightedLaneState;
    readonly residentBytes: number;
    /** Whether a queued resume holds this parked lane; pressure eviction leaves it alone. */
    readonly pinned: boolean;
    /** Charges reported capacity above the active estimate in full. */
    report(bytes: number): void;
    /** Updates a parked lane's resident charge when ephemeral retained buffers are released or reclaimed. */
    updateParked?(bytes: number): void;
    /**
     * Frees the slot and keeps `bytes` charged, in one step. `reclaim` ends the
     * idle worker under memory pressure; a lane without one, such as an open
     * document, is never evicted unasked.
     */
    park(bytes: number, reclaim?: () => void): void;
    release(): void;
}

export interface IBrowserWorkerAdmissionSnapshot {
    active: number;
    activeByCategory: Readonly<Record<TBrowserHeavyWorkerCategory, number>>;
    queuedInteractive: number;
    queuedBatch: number;
    limit: number;
    residentBudgetBytes: number;
    activeResidentBytes: number;
    parkedResidentBytes: number;
    parkedLanes: number;
}

const MIB = 1024 * 1024;
/** Resident memory each aggregate slot stands for; the interactive reserve keeps one such unit. */
export const BROWSER_WEIGHTED_LANE_UNIT_BYTES = 256 * MIB;
/** The least a parked lane is charged: runtime and compiled-module overhead the heap sample does not show. */
export const BROWSER_PARKED_LANE_FLOOR_BYTES = 64 * MIB;

const MIN_AGGREGATE_HEAVY_WORKERS = 2;
const MODEST_AGGREGATE_HEAVY_WORKERS = 3;
const MAX_AGGREGATE_HEAVY_WORKERS_WEBKIT = 6;
const MAX_AGGREGATE_HEAVY_WORKERS_DESKTOP = 8;

/**
 * Computes the aggregate concurrent heavy-worker ceiling shared across browser
 * OCR, Scan Cleanup, Search, and PageOps pools.
 *
 * - Severely constrained devices (`lowMemory` / low performance mode,
 *   `deviceMemory <= 2`, or `<= 2` cores) stay at 2 (1 batch + 1 reserved
 *   interactive slot) so background jobs never starve interactive operations or
 *   blow past tight memory caps.
 * - Modest-memory multi-core devices (`deviceMemory <= 4` on desktop or mobile,
 *   or mobile browsers omitting `deviceMemory`, with `>= 4` cores) allow 3
 *   (2 batch + 1 interactive reserve) so lightweight parallel page lanes and
 *   raster/analyze stages can overlap within a tight 768 MiB weighted budget.
 * - High-memory mobile and desktop Chromium (`deviceMemory > 4`) and desktop
 *   Firefox (`deviceMemory === undefined`) scale up to 8 concurrent heavy
 *   workers on high-core hosts; desktop WebKit caps at 6.
 */
export function resolveBrowserHeavyWorkerLimit(environment?: IBrowserMemoryEnvironment & { lowMemory?: boolean }): number {
    const nav = environment ? undefined : readNavigatorBrowserMemoryEnvironment();
    const userAgent = environment?.userAgent ?? nav?.userAgent;
    const maxTouchPoints = environment?.maxTouchPoints ?? nav?.maxTouchPoints ?? 0;
    const mobile =
        environment?.mobile ??
        (environment?.userAgent !== undefined ? isMobileBrowserUserAgent(userAgent, maxTouchPoints) : (nav?.mobile ?? false));
    const deviceMemory = environment && 'deviceMemory' in environment ? environment.deviceMemory : nav?.deviceMemory;
    const cores = environment && 'hardwareConcurrency' in environment ? environment.hardwareConcurrency : nav?.hardwareConcurrency;
    const profile = environment ? undefined : getPerformanceProfile();
    const explicitLowMode = environment ? environment.lowMemory === true : profile?.performanceMode === 'low';
    const hasPositiveDeviceMemory = typeof deviceMemory === 'number' && Number.isFinite(deviceMemory) && deviceMemory > 0;
    const hasExplicitHighDeviceMemory = hasPositiveDeviceMemory && deviceMemory > 4;
    const hasVeryLowDeviceMemory = hasPositiveDeviceMemory && deviceMemory <= 2;
    const hasModestDeviceMemory = hasPositiveDeviceMemory && deviceMemory > 2 && deviceMemory <= 4;
    const normalizedCores = typeof cores === 'number' && Number.isFinite(cores) && cores > 0 ? Math.floor(cores) : 4;

    if (explicitLowMode || hasVeryLowDeviceMemory || normalizedCores <= HOST_TIER_LOW_CPU_MAX) {
        return MIN_AGGREGATE_HEAVY_WORKERS;
    }
    if (hasModestDeviceMemory || (mobile && !hasExplicitHighDeviceMemory)) {
        return normalizedCores >= 4 ? MODEST_AGGREGATE_HEAVY_WORKERS : MIN_AGGREGATE_HEAVY_WORKERS;
    }
    const engine = detectBrowserEngine(userAgent);
    const ceiling =
        engine === 'webkit'
            ? MAX_AGGREGATE_HEAVY_WORKERS_WEBKIT
            : engine === 'firefox' || hasExplicitHighDeviceMemory
              ? MAX_AGGREGATE_HEAVY_WORKERS_DESKTOP
              : MAX_AGGREGATE_HEAVY_WORKERS_WEBKIT;
    return Math.max(MIN_AGGREGATE_HEAVY_WORKERS, Math.min(ceiling, normalizedCores - 1));
}

function defaultAbortError(signal?: AbortSignal) {
    if (signal?.reason instanceof Error) {
        return signal.reason;
    }
    return new DOMException('Browser worker request was canceled', 'AbortError');
}

function categoryToRendererHeavyWorkload(category: TBrowserHeavyWorkerCategory): TRendererHeavyWorkload {
    if (category === 'scan-cleanup') {
        return 'scan-cleanup-preview';
    }
    if (category === 'djvu') {
        return 'djvu-decode';
    }
    return 'renderer-heavy';
}

export interface IBrowserHeavyWorkerAdmissionConfig {
    desktopLease?: RendererHeavyWorkClient | null;
}

interface IWeightedLane {
    lease: IBrowserWeightedLaneLease;
    category: TBrowserWeightedWorkerCategory;
    state: TBrowserWeightedLaneState;
    bytes: number;
    reclaim: (() => void) | undefined;
    pinnedBy: number;
    quarantined?: true;
    activeDesktopHold?: IRendererHeavyWorkHold | null;
}

interface IWeightedDemand {
    estimateBytes: number;
    resume: IWeightedLane | undefined;
    desktopHold?: IRendererHeavyWorkHold | null;
    /** Set when the queue grants the demand, with what a stale grant restores. */
    grant?: { lane: IWeightedLane; carried: number; reclaim: (() => void) | undefined };
}

interface IQueuedWaiter {
    category: TBrowserHeavyWorkerCategory;
    priority: TBrowserHeavyWorkerPriority;
    categoryLimit: TBrowserWorkerCategoryLimit | undefined;
    signal: AbortSignal | undefined;
    createAbortError: (() => Error) | undefined;
    desktopHold?: IRendererHeavyWorkHold | null;
    weighted?: IWeightedDemand;
    /** Takes the claimed slot; a weighted waiter's lane was charged in the same step. */
    admit: (release: () => void) => void;
    reject: (error: Error) => void;
    cleanup: () => void;
}

/**
 * Shared lightweight aggregate admission owner for heavy browser Web Workers
 * (OCR, Scan Cleanup, Search, PageOps). Preserves synchronous zero-overhead
 * fast-path entry when capacity is free, prioritizes interactive operations
 * over batch work, reserves one slot for interactive requests when `limit > 1`,
 * and supports immediate queue eviction on `AbortSignal`.
 */
export class BrowserHeavyWorkerAdmission {
    private activeCount = 0;
    private readonly activeByCategory: Record<TBrowserHeavyWorkerCategory, number> = {
        ocr: 0,
        'ocr-preprocess': 0,
        'scan-cleanup': 0,
        search: 0,
        'page-ops': 0,
        qpdf: 0,
        'pdf-image-combine': 0,
        djvu: 0,
        'panel-prewarm': 0,
    };
    private readonly interactiveQueue: IQueuedWaiter[] = [];
    private readonly batchQueue: IQueuedWaiter[] = [];
    private readonly lifecycle = new BrowserWorkerClientLifecycle();
    private resetGeneration = 0;
    private activeResidentBytes = 0;
    private parkedResidentBytes = 0;
    private activeWeightedLanes = 0;
    // Parked lanes in the order they parked, oldest first.
    private readonly parkedLanes = new Set<IWeightedLane>();
    private draining = false;
    private drainRequested = false;
    private readonly weightedLanes = new WeakMap<IBrowserWeightedLaneLease, IWeightedLane>();
    private panelPrewarm: IWeightedLane | undefined;
    private readonly desktopLease: RendererHeavyWorkClient | null;
    private readonly resolveLimit: () => number;

    public constructor(resolveLimit: () => number = () => resolveBrowserHeavyWorkerLimit(), config?: IBrowserHeavyWorkerAdmissionConfig) {
        this.resolveLimit = resolveLimit;
        this.desktopLease = config?.desktopLease ?? null;
    }

    private isDesktopLeaseEnabled(): boolean {
        return this.desktopLease !== null && this.desktopLease.isEnabled();
    }

    private syncLifecycle() {
        if (this.activeCount > 0 || this.interactiveQueue.length > 0 || this.batchQueue.length > 0) {
            this.lifecycle.register(() => this.resetQueued());
        } else {
            this.lifecycle.clear();
        }
    }

    private resetQueued() {
        this.resetGeneration += 1;
        const queued = [...this.interactiveQueue.splice(0), ...this.batchQueue.splice(0)];
        this.syncLifecycle();
        const error = new BrowserWorkerResetError();
        for (const waiter of queued) {
            waiter.cleanup();
            const hold = waiter.desktopHold;
            waiter.desktopHold = null;
            if (waiter.weighted) {
                waiter.weighted.desktopHold = null;
            }
            if (hold) {
                void hold.release();
            }
            waiter.reject(error);
        }
    }

    private currentLimit() {
        if (this.isDesktopLeaseEnabled()) {
            return 1;
        }
        return Math.max(1, Math.floor(this.resolveLimit()));
    }

    private resolveCategoryLimit(categoryLimit: TBrowserWorkerCategoryLimit | undefined): number | undefined {
        const value = typeof categoryLimit === 'function' ? categoryLimit() : categoryLimit;
        if (value === undefined || !Number.isFinite(value)) {
            return undefined;
        }
        return Math.max(0, Math.floor(value));
    }

    private hasAdmittableInteractiveWaiter(limit: number): boolean {
        return this.interactiveQueue.some((waiter) => !waiter.signal?.aborted && this.canAdmitWaiter(waiter, limit));
    }

    private canAdmitWaiter(waiter: Pick<IQueuedWaiter, 'category' | 'priority' | 'categoryLimit' | 'weighted'>, limit: number) {
        return (
            this.canAdmit(waiter.category, waiter.priority, limit, waiter.categoryLimit) &&
            (waiter.weighted === undefined || this.fitsResident(waiter.weighted, waiter.priority, limit))
        );
    }

    private residentBudget(limit: number) {
        if (this.isDesktopLeaseEnabled()) {
            return DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES;
        }
        return BROWSER_WEIGHTED_LANE_UNIT_BYTES * limit;
    }

    private residentCeiling(priority: TBrowserHeavyWorkerPriority, limit: number) {
        const budget = this.residentBudget(limit);
        return priority === 'interactive' || limit <= 1 ? budget : budget - BROWSER_WEIGHTED_LANE_UNIT_BYTES;
    }

    /** Bytes the demand adds: growth above what a parked lane it resumes already holds. */
    private residentDelta(demand: IWeightedDemand, priority: TBrowserHeavyWorkerPriority, limit: number) {
        const estimate =
            priority === 'batch' ? Math.min(demand.estimateBytes, this.residentCeiling(priority, limit)) : demand.estimateBytes;
        const resume = demand.resume?.state === 'parked' && !demand.resume.quarantined ? demand.resume : undefined;
        const carried = resume?.bytes ?? 0;
        return { estimate, resume, carried, delta: Math.max(0, estimate - carried) };
    }

    private hasReclaimableParkedLane(except?: IWeightedLane) {
        for (const lane of this.parkedLanes) {
            if (lane !== except && lane.reclaim !== undefined && lane.pinnedBy === 0) {
                return true;
            }
        }
        return false;
    }

    private fitsResident(demand: IWeightedDemand, priority: TBrowserHeavyWorkerPriority, limit: number) {
        const { estimate, carried, delta } = this.residentDelta(demand, priority, limit);
        if (this.activeResidentBytes + this.parkedResidentBytes + delta <= this.residentCeiling(priority, limit)) {
            return true;
        }
        // Oversized interactive work runs alone after reclaiming idle lanes.
        // An open document can use that same exception if it grew past the budget.
        const budget = this.residentBudget(limit);
        const oversized = estimate > budget || (carried > budget && demand.resume?.reclaim === undefined);
        return priority === 'interactive' && oversized && this.activeWeightedLanes === 0 && !this.hasReclaimableParkedLane(demand.resume);
    }

    private canAdmit(
        category: TBrowserHeavyWorkerCategory,
        priority: TBrowserHeavyWorkerPriority,
        limit: number,
        categoryLimit?: TBrowserWorkerCategoryLimit,
    ): boolean {
        const resolvedCategoryLimit = this.resolveCategoryLimit(categoryLimit);
        if (resolvedCategoryLimit !== undefined && this.activeByCategory[category] >= resolvedCategoryLimit) {
            return false;
        }
        if (priority === 'interactive') {
            return this.activeCount < limit;
        }
        const interactiveReserve = limit > 1 ? 1 : 0;
        return !this.hasAdmittableInteractiveWaiter(limit) && this.activeCount < Math.max(1, limit - interactiveReserve);
    }

    private claimSlot(category: TBrowserHeavyWorkerCategory, desktopHold: IRendererHeavyWorkHold | null = null): () => void {
        this.activeCount += 1;
        this.activeByCategory[category] += 1;
        this.syncLifecycle();
        let released = false;
        let hold = desktopHold;
        return () => {
            if (released) {
                return;
            }
            released = true;
            this.activeCount = Math.max(0, this.activeCount - 1);
            this.activeByCategory[category] = Math.max(0, this.activeByCategory[category] - 1);
            this.drainQueues();
            const activeHold = hold;
            hold = null;
            if (activeHold) {
                void activeHold.release();
            }
        };
    }

    /** Whether a waiter is held back by resident bytes alone, so ending an idle lane could admit it. */
    private drainQueue(queue: IQueuedWaiter[], limit: number) {
        let shortOfMemory = false;
        let index = 0;
        while (index < queue.length) {
            const waiter = queue[index]!;
            if (!this.canAdmitWaiter(waiter, limit)) {
                shortOfMemory ||=
                    waiter.weighted !== undefined &&
                    !waiter.signal?.aborted &&
                    this.canAdmit(waiter.category, waiter.priority, limit, waiter.categoryLimit);
                index += 1;
                continue;
            }
            queue.splice(index, 1);
            waiter.cleanup();
            if (waiter.signal?.aborted) {
                const hold = waiter.desktopHold;
                waiter.desktopHold = null;
                if (waiter.weighted) {
                    waiter.weighted.desktopHold = null;
                }
                if (hold) {
                    void hold.release();
                }
                waiter.reject(waiter.createAbortError ? waiter.createAbortError() : defaultAbortError(waiter.signal));
                continue;
            }
            if (waiter.weighted !== undefined) {
                // The lane owns its slot and gives it back when it parks or ends.
                waiter.desktopHold = null;
                this.grantLane(waiter.weighted, waiter.category as TBrowserWeightedWorkerCategory, waiter.priority);
                waiter.admit(() => {});
                continue;
            }
            const hold = waiter.desktopHold ?? null;
            waiter.desktopHold = null;
            waiter.admit(this.claimSlot(waiter.category, hold));
        }
        return shortOfMemory;
    }

    private drainQueues() {
        // A lane released by a reclaimer or a waiter's continuation asks for
        // one more pass instead of draining inside this one.
        if (this.draining) {
            this.drainRequested = true;
            return;
        }
        this.draining = true;
        try {
            do {
                this.drainRequested = false;
                const limit = this.currentLimit();
                const interactiveShort = this.drainQueue(this.interactiveQueue, limit);
                const batchShort = this.drainQueue(this.batchQueue, limit);
                const shortOfMemory = interactiveShort || batchShort;
                if (shortOfMemory && this.reclaimOldestParkedLane()) {
                    this.drainRequested = true;
                }
            } while (this.drainRequested);
        } finally {
            this.draining = false;
        }
        this.syncLifecycle();
    }

    /** Asks the oldest idle, unpinned lane's owner to end it; each parked stay is asked once. */
    private reclaimOldestParkedLane() {
        if (this.panelPrewarm?.state === 'parked' && this.reclaimPanelPrewarm()) {
            return true;
        }
        for (const lane of this.parkedLanes) {
            const reclaim = lane.reclaim;
            if (reclaim === undefined || lane.pinnedBy > 0) {
                continue;
            }
            lane.reclaim = undefined;
            try {
                reclaim();
            } catch {
                // Missing exit proof keeps the charge, even if the client starts a replacement later.
                lane.quarantined = true;
            }
            return true;
        }
        return false;
    }

    private createWeightedLane(category: TBrowserWeightedWorkerCategory): IWeightedLane {
        const lease: IBrowserWeightedLaneLease = {
            category,
            get state() {
                return lane.state;
            },
            get residentBytes() {
                return lane.state === 'released' ? 0 : lane.bytes;
            },
            get pinned() {
                return lane.pinnedBy > 0;
            },
            report: (bytes) => this.reportLane(lane, bytes),
            updateParked: (bytes) => this.updateParkedLane(lane, bytes),
            park: (bytes, reclaim) => this.parkLane(lane, bytes, reclaim),
            release: () => this.releaseLane(lane),
        };
        const lane: IWeightedLane = {
            lease,
            category,
            state: 'released',
            bytes: 0,
            reclaim: undefined,
            pinnedBy: 0,
        };
        this.weightedLanes.set(lease, lane);
        return lane;
    }

    /** Charges `lane` as active, from parked or fresh, in the step that claimed its slot. */
    private activateLane(lane: IWeightedLane, bytes: number) {
        if (lane.state === 'parked') {
            this.parkedResidentBytes -= lane.bytes;
            this.parkedLanes.delete(lane);
        }
        lane.state = 'active';
        lane.bytes = bytes;
        lane.reclaim = undefined;
        this.activeResidentBytes += bytes;
        this.activeWeightedLanes += 1;
    }

    /** Ends the lane's active charge and slot without draining; returns any desktop hold to release after drain. */
    private deactivateLane(lane: IWeightedLane): IRendererHeavyWorkHold | null {
        this.activeResidentBytes -= lane.bytes;
        this.activeWeightedLanes -= 1;
        this.activeCount = Math.max(0, this.activeCount - 1);
        this.activeByCategory[lane.category] = Math.max(0, this.activeByCategory[lane.category] - 1);
        const hold = lane.activeDesktopHold ?? null;
        lane.activeDesktopHold = null;
        return hold;
    }

    private reportLane(lane: IWeightedLane, bytes: number) {
        if (lane.state !== 'active' || !Number.isFinite(bytes) || bytes <= lane.bytes) {
            return;
        }
        this.activeResidentBytes += bytes - lane.bytes;
        lane.bytes = bytes;
        if (this.panelPrewarm && this.activeResidentBytes + this.parkedResidentBytes > this.residentCeiling('batch', this.currentLimit())) {
            this.reclaimPanelPrewarm();
        }
    }

    private updateParkedLane(lane: IWeightedLane, bytes: number) {
        if (lane.state !== 'parked' || !Number.isFinite(bytes)) {
            return;
        }
        const nextBytes = Math.max(0, bytes);
        if (nextBytes === lane.bytes) {
            return;
        }
        const previousBytes = lane.bytes;
        this.parkedResidentBytes += nextBytes - previousBytes;
        lane.bytes = nextBytes;
        if (nextBytes < previousBytes) {
            this.drainQueues();
        } else if (
            this.panelPrewarm &&
            this.activeResidentBytes + this.parkedResidentBytes > this.residentCeiling('batch', this.currentLimit())
        ) {
            this.reclaimPanelPrewarm();
        }
    }

    private parkLane(lane: IWeightedLane, bytes: number, reclaim: (() => void) | undefined) {
        if (lane.state !== 'active') {
            return;
        }
        const parkedBytes = Number.isFinite(bytes) && bytes > 0 ? bytes : 0;
        const hold = this.deactivateLane(lane);
        lane.state = 'parked';
        lane.bytes = parkedBytes;
        lane.reclaim = reclaim;
        this.parkedResidentBytes += parkedBytes;
        this.parkedLanes.add(lane);
        this.drainQueues();
        if (hold) {
            void hold.release();
        }
    }

    private releaseLane(lane: IWeightedLane) {
        if (lane.state === 'released') {
            return;
        }
        let hold: IRendererHeavyWorkHold | null = null;
        if (lane.state === 'active') {
            hold = this.deactivateLane(lane);
        } else {
            this.parkedResidentBytes -= lane.bytes;
            this.parkedLanes.delete(lane);
        }
        lane.state = 'released';
        lane.bytes = 0;
        lane.reclaim = undefined;
        if (this.panelPrewarm === lane) {
            this.panelPrewarm = undefined;
        }
        this.drainQueues();
        if (hold) {
            void hold.release();
        }
    }

    /**
     * Claims a slot for a weighted lane, reactivating `resume` in place when
     * it is still parked or starting a fresh lane otherwise. The lane's slot
     * and its bytes are charged in one step; the lane gives both back when it
     * parks or is released.
     */
    private grantLane(demand: IWeightedDemand, category: TBrowserWeightedWorkerCategory, priority: TBrowserHeavyWorkerPriority) {
        const { estimate, resume, carried } = this.residentDelta(demand, priority, this.currentLimit());
        const lane = resume ?? this.createWeightedLane(category);
        demand.grant = { lane, carried, reclaim: lane.reclaim };
        this.activeCount += 1;
        this.activeByCategory[category] += 1;
        this.activateLane(lane, Math.max(estimate, carried));
        lane.activeDesktopHold = demand.desktopHold ?? null;
        demand.desktopHold = null;
        this.syncLifecycle();
        return lane;
    }

    /** Re-evaluates queued waiters when an external pool budget (such as threaded WASM) frees room. */
    public wake() {
        this.drainQueues();
    }

    /** Uses only spare batch capacity, with no waiting or eviction to make room. */
    public tryAcquirePanelPrewarm(reclaim: () => void): IBrowserWeightedLaneLease | null {
        const limit = this.currentLimit();
        const demand: IWeightedDemand = { estimateBytes: BROWSER_PARKED_LANE_FLOOR_BYTES, resume: undefined };
        if (
            this.panelPrewarm ||
            limit <= 1 ||
            this.interactiveQueue.length > 0 ||
            this.batchQueue.length > 0 ||
            !this.canAdmitWaiter({ category: 'panel-prewarm', priority: 'batch', categoryLimit: undefined, weighted: demand }, limit)
        ) {
            return null;
        }
        const lane = this.grantLane(demand, 'panel-prewarm', 'batch');
        lane.reclaim = reclaim;
        this.panelPrewarm = lane;
        return lane.lease;
    }

    private yieldActivePanelPrewarm() {
        if (this.panelPrewarm?.state === 'active') {
            this.reclaimPanelPrewarm();
        }
    }

    private reclaimPanelPrewarm() {
        const lane = this.panelPrewarm;
        if (!lane?.reclaim) {
            return false;
        }
        const reclaim = lane.reclaim;
        lane.reclaim = undefined;
        reclaim();
        return true;
    }

    /** Synchronously acquires a slot when immediately available, or returns `null` when queued admission is needed. */
    public tryAcquire(
        category: TBrowserHeavyWorkerCategory,
        priority: TBrowserHeavyWorkerPriority = 'interactive',
        categoryLimit?: TBrowserWorkerCategoryLimit,
    ): (() => void) | null {
        if (this.isDesktopLeaseEnabled()) {
            const hold = this.desktopLease!.tryAcquireSync(categoryToRendererHeavyWorkload(category));
            if (hold === null) {
                return null;
            }
            this.yieldActivePanelPrewarm();
            const limit = this.currentLimit();
            if (!this.canAdmit(category, priority, limit, categoryLimit)) {
                void hold.release();
                return null;
            }
            return this.claimSlot(category, hold);
        }
        this.yieldActivePanelPrewarm();
        const limit = this.currentLimit();
        if (!this.canAdmit(category, priority, limit, categoryLimit)) {
            return null;
        }
        return this.claimSlot(category);
    }

    private enqueueSlotWaiter(options: IBrowserWorkerAdmissionOptions, desktopHold: IRendererHeavyWorkHold | null): Promise<() => void> {
        const { category, priority = 'interactive', categoryLimit, signal, createAbortError } = options;
        const queue = priority === 'interactive' ? this.interactiveQueue : this.batchQueue;
        return new Promise<() => void>((resolve, reject) => {
            const waiter: IQueuedWaiter = {
                category,
                priority,
                categoryLimit,
                signal,
                createAbortError,
                desktopHold,
                admit: resolve,
                reject,
                cleanup: () => {
                    signal?.removeEventListener('abort', onAbort);
                },
            };
            const onAbort = () => {
                const index = queue.indexOf(waiter);
                if (index >= 0) {
                    queue.splice(index, 1);
                }
                waiter.cleanup();
                const hold = waiter.desktopHold;
                waiter.desktopHold = null;
                this.syncLifecycle();
                if (hold) {
                    void hold.release();
                }
                reject(createAbortError ? createAbortError() : defaultAbortError(signal));
                this.drainQueues();
            };
            queue.push(waiter);
            this.syncLifecycle();
            signal?.addEventListener('abort', onAbort, { once: true });
        });
    }

    public acquire(options: IBrowserWorkerAdmissionOptions): Promise<() => void> {
        const { category, priority = 'interactive', categoryLimit, signal, createAbortError } = options;
        if (signal?.aborted) {
            return Promise.reject(createAbortError ? createAbortError() : defaultAbortError(signal));
        }
        const immediate = this.tryAcquire(category, priority, categoryLimit);
        if (immediate !== null) {
            return Promise.resolve(immediate);
        }
        if (this.isDesktopLeaseEnabled()) {
            return this.desktopLease!.acquire(categoryToRendererHeavyWorkload(category), { signal, createAbortError }).then(
                (desktopHold) => {
                    if (signal?.aborted) {
                        void desktopHold.release();
                        throw createAbortError ? createAbortError() : defaultAbortError(signal);
                    }
                    this.yieldActivePanelPrewarm();
                    const limit = this.currentLimit();
                    if (this.canAdmit(category, priority, limit, categoryLimit)) {
                        return this.claimSlot(category, desktopHold);
                    }
                    return this.enqueueSlotWaiter(options, desktopHold);
                },
            );
        }
        return this.enqueueSlotWaiter(options, null);
    }

    /**
     * Runs `task` with an explicit `release` callback (for callers that defer slot release
     * across warm-cancel worker draining) while guarding queued grants against page resets
     * (`pagehide`/persisted `pageshow`) and aborts in the microtask dispatch window.
     */
    public runDeferred<TResult>(
        options: IBrowserWorkerAdmissionOptions,
        task: (release: () => void) => Promise<TResult>,
    ): Promise<TResult> {
        const { category, priority = 'interactive', categoryLimit, signal, createAbortError } = options;
        if (signal?.aborted) {
            return Promise.reject(createAbortError ? createAbortError() : defaultAbortError(signal));
        }
        const immediateRelease = this.tryAcquire(category, priority, categoryLimit);
        if (immediateRelease !== null) {
            try {
                return task(immediateRelease);
            } catch (error) {
                immediateRelease();
                return Promise.reject(error);
            }
        }
        const enqueueGeneration = this.resetGeneration;
        return this.acquire(options).then((release) => {
            if (this.resetGeneration !== enqueueGeneration) {
                release();
                throw new BrowserWorkerResetError();
            }
            if (signal?.aborted) {
                release();
                throw createAbortError ? createAbortError() : defaultAbortError(signal);
            }
            try {
                return task(release);
            } catch (error) {
                release();
                throw error;
            }
        });
    }

    private readResume(request: IBrowserWeightedLaneRequest) {
        if (request.resume === undefined) {
            return undefined;
        }
        const resume = this.weightedLanes.get(request.resume);
        if (resume === undefined || resume.category !== request.category || resume.state === 'active') {
            throw new TypeError('Only a parked or released lane of this admission and category can resume');
        }
        return resume.state === 'parked' && !resume.quarantined ? resume : undefined;
    }

    /**
     * Grants a weighted lane synchronously when it fits now, or returns `null`
     * when queued admission is needed, so a free lane starts its worker in the
     * caller's turn.
     */
    public tryAcquireLane(request: IBrowserWeightedLaneRequest): IBrowserWeightedLaneLease | null {
        const { category, priority = 'interactive', categoryLimit, signal, createAbortError, estimateBytes } = request;
        if (signal?.aborted) {
            throw createAbortError ? createAbortError() : defaultAbortError(signal);
        }
        if (!Number.isFinite(estimateBytes) || estimateBytes < 0) {
            throw new RangeError('A weighted lane estimate must be a non-negative finite number of bytes');
        }
        const resume = this.readResume(request);
        if (this.isDesktopLeaseEnabled()) {
            const hold = this.desktopLease!.tryAcquireSync(categoryToRendererHeavyWorkload(category));
            if (hold === null) {
                return null;
            }
            const demand: IWeightedDemand = { estimateBytes, resume, desktopHold: hold };
            this.yieldActivePanelPrewarm();
            if (!this.canAdmitWaiter({ category, priority, categoryLimit, weighted: demand }, this.currentLimit())) {
                void hold.release();
                return null;
            }
            return this.grantLane(demand, category, priority).lease;
        }
        const demand: IWeightedDemand = { estimateBytes, resume };
        this.yieldActivePanelPrewarm();
        if (!this.canAdmitWaiter({ category, priority, categoryLimit, weighted: demand }, this.currentLimit())) {
            return null;
        }
        return this.grantLane(demand, category, priority).lease;
    }

    private enqueueLaneWaiter(
        request: IBrowserWeightedLaneRequest,
        desktopHold: IRendererHeavyWorkHold | null,
    ): Promise<IBrowserWeightedLaneLease> {
        const { category, priority = 'interactive', categoryLimit, signal, createAbortError, estimateBytes } = request;
        const abortError = () => (createAbortError ? createAbortError() : defaultAbortError(signal));
        let resume: IWeightedLane | undefined;
        try {
            resume = this.readResume(request);
        } catch (error) {
            if (desktopHold) {
                void desktopHold.release();
            }
            return Promise.reject(error);
        }
        const demand: IWeightedDemand = { estimateBytes, resume, desktopHold };
        this.yieldActivePanelPrewarm();
        if (this.canAdmitWaiter({ category, priority, categoryLimit, weighted: demand }, this.currentLimit())) {
            return Promise.resolve(this.grantLane(demand, category, priority).lease);
        }
        const enqueueGeneration = this.resetGeneration;
        const queue = priority === 'interactive' ? this.interactiveQueue : this.batchQueue;
        return new Promise<void>((resolve, reject) => {
            let pinned = demand.resume;
            // A disposable lane that cannot fit even by itself has to end before this request can start cold.
            if (pinned?.reclaim !== undefined && pinned.bytes > this.residentCeiling(priority, this.currentLimit())) {
                pinned = undefined;
            }
            if (pinned) {
                pinned.pinnedBy += 1;
            }
            const waiter: IQueuedWaiter = {
                category,
                priority,
                categoryLimit,
                signal,
                createAbortError,
                desktopHold,
                weighted: demand,
                admit: () => resolve(),
                reject,
                cleanup: () => {
                    if (pinned) {
                        pinned.pinnedBy -= 1;
                        pinned = undefined;
                    }
                    signal?.removeEventListener('abort', onAbort);
                },
            };
            const onAbort = () => {
                const index = queue.indexOf(waiter);
                if (index >= 0) {
                    queue.splice(index, 1);
                }
                waiter.cleanup();
                const hold = waiter.desktopHold;
                waiter.desktopHold = null;
                demand.desktopHold = null;
                this.syncLifecycle();
                if (hold) {
                    void hold.release();
                }
                reject(abortError());
                this.drainQueues();
            };
            queue.push(waiter);
            this.syncLifecycle();
            signal?.addEventListener('abort', onAbort, { once: true });
            // Memory pressure may be relieved by ending an idle lane.
            this.drainQueues();
        }).then(() => {
            const grant = demand.grant!;
            if (this.resetGeneration !== enqueueGeneration || signal?.aborted) {
                if (grant.lane === demand.resume && grant.carried > 0) {
                    this.parkLane(grant.lane, grant.carried, grant.reclaim);
                } else {
                    this.releaseLane(grant.lane);
                }
                throw this.resetGeneration !== enqueueGeneration ? new BrowserWorkerResetError() : abortError();
            }
            return grant.lane.lease;
        });
    }

    /**
     * Admits one operation of a weighted lane: a slot shared with every other
     * heavy worker, and resident bytes within the aggregate budget (the
     * interactive reserve keeps one unit free of batch work). Reactivating a
     * parked `resume` asks only for growth above what it holds, and while it
     * waits the parked lane stays charged and pinned. Admission runs before
     * the caller copies input or starts a worker; a grant that arrives after
     * an abort or page reset is given back.
     */
    public acquireLane(request: IBrowserWeightedLaneRequest): Promise<IBrowserWeightedLaneLease> {
        let immediate: IBrowserWeightedLaneLease | null;
        try {
            immediate = this.tryAcquireLane(request);
        } catch (error) {
            return Promise.reject(error);
        }
        if (immediate !== null) {
            return Promise.resolve(immediate);
        }
        if (this.isDesktopLeaseEnabled()) {
            const { category, signal, createAbortError } = request;
            return this.desktopLease!.acquire(categoryToRendererHeavyWorkload(category), { signal, createAbortError }).then(
                (desktopHold) => {
                    if (signal?.aborted) {
                        void desktopHold.release();
                        throw createAbortError ? createAbortError() : defaultAbortError(signal);
                    }
                    return this.enqueueLaneWaiter(request, desktopHold);
                },
            );
        }
        return this.enqueueLaneWaiter(request, null);
    }

    public run<TResult>(options: IBrowserWorkerAdmissionOptions, task: () => Promise<TResult>): Promise<TResult> {
        return this.runDeferred(options, (release) => task().finally(release));
    }

    public snapshot(): IBrowserWorkerAdmissionSnapshot {
        return {
            active: this.activeCount,
            activeByCategory: { ...this.activeByCategory },
            queuedInteractive: this.interactiveQueue.length,
            queuedBatch: this.batchQueue.length,
            limit: this.currentLimit(),
            residentBudgetBytes: this.residentBudget(this.currentLimit()),
            activeResidentBytes: this.activeResidentBytes,
            parkedResidentBytes: this.parkedResidentBytes,
            parkedLanes: this.parkedLanes.size,
        };
    }
}

export const browserHeavyWorkerAdmission = new BrowserHeavyWorkerAdmission(() => resolveBrowserHeavyWorkerLimit(), {
    desktopLease: rendererHeavyWorkClient,
});

export interface IBrowserWorkerLaneMemoryOptions {
    category: TBrowserWeightedWorkerCategory;
    /** Ends the lane's idle worker under memory pressure; omit to keep the lane (such as an open document) pinned. */
    reclaim?: () => void;
    admission?: BrowserHeavyWorkerAdmission;
}

/**
 * The resident memory of one worker lane across its worker's life. A parked
 * lane is charged the most the worker's linear memory reached since it
 * started, never less than `BROWSER_PARKED_LANE_FLOOR_BYTES`: a dropped
 * WebAssembly instance gives no proof its memory was reclaimed, so only the
 * worker's termination ends the charge.
 */
export class BrowserWorkerLaneMemory {
    private lease: IBrowserWeightedLaneLease | null = null;
    private lifetimePeakBytes = 0;
    private retainedExtraBytes = 0;
    private readonly options: IBrowserWorkerLaneMemoryOptions;

    public constructor(options: IBrowserWorkerLaneMemoryOptions) {
        this.options = options;
    }

    /** Whether the lane holds a slot for an operation now. */
    public get active() {
        return this.lease?.state === 'active';
    }

    public get residentBytes() {
        return this.lease?.residentBytes ?? 0;
    }

    /**
     * Admits the next operation, resuming the parked lane in place when it
     * still has one. Returns no promise when the lane fits now, so the caller
     * starts its worker in the same turn; otherwise the promise settles on grant.
     */
    public admit(request: Omit<IBrowserWeightedLaneRequest, 'category' | 'resume'>): Promise<void> | undefined {
        if (this.active) {
            throw new Error('A worker lane runs one operation at a time');
        }
        const admission = this.options.admission ?? browserHeavyWorkerAdmission;
        const laneRequest: IBrowserWeightedLaneRequest = {
            ...request,
            category: this.options.category,
            resume: this.lease?.state === 'parked' ? this.lease : undefined,
        };
        const immediate = admission.tryAcquireLane(laneRequest);
        if (immediate !== null) {
            this.acceptLease(immediate);
            return undefined;
        }
        // A worker that ended while this waited released its parked lane, and the grant is then a fresh lane.
        return admission.acquireLane(laneRequest).then((lease) => {
            this.acceptLease(lease);
        });
    }

    private acceptLease(lease: IBrowserWeightedLaneLease) {
        if (this.lease !== lease) {
            this.lifetimePeakBytes = 0;
            this.retainedExtraBytes = 0;
        }
        this.lease = lease;
    }

    private currentTotalResidentBytes() {
        return this.lifetimePeakBytes + this.retainedExtraBytes;
    }

    /**
     * Records a reply's sample. Unknown capacity (`null`) keeps the active
     * charge as the lane's least parked charge.
     */
    public observe(sample: Pick<IWasmLinearMemorySample, 'peakLinearBytes' | 'retainedLinearBytes'> | null) {
        this.observeResidentBytes(sample === null ? null : Math.max(sample.peakLinearBytes, sample.retainedLinearBytes));
    }

    /** Includes measured private memory outside WASM when a worker retains it over its lifetime. */
    public observeResidentBytes(bytes: number | null) {
        const baseline = Math.max(0, this.residentBytes - this.retainedExtraBytes);
        this.lifetimePeakBytes = Math.max(this.lifetimePeakBytes, bytes ?? baseline);
        this.lease?.report(this.currentTotalResidentBytes());
    }

    /**
     * Tracks ephemeral worker-retained buffers (such as a canonical PNM kept
     * between passes) separately from engine lifetime peak so releasing or
     * reclaiming them lowers parked admission charges immediately.
     */
    public setRetainedExtraBytes(bytes: number) {
        const nextBytes = Number.isFinite(bytes) && bytes > 0 ? Math.ceil(bytes) : 0;
        if (nextBytes === this.retainedExtraBytes) {
            return;
        }
        this.retainedExtraBytes = nextBytes;
        if (this.lease?.state === 'active') {
            this.lease.report(this.currentTotalResidentBytes());
        } else if (this.lease?.state === 'parked') {
            this.lease.updateParked?.(Math.max(BROWSER_PARKED_LANE_FLOOR_BYTES, this.currentTotalResidentBytes()));
        }
    }

    /** Gives the slot back and keeps the lane's worker-lifetime charge, before the result reaches its caller. */
    public park() {
        if (this.lease?.state !== 'active') {
            return;
        }
        this.lease.park(Math.max(BROWSER_PARKED_LANE_FLOOR_BYTES, this.currentTotalResidentBytes()), this.options.reclaim);
    }

    /** Ends the lane's charge once its worker has ended (or never started). */
    public terminate() {
        this.lease?.release();
        this.lease = null;
        this.lifetimePeakBytes = 0;
        this.retainedExtraBytes = 0;
    }

    /** Settles a lane whose operation ended without a reply: parks a live worker, else ends the charge. */
    public settle(workerAlive: boolean) {
        if (!this.active) {
            return;
        }
        if (workerAlive) {
            this.park();
        } else {
            this.terminate();
        }
    }
}

export function runWithBrowserWorkerAdmission<TResult>(
    options: IBrowserWorkerAdmissionOptions,
    task: () => Promise<TResult>,
): Promise<TResult> {
    return browserHeavyWorkerAdmission.run(options, task);
}
