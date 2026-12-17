import { getCurrentScope, onScopeDispose } from 'vue';
import { useIntervalFn } from '@vueuse/core';
import type { IHostRasterBudgetSnapshot } from '@contracts/hostPlatformFeature';
import {
    createMemoryPressureHysteresis,
    resolveConstrainedHostPressureReserveBytes,
    resolveHostPressureReserveBytes,
    type IMemoryPressureHysteresis,
    type THostMemoryPressureLevel,
} from '@contracts/hostResourceProfile';
import { guardAsync } from '@app/utils/asyncGuard';
import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';
import { getHostCapability } from '@app/utils/getHostCapability';
import { getSystemCapability } from '@app/utils/getSystemCapability';
import { resolveWorkspaceMemoryBudget, workspaceSurfaceBudgetController } from '@app/modules/document-viewer/public/memoryBudget';
import { resolveWorkspaceResourcePressureLevel } from '@app/modules/workspace-shell/memory/resolveWorkspaceResourcePressureLevel';
import { resolvePerformanceProfile } from '@app/utils/performanceProfile';

const MEMORY_SAMPLE_INTERVAL_MS = 2_000;

/** Keeps the renderer raster ledger aligned with live host memory headroom and per-window share. */
export const useWorkspaceMemoryPressureMonitor = () => {
    const performanceProfile = resolvePerformanceProfile();
    const constrainedMemoryClass = performanceProfile.physicalMemoryClass ?? 'standard';
    const hostTotalRamBytes = getRawElectronPlatformApi()?.host.getResourceProfile()?.totalRamBytes ?? 0;
    const monitoredReserveBytes =
        resolveHostPressureReserveBytes(hostTotalRamBytes) ?? resolveConstrainedHostPressureReserveBytes(constrainedMemoryClass);
    const isHostPressureMonitored = monitoredReserveBytes !== null;
    const localHysteresis: IMemoryPressureHysteresis | null =
        monitoredReserveBytes === null ? null : createMemoryPressureHysteresis({ moderateThresholdBytes: monitoredReserveBytes });

    const currentBudget = shallowRef(resolveWorkspaceMemoryBudget({ performanceProfile }));
    let hostRasterSurfaceBytes: number | undefined;
    let receivedLiveRasterBudgetEvent = false;
    let hostMemoryPressureLevel: THostMemoryPressureLevel | null = null;
    let receivedLivePressureEvent = false;
    let disposed = false;

    const applyResolvedBudget = (
        environment: { totalMemoryBytes: number } | undefined,
        pressureLevel: THostMemoryPressureLevel,
        baseBudget = resolveWorkspaceMemoryBudget({
            environment,
            performanceProfile,
            hostRasterSurfaceBytes,
        }),
    ) => {
        workspaceSurfaceBudgetController.setBudget({
            maxBytes: baseBudget.maxRasterSurfaceBytes,
            pressureLevel,
        });
        currentBudget.value = resolveWorkspaceMemoryBudget({
            environment,
            performanceProfile,
            pressure: { level: pressureLevel },
            hostRasterSurfaceBytes,
        });
    };

    const sample = () => {
        const memoryInfo = getSystemCapability().getMemoryInfo();
        const environment = memoryInfo ? { totalMemoryBytes: memoryInfo.totalBytes } : undefined;
        const baseBudget = resolveWorkspaceMemoryBudget({
            environment,
            performanceProfile,
            hostRasterSurfaceBytes,
        });
        const pressureLevel: THostMemoryPressureLevel =
            isHostPressureMonitored && hostMemoryPressureLevel !== null
                ? hostMemoryPressureLevel
                : localHysteresis !== null
                  ? memoryInfo === null
                      ? localHysteresis.getLevel()
                      : localHysteresis.sample(memoryInfo.availableBytes)
                  : resolveWorkspaceResourcePressureLevel({
                        memoryInfo,
                        systemFreeReserveBytes: baseBudget.systemFreeReserveBytes,
                    });
        applyResolvedBudget(environment, pressureLevel, baseBudget);
    };

    const isDocumentHidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';

    const interval = useIntervalFn(
        () => {
            if (!disposed && !isDocumentHidden() && !(isHostPressureMonitored && hostMemoryPressureLevel !== null)) {
                sample();
            }
        },
        MEMORY_SAMPLE_INTERVAL_MS,
        { immediate: !isDocumentHidden() },
    );

    const applyHostRasterBudget = (snapshot: IHostRasterBudgetSnapshot | null) => {
        if (disposed || !snapshot) {
            return false;
        }
        const nextBytes = snapshot.maxRasterSurfaceBytes;
        if (typeof nextBytes !== 'number' || !Number.isFinite(nextBytes) || nextBytes <= 0) {
            return false;
        }
        if (hostRasterSurfaceBytes !== nextBytes) {
            hostRasterSurfaceBytes = nextBytes;
            sample();
        }
        return true;
    };

    const applyHostMemoryPressure = (level: THostMemoryPressureLevel | null) => {
        if (disposed || !isHostPressureMonitored || level === null) {
            return false;
        }
        const changed = hostMemoryPressureLevel !== level;
        hostMemoryPressureLevel = level;
        // Main owns periodic 2 s sampling on constrained hosts; stop local polling
        // while still applying pushed transitions immediately even when minimized/hidden.
        interval?.pause();
        if (changed) {
            applyResolvedBudget(undefined, level);
        }
        return true;
    };

    sample();
    const host = getHostCapability();
    const unsubscribeRasterBudget = host.onRasterBudgetChange((snapshot) => {
        if (applyHostRasterBudget(snapshot)) {
            receivedLiveRasterBudgetEvent = true;
        }
    });
    const unsubscribeMemoryPressure = isHostPressureMonitored
        ? host.onMemoryPressureChange((level) => {
              if (applyHostMemoryPressure(level)) {
                  receivedLivePressureEvent = true;
              }
          })
        : () => undefined;

    guardAsync(
        host.getRasterBudget().then((snapshot) => {
            if (!receivedLiveRasterBudgetEvent) {
                applyHostRasterBudget(snapshot);
            }
        }),
        {
            category: 'background-diagnostic',
            scope: 'workspace-memory',
            message: 'Failed to read host raster budget',
        },
    );
    if (isHostPressureMonitored) {
        guardAsync(
            host.getMemoryPressure().then((level) => {
                if (!receivedLivePressureEvent) {
                    applyHostMemoryPressure(level);
                }
            }),
            {
                category: 'background-diagnostic',
                scope: 'workspace-memory',
                message: 'Failed to read host memory pressure',
            },
        );
    }

    const handleVisibilityChange = () => {
        if (disposed) {
            return;
        }
        if (isHostPressureMonitored && hostMemoryPressureLevel !== null) {
            // Main pushes pressure updates directly regardless of visibility.
            return;
        }
        if (isDocumentHidden()) {
            interval?.pause();
            return;
        }
        sample();
        interval?.resume();
    };

    const removeVisibilityListener =
        typeof document !== 'undefined' && typeof document.addEventListener === 'function'
            ? (() => {
                  document.addEventListener('visibilitychange', handleVisibilityChange);
                  return () => document.removeEventListener('visibilitychange', handleVisibilityChange);
              })()
            : () => undefined;

    if (getCurrentScope()) {
        onScopeDispose(() => {
            disposed = true;
            interval?.pause();
            removeVisibilityListener();
            unsubscribeRasterBudget();
            unsubscribeMemoryPressure();
        });
    }
    return shallowReadonly(currentBudget);
};
