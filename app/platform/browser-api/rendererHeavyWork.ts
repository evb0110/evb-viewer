import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';
import { isAbortError } from '@contracts/isAbortError';
import type {
    IAcquireRendererHeavyWorkOptions,
    IAcquireRendererHeavyWorkRequest,
    IAcquireRendererHeavyWorkResult,
    IReleaseRendererHeavyWorkRequest,
    IRendererHeavyWorkReclaimEvent,
    TRendererHeavyWorkload,
} from '@contracts/systemPlatformFeature';

const MIB = 1024 * 1024;

/** Fixed local resident envelope matching main's coarse window broker grant. */
export const DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES = 512 * MIB;

export interface IDesktopRendererHeavyWorkBridge {
    acquireRendererHeavyWork: (
        request: IAcquireRendererHeavyWorkRequest,
        options?: IAcquireRendererHeavyWorkOptions,
    ) => Promise<IAcquireRendererHeavyWorkResult>;
    releaseRendererHeavyWork: (request: IReleaseRendererHeavyWorkRequest) => Promise<boolean>;
    onRendererHeavyWorkReclaim?: (callback: (event: IRendererHeavyWorkReclaimEvent) => void) => () => void;
}

export interface IRendererHeavyWorkHold {
    readonly isDesktopLeased: boolean;
    readonly cycleId: string | null;
    readonly leaseId: string | null;
    readonly generation: number | null;
    release(): Promise<void>;
}

export interface IRendererHeavyWorkAcquireOptions {
    signal?: AbortSignal | undefined;
    createAbortError?: (() => Error) | undefined;
}

export interface IRetainedDjvuDecoderEntry {
    terminate(): void;
}

export interface IParkedRendererHeavyWorkLease {
    readonly cycleId: string;
    readonly leaseId: string | null;
    readonly generation: number | null;
}

export interface IRendererHeavyWorkClientSnapshot {
    readonly activeHolds: number;
    readonly activeLease: IAcquireRendererHeavyWorkResult | null;
    readonly pendingAcquire: boolean;
    readonly pendingRelease: boolean;
    readonly parkedLease: IParkedRendererHeavyWorkLease | null;
    readonly retainedDjvuDecoders: number;
}

interface IWorkloadSyncState {
    tail: Promise<void>;
    pendingCount: number;
}

interface IActiveCycle {
    readonly cycleId: string;
    readonly leaseId: string;
    readonly generation: number;
    readonly workloadHolds: Map<TRendererHeavyWorkload, number>;
    readonly announcedWorkloads: Set<TRendererHeavyWorkload>;
    readonly workloadSync: IWorkloadSyncState;
    fenced: boolean;
    readonly retired: PromiseWithResolvers<void>;
}

interface IReleasingCycle {
    readonly cycleId: string;
    readonly leaseId: string | null;
    readonly generation: number | null;
    readonly retainDjvuDecoder: boolean;
    pendingReclaim: IRendererHeavyWorkReclaimEvent | null;
}

interface IPendingAcquireState {
    readonly cycleId: string;
    readonly bridge: IDesktopRendererHeavyWorkBridge;
    readonly workloadWaiters: Map<TRendererHeavyWorkload, number>;
    readonly announcedWorkloads: Set<TRendererHeavyWorkload>;
    readonly pendingWorkloadAnnouncements: Map<TRendererHeavyWorkload, AbortController>;
    readonly workloadSync: IWorkloadSyncState;
    readonly controller: AbortController;
    promise: Promise<IAcquireRendererHeavyWorkResult>;
    waiters: number;
    settled: boolean;
    grantedLeaseId: string | null;
    cleanupResolvers: PromiseWithResolvers<void> | null;
    cleanupPromise: Promise<void> | null;
    abortCleanupStarted: boolean;
}

const NOOP_HOLD: IRendererHeavyWorkHold = Object.freeze({
    isDesktopLeased: false,
    cycleId: null,
    leaseId: null,
    generation: null,
    release: () => Promise.resolve(),
});

function createAbortError(signal?: AbortSignal, createError?: () => Error): Error {
    if (createError) {
        return createError();
    }
    if (signal?.reason instanceof Error) {
        return signal.reason;
    }
    return new DOMException('Renderer heavy work request was canceled', 'AbortError');
}

function awaitWithSignal<T>(promise: Promise<T>, signal: AbortSignal | undefined, createError?: () => Error): Promise<T> {
    if (signal === undefined) {
        return promise;
    }
    if (signal.aborted) {
        return Promise.reject(createAbortError(signal, createError));
    }
    return new Promise<T>((resolve, reject) => {
        let done = false;
        const onAbort = () => {
            if (done) {
                return;
            }
            done = true;
            reject(createAbortError(signal, createError));
        };
        signal.addEventListener('abort', onAbort, { once: true });
        void promise.then(
            (value) => {
                signal.removeEventListener('abort', onAbort);
                if (done) {
                    return;
                }
                done = true;
                resolve(value);
            },
            (error: unknown) => {
                signal.removeEventListener('abort', onAbort);
                if (done) {
                    return;
                }
                done = true;
                reject(error);
            },
        );
    });
}

function getDefaultDesktopRendererHeavyWorkBridge(): IDesktopRendererHeavyWorkBridge | null {
    const system = getRawElectronPlatformApi()?.system;
    if (typeof system?.acquireRendererHeavyWork !== 'function' || typeof system?.releaseRendererHeavyWork !== 'function') {
        return null;
    }
    return {
        acquireRendererHeavyWork: system.acquireRendererHeavyWork,
        releaseRendererHeavyWork: system.releaseRendererHeavyWork,
        ...(typeof system.onRendererHeavyWorkReclaim === 'function'
            ? { onRendererHeavyWorkReclaim: system.onRendererHeavyWorkReclaim }
            : {}),
    };
}

let nextCycleSequence = 0;

function createCycleId() {
    nextCycleSequence += 1;
    const suffix =
        typeof globalThis.crypto?.randomUUID === 'function'
            ? globalThis.crypto.randomUUID().slice(0, 8)
            : Math.random().toString(36).slice(2, 10);
    return `rhw-cycle-${nextCycleSequence}-${suffix}`;
}

/**
 * Top-level per-window lease client for enrolled Electron renderer heavy work.
 * Holds one main broker acquisition promise and one serialized idle release
 * path per busy cycle, tracks retained idle DjVu decoders for parked memory
 * accounting, and handles global memory-pressure reclaim events.
 *
 * In browser builds (no desktop broker bridge), every entry point is a
 * synchronous zero-overhead pass-through.
 */
export class RendererHeavyWorkClient {
    private activeHolds = 0;
    private resetGeneration = 0;
    private currentCycle: IActiveCycle | null = null;
    private currentBridge: IDesktopRendererHeavyWorkBridge | null = null;
    private pendingAcquire: IPendingAcquireState | null = null;
    private pendingRelease: Promise<void> | null = null;
    private releasingCycle: IReleasingCycle | null = null;
    private pendingParkAck: Promise<void> | null = null;
    private parkedCycle: IParkedRendererHeavyWorkLease | null = null;
    private bufferedParkedReclaim: IRendererHeavyWorkReclaimEvent | null = null;
    private readonly retainedDjvuDecoders = new Set<IRetainedDjvuDecoderEntry>();
    private reclaimSubscribeFn: IDesktopRendererHeavyWorkBridge['onRendererHeavyWorkReclaim'] | null = null;
    private unsubscribeReclaim: (() => void) | null = null;
    private readonly getBridge: () => IDesktopRendererHeavyWorkBridge | null;

    public constructor(getBridge: () => IDesktopRendererHeavyWorkBridge | null = getDefaultDesktopRendererHeavyWorkBridge) {
        this.getBridge = getBridge;
    }

    public isEnabled(): boolean {
        return this.getBridge() !== null;
    }

    public hasActiveLease(): boolean {
        return this.currentCycle !== null && !this.currentCycle.fenced && this.pendingRelease === null && this.pendingParkAck === null;
    }

    public getActiveLease(): IAcquireRendererHeavyWorkResult | null {
        if (this.currentCycle === null) {
            return null;
        }
        return {
            cycleId: this.currentCycle.cycleId,
            leaseId: this.currentCycle.leaseId,
            generation: this.currentCycle.generation,
        };
    }

    private ensureReclaimSubscription(bridge: IDesktopRendererHeavyWorkBridge) {
        const subscribe = bridge.onRendererHeavyWorkReclaim ?? null;
        if (subscribe === this.reclaimSubscribeFn) {
            return;
        }
        this.unsubscribeReclaim?.();
        this.unsubscribeReclaim = null;
        this.reclaimSubscribeFn = subscribe;
        if (subscribe !== null) {
            this.unsubscribeReclaim = subscribe((event) => {
                this.handleReclaimEvent(event);
            });
        }
    }

    private createHold(cycle: IActiveCycle, workload: TRendererHeavyWorkload): IRendererHeavyWorkHold {
        let released = false;
        return {
            isDesktopLeased: true,
            cycleId: cycle.cycleId,
            leaseId: cycle.leaseId,
            generation: cycle.generation,
            release: () => {
                if (released) {
                    return Promise.resolve();
                }
                released = true;
                return this.releaseHold(cycle, workload);
            },
        };
    }

    private enqueueWorkloadSync(sync: IWorkloadSyncState, work: () => Promise<unknown>): Promise<void> {
        sync.pendingCount += 1;
        const next = sync.tail
            .catch(() => undefined)
            .then(work)
            .then(
                () => undefined,
                () => undefined,
            )
            .finally(() => {
                sync.pendingCount = Math.max(0, sync.pendingCount - 1);
            });
        sync.tail = next;
        return next;
    }

    private abortPendingWorkloadAnnouncements(pending: IPendingAcquireState, reason: Error) {
        for (const announcement of pending.pendingWorkloadAnnouncements.values()) {
            if (!announcement.signal.aborted) {
                announcement.abort(reason);
            }
        }
        pending.pendingWorkloadAnnouncements.clear();
    }

    private notifyPendingAdditionalWorkload(pending: IPendingAcquireState, workload: TRendererHeavyWorkload) {
        // Detect All's yield hint checks for queued/active scan-cleanup-preview
        // work; report that classification when preview joins an existing pending cycle
        // without blocking workloadSync behind the unresolved broker-grant acquire reply.
        if (workload !== 'scan-cleanup-preview') {
            return;
        }
        const previous = pending.pendingWorkloadAnnouncements.get(workload);
        if (previous !== undefined && !previous.signal.aborted) {
            previous.abort(createAbortError());
        }
        const announcementController = new AbortController();
        pending.pendingWorkloadAnnouncements.set(workload, announcementController);
        const startAnnouncement = () => {
            if (
                announcementController.signal.aborted ||
                pending.controller.signal.aborted ||
                pending.settled ||
                pending.pendingWorkloadAnnouncements.get(workload) !== announcementController
            ) {
                return;
            }
            void pending.bridge
                .acquireRendererHeavyWork({ cycleId: pending.cycleId, workload }, { signal: announcementController.signal })
                .catch(() => undefined);
        };
        if (pending.workloadSync.pendingCount > 0) {
            void pending.workloadSync.tail.then(startAnnouncement);
        } else {
            startAnnouncement();
        }
    }

    private notifyAdditionalWorkload(
        bridge: IDesktopRendererHeavyWorkBridge,
        cycleId: string,
        workload: TRendererHeavyWorkload,
        sync: IWorkloadSyncState,
    ) {
        // Detect All's yield hint checks for queued/active scan-cleanup-preview
        // work; report that classification when preview joins an existing cycle.
        if (workload === 'scan-cleanup-preview') {
            void this.enqueueWorkloadSync(sync, () =>
                bridge.acquireRendererHeavyWork({ cycleId, workload }).catch((error: unknown) => {
                    if (isAbortError(error) && this.currentCycle?.cycleId === cycleId) {
                        this.currentCycle.fenced = true;
                    }
                    throw error;
                }),
            );
        }
    }

    private notifyWorkloadRetired(
        bridge: IDesktopRendererHeavyWorkBridge | null,
        cycleId: string,
        leaseId: string | undefined,
        workload: TRendererHeavyWorkload,
        sync: IWorkloadSyncState,
    ): Promise<void> {
        if (bridge === null || workload !== 'scan-cleanup-preview') {
            return Promise.resolve();
        }
        return this.enqueueWorkloadSync(sync, () =>
            bridge.releaseRendererHeavyWork({
                cycleId,
                ...(leaseId === undefined ? {} : { leaseId }),
                retainDjvuDecoder: this.retainedDjvuDecoders.size > 0,
                workload,
            }),
        );
    }

    private incrementCount(map: Map<TRendererHeavyWorkload, number>, workload: TRendererHeavyWorkload): number {
        const next = (map.get(workload) ?? 0) + 1;
        map.set(workload, next);
        return next;
    }

    private decrementCount(map: Map<TRendererHeavyWorkload, number>, workload: TRendererHeavyWorkload): number {
        const next = Math.max(0, (map.get(workload) ?? 0) - 1);
        if (next === 0) {
            map.delete(workload);
        } else {
            map.set(workload, next);
        }
        return next;
    }

    /**
     * Synchronously takes a nested hold on an already-active desktop window
     * lease, or returns a no-op hold in browser mode. Returns `null` when
     * asynchronous main-broker acquisition is required.
     */
    public tryAcquireSync(workload: TRendererHeavyWorkload): IRendererHeavyWorkHold | null {
        const bridge = this.getBridge();
        if (bridge === null) {
            return NOOP_HOLD;
        }
        if (this.currentCycle === null || this.currentCycle.fenced || this.pendingRelease !== null || this.pendingParkAck !== null) {
            return null;
        }
        this.activeHolds += 1;
        this.incrementCount(this.currentCycle.workloadHolds, workload);
        if (!this.currentCycle.announcedWorkloads.has(workload)) {
            this.currentCycle.announcedWorkloads.add(workload);
            this.notifyAdditionalWorkload(bridge, this.currentCycle.cycleId, workload, this.currentCycle.workloadSync);
        }
        return this.createHold(this.currentCycle, workload);
    }

    public async acquire(
        workload: TRendererHeavyWorkload,
        options: IRendererHeavyWorkAcquireOptions = {},
    ): Promise<IRendererHeavyWorkHold> {
        const { signal, createAbortError: makeAbortError } = options;
        if (signal?.aborted) {
            throw createAbortError(signal, makeAbortError);
        }
        const bridge = this.getBridge();
        if (bridge === null) {
            return NOOP_HOLD;
        }
        this.ensureReclaimSubscription(bridge);

        for (;;) {
            if (signal?.aborted) {
                throw createAbortError(signal, makeAbortError);
            }
            if (this.pendingRelease !== null) {
                await awaitWithSignal(this.pendingRelease, signal, makeAbortError);
                continue;
            }
            if (this.pendingParkAck !== null) {
                await awaitWithSignal(this.pendingParkAck, signal, makeAbortError);
                continue;
            }
            if (this.currentCycle !== null) {
                if (this.currentCycle.fenced) {
                    // Never join a navigation-fenced cycle; wait for existing holds to retire it.
                    await awaitWithSignal(this.currentCycle.retired.promise, signal, makeAbortError);
                    continue;
                }
                this.activeHolds += 1;
                this.incrementCount(this.currentCycle.workloadHolds, workload);
                if (!this.currentCycle.announcedWorkloads.has(workload)) {
                    this.currentCycle.announcedWorkloads.add(workload);
                    this.notifyAdditionalWorkload(bridge, this.currentCycle.cycleId, workload, this.currentCycle.workloadSync);
                }
                return this.createHold(this.currentCycle, workload);
            }

            let pending = this.pendingAcquire;
            if (pending === null) {
                pending = this.startPendingAcquire(bridge, workload);
            } else if (!pending.announcedWorkloads.has(workload)) {
                pending.announcedWorkloads.add(workload);
                this.notifyPendingAdditionalWorkload(pending, workload);
            }

            const hold = await this.joinPendingAcquire(pending, workload, signal, makeAbortError);
            if (hold === null) {
                // Another transition settled this cycle before our continuation ran.
                continue;
            }
            return hold;
        }
    }

    private startPendingAcquire(bridge: IDesktopRendererHeavyWorkBridge, workload: TRendererHeavyWorkload): IPendingAcquireState {
        const cycleId = createCycleId();
        const controller = new AbortController();
        const announcedWorkloads = new Set<TRendererHeavyWorkload>([workload]);
        const workloadSync: IWorkloadSyncState = { tail: Promise.resolve(), pendingCount: 0 };
        const capturedResetGeneration = this.resetGeneration;
        const rawAcquirePromise = bridge.acquireRendererHeavyWork({ cycleId, workload }, { signal: controller.signal });
        // If a slow transport ignores `options.signal` and resolves after local abort cleanup
        // already ran, send a best-effort release with the exact granted leaseId so main cannot leak.
        void rawAcquirePromise.then(
            (lateGrant) => {
                if (this.resetGeneration !== capturedResetGeneration || !pending.abortCleanupStarted) {
                    return;
                }
                if (this.currentCycle?.leaseId !== lateGrant.leaseId && this.parkedCycle?.leaseId !== lateGrant.leaseId) {
                    void bridge
                        .releaseRendererHeavyWork({
                            cycleId: lateGrant.cycleId,
                            leaseId: lateGrant.leaseId,
                            retainDjvuDecoder: this.retainedDjvuDecoders.size > 0,
                        })
                        .catch(() => undefined);
                }
            },
            () => undefined,
        );

        const promise = awaitWithSignal(rawAcquirePromise, controller.signal)
            .then((granted) => {
                pending.settled = true;
                pending.pendingWorkloadAnnouncements.clear();
                if (this.pendingAcquire === pending) {
                    this.pendingAcquire = null;
                }
                if (this.resetGeneration !== capturedResetGeneration) {
                    this.finishPendingCleanup(pending);
                    throw createAbortError(controller.signal);
                }
                if (pending.waiters <= 0 || controller.signal.aborted) {
                    // Every waiter left before the reply arrived: release immediately so main never leaks a working lease.
                    const orphanCycle: IActiveCycle = {
                        cycleId: granted.cycleId,
                        leaseId: granted.leaseId,
                        generation: granted.generation,
                        workloadHolds: new Map(),
                        announcedWorkloads: new Set(announcedWorkloads),
                        workloadSync,
                        fenced: false,
                        retired: Promise.withResolvers<void>(),
                    };
                    this.currentBridge = bridge;
                    void this.beginIdleRelease(orphanCycle, pending);
                    orphanCycle.retired.resolve();
                    throw createAbortError(controller.signal);
                }
                this.finishPendingCleanup(pending);
                this.parkedCycle = null;
                this.bufferedParkedReclaim = null;
                this.currentBridge = bridge;
                pending.grantedLeaseId = granted.leaseId;
                this.currentCycle = {
                    cycleId: granted.cycleId,
                    leaseId: granted.leaseId,
                    generation: granted.generation,
                    workloadHolds: new Map(),
                    announcedWorkloads: new Set(announcedWorkloads),
                    workloadSync,
                    fenced: false,
                    retired: Promise.withResolvers<void>(),
                };
                return granted;
            })
            .catch((error: unknown) => {
                pending.settled = true;
                this.abortPendingWorkloadAnnouncements(pending, error instanceof Error ? error : createAbortError(controller.signal));
                if (this.pendingAcquire === pending) {
                    this.pendingAcquire = null;
                }
                if (this.resetGeneration !== capturedResetGeneration) {
                    this.finishPendingCleanup(pending);
                    throw error;
                }
                // Always send a best-effort cycleId cleanup release when acquire rejects:
                // contextBridge can strip custom timeout/abort error names and preload's
                // Promise.race can discard a raced grant; main no-ops cleanly when ungranted.
                pending.abortCleanupStarted = true;
                this.currentBridge = bridge;
                void this.beginAbortCleanupRelease(bridge, cycleId, pending);
                throw error;
            });
        // Avoid unhandled rejections if every waiter aborts independently.
        promise.catch(() => undefined);
        const pending: IPendingAcquireState = {
            cycleId,
            bridge,
            workloadWaiters: new Map(),
            announcedWorkloads,
            pendingWorkloadAnnouncements: new Map(),
            workloadSync,
            controller,
            promise,
            waiters: 0,
            settled: false,
            grantedLeaseId: null,
            cleanupResolvers: null,
            cleanupPromise: null,
            abortCleanupStarted: false,
        };
        this.pendingAcquire = pending;
        return pending;
    }

    private finishPendingCleanup(pending: IPendingAcquireState) {
        const resolvers = pending.cleanupResolvers;
        const cleanupPromise = pending.cleanupPromise;
        pending.cleanupResolvers = null;
        pending.cleanupPromise = null;
        if (cleanupPromise !== null && this.pendingRelease === cleanupPromise) {
            this.pendingRelease = null;
        }
        resolvers?.resolve();
    }

    private handleWaiterAbandoned(pending: IPendingAcquireState, workload: TRendererHeavyWorkload, abortError: Error) {
        const remainingForWorkload = this.decrementCount(pending.workloadWaiters, workload);
        if (!pending.settled) {
            if (pending.waiters === 0) {
                if (this.pendingAcquire === pending) {
                    this.pendingAcquire = null;
                }
                // Reserve pendingRelease synchronously before aborting so a follow-up acquire
                // in the same turn serializes behind our cancel-after-grant cleanup release.
                if (pending.cleanupResolvers === null) {
                    pending.cleanupResolvers = Promise.withResolvers<void>();
                    const previousPendingRelease = this.pendingRelease;
                    const cleanupPromise = previousPendingRelease
                        ? previousPendingRelease.then(() => pending.cleanupResolvers!.promise)
                        : pending.cleanupResolvers.promise;
                    pending.cleanupPromise = cleanupPromise;
                    this.pendingRelease = cleanupPromise;
                }
                this.abortPendingWorkloadAnnouncements(pending, abortError);
                if (!pending.controller.signal.aborted) {
                    pending.controller.abort(abortError);
                }
                return;
            }
            if (remainingForWorkload === 0 && pending.announcedWorkloads.delete(workload)) {
                const announcement = pending.pendingWorkloadAnnouncements.get(workload);
                if (announcement !== undefined) {
                    pending.pendingWorkloadAnnouncements.delete(workload);
                    if (!announcement.signal.aborted) {
                        announcement.abort(abortError);
                    }
                }
                void this.notifyWorkloadRetired(pending.bridge, pending.cycleId, undefined, workload, pending.workloadSync);
            }
            return;
        }

        const active = this.currentCycle;
        if (active === null || pending.grantedLeaseId === null || active.leaseId !== pending.grantedLeaseId) {
            return;
        }
        if (pending.waiters === 0 && this.activeHolds === 0) {
            // The last waiter left after `currentCycle` was assigned but before taking a hold:
            // release immediately so main never leaks an unowned active lease.
            this.currentCycle = null;
            void this.beginIdleRelease(active);
            active.retired.resolve();
            return;
        }
        if (remainingForWorkload === 0 && (active.workloadHolds.get(workload) ?? 0) === 0 && active.announcedWorkloads.delete(workload)) {
            void this.notifyWorkloadRetired(
                this.currentBridge ?? pending.bridge,
                active.cycleId,
                active.leaseId,
                workload,
                active.workloadSync,
            );
        }
    }

    private joinPendingAcquire(
        pending: IPendingAcquireState,
        workload: TRendererHeavyWorkload,
        signal: AbortSignal | undefined,
        makeAbortError?: () => Error,
    ): Promise<IRendererHeavyWorkHold | null> {
        if (signal?.aborted) {
            return Promise.reject(createAbortError(signal, makeAbortError));
        }
        pending.waiters += 1;
        this.incrementCount(pending.workloadWaiters, workload);
        return new Promise<IRendererHeavyWorkHold | null>((resolve, reject) => {
            let done = false;
            const onAbort = () => {
                if (done) {
                    return;
                }
                done = true;
                pending.waiters = Math.max(0, pending.waiters - 1);
                const abortError = createAbortError(signal, makeAbortError);
                this.handleWaiterAbandoned(pending, workload, abortError);
                reject(abortError);
            };
            signal?.addEventListener('abort', onAbort, { once: true });
            void pending.promise.then(
                (granted) => {
                    signal?.removeEventListener('abort', onAbort);
                    if (done) {
                        return;
                    }
                    done = true;
                    pending.waiters = Math.max(0, pending.waiters - 1);
                    if (signal?.aborted) {
                        const abortError = createAbortError(signal, makeAbortError);
                        this.handleWaiterAbandoned(pending, workload, abortError);
                        reject(abortError);
                        return;
                    }
                    this.decrementCount(pending.workloadWaiters, workload);
                    if (this.currentCycle?.leaseId !== granted.leaseId) {
                        resolve(null);
                        return;
                    }
                    this.activeHolds += 1;
                    this.incrementCount(this.currentCycle.workloadHolds, workload);
                    if (!this.currentCycle.announcedWorkloads.has(workload)) {
                        this.currentCycle.announcedWorkloads.add(workload);
                        this.notifyAdditionalWorkload(
                            this.currentBridge ?? pending.bridge,
                            this.currentCycle.cycleId,
                            workload,
                            this.currentCycle.workloadSync,
                        );
                    }
                    resolve(this.createHold(this.currentCycle, workload));
                },
                (error: unknown) => {
                    signal?.removeEventListener('abort', onAbort);
                    if (done) {
                        return;
                    }
                    done = true;
                    pending.waiters = Math.max(0, pending.waiters - 1);
                    this.decrementCount(pending.workloadWaiters, workload);
                    reject(signal?.aborted ? createAbortError(signal, makeAbortError) : error);
                },
            );
        });
    }

    private releaseHold(cycle: IActiveCycle, workload: TRendererHeavyWorkload): Promise<void> {
        this.activeHolds = Math.max(0, this.activeHolds - 1);
        const remainingForWorkload = this.decrementCount(cycle.workloadHolds, workload);
        if (this.currentCycle !== cycle) {
            return Promise.resolve();
        }
        if (this.activeHolds > 0) {
            if (remainingForWorkload === 0 && cycle.announcedWorkloads.delete(workload)) {
                return this.notifyWorkloadRetired(
                    this.currentBridge ?? this.getBridge(),
                    cycle.cycleId,
                    cycle.leaseId,
                    workload,
                    cycle.workloadSync,
                );
            }
            return Promise.resolve();
        }
        this.currentCycle = null;
        const releasePromise = this.beginIdleRelease(cycle);
        cycle.retired.resolve();
        return releasePromise;
    }

    private evictRetainedDjvuDecoders() {
        for (const decoder of [...this.retainedDjvuDecoders]) {
            try {
                decoder.terminate();
            } catch {
                // One failing decoder must not prevent evicting siblings or acknowledging reclaim.
            }
        }
    }

    private finalizeReleaseParking(releasing: IReleasingCycle, releasedOnMain: boolean) {
        if (!releasedOnMain) {
            // Main did not hold or park this cycle (e.g. aborted before grant).
            // Preserve any previously parked cycle, and immediately apply any
            // reclaim buffered for it while the canceled acquire was in flight.
            this.flushBufferedParkedReclaim();
            // If the last retained DjVu decoder closed while this failed/canceled
            // acquire was in flight, release the preserved old parked cycle now.
            if (
                this.parkedCycle !== null &&
                this.retainedDjvuDecoders.size === 0 &&
                this.activeHolds === 0 &&
                this.currentCycle === null &&
                this.pendingAcquire === null
            ) {
                void this.releaseParkedCycle();
            }
            return;
        }
        this.bufferedParkedReclaim = null;
        if (releasing.retainDjvuDecoder && this.currentCycle === null && this.pendingAcquire === null) {
            const pendingReclaim = releasing.pendingReclaim;
            if (pendingReclaim !== null) {
                this.parkedCycle = {
                    cycleId: pendingReclaim.cycleId,
                    leaseId: pendingReclaim.leaseId,
                    generation: pendingReclaim.generation,
                };
                this.evictRetainedDjvuDecoders();
                if (
                    this.parkedCycle !== null &&
                    this.parkedCycle.cycleId === pendingReclaim.cycleId &&
                    (this.parkedCycle.leaseId === null || this.parkedCycle.leaseId === pendingReclaim.leaseId)
                ) {
                    void this.releaseParkedCycle(pendingReclaim.leaseId);
                }
                return;
            }
            this.parkedCycle = {
                cycleId: releasing.cycleId,
                leaseId: releasing.leaseId,
                generation: releasing.generation,
            };
            if (this.retainedDjvuDecoders.size === 0 && this.activeHolds === 0) {
                void this.releaseParkedCycle();
            }
        } else if (!releasing.retainDjvuDecoder && this.parkedCycle?.cycleId === releasing.cycleId) {
            this.parkedCycle = null;
        }
    }

    private beginIdleRelease(cycle: IActiveCycle, pending?: IPendingAcquireState): Promise<void> {
        const bridge = this.currentBridge ?? this.getBridge();
        if (bridge === null) {
            if (pending) {
                this.finishPendingCleanup(pending);
            }
            return Promise.resolve();
        }
        const capturedResetGeneration = this.resetGeneration;
        const retainDjvuDecoder = this.retainedDjvuDecoders.size > 0;
        const releasing: IReleasingCycle = {
            cycleId: cycle.cycleId,
            leaseId: cycle.leaseId,
            generation: cycle.generation,
            retainDjvuDecoder,
            pendingReclaim: null,
        };
        this.releasingCycle = releasing;
        let releasePromise: Promise<void> | null = null;
        releasePromise = (async () => {
            let releasedOnMain = false;
            try {
                if (cycle.workloadSync.pendingCount > 0) {
                    await cycle.workloadSync.tail;
                }
                const result = await bridge.releaseRendererHeavyWork({
                    cycleId: cycle.cycleId,
                    leaseId: cycle.leaseId,
                    retainDjvuDecoder,
                });
                releasedOnMain = result !== false;
            } catch {
                // Ignore transport teardown errors on idle release so future cycles can still proceed.
            } finally {
                if (this.releasingCycle === releasing) {
                    this.releasingCycle = null;
                }
                if (this.resetGeneration === capturedResetGeneration) {
                    this.finalizeReleaseParking(releasing, releasedOnMain);
                }
                if (pending) {
                    this.finishPendingCleanup(pending);
                }
                if (this.pendingRelease === releasePromise) {
                    this.pendingRelease = null;
                }
            }
        })();
        if (!pending?.cleanupPromise) {
            this.pendingRelease = releasePromise;
        }
        return releasePromise;
    }

    private beginAbortCleanupRelease(
        bridge: IDesktopRendererHeavyWorkBridge,
        cycleId: string,
        pending: IPendingAcquireState,
    ): Promise<void> {
        const capturedResetGeneration = this.resetGeneration;
        const retainDjvuDecoder = this.retainedDjvuDecoders.size > 0;
        const releasing: IReleasingCycle = {
            cycleId,
            leaseId: null,
            generation: null,
            retainDjvuDecoder,
            pendingReclaim: null,
        };
        this.releasingCycle = releasing;
        let releasePromise: Promise<void> | null = null;
        releasePromise = (async () => {
            let releasedOnMain = false;
            try {
                releasedOnMain =
                    (await bridge.releaseRendererHeavyWork({
                        cycleId,
                        retainDjvuDecoder,
                    })) === true;
            } catch {
                // Best-effort abort cleanup; ignore transport teardown errors.
            } finally {
                if (this.releasingCycle === releasing) {
                    this.releasingCycle = null;
                }
                if (this.resetGeneration === capturedResetGeneration) {
                    this.finalizeReleaseParking(releasing, releasedOnMain);
                }
                this.finishPendingCleanup(pending);
                if (this.pendingRelease === releasePromise) {
                    this.pendingRelease = null;
                }
            }
        })();
        if (!pending.cleanupPromise) {
            this.pendingRelease = releasePromise;
        }
        return releasePromise;
    }

    private releaseParkedCycle(explicitLeaseId?: string): Promise<void> {
        const parked = this.parkedCycle;
        if (parked === null) {
            return this.pendingParkAck ?? Promise.resolve();
        }
        this.parkedCycle = null;
        this.bufferedParkedReclaim = null;
        const bridge = this.currentBridge ?? this.getBridge();
        if (bridge === null) {
            return Promise.resolve();
        }
        const capturedResetGeneration = this.resetGeneration;
        const leaseId = explicitLeaseId ?? parked.leaseId;
        let ackPromise: Promise<void> | null = null;
        ackPromise = (async () => {
            try {
                await bridge.releaseRendererHeavyWork({
                    cycleId: parked.cycleId,
                    ...(leaseId !== null ? { leaseId } : {}),
                    retainDjvuDecoder: false,
                });
            } catch {
                // Mismatched or closed transport is a no-op.
            } finally {
                if (this.resetGeneration === capturedResetGeneration && this.pendingParkAck === ackPromise) {
                    this.pendingParkAck = null;
                }
            }
        })();
        this.pendingParkAck = ackPromise;
        return ackPromise;
    }

    private matchesParkedCycle(parked: IParkedRendererHeavyWorkLease | null, event: IRendererHeavyWorkReclaimEvent): boolean {
        return (
            parked !== null &&
            parked.cycleId === event.cycleId &&
            (parked.leaseId === null || parked.leaseId === event.leaseId) &&
            (parked.generation === null || parked.generation === event.generation)
        );
    }

    private applyParkedReclaim(event: IRendererHeavyWorkReclaimEvent) {
        if (
            this.activeHolds > 0 ||
            this.currentCycle !== null ||
            this.pendingAcquire !== null ||
            this.releasingCycle !== null ||
            !this.matchesParkedCycle(this.parkedCycle, event)
        ) {
            return;
        }
        const parked = this.parkedCycle!;
        if (parked.leaseId === null || parked.generation === null) {
            this.parkedCycle = {
                cycleId: event.cycleId,
                leaseId: event.leaseId,
                generation: event.generation,
            };
        }
        this.evictRetainedDjvuDecoders();
        if (
            this.parkedCycle !== null &&
            this.parkedCycle.cycleId === event.cycleId &&
            (this.parkedCycle.leaseId === null || this.parkedCycle.leaseId === event.leaseId)
        ) {
            void this.releaseParkedCycle(event.leaseId);
        }
    }

    private flushBufferedParkedReclaim() {
        const buffered = this.bufferedParkedReclaim;
        if (buffered === null) {
            return;
        }
        this.bufferedParkedReclaim = null;
        this.applyParkedReclaim(buffered);
    }

    private handleReclaimEvent(event: IRendererHeavyWorkReclaimEvent) {
        if (event.reason === 'navigation-fenced') {
            if (this.currentCycle !== null && this.currentCycle.cycleId === event.cycleId && this.currentCycle.leaseId === event.leaseId) {
                this.currentCycle.fenced = true;
            }
            return;
        }
        if (this.activeHolds > 0 || this.currentCycle !== null) {
            return;
        }
        if (this.pendingAcquire !== null) {
            // Reclaim arrived for the currently parked cycle while a new acquire is
            // still in flight; buffer it so if the acquire cancels or fails without
            // resuming the parked token, we still evict and acknowledge immediately.
            if (this.matchesParkedCycle(this.parkedCycle, event)) {
                this.bufferedParkedReclaim = event;
            }
            return;
        }
        const releasing = this.releasingCycle;
        if (releasing !== null) {
            if (
                releasing.retainDjvuDecoder &&
                releasing.cycleId === event.cycleId &&
                (releasing.leaseId === null || releasing.leaseId === event.leaseId) &&
                (releasing.generation === null || releasing.generation === event.generation)
            ) {
                // Reclaim arrived while the idle release IPC was still in flight: buffer it
                // so eviction and retainDjvuDecoder: false acknowledgment run immediately once
                // the release turn settles.
                releasing.pendingReclaim = event;
                return;
            }
            if (this.matchesParkedCycle(this.parkedCycle, event)) {
                this.bufferedParkedReclaim = event;
            }
            return;
        }
        this.applyParkedReclaim(event);
    }

    /**
     * Tracks a live desktop DjVu browser-decoder worker so idle release parks
     * its memory charge and global memory pressure can terminate and acknowledge
     * it before main drops the charge.
     */
    public registerRetainedDjvuDecoder(entry: IRetainedDjvuDecoderEntry): () => void {
        const bridge = this.getBridge();
        if (bridge !== null) {
            this.ensureReclaimSubscription(bridge);
        }
        this.retainedDjvuDecoders.add(entry);
        let registered = true;
        return () => {
            if (!registered) {
                return;
            }
            registered = false;
            this.retainedDjvuDecoders.delete(entry);
            if (
                this.retainedDjvuDecoders.size === 0 &&
                this.activeHolds === 0 &&
                this.currentCycle === null &&
                this.pendingAcquire === null &&
                this.pendingRelease === null &&
                this.parkedCycle !== null
            ) {
                void this.releaseParkedCycle();
            }
        };
    }

    public async run<TResult>(
        workload: TRendererHeavyWorkload,
        options: IRendererHeavyWorkAcquireOptions,
        task: (hold: IRendererHeavyWorkHold) => Promise<TResult>,
    ): Promise<TResult> {
        if (options.signal?.aborted) {
            throw createAbortError(options.signal, options.createAbortError);
        }
        if (!this.isEnabled()) {
            return task(NOOP_HOLD);
        }
        const hold = await this.acquire(workload, options);
        try {
            return await task(hold);
        } finally {
            await hold.release();
        }
    }

    public getSnapshot(): IRendererHeavyWorkClientSnapshot {
        return {
            activeHolds: this.activeHolds,
            activeLease: this.getActiveLease(),
            pendingAcquire: this.pendingAcquire !== null,
            pendingRelease: this.pendingRelease !== null || this.pendingParkAck !== null,
            parkedLease: this.parkedCycle ? { ...this.parkedCycle } : null,
            retainedDjvuDecoders: this.retainedDjvuDecoders.size,
        };
    }

    public reset(): void {
        this.resetGeneration += 1;
        this.unsubscribeReclaim?.();
        this.unsubscribeReclaim = null;
        this.reclaimSubscribeFn = null;
        if (this.pendingAcquire !== null) {
            this.finishPendingCleanup(this.pendingAcquire);
            const resetAbort = createAbortError();
            this.abortPendingWorkloadAnnouncements(this.pendingAcquire, resetAbort);
            if (!this.pendingAcquire.controller.signal.aborted) {
                this.pendingAcquire.controller.abort(resetAbort);
            }
        }
        const previousCycle = this.currentCycle;
        this.pendingAcquire = null;
        this.currentCycle = null;
        previousCycle?.retired.resolve();
        this.currentBridge = null;
        this.pendingRelease = null;
        this.releasingCycle = null;
        this.pendingParkAck = null;
        this.parkedCycle = null;
        this.bufferedParkedReclaim = null;
        this.activeHolds = 0;
        this.retainedDjvuDecoders.clear();
    }
}

export const rendererHeavyWorkClient = new RendererHeavyWorkClient();

export function runWithRendererHeavyWork<TResult>(
    workload: TRendererHeavyWorkload,
    options: IRendererHeavyWorkAcquireOptions,
    task: (hold: IRendererHeavyWorkHold) => Promise<TResult>,
): Promise<TResult> {
    return rendererHeavyWorkClient.run(workload, options, task);
}
