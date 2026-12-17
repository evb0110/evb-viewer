import { afterEach, describe, expect, it, vi } from 'vitest';
import { createShutdownCoordinator } from '@electron/bootstrap/shutdown';
import { createShutdownPhaseRunners } from '@electron/bootstrap/createShutdownPhaseRunners';
import type { IShutdownContext } from '@electron/bootstrap/shutdown';
import type { IRunInitSequenceOptions } from '@electron/bootstrap/runInitSequence';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { EventEmitter } from 'node:events';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import {
    beginMainOperationShutdown,
    drainCriticalMainOperations,
    registerMainOperation,
    resetMainOperationLifecycleForTests,
} from '@electron/operation-lifecycle/mainOperationLifecycle';

function createDeferred<T = void>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<T>((promiseResolve, promiseReject) => {
        resolve = promiseResolve;
        reject = promiseReject;
    });
    return {
        promise,
        reject,
        resolve,
    };
}

function createLogger() {
    return {
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
    };
}

function createCoordinator(
    overrides: {
        runBestEffortCleanupSteps?: (context: IShutdownContext) => Promise<void>;
        runPreservationSteps?: (context: IShutdownContext) => Promise<void>;
    } = {},
) {
    const app = {
        exit: vi.fn(),
        quit: vi.fn(),
    };
    const logger = createLogger();
    const coordinator = createShutdownCoordinator({
        app,
        logger,
        runBestEffortCleanupSteps: overrides.runBestEffortCleanupSteps ?? vi.fn(async () => {}),
        runPreservationSteps: overrides.runPreservationSteps ?? vi.fn(async () => {}),
    });
    return {
        app,
        coordinator,
        logger,
    };
}

describe('shutdown coordinator', () => {
    afterEach(() => {
        resetMainOperationLifecycleForTests();
        vi.useRealTimers();
    });

    it('registers direct cleanup as the shared shutdown so fatal requests upgrade it', async () => {
        const preservation = createDeferred();
        let observedContext: IShutdownContext | null = null;
        const fixture = createCoordinator({
            runPreservationSteps: (context) => {
                observedContext = context;
                return preservation.promise;
            },
        });

        const cleanup = fixture.coordinator.performCleanup();
        await vi.waitFor(() => {
            expect(observedContext).not.toBeNull();
        });
        fixture.coordinator.requestFatalShutdown('fatal during direct cleanup', 7);

        expect(observedContext).toMatchObject({
            preserveRecoveryState: true,
            reason: 'fatal',
        });
        preservation.resolve();
        await cleanup;
        await vi.waitFor(() => {
            expect(fixture.app.exit).toHaveBeenCalledWith(7);
        });
    });

    it('structurally finishes preservation before starting globally bounded cleanup', async () => {
        vi.useFakeTimers();
        const preservation = createDeferred();
        const cleanup = vi.fn(async () => {});
        const fixture = createCoordinator({
            runBestEffortCleanupSteps: cleanup,
            runPreservationSteps: () => preservation.promise,
        });

        fixture.coordinator.requestGracefulQuit();
        await vi.advanceTimersByTimeAsync(60_000);

        expect(cleanup).not.toHaveBeenCalled();
        expect(fixture.app.exit).not.toHaveBeenCalled();
        expect(fixture.app.quit).not.toHaveBeenCalled();

        preservation.resolve();
        await vi.runAllTimersAsync();

        expect(cleanup).toHaveBeenCalledOnce();
        expect(fixture.app.quit).toHaveBeenCalledOnce();
        expect(fixture.app.exit).not.toHaveBeenCalled();
    });

    it('allows a committed critical operation to finish after the former 20s deadline', async () => {
        vi.useFakeTimers();
        const logger = createLogger();
        const criticalWrite = vi.fn(
            () =>
                new Promise<void>((resolve) => {
                    setTimeout(resolve, 25_000);
                }),
        );
        const phases = createShutdownPhaseRunners(logger, {
            createBestEffortCleanupSteps: () => [],
            createPreservationSteps: () => [
                {
                    label: 'critical-write',
                    timeoutMs: 30_000,
                    run: criticalWrite,
                },
            ],
        });
        const context = {
            preserveRecoveryState: false,
            reason: 'graceful' as const,
        };
        let settled = false;
        const shutdown = phases.runPreservationSteps(context).finally(() => {
            settled = true;
        });

        await vi.advanceTimersByTimeAsync(20_000);
        expect(settled).toBe(false);
        await vi.advanceTimersByTimeAsync(5_000);
        await shutdown;

        expect(criticalWrite).toHaveBeenCalledOnce();
        expect(context.preserveRecoveryState).toBe(false);
        expect(logger.error).not.toHaveBeenCalled();
    });

    it('retains all recovery state when a preservation step fails', async () => {
        const logger = createLogger();
        const clearCheckpoint = vi.fn();
        const clearWorkingCopies = vi.fn();
        const failure = new Error('renderer unavailable');
        const phases = createShutdownPhaseRunners(logger, {
            createPreservationSteps: () => [
                {
                    label: 'renderer-save-flush',
                    run: () => {
                        throw failure;
                    },
                },
            ],
            createBestEffortCleanupSteps: (context) => [
                {
                    label: 'workspace-checkpoint',
                    run: () => (context.preserveRecoveryState ? undefined : clearCheckpoint()),
                },
                {
                    label: 'working-copies',
                    run: () => (context.preserveRecoveryState ? undefined : clearWorkingCopies()),
                },
            ],
        });
        const context = {
            preserveRecoveryState: false,
            reason: 'graceful' as const,
        };

        await phases.runPreservationSteps(context);
        await phases.runBestEffortCleanupSteps(context);

        expect(context.preserveRecoveryState).toBe(true);
        expect(clearCheckpoint).not.toHaveBeenCalled();
        expect(clearWorkingCopies).not.toHaveBeenCalled();
        expect(logger.error).toHaveBeenCalledTimes(2);
        expect(logger.error).toHaveBeenNthCalledWith(1, 'Shutdown step failed (renderer-save-flush): renderer unavailable', {
            code: 'MAIN_SHUTDOWN_FAILED',
            cause: failure,
        });
        expect(logger.error).toHaveBeenNthCalledWith(2, 'Shutdown preservation was incomplete; retaining workspace recovery state', {
            code: 'MAIN_SHUTDOWN_FAILED',
        });
    });

    it.each(['Quit', 'repeated system shutdown'])('retains recovery state across retryable failure for %s', async (request) => {
        let attempt = 0;
        const deleteRecoveryArtifacts = vi.fn();
        const cleanup = vi.fn((context: IShutdownContext) => {
            if (!context.preserveRecoveryState) {
                deleteRecoveryArtifacts();
            }
        });
        const phases = createShutdownPhaseRunners(createLogger(), {
            createPreservationSteps: (context) => [
                {
                    label: 'renderer-save-flush',
                    run: () => {
                        attempt += 1;
                        if (attempt === 1) {
                            context.preserveRecoveryState = true;
                            context.retryablePreservationFailure = true;
                        }
                    },
                },
            ],
            createBestEffortCleanupSteps: (context) => [
                {
                    label: 'working-copies',
                    run: () => cleanup(context),
                },
            ],
        });
        const fixture = createCoordinator({
            runBestEffortCleanupSteps: phases.runBestEffortCleanupSteps,
            runPreservationSteps: phases.runPreservationSteps,
        });

        if (request === 'Quit') {
            fixture.coordinator.requestGracefulQuit();
        } else {
            fixture.coordinator.requestSystemShutdown();
        }
        await vi.waitFor(() => {
            expect(fixture.coordinator.isGracefulQuitInProgress()).toBe(false);
        });
        expect(fixture.app.quit).not.toHaveBeenCalled();
        // A held Quit leaves services alone; a system shutdown still runs its cleanup.
        expect(cleanup).toHaveBeenCalledTimes(request === 'Quit' ? 0 : 1);

        if (request === 'repeated system shutdown') {
            fixture.coordinator.requestSystemShutdown();
        } else {
            fixture.coordinator.requestGracefulQuit();
        }
        await vi.waitFor(() => {
            expect(fixture.app.quit).toHaveBeenCalledOnce();
        });
        expect(cleanup).toHaveBeenCalledTimes(request === 'Quit' ? 1 : 2);
        expect(fixture.app.exit).not.toHaveBeenCalled();
        expect(deleteRecoveryArtifacts).toHaveBeenCalledTimes(request === 'Quit' ? 1 : 0);
    });

    it('holds graceful quit without shutting services down when a retryable preservation step times out', async () => {
        vi.useFakeTimers();
        const cleanup = vi.fn();
        const phases = createShutdownPhaseRunners(createLogger(), {
            createPreservationSteps: (context) => [
                {
                    label: 'retryable-preservation',
                    timeoutMs: 1,
                    onFailure: () => {
                        context.retryablePreservationFailure = true;
                    },
                    run: () => new Promise<void>(() => undefined),
                },
                {
                    label: 'main-operation-shutdown',
                    run: () => {
                        beginMainOperationShutdown('Main process is shutting down');
                    },
                },
            ],
            createBestEffortCleanupSteps: () => [
                {
                    label: 'safe-cleanup',
                    run: cleanup,
                },
            ],
        });
        const fixture = createCoordinator({
            runBestEffortCleanupSteps: phases.runBestEffortCleanupSteps,
            runPreservationSteps: phases.runPreservationSteps,
        });

        fixture.coordinator.requestGracefulQuit();
        await vi.advanceTimersByTimeAsync(1);
        await vi.waitFor(() => {
            expect(fixture.coordinator.isGracefulQuitInProgress()).toBe(false);
        });

        expect(fixture.app.quit).not.toHaveBeenCalled();
        expect(cleanup).not.toHaveBeenCalled();
        // The windows stay open, so their next save must still be admitted.
        expect(() => registerMainOperation({ kind: 'critical-write' }).complete()).not.toThrow();
    });

    it('records pending critical paths before ordinary cleanup may delete working copies', async () => {
        vi.useFakeTimers();
        const skipPaths = new Set<string>();
        const clearWorkingCopies = vi.fn((_paths: Set<string>) => {});
        const logger = createLogger();
        const operation = registerMainOperation({
            kind: 'critical-write',
            workingCopyPath: '/tmp/pending-write.pdf',
        });
        operation.markCommitStarted();
        const phases = createShutdownPhaseRunners(logger, {
            createPreservationSteps: () => [
                {
                    label: 'main-critical-writes',
                    timeoutMs: 30_500,
                    run: async () => {
                        const result = await drainCriticalMainOperations({ timeoutMs: 30_000 });
                        for (const pending of result.pending) {
                            if (pending.workingCopyPath) {
                                skipPaths.add(pending.workingCopyPath);
                            }
                        }
                    },
                },
            ],
            createBestEffortCleanupSteps: () => [
                {
                    label: 'working-copies',
                    run: () => clearWorkingCopies(skipPaths),
                },
            ],
        });
        const fixture = createCoordinator({
            runBestEffortCleanupSteps: phases.runBestEffortCleanupSteps,
            runPreservationSteps: phases.runPreservationSteps,
        });

        fixture.coordinator.requestGracefulQuit();
        await vi.advanceTimersByTimeAsync(29_999);
        expect(fixture.app.quit).not.toHaveBeenCalled();
        expect(clearWorkingCopies).not.toHaveBeenCalled();

        await vi.advanceTimersByTimeAsync(1);
        await vi.waitFor(() => {
            expect(clearWorkingCopies).toHaveBeenCalledOnce();
            expect(fixture.app.quit).toHaveBeenCalledOnce();
        });
        expect(clearWorkingCopies).toHaveBeenCalledWith(new Set(['/tmp/pending-write.pdf']));
        expect(fixture.app.exit).not.toHaveBeenCalled();
    });

    it('upgrades an in-progress graceful shutdown to preserve recovery state after a fatal error', async () => {
        const preservation = createDeferred();
        let observedContext: { preserveRecoveryState: boolean } | undefined;
        const fixture = createCoordinator({
            runPreservationSteps: async (context) => {
                observedContext = context;
                await preservation.promise;
            },
        });

        fixture.coordinator.requestGracefulQuit();
        await vi.waitFor(() => {
            expect(observedContext?.preserveRecoveryState).toBe(false);
        });

        fixture.coordinator.requestFatalShutdown('fatal');
        expect(observedContext?.preserveRecoveryState).toBe(true);
        preservation.resolve();

        await vi.waitFor(() => {
            expect(fixture.app.exit).toHaveBeenCalledWith(1);
        });
        expect(fixture.app.quit).not.toHaveBeenCalled();
    });

    it('runs the checkpoint flush and cleanup a held quit skipped when a fatal error follows', async () => {
        const checkpointFlush = vi.fn();
        const cleanup = vi.fn();
        const phases = createShutdownPhaseRunners(createLogger(), {
            createPreservationSteps: (context) => [
                {
                    label: 'renderer-save-flush',
                    run: () => {
                        context.retryablePreservationFailure = true;
                    },
                },
                {
                    label: 'workspace-checkpoint-flush',
                    run: checkpointFlush,
                },
            ],
            createBestEffortCleanupSteps: () => [
                {
                    label: 'services',
                    run: cleanup,
                },
            ],
        });
        const fixture = createCoordinator({
            runBestEffortCleanupSteps: phases.runBestEffortCleanupSteps,
            runPreservationSteps: phases.runPreservationSteps,
        });

        fixture.coordinator.requestGracefulQuit();
        await fixture.coordinator.performCleanup();
        expect(checkpointFlush).not.toHaveBeenCalled();
        expect(cleanup).not.toHaveBeenCalled();

        fixture.coordinator.requestFatalShutdown('fatal after held quit');
        await vi.waitFor(() => {
            expect(fixture.app.exit).toHaveBeenCalledWith(1);
        });
        expect(checkpointFlush).toHaveBeenCalledOnce();
        expect(cleanup).toHaveBeenCalledOnce();
        expect(fixture.app.quit).not.toHaveBeenCalled();
    });
});

describe('main process termination signals', () => {
    interface IMainProcessStubs {
        createCoordinator: typeof createShutdownCoordinator;
        fixtureApp: {
            exit: () => void;
            quit: () => void;
        };
        flushRendererSave: () => Promise<{
            dirtyWorkingCopyPaths: string[];
            flushedWorkingCopyPaths: string[];
        }>;
        shutdownPdfPersistence?: () => Promise<void>;
        runStartup?: (options: IRunInitSequenceOptions) => Promise<void>;
        userDataPath?: string;
    }

    async function importMainProcessWithStubs(stubs: IMainProcessStubs) {
        const app = Object.assign(new EventEmitter(), stubs.fixtureApp, {
            name: 'EVB Viewer Dev',
            getPath: () => stubs.userDataPath ?? tmpdir(),
            setPath: vi.fn(),
            setName: vi.fn(),
            commandLine: {
                appendSwitch: vi.fn(),
                hasSwitch: () => false,
            },
            setActivationPolicy: vi.fn(),
            whenReady: async () => {},
        });
        const processEvents: EventEmitter = process;
        const listenersBefore = new Map(processEvents.eventNames().map((name) => [name, processEvents.listeners(name)]));
        vi.resetModules();
        vi.doMock('electron', () => ({
            app,
            BrowserWindow: {},
            ipcMain: new EventEmitter(),
            powerMonitor: new EventEmitter(),
            protocol: { registerSchemesAsPrivileged: vi.fn() },
        }));
        vi.doMock('@electron/bootstrap/shutdown', async () => ({
            ...(await vi.importActual<Record<string, unknown>>('@electron/bootstrap/shutdown')),
            createShutdownCoordinator: stubs.createCoordinator,
        }));
        vi.doMock('@electron/bootstrap/runInitSequence', () => ({
            runInitSequence: stubs.runStartup ?? (() => new Promise<void>(() => undefined)),
        }));
        vi.doMock('@electron/utils/createLogger', () => ({
            createLogger,
            configureLogDirectory: vi.fn(),
            flushPendingLogWrites: vi.fn(),
        }));
        vi.doMock('@electron/utils/appTempDir', () => ({
            getAppTempDir: vi.fn(),
            initializeAppTempNamespace: vi.fn(),
        }));
        vi.doMock('@electron/utils/cleanupStaleAppTempNamespaces', () => ({ cleanupStaleAppTempNamespaces: vi.fn() }));
        vi.doMock('@electron/utils/cleanupLegacyAssistantChatStorage', () => ({
            cleanupLegacyAssistantChatStorage: vi.fn(async () => ({ removed: false })),
        }));
        vi.doMock('@electron/updates', () => ({
            configureUpdateInstallShutdown: vi.fn(),
            initializeUpdates: vi.fn(),
            shutdownUpdates: vi.fn(),
        }));
        vi.doMock('@electron/platform-ipc/registerIpcHandlers', () => ({ registerIpcHandlers: vi.fn() }));
        vi.doMock('@electron/bootstrap/requestShutdownSaveFlush', () => ({
            requestShutdownSaveFlush: stubs.flushRendererSave,
            shutdownSaveFlushRequiresRecoveryPreservation: () => false,
            shutdownSaveFlushRequiresRetryableQuit: () => false,
        }));
        vi.doMock('@electron/features/agent/public', () => ({
            shutdownAgentAssistantIfLoaded: vi.fn(),
            shutdownLocalMcpServer: vi.fn(),
            syncAgentMcpServerWithSettings: vi.fn(),
        }));
        vi.doMock('@electron/features/ocr/public', () => ({
            recoverOcrJobManager: vi.fn(),
            shutdownOcrJobManager: vi.fn(),
        }));
        vi.doMock('@electron/features/search/public', () => ({ searchService: {} }));
        vi.doMock('@electron/features/djvu/public', () => ({
            performDjvuViewingShutdownCleanup: vi.fn(),
            shutdownDjvuConversions: vi.fn(),
            pruneStaleDjvuArtifactJobs: vi.fn(),
        }));
        vi.doMock('@electron/features/documents/public', () => ({
            sweepStalePdfAnnotationParseArtifacts: vi.fn(),
            sweepStaleDefaultAppTempPdfs: vi.fn(),
            sweepStaleOcrTempArtifacts: vi.fn(),
            shutdownSerializedPdfPersistence: stubs.shutdownPdfPersistence ?? vi.fn(),
        }));
        await import('@electron/bootstrap/mainProcess');
        return () => {
            for (const name of processEvents.eventNames()) {
                for (const listener of processEvents.listeners(name)) {
                    if (!listenersBefore.get(name)?.includes(listener)) {
                        processEvents.removeListener(name, listener as (...args: unknown[]) => void);
                    }
                }
            }
            for (const module of [
                'electron',
                '@electron/bootstrap/shutdown',
                '@electron/bootstrap/runInitSequence',
                '@electron/utils/createLogger',
                '@electron/utils/appTempDir',
                '@electron/utils/cleanupStaleAppTempNamespaces',
                '@electron/utils/cleanupLegacyAssistantChatStorage',
                '@electron/updates',
                '@electron/platform-ipc/registerIpcHandlers',
                '@electron/bootstrap/requestShutdownSaveFlush',
                '@electron/features/agent/public',
                '@electron/features/ocr/public',
                '@electron/features/search/public',
                '@electron/features/djvu/public',
                '@electron/features/documents/public',
            ]) {
                vi.doUnmock(module);
            }
            vi.resetModules();
        };
    }

    it('reaches window creation while the consented diagnostics import is pending and survives its failure', async () => {
        const userDataPath = mkdtempSync(join(tmpdir(), 'evb-startup-diagnostics-'));
        const sdk = Promise.withResolvers<Record<string, never>>();
        const sdkImportStarted = Promise.withResolvers<void>();
        const createWindow = vi.fn();
        writeFileSync(join(userDataPath, 'settings.json'), JSON.stringify({ ...DEFAULT_SETTINGS, clientDiagnosticsPreference: 'granted' }));
        vi.stubGlobal('__EVB_SENTRY_DSN__', 'https://public@sentry.invalid/1');
        vi.doMock('@sentry/electron/main', () => {
            sdkImportStarted.resolve();
            return sdk.promise;
        });
        const restore = await importMainProcessWithStubs({
            createCoordinator: createShutdownCoordinator,
            fixtureApp: { exit: vi.fn(), quit: vi.fn() },
            flushRendererSave: async () => ({ dirtyWorkingCopyPaths: [], flushedWorkingCopyPaths: [] }),
            userDataPath,
            runStartup: async (options) => {
                options.onPrimaryInstanceReady();
                await options.initializeResourceRuntime();
                createWindow();
            },
        });
        try {
            await sdkImportStarted.promise;
            await vi.waitFor(() => expect(createWindow).toHaveBeenCalledOnce(), { timeout: 10_000 });
            sdk.reject(new Error('simulated Sentry import failure'));
            await vi.dynamicImportSettled();
            expect(createWindow).toHaveBeenCalledOnce();
        } finally {
            sdk.reject(new Error('simulated Sentry import failure'));
            await vi.dynamicImportSettled();
            restore();
            vi.doUnmock('@sentry/electron/main');
            vi.unstubAllGlobals();
            rmSync(userDataPath, { recursive: true, force: true });
        }
    });

    it.runIf(process.platform === 'linux' || process.platform === 'darwin')(
        'writes the renderer checkpoint on SIGTERM while a later preservation step stalls',
        async () => {
            vi.useFakeTimers();
            const checkpointDir = mkdtempSync(join(tmpdir(), 'evb-shutdown-'));
            const checkpoint = join(checkpointDir, 'checkpoint.json');
            const pdfPersistence = createDeferred();
            const restore = await importMainProcessWithStubs({
                createCoordinator: createShutdownCoordinator,
                fixtureApp: {
                    exit: vi.fn(),
                    quit: vi.fn(),
                },
                flushRendererSave: async () => {
                    writeFileSync(checkpoint, 'latest accepted renderer edit');
                    return {
                        dirtyWorkingCopyPaths: [],
                        flushedWorkingCopyPaths: [],
                    };
                },
                shutdownPdfPersistence: () => pdfPersistence.promise,
            });
            try {
                const processEvents: EventEmitter = process;
                processEvents.emit('SIGTERM', 'SIGTERM', 15);
                await vi.advanceTimersByTimeAsync(1_000);
                expect(existsSync(checkpoint)).toBe(true);
            } finally {
                pdfPersistence.resolve();
                await vi.advanceTimersByTimeAsync(0);
                restore();
                vi.clearAllTimers();
                vi.useRealTimers();
                rmSync(checkpointDir, {
                    recursive: true,
                    force: true,
                });
            }
        },
    );
});
