import {randomBytes} from 'node:crypto';
import {chmod, lstat, open, readdir, realpath, rename, rm, unlink, type FileHandle} from 'node:fs/promises';
import {join, resolve} from 'node:path';
import {
    replayScanCleanupPublicationJournal,
    SCAN_CLEANUP_PUBLICATION_JOURNAL_SUFFIX,
} from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';
import {
    SCAN_CLEANUP_PID_ROOT_PREFIX,
    SCAN_CLEANUP_RUN_PREFIX,
    SCAN_CLEANUP_SCRATCH_PREFIX,
    sweepStaleScanCleanupScratchDirs,
    type IScanCleanupScratchSweepOptions,
} from '@evb/scan-cleanup/core/scratchCleanup';

const PUBLICATION_JOURNAL_VERSION = 1;
const ATOMIC_TEMP_ATTEMPTS = 64;
const COPY_CHUNK_BYTES = 1024 * 1024;

interface IPublicationJournalEntry {
    original: string;
    backup: string | null;
    remove: boolean;
}

interface IPublicationJournal {
    version: number;
    manifestPath: string;
    committed: boolean;
    entries: IPublicationJournalEntry[];
}

interface IFileSnapshot {
    original: string;
    backup: string;
    mode: number;
}

interface IStagedFileBackup {
    original: string;
    backup: string;
    mode: number;
}

export interface IStagedDestinationFile {
    stagedPath: string;
    destinationPath: string;
}

export type TBeforeDestinationRenameHook = (destinationPath: string, renameIndex: number) => void | Promise<void>;

let tempCounter = 0;
let beforeDestinationRenameHookForTests: TBeforeDestinationRenameHook | null = null;

export function setBeforeDestinationRenameHookForTests(hook: TBeforeDestinationRenameHook | null): void {
    beforeDestinationRenameHookForTests = hook;
}

export function getScanCleanupPublicationJournalPath(manifestPath: string): string {
    return `${manifestPath}${SCAN_CLEANUP_PUBLICATION_JOURNAL_SUFFIX}`;
}

function isNotFound(error: unknown): error is NodeJS.ErrnoException {
    return error instanceof Error && (error as NodeJS.ErrnoException).code === 'ENOENT';
}

function isAlreadyExists(error: unknown): error is NodeJS.ErrnoException {
    return error instanceof Error && (error as NodeJS.ErrnoException).code === 'EEXIST';
}

function formatError(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
}

function nextNonce(): string {
    tempCounter = (tempCounter + 1) >>> 0;
    return `${String(process.pid)}-${String(tempCounter)}-${randomBytes(8).toString('hex')}`;
}

async function openRandomizedTemporary(basePath: string, suffixPrefix: string): Promise<{handle: FileHandle; path: string}> {
    for (let attempt = 0; attempt < ATOMIC_TEMP_ATTEMPTS; attempt += 1) {
        const candidatePath = `${basePath}${suffixPrefix}${nextNonce()}`;
        try {
            const handle = await open(candidatePath, 'wx', 0o600);
            return {handle, path: candidatePath};
        } catch (error) {
            if (isAlreadyExists(error)) {
                continue;
            }
            throw error;
        }
    }
    throw new Error(`Unable to reserve randomized publication temporary after ${String(ATOMIC_TEMP_ATTEMPTS)} attempts`);
}

async function writeAllHandle(handle: FileHandle, bytes: Uint8Array): Promise<void> {
    let offset = 0;
    while (offset < bytes.byteLength) {
        const {bytesWritten} = await handle.write(bytes, offset, bytes.byteLength - offset);
        if (bytesWritten <= 0) {
            throw new Error('Short write while writing scan-cleanup publication artifact');
        }
        offset += bytesWritten;
    }
}

async function writeBytesAtomic(targetPath: string, bytes: Uint8Array): Promise<void> {
    const {handle, path: tempPath} = await openRandomizedTemporary(targetPath, '.evb-tmp-');
    try {
        await writeAllHandle(handle, bytes);
        await handle.sync();
    } catch (error) {
        await handle.close().catch(() => undefined);
        await unlink(tempPath).catch(() => undefined);
        throw error;
    }
    try {
        await handle.close();
        await rename(tempPath, targetPath);
    } catch (error) {
        await unlink(tempPath).catch(() => undefined);
        throw error;
    }
}

async function writePublicationJournal(
    journalPath: string,
    manifestPath: string,
    committed: boolean,
    entries: readonly IPublicationJournalEntry[],
): Promise<void> {
    const journal: IPublicationJournal = {
        version: PUBLICATION_JOURNAL_VERSION,
        manifestPath,
        committed,
        entries: [...entries],
    };
    const bytes = Buffer.from(JSON.stringify(journal), 'utf8');
    await writeBytesAtomic(journalPath, bytes);
}

async function removePublicationJournal(journalPath: string): Promise<void> {
    try {
        await unlink(journalPath);
    } catch (error) {
        if (!isNotFound(error)) {
            throw error;
        }
    }
}

async function takeFileSnapshot(originalPath: string): Promise<IFileSnapshot> {
    const sourceHandle = await open(originalPath, 'r');
    let backupPath: string | null = null;
    let backupHandle: FileHandle | null = null;
    try {
        const stats = await sourceHandle.stat();
        if (!stats.isFile()) {
            throw new Error(`cannot snapshot non-regular destination ${originalPath}`);
        }
        const reserved = await openRandomizedTemporary(originalPath, '.evb-tmp-');
        backupHandle = reserved.handle;
        backupPath = reserved.path;
        const buffer = Buffer.allocUnsafe(COPY_CHUNK_BYTES);
        for (;;) {
            const {bytesRead} = await sourceHandle.read(buffer, 0, buffer.byteLength, null);
            if (bytesRead <= 0) {
                break;
            }
            await writeAllHandle(backupHandle, buffer.subarray(0, bytesRead));
        }
        await backupHandle.sync();
        await backupHandle.close();
        backupHandle = null;
        await sourceHandle.close();
        return {
            original: originalPath,
            backup: backupPath,
            mode: stats.mode,
        };
    } catch (error) {
        await backupHandle?.close().catch(() => undefined);
        await sourceHandle.close().catch(() => undefined);
        if (backupPath !== null) {
            await unlink(backupPath).catch(() => undefined);
        }
        throw error;
    }
}

async function restoreStagedBackup(backup: IStagedFileBackup): Promise<void> {
    try {
        const originalStats = await lstat(backup.original);
        if (originalStats.isDirectory()) {
            throw new Error(`cannot restore ${backup.original} over a directory`);
        }
        await unlink(backup.original);
    } catch (error) {
        if (!isNotFound(error)) {
            throw error;
        }
    }
    await rename(backup.backup, backup.original);
    await chmod(backup.original, backup.mode).catch(() => undefined);
}

/**
 * Owns host scratch staging and journaled atomic publication for one
 * scan-cleanup manifest execution, matching
 * `native/scan-cleanup/src/adapters/manifest_publication.rs` so
 * `replayScanCleanupPublicationJournal` recovers both Wasm-host and
 * native-CLI journals identically.
 */
export class ScanCleanupEnginePublicationTransaction {
    private readonly destinations: string[];
    private readonly backups: IStagedFileBackup[] = [];
    private readonly journalPath: string;
    private readonly manifestPath: string;
    private readonly journalEntries: IPublicationJournalEntry[] = [];
    private readonly activeStagedPaths = new Set<string>();
    private renameCounter = 0;
    private settled = false;

    private constructor(manifestPath: string, destinations: string[]) {
        this.manifestPath = manifestPath;
        this.destinations = destinations;
        this.journalPath = getScanCleanupPublicationJournalPath(manifestPath);
    }

    static async begin(manifestPath: string, destinations: readonly string[]): Promise<ScanCleanupEnginePublicationTransaction> {
        const transaction = new ScanCleanupEnginePublicationTransaction(manifestPath, [...destinations]);
        try {
            await lstat(transaction.journalPath);
            throw new Error(`publication recovery journal already exists: ${transaction.journalPath}`);
        } catch (error) {
            if (!isNotFound(error)) {
                if (error instanceof Error && error.message.startsWith('publication recovery journal already exists:')) {
                    throw error;
                }
                throw new Error(`unable to inspect publication recovery journal ${transaction.journalPath}: ${formatError(error)}`);
            }
        }

        const snapshots: IFileSnapshot[] = [];
        const cleanupSnapshots = async () => {
            while (snapshots.length > 0) {
                const snapshot = snapshots.pop()!;
                await unlink(snapshot.backup).catch(() => undefined);
            }
        };

        try {
            for (const destPath of transaction.destinations) {
                let stats;
                try {
                    stats = await lstat(destPath);
                } catch (error) {
                    if (isNotFound(error)) {
                        transaction.journalEntries.push({
                            original: destPath,
                            backup: null,
                            remove: true,
                        });
                        continue;
                    }
                    throw new Error(`Unable to inspect output destination ${destPath}: ${formatError(error)}`);
                }
                if (stats.isFile()) {
                    const snapshot = await takeFileSnapshot(destPath);
                    transaction.journalEntries.push({
                        original: destPath,
                        backup: snapshot.backup,
                        remove: false,
                    });
                    snapshots.push(snapshot);
                } else if (stats.isDirectory()) {
                    continue;
                } else {
                    throw new Error(`Output destination is not a regular file or directory: ${destPath}`);
                }
            }

            await writePublicationJournal(transaction.journalPath, transaction.manifestPath, false, transaction.journalEntries);

            while (snapshots.length > 0) {
                const snapshot = snapshots.shift()!;
                try {
                    await unlink(snapshot.original);
                    transaction.backups.push({
                        original: snapshot.original,
                        backup: snapshot.backup,
                        mode: snapshot.mode,
                    });
                } catch (error) {
                    await unlink(snapshot.backup).catch(() => undefined);
                    throw new Error(`Unable to snapshot existing output destination ${snapshot.original}: ${formatError(error)}`);
                }
            }
            return transaction;
        } catch (error) {
            await cleanupSnapshots();
            const reason = formatError(error);
            const restoreError = await transaction.restoreBackups().catch((err: unknown) => formatError(err));
            if (typeof restoreError === 'string') {
                throw new Error(`${reason}; restoring prior snapshots was incomplete: ${restoreError}`);
            }
            try {
                await removePublicationJournal(transaction.journalPath);
            } catch (journalError) {
                throw new Error(`${reason}; removing publication recovery journal was incomplete: ${formatError(journalError)}`);
            }
            throw new Error(reason);
        }
    }

    /** Allocates a unique sibling staging path for a destination file. */
    allocateStagedPath(destinationPath: string): string {
        const stagedPath = `${destinationPath}.evb-stage-${nextNonce()}`;
        this.activeStagedPaths.add(stagedPath);
        return stagedPath;
    }

    /** Writes a UTF-8 JSON file into a private exclusive sibling staging path. */
    async stageJsonFile(destinationPath: string, content: string): Promise<IStagedDestinationFile> {
        const {handle, path: stagedPath} = await openRandomizedTemporary(destinationPath, '.evb-stage-');
        this.activeStagedPaths.add(stagedPath);
        try {
            await writeAllHandle(handle, Buffer.from(content, 'utf8'));
            await handle.close();
            return {stagedPath, destinationPath};
        } catch (error) {
            await handle.close().catch(() => undefined);
            this.activeStagedPaths.delete(stagedPath);
            await unlink(stagedPath).catch(() => undefined);
            throw error;
        }
    }

    /**
     * Commits one page's staged sibling files to their final destinations.
     * Uncommitted staged siblings are unlinked if any rename fails; the
     * enclosing manifest transaction rollback handles already-renamed files.
     */
    async commitPageFiles(files: readonly IStagedDestinationFile[]): Promise<void> {
        const remaining = [...files];
        try {
            for (let index = 0; index < files.length; index += 1) {
                const file = files[index]!;
                if (beforeDestinationRenameHookForTests !== null) {
                    await beforeDestinationRenameHookForTests(file.destinationPath, this.renameCounter);
                }
                this.renameCounter += 1;
                await rename(file.stagedPath, file.destinationPath);
                this.activeStagedPaths.delete(file.stagedPath);
                remaining.shift();
            }
        } catch (error) {
            await this.discardStagedPaths(remaining.map((file) => file.stagedPath));
            throw error;
        }
    }

    async discardStagedPaths(stagedPaths: readonly string[]): Promise<void> {
        for (const stagedPath of stagedPaths) {
            this.activeStagedPaths.delete(stagedPath);
            await rm(stagedPath, {force: true}).catch(() => undefined);
        }
    }

    async discardAllStagedPaths(): Promise<void> {
        const paths = [...this.activeStagedPaths];
        this.activeStagedPaths.clear();
        for (const stagedPath of paths) {
            await rm(stagedPath, {force: true}).catch(() => undefined);
        }
    }

    async commit(): Promise<void> {
        if (this.settled) {
            return;
        }
        this.settled = true;
        await this.discardAllStagedPaths();
        try {
            await writePublicationJournal(this.journalPath, this.manifestPath, true, this.journalEntries);
        } catch (error) {
            const commitError = formatError(error);
            this.settled = false;
            try {
                await this.rollback();
            } catch (rollbackError) {
                throw new Error(
                    `marking publication recovery journal committed failed: ${commitError}; rollback was incomplete: ${formatError(rollbackError)}`,
                );
            }
            throw new Error(`marking publication recovery journal committed failed: ${commitError}`);
        }
        const failures: string[] = [];
        while (this.backups.length > 0) {
            const backup = this.backups.shift()!;
            try {
                await unlink(backup.backup);
            } catch (error) {
                if (!isNotFound(error)) {
                    failures.push(`${backup.original}: ${formatError(error)}`);
                }
            }
        }
        if (failures.length > 0) {
            throw new Error(failures.join('; '));
        }
        try {
            await removePublicationJournal(this.journalPath);
        } catch (error) {
            throw new Error(`removing publication recovery journal failed: ${formatError(error)}`);
        }
    }

    async rollback(): Promise<void> {
        if (this.settled) {
            return;
        }
        this.settled = true;
        await this.discardAllStagedPaths();
        const backedUp = new Set(this.backups.map((backup) => backup.original));
        const failures: string[] = [];
        for (const destPath of this.destinations) {
            if (backedUp.has(destPath)) {
                continue;
            }
            let stats;
            try {
                stats = await lstat(destPath);
            } catch (error) {
                if (!isNotFound(error)) {
                    failures.push(`${destPath}: ${formatError(error)}`);
                }
                continue;
            }
            if (stats.isDirectory()) {
                continue;
            }
            try {
                await unlink(destPath);
            } catch (error) {
                if (!isNotFound(error)) {
                    failures.push(`${destPath}: ${formatError(error)}`);
                }
            }
        }
        try {
            await this.restoreBackups();
        } catch (error) {
            failures.push(formatError(error));
        }
        if (failures.length === 0) {
            try {
                await removePublicationJournal(this.journalPath);
            } catch (error) {
                failures.push(`removing publication recovery journal failed: ${formatError(error)}`);
            }
        }
        if (failures.length > 0) {
            throw new Error(failures.join('; '));
        }
    }

    private async restoreBackups(): Promise<void> {
        const failures: string[] = [];
        while (this.backups.length > 0) {
            const backup = this.backups.pop()!;
            try {
                await restoreStagedBackup(backup);
            } catch (error) {
                failures.push(`${backup.original}: ${formatError(error)}`);
            }
        }
        if (failures.length > 0) {
            throw new Error(failures.join('; '));
        }
    }
}

const MAX_JOURNAL_DISCOVERY_DEPTH = 16;

async function collectPublicationJournalPaths(rootDir: string, depth: number, results: string[]): Promise<void> {
    if (depth > MAX_JOURNAL_DISCOVERY_DEPTH) {
        return;
    }
    let rootStats;
    try {
        rootStats = await lstat(rootDir);
    } catch (error) {
        if (isNotFound(error)) {
            return;
        }
        throw error;
    }
    if (rootStats.isSymbolicLink() || !rootStats.isDirectory()) {
        return;
    }
    let entries;
    try {
        entries = await readdir(rootDir, {withFileTypes: true});
    } catch (error) {
        if (isNotFound(error)) {
            return;
        }
        throw error;
    }
    for (const entry of entries) {
        if (entry.isSymbolicLink()) {
            continue;
        }
        const childPath = join(rootDir, entry.name);
        if (entry.isDirectory()) {
            await collectPublicationJournalPaths(childPath, depth + 1, results);
        } else if (entry.isFile() && entry.name.endsWith(SCAN_CLEANUP_PUBLICATION_JOURNAL_SUFFIX)) {
            results.push(childPath);
        }
    }
}

const inFlightJournalDirRecoveries = new Map<string, Promise<number>>();
const inFlightScratchRootSweeps = new Map<string, Promise<{recoveredJournals: number; removedDirs: number}>>();

async function resolveCanonicalRecoveryKey(targetPath: string): Promise<string> {
    try {
        return await realpath(targetPath);
    } catch {
        return resolve(targetPath);
    }
}

/**
 * Discovers and replays every surviving scan-cleanup publication recovery
 * journal inside `rootDir` (without following symlinks). Throws if any journal
 * could not be replayed so the caller retains backups instead of deleting the
 * directory. Concurrent calls for the same directory share one in-flight pass.
 */
export async function recoverScanCleanupPublicationJournalsInDir(
    rootDir: string,
    options: {log?: (level: 'debug' | 'warn', message: string) => void} = {},
): Promise<number> {
    const key = await resolveCanonicalRecoveryKey(rootDir);
    const existing = inFlightJournalDirRecoveries.get(key);
    if (existing !== undefined) {
        return existing;
    }
    const recoveryPromise = recoverScanCleanupPublicationJournalsInDirInternal(rootDir, options).finally(() => {
        if (inFlightJournalDirRecoveries.get(key) === recoveryPromise) {
            inFlightJournalDirRecoveries.delete(key);
        }
    });
    inFlightJournalDirRecoveries.set(key, recoveryPromise);
    return recoveryPromise;
}

async function recoverScanCleanupPublicationJournalsInDirInternal(
    rootDir: string,
    options: {log?: (level: 'debug' | 'warn', message: string) => void} = {},
): Promise<number> {
    const log = options.log ?? (() => undefined);
    const journalPaths: string[] = [];
    await collectPublicationJournalPaths(rootDir, 0, journalPaths);
    let recoveredCount = 0;
    const failures: string[] = [];
    for (const journalPath of journalPaths) {
        const manifestPath = journalPath.slice(0, -SCAN_CLEANUP_PUBLICATION_JOURNAL_SUFFIX.length);
        try {
            if (await replayScanCleanupPublicationJournal(manifestPath)) {
                recoveredCount += 1;
                log('warn', `Recovered abandoned scan-cleanup publication journal "${journalPath}"`);
            }
        } catch (error) {
            failures.push(`${journalPath}: ${formatError(error)}`);
        }
    }
    if (failures.length > 0) {
        throw new Error(`Unable to replay scan-cleanup publication journal(s): ${failures.join('; ')}`);
    }
    return recoveredCount;
}

function defaultIsProcessAlive(pid: number): boolean {
    try {
        process.kill(pid, 0);
        return true;
    } catch (error) {
        return (error as NodeJS.ErrnoException).code === 'EPERM';
    }
}

function ownerPidOfScratchEntry(name: string): number | null {
    if (name.startsWith(SCAN_CLEANUP_PID_ROOT_PREFIX)) {
        const match = /-(\d+)$/u.exec(name);
        return match ? Number.parseInt(match[1]!, 10) : null;
    }
    if (name.startsWith(SCAN_CLEANUP_RUN_PREFIX)) {
        const match = /^scan-cleanup-run-(\d+)-/u.exec(name);
        return match ? Number.parseInt(match[1]!, 10) : null;
    }
    return null;
}

/**
 * Production startup/abandoned-scratch recovery for scan-cleanup run scratch
 * directories:
 * 1. Immediately discovers and replays surviving publication recovery journals
 *    in every dead-owner `scan-cleanup-*` directory under `parentPath` (without
 *    waiting for the 24-hour stale window), restoring backups and removing
 *    half-committed newly created outputs.
 * 2. Sweeps stale scratch directories only AFTER verifying/replaying any
 *    remaining publication journals inside each directory; a directory whose
 *    journal fails to replay is retained so backups are never lost.
 *
 * Concurrent callers across startup, bindings, and first conversion share one
 * in-flight promise per canonical scratch root so two sweeps never race on the
 * same journal or backup file.
 */
export async function recoverAndSweepAbandonedScanCleanupScratchDirs(
    parentPath: string,
    options: IScanCleanupScratchSweepOptions = {},
): Promise<{recoveredJournals: number; removedDirs: number}> {
    const key = await resolveCanonicalRecoveryKey(parentPath);
    const existing = inFlightScratchRootSweeps.get(key);
    if (existing !== undefined) {
        return existing;
    }
    const sweepPromise = recoverAndSweepAbandonedScanCleanupScratchDirsInternal(parentPath, options).finally(() => {
        if (inFlightScratchRootSweeps.get(key) === sweepPromise) {
            inFlightScratchRootSweeps.delete(key);
        }
    });
    inFlightScratchRootSweeps.set(key, sweepPromise);
    return sweepPromise;
}

async function recoverAndSweepAbandonedScanCleanupScratchDirsInternal(
    parentPath: string,
    options: IScanCleanupScratchSweepOptions = {},
): Promise<{recoveredJournals: number; removedDirs: number}> {
    const log = options.log ?? (() => undefined);
    const isProcessAlive = options.isProcessAlive ?? defaultIsProcessAlive;
    let recoveredJournals = 0;
    const failedRecoveryPaths = new Set<string>();

    let entries;
    try {
        entries = await readdir(parentPath, {withFileTypes: true});
    } catch (error) {
        if (!isNotFound(error)) {
            log('warn', `Could not scan scan-cleanup scratch parent "${parentPath}" for publication recovery: ${formatError(error)}`);
        }
        return {recoveredJournals: 0, removedDirs: 0};
    }

    for (const entry of entries) {
        if (!entry.name.startsWith(SCAN_CLEANUP_SCRATCH_PREFIX) || entry.isSymbolicLink() || !entry.isDirectory()) {
            continue;
        }
        const ownerPid = ownerPidOfScratchEntry(entry.name);
        if (ownerPid !== null && isProcessAlive(ownerPid)) {
            continue;
        }
        const scratchPath = join(parentPath, entry.name);
        try {
            recoveredJournals += await recoverScanCleanupPublicationJournalsInDir(scratchPath, {log});
        } catch (error) {
            failedRecoveryPaths.add(scratchPath);
            log(
                'warn',
                `Retaining abandoned scan-cleanup scratch directory "${scratchPath}" after journal recovery failure: ${formatError(error)}`,
            );
        }
    }

    const removedDirs = await sweepStaleScanCleanupScratchDirs(parentPath, {
        ...options,
        beforeRemove: async (scratchPath) => {
            if (failedRecoveryPaths.has(scratchPath)) {
                throw new Error(`Publication journal recovery previously failed for ${scratchPath}`);
            }
            recoveredJournals += await recoverScanCleanupPublicationJournalsInDir(scratchPath, {log});
            if (options.beforeRemove !== undefined) {
                await options.beforeRemove(scratchPath);
            }
        },
    });

    return {
        recoveredJournals,
        removedDirs,
    };
}
