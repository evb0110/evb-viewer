import { constants as fsConstants } from 'fs';
import { access, lstat, readFile, rename, stat, unlink } from 'fs/promises';
import { resolve } from 'path';
import type { TNativeErrorCode } from '@contracts/nativeErrors';

export class NativeScanCleanupError extends Error {
    readonly code: TNativeErrorCode;

    constructor(code: TNativeErrorCode, message: string) {
        super(message);
        this.name = 'NativeScanCleanupError';
        this.code = code;
    }
}

export const SCAN_CLEANUP_PUBLICATION_JOURNAL_SUFFIX = '.evb-publication-journal.json';

interface IScanCleanupPublicationJournalEntry {
    original: string;
    backup: string | null;
    remove: boolean;
}

interface IScanCleanupPublicationJournal {
    version: number;
    manifestPath: string;
    committed: boolean;
    entries: IScanCleanupPublicationJournalEntry[];
}

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null;
}

function isNotFound(error: unknown): error is NodeJS.ErrnoException {
    return error instanceof Error && (error as NodeJS.ErrnoException).code === 'ENOENT';
}

function parsePublicationJournal(value: unknown): IScanCleanupPublicationJournal {
    if (
        !isRecord(value) ||
        value.version !== 1 ||
        typeof value.manifestPath !== 'string' ||
        (value.committed !== undefined && typeof value.committed !== 'boolean') ||
        !Array.isArray(value.entries)
    ) {
        throw new Error('scan-cleanup publication recovery journal has an invalid shape');
    }
    const entries: IScanCleanupPublicationJournalEntry[] = [];
    for (const entry of value.entries) {
        if (!isRecord(entry) || typeof entry.original !== 'string' || (entry.remove !== undefined && typeof entry.remove !== 'boolean')) {
            throw new Error('scan-cleanup publication recovery journal contains an invalid entry');
        }
        const remove = entry.remove === true;
        if (remove ? entry.backup !== undefined && entry.backup !== null : typeof entry.backup !== 'string') {
            throw new Error('scan-cleanup publication recovery journal contains an invalid entry');
        }
        entries.push({
            original: entry.original,
            backup: typeof entry.backup === 'string' ? entry.backup : null,
            remove,
        });
    }
    return {
        version: value.version,
        manifestPath: value.manifestPath,
        committed: value.committed === true,
        entries,
    };
}

const inFlightPublicationJournalReplays = new Map<string, Promise<boolean>>();

/**
 * Replays publication backups after a cleanup transaction exits before its own
 * commit or rollback completes (including historical sidecar journals). The
 * journal is named by the exact manifest path, and its embedded path prevents
 * a copied journal from being applied to another run. Concurrent replays for
 * the same manifest share one in-flight promise so two sweeps cannot interleave
 * restore/unlink operations.
 */
export async function replayScanCleanupPublicationJournal(manifestPath: string): Promise<boolean> {
    const key = resolve(manifestPath);
    const existing = inFlightPublicationJournalReplays.get(key);
    if (existing !== undefined) {
        return existing;
    }
    const replayPromise = replayScanCleanupPublicationJournalInternal(manifestPath).finally(() => {
        if (inFlightPublicationJournalReplays.get(key) === replayPromise) {
            inFlightPublicationJournalReplays.delete(key);
        }
    });
    inFlightPublicationJournalReplays.set(key, replayPromise);
    return replayPromise;
}

async function replayScanCleanupPublicationJournalInternal(manifestPath: string): Promise<boolean> {
    const journalPath = `${manifestPath}${SCAN_CLEANUP_PUBLICATION_JOURNAL_SUFFIX}`;
    let contents: string;
    try {
        contents = await readFile(journalPath, 'utf8');
    } catch (error) {
        if (isNotFound(error)) {
            return false;
        }
        throw error;
    }
    const journal = parsePublicationJournal(JSON.parse(contents) as unknown);
    if (resolve(journal.manifestPath) !== resolve(manifestPath)) {
        throw new Error('scan-cleanup publication recovery journal belongs to another manifest');
    }
    if (journal.committed) {
        for (const entry of journal.entries) {
            if (entry.backup === null) {
                continue;
            }
            let backupStats;
            try {
                backupStats = await lstat(entry.backup);
            } catch (error) {
                if (isNotFound(error)) {
                    continue;
                }
                throw error;
            }
            if (!backupStats.isFile()) {
                throw new Error(`publication backup is not a regular file: ${entry.backup}`);
            }
            await unlink(entry.backup);
        }
        await unlink(journalPath);
        return true;
    }
    for (const entry of [...journal.entries].reverse()) {
        if (entry.remove) {
            try {
                const originalStats = await lstat(entry.original);
                if (originalStats.isDirectory()) {
                    throw new Error(`cannot remove ${entry.original}, it is a directory`);
                }
                await unlink(entry.original);
            } catch (error) {
                if (!isNotFound(error)) {
                    throw error;
                }
            }
            continue;
        }
        const backup = entry.backup;
        if (backup === null) {
            throw new Error(`publication recovery entry has no backup: ${entry.original}`);
        }
        let backupStats;
        try {
            backupStats = await lstat(backup);
        } catch (error) {
            if (!isNotFound(error)) {
                throw error;
            }
            try {
                const originalStats = await lstat(entry.original);
                if (originalStats.isDirectory()) {
                    throw new Error(`cannot restore ${entry.original} over a directory`, { cause: error });
                }
                continue;
            } catch (originalError) {
                if (isNotFound(originalError)) {
                    throw new Error(`publication backup is missing: ${backup}`, { cause: originalError });
                }
                throw originalError;
            }
        }
        if (!backupStats.isFile()) {
            throw new Error(`publication backup is not a regular file: ${backup}`);
        }
        try {
            const originalStats = await lstat(entry.original);
            if (originalStats.isDirectory()) {
                throw new Error(`cannot restore ${entry.original} over a directory`);
            }
            await unlink(entry.original);
        } catch (error) {
            if (!isNotFound(error)) {
                throw error;
            }
        }
        await rename(backup, entry.original);
    }
    await unlink(journalPath);
    return true;
}

// The engine publishes exactly one raster per output and records which one in
// its metadata, so a declared payload that is missing here is a broken run
// rather than a case to degrade around.
export async function requirePublishedRaster(path: string | undefined, pageNumber: number, role: string) {
    if (path === undefined) {
        throw new Error(`Page ${pageNumber} declared a ${role} without an output destination`);
    }
    const stats = await stat(path).catch((error: NodeJS.ErrnoException) => {
        throw new Error(`Page ${pageNumber} ${role} is unavailable: ${error.message}`);
    });
    if (!stats.isFile()) {
        throw new Error(`Page ${pageNumber} ${role} is not a file: ${path}`);
    }
    await access(path, fsConstants.R_OK).catch((error: NodeJS.ErrnoException) => {
        throw new Error(`Page ${pageNumber} ${role} is unreadable: ${error.message}`);
    });
    return path;
}
