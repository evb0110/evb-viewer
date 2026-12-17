import type { ILogger } from '@electron/utils/createLogger';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { IMainFailureInput } from '@electron/features/diagnostics/public';

export const PROCESS_SAFE_MODE_ARGUMENT = '--evb-safe-mode';
const GPU_CRASH_WINDOW_MS = 5 * 60 * 1_000;
const GPU_CRASH_RELAUNCH_THRESHOLD = 2;

interface IProcessSafeModeApp {
    commandLine: { appendSwitch(name: string): void };
}

interface IChildProcessGoneDetails {
    type: string;
    reason: string;
    exitCode: number;
    name?: string;
    serviceName?: string;
}

interface IProcessDeathRecoveryOptions {
    argv: string[];
    logger: Pick<ILogger, 'debug' | 'error' | 'warn'>;
    now?: () => number;
    requestSafeModeRelaunch: (args: string[]) => void;
    captureFailure?: (input: IMainFailureInput) => IFailureReceipt | undefined;
}

export function configureProcessSafeMode(app: IProcessSafeModeApp, argv: string[]) {
    if (!argv.includes(PROCESS_SAFE_MODE_ARGUMENT)) {
        return false;
    }
    app.commandLine.appendSwitch('disable-gpu');
    return true;
}

export function createProcessDeathRecovery(options: IProcessDeathRecoveryOptions) {
    const now = options.now ?? Date.now;
    let gpuCrashTimestamps: number[] = [];
    let safeModeRelaunchRequested = false;

    function reportFailure(code: string, message: string) {
        let receipt: IFailureReceipt | undefined;
        try {
            receipt = options.captureFailure?.({
                code,
                message,
            });
        } catch {
            // Diagnostics must not change process-death handling or recovery.
        }
        if (receipt === undefined) {
            options.logger.error(message, { code: 'MAIN_PROCESS_RECOVERY_FAILED' });
        } else {
            options.logger.error(message, receipt);
        }
        return receipt;
    }

    function handleChildProcessGone(details: IChildProcessGoneDetails) {
        const identity = details.name ?? details.serviceName ?? details.type;
        const message = `[process-death] ${details.type} process gone (${identity}, reason=${details.reason}, exitCode=${details.exitCode})`;
        // Electron also emits this app-level event for renderer deaths. The
        // webContents listener owns that occurrence so the same death cannot
        // create both a child-process and renderer-process receipt.
        if (details.type === 'Renderer') {
            options.logger.warn(message);
            return { action: 'logged' as const };
        }
        if (details.type !== 'GPU') {
            reportFailure('MAIN_CHILD_PROCESS_GONE', message);
            return { action: 'logged' as const };
        }

        const cutoff = now() - GPU_CRASH_WINDOW_MS;
        gpuCrashTimestamps = gpuCrashTimestamps.filter((timestamp) => timestamp >= cutoff);
        gpuCrashTimestamps.push(now());
        if (gpuCrashTimestamps.length < GPU_CRASH_RELAUNCH_THRESHOLD) {
            reportFailure('MAIN_CHILD_PROCESS_GONE', message);
            return { action: 'logged' as const };
        }
        if (options.argv.includes(PROCESS_SAFE_MODE_ARGUMENT)) {
            reportFailure(
                'MAIN_GPU_SAFE_MODE_RECOVERY',
                '[process-death] GPU failed repeatedly while software-rendering safe mode was active',
            );
            return { action: 'safe-mode-failed' as const };
        }
        if (safeModeRelaunchRequested) {
            options.logger.warn(message);
            return { action: 'safe-mode-relaunch-pending' as const };
        }

        const relaunchArgs = [
            ...options.argv.slice(1).filter((argument) => argument !== PROCESS_SAFE_MODE_ARGUMENT),
            PROCESS_SAFE_MODE_ARGUMENT,
        ];
        safeModeRelaunchRequested = true;
        reportFailure('MAIN_GPU_SAFE_MODE_RECOVERY', message);
        options.logger.warn('[process-death] Relaunching in software-rendering safe mode after repeated GPU crashes');
        options.requestSafeModeRelaunch(relaunchArgs);
        return { action: 'safe-mode-relaunch' as const };
    }

    return { handleChildProcessGone };
}
