import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import { BrowserRecentFilesStorageUnavailableError, BrowserRecentFilesStore } from '@app/platform/browser/browserRecentFilesStore';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import {
    acquireBrowserDjvuGroupReadLock,
    browserDjvuComponentGroupLockName,
    DJVU_COMPONENT_DB_NAME,
    getBrowserDjvuComponentGroup,
    listBrowserDjvuComponentGroupKeys,
    putBrowserDjvuComponentGroup,
} from '@app/platform/browser/browserDjvuComponentStore';
import { acquireBrowserDjvuDirectOpenLease } from '@app/platform/browser-api/browserDjvuComponents';
import { reconcileBrowserDjvuComponentGroups } from '@app/platform/browser/browserRecentSourceRoots';
import { FakeIndexedDbFactory, FakeLockManager } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import { RECENT_FILES_LIMIT } from '@contracts/shared';
import { requireDocumentRef } from '@contracts/documentRef';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';

const SAMPLE_DIGEST = 'a'.repeat(64);
const sampleGroup = () => ({
    indexDigest: SAMPLE_DIGEST,
    files: [new File([Uint8Array.of(1, 2, 3, 4)], 'page-1.djvu')],
});

describe('BrowserRecentFilesStore', () => {
    let fakeIdb: FakeIndexedDbFactory;
    let fakeLocks: FakeLockManager;

    beforeEach(() => {
        const storage = new Map<string, string>();
        const localStorage = {
            getItem: vi.fn((key: string) => storage.get(key) ?? null),
            removeItem: vi.fn((key: string) => {
                storage.delete(key);
            }),
            setItem: vi.fn((key: string, value: string) => {
                storage.set(key, value);
            }),
        };
        fakeIdb = new FakeIndexedDbFactory();
        fakeLocks = new FakeLockManager();
        vi.stubGlobal('localStorage', localStorage);
        vi.stubGlobal('window', { localStorage });
        vi.stubGlobal('document', { cookie: '' });
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', { locks: fakeLocks });
    });

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('leaves the list as it was when the recent-file write fails', async () => {
        const existingRecentFiles = Array.from({ length: RECENT_FILES_LIMIT }, (_, index) => ({
            originalPath: `browser://documents/${index}.pdf`,
            backend: 'browser' as const,
            fileName: `${index}.pdf`,
            timestamp: index,
            fileSize: 1,
        }));
        globalThis.localStorage.setItem(BROWSER_RECENT_FILES_STORAGE_KEY, JSON.stringify(existingRecentFiles));
        vi.mocked(globalThis.localStorage.setItem).mockImplementation(() => {
            throw new Error('quota exceeded');
        });
        const store = new BrowserRecentFilesStore();

        await expect(store.touch(requireDocumentRef('browser://documents/new/new.pdf'), 'new.pdf', 1)).rejects.toBeInstanceOf(
            BrowserRecentFilesStorageUnavailableError,
        );

        expect(JSON.parse(globalThis.localStorage.getItem(BROWSER_RECENT_FILES_STORAGE_KEY)!)).toEqual(existingRecentFiles);
    });

    it('deletes evicted indirect DjVu component group at entry 11 and preserves kept entries and failed writes', async () => {
        const store = new BrowserRecentFilesStore();
        const refs = Array.from({ length: RECENT_FILES_LIMIT + 1 }, (_, index) =>
            createBrowserDocumentRef(`book-${index}.djvu`, `djvu-id-${index}`),
        );
        await putBrowserDjvuComponentGroup('djvu-id-0', sampleGroup());
        await putBrowserDjvuComponentGroup('djvu-id-1', sampleGroup());
        for (let index = 0; index < RECENT_FILES_LIMIT; index += 1) {
            await store.touch(refs[index]!, `book-${index}.djvu`, 100);
        }
        expect(await getBrowserDjvuComponentGroup('djvu-id-0')).not.toBeNull();

        // Failed write at entry 11 must preserve the oldest group.
        vi.mocked(globalThis.localStorage.setItem).mockImplementationOnce(() => {
            throw new Error('quota exceeded');
        });
        await expect(store.touch(refs[RECENT_FILES_LIMIT]!, `book-${RECENT_FILES_LIMIT}.djvu`, 100)).rejects.toBeInstanceOf(
            BrowserRecentFilesStorageUnavailableError,
        );
        expect(await getBrowserDjvuComponentGroup('djvu-id-0')).not.toBeNull();

        // Successful write at entry 11 evicts djvu-id-0 and deletes its group, keeping djvu-id-1.
        await store.touch(refs[RECENT_FILES_LIMIT]!, `book-${RECENT_FILES_LIMIT}.djvu`, 100);
        expect(await getBrowserDjvuComponentGroup('djvu-id-0')).toBeNull();
        expect(await getBrowserDjvuComponentGroup('djvu-id-1')).not.toBeNull();
    });

    it('removes and clears unretained DjVu component groups while protecting groups held by live readers', async () => {
        const store = new BrowserRecentFilesStore();
        const heldRef = createBrowserDocumentRef('held.djvu', 'djvu-held');
        const idleRef = createBrowserDocumentRef('idle.djvu', 'djvu-idle');
        const otherWindowRef = createBrowserDocumentRef('remote.djvu', 'djvu-remote');

        await putBrowserDjvuComponentGroup('djvu-held', sampleGroup());
        await putBrowserDjvuComponentGroup('djvu-idle', sampleGroup());
        await putBrowserDjvuComponentGroup('djvu-remote', sampleGroup());
        await store.touch(heldRef, 'held.djvu', 55);
        await store.touch(idleRef, 'idle.djvu', 55);
        await store.touch(otherWindowRef, 'remote.djvu', 55);

        // Hold a local reader lease on djvu-held and a cross-window shared lock on djvu-remote.
        const localLease = await acquireBrowserDjvuGroupReadLock('djvu-held');
        fakeLocks.holdElsewhere(browserDjvuComponentGroupLockName('djvu-remote'), 'shared');

        // Removing idleRef deletes only djvu-idle.
        await store.remove(idleRef);
        expect(await getBrowserDjvuComponentGroup('djvu-idle')).toBeNull();
        expect(await getBrowserDjvuComponentGroup('djvu-held')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('djvu-remote')).not.toBeNull();

        // Clear History must finish immediately without waiting for live readers, keeping both held groups.
        await store.clear();
        expect(store.list()).toEqual([]);
        expect(await getBrowserDjvuComponentGroup('djvu-held')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('djvu-remote')).not.toBeNull();

        // Releasing the last local reader triggers deferred conditional deletion for djvu-held.
        localLease.release();
        await expect.poll(async () => getBrowserDjvuComponentGroup('djvu-held')).toBeNull();
        // Cross-window reader still protects djvu-remote.
        expect(await getBrowserDjvuComponentGroup('djvu-remote')).not.toBeNull();
        fakeLocks.releaseElsewhere(browserDjvuComponentGroupLockName('djvu-remote'));
    });

    it('keeps a group when re-added to Recent before deferred deletion runs and defers deletion without Web Locks', async () => {
        const store = new BrowserRecentFilesStore();
        const ref = createBrowserDocumentRef('readded.djvu', 'djvu-readded');
        await putBrowserDjvuComponentGroup('djvu-readded', sampleGroup());
        await store.touch(ref, 'readded.djvu', 55);

        const lease = await acquireBrowserDjvuGroupReadLock('djvu-readded');
        await store.remove(ref);
        expect(await getBrowserDjvuComponentGroup('djvu-readded')).not.toBeNull();

        // Re-add before releasing the reader -> re-add wins on last-reader conditional deletion.
        await store.touch(ref, 'readded.djvu', 55);
        lease.release();
        await lease.waitForRelease();
        await reconcileBrowserDjvuComponentGroups();
        expect(await getBrowserDjvuComponentGroup('djvu-readded')).not.toBeNull();

        // Without Web Locks, unsafe cross-window IDB deletion is postponed.
        vi.stubGlobal('navigator', {});
        await store.clear();
        expect(await listBrowserDjvuComponentGroupKeys()).toEqual(['djvu-readded']);
    });

    it('holds the Recent lock through IDB delete completion and protects a direct-open lease before Recent republish', async () => {
        const store = new BrowserRecentFilesStore();
        const ref = createBrowserDocumentRef('raced.djvu', 'djvu-raced');
        await putBrowserDjvuComponentGroup('djvu-raced', sampleGroup());
        await store.touch(ref, 'raced.djvu', 55);

        // Pause the readwrite delete transaction and race a concurrent touch(ref):
        // because the Recent lock stays held through transaction completion, touch(ref) cannot commit
        // before delete finishes and must wait for the delete transaction to complete first.
        const db = fakeIdb.getDatabase(DJVU_COMPONENT_DB_NAME)!;
        const originalTransaction = db.transaction.bind(db);
        const deleteStarted = Promise.withResolvers<void>();
        const releaseDelete = Promise.withResolvers<void>();
        const events: string[] = [];
        vi.spyOn(db, 'transaction').mockImplementation((storeNames, mode, options) => {
            const tx = originalTransaction(storeNames, mode, options);
            if (mode === 'readwrite') {
                const origObjectStore = tx.objectStore.bind(tx);
                tx.objectStore = (name: string) => {
                    const objectStore = origObjectStore(name);
                    const origDelete = objectStore.delete.bind(objectStore);
                    objectStore.delete = (key: IDBValidKey) => {
                        events.push('delete-start');
                        deleteStarted.resolve();
                        const req = origDelete(key);
                        const origOnComplete = tx.oncomplete;
                        tx.oncomplete = null;
                        void releaseDelete.promise.then(() => {
                            events.push('delete-complete');
                            tx.oncomplete?.(new Event('complete'));
                            origOnComplete?.call(tx, new Event('complete'));
                        });
                        return req;
                    };
                    return objectStore;
                };
            }
            return tx;
        });

        const removePromise = store.remove(ref);
        await deleteStarted.promise;
        const touchPromise = store.touch(ref, 'raced.djvu', 55).then(() => {
            events.push('touch-complete');
        });
        await Promise.resolve();
        // touch must still be blocked on the Recent lock while IDB delete is in flight.
        expect(events).toEqual(['delete-start']);
        releaseDelete.resolve();
        await Promise.all([removePromise, touchPromise]);
        expect(events).toEqual(['delete-start', 'delete-complete', 'touch-complete']);

        // Direct-open lease protects an indirect DjVu group against concurrent Clear History.
        await putBrowserDjvuComponentGroup('djvu-direct', sampleGroup());
        const directRef = createBrowserDocumentRef('direct.djvu', 'djvu-direct');
        await store.touch(directRef, 'direct.djvu', 55);
        const releaseDirect = await acquireBrowserDjvuDirectOpenLease(directRef);
        await store.clear();
        expect(await getBrowserDjvuComponentGroup('djvu-direct')).not.toBeNull();
        releaseDirect();
        await expect.poll(async () => getBrowserDjvuComponentGroup('djvu-direct')).toBeNull();
    });

    it('merges non-handle picks only on proven equal full content (including indirect DjVu components) and keeps distinct or unknown entries', async () => {
        const store = new BrowserRecentFilesStore();
        const handleBackedRef = createBrowserDocumentRef('report.djvu', 'copy-handle');
        const firstFallbackRef = createBrowserDocumentRef('report.djvu', 'copy-fallback-1');
        const diffIndexRef = createBrowserDocumentRef('report.djvu', 'copy-diff-index');
        const diffComponentRef = createBrowserDocumentRef('report.djvu', 'copy-diff-component');
        const duplicateFallbackRef = createBrowserDocumentRef('report.djvu', 'copy-fallback-2');
        const otherSizeRef = createBrowserDocumentRef('report.djvu', 'copy-other-size');

        const handleKeysSpy = vi.spyOn(fileHandleStore, 'keys').mockResolvedValue(['copy-handle']);
        await putBrowserDjvuComponentGroup('copy-handle', sampleGroup());
        await putBrowserDjvuComponentGroup('copy-fallback-1', sampleGroup());
        await putBrowserDjvuComponentGroup('copy-diff-index', {
            indexDigest: 'b'.repeat(64),
            files: [new File([Uint8Array.of(1, 2, 3, 4)], 'page-1.djvu')],
        });
        await putBrowserDjvuComponentGroup('copy-diff-component', {
            indexDigest: SAMPLE_DIGEST,
            files: [new File([Uint8Array.of(9, 8, 7, 6)], 'page-1.djvu')],
        });
        await putBrowserDjvuComponentGroup('copy-fallback-2', sampleGroup());
        await putBrowserDjvuComponentGroup('copy-other-size', sampleGroup());

        // Unique name/size touches do not query fileHandleStore or request deferred reconciliation.
        expect(await store.touch(handleBackedRef, 'report.djvu', 7200)).toEqual({ needsReconcile: false });
        expect(handleKeysSpy).not.toHaveBeenCalled();
        expect(await store.touch(firstFallbackRef, 'report.djvu', 7200, { deduplicateByNameAndSize: true })).toEqual({
            needsReconcile: false,
        });
        handleKeysSpy.mockClear();
        expect(await store.touch(otherSizeRef, 'report.djvu', 9100, { deduplicateByNameAndSize: true })).toEqual({
            needsReconcile: false,
        });
        expect(handleKeysSpy).not.toHaveBeenCalled();

        // Same name and size with a different index digest OR same index digest with different component bytes keeps both copies
        // during touch() without hashing, and keeps both even after deferred reconciliation runs.
        expect(await store.touch(diffIndexRef, 'report.djvu', 7200, { deduplicateByNameAndSize: true })).toEqual({
            needsReconcile: true,
        });
        expect(await store.reconcileSameNameSizeDuplicates(diffIndexRef)).toBe(false);
        expect(await store.touch(diffComponentRef, 'report.djvu', 7200, { deduplicateByNameAndSize: true })).toEqual({
            needsReconcile: true,
        });
        expect(await store.reconcileSameNameSizeDuplicates(diffComponentRef)).toBe(false);

        expect(store.list().map((entry) => entry.originalPath)).toEqual([
            diffComponentRef,
            diffIndexRef,
            otherSizeRef,
            firstFallbackRef,
            handleBackedRef,
        ]);
        expect(await getBrowserDjvuComponentGroup('copy-fallback-1')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('copy-diff-index')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('copy-diff-component')).not.toBeNull();

        // A failed storage write must preserve the existing fallback copy.
        vi.mocked(globalThis.localStorage.setItem).mockImplementationOnce(() => {
            throw new Error('quota exceeded');
        });
        await expect(store.touch(duplicateFallbackRef, 'report.djvu', 7200, { deduplicateByNameAndSize: true })).rejects.toBeInstanceOf(
            BrowserRecentFilesStorageUnavailableError,
        );
        expect(await getBrowserDjvuComponentGroup('copy-fallback-1')).not.toBeNull();

        // touch() keeps both entries until deferred reconciliation proves equality after first page paint.
        expect(await store.touch(duplicateFallbackRef, 'report.djvu', 7200, { deduplicateByNameAndSize: true })).toEqual({
            needsReconcile: true,
        });
        expect(store.list().map((entry) => entry.originalPath)).toEqual([
            duplicateFallbackRef,
            diffComponentRef,
            diffIndexRef,
            otherSizeRef,
            firstFallbackRef,
            handleBackedRef,
        ]);
        expect(await getBrowserDjvuComponentGroup('copy-fallback-1')).not.toBeNull();

        // Deferred reconciliation merges only firstFallbackRef (proven identical full indirect DjVu group) and deletes its copy,
        // keeping distinct same-name/same-size groups, handle-backed entry, and different-size entry intact.
        expect(await store.reconcileSameNameSizeDuplicates(duplicateFallbackRef)).toBe(true);

        expect(store.list().map((entry) => entry.originalPath)).toEqual([
            duplicateFallbackRef,
            diffComponentRef,
            diffIndexRef,
            otherSizeRef,
            handleBackedRef,
        ]);
        expect(await getBrowserDjvuComponentGroup('copy-fallback-1')).toBeNull();
        expect(await getBrowserDjvuComponentGroup('copy-diff-index')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('copy-diff-component')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('copy-handle')).not.toBeNull();
        expect(await getBrowserDjvuComponentGroup('copy-other-size')).not.toBeNull();
    });

    it('keeps same-name same-size entries when content is unknown or differs, inherits reading view only on proven equal content, and enforces RECENT_FILES_LIMIT', async () => {
        const store = new BrowserRecentFilesStore();
        vi.spyOn(fileHandleStore, 'keys').mockResolvedValue([]);
        const unknown1 = createBrowserDocumentRef('notes.pdf', 'unknown-1');
        const unknown2 = createBrowserDocumentRef('notes.pdf', 'unknown-2');
        await store.touch(unknown1, 'notes.pdf', 4096, { deduplicateByNameAndSize: true });
        await store.touch(unknown2, 'notes.pdf', 4096, { deduplicateByNameAndSize: true });
        expect(store.list().map((entry) => entry.originalPath)).toEqual([unknown2, unknown1]);

        await store.clear();
        const fromRecent = createBrowserDocumentRef('book.pdf', 'android-open-1');
        const fromFiles = createBrowserDocumentRef('book.pdf', 'android-open-2');
        const edited = createBrowserDocumentRef('book.pdf', 'android-open-3');
        const witness = `content-v2:98534:${'b'.repeat(64)}`;
        const editedWitness = `content-v2:98534:${'c'.repeat(64)}`;
        const view = {
            currentPage: 10,
            pageCount: 10,
            zoom: 1,
            zoomMode: 'fit-width' as const,
            viewMode: 'single' as const,
            continuousScroll: true,
            viewRotation: 0 as const,
        };

        await store.touch(fromRecent, 'book.pdf', 98_534, { deduplicateByNameAndSize: true, contentIdentity: witness });
        await store.rememberReadingView(fromRecent, witness, view);
        await store.touch(fromFiles, 'book.pdf', 98_534, { deduplicateByNameAndSize: true, contentIdentity: witness });

        expect(store.list().map((entry) => entry.originalPath)).toEqual([fromFiles]);
        expect(store.readReadingView(fromFiles, witness)).toEqual(view);

        // Same name and size with different bytes keeps BOTH entries and does not inherit the reading position.
        await store.touch(edited, 'book.pdf', 98_534, { deduplicateByNameAndSize: true, contentIdentity: editedWitness });
        expect(store.list().map((entry) => entry.originalPath)).toEqual([edited, fromFiles]);
        expect(store.readReadingView(edited, editedWitness)).toBeNull();
        expect(store.readReadingView(fromFiles, witness)).toEqual(view);

        // Clearing Recent forgets the position for every later copy.
        await store.clear();
        await store.touch(fromRecent, 'book.pdf', 98_534, { deduplicateByNameAndSize: true, contentIdentity: witness });
        expect(store.readReadingView(fromRecent, witness)).toBeNull();

        // Distinct same-name/same-size files remain bounded by RECENT_FILES_LIMIT.
        await store.clear();
        const refs: ReturnType<typeof createBrowserDocumentRef>[] = [];
        for (let index = 0; index < RECENT_FILES_LIMIT + 3; index += 1) {
            const ref = createBrowserDocumentRef('same.pdf', `limit-${index}`);
            refs.push(ref);
            await store.touch(ref, 'same.pdf', 4096, {
                deduplicateByNameAndSize: true,
                contentIdentity: `content-v2:4096:${index.toString(16).padStart(64, '0')}`,
            });
        }
        expect(store.list()).toHaveLength(RECENT_FILES_LIMIT);
        expect(store.list()[0]?.originalPath).toBe(refs.at(-1));
    });
});
