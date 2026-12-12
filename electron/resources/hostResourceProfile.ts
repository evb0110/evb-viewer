import type { App } from 'electron';
import {
    availableParallelism,
    cpus,
    totalmem,
} from 'node:os';
import {
    HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX,
    type IHostGpuStatusSnapshot,
    type IHostResourceProfileSnapshot,
    type TPerformanceMode,
    resolveDetectedHostResourceTier,
    resolveEffectiveHostResourceTier,
} from '@contracts/hostResourceProfile';
import { isRecord } from '@contracts/runtimeGuards';
import { PROCESS_SAFE_MODE_ARGUMENT } from '@electron/processDeathRecovery';
import { setConfiguredHostTotalRamBytes } from '@electron/resources/hostMemoryPressureMonitor';

interface ICreateHostResourceProfileSnapshotOptions {
    logicalCpus: number;
    totalRamBytes: number;
    safeMode: boolean;
    gpuStatus?: IHostGpuStatusSnapshot;
    performanceMode: TPerformanceMode;
}

export interface IInitializeHostResourceProfileOptions {
    app: Pick<App, 'getGPUFeatureStatus'> & Partial<Pick<App, 'on' | 'getGPUInfo'>>;
    performanceMode: TPerformanceMode;
    argv?: readonly string[];
    availableParallelism?: () => number;
    cpus?: () => readonly unknown[];
    totalmem?: () => number;
}

let hostResourceProfileSnapshot: IHostResourceProfileSnapshot | null = null;
let hasGpuInfoUpdateSettled = false;
let canObserveGpuInfoUpdate = false;
const gpuInfoWaiters = new Set<() => void>();

function areGpuStatusSnapshotsEqual(
    left: IHostGpuStatusSnapshot | undefined,
    right: IHostGpuStatusSnapshot | undefined,
) {
    if (left === right) {
        return true;
    }
    if (!left || !right) {
        return false;
    }
    const leftEntries = Object.entries(left);
    const rightKeys = Object.keys(right);
    if (leftEntries.length !== rightKeys.length) {
        return false;
    }
    return leftEntries.every(([key, value]) => right[key] === value);
}

function readCpuCountFromCpus(options: IInitializeHostResourceProfileOptions) {
    const readCpus = options.cpus ?? cpus;
    try {
        const value = readCpus().length;
        return Number.isSafeInteger(value) && value > 0 ? value : 0;
    } catch {
        return 0;
    }
}

function readLogicalCpuCount(options: IInitializeHostResourceProfileOptions) {
    const readAvailableParallelism = options.availableParallelism ?? availableParallelism;
    try {
        const value = readAvailableParallelism();
        if (Number.isSafeInteger(value) && value > 0) {
            return value;
        }
    } catch {
        return readCpuCountFromCpus(options);
    }
    return readCpuCountFromCpus(options);
}

function readTotalRamBytes(options: IInitializeHostResourceProfileOptions) {
    const readTotalmem = options.totalmem ?? totalmem;
    try {
        const value = readTotalmem();
        return Number.isSafeInteger(value) && value > 0 ? value : 0;
    } catch {
        return 0;
    }
}

function readGpuStatus(options: IInitializeHostResourceProfileOptions) {
    try {
        const value: unknown = options.app.getGPUFeatureStatus();
        if (!isRecord(value)) {
            return undefined;
        }
        const snapshot: Record<string, string> = {};
        for (const [
            featureName,
            status,
        ] of Object.entries(value)) {
            if (typeof status !== 'string') {
                return undefined;
            }
            snapshot[featureName] = status;
        }
        return snapshot;
    } catch {
        return undefined;
    }
}

function createHostResourceProfileSnapshot(
    options: ICreateHostResourceProfileSnapshotOptions,
): IHostResourceProfileSnapshot {
    const detectedTier = resolveDetectedHostResourceTier(options);
    const gpuStatus = options.gpuStatus === undefined
        ? undefined
        : Object.freeze({ ...options.gpuStatus });
    return Object.freeze({
        logicalCpus: options.logicalCpus,
        totalRamBytes: options.totalRamBytes,
        safeMode: options.safeMode,
        ...(gpuStatus === undefined ? {} : { gpuStatus }),
        detectedTier,
        performanceMode: options.performanceMode,
        tier: resolveEffectiveHostResourceTier(
            detectedTier,
            options.performanceMode,
        ),
    });
}

export function initializeHostResourceProfile(
    options: IInitializeHostResourceProfileOptions,
) {
    if (hostResourceProfileSnapshot) {
        throw new Error('Host resource profile is already initialized');
    }

    const logicalCpus = readLogicalCpuCount(options);
    const totalRamBytes = readTotalRamBytes(options);
    const safeMode = (options.argv ?? process.argv).includes(PROCESS_SAFE_MODE_ARGUMENT);
    const gpuStatus = readGpuStatus(options);
    hostResourceProfileSnapshot = createHostResourceProfileSnapshot({
        logicalCpus,
        totalRamBytes,
        safeMode,
        ...(gpuStatus === undefined ? {} : { gpuStatus }),
        performanceMode: options.performanceMode,
    });
    setConfiguredHostTotalRamBytes(hostResourceProfileSnapshot.totalRamBytes);
    const refreshGpuStatus = () => {
        hasGpuInfoUpdateSettled = true;
        const nextGpuStatus = readGpuStatus(options);
        if (nextGpuStatus !== undefined && !areGpuStatusSnapshotsEqual(hostResourceProfileSnapshot?.gpuStatus, nextGpuStatus)) {
            hostResourceProfileSnapshot = createHostResourceProfileSnapshot({
                logicalCpus,
                totalRamBytes,
                safeMode,
                gpuStatus: nextGpuStatus,
                performanceMode: options.performanceMode,
            });
        }
        for (const notify of [...gpuInfoWaiters]) {
            gpuInfoWaiters.delete(notify);
            notify();
        }
    };
    hasGpuInfoUpdateSettled = false;
    canObserveGpuInfoUpdate = typeof options.app.on === 'function';
    gpuInfoWaiters.clear();
    // Electron may finalize or fall back GPU compositing status asynchronously
    // after initial startup; keep the frozen snapshot current for new windows.
    options.app.on?.('gpu-info-update', refreshGpuStatus);
    return hostResourceProfileSnapshot;
}

/**
 * Waits briefly for Electron's GPU info to settle before constructing the first
 * window so its startup arguments capture resolved software-GPU fallback status
 * without stalling cold startup if GPU initialization is slow.
 *
 * `getGPUInfo('basic')` resolves synchronously in Electron before GPU feature
 * status is usable; request `'complete'` and await `gpu-info-update` (bounded
 * by `timeoutMs`) so software compositing is captured before Window 1 opens.
 */
export async function awaitInitialHostGpuStatus(
    app: Pick<App, 'getGPUFeatureStatus'> & Partial<Pick<App, 'getGPUInfo'>>,
    timeoutMs = 250,
): Promise<IHostResourceProfileSnapshot | null> {
    if (!hostResourceProfileSnapshot) {
        return null;
    }
    const updateSnapshotFromApp = () => {
        if (!hostResourceProfileSnapshot) {
            return undefined;
        }
        const nextGpuStatus = readGpuStatus({ app, performanceMode: hostResourceProfileSnapshot.performanceMode });
        if (nextGpuStatus !== undefined && !areGpuStatusSnapshotsEqual(hostResourceProfileSnapshot.gpuStatus, nextGpuStatus)) {
            hostResourceProfileSnapshot = createHostResourceProfileSnapshot({
                logicalCpus: hostResourceProfileSnapshot.logicalCpus,
                totalRamBytes: hostResourceProfileSnapshot.totalRamBytes,
                safeMode: hostResourceProfileSnapshot.safeMode,
                gpuStatus: nextGpuStatus,
                performanceMode: hostResourceProfileSnapshot.performanceMode,
            });
        }
        return nextGpuStatus;
    };
    if (!hasGpuInfoUpdateSettled && (canObserveGpuInfoUpdate || typeof app.getGPUInfo === 'function')) {
        await new Promise<void>((resolve) => {
            let settled = false;
            let timer: ReturnType<typeof setTimeout> | null = null;
            const finish = () => {
                if (settled) {
                    return;
                }
                settled = true;
                gpuInfoWaiters.delete(finish);
                if (timer !== null) {
                    clearTimeout(timer);
                    timer = null;
                }
                resolve();
            };
            if (canObserveGpuInfoUpdate) {
                gpuInfoWaiters.add(finish);
            }
            timer = setTimeout(finish, Math.max(0, timeoutMs));
            if (typeof app.getGPUInfo === 'function') {
                void app.getGPUInfo('complete').then(
                    () => {
                        const refreshed = updateSnapshotFromApp();
                        if (!canObserveGpuInfoUpdate || (refreshed !== undefined && Object.keys(refreshed).length > 0)) {
                            finish();
                        }
                    },
                    () => {
                        // Electron rejects getGPUInfo('complete') when the GPU is completely disabled.
                        finish();
                    },
                );
            }
        });
    }
    updateSnapshotFromApp();
    return hostResourceProfileSnapshot;
}

export function tryGetHostResourceProfileSnapshot() {
    return hostResourceProfileSnapshot;
}

export function getHostResourceProfileSnapshot() {
    if (!hostResourceProfileSnapshot) {
        throw new Error('Host resource profile was not initialized');
    }
    return hostResourceProfileSnapshot;
}

export function encodeHostResourceProfileArgument(
    snapshot: IHostResourceProfileSnapshot,
) {
    const encodedSnapshot = Buffer
        .from(JSON.stringify(snapshot), 'utf8')
        .toString('base64url');
    return `${HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX}${encodedSnapshot}`;
}
