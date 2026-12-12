import { afterEach, describe, expect, it, vi } from 'vitest';
import { EventEmitter } from 'node:events';
import type { App, BrowserWindow, IpcMainEvent } from 'electron';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import {
    abortStartupBackgroundWork,
    beginForegroundDocumentOpen,
    getStartupBackgroundAbortSignal,
    hasActiveForegroundDocumentOpen,
    reserveStartupClaimForegroundSlot,
    resetForegroundDocumentOpenTrackerForTests,
    resolveStartupWorkProfile,
    resolveStartupWorkProfileForSnapshot,
    waitForStartupBackgroundSlot,
    withForegroundDocumentOpen,
} from '@electron/bootstrap/startupWorkProfile';
import { createExternalOpenManager } from '@electron/bootstrap/externalOpen';
import { runInitSequence, type IRunInitSequenceOptions } from '@electron/bootstrap/runInitSequence';
import { shouldResetRendererReadyOnNavigation } from '@electron/bootstrap/rendererReady';
import { getAllRegisteredAppWindows, getRegisteredMainWindow, registerAppWindow } from '@electron/window/registry';
import { publishWindowStartupPhase } from '@electron/window/rendererReady';
import { createTestEventSender } from '@tests/helpers/electronEventEmitterHarness';

function createLogger() {
    return {
        info: vi.fn(),
        warn: vi.fn(),
        debug: vi.fn(),
        error: vi.fn(),
    };
}

async function flushMicrotasks() {
    for (let index = 0; index < 8; index += 1) {
        await Promise.resolve();
    }
}

describe('startupWorkProfile and foreground-open yielding', () => {
    afterEach(() => {
        resetForegroundDocumentOpenTrackerForTests();
        vi.useRealTimers();
    });

    it('keeps zero background startup delays on medium and high tiers while pacing constrained low-tier hosts', () => {
        const high = resolveStartupWorkProfile('high');
        const medium = resolveStartupWorkProfile('medium');
        const low = resolveStartupWorkProfile('low');

        expect(high.prewarmDocumentsRuntimeDelayMs).toBe(0);
        expect(high.maintenanceStartDelayMs).toBe(0);
        expect(high.maintenanceStepPauseMs).toBe(0);
        expect(medium.prewarmDocumentsRuntimeDelayMs).toBe(0);
        expect(medium.maintenanceStartDelayMs).toBe(0);
        expect(medium.maintenanceStepPauseMs).toBe(0);

        expect(low.prewarmDocumentsRuntimeDelayMs).toBeGreaterThan(0);
        expect(low.maintenanceStartDelayMs).toBeGreaterThan(0);
        expect(low.maintenanceStepPauseMs).toBeGreaterThan(0);
        expect(low.staleDirectoryReclaimBatchSize).toBeLessThan(high.staleDirectoryReclaimBatchSize);
        expect(low.recentFilesStatConcurrency).toBeLessThan(high.recentFilesStatConcurrency);

        // An 8 GiB / 8-thread Auto host (which maps to detectedTier 'low') keeps zero artificial pacing delays,
        // while <= 4 GiB RAM, <= 2 logical CPUs, or explicit performanceMode 'low' enable pacing.
        const eightGigAuto = resolveStartupWorkProfileForSnapshot({
            logicalCpus: 8,
            totalRamBytes: 8 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        });
        expect(eightGigAuto.prewarmDocumentsRuntimeDelayMs).toBe(0);
        expect(eightGigAuto.maintenanceStartDelayMs).toBe(0);
        expect(eightGigAuto.maintenanceStepPauseMs).toBe(0);

        const fourGigAuto = resolveStartupWorkProfileForSnapshot({
            logicalCpus: 4,
            totalRamBytes: 4 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        });
        expect(fourGigAuto.prewarmDocumentsRuntimeDelayMs).toBeGreaterThan(0);
        expect(fourGigAuto.maintenanceStartDelayMs).toBeGreaterThan(0);

        const explicitLow = resolveStartupWorkProfileForSnapshot({
            logicalCpus: 8,
            totalRamBytes: 8 * 1024 ** 3,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'low',
            tier: 'low',
        });
        expect(explicitLow.prewarmDocumentsRuntimeDelayMs).toBeGreaterThan(0);
    });

    it('yields waitForStartupBackgroundSlot while nested foreground opens are active and resumes on final release', async () => {
        const releaseOuter = beginForegroundDocumentOpen();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        let slotAcquired = false;
        const waiting = waitForStartupBackgroundSlot(0).then((ready) => {
            slotAcquired = ready;
        });

        await withForegroundDocumentOpen(async () => {
            await flushMicrotasks();
            expect(slotAcquired).toBe(false);
        });

        // Outer open is still active after inner open finishes.
        await flushMicrotasks();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);
        expect(slotAcquired).toBe(false);

        // Releasing twice is idempotent and unblocks waiting background work.
        releaseOuter();
        releaseOuter();
        await waiting;
        expect(hasActiveForegroundDocumentOpen()).toBe(false);
        expect(slotAcquired).toBe(true);
    });

    it('stops waiting immediately when shutdown or abort triggers during a delay or foreground open', async () => {
        vi.useFakeTimers();
        const controller = new AbortController();
        const releaseOpen = beginForegroundDocumentOpen();

        const slotPromise = waitForStartupBackgroundSlot(1_500, { signal: controller.signal });
        controller.abort();
        await expect(slotPromise).resolves.toBe(false);

        let shuttingDown = false;
        const shutdownSlotPromise = waitForStartupBackgroundSlot(0, { shouldStop: () => shuttingDown });
        shuttingDown = true;
        releaseOpen();
        await expect(shutdownSlotPromise).resolves.toBe(false);
    });

    it('hands off a reserved startup-claim foreground slot to beginForegroundDocumentOpen and wakes parked waiters on shutdown', async () => {
        const releaseClaim = reserveStartupClaimForegroundSlot();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        // Entering the real foreground open hands off the claim slot so releasing the real open (e.g. on password prompt) frees the slot.
        const releaseOpen = beginForegroundDocumentOpen();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);
        releaseOpen();
        expect(hasActiveForegroundDocumentOpen()).toBe(false);
        releaseClaim();
        expect(hasActiveForegroundDocumentOpen()).toBe(false);

        // Shutdown abort must wake a parked foreground-idle waiter even while a foreground open lease remains held.
        const held = beginForegroundDocumentOpen();
        const waiter = waitForStartupBackgroundSlot(0, { signal: getStartupBackgroundAbortSignal() });
        abortStartupBackgroundWork();
        await expect(waiter).resolves.toBe(false);
        held();
    });

    it('keeps a scoped startup-claim reservation intact across unrelated opens until its claimed paths begin opening', () => {
        const releaseClaim = reserveStartupClaimForegroundSlot({
            senderId: 10,
            paths: ['/docs/launch-a.pdf', '/docs/launch-b.pdf'],
        });
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        // Unrelated checkpoint reopen (no paths), different sender, and different file must NOT consume the reservation.
        const releaseReopen = beginForegroundDocumentOpen();
        releaseReopen();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        const releaseOtherSender = beginForegroundDocumentOpen({ senderId: 20, paths: ['/docs/launch-a.pdf'] });
        releaseOtherSender();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        const releaseOtherFile = beginForegroundDocumentOpen({ senderId: 10, paths: ['/docs/unrelated.pdf'] });
        releaseOtherFile();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        // Opening the first claimed path keeps the reservation active until the second claimed path also begins opening.
        const releaseFirst = beginForegroundDocumentOpen({ senderId: 10, paths: ['/docs/launch-a.pdf'] });
        releaseFirst();
        expect(hasActiveForegroundDocumentOpen()).toBe(true);

        // Opening the final claimed path hands off the reservation so releasing it (e.g. password prompt) frees the slot.
        const releaseSecond = beginForegroundDocumentOpen({ senderId: 10, paths: ['/docs/launch-b.pdf'] });
        expect(hasActiveForegroundDocumentOpen()).toBe(true);
        releaseSecond();
        expect(hasActiveForegroundDocumentOpen()).toBe(false);

        // Explicit claim release after handoff is a safe no-op.
        releaseClaim();
        expect(hasActiveForegroundDocumentOpen()).toBe(false);
    });

    it('yields post-renderer startup maintenance steps while a foreground document open is active', async () => {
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

        const mainWindow = Promise.withResolvers<ReturnType<typeof createWindow>>();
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
            return {
                window,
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
            isMainWindowRendererReady: () => false,
            focusMainWindow: noop,
            hasWindows,
            createWindow: noopAsync,
            dispatchOpenPaths: () => true,
        });

        const stepOrder: string[] = [];
        let releaseSecondOpen: (() => void) | null = null;
        const secondStepBlocked = Promise.withResolvers<void>();
        const ipcHandlers: Parameters<IRunInitSequenceOptions['registerIpcHandlers']>[0] = {};

        await runInitSequence({
            app: app as unknown as App,
            aboutIconPath: '',
            allowMultipleAutomationSessions: false,
            allowOpenPaths: noop,
            attachHostEnvironmentToWindow: noop,
            broadcastUpdateStatus: noop,
            cleanupStaleWorkingCopyDirectories: async () => {
                stepOrder.push('working-copies');
                return { removedDirectories: 0 };
            },
            createWindow: async () => {
                const created = createWindow(101);
                mainWindow.resolve(created);
                return created.window;
            },
            devDockBadgeText: '',
            devDockIconPath: '',
            externalOpenManager,
            focusMainWindow: noop,
            getMainWindow: getRegisteredMainWindow,
            getMaintenanceWorkProfile: () => ({ maintenanceStartDelayMs: 0, maintenanceStepPauseMs: 0 }),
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
            refreshRecentFilesMetadata: async () => {
                stepOrder.push('recent-metadata');
                return false;
            },
            registerIpcHandlers: (handlers) => {
                Object.assign(ipcHandlers, handlers);
            },
            setupAppProtocolHandler: noop,
            setupMenu: noop,
            updateRecentFilesMenu: noop,
            shouldResetRendererReadyOnNavigation,
            shutdownCoordinator: null,
            sweepStaleDefaultAppTempPdfs: async () => {
                stepOrder.push('temp-pdfs');
                // Start a second foreground open right before the next maintenance step.
                releaseSecondOpen = beginForegroundDocumentOpen();
                secondStepBlocked.resolve();
            },
        });

        const main = await mainWindow.promise;
        try {
            const releaseInitialOpen = beginForegroundDocumentOpen();
            ipcHandlers.onRendererReady!({ sender: main.window.webContents } as IpcMainEvent, { phase: 'shell-interactive' });
            await new Promise<void>((resolve) => setImmediate(resolve));
            await flushMicrotasks();

            // Maintenance must NOT start while the initial foreground open is active.
            expect(stepOrder).toEqual([]);

            releaseInitialOpen();
            await secondStepBlocked.promise;
            await flushMicrotasks();

            // Step 1 ran, then step 2 yielded because a second foreground open started.
            expect(stepOrder).toEqual(['temp-pdfs']);

            releaseSecondOpen!();
            await vi.waitFor(() => {
                expect(stepOrder).toEqual(['temp-pdfs', 'recent-metadata', 'working-copies']);
            });
        } finally {
            main.close();
        }
    });
});
