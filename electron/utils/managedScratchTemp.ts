import { AsyncLocalStorage } from 'node:async_hooks';
import { appendFile, lstat, mkdir, mkdtemp, readFile, readdir, rm, rmdir, utimes, writeFile } from 'fs/promises';
import { basename, dirname, isAbsolute, join, resolve } from 'path';
import { createLogger } from '@electron/utils/createLogger';
import { getOwnStartTime, isRecordedProcessRunning } from '@electron/utils/processIdentity';
import { fsyncDirectory, fsyncFile } from '@electron/utils/fsyncPath';
import { getErrorMessage } from '@electron/utils/error';
import { atomicReplace } from '@electron/utils/atomicReplace';
import { fileIdentitySchema, isSameFileIdentity, readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { keepOriginalBeside } from '@electron/utils/boundedPathComponent';
import { isErrnoException } from '@contracts/runtimeGuards';
import * as v from 'valibot';

const logger = createLogger('managed-scratch-temp');
export const ENGINE_CHECKPOINTS_DIR_NAME = 'engine-checkpoints';
const activeSlots = new Set<string>();
const MANAGED_SCRATCH_MARKER_FILE = '.evb-managed-scratch.json';
export const MANAGED_SCRATCH_RECORD_FILE = '.evb-scratch-record';
// The names makeSiblingTempPath gives a temporary file beside a stage or target.
const MANAGED_SCRATCH_TEMP_NAME_PATTERN = /^\.[0-9a-f]{16}\.tmp$/u;
const MANAGED_SCRATCH_PREFIXES = [
    'engine-',
    'pdfExport-',
    'pdfExport-scope-',
    'qpdfArgs-',
    'qpdfOutput-',
    'pdf-page-ops-',
    'native-command-',
    'djvu-export-',
    'djvu-image-export-',
    'djvu-tiff-export-',
    'scan-cleanup-preview-',
] as const;
const MANAGED_SCRATCH_STALE_MAX_AGE_MS = 24 * 60 * 60 * 1000;
const MANAGED_SCRATCH_SWEEP_MAX_ENTRIES = 200;

export type TManagedScratchPrefix = (typeof MANAGED_SCRATCH_PREFIXES)[number];

const managedScratchMarkerSchema = v.object({
    pid: v.pipe(v.number(), v.integer(), v.minValue(1)),
    startTime: v.optional(v.nullable(v.string())),
    prefix: v.picklist(MANAGED_SCRATCH_PREFIXES),
});

async function readManagedScratchMarker(directoryPath: string) {
    try {
        const markerPath = join(directoryPath, MANAGED_SCRATCH_MARKER_FILE);
        const markerStat = await lstat(markerPath);
        if (!markerStat.isFile() || markerStat.isSymbolicLink()) {
            return null;
        }
        return v.parse(managedScratchMarkerSchema, JSON.parse(await readFile(markerPath, 'utf8')));
    } catch {
        return null;
    }
}

export async function createManagedScratchTempDir(prefix: TManagedScratchPrefix, rootPath: string) {
    await mkdir(rootPath, { recursive: true });
    const rootStat = await lstat(rootPath);
    if (!rootStat.isDirectory() || rootStat.isSymbolicLink()) {
        throw new Error(`Managed scratch root is not a directory: ${rootPath}`);
    }
    const tempDir = await mkdtemp(join(rootPath, prefix));
    try {
        await writeFile(
            join(tempDir, MANAGED_SCRATCH_MARKER_FILE),
            `${JSON.stringify({
                pid: process.pid,
                startTime: await getOwnStartTime(),
                prefix,
            })}\n`,
            'utf8',
        );
    } catch (error) {
        await rm(tempDir, {
            force: true,
            recursive: true,
        }).catch(() => undefined);
        throw error;
    }
    return tempDir;
}

export async function removeManagedScratchTempDir(directoryPath: string, prefix: TManagedScratchPrefix, rootPath: string) {
    const resolvedDirectory = resolve(directoryPath);
    const comparable = (path: string) => (process.platform === 'win32' ? path.toLowerCase() : path);
    let directoryStat;
    try {
        directoryStat = await lstat(resolvedDirectory);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return true;
        }
        throw error;
    }
    if (
        !directoryStat.isDirectory() ||
        directoryStat.isSymbolicLink() ||
        dirname(comparable(resolvedDirectory)) !== comparable(resolve(rootPath)) ||
        !basename(resolvedDirectory).startsWith(prefix)
    ) {
        return false;
    }
    const marker = await readManagedScratchMarker(resolvedDirectory);
    if (marker?.prefix !== prefix) {
        return false;
    }
    await rm(resolvedDirectory, {
        force: true,
        recursive: true,
    });
    return true;
}

const absolutePathSchema = v.pipe(v.string(), v.check(isAbsolute));
const tempPathSchema = v.pipe(
    absolutePathSchema,
    v.check((path) => MANAGED_SCRATCH_TEMP_NAME_PATTERN.test(basename(path))),
);

// One line per record. Each entry is written before the file it names is
// created or replaced, so a crash leaves it for the next startup sweep. A null
// scratch path records nothing, which is how an export without a scratch runs.
const managedScratchRecordEntrySchema = v.variant('kind', [
    v.object({
        kind: v.picklist(['stage', 'writer']),
        path: tempPathSchema,
    }),
    v.object({
        kind: v.literal('backup'),
        path: tempPathSchema,
        target: absolutePathSchema,
        original: fileIdentitySchema,
    }),
    v.object({
        kind: v.literal('publish'),
        target: absolutePathSchema,
        published: fileIdentitySchema,
    }),
    v.object({ kind: v.literal('complete') }),
]);

type TManagedScratchRecordEntry = v.InferOutput<typeof managedScratchRecordEntrySchema>;

async function appendManagedScratchRecord(scratchPath: string | null, ...entries: TManagedScratchRecordEntry[]) {
    if (scratchPath) {
        await appendFile(
            join(scratchPath, MANAGED_SCRATCH_RECORD_FILE),
            entries.map((entry) => `${JSON.stringify(entry)}\n`).join(''),
            'utf8',
        );
    }
}

// Makes every line so far durable, so a power cut keeps them: before a batch
// creates any temporary file or replaces any file its lines name, and with the
// completion line, before a backup goes. The marker and both directory entries
// go too, since the sweep applies a record only beside its marker.
async function commitManagedScratchRecord(scratchPath: string | null) {
    if (scratchPath) {
        await fsyncFile(join(scratchPath, MANAGED_SCRATCH_RECORD_FILE));
        await fsyncFile(join(scratchPath, MANAGED_SCRATCH_MARKER_FILE)).catch((error: unknown) => {
            if (!isErrnoException(error) || error.code !== 'ENOENT') {
                throw error;
            }
        });
        await fsyncDirectory(scratchPath);
        await fsyncDirectory(dirname(scratchPath));
    }
}

// Names the temporary files a batch will create beside its targets, and commits
// the batch before any of them exists. Older records also name them 'writer'.
export async function recordManagedScratchPaths(scratchPath: string | null, paths: string[]) {
    await appendManagedScratchRecord(
        scratchPath,
        ...paths.map((path) => ({
            kind: 'stage' as const,
            path,
        })),
    );
    await commitManagedScratchRecord(scratchPath);
}

export async function recordManagedScratchBackup(scratchPath: string | null, path: string, target: string, original: IFileIdentity) {
    await appendManagedScratchRecord(scratchPath, {
        kind: 'backup',
        path,
        target,
        original,
    });
}

export async function recordManagedScratchPublish(scratchPath: string | null, target: string, published: IFileIdentity) {
    await appendManagedScratchRecord(scratchPath, {
        kind: 'publish',
        target,
        published,
    });
}

export async function recordManagedScratchComplete(scratchPath: string | null) {
    await appendManagedScratchRecord(scratchPath, { kind: 'complete' });
    await commitManagedScratchRecord(scratchPath);
}

function parseManagedScratchRecordLine(line: string) {
    try {
        return v.parse(managedScratchRecordEntrySchema, JSON.parse(line));
    } catch {
        return null;
    }
}

// Settles one target that an export published, or was about to publish, and
// returns where its original is kept when it stays beside the target. A backup
// goes back over a target the export replaced, or over a missing target. A
// backup whose target still has its original is only a copy and is discarded.
// A target the export made new is removed. A target someone else changed is
// left alone. The in-process rollback and the startup recovery both settle
// through here, so a replay after either finds nothing left to do.
export async function settlePublishedTarget(
    target: string,
    backupPath: string | null,
    original: IFileIdentity | null,
    published: IFileIdentity | null,
): Promise<string | null> {
    const current = await readFileIdentity(target);
    // Only a file that still has the identity the export published is the export's.
    // Null means nothing was published, so an edited target is never overwritten.
    const owned = isSameFileIdentity(current, published);
    if (backupPath === null) {
        if (owned) {
            await rm(target, { force: true });
        }
        return null;
    }
    const backup = await readFileIdentity(backupPath);
    if (backup === null) {
        // No copy was made, or it already went back: a target is replaced only
        // after its backup exists, so only the export's own file still needs it.
        if (owned) {
            throw new Error(`Backup is missing: ${backupPath}`);
        }
        return null;
    }
    if (current === null || owned) {
        await atomicReplace(backupPath, target);
        return null;
    }
    if (isSameFileIdentity(current, original)) {
        await rm(backupPath, { force: true });
        return null;
    }
    // A target someone changed after the export keeps that change; its original is kept beside it.
    const keptPath = await keepOriginalBeside(backupPath, target);
    logger.warn('Kept the original because the file changed after export', { target, keptPath });
    return keptPath;
}

// Applies a record and returns whether it is settled: absent, or applied in
// full. Only complete lines count, since a crash can cut the last append short;
// any other unreadable line keeps the whole record untouched, so a backup is
// never mistaken for a new target. Stages and writer temporaries are removed. A
// completed export keeps its published files and loses its backups. An
// unfinished export is rolled back: each replaced target gets its original
// back, and each new target is removed. A record stays when an action fails.
async function applyManagedScratchRecord(scratchPath: string) {
    const recordPath = join(scratchPath, MANAGED_SCRATCH_RECORD_FILE);
    let text: string;
    try {
        text = await readFile(recordPath, 'utf8');
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return true;
        }
        logger.warn('Keeping managed scratch record', { recordPath, errorMessage: getErrorMessage(error) });
        return false;
    }
    const entries = text.split('\n').slice(0, -1).map(parseManagedScratchRecordLine);
    if (!entries.every((entry) => entry !== null)) {
        logger.warn('Keeping the entire managed scratch record because a line is unreadable', { recordPath });
        return false;
    }
    const complete = entries.some((entry) => entry.kind === 'complete');
    const publishes = new Map<string, Extract<TManagedScratchRecordEntry, { kind: 'publish' }>>();
    const backedUp = new Set<string>();
    for (const entry of entries) {
        if (entry.kind === 'publish') {
            publishes.set(entry.target, entry);
        }
        if (entry.kind === 'backup') {
            backedUp.add(entry.target);
        }
    }
    let settled = true;
    const attempt = async (path: string, action: () => Promise<unknown>) => {
        try {
            await action();
        } catch (error) {
            settled = false;
            logger.warn('Failed to recover file from managed scratch record', { path, errorMessage: getErrorMessage(error) });
        }
    };
    for (const entry of entries) {
        if (entry.kind === 'stage' || entry.kind === 'writer') {
            // rm removes the entry itself, never a symlink's target, and fails on a directory.
            await attempt(entry.path, () => rm(entry.path, { force: true }));
        } else if (entry.kind === 'backup') {
            await attempt(entry.path, () =>
                complete
                    ? rm(entry.path, { force: true })
                    : settlePublishedTarget(entry.target, entry.path, entry.original, publishes.get(entry.target)?.published ?? null),
            );
        } else if (entry.kind === 'publish' && !complete && !backedUp.has(entry.target)) {
            await attempt(entry.target, () => settlePublishedTarget(entry.target, null, null, entry.published));
        }
    }
    if (settled) {
        await attempt(recordPath, () => rm(recordPath, { force: true }));
    }
    return settled;
}

interface IManagedScratchScopeContext {
    readonly pendingProofs: Set<Promise<boolean>>;
    readonly childCleanups: Set<Promise<void>>;
    readonly parent: IManagedScratchScopeContext | undefined;
    settled: boolean;
    unprovable: boolean;
    provenProofCount: number;
}

const managedScratchScopeStorage = new AsyncLocalStorage<IManagedScratchScopeContext>();

function recordProofInManagedScratchScope(scope: IManagedScratchScopeContext | undefined, proof: Promise<boolean>): void {
    let current = scope;
    while (current !== undefined) {
        const targetScope = current;
        if (!targetScope.pendingProofs.has(proof)) {
            targetScope.pendingProofs.add(proof);
            void proof.then(
                (proven) => {
                    if (!proven) {
                        targetScope.unprovable = true;
                        targetScope.pendingProofs.delete(proof);
                    } else if (!targetScope.settled) {
                        targetScope.provenProofCount += 1;
                        targetScope.pendingProofs.delete(proof);
                    }
                },
                () => {
                    targetScope.unprovable = true;
                    targetScope.pendingProofs.delete(proof);
                },
            );
        }
        current = targetScope.parent;
    }
}

/**
 * Registers a worker or child-process termination proof with the active
 * `usingManagedScratchScope` (and any enclosing parent scopes) so scratch
 * retained on unproven termination is removed once every registered proof
 * resolves to `true`.
 */
export function recordManagedScratchTerminationProof(proof: Promise<boolean>): void {
    recordProofInManagedScratchScope(managedScratchScopeStorage.getStore(), proof);
}

/**
 * Captures a termination-proof sink bound to the current `usingManagedScratchScope`
 * (if any) so proofs emitted later from external IPC abort handlers, timers, or
 * worker event callbacks still register with the owning scratch scope.
 */
export function captureManagedScratchTerminationProofSink(): ((proof: Promise<boolean>) => void) | undefined {
    const scope = managedScratchScopeStorage.getStore();
    if (scope === undefined) {
        return undefined;
    }
    return (proof: Promise<boolean>) => recordProofInManagedScratchScope(scope, proof);
}

async function finalizeManagedScratchDir(scratchPath: string): Promise<string | undefined> {
    if (!(await applyManagedScratchRecord(scratchPath))) {
        return 'its record is not settled';
    }
    return rm(scratchPath, {
        force: true,
        recursive: true,
    }).then(
        () => undefined,
        (error: unknown) => `removal failed: ${getErrorMessage(error)}`,
    );
}

/**
 * Runs `run` in a fresh managed scratch directory and removes it afterwards,
 * unless `run` failed while a native child or worker it started may still be
 * alive: the child may still read or write there, so removal is deferred until
 * all registered termination proofs confirm exit (or left for the stale sweep
 * if no proof was registered or exit cannot be proven). Otherwise its record is
 * applied first, and a record that is not settled keeps the directory, so the
 * next start can still recover the originals it names. A failed removal also
 * leaves it to the sweep instead of replacing the outcome of `run`.
 */
export async function usingManagedScratchScope<T>(
    prefix: TManagedScratchPrefix,
    rootPath: string,
    run: (scratchPath: string) => Promise<T>,
): Promise<T> {
    const scratchPath = await createManagedScratchTempDir(prefix, rootPath);
    const scope: IManagedScratchScopeContext = {
        pendingProofs: new Set(),
        childCleanups: new Set(),
        parent: managedScratchScopeStorage.getStore(),
        settled: false,
        unprovable: false,
        provenProofCount: 0,
    };
    let unprovenTermination: string | undefined;
    try {
        return await managedScratchScopeStorage.run(scope, () => run(scratchPath));
    } catch (error) {
        unprovenTermination = getUnprovenNativeTerminationDetail(error);
        throw error;
    } finally {
        scope.settled = true;
        if (unprovenTermination !== undefined) {
            const pendingProofs = [...scope.pendingProofs];
            const childCleanups = [...scope.childCleanups];
            if (!scope.unprovable && pendingProofs.length === 0 && scope.provenProofCount > 0) {
                if (childCleanups.length > 0) {
                    await Promise.allSettled(childCleanups);
                }
                const keepReason = await finalizeManagedScratchDir(scratchPath);
                if (keepReason !== undefined) {
                    logger.warn('Keeping managed scratch for the stale sweep', { scratchPath, reason: keepReason });
                }
            } else if (!scope.unprovable && pendingProofs.length > 0) {
                logger.warn('Deferring managed scratch removal until termination proof settles', {
                    scratchPath,
                    reason: unprovenTermination,
                });
                const deferredCleanup = (async () => {
                    const settledProofs = await Promise.allSettled(pendingProofs);
                    await Promise.allSettled(childCleanups);
                    const allProven =
                        !scope.unprovable && settledProofs.every((result) => result.status === 'fulfilled' && result.value === true);
                    if (!allProven) {
                        logger.warn('Keeping managed scratch for the stale sweep because termination proof did not confirm exit', {
                            scratchPath,
                        });
                        return;
                    }
                    const deferredKeepReason = await finalizeManagedScratchDir(scratchPath);
                    if (deferredKeepReason !== undefined) {
                        logger.warn('Keeping managed scratch for the stale sweep', { scratchPath, reason: deferredKeepReason });
                    }
                })();
                if (scope.parent !== undefined) {
                    scope.parent.childCleanups.add(deferredCleanup);
                }
                void deferredCleanup;
            } else {
                logger.warn('Keeping managed scratch for the stale sweep', { scratchPath, reason: unprovenTermination });
            }
        } else {
            const keepReason = await finalizeManagedScratchDir(scratchPath);
            if (keepReason !== undefined) {
                logger.warn('Keeping managed scratch for the stale sweep', { scratchPath, reason: keepReason });
            }
        }
    }
}

// The main process owns this profile. Simultaneous jobs with the same inputs
// and options must not share an output or overwrite each other's checkpoints.
export async function usingEngineCheckpoint<T>(
    tempDir: string,
    key: string,
    run: (scratchPath: string) => Promise<T>,
    signal?: AbortSignal,
): Promise<T> {
    const root = resolve(tempDir, ENGINE_CHECKPOINTS_DIR_NAME);
    const slot = join(root, key);
    if (activeSlots.has(slot)) {
        return usingManagedScratchScope('engine-', tempDir, run);
    }

    activeSlots.add(slot);
    try {
        for (const directory of [root, slot]) {
            await mkdir(directory, { recursive: true, mode: 0o700 });
            if (!(await lstat(directory)).isDirectory()) {
                throw new Error(`Engine checkpoint path is not a private directory: ${directory}`);
            }
        }
        // Refresh the slot and namespace root on entry (and on interruption) so a
        // retried job survives an abrupt host exit and a young checkpoint survives
        // another profile's startup sweep.
        const refreshTimestamps = async () => {
            const now = new Date();
            await Promise.all([utimes(slot, now, now).catch(() => undefined), utimes(tempDir, now, now).catch(() => undefined)]);
        };
        await refreshTimestamps();

        let completed = false;
        try {
            const result = await run(slot);
            completed = true;
            return result;
        } finally {
            if (completed || signal?.aborted) {
                await rm(slot, { recursive: true, force: true }).catch((error: unknown) => {
                    logger.warn('Failed to remove completed engine checkpoint directory', { slot, errorMessage: getErrorMessage(error) });
                });
                await rmdir(root).catch(() => undefined);
            } else {
                // Leave interrupted jobs available for a retry.
                await refreshTimestamps();
            }
        }
    } finally {
        activeSlots.delete(slot);
    }
}

export async function sweepStaleManagedScratchTempDirs(
    tempDir: string,
    maxAgeMs = MANAGED_SCRATCH_STALE_MAX_AGE_MS,
    maxEntries = MANAGED_SCRATCH_SWEEP_MAX_ENTRIES,
    profile?: string,
) {
    const now = Date.now();
    let deletedCount = 0;

    let entries: string[] = [];
    try {
        entries = await readdir(tempDir);
    } catch {
        return 0;
    }

    const root = resolve(tempDir, ENGINE_CHECKPOINTS_DIR_NAME);
    const candidates = entries
        .filter(
            (entry) =>
                entry !== ENGINE_CHECKPOINTS_DIR_NAME &&
                !entry.startsWith('native-command-') &&
                MANAGED_SCRATCH_PREFIXES.some((prefix) => entry.startsWith(prefix)),
        )
        .slice(0, maxEntries)
        .map((entry) => join(tempDir, entry));
    if (entries.includes(ENGINE_CHECKPOINTS_DIR_NAME) && (await lstat(root).catch(() => null))?.isDirectory()) {
        const slots = (await readdir(root).catch(() => [])).filter((name) => /^[0-9a-f]{64}$/u.test(name));
        candidates.push(...slots.slice(0, maxEntries).map((name) => join(root, name)));
    }

    for (const scratchPath of candidates) {
        try {
            const scratchStat = await lstat(scratchPath);
            if (!scratchStat.isDirectory() || activeSlots.has(scratchPath)) {
                continue;
            }
            const checkpoint = dirname(scratchPath) === root;
            if (!checkpoint) {
                const marker = await readManagedScratchMarker(scratchPath);
                if (
                    !marker ||
                    !basename(scratchPath).startsWith(marker.prefix) ||
                    (await isRecordedProcessRunning(marker.pid, marker.startTime, profile))
                ) {
                    continue;
                }
                // An unsettled record keeps its scratch whatever its age.
                if (!(await applyManagedScratchRecord(scratchPath))) {
                    continue;
                }
            }

            // Date.now() has integer-millisecond precision, while filesystem
            // timestamps can retain a fractional millisecond. Compare both
            // clocks at the same precision so a zero-age sweep does not treat
            // a same-millisecond directory timestamp as slightly in the future.
            const lastTouchedAt = Math.floor(checkpoint ? scratchStat.mtimeMs : Math.max(scratchStat.mtimeMs, scratchStat.ctimeMs));
            if (!Number.isFinite(lastTouchedAt) || now - lastTouchedAt < maxAgeMs) {
                continue;
            }

            // A retry may arrive while startup cleanup is removing an expired slot.
            if (checkpoint) {
                activeSlots.add(scratchPath);
            }
            await rm(scratchPath, { force: true, recursive: true }).finally(() => activeSlots.delete(scratchPath));
            deletedCount += 1;
        } catch (error) {
            logger.warn('Failed to remove stale managed scratch directory', { scratchPath, errorMessage: getErrorMessage(error) });
        }
    }

    if (deletedCount > 0) {
        logger.info('Cleaned up stale managed scratch directories', { deletedCount });
    }

    return deletedCount;
}
