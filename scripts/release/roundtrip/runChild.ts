import { execFile } from 'node:child_process';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { build } from 'esbuild';
import { childResult, readerSchema, RESULT_PREFIX, writerSchema, type TReaderMode } from './contract';
import { DRAFT, PAYLOADS, STALE_RECORDS } from './payloads';
import { childEnvironment, REPO_ROOT, type TSandbox } from './sandbox';
import { isWorkScenario, type TScenario } from './scenarios';
import { READ, SAVED, WORK } from './work';

/** An external tool, the native store's test binary or one of the two frozen Stable releases. */
export type TAdapter =
    | string
    | { readonly command: string; readonly args?: readonly string[] }
    | { readonly testBinary: string }
    | { readonly release: 'current' | 'older'; readonly directory: string };

export const isTestBinary = (adapter: TAdapter): adapter is { readonly testBinary: string } =>
    typeof adapter === 'object' && 'testBinary' in adapter;

const roleOf = (adapter: TAdapter) => (typeof adapter === 'object' && 'release' in adapter ? 'legacy' : 'native');

const child = join(REPO_ROOT, 'tests', 'fixtures', 'release', 'roundtrip');

/** Compile the adapters once. Each fresh process still imports the original frozen app through hooks.mjs. */
export async function prepareLegacy(work: string) {
    const directory = join(work, 'adapters');
    await build({
        absWorkingDir: REPO_ROOT,
        entryPoints: [join(child, 'legacyReader.ts'), join(child, 'legacyWriter.ts')],
        tsconfig: 'tsconfig.base.json',
        platform: 'node',
        format: 'esm',
        bundle: true,
        external: ['*/old-reader/generated/app.mjs'],
        outdir: directory,
        outExtension: { '.js': '.mjs' },
    });
    return { release: 'current', directory } as const;
}

interface IRun {
    readonly stdout: string;
    readonly signal: NodeJS.Signals | null;
}

function run(
    sandbox: TSandbox,
    operation: 'read' | 'write',
    flags: [string, string],
    adapter: TAdapter,
    crashScenario?: TScenario,
    timeoutMs = 30_000,
): Promise<IRun> {
    let executable = process.execPath;
    let args: string[];
    const env: NodeJS.ProcessEnv = childEnvironment(sandbox);
    if (isTestBinary(adapter)) {
        executable = adapter.testBinary;
        args = ['--exact', 'roundtrip::adapter', '--ignored', '--nocapture'];
        // The store refuses every path in the installed app's state tree. Its test
        // child derives a private path from RT_ROOT, without Electron overrides.
        delete env.EVB_APP_STATE_DIR;
        delete env.EVB_APP_TEMP_NAMESPACE;
        env.RT_OPERATION = operation;
        env.RT_CASE = flags[1];
        env.RT_INPUTS = JSON.stringify({
            ...PAYLOADS,
            draft: DRAFT,
            saved: SAVED,
            records: STALE_RECORDS,
            read: READ,
            ...(crashScenario && isWorkScenario(crashScenario) ? { work: WORK[crashScenario] } : {}),
        });
    } else if (typeof adapter === 'string') {
        executable = adapter;
        args = [operation, ...flags];
    } else if ('command' in adapter) {
        executable = adapter.command;
        args = [...(adapter.args ?? []), operation, ...flags];
    } else {
        env.RT_RELEASE = adapter.release;
        args = [
            '--import',
            pathToFileURL(join(child, 'hooks.mjs')).href,
            join(adapter.directory, operation === 'read' ? 'legacyReader.mjs' : 'legacyWriter.mjs'),
            ...flags,
        ];
    }
    return new Promise((resolve, reject) => {
        let stopRequested = false;
        let failure: Error | undefined;
        const handle = execFile(
            executable,
            args,
            {
                cwd: REPO_ROOT,
                env,
                encoding: 'utf8',
                windowsHide: true,
                killSignal: 'SIGKILL',
                maxBuffer: 256 * 1024,
            },
            (error, stdout, stderr) => {
                clearTimeout(timer);
                if (failure) {
                    reject(failure);
                } else if (crashScenario && stopRequested && error?.signal === 'SIGKILL' && handle.exitCode === null) {
                    resolve({ stdout, signal: error.signal });
                } else if (error) {
                    reject(new Error(`${operation} failed (${error.code ?? error.signal}): ${stderr.slice(-2000)}`));
                } else if (crashScenario) {
                    reject(new Error('Writer exited before the parent interrupted it'));
                } else {
                    resolve({ stdout, signal: null });
                }
            },
        );
        handle.stdin?.end();
        const timer = setTimeout(() => {
            failure = new Error(`${operation} timed out`);
            handle.kill('SIGKILL');
        }, timeoutMs);
        if (!crashScenario) {
            return;
        }
        // Windows only attributes a signal to the child handle when its parent performs the kill.
        // Wait for a complete marker and require the corresponding close event before cloning.
        let pending = '';
        handle.stdout?.on('data', (chunk: string) => {
            if (failure || stopRequested) {
                return;
            }
            const lines = (pending + chunk).split('\n');
            pending = lines.pop() ?? '';
            for (const line of lines) {
                if (!line.startsWith(RESULT_PREFIX)) {
                    continue;
                }
                try {
                    const marker = childResult(line, writerSchema);
                    if (marker.scenario !== crashScenario || marker.writer !== roleOf(adapter) || marker.end !== 'crash') {
                        throw new Error('Wrong writer marker');
                    }
                } catch {
                    failure = new Error('Invalid crash marker');
                }
                const killed = handle.kill('SIGKILL');
                stopRequested = !failure && killed;
                break;
            }
        });
    });
}

export async function writeFixture(sandbox: TSandbox, scenario: TScenario, adapter: TAdapter, timeoutMs?: number) {
    const crash = scenario.endsWith('-crash');
    const runResult = await run(sandbox, 'write', ['--scenario', scenario], adapter, crash ? scenario : undefined, timeoutMs);
    const result = childResult(runResult.stdout, writerSchema);
    if (result.scenario !== scenario || result.writer !== roleOf(adapter) || result.end !== (crash ? 'crash' : 'exit')) {
        throw new Error('Writer identity, scenario or termination mismatch');
    }
    return { ...result, signal: runResult.signal, interruptedByParent: runResult.signal === 'SIGKILL' };
}

export async function readFixture(sandbox: TSandbox, mode: TReaderMode, adapter: TAdapter) {
    const result = childResult((await run(sandbox, 'read', ['--mode', mode], adapter)).stdout, readerSchema);
    if (result.reader !== roleOf(adapter) || result.mode !== mode) {
        throw new Error('Reader identity or mode mismatch');
    }
    return result;
}
