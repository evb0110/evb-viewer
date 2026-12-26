import { createHash } from 'node:crypto';
import { open, stat } from 'node:fs/promises';
import { resolve } from 'node:path';
import type { Job } from '@contracts/engine.generated';
import { resolveNativeExecutable } from '@electron/native-tools/resolveNativeToolsBase';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { usingEngineCheckpoint } from '@electron/utils/managedScratchTemp';

const CHECKPOINT_SAMPLE_BYTES = 64 * 1024;

function canonicalizeValue(value: unknown): unknown {
    if (Array.isArray(value)) {
        return value.map(canonicalizeValue);
    }
    if (value !== null && typeof value === 'object') {
        const sorted: Record<string, unknown> = {};
        for (const key of Object.keys(value).sort()) {
            const entry = Reflect.get(value, key);
            if (entry !== undefined) {
                sorted[key] = canonicalizeValue(entry);
            }
        }
        return sorted;
    }
    return value;
}

async function hashInputSample(hash: ReturnType<typeof createHash>, inputPath: string) {
    let handle;
    try {
        handle = await open(inputPath, 'r');
    } catch {
        hash.update('path:');
        hash.update(resolve(inputPath));
        hash.update('\0');
        return;
    }
    try {
        const info = await handle.stat();
        const size = info.size;
        hash.update(`file:${size}:`);
        const headLen = Math.min(size, CHECKPOINT_SAMPLE_BYTES);
        if (headLen > 0) {
            const head = Buffer.allocUnsafe(headLen);
            const { bytesRead } = await handle.read(head, 0, headLen, 0);
            hash.update(head.subarray(0, bytesRead));
        }
        if (size > CHECKPOINT_SAMPLE_BYTES) {
            const tailStart = Math.max(CHECKPOINT_SAMPLE_BYTES, size - CHECKPOINT_SAMPLE_BYTES);
            const tailLen = size - tailStart;
            const tail = Buffer.allocUnsafe(tailLen);
            const { bytesRead } = await handle.read(tail, 0, tailLen, tailStart);
            hash.update(tail.subarray(0, bytesRead));
        }
        hash.update('\0');
    } finally {
        await handle.close();
    }
}

/** Page checkpoints are the engine's own private results, so another build of it must not continue from them. */
async function engineBuildIdentity(executable: string | null) {
    const info = executable === null ? null : await stat(executable).catch(() => null);
    return info ? `engine:${info.size}:${info.mtimeMs}` : 'engine:missing';
}

export async function withResumableEngineScratch<T>(
    job: Job,
    inputs: readonly string[],
    run: (scratchPath: string) => Promise<T>,
    options: { baseDir?: string; signal?: AbortSignal; engine?: string | null } = {},
): Promise<T> {
    const hash = createHash('sha256');
    hash.update(JSON.stringify(canonicalizeValue(job)));
    hash.update('\0');
    hash.update(await engineBuildIdentity(options.engine ?? resolveNativeExecutable(import.meta.dirname, 'evb-engine')));
    hash.update('\0');
    for (const input of inputs) {
        await hashInputSample(hash, input);
    }
    return usingEngineCheckpoint(options.baseDir ?? getAppTempDir(), hash.digest('hex'), run, options.signal);
}
