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
import {focusWindowForUser} from '@electron/window/focusWindowForUser';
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

    it('ignores unsupported open-file paths', () => {
        const logger = createLogger();
        const router = createMacOpenFileRouter({logger});
        const externalOpenManager = {
            queueOpenRequest: vi.fn(),
            requestMainWindowForExternalOpen: vi.fn(),
        };

        router.handleOpenFile('/Users/test/Documents/readme.txt');
        router.attachExternalOpenManager(externalOpenManager);

        expect(externalOpenManager.queueOpenRequest).not.toHaveBeenCalled();
        expect(externalOpenManager.requestMainWindowForExternalOpen).not.toHaveBeenCalled();
        expect(logger.warn).toHaveBeenCalledWith('Ignoring unsupported macOS open-file path', {
            normalizedPath: '/Users/test/Documents/readme.txt',
        });
    });

    it('routes later open-file events directly once the externalOpen manager is attached', () => {
        const logger = createLogger();
        const router = createMacOpenFileRouter({logger});
        const externalOpenManager = {
            queueOpenRequest: vi.fn(),
            requestMainWindowForExternalOpen: vi.fn(),
        };

        router.attachExternalOpenManager(externalOpenManager);
        router.handleOpenFile('/Users/test/Documents/live.pdf');

        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledTimes(1);
        expect(externalOpenManager.queueOpenRequest).toHaveBeenCalledWith(['/Users/test/Documents/live.pdf']);
        expect(externalOpenManager.requestMainWindowForExternalOpen).toHaveBeenCalledTimes(1);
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

    it.each([
        {noFocus: false, foreground: true},
        {noFocus: true, foreground: false},
    ])('leaves an existing window foreground=$foreground after external activation with no-focus=$noFocus', ({noFocus, foreground}) => {
        let visible = false;
        let focused = false;
        let appActive = false;
        const window = {
            focus() {
                focused = true;
            },
            isDestroyed: () => false,
            isMinimized: () => false,
            isVisible: () => visible,
            restore() {},
            show() {
                visible = true;
            },
            webContents: {focus() {}},
        };
        const application = {
            focus() {
                appActive = true;
            },
        };
        const {manager} = createManagerHarness({
            focusMainWindow: () => focusWindowForUser(window, {application, noFocus}),
        });

        manager.markBootstrapReady();
        manager.requestMainWindowForExternalOpen();

        expect(visible).toBe(foreground);
        expect(focused).toBe(foreground);
        expect(appActive).toBe(foreground && process.platform === 'darwin');
    });

    it('flushes newly queued paths immediately once bootstrap, window, and renderer are ready', () => {
        const harness = createManagerHarness();

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/Users/test/Documents/live.pdf']);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);
        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith(['/Users/test/Documents/live.pdf']);
    });

    it('keeps an existing trailing-whitespace filename through dispatch', () => {
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/report.pdf ');
        mocks.existsSync.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([exactPath]);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it('resolves relative command-line paths before dispatch', () => {
        const harness = createManagerHarness();
        const relativePath = 'landing/public/evb-viewer-og.png';

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([relativePath], process.cwd());

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([resolve(relativePath)]);
    });

    it('resolves a second instance relative path against its own working directory', () => {
        const harness = createManagerHarness();
        const secondInstanceCwd = resolve('/work/folder-b');
        const expectedPath = resolve(secondInstanceCwd, 'report.pdf');
        mocks.existsSync.mockImplementation((path) => path === expectedPath);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs(['report.pdf'], secondInstanceCwd);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([expectedPath]);
    });

    it('keeps a relative trailing-whitespace filename in the second instance folder', () => {
        const harness = createManagerHarness();
        const secondInstanceCwd = resolve('/work/folder-b');
        const exactPath = resolve(secondInstanceCwd, 'report.pdf ');
        mocks.existsSync.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs(['report.pdf '], secondInstanceCwd);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
    });

    it('keeps an existing trailing-whitespace command-line filename through dispatch', () => {
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/report.pdf ');
        mocks.existsSync.mockImplementation((path) => path === exactPath || path === exactPath.trim());

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([exactPath], process.cwd());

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

    it('keeps literal quote characters in an already-tokenized filename', () => {
        const harness = createManagerHarness();
        const exactPath = resolve('/docs/"quoted.pdf"');
        const sibling = resolve('/docs/quoted.pdf');
        mocks.existsSync.mockImplementation((path) => path === exactPath || path === sibling);

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequestFromArgs([exactPath], process.cwd());

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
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

    it('keeps one startup open when completion takes longer than 30 seconds', async () => {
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
        const claimed = await harness.manager.claimPendingOpenPaths();
        tracker.track(sender, claimed);
        let completeOpen!: () => void;
        const completion = new Promise<void>((resolve) => {
            completeOpen = resolve;
        });
        const acknowledgement = completion.then(() => tracker.acknowledge(sender, []));

        await vi.advanceTimersByTimeAsync(31_000);
        completeOpen();
        expect(await acknowledgement).toBe(true);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(1_000);

        expect(claimed).toEqual([exactPath]);
        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
        // A later deliberate open of the same file remains an independent request.
        harness.manager.queueOpenRequest([exactPath]);
        await vi.advanceTimersByTimeAsync(800);
        expect(harness.dispatchOpenPaths).toHaveBeenCalledExactlyOnceWith([exactPath]);
    });

    it.each(['main-frame navigation', 'renderer process gone', 'window closed'])(
        'redelivers an unacknowledged startup claim after %s',
        async (reason) => {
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
        },
    );

    it('does not acknowledge a deleted exact path as its remaining sibling', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});
        const exactPath = '/docs/report.pdf ';
        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([exactPath]);
        await expect(harness.manager.claimPendingOpenPaths()).resolves.toEqual([exactPath]);
        mocks.existsSync.mockImplementation((path) => path === exactPath.trim());

        harness.manager.acknowledgeClaimedOpenPaths([exactPath]);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(1000);

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    it('dispatches a later singleton after 100 ms', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness();

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/first.pdf']);
        harness.manager.queueOpenRequest(['/docs/second.pdf']);

        await vi.advanceTimersByTimeAsync(99);
        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);

        await vi.advanceTimersByTimeAsync(1);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(2);
        expect(harness.dispatchOpenPaths).toHaveBeenNthCalledWith(2, ['/docs/second.pdf']);
    });

    it('escalates a singleton when a distinct path arrives at 99 ms', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness();

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/initial.pdf']);
        harness.manager.queueOpenRequest(['/docs/one.pdf']);

        await vi.advanceTimersByTimeAsync(99);
        harness.manager.queueOpenRequest(['/docs/two.pdf']);
        await vi.advanceTimersByTimeAsync(799);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);

        await vi.advanceTimersByTimeAsync(1);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(2);
        expect(harness.dispatchOpenPaths).toHaveBeenNthCalledWith(2, ['/docs/one.pdf', '/docs/two.pdf']);
    });

    it('does not re-arm the singleton phase for a duplicate path', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness();

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/initial.pdf']);
        harness.manager.queueOpenRequest(['/docs/repeated.pdf']);

        await vi.advanceTimersByTimeAsync(99);
        harness.manager.queueOpenRequest(['/docs/repeated.pdf']);
        await vi.advanceTimersByTimeAsync(1);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(2);
        expect(harness.dispatchOpenPaths).toHaveBeenNthCalledWith(2, ['/docs/repeated.pdf']);
    });

    it('uses a trailing 800 ms phase for multi-path batches', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness();

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/initial.pdf']);
        harness.manager.queueOpenRequest(['/docs/one.pdf', '/docs/two.pdf']);

        await vi.advanceTimersByTimeAsync(799);
        harness.manager.queueOpenRequest(['/docs/three.pdf']);
        await vi.advanceTimersByTimeAsync(799);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);

        await vi.advanceTimersByTimeAsync(1);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(2);
        expect(harness.dispatchOpenPaths).toHaveBeenNthCalledWith(2, ['/docs/one.pdf', '/docs/two.pdf', '/docs/three.pdf']);
    });

    it('caps a continuously extended multi-path batch at 10 seconds', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness();

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/initial.pdf']);
        harness.manager.queueOpenRequest(['/docs/one.pdf', '/docs/two.pdf']);

        for (let index = 0; index < 12; index += 1) {
            await vi.advanceTimersByTimeAsync(799);
            harness.manager.queueOpenRequest([`/docs/extension-${index}.pdf`]);
        }
        await vi.advanceTimersByTimeAsync(411);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);

        await vi.advanceTimersByTimeAsync(1);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(2);
    });

    it('keeps queued paths until renderer readiness returns', () => {
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/retry.pdf']);
        harness.manager.scheduleFlushPendingFiles();

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();

        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();

        expect(harness.dispatchOpenPaths).toHaveBeenCalledTimes(1);
        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith(['/docs/retry.pdf']);
    });

    it('lets the startup renderer claim queued paths before rendererReady dispatch', async () => {
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/startup.pdf']);

        await expect(harness.manager.claimPendingOpenPaths()).resolves.toEqual(['/docs/startup.pdf']);

        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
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

    it('redelivers a failed trailing-space startup path at once, not at the claim timeout', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});
        const startupClaims = createStartupExternalOpenClaimTracker({
            externalOpenManager: harness.manager,
            logger: harness.logger,
        });
        const sender = createTestEventSender(1) as never;
        const exactPath = '/docs/report.pdf ';

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest([exactPath]);
        startupClaims.track(sender, await harness.manager.claimPendingOpenPaths());

        startupClaims.acknowledge(sender, [exactPath]);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(800);

        expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([exactPath]);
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

    it('does not requeue failed startup acknowledgement paths that were removed or unsupported', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/startup.pdf']);

        await expect(harness.manager.claimPendingOpenPaths()).resolves.toEqual(['/docs/startup.pdf']);

        mocks.existsSync.mockImplementation((path: string) => path !== '/docs/missing.pdf');
        harness.manager.acknowledgeClaimedOpenPaths(['/docs/missing.pdf', '/docs/readme.txt']);
        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(800);

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    it('briefly waits for a startup open-file event before returning an empty initial claim', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markBootstrapReady();
        const claimPromise = harness.manager.claimPendingOpenPaths();
        await vi.advanceTimersByTimeAsync(100);
        harness.manager.queueOpenRequest(['/docs/late-startup.pdf']);

        await expect(claimPromise).resolves.toEqual(['/docs/late-startup.pdf']);

        harness.setRendererReady(true);
        harness.manager.scheduleFlushPendingFiles();

        expect(harness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    it('starts the 300 ms empty-claim grace at app readiness and returns immediately once that deadline has elapsed', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markAppReady();
        harness.manager.markBootstrapReady();
        await vi.advanceTimersByTimeAsync(300);

        let settled = false;
        const claimPromise = harness.manager.claimPendingOpenPaths().then((paths) => {
            settled = true;
            return paths;
        });
        await Promise.resolve();
        await Promise.resolve();

        expect(settled).toBe(true);
        await expect(claimPromise).resolves.toEqual([]);
    });

    it('waits only the remaining grace window from app readiness and wakes early when a path arrives', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markAppReady();
        harness.manager.markBootstrapReady();
        await vi.advanceTimersByTimeAsync(120);

        let settled = false;
        const claimPromise = harness.manager.claimPendingOpenPaths().then((paths) => {
            settled = true;
            return paths;
        });

        await vi.advanceTimersByTimeAsync(179);
        expect(settled).toBe(false);

        await vi.advanceTimersByTimeAsync(1);
        expect(settled).toBe(true);
        await expect(claimPromise).resolves.toEqual([]);

        // Early wake before the readiness deadline delivers once via startup claim, never twice on renderer-ready.
        const earlyHarness = createManagerHarness({isRendererReady: false});
        earlyHarness.manager.markAppReady();
        earlyHarness.manager.markBootstrapReady();
        await vi.advanceTimersByTimeAsync(100);

        const earlyClaim = earlyHarness.manager.claimPendingOpenPaths();
        await vi.advanceTimersByTimeAsync(50);
        earlyHarness.manager.queueOpenRequest(['/docs/early-wake.pdf']);

        await expect(earlyClaim).resolves.toEqual(['/docs/early-wake.pdf']);
        earlyHarness.setRendererReady(true);
        earlyHarness.manager.scheduleFlushPendingFiles();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(earlyHarness.dispatchOpenPaths).not.toHaveBeenCalled();
    });

    it('measures the startup empty-claim grace with a monotonic clock when system time steps backwards', async () => {
        vi.useFakeTimers();
        const harness = createManagerHarness({isRendererReady: false});

        harness.manager.markAppReady();
        harness.manager.markBootstrapReady();
        await vi.advanceTimersByTimeAsync(100);
        vi.setSystemTime(Date.now() - 10_000);

        let settled = false;
        const claimPromise = harness.manager.claimPendingOpenPaths().then((paths) => {
            settled = true;
            return paths;
        });

        await vi.advanceTimersByTimeAsync(199);
        expect(settled).toBe(false);

        await vi.advanceTimersByTimeAsync(1);
        expect(settled).toBe(true);
        await expect(claimPromise).resolves.toEqual([]);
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

    it('retries a failed dispatch after 1 second without another batching delay', async () => {
        vi.useFakeTimers();
        const dispatchOpenPaths = vi
            .fn(() => true)
            .mockReturnValueOnce(true)
            .mockReturnValueOnce(false)
            .mockReturnValueOnce(true);
        const harness = createManagerHarness({dispatchOpenPaths});

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/initial.pdf']);
        harness.manager.queueOpenRequest(['/docs/failure.pdf']);

        await vi.advanceTimersByTimeAsync(100);

        expect(dispatchOpenPaths).toHaveBeenCalledTimes(2);
        expect(dispatchOpenPaths).toHaveBeenNthCalledWith(2, ['/docs/failure.pdf']);

        await vi.advanceTimersByTimeAsync(999);
        expect(dispatchOpenPaths).toHaveBeenCalledTimes(2);

        await vi.advanceTimersByTimeAsync(1);

        expect(dispatchOpenPaths).toHaveBeenCalledTimes(3);
        expect(dispatchOpenPaths).toHaveBeenNthCalledWith(3, ['/docs/failure.pdf']);
        expect(harness.logger.warn).toHaveBeenCalledWith(
            'External open dispatch could not reach the renderer; keeping paths queued for retry',
        );
    });

    it('drops a batch once the retry budget is spent', async () => {
        vi.useFakeTimers();
        const dispatchOpenPaths = vi.fn(() => false);
        const harness = createManagerHarness({dispatchOpenPaths});

        harness.manager.markBootstrapReady();
        harness.manager.queueOpenRequest(['/docs/undeliverable.pdf']);

        await vi.advanceTimersByTimeAsync(10_000);

        expect(dispatchOpenPaths).toHaveBeenCalledTimes(10);
        expect(harness.logger.warn).toHaveBeenCalledWith('Dropping queued external open paths after repeated dispatch failures', {
            dispatchFailureCount: 10,
            pathCount: 1,
        });

        await vi.advanceTimersByTimeAsync(10_000);

        expect(dispatchOpenPaths).toHaveBeenCalledTimes(10);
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

        it.each([undefined, null])('opens a legacy sender event when the additional payload is absent: %j', (payload) => {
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

        it('opens a relative file name from the second launch folder, not the first', () => {
            const harness = createManagerHarness();
            const primary = createSingleInstanceApp(true);
            const second = createSingleInstanceApp(false);
            const secondCwd = resolve('/work/folder-b');
            const expectedPath = resolve(secondCwd, 'report.pdf');
            mocks.existsSync.mockImplementation((path) => path === expectedPath);

            bootLaunch(appArgv(), resolve('/work/folder-a'), launchOptions(primary.app, harness.manager));
            bootRefusedLaunch(appArgv('report.pdf'), secondCwd, launchOptions(second.app, harness.manager));
            harness.manager.markBootstrapReady();
            primary.emitSecondInstance(appArgv('report.pdf'), secondCwd, second.lockRequests[0]);

            expect(harness.dispatchOpenPaths).toHaveBeenCalledWith([expectedPath]);
        });
    });
});
