import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { constants, copyFile, mkdtemp, rename, rm } from 'node:fs/promises';
import { availableParallelism, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import * as v from 'valibot';
import { engineError, readEngineEvent, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import type { Job, JobResult, Request } from '@contracts/engine.generated';
import { isErrnoException } from '@contracts/runtimeGuards';
import { resolveEvbEngineBinary } from './evbEngineBinary.mjs';

const REPOSITORY_ROOT = resolve(import.meta.dirname, '../..');

interface IRunEngineOptions extends IEngineOptions {
    outputPath?: string | undefined;
}

// Rayon limits its global pool. The engine also sizes private pools and decoded page batches from the request.
export function engineParallelism() {
    const host = availableParallelism();
    if (process.env.AGENT_ENV_BOOKED !== '1') {
        return host;
    }
    const slots = v.parse(v.fallback(v.pipe(v.number(), v.safeInteger(), v.minValue(1)), host), Number(process.env.RAYON_NUM_THREADS));
    return Math.min(host, slots);
}

export function requireEngineBinary() {
    const { binaryPath, searchedPaths } = resolveEvbEngineBinary(REPOSITORY_ROOT);
    if (!binaryPath) {
        throw new Error(`evb-engine is missing. Build the native tools first. Searched: ${searchedPaths.join(', ')}`);
    }
    return binaryPath;
}

/** One `evb-engine run` child: one request line in, events out, then it exits. The caller owns `request.scratch`. */
export async function runEngineRequest(request: Request, { signal, onProgress }: IEngineOptions = {}, binaryPath = requireEngineBinary()) {
    const child = spawn(binaryPath, ['run'], { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
    const closed = Promise.withResolvers<void>();
    const outcome = Promise.withResolvers<JobResult>();
    let stderr = '';
    const stop = (reason: unknown) => {
        outcome.reject(reason);
        child.kill('SIGKILL');
    };
    const abort = () => stop(signal?.reason);
    signal?.addEventListener('abort', abort, { once: true });
    child.stderr.setEncoding('utf8').on('data', (chunk: string) => {
        stderr = (stderr + chunk).slice(-4096);
    });
    child.once('error', (error) => {
        outcome.reject(error);
        closed.resolve();
    });
    // A child that dies early breaks this pipe. Its exit carries the useful message.
    child.stdin.on('error', () => {});
    createInterface({ input: child.stdout, crlfDelay: Infinity }).on('line', (line) => {
        try {
            const event = readEngineEvent(line);
            if (event.type === 'progress') {
                onProgress?.(event.completed, event.total);
            } else if (event.type === 'error') {
                outcome.reject(engineError(event));
            } else {
                outcome.resolve(event.result);
            }
        } catch (error) {
            stop(error);
        }
    });
    child.once('close', (code, killedBy) => {
        outcome.reject(new Error(stderr.trim() || `evb-engine exited (${killedBy ?? code})`));
        closed.resolve();
    });
    child.stdin.end(`${JSON.stringify(request)}\n`);
    try {
        return await outcome.promise;
    } finally {
        signal?.removeEventListener('abort', abort);
        await closed.promise;
    }
}

async function moveOutput(source: string, target: string) {
    try {
        await rename(source, target);
    } catch (error) {
        if (!isErrnoException(error) || error.code !== 'EXDEV') {
            throw error;
        }
        const sibling = `${target}.${randomUUID()}.tmp`;
        try {
            await copyFile(source, sibling, constants.COPYFILE_EXCL);
            await rename(sibling, target);
        } finally {
            await rm(sibling, { force: true });
        }
    }
    return target;
}

/** Runs one job in the built `evb-engine`, for repository scripts and native tests. */
export function runEngine<K extends Job['kind']>(
    job: { kind: K } & Extract<Job, { kind: K }>,
    inputs: readonly string[],
    options?: IRunEngineOptions,
): Promise<IEngineResult<K, string>>;
export async function runEngine(job: Job, inputs: readonly string[], options: IRunEngineOptions = {}) {
    options.signal?.throwIfAborted();
    const scratch = options.scratch ?? (await mkdtemp(join(tmpdir(), 'evb-engine-')));
    try {
        const result = await runEngineRequest(
            {
                job,
                inputs: [...inputs],
                scratch,
                cores: engineParallelism(),
                memoryMb: Math.floor(process.availableMemory() / (1024 * 1024)),
            },
            options,
        );
        options.signal?.throwIfAborted();
        const output =
            result.output === null
                ? null
                : await moveOutput(join(scratch, result.output), options.outputPath ?? join(tmpdir(), `engine-${randomUUID()}.pdf`));
        return { output, report: result.report };
    } finally {
        if (!options.scratch) {
            await rm(scratch, { recursive: true, force: true });
        }
    }
}
