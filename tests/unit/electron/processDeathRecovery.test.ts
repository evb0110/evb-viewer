import { describe, expect, it, vi } from 'vitest';
import { configureProcessSafeMode, createProcessDeathRecovery, PROCESS_SAFE_MODE_ARGUMENT } from '@electron/processDeathRecovery';
import { DESKTOP_ENGINE_HOST_SERVICE_NAMES, DESKTOP_ENGINE_HOST_SERVICE_NAME_LIST } from '@electron/utils/desktopEngineHostProtocol';
import { createShutdownCoordinator, type IShutdownContext } from '@electron/bootstrap/shutdown';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { IMainFailureInput } from '@electron/features/diagnostics/public';

type TFailureCapture = (input: IMainFailureInput) => IFailureReceipt | undefined;

function createFixture(argv = ['/app/evb-viewer'], options: { captureFailure?: TFailureCapture } = {}) {
    const app = { commandLine: { appendSwitch: vi.fn() } };
    const logger = {
        debug: vi.fn(),
        error: vi.fn(),
        warn: vi.fn(),
    };
    const requestSafeModeRelaunch = vi.fn();
    return {
        app,
        argv,
        logger,
        recovery: createProcessDeathRecovery({
            argv,
            logger,
            requestSafeModeRelaunch,
            ...options,
        }),
        requestSafeModeRelaunch,
    };
}

function createReportingFixture(argv = ['/app/evb-viewer']) {
    const captureFailure = vi.fn().mockReturnValue({
        eventId: 'a'.repeat(32),
        code: 'MAIN_CHILD_PROCESS_GONE',
        occurredAt: 1,
        severity: 'error',
    });
    return {
        ...createFixture(argv, { captureFailure }),
        captureFailure,
    };
}

describe('processDeathRecovery', () => {
    it('enables software rendering before startup when relaunched in safe mode', () => {
        const fixture = createFixture(['/app/evb-viewer', PROCESS_SAFE_MODE_ARGUMENT]);

        expect(configureProcessSafeMode(fixture.app, fixture.argv)).toBe(true);
        expect(fixture.app.commandLine.appendSwitch).toHaveBeenCalledWith('disable-gpu');
    });

    it('relaunches in safe mode after two GPU crashes in the rolling window', () => {
        const fixture = createFixture(['/app/evb-viewer', '--document', '/tmp/a.pdf']);
        const details = {
            type: 'GPU',
            reason: 'crashed',
            exitCode: 9,
        };

        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('logged');
        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('safe-mode-relaunch');

        expect(fixture.requestSafeModeRelaunch).toHaveBeenCalledWith(['--document', '/tmp/a.pdf', PROCESS_SAFE_MODE_ARGUMENT]);
    });

    it('does not enter a relaunch loop when the GPU fails in safe mode', () => {
        const fixture = createReportingFixture(['/app/evb-viewer', PROCESS_SAFE_MODE_ARGUMENT]);
        const details = {
            type: 'GPU',
            reason: 'crashed',
            exitCode: 9,
        };

        fixture.recovery.handleChildProcessGone(details);
        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('safe-mode-failed');
        expect(fixture.requestSafeModeRelaunch).not.toHaveBeenCalled();
        expect(fixture.captureFailure.mock.calls.map(([input]) => input.code)).toEqual([
            'MAIN_CHILD_PROCESS_GONE',
            'MAIN_GPU_SAFE_MODE_RECOVERY',
        ]);
    });

    // Only named utility processes that the app forks are expected to be
    // terminated during ordinary teardown. A signal that ended any other
    // utility process came from outside the app, which is a fault the user
    // should see.
    it('still reports a killed utility process the app did not fork', () => {
        const fixture = createFixture();

        expect(
            fixture.recovery.handleChildProcessGone({
                type: 'Utility',
                reason: 'killed',
                exitCode: 9,
                name: 'Audio Service',
            }).action,
        ).toBe('logged');

        expect(fixture.logger.error).toHaveBeenCalledWith(
            '[process-death] Utility process gone (Audio Service, reason=killed, exitCode=9)',
            { code: 'MAIN_PROCESS_RECOVERY_FAILED' },
        );
        expect(fixture.logger.warn).not.toHaveBeenCalled();
    });

    it('demotes killed events for app-owned desktop engine utility processes matched by name or serviceName while still reporting crashes', () => {
        const fixture = createReportingFixture();

        for (const identity of DESKTOP_ENGINE_HOST_SERVICE_NAME_LIST) {
            expect(
                fixture.recovery.handleChildProcessGone({
                    type: 'Utility',
                    reason: 'killed',
                    exitCode: 15,
                    name: identity,
                }).action,
            ).toBe('logged');
            expect(
                fixture.recovery.handleChildProcessGone({
                    type: 'Utility',
                    reason: 'killed',
                    exitCode: 15,
                    serviceName: identity,
                }).action,
            ).toBe('logged');
        }

        expect(fixture.logger.debug).toHaveBeenCalledTimes(DESKTOP_ENGINE_HOST_SERVICE_NAME_LIST.length * 2);
        expect(fixture.logger.error).not.toHaveBeenCalled();
        expect(fixture.captureFailure).not.toHaveBeenCalled();

        for (const reason of ['crashed', 'oom', 'abnormal-exit']) {
            expect(
                fixture.recovery.handleChildProcessGone({
                    type: 'Utility',
                    reason,
                    exitCode: 134,
                    name: DESKTOP_ENGINE_HOST_SERVICE_NAMES.djvu,
                }).action,
            ).toBe('logged');
        }

        expect(fixture.captureFailure).toHaveBeenCalledTimes(3);
        expect(fixture.logger.error).toHaveBeenCalledTimes(3);
    });

    // Nothing in the app kills the GPU, so a killed GPU process is a fault like
    // any other and still has to reach the relaunch decision below.
    it('reports a killed GPU process and still counts it toward safe mode', () => {
        const fixture = createFixture();
        const details = {
            type: 'GPU',
            reason: 'killed',
            exitCode: 9,
        };

        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('logged');
        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('safe-mode-relaunch');
        expect(fixture.logger.error).toHaveBeenCalledTimes(2);
        expect(fixture.logger.error).toHaveBeenNthCalledWith(1, '[process-death] GPU process gone (GPU, reason=killed, exitCode=9)', {
            code: 'MAIN_PROCESS_RECOVERY_FAILED',
        });
        expect(fixture.logger.error).toHaveBeenNthCalledWith(2, '[process-death] GPU process gone (GPU, reason=killed, exitCode=9)', {
            code: 'MAIN_PROCESS_RECOVERY_FAILED',
        });
    });

    it('requests at most one coordinated relaunch after repeated GPU crashes', () => {
        const fixture = createReportingFixture();
        const details = {
            type: 'GPU',
            reason: 'crashed',
            exitCode: 9,
        };

        fixture.recovery.handleChildProcessGone(details);
        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('safe-mode-relaunch');
        expect(fixture.recovery.handleChildProcessGone(details).action).toBe('safe-mode-relaunch-pending');
        expect(fixture.requestSafeModeRelaunch).toHaveBeenCalledOnce();
        expect(fixture.captureFailure).toHaveBeenCalledTimes(2);
        expect(fixture.logger.warn).toHaveBeenCalledWith(expect.stringContaining('GPU process gone'));
    });

    it('orders the safe-mode relaunch after coordinated cleanup', async () => {
        const cleanup = createDeferred();
        const app = {
            commandLine: { appendSwitch: vi.fn() },
            exit: vi.fn(),
            quit: vi.fn(),
            relaunch: vi.fn(),
        };
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };
        let observedContext: IShutdownContext | null = null;
        const coordinator = createShutdownCoordinator({
            app,
            logger,
            runBestEffortCleanupSteps: vi.fn(async () => {}),
            runPreservationSteps: (context) => {
                observedContext = context;
                return cleanup.promise;
            },
        });
        const recovery = createProcessDeathRecovery({
            argv: ['/app/evb-viewer'],
            logger,
            requestSafeModeRelaunch: (args) =>
                coordinator.requestGracefulQuit({
                    afterCleanup: () => {
                        app.relaunch({ args });
                        app.quit();
                    },
                    preserveRecoveryState: true,
                    reason: 'recovery-relaunch',
                }),
        });
        const details = {
            type: 'GPU',
            reason: 'crashed',
            exitCode: 9,
        };

        recovery.handleChildProcessGone(details);
        recovery.handleChildProcessGone(details);
        await vi.waitFor(() => {
            expect(observedContext).toMatchObject({
                preserveRecoveryState: true,
                reason: 'recovery-relaunch',
            });
        });
        expect(app.relaunch).not.toHaveBeenCalled();
        expect(app.quit).not.toHaveBeenCalled();
        expect(app.exit).not.toHaveBeenCalled();

        cleanup.resolve();
        await vi.waitFor(() => {
            expect(app.relaunch).toHaveBeenCalledWith({ args: [PROCESS_SAFE_MODE_ARGUMENT] });
            expect(app.quit).toHaveBeenCalledOnce();
        });
        expect(app.exit).not.toHaveBeenCalled();
    });
});

function createDeferred<T = void>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    const promise = new Promise<T>((promiseResolve) => {
        resolve = promiseResolve;
    });
    return {
        promise,
        resolve,
    };
}
