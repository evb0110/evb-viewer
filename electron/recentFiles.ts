import { readFile, stat, unlink, writeFile } from 'fs/promises';
import { join, basename, dirname, win32 } from 'path';
import { app } from 'electron';
import { waitForBoundedOperation } from '@node-runtime/waitForBoundedOperation';
import { uniq, uniqBy } from 'es-toolkit/array';
import { isEqual } from 'es-toolkit/predicate';
import { RECENT_FILES_LIMIT, type IRecentFile } from '@contracts/shared';
import { STORED_RECENT_READING_VIEW_SCHEMA } from '@contracts/recentReadingView';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { inferDocumentRefBackend, isNativeLegacyDocumentRef, parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { createEpochMs, isEpochMs, parseEpochMs, type TEpochMs } from '@contracts/timestamps';
import { isErrnoException } from '@contracts/runtimeGuards';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { atomicReplace, makeSiblingTempPath, recoverWindowsAtomicReplace } from '@electron/utils/atomicReplace';
import { runtimeConfig } from '@electron/runtimeConfig';
import { quarantineCorruptFile } from '@electron/utils/quarantineCorruptFile';
import {
    getStartupBackgroundAbortSignal,
    getStartupWorkProfile,
    waitForForegroundDocumentOpenIdle,
} from '@electron/bootstrap/startupWorkProfile';
import * as v from 'valibot';

/** Duration (ms) the recent-files in-memory cache is considered fresh. */
const CACHE_TTL_MS = 5000;

const logger = createLogger('recentFiles');
const STARTUP_TRACE_ENABLED = runtimeConfig.startupTrace;
const BOOTSTRAP_DEV_PROFILE_ENABLED = runtimeConfig.automationBootstrapDevProfile;
const RECENT_FILE_STAT_TIMEOUT_MS = 1_500;
const BOOTSTRAP_RECENT_FILES_DIR_NAMES = ['EVB Viewer Dev', 'EVB Viewer', 'EVB-Viewer', 'Electron'] as const;

// In-memory cache for synchronous access (needed for menu building)
let recentFilesCache: IRecentFile[] = [];
let cacheTimestamp: number | null = null;
let recentFilesRefreshPromise: Promise<IRecentFile[]> | null = null;
let recentFilesMetadataRefreshPromise: Promise<boolean> | null = null;
let recentFilesOperationQueue: Promise<unknown> = Promise.resolve();

interface IFilteredRecentFiles<TFile extends IRecentFile> {
    files: TFile[];
    removedMissingCount: number;
    unreadableCount: number;
}

interface IPathInspectionResult {
    status: 'exists' | 'missing' | 'unreadable' | 'unavailable';
    /** Why a missing path is missing: no such file, or a parent that is not a directory. */
    code?: 'ENOENT' | 'ENOTDIR';
    size?: number;
    modifiedAt?: TEpochMs;
    timedOut?: boolean;
}

class RecentFileStatTimeoutError extends Error {
    readonly filePath: string;
    readonly timeoutMs: number;

    constructor(filePath: string, timeoutMs: number) {
        super(`Timed out while checking recent file path after ${timeoutMs}ms: ${filePath}`);
        this.name = 'RecentFileStatTimeoutError';
        this.filePath = filePath;
        this.timeoutMs = timeoutMs;
    }
}

function attachFailureReceipt(error: unknown, receipt: IFailureReceipt | undefined) {
    if (!receipt || typeof error !== 'object' || error === null) {
        return error;
    }
    try {
        if (Object.hasOwn(error, 'failure')) {
            return error;
        }
        Object.defineProperty(error, 'failure', {
            configurable: true,
            value: receipt,
        });
    } catch {
        // A diagnostic receipt must never change the persistence outcome.
    }
    return error;
}

const TRANSIENT_RECENT_FILE_STAT_ERROR_CODES = new Set(['EAGAIN', 'EBUSY', 'EINTR', 'EMFILE', 'ENFILE', 'ETIMEDOUT']);

function getStoragePath() {
    return join(app.getPath('userData'), 'recentFiles.json');
}

const recentFileSchema = v.object({
    originalPath: v.custom<TDocumentRef>((value) => isNativeLegacyDocumentRef(value) && inferDocumentRefBackend(value) === 'electron'),
    backend: v.optional(v.literal('electron'), 'electron'),
    fileName: v.string(),
    timestamp: v.custom<TEpochMs>(isEpochMs),
    fileSize: v.number(),
    modifiedAt: v.exactOptional(v.custom<TEpochMs>(isEpochMs)),
    // The source bytes the view was left on, as their working copy was admitted.
    // An unreadable view is forgotten; the entry stays.
    readingView: v.fallback(v.optional(STORED_RECENT_READING_VIEW_SCHEMA), undefined),
});

const recentFilesDataSchema = v.pipe(
    v.fallback(
        v.object({
            version: v.fallback(v.number(), 1),
            files: v.fallback(v.array(v.unknown()), []),
        }),
        {
            version: 1,
            files: [],
        },
    ),
    // Keep the existing partial-read behavior: invalid entries are logged and dropped individually.
    v.transform(({ version, files }) => ({
        version,
        files: files.flatMap((candidate, index) => {
            const parsed = v.safeParse(recentFileSchema, candidate, { abortEarly: true });
            if (!parsed.success) {
                logger.warn('Dropped invalid recent file entry', { index });
                return [];
            }
            return [parsed.output];
        }),
    })),
);
type TRecentFilesData = v.InferOutput<typeof recentFilesDataSchema>;

function getBootstrapStoragePaths() {
    if (!BOOTSTRAP_DEV_PROFILE_ENABLED) {
        return [];
    }

    const appDataPath = app.getPath('appData');
    const currentStoragePath = getStoragePath();
    return uniq(
        BOOTSTRAP_RECENT_FILES_DIR_NAMES.map((dirName) => join(appDataPath, dirName, 'recentFiles.json')).filter(
            (candidatePath) => candidatePath !== currentStoragePath,
        ),
    );
}

function statWithTimeout(filePath: string) {
    return waitForBoundedOperation(stat(filePath), {
        timeoutMs: RECENT_FILE_STAT_TIMEOUT_MS,
        timeoutError: () => new RecentFileStatTimeoutError(filePath, RECENT_FILE_STAT_TIMEOUT_MS),
        unref: true,
    });
}

async function inspectPath(filePath: string): Promise<IPathInspectionResult> {
    for (let attempt = 0; attempt < 2; attempt += 1) {
        try {
            const fileStat = await statWithTimeout(filePath);
            const modifiedAt = parseEpochMs(Math.trunc(fileStat.mtimeMs));
            return {
                status: 'exists',
                size: fileStat.size,
                ...(modifiedAt === null ? {} : { modifiedAt }),
            };
        } catch (error) {
            const code = isErrnoException(error) ? error.code : undefined;
            if ((code === 'ENOENT' || code === 'ENOTDIR') && attempt === 0) {
                await new Promise<void>((resolve) => setTimeout(resolve, 25));
                continue;
            }
            if (code === 'ENOENT' || code === 'ENOTDIR') {
                return {
                    status: 'missing',
                    code,
                };
            }
            const timedOut = error instanceof RecentFileStatTimeoutError;
            const unavailable = timedOut || (typeof code === 'string' && TRANSIENT_RECENT_FILE_STAT_ERROR_CODES.has(code));
            logger.warn(
                timedOut
                    ? `Recent file path stat timed out; preserving entry (${filePath})`
                    : unavailable
                      ? `Recent file path temporarily unavailable; preserving entry (${filePath})`
                      : `Recent file path unreadable; preserving entry (${filePath}): ${getErrorMessage(error)}`,
            );
            return { status: unavailable ? 'unavailable' : 'unreadable', ...(timedOut ? { timedOut: true } : {}) };
        }
    }

    return { status: 'missing' };
}

async function mapWithBoundedConcurrency<TItem, TResult>(
    items: readonly TItem[],
    concurrency: number,
    worker: (item: TItem) => Promise<TResult>,
): Promise<TResult[]> {
    const limit = Math.max(1, Math.min(items.length, Math.floor(concurrency)));
    const results = new Array<TResult>(items.length);
    let nextIndex = 0;

    async function runWorker() {
        for (;;) {
            const currentIndex = nextIndex;
            if (currentIndex >= items.length) {
                return;
            }
            nextIndex += 1;
            results[currentIndex] = await worker(items[currentIndex]!);
        }
    }

    await Promise.all(Array.from({ length: limit }, () => runWorker()));
    return results;
}

async function filterExistingFiles<TFile extends IRecentFile>(
    files: TFile[],
    options: { yieldToForegroundOpens?: boolean; stopOnTimeout?: boolean; signal?: AbortSignal } = {},
): Promise<IFilteredRecentFiles<TFile>> {
    let removedMissingCount = 0;
    let unreadableCount = 0;
    const checks: TFile[] = [];
    const nativeFiles = files.filter((file) => isNativeLegacyDocumentRef(file.originalPath));
    removedMissingCount += files.length - nativeFiles.length;
    const uniqueFiles = uniqBy(nativeFiles, (item) => item.originalPath);
    const { recentFilesStatConcurrency } = getStartupWorkProfile();
    let stopSubmitting = false;
    const inspections = await mapWithBoundedConcurrency(uniqueFiles, recentFilesStatConcurrency, async (file) => {
        if (stopSubmitting || options.signal?.aborted) {
            return {
                file,
                inspection: { status: 'unavailable' as const },
            };
        }
        if (options.yieldToForegroundOpens) {
            await waitForForegroundDocumentOpenIdle(options.signal);
            if (stopSubmitting || options.signal?.aborted) {
                return {
                    file,
                    inspection: { status: 'unavailable' as const },
                };
            }
        }
        const inspection = await inspectPath(file.originalPath);
        if (options.stopOnTimeout && inspection.timedOut) {
            // Stop pulling further paths so slow/offline shares cannot exceed
            // the bounded FS concurrency cap with timed-out raw stat calls.
            stopSubmitting = true;
        }
        return {
            file,
            inspection,
        };
    });

    for (const { file, inspection } of inspections) {
        if (inspection.status === 'missing') {
            // ENOENT can mean a temporarily unmounted volume. Keep the entry
            // until the user explicitly removes it.
            checks.push(file);
            continue;
        }
        if (inspection.status === 'unreadable' || inspection.status === 'unavailable') {
            unreadableCount += 1;
        }
        checks.push(
            inspection.status === 'exists'
                ? {
                      ...file,
                      ...(inspection.size === undefined ? {} : { fileSize: inspection.size }),
                      ...(inspection.modifiedAt === undefined ? {} : { modifiedAt: inspection.modifiedAt }),
                  }
                : file,
        );
    }

    return {
        files: checks,
        removedMissingCount,
        unreadableCount,
    };
}

function emptyRecentFilesData(): TRecentFilesData {
    return {
        version: 1,
        files: [],
    };
}

async function tryBootstrapRecentFiles(bootstrapPath: string): Promise<TRecentFilesData | null> {
    try {
        const content = await readFile(bootstrapPath, 'utf-8');
        const parsed: unknown = JSON.parse(content);
        const bootstrapData = v.parse(recentFilesDataSchema, parsed, { abortEarly: true });
        const canonicalized = await canonicalizePersistedRecentFiles(bootstrapData.files);
        bootstrapData.files = canonicalized.files;
        const filtered = await filterExistingFiles(bootstrapData.files);
        if (filtered.files.length === 0) {
            return null;
        }

        const migratedData = {
            ...bootstrapData,
            files: filtered.files,
        };
        await saveRecentFilesData(migratedData);
        if (STARTUP_TRACE_ENABLED) {
            logger.info('[startup] recentFiles bootstrap', {
                fileCount: filtered.files.length,
                bootstrapPath,
                removedMissingCount: filtered.removedMissingCount,
                unreadableCount: filtered.unreadableCount,
            });
        }
        return migratedData;
    } catch (bootstrapError) {
        if (!isErrnoException(bootstrapError) || bootstrapError.code !== 'ENOENT') {
            logger.warn('Failed to bootstrap recent files', { bootstrapPath, error: getErrorMessage(bootstrapError) });
        }
        return null;
    }
}

async function loadBootstrapRecentFilesData(): Promise<TRecentFilesData | null> {
    for (const bootstrapPath of getBootstrapStoragePaths()) {
        const bootstrapData = await tryBootstrapRecentFiles(bootstrapPath);
        if (bootstrapData) {
            return bootstrapData;
        }
    }

    return null;
}

/** The stored entries, read in turn with Recent edits. */
export function readRecentFilesData() {
    return enqueueRecentFilesOperation(loadRecentFilesData);
}

async function loadRecentFilesData(): Promise<TRecentFilesData> {
    const storagePath = getStoragePath();
    let content: string;
    try {
        content = await readFile(storagePath, 'utf-8');
    } catch (err) {
        if (isErrnoException(err) && err.code === 'ENOENT') {
            if (process.platform !== 'win32') {
                const bootstrapData = await loadBootstrapRecentFilesData();
                return bootstrapData ?? emptyRecentFilesData();
            }
            try {
                if (!(await recoverWindowsAtomicReplace(storagePath))) {
                    const bootstrapData = await loadBootstrapRecentFilesData();
                    return bootstrapData ?? emptyRecentFilesData();
                }
                content = await readFile(storagePath, 'utf-8');
            } catch (recoveryErr) {
                if (isErrnoException(recoveryErr) && recoveryErr.code === 'ENOENT') {
                    const bootstrapData = await loadBootstrapRecentFilesData();
                    return bootstrapData ?? emptyRecentFilesData();
                }
                const receipt = logger.error(
                    'Failed to read recent files',
                    {
                        code: 'MAIN_RECENT_FILES_LOAD_FAILED',
                        cause: recoveryErr,
                    },
                    { error: getErrorMessage(recoveryErr) },
                );
                throw attachFailureReceipt(recoveryErr, receipt);
            }
        } else {
            const receipt = logger.error(
                'Failed to read recent files',
                {
                    code: 'MAIN_RECENT_FILES_LOAD_FAILED',
                    cause: err,
                },
                { error: getErrorMessage(err) },
            );
            throw attachFailureReceipt(err, receipt);
        }
    }

    let normalizedData: TRecentFilesData;
    try {
        const parsed: unknown = JSON.parse(content);
        normalizedData = v.parse(recentFilesDataSchema, parsed, { abortEarly: true });
    } catch (err) {
        const receipt = logger.error(
            'Failed to load recent files',
            {
                code: 'MAIN_RECENT_FILES_LOAD_FAILED',
                cause: err,
            },
            { error: getErrorMessage(err) },
        );
        const emptyData = emptyRecentFilesData();
        try {
            const quarantinePath = await quarantineCorruptFile(storagePath);
            await saveRecentFilesData(emptyData);
            logger.warn('Quarantined corrupt recent-files state', { path: quarantinePath ?? storagePath });
        } catch (recoveryError) {
            logger.error(
                'Failed to recover corrupt recent files',
                {
                    code: 'MAIN_RECENT_FILES_RECOVERY_FAILED',
                    cause: recoveryError,
                },
                { error: getErrorMessage(recoveryError) },
            );
        }
        attachFailureReceipt(err, receipt);
        return emptyData;
    }

    const canonicalized = await canonicalizePersistedRecentFiles(normalizedData.files);
    if (canonicalized.changed) {
        normalizedData.files = canonicalized.files;
        // Keep persistence errors outside the corruption-recovery branch. A valid
        // source file must remain the source of truth when its canonical rewrite
        // cannot be committed.
        try {
            await saveRecentFilesData(normalizedData);
        } catch (rewriteError) {
            logger.warn('Failed to persist canonicalized recent files', { error: getErrorMessage(rewriteError) });
        }
    }
    return normalizedData;
}

async function saveRecentFilesData(data: TRecentFilesData) {
    const storagePath = getStoragePath();
    const tempPath = makeSiblingTempPath(storagePath);
    try {
        await writeFile(tempPath, JSON.stringify(data, null, 2), 'utf-8');
        await atomicReplace(tempPath, storagePath);
    } catch (err) {
        const receipt = logger.error(
            'Failed to save recent files',
            {
                code: 'MAIN_RECENT_FILES_SAVE_FAILED',
                cause: err,
            },
            { error: getErrorMessage(err) },
        );
        try {
            await unlink(tempPath);
        } catch {
            // Best-effort temp file cleanup.
        }
        throw attachFailureReceipt(err, receipt);
    }
}

// Reading views stay on disk; the list and the menu show files only.
function cloneRecentFiles(files: ReadonlyArray<IRecentFile & { readingView?: unknown }>): IRecentFile[] {
    return files.map(({ readingView: _readingView, ...file }) => file);
}

function enqueueRecentFilesOperation<T>(operation: () => Promise<T>): Promise<T> {
    const run = recentFilesOperationQueue.then(operation, operation);
    recentFilesOperationQueue = run.then(
        () => undefined,
        () => undefined,
    );
    return run;
}

/** One Recent edit: load, change, and write only when the change reports it changed something. */
export function mutateRecentFiles(mutate: (data: TRecentFilesData) => Promise<boolean> | boolean) {
    return enqueueRecentFilesOperation(async () => {
        cacheTimestamp = null;
        const data = await loadRecentFilesData();
        const changed = await mutate(data);
        if (changed) {
            await saveRecentFilesData(data);
        }
        recentFilesCache = cloneRecentFiles(data.files);
        cacheTimestamp = performance.now();
        return changed;
    });
}

function refreshRecentFilesCache(): Promise<IRecentFile[]> {
    if (recentFilesRefreshPromise) {
        return recentFilesRefreshPromise;
    }

    // Load persisted entries without eager per-entry `stat` fan-out so cold startup
    // menu building and initial Start-screen display never stall behind HDD or
    // offline-volume stat latency. Metadata refresh runs asynchronously via
    // `refreshRecentFilesMetadata()`.
    const refreshPromise = enqueueRecentFilesOperation(async () => {
        const data = await loadRecentFilesData();
        recentFilesCache = cloneRecentFiles(data.files);
        cacheTimestamp = performance.now();
        if (STARTUP_TRACE_ENABLED) {
            logger.info('[startup] recentFiles:get disk load', {
                fileCount: data.files.length,
            });
        }
        return cloneRecentFiles(recentFilesCache);
    });
    recentFilesRefreshPromise = refreshPromise;
    void refreshPromise
        .finally(() => {
            if (recentFilesRefreshPromise === refreshPromise) {
                recentFilesRefreshPromise = null;
            }
        })
        .catch(() => {});
    return refreshPromise;
}

/**
 * Asynchronously refreshes missing or stale `fileSize` / `modifiedAt` metadata
 * for persisted Recent Files entries with bounded concurrency, yielding to
 * active foreground document opens and committing only changed entries through
 * the serialized persistence queue.
 */
export function refreshRecentFilesMetadata(): Promise<boolean> {
    if (recentFilesMetadataRefreshPromise) {
        return recentFilesMetadataRefreshPromise;
    }

    const refreshPromise = (async () => {
        const snapshot = await readRecentFilesData();
        if (snapshot.files.length === 0) {
            return false;
        }

        const signal = getStartupBackgroundAbortSignal();
        const filtered = await filterExistingFiles(snapshot.files, {
            yieldToForegroundOpens: true,
            stopOnTimeout: true,
            signal,
        });
        if (signal.aborted) {
            return false;
        }
        const updatesByPath = new Map<TDocumentRef, { fileSize: number; modifiedAt?: TEpochMs }>();
        const baselineByPath = new Map(snapshot.files.map((file) => [file.originalPath, file]));
        for (const refreshed of filtered.files) {
            const baseline = baselineByPath.get(refreshed.originalPath);
            if (!baseline) {
                continue;
            }
            if (baseline.fileSize !== refreshed.fileSize || baseline.modifiedAt !== refreshed.modifiedAt) {
                updatesByPath.set(refreshed.originalPath, {
                    fileSize: refreshed.fileSize,
                    ...(refreshed.modifiedAt === undefined ? {} : { modifiedAt: refreshed.modifiedAt }),
                });
            }
        }

        if (updatesByPath.size === 0) {
            return false;
        }

        const updated = await mutateRecentFiles((data) => {
            let changed = false;
            const nextFiles = data.files.map((file) => {
                const patch = updatesByPath.get(file.originalPath);
                const baseline = baselineByPath.get(file.originalPath);
                if (!patch || !baseline || !isEqual(file, baseline)) {
                    return file;
                }
                const nextEntry = {
                    ...file,
                    fileSize: patch.fileSize,
                    ...(patch.modifiedAt === undefined ? {} : { modifiedAt: patch.modifiedAt }),
                };
                if (!isEqual(file, nextEntry)) {
                    changed = true;
                    return nextEntry;
                }
                return file;
            });
            if (changed) {
                data.files = nextFiles;
            }
            return changed;
        });

        if (STARTUP_TRACE_ENABLED) {
            logger.info('[startup] recentFiles metadata refresh', {
                fileCount: filtered.files.length,
                updatedCount: updatesByPath.size,
                removedMissingCount: filtered.removedMissingCount,
                unreadableCount: filtered.unreadableCount,
            });
        }
        return updated;
    })();

    recentFilesMetadataRefreshPromise = refreshPromise;
    void refreshPromise
        .finally(() => {
            if (recentFilesMetadataRefreshPromise === refreshPromise) {
                recentFilesMetadataRefreshPromise = null;
            }
        })
        .catch(() => {});
    return refreshPromise;
}

type TRecentDocumentStoreHelpers = Pick<
    typeof import('@electron/file-access/documentStore'),
    'getWorkingCopyOriginalPath' | 'isWorkingCopyDocumentPath'
>;

function resolveRecentOriginalPathWithStore(
    filePath: string,
    store: TRecentDocumentStoreHelpers,
    senderWebContentsId?: number,
): TDocumentRef | null {
    const mappedOriginalPath = store.getWorkingCopyOriginalPath(filePath, senderWebContentsId)?.originalPath;
    if (mappedOriginalPath) {
        return parseDocumentRef(mappedOriginalPath);
    }

    // A document's ref is an implementation detail, not a user document. If it
    // no longer maps to a file, dropping the entry is safer than leaking a
    // volatile store path into persistent Recent Files state.
    if (store.isWorkingCopyDocumentPath(filePath)) {
        logger.warn('Refusing to persist unmapped managed working-copy path as recent', { filePath });
        return null;
    }

    return parseDocumentRef(filePath);
}

async function canonicalizePersistedRecentFiles(files: TRecentFilesData['files']) {
    if (files.length === 0) {
        return {
            changed: false,
            files: [],
        };
    }
    const store = await import('@electron/file-access/documentStore');
    const canonicalFiles: TRecentFilesData['files'] = [];
    const seenPaths = new Set<string>();
    let changed = false;
    for (const file of files) {
        const originalPath = resolveRecentOriginalPathWithStore(file.originalPath, store);
        if (!originalPath) {
            changed = true;
            continue;
        }
        if (seenPaths.has(originalPath)) {
            changed = true;
            continue;
        }
        seenPaths.add(originalPath);
        if (originalPath === file.originalPath) {
            canonicalFiles.push(file);
            continue;
        }
        changed = true;
        canonicalFiles.push({
            ...file,
            originalPath,
            fileName: basename(originalPath),
        });
    }
    return {
        changed,
        files: canonicalFiles,
    };
}

/** Persists a recent-file entry; callers must validate or mint path capabilities before calling. */
export async function addRecentFile(filePath: string, senderWebContentsId?: number) {
    if (!filePath) {
        return;
    }
    const store = await import('@electron/file-access/documentStore');
    const originalPath = resolveRecentOriginalPathWithStore(filePath, store, senderWebContentsId);
    if (!originalPath) {
        return;
    }
    await mutateRecentFiles(async (data) => {
        const inspection = await inspectPath(originalPath);
        if (inspection.status !== 'exists' || typeof inspection.size !== 'number') {
            return false;
        }
        // Moves the entry to the front; its reading view stays, checked against the source when read.
        const previous = data.files.find((f) => f.originalPath === originalPath);
        data.files = [
            {
                originalPath,
                backend: 'electron' as const,
                fileName: basename(originalPath),
                timestamp: createEpochMs(),
                fileSize: inspection.size,
                ...(inspection.modifiedAt === undefined ? {} : { modifiedAt: inspection.modifiedAt }),
                ...(previous?.readingView ? { readingView: previous.readingView } : {}),
            },
            ...data.files.filter((f) => f.originalPath !== originalPath),
        ].slice(0, RECENT_FILES_LIMIT);
        return true;
    });
}

export async function getRecentFiles(): Promise<IRecentFile[]> {
    const startedAt = performance.now();
    const operationsAtCallTime = recentFilesOperationQueue;
    await operationsAtCallTime;
    if (cacheTimestamp !== null && performance.now() - cacheTimestamp < CACHE_TTL_MS) {
        if (STARTUP_TRACE_ENABLED) {
            logger.info('[startup] recentFiles:get cache hit', {
                fileCount: recentFilesCache.length,
                elapsedMs: performance.now() - startedAt,
            });
        }
        return cloneRecentFiles(recentFilesCache);
    }

    return cloneRecentFiles(await refreshRecentFilesCache());
}

/** Removes the entry, writing only when there was one and `isRemovable` still holds inside the operation. */
export function removeRecentFile(originalPath: string, isRemovable: () => boolean | Promise<boolean> = () => true) {
    return mutateRecentFiles(async (data) => {
        if (!data.files.some((file) => file.originalPath === originalPath) || !(await isRemovable())) {
            return false;
        }
        data.files = data.files.filter((file) => file.originalPath !== originalPath);
        return true;
    });
}

// The root of the removable or network volume a path lives on, if it lives
// on one: a Windows drive or share, or a macOS /Volumes, Linux /media,
// /run/media or /mnt mount point that is a parent of the path. A heuristic: a
// volume mounted anywhere else counts as mounted, so its gone files leave
// Recent like local ones.
function getVolumeRoot(filePath: string) {
    if (/^[a-zA-Z]:[\\/]/u.test(filePath) || filePath.startsWith('\\\\')) {
        return win32.parse(filePath).root;
    }
    const [, top, second, third, fourth] = filePath.split('/');
    if (top === 'Volumes' || top === 'mnt') {
        return second && third ? `/${top}/${second}` : null;
    }
    if (top === 'media') {
        return second && third && fourth ? `/media/${second}/${third}` : null;
    }
    if (top === 'run' && second === 'media') {
        return third && fourth && filePath.split('/').length > 5 ? `/run/media/${third}/${fourth}` : null;
    }
    return null;
}

// A POSIX mount point that is only an empty directory has its parent's
// device; a mounted volume has its own.
async function isVolumeMounted(filePath: string) {
    const root = getVolumeRoot(filePath);
    if (!root) {
        return true;
    }
    try {
        const rootStat = await statWithTimeout(root);
        // A Windows drive or share answers only while it is there.
        return !root.startsWith('/') || rootStat.dev !== (await statWithTimeout(dirname(root))).dev;
    } catch {
        return false;
    }
}

/**
 * Removes a Recent entry whose file is gone: the path reports ENOENT twice
 * while the volume it lives on is mounted. An unmounted volume, an unreadable
 * file or a parent that is not a directory keeps the entry, as the list
 * refresh does, until the user removes it.
 */
export function removeRecentFileIfMissing(originalPath: string) {
    // The check and the removal run as one Recent operation, so a file that
    // reappears or an entry added meanwhile is not lost.
    return removeRecentFile(
        originalPath,
        async () => (await inspectPath(originalPath)).code === 'ENOENT' && (await isVolumeMounted(originalPath)),
    );
}

export async function clearRecentFiles() {
    await enqueueRecentFilesOperation(async () => {
        // Invalidate cache before mutation
        cacheTimestamp = null;
        recentFilesCache = [];

        await saveRecentFilesData({
            version: 1,
            files: [],
        });
        cacheTimestamp = performance.now();
    });
}

/**
 * Get recent files synchronously from cache (for menu building)
 * Returns array of file paths
 */
export function getRecentFilesSync(): string[] {
    return recentFilesCache.map((f) => f.originalPath);
}

/**
 * Initialize the recent files cache
 * Call this during app startup before menu is built
 */
export async function initRecentFilesCache(): Promise<void> {
    await refreshRecentFilesCache();
}
