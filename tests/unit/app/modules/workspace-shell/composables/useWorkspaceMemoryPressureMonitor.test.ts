import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { IHostRasterBudgetSnapshot, THostMemoryPressureLevel } from '@contracts/hostPlatformFeature';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import type { ISystemMemoryInfo } from '@contracts/systemPlatformFeature';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

const mocks = vi.hoisted(() => ({
    getMemoryInfo: vi.fn<() => ISystemMemoryInfo | null>(),
    getResourceProfile: vi.fn<() => Partial<IHostResourceProfileSnapshot>>(),
    getRasterBudget: vi.fn<() => Promise<IHostRasterBudgetSnapshot | null>>(),
    getMemoryPressure: vi.fn<() => Promise<THostMemoryPressureLevel | null>>(),
    rasterBudgetListeners: new Set<(snapshot: IHostRasterBudgetSnapshot) => void>(),
    memoryPressureListeners: new Set<(level: THostMemoryPressureLevel) => void>(),
    onRasterBudgetChange: vi.fn((callback: (snapshot: IHostRasterBudgetSnapshot) => void) => {
        mocks.rasterBudgetListeners.add(callback);
        return () => {
            mocks.rasterBudgetListeners.delete(callback);
        };
    }),
    onMemoryPressureChange: vi.fn((callback: (level: THostMemoryPressureLevel) => void) => {
        mocks.memoryPressureListeners.add(callback);
        return () => {
            mocks.memoryPressureListeners.delete(callback);
        };
    }),
    intervalCallbacks: [] as Array<() => void>,
    intervalPaused: false,
    useIntervalFn: vi.fn((callback: () => void, _intervalMs?: number, options?: { immediate?: boolean }) => {
        mocks.intervalCallbacks.push(callback);
        mocks.intervalPaused = options?.immediate === false;
        return {
            isActive: {
                get value() {
                    return !mocks.intervalPaused;
                },
            },
            pause: () => {
                mocks.intervalPaused = true;
            },
            resume: () => {
                mocks.intervalPaused = false;
            },
        };
    }),
}));

vi.mock('@vueuse/core', () => ({ useIntervalFn: mocks.useIntervalFn }));
const platformApi = createElectronPlatformApiFixture({
    system: { getMemoryInfo: mocks.getMemoryInfo },
    host: {
        getResourceProfile: mocks.getResourceProfile as never,
        getRasterBudget: mocks.getRasterBudget,
        onRasterBudgetChange: mocks.onRasterBudgetChange,
        getMemoryPressure: mocks.getMemoryPressure,
        onMemoryPressureChange: mocks.onMemoryPressureChange,
    },
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));
vi.mock('@app/utils/electronPlatformBridge', () => ({
    getRawElectronPlatformApi: () => platformApi,
    hasElectronPlatformBridge: () => true,
}));

function useHost(totalBytes: number, availableBytes: number, logicalCpus: number, tier: IHostResourceProfileSnapshot['tier']) {
    mocks.getResourceProfile.mockReturnValue({
        logicalCpus,
        performanceMode: 'auto',
        tier,
        totalRamBytes: totalBytes,
    });
    mocks.getMemoryInfo.mockReturnValue({
        availableBytes,
        freeBytes: availableBytes,
        totalBytes,
    });
}

// Each test gets a fresh controller singleton, as each app start does.
async function loadMonitor() {
    const [{ useWorkspaceMemoryPressureMonitor }, { workspaceSurfaceBudgetController }] = await Promise.all([
        import('@app/modules/workspace-shell/composables/useWorkspaceMemoryPressureMonitor'),
        import('@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController'),
    ]);
    return {
        controller: workspaceSurfaceBudgetController,
        useWorkspaceMemoryPressureMonitor,
        runInterval: () => mocks.intervalCallbacks.at(-1)?.(),
    };
}

describe('workspace memory pressure monitor', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.intervalCallbacks.length = 0;
        mocks.intervalPaused = false;
        mocks.rasterBudgetListeners.clear();
        mocks.memoryPressureListeners.clear();
        mocks.getRasterBudget.mockResolvedValue(null);
        mocks.getMemoryPressure.mockResolvedValue(null);
        useHost(32 * GIB, 16 * GIB, 8, 'high');
    });

    it('keeps a nearly full raster ledger resident while host memory is healthy', async () => {
        const { controller, useWorkspaceMemoryPressureMonitor, runInterval } = await loadMonitor();
        useWorkspaceMemoryPressureMonitor();
        const evict = vi.fn();
        const reservedBytes = Math.floor(controller.getSnapshot().maxBytes * 0.95);
        controller.reserve({
            scopeId: 'nearby-pages',
            category: 'pdf-page-canvas',
            bytes: reservedBytes,
            evict,
        });

        for (let sample = 0; sample < 5; sample += 1) {
            runInterval();
            expect(controller.getSnapshot()).toMatchObject({
                pressureLevel: 'none',
                reservedBytes,
            });
        }
        expect(evict).not.toHaveBeenCalled();
    });

    it('keeps a lease that fits the final budget when the cap rises and pressure tightens in one sample', async () => {
        mocks.getResourceProfile.mockReturnValue({
            logicalCpus: 8,
            performanceMode: 'low',
            tier: 'low',
            totalRamBytes: 32 * GIB,
        });
        mocks.getMemoryInfo.mockReturnValue(null);
        const { controller, useWorkspaceMemoryPressureMonitor, runInterval } = await loadMonitor();
        useWorkspaceMemoryPressureMonitor();
        expect(controller.getSnapshot()).toMatchObject({
            maxBytes: 768 * MIB,
            pressureLevel: 'none',
        });
        const evict = vi.fn();
        controller.reserve({
            scopeId: 'nearby-pages',
            category: 'pdf-page-canvas',
            bytes: 700 * MIB,
            evict,
        });

        mocks.getMemoryInfo.mockReturnValue({
            availableBytes: 3 * GIB,
            freeBytes: 3 * GIB,
            totalBytes: 32 * GIB,
        });
        runInterval();

        expect(controller.getSnapshot()).toMatchObject({
            maxBytes: 1536 * MIB,
            effectiveMaxBytes: 1152 * MIB,
            pressureLevel: 'moderate',
            reservedBytes: 700 * MIB,
        });
        expect(evict).not.toHaveBeenCalled();
    });

    it('tightens and relaxes the raster budget as host memory falls and recovers', async () => {
        const { controller, useWorkspaceMemoryPressureMonitor, runInterval } = await loadMonitor();
        useWorkspaceMemoryPressureMonitor();
        const levels = [3 * GIB, 1 * GIB, 8 * GIB].map((availableBytes) => {
            useHost(32 * GIB, availableBytes, 8, 'high');
            runInterval();
            const snapshot = controller.getSnapshot();
            return [snapshot.pressureLevel, snapshot.effectiveMaxBytes / snapshot.maxBytes];
        });

        expect(levels).toEqual([
            ['moderate', 0.75],
            ['critical', 0.5],
            ['none', 1],
        ]);
    });

    it('applies main-pushed per-window raster shares immediately, evicts excess surfaces, and restores on close', async () => {
        mocks.getRasterBudget.mockResolvedValue({
            maxRasterSurfaceBytes: 1536 * MIB,
            hostPoolBytes: 1536 * MIB,
            windowCount: 1,
        });
        const { controller, useWorkspaceMemoryPressureMonitor } = await loadMonitor();
        const budget = useWorkspaceMemoryPressureMonitor();
        await Promise.resolve();

        const evicted: string[] = [];
        controller.reserve({
            scopeId: 'cached-pages',
            category: 'pdf-page-canvas',
            bytes: 600 * MIB,
            priority: 10,
            evict: () => evicted.push('cached-pages'),
        });
        controller.reserve({
            scopeId: 'visible-page',
            category: 'pdf-page-canvas',
            bytes: 400 * MIB,
            priority: 100,
            canEvict: () => false,
        });
        expect(controller.getSnapshot()).toMatchObject({
            maxBytes: 1536 * MIB,
            reservedBytes: 1000 * MIB,
        });

        // Second window opens: main pushes halved share (768 MiB), immediately reclaiming cached surfaces.
        for (const listener of mocks.rasterBudgetListeners) {
            listener({
                maxRasterSurfaceBytes: 768 * MIB,
                hostPoolBytes: 1536 * MIB,
                windowCount: 2,
            });
        }

        expect(evicted).toEqual(['cached-pages']);
        expect(controller.getSnapshot()).toMatchObject({
            maxBytes: 768 * MIB,
            effectiveMaxBytes: 768 * MIB,
            reservedBytes: 400 * MIB,
        });
        expect(budget.value.maxRasterSurfaceBytes).toBe(768 * MIB);

        // Second window closes: main restores full 1-window share (1536 MiB).
        for (const listener of mocks.rasterBudgetListeners) {
            listener({
                maxRasterSurfaceBytes: 1536 * MIB,
                hostPoolBytes: 1536 * MIB,
                windowCount: 1,
            });
        }

        expect(controller.getSnapshot()).toMatchObject({
            maxBytes: 1536 * MIB,
            effectiveMaxBytes: 1536 * MIB,
        });
        expect(budget.value.maxRasterSurfaceBytes).toBe(1536 * MIB);
    });

    it('does not let a stale initial raster budget pull overwrite a newer live broadcast', async () => {
        let resolveInitial!: (snapshot: IHostRasterBudgetSnapshot | null) => void;
        mocks.getRasterBudget.mockReturnValue(
            new Promise((resolve) => {
                resolveInitial = resolve;
            }),
        );
        const { controller, useWorkspaceMemoryPressureMonitor } = await loadMonitor();
        const budget = useWorkspaceMemoryPressureMonitor();

        for (const listener of mocks.rasterBudgetListeners) {
            listener({
                maxRasterSurfaceBytes: 768 * MIB,
                hostPoolBytes: 1536 * MIB,
                windowCount: 2,
            });
        }
        resolveInitial({
            maxRasterSurfaceBytes: 1536 * MIB,
            hostPoolBytes: 1536 * MIB,
            windowCount: 1,
        });
        await Promise.resolve();
        await Promise.resolve();

        expect(controller.getSnapshot().maxBytes).toBe(768 * MIB);
        expect(budget.value.maxRasterSurfaceBytes).toBe(768 * MIB);
    });

    it('applies main-pushed pressure transitions on constrained hosts even while the window is hidden/minimized', async () => {
        useHost(4 * GIB, 1500 * MIB, 4, 'low');
        mocks.getMemoryPressure.mockResolvedValue('none');
        vi.stubGlobal('document', {
            visibilityState: 'hidden',
            addEventListener: vi.fn(),
            removeEventListener: vi.fn(),
        });
        try {
            const { controller, useWorkspaceMemoryPressureMonitor } = await loadMonitor();
            const budget = useWorkspaceMemoryPressureMonitor();
            await Promise.resolve();

            const evicted: string[] = [];
            controller.reserve({
                scopeId: 'cached-pages',
                category: 'pdf-page-canvas',
                bytes: 160 * MIB,
                priority: 10,
                evict: () => evicted.push('cached-pages'),
            });
            expect(budget.value.maxRasterSurfaceBytes).toBe(192 * MIB);
            expect(budget.value.targetWarmViewers).toBe(1);

            for (const listener of mocks.memoryPressureListeners) {
                listener('moderate');
            }
            expect(evicted).toEqual(['cached-pages']);
            expect(controller.getSnapshot()).toMatchObject({
                pressureLevel: 'moderate',
                maxBytes: 192 * MIB,
                effectiveMaxBytes: Math.floor(192 * MIB * 0.75),
            });
            expect(budget.value.targetWarmViewers).toBe(0);
            expect(mocks.intervalPaused).toBe(true);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('subscribes to main memory pressure on 8 GiB hosts and stays unsubscribed on >8 GiB hosts', async () => {
        useHost(8 * GIB, 4 * GIB, 4, 'low');
        mocks.getMemoryPressure.mockResolvedValue('none');
        const { useWorkspaceMemoryPressureMonitor } = await loadMonitor();
        useWorkspaceMemoryPressureMonitor();
        expect(mocks.onMemoryPressureChange).toHaveBeenCalledTimes(1);
        expect(mocks.getMemoryPressure).toHaveBeenCalledTimes(1);

        mocks.onMemoryPressureChange.mockClear();
        mocks.getMemoryPressure.mockClear();
        useHost(16 * GIB, 8 * GIB, 8, 'high');
        useWorkspaceMemoryPressureMonitor();
        expect(mocks.onMemoryPressureChange).not.toHaveBeenCalled();
        expect(mocks.getMemoryPressure).not.toHaveBeenCalled();
    });
});
