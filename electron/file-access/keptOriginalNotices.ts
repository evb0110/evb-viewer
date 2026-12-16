import { AsyncLocalStorage } from 'node:async_hooks';
import { access, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { app } from 'electron';
import { isRecord } from '@contracts/runtimeGuards';
import { safeJsonParse } from '@contracts/safeJsonParse';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';
import { writeJsonAtomic } from '@electron/utils/atomicReplace';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const log = createLogger('kept-original-notices');
let pendingUpdate: Promise<unknown> = Promise.resolve();
let noticesGeneration = 0;
let cachedNotices: { path: string; generation: number; map: ReadonlyMap<string, string> } | null = null;
let inFlightNoticesRead: { path: string; generation: number; promise: Promise<ReadonlyMap<string, string>> } | null = null;
const readBatchStorage = new AsyncLocalStorage<{
    path: string | null;
    generation: number;
    promise: Promise<ReadonlyMap<string, string>> | null;
}>();

function getNoticesPath() {
    return join(app.getPath('userData'), 'kept-original-notices.json');
}

function warnNoticesFailure(message: string, originalPath: string, error: unknown) {
    if (isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError')) {
        return;
    }
    log.warn(message, { path: getNoticesPath(), originalPath, error: getErrorMessage(error) });
}

// Only a missing file holds no notices. Any other failure rejects, so an update never writes over notices it could not read.
async function readNotices() {
    const value = safeJsonParse(
        await readFile(getNoticesPath(), 'utf8').catch((error: unknown) => {
            if (isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError')) {
                return '{}';
            }
            throw error;
        }),
    );
    return new Map(isRecord(value) ? Object.entries(value).filter((entry): entry is [string, string] => typeof entry[1] === 'string') : []);
}

function readNoticesCoalesced(): Promise<ReadonlyMap<string, string>> {
    const storagePath = getNoticesPath();
    if (cachedNotices !== null && cachedNotices.path === storagePath && cachedNotices.generation === noticesGeneration) {
        return Promise.resolve(cachedNotices.map);
    }

    const batch = readBatchStorage.getStore();
    if (batch) {
        if (batch.promise && batch.path === storagePath && batch.generation === noticesGeneration) {
            return batch.promise;
        }
        const generation = noticesGeneration;
        batch.path = storagePath;
        batch.generation = generation;
        batch.promise = readNotices().then((map) => {
            if (noticesGeneration === generation && getNoticesPath() === storagePath) {
                cachedNotices = { path: storagePath, generation, map };
            }
            return map;
        });
        return batch.promise;
    }

    if (inFlightNoticesRead && inFlightNoticesRead.path === storagePath && inFlightNoticesRead.generation === noticesGeneration) {
        return inFlightNoticesRead.promise;
    }

    const generation = noticesGeneration;
    const promise = readNotices()
        .then((map) => {
            if (noticesGeneration === generation && getNoticesPath() === storagePath) {
                cachedNotices = { path: storagePath, generation, map };
            }
            return map;
        })
        .finally(() => {
            if (inFlightNoticesRead?.promise === promise) {
                inFlightNoticesRead = null;
            }
        });
    inFlightNoticesRead = {
        path: storagePath,
        generation,
        promise,
    };
    return promise;
}

/** Shares one `kept-original-notices.json` read across every lookup inside `action`, invalidating if a write occurs. */
export function withKeptOriginalReadBatch<T>(action: () => Promise<T>) {
    return readBatchStorage.run(
        {
            path: null,
            generation: noticesGeneration,
            promise: null,
        },
        action,
    );
}

// One change at a time, so a later write never drops an earlier notice.
function updateNotices<T>(update: (notices: Map<string, string>) => T) {
    const next = pendingUpdate.then(async () => {
        const storagePath = getNoticesPath();
        const notices = await readNotices();
        const result = update(notices);
        await writeJsonAtomic(storagePath, Object.fromEntries(notices), { markMutationCommitStarted: false });
        noticesGeneration += 1;
        cachedNotices = {
            path: storagePath,
            generation: noticesGeneration,
            map: new Map(notices),
        };
        inFlightNoticesRead = null;
        return result;
    });
    pendingUpdate = next.catch(() => undefined);
    return next;
}

/**
 * Remembers that an interrupted or refused save kept `keptPath` beside `originalPath`, so every open of that PDF tells
 * the person until they dismiss it. A notice that cannot be stored is only logged: it never fails the save or recovery.
 */
export async function rememberKeptOriginal(originalPath: string, keptPath: string) {
    await updateNotices((notices) => notices.set(normalizePathForLookup(originalPath), keptPath)).catch((error: unknown) => {
        warnNoticesFailure('Could not remember a file recovery kept beside a PDF', originalPath, error);
    });
}

/** The file kept beside `originalPath`, while it is there to open. A notice recorded before its move stays for when it lands. */
export async function findKeptOriginal(originalPath: string) {
    const notices = await readNoticesCoalesced().catch((error: unknown) => {
        warnNoticesFailure('Could not read kept-original notices', originalPath, error);
        return new Map<string, string>();
    });
    const keptPath = notices.get(normalizePathForLookup(originalPath));
    if (keptPath === undefined) {
        return undefined;
    }
    return access(keptPath).then(
        () => keptPath,
        () => undefined,
    );
}

/** Forgets the notice for `originalPath` once the person has dismissed it. */
export async function forgetKeptOriginal(originalPath: string) {
    await updateNotices((notices) => notices.delete(normalizePathForLookup(originalPath))).catch((error: unknown) => {
        warnNoticesFailure('Could not dismiss a kept-original notice', originalPath, error);
    });
}
