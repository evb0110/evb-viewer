import { promisify } from 'node:util';
import { isErrnoException } from '@contracts/runtimeGuards';
import { clamp } from 'es-toolkit/math';
import { delay } from 'es-toolkit/promise';

interface ITerminateProcessTreeOptions {
    graceMs?: number;
    isTargetAlive?: () => boolean;
    platform?: NodeJS.Platform;
    preferProcessGroup?: boolean;
    taskkillTimeoutMs?: number;
}

const DEFAULT_GRACE_MS = 2_500;
const DEFAULT_TASKKILL_TIMEOUT_MS = 2_000;
const MIN_FORCE_KILL_WAIT_MS = 250;
const MAX_FORCE_KILL_WAIT_MS = 2_000;

interface IProcessTreeRuntime {
    delay: typeof delay;
    execFile: (
        file: string,
        args: string[],
        options: {
            timeout: number;
            windowsHide: true;
            maxBuffer: number;
        },
    ) => Promise<unknown>;
    kill: typeof process.kill;
    now: () => number;
}

// Keep runtime hooks narrow so tests can avoid mocking global process state.
export const processTreeRuntime = {
    delay,
    execFile: async (file, args, options) => {
        const { execFile } = await import('node:child_process');
        return promisify(execFile)(file, args, options);
    },
    kill: process.kill.bind(process),
    now: () => Date.now(),
} satisfies IProcessTreeRuntime;

function isPidAlive(pid: number) {
    if (!Number.isInteger(pid) || pid <= 0 || pid === process.pid) {
        return false;
    }

    try {
        processTreeRuntime.kill(pid, 0);
        return true;
    } catch (error) {
        return !(error instanceof Error && isErrnoException(error) && error.code === 'ESRCH');
    }
}

function isProcessGroupAlive(pid: number) {
    if (!Number.isInteger(pid) || pid <= 0 || pid === process.pid) {
        return false;
    }

    try {
        processTreeRuntime.kill(-pid, 0);
        return true;
    } catch (error) {
        return !(error instanceof Error && isErrnoException(error) && error.code === 'ESRCH');
    }
}

export function isProcessTreeAlive(pid: number, platform: NodeJS.Platform = process.platform) {
    return platform === 'win32' ? isPidAlive(pid) : isProcessGroupAlive(pid) || isPidAlive(pid);
}

async function waitForExit(isAlive: () => boolean, timeoutMs: number) {
    const deadline = processTreeRuntime.now() + Math.max(0, timeoutMs);
    while (processTreeRuntime.now() < deadline) {
        if (!isAlive()) {
            return true;
        }
        await processTreeRuntime.delay(100);
    }

    return !isAlive();
}

async function waitForPreferredProcessExit(pid: number, timeoutMs: number, isDirectTargetAlive: () => boolean) {
    const deadline = processTreeRuntime.now() + Math.max(0, timeoutMs);
    while (processTreeRuntime.now() < deadline) {
        if (!isProcessGroupAlive(pid) && !isDirectTargetAlive()) {
            return true;
        }
        await processTreeRuntime.delay(100);
    }

    return !isProcessGroupAlive(pid) && !isDirectTargetAlive();
}

function sendPosixSignal(pid: number, signal: NodeJS.Signals, preferProcessGroup: boolean) {
    try {
        if (preferProcessGroup) {
            processTreeRuntime.kill(-pid, signal);
            return;
        }
    } catch {
        // Fall through to direct PID signaling.
    }

    try {
        processTreeRuntime.kill(pid, signal);
    } catch {
        // Process may have already exited.
    }
}

async function runTaskkill(pid: number, force: boolean, timeoutMs: number) {
    const args = ['/PID', String(pid), '/T'];
    if (force) {
        args.push('/F');
    }
    try {
        await processTreeRuntime.execFile('taskkill', args, {
            timeout: Math.max(1, timeoutMs),
            windowsHide: true,
            maxBuffer: 16 * 1024,
        });
        return true;
    } catch {
        return false;
    }
}

export async function terminateProcessTree(pid: number, options: ITerminateProcessTreeOptions = {}) {
    const graceMs = options.graceMs ?? DEFAULT_GRACE_MS;
    const forceKillWaitMs = clamp(Math.floor(graceMs / 2), MIN_FORCE_KILL_WAIT_MS, MAX_FORCE_KILL_WAIT_MS);
    const platform = options.platform ?? process.platform;
    const preferProcessGroup = options.preferProcessGroup ?? false;
    const taskkillTimeoutMs = options.taskkillTimeoutMs ?? DEFAULT_TASKKILL_TIMEOUT_MS;
    const isDirectTargetAlive = options.isTargetAlive ?? (() => isPidAlive(pid));

    if (platform === 'win32') {
        // A dead root gives no descendant identity, and signalling a reused PID is unsafe.
        if (!isDirectTargetAlive()) {
            return false;
        }
        const gracefulTreeKill = await runTaskkill(pid, false, taskkillTimeoutMs);
        if (await waitForExit(isDirectTargetAlive, graceMs)) {
            return gracefulTreeKill;
        }
        if (!isDirectTargetAlive()) {
            return false;
        }
        const forcedTreeKill = await runTaskkill(pid, true, taskkillTimeoutMs);
        return (await waitForExit(isDirectTargetAlive, forceKillWaitMs)) && forcedTreeKill;
    }

    const targetAlive = preferProcessGroup ? isProcessGroupAlive(pid) || isDirectTargetAlive() : isDirectTargetAlive();
    if (!targetAlive) {
        return true;
    }

    const processGroupWasAlive = preferProcessGroup && isProcessGroupAlive(pid);
    sendPosixSignal(pid, 'SIGTERM', processGroupWasAlive);
    const exitedGracefully = processGroupWasAlive
        ? await waitForPreferredProcessExit(pid, graceMs, isDirectTargetAlive)
        : await waitForExit(isDirectTargetAlive, graceMs);
    const stillAlive = preferProcessGroup ? isProcessGroupAlive(pid) || isDirectTargetAlive() : isDirectTargetAlive();
    if (exitedGracefully || !stillAlive || (!preferProcessGroup && !isDirectTargetAlive())) {
        return true;
    }

    sendPosixSignal(pid, 'SIGKILL', processGroupWasAlive && isProcessGroupAlive(pid));
    if (preferProcessGroup) {
        return waitForPreferredProcessExit(pid, forceKillWaitMs, isDirectTargetAlive);
    }
    return waitForExit(isDirectTargetAlive, forceKillWaitMs);
}
