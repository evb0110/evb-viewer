import { isRecord } from '@contracts/runtimeGuards';

export type THostResourceTier = 'low' | 'medium' | 'high';
export type THostPhysicalMemoryClass = 'very-low-2g' | 'very-low-4g' | 'standard';
export type THostMemoryPressureLevel = 'none' | 'moderate' | 'critical';
export type TDocumentSavePerformanceTier = 'low' | 'balanced' | 'high';
export type TPerformanceMode = 'auto' | THostResourceTier;

export type IHostGpuStatusSnapshot = Readonly<Record<string, string>>;

const CANVAS_GPU_FEATURES = ['2d_canvas', 'gpu_compositing', 'rasterization'] as const;

export function usesSoftwareCanvasRendering(gpuStatus?: IHostGpuStatusSnapshot) {
    return CANVAS_GPU_FEATURES.some((feature) => gpuStatus?.[feature]?.includes('software') === true);
}

export interface IHostResourceProfileSnapshot {
    readonly logicalCpus: number;
    readonly totalRamBytes: number;
    readonly safeMode: boolean;
    readonly gpuStatus?: IHostGpuStatusSnapshot;
    readonly detectedTier: THostResourceTier;
    readonly performanceMode: TPerformanceMode;
    readonly tier: THostResourceTier;
}

export interface IHostResourceTierInputs {
    logicalCpus: number;
    totalRamBytes: number;
}

export const HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX = '--evb-host-resource-profile=';

export const HOST_TIER_LOW_RAM_MAX_GIB = 8;
export const HOST_TIER_MODEST_RAM_MAX_GIB = 12;
export const HOST_TIER_HIGH_RAM_MIN_GIB = 16;
export const HOST_TIER_LOW_CPU_MAX = 2;
export const HOST_TIER_MODEST_CPU_MAX = 4;
export const HOST_TIER_HIGH_CPU_MIN = 8;

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;

export const HOST_MEMORY_VERY_LOW_2G_MAX_GIB = 2;
export const HOST_MEMORY_VERY_LOW_4G_MAX_GIB = 4;
export const HOST_MEMORY_COMPACT_8G_MAX_GIB = 8;
export const HOST_MEMORY_VERY_LOW_2G_MAX_BYTES = HOST_MEMORY_VERY_LOW_2G_MAX_GIB * GIB;
export const HOST_MEMORY_VERY_LOW_4G_MAX_BYTES = HOST_MEMORY_VERY_LOW_4G_MAX_GIB * GIB;
export const HOST_MEMORY_COMPACT_8G_MAX_BYTES = HOST_MEMORY_COMPACT_8G_MAX_GIB * GIB;

export const HOST_RASTER_POOL_RAM_FRACTION = 0.06;
export const HOST_RASTER_POOL_MIN_BYTES = 128 * MIB;
export const HOST_RASTER_POOL_MAX_BYTES = 1536 * MIB;
export const HOST_RASTER_POOL_VERY_LOW_2G_BYTES = 128 * MIB;
export const HOST_RASTER_POOL_VERY_LOW_4G_BYTES = 192 * MIB;

export const HOST_PRESSURE_RESERVE_VERY_LOW_2G_BYTES = 384 * MIB;
export const HOST_PRESSURE_RESERVE_VERY_LOW_4G_BYTES = 512 * MIB;
export const HOST_PRESSURE_RESERVE_COMPACT_8G_BYTES = 768 * MIB;
export const HOST_PRESSURE_RECOVERY_HYSTERESIS_BYTES = 64 * MIB;
export const HOST_PRESSURE_MODERATE_ENTRY_SAMPLES = 2;
export const HOST_PRESSURE_RECOVERY_SAMPLES = 3;

export interface IMemoryPressureHysteresisOptions {
    moderateThresholdBytes: number;
    criticalThresholdBytes?: number | undefined;
    recoveryHysteresisBytes?: number | undefined;
    moderateEntrySamples?: number | undefined;
    recoverySamples?: number | undefined;
}

export interface IMemoryPressureHysteresis {
    sample(availableBytes: number): THostMemoryPressureLevel;
    getLevel(): THostMemoryPressureLevel;
    reset(): void;
}

/**
 * Hysteresis state machine for constrained-host memory pressure:
 * - enters `'critical'` immediately when `availableBytes <= criticalThresholdBytes`
 * - enters `'moderate'` after `moderateEntrySamples` (default 2) consecutive samples below `moderateThresholdBytes`
 * - recovers after `recoverySamples` (default 3) consecutive samples at least `recoveryHysteresisBytes` (default 64 MiB)
 *   above the relevant entry threshold.
 */
export function createMemoryPressureHysteresis(options: IMemoryPressureHysteresisOptions): IMemoryPressureHysteresis {
    const moderateEntryBytes = options.moderateThresholdBytes;
    const criticalEntryBytes = options.criticalThresholdBytes ?? Math.floor(moderateEntryBytes / 2);
    const hysteresisBytes = options.recoveryHysteresisBytes ?? HOST_PRESSURE_RECOVERY_HYSTERESIS_BYTES;
    const moderateEntrySamples = Math.max(1, Math.floor(options.moderateEntrySamples ?? HOST_PRESSURE_MODERATE_ENTRY_SAMPLES));
    const recoverySamples = Math.max(1, Math.floor(options.recoverySamples ?? HOST_PRESSURE_RECOVERY_SAMPLES));

    const criticalRecoveryBytes = criticalEntryBytes + hysteresisBytes;
    const moderateRecoveryBytes = moderateEntryBytes + hysteresisBytes;

    let level: THostMemoryPressureLevel = 'none';
    let moderateConsecutive = 0;
    let recoverToModerateConsecutive = 0;
    let recoverToNoneConsecutive = 0;

    const resetCounters = () => {
        moderateConsecutive = 0;
        recoverToModerateConsecutive = 0;
        recoverToNoneConsecutive = 0;
    };

    return {
        sample(availableBytes: number): THostMemoryPressureLevel {
            if (typeof availableBytes !== 'number' || !Number.isFinite(availableBytes) || availableBytes < 0) {
                return level;
            }
            if (availableBytes <= criticalEntryBytes) {
                level = 'critical';
                resetCounters();
                return level;
            }

            if (level === 'none') {
                if (availableBytes < moderateEntryBytes) {
                    moderateConsecutive += 1;
                    if (moderateConsecutive >= moderateEntrySamples) {
                        level = 'moderate';
                        resetCounters();
                    }
                } else {
                    moderateConsecutive = 0;
                }
                return level;
            }

            if (level === 'moderate') {
                if (availableBytes >= moderateRecoveryBytes) {
                    recoverToNoneConsecutive += 1;
                    if (recoverToNoneConsecutive >= recoverySamples) {
                        level = 'none';
                        resetCounters();
                    }
                } else {
                    recoverToNoneConsecutive = 0;
                }
                return level;
            }

            // level === 'critical'
            if (availableBytes >= criticalRecoveryBytes) {
                recoverToModerateConsecutive += 1;
                if (availableBytes >= moderateRecoveryBytes) {
                    recoverToNoneConsecutive += 1;
                } else {
                    recoverToNoneConsecutive = 0;
                }
                if (recoverToNoneConsecutive >= recoverySamples) {
                    level = 'none';
                    resetCounters();
                } else if (recoverToModerateConsecutive >= recoverySamples) {
                    level = 'moderate';
                    resetCounters();
                }
            } else {
                recoverToModerateConsecutive = 0;
                recoverToNoneConsecutive = 0;
            }
            return level;
        },
        getLevel() {
            return level;
        },
        reset() {
            level = 'none';
            resetCounters();
        },
    };
}

export const HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_2G_MS = 5_000;
export const HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_4G_MS = 10_000;
export const HOST_EMPTY_ENGINE_HOST_KEEPALIVE_COMPACT_8G_MS = 10_000;
export const HOST_EMPTY_ENGINE_HOST_KEEPALIVE_STANDARD_MS = 30_000;
export const HOST_IDLE_STATEFUL_LANE_TTL_VERY_LOW_2G_MS = 10_000;
export const HOST_IDLE_STATEFUL_LANE_TTL_VERY_LOW_4G_MS = 20_000;

export type TEngineHostRetentionBand = 'very-low-2g' | 'very-low-4g' | 'compact-8g' | 'standard';

export interface IEngineHostRetentionPolicy {
    readonly emptyKeepaliveMs: number;
    readonly maxIdleFamilies: number | null;
    readonly warmPoolIdleTtlMs: number;
}

const ENGINE_HOST_RETENTION_BY_BAND = {
    'very-low-2g': {
        emptyKeepaliveMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_2G_MS,
        maxIdleFamilies: 1,
        warmPoolIdleTtlMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_2G_MS,
    },
    'very-low-4g': {
        emptyKeepaliveMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_4G_MS,
        maxIdleFamilies: 1,
        warmPoolIdleTtlMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_4G_MS,
    },
    'compact-8g': {
        emptyKeepaliveMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_COMPACT_8G_MS,
        maxIdleFamilies: 2,
        warmPoolIdleTtlMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_COMPACT_8G_MS,
    },
    standard: {
        emptyKeepaliveMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_STANDARD_MS,
        maxIdleFamilies: null,
        warmPoolIdleTtlMs: HOST_EMPTY_ENGINE_HOST_KEEPALIVE_STANDARD_MS,
    },
} as const satisfies Record<TEngineHostRetentionBand, IEngineHostRetentionPolicy>;

/**
 * Classifies OS-visible physical RAM into utility-process retention bands
 * without widening `isConstrainedHostMemory` (`<= 4 GiB`).
 */
export function resolveEngineHostRetentionBand(totalRamBytes: number): TEngineHostRetentionBand {
    if (typeof totalRamBytes !== 'number' || !Number.isFinite(totalRamBytes) || totalRamBytes <= 0) {
        return 'standard';
    }
    if (totalRamBytes <= HOST_MEMORY_VERY_LOW_2G_MAX_BYTES) {
        return 'very-low-2g';
    }
    if (totalRamBytes <= HOST_MEMORY_VERY_LOW_4G_MAX_BYTES) {
        return 'very-low-4g';
    }
    if (totalRamBytes <= HOST_MEMORY_COMPACT_8G_MAX_BYTES) {
        return 'compact-8g';
    }
    return 'standard';
}

const HOST_PRESSURE_RESERVE_BY_BAND = {
    'very-low-2g': HOST_PRESSURE_RESERVE_VERY_LOW_2G_BYTES,
    'very-low-4g': HOST_PRESSURE_RESERVE_VERY_LOW_4G_BYTES,
    'compact-8g': HOST_PRESSURE_RESERVE_COMPACT_8G_BYTES,
    standard: null,
} as const satisfies Record<TEngineHostRetentionBand, number | null>;

export function resolveEngineHostRetention(totalRamBytes: number): IEngineHostRetentionPolicy {
    return ENGINE_HOST_RETENTION_BY_BAND[resolveEngineHostRetentionBand(totalRamBytes)];
}

/**
 * Resolves the main-process memory-pressure reserve threshold for positive
 * OS-visible physical RAM up to 8 GiB, leaving `> 8 GiB` and unknown RAM inactive.
 */
export function resolveHostPressureReserveBytes(totalRamBytes: number): number | null {
    return HOST_PRESSURE_RESERVE_BY_BAND[resolveEngineHostRetentionBand(totalRamBytes)];
}

/**
 * Classifies positive OS-visible physical RAM into constrained bands while
 * leaving `> 4 GiB` and unknown RAM (`<= 0`, non-finite) on `'standard'`.
 */
export function resolveHostPhysicalMemoryClass(totalRamBytes: number): THostPhysicalMemoryClass {
    if (typeof totalRamBytes !== 'number' || !Number.isFinite(totalRamBytes) || totalRamBytes <= 0) {
        return 'standard';
    }
    if (totalRamBytes <= HOST_MEMORY_VERY_LOW_2G_MAX_BYTES) {
        return 'very-low-2g';
    }
    if (totalRamBytes <= HOST_MEMORY_VERY_LOW_4G_MAX_BYTES) {
        return 'very-low-4g';
    }
    return 'standard';
}

export function isConstrainedHostMemory(totalRamBytes: number): boolean {
    return resolveHostPhysicalMemoryClass(totalRamBytes) !== 'standard';
}

export function resolveConstrainedHostRasterPoolBytes(memoryClass: THostPhysicalMemoryClass): number | null {
    if (memoryClass === 'very-low-2g') {
        return HOST_RASTER_POOL_VERY_LOW_2G_BYTES;
    }
    if (memoryClass === 'very-low-4g') {
        return HOST_RASTER_POOL_VERY_LOW_4G_BYTES;
    }
    return null;
}

export function resolveConstrainedHostPressureReserveBytes(memoryClass: THostPhysicalMemoryClass): number | null {
    if (memoryClass === 'very-low-2g') {
        return HOST_PRESSURE_RESERVE_VERY_LOW_2G_BYTES;
    }
    if (memoryClass === 'very-low-4g') {
        return HOST_PRESSURE_RESERVE_VERY_LOW_4G_BYTES;
    }
    return null;
}

export function resolveConstrainedHostWarmViewersBase(memoryClass: THostPhysicalMemoryClass): number | null {
    if (memoryClass === 'very-low-2g') {
        return 0;
    }
    if (memoryClass === 'very-low-4g') {
        return 1;
    }
    return null;
}

export function resolveHostTimeoutScale(totalRamBytes: number): 1 | 2 {
    return isConstrainedHostMemory(totalRamBytes) ? 2 : 1;
}

export function resolveConstrainedEmptyEngineHostKeepaliveMs(totalRamBytes: number, standardMs: number): number {
    const memoryClass = resolveHostPhysicalMemoryClass(totalRamBytes);
    if (memoryClass === 'very-low-2g') {
        return HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_2G_MS;
    }
    if (memoryClass === 'very-low-4g') {
        return HOST_EMPTY_ENGINE_HOST_KEEPALIVE_VERY_LOW_4G_MS;
    }
    return standardMs;
}

export function resolveConstrainedIdleStatefulLaneTtlMs(totalRamBytes: number, standardMs: number): number {
    const memoryClass = resolveHostPhysicalMemoryClass(totalRamBytes);
    if (memoryClass === 'very-low-2g') {
        return HOST_IDLE_STATEFUL_LANE_TTL_VERY_LOW_2G_MS;
    }
    if (memoryClass === 'very-low-4g') {
        return HOST_IDLE_STATEFUL_LANE_TTL_VERY_LOW_4G_MS;
    }
    return standardMs;
}

/**
 * Floor for a single window's raster share: matches one low-tier settled RGBA
 * canvas (2^24 * 4 = 64 MiB) and half of the minimum host raster pool (128 MiB),
 * so even a 2-window session on a minimal host splits the pool cleanly without
 * starving a visible page.
 */
export const HOST_WINDOW_RASTER_SHARE_MIN_BYTES = 64 * MIB;
export const HOST_RASTER_BUDGET_MAX_WINDOWS = 1_024;

export interface IHostWindowRasterShare {
    readonly maxRasterSurfaceBytes: number;
    readonly hostPoolBytes: number;
    readonly windowCount: number;
}

function clampHostBytes(value: number, minimum: number, maximum: number) {
    return Math.min(maximum, Math.max(minimum, value));
}

export function resolveHostRasterPoolBytes(totalRamBytes: number): number | null {
    if (typeof totalRamBytes !== 'number' || !Number.isFinite(totalRamBytes) || totalRamBytes <= 0) {
        return null;
    }
    const constrainedBytes = resolveConstrainedHostRasterPoolBytes(resolveHostPhysicalMemoryClass(totalRamBytes));
    if (constrainedBytes !== null) {
        return constrainedBytes;
    }
    return clampHostBytes(totalRamBytes * HOST_RASTER_POOL_RAM_FRACTION, HOST_RASTER_POOL_MIN_BYTES, HOST_RASTER_POOL_MAX_BYTES);
}

/**
 * Splits the host raster pool equally across live registered windows.
 *
 * Invariants:
 * - `hostPoolBytes` is an integer in `[128 MiB, 1536 MiB]`.
 * - `windowCount` is an integer in `[1, 1024]`.
 * - `maxRasterSurfaceBytes` is an integer in `[64 MiB, 1536 MiB]`.
 * - When `windowCount * 64 MiB <= hostPoolBytes`, `windowCount * maxRasterSurfaceBytes <= hostPoolBytes`.
 * - Monotonically non-increasing as `windowCount` grows and non-decreasing as windows close.
 */
export function resolveHostWindowRasterShare(options: {
    totalRamBytes: number;
    windowCount: number;
    fallbackPoolBytes?: number | undefined;
}): IHostWindowRasterShare {
    const windowCount =
        typeof options.windowCount === 'number' && Number.isFinite(options.windowCount)
            ? Math.min(HOST_RASTER_BUDGET_MAX_WINDOWS, Math.max(1, Math.floor(options.windowCount)))
            : 1;
    const detectedPoolBytes = resolveHostRasterPoolBytes(options.totalRamBytes);
    const fallbackPoolBytes =
        typeof options.fallbackPoolBytes === 'number' && Number.isFinite(options.fallbackPoolBytes) && options.fallbackPoolBytes > 0
            ? clampHostBytes(options.fallbackPoolBytes, HOST_RASTER_POOL_MIN_BYTES, HOST_RASTER_POOL_MAX_BYTES)
            : HOST_RASTER_POOL_MAX_BYTES;
    const hostPoolBytes = Math.floor(detectedPoolBytes ?? fallbackPoolBytes);
    const maxRasterSurfaceBytes = Math.max(HOST_WINDOW_RASTER_SHARE_MIN_BYTES, Math.floor(hostPoolBytes / windowCount));
    return {
        maxRasterSurfaceBytes,
        hostPoolBytes,
        windowCount,
    };
}

function isHostResourceTier(value: unknown): value is THostResourceTier {
    return value === 'low' || value === 'medium' || value === 'high';
}

function isPerformanceMode(value: unknown): value is TPerformanceMode {
    return value === 'auto' || isHostResourceTier(value);
}

function isNonNegativeSafeInteger(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function decodeHostGpuStatusSnapshot(value: unknown): IHostGpuStatusSnapshot | null {
    if (!isRecord(value)) {
        return null;
    }

    const snapshot: Record<string, string> = {};
    for (const [featureName, status] of Object.entries(value)) {
        if (typeof status !== 'string') {
            return null;
        }
        snapshot[featureName] = status;
    }
    return snapshot;
}

export function resolveDetectedHostResourceTier(inputs: IHostResourceTierInputs): THostResourceTier {
    const { logicalCpus, totalRamBytes } = inputs;
    if (logicalCpus <= 0 || totalRamBytes <= 0) {
        return 'medium';
    }

    const ramGiB = totalRamBytes / GIB;
    if (
        ramGiB <= HOST_TIER_LOW_RAM_MAX_GIB ||
        logicalCpus <= HOST_TIER_LOW_CPU_MAX ||
        (ramGiB <= HOST_TIER_MODEST_RAM_MAX_GIB && logicalCpus <= HOST_TIER_MODEST_CPU_MAX)
    ) {
        return 'low';
    }
    if (ramGiB >= HOST_TIER_HIGH_RAM_MIN_GIB && logicalCpus >= HOST_TIER_HIGH_CPU_MIN) {
        return 'high';
    }
    return 'medium';
}

export function resolveEffectiveHostResourceTier(detectedTier: THostResourceTier, performanceMode: TPerformanceMode): THostResourceTier {
    return performanceMode === 'auto' ? detectedTier : performanceMode;
}

export function resolveDocumentSavePerformanceTier(tier: THostResourceTier): TDocumentSavePerformanceTier {
    return tier === 'medium' ? 'balanced' : tier;
}

export function decodeHostResourceProfileSnapshot(value: unknown): IHostResourceProfileSnapshot | null {
    if (
        !isRecord(value) ||
        !isNonNegativeSafeInteger(value.logicalCpus) ||
        !isNonNegativeSafeInteger(value.totalRamBytes) ||
        typeof value.safeMode !== 'boolean' ||
        !isHostResourceTier(value.detectedTier) ||
        !isPerformanceMode(value.performanceMode) ||
        !isHostResourceTier(value.tier)
    ) {
        return null;
    }

    const detectedTier = resolveDetectedHostResourceTier({
        logicalCpus: value.logicalCpus,
        totalRamBytes: value.totalRamBytes,
    });
    if (value.detectedTier !== detectedTier || value.tier !== resolveEffectiveHostResourceTier(value.detectedTier, value.performanceMode)) {
        return null;
    }

    const gpuStatus = value.gpuStatus === undefined ? undefined : decodeHostGpuStatusSnapshot(value.gpuStatus);
    if (gpuStatus === null) {
        return null;
    }

    return {
        logicalCpus: value.logicalCpus,
        totalRamBytes: value.totalRamBytes,
        safeMode: value.safeMode,
        ...(gpuStatus === undefined ? {} : { gpuStatus }),
        detectedTier: value.detectedTier,
        performanceMode: value.performanceMode,
        tier: value.tier,
    };
}
