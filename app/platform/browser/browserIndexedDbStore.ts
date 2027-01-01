/** Returns the global IndexedDB factory when browser policy allows access. */
export function getBrowserIndexedDbFactory(): IDBFactory | null {
    try {
        return typeof indexedDB === 'undefined' ? null : indexedDB;
    } catch {
        return null;
    }
}

interface IBrowserIndexedDbStoreOptions {
    readonly dbName: string;
    readonly storeName: string;
    readonly label: string;
    readonly wrapError?: (message: string, cause?: unknown) => Error;
}

/** Owns one single-store IndexedDB connection, resetting on close/versionchange/factory change and retrying once on InvalidStateError. */
export function createBrowserIndexedDbStore({ dbName, storeName, label, wrapError }: IBrowserIndexedDbStoreOptions) {
    let databaseFactory: IDBFactory | null = null;
    let database: Promise<IDBDatabase> | null = null;
    const toError = (message: string, cause?: unknown) =>
        wrapError ? wrapError(message, cause) : cause instanceof Error || cause instanceof DOMException ? cause : new Error(message);
    const clearCached = (factory: IDBFactory) => {
        if (databaseFactory === factory) {
            database = null;
        }
    };
    function openDatabase(): Promise<IDBDatabase> {
        const factory = getBrowserIndexedDbFactory();
        if (!factory) {
            return Promise.reject(toError(`IndexedDB is unavailable for ${label}`));
        }
        if (databaseFactory !== factory) {
            databaseFactory = factory;
            database = null;
        }
        database ??= new Promise<IDBDatabase>((resolve, reject) => {
            let request: IDBOpenDBRequest;
            try {
                request = factory.open(dbName, 1);
            } catch (error) {
                reject(toError(`${label} could not open`, error));
                return;
            }
            request.onupgradeneeded = () => {
                if (!request.result.objectStoreNames.contains(storeName)) {
                    request.result.createObjectStore(storeName);
                }
            };
            request.onsuccess = () => {
                const db = request.result;
                db.onclose = () => clearCached(factory);
                db.onversionchange = () => {
                    db.close();
                    clearCached(factory);
                };
                resolve(db);
            };
            request.onerror = () => reject(toError(`${label} could not open`, request.error));
            request.onblocked = () => reject(toError(`${label} open was blocked`));
        }).catch((error: unknown) => {
            clearCached(factory);
            throw error;
        });
        return database;
    }
    async function run<T>(mode: IDBTransactionMode, operation: (store: IDBObjectStore) => IDBRequest<T>): Promise<T> {
        let transaction: IDBTransaction;
        let request: IDBRequest<T>;
        for (let attempt = 0; ; attempt += 1) {
            const db = await openDatabase();
            try {
                transaction = db.transaction(storeName, mode);
                request = operation(transaction.objectStore(storeName));
                break;
            } catch (error) {
                const isClosed = (error instanceof DOMException || error instanceof Error) && error.name === 'InvalidStateError';
                if (attempt === 0 && isClosed) {
                    database = null;
                    continue;
                }
                throw toError(`${label} refused a transaction`, error);
            }
        }
        return new Promise<T>((resolve, reject) => {
            let settled = false;
            const fail = (message: string, cause: unknown) => {
                if (!settled) {
                    settled = true;
                    reject(toError(message, cause));
                }
            };
            request.onerror = () => fail(`${label} refused a request`, request.error ?? transaction.error);
            transaction.oncomplete = () => {
                if (!settled) {
                    settled = true;
                    resolve(request.result);
                }
            };
            transaction.onerror = () => fail(`${label} refused a transaction`, transaction.error ?? request.error);
            transaction.onabort = () => fail(`${label} aborted a transaction`, transaction.error ?? request.error);
        });
    }
    return { run };
}
