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
export const HOST_MEMORY_VERY_LOW_2G_MAX_BYTES = HOST_MEMORY_VERY_LOW_2G_MAX_GIB * GIB;
export const HOST_MEMORY_VERY_LOW_4G_MAX_BYTES = HOST_MEMORY_VERY_LOW_4G_MAX_GIB * GIB;

export const HOST_RASTER_POOL_RAM_FRACTION = 0.06;
export const HOST_RASTER_POOL_MIN_BYTES = 128 * MIB;
export const HOST_RASTER_POOL_MAX_BYTES = 1536 * MIB;
export const HOST_RASTER_POOL_VERY_LOW_2G_BYTES = 128 * MIB;
export const HOST_RASTER_POOL_VERY_LOW_4G_BYTES = 192 * MIB;

export const HOST_PRESSURE_RESERVE_VERY_LOW_2G_BYTES = 384 * MIB;
export const HOST_PRESSURE_RESERVE_VERY_LOW_4G_BYTES = 512 * MIB;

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

/**
 * Floor for a single window's raster share: matches one low-tier settled RGBA
 * canvas (2^24 * 4 = 64 MiB) and half of the minimum host raster pool (128 MiB),
 * so even a 2-window session on a minimal host splits the pool cleanly without
 * starving a visible page.
 */
export const HOST_WINDOW_RASTER_SHARE_MIN_BYTES = 64 * MIB;
export const HOST_RASTER_BUDGET_MAX_WINDOWS = 1_024;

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

export function resolveDocumentSavePerformanceTier(tier: THostResourceTier): TDocumentSavePerformanceTier {
    return tier === 'medium' ? 'balanced' : tier;
}
