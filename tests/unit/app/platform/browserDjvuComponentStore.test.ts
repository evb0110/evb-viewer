import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { createDocument, type IDocumentStore } from '@document-store/documentDirectory';
import { writeWorkspaceCheckpoint } from '@document-store/workspaceCheckpoint';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import {
    browserDjvuComponentGroupLockName,
    DJVU_COMPONENT_DB_NAME,
    DJVU_COMPONENT_STORE_NAME,
    getBrowserDjvuComponentGroup,
    listBrowserDjvuComponentGroupKeys,
    putBrowserDjvuComponentGroup,
    validateStoredDjvuComponentGroup,
} from '@app/platform/browser/browserDjvuComponentStore';
import { createFileSystemFileHandle, FakeIndexedDbFactory, FakeLockManager } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import { createEpochMs } from '@contracts/timestamps';
import { createPaneId } from '@contracts/editorPanes';
import { createTabId } from '@contracts/windowTabs';

const SAMPLE_DIGEST = 'b'.repeat(64);
const sampleGroup = () => ({
    indexDigest: SAMPLE_DIGEST,
    files: [new File([Uint8Array.of(0x41, 0x54, 0x26, 0x54)], 'page-1.djvu')],
});

describe('browserDjvuComponentStore and workspace recovery roots', () => {
    let root = '';
    let fakeIdb: FakeIndexedDbFactory;
    let fakeLocks: FakeLockManager;
    let storage: Map<string, string>;

    beforeEach(async () => {
        vi.resetModules();
        root = await mkdtemp(join(tmpdir(), 'browser-djvu-roots-'));
        fakeIdb = new FakeIndexedDbFactory();
        fakeLocks = new FakeLockManager();
        storage = new Map<string, string>();
        const localStorage = {
            getItem: vi.fn((key: string) => storage.get(key) ?? null),
            removeItem: vi.fn((key: string) => {
                storage.delete(key);
            }),
            setItem: vi.fn((key: string, value: string) => {
                storage.set(key, value);
            }),
        };
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', { locks: fakeLocks });
        vi.stubGlobal('localStorage', localStorage);
        vi.stubGlobal('window', { localStorage });
        vi.stubGlobal('document', { cookie: '' });
    });

    afterEach(async () => {
        const { browserDocumentStore } = await import('@app/platform/browser/browserDocumentRepository');
        await Promise.all(browserDocumentStore.openEntries().map((entry) => entry.doc?.close()));
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        await rm(root, { recursive: true, force: true });
        vi.resetModules();
    });

    async function loadRecoveryEnvironment() {
        const { browserPublication } = await import('@app/platform/browser/browserPublication');
        const { createMemoryStorePort } = await import('@app/platform/browser/browserStorePort');
        const { browserDocumentStore } = await import('@app/platform/browser/browserDocumentRepository');
        const { fileHandleStore } = await import('@app/platform/browser/browserFileHandleStore');
        const { BrowserRecentFilesStore } = await import('@app/platform/browser/browserRecentFilesStore');
        const recoveryApi = await import('@app/platform/browser/browserWorkspaceRecovery');
        const componentStore = await import('@app/platform/browser/browserDjvuComponentStore');
        const store: IDocumentStore = { port: createNodeStorePort(root), publication: browserPublication };
        const memory: IDocumentStore = { port: createMemoryStorePort(), publication: browserPublication };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({ durable: store, memory });
        return {
            store,
            repo: browserDocumentStore,
            fileHandleStore,
            recentStore: new BrowserRecentFilesStore(),
            recoveryApi,
            componentStore,
        };
    }

    it('validates persisted component group shapes at the trust boundary', async () => {
        const validFile = new File([Uint8Array.of(1, 2)], 'p1.djvu');
        expect(validateStoredDjvuComponentGroup(null)).toBeNull();
        expect(validateStoredDjvuComponentGroup({ indexDigest: 'short', files: [validFile] })).toBeNull();
        expect(validateStoredDjvuComponentGroup({ indexDigest: SAMPLE_DIGEST, files: [] })).toBeNull();
        expect(validateStoredDjvuComponentGroup({ indexDigest: SAMPLE_DIGEST, files: [{ name: 'fake.djvu' }] })).toBeNull();
        expect(validateStoredDjvuComponentGroup({ indexDigest: SAMPLE_DIGEST, files: [validFile, validFile] })).toEqual({
            indexDigest: SAMPLE_DIGEST,
            files: [validFile],
        });

        await putBrowserDjvuComponentGroup('corrupt-id', sampleGroup());
        fakeIdb.getDatabase(DJVU_COMPONENT_DB_NAME)!.getStoreRecords(DJVU_COMPONENT_STORE_NAME).set('corrupt-id', { bad: true });
        expect(await getBrowserDjvuComponentGroup('corrupt-id')).toBeNull();
    });

    it('protects mixed-workspace DjVu index/handle/group and live reader handle, collects orphans, and reconciles after layout replacement', async () => {
        const { store, fileHandleStore, recentStore, recoveryApi, componentStore } = await loadRecoveryEnvironment();

        // 1. Unsaved PDF in a crashed window's checkpoint beside a clean indirect DjVu background tab (not in Recent).
        const pdfRef = createBrowserDocumentRef('notes.pdf', 'pdf-unsaved');
        const djvuIndexRef = createBrowserDocumentRef('book.djvu', 'djvu-workspace');
        const liveHandleId = 'djvu-live-reader';
        const orphanGroupId = 'djvu-orphan-crash';

        const pdfDoc = await createDocument(store, { id: 'pdf-unsaved', name: 'notes.pdf', source: new Blob(['%PDF-1.7']) });
        await pdfDoc.setDrafts(1, { note: 'unsaved' });
        await pdfDoc.close();
        const djvuIndexDoc = await createDocument(store, {
            id: 'djvu-workspace',
            name: 'book.djvu',
            source: new Blob(['AT&TFORM']),
        });
        await djvuIndexDoc.close();

        await fileHandleStore.put('djvu-workspace', { handle: createFileSystemFileHandle({ name: 'book.djvu' }), name: 'book.djvu' });
        await fileHandleStore.put(liveHandleId, { handle: createFileSystemFileHandle({ name: 'live.djvu' }), name: 'live.djvu' });
        await fileHandleStore.put('stale-handle', { handle: createFileSystemFileHandle({ name: 'stale.pdf' }), name: 'stale.pdf' });

        await componentStore.putBrowserDjvuComponentGroup('djvu-workspace', sampleGroup());
        await componentStore.putBrowserDjvuComponentGroup(liveHandleId, sampleGroup());
        await componentStore.putBrowserDjvuComponentGroup(orphanGroupId, sampleGroup());

        // Another window holds a live reader lock on djvu-live-reader.
        fakeLocks.holdElsewhere(browserDjvuComponentGroupLockName(liveHandleId), 'shared');

        const paneId = createPaneId('pane-1');
        const pdfTabId = createTabId('tab-pdf');
        const djvuTabId = createTabId('tab-djvu');
        await writeWorkspaceCheckpoint(store.port, 'crashed-window', {
            tabs: { 'pdf-unsaved': { directory: 'pdf-unsaved', view: null } },
            layout: {
                version: 1,
                capturedAt: createEpochMs(1_000),
                activePaneId: paneId,
                activeTabId: pdfTabId,
                layout: { type: 'leaf', paneId },
                panes: [{ paneId, tabIds: [pdfTabId, djvuTabId], activeTabId: pdfTabId }],
                tabs: [
                    {
                        tabId: pdfTabId,
                        paneId,
                        fileName: 'notes.pdf',
                        sourceRef: pdfRef,
                        workingCopyRef: pdfRef,
                        isDirty: true,
                        isDjvu: false,
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: null,
                    },
                    {
                        tabId: djvuTabId,
                        paneId,
                        fileName: 'book.djvu',
                        sourceRef: djvuIndexRef,
                        workingCopyRef: null,
                        isDirty: false,
                        isDjvu: true,
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: null,
                    },
                ],
            },
        });

        const claimed = await recoveryApi.claimBrowserWorkspaceCheckpoint('window-new');
        expect(claimed).not.toBeNull();
        expect(claimed?.tabs.map((tab) => tab.sourceRef)).toEqual([pdfRef, djvuIndexRef]);

        // Startup recovery preserved the mixed-workspace DjVu index directory, its handle, its IDB group,
        // and the live cross-window reader's handle + IDB group, while deleting the stale handle and orphan group.
        expect(await store.port.list('documents')).toEqual(expect.arrayContaining(['pdf-unsaved', 'djvu-workspace']));
        expect(await fileHandleStore.keys()).toEqual(expect.arrayContaining(['djvu-workspace', liveHandleId]));
        expect(await fileHandleStore.keys()).not.toContain('stale-handle');
        expect(await listBrowserDjvuComponentGroupKeys()).toEqual(expect.arrayContaining(['djvu-workspace', liveHandleId]));
        expect(await listBrowserDjvuComponentGroupKeys()).not.toContain(orphanGroupId);

        // Cross-window shared group lock is held immediately after claim and across acknowledge so a second
        // window cannot delete the restored background DjVu before its replacement layout or viewer opens.
        const heldAfterClaim = ((await fakeLocks.query()).held ?? []).map((lock) => lock.name);
        expect(heldAfterClaim).toContain(browserDjvuComponentGroupLockName('djvu-workspace'));

        await recoveryApi.acknowledgeBrowserWorkspaceCheckpoint('window-new');
        await recentStore.clear();
        expect(await componentStore.getBrowserDjvuComponentGroup('djvu-workspace')).not.toBeNull();

        // Once the window saves a new layout with the DjVu tab removed, reconciliation deletes djvu-workspace.
        await recoveryApi.saveBrowserWorkspaceCheckpoint('window-new', {
            version: 1,
            capturedAt: createEpochMs(2_000),
            activePaneId: paneId,
            activeTabId: pdfTabId,
            layout: { type: 'leaf', paneId },
            panes: [{ paneId, tabIds: [pdfTabId], activeTabId: pdfTabId }],
            tabs: [
                {
                    tabId: pdfTabId,
                    paneId,
                    fileName: 'notes.pdf',
                    sourceRef: pdfRef,
                    workingCopyRef: pdfRef,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 1,
                    zoom: 1,
                    zoomMode: null,
                },
            ],
        });
        await expect.poll(async () => componentStore.getBrowserDjvuComponentGroup('djvu-workspace')).toBeNull();
        expect(await componentStore.getBrowserDjvuComponentGroup(liveHandleId)).not.toBeNull();
        fakeLocks.releaseElsewhere(browserDjvuComponentGroupLockName(liveHandleId));
    });

    it('defers destructive collection when Recent storage or a workspace checkpoint is unreadable', async () => {
        const { store, fileHandleStore, recoveryApi, componentStore } = await loadRecoveryEnvironment();
        await fileHandleStore.put('kept-handle', { handle: createFileSystemFileHandle({ name: 'kept.djvu' }), name: 'kept.djvu' });
        await componentStore.putBrowserDjvuComponentGroup('kept-group', sampleGroup());

        // Case 1: unreadable checkpoint defers handle & group deletion.
        await store.port.writeAtomic('workspaces/corrupt-win.json', new TextEncoder().encode('{corrupt'));
        await recoveryApi.claimBrowserWorkspaceCheckpoint('window-check');
        expect(await fileHandleStore.keys()).toContain('kept-handle');
        expect(await componentStore.getBrowserDjvuComponentGroup('kept-group')).not.toBeNull();

        // Case 2: inaccessible localStorage defers destructive deletion while STILL discovering committed drafts (T2).
        vi.resetModules();
        vi.mocked(globalThis.localStorage.getItem).mockImplementation(() => {
            throw new DOMException('Storage blocked', 'SecurityError');
        });
        await store.port.remove('workspaces/corrupt-win.json');
        const unsavedDoc = await createDocument(store, { id: 'unsaved-t2', name: 'draft.pdf', source: new Blob(['%PDF-1.7']) });
        await unsavedDoc.setDrafts(1, { note: 'must recover' });
        await unsavedDoc.close();
        const reloaded = await loadRecoveryEnvironment();
        const recovered = await reloaded.recoveryApi.claimBrowserWorkspaceCheckpoint('window-check-2');
        expect(recovered?.tabs.some((tab) => tab.workingCopyRef?.includes('/unsaved-t2/'))).toBe(true);
        expect(await reloaded.fileHandleStore.keys()).toContain('kept-handle');
        expect(await reloaded.componentStore.getBrowserDjvuComponentGroup('kept-group')).not.toBeNull();
    });

    it('discovers a dirty orphan working copy whose sourceRef appears in a layout without being listed in checkpoint tabs', async () => {
        const { store, recoveryApi } = await loadRecoveryEnvironment();
        const orphanRef = createBrowserDocumentRef('orphan.pdf', 'dirty-orphan');
        const orphanDoc = await createDocument(store, { id: 'dirty-orphan', name: 'orphan.pdf', source: new Blob(['%PDF-1.7']) });
        await orphanDoc.setDrafts(1, { note: 'orphan draft' });
        await orphanDoc.close();

        const paneId = createPaneId('pane-1');
        const tabId = createTabId('tab-orphan');
        // Checkpoint tabs omit 'dirty-orphan' while layout.tabs names it as sourceRef === workingCopyRef.
        await writeWorkspaceCheckpoint(store.port, 'stale-window', {
            tabs: {},
            layout: {
                version: 1,
                capturedAt: createEpochMs(1_000),
                activePaneId: paneId,
                activeTabId: tabId,
                layout: { type: 'leaf', paneId },
                panes: [{ paneId, tabIds: [tabId], activeTabId: tabId }],
                tabs: [
                    {
                        tabId,
                        paneId,
                        fileName: 'orphan.pdf',
                        sourceRef: orphanRef,
                        workingCopyRef: orphanRef,
                        isDirty: true,
                        isDjvu: false,
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: null,
                    },
                ],
            },
        });

        const claimed = await recoveryApi.claimBrowserWorkspaceCheckpoint('window-recover');
        expect(claimed?.tabs.some((tab) => tab.workingCopyRef === orphanRef)).toBe(true);
    });

    it('re-checks current roots under per-source locks before deleting handles and skips IDB on standalone layout saves', async () => {
        const { fileHandleStore, recentStore, recoveryApi } = await loadRecoveryEnvironment();
        const { browserFileHandleLockName } = await import('@app/platform/browser/browserPublication');

        // Simulate a handle stored concurrently by another window after startup root snapshot:
        // holding its handle lock or committing it to Recent before deletion prevents stale cleanup.
        const newlyPublishedRef = createBrowserDocumentRef('new.djvu', 'newly-published');
        const lockedHandleId = 'in-flight-handle';
        await fileHandleStore.put('newly-published', { handle: createFileSystemFileHandle({ name: 'new.djvu' }), name: 'new.djvu' });
        await fileHandleStore.put(lockedHandleId, { handle: createFileSystemFileHandle({ name: 'inflight.djvu' }), name: 'inflight.djvu' });
        fakeLocks.holdElsewhere(browserFileHandleLockName(lockedHandleId), 'exclusive');

        // Inject newly-published into Recent right as fileHandleStore.keys() runs (simulating concurrent window commit).
        const originalKeys = fileHandleStore.keys.bind(fileHandleStore);
        vi.spyOn(fileHandleStore, 'keys').mockImplementationOnce(async () => {
            await recentStore.touch(newlyPublishedRef, 'new.djvu', 55);
            return originalKeys();
        });

        await recoveryApi.claimBrowserWorkspaceCheckpoint('window-handles');
        expect(await fileHandleStore.keys()).toEqual(expect.arrayContaining(['newly-published', lockedHandleId]));
        fakeLocks.releaseElsewhere(browserFileHandleLockName(lockedHandleId));

        // Standalone layout save that retires no DjVu source root must not open the component database.
        const openSpy = vi.spyOn(fakeIdb, 'open');
        const paneId = createPaneId('pane-standalone');
        const tabId = createTabId('tab-pdf');
        const pdfRef = createBrowserDocumentRef('solo.pdf', 'solo-pdf');
        await recoveryApi.saveBrowserWorkspaceCheckpoint('window-handles', {
            version: 1,
            capturedAt: createEpochMs(3_000),
            activePaneId: paneId,
            activeTabId: tabId,
            layout: { type: 'leaf', paneId },
            panes: [{ paneId, tabIds: [tabId], activeTabId: tabId }],
            tabs: [
                {
                    tabId,
                    paneId,
                    fileName: 'solo.pdf',
                    sourceRef: pdfRef,
                    workingCopyRef: pdfRef,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: 1,
                    zoom: 1,
                    zoomMode: null,
                },
            ],
        });
        expect(openSpy).not.toHaveBeenCalledWith(DJVU_COMPONENT_DB_NAME, 1);
    });

    it('reopens fileHandleStore after browser idle close or InvalidStateError on transaction', async () => {
        const { fileHandleStore } = await import('@app/platform/browser/browserFileHandleStore');
        const handle = createFileSystemFileHandle({ name: 'saved.pdf' });
        await fileHandleStore.put('h1', { handle, name: 'saved.pdf' });

        const openSpy = vi.spyOn(fakeIdb, 'open');
        const db = fakeIdb.getDatabase('evb-viewer-file-handles')!;
        db.close();
        expect((await fileHandleStore.get('h1'))?.handle).toBe(handle);
        expect(openSpy).toHaveBeenCalledTimes(1);

        db.rejectNextTransaction(new DOMException('The database connection is closing.', 'InvalidStateError'));
        expect((await fileHandleStore.get('h1'))?.handle).toBe(handle);
        expect(openSpy).toHaveBeenCalledTimes(2);
    });
});
