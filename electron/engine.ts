import { randomUUID } from 'node:crypto';
import { constants, copyFile, rename, rm } from 'node:fs/promises';
import { availableParallelism, freemem } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import type { Job, JobResult, Request } from '@contracts/engine.generated';
import { engineError, readEngineEvent, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import { isErrnoException } from '@contracts/runtimeGuards';
import { resolveNativeExecutable } from '@electron/native-tools/resolveNativeToolsBase';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { spawnNativeChildProcess, terminateDetachedChildProcess } from '@electron/utils/nativeChildProcess';

interface IDesktopOptions extends IEngineOptions {
    /** A host-owned stage. Publication into an open document belongs to the caller. */
    outputPath?: string | undefined;
}

const processes = new Set<ReturnType<typeof start>>();
let warm: ReturnType<typeof start> | undefined;

function start(mode: 'run' | 'serve') {
    const executable = resolveNativeExecutable(import.meta.dirname, 'evb-engine');
    if (!executable) {
        throw new Error('The document engine is missing. Rebuild native tools.');
    }
    const child = spawnNativeChildProcess(executable, [mode], { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
    const closed = Promise.withResolvers<void>();
    let pending: PromiseWithResolvers<JobResult> | undefined;
    let progress: IEngineOptions['onProgress'];
    let stderr = '';
    let stopped = false;
    child.stderr.setEncoding('utf8').on('data', (chunk: string) => {
        stderr = (stderr + chunk).slice(-4096);
    });

    function stop(reason: unknown = new Error('Document engine stopped')) {
        if (!stopped) {
            stopped = true;
            pending?.reject(reason);
            void terminateDetachedChildProcess(child, 0).catch(() => child.kill());
        }
        return closed.promise;
    }

    child.on('error', stop);
    child.stdin!.on('error', stop);
    child.stdout.on('error', stop);
    createInterface({ input: child.stdout, crlfDelay: Infinity }).on('line', (line) => {
        try {
            const event = readEngineEvent(line);
            if (event.type === 'progress') {
                progress?.(event.completed, event.total);
            } else if (event.type === 'error') {
                pending?.reject(engineError(event));
            } else {
                pending?.resolve(event.result);
            }
        } catch (error) {
            void stop(error);
        }
    });

    const engine = {
        stop,
        get available() {
            return !pending && !stopped;
        },
        async execute(request: Request, options: IEngineOptions) {
            const abort = () => void stop(options.signal?.reason);
            progress = options.onProgress;
            pending = Promise.withResolvers<JobResult>();
            options.signal?.addEventListener('abort', abort, { once: true });
            try {
                const line = JSON.stringify(request) + '\n';
                if (mode === 'run') {
                    child.stdin!.end(line);
                } else {
                    child.stdin!.write(line);
                }
                return await pending.promise;
            } finally {
                pending = undefined;
                progress = undefined;
                options.signal?.removeEventListener('abort', abort);
                if (mode === 'run' || stopped) {
                    await closed.promise;
                }
            }
        },
    };
    child.once('close', (code, signal) => {
        stopped = true;
        pending?.reject(new Error(stderr.trim() || `Document engine exited (${signal ?? code})`));
        processes.delete(engine);
        if (warm === engine) {
            warm = undefined;
        }
        closed.resolve();
    });
    processes.add(engine);
    return engine;
}

export async function shutdownDesktopEngine() {
    await Promise.all([...processes].map((engine) => engine.stop()));
}

function processFor(job: Job) {
    // A concurrent operation gets its own cancellable process.
    const short: readonly string[] = ['fingerprint', 'pdf-structure', 'pdf-operation', 'search', 'djvu-read'];
    if (short.includes(job.kind) || (job.kind === 'scan-convert' && job.options.calibrate === true)) {
        warm ??= start('serve');
        if (warm.available) {
            return warm;
        }
    }
    return start('run');
}

async function moveStage(source: string, target: string, signal?: AbortSignal) {
    try {
        await rename(source, target);
    } catch (error) {
        if (!isErrnoException(error) || error.code !== 'EXDEV') {
            throw error;
        }
        const sibling = makeSiblingTempPath(target);
        try {
            await copyFile(source, sibling, constants.COPYFILE_EXCL);
            signal?.throwIfAborted();
            await rename(sibling, target);
        } finally {
            await rm(sibling, { force: true });
        }
    }
    return target;
}

function createRunner(getProcess: typeof processFor) {
    function run<K extends Job['kind']>(
        job: { kind: K } & Extract<Job, { kind: K }>,
        inputs: readonly string[],
        options?: IDesktopOptions,
    ): Promise<IEngineResult<K, string>>;
    async function run(job: Job, inputs: readonly string[], options: IDesktopOptions = {}) {
        const execute = async (scratch: string) => {
            options.signal?.throwIfAborted();
            const result = await getProcess(job).execute(
                {
                    job,
                    inputs: [...inputs],
                    scratch,
                    cores: availableParallelism(),
                    memoryMb: Math.floor(freemem() / (1024 * 1024)),
                },
                options,
            );
            options.signal?.throwIfAborted();
            const output =
                result.output === null
                    ? null
                    : await moveStage(
                          join(scratch, result.output),
                          options.outputPath ?? join(getAppTempDir(), `engine-${randomUUID()}.pdf`),
                          options.signal,
                      );
            return { output, report: result.report };
        };
        return options.scratch ? execute(options.scratch) : usingManagedScratchScope('engine-', getAppTempDir(), execute);
    }

    return run;
}

export const runDesktopEngine = createRunner(processFor);

/** One exclusive child for a job that needs a model-free selection before recognition. */
export async function withDesktopEngine<T>(use: (run: typeof runDesktopEngine) => Promise<T>) {
    const child = start('serve');
    try {
        return await use(createRunner(() => child));
    } finally {
        await child.stop();
    }
}
