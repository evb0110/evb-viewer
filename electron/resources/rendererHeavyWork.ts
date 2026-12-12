import { createAbortError } from '@contracts/isAbortError';
import { PLATFORM_FEATURE_TRANSPORTS } from '@contracts/platformFeatureTransport';
import type {
    IAcquireRendererHeavyWorkRequest,
    IAcquireRendererHeavyWorkResult,
    IReleaseRendererHeavyWorkRequest,
    IRendererHeavyWorkReclaimEvent,
    TRendererHeavyWorkload,
} from '@contracts/systemPlatformFeature';
import { getCurrentMainOperationCancellationSignal } from '@electron/operation-lifecycle/mainOperationLifecycle';
import {
    createStableJobBrokerOwnerId,
    JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
    mainJobBroker,
    type IJobBrokerParkedMemory,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type JobBroker,
} from '@electron/resources/jobBroker';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { onSenderLifetimeEnd, type TSenderLifetimeTarget } from '@electron/utils/onSenderLifetimeEnd';

const logger = createLogger('renderer-heavy-work');

const MIB = 1024 * 1024;

export const RENDERER_HEAVY_WORK_JOB_KIND = 'renderer-heavy-work';

// Fixed main-owned envelope for one top-level Electron window's enrolled
// heavy renderer lane (1 CPU token, 1 I/O weight, max 1 serial native child,
// 512 MiB starting resident memory calibration).
export const RENDERER_HEAVY_WORK_RESOURCES: Readonly<IJobResourceVector> = Object.freeze({
    cpuTokens: 1,
    estimatedResidentBytes: 512 * MIB,
    nativeProcesses: 1,
    ioWeight: 1,
});

// Conservative main-owned parked memory charge when a window retains an idle
// DjVu browser-decoder worker after its working lease goes idle.
export const RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES = 256 * MIB;

const RENDERER_HEAVY_WORK_RECLAIM_CHANNEL = PLATFORM_FEATURE_TRANSPORTS.system.members.onRendererHeavyWorkReclaim.event;

export interface IRendererHeavyWorkFrame {
    readonly frameTreeNodeId?: number;
    readonly processId?: number;
    readonly routingId?: number;
    readonly url?: string;
}

export interface IRendererHeavyWorkSender extends TSenderLifetimeTarget {
    readonly id: number;
    readonly mainFrame?: IRendererHeavyWorkFrame | null;
    isDestroyed(): boolean;
    send(channel: string, ...args: unknown[]): void;
}

export interface IRendererHeavyWorkAcquireOptions {
    senderFrame?: IRendererHeavyWorkFrame | null | undefined;
    signal?: AbortSignal | undefined;
}

export interface IRendererHeavyWorkReleaseOptions {
    senderFrame?: IRendererHeavyWorkFrame | null | undefined;
}

export interface IRendererHeavyWorkLookupOptions {
    leaseId?: string | undefined;
    generation?: number | undefined;
    senderFrame?: IRendererHeavyWorkFrame | null | undefined;
}

export interface IActiveRendererHeavyWorkLease {
    readonly cycleId: string;
    readonly leaseId: string;
    readonly generation: number;
    readonly brokerRun: IJobBrokerRunContext;
    readonly signal: AbortSignal;
    readonly isCurrent: () => boolean;
}

export interface IRendererHeavyWorkSnapshot {
    readonly activeWindows: number;
    readonly pendingClaims: number;
    readonly parkedWindows: number;
    readonly activeWorkloads: readonly TRendererHeavyWorkload[];
}

export interface IRendererHeavyWorkControllerOptions {
    broker?: JobBroker;
    resources?: IJobResourceVector;
    parkedDjvuBytes?: number;
    memoryAdmissionTimeoutMs?: number;
    sendReclaimEvent?: (sender: IRendererHeavyWorkSender, event: IRendererHeavyWorkReclaimEvent) => void;
}

interface IPendingClaim {
    readonly cycleId: string;
    readonly epoch: number;
    readonly frame: IRendererHeavyWorkFrame | null;
    readonly workloads: Set<TRendererHeavyWorkload>;
    readonly workloadWaiters: Map<TRendererHeavyWorkload, number>;
    readonly brokerAbortController: AbortController;
    readonly grantResolvers: PromiseWithResolvers<IAcquireRendererHeavyWorkResult>;
    waiters: number;
    resumedParkedOnStart: boolean;
    settled: boolean;
}

interface IActiveClaim {
    readonly cycleId: string;
    readonly leaseId: string;
    readonly generation: number;
    readonly epoch: number;
    readonly frame: IRendererHeavyWorkFrame | null;
    readonly workloads: Set<TRendererHeavyWorkload>;
    readonly brokerRun: IJobBrokerRunContext;
    readonly scopeAbortController: AbortController;
    readonly doneResolvers: PromiseWithResolvers<void>;
    readonly brokerRunSettledResolvers: PromiseWithResolvers<void>;
    readonly leaseReleasedResolvers: PromiseWithResolvers<void>;
    pendingProofs: number;
    brokerRunSettled: boolean;
    retainDjvuDecoderOnSettle: boolean;
    navigationFenced: boolean;
    revoked: boolean;
}

interface IParkedClaim {
    readonly cycleId: string;
    readonly leaseId: string;
    readonly generation: number;
    readonly epoch: number;
    readonly frame: IRendererHeavyWorkFrame | null;
    readonly token: IJobBrokerParkedMemory;
    releaseInFlight: boolean;
    reclaimRequested: boolean;
    reclaimSent: boolean;
    deferredReclaimTimer: ReturnType<typeof setImmediate> | ReturnType<typeof setTimeout> | null;
}

interface IWindowLeaseState {
    readonly sender: IRendererHeavyWorkSender;
    readonly ownerId: string;
    epoch: number;
    lastFrame: IRendererHeavyWorkFrame | null;
    unsubscribeLifetime: (() => void) | null;
    navigationInProgress: boolean;
    active: IActiveClaim | null;
    drivingClaim: { readonly cycleId: string; readonly settled: Promise<void> } | null;
    settlingRetained: Promise<void> | null;
    readonly pendingByCycleId: Map<string, IPendingClaim>;
    parked: IParkedClaim | null;
}

function isSameFrame(left: IRendererHeavyWorkFrame | null, right: IRendererHeavyWorkFrame | null): boolean {
    if (left === right) {
        return true;
    }
    if (left === null || right === null) {
        return false;
    }
    if (
        typeof left.processId === 'number' &&
        typeof right.processId === 'number' &&
        typeof left.routingId === 'number' &&
        typeof right.routingId === 'number'
    ) {
        return left.processId === right.processId && left.routingId === right.routingId;
    }
    return false;
}

function toAbortError(signal: AbortSignal | undefined, fallbackMessage: string): Error {
    return signal?.reason instanceof Error ? signal.reason : createAbortError(fallbackMessage);
}

function waitForPromiseWithAbort(promise: Promise<void>, signal: AbortSignal): Promise<void> {
    if (signal.aborted) {
        return Promise.reject(toAbortError(signal, 'Renderer heavy work acquisition was canceled'));
    }
    return new Promise<void>((resolve, reject) => {
        let settled = false;
        const onAbort = () => {
            if (settled) {
                return;
            }
            settled = true;
            reject(toAbortError(signal, 'Renderer heavy work acquisition was canceled'));
        };
        signal.addEventListener('abort', onAbort, { once: true });
        void promise.then(
            () => {
                if (settled) {
                    return;
                }
                settled = true;
                signal.removeEventListener('abort', onAbort);
                resolve();
            },
            () => {
                if (settled) {
                    return;
                }
                settled = true;
                signal.removeEventListener('abort', onAbort);
                resolve();
            },
        );
    });
}

function defaultSendReclaimEvent(sender: IRendererHeavyWorkSender, event: IRendererHeavyWorkReclaimEvent) {
    if (sender.isDestroyed()) {
        return;
    }
    sender.send(RENDERER_HEAVY_WORK_RECLAIM_CHANNEL, event);
}

export class RendererHeavyWorkController {
    private readonly broker: JobBroker;
    private readonly resources: IJobResourceVector;
    private readonly parkedDjvuBytes: number;
    private readonly memoryAdmissionTimeoutMs: number;
    private readonly sendReclaimEvent: (sender: IRendererHeavyWorkSender, event: IRendererHeavyWorkReclaimEvent) => void;
    private readonly windows = new Map<IRendererHeavyWorkSender, IWindowLeaseState>();
    private readonly epochs = new WeakMap<IRendererHeavyWorkSender, number>();
    private readonly unregisterReclaimer: () => void;
    private generationCounter = 0;
    private brokerOwnerCounter = 0;
    private disposed = false;

    public constructor(options: IRendererHeavyWorkControllerOptions = {}) {
        this.broker = options.broker ?? mainJobBroker;
        this.resources = { ...(options.resources ?? RENDERER_HEAVY_WORK_RESOURCES) };
        this.parkedDjvuBytes = options.parkedDjvuBytes ?? RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES;
        this.memoryAdmissionTimeoutMs = options.memoryAdmissionTimeoutMs ?? JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS;
        this.sendReclaimEvent = options.sendReclaimEvent ?? defaultSendReclaimEvent;
        this.unregisterReclaimer = this.broker.registerMemoryReclaimer(() => this.handleMemoryPressure());
    }

    private resolveVerifiedFrame(
        sender: IRendererHeavyWorkSender,
        senderFrame: IRendererHeavyWorkFrame | null | undefined,
    ): IRendererHeavyWorkFrame | null {
        if (sender.isDestroyed()) {
            throw new Error('Renderer heavy work sender is destroyed');
        }
        if (senderFrame === null) {
            throw new Error('Renderer heavy work sender frame is unavailable');
        }
        const mainFrame = sender.mainFrame ?? null;
        if (senderFrame !== undefined && mainFrame !== null && !isSameFrame(senderFrame, mainFrame)) {
            throw new Error('Renderer heavy work is only available to the top-level main frame');
        }
        return senderFrame ?? mainFrame;
    }

    private isVerifiedReleaseSender(
        sender: IRendererHeavyWorkSender,
        senderFrame: IRendererHeavyWorkFrame | null | undefined,
    ): { valid: true; frame: IRendererHeavyWorkFrame | null } | { valid: false } {
        if (sender.isDestroyed() || senderFrame === null) {
            return { valid: false };
        }
        const mainFrame = sender.mainFrame ?? null;
        if (senderFrame !== undefined && mainFrame !== null && !isSameFrame(senderFrame, mainFrame)) {
            return { valid: false };
        }
        return { valid: true, frame: senderFrame ?? mainFrame };
    }

    private getOrCreateWindowState(sender: IRendererHeavyWorkSender, frame: IRendererHeavyWorkFrame | null): IWindowLeaseState {
        let state = this.windows.get(sender);
        if (!state) {
            const currentEpoch = this.epochs.get(sender) ?? 1;
            this.epochs.set(sender, currentEpoch);
            state = {
                sender,
                ownerId: createStableJobBrokerOwnerId(RENDERER_HEAVY_WORK_JOB_KIND, sender.id, 'window'),
                epoch: currentEpoch,
                lastFrame: frame,
                unsubscribeLifetime: null,
                navigationInProgress: false,
                active: null,
                drivingClaim: null,
                settlingRetained: null,
                pendingByCycleId: new Map(),
                parked: null,
            };
            this.windows.set(sender, state);
        } else if (frame !== null && state.lastFrame !== null && !isSameFrame(frame, state.lastFrame)) {
            // Top-level main frame swapped without an intervening navigation event: fence the old document first
            // while keeping the window state registered for the replacement frame.
            state.navigationInProgress = false;
            this.fenceWindow(state, 'main-frame-swapped', false, false);
            state.lastFrame = frame;
            if (this.windows.get(sender) !== state) {
                this.windows.set(sender, state);
            }
        } else if (state.lastFrame === null && frame !== null) {
            state.lastFrame = frame;
        }
        this.ensureLifetimeSubscription(state);
        return state;
    }

    private ensureLifetimeSubscription(state: IWindowLeaseState) {
        if (state.unsubscribeLifetime !== null) {
            return;
        }
        const unsubscribeLifetimeEnd = onSenderLifetimeEnd(
            state.sender,
            (end) => {
                if (end === 'main-frame-navigation') {
                    this.handleNavigationStart(state);
                    return;
                }
                state.navigationInProgress = false;
                this.fenceWindow(state, end, true);
            },
            { navigation: true },
        );
        const onDidNavigate = () => {
            this.handleNavigationCommit(state);
        };
        const onDidFailLoad = (
            _event: unknown,
            _errorCode: number,
            _errorDescription: string,
            _validatedURL: string,
            isMainFrame: boolean,
        ) => {
            if (isMainFrame !== false) {
                this.handleNavigationCancel(state);
            }
        };
        const onDidStopLoading = () => {
            this.handleNavigationCancel(state);
        };
        state.sender.on('did-navigate', onDidNavigate);
        state.sender.on('did-fail-load', onDidFailLoad);
        state.sender.on('did-stop-loading', onDidStopLoading);
        state.unsubscribeLifetime = () => {
            unsubscribeLifetimeEnd();
            state.sender.removeListener('did-navigate', onDidNavigate);
            state.sender.removeListener('did-fail-load', onDidFailLoad);
            state.sender.removeListener('did-stop-loading', onDidStopLoading);
        };
    }

    private clearDeferredReclaimTimer(parked: IParkedClaim) {
        if (parked.deferredReclaimTimer === null) {
            return;
        }
        if (typeof clearImmediate === 'function') {
            clearImmediate(parked.deferredReclaimTimer as ReturnType<typeof setImmediate>);
        } else {
            clearTimeout(parked.deferredReclaimTimer as ReturnType<typeof setTimeout>);
        }
        parked.deferredReclaimTimer = null;
    }

    private clearParkedClaim(state: IWindowLeaseState, releaseToken: boolean) {
        const parked = state.parked;
        if (parked === null) {
            return;
        }
        state.parked = null;
        this.clearDeferredReclaimTimer(parked);
        if (releaseToken) {
            parked.token.release();
        }
    }

    private setParkedClaim(state: IWindowLeaseState, next: IParkedClaim) {
        if (state.parked !== null && state.parked !== next) {
            this.clearParkedClaim(state, true);
        }
        state.parked = next;
    }

    private pruneWindowIfIdle(state: IWindowLeaseState) {
        if (
            state.active !== null ||
            state.drivingClaim !== null ||
            state.pendingByCycleId.size > 0 ||
            state.parked !== null ||
            state.settlingRetained !== null ||
            state.navigationInProgress
        ) {
            return;
        }
        state.unsubscribeLifetime?.();
        state.unsubscribeLifetime = null;
        if (this.windows.get(state.sender) === state) {
            this.windows.delete(state.sender);
        }
    }

    private handleNavigationStart(state: IWindowLeaseState) {
        state.navigationInProgress = true;
        const abortReason = createAbortError('Renderer heavy work fenced: main-frame-navigation');

        for (const pending of [...state.pendingByCycleId.values()]) {
            state.pendingByCycleId.delete(pending.cycleId);
            pending.settled = true;
            if (!pending.brokerAbortController.signal.aborted) {
                pending.brokerAbortController.abort(abortReason);
            }
            pending.grantResolvers.reject(abortReason);
        }

        if (state.active !== null) {
            const wasFenced = state.active.navigationFenced;
            state.active.navigationFenced = true;
            if (!state.active.scopeAbortController.signal.aborted) {
                state.active.scopeAbortController.abort(abortReason);
            }
            if (!wasFenced && !this.disposed && !state.sender.isDestroyed()) {
                try {
                    this.sendReclaimEvent(state.sender, {
                        cycleId: state.active.cycleId,
                        leaseId: state.active.leaseId,
                        generation: state.active.generation,
                        reason: 'navigation-fenced',
                    });
                } catch {
                    // Best-effort fence notification; ignore torn-down transport.
                }
            }
        }
        // Keep active and parked broker charges intact until navigation commits,
        // the window/process ends, or the surviving document explicitly retires its work.
    }

    private handleNavigationCommit(state: IWindowLeaseState) {
        state.navigationInProgress = false;
        this.fenceWindow(state, 'main-frame-navigation', false);
    }

    private handleNavigationCancel(state: IWindowLeaseState) {
        if (!state.navigationInProgress) {
            return;
        }
        state.navigationInProgress = false;
        // Keep existing active/parked charges intact until the surviving document retires them.
        this.pruneWindowIfIdle(state);
    }

    private fenceWindow(state: IWindowLeaseState, reason: string, removeWindow: boolean, pruneIfIdle = true) {
        const nextEpoch = state.epoch + 1;
        state.epoch = nextEpoch;
        this.epochs.set(state.sender, nextEpoch);
        const abortReason = createAbortError(`Renderer heavy work fenced: ${reason}`);

        for (const pending of [...state.pendingByCycleId.values()]) {
            state.pendingByCycleId.delete(pending.cycleId);
            pending.settled = true;
            if (!pending.brokerAbortController.signal.aborted) {
                pending.brokerAbortController.abort(abortReason);
            }
            pending.grantResolvers.reject(abortReason);
        }

        if (state.active !== null) {
            const active = state.active;
            state.active = null;
            active.revoked = true;
            active.retainDjvuDecoderOnSettle = false;
            if (!active.scopeAbortController.signal.aborted) {
                active.scopeAbortController.abort(abortReason);
            }
            active.doneResolvers.resolve();
        }

        this.clearParkedClaim(state, true);

        if (removeWindow) {
            state.navigationInProgress = false;
            state.unsubscribeLifetime?.();
            state.unsubscribeLifetime = null;
            if (this.windows.get(state.sender) === state) {
                this.windows.delete(state.sender);
            }
        } else if (pruneIfIdle) {
            this.pruneWindowIfIdle(state);
        }
    }

    private emitReclaimForParked(state: IWindowLeaseState, parked: IParkedClaim) {
        if (this.disposed || state.parked !== parked || parked.reclaimSent || !parked.token.live || parked.token.pinned) {
            return;
        }
        if (state.sender.isDestroyed()) {
            this.clearParkedClaim(state, true);
            this.pruneWindowIfIdle(state);
            return;
        }
        parked.reclaimSent = true;
        try {
            this.sendReclaimEvent(state.sender, {
                cycleId: parked.cycleId,
                leaseId: parked.leaseId,
                generation: parked.generation,
            });
        } catch (error) {
            logger.warn('Failed to send renderer heavy work memory reclaim event', {
                senderId: state.sender.id,
                cycleId: parked.cycleId,
                error: getErrorMessage(error),
            });
            if (state.parked === parked) {
                this.clearParkedClaim(state, true);
                this.pruneWindowIfIdle(state);
            }
        }
    }

    private finishParkedRelease(state: IWindowLeaseState, parked: IParkedClaim | null) {
        if (parked === null || !parked.releaseInFlight) {
            return;
        }
        parked.releaseInFlight = false;
        if (!parked.reclaimRequested || state.parked !== parked || parked.reclaimSent || this.disposed) {
            return;
        }
        // Defer immediate reclaim past the release IPC reply turn so the renderer records
        // its parked cycle before receiving the reclaim notification.
        const onDeferredTick = () => {
            parked.deferredReclaimTimer = null;
            this.emitReclaimForParked(state, parked);
        };
        parked.deferredReclaimTimer = typeof setImmediate === 'function' ? setImmediate(onDeferredTick) : setTimeout(onDeferredTick, 0);
    }

    private handleMemoryPressure() {
        for (const state of [...this.windows.values()]) {
            const parked = state.parked;
            if (parked === null) {
                continue;
            }
            if (!parked.token.live || parked.token.pinned || parked.reclaimSent) {
                continue;
            }
            if (state.sender.isDestroyed()) {
                this.clearParkedClaim(state, true);
                this.pruneWindowIfIdle(state);
                continue;
            }
            if (parked.releaseInFlight) {
                parked.reclaimRequested = true;
                continue;
            }
            if (state.settlingRetained !== null && state.pendingByCycleId.size > 0) {
                // A pending acquire for this same window is about to resume this parked token
                // on the next microtask once the retained native proof settles.
                continue;
            }
            this.emitReclaimForParked(state, parked);
        }
    }

    private retirePendingWaiterWorkload(
        state: IWindowLeaseState,
        pending: IPendingClaim,
        workload: TRendererHeavyWorkload,
        grantedLeaseId?: string,
    ) {
        const remaining = Math.max(0, (pending.workloadWaiters.get(workload) ?? 0) - 1);
        if (remaining === 0) {
            pending.workloadWaiters.delete(workload);
            pending.workloads.delete(workload);
            if (grantedLeaseId !== undefined && state.active?.leaseId === grantedLeaseId) {
                state.active.workloads.delete(workload);
            }
        } else {
            pending.workloadWaiters.set(workload, remaining);
        }
    }

    private awaitPendingClaim(
        state: IWindowLeaseState,
        pending: IPendingClaim,
        workload: TRendererHeavyWorkload,
        signal: AbortSignal | undefined,
    ): Promise<IAcquireRendererHeavyWorkResult> {
        if (signal?.aborted) {
            return Promise.reject(toAbortError(signal, 'Renderer heavy work acquisition was canceled'));
        }
        pending.waiters += 1;
        pending.workloadWaiters.set(workload, (pending.workloadWaiters.get(workload) ?? 0) + 1);
        pending.workloads.add(workload);
        return new Promise<IAcquireRendererHeavyWorkResult>((resolve, reject) => {
            let done = false;
            const onAbort = () => {
                if (done) {
                    return;
                }
                done = true;
                pending.waiters = Math.max(0, pending.waiters - 1);
                this.retirePendingWaiterWorkload(state, pending, workload);
                const abortError = toAbortError(signal, 'Renderer heavy work acquisition was canceled');
                if (pending.waiters === 0 && !pending.settled) {
                    pending.settled = true;
                    if (state.pendingByCycleId.get(pending.cycleId) === pending) {
                        state.pendingByCycleId.delete(pending.cycleId);
                    }
                    if (!pending.brokerAbortController.signal.aborted) {
                        pending.brokerAbortController.abort(abortError);
                    }
                    this.pruneWindowIfIdle(state);
                }
                reject(abortError);
            };
            signal?.addEventListener('abort', onAbort, { once: true });
            void pending.grantResolvers.promise.then(
                (granted) => {
                    signal?.removeEventListener('abort', onAbort);
                    if (done) {
                        return;
                    }
                    done = true;
                    pending.waiters = Math.max(0, pending.waiters - 1);
                    if (signal?.aborted) {
                        this.retirePendingWaiterWorkload(state, pending, workload, granted.leaseId);
                        const abortError = toAbortError(signal, 'Renderer heavy work acquisition was canceled');
                        if (pending.waiters === 0 && state.active?.leaseId === granted.leaseId) {
                            void this.release(
                                state.sender,
                                {
                                    cycleId: granted.cycleId,
                                    leaseId: granted.leaseId,
                                    retainDjvuDecoder: pending.resumedParkedOnStart,
                                },
                                { senderFrame: pending.frame },
                            );
                        }
                        reject(abortError);
                        return;
                    }
                    resolve(granted);
                },
                (error: unknown) => {
                    signal?.removeEventListener('abort', onAbort);
                    if (done) {
                        return;
                    }
                    done = true;
                    pending.waiters = Math.max(0, pending.waiters - 1);
                    this.retirePendingWaiterWorkload(state, pending, workload);
                    reject(error);
                },
            );
        });
    }

    public acquire(
        sender: IRendererHeavyWorkSender,
        request: IAcquireRendererHeavyWorkRequest,
        options: IRendererHeavyWorkAcquireOptions = {},
    ): Promise<IAcquireRendererHeavyWorkResult> {
        if (this.disposed) {
            return Promise.reject(createAbortError('Renderer heavy work controller is disposed'));
        }
        const signal = options.signal ?? getCurrentMainOperationCancellationSignal();
        if (signal?.aborted) {
            return Promise.reject(toAbortError(signal, 'Renderer heavy work acquisition was canceled'));
        }
        let frame: IRendererHeavyWorkFrame | null;
        try {
            frame = this.resolveVerifiedFrame(sender, options.senderFrame);
        } catch (error) {
            return Promise.reject(error);
        }

        const state = this.getOrCreateWindowState(sender, frame);
        if (state.navigationInProgress) {
            return Promise.reject(createAbortError('Renderer heavy work fenced during main-frame navigation'));
        }
        if (state.active !== null && state.active.navigationFenced) {
            return Promise.reject(createAbortError('Renderer heavy work must retire fenced previous work before acquiring'));
        }
        const capturedEpoch = state.epoch;
        const capturedFrame = frame;

        if (
            state.active !== null &&
            state.active.cycleId === request.cycleId &&
            state.active.epoch === capturedEpoch &&
            (capturedFrame === null || state.active.frame === null || isSameFrame(capturedFrame, state.active.frame))
        ) {
            state.active.workloads.add(request.workload);
            return Promise.resolve({
                cycleId: state.active.cycleId,
                leaseId: state.active.leaseId,
                generation: state.active.generation,
            });
        }

        const existingPending = state.pendingByCycleId.get(request.cycleId);
        if (
            existingPending !== undefined &&
            !existingPending.settled &&
            existingPending.epoch === capturedEpoch &&
            (capturedFrame === null || existingPending.frame === null || isSameFrame(capturedFrame, existingPending.frame))
        ) {
            return this.awaitPendingClaim(state, existingPending, request.workload, signal);
        }

        const pending: IPendingClaim = {
            cycleId: request.cycleId,
            epoch: capturedEpoch,
            frame: capturedFrame,
            workloads: new Set([request.workload]),
            workloadWaiters: new Map(),
            brokerAbortController: new AbortController(),
            grantResolvers: Promise.withResolvers<IAcquireRendererHeavyWorkResult>(),
            waiters: 0,
            resumedParkedOnStart: false,
            settled: false,
        };
        // Prevent unhandled rejection when all waiters abort before broker.run rejects.
        pending.grantResolvers.promise.catch(() => undefined);
        state.pendingByCycleId.set(request.cycleId, pending);

        const resultPromise = this.awaitPendingClaim(state, pending, request.workload, signal);
        void this.drivePendingClaim(state, pending);
        return resultPromise;
    }

    private async drivePendingClaim(state: IWindowLeaseState, pending: IPendingClaim): Promise<void> {
        const { sender } = state;
        const { epoch: capturedEpoch, frame: capturedFrame } = pending;
        const brokerRunSettledResolvers = Promise.withResolvers<void>();
        let parkedToResume: IParkedClaim | null = null;
        let activeRef: IActiveClaim | null = null;
        let stagedParked: IParkedClaim | null = null;

        try {
            // Wait for any previous cycle (including any in-flight broker claim or retained
            // native termination proof) on this window to settle so at most one active broker
            // claim exists per window and any parked DjVu token is visible to resumeParked.
            while (
                (state.active !== null && state.active.cycleId !== pending.cycleId) ||
                (state.drivingClaim !== null && state.drivingClaim.cycleId !== pending.cycleId) ||
                state.settlingRetained !== null
            ) {
                const blocker =
                    state.active !== null && state.active.cycleId !== pending.cycleId
                        ? state.active.brokerRunSettledResolvers.promise
                        : state.drivingClaim !== null && state.drivingClaim.cycleId !== pending.cycleId
                          ? state.drivingClaim.settled
                          : state.settlingRetained!;
                await waitForPromiseWithAbort(blocker, pending.brokerAbortController.signal);
                if (state.epoch !== capturedEpoch || state.navigationInProgress || sender.isDestroyed()) {
                    throw createAbortError('Renderer heavy work fenced before broker admission');
                }
            }

            if (pending.brokerAbortController.signal.aborted || pending.waiters <= 0) {
                throw toAbortError(pending.brokerAbortController.signal, 'Renderer heavy work acquisition was canceled');
            }
            if (state.epoch !== capturedEpoch || state.navigationInProgress || sender.isDestroyed()) {
                throw createAbortError('Renderer heavy work fenced before broker admission');
            }

            state.drivingClaim = {
                cycleId: pending.cycleId,
                settled: brokerRunSettledResolvers.promise,
            };

            if (
                state.parked !== null &&
                state.parked.epoch === capturedEpoch &&
                state.parked.token.live &&
                !state.parked.token.attached &&
                (capturedFrame === null || state.parked.frame === null || isSameFrame(capturedFrame, state.parked.frame))
            ) {
                parkedToResume = state.parked;
                pending.resumedParkedOnStart = true;
            }

            // Use a per-attempt broker owner ID while enforcing the single-active-claim-per-window
            // invariant via `drivingClaim`/`active`/`settlingRetained` above, so a permanently retained
            // unproven-termination memory charge still counts against broker capacity without
            // wedging unrelated future work in this window behind `perOwnerLimit: 1`.
            const attemptOwnerId = createStableJobBrokerOwnerId(
                RENDERER_HEAVY_WORK_JOB_KIND,
                sender.id,
                `window:${String(++this.brokerOwnerCounter)}`,
            );

            await this.broker.run(
                {
                    ownerId: attemptOwnerId,
                    kind: RENDERER_HEAVY_WORK_JOB_KIND,
                    priority: 'visible',
                    admissionClass: 'interactive',
                    resources: { ...this.resources },
                    perOwnerLimit: 1,
                    memoryAdmissionTimeoutMs: this.memoryAdmissionTimeoutMs,
                    signal: pending.brokerAbortController.signal,
                    ...(parkedToResume ? { resumeParked: parkedToResume.token } : {}),
                },
                async (brokerRun) => {
                    const frameStillCurrent =
                        capturedFrame === null || sender.mainFrame === undefined || isSameFrame(capturedFrame, sender.mainFrame);
                    if (
                        pending.brokerAbortController.signal.aborted ||
                        pending.waiters <= 0 ||
                        state.epoch !== capturedEpoch ||
                        state.navigationInProgress ||
                        (state.active !== null && state.active.navigationFenced) ||
                        sender.isDestroyed() ||
                        !frameStillCurrent
                    ) {
                        // Never install stale state on a late grant. If the document
                        // or window ended, drop any staged parked memory carried from resumeParked.
                        if (state.epoch !== capturedEpoch || sender.isDestroyed() || !frameStillCurrent) {
                            if (this.broker.isRunningLease(brokerRun.lease)) {
                                this.broker.stageParkedMemory(brokerRun.lease, 0);
                            }
                            if (parkedToResume !== null && state.parked === parkedToResume) {
                                this.clearParkedClaim(state, false);
                            }
                        }
                        return;
                    }

                    if (state.parked !== null) {
                        // Detach the resumed parked token (now owned by brokerRun's staged park),
                        // or release any superseded/stale parked token so zero bytes can leak.
                        this.clearParkedClaim(state, state.parked !== parkedToResume);
                    }

                    const generation = ++this.generationCounter;
                    const leaseId = `rhw-${sender.id}-${generation}`;
                    const leaseReleasedResolvers = Promise.withResolvers<void>();
                    const active: IActiveClaim = {
                        cycleId: pending.cycleId,
                        leaseId,
                        generation,
                        epoch: capturedEpoch,
                        frame: capturedFrame,
                        workloads: new Set(pending.workloads),
                        brokerRun: undefined as unknown as IJobBrokerRunContext,
                        scopeAbortController: new AbortController(),
                        doneResolvers: Promise.withResolvers<void>(),
                        brokerRunSettledResolvers,
                        leaseReleasedResolvers,
                        pendingProofs: 0,
                        brokerRunSettled: false,
                        retainDjvuDecoderOnSettle: false,
                        navigationFenced: false,
                        revoked: false,
                    };
                    const trackTerminationProof = (proof: Promise<boolean>) => {
                        active.pendingProofs += 1;
                        void proof
                            .catch(() => false)
                            .then(() => {
                                active.pendingProofs = Math.max(0, active.pendingProofs - 1);
                                if (active.brokerRunSettled && active.pendingProofs === 0) {
                                    active.leaseReleasedResolvers.resolve();
                                }
                            });
                    };
                    const rawProofSink = brokerRun.leaseTerminationProof ?? brokerRun.onTerminationProof;
                    const wrappedBrokerRun: IJobBrokerRunContext = {
                        broker: brokerRun.broker,
                        lease: brokerRun.lease,
                        onTerminationProof: (proof) => {
                            try {
                                brokerRun.onTerminationProof(proof);
                            } finally {
                                trackTerminationProof(proof);
                            }
                        },
                        leaseTerminationProof: (proof) => {
                            try {
                                rawProofSink(proof);
                            } finally {
                                trackTerminationProof(proof);
                            }
                        },
                    };
                    (active as { brokerRun: IJobBrokerRunContext }).brokerRun = wrappedBrokerRun;
                    activeRef = active;
                    state.active = active;
                    pending.settled = true;
                    if (state.pendingByCycleId.get(pending.cycleId) === pending) {
                        state.pendingByCycleId.delete(pending.cycleId);
                    }

                    pending.grantResolvers.resolve({
                        cycleId: active.cycleId,
                        leaseId: active.leaseId,
                        generation: active.generation,
                    });

                    await active.doneResolvers.promise;

                    if (state.active === active) {
                        state.active = null;
                    }

                    const canStageParked =
                        active.retainDjvuDecoderOnSettle &&
                        !active.revoked &&
                        state.epoch === capturedEpoch &&
                        !sender.isDestroyed() &&
                        this.broker.isRunningLease(brokerRun.lease);

                    if (canStageParked) {
                        const parkedToken = this.broker.stageParkedMemory(brokerRun.lease, this.parkedDjvuBytes);
                        stagedParked = {
                            cycleId: active.cycleId,
                            leaseId: active.leaseId,
                            generation: active.generation,
                            epoch: capturedEpoch,
                            frame: capturedFrame,
                            token: parkedToken,
                            releaseInFlight: true,
                            reclaimRequested: false,
                            reclaimSent: false,
                            deferredReclaimTimer: null,
                        };
                        this.setParkedClaim(state, stagedParked);
                    } else if (this.broker.isRunningLease(brokerRun.lease)) {
                        // Explicitly clear any staged park carried forward from resumeParked.
                        this.broker.stageParkedMemory(brokerRun.lease, 0);
                    }
                },
            );

            if (!pending.settled) {
                pending.settled = true;
                if (state.pendingByCycleId.get(pending.cycleId) === pending) {
                    state.pendingByCycleId.delete(pending.cycleId);
                }
                pending.grantResolvers.reject(createAbortError('Renderer heavy work lease acquisition was superseded'));
            }
        } catch (error) {
            pending.settled = true;
            if (state.pendingByCycleId.get(pending.cycleId) === pending) {
                state.pendingByCycleId.delete(pending.cycleId);
            }
            if (parkedToResume !== null && state.parked === parkedToResume && !parkedToResume.token.live) {
                this.clearParkedClaim(state, false);
            }
            pending.grantResolvers.reject(error instanceof Error ? error : new Error(getErrorMessage(error)));
            if (state.parked !== null && state.parked.token.live && !state.parked.reclaimSent && state.pendingByCycleId.size === 0) {
                this.broker.recheck();
            }
        } finally {
            if (state.drivingClaim?.cycleId === pending.cycleId) {
                state.drivingClaim = null;
            }
            if (activeRef !== null) {
                const settledActive: IActiveClaim = activeRef;
                settledActive.brokerRunSettled = true;
                if (settledActive.pendingProofs === 0 || !this.broker.isActive(settledActive.brokerRun.lease)) {
                    settledActive.leaseReleasedResolvers.resolve();
                } else {
                    const settlingPromise = settledActive.leaseReleasedResolvers.promise;
                    state.settlingRetained = settlingPromise;
                    void settlingPromise.finally(() => {
                        if (state.settlingRetained === settlingPromise) {
                            state.settlingRetained = null;
                        }
                        this.pruneWindowIfIdle(state);
                    });
                }
            }
            this.finishParkedRelease(state, stagedParked);
            brokerRunSettledResolvers.resolve();
            this.pruneWindowIfIdle(state);
        }
    }

    public async release(
        sender: IRendererHeavyWorkSender,
        request: IReleaseRendererHeavyWorkRequest,
        options: IRendererHeavyWorkReleaseOptions = {},
    ): Promise<boolean> {
        const verified = this.isVerifiedReleaseSender(sender, options.senderFrame);
        if (!verified.valid) {
            return false;
        }
        const state = this.windows.get(sender);
        if (!state) {
            return false;
        }
        const { frame } = verified;

        if (request.workload !== undefined) {
            if (
                state.active !== null &&
                state.active.cycleId === request.cycleId &&
                (request.leaseId === undefined || state.active.leaseId === request.leaseId) &&
                (frame === null || state.active.frame === null || isSameFrame(frame, state.active.frame))
            ) {
                state.active.workloads.delete(request.workload);
                return true;
            }
            if (request.leaseId === undefined) {
                const pending = state.pendingByCycleId.get(request.cycleId);
                if (
                    pending !== undefined &&
                    !pending.settled &&
                    (frame === null || pending.frame === null || isSameFrame(frame, pending.frame))
                ) {
                    pending.workloads.delete(request.workload);
                    pending.workloadWaiters.delete(request.workload);
                    return true;
                }
            }
            return false;
        }

        if (
            state.active !== null &&
            state.active.cycleId === request.cycleId &&
            (request.leaseId === undefined || state.active.leaseId === request.leaseId) &&
            (frame === null || state.active.frame === null || isSameFrame(frame, state.active.frame))
        ) {
            const active = state.active;
            state.active = null;
            active.retainDjvuDecoderOnSettle = request.retainDjvuDecoder;
            if (!active.scopeAbortController.signal.aborted) {
                active.scopeAbortController.abort(createAbortError('Renderer heavy work lease released'));
            }
            active.doneResolvers.resolve();
            await active.brokerRunSettledResolvers.promise;
            this.pruneWindowIfIdle(state);
            return true;
        }

        if (request.leaseId === undefined) {
            const pending = state.pendingByCycleId.get(request.cycleId);
            if (
                pending !== undefined &&
                !pending.settled &&
                (frame === null || pending.frame === null || isSameFrame(frame, pending.frame))
            ) {
                pending.settled = true;
                state.pendingByCycleId.delete(request.cycleId);
                const abortError = createAbortError('Renderer heavy work acquisition was canceled');
                if (!pending.brokerAbortController.signal.aborted) {
                    pending.brokerAbortController.abort(abortError);
                }
                pending.grantResolvers.reject(abortError);
                this.pruneWindowIfIdle(state);
                return false;
            }
        }

        if (
            state.parked !== null &&
            state.parked.cycleId === request.cycleId &&
            (request.leaseId === undefined || state.parked.leaseId === request.leaseId) &&
            (frame === null || state.parked.frame === null || isSameFrame(frame, state.parked.frame))
        ) {
            if (!request.retainDjvuDecoder) {
                this.clearParkedClaim(state, true);
                this.pruneWindowIfIdle(state);
            }
            return true;
        }

        return false;
    }

    /**
     * Returns the currently running broker run context for `sender` so
     * authorized native preview-input children run under the window's active
     * coarse lease without acquiring a second broker grant.
     */
    public getActiveRunContext(
        sender: IRendererHeavyWorkSender,
        options: IRendererHeavyWorkLookupOptions = {},
    ): IActiveRendererHeavyWorkLease | null {
        const verified = this.isVerifiedReleaseSender(sender, options.senderFrame);
        if (!verified.valid) {
            return null;
        }
        const state = this.windows.get(sender);
        const active = state?.active ?? null;
        if (state === undefined || active === null || active.revoked || active.navigationFenced) {
            return null;
        }
        if (options.leaseId !== undefined && active.leaseId !== options.leaseId) {
            return null;
        }
        if (options.generation !== undefined && active.generation !== options.generation) {
            return null;
        }
        if (verified.frame !== null && active.frame !== null && !isSameFrame(verified.frame, active.frame)) {
            return null;
        }
        if (!this.broker.isRunningLease(active.brokerRun.lease)) {
            return null;
        }
        return {
            cycleId: active.cycleId,
            leaseId: active.leaseId,
            generation: active.generation,
            brokerRun: active.brokerRun,
            signal: active.scopeAbortController.signal,
            isCurrent: () =>
                state.active === active &&
                !active.revoked &&
                !active.navigationFenced &&
                state.epoch === active.epoch &&
                !sender.isDestroyed() &&
                this.broker.isRunningLease(active.brokerRun.lease),
        };
    }

    /**
     * Synchronous view of queued or active renderer heavy work, used by
     * Detect All's background yield hint without maintaining a second preview
     * registry.
     */
    public hasActiveWork(workload?: TRendererHeavyWorkload): boolean {
        for (const state of this.windows.values()) {
            if (state.active !== null && !state.active.navigationFenced && !state.active.revoked) {
                if (workload === undefined || state.active.workloads.has(workload)) {
                    return true;
                }
            }
            for (const pending of state.pendingByCycleId.values()) {
                if (!pending.settled && (workload === undefined || pending.workloads.has(workload))) {
                    return true;
                }
            }
        }
        return false;
    }

    public getSnapshot(): IRendererHeavyWorkSnapshot {
        let activeWindows = 0;
        let pendingClaims = 0;
        let parkedWindows = 0;
        const workloads = new Set<TRendererHeavyWorkload>();
        for (const state of this.windows.values()) {
            if (state.active !== null) {
                activeWindows += 1;
                if (!state.active.navigationFenced && !state.active.revoked) {
                    for (const workload of state.active.workloads) {
                        workloads.add(workload);
                    }
                }
            }
            for (const pending of state.pendingByCycleId.values()) {
                if (!pending.settled) {
                    pendingClaims += 1;
                    for (const workload of pending.workloads) {
                        workloads.add(workload);
                    }
                }
            }
            if (state.parked !== null && state.parked.token.live) {
                parkedWindows += 1;
            }
        }
        return {
            activeWindows,
            pendingClaims,
            parkedWindows,
            activeWorkloads: [...workloads],
        };
    }

    public dispose(): void {
        this.disposed = true;
        this.unregisterReclaimer();
        for (const state of [...this.windows.values()]) {
            this.fenceWindow(state, 'controller-disposed', true);
        }
    }
}

export const rendererHeavyWorkController = new RendererHeavyWorkController();

export function acquireRendererHeavyWork(
    sender: IRendererHeavyWorkSender,
    request: IAcquireRendererHeavyWorkRequest,
    options?: IRendererHeavyWorkAcquireOptions,
) {
    return rendererHeavyWorkController.acquire(sender, request, options);
}

export function releaseRendererHeavyWork(
    sender: IRendererHeavyWorkSender,
    request: IReleaseRendererHeavyWorkRequest,
    options?: IRendererHeavyWorkReleaseOptions,
) {
    return rendererHeavyWorkController.release(sender, request, options);
}

export function getActiveRendererHeavyWorkRunContext(
    sender: IRendererHeavyWorkSender,
    options?: IRendererHeavyWorkLookupOptions,
) {
    return rendererHeavyWorkController.getActiveRunContext(sender, options);
}

export function hasActiveRendererHeavyWork(workload?: TRendererHeavyWorkload) {
    return rendererHeavyWorkController.hasActiveWork(workload);
}
