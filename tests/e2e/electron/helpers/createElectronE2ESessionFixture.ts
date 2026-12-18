import { copyFileSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { stopSingleSession } from '@scripts/electron-run/stopSession';
import { startElectronE2ESession, startHostVisibleElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { formatElectronE2ESessionFailure, runElectronE2EInfrastructureStage } from '@tests/e2e/electron/helpers/electronE2ESessionFailure';
import { getErrorMessage } from '@contracts/getErrorMessage';

async function waitWithTimeout<T>(operation: Promise<T>, timeoutMs: number): Promise<T | null> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<null>((resolve) => {
        timer = setTimeout(() => resolve(null), timeoutMs);
        timer.unref();
    });
    try {
        return await Promise.race([operation, timeout]);
    } finally {
        clearTimeout(timer);
    }
}

const TEARDOWN_INVARIANT_AUDIT_TIMEOUT_MS = 2_000;

type TSessionNameFactory = string | (() => string);
type TElectronE2ESessionStarter = typeof startElectronE2ESession;

interface IElectronE2ESessionRestartOptions {
    sessionName?: TSessionNameFactory;
    clean?: boolean;
    hard?: boolean;
    extraEnv?: Record<string, string>;
    slowAssistantVersionProbe?: boolean;
}

// Every accessor fails closed. A test that receives no session never ran the
// app, and a guard that returned quietly from that state reported the test as
// passed. Throwing here makes the missing app a failure with a reason.
interface IElectronE2ESessionFixtureControls {
    getSession: () => IElectronE2ESession;
    start: (options?: Pick<IElectronE2ESessionRestartOptions, 'sessionName' | 'clean' | 'extraEnv'>) => Promise<IElectronE2ESession>;
    restart: (options?: IElectronE2ESessionRestartOptions) => Promise<IElectronE2ESession>;
    resetForE2E: () => Promise<IElectronE2ESession>;
    stop: (options?: { preserveArtifacts?: boolean }) => Promise<void>;
}

interface IElectronE2ESessionFixtureOptions {
    sessionName: TSessionNameFactory;
    clean?: boolean;
    extraEnv?: Record<string, string>;
    isolateAssistantTools?: boolean;
    restartBeforeEach?: boolean;
    timeoutMs?: number;
}

function resolveSessionName(sessionName: TSessionNameFactory) {
    return typeof sessionName === 'function' ? sessionName() : sessionName;
}

function setSlowAssistantVersionProbe(directory: string, enabled: boolean) {
    const launchers =
        process.platform === 'win32'
            ? // Codex command shims are launched through their PowerShell companion.
              {
                  'codex-slow.cmd': '@exit /b 1\r\n',
                  'codex-slow.ps1':
                      "if ($args[0] -ne '--version') { exit 1 }\nStart-Sleep -Milliseconds 2700\nWrite-Output 'codex-cli 1.0.0'\n",
              }
            : { 'codex-slow': '#!/bin/sh\n[ "$1" = "--version" ] || exit 1\n/bin/sleep 2.7\nprintf "codex-cli 1.0.0\\n"\n' };
    for (const [name, script] of Object.entries(launchers)) {
        const path = join(directory, 'bin', name);
        if (enabled) {
            writeFileSync(path, script, { mode: 0o755 });
        } else {
            rmSync(path, { force: true });
        }
    }
}

function createElectronE2ESessionFixtureWithStarter(options: IElectronE2ESessionFixtureOptions, startSession: TElectronE2ESessionStarter) {
    let session: IElectronE2ESession | null = null;
    let sessionName = resolveSessionName(options.sessionName);
    let bootFailure: Error | null = null;
    let preserveFailureArtifacts = false;
    let testExecutionCount = 0;
    let assistantToolsDirectory: string | undefined;
    let assistantEnv: Record<string, string> | undefined;
    let slowAssistantVersionProbe = false;

    const controls: IElectronE2ESessionFixtureControls = {
        getSession: () => {
            if (session) {
                return session;
            }
            throw (
                bootFailure ??
                new Error(`Electron E2E session '${sessionName}' is not initialized; the suite boot hook may not have completed.`)
            );
        },
        start: async (startOptions: Pick<IElectronE2ESessionRestartOptions, 'sessionName' | 'clean' | 'extraEnv'> = {}) => {
            try {
                await controls.stop();
                sessionName = startOptions.sessionName ? resolveSessionName(startOptions.sessionName) : sessionName;
                const extraEnv = startOptions.extraEnv ?? options.extraEnv;
                const started = await startSession(sessionName, {
                    clean: startOptions.clean ?? true,
                    extraEnv: { ...extraEnv, ...assistantEnv },
                });
                session = started;
                bootFailure = null;
                return started;
            } catch (error) {
                bootFailure = formatElectronE2ESessionFailure('Electron E2E session boot failed.', error);
                throw bootFailure;
            }
        },
        restart: async (restartOptions: IElectronE2ESessionRestartOptions = {}) => {
            const previousSession = controls.getSession();

            try {
                const clean = restartOptions.clean ?? true;
                const hard = restartOptions.hard ?? false;
                const nextSlowProbe = restartOptions.slowAssistantVersionProbe ?? false;
                if (nextSlowProbe && !assistantToolsDirectory) {
                    throw new Error('A slow assistant version probe requires isolated assistant tools.');
                }
                if (clean && !hard && !restartOptions.extraEnv && nextSlowProbe === slowAssistantVersionProbe) {
                    await previousSession.resetForE2E();
                    return previousSession;
                }
                await runElectronE2EInfrastructureStage(
                    'transport',
                    `Disconnecting Electron E2E session '${previousSession.name}' browser transport`,
                    async () => previousSession.browser.disconnect(),
                );
                if (hard && clean) {
                    await previousSession.stop({ preserveArtifacts: preserveFailureArtifacts });
                } else {
                    // A non-clean hard restart must retain Electron user data.
                    // Calling the session wrapper's stop method here removes
                    // the whole session directory, including the workspace
                    // checkpoint, and turns the supposed restart into a fresh
                    // profile launch.
                    await runElectronE2EInfrastructureStage(
                        'session-runner',
                        `Stopping Electron E2E session '${previousSession.name}' for restart`,
                        async () =>
                            stopSingleSession(previousSession.name, {
                                preserveWorkspaceCheckpoint: hard && !clean,
                                crashElectronBeforeStop: hard && !clean,
                            }),
                    );
                }
                session = null;
                if (assistantToolsDirectory && nextSlowProbe !== slowAssistantVersionProbe) {
                    setSlowAssistantVersionProbe(assistantToolsDirectory, nextSlowProbe);
                    slowAssistantVersionProbe = nextSlowProbe;
                }
                sessionName = restartOptions.sessionName ? resolveSessionName(restartOptions.sessionName) : previousSession.name;
                return await controls.start({
                    sessionName,
                    clean,
                    ...(restartOptions.extraEnv ? { extraEnv: restartOptions.extraEnv } : {}),
                });
            } catch (error) {
                bootFailure = formatElectronE2ESessionFailure('Electron E2E session restart failed.', error);
                throw bootFailure;
            }
        },
        resetForE2E: async () => {
            const currentSession = controls.getSession();
            await currentSession.resetForE2E();
            return currentSession;
        },
        stop: async (stopOptions = {}) => {
            await session?.stop(stopOptions);
            session = null;
        },
    };

    beforeAll(async () => {
        try {
            sessionName = resolveSessionName(options.sessionName);
            if (options.isolateAssistantTools) {
                assistantToolsDirectory = mkdtempSync(join(tmpdir(), 'evb-assistant-tools-'));
                const bin = join(assistantToolsDirectory, 'bin');
                const home = join(assistantToolsDirectory, 'home');
                mkdirSync(bin);
                mkdirSync(home);
                const windows = process.platform === 'win32';
                const systemRoot = process.env.SystemRoot ?? 'C:\\Windows';
                // The fake provider uses Node. Expose that executable without its host bin directory.
                if (windows) {
                    copyFileSync(process.execPath, join(bin, 'node.exe'));
                } else {
                    symlinkSync(process.execPath, join(bin, 'node'));
                }
                assistantEnv = {
                    PATH: [
                        bin,
                        ...(windows ? [join(systemRoot, 'System32'), systemRoot] : ['/usr/bin', '/bin', '/usr/sbin', '/sbin']),
                    ].join(delimiter),
                    HOME: home,
                    USERPROFILE: home,
                    CFFIXED_USER_HOME: home,
                    CODEX_HOME: join(home, '.codex'),
                    CLAUDE_CONFIG_DIR: join(home, '.claude'),
                    CLAUDE_CODE_PATH: '',
                    // Use the supplied environment without importing a login shell's PATH.
                    TERM: 'xterm',
                };
            }
            session = await startSession(sessionName, {
                clean: options.clean ?? true,
                extraEnv: { ...options.extraEnv, ...assistantEnv },
            });
            bootFailure = null;
        } catch (error) {
            bootFailure = formatElectronE2ESessionFailure('Electron E2E session boot failed.', error);
            throw bootFailure;
        }
    }, options.timeoutMs);

    beforeEach((context) => {
        context.onTestFailed(async (failureContext) => {
            preserveFailureArtifacts = true;
            try {
                await session?.captureFailureArtifacts(failureContext.task.fullTestName ?? failureContext.task.name);
            } catch (error) {
                console.warn(`[E2E artifacts] Failed to capture failure state: ${getErrorMessage(error)}`);
            }
        }, 15_000);
    });

    beforeEach(async () => {
        if (options.restartBeforeEach === false) {
            return;
        }
        if (testExecutionCount > 0) {
            await controls.resetForE2E();
        }
        testExecutionCount += 1;
    }, options.timeoutMs);

    afterEach(async (context) => {
        if (!session?.browser.connected) {
            return;
        }
        const testFailed = context.task.result?.state === 'fail';
        const resetSharedPageMemory = options.restartBeforeEach === false;
        if (testFailed && !resetSharedPageMemory) {
            return;
        }
        try {
            const audit = await waitWithTimeout(
                session.page.evaluate(
                    (input: { captureAudit: boolean; resetMemoryAfterRead: boolean }) => {
                        interface ITeardownInvariantHandle {
                            checkNow: (checkOptions: Record<string, unknown>) => {
                                passed: string[];
                                skipped: Array<{ id: string; kind: string }>;
                                violations: Array<{ id: string; message: string }>;
                            };
                            readViolations: () => readonly { id: string; message: string }[];
                            resetMemory: () => void;
                        }
                        const invariants = (window as Window & { __evbViewerInvariants?: ITeardownInvariantHandle }).__evbViewerInvariants;
                        if (!invariants) {
                            return null;
                        }
                        if (!input.captureAudit) {
                            if (input.resetMemoryAfterRead) {
                                invariants.resetMemory();
                            }
                            return null;
                        }
                        const report = invariants.checkNow({
                            remember: false,
                            retain: false,
                            stateless: true,
                        });
                        const monitorViolations = invariants.readViolations().map(({ id, message }) => ({ id, message }));
                        if (input.resetMemoryAfterRead) {
                            invariants.resetMemory();
                        }
                        return {
                            monitorViolations,
                            passedCount: report.passed.length,
                            statelessViolations: report.violations.map(({ id, message }) => ({ id, message })),
                        };
                    },
                    {
                        captureAudit: !testFailed,
                        resetMemoryAfterRead: resetSharedPageMemory,
                    },
                ),
                TEARDOWN_INVARIANT_AUDIT_TIMEOUT_MS,
            );
            if (!audit) {
                return;
            }
            const verboseAudit = process.env.EVB_E2E_INVARIANT_AUDIT === '1';
            if (verboseAudit || audit.statelessViolations.length > 0 || audit.monitorViolations.length > 0) {
                const label = context.task.fullTestName ?? context.task.name;
                console.warn(
                    `[E2E viewer-invariants] ${label}: stateless=${JSON.stringify(audit.statelessViolations)} monitor=${JSON.stringify(audit.monitorViolations)} passed=${String(audit.passedCount)}`,
                );
            }
        } catch {
            // Advisory audit only: a spec may intentionally close, crash or navigate its page.
        }
    });

    afterAll(async () => {
        await controls.stop({ preserveArtifacts: preserveFailureArtifacts });
        if (assistantToolsDirectory) {
            rmSync(assistantToolsDirectory, { recursive: true, force: true });
        }
    });

    return controls;
}

export function createElectronE2ESessionFixture(options: IElectronE2ESessionFixtureOptions) {
    return createElectronE2ESessionFixtureWithStarter(options, startElectronE2ESession);
}

export function createVisibleWindowElectronE2ESessionFixture(options: IElectronE2ESessionFixtureOptions) {
    return createElectronE2ESessionFixtureWithStarter(options, startHostVisibleElectronE2ESession);
}
