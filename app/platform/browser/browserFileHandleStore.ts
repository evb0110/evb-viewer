// File handles cannot be written to files, so the handles that destinations and Recent Files name live in
// one small IndexedDB store, keyed by the id a `handle:<id>` destination names. The old document database
// is left untouched.
import { createBrowserIndexedDbStore } from '@app/platform/browser/browserIndexedDbStore';

const DB_NAME = 'evb-viewer-file-handles';
const STORE = 'handles';

export interface IStoredFileHandle {
    handle: FileSystemFileHandle;
    name: string;
}

const store = createBrowserIndexedDbStore({
    dbName: DB_NAME,
    storeName: STORE,
    label: 'The file handle store',
});

export const fileHandleStore = {
    get: (key: string) => store.run<IStoredFileHandle | undefined>('readonly', (objectStore) => objectStore.get(key)),
    put: (key: string, value: IStoredFileHandle) =>
        store.run('readwrite', (objectStore) => objectStore.put(value, key)).then(() => undefined),
    delete: (key: string) => store.run('readwrite', (objectStore) => objectStore.delete(key)).then(() => undefined),
    keys: () =>
        store.run('readonly', (objectStore) => objectStore.getAllKeys()).then((keys) => keys.filter((key) => typeof key === 'string')),
};
