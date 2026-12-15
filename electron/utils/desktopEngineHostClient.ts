import { EventEmitter } from 'node:events';
import { dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as electron from 'electron';
import { assertNever } from '@contracts/assertNever';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    HOST_EMPTY_ENGINE_HOST_KEEPALIVE_STANDARD_MS,
    resolveEngineHostRetention,
    type THostMemoryPressureLevel,
} from '@contracts/hostResourceProfile';
import { createAbortError } from '@contracts/isAbortError';
import {
    getConfiguredHostTotalRamBytes,
    getHostMemoryPressureLevel,
    onHostMemoryPressureChange,
} from '@electron/resources/hostMemoryPressureMonitor';
import { createLogger } from '@electron/utils/createLogger';
import {
    DESKTOP_ENGINE_HOST_SERVICE_NAMES,
    DesktopEngineHostDisplacedError,
    DesktopEngineHostExitError,
    DesktopEngineHostProtocolError,
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    isDesktopEngineLaneKindForFamily,
    normalizeDesktopEngineLaneStartDescriptor,
    readAttributableDesktopEngineFrameIds,
    reconstructDesktopEngineError,
    type IDesktopEngineLaneStartDescriptor,
    type TDesktopEngineFamily,
    type TDesktopEngineHostRequest,
    type TDesktopEngineLaneKind,
} from '@electron/utils/desktopEngineHostProtocol';
import { resolveUnpackedWorkerPath } from '@electron/utils/workerTask';

const __dirname = dirname(fileURLToPath(import.meta.url));
const log = createLogger('desktop-engine-host');

/** Shared keepalive for an idle family utility process holding only compiled WASM module caches. */
export const DESKTOP_ENGINE_HOST_IDLE_KEEPALIVE_MS = HOST_EMPTY_ENGINE_HOST_KEEPALIVE_STANDARD_MS;

export function resolveDesktopEngineHostIdleKeepaliveMs(totalRamBytes = getConfiguredHostTotalRamBytes()): number {
    return resolveEngineHostRetention(totalRamBytes).emptyKeepaliveMs;
}

/** Bound before escalating an unconfirmed lane end or host shutdown to a forced process kill. */
export const DESKTOP_ENGINE_HOST_EXIT_GRACE_MS = 5_000;

export interface IDesktopEngineFamilyIdleLanePolicy {
    /** True when the family holds at least one idle, unpinned, session-free lane that may be retired. */
    hasReclaimableIdleLanes(): boolean;
    /** True when the family holds any busy lane, pinned resume, or live session that must not be evicted. */
    hasProtectedLanes(): boolean;
    /** Retires evictable idle lanes only, leaving protected lanes untouched. */
    reclaimIdleLanes(): void;
}

export interface IDesktopEngineUtilityProcess {
    readonly pid: number | undefined;
    postMessage(message: unknown): void;
    kill(): boolean;
    on(event: 'message', listener: (value: unknown) => void): unknown;
    on(event: 'error', listener: (type: string, location: string) => void): unknown;
    once(event: 'spawn', listener: () => void): unknown;
    once(event: 'exit', listener: (code: number) => void): unknown;
}

export type TDesktopEngineUtilityProcessFork = (
    modulePath: string,
    args: string[],
    options: { serviceName: string; stdio: 'ignore' },
) => IDesktopEngineUtilityProcess;

export interface IDesktopEngineHostClock {
    now(): number;
    setTimeout(callback: () => void, ms: number): NodeJS.Timeout;
    clearTimeout(timer: NodeJS.Timeout | undefined): void;
}

export interface IDesktopEngineLaneReadyInfo {
    details?: Record<string, unknown> | undefined;
}

export interface IDesktopEngineLaneReplyMeta {
    requestId?: number | undefined;
    progress?: boolean | undefined;
}

export interface IOpenDesktopEngineLaneOptions {
    signal?: AbortSignal | undefined;
    startupTimeoutMs?: number | undefined;
    /** Optional shorter grace before escalating an unconfirmed lane end (capped at 5s). */
    endGraceMs?: number | undefined;
}

/**
 * One logical lane inside a family utility process. Callers can bind listeners
 * immediately, wait for `ready`, send bounded plain requests or cancel frames,
 * inspect the first `failure`, and await `exitProof` before reclaiming files or
 * broker leases.
 */
export interface IDesktopEngineLane {
    readonly id: number;
    readonly family: TDesktopEngineFamily;
    readonly kind: TDesktopEngineLaneKind;
    readonly ready: Promise<IDesktopEngineLaneReadyInfo>;
    readonly failure: Error | undefined;
    readonly exited: boolean;
    readonly exitProof: Promise<number>;
    postMessage(message: unknown, options?: { requestId?: number | undefined }): void;
    cancel(options?: { requestId?: number | undefined; reason?: string | undefined; message?: unknown }): void;
    terminate(): Promise<number>;
    on(event: 'message', listener: (message: unknown, meta: IDesktopEngineLaneReplyMeta) => void): this;
    on(event: 'error', listener: (error: Error) => void): this;
    on(event: 'exit', listener: (code: number) => void): this;
    once(event: 'message', listener: (message: unknown, meta: IDesktopEngineLaneReplyMeta) => void): this;
    once(event: 'error', listener: (error: Error) => void): this;
    once(event: 'exit', listener: (code: number) => void): this;
    off(event: 'message', listener: (message: unknown, meta: IDesktopEngineLaneReplyMeta) => void): this;
    off(event: 'error', listener: (error: Error) => void): this;
    off(event: 'exit', listener: (code: number) => void): this;
    removeAllListeners(event?: 'message' | 'online' | 'exit' | 'error'): this;
}

export interface IDesktopEngineHostControllerOptions {
    family: TDesktopEngineFamily;
    hostPath?: string | undefined;
    fork?: TDesktopEngineUtilityProcessFork | undefined;
    clock?: IDesktopEngineHostClock | undefined;
    idleKeepaliveMs?: number | undefined;
    resolveIdleKeepaliveMs?: (() => number) | undefined;
    exitGraceMs?: number | undefined;
    onHostBecameIdle?: (() => void) | undefined;
    onLaneOpened?: (() => void) | undefined;
}

export interface IDesktopEngineHostControllerIdleSnapshot {
    readonly hasLiveHost: boolean;
    readonly laneCount: number;
    readonly pendingSuccessorCount: number;
    readonly lastActivityAt: number;
    readonly keepaliveHoldCount: number;
}

export interface IDesktopEngineHostController {
    readonly family: TDesktopEngineFamily;
    openLane(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane;
    getIdleSnapshot(): IDesktopEngineHostControllerIdleSnapshot;
    holdKeepalive(): () => void;
    closeIfIdle(): boolean;
    beginShutdown(): void;
    waitForShutdown(): Promise<void>;
    shutdown(): Promise<void>;
}

export interface IDesktopEngineHostRegistryOptions {
    hostPath?: string | undefined;
    fork?: TDesktopEngineUtilityProcessFork | undefined;
    clock?: IDesktopEngineHostClock | undefined;
    idleKeepaliveMs?: number | undefined;
    exitGraceMs?: number | undefined;
    getTotalRamBytes?: (() => number) | undefined;
    getMemoryPressureLevel?: (() => THostMemoryPressureLevel) | undefined;
    onMemoryPressureChange?: ((listener: (level: THostMemoryPressureLevel) => void) => () => void) | undefined;
}

export interface IDesktopEngineHostRegistry {
    openLane(
        family: TDesktopEngineFamily,
        start: IDesktopEngineLaneStartDescriptor,
        options?: IOpenDesktopEngineLaneOptions,
    ): IDesktopEngineLane;
    getController(family: TDesktopEngineFamily): IDesktopEngineHostController;
    holdFamilyKeepalive(family: TDesktopEngineFamily): () => void;
    registerFamilyIdleLanePolicy(family: TDesktopEngineFamily, policy: IDesktopEngineFamilyIdleLanePolicy): () => void;
    notifyFamilyLaneIdle(family: TDesktopEngineFamily): void;
    applyMemoryPressure(level: THostMemoryPressureLevel): void;
    shutdown(): Promise<void>;
}

const DEFAULT_CLOCK: IDesktopEngineHostClock = {
    now: () => Date.now(),
    setTimeout: (callback, ms) => setTimeout(callback, ms),
    clearTimeout: (timer) => {
        if (timer !== undefined) {
            clearTimeout(timer);
        }
    },
};

function defaultForkUtilityProcess(
    modulePath: string,
    args: string[],
    options: { serviceName: string; stdio: 'ignore' },
): IDesktopEngineUtilityProcess {
    return electron.utilityProcess.fork(modulePath, args, options);
}

function resolveDefaultHostPath() {
    return resolveUnpackedWorkerPath(__dirname, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName);
}

function unrefTimer(timer: NodeJS.Timeout) {
    if (typeof timer.unref === 'function') {
        timer.unref();
    }
}

function toAbortReasonError(signal: AbortSignal): Error {
    const reason: unknown = signal.reason;
    if (reason instanceof Error) {
        return reason;
    }
    return createAbortError(typeof reason === 'string' && reason.length > 0 ? reason : 'Desktop engine lane startup was aborted');
}

type TNormalizedStartDescriptor = Extract<TDesktopEngineHostRequest, { type: 'start' }>['start'];

interface IHostProcess {
    readonly generation: number;
    readonly child: IDesktopEngineUtilityProcess;
    readonly lanes: Map<number, DesktopEngineHostLane>;
    readonly outbox: TDesktopEngineHostRequest[];
    readonly exitedPromise: Promise<number>;
    resolveExited: (code: number) => void;
    closing: boolean;
    exited: boolean;
    spawned: boolean;
    lastActivityAt: number;
    idleTimer: NodeJS.Timeout | undefined;
    killTimer: NodeJS.Timeout | undefined;
    killPending: boolean;
    killReason: string | undefined;
    diagnostic: string | undefined;
}

class DesktopEngineHostLane extends EventEmitter implements IDesktopEngineLane {
    private exitCode: number | null = null;
    private readonly exitedDeferred: PromiseWithResolvers<number>;
    private readonly readyDeferred: PromiseWithResolvers<IDesktopEngineLaneReadyInfo>;
    private readySettled = false;
    private endTimer: NodeJS.Timeout | undefined;
    private startupTimer: NodeJS.Timeout | undefined;
    private startupSignal: AbortSignal | undefined;
    private startupAbortListener: (() => void) | undefined;
    private host: IHostProcess | null = null;
    private readonly pendingRequests: TDesktopEngineHostRequest[] = [];
    private terminating = false;
    failure: Error | undefined;

    readonly id: number;
    readonly family: TDesktopEngineFamily;
    readonly startDescriptor: TNormalizedStartDescriptor;
    private readonly clock: IDesktopEngineHostClock;
    private readonly endGraceMs: number;
    private readonly dispatchToHost: (host: IHostProcess, request: TDesktopEngineHostRequest) => void;
    private readonly onEndUnconfirmed: (host: IHostProcess, lane: DesktopEngineHostLane) => void;
    private readonly onCancelPendingLaunch: (lane: DesktopEngineHostLane) => void;

    constructor(
        id: number,
        family: TDesktopEngineFamily,
        startDescriptor: TNormalizedStartDescriptor,
        clock: IDesktopEngineHostClock,
        endGraceMs: number,
        dispatchToHost: (host: IHostProcess, request: TDesktopEngineHostRequest) => void,
        onEndUnconfirmed: (host: IHostProcess, lane: DesktopEngineHostLane) => void,
        onCancelPendingLaunch: (lane: DesktopEngineHostLane) => void,
    ) {
        super();
        this.id = id;
        this.family = family;
        this.startDescriptor = startDescriptor;
        this.clock = clock;
        this.endGraceMs = endGraceMs;
        this.dispatchToHost = dispatchToHost;
        this.onEndUnconfirmed = onEndUnconfirmed;
        this.onCancelPendingLaunch = onCancelPendingLaunch;
        this.exitedDeferred = Promise.withResolvers<number>();
        this.readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
        // Callers using event listeners instead of awaiting `ready` must not trigger unhandled rejections.
        this.readyDeferred.promise.catch(() => undefined);
    }

    get kind(): TDesktopEngineLaneKind {
        return this.startDescriptor.kind;
    }

    get ready(): Promise<IDesktopEngineLaneReadyInfo> {
        return this.readyDeferred.promise;
    }

    get exited(): boolean {
        return this.exitCode !== null;
    }

    get exitProof(): Promise<number> {
        return this.exitedDeferred.promise;
    }

    installStartupGuards(options: IOpenDesktopEngineLaneOptions | undefined) {
        const signal = options?.signal;
        if (signal) {
            this.startupSignal = signal;
            this.startupAbortListener = () => {
                this.handleStartupFailure(toAbortReasonError(signal));
            };
            signal.addEventListener('abort', this.startupAbortListener, { once: true });
        }
        const startupTimeoutMs = options?.startupTimeoutMs;
        if (startupTimeoutMs !== undefined && Number.isFinite(startupTimeoutMs) && startupTimeoutMs >= 0) {
            this.startupTimer = this.clock.setTimeout(() => {
                this.handleStartupFailure(
                    new Error(
                        `${DESKTOP_ENGINE_HOST_SERVICE_NAMES[this.family]} lane ${this.id} startup timed out after ${startupTimeoutMs}ms`,
                    ),
                );
            }, startupTimeoutMs);
            unrefTimer(this.startupTimer);
        }
    }

    private clearStartupGuards() {
        if (this.startupTimer !== undefined) {
            this.clock.clearTimeout(this.startupTimer);
            this.startupTimer = undefined;
        }
        if (this.startupSignal && this.startupAbortListener) {
            this.startupSignal.removeEventListener('abort', this.startupAbortListener);
        }
        this.startupSignal = undefined;
        this.startupAbortListener = undefined;
    }

    private handleStartupFailure(error: Error) {
        if (this.readySettled || this.exited) {
            return;
        }
        this.clearStartupGuards();
        if (this.host === null) {
            this.onCancelPendingLaunch(this);
            this.fail(error);
            this.markExited(1);
            return;
        }
        this.fail(error);
        void this.terminate();
    }

    attachToHost(host: IHostProcess) {
        if (this.exited || this.host !== null) {
            return;
        }
        this.host = host;
        host.lanes.set(this.id, this);
        this.dispatchToHost(host, {
            type: 'start',
            lane: this.id,
            start: this.startDescriptor,
        });
        for (const request of this.pendingRequests.splice(0)) {
            this.dispatchToHost(host, request);
        }
        if (this.terminating && !this.exited && this.endTimer === undefined) {
            this.armEndGraceAndSend(host);
        }
    }

    postMessage(message: unknown, options?: { requestId?: number | undefined }): void {
        if (this.exited || this.terminating) {
            return;
        }
        const request: TDesktopEngineHostRequest = {
            type: 'run',
            lane: this.id,
            ...(options?.requestId !== undefined ? { requestId: options.requestId } : {}),
            message,
        };
        if (this.host === null) {
            this.pendingRequests.push(request);
            return;
        }
        this.dispatchToHost(this.host, request);
    }

    cancel(options?: { requestId?: number | undefined; reason?: string | undefined; message?: unknown }): void {
        if (this.exited || this.terminating) {
            return;
        }
        const request: TDesktopEngineHostRequest = {
            type: 'cancel',
            lane: this.id,
            ...(options?.requestId !== undefined ? { requestId: options.requestId } : {}),
            ...(options?.reason !== undefined ? { reason: options.reason } : {}),
            ...(options?.message !== undefined ? { message: options.message } : {}),
        };
        if (this.host === null) {
            this.pendingRequests.push(request);
            return;
        }
        this.dispatchToHost(this.host, request);
    }

    private armEndGraceAndSend(host: IHostProcess) {
        this.endTimer = this.clock.setTimeout(() => {
            this.onEndUnconfirmed(host, this);
        }, this.endGraceMs);
        unrefTimer(this.endTimer);
        this.dispatchToHost(host, {
            type: 'end',
            lane: this.id,
        });
    }

    terminate(): Promise<number> {
        if (this.exited) {
            return this.exitedDeferred.promise;
        }
        if (this.host === null) {
            this.terminating = true;
            this.pendingRequests.length = 0;
            this.onCancelPendingLaunch(this);
            this.markExited(0);
            return this.exitedDeferred.promise;
        }
        if (!this.terminating) {
            this.terminating = true;
            this.armEndGraceAndSend(this.host);
        }
        return this.exitedDeferred.promise;
    }

    markReady(info: IDesktopEngineLaneReadyInfo) {
        if (this.readySettled || this.exited) {
            return;
        }
        this.readySettled = true;
        this.clearStartupGuards();
        this.readyDeferred.resolve(info);
    }

    fail(error: Error) {
        if (this.exited) {
            return;
        }
        this.failure ??= error;
        if (!this.readySettled) {
            this.readySettled = true;
            this.clearStartupGuards();
            this.readyDeferred.reject(error);
        }
        if (this.listenerCount('error') > 0) {
            this.emit('error', error);
        }
    }

    markExited(code: number) {
        if (this.exited) {
            return;
        }
        this.clearStartupGuards();
        if (this.endTimer !== undefined) {
            this.clock.clearTimeout(this.endTimer);
            this.endTimer = undefined;
        }
        this.pendingRequests.length = 0;
        this.exitCode = code;
        if (!this.readySettled) {
            this.readySettled = true;
            this.readyDeferred.reject(
                this.failure ??
                    new Error(`${DESKTOP_ENGINE_HOST_SERVICE_NAMES[this.family]} lane ${this.id} exited before ready (code ${code})`),
            );
        }
        this.exitedDeferred.resolve(code);
        this.emit('exit', code);
    }
}

/**
 * Manages the utility-process lifecycle for a single engine family: lazy fork,
 * pre-spawn FIFO outbox, successor-waits-for-predecessor exit proof, 30s idle
 * keepalive, 5s end/shutdown kill grace, protocol containment, and generation
 * isolation for late events.
 */
export function createDesktopEngineHostController(options: IDesktopEngineHostControllerOptions): IDesktopEngineHostController {
    const { family } = options;
    const serviceName = DESKTOP_ENGINE_HOST_SERVICE_NAMES[family];
    const fork = options.fork ?? defaultForkUtilityProcess;
    const clock = options.clock ?? DEFAULT_CLOCK;
    const resolveIdleKeepaliveMs =
        options.resolveIdleKeepaliveMs ??
        (options.idleKeepaliveMs !== undefined ? () => options.idleKeepaliveMs! : () => resolveDesktopEngineHostIdleKeepaliveMs());
    const exitGraceMs = options.exitGraceMs ?? DESKTOP_ENGINE_HOST_EXIT_GRACE_MS;

    const processes = new Set<IHostProcess>();
    const pendingSuccessorLanes: DesktopEngineHostLane[] = [];
    let current: IHostProcess | null = null;
    let nextGeneration = 0;
    let nextLaneId = 0;
    let keepaliveHoldCount = 0;

    const clearIdleTimer = (host: IHostProcess) => {
        if (host.idleTimer !== undefined) {
            clock.clearTimeout(host.idleTimer);
            host.idleTimer = undefined;
        }
    };

    const clearKillTimer = (host: IHostProcess) => {
        if (host.killTimer !== undefined) {
            clock.clearTimeout(host.killTimer);
            host.killTimer = undefined;
        }
    };

    const retire = (host: IHostProcess) => {
        host.closing = true;
        host.outbox.length = 0;
        clearIdleTimer(host);
        if (current === host) {
            current = null;
        }
    };

    const kill = (host: IHostProcess, reason: string) => {
        if (host.exited) {
            return;
        }
        if (!host.spawned) {
            host.killPending = true;
            host.killReason = reason;
            return;
        }
        log.warn('Killing desktop engine utility process', {
            code: 'DESKTOP_ENGINE_HOST_KILLED',
            family,
            generation: host.generation,
            reason,
            pid: host.child.pid,
            lanes: host.lanes.size,
        });
        try {
            host.child.kill();
        } catch (error) {
            log.warn('Failed to kill desktop engine utility process', {
                code: 'DESKTOP_ENGINE_HOST_KILL_FAILED',
                family,
                generation: host.generation,
                pid: host.child.pid,
                error: error instanceof Error ? error.message : String(error),
            });
        }
    };

    const armKill = (host: IHostProcess, reason = 'did not exit within its grace time') => {
        clearKillTimer(host);
        host.killTimer = clock.setTimeout(() => {
            host.killTimer = undefined;
            kill(host, reason);
        }, exitGraceMs);
        unrefTimer(host.killTimer);
    };

    const send = (host: IHostProcess, request: TDesktopEngineHostRequest) => {
        if (host.exited) {
            return;
        }
        if (host.closing && request.type !== 'shutdown') {
            return;
        }
        if (request.type === 'start' || request.type === 'run') {
            host.lastActivityAt = clock.now();
        }
        if (!host.spawned) {
            host.outbox.push(request);
            return;
        }
        try {
            host.child.postMessage(request);
        } catch (error) {
            const failed = request.type === 'shutdown' ? undefined : host.lanes.get(request.lane);
            const refusal = `could not take a request (${error instanceof Error ? error.message : String(error)})`;
            failed?.fail(new Error(`${serviceName} ${refusal}`));
            displace(host, failed, `it ${refusal}`);
        }
    };

    const close = (host: IHostProcess) => {
        if (host.closing || host.exited) {
            return;
        }
        retire(host);
        send(host, { type: 'shutdown' });
        armKill(host);
    };

    const abandon = (host: IHostProcess, reason: string) => {
        if (host.exited) {
            return;
        }
        log.warn('Desktop engine utility process sent an unaddressable invalid message', {
            code: 'DESKTOP_ENGINE_HOST_INVALID_MESSAGE',
            family,
            generation: host.generation,
            pid: host.child.pid,
            lanes: host.lanes.size,
        });
        retire(host);
        const error = new DesktopEngineHostProtocolError(family, reason, { generation: host.generation });
        for (const lane of host.lanes.values()) {
            lane.fail(error);
        }
        kill(host, reason);
    };

    const displace = (host: IHostProcess, cause: DesktopEngineHostLane | undefined, reason: string) => {
        if (host.exited) {
            return;
        }
        retire(host);
        const error = new DesktopEngineHostDisplacedError(family, host.generation, reason);
        for (const lane of host.lanes.values()) {
            if (lane !== cause) {
                lane.fail(error);
            }
        }
        kill(host, reason);
    };

    const scheduleIdleShutdownIfEmpty = (host: IHostProcess) => {
        if (host.exited || host.closing || host.lanes.size > 0) {
            return;
        }
        options.onHostBecameIdle?.();
        if (host.exited || host.closing || host.lanes.size > 0) {
            return;
        }
        clearIdleTimer(host);
        if (keepaliveHoldCount > 0) {
            return;
        }
        const idleKeepaliveMs = resolveIdleKeepaliveMs();
        const elapsedMs = Math.max(0, clock.now() - host.lastActivityAt);
        const remainingMs = Math.max(0, idleKeepaliveMs - elapsedMs);
        if (remainingMs === 0) {
            close(host);
            return;
        }
        host.idleTimer = clock.setTimeout(() => {
            host.idleTimer = undefined;
            if (!host.exited && !host.closing && host.lanes.size === 0 && keepaliveHoldCount === 0) {
                close(host);
            }
        }, remainingMs);
        unrefTimer(host.idleTimer);
    };

    const laneEndUnconfirmed = (host: IHostProcess, lane: DesktopEngineHostLane) => {
        if (lane.exited || host.exited) {
            return;
        }
        displace(host, lane, `engine lane ${lane.id} did not end within its grace time`);
    };

    const laneExited = (host: IHostProcess, lane: DesktopEngineHostLane, code: number) => {
        host.lanes.delete(lane.id);
        lane.markExited(code);
        scheduleIdleShutdownIfEmpty(host);
    };

    const removePendingSuccessor = (lane: DesktopEngineHostLane) => {
        const index = pendingSuccessorLanes.indexOf(lane);
        if (index !== -1) {
            pendingSuccessorLanes.splice(index, 1);
        }
    };

    const spawn = (): IHostProcess => {
        const hostPath = options.hostPath ?? resolveDefaultHostPath();
        const generation = ++nextGeneration;
        const child = fork(hostPath, [family], {
            serviceName,
            stdio: 'ignore',
        });
        const exitedDeferred = Promise.withResolvers<number>();
        const host: IHostProcess = {
            generation,
            child,
            lanes: new Map(),
            outbox: [],
            exitedPromise: exitedDeferred.promise,
            resolveExited: exitedDeferred.resolve,
            closing: false,
            exited: false,
            spawned: false,
            lastActivityAt: clock.now(),
            idleTimer: undefined,
            killTimer: undefined,
            killPending: false,
            killReason: undefined,
            diagnostic: undefined,
        };
        processes.add(host);

        // Bind every event listener synchronously before any request is queued.
        child.once('spawn', () => {
            if (host.exited) {
                return;
            }
            host.spawned = true;
            for (const request of host.outbox.splice(0)) {
                send(host, request);
            }
            if (host.killPending) {
                const reason = host.killReason ?? 'did not exit within its grace time';
                host.killPending = false;
                host.killReason = undefined;
                if (host.closing) {
                    send(host, { type: 'shutdown' });
                }
                armKill(host, reason);
            }
        });

        child.on('error', (type: string, location: string) => {
            if (host.exited) {
                return;
            }
            host.diagnostic = `${type} at ${location}`;
            log.warn('Desktop engine utility process reported fatal error', {
                code: 'DESKTOP_ENGINE_HOST_FATAL',
                family,
                generation: host.generation,
                type,
                location,
                pid: child.pid,
            });
        });

        child.on('message', (value: unknown) => {
            if (host.exited) {
                return;
            }
            const event = decodeDesktopEngineHostEvent(value);
            if (!event) {
                const { lane: laneId } = readAttributableDesktopEngineFrameIds(value);
                const target = laneId !== undefined ? host.lanes.get(laneId) : undefined;
                if (!target) {
                    abandon(host, 'sent a message main cannot decode');
                    return;
                }
                log.warn('Desktop engine utility process sent an invalid lane message', {
                    code: 'DESKTOP_ENGINE_HOST_INVALID_MESSAGE',
                    family,
                    generation: host.generation,
                    pid: child.pid,
                    lane: target.id,
                });
                target.fail(
                    new DesktopEngineHostProtocolError(family, 'returned a malformed lane event', {
                        generation: host.generation,
                        lane: target.id,
                    }),
                );
                void target.terminate();
                return;
            }
            const lane = host.lanes.get(event.lane);
            if (!lane) {
                // Well-formed late events for retired lanes are ignored.
                return;
            }
            switch (event.type) {
                case 'ready':
                    host.lastActivityAt = clock.now();
                    lane.markReady(event.details !== undefined ? { details: event.details } : {});
                    return;
                case 'reply':
                    host.lastActivityAt = clock.now();
                    lane.emit('message', event.message, {
                        ...(event.requestId !== undefined ? { requestId: event.requestId } : {}),
                        ...(event.progress !== undefined ? { progress: event.progress } : {}),
                    });
                    return;
                case 'error':
                    lane.fail(reconstructDesktopEngineError(event.error));
                    return;
                case 'exited':
                    laneExited(host, lane, event.code);
                    return;
                default:
                    assertNever(event, 'Unexpected desktop engine host event');
            }
        });

        child.once('exit', (code) => {
            hostExited(host, code);
        });

        return host;
    };

    const launchPendingSuccessors = () => {
        if (processes.size > 0 || pendingSuccessorLanes.length === 0) {
            return;
        }
        const waiting = pendingSuccessorLanes.splice(0).filter((lane) => !lane.exited);
        if (waiting.length === 0) {
            return;
        }
        let host: IHostProcess;
        try {
            host = current ?? spawn();
            current = host;
        } catch (error) {
            const forkError = error instanceof Error ? error : new Error(String(error));
            for (const lane of waiting) {
                lane.fail(forkError);
                lane.markExited(1);
            }
            return;
        }
        clearIdleTimer(host);
        for (const lane of waiting) {
            lane.attachToHost(host);
        }
    };

    const hostExited = (host: IHostProcess, code: number) => {
        if (host.exited) {
            return;
        }
        host.exited = true;
        host.outbox.length = 0;
        clearIdleTimer(host);
        clearKillTimer(host);
        processes.delete(host);
        if (current === host) {
            current = null;
        }
        const liveLanes = Array.from(host.lanes.values());
        host.lanes.clear();
        if (!host.closing) {
            const error = new DesktopEngineHostExitError({
                family,
                generation: host.generation,
                pid: host.child.pid,
                exitCode: code,
                lanes: liveLanes.length,
                diagnostic: host.diagnostic,
            });
            log.warn('Desktop engine utility process exited unexpectedly', {
                code: error.code,
                family,
                generation: host.generation,
                exitCode: code,
                pid: host.child.pid,
                lanes: liveLanes.length,
                ...(host.diagnostic ? { diagnostic: host.diagnostic } : {}),
            });
            for (const lane of liveLanes) {
                lane.fail(error);
            }
        }
        for (const lane of liveLanes) {
            lane.markExited(code);
        }
        host.resolveExited(code);
        launchPendingSuccessors();
    };

    const beginShutdown = () => {
        if (pendingSuccessorLanes.length > 0) {
            const reason = 'shutting down before predecessor exited';
            const error = new DesktopEngineHostDisplacedError(family, nextGeneration, reason);
            for (const lane of pendingSuccessorLanes.splice(0)) {
                lane.fail(error);
                lane.markExited(1);
            }
        }
        for (const host of Array.from(processes)) {
            close(host);
        }
    };

    const waitForShutdown = async () => {
        const pending = Array.from(processes, (host) => host.exitedPromise);
        if (pending.length === 0) {
            return;
        }
        await Promise.allSettled(pending);
    };

    const getIdleSnapshot = (): IDesktopEngineHostControllerIdleSnapshot => {
        const liveHost = current !== null && !current.closing && !current.exited ? current : null;
        return {
            hasLiveHost: liveHost !== null,
            laneCount: liveHost?.lanes.size ?? 0,
            pendingSuccessorCount: pendingSuccessorLanes.length,
            lastActivityAt: liveHost?.lastActivityAt ?? 0,
            keepaliveHoldCount,
        };
    };

    const holdKeepalive = (): (() => void) => {
        keepaliveHoldCount += 1;
        if (current !== null) {
            clearIdleTimer(current);
        }
        let released = false;
        return () => {
            if (released) {
                return;
            }
            released = true;
            keepaliveHoldCount = Math.max(0, keepaliveHoldCount - 1);
            if (keepaliveHoldCount === 0 && current !== null && !current.closing && !current.exited && current.lanes.size === 0) {
                scheduleIdleShutdownIfEmpty(current);
            }
        };
    };

    const closeIfIdle = (): boolean => {
        if (current === null || current.closing || current.exited || current.lanes.size > 0 || pendingSuccessorLanes.length > 0) {
            return false;
        }
        close(current);
        return true;
    };

    return {
        family,
        getIdleSnapshot,
        holdKeepalive,
        closeIfIdle,
        openLane(start: IDesktopEngineLaneStartDescriptor, laneOptions?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane {
            if (!isDesktopEngineLaneKindForFamily(family, start.kind)) {
                throw new DesktopEngineHostProtocolError(family, `lane kind "${start.kind}" does not belong to family "${family}"`);
            }
            const normalizedStart = normalizeDesktopEngineLaneStartDescriptor(start);
            if (!decodeDesktopEngineHostRequest({ type: 'start', lane: 0, start: normalizedStart })) {
                throw new DesktopEngineHostProtocolError(family, `invalid start descriptor for lane kind "${start.kind}"`);
            }
            if (laneOptions?.signal?.aborted) {
                throw toAbortReasonError(laneOptions.signal);
            }

            const laneEndGraceMs =
                laneOptions?.endGraceMs !== undefined && Number.isFinite(laneOptions.endGraceMs) && laneOptions.endGraceMs > 0
                    ? Math.min(laneOptions.endGraceMs, exitGraceMs)
                    : exitGraceMs;
            const lane = new DesktopEngineHostLane(
                nextLaneId++,
                family,
                normalizedStart,
                clock,
                laneEndGraceMs,
                send,
                laneEndUnconfirmed,
                removePendingSuccessor,
            );
            // If an active non-closing host exists, attach directly and cancel any idle countdown.
            if (current !== null && !current.closing && !current.exited) {
                clearIdleTimer(current);
                lane.installStartupGuards(laneOptions);
                lane.attachToHost(current);
                options.onLaneOpened?.();
                return lane;
            }

            // A retiring predecessor is still alive: wait for its exit proof before spawning its successor.
            if (processes.size > 0) {
                lane.installStartupGuards(laneOptions);
                pendingSuccessorLanes.push(lane);
                options.onLaneOpened?.();
                return lane;
            }

            // Synchronous fork failure leaves no child; the next caller may try again.
            const host = spawn();
            current = host;
            lane.installStartupGuards(laneOptions);
            lane.attachToHost(host);
            options.onLaneOpened?.();
            return lane;
        },
        beginShutdown,
        waitForShutdown,
        async shutdown() {
            beginShutdown();
            await waitForShutdown();
        },
    };
}

/**
 * Memoizes one utility-process controller per engine family and coordinates
 * simultaneous shutdown and constrained-host cross-family idle caps across
 * every started family host.
 */
export function createDesktopEngineHostRegistry(options: IDesktopEngineHostRegistryOptions = {}): IDesktopEngineHostRegistry {
    const controllers = new Map<TDesktopEngineFamily, IDesktopEngineHostController>();
    const familyIdlePolicies = new Map<TDesktopEngineFamily, Set<IDesktopEngineFamilyIdleLanePolicy>>();
    const getTotalRamBytes = options.getTotalRamBytes ?? getConfiguredHostTotalRamBytes;
    const getMemoryPressureLevel = options.getMemoryPressureLevel ?? (() => getHostMemoryPressureLevel() ?? 'none');
    const subscribeMemoryPressure =
        options.onMemoryPressureChange ?? ((listener) => onHostMemoryPressureChange((level) => listener(level)));
    let currentPressureLevel: THostMemoryPressureLevel | null = null;
    let enforcingIdleCap = false;

    const resolveEffectivePressureLevel = (): THostMemoryPressureLevel => currentPressureLevel ?? getMemoryPressureLevel();

    const enforceIdleFamilyCap = () => {
        const retention = resolveEngineHostRetention(getTotalRamBytes());
        if (enforcingIdleCap || retention.maxIdleFamilies === null) {
            return;
        }
        enforcingIdleCap = true;
        try {
            const pressureLevel = resolveEffectivePressureLevel();
            const maxIdleFamilies = pressureLevel === 'none' ? retention.maxIdleFamilies : 0;
            interface IIdleFamilyCandidate {
                readonly family: TDesktopEngineFamily;
                readonly controller: IDesktopEngineHostController;
                readonly lastActivityAt: number;
                readonly kind: 'empty' | 'warm-idle';
                readonly policies: readonly IDesktopEngineFamilyIdleLanePolicy[];
            }
            const idleFamilies: IIdleFamilyCandidate[] = [];

            for (const [family, controller] of controllers) {
                const snapshot = controller.getIdleSnapshot();
                if (!snapshot.hasLiveHost || snapshot.pendingSuccessorCount > 0) {
                    continue;
                }
                if (snapshot.laneCount === 0) {
                    idleFamilies.push({
                        family,
                        controller,
                        lastActivityAt: snapshot.lastActivityAt,
                        kind: 'empty',
                        policies: [],
                    });
                    continue;
                }
                const policies = [...(familyIdlePolicies.get(family) ?? [])];
                if (policies.length === 0) {
                    continue;
                }
                const hasProtected = policies.some((policy) => policy.hasProtectedLanes());
                if (hasProtected) {
                    // Under memory pressure, reclaim any unprotected idle sibling lanes in this family
                    // while leaving protected lanes (busy, pinned resumes, live PageOps sessions) untouched.
                    if (pressureLevel !== 'none') {
                        for (const policy of policies) {
                            if (policy.hasReclaimableIdleLanes()) {
                                policy.reclaimIdleLanes();
                            }
                        }
                    }
                    continue;
                }
                if (policies.some((policy) => policy.hasReclaimableIdleLanes())) {
                    idleFamilies.push({
                        family,
                        controller,
                        lastActivityAt: snapshot.lastActivityAt,
                        kind: 'warm-idle',
                        policies,
                    });
                }
            }

            if (idleFamilies.length <= maxIdleFamilies) {
                return;
            }
            idleFamilies.sort((left, right) => left.lastActivityAt - right.lastActivityAt);
            const excessCount = idleFamilies.length - maxIdleFamilies;
            for (let index = 0; index < excessCount; index += 1) {
                const candidate = idleFamilies[index]!;
                if (candidate.kind === 'empty') {
                    candidate.controller.closeIfIdle();
                } else {
                    for (const policy of candidate.policies) {
                        policy.reclaimIdleLanes();
                    }
                    // If reclaiming emptied the host synchronously, close it right away.
                    candidate.controller.closeIfIdle();
                }
            }
        } finally {
            enforcingIdleCap = false;
        }
    };

    const unsubscribePressure = subscribeMemoryPressure((level) => {
        currentPressureLevel = level;
        enforceIdleFamilyCap();
    });

    const getController = (family: TDesktopEngineFamily): IDesktopEngineHostController => {
        const existing = controllers.get(family);
        if (existing) {
            return existing;
        }
        const controller = createDesktopEngineHostController({
            family,
            hostPath: options.hostPath,
            fork: options.fork,
            clock: options.clock,
            idleKeepaliveMs: options.idleKeepaliveMs,
            ...(options.idleKeepaliveMs === undefined
                ? { resolveIdleKeepaliveMs: () => resolveDesktopEngineHostIdleKeepaliveMs(getTotalRamBytes()) }
                : {}),
            exitGraceMs: options.exitGraceMs,
            onHostBecameIdle: () => enforceIdleFamilyCap(),
            onLaneOpened: () => enforceIdleFamilyCap(),
        });
        controllers.set(family, controller);
        return controller;
    };

    return {
        getController,
        holdFamilyKeepalive(family) {
            return getController(family).holdKeepalive();
        },
        openLane(family, start, laneOptions) {
            return getController(family).openLane(start, laneOptions);
        },
        registerFamilyIdleLanePolicy(family, policy) {
            let set = familyIdlePolicies.get(family);
            if (!set) {
                set = new Set();
                familyIdlePolicies.set(family, set);
            }
            set.add(policy);
            return () => {
                set?.delete(policy);
                if (set && set.size === 0) {
                    familyIdlePolicies.delete(family);
                }
            };
        },
        notifyFamilyLaneIdle() {
            enforceIdleFamilyCap();
        },
        applyMemoryPressure(level) {
            currentPressureLevel = level;
            enforceIdleFamilyCap();
        },
        async shutdown() {
            unsubscribePressure();
            const activeControllers = Array.from(controllers.values());
            // Start every family retirement before awaiting any process exit.
            for (const controller of activeControllers) {
                controller.beginShutdown();
            }
            await Promise.all(activeControllers.map((controller) => controller.waitForShutdown()));
        },
    };
}

let defaultRegistry: IDesktopEngineHostRegistry | null = null;

function getDefaultDesktopEngineHostRegistry() {
    defaultRegistry ??= createDesktopEngineHostRegistry();
    return defaultRegistry;
}

/** Opens a lane on the shared per-family desktop utility process. */
export function openDesktopEngineLane(
    family: TDesktopEngineFamily,
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
): IDesktopEngineLane {
    return getDefaultDesktopEngineHostRegistry().openLane(family, start, options);
}

/**
 * Acquires a ref-counted keepalive hold for a family's shared desktop utility
 * process, suppressing only its empty-host idle timer until released.
 */
export function holdDesktopEngineFamilyKeepalive(family: TDesktopEngineFamily): () => void {
    return getDefaultDesktopEngineHostRegistry().holdFamilyKeepalive(family);
}

/** Returns a read-only idle and keepalive-hold snapshot for a family's shared desktop utility process. */
export function getDesktopEngineFamilyIdleSnapshot(family: TDesktopEngineFamily): IDesktopEngineHostControllerIdleSnapshot {
    if (defaultRegistry === null) {
        return {
            hasLiveHost: false,
            laneCount: 0,
            pendingSuccessorCount: 0,
            lastActivityAt: 0,
            keepaliveHoldCount: 0,
        };
    }
    return defaultRegistry.getController(family).getIdleSnapshot();
}

/** Registers a pool's idle-lane policy with the shared desktop engine host registry for cross-family reclamation. */
export function registerDesktopEngineFamilyIdleLanePolicy(
    family: TDesktopEngineFamily,
    policy: IDesktopEngineFamilyIdleLanePolicy,
): () => void {
    return getDefaultDesktopEngineHostRegistry().registerFamilyIdleLanePolicy(family, policy);
}

/** Notifies the shared desktop engine host registry that a pool lane became idle. */
export function notifyDesktopEngineFamilyLaneIdle(family: TDesktopEngineFamily): void {
    defaultRegistry?.notifyFamilyLaneIdle(family);
}

/** Idempotently retires and awaits every active generic desktop utility process. */
export async function shutdownDesktopEngineHosts(): Promise<void> {
    if (defaultRegistry === null) {
        return;
    }
    const registry = defaultRegistry;
    defaultRegistry = null;
    await registry.shutdown();
}
