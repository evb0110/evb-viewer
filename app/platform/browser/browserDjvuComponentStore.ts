import { createContentHasher } from '@document-store/contentWitness';
import { isRecord } from '@contracts/runtimeGuards';
import { blobContentWitness } from '@app/platform/browser/browserStorePort';
import { getErrorMessage } from '@app/utils/error';

export const DJVU_COMPONENT_DB_NAME = 'evb-viewer-djvu-components';
export const DJVU_COMPONENT_STORE_NAME = 'groups';
export const DJVU_COMPONENT_GROUP_LOCK_PREFIX = 'evb-djvu-components:';

const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/u;

export interface IStoredDjvuComponentGroup {
    indexDigest: string;
    files: File[];
}

export interface IBrowserDjvuGroupReadLease {
    readonly id: string;
    release: (options?: { skipCleanup?: boolean }) => void;
    waitForRelease: () => Promise<void>;
}

export class BrowserDjvuComponentStorageError extends Error {
    public constructor(message: string, cause?: unknown) {
        super(cause === undefined ? message : `${message}: ${getErrorMessage(cause)}`);
        this.name = 'BrowserDjvuComponentStorageError';
        this.cause = cause;
    }
}

export const browserDjvuComponentGroupLockName = (id: string) => `${DJVU_COMPONENT_GROUP_LOCK_PREFIX}${id}`;

export function extractBrowserDjvuGroupLockId(lockName: string) {
    return lockName.startsWith(DJVU_COMPONENT_GROUP_LOCK_PREFIX) ? lockName.slice(DJVU_COMPONENT_GROUP_LOCK_PREFIX.length) : null;
}

function getIndexedDbFactory() {
    return typeof indexedDB === 'undefined' ? null : indexedDB;
}

function getLockManager() {
    return typeof navigator === 'undefined' ? undefined : (navigator.locks as LockManager | undefined);
}

/** Deduplicates files by exact `file.name` while preserving original selection order. */
export function dedupeDjvuComponentFiles(files: readonly File[]) {
    const seen = new Set<string>();
    const deduped: File[] = [];
    for (const file of files) {
        if (!seen.has(file.name)) {
            seen.add(file.name);
            deduped.push(file);
        }
    }
    return deduped;
}

function isStoredComponentFile(value: unknown): value is File {
    if (!(value instanceof Blob)) {
        return false;
    }
    const candidate = value as Partial<File>;
    return (
        typeof candidate.name === 'string' &&
        candidate.name.length > 0 &&
        typeof candidate.slice === 'function' &&
        typeof candidate.arrayBuffer === 'function'
    );
}

/** Validates a persisted IndexedDB component group record at the storage trust boundary. */
export function validateStoredDjvuComponentGroup(value: unknown): IStoredDjvuComponentGroup | null {
    if (!isRecord(value)) {
        return null;
    }
    if (typeof value.indexDigest !== 'string' || !SHA256_HEX_PATTERN.test(value.indexDigest)) {
        return null;
    }
    if (!Array.isArray(value.files) || value.files.length === 0) {
        return null;
    }
    const files: File[] = [];
    for (const candidate of value.files) {
        if (!isStoredComponentFile(candidate)) {
            return null;
        }
        files.push(candidate);
    }
    return {
        indexDigest: value.indexDigest,
        files: dedupeDjvuComponentFiles(files),
    };
}

/** Stable lowercase SHA-256 hex digest of bounded indirect DjVu index bytes. */
export async function computeDjvuIndexDigest(indexBytes: Uint8Array) {
    const buffer =
        indexBytes.buffer instanceof ArrayBuffer && indexBytes.byteOffset === 0 && indexBytes.byteLength === indexBytes.buffer.byteLength
            ? indexBytes.buffer
            : indexBytes.slice().buffer;
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', buffer));
    return Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

let databaseFactory: IDBFactory | null = null;
let database: Promise<IDBDatabase> | null = null;

function openDatabase() {
    const factory = getIndexedDbFactory();
    if (!factory) {
        throw new BrowserDjvuComponentStorageError('IndexedDB is unavailable for DjVu component storage');
    }
    if (databaseFactory !== factory) {
        databaseFactory = factory;
        database = null;
    }
    database ??= new Promise<IDBDatabase>((resolve, reject) => {
        let request: IDBOpenDBRequest;
        try {
            request = factory.open(DJVU_COMPONENT_DB_NAME, 1);
        } catch (error) {
            reject(new BrowserDjvuComponentStorageError('The DjVu component store could not open', error));
            return;
        }
        request.onupgradeneeded = () => {
            if (!request.result.objectStoreNames.contains(DJVU_COMPONENT_STORE_NAME)) {
                request.result.createObjectStore(DJVU_COMPONENT_STORE_NAME);
            }
        };
        request.onsuccess = () => {
            const db = request.result;
            db.onclose = () => {
                if (databaseFactory === factory) {
                    database = null;
                }
            };
            db.onversionchange = () => {
                db.close();
                if (databaseFactory === factory) {
                    database = null;
                }
            };
            resolve(db);
        };
        request.onerror = () => {
            reject(new BrowserDjvuComponentStorageError('The DjVu component store could not open', request.error));
        };
        request.onblocked = () => {
            reject(new BrowserDjvuComponentStorageError('The DjVu component store open was blocked'));
        };
    }).catch((error: unknown) => {
        if (databaseFactory === factory) {
            database = null;
        }
        throw error;
    });
    return database;
}

async function runStoreTransaction<T>(mode: IDBTransactionMode, operation: (store: IDBObjectStore) => IDBRequest<T>): Promise<T> {
    const db = await openDatabase();
    let transaction: IDBTransaction;
    let request: IDBRequest<T>;
    try {
        transaction = db.transaction(DJVU_COMPONENT_STORE_NAME, mode);
        request = operation(transaction.objectStore(DJVU_COMPONENT_STORE_NAME));
    } catch (error) {
        throw new BrowserDjvuComponentStorageError('The DjVu component store refused a transaction', error);
    }
    return new Promise<T>((resolve, reject) => {
        let settled = false;
        const fail = (message: string, cause: unknown) => {
            if (settled) {
                return;
            }
            settled = true;
            reject(new BrowserDjvuComponentStorageError(message, cause));
        };
        request.onerror = () => {
            fail('The DjVu component store refused a request', request.error ?? transaction.error);
        };
        transaction.oncomplete = () => {
            if (settled) {
                return;
            }
            settled = true;
            resolve(request.result);
        };
        transaction.onerror = () => {
            fail('The DjVu component store refused a transaction', transaction.error ?? request.error);
        };
        transaction.onabort = () => {
            fail('The DjVu component store aborted a transaction', transaction.error ?? request.error);
        };
    });
}

/** Replaces one indirect DjVu component group in a single readwrite transaction. */
export async function putBrowserDjvuComponentGroup(id: string, group: IStoredDjvuComponentGroup) {
    const normalized: IStoredDjvuComponentGroup = {
        indexDigest: group.indexDigest,
        files: dedupeDjvuComponentFiles(group.files),
    };
    await runStoreTransaction('readwrite', (store) => store.put(normalized, id));
}

/**
 * Reads one indirect DjVu component group. Returns `null` for confirmed absence or an invalid record;
 * throws `BrowserDjvuComponentStorageError` when IndexedDB is unavailable or access itself fails.
 */
export async function getBrowserDjvuComponentGroup(id: string): Promise<IStoredDjvuComponentGroup | null> {
    const stored = await runStoreTransaction<unknown>('readonly', (store) => store.get(id));
    if (stored === undefined) {
        return null;
    }
    return validateStoredDjvuComponentGroup(stored);
}

/**
 * Full content identity of a stored indirect DjVu component group: hashes the index digest together with
 * every sorted component file's name and full `content-v2:` byte witness so two indirect documents with
 * matching index or file sizes but different component pages never collide.
 */
export async function computeDjvuComponentGroupContentIdentity(
    id: string,
    options?: { background?: boolean; signal?: AbortSignal },
): Promise<string | null> {
    if (!getIndexedDbFactory() || options?.signal?.aborted) {
        return null;
    }
    const group = await getBrowserDjvuComponentGroup(id).catch(() => null);
    if (!group || options?.signal?.aborted) {
        return null;
    }
    const sorted = [...group.files].sort((left, right) => (left.name < right.name ? -1 : left.name > right.name ? 1 : 0));
    const parts: string[] = [group.indexDigest];
    for (const file of sorted) {
        if (options?.signal?.aborted) {
            return null;
        }
        parts.push(`${file.name}\0${await blobContentWitness(file, options)}`);
    }
    if (options?.signal?.aborted) {
        return null;
    }
    const hasher = createContentHasher();
    await hasher.update(new TextEncoder().encode(parts.join('\n')));
    const digest = (await hasher.finish()).split(':')[2];
    return digest ? `djvu-group-v1:${digest}` : null;
}

/** Key-only presence check that never materializes stored blobs. */
export async function hasBrowserDjvuComponentGroupKey(id: string) {
    if (!getIndexedDbFactory()) {
        return false;
    }
    const key = await runStoreTransaction<IDBValidKey | undefined>('readonly', (store) => store.getKey(id));
    return key !== undefined;
}

/** Key-only enumeration for clear and startup reconciliation. */
export async function listBrowserDjvuComponentGroupKeys() {
    if (!getIndexedDbFactory()) {
        return [];
    }
    const keys = await runStoreTransaction<IDBValidKey[]>('readonly', (store) => store.getAllKeys());
    return keys.filter((key) => typeof key === 'string');
}

export async function deleteBrowserDjvuComponentGroup(id: string) {
    if (!getIndexedDbFactory()) {
        return;
    }
    await runStoreTransaction('readwrite', (store) => store.delete(id));
}

interface ILocalReaderEntry {
    count: number;
    granted: Promise<void>;
    done: Promise<void>;
    releaseLock: (() => void) | null;
    released: boolean;
}

const activeLocalReaders = new Map<string, ILocalReaderEntry>();
const lastReaderReleasedListeners = new Set<(id: string, lockReleased: Promise<void>) => void>();

export function onBrowserDjvuLastReaderReleased(listener: (id: string, lockReleased: Promise<void>) => void) {
    lastReaderReleasedListeners.add(listener);
    return () => {
        lastReaderReleasedListeners.delete(listener);
    };
}

export function getLocalActiveDjvuGroupIds() {
    return Array.from(activeLocalReaders.keys());
}

export function hasLocalActiveDjvuGroupReader(id: string) {
    return activeLocalReaders.has(id);
}

/**
 * Acquires a shared cross-window reader lock for `id`, reference-counted within this window.
 * When the last local reader releases, listeners are notified so in-memory File snapshots drop
 * and deferred conditional deletion can run once the shared Web Lock has released.
 */
export async function acquireBrowserDjvuGroupReadLock(id: string): Promise<IBrowserDjvuGroupReadLease> {
    let entry = activeLocalReaders.get(id);
    if (!entry) {
        const locks = getLockManager();
        const created: ILocalReaderEntry = {
            count: 0,
            granted: Promise.resolve(),
            done: Promise.resolve(),
            releaseLock: null,
            released: false,
        };
        if (locks) {
            const grantedDeferred = Promise.withResolvers<void>();
            const heldDeferred = Promise.withResolvers<void>();
            created.granted = grantedDeferred.promise;
            created.releaseLock = () => heldDeferred.resolve();
            created.done = locks
                .request(browserDjvuComponentGroupLockName(id), { mode: 'shared' }, () => {
                    grantedDeferred.resolve();
                    if (created.released) {
                        return undefined;
                    }
                    return heldDeferred.promise;
                })
                .catch((error: unknown) => {
                    grantedDeferred.reject(error);
                });
        }
        entry = created;
        activeLocalReaders.set(id, created);
    }
    entry.count += 1;
    let leaseReleased = false;
    const release = (options?: { skipCleanup?: boolean }) => {
        if (leaseReleased) {
            return;
        }
        leaseReleased = true;
        entry.count -= 1;
        if (entry.count > 0) {
            return;
        }
        entry.released = true;
        if (activeLocalReaders.get(id) === entry) {
            activeLocalReaders.delete(id);
        }
        entry.releaseLock?.();
        if (!options?.skipCleanup) {
            for (const listener of lastReaderReleasedListeners) {
                listener(id, entry.done);
            }
        }
    };
    try {
        await entry.granted;
    } catch (error) {
        release();
        throw error;
    }
    return {
        id,
        release,
        waitForRelease: () => entry.done.catch(() => undefined),
    };
}

/**
 * Runs `deleteIfUnretained` while holding a nonblocking exclusive Web Lock for `id`.
 * The callback receives `performDelete` so it can hold the Recent lock across both root re-check
 * and IndexedDB transaction completion. Without Web Locks, defers deletion rather than risking
 * deleting a group another window is reading.
 */
export async function tryDeleteBrowserDjvuComponentGroup(
    id: string,
    deleteIfUnretained: (id: string, performDelete: () => Promise<void>) => Promise<boolean>,
) {
    if (!getIndexedDbFactory()) {
        return false;
    }
    const locks = getLockManager();
    if (!locks || activeLocalReaders.has(id)) {
        return false;
    }
    return locks.request(browserDjvuComponentGroupLockName(id), { mode: 'exclusive', ifAvailable: true }, async (lock) => {
        if (!lock || activeLocalReaders.has(id)) {
            return false;
        }
        return deleteIfUnretained(id, () => deleteBrowserDjvuComponentGroup(id));
    });
}

/** Rolls back a newly created group whose pick failed before entering Recent or another window. */
export async function rollbackNewBrowserDjvuComponentGroup(id: string) {
    if (!getIndexedDbFactory() || activeLocalReaders.has(id)) {
        return;
    }
    const locks = getLockManager();
    if (!locks) {
        await deleteBrowserDjvuComponentGroup(id).catch(() => undefined);
        return;
    }
    await locks
        .request(browserDjvuComponentGroupLockName(id), { mode: 'exclusive', ifAvailable: true }, async (lock) => {
            if (!lock || activeLocalReaders.has(id)) {
                return;
            }
            await deleteBrowserDjvuComponentGroup(id);
        })
        .catch(() => undefined);
}
