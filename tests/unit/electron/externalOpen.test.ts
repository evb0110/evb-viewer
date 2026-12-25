import { afterEach, describe, expect, it, vi } from 'vitest';
import { EventEmitter } from 'node:events';
import { resolve } from 'path';
import { pathToFileURL } from 'url';
import type { App, BrowserWindow, IpcMainEvent } from 'electron';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { createExternalOpenManager, createMacOpenFileRouter } from '@electron/bootstrap/externalOpen';
import {
    bootSingleInstance,
    createStartupExternalOpenClaimTracker,
    runInitSequence,
    type IRunInitSequenceOptions,
} from '@electron/bootstrap/runInitSequence';
import { shouldResetRendererReadyOnNavigation } from '@electron/bootstrap/rendererReady';
import { attachShowLifecycle } from '@electron/window/attachShowLifecycle';
import { getAllRegisteredAppWindows, getRegisteredMainWindow, registerAppWindow } from '@electron/window/registry';
import { getWindowStartupPhase, publishWindowStartupPhase } from '@electron/window/rendererReady';
import { createTestEventSender } from '@tests/helpers/electronEventEmitterHarness';

const mocks = vi.hoisted(() => ({
    exists: vi.fn((_path: string) => true),
    accessImpl: null as null | ((path: string) => Promise<void>),
}));

vi.mock('fs/promises', () => ({
    access: async (path: string) => {
        if (mocks.accessImpl) {
            return mocks.accessImpl(path);
        }
        if (mocks.exists(path)) {
            return undefined;
        }
        throw Object.assign(new Error(`ENOENT: ${path}`), { code: 'ENOENT' });
    },
}));

async function flushAsync() {
    for (let index = 0; index < 20; index += 1) {
        await Promise.resolve();
    }
}

function createLogger() {
    return {
        info: vi.fn(),
        warn: vi.fn(),
        debug: vi.fn(),
        error: vi.fn(),
    };
}

afterEach(() => {
    vi.useRealTimers();
    mocks.exists.mockReset();
    mocks.exists.mockReturnValue(true);
    mocks.accessImpl = null;
});

describe('createMacOpenFileRouter', () => {
    it('buffers supported open-file paths before the externalOpen manager is attached', () => {
        const logger = createLogger();
        const router = createMacOpenFileRouter({ logger });
        const externalOpenManager = {
            queueOpenRequest: vi.fn(),
            requestMainWindowForExternalOpen: vi.fn(),
        };

        mocks.exists.mockImplementation((path) => path === '/Users/test/Documents/sample.PDF');
        router.handleOpenFile('/Users/test/Documents/sample.PDF');
        router.attachExternalOpenManager(externalOpenManager);

        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledTimes(1);
        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledWith(['/Users/test/Documents/sample.PDF']);
        expect(externalOpenManager.requestMainWindowForExternalOpen).toHaveBeenCalledTimes(1);
        expect(logger.debug).toHaveBeenCalledWith('Buffered macOS open-file path before external open manager initialization', {
            normalizedPath: '/Users/test/Documents/sample.PDF',
        });
        expect(logger.info).toHaveBeenCalledWith('Flushing early macOS open-file paths', { pathCount: 1 });
    });

    it('preserves an existing trailing-whitespace path from the macOS open-file event', () => {
        const logger = createLogger();
        const router = createMacOpenFileRouter({ logger });
        const externalOpenManager = {
            queueOpenRequest: vi.fn(),
            requestMainWindowForExternalOpen: vi.fn(),
        };
        const exactPath = resolve('/Users/test/Documents/report.pdf ');
        mocks.exists.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        router.attachExternalOpenManager(externalOpenManager);
        router.handleOpenFile(exactPath);

        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledWith([exactPath]);
    });
});

describe('external open delivery across windows', () => {
    it('delivers a queued file once when the reloading main window closes and an already ready window takes over', async () => {
        vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
        const noop = () => {};
        const noopAsync = async () => {};
        const logger = createLogger();
        const app = Object.assign(new EventEmitter(), {
            isPackaged: true,
            focus: noop,
            getVersion: () => '1.0.0',
            hide: noop,
            requestSingleInstanceLock: () => true,
            setAboutPanelOptions: noop,
            whenReady: noopAsync,
        });
        const hasWindows = () => getAllRegisteredAppWindows().length > 0;

        function createWindow(id: number) {
            const webContents = createTestEventSender(id);
            const events = new EventEmitter();
            let closed = false;
            const window = Object.assign(events, {
                id,
                webContents,
                isDestroyed: () => closed,
            }) as unknown as BrowserWindow;
            app.emit('browser-window-created', {}, window);
            registerAppWindow(window);
            attachShowLifecycle(window, {
                logger,
                showAndFocusMaximizedWindow: noop,
                logWindowStartup: noop,
                presentStartupFailure: noop,
            });
            return {
                window,
                webContents,
                close() {
                    if (!closed) {
                        closed = true;
                        events.emit('closed');
                    }
                },
            };
        }

        const externalOpenManager = createExternalOpenManager({
            logger,
            logStartupPhase: noop,
            isMainWindowRendererReady: () => getWindowStartupPhase(getRegisteredMainWindow()?.id ?? -1)?.phase === 'shell-interactive',
            focusMainWindow: noop,
            hasWindows,
            createWindow: noopAsync,
            dispatchOpenPaths(paths) {
                const target = getRegisteredMainWindow();
                if (!target) {
                    return false;
                }
                target.webContents.send('menu:openExternalPaths', paths);
                return true;
            },
        });
        const ipcHandlers: Parameters<IRunInitSequenceOptions['registerIpcHandlers']>[0] = {};
        const mainWindow = Promise.withResolvers<ReturnType<typeof createWindow>>();
        await runInitSequence({
            app: app as unknown as App,
            appIconPath: '',
            allowMultipleAutomationSessions: false,
            allowOpenPaths: noop,
            attachHostEnvironmentToWindow: noop,
            broadcastUpdateStatus: noop,
            cleanupStaleWorkingCopyDirectories: async () => ({ removedDirectories: 0 }),
            createWindow: async () => {
                const main = createWindow(1);
                mainWindow.resolve(main);
                return main.window;
            },
            devDockBadgeText: '',
            externalOpenManager,
            focusMainWindow: noop,
            getMainWindow: getRegisteredMainWindow,
            getWindowFromWebContents: (sender) => getAllRegisteredAppWindows().find((window) => window.webContents === sender) ?? null,
            hasWindows,
            initRecentFilesCache: noopAsync,
            initializeElectronTranslations: noopAsync,
            initializeResourceRuntime: noopAsync,
            initializeUpdates: noop,
            installHostEnvironmentDisplayWatcher: noop,
            logger,
            loadSettings: async () => DEFAULT_SETTINGS,
            logStartupPhase: noop,
            markWindowTabTransferNotReady: noop,
            markWindowTabTransferReady: noop,
            markWindowTabTransferWindowClosed: noop,
            onPrimaryInstanceReady: noop,
            maybePromptForDefaultViewer: noop,
            publishWindowStartupPhase,
            registerIpcHandlers: (handlers) => {
                Object.assign(ipcHandlers, handlers);
            },
            setupAppProtocolHandler: noop,
            setupMenu: noop,
            updateRecentFilesMenu: noop,
            shouldResetRendererReadyOnNavigation,
            shutdownCoordinator: null,
            sweepStaleDefaultAppTempPdfs: noopAsync,
        });
        const main = await mainWindow.promise;
        const replacement = createWindow(2);
        try {
            ipcHandlers.onRendererReady!({ sender: main.window.webContents } as IpcMainEvent, { phase: 'shell-interactive' });
            ipcHandlers.onRendererReady!({ sender: replacement.window.webContents } as IpcMainEvent, { phase: 'shell-interactive' });
            main.webContents.emit('did-start-navigation', {}, 'evb-viewer://app/electron', false, true);
            const path = resolve('/docs/during-reload.pdf');
            externalOpenManager.queueOpenRequest([path]);
            ipcHandlers.onRendererReady!({ sender: main.window.webContents } as IpcMainEvent, {
                phase: 'failed',
                reason: 'renderer-error',
            });

            expect(main.webContents.send).not.toHaveBeenCalled();
            expect(replacement.webContents.send).not.toHaveBeenCalled();

            main.close();
            await new Promise<void>((resolve) => setImmediate(resolve));
            await flushAsync();

            expect(replacement.webContents.send).toHaveBeenCalledExactlyOnceWith('menu:openExternalPaths', [path]);
            expect(main.webContents.send).not.toHaveBeenCalled();
        } finally {
            main.close();
            replacement.close();
        }
    });
});

describe('createExternalOpenManager', () => {
    function createManagerHarness(
        options: {
            isRendererReady?: boolean;
            hasWindows?: boolean;
            focusMainWindow?: () => void;
            dispatchOpenPaths?: (paths: string[]) => boolean;
        } = {},
    ) {
        const logger = createLogger();
        let rendererReady = options.isRendererReady ?? true;
        let hasWindows = options.hasWindows ?? true;
        const dispatchOpenPaths = options.dispatchOpenPaths ?? vi.fn((_paths: string[]) => true);
        const createWindow = vi.fn(async () => {
            hasWindows = true;
        });
        const manager = createExternalOpenManager({
            logger,
            logStartupPhase: vi.fn(),
            isMainWindowRendererReady: () => rendererReady,
            focusMainWindow: options.focusMainWindow ?? (() => {}),
            hasWindows: () => hasWindows,
            createWindow,
            dispatchOpenPaths,
        });

        return {
            manager,
            logger,
            dispatchOpenPaths,
            setRendererReady(value: boolean) {
                rendererReady = value;
            },
        };
    }

    it('keeps an existing trailing-whitespace filename through dispatch', async () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/report.pdf ');
        mocks.exists.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([exactPath]);
        await flushAsync();

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it('rejects a missing exact path instead of opening its trimmed sibling', async () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        const harness = createManagerHarness();
        const sibling = resolve('/docs/missing-exact.pdf');
        mocks.exists.mockImplementation((path) => path === sibling);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([`${sibling} `], process.cwd());
        await flushAsync();

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
        expect(harness.logger.warn).toHaveBeenCalledWith('Ignoring missing external open path', {
            source: 'dispatch',
            normalizedPath: `${sibling} `,
        });
    });

    it('does not join separate argv tokens into another existing filename', async () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        const harness = createManagerHarness();
        const sibling = resolve('/docs/report final.pdf');
        mocks.exists.mockImplementation((path) => path === sibling);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs(['report', 'final.pdf'], resolve('/docs'));
        await flushAsync();

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    it('decodes an explicit file URI exactly once at argv admission', async () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/Отчёт%20 空.pdf ');
        mocks.exists.mockImplementation((path) => path === exactPath);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([pathToFileURL(exactPath).href], process.cwd());
        await flushAsync();

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it('does not decode a plain percent-containing native path', async () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/report%20name.pdf');
        mocks.exists.mockImplementation((path) => path === exactPath);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([exactPath], process.cwd());
        await flushAsync();

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it.each(['main-frame navigation'])('redelivers an unacknowledged startup claim after %s', async (reason) => {
        vi.useFakeTimers();
        const harness = createManagerHarness({ isRendererReady: false });
        const tracker = createStartupExternalOpenClaimTracker({
            externalOpenManager: harness.manager,
            logger: harness.logger,
        });
        const sender = createTestEventSender(1) as never;
        const exactPath = '/docs/startup.pdf';
        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([exactPath]);
        tracker.track(sender, await harness.manager.claimPendingOpenPaths());

        tracker.requeue(sender, reason);
        tracker.requeue(sender, reason);
        expect(tracker.acknowledge(sender, [])).toBe(false);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(800);
        await flushAsync();

        expect(harness.dispatchOpenPaths).toHaveBeenCalledExactlyOnceWith([exactPath]);
    });

    it('requeues failed startup claims for later renderer dispatch', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({ isRendererReady: false });

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/startup.pdf']);

        await expect(harness.manager.claimPendingOpenPaths()).resolves.toEqual(['/docs/startup.pdf']);

        harness.manager.acknowledgeClaimedOpenPaths(['/docs/startup.pdf']);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(800);
        await flushAsync();

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);
        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith(['/docs/startup.pdf']);
        expect(harness.logger.warn).toHaveBeenCalledWith('Requeued failed startup external open paths', { pathCount: 1 });
    });

    it('does not claim unsupported or missing startup paths for capability grants', async () => {
        const harness = createManagerHarness({ isRendererReady: false });
        mocks.exists.mockImplementation((path: string) => path === '/docs/startup.pdf');

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/startup.pdf', '/docs/readme.txt', '/docs/missing.pdf']);

        await expect(harness.manager.claimPendingOpenPaths()).resolves.toEqual(['/docs/startup.pdf']);
        expect(harness.logger.warn).toHaveBeenCalledWith('Ignoring unsupported external open path', {
            source: 'startup claim',
            normalizedPath: '/docs/readme.txt',
        });
        expect(harness.logger.warn).toHaveBeenCalledWith('Ignoring missing external open path', {
            source: 'startup claim',
            normalizedPath: '/docs/missing.pdf',
        });
    });

    it('delivers each path exactly once across arrivals before readiness, between empty claim and renderer-ready, and after renderer-ready', async () => {
        vi.useFakeTimers();
        const delivered: string[] = [];
        const harness = createManagerHarness({
            isRendererReady: false,
            dispatchOpenPaths: (paths) => {
                delivered.push(...paths);
                return true;
            },
        });

        // 1. Pre-readiness arrival (e.g. cold Finder open-file before app.whenReady)
        const preReadyPath = resolve('/docs/before-ready.pdf');
        const router = createMacOpenFileRouter({ logger: harness.logger });
        router.handleOpenFile(preReadyPath);
        router.attachExternalOpenManager(harness.manager);
        harness.manager.markAppReady();
        harness.manager.markBootstrapReady();

        const preReadyClaimed = await harness.manager.claimPendingOpenPaths();
        delivered.push(...preReadyClaimed);
        expect(preReadyClaimed).toEqual([preReadyPath]);

        // 2. Empty-claim path followed by staggered arrivals between empty claim and renderer-ready, then after renderer-ready
        const secondDelivered: string[] = [];
        const secondHarness = createManagerHarness({
            isRendererReady: false,
            dispatchOpenPaths: (paths) => {
                secondDelivered.push(...paths);
                return true;
            },
        });
        secondHarness.manager.markAppReady();
        secondHarness.manager.markBootstrapReady();
        await vi.advanceTimersByTimeAsync(350);

        const emptyClaim = await secondHarness.manager.claimPendingOpenPaths();
        expect(emptyClaim).toEqual([]);

        // Arrivals between empty claim and renderer-ready (staggered Finder open-file + second-instance)
        const betweenA = resolve('/docs/between-a.pdf');
        const betweenB = resolve('/docs/between-b.pdf');
        secondHarness.manager.queueOpenRequest([betweenA]);
        secondHarness.manager.queueOpenRequestFromArgs([betweenB], process.cwd());
        expect(secondDelivered).toEqual([]);

        // Renderer signals shell-interactive -> flushes queued between-claim arrivals once
        secondHarness.setRendererReady(true);
        secondHarness.manager.scheduleFlushPendingFiles();
        await flushAsync();
        expect(secondDelivered).toEqual([betweenA, betweenB]);

        // Staggered post-renderer-ready multi-select arrivals
        const afterA = resolve('/docs/after-a.pdf');
        const afterB = resolve('/docs/after-b.pdf');
        secondHarness.manager.queueOpenRequest([afterA]);
        await vi.advanceTimersByTimeAsync(50);
        secondHarness.manager.queueOpenRequestFromArgs([afterB], process.cwd());
        await vi.advanceTimersByTimeAsync(800);
        await flushAsync();

        expect(secondDelivered).toEqual([betweenA, betweenB, afterA, afterB]);
        expect(new Set(secondDelivered).size).toBe(secondDelivered.length);
    });

    it('preserves FIFO order and one-time delivery when async access checks complete out of order or overlap arrivals', async () => {
        vi.useFakeTimers();
        const firstPath = resolve('/docs/01-first.pdf');
        const secondPath = resolve('/docs/02-second.pdf');
        const thirdPath = resolve('/docs/03-third.pdf');
        const firstGate = Promise.withResolvers<void>();
        const firstStarted = Promise.withResolvers<void>();

        mocks.accessImpl = async (path: string) => {
            if (path === firstPath) {
                firstStarted.resolve();
                await firstGate.promise;
            }
        };

        const delivered: string[][] = [];
        const harness = createManagerHarness({
            isRendererReady: true,
            dispatchOpenPaths: (paths) => {
                delivered.push(paths);
                return true;
            },
        });
        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([firstPath, secondPath]);
        await firstStarted.promise;

        // Third path arrives while firstPath's async access check is still pending.
        harness.manager.queueOpenRequest([thirdPath]);
        expect(delivered).toEqual([]);

        firstGate.resolve();
        await flushAsync();
        expect(delivered).toEqual([[firstPath, secondPath]]);

        await vi.advanceTimersByTimeAsync(800);
        await flushAsync();
        expect(delivered).toEqual([[firstPath, secondPath], [thirdPath]]);
    });

    it('keeps queued paths when renderer readiness drops during async access validation', async () => {
        vi.useFakeTimers();
        const targetPath = resolve('/docs/mid-navigation.pdf');
        const checkGate = Promise.withResolvers<void>();
        const checkStarted = Promise.withResolvers<void>();
        mocks.accessImpl = async () => {
            checkStarted.resolve();
            await checkGate.promise;
        };

        const harness = createManagerHarness({ isRendererReady: true });
        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([targetPath]);
        await checkStarted.promise;

        // Window navigates away while access() is still pending.
        harness.setRendererReady(false);
        checkGate.resolve();
        await flushAsync();
        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();

        // Once the window is ready again, the queued path is delivered once.
        mocks.accessImpl = null;
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(150);
        await flushAsync();
        expect(harness.dispatchOpenPaths).toHaveBeenCalledExactlyOnceWith([targetPath]);
    });

    it('leaves startup paths queued when shouldCommit turns false during async access validation', async () => {
        const targetPath = resolve('/docs/reload-during-claim.pdf');
        const checkGate = Promise.withResolvers<void>();
        const checkStarted = Promise.withResolvers<void>();
        mocks.accessImpl = async () => {
            checkStarted.resolve();
            await checkGate.promise;
        };

        const harness = createManagerHarness();
        harness.manager.queueOpenRequest([targetPath]);

        let currentDocument = true;
        const staleClaim = harness.manager.claimPendingOpenPaths({ shouldCommit: () => currentDocument });
        await checkStarted.promise;

        // Simulate renderer navigation/reload while access() is still awaiting.
        currentDocument = false;
        checkGate.resolve();
        await expect(staleClaim).resolves.toEqual([]);

        // Replacement renderer claims the intact startup path.
        mocks.accessImpl = null;
        await expect(harness.manager.claimPendingOpenPaths({ shouldCommit: () => true })).resolves.toEqual([targetPath]);
    });

    it('bounds slow startup path access checks so local paths deliver promptly and stalled paths retry boundedly', async () => {
        vi.useFakeTimers();
        const stalledPath = resolve('/net/offline-share/stalled.pdf');
        const localPath = resolve('/docs/local-fast.pdf');
        const stalledGate = Promise.withResolvers<void>();

        mocks.accessImpl = async (path: string) => {
            if (path === stalledPath) {
                await stalledGate.promise;
            }
        };

        const delivered: string[][] = [];
        const harness = createManagerHarness({
            isRendererReady: false,
            dispatchOpenPaths: (paths) => {
                delivered.push(paths);
                return true;
            },
        });
        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([stalledPath, localPath]);

        const claimPromise = harness.manager.claimPendingOpenPaths();
        await vi.advanceTimersByTimeAsync(1_500);
        await expect(claimPromise).resolves.toEqual([localPath]);

        // Stalled path remains queued and delivers once its in-flight probe settles after renderer is interactive.
        harness.setRendererReady(true);
        stalledGate.resolve();
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(200);
        await flushAsync();
        expect(delivered).toEqual([[stalledPath]]);

        // A batch with multiple waves of stalled paths still completes within a single shared 1,500ms budget.
        const multiWaveStalled = Array.from({ length: 20 }, (_, index) => resolve(`/net/offline-share/wave-${index}.pdf`));
        mocks.accessImpl = async () => {
            await new Promise<void>(() => undefined);
        };
        const waveHarness = createManagerHarness({ isRendererReady: false });
        waveHarness.manager.markBootstrapReady();
        waveHarness.manager.queueOpenRequest(multiWaveStalled);
        const waveClaim = waveHarness.manager.claimPendingOpenPaths();
        await vi.advanceTimersByTimeAsync(1_500);
        await expect(waveClaim).resolves.toEqual([]);

        // A permanently stalled path does not pile duplicate in-flight access calls onto libuv and stops retrying after its budget.
        const foreverStalledPath = resolve('/net/offline-share/forever.pdf');
        let checkCount = 0;
        mocks.accessImpl = async (path: string) => {
            if (path === foreverStalledPath) {
                checkCount += 1;
                await new Promise<void>(() => undefined);
            }
        };
        harness.manager.queueOpenRequest([foreverStalledPath]);
        await vi.advanceTimersByTimeAsync(10_000);
        await flushAsync();
        expect(checkCount).toBe(1);
        const countAfterBudget = checkCount;
        await vi.advanceTimersByTimeAsync(10_000);
        await flushAsync();
        expect(checkCount).toBe(countAfterBudget);

        // Unstarted checks behind eight stalled network paths keep their retries and run first on the next pass.
        const stalledPrefix = Array.from({ length: 8 }, (_, index) => resolve(`/net/offline-share/prefix-${index}.pdf`));
        const trailingLocal = resolve('/docs/local-after-prefix.pdf');
        mocks.accessImpl = async (path: string) => {
            if (path === trailingLocal) {
                return;
            }
            await new Promise<void>(() => undefined);
        };
        const priorityDelivered: string[][] = [];
        const priorityHarness = createManagerHarness({
            isRendererReady: false,
            dispatchOpenPaths: (paths) => {
                priorityDelivered.push(paths);
                return true;
            },
        });
        priorityHarness.manager.markBootstrapReady();
        priorityHarness.manager.queueOpenRequest([...stalledPrefix, trailingLocal]);
        const initialClaim = priorityHarness.manager.claimPendingOpenPaths();
        await vi.advanceTimersByTimeAsync(1_500);
        await expect(initialClaim).resolves.toEqual([]);

        priorityHarness.setRendererReady(true);
        priorityHarness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(12_000);
        await flushAsync();
        expect(priorityDelivered).toEqual([[trailingLocal]]);

        // Calling dispose() during an active drain prevents post-shutdown dispatch.
        const disposeGate = Promise.withResolvers<void>();
        const disposeStarted = Promise.withResolvers<void>();
        const disposeTarget = resolve('/docs/after-dispose.pdf');
        mocks.accessImpl = async (path: string) => {
            if (path === disposeTarget) {
                disposeStarted.resolve();
                await disposeGate.promise;
            }
        };
        const disposeHarness = createManagerHarness({ isRendererReady: true });
        disposeHarness.manager.markBootstrapReady();
        disposeHarness.manager.queueOpenRequest([disposeTarget]);
        await disposeStarted.promise;
        disposeHarness.manager.dispose();
        disposeGate.resolve();
        await flushAsync();
        expect(disposeHarness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    describe('second-instance hand-off', () => {
        type TSecondInstanceListener = (event: unknown, commandLine: string[], workingDirectory: string, additionalData: unknown) => void;

        function createSingleInstanceApp(lockGranted: boolean) {
            const lockRequests: unknown[] = [];
            const listeners: TSecondInstanceListener[] = [];
            return {
                app: {
                    on: (_event: 'second-instance', listener: TSecondInstanceListener) => {
                        listeners.push(listener);
                    },
                    quit: vi.fn(),
                    requestSingleInstanceLock: (additionalData?: unknown) => {
                        lockRequests.push(additionalData);
                        return lockGranted;
                    },
                },
                lockRequests,
                emitSecondInstance: (commandLine: string[], workingDirectory: string, additionalData: unknown) => {
                    for (const listener of listeners) {
                        listener({}, commandLine, workingDirectory, additionalData);
                    }
                },
            };
        }

        function launchOptions(
            app: ReturnType<typeof createSingleInstanceApp>['app'],
            externalOpenManager: ReturnType<typeof createManagerHarness>['manager'],
        ) {
            return {
                allowMultipleAutomationSessions: false,
                app,
                externalOpenManager,
                logger: createLogger(),
                onPrimaryInstanceReady: vi.fn(),
            };
        }

        // Electron's argv for a launch: the executable, the entry script, a switch, then the user's arguments.
        function appArgv(...userArguments: string[]) {
            return ['/opt/evb/evb-viewer', '/opt/evb/main.js', '--', ...userArguments];
        }

        // Boots a launch whose argv and working directory come from the process.
        function bootLaunch(argv: string[], cwd: string, options: ReturnType<typeof launchOptions>) {
            const originalArgv = process.argv;
            const cwdSpy = vi.spyOn(process, 'cwd').mockReturnValue(cwd);
            process.argv = argv;
            try {
                bootSingleInstance(options);
            } finally {
                process.argv = originalArgv;
                cwdSpy.mockRestore();
            }
        }

        // A launch whose lock request is refused exits right after sending it.
        function bootRefusedLaunch(argv: string[], cwd: string, options: ReturnType<typeof launchOptions>) {
            const exitSpy = vi.spyOn(process, 'exit').mockImplementation(() => {
                throw new Error('refused launch exits');
            });
            try {
                expect(() => bootLaunch(argv, cwd, options)).toThrow('refused launch exits');
            } finally {
                exitSpy.mockRestore();
            }
        }

        it('opens the trailing-space file a second launch named when the event argv has lost the space', async () => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            const second = createSingleInstanceApp(false);
            const secondCwd = resolve('/work/folder-c');
            const exactPath = resolve(secondCwd, 'report.pdf ');
            mocks.exists.mockImplementation((path) => path === exactPath);

            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            bootRefusedLaunch(appArgv('report.pdf '), secondCwd, launchOptions(second.app, harness.manager));
            harness.manager.markBootstrapReady();
            // The event's argv arrives without the trailing space; the exact launch travels in the lock request.
            primary.emitSecondInstance(appArgv('report.pdf'), secondCwd, second.lockRequests[0]);
            await flushAsync();

            expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
        });

        it.each([undefined])('opens a legacy sender event when the additional payload is absent: %j', async (payload) => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            const secondCwd = resolve('/work/folder-b');
            const expectedPath = resolve(secondCwd, 'report.pdf');
            mocks.exists.mockImplementation((path) => path === expectedPath);
            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            harness.manager.markBootstrapReady();

            primary.emitSecondInstance(appArgv('report.pdf'), secondCwd, payload);
            await flushAsync();

            expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([expectedPath]);
        });

        it.each([
            {},
            {
                argv: [4],
                workingDirectory: '/work/folder-b',
            },
        ])('rejects a malformed payload without falling back to event argv: %j', async (payload) => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            harness.manager.markBootstrapReady();

            primary.emitSecondInstance(appArgv('report.pdf'), resolve('/work/folder-b'), payload);
            await flushAsync();

            expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
        });
    });
});
