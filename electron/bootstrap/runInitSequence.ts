import type { ILogger } from '@electron/utils/createLogger';
import { BrowserWindow } from 'electron';
import type { App, IpcMainEvent, WebContents } from 'electron';
import { config } from '@electron/config';
import { getErrorMessage } from '@electron/utils/error';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import type { TRendererReportedStartupPhase, TRendererStartupPhase } from '@contracts/windowTabsPlatformFeature';
import type { ISettingsData } from '@contracts/shared';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { PACKAGED_STARTUP_READY_MARKER } from '@contracts/packagedStartupReadyMarker';
import { isSecondInstanceLaunch, type ISecondInstanceLaunch } from '@contracts/secondInstanceLaunch';
import { resolveDisplayApplicationVersion } from '@electron/appVersion';
import { runtimeConfig } from '@electron/runtimeConfig';
import { setNativeWindowCloseCancelHandler } from '@electron/window';
import { resetWindowStartupPhase } from '@electron/window/rendererReady';
import { onWindowClosed } from '@electron/window/onWindowClosed';
import {
    getStartupBackgroundAbortSignal,
    getStartupWorkProfile,
    reserveStartupClaimForegroundSlot,
    type IStartupWorkProfile,
    waitForStartupBackgroundSlot,
} from '@electron/bootstrap/startupWorkProfile';

interface IShutdownCoordinator {
    isGracefulQuitInProgress(): boolean;
    isQuittingAfterCleanup(): boolean;
    isFatalShutdownInProgress(): boolean;
    requestGracefulQuit(options?: { afterCleanup?: () => void | Promise<void> }): void;
}

interface IExternalOpenManager {
    queueOpenRequestFromArgs(args: string[], workingDirectory: string): void;
    requestMainWindowForExternalOpen(): void;
    scheduleFlushPendingFiles(): void;
    claimPendingOpenPaths(options?: { shouldCommit?: () => boolean }): Promise<string[]>;
    acknowledgeClaimedOpenPaths(failedPaths: string[]): void;
    markAppReady(): void;
    markBootstrapReady(): void;
}

function normalizeAcknowledgedExternalOpenPaths(paths: string[]) {
    const normalizedPaths: string[] = [];
    const seenPaths = new Set<string>();
    for (const path of paths) {
        if (!path || seenPaths.has(path)) {
            continue;
        }
        seenPaths.add(path);
        normalizedPaths.push(path);
    }
    return normalizedPaths;
}

interface IRegisterIpcHandlersOptions {
    onRendererReady?: (event: IpcMainEvent, phase: TRendererReportedStartupPhase) => void;
    onWorkspaceCheckpointClaimed?: () => void | Promise<void>;
    claimPendingExternalOpenPaths?: (sender: WebContents) => Promise<TDocumentRef[]>;
    acknowledgePendingExternalOpenPaths?: (sender: WebContents, failedPaths: TDocumentRef[]) => void;
}

function shouldWaitForInitialRendererReady() {
    return runtimeConfig.automationWaitRendererReady;
}

interface IStartupExternalOpenClaimTracker {
    acknowledge(sender: WebContents, failedPaths: string[]): boolean;
    requeue(sender: WebContents, reason: string): void;
    track(sender: WebContents, paths: string[]): void;
}

export interface IRunInitSequenceOptions {
    app: App;
    aboutIconPath: string;
    allowMultipleAutomationSessions: boolean;
    allowOpenPaths(paths: string[], webContents: WebContents): void;
    attachHostEnvironmentToWindow(window: BrowserWindow): void;
    broadcastUpdateStatus(status: IAppUpdateStatus): void;
    cleanupStaleWorkingCopyDirectories(): Promise<{ removedDirectories: number }>;
    cleanupStaleAppTempNamespaces?: () => Promise<number>;
    cleanupLegacyAssistantChatStorage?: () => Promise<{ removed: boolean }>;
    reapOrphanedManagedNativeProcesses?: () => Promise<unknown>;
    createWindow(options?: { showStartupPlaceholder?: boolean; waitForInitialRendererReady?: boolean }): Promise<BrowserWindow>;
    createAdditionalWindow?: () => Promise<BrowserWindow>;
    devDockBadgeText: string;
    devDockIconPath: string;
    externalOpenManager: IExternalOpenManager;
    focusMainWindow(): void;
    getMainWindow(): BrowserWindow | null;
    getWindowFromWebContents(webContents: WebContents): BrowserWindow | null;
    hasWindows(): boolean;
    initRecentFilesCache(): Promise<void>;
    initializeElectronTranslations(): Promise<void>;
    initializeResourceRuntime(): Promise<void>;
    initializeUpdates(onStatus: (status: IAppUpdateStatus) => void): void | Promise<void>;
    installHostEnvironmentDisplayWatcher(): void;
    logger: ILogger;
    loadSettings(): Promise<ISettingsData>;
    logStartupPhase(message: string): void;
    markWindowTabTransferNotReady(windowId: number): void;
    markWindowTabTransferReady(windowId: number): void;
    markWindowTabTransferWindowClosed(windowId: number): void;
    /**
     * Runs once the single-instance lock is held. A launch that loses the lock
     * exits before this point, so anything that consumes state left behind by
     * the previous run belongs here rather than at module load.
     */
    onPrimaryInstanceReady(): void;
    maybePromptForDefaultViewer(): void;
    publishWindowStartupPhase(windowId: number, phase: TRendererStartupPhase): void;
    registerIpcHandlers(options: IRegisterIpcHandlersOptions): void;
    setupAppProtocolHandler(): void;
    setupMenu(): void;
    updateRecentFilesMenu(): void;
    shouldResetRendererReadyOnNavigation(options: { isMainFrame: boolean; isInPlace: boolean }): boolean;
    shutdownCoordinator: IShutdownCoordinator | null;
    sweepStaleDefaultAppTempPdfs(): Promise<unknown>;
    sweepStalePdfAnnotationParseArtifacts?: () => Promise<unknown>;
    sweepStaleScanCleanupScratchDirs?: () => Promise<unknown>;
    sweepStaleOcrTempArtifacts?: () => Promise<unknown>;
    pruneStaleDjvuArtifactJobs?: () => Promise<unknown>;
    refreshRecentFilesMetadata?: () => Promise<unknown>;
    getMaintenanceWorkProfile?: () => Pick<IStartupWorkProfile, 'maintenanceStartDelayMs' | 'maintenanceStepPauseMs'>;
}

const senderDocumentGenerations = new WeakMap<WebContents, number>();

function getSenderDocumentGeneration(sender: WebContents): number {
    return senderDocumentGenerations.get(sender) ?? 0;
}

function bumpSenderDocumentGeneration(sender: WebContents): number {
    const next = getSenderDocumentGeneration(sender) + 1;
    senderDocumentGenerations.set(sender, next);
    return next;
}

export function createStartupExternalOpenClaimTracker(
    options: Pick<IRunInitSequenceOptions, 'externalOpenManager' | 'logger'>,
): IStartupExternalOpenClaimTracker {
    const claimsBySender = new Map<WebContents, { paths: Set<string>; releaseForegroundSlot: () => void }>();

    function clearClaim(sender: WebContents) {
        const claim = claimsBySender.get(sender);
        if (!claim) {
            return null;
        }

        claimsBySender.delete(sender);
        claim.releaseForegroundSlot();
        return claim.paths;
    }

    function requeue(sender: WebContents, reason: string) {
        const claim = clearClaim(sender);
        if (!claim) {
            return;
        }

        const paths = Array.from(claim);
        options.externalOpenManager.acknowledgeClaimedOpenPaths(paths);
        options.logger.warn('Requeued unacknowledged startup external open paths', { pathCount: paths.length, reason });
    }

    function track(sender: WebContents, paths: string[]) {
        requeue(sender, 'replacement startup claim');

        // User interaction may outlive any deadline. Ownership ends on
        // acknowledgement or the renderer lifecycle's existing requeue paths.
        claimsBySender.set(sender, {
            paths: new Set(paths),
            releaseForegroundSlot: reserveStartupClaimForegroundSlot({
                senderId: sender.id,
                paths,
            }),
        });
    }

    function acknowledge(sender: WebContents, failedPaths: string[]) {
        const claim = claimsBySender.get(sender)?.paths;
        if (!claim) {
            return false;
        }

        const normalizedFailedPaths = normalizeAcknowledgedExternalOpenPaths(failedPaths);
        if (normalizedFailedPaths.length > claim.size || normalizedFailedPaths.some((path) => !claim.has(path))) {
            return false;
        }

        clearClaim(sender);
        options.externalOpenManager.acknowledgeClaimedOpenPaths(normalizedFailedPaths);
        return true;
    }

    return {
        acknowledge,
        requeue,
        track,
    };
}

interface ISingleInstanceApp {
    on(
        event: 'second-instance',
        listener: (event: unknown, commandLine: string[], workingDirectory: string, additionalData: unknown) => void,
    ): void;
    quit(): void;
    requestSingleInstanceLock(additionalData: ISecondInstanceLaunch): boolean;
}

export function bootSingleInstance(
    options: Pick<
        IRunInitSequenceOptions,
        'allowMultipleAutomationSessions' | 'externalOpenManager' | 'logger' | 'onPrimaryInstanceReady'
    > & { app: ISingleInstanceApp },
) {
    const { allowMultipleAutomationSessions, app, externalOpenManager, logger } = options;

    if (!allowMultipleAutomationSessions) {
        const singleInstanceLock = app.requestSingleInstanceLock({
            argv: process.argv,
            workingDirectory: process.cwd(),
        });
        if (!singleInstanceLock) {
            app.quit();
            process.exit(0);
        }
    } else {
        logger.info('Automation harness mode: bypassing single-instance lock to allow multiple sessions');
    }

    options.onPrimaryInstanceReady();

    if (process.platform !== 'darwin' || allowMultipleAutomationSessions) {
        externalOpenManager.queueOpenRequestFromArgs(process.argv.slice(1), process.cwd());
    }

    // Electron's event argv is not the exact list the second launch passed: it drops a trailing space from a
    // file name. The launch sent with the lock request is exact, so open requests read that instead.
    app.on('second-instance', (_event, commandLine, workingDirectory, additionalData) => {
        if (isSecondInstanceLaunch(additionalData)) {
            externalOpenManager.queueOpenRequestFromArgs(additionalData.argv.slice(1), additionalData.workingDirectory);
        } else if (additionalData === undefined || additionalData === null) {
            // Remove when supported secondaries all send the exact launch payload introduced in 3c6d864e1.
            externalOpenManager.queueOpenRequestFromArgs(commandLine.slice(1), workingDirectory);
        } else {
            logger.warn('Ignoring a second instance that sent malformed launch arguments');
        }
        externalOpenManager.requestMainWindowForExternalOpen();
    });
}

async function bootProtocol(options: IRunInitSequenceOptions) {
    options.logStartupPhase('Bootstrap init started');
    await options.app.whenReady();
    options.externalOpenManager.markAppReady();
    options.logStartupPhase('app.whenReady resolved');
    options.setupAppProtocolHandler();
}

async function bootDevDockIcon(options: IRunInitSequenceOptions) {
    const { app, devDockBadgeText, devDockIconPath, logger } = options;

    if (config.automation.noFocus && process.platform === 'darwin') {
        try {
            app.dock?.hide();
        } catch (error) {
            logger.warn('Failed to hide dock before window creation in automation mode', { errorMessage: getErrorMessage(error) });
        }
        app.hide();
    }

    if (process.platform !== 'darwin' || app.isPackaged || config.automation.noFocus) {
        return;
    }

    try {
        const { createDevDockIcon } = await import('@electron/bootstrap/createDevDockIcon');
        const devDockIcon = createDevDockIcon(devDockIconPath);
        app.dock?.setIcon(devDockIcon ?? devDockIconPath);
        app.dock?.setBadge(devDockBadgeText);
    } catch (error) {
        logger.warn('Failed to set dock icon', { errorMessage: getErrorMessage(error) });
    }
}

function bootAboutPanel(options: IRunInitSequenceOptions) {
    const appVersion = resolveDisplayApplicationVersion(options.app);
    options.app.setAboutPanelOptions({
        applicationName: 'EVB Viewer',
        applicationVersion: appVersion,
        ...(appVersion.startsWith('0.') ? { version: 'Beta' } : {}),
        copyright: 'Copyright \u00A9 2026 Eugene Barsky',
        iconPath: options.aboutIconPath,
        authors: ['Eugene Barsky'],
    });
}

function bootIpc(
    options: IRunInitSequenceOptions,
    startupExternalOpenClaims: IStartupExternalOpenClaimTracker,
    schedulePostRendererReadyMaintenance: () => void,
) {
    const {
        allowOpenPaths,
        externalOpenManager,
        focusMainWindow,
        getMainWindow,
        getWindowFromWebContents,
        logStartupPhase,
        logger,
        markWindowTabTransferReady,
        maybePromptForDefaultViewer,
        publishWindowStartupPhase,
        registerIpcHandlers,
    } = options;
    const rendererReadyFocusHandled = new WeakSet<WebContents>();
    let recoveryWindowCreationRequested = false;
    let recoveryWindowCreationInFlight: Promise<void> | null = null;
    const scheduleWorkspaceRecoveryWindow = () => {
        const createAdditionalWindow = options.createAdditionalWindow;
        if (!createAdditionalWindow) {
            return;
        }
        recoveryWindowCreationRequested = true;
        if (recoveryWindowCreationInFlight) {
            return;
        }
        recoveryWindowCreationInFlight = (async () => {
            while (recoveryWindowCreationRequested) {
                recoveryWindowCreationRequested = false;
                await createAdditionalWindow();
            }
        })()
            .catch((error: unknown) => {
                logger.error(
                    'Failed to create a workspace recovery window',
                    {
                        code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                        cause: error,
                    },
                    { errorMessage: getErrorMessage(error) },
                );
            })
            .finally(() => {
                recoveryWindowCreationInFlight = null;
            });
    };
    registerIpcHandlers({
        onWorkspaceCheckpointClaimed: scheduleWorkspaceRecoveryWindow,
        onRendererReady: (event, phase) => {
            const window = getWindowFromWebContents(event.sender);
            if (!window) {
                return;
            }

            // Delivery reads this phase, so it is recorded before the flush.
            publishWindowStartupPhase(window.id, phase);
            if (phase.phase === 'failed') {
                return;
            }
            const shouldFocusForInitialReady = !rendererReadyFocusHandled.has(event.sender);
            rendererReadyFocusHandled.add(event.sender);
            markWindowTabTransferReady(window.id);

            externalOpenManager.scheduleFlushPendingFiles();
            if (window.id === getMainWindow()?.id) {
                if (shouldFocusForInitialReady) {
                    focusMainWindow();
                }
                logStartupPhase(`${PACKAGED_STARTUP_READY_MARKER} Main renderer signaled ready (windowId=${window.id})`);
                maybePromptForDefaultViewer();
                schedulePostRendererReadyMaintenance();
            }
        },
        claimPendingExternalOpenPaths: async (sender) => {
            const window = getWindowFromWebContents(sender);
            if (!window || window.id !== getMainWindow()?.id) {
                return [];
            }
            const claimGeneration = getSenderDocumentGeneration(sender);
            const isClaimDocumentCurrent = () =>
                !sender.isDestroyed() &&
                getSenderDocumentGeneration(sender) === claimGeneration &&
                getWindowFromWebContents(sender)?.id === getMainWindow()?.id;

            const paths = await externalOpenManager.claimPendingOpenPaths({ shouldCommit: isClaimDocumentCurrent });
            if (paths.length === 0 || !isClaimDocumentCurrent()) {
                return [];
            }
            const validPaths: string[] = [];
            const documentRefs: TDocumentRef[] = [];
            for (const path of paths) {
                const documentRef = parseDocumentRef(path);
                if (documentRef === null) {
                    continue;
                }
                validPaths.push(path);
                documentRefs.push(documentRef);
            }
            if (validPaths.length === 0) {
                return [];
            }
            startupExternalOpenClaims.track(sender, validPaths);
            allowOpenPaths(validPaths, sender);
            return documentRefs;
        },
        acknowledgePendingExternalOpenPaths: (sender, failedPaths) => {
            const window = getWindowFromWebContents(sender);
            if (!window || window.id !== getMainWindow()?.id) {
                return;
            }

            startupExternalOpenClaims.acknowledge(sender, failedPaths);
        },
    });
    logStartupPhase('IPC handlers registered');
}

type TStartupMaintenanceStep = () => Promise<unknown>;

interface IStartupMaintenanceStepDefinition {
    label: string;
    run: TStartupMaintenanceStep;
}

function createPostRendererReadyMaintenanceRunner(options: IRunInitSequenceOptions): () => void {
    const {
        cleanupStaleWorkingCopyDirectories,
        cleanupStaleAppTempNamespaces,
        cleanupLegacyAssistantChatStorage,
        reapOrphanedManagedNativeProcesses,
        logger,
        sweepStaleDefaultAppTempPdfs,
        sweepStalePdfAnnotationParseArtifacts,
        sweepStaleScanCleanupScratchDirs,
        sweepStaleOcrTempArtifacts,
        pruneStaleDjvuArtifactJobs,
        refreshRecentFilesMetadata,
        shutdownCoordinator,
    } = options;

    const isShutdownActive = () =>
        Boolean(
            shutdownCoordinator?.isGracefulQuitInProgress() ||
            shutdownCoordinator?.isFatalShutdownInProgress() ||
            shutdownCoordinator?.isQuittingAfterCleanup(),
        );

    const steps: IStartupMaintenanceStepDefinition[] = [
        ...(reapOrphanedManagedNativeProcesses
            ? [
                  {
                      label: 'orphaned managed native processes',
                      run: reapOrphanedManagedNativeProcesses,
                  },
              ]
            : []),
        ...(cleanupStaleAppTempNamespaces
            ? [
                  {
                      label: 'EVB app temp namespaces',
                      run: async () => {
                          const removed = await cleanupStaleAppTempNamespaces();
                          if (removed > 0) {
                              logger.info('Removed stale EVB app temp namespaces', { removed });
                          }
                      },
                  },
              ]
            : []),
        ...(cleanupLegacyAssistantChatStorage
            ? [
                  {
                      label: 'legacy assistant chat storage',
                      run: async () => {
                          const result = await cleanupLegacyAssistantChatStorage();
                          if (result.removed) {
                              logger.info('Removed legacy persisted assistant chat storage');
                          }
                      },
                  },
              ]
            : []),
        {
            label: 'default-app temp PDFs',
            run: sweepStaleDefaultAppTempPdfs,
        },
        ...(pruneStaleDjvuArtifactJobs
            ? [
                  {
                      label: 'DjVu artifact jobs',
                      run: pruneStaleDjvuArtifactJobs,
                  },
              ]
            : []),
        ...(sweepStaleOcrTempArtifacts
            ? [
                  {
                      label: 'OCR temp artifacts',
                      run: sweepStaleOcrTempArtifacts,
                  },
              ]
            : []),
        ...(sweepStalePdfAnnotationParseArtifacts
            ? [
                  {
                      label: 'PDF annotation parse sidecars',
                      run: sweepStalePdfAnnotationParseArtifacts,
                  },
              ]
            : []),
        ...(sweepStaleScanCleanupScratchDirs
            ? [
                  {
                      label: 'scan-cleanup scratch directories',
                      run: sweepStaleScanCleanupScratchDirs,
                  },
              ]
            : []),
        ...(refreshRecentFilesMetadata
            ? [
                  {
                      label: 'recent files metadata',
                      run: refreshRecentFilesMetadata,
                  },
              ]
            : []),
        {
            label: 'working-copy directories',
            run: async () => {
                const result = await cleanupStaleWorkingCopyDirectories();
                if (result.removedDirectories > 0) {
                    logger.info('Removed stale working-copy directories', { removedDirectories: result.removedDirectories });
                }
            },
        },
    ];
    let scheduled = false;

    return () => {
        if (scheduled) {
            return;
        }
        scheduled = true;
        options.logStartupPhase('Post-renderer startup maintenance scheduled');
        setImmediate(() => {
            void (async () => {
                const profile = options.getMaintenanceWorkProfile?.() ?? getStartupWorkProfile();
                const shutdownSignal = getStartupBackgroundAbortSignal();
                const canStart = await waitForStartupBackgroundSlot(profile.maintenanceStartDelayMs, {
                    shouldStop: isShutdownActive,
                    signal: shutdownSignal,
                });
                if (!canStart) {
                    return;
                }
                options.logStartupPhase('Post-renderer startup maintenance started');
                for (let index = 0; index < steps.length; index += 1) {
                    const step = steps[index]!;
                    const pauseMs = index === 0 ? 0 : profile.maintenanceStepPauseMs;
                    const canRunStep = await waitForStartupBackgroundSlot(pauseMs, {
                        shouldStop: isShutdownActive,
                        signal: shutdownSignal,
                    });
                    if (!canRunStep) {
                        return;
                    }
                    try {
                        await step.run();
                        options.logStartupPhase(`Post-renderer startup maintenance step completed: ${step.label}`);
                    } catch (error) {
                        logger.warn('Post-renderer startup maintenance step failed', {
                            stepLabel: step.label,
                            errorMessage: getErrorMessage(error),
                        });
                        options.logStartupPhase(`Post-renderer startup maintenance step failed: ${step.label}`);
                    }
                }
                options.logStartupPhase('Post-renderer startup maintenance settled');
            })();
        });
    };
}

function bootWindowLifecycle(options: IRunInitSequenceOptions, startupExternalOpenClaims: IStartupExternalOpenClaimTracker) {
    const {
        app,
        attachHostEnvironmentToWindow,
        createWindow,
        externalOpenManager,
        focusMainWindow,
        hasWindows,
        logger,
        markWindowTabTransferNotReady,
        markWindowTabTransferWindowClosed,
        shouldResetRendererReadyOnNavigation,
        shutdownCoordinator,
    } = options;
    let nativeQuitRequested = false;
    setNativeWindowCloseCancelHandler(() => {
        nativeQuitRequested = false;
    });

    app.on('browser-window-created', (_event, window) => {
        attachHostEnvironmentToWindow(window);
        const windowId = window.id;
        const windowWebContents = window.webContents;

        const markNotReady = (reason: string) => {
            bumpSenderDocumentGeneration(windowWebContents);
            resetWindowStartupPhase(windowId);
            markWindowTabTransferNotReady(windowId);
            startupExternalOpenClaims.requeue(windowWebContents, reason);
        };

        window.webContents.on('did-start-navigation', (_navEvent, _url, isInPlace, isMainFrame) => {
            if (
                !shouldResetRendererReadyOnNavigation({
                    isMainFrame,
                    isInPlace,
                })
            ) {
                return;
            }
            markNotReady('main-frame navigation');
        });
        window.webContents.on('render-process-gone', () => markNotReady('renderer process gone'));

        onWindowClosed(window, () => {
            markNotReady('window closed');
            markWindowTabTransferWindowClosed(windowId);
            // Electron marks the window destroyed before 'closed', so the registry
            // already names a surviving window as main; if it is ready, deliver to it.
            externalOpenManager.scheduleFlushPendingFiles();
        });
    });

    app.on('window-all-closed', () => {
        if (config.isMac && !options.allowMultipleAutomationSessions && !nativeQuitRequested) {
            return;
        }
        nativeQuitRequested = false;
        logger.info('All application windows closed; requesting graceful quit');
        if (shutdownCoordinator) {
            shutdownCoordinator.requestGracefulQuit();
            return;
        }
        app.quit();
    });

    app.on('before-quit', (event) => {
        if (shutdownCoordinator?.isQuittingAfterCleanup() || shutdownCoordinator?.isFatalShutdownInProgress()) {
            return;
        }
        event.preventDefault();
        if (!shutdownCoordinator) {
            return;
        }
        const windows = BrowserWindow.getAllWindows();
        if (windows.length === 0) {
            shutdownCoordinator.requestGracefulQuit();
            return;
        }
        nativeQuitRequested = true;
        for (const window of windows) {
            window.close();
        }
    });

    app.on('activate', () => {
        if (config.automation.noFocus) {
            return;
        }
        if (shutdownCoordinator?.isGracefulQuitInProgress() || shutdownCoordinator?.isFatalShutdownInProgress()) {
            return;
        }

        if (!hasWindows()) {
            void createWindow().catch((error) => {
                logger.error(
                    'Failed to create window on activate',
                    {
                        code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                        cause: error,
                    },
                    { errorMessage: getErrorMessage(error) },
                );
            });
            return;
        }
        focusMainWindow();
        externalOpenManager.scheduleFlushPendingFiles();
    });
}

async function bootMainWindow(options: IRunInitSequenceOptions) {
    const { app, createWindow, externalOpenManager, logger, logStartupPhase } = options;

    externalOpenManager.markBootstrapReady();
    logStartupPhase('Creating main window');
    await createWindow({
        showStartupPlaceholder: false,
        waitForInitialRendererReady: shouldWaitForInitialRendererReady(),
    });
    logStartupPhase('Main window creation requested');

    if (config.automation.noFocus && process.platform === 'darwin') {
        try {
            if (app.dock) {
                app.dock.hide();
            }
        } catch (error) {
            logger.warn('Failed to hide dock in automation mode', { errorMessage: getErrorMessage(error) });
        }
        app.hide();
    }
}

async function bootUpdates(options: IRunInitSequenceOptions) {
    try {
        await options.initializeUpdates(options.broadcastUpdateStatus);
        options.logStartupPhase('Update service initialized');
    } catch (error) {
        options.logger.error(
            'Failed to initialize updates',
            {
                code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                cause: error,
            },
            { errorMessage: getErrorMessage(error) },
        );
    }
}

function bootMenu(options: IRunInitSequenceOptions) {
    try {
        options.setupMenu();
        options.logStartupPhase('Application menu initialized from cached data');
    } catch (error) {
        options.logger.error(
            'Failed to initialize application menu',
            {
                code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                cause: error,
            },
            { errorMessage: getErrorMessage(error) },
        );
    }
}

export async function runInitSequence(options: IRunInitSequenceOptions) {
    const startupExternalOpenClaims = createStartupExternalOpenClaimTracker(options);
    bootSingleInstance(options);
    await bootProtocol(options);
    // te() serves English until the locale bundle resolves, and nothing before the menu
    // renders localized text, so the non-English chunk load must not delay the window.
    const electronTranslationsReady = options.initializeElectronTranslations().catch((error: unknown) => {
        options.logger.error(
            'Failed to initialize Electron translations',
            {
                code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                cause: error,
            },
            { errorMessage: getErrorMessage(error) },
        );
    });
    await options.initializeResourceRuntime();
    await bootDevDockIcon(options);
    bootAboutPanel(options);
    const schedulePostRendererReadyMaintenance = createPostRendererReadyMaintenanceRunner(options);
    bootIpc(options, startupExternalOpenClaims, schedulePostRendererReadyMaintenance);
    options.installHostEnvironmentDisplayWatcher();
    bootWindowLifecycle(options, startupExternalOpenClaims);
    await bootMainWindow(options);

    void (async () => {
        void bootUpdates(options);
        await options.loadSettings();
        await electronTranslationsReady;
        bootMenu(options);
        try {
            await options.initRecentFilesCache();
            options.logStartupPhase('Recent files cache initialized');
            options.updateRecentFilesMenu();
            options.logStartupPhase('Application menu patched after recent files refresh');
        } catch (error) {
            options.logger.error(
                'Failed to initialize recent files cache',
                {
                    code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                    cause: error,
                },
                { errorMessage: getErrorMessage(error) },
            );
        }
    })().catch((error) => {
        options.logger.error(
            'Failed to initialize application menu',
            {
                code: 'MAIN_STARTUP_INITIALIZATION_FAILED',
                cause: error,
            },
            { errorMessage: getErrorMessage(error) },
        );
    });
}
