import { RECENT_FILES_LIMIT, type IRecentFile } from '@contracts/shared';
import { take } from 'es-toolkit/array';
import { inferDocumentRefBackend, parseDocumentRef, type TDocumentBackend } from '@contracts/documentRef';
import { parseEpochMs } from '@contracts/timestamps';
import { isRecord } from '@contracts/runtimeGuards';
import { readLocalStorageItem, safeSetLocalStorageItem } from '@app/utils/localStorage';
import { BROWSER_RECENT_FILES_STORAGE_KEY, expireBrowserCookie, readBrowserCookieValue } from '@app/utils/browserRuntimePersistence';
import * as v from 'valibot';

// Legacy cookie key retained for one-release read-only backfill into localStorage.
export const RECENT_FILES_COOKIE_KEY = 'evb_viewer_recent_files';
export { RECENT_FILES_LIMIT };
// Browser lists written before Recent kept desktop's ten held up to 30. They
// are read whole, so their documents stay protected until a change to the
// list trims it and releases the rest.
const RECENT_FILES_STORED_LIMIT = 30;

interface IRecentFilesCookieSnapshot {
    recentFiles: IRecentFile[];
    hasSnapshot: boolean;
    truncated: boolean;
}

function normalizeRecentFileBackend(value: unknown, originalPath: unknown): TDocumentBackend | null {
    if (value === 'browser' || value === 'electron') {
        return value;
    }
    const documentRef = parseDocumentRef(originalPath);
    if (documentRef === null) {
        return null;
    }

    const inferred = inferDocumentRefBackend(documentRef);
    return inferred === 'unknown' ? null : inferred;
}

const recentFileRecordSchema = v.pipe(
    v.object({
        originalPath: v.optional(v.unknown()),
        fileName: v.optional(v.unknown()),
        timestamp: v.optional(v.unknown()),
        backend: v.optional(v.unknown()),
        fileSize: v.optional(v.unknown()),
        modifiedAt: v.optional(v.unknown()),
    }),
    // Document references, backend inference and legacy optional values need domain normalization.
    v.transform((value) => {
        const originalPath = typeof value.originalPath === 'string' ? value.originalPath : null;
        const fileName = typeof value.fileName === 'string' ? value.fileName : null;
        const timestamp = typeof value.timestamp === 'number' && Number.isFinite(value.timestamp) ? value.timestamp : null;
        const backend = normalizeRecentFileBackend(value.backend, originalPath);
        const documentRef = parseDocumentRef(originalPath);
        const parsedTimestamp = parseEpochMs(timestamp);
        const modifiedAt = typeof value.modifiedAt === 'number' && Number.isFinite(value.modifiedAt) ? value.modifiedAt : null;
        const parsedModifiedAt = modifiedAt === null ? null : parseEpochMs(modifiedAt);
        if (
            !documentRef ||
            !fileName ||
            parsedTimestamp === null ||
            backend === null ||
            (parsedModifiedAt === null && modifiedAt !== null)
        ) {
            return null;
        }
        const fileSize = typeof value.fileSize === 'number' && Number.isFinite(value.fileSize) ? value.fileSize : null;
        return {
            originalPath: documentRef,
            backend,
            fileName,
            timestamp: parsedTimestamp,
            ...(fileSize === null ? {} : { fileSize }),
            ...(parsedModifiedAt === null ? {} : { modifiedAt: parsedModifiedAt }),
        };
    }),
    v.check((value) => value !== null),
    v.transform((value) => value as NonNullable<typeof value>),
);

const recentFileTupleSchema = v.pipe(
    v.array(v.unknown()),
    v.transform((tuple) => {
        const originalPath = tuple[0];
        const fileName = tuple[1];
        const timestamp = tuple[2];
        const fileSize = tuple[3];
        const backend = normalizeRecentFileBackend(tuple[4], originalPath);
        const modifiedAt = tuple[5];
        const documentRef = parseDocumentRef(originalPath);
        const parsedTimestamp = parseEpochMs(timestamp);
        const parsedModifiedAt = modifiedAt === undefined || modifiedAt === null ? undefined : parseEpochMs(modifiedAt);
        if (
            documentRef === null ||
            typeof fileName !== 'string' ||
            parsedTimestamp === null ||
            backend === null ||
            parsedModifiedAt === null
        ) {
            return null;
        }
        return {
            originalPath: documentRef,
            backend,
            fileName,
            timestamp: parsedTimestamp,
            ...(typeof fileSize === 'number' ? { fileSize } : {}),
            ...(parsedModifiedAt === undefined ? {} : { modifiedAt: parsedModifiedAt }),
        };
    }),
    v.check((value) => value !== null),
    v.transform((value) => value as NonNullable<typeof value>),
);

const recentFileCandidateSchema = v.union([recentFileRecordSchema, recentFileTupleSchema]);
const recentFilesSchema = v.array(recentFileCandidateSchema);
const legacyRecentFilesCookieSchema = v.object({
    v: v.literal(1),
    t: v.boolean(),
    f: recentFilesSchema,
});
const recentFilesStorageEnvelopeSchema = v.object({
    truncated: v.optional(v.unknown()),
    files: v.optional(v.unknown()),
});
const recentFilesCookieEnvelopeSchema = v.object({
    f: v.optional(v.unknown()),
    files: v.optional(v.unknown()),
    t: v.optional(v.unknown()),
    truncated: v.optional(v.unknown()),
});

type TNormalizedRecentFile = v.InferOutput<typeof recentFileCandidateSchema>;

function normalizeRecentFileTuple(value: unknown): IRecentFile | null {
    const result = v.safeParse(recentFileTupleSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

function normalizeRecentFilesCollection(value: unknown) {
    if (!Array.isArray(value)) {
        return [];
    }

    const recentFiles: IRecentFile[] = [];
    const seenPaths = new Set<string>();
    const values: unknown[] = value;

    for (const candidateValue of values) {
        const candidate = normalizeRecentFile(candidateValue) ?? normalizeRecentFileTuple(candidateValue);
        if (!candidate || seenPaths.has(candidate.originalPath)) {
            continue;
        }

        seenPaths.add(candidate.originalPath);
        recentFiles.push(candidate);
        if (recentFiles.length >= RECENT_FILES_STORED_LIMIT) {
            break;
        }
    }

    return recentFiles;
}

function parseJsonValue(raw: string | null | undefined): unknown {
    if (!raw) {
        return null;
    }
    try {
        return JSON.parse(raw);
    } catch {
        return null;
    }
}

function parseStrictRecentFilesSnapshot(collection: unknown, truncated: boolean): IRecentFilesCookieSnapshot {
    const parsed = v.safeParse(recentFilesSchema, collection, { abortEarly: true });
    if (!parsed.success) {
        return {
            recentFiles: [],
            hasSnapshot: false,
            truncated: false,
        };
    }
    return {
        recentFiles: normalizeNormalizedRecentFiles(parsed.output),
        hasSnapshot: true,
        truncated,
    };
}

export function parseLegacyRecentFilesCookieSnapshot(raw: string | null | undefined) {
    const parsed = parseJsonValue(raw);
    const decoded = v.safeParse(legacyRecentFilesCookieSchema, parsed, { abortEarly: true });
    if (!decoded.success) {
        return parseStrictRecentFilesSnapshot(null, false);
    }
    return {
        recentFiles: normalizeNormalizedRecentFiles(decoded.output.f),
        hasSnapshot: true,
        truncated: decoded.output.t,
    };
}

export function parseRecentFilesStorageSnapshot(raw: string | null | undefined) {
    const parsed = parseJsonValue(raw);
    if (Array.isArray(parsed)) {
        return parseStrictRecentFilesSnapshot(parsed, false);
    }
    if (isRecord(parsed)) {
        const decoded = v.safeParse(recentFilesStorageEnvelopeSchema, parsed, { abortEarly: true });
        if (decoded.success && decoded.output.truncated === true && Array.isArray(decoded.output.files)) {
            return parseStrictRecentFilesSnapshot(decoded.output.files, true);
        }
    }
    return parseStrictRecentFilesSnapshot(null, false);
}

function normalizeRecentFile(value: unknown): IRecentFile | null {
    const result = v.safeParse(recentFileRecordSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

function normalizeNormalizedRecentFiles(value: TNormalizedRecentFile[]) {
    const recentFiles: IRecentFile[] = [];
    const seenPaths = new Set<string>();
    for (const candidate of value) {
        if (seenPaths.has(candidate.originalPath)) {
            continue;
        }
        seenPaths.add(candidate.originalPath);
        recentFiles.push(candidate);
        if (recentFiles.length >= RECENT_FILES_STORED_LIMIT) {
            break;
        }
    }
    return recentFiles;
}

export function parseRecentFilesPayload(raw: string | null | undefined) {
    if (!raw) {
        return [];
    }

    try {
        const parsed: unknown = JSON.parse(raw);
        if (Array.isArray(parsed)) {
            return normalizeRecentFilesCollection(parsed);
        }

        if (!isRecord(parsed)) {
            return [];
        }

        const envelope = v.safeParse(recentFilesCookieEnvelopeSchema, parsed, { abortEarly: true });
        return normalizeRecentFilesCollection(
            envelope.success ? (Array.isArray(envelope.output.f) ? envelope.output.f : envelope.output.files) : undefined,
        );
    } catch {
        return [];
    }
}

export function readBrowserRecentFilesSnapshot(rawCookieOverride?: string | null): IRecentFilesCookieSnapshot {
    // On the client, localStorage is canonical. A valid list resolves at once,
    // an absent list resolves as empty (after one-release legacy cookie backfill),
    // and any retired SSR cookie is expired.
    let backfillStorage = false;
    let storageAbsent = false;
    if (typeof window !== 'undefined') {
        const stored = readLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY);
        if (stored.status === 'present') {
            const storageSnapshot = parseRecentFilesStorageSnapshot(stored.value);
            if (storageSnapshot.hasSnapshot) {
                expireBrowserCookie(RECENT_FILES_COOKIE_KEY);
                return storageSnapshot;
            }
        }
        storageAbsent = stored.status === 'absent';
        // The list is what keeps Recent documents stored. A list the strict snapshot parser refuses but the
        // store's own reader still reads is kept; the legacy cookie replaces only an absent or empty one.
        backfillStorage = storageAbsent || (stored.status === 'present' && parseRecentFilesPayload(stored.value).length === 0);
    }

    const rawCookie = rawCookieOverride !== undefined ? rawCookieOverride : readBrowserCookieValue(RECENT_FILES_COOKIE_KEY);
    const cookieSnapshot = parseLegacyRecentFilesCookieSnapshot(rawCookie);
    if (cookieSnapshot.hasSnapshot) {
        if (backfillStorage) {
            safeSetLocalStorageItem(
                BROWSER_RECENT_FILES_STORAGE_KEY,
                cookieSnapshot.truncated
                    ? JSON.stringify({
                          files: cookieSnapshot.recentFiles,
                          truncated: true,
                      })
                    : serializeRecentFilesPayload(cookieSnapshot.recentFiles),
            );
        }
        expireBrowserCookie(RECENT_FILES_COOKIE_KEY);
        return cookieSnapshot;
    }

    if (rawCookie !== null && rawCookie !== undefined) {
        expireBrowserCookie(RECENT_FILES_COOKIE_KEY);
    }

    return {
        recentFiles: [],
        hasSnapshot: storageAbsent,
        truncated: false,
    };
}

export function serializeRecentFilesPayload(recentFiles: IRecentFile[]) {
    return JSON.stringify(take(recentFiles, RECENT_FILES_STORED_LIMIT));
}
