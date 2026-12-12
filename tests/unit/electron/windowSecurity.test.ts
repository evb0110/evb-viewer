import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { EventEmitter } from 'node:events';
import { createWindowSecurity } from '@electron/window/createWindowSecurity';
import type * as WindowRegistry from '@electron/window/registry';
import type * as StartupPhases from '@electron/window/rendererReady';
import type { TRendererStartupPhase } from '@contracts/windowTabsPlatformFeature';
import { createTestEventSender } from '@tests/helpers/electronEventEmitterHarness';

const mocks = vi.hoisted(() => ({
    automation: { hideWindow: true, noFocus: true },
    loadURL: vi.fn(async (_url: string) => {}),
    additionalArguments: [] as string[],
    executeJavaScript: vi.fn(async (_script: string) => {}),
    loadSettings: vi.fn(async () => ({ theme: 'dark', uiScale: 'large' })),
    openExternal: vi.fn(async () => {}),
    setupContentSecurityPolicy: vi.fn(),
    showMessageBox: vi.fn<() => Promise<{ response: number }>>(),
    totalRamBytes: 16 * 1024 ** 3,
    deferCleanCheckpointDocumentsForOomRecovery: vi.fn(async () => true),
}));

vi.mock('electron', () => ({
    app: { isPackaged: true, focus: vi.fn() },
    get BrowserWindow() {
        return StartupBrowserWindow;
    },
    dialog: { showMessageBox: mocks.showMessageBox },
    ipcMain: new EventEmitter(),
    nativeTheme: { shouldUseDarkColors: false },
    screen: { getDisplayMatching: vi.fn(() => ({ scaleFactor: 1 })) },
    shell: { openExternal: mocks.openExternal },
}));
vi.mock('@electron/config', () => ({
    config: {
        automation: mocks.automation,
        isDev: false,
        renderer: { url: 'evb-viewer://app/electron', trustedUrl: 'evb-viewer://app/electron' },
        window: { title: 'EVB Viewer' },
    },
}));
vi.mock('@electron/features/diagnostics/public', () => ({ captureMainFailure: vi.fn() }));
vi.mock('@electron/security/csp', () => ({ setupContentSecurityPolicy: mocks.setupContentSecurityPolicy }));
vi.mock('@electron/settings', () => ({ loadSettings: mocks.loadSettings }));
vi.mock('@electron/te', () => ({ te: (key: string) => key }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: createLoggerMock }));
vi.mock('@electron/window/createWindowStartupOptions', () => ({
    createWindowStartupOptions: () => ({
        additionalArguments: mocks.additionalArguments,
        bounds: { x: 0, y: 0, width: 1200, height: 800 },
    }),
}));
vi.mock('@electron/window/windowCloseHandshake', () => ({ attachNativeWindowCloseHandshake: vi.fn() }));
vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({
        logicalCpus: 4,
        totalRamBytes: mocks.totalRamBytes,
        safeMode: false,
        detectedTier: 'low',
        performanceMode: 'auto',
        tier: 'low',
    }),
}));
vi.mock('@electron/workspaceCheckpointStore', () => ({
    deferCleanCheckpointDocumentsForOomRecovery: mocks.deferCleanCheckpointDocumentsForOomRecovery,
}));

function createWindowMock() {
    return {
        once: vi.fn(),
        webContents: {
            on: vi.fn(),
            setWindowOpenHandler: vi.fn(),
        },
    };
}

function createLoggerMock() {
    return {
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    };
}

class StartupBrowserWindow extends EventEmitter {
    readonly id = 1;
    readonly webContents = Object.assign(createTestEventSender(this.id), {
        executeJavaScript: mocks.executeJavaScript,
        focus() {},
        setWindowOpenHandler() {},
    });

    private destroyed = false;

    async loadURL(url: string) {
        this.webContents.emit('did-start-navigation', {}, url, false, true);
        await mocks.loadURL(url);
    }

    isMaximized() {
        return true;
    }

    isVisible() {
        return true;
    }

    focus() {}

    isDestroyed() {
        return this.destroyed;
    }

    destroy() {
        this.destroyed = true;
        this.emit('closed');
    }
}

describe('main window startup phases', () => {
    const interactive = { phase: 'shell-interactive' } as const;
    let getRegisteredMainWindow: typeof WindowRegistry.getRegisteredMainWindow;
    let getWindowStartupPhase: typeof StartupPhases.getWindowStartupPhase;
    let publishWindowStartupPhase: typeof StartupPhases.publishWindowStartupPhase;
    let resetWindowStartupPhase: typeof StartupPhases.resetWindowStartupPhase;
    let subscribeWindowStartupPhase: typeof StartupPhases.subscribeWindowStartupPhase;

    async function startWindow() {
        const { createAppWindow } = await import('@electron/window');
        const startup = createAppWindow({ waitForInitialRendererReady: true });
        const outcome = startup.then(
            () => 'interactive' as const,
            (error: unknown) => error,
        );
        const window = getRegisteredMainWindow()!;
        await vi.advanceTimersByTimeAsync(0);
        return { window, outcome };
    }

    function endRenderer(window: NonNullable<ReturnType<typeof getRegisteredMainWindow>>) {
        window.webContents.emit('render-process-gone', {}, { reason: 'crashed', exitCode: 1 });
    }

    async function startWindowWithNativePrompts() {
        mocks.automation.hideWindow = false;
        mocks.automation.noFocus = false;
        const { createAppWindow } = await import('@electron/window');
        const startup = createAppWindow({ showStartupPlaceholder: false });
        const window = getRegisteredMainWindow()!;
        // Bootstrap resets the window's phase on a replacement main-frame navigation.
        window.webContents.on('did-start-navigation', () => resetWindowStartupPhase(window.id));
        await startup;
        return window;
    }

    beforeEach(async () => {
        vi.resetModules();
        ({ getRegisteredMainWindow } = await import('@electron/window/registry'));
        ({ getWindowStartupPhase, publishWindowStartupPhase, resetWindowStartupPhase, subscribeWindowStartupPhase } =
            await import('@electron/window/rendererReady'));
        vi.useFakeTimers();
        mocks.automation.hideWindow = true;
        mocks.automation.noFocus = true;
        mocks.loadURL.mockReset();
        mocks.additionalArguments = [];
        mocks.executeJavaScript.mockClear();
        mocks.loadSettings.mockClear();
        mocks.setupContentSecurityPolicy.mockReset();
        mocks.showMessageBox.mockReset();
        mocks.totalRamBytes = 16 * 1024 ** 3;
        mocks.deferCleanCheckpointDocumentsForOomRecovery.mockReset();
        mocks.deferCleanCheckpointDocumentsForOomRecovery.mockResolvedValue(true);
    });

    afterEach(() => {
        getRegisteredMainWindow()?.destroy();
        vi.useRealTimers();
    });

    it('keeps startup pending when a main-frame load is aborted', async () => {
        const { window, outcome } = await startWindow();
        window.webContents.emit('did-fail-load', {}, -3, 'ERR_ABORTED', 'evb-viewer://app/electron', true);
        expect(getWindowStartupPhase(window.id)).toBeNull();

        publishWindowStartupPhase(window.id, interactive);
        expect(await outcome).toBe('interactive');
    });

    it('does not publish a startup phase for a load failure after interactivity', async () => {
        const { window, outcome } = await startWindow();
        publishWindowStartupPhase(window.id, interactive);
        expect(await outcome).toBe('interactive');

        window.webContents.emit('did-start-navigation', {}, 'evb-viewer://app/electron/reload', false, true);
        window.webContents.emit('did-fail-load', {}, -6, 'ERR_FILE_NOT_FOUND', 'evb-viewer://app/electron/reload', true);
        expect(getWindowStartupPhase(window.id)).toEqual(interactive);
        expect(window.isDestroyed()).toBe(false);
    });

    it('reports renderer-gone when the window has used all three startup recoveries', async () => {
        const { window, outcome } = await startWindow();
        const phases: TRendererStartupPhase[] = [];
        subscribeWindowStartupPhase(window.id, { onPhase: (phase) => phases.push(phase), requestReveal: () => false });

        for (let recovery = 0; recovery < 3; recovery += 1) {
            endRenderer(window);
            await vi.advanceTimersByTimeAsync(0);
            expect(phases).toEqual([]);
            expect(window.isDestroyed()).toBe(false);
        }

        endRenderer(window);
        expect(phases).toEqual([{ phase: 'failed', reason: 'renderer-gone' }]);
        expect(await outcome).toEqual(new Error('Renderer startup failed (renderer-gone)'));
    });

    it('retries failed CSP setup before loading the renderer on Reload', async () => {
        const prompt = Promise.withResolvers<{ response: number }>();
        mocks.showMessageBox.mockReturnValueOnce(prompt.promise);
        mocks.setupContentSecurityPolicy.mockImplementationOnce(() => {
            throw new Error('Could not read startup CSP hashes');
        });

        const window = await startWindowWithNativePrompts();
        expect(getWindowStartupPhase(window.id)).toEqual({ phase: 'failed', reason: 'load-failed' });
        expect(mocks.loadURL).not.toHaveBeenCalled();
        expect(mocks.showMessageBox).toHaveBeenCalledTimes(1);

        prompt.resolve({ response: 1 });
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.setupContentSecurityPolicy).toHaveBeenCalledTimes(2);
        expect(mocks.loadURL).toHaveBeenCalledExactlyOnceWith('evb-viewer://app/electron');
        expect(mocks.setupContentSecurityPolicy.mock.invocationCallOrder[1]).toBeLessThan(mocks.loadURL.mock.invocationCallOrder[0]!);
    });

    it('doubles shell-ready and unresponsive delays on <=4 GiB hosts while leaving >4 GiB unchanged', async () => {
        const { resolveUnresponsiveRecoveryDelayMs } = await import('@electron/window');
        const { resolveWindowRendererReadyTimeoutMs } = await import('@electron/window/rendererReady');
        const GIB = 1024 ** 3;

        expect(resolveWindowRendererReadyTimeoutMs(2 * GIB)).toBe(60_000);
        expect(resolveWindowRendererReadyTimeoutMs(4 * GIB)).toBe(60_000);
        expect(resolveWindowRendererReadyTimeoutMs(Math.round(4.1 * GIB))).toBe(30_000);
        expect(resolveWindowRendererReadyTimeoutMs(8 * GIB)).toBe(30_000);
        expect(resolveWindowRendererReadyTimeoutMs(0)).toBe(30_000);

        expect(resolveUnresponsiveRecoveryDelayMs(2 * GIB)).toBe(30_000);
        expect(resolveUnresponsiveRecoveryDelayMs(4 * GIB)).toBe(30_000);
        expect(resolveUnresponsiveRecoveryDelayMs(8 * GIB)).toBe(15_000);
        expect(resolveUnresponsiveRecoveryDelayMs(0)).toBe(15_000);

        // Verify live 60s shell-ready timer on a 4 GiB host.
        mocks.totalRamBytes = 4 * GIB;
        const { window, outcome } = await startWindow();
        const phases: TRendererStartupPhase[] = [];
        subscribeWindowStartupPhase(window.id, { onPhase: (phase) => phases.push(phase), requestReveal: () => false });
        await vi.advanceTimersByTimeAsync(59_999);
        expect(phases).toEqual([]);
        await vi.advanceTimersByTimeAsync(1);
        expect(phases).toEqual([{ phase: 'failed', reason: 'timed-out' }]);
        expect(await outcome).toEqual(new Error('Renderer startup timed out after 60000ms'));
    });

    it('fences generation-superseded recoveries when a second render-process-gone arrives mid-reload and caps total recovery at 120s', async () => {
        mocks.totalRamBytes = 4 * 1024 ** 3;
        const { window, outcome } = await startWindow();
        const phases: TRendererStartupPhase[] = [];
        subscribeWindowStartupPhase(window.id, { onPhase: (phase) => phases.push(phase), requestReveal: () => false });
        const hungLoad1 = Promise.withResolvers<void>();
        const hungLoad2 = Promise.withResolvers<void>();
        mocks.loadURL.mockImplementationOnce(() => hungLoad1.promise);
        mocks.loadURL.mockImplementationOnce(() => hungLoad2.promise);

        // 1st render-process-gone starts recovery generation 1 (loadURL hangs).
        await vi.advanceTimersByTimeAsync(50_000);
        endRenderer(window);
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.loadURL).toHaveBeenCalledTimes(2); // initial + recovery 1

        // 2nd render-process-gone WHILE recovery 1 is still in flight MUST NOT be swallowed.
        await vi.advanceTimersByTimeAsync(10_000);
        endRenderer(window);
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.loadURL).toHaveBeenCalledTimes(3); // recovery 2 started immediately

        // Late failure from superseded recovery 1 is fenced and ignored.
        hungLoad1.reject(new Error('stale recovery 1 error'));
        await vi.advanceTimersByTimeAsync(0);
        expect(phases).toEqual([]);

        // Recovery 2 gets a fresh 60s deadline (remaining of 120s episode is 110s -> capped at 60s).
        await vi.advanceTimersByTimeAsync(55_000);
        expect(phases).toEqual([]);

        // 3rd render-process-gone at 65s into the 120s episode gets remaining 55s (capped by 120s total window).
        endRenderer(window);
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.loadURL).toHaveBeenCalledTimes(4);

        await vi.advanceTimersByTimeAsync(54_999);
        expect(phases).toEqual([]);

        await vi.advanceTimersByTimeAsync(1);
        expect(phases).toEqual([{ phase: 'failed', reason: 'timed-out' }]);
        expect(await outcome).toEqual(new Error('Renderer startup timed out after 55000ms'));
        hungLoad2.resolve();
    });

    it('defers clean checkpoint document reopens before reloading on first OOM recovery', async () => {
        const { window } = await startWindow();
        publishWindowStartupPhase(window.id, interactive);
        await vi.advanceTimersByTimeAsync(0);

        const order: string[] = [];
        mocks.deferCleanCheckpointDocumentsForOomRecovery.mockImplementationOnce(async () => {
            order.push('defer-clean-oom');
            return true;
        });
        mocks.loadURL.mockImplementationOnce(async () => {
            order.push('reload');
        });

        window.webContents.emit('render-process-gone', {}, { reason: 'oom', exitCode: 137 });
        await vi.advanceTimersByTimeAsync(0);

        expect(mocks.deferCleanCheckpointDocumentsForOomRecovery).toHaveBeenCalledOnce();
        expect(order).toEqual(['defer-clean-oom', 'reload']);
    });

    it('invalidates the recovery generation on watchdog timeout so late OOM deferral cannot trigger a stale reload', async () => {
        mocks.totalRamBytes = 4 * 1024 ** 3;
        const { window } = await startWindow();
        publishWindowStartupPhase(window.id, interactive);
        await vi.advanceTimersByTimeAsync(0);
        const loadCountBeforeCrash = mocks.loadURL.mock.calls.length;

        const hungDeferral = Promise.withResolvers<boolean>();
        mocks.deferCleanCheckpointDocumentsForOomRecovery.mockImplementationOnce(() => hungDeferral.promise);

        window.webContents.emit('render-process-gone', {}, { reason: 'oom', exitCode: 137 });
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.deferCleanCheckpointDocumentsForOomRecovery).toHaveBeenCalledOnce();

        // Advance past the 60s constrained recovery readiness deadline so the watchdog fires.
        await vi.advanceTimersByTimeAsync(60_000);
        expect(getWindowStartupPhase(window.id)).toEqual({ phase: 'failed', reason: 'timed-out' });

        // Resolving the hung OOM deferral after timeout MUST NOT call loadURL.
        hungDeferral.resolve(true);
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.loadURL).toHaveBeenCalledTimes(loadCountBeforeCrash);
    });

    it('clears the unresponsive prompt in-flight guard on recovery so a subsequent unresponsive event still prompts', async () => {
        const prompt1 = Promise.withResolvers<{ response: number }>();
        const prompt2 = Promise.withResolvers<{ response: number }>();
        mocks.showMessageBox.mockReturnValueOnce(prompt1.promise).mockReturnValueOnce(prompt2.promise);

        const window = await startWindowWithNativePrompts();
        publishWindowStartupPhase(window.id, interactive);
        await vi.advanceTimersByTimeAsync(0);

        // First unresponsive event prompts and reloads when user confirms Reload (response 1).
        window.emit('unresponsive');
        await vi.advanceTimersByTimeAsync(15_000);
        expect(mocks.showMessageBox).toHaveBeenCalledTimes(1);

        prompt1.resolve({ response: 1 });
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.loadURL).toHaveBeenCalledTimes(2);

        // Replacement shell reports interactive; a second unresponsive event MUST prompt again.
        publishWindowStartupPhase(window.id, interactive);
        await vi.advanceTimersByTimeAsync(0);
        window.emit('unresponsive');
        await vi.advanceTimersByTimeAsync(15_000);
        expect(mocks.showMessageBox).toHaveBeenCalledTimes(2);

        prompt2.resolve({ response: 0 });
        await vi.advanceTimersByTimeAsync(0);
    });
});

describe('createWindowSecurity', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        vi.setSystemTime(new Date('2026-06-21T00:00:00Z'));
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('tracks the current trusted renderer URL instead of a startup snapshot', () => {
        let trustedUrl = 'evb-viewer://app/electron';
        const security = createWindowSecurity({
            getTrustedRendererUrl: () => trustedUrl,
            logger: createLoggerMock(),
        });

        expect(security.isTrustedRendererUrl('evb-viewer://app/electron/settings')).toBe(true);

        trustedUrl = 'http://127.0.0.1:41001/electron';

        expect(security.isTrustedRendererUrl('http://127.0.0.1:41001/electron/settings')).toBe(true);
        expect(security.isTrustedRendererUrl('evb-viewer://app/electron/settings')).toBe(false);
    });

    it('rejects same-origin renderer URLs outside the configured app route', () => {
        const security = createWindowSecurity({
            getTrustedRendererUrl: () => 'http://127.0.0.1:41001/electron',
            logger: createLoggerMock(),
        });

        expect(security.isTrustedRendererUrl('http://127.0.0.1:41001/electron')).toBe(true);
        expect(security.isTrustedRendererUrl('http://127.0.0.1:41001/electron/viewer')).toBe(true);
        expect(security.isTrustedRendererUrl('http://127.0.0.1:41001/admin')).toBe(false);
        expect(security.isTrustedRendererUrl('http://127.0.0.1:41001/electronic')).toBe(false);
    });

    it('blocks unsupported protocols before delegating to shell.openExternal', () => {
        const logger = createLoggerMock();
        const security = createWindowSecurity({
            getTrustedRendererUrl: () => 'evb-viewer://app/electron',
            logger,
        });
        const window = createWindowMock();

        security.hardenWindowWebContents(window as never);

        const openHandler = window.webContents.setWindowOpenHandler.mock.calls[0]?.[0] as
            ((details: { url: string }) => { action: 'deny' }) | undefined;

        expect(openHandler).toBeTypeOf('function');
        expect(openHandler?.({ url: 'javascript:alert(1)' })).toEqual({ action: 'deny' });
        expect(mocks.openExternal).not.toHaveBeenCalled();
        expect(logger.warn).toHaveBeenCalledWith('Blocked URL with unsupported protocol', {
            source: 'window-open',
            url: 'javascript:alert(1)',
        });
    });

    it('hardens top-level navigation without blocking trusted renderer routes', async () => {
        vi.useFakeTimers();
        const logger = createLoggerMock();
        const security = createWindowSecurity({
            getTrustedRendererUrl: () => 'evb-viewer://app/electron',
            logger,
        });
        const window = createWindowMock();

        security.hardenWindowWebContents(window as never);

        const willNavigate = window.webContents.on.mock.calls.find(([event]) => event === 'will-navigate')?.[1] as
            ((event: { preventDefault: () => void }, url: string) => void) | undefined;
        expect(willNavigate).toBeTypeOf('function');

        const trustedEvent = { preventDefault: vi.fn() };
        willNavigate?.(trustedEvent, 'evb-viewer://app/electron/viewer');
        willNavigate?.(trustedEvent, 'about:blank');
        expect(trustedEvent.preventDefault).not.toHaveBeenCalled();

        const externalEvent = { preventDefault: vi.fn() };
        willNavigate?.(externalEvent, 'https://example.com/docs');
        expect(externalEvent.preventDefault).toHaveBeenCalledOnce();
        expect(mocks.openExternal).toHaveBeenCalledWith('https://example.com/docs');

        const javascriptEvent = { preventDefault: vi.fn() };
        willNavigate?.(javascriptEvent, 'javascript:alert(1)');
        expect(javascriptEvent.preventDefault).toHaveBeenCalledOnce();
        expect(mocks.openExternal).toHaveBeenCalledTimes(1);
        expect(logger.warn).toHaveBeenCalledWith('Blocked URL with unsupported protocol', {
            source: 'navigation',
            url: 'javascript:alert(1)',
        });

        mocks.openExternal.mockRejectedValueOnce(new Error('launch failed'));
        vi.setSystemTime(new Date('2026-06-21T00:00:02Z'));
        willNavigate?.({ preventDefault: vi.fn() }, 'https://example.com/fail');
        await vi.runAllTimersAsync();
        expect(logger.warn).toHaveBeenCalledWith('Failed to open external URL', {
            source: 'navigation',
            errorMessage: 'launch failed',
        });
    });
});
