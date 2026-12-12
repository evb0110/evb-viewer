import electron from 'electron';
import { constants, existsSync } from 'fs';
import { access, realpath, stat } from 'fs/promises';
import { spawn } from 'child_process';
import { homedir } from 'node:os';
import { basename, delimiter, isAbsolute, join, relative, resolve } from 'node:path';
import {
    ASSISTANT_DEFAULT_DRIVERS,
    ASSISTANT_DEFAULT_INSTANCE_IDS,
    ASSISTANT_DRIVER_LABELS,
    type IAssistantInstanceConfig,
    type TAssistantDriver,
} from '@contracts/assistant';
import { resolveCodexProcessLaunch } from '@electron/features/agent/codexProcessLaunch';
import { sanitizePiChildEnv } from '@electron/features/agent/piInstanceRuntime';
import { createDetachedChildProcessSpawnOptions, terminateDetachedChildProcess } from '@electron/utils/nativeChildProcess';

const VERSION_TIMEOUT_MS = 3_000;
const VERSION_OUTPUT_LIMIT = 4096;

/** Ignore the retired EVB-managed copy, including aliases into its directory. */
async function isRetiredManagedExecutable(path: string, env: NodeJS.ProcessEnv) {
    const home = env.HOME || env.USERPROFILE || homedir();
    const roots = [join(home, '.evb-viewer', 'codex', 'bin')];
    try {
        roots.push(join(electron.app.getPath('userData'), 'codex', 'bin'));
        roots.push(join(electron.app.getPath('appData'), 'EVB Viewer', 'codex', 'bin'));
    } catch {
        /* Standalone metadata callers may not have an Electron app. */
    }
    const candidate = await realpath(path).catch(() => resolve(path));
    for (const root of roots) {
        const managed = await realpath(root).catch(() => resolve(root));
        for (const [directory, executable] of [
            [resolve(root), resolve(path)],
            [managed, candidate],
        ]) {
            const child = relative(directory!, executable!);
            if (!child || (!child.startsWith('..') && !isAbsolute(child))) {
                return true;
            }
        }
    }
    return false;
}

export async function isAssistantExecutable(path: string) {
    try {
        if (!existsSync(path)) {
            return false;
        }
        await access(path, process.platform === 'win32' ? constants.F_OK : constants.X_OK);
        return (await stat(path)).isFile();
    } catch {
        return false;
    }
}

function executableNames(driver: TAssistantDriver) {
    return process.platform === 'win32' ? [`${driver}.exe`, `${driver}.cmd`, driver] : [driver];
}

/** The SDK can resolve the standard shim, but cannot preserve a named script's identity. */
export function isUnsupportedClaudeSdkWrapper(path: string, platform: NodeJS.Platform = process.platform) {
    return platform === 'win32' && /\.(?:cmd|bat|ps1)$/iu.test(path) && !/^claude\.(?:cmd|bat|ps1)$/iu.test(basename(path));
}

export async function resolveInstalledAssistantExecutable(driver: TAssistantDriver, env: NodeJS.ProcessEnv = process.env) {
    const configured =
        driver === 'codex' ? env.CODEX_CLI_PATH : driver === 'pi' ? env.PI_CLI_PATH : (env.CLAUDE_CODE_PATH ?? env.CLAUDE_CLI_PATH);
    const home = env.HOME || env.USERPROFILE || homedir();
    const candidates = [
        ...(configured ? [configured] : []),
        ...(driver === 'codex' && process.platform === 'darwin' ? ['/Applications/Codex.app/Contents/Resources/codex'] : []),
        ...(env.PATH ?? '')
            .split(delimiter)
            .filter(Boolean)
            .flatMap((dir) => executableNames(driver).map((name) => join(dir, name))),
        ...executableNames(driver).map((name) => join(home, '.local', 'bin', name)),
    ];
    for (const candidate of candidates) {
        if (!(await isRetiredManagedExecutable(candidate, env)) && (await isAssistantExecutable(candidate))) {
            return resolve(candidate);
        }
    }
    return null;
}

/** Version checks never retain stdout/stderr or expose a launcher's environment. */
export function identifyAssistantExecutable(
    driver: TAssistantDriver,
    executable: string,
    env: NodeJS.ProcessEnv,
    signal: AbortSignal,
): Promise<string | null> {
    return new Promise((resolveResult) => {
        signal.throwIfAborted();
        const launch = resolveCodexProcessLaunch(executable, ['--version']);
        const childEnv = driver === 'pi' ? sanitizePiChildEnv(env) : env;
        const child = spawn(
            launch.command,
            launch.args,
            createDetachedChildProcessSpawnOptions({
                env: childEnv,
                stdio: ['ignore', 'pipe', 'pipe'],
                windowsHide: true,
            }),
        );
        let output = '';
        let settled = false;
        const finish = async (version: string | null) => {
            if (settled) {
                return;
            }
            settled = true;
            clearTimeout(timer);
            signal.removeEventListener('abort', abort);
            await terminateDetachedChildProcess(child, 1_000).catch(() => false);
            resolveResult(version);
        };
        const abort = () => {
            void finish(null);
        };
        const timer = setTimeout(abort, VERSION_TIMEOUT_MS);
        signal.addEventListener('abort', abort, { once: true });
        const collect = (chunk: Buffer) => {
            output = `${output}${chunk.toString()}`.slice(0, VERSION_OUTPUT_LIMIT);
        };
        child.stdout?.on('data', collect);
        child.stderr?.on('data', collect);
        child.on('error', () => finish(null));
        child.on('close', (code) => {
            const pattern =
                driver === 'codex'
                    ? /\bcodex(?:-cli| CLI)?\s+(\d+\.\d+\.\d+)\b/iu
                    : driver === 'pi'
                      ? /^\s*v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\s*$/mu
                      : /\b(\d+\.\d+\.\d+)\s+\(Claude Code\)/u;
            finish(code === 0 ? (pattern.exec(output)?.[1] ?? null) : null);
        });
    });
}

/**
 * Built-in default provider slots, adapted from T3 Code
 * ProviderInstanceRegistryHydration.ts (1feecb3713), MIT.
 * Each built-in default driver (`codex`, `claude`) gets one default slot when
 * not explicitly configured in EVB's own providers.json; opt-in drivers such as
 * Pi are added explicitly in Settings. EVB never scans PATH for wrapper scripts
 * or reads another application's settings.
 */
export function defaultAssistantInstances(): IAssistantInstanceConfig[] {
    return ASSISTANT_DEFAULT_DRIVERS.map((driver) => ({
        id: ASSISTANT_DEFAULT_INSTANCE_IDS[driver],
        driver,
        displayName: ASSISTANT_DRIVER_LABELS[driver],
        enabled: true,
        customized: false,
    }));
}
