import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IHostRasterBudgetSnapshot } from '@contracts/hostPlatformFeature';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import type { ISystemMemoryInfo } from '@contracts/systemPlatformFeature';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { BROWSER_SETTINGS_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

const mocks = vi.hoisted(() => ({
    getMemoryInfo: vi.fn<() => ISystemMemoryInfo | null>(),
    getResourceProfile: vi.fn<() => Partial<IHostResourceProfileSnapshot>>(),
    getRasterBudget: vi.fn<() => Promise<IHostRasterBudgetSnapshot | null>>(),
    rasterBudgetListeners: new Set<(snapshot: IHostRasterBudgetSnapshot) => void>(),
    onRasterBudgetChange: vi.fn((callback: (snapshot: IHostRasterBudgetSnapshot) => void) => {
        mocks.rasterBudgetListeners.add(callback);
        return () => {
            mocks.rasterBudgetListeners.delete(callback);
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
    },
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));

function useHost(
    totalBytes: number,
    availableBytes: number,
    logicalCpus: number,
    tier: IHostResourceProfileSnapshot['tier'],
    performanceMode: 'auto' | 'low' = 'auto',
) {
    mocks.getResourceProfile.mockReturnValue({
        logicalCpus,
        performanceMode,
        tier,
        totalRamBytes: totalBytes,
    });
    mocks.getMemoryInfo.mockReturnValue({
        availableBytes,
        freeBytes: availableBytes,
        totalBytes,
    });
    const storedSettings = performanceMode === 'low' ? JSON.stringify({ ...DEFAULT_SETTINGS, performanceMode: 'low' }) : null;
    vi.stubGlobal('window', {
        localStorage: {
            getItem: (key: string) => (key === BROWSER_SETTINGS_STORAGE_KEY ? storedSettings : null),
        },
    });
    vi.stubGlobal('document', {
        cookie: '',
        visibilityState: 'visible',
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
    });
    vi.stubGlobal('navigator', {
        deviceMemory: Math.round(totalBytes / GIB),
        hardwareConcurrency: logicalCpus,
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36',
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
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.intervalCallbacks.length = 0;
        mocks.intervalPaused = false;
        mocks.rasterBudgetListeners.clear();
        mocks.getRasterBudget.mockResolvedValue(null);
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
        useHost(32 * GIB, 16 * GIB, 8, 'low', 'low');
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
});
