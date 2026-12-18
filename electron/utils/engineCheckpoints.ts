import { createHash } from 'node:crypto';
import { lstat, mkdir, open, readdir, readFile, rm, rmdir, utimes } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import type { Job } from '@contracts/engine.generated';
import { isErrnoException } from '@contracts/runtimeGuards';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { isRecordedProcessRunning, getOwnStartTime, OWN_PROFILE } from '@electron/utils/processIdentity';
import * as v from 'valibot';

export const ENGINE_CHECKPOINTS_DIR_NAME = 'engine-checkpoints';

const logger = createLogger('engine-checkpoints');
const CHECKPOINT_LOCK_FILE = '.evb-checkpoint-lock.json';
const CHECKPOINT_SLOT_PATTERN = /^[0-9a-f]{64}$/u;
const CHECKPOINT_SAMPLE_BYTES = 64 * 1024;
const CHECKPOINT_STALE_MAX_AGE_MS = 24 * 60 * 60 * 1000;
const CHECKPOINT_SWEEP_MAX_ENTRIES = 200;

const checkpointLockSchema = v.object({
    pid: v.pipe(v.number(), v.integer(), v.minValue(1)),
    startTime: v.optional(v.nullable(v.string())),
});

const activeSlots = new Set<string>();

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

async function computeCheckpointSlotKey(job: Job, inputs: readonly string[]) {
    const hash = createHash('sha256');
    hash.update(JSON.stringify(canonicalizeValue(job)));
    hash.update('\0');
    for (const input of inputs) {
        await hashInputSample(hash, input);
    }
    return hash.digest('hex');
}

async function ensurePrivateDirectory(directoryPath: string) {
    await mkdir(directoryPath, { recursive: true, mode: 0o700 });
    const stats = await lstat(directoryPath);
    if (!stats.isDirectory() || stats.isSymbolicLink()) {
        throw new Error(`Engine checkpoint path is not a private directory: ${directoryPath}`);
    }
}

async function readCheckpointLock(slotDir: string) {
    try {
        const lockPath = join(slotDir, CHECKPOINT_LOCK_FILE);
        const lockStat = await lstat(lockPath);
        if (!lockStat.isFile() || lockStat.isSymbolicLink()) {
            return null;
        }
        return v.parse(checkpointLockSchema, JSON.parse(await readFile(lockPath, 'utf8')));
    } catch {
        return null;
    }
}

async function tryAcquireLockFile(slotDir: string, profile: string): Promise<boolean> {
    const lockPath = join(slotDir, CHECKPOINT_LOCK_FILE);
    const payload = `${JSON.stringify({
        pid: process.pid,
        startTime: await getOwnStartTime(),
    })}\n`;

    for (let attempt = 0; attempt < 2; attempt += 1) {
        let handle;
        try {
            handle = await open(lockPath, 'wx', 0o600);
            await handle.writeFile(payload, 'utf8');
            return true;
        } catch (error) {
            if (!isErrnoException(error) || error.code !== 'EEXIST') {
                throw error;
            }
            const existing = await readCheckpointLock(slotDir);
            if (existing && (await isRecordedProcessRunning(existing.pid, existing.startTime, profile))) {
                return false;
            }
            await rm(lockPath, { force: true }).catch(() => undefined);
        } finally {
            await handle?.close();
        }
    }
    return false;
}

export interface IResumableEngineScratchOptions {
    baseDir?: string;
    profile?: string;
    signal?: AbortSignal;
}

/**
 * Provides a persistent, private checkpoint root for a resumable desktop engine
 * job. Concurrent writers of the same identity fall back to an isolated
 * disposable scope so they never collide on checkpoint or output files.
 * Completed and explicitly canceled jobs discard their retired checkpoint directory; interrupted jobs
 * keep it for the next retry until completion or stale-sweep expiry.
 */
export async function withResumableEngineScratch<T>(
    job: Job,
    inputs: readonly string[],
    run: (scratchPath: string) => Promise<T>,
    options: IResumableEngineScratchOptions = {},
): Promise<T> {
    const baseDir = options.baseDir ?? getAppTempDir();
    const profile = options.profile ?? OWN_PROFILE;
    const rootDir = join(baseDir, ENGINE_CHECKPOINTS_DIR_NAME);
    const slotKey = await computeCheckpointSlotKey(job, inputs);
    const slotDir = join(rootDir, slotKey);
    const slotId = resolve(slotDir);

    if (activeSlots.has(slotId)) {
        return usingManagedScratchScope('engine-', baseDir, run);
    }

    activeSlots.add(slotId);
    let lockOwned = false;
    try {
        await ensurePrivateDirectory(rootDir);
        await ensurePrivateDirectory(slotDir);
        lockOwned = await tryAcquireLockFile(slotDir, profile);
    } catch (error) {
        activeSlots.delete(slotId);
        throw error;
    }

    if (!lockOwned) {
        activeSlots.delete(slotId);
        return usingManagedScratchScope('engine-', baseDir, run);
    }

    let completed = false;
    try {
        const result = await run(slotDir);
        completed = true;
        return result;
    } finally {
        if (completed || options.signal?.aborted) {
            await rm(slotDir, { recursive: true, force: true }).catch((error: unknown) => {
                logger.warn('Failed to remove completed engine checkpoint directory', {
                    slotDir,
                    errorMessage: getErrorMessage(error),
                });
            });
            // A sibling or interrupted job may still own another slot.
            await rmdir(rootDir).catch(() => undefined);
        } else {
            await rm(join(slotDir, CHECKPOINT_LOCK_FILE), { force: true }).catch(() => undefined);
            const now = new Date();
            await utimes(slotDir, now, now).catch(() => undefined);
        }
        activeSlots.delete(slotId);
    }
}

export async function sweepStaleEngineCheckpoints(
    tempDir: string,
    maxAgeMs = CHECKPOINT_STALE_MAX_AGE_MS,
    maxEntries = CHECKPOINT_SWEEP_MAX_ENTRIES,
    profile?: string,
) {
    const rootDir = join(tempDir, ENGINE_CHECKPOINTS_DIR_NAME);
    let entries: string[];
    try {
        const rootStat = await lstat(rootDir);
        if (!rootStat.isDirectory() || rootStat.isSymbolicLink()) {
            return 0;
        }
        entries = await readdir(rootDir);
    } catch {
        return 0;
    }

    const now = Date.now();
    let deletedCount = 0;
    for (const entry of entries.filter((name) => CHECKPOINT_SLOT_PATTERN.test(name)).slice(0, maxEntries)) {
        const slotDir = join(rootDir, entry);
        if (activeSlots.has(resolve(slotDir))) {
            continue;
        }
        try {
            const slotStat = await lstat(slotDir);
            if (!slotStat.isDirectory() || slotStat.isSymbolicLink()) {
                continue;
            }
            const lock = await readCheckpointLock(slotDir);
            if (lock && (await isRecordedProcessRunning(lock.pid, lock.startTime, profile))) {
                continue;
            }
            const lastTouchedAt = Math.floor(slotStat.mtimeMs);
            if (!Number.isFinite(lastTouchedAt) || now - lastTouchedAt < maxAgeMs) {
                continue;
            }
            await rm(slotDir, { recursive: true, force: true });
            deletedCount += 1;
        } catch (error) {
            logger.warn('Failed to remove stale engine checkpoint directory', {
                slotDir,
                errorMessage: getErrorMessage(error),
            });
        }
    }

    if (deletedCount > 0) {
        logger.info('Cleaned up stale engine checkpoint directories', { deletedCount });
    }
    return deletedCount;
}
