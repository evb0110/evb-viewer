import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ISystemMemoryInfo } from '@contracts/systemPlatformFeature';

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;

const mocks = vi.hoisted(() => {
    let memoryInfo: ISystemMemoryInfo | null = null;
    return {
        getMemoryInfo: () => memoryInfo,
        setMemoryInfo: (next: ISystemMemoryInfo | null) => {
            memoryInfo = next;
        },
        readSystemMemoryInfo: vi.fn(() => memoryInfo),
    };
});

vi.mock('electron', () => ({
    BrowserWindow: {
        fromWebContents: vi.fn(() => null),
    },
    screen: {
        getDisplayMatching: vi.fn(() => ({
            scaleFactor: 1,
            workArea: { x: 0, y: 0, width: 1200, height: 800 },
            workAreaSize: { width: 1200, height: 800 },
        })),
        getDisplayNearestPoint: vi.fn(() => ({ scaleFactor: 1 })),
        getPrimaryDisplay: vi.fn(() => ({ scaleFactor: 1 })),
        on: vi.fn(),
    },
}));

vi.mock('@electron/resources/systemMemoryInfo', () => ({
    readSystemMemoryInfo: mocks.readSystemMemoryInfo,
}));

vi.mock('@electron/writeHostBugReportBundle', () => ({
    writeHostBugReportBundle: vi.fn(),
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

function createFakeWindow(id: number, options: { minimized?: boolean } = {}) {
    return {
        id,
        isDestroyed: vi.fn(() => false),
        isMinimized: vi.fn(() => options.minimized === true),
        isVisible: vi.fn(() => options.minimized !== true),
        isFocused: vi.fn(() => options.minimized !== true),
        isFullScreen: vi.fn(() => false),
        isSimpleFullScreen: vi.fn(() => false),
        isMaximized: vi.fn(() => false),
        getBounds: vi.fn(() => ({ x: 0, y: 0, width: 800, height: 600 })),
        on: vi.fn(),
        once: vi.fn(),
        removeListener: vi.fn(),
        webContents: {
            id,
            isDestroyed: vi.fn(() => false),
            send: vi.fn(),
            on: vi.fn(),
            removeListener: vi.fn(),
        },
    };
}

describe('hostMemoryPressureMonitor and multi-window broadcast', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.useFakeTimers();
        mocks.readSystemMemoryInfo.mockClear();
        mocks.setMemoryInfo(null);
    });

    afterEach(async () => {
        const { stopHostMemoryPressureMonitor } = await import('@electron/resources/hostMemoryPressureMonitor');
        stopHostMemoryPressureMonitor();
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('samples every 2s with hysteresis on constrained 4 GiB hosts and broadcasts to both visible and minimized windows', async () => {
        const { initializeHostResourceProfile } = await import('@electron/resources/hostResourceProfile');
        const { registerAppWindow } = await import('@electron/window/registry');
        const { attachHostEnvironmentToWindow, hostMainBindings, installHostEnvironmentDisplayWatcher } =
            await import('@electron/hostEnvironment');

        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) as never },
            performanceMode: 'auto',
            availableParallelism: () => 4,
            totalmem: () => 4 * GIB,
        });
        mocks.setMemoryInfo({ totalBytes: 4 * GIB, availableBytes: 1500 * MIB, freeBytes: 1500 * MIB });

        installHostEnvironmentDisplayWatcher();
        const visibleWindow = createFakeWindow(1, { minimized: false });
        const minimizedWindow = createFakeWindow(2, { minimized: true });
        attachHostEnvironmentToWindow(visibleWindow as never);
        attachHostEnvironmentToWindow(minimizedWindow as never);
        registerAppWindow(visibleWindow as never, { setAsMain: true });
        registerAppWindow(minimizedWindow as never);

        expect(hostMainBindings.snapshotHostMemoryPressureForWindow({ sender: visibleWindow.webContents } as never)).toBe('none');

        // 1st dip below 512 MiB does not enter moderate.
        mocks.setMemoryInfo({ totalBytes: 4 * GIB, availableBytes: 420 * MIB, freeBytes: 420 * MIB });
        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).not.toHaveBeenCalledWith('host:memoryPressureChanged', expect.anything());
        expect(minimizedWindow.webContents.send).not.toHaveBeenCalledWith('host:memoryPressureChanged', expect.anything());

        // 2nd consecutive dip below 512 MiB enters moderate and broadcasts to BOTH visible and minimized windows.
        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).toHaveBeenCalledWith('host:memoryPressureChanged', 'moderate');
        expect(minimizedWindow.webContents.send).toHaveBeenCalledWith('host:memoryPressureChanged', 'moderate');

        // Single drop <= 256 MiB enters critical immediately.
        mocks.setMemoryInfo({ totalBytes: 4 * GIB, availableBytes: 256 * MIB, freeBytes: 256 * MIB });
        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'critical');
        expect(minimizedWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'critical');

        // Recovery requires 3 consecutive samples >= 512 + 64 = 576 MiB to return to none.
        mocks.setMemoryInfo({ totalBytes: 4 * GIB, availableBytes: 600 * MIB, freeBytes: 600 * MIB });
        vi.advanceTimersByTime(2_000);
        vi.advanceTimersByTime(2_000);
        expect(hostMainBindings.snapshotHostMemoryPressureForWindow({ sender: visibleWindow.webContents } as never)).toBe('critical');

        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'none');
        expect(minimizedWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'none');
    });

    it('samples with a 768 MiB reserve and hysteresis on 8 GiB hosts and broadcasts to visible and minimized windows', async () => {
        const { initializeHostResourceProfile } = await import('@electron/resources/hostResourceProfile');
        const { registerAppWindow } = await import('@electron/window/registry');
        const { attachHostEnvironmentToWindow, hostMainBindings, installHostEnvironmentDisplayWatcher } =
            await import('@electron/hostEnvironment');

        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) as never },
            performanceMode: 'auto',
            availableParallelism: () => 4,
            totalmem: () => 8 * GIB,
        });
        mocks.setMemoryInfo({ totalBytes: 8 * GIB, availableBytes: 2048 * MIB, freeBytes: 2048 * MIB });

        installHostEnvironmentDisplayWatcher();
        const visibleWindow = createFakeWindow(11, { minimized: false });
        const minimizedWindow = createFakeWindow(12, { minimized: true });
        attachHostEnvironmentToWindow(visibleWindow as never);
        attachHostEnvironmentToWindow(minimizedWindow as never);
        registerAppWindow(visibleWindow as never, { setAsMain: true });
        registerAppWindow(minimizedWindow as never);

        expect(hostMainBindings.snapshotHostMemoryPressureForWindow({ sender: visibleWindow.webContents } as never)).toBe('none');

        // 1st dip below 768 MiB does not enter moderate.
        mocks.setMemoryInfo({ totalBytes: 8 * GIB, availableBytes: 640 * MIB, freeBytes: 640 * MIB });
        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).not.toHaveBeenCalledWith('host:memoryPressureChanged', expect.anything());

        // 2nd consecutive dip below 768 MiB enters moderate.
        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).toHaveBeenCalledWith('host:memoryPressureChanged', 'moderate');
        expect(minimizedWindow.webContents.send).toHaveBeenCalledWith('host:memoryPressureChanged', 'moderate');

        // Single drop <= 384 MiB enters critical immediately.
        mocks.setMemoryInfo({ totalBytes: 8 * GIB, availableBytes: 384 * MIB, freeBytes: 384 * MIB });
        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'critical');
        expect(minimizedWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'critical');

        // Recovery requires 3 consecutive samples >= 768 + 64 = 832 MiB to return to none.
        mocks.setMemoryInfo({ totalBytes: 8 * GIB, availableBytes: 850 * MIB, freeBytes: 850 * MIB });
        vi.advanceTimersByTime(2_000);
        vi.advanceTimersByTime(2_000);
        expect(hostMainBindings.snapshotHostMemoryPressureForWindow({ sender: visibleWindow.webContents } as never)).toBe('critical');

        vi.advanceTimersByTime(2_000);
        expect(visibleWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'none');
        expect(minimizedWindow.webContents.send).toHaveBeenLastCalledWith('host:memoryPressureChanged', 'none');
    });

    it('stays completely inactive on >8 GiB (16 GiB) and unknown-RAM hosts', async () => {
        const { initializeHostResourceProfile } = await import('@electron/resources/hostResourceProfile');
        const { hostMainBindings, installHostEnvironmentDisplayWatcher } = await import('@electron/hostEnvironment');
        const { getHostMemoryPressureLevel } = await import('@electron/resources/hostMemoryPressureMonitor');

        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) as never },
            performanceMode: 'auto',
            availableParallelism: () => 8,
            totalmem: () => 16 * GIB,
        });
        mocks.setMemoryInfo({ totalBytes: 16 * GIB, availableBytes: 200 * MIB, freeBytes: 200 * MIB });

        installHostEnvironmentDisplayWatcher();
        vi.advanceTimersByTime(10_000);

        expect(mocks.readSystemMemoryInfo).not.toHaveBeenCalled();
        expect(getHostMemoryPressureLevel()).toBeNull();
        expect(hostMainBindings.snapshotHostMemoryPressureForWindow({ sender: {} as never } as never)).toBeNull();
    });
});
