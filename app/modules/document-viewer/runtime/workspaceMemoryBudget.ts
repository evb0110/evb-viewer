import {
    MOBILE_RASTER_BUDGET_MAX_BYTES,
    resolvePerformanceProfile,
    type IPerformanceProfile,
    type IPerformanceProfileEnvironment,
} from '@app/utils/performanceProfile';
import {
    HOST_MEMORY_VERY_LOW_2G_MAX_GIB,
    HOST_MEMORY_VERY_LOW_4G_MAX_GIB,
    HOST_RASTER_POOL_MAX_BYTES,
    HOST_RASTER_POOL_VERY_LOW_2G_BYTES,
    HOST_RASTER_POOL_VERY_LOW_4G_BYTES,
    HOST_WINDOW_RASTER_SHARE_MIN_BYTES,
    resolveConstrainedHostPressureReserveBytes,
    resolveConstrainedHostRasterPoolBytes,
    resolveConstrainedHostWarmViewersBase,
    resolveHostPhysicalMemoryClass,
    resolveHostRasterPoolBytes,
    type THostPhysicalMemoryClass,
    type THostResourceTier,
} from '@contracts/hostResourceProfile';
import {
    normalizeMemoryPressureLevel,
    type IRuntimeMemoryPressureSignal,
    type TMemoryPressureLevel,
} from '@app/utils/viewerResidencyPolicy';

const MIB = 1024 ** 2;

interface IWorkspaceMemoryBudgetBase {
    maxWarmViewers: number;
    maxEstimatedWorkspaceBytes: number;
    reclaimTargetBytes: number;
}

const SYSTEM_FREE_RESERVE_MIN_BYTES = 1024 * MIB;
const SYSTEM_FREE_RESERVE_MAX_BYTES = 4096 * MIB;
const SOFTWARE_GPU_RASTER_BUDGET_MAX_BYTES = 256 * MIB;

export interface IResolveWorkspaceMemoryBudgetOptions {
    environment?: IPerformanceProfileEnvironment | undefined;
    performanceProfile?: IPerformanceProfile | undefined;
    pressure?: IRuntimeMemoryPressureSignal | undefined;
    hostRasterSurfaceBytes?: number | undefined;
}

export interface IWorkspaceMemoryBudget {
    deviceTier: THostResourceTier;
    pressureLevel: TMemoryPressureLevel;
    maxWarmViewers: number;
    targetWarmViewers: number;
    maxCachedPdfPagesPerViewer: number;
    maxEstimatedWorkspaceBytes: number;
    maxRasterSurfaceBytes: number;
    systemFreeReserveBytes: number;
    reclaimTargetBytes: number;
}

const BASE_BUDGETS: Record<THostResourceTier, IWorkspaceMemoryBudgetBase> = {
    low: {
        maxWarmViewers: 2,
        maxEstimatedWorkspaceBytes: 768 * MIB,
        reclaimTargetBytes: 128 * MIB,
    },
    medium: {
        maxWarmViewers: 3,
        maxEstimatedWorkspaceBytes: 1536 * MIB,
        reclaimTargetBytes: 256 * MIB,
    },
    high: {
        maxWarmViewers: 5,
        maxEstimatedWorkspaceBytes: 3072 * MIB,
        reclaimTargetBytes: 512 * MIB,
    },
};

function resolvePressureAdjustedWarmViewers(baseWarmViewers: number, pressureLevel: TMemoryPressureLevel) {
    if (pressureLevel === 'critical') {
        return 0;
    }

    if (pressureLevel === 'moderate') {
        return Math.max(0, baseWarmViewers - 1);
    }

    return baseWarmViewers;
}

function clamp(value: number, minimum: number, maximum: number) {
    return Math.min(maximum, Math.max(minimum, value));
}

function resolvePositiveNumber(value: number | null | undefined) {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : null;
}

function resolveTotalMemoryBytes(options: IResolveWorkspaceMemoryBudgetOptions) {
    return resolvePositiveNumber(options.environment?.totalMemoryBytes);
}

function resolveDesktopWebConstrainedRasterBytes(deviceMemoryGiB: number | null, mobile: boolean): number | null {
    if (mobile || deviceMemoryGiB === null) {
        return null;
    }
    if (deviceMemoryGiB <= HOST_MEMORY_VERY_LOW_2G_MAX_GIB) {
        return HOST_RASTER_POOL_VERY_LOW_2G_BYTES;
    }
    if (deviceMemoryGiB <= HOST_MEMORY_VERY_LOW_4G_MAX_GIB) {
        return HOST_RASTER_POOL_VERY_LOW_4G_BYTES;
    }
    return null;
}

export function resolveWorkspaceMemoryDeviceTier(performanceProfile: IPerformanceProfile): THostResourceTier {
    return performanceProfile.tier;
}

export function resolveWorkspaceMemoryBudget(options: IResolveWorkspaceMemoryBudgetOptions = {}): IWorkspaceMemoryBudget {
    const performanceProfile = options.performanceProfile ?? resolvePerformanceProfile(options.environment);
    const deviceTier = resolveWorkspaceMemoryDeviceTier(performanceProfile);
    const pressureLevel = normalizeMemoryPressureLevel(options.pressure?.level);
    const base = BASE_BUDGETS[deviceTier];
    const totalMemoryBytes = resolveTotalMemoryBytes(options);
    const physicalMemoryClass: THostPhysicalMemoryClass =
        totalMemoryBytes !== null
            ? resolveHostPhysicalMemoryClass(totalMemoryBytes)
            : (performanceProfile.physicalMemoryClass ?? 'standard');
    const baseWarmViewers = resolveConstrainedHostWarmViewersBase(physicalMemoryClass) ?? base.maxWarmViewers;
    const maxWarmViewers = resolvePressureAdjustedWarmViewers(baseWarmViewers, pressureLevel);
    const hostRasterSurfaceBytes =
        typeof options.hostRasterSurfaceBytes === 'number' &&
        Number.isFinite(options.hostRasterSurfaceBytes) &&
        options.hostRasterSurfaceBytes > 0
            ? clamp(Math.floor(options.hostRasterSurfaceBytes), HOST_WINDOW_RASTER_SHARE_MIN_BYTES, HOST_RASTER_POOL_MAX_BYTES)
            : null;
    const reportedDeviceMemoryGiB =
        resolvePositiveNumber(options.environment?.deviceMemory) ?? resolvePositiveNumber(performanceProfile.reportedDeviceMemoryGiB);
    const fallbackRasterPoolBytes =
        resolveConstrainedHostRasterPoolBytes(physicalMemoryClass) ??
        resolveDesktopWebConstrainedRasterBytes(reportedDeviceMemoryGiB, performanceProfile.mobile) ??
        Math.min(base.maxEstimatedWorkspaceBytes, HOST_RASTER_POOL_MAX_BYTES);
    const maxRasterSurfaceBytes =
        hostRasterSurfaceBytes ??
        (totalMemoryBytes === null ? fallbackRasterPoolBytes : (resolveHostRasterPoolBytes(totalMemoryBytes) ?? fallbackRasterPoolBytes));
    const constrainedPressureReserveBytes = resolveConstrainedHostPressureReserveBytes(physicalMemoryClass);
    const systemFreeReserveBytes =
        constrainedPressureReserveBytes ??
        (totalMemoryBytes === null
            ? SYSTEM_FREE_RESERVE_MIN_BYTES
            : clamp(totalMemoryBytes * 0.15, SYSTEM_FREE_RESERVE_MIN_BYTES, SYSTEM_FREE_RESERVE_MAX_BYTES));

    const clampedRasterSurfaceBytes = performanceProfile.mobile
        ? Math.min(maxRasterSurfaceBytes, MOBILE_RASTER_BUDGET_MAX_BYTES)
        : maxRasterSurfaceBytes;

    return {
        deviceTier,
        pressureLevel,
        maxWarmViewers,
        targetWarmViewers: maxWarmViewers,
        maxCachedPdfPagesPerViewer: performanceProfile.maxCachedPdfPages,
        maxEstimatedWorkspaceBytes: base.maxEstimatedWorkspaceBytes,
        maxRasterSurfaceBytes: performanceProfile.softwareGpu
            ? Math.min(clampedRasterSurfaceBytes, SOFTWARE_GPU_RASTER_BUDGET_MAX_BYTES)
            : clampedRasterSurfaceBytes,
        systemFreeReserveBytes,
        reclaimTargetBytes: pressureLevel === 'critical' ? base.reclaimTargetBytes * 2 : base.reclaimTargetBytes,
    };
}
