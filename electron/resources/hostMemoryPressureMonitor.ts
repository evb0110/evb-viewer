import {
    createMemoryPressureHysteresis,
    resolveConstrainedHostPressureReserveBytes,
    resolveHostPhysicalMemoryClass,
    type IMemoryPressureHysteresis,
    type THostMemoryPressureLevel,
} from '@contracts/hostResourceProfile';
import type { ISystemMemoryInfo } from '@contracts/systemPlatformFeature';
import { readSystemMemoryInfo } from '@electron/resources/systemMemoryInfo';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('host-memory-pressure');

export const HOST_MEMORY_PRESSURE_SAMPLE_INTERVAL_MS = 2_000;

let configuredHostTotalRamBytes = 0;

export function setConfiguredHostTotalRamBytes(totalRamBytes: number) {
    configuredHostTotalRamBytes = typeof totalRamBytes === 'number' && Number.isFinite(totalRamBytes) && totalRamBytes > 0 ? totalRamBytes : 0;
}

export function getConfiguredHostTotalRamBytes() {
    return configuredHostTotalRamBytes;
}

export type THostMemoryPressureListener = (level: THostMemoryPressureLevel, previous: THostMemoryPressureLevel) => void;

export interface IHostMemoryPressureMonitorOptions {
    getTotalRamBytes?: () => number;
    readMemoryInfo?: () => ISystemMemoryInfo | null;
    sampleIntervalMs?: number;
}

export interface IHostMemoryPressureMonitor {
    start(): boolean;
    stop(): void;
    sampleNow(): THostMemoryPressureLevel | null;
    isActive(): boolean;
    getPressureLevel(): THostMemoryPressureLevel | null;
    onPressureChange(listener: THostMemoryPressureListener): () => void;
}

/**
 * Single main-process owner of memory-pressure sampling and hysteresis on
 * constrained (`<= 4 GiB`) hosts. Standard (`> 4 GiB`) and unknown-RAM hosts
 * stay inactive and return `null` so their existing behavior is untouched.
 */
export function createHostMemoryPressureMonitor(options: IHostMemoryPressureMonitorOptions = {}): IHostMemoryPressureMonitor {
    const getTotalRamBytes = options.getTotalRamBytes ?? getConfiguredHostTotalRamBytes;
    const readMemory = options.readMemoryInfo ?? readSystemMemoryInfo;
    const sampleIntervalMs = options.sampleIntervalMs ?? HOST_MEMORY_PRESSURE_SAMPLE_INTERVAL_MS;

    const listeners = new Set<THostMemoryPressureListener>();
    let hysteresis: IMemoryPressureHysteresis | null = null;
    let configuredReserveBytes: number | null = null;
    let timer: ReturnType<typeof setInterval> | null = null;

    const ensureHysteresis = (): IMemoryPressureHysteresis | null => {
        const memoryClass = resolveHostPhysicalMemoryClass(getTotalRamBytes());
        const reserveBytes = resolveConstrainedHostPressureReserveBytes(memoryClass);
        if (reserveBytes === null) {
            return null;
        }
        if (hysteresis === null || configuredReserveBytes !== reserveBytes) {
            configuredReserveBytes = reserveBytes;
            hysteresis = createMemoryPressureHysteresis({
                moderateThresholdBytes: reserveBytes,
            });
        }
        return hysteresis;
    };

    const notifyListeners = (next: THostMemoryPressureLevel, previous: THostMemoryPressureLevel) => {
        for (const listener of [...listeners]) {
            try {
                listener(next, previous);
            } catch (error) {
                logger.warn('Host memory pressure listener failed', { error: getErrorMessage(error) });
            }
        }
    };

    const sampleNow = (): THostMemoryPressureLevel | null => {
        const machine = ensureHysteresis();
        if (machine === null) {
            return null;
        }
        const previous = machine.getLevel();
        let info: ISystemMemoryInfo | null = null;
        try {
            info = readMemory();
        } catch {
            info = null;
        }
        const next = info === null ? previous : machine.sample(info.availableBytes);
        if (next !== previous) {
            notifyListeners(next, previous);
        }
        return next;
    };

    const start = (): boolean => {
        const machine = ensureHysteresis();
        if (machine === null) {
            return false;
        }
        if (timer !== null) {
            return true;
        }
        sampleNow();
        timer = setInterval(() => {
            sampleNow();
        }, sampleIntervalMs);
        timer.unref?.();
        return true;
    };

    const stop = () => {
        if (timer !== null) {
            clearInterval(timer);
            timer = null;
        }
    };

    return {
        start,
        stop,
        sampleNow,
        isActive: () => timer !== null,
        getPressureLevel: () => {
            const machine = ensureHysteresis();
            return machine === null ? null : machine.getLevel();
        },
        onPressureChange(listener) {
            listeners.add(listener);
            return () => {
                listeners.delete(listener);
            };
        },
    };
}

const defaultHostMemoryPressureMonitor = createHostMemoryPressureMonitor();

export function startHostMemoryPressureMonitor() {
    return defaultHostMemoryPressureMonitor.start();
}

export function stopHostMemoryPressureMonitor() {
    defaultHostMemoryPressureMonitor.stop();
}

export function sampleHostMemoryPressureNow() {
    return defaultHostMemoryPressureMonitor.sampleNow();
}

export function getHostMemoryPressureLevel() {
    return defaultHostMemoryPressureMonitor.getPressureLevel();
}

export function onHostMemoryPressureChange(listener: THostMemoryPressureListener) {
    return defaultHostMemoryPressureMonitor.onPressureChange(listener);
}
