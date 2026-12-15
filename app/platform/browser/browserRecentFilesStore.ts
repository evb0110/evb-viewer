import * as v from 'valibot';
import { sameWitness } from '@document-store/contentWitness';
import { getErrorMessage } from '@app/utils/error';
import type { TDocumentRef } from '@contracts/documentRef';
import { RECENT_READING_VIEW_SCHEMA, type IRecentReadingView } from '@contracts/recentReadingView';
import { isRecord } from '@contracts/runtimeGuards';
import { safeJsonParse } from '@contracts/safeJsonParse';
import { RECENT_FILES_LIMIT, type IRecentFile } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';
import { readLocalStorageItem, safeSetLocalStorageItem } from '@app/utils/localStorage';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import {
    parseRecentFilesPayload,
    parseRecentFilesStorageSnapshot,
    serializeRecentFilesPayload,
    writeRecentFilesCookieSnapshot,
} from '@app/utils/recentFilesPersistence';
import { managedPdfSource, tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import {
    BROWSER_RECENT_FILES_STORAGE_LOCK_KEY,
    forgetRecentCopies,
    tryReadRecentFilesFromStorage,
} from '@app/platform/browser/browserRecentSourceRoots';
import { runBrowserLock } from '@app/platform/browser/runBrowserLock';

export class BrowserRecentFilesStorageUnavailableError extends Error {
    public constructor(cause?: unknown) {
        super(`Browser Recent Files storage is unavailable${cause instanceof Error ? `: ${getErrorMessage(cause)}` : ''}`);
        this.name = 'BrowserRecentFilesStorageUnavailableError';
        this.cause = cause;
    }
}

export { BROWSER_RECENT_FILES_STORAGE_LOCK_KEY, tryReadRecentFilesFromStorage };

// Where a reader left a Recent document, with the witness of the source file
// it was left on. As on desktop it rides on its Recent entry, so
// it goes when the entry goes; the list's parser drops it, so only this store
// reads it.
const STORED_READING_VIEW_SCHEMA = v.object({
    view: RECENT_READING_VIEW_SCHEMA,
    sourceWitness: v.pipe(v.string(), v.minLength(1)),
});
type TStoredReadingViews = Map<string, v.InferOutput<typeof STORED_READING_VIEW_SCHEMA>>;

function readStoredReadingViews(): TStoredReadingViews {
    const views: TStoredReadingViews = new Map();
    const result = readLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY);
    let parsed: unknown = null;
    try {
        parsed = result.status === 'present' ? safeJsonParse(result.value) : null;
    } catch {
        return views;
    }
    const files: unknown[] = Array.isArray(parsed) ? parsed : isRecord(parsed) && Array.isArray(parsed.files) ? parsed.files : [];
    for (const file of files) {
        if (!isRecord(file) || typeof file.originalPath !== 'string') {
            continue;
        }
        const stored = v.safeParse(STORED_READING_VIEW_SCHEMA, file.readingView);
        if (stored.success) {
            views.set(file.originalPath, stored.output);
        }
    }
    return views;
}

interface IRecentFilesStorageMutation<T> {
    files: IRecentFile[];
    value: T;
    readingViews?: TStoredReadingViews;
}

/** Every window's Recent Files writes take one lock, so no window overwrites another's change. */
export async function runSerializedRecentFilesStorageMutation<T>(
    mutation: (currentFiles: IRecentFile[]) => IRecentFilesStorageMutation<T> | Promise<IRecentFilesStorageMutation<T>>,
) {
    return runBrowserLock(BROWSER_RECENT_FILES_STORAGE_LOCK_KEY, async () => {
        const next = await mutation(readRecentFilesFromStorage());
        if (!writeRecentFilesToStorage(next.files, next.readingViews)) {
            throw new BrowserRecentFilesStorageUnavailableError();
        }
        return next.value;
    });
}

function readRawRecentFilesPayload() {
    const result = readLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY);
    if (result.status === 'unavailable') {
        throw new BrowserRecentFilesStorageUnavailableError(result.error);
    }
    return result.status === 'present' ? result.value : null;
}

export function readRecentFilesFromStorage() {
    return parseRecentFilesPayload(readRawRecentFilesPayload());
}

/** Writes the list; an entry that stays keeps its reading view. */
export function writeRecentFilesToStorage(recentFiles: IRecentFile[], readingViews = readStoredReadingViews()) {
    const payload = serializeRecentFilesPayload(
        recentFiles.map((file) => {
            const readingView = readingViews.get(file.originalPath);
            return readingView
                ? {
                      ...file,
                      readingView,
                  }
                : file;
        }),
    );
    const committed = safeSetLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY, payload);
    if (!committed) {
        return false;
    }
    // Keep the first-party SSR cookie in sync so reloads paint Recent Files on the server.
    // DO NOT REMOVE this mirror write.
    writeRecentFilesCookieSnapshot(recentFiles);
    return true;
}

function normalizeRecentFileSize(fileSize: number | undefined) {
    return typeof fileSize === 'number' && Number.isFinite(fileSize) && fileSize >= 0 ? Math.floor(fileSize) : 0;
}

/**
 * Desktop's Recent: the newest distinct documents, as many as its limit. A
 * document's size is shown, never budgeted; storage admission governs bytes.
 */
export function pruneRecentFiles(recentFiles: IRecentFile[]) {
    const keptRecentFiles: IRecentFile[] = [];
    const keptRefs = new Set<string>();
    const evictedRefs = new Set<string>();
    for (const recentFile of recentFiles) {
        if (keptRefs.has(recentFile.originalPath)) {
            continue;
        }
        if (keptRecentFiles.length >= RECENT_FILES_LIMIT) {
            evictedRefs.add(recentFile.originalPath);
            continue;
        }
        keptRecentFiles.push({
            ...recentFile,
            backend: 'browser',
            fileSize: normalizeRecentFileSize(recentFile.fileSize),
        });
        keptRefs.add(recentFile.originalPath);
    }

    return {
        recentFiles: keptRecentFiles,
        evictedRefs: Array.from(evictedRefs),
    };
}

export interface ITouchRecentFileOptions {
    /** Deduplicate non-handle browser picks (e.g. Android/iOS input fallback) that allocate a fresh ref per pick. */
    deduplicateByNameAndSize?: boolean;
}

/** Desktop's Recent for the browser: picked files reopen through their stored handles or stored copies. */
export class BrowserRecentFilesStore {
    public async touch(ref: TDocumentRef, fileName: string, fileSize: number, options?: ITouchRecentFileOptions) {
        const normalizedSize = normalizeRecentFileSize(fileSize);
        const deduplicate = options?.deduplicateByNameAndSize === true && normalizedSize > 0;
        const evicted = await runSerializedRecentFilesStorageMutation(async (currentFiles) => {
            const handleIds = deduplicate ? await fileHandleStore.keys().catch(() => null) : null;
            const replacedRefs: string[] = [];
            const nextFiles = currentFiles.filter((candidate) => {
                if (candidate.originalPath === ref) {
                    return false;
                }
                if (
                    handleIds &&
                    !managedPdfSource(candidate.originalPath) &&
                    candidate.fileName === fileName &&
                    normalizeRecentFileSize(candidate.fileSize) === normalizedSize &&
                    !handleIds.includes(tryBrowserDocumentRefId(candidate.originalPath) ?? '')
                ) {
                    replacedRefs.push(candidate.originalPath);
                    return false;
                }
                return true;
            });
            const now = createEpochMs();
            nextFiles.unshift({
                originalPath: ref,
                backend: 'browser',
                fileName,
                timestamp: now,
                fileSize: normalizedSize,
                modifiedAt: now,
            });
            // A fresh copy of a file already in Recent (an Android "Open with" or share, a fallback
            // pick) inherits the position its earlier copy was left at. Name and size only nominate
            // the earlier entry: readReadingView still requires the new copy's content witness to
            // match the one the view was left on.
            const readingViews = readStoredReadingViews();
            const inherited = readingViews.has(ref) ? undefined : replacedRefs.map((replaced) => readingViews.get(replaced)).find(Boolean);
            if (inherited) {
                readingViews.set(ref, inherited);
            }
            const { recentFiles, evictedRefs } = pruneRecentFiles(nextFiles);
            return { files: recentFiles, value: [...replacedRefs, ...evictedRefs], readingViews };
        });
        await forgetRecentCopies(evicted);
    }

    public list() {
        const raw = readRawRecentFilesPayload();
        const files = parseRecentFilesPayload(raw).slice(0, RECENT_FILES_LIMIT);
        writeRecentFilesCookieSnapshot(files, parseRecentFilesStorageSnapshot(raw).truncated);
        return files;
    }

    public async remove(ref: string) {
        const removed = await runSerializedRecentFilesStorageMutation((currentRecentFiles) => {
            const nextRecentFiles = currentRecentFiles.filter((candidate) => candidate.originalPath !== ref);
            return { files: nextRecentFiles, value: nextRecentFiles.length !== currentRecentFiles.length };
        });
        await forgetRecentCopies([ref]);
        return removed;
    }

    /** Remembers where a reader left a document that is already in Recent; never adds an entry. */
    public async rememberReadingView(ref: string, sourceWitness: string, view: IRecentReadingView) {
        await runSerializedRecentFilesStorageMutation((currentFiles) => {
            const readingViews = readStoredReadingViews();
            if (currentFiles.some((file) => file.originalPath === ref)) {
                readingViews.set(ref, { view, sourceWitness });
            }
            return { files: currentFiles, value: undefined, readingViews };
        });
    }

    /** The view a reader left `ref` at, if its source is still the file `sourceWitness` names. */
    public readReadingView(ref: string, sourceWitness: string) {
        const stored = readStoredReadingViews().get(ref);
        return stored && sameWitness(stored.sourceWitness, sourceWitness) ? stored.view : null;
    }

    public async clear() {
        await runSerializedRecentFilesStorageMutation(() => ({ files: [], value: undefined }));
        await forgetRecentCopies();
    }
}
