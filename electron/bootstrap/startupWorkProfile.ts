import {
    HOST_TIER_LOW_CPU_MAX,
    resolveHostPhysicalMemoryClass,
    type IHostResourceProfileSnapshot,
    type THostResourceTier,
} from '@contracts/hostResourceProfile';
import { tryGetHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';

export interface IStartupWorkProfile {
    /** Delay (ms) before speculative post-shell-interactive documents runtime prewarm. Zero on medium/high hosts. */
    readonly prewarmDocumentsRuntimeDelayMs: number;
    /** Delay (ms) before starting sequential post-renderer startup maintenance. Zero on medium/high hosts. */
    readonly maintenanceStartDelayMs: number;
    /** Pacing pause (ms) between sequential startup maintenance steps and stale-directory reclamation batches. Zero on medium/high hosts. */
    readonly maintenanceStepPauseMs: number;
    /** Number of stale directories removed before yielding a pacing pause on constrained hosts. */
    readonly staleDirectoryReclaimBatchSize: number;
    /** Maximum concurrent `stat` calls when refreshing Recent Files metadata in the background. */
    readonly recentFilesStatConcurrency: number;
}

const STARTUP_WORK_PROFILES: Readonly<Record<THostResourceTier, IStartupWorkProfile>> = {
    low: Object.freeze({
        prewarmDocumentsRuntimeDelayMs: 1_500,
        maintenanceStartDelayMs: 1_000,
        maintenanceStepPauseMs: 150,
        staleDirectoryReclaimBatchSize: 4,
        recentFilesStatConcurrency: 2,
    }),
    medium: Object.freeze({
        prewarmDocumentsRuntimeDelayMs: 0,
        maintenanceStartDelayMs: 0,
        maintenanceStepPauseMs: 0,
        staleDirectoryReclaimBatchSize: 8,
        recentFilesStatConcurrency: 6,
    }),
    high: Object.freeze({
        prewarmDocumentsRuntimeDelayMs: 0,
        maintenanceStartDelayMs: 0,
        maintenanceStepPauseMs: 0,
        staleDirectoryReclaimBatchSize: 16,
        recentFilesStatConcurrency: 8,
    }),
};

export function resolveStartupWorkProfile(tier: THostResourceTier): IStartupWorkProfile {
    return STARTUP_WORK_PROFILES[tier];
}

export function resolveStartupWorkProfileForSnapshot(snapshot: IHostResourceProfileSnapshot | null): IStartupWorkProfile {
    if (!snapshot) {
        return STARTUP_WORK_PROFILES.medium;
    }
    if (snapshot.performanceMode !== 'auto') {
        return STARTUP_WORK_PROFILES[snapshot.tier];
    }
    if (snapshot.tier !== 'low') {
        return STARTUP_WORK_PROFILES[snapshot.tier];
    }
    const isConstrainedRam = resolveHostPhysicalMemoryClass(snapshot.totalRamBytes) !== 'standard';
    const isConstrainedCpu = snapshot.logicalCpus > 0 && snapshot.logicalCpus <= HOST_TIER_LOW_CPU_MAX;
    return isConstrainedRam || isConstrainedCpu ? STARTUP_WORK_PROFILES.low : STARTUP_WORK_PROFILES.medium;
}

export function getStartupWorkProfile(): IStartupWorkProfile {
    return resolveStartupWorkProfileForSnapshot(tryGetHostResourceProfileSnapshot());
}

export interface IForegroundOpenContext {
    readonly senderId?: number;
    readonly paths?: readonly string[];
}

interface IStartupClaimLease {
    readonly senderId?: number;
    readonly remainingPaths: Set<string> | null;
    readonly release: () => void;
}

let activeForegroundDocumentOpens = 0;
const foregroundOpenIdleWaiters = new Set<() => void>();
const startupClaimLeases = new Set<IStartupClaimLease>();
let startupBackgroundAbortController = new AbortController();

export function getStartupBackgroundAbortSignal(): AbortSignal {
    return startupBackgroundAbortController.signal;
}

/** Wakes all parked startup background waiters (delays and foreground-open idle waits) on shutdown. */
export function abortStartupBackgroundWork(): void {
    if (!startupBackgroundAbortController.signal.aborted) {
        startupBackgroundAbortController.abort();
    }
}

function releaseMatchingStartupClaimLeases(context?: IForegroundOpenContext) {
    if (startupClaimLeases.size === 0) {
        return;
    }
    const contextPaths = context?.paths && context.paths.length > 0 ? context.paths : null;
    for (const lease of [...startupClaimLeases]) {
        if (lease.senderId === undefined && lease.remainingPaths === null) {
            lease.release();
            continue;
        }
        if (lease.senderId !== undefined && context?.senderId !== lease.senderId) {
            continue;
        }
        if (lease.remainingPaths === null) {
            lease.release();
            continue;
        }
        if (!contextPaths) {
            continue;
        }
        let matched = false;
        for (const pathKey of contextPaths) {
            if (lease.remainingPaths.delete(pathKey)) {
                matched = true;
            }
        }
        if (matched && lease.remainingPaths.size === 0) {
            lease.release();
        }
    }
}

function notifyForegroundOpenIdleWaiters() {
    if (activeForegroundDocumentOpens !== 0 || foregroundOpenIdleWaiters.size === 0) {
        return;
    }
    const waiters = [...foregroundOpenIdleWaiters];
    foregroundOpenIdleWaiters.clear();
    for (const resolve of waiters) {
        resolve();
    }
}

/**
 * Reserves the foreground open slot when main claims a startup external open
 * batch so maintenance does not race ahead of the first foreground PDF open.
 * When scoped to a sender and paths, hands off only when that sender starts
 * opening the claimed paths (so unrelated opens or dirty checkpoint restores do
 * not release the reservation early, while password prompts still release once
 * the claimed path's open admission returns), or when explicitly released on
 * acknowledgement, navigation, or window close.
 */
export function reserveStartupClaimForegroundSlot(context?: IForegroundOpenContext): () => void {
    const release = beginForegroundDocumentOpenInternal(false);
    const remainingPaths = context?.paths && context.paths.length > 0 ? new Set(context.paths) : null;
    const lease: IStartupClaimLease = {
        ...(context?.senderId === undefined ? {} : { senderId: context.senderId }),
        remainingPaths,
        release: () => {
            startupClaimLeases.delete(lease);
            release();
        },
    };
    startupClaimLeases.add(lease);
    return lease.release;
}

function beginForegroundDocumentOpenInternal(handoffStartupClaims: boolean, context?: IForegroundOpenContext): () => void {
    activeForegroundDocumentOpens += 1;
    if (handoffStartupClaims) {
        releaseMatchingStartupClaimLeases(context);
    }
    let released = false;
    return () => {
        if (released) {
            return;
        }
        released = true;
        if (activeForegroundDocumentOpens > 0) {
            activeForegroundDocumentOpens -= 1;
        }
        notifyForegroundOpenIdleWaiters();
    };
}

/**
 * Records an active foreground document open so speculative startup warmup and
 * sequential maintenance sweeps yield IOPS until foreground opens finish.
 * Returns an idempotent release function.
 */
export function beginForegroundDocumentOpen(context?: IForegroundOpenContext): () => void {
    return beginForegroundDocumentOpenInternal(true, context);
}

export async function withForegroundDocumentOpen<T>(operation: () => Promise<T>, context?: IForegroundOpenContext): Promise<T> {
    const release = beginForegroundDocumentOpen(context);
    try {
        return await operation();
    } finally {
        release();
    }
}

export function hasActiveForegroundDocumentOpen(): boolean {
    return activeForegroundDocumentOpens > 0;
}

export function waitForForegroundDocumentOpenIdle(signal?: AbortSignal): Promise<void> {
    if (activeForegroundDocumentOpens === 0 || signal?.aborted) {
        return Promise.resolve();
    }
    return new Promise<void>((resolve) => {
        const onAbort = () => {
            foregroundOpenIdleWaiters.delete(onIdle);
            resolve();
        };
        const onIdle = () => {
            signal?.removeEventListener('abort', onAbort);
            resolve();
        };
        foregroundOpenIdleWaiters.add(onIdle);
        signal?.addEventListener('abort', onAbort, { once: true });
    });
}

export function waitForUnrefDelay(delayMs: number, signal?: AbortSignal): Promise<void> {
    if (delayMs <= 0 || signal?.aborted) {
        return Promise.resolve();
    }
    return new Promise<void>((resolve) => {
        const onAbort = () => {
            clearTimeout(timer);
            resolve();
        };
        const timer = setTimeout(() => {
            signal?.removeEventListener('abort', onAbort);
            resolve();
        }, delayMs);
        timer.unref();
        signal?.addEventListener('abort', onAbort, { once: true });
    });
}

/**
 * Waits for an optional pacing delay and yields while any foreground document
 * open is active. Pass `signal` when a stop request must wake a parked wait
 * immediately; `shouldStop` is evaluated at entry and wake boundaries.
 */
export async function waitForStartupBackgroundSlot(
    delayMs = 0,
    options: { shouldStop?: () => boolean; signal?: AbortSignal } = {},
): Promise<boolean> {
    const { shouldStop, signal } = options;
    const isStopped = () => signal?.aborted === true || shouldStop?.() === true;
    if (isStopped()) {
        return false;
    }
    if (delayMs > 0) {
        await waitForUnrefDelay(delayMs, signal);
        if (isStopped()) {
            return false;
        }
    }
    while (hasActiveForegroundDocumentOpen()) {
        await waitForForegroundDocumentOpenIdle(signal);
        if (isStopped()) {
            return false;
        }
    }
    return !isStopped();
}

export function resetForegroundDocumentOpenTrackerForTests(): void {
    startupClaimLeases.clear();
    activeForegroundDocumentOpens = 0;
    startupBackgroundAbortController = new AbortController();
    notifyForegroundOpenIdleWaiters();
}
