import * as v from 'valibot';
import { contentOf, sameWitness } from '@document-store/contentWitness';
import { getErrorMessage } from '@app/utils/error';
import type { TDocumentRef } from '@contracts/documentRef';
import { RECENT_READING_VIEW_SCHEMA, type IRecentReadingView } from '@contracts/recentReadingView';
import { isRecord } from '@contracts/runtimeGuards';
import { safeJsonParse } from '@contracts/safeJsonParse';
import { RECENT_FILES_LIMIT, type IRecentFile } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';
import { readLocalStorageItem, safeSetLocalStorageItem } from '@app/utils/localStorage';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import { parseRecentFilesPayload, serializeRecentFilesPayload } from '@app/utils/recentFilesPersistence';
import { computeDjvuComponentGroupContentIdentity, hasBrowserDjvuComponentGroupKey } from '@app/platform/browser/browserDjvuComponentStore';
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
// it was left on, plus a proven content identity used to merge only confirmed
// duplicates. As on desktop they ride on the Recent entry, so they go when the
// entry goes; the list's parser drops them, so only this store reads them.
const PROVEN_CONTENT_IDENTITY_PATTERN = /^(?:content-v2:\d+:[0-9a-f]{64}|djvu-group-v1:[0-9a-f]{64})$/u;
const STORED_CONTENT_IDENTITY_SCHEMA = v.pipe(v.string(), v.regex(PROVEN_CONTENT_IDENTITY_PATTERN));
const STORED_READING_VIEW_SCHEMA = v.object({
    view: RECENT_READING_VIEW_SCHEMA,
    sourceWitness: v.pipe(v.string(), v.minLength(1)),
});
type TStoredReadingViews = Map<string, v.InferOutput<typeof STORED_READING_VIEW_SCHEMA>>;
type TStoredContentIdentities = Map<string, string>;

/** Normalizes a full-content witness (`content-v2:...`) or indirect DjVu group digest (`djvu-group-v1:...`). */
export function normalizeProvenContentIdentity(value: string | null | undefined): string | null {
    if (!value) {
        return null;
    }
    const candidate = contentOf(value) ?? value;
    const parsed = v.safeParse(STORED_CONTENT_IDENTITY_SCHEMA, candidate);
    return parsed.success ? parsed.output : null;
}

function readStoredRecentEntryMetadata(): {
    readingViews: TStoredReadingViews;
    contentIdentities: TStoredContentIdentities;
} {
    const readingViews: TStoredReadingViews = new Map();
    const contentIdentities: TStoredContentIdentities = new Map();
    const result = readLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY);
    let parsed: unknown = null;
    try {
        parsed = result.status === 'present' ? safeJsonParse(result.value) : null;
    } catch {
        return { readingViews, contentIdentities };
    }
    const files: unknown[] = Array.isArray(parsed) ? parsed : isRecord(parsed) && Array.isArray(parsed.files) ? parsed.files : [];
    for (const file of files) {
        if (!isRecord(file) || typeof file.originalPath !== 'string') {
            continue;
        }
        const storedView = v.safeParse(STORED_READING_VIEW_SCHEMA, file.readingView);
        if (storedView.success) {
            readingViews.set(file.originalPath, storedView.output);
        }
        const storedIdentity = v.safeParse(STORED_CONTENT_IDENTITY_SCHEMA, file.contentIdentity);
        if (storedIdentity.success) {
            contentIdentities.set(file.originalPath, storedIdentity.output);
        }
    }
    return { readingViews, contentIdentities };
}

interface IRecentFilesStorageMutation<T> {
    files: IRecentFile[];
    value: T;
    readingViews?: TStoredReadingViews;
    contentIdentities?: TStoredContentIdentities;
}

/** Every window's Recent Files writes take one lock, so no window overwrites another's change. */
export async function runSerializedRecentFilesStorageMutation<T>(
    mutation: (currentFiles: IRecentFile[]) => IRecentFilesStorageMutation<T> | Promise<IRecentFilesStorageMutation<T>>,
) {
    return runBrowserLock(BROWSER_RECENT_FILES_STORAGE_LOCK_KEY, async () => {
        const next = await mutation(readRecentFilesFromStorage());
        if (!writeRecentFilesToStorage(next.files, next.readingViews, next.contentIdentities)) {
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

/** Writes the list; an entry that stays keeps its reading view and proven content identity. */
export function writeRecentFilesToStorage(
    recentFiles: IRecentFile[],
    readingViews?: TStoredReadingViews,
    contentIdentities?: TStoredContentIdentities,
) {
    const fallback = readingViews && contentIdentities ? null : readStoredRecentEntryMetadata();
    const views = readingViews ?? fallback!.readingViews;
    const identities = contentIdentities ?? fallback!.contentIdentities;
    const payload = serializeRecentFilesPayload(
        recentFiles.map((file) => {
            const readingView = views.get(file.originalPath);
            const contentIdentity = identities.get(file.originalPath);
            if (!readingView && !contentIdentity) {
                return file;
            }
            return {
                ...file,
                ...(readingView ? { readingView } : {}),
                ...(contentIdentity ? { contentIdentity } : {}),
            };
        }),
    );
    return safeSetLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY, payload);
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
    /** Already-known proven content identity (`content-v2:...` or `djvu-group-v1:...`) for the touched document. */
    contentIdentity?: string | null;
}

export interface ITouchRecentFileResult {
    /** True when a same-name, same-size non-handle candidate exists whose equality could not yet be proved without hashing. */
    readonly needsReconcile: boolean;
}

const isDjvuFileName = (fileName: string) => /\.djvu?$/iu.test(fileName);

function readCachedProvenIdentity(
    ref: TDocumentRef,
    fileName: string,
    readingViews: TStoredReadingViews,
    contentIdentities: TStoredContentIdentities,
): string | null {
    const existing = contentIdentities.get(ref);
    if (existing && (!isDjvuFileName(fileName) || existing.startsWith('djvu-group-v1:'))) {
        return existing;
    }
    if (isDjvuFileName(fileName)) {
        return null;
    }
    return normalizeProvenContentIdentity(readingViews.get(ref)?.sourceWitness);
}

async function resolveStoredOrDjvuIdentity(
    ref: TDocumentRef,
    readingViews: TStoredReadingViews,
    contentIdentities: TStoredContentIdentities,
    resolver?: (candidateRef: TDocumentRef) => Promise<string | null>,
    signal?: AbortSignal,
): Promise<string | null> {
    if (signal?.aborted) {
        return null;
    }
    const refId = tryBrowserDocumentRefId(ref);
    const hasDjvuGroup = refId !== null && (await hasBrowserDjvuComponentGroupKey(refId).catch(() => false));
    if (signal?.aborted) {
        return null;
    }
    const existing = contentIdentities.get(ref);
    if (existing && (!hasDjvuGroup || existing.startsWith('djvu-group-v1:'))) {
        return existing;
    }
    if (hasDjvuGroup && refId !== null) {
        return computeDjvuComponentGroupContentIdentity(refId, { background: true, ...(signal ? { signal } : {}) });
    }
    const fromView = normalizeProvenContentIdentity(readingViews.get(ref)?.sourceWitness);
    if (fromView) {
        return fromView;
    }
    if (resolver) {
        return normalizeProvenContentIdentity(await resolver(ref).catch(() => null));
    }
    return null;
}

/** Desktop's Recent for the browser: picked files reopen through their stored handles or stored copies. */
export class BrowserRecentFilesStore {
    /**
     * Records `ref` in Recent without hashing or holding up document opening.
     * Merges a same-name, same-size non-handle duplicate immediately only when both entries already carry
     * proven content identities in storage/memory; otherwise keeps both entries and reports `needsReconcile: true`
     * so reconciliation runs after the first page is shown.
     */
    public async touch(
        ref: TDocumentRef,
        fileName: string,
        fileSize: number,
        options?: ITouchRecentFileOptions,
    ): Promise<ITouchRecentFileResult> {
        const normalizedSize = normalizeRecentFileSize(fileSize);
        const deduplicate = options?.deduplicateByNameAndSize === true && normalizedSize > 0;
        const { evicted, needsReconcile } = await runSerializedRecentFilesStorageMutation(async (currentFiles) => {
            const { readingViews, contentIdentities } = readStoredRecentEntryMetadata();
            const djvu = isDjvuFileName(fileName);
            const explicitIdentity = normalizeProvenContentIdentity(options?.contentIdentity);
            const usableExplicit = explicitIdentity && (!djvu || explicitIdentity.startsWith('djvu-group-v1:')) ? explicitIdentity : null;
            const incomingIdentity = usableExplicit ?? readCachedProvenIdentity(ref, fileName, readingViews, contentIdentities);
            if (incomingIdentity) {
                contentIdentities.set(ref, incomingIdentity);
            }

            const hasSameNameSizeCandidate =
                deduplicate &&
                currentFiles.some(
                    (candidate) =>
                        candidate.originalPath !== ref &&
                        !managedPdfSource(candidate.originalPath) &&
                        candidate.fileName === fileName &&
                        normalizeRecentFileSize(candidate.fileSize) === normalizedSize,
                );
            const handleIds = hasSameNameSizeCandidate ? await fileHandleStore.keys().catch(() => null) : null;
            const replacedRefs: string[] = [];
            const nextFiles: IRecentFile[] = [];
            let unresolvedDuplicateCandidate = false;
            for (const candidate of currentFiles) {
                if (candidate.originalPath === ref) {
                    continue;
                }
                const candidateId = tryBrowserDocumentRefId(candidate.originalPath);
                const eligibleForDedup =
                    Boolean(handleIds) &&
                    !managedPdfSource(candidate.originalPath) &&
                    candidate.fileName === fileName &&
                    normalizeRecentFileSize(candidate.fileSize) === normalizedSize &&
                    !handleIds!.includes(candidateId ?? '');
                if (eligibleForDedup) {
                    const candidateIdentity = readCachedProvenIdentity(
                        candidate.originalPath,
                        candidate.fileName,
                        readingViews,
                        contentIdentities,
                    );
                    if (incomingIdentity && candidateIdentity) {
                        if (candidateIdentity === incomingIdentity) {
                            replacedRefs.push(candidate.originalPath);
                            continue;
                        }
                    } else {
                        // Keep both entries until deferred post-first-page hashing proves them equal.
                        unresolvedDuplicateCandidate = true;
                    }
                }
                nextFiles.push(candidate);
            }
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
            // pick) inherits the position its earlier copy was left at once equal content is proven.
            const inherited = readingViews.has(ref) ? undefined : replacedRefs.map((replaced) => readingViews.get(replaced)).find(Boolean);
            if (inherited) {
                readingViews.set(ref, inherited);
            }
            const { recentFiles, evictedRefs } = pruneRecentFiles(nextFiles);
            return {
                files: recentFiles,
                value: {
                    evicted: [...replacedRefs, ...evictedRefs],
                    needsReconcile: unresolvedDuplicateCandidate,
                },
                readingViews,
                contentIdentities,
            };
        });
        if (evicted.length > 0) {
            await forgetRecentCopies(evicted);
        }
        return { needsReconcile };
    }

    /**
     * Deferred duplicate reconciliation run only after the first page is shown.
     * Hashes indirect DjVu groups or unknown candidates only when a same-name, same-size
     * non-handle candidate really exists; until proven equal, both entries remain.
     */
    public async reconcileSameNameSizeDuplicates(
        ref: TDocumentRef,
        resolveCandidateContentIdentity?: (candidateRef: TDocumentRef) => Promise<string | null>,
        options?: { signal?: AbortSignal },
    ): Promise<boolean> {
        const signal = options?.signal;
        if (signal?.aborted) {
            return false;
        }
        const currentFiles = tryReadRecentFilesFromStorage() ?? [];
        const target = currentFiles.find((file) => file.originalPath === ref);
        if (!target || managedPdfSource(ref)) {
            return false;
        }
        const normalizedSize = normalizeRecentFileSize(target.fileSize);
        if (normalizedSize <= 0) {
            return false;
        }
        const sameNameSizeCandidates = currentFiles.filter(
            (candidate) =>
                candidate.originalPath !== ref &&
                !managedPdfSource(candidate.originalPath) &&
                candidate.fileName === target.fileName &&
                normalizeRecentFileSize(candidate.fileSize) === normalizedSize,
        );
        if (sameNameSizeCandidates.length === 0) {
            return false;
        }
        const handleIds = await fileHandleStore.keys().catch(() => null);
        if (!handleIds || signal?.aborted) {
            return false;
        }
        const refId = tryBrowserDocumentRefId(ref);
        if (handleIds.includes(refId ?? '')) {
            return false;
        }
        const eligibleCandidates = sameNameSizeCandidates.filter(
            (candidate) => !handleIds.includes(tryBrowserDocumentRefId(candidate.originalPath) ?? ''),
        );
        if (eligibleCandidates.length === 0) {
            return false;
        }

        const { readingViews, contentIdentities } = readStoredRecentEntryMetadata();
        const discoveredIdentities = new Map<string, string>();
        const incomingIdentity = await resolveStoredOrDjvuIdentity(
            ref,
            readingViews,
            contentIdentities,
            resolveCandidateContentIdentity,
            signal,
        );
        if (!incomingIdentity || signal?.aborted) {
            return false;
        }
        discoveredIdentities.set(ref, incomingIdentity);

        const equalRefs = new Set<string>();
        for (const candidate of eligibleCandidates) {
            if (signal?.aborted) {
                return false;
            }
            const candidateIdentity = await resolveStoredOrDjvuIdentity(
                candidate.originalPath,
                readingViews,
                contentIdentities,
                resolveCandidateContentIdentity,
                signal,
            );
            if (signal?.aborted) {
                return false;
            }
            if (candidateIdentity) {
                discoveredIdentities.set(candidate.originalPath, candidateIdentity);
                if (candidateIdentity === incomingIdentity) {
                    equalRefs.add(candidate.originalPath);
                }
            }
        }
        if (signal?.aborted) {
            return false;
        }

        const replaced = await runSerializedRecentFilesStorageMutation((latestFiles) => {
            const latestMeta = readStoredRecentEntryMetadata();
            for (const [entryRef, identity] of discoveredIdentities) {
                if (latestFiles.some((file) => file.originalPath === entryRef)) {
                    latestMeta.contentIdentities.set(entryRef, identity);
                }
            }
            if (!latestFiles.some((file) => file.originalPath === ref) || equalRefs.size === 0) {
                return {
                    files: latestFiles,
                    value: [] as string[],
                    readingViews: latestMeta.readingViews,
                    contentIdentities: latestMeta.contentIdentities,
                };
            }
            const replacedRefs: string[] = [];
            const nextFiles: IRecentFile[] = [];
            for (const file of latestFiles) {
                if (equalRefs.has(file.originalPath)) {
                    replacedRefs.push(file.originalPath);
                    continue;
                }
                nextFiles.push(file);
            }
            const inherited = latestMeta.readingViews.has(ref)
                ? undefined
                : replacedRefs.map((replacedRef) => latestMeta.readingViews.get(replacedRef)).find(Boolean);
            if (inherited) {
                latestMeta.readingViews.set(ref, inherited);
            }
            return {
                files: nextFiles,
                value: replacedRefs,
                readingViews: latestMeta.readingViews,
                contentIdentities: latestMeta.contentIdentities,
            };
        });
        if (replaced.length > 0) {
            await forgetRecentCopies(replaced);
            return true;
        }
        return false;
    }

    public list() {
        const raw = readRawRecentFilesPayload();
        return parseRecentFilesPayload(raw).slice(0, RECENT_FILES_LIMIT);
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
        await runSerializedRecentFilesStorageMutation(async (currentFiles) => {
            const { readingViews, contentIdentities } = readStoredRecentEntryMetadata();
            if (currentFiles.some((file) => file.originalPath === ref)) {
                readingViews.set(ref, { view, sourceWitness });
                if (!contentIdentities.has(ref)) {
                    const refId = tryBrowserDocumentRefId(ref);
                    const hasDjvuGroup = refId !== null && (await hasBrowserDjvuComponentGroupKey(refId).catch(() => false));
                    if (!hasDjvuGroup) {
                        const proven = normalizeProvenContentIdentity(sourceWitness);
                        if (proven) {
                            contentIdentities.set(ref, proven);
                        }
                    }
                }
            }
            return { files: currentFiles, value: undefined, readingViews, contentIdentities };
        });
    }

    /** The view a reader left `ref` at, if its source is still the file `sourceWitness` names. */
    public readReadingView(ref: string, sourceWitness: string) {
        const stored = readStoredRecentEntryMetadata().readingViews.get(ref);
        return stored && sameWitness(stored.sourceWitness, sourceWitness) ? stored.view : null;
    }

    public async clear() {
        await runSerializedRecentFilesStorageMutation(() => ({ files: [], value: undefined }));
        await forgetRecentCopies();
    }
}
