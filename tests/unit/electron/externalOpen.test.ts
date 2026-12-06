import {afterEach, describe, expect, it, vi} from 'vitest';
import {EventEmitter} from 'node:events';
import {resolve} from 'path';
import {pathToFileURL} from 'url';
import type {App, BrowserWindow, IpcMainEvent} from 'electron';
import {DEFAULT_SETTINGS} from '@contracts/settings';
import {createExternalOpenManager, createMacOpenFileRouter} from '@electron/bootstrap/externalOpen';
import {
    bootSingleInstance,
    createStartupExternalOpenClaimTracker,
    runInitSequence,
    type IRunInitSequenceOptions,
} from '@electron/bootstrap/runInitSequence';
import {shouldResetRendererReadyOnNavigation} from '@electron/bootstrap/rendererReady';
import {attachShowLifecycle} from '@electron/window/attachShowLifecycle';
import {getAllRegisteredAppWindows, getRegisteredMainWindow, registerAppWindow} from '@electron/window/registry';
import {getWindowStartupPhase, publishWindowStartupPhase} from '@electron/window/rendererReady';
import {createTestEventSender} from '@tests/helpers/electronEventEmitterHarness';

const mocks = vi.hoisted(() => ({existsSync: vi.fn((_path: string) => true)}));

vi.mock('fs', () => ({existsSync: (path: string) => mocks.existsSync(path)}));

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
    mocks.existsSync.mockReset();
    mocks.existsSync.mockReturnValue(true);
});

describe('createMacOpenFileRouter', () => {
    it('buffers supported open-file paths before the externalOpen manager is attached', () => {
        const logger = createLogger();
        const router = createMacOpenFileRouter({logger});
        const externalOpenManager = {
            queueOpenRequest: vi.fn(),
            requestMainWindowForExternalOpen: vi.fn(),
        };

        mocks.existsSync.mockImplementation((path) => path === '/Users/test/Documents/sample.PDF');
        router.handleOpenFile('/Users/test/Documents/sample.PDF');
        router.attachExternalOpenManager(externalOpenManager);

        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledTimes(1);
        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledWith(['/Users/test/Documents/sample.PDF']);
        expect(externalOpenManager.requestMainWindowForExternalOpen).toHaveBeenCalledTimes(1);
        expect(logger.debug).toHaveBeenCalledWith('Buffered macOS open-file path before external open manager initialization', {
            normalizedPath: '/Users/test/Documents/sample.PDF',
        });
        expect(logger.info).toHaveBeenCalledWith('Flushing early macOS open-file paths', {pathCount: 1});
    });

    it('preserves an existing trailing-whitespace path from the macOS open-file event', () => {
        const logger = createLogger();
        const router = createMacOpenFileRouter({logger});
        const externalOpenManager = {
            queueOpenRequest: vi.fn(),
            requestMainWindowForExternalOpen: vi.fn(),
        };
        const exactPath = resolve('/Users/test/Documents/report.pdf ');
        mocks.existsSync.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        router.attachExternalOpenManager(externalOpenManager);
        router.handleOpenFile(exactPath);

        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledWith([exactPath]);
    });
});

describe('external open delivery across windows', () => {
    it('delivers a queued file once when the reloading main window closes and an already ready window takes over', async () => {
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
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
            aboutIconPath: '',
            allowMultipleAutomationSessions: false,
            allowOpenPaths: noop,
            attachHostEnvironmentToWindow: noop,
            broadcastUpdateStatus: noop,
            cleanupStaleWorkingCopyDirectories: async () => ({removedDirectories: 0}),
            createWindow: async () => {
                const main = createWindow(1);
                mainWindow.resolve(main);
                return main.window;
            },
            devDockBadgeText: '',
            devDockIconPath: '',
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
            ipcHandlers.onRendererReady!({sender: main.window.webContents} as IpcMainEvent, {phase: 'shell-interactive'});
            ipcHandlers.onRendererReady!({sender: replacement.window.webContents} as IpcMainEvent, {phase: 'shell-interactive'});
            main.webContents.emit('did-start-navigation', {}, 'evb-viewer://app/electron', false, true);
            const path = resolve('/docs/during-reload.pdf');
            externalOpenManager.queueOpenRequest([path]);
            ipcHandlers.onRendererReady!({sender: main.window.webContents} as IpcMainEvent, {phase: 'failed', reason: 'renderer-error'});

            expect(main.webContents.send).not.toHaveBeenCalled();
            expect(replacement.webContents.send).not.toHaveBeenCalled();

            main.close();
            await new Promise<void>((resolve) => setImmediate(resolve));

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

    it('keeps an existing trailing-whitespace filename through dispatch', () => {
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/report.pdf ');
        mocks.existsSync.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([exactPath]);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it('rejects a missing exact path instead of opening its trimmed sibling', () => {
        const harness = createManagerHarness();
        const sibling = resolve('/docs/missing-exact.pdf');
        mocks.existsSync.mockImplementation((path) => path === sibling);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([`${sibling} `], process.cwd());

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
        expect(harness.logger.warn).toHaveBeenCalledWith('Ignoring missing external open path', {
            source: 'dispatch',
            normalizedPath: `${sibling} `,
        });
    });

    it('does not join separate argv tokens into another existing filename', () => {
        const harness = createManagerHarness();
        const sibling = resolve('/docs/report final.pdf');
        mocks.existsSync.mockImplementation((path) => path === sibling);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs(['report', 'final.pdf'], resolve('/docs'));

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    it('decodes an explicit file URI exactly once at argv admission', () => {
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/Отчёт%20 空.pdf ');
        mocks.existsSync.mockImplementation((path) => path === exactPath);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([pathToFileURL(exactPath).href], process.cwd());

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it('does not decode a plain percent-containing native path', () => {
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/report%20name.pdf');
        mocks.existsSync.mockImplementation((path) => path === exactPath);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([exactPath], process.cwd());

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it.each(['main-frame navigation'])('redelivers an unacknowledged startup claim after %s', async (reason) => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});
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

        expect(harness.dispatchOpenPaths).toHaveBeenCalledExactlyOnceWith([exactPath]);
    });

    it('requeues failed startup claims for later renderer dispatch', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/startup.pdf']);

        await expect(harness.manager.claimPendingOpenPaths()).resolves.toEqual(['/docs/startup.pdf']);

        harness.manager.acknowledgeClaimedOpenPaths(['/docs/startup.pdf']);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(800);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);
        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith(['/docs/startup.pdf']);
        expect(harness.logger.warn).toHaveBeenCalledWith('Requeued failed startup external open paths', {pathCount: 1});
    });

    it('does not claim unsupported or missing startup paths for capability grants', async () => {
        const harness = createManagerHarness({isRendererReady: false});
        mocks.existsSync.mockImplementation((path: string) => path === '/docs/startup.pdf');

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
        const router = createMacOpenFileRouter({logger: harness.logger});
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
        expect(secondDelivered).toEqual([betweenA, betweenB]);

        // Staggered post-renderer-ready multi-select arrivals
        const afterA = resolve('/docs/after-a.pdf');
        const afterB = resolve('/docs/after-b.pdf');
        secondHarness.manager.queueOpenRequest([afterA]);
        await vi.advanceTimersByTimeAsync(50);
        secondHarness.manager.queueOpenRequestFromArgs([afterB], process.cwd());
        await vi.advanceTimersByTimeAsync(800);

        expect(secondDelivered).toEqual([betweenA, betweenB, afterA, afterB]);
        expect(new Set(secondDelivered).size).toBe(secondDelivered.length);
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

        it('opens the trailing-space file a second launch named when the event argv has lost the space', () => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            const second = createSingleInstanceApp(false);
            const secondCwd = resolve('/work/folder-c');
            const exactPath = resolve(secondCwd, 'report.pdf ');
            mocks.existsSync.mockImplementation((path) => path === exactPath);

            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            bootRefusedLaunch(appArgv('report.pdf '), secondCwd, launchOptions(second.app, harness.manager));
            harness.manager.markBootstrapReady();
            // The event's argv arrives without the trailing space; the exact launch travels in the lock request.
            primary.emitSecondInstance(appArgv('report.pdf'), secondCwd, second.lockRequests[0]);

            expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
        });

        it.each([undefined])('opens a legacy sender event when the additional payload is absent: %j', (payload) => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            const secondCwd = resolve('/work/folder-b');
            const expectedPath = resolve(secondCwd, 'report.pdf');
            mocks.existsSync.mockImplementation((path) => path === expectedPath);
            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            harness.manager.markBootstrapReady();

            primary.emitSecondInstance(appArgv('report.pdf'), secondCwd, payload);

            expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([expectedPath]);
        });

        it.each([
            {},
            {
                argv: [4],
                workingDirectory: '/work/folder-b',
            },
        ])('rejects a malformed payload without falling back to event argv: %j', (payload) => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            harness.manager.markBootstrapReady();

            primary.emitSecondInstance(appArgv('report.pdf'), resolve('/work/folder-b'), payload);

            expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
        });
    });
});
