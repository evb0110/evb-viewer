import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import fc from 'fast-check';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { createDocument } from '@document-store/documentDirectory';
import type { IDocumentStore } from '@document-store/documentDirectory';
import { readWorkspaceCheckpoints, removeWorkspaceCheckpoint, writeWorkspaceCheckpoint } from '@document-store/workspaceCheckpoint';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { browserPublication } from '@app/platform/browser/browserPublication';
import type { IWorkspaceCheckpointAnnotationRecovery } from '@contracts/workspaceCheckpoint';
import { createFileSystemFileHandle, FakeIndexedDbFactory, FakeLockManager } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import {
    createBrowserRecoveryCluster,
    seedClosedWindowDraft,
    shownCheckpointLayout,
} from '@tests/unit/app/platform/browserRecoveryInterleavingHarness';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const WINDOW_TABS_CHANNEL = 'evb-viewer:browserWindowTabs';

type TChannelListener = (event: MessageEvent<unknown>) => void;

class MockBroadcastChannel {
    public static readonly channels = new Set<MockBroadcastChannel>();

    private readonly listeners = new Set<TChannelListener>();
    private closed = false;
    public readonly name: string;

    public constructor(name: string) {
        this.name = name;
        MockBroadcastChannel.channels.add(this);
    }

    public addEventListener(type: string, listener: TChannelListener) {
        if (type === 'message') {
            this.listeners.add(listener);
        }
    }

    public removeEventListener(type: string, listener: TChannelListener) {
        if (type === 'message') {
            this.listeners.delete(listener);
        }
    }

    public postMessage(data: unknown) {
        for (const channel of MockBroadcastChannel.channels) {
            if (channel === this || channel.name !== this.name || channel.closed) {
                continue;
            }

            channel.dispatch(data);
        }
    }

    public close() {
        this.closed = true;
        this.listeners.clear();
        MockBroadcastChannel.channels.delete(this);
    }

    public static reset() {
        for (const channel of Array.from(MockBroadcastChannel.channels)) {
            channel.close();
        }
        MockBroadcastChannel.channels.clear();
    }

    private dispatch(data: unknown) {
        const event = new MessageEvent<unknown>('message', { data });
        for (const listener of Array.from(this.listeners)) {
            listener(event);
        }
    }
}

// The stubbed browser has no lock manager (Node provides one).
function stubBrowserGlobals(href = 'http://localhost:3235/') {
    const windowListeners = new Map<string, Set<EventListener>>();
    const windowStub = {
        location: { href },
        history: {
            state: null,
            replaceState: vi.fn((_state: unknown, _title: string, url?: string | URL | null) => {
                if (!url) {
                    return;
                }

                windowStub.location.href = url.toString();
            }),
        },
        setTimeout,
        clearTimeout,
        addEventListener: vi.fn((type: string, listener: EventListener) => {
            const listeners = windowListeners.get(type) ?? new Set<EventListener>();
            listeners.add(listener);
            windowListeners.set(type, listeners);
        }),
        removeEventListener: vi.fn((type: string, listener: EventListener) => {
            windowListeners.get(type)?.delete(listener);
        }),
    };

    vi.stubGlobal('window', windowStub);
    vi.stubGlobal('document', {
        title: 'EVB Viewer Web',
        cookie: '',
    });
    vi.stubGlobal('navigator', {});
    vi.stubGlobal('BroadcastChannel', MockBroadcastChannel);
    return {
        ...windowStub,
        dispatch(type: string, event: Event = new Event(type)) {
            for (const listener of Array.from(windowListeners.get(type) ?? [])) {
                listener(event);
            }
        },
    };
}

describe('browserWindowTabsCapability', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        vi.useFakeTimers();
        MockBroadcastChannel.reset();
        stubBrowserGlobals();
    });

    afterEach(() => {
        MockBroadcastChannel.reset();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('ignores evbWindowId inside an extension ?file= URL and preserves raw ?file= bytes when stripping an outer evbWindowId', async () => {
        const embedded = 'chrome-extension://evb-test/index.html?file=https://host.example/report.pdf?sig=a%2Fb&evbWindowId=42';
        const embeddedWindow = stubBrowserGlobals(embedded);
        const mod1 = await import('@app/platform/browserWindowTabs');
        expect(mod1.getBrowserWindowId()).not.toBe('42');
        expect(embeddedWindow.history.replaceState).not.toHaveBeenCalled();

        vi.resetModules();
        const outer = 'chrome-extension://evb-test/index.html?evbWindowId=77&file=https://host.example/report.pdf?sig=a%2Fb';
        const outerWindow = stubBrowserGlobals(outer);
        const mod2 = await import('@app/platform/browserWindowTabs');
        expect(mod2.getBrowserWindowId()).toBe('77');
        expect(outerWindow.history.replaceState).toHaveBeenCalledWith(
            outerWindow.history.state,
            '',
            'chrome-extension://evb-test/index.html?file=https://host.example/report.pdf?sig=a%2Fb',
        );
    });

    it('rekeys a duplicated live context before it can share a recovery owner', async () => {
        stubBrowserGlobals('http://localhost:3235/?evbWindowId=321');
        const externalWindow = new MockBroadcastChannel(WINDOW_TABS_CHANNEL);
        externalWindow.addEventListener('message', (event) => {
            const data = event.data;
            if (!data || typeof data !== 'object' || !('type' in data) || data.type !== 'discover') {
                return;
            }
            externalWindow.postMessage({
                type: 'announce',
                windowId: 321,
                instanceNonce: '!',
                label: 'Original tab',
                ready: true,
            });
        });

        const module = await import('@app/platform/browserWindowTabs');

        await vi.advanceTimersByTimeAsync(70);
        expect(module.getBrowserWindowId()).not.toBe('321');
    });

    it('keeps the recovery owner across hot reload in the same browser tab', async () => {
        const firstModule = await import('@app/platform/browserWindowTabs');
        firstModule.browserWindowTabsCapability.notifyRendererReady({ phase: 'shell-interactive' });
        const firstWindowId = firstModule.getBrowserWindowId();

        vi.resetModules();

        const secondModule = await import('@app/platform/browserWindowTabs');
        secondModule.browserWindowTabsCapability.notifyRendererReady({ phase: 'shell-interactive' });

        expect(secondModule.getBrowserWindowId()).toBe(firstWindowId);
        expect(MockBroadcastChannel.channels).toHaveLength(1);
    });

    it('can initialize again after a non-persisted page hide tears down the instance', async () => {
        const browserWindow = stubBrowserGlobals('http://localhost:3235/?evbWindowId=100');
        const externalWindow = new MockBroadcastChannel(WINDOW_TABS_CHANNEL);
        const messages: unknown[] = [];
        externalWindow.addEventListener('message', (event) => messages.push(event.data));
        const { browserWindowTabsCapability } = await import('@app/platform/browserWindowTabs');
        browserWindowTabsCapability.notifyRendererReady({ phase: 'shell-interactive' });

        browserWindow.dispatch('pagehide');
        expect(MockBroadcastChannel.channels.size).toBe(1);

        browserWindowTabsCapability.notifyRendererReady({ phase: 'shell-interactive' });
        messages.length = 0;
        browserWindow.dispatch('focus');
        expect(messages).toEqual([
            expect.objectContaining({
                type: 'announce',
                windowId: 100,
                ready: true,
            }),
        ]);
    });

    it('announces readiness to other windows only after the shell becomes interactive', async () => {
        stubBrowserGlobals('http://localhost:3235/?evbWindowId=100');
        const externalWindow = new MockBroadcastChannel(WINDOW_TABS_CHANNEL);
        const messages: unknown[] = [];
        externalWindow.addEventListener('message', (event) => messages.push(event.data));
        const { browserWindowTabsCapability } = await import('@app/platform/browserWindowTabs');
        const readyAnnouncement = expect.objectContaining({
            type: 'announce',
            windowId: 100,
            ready: true,
        });

        browserWindowTabsCapability.notifyRendererReady({ phase: 'failed', reason: 'renderer-error' });
        expect(messages).not.toContainEqual(readyAnnouncement);

        browserWindowTabsCapability.notifyRendererReady({ phase: 'shell-interactive' });
        expect(messages).toContainEqual(readyAnnouncement);
    });
});

describe('browser recovery diagnostics', () => {
    let root = '';
    beforeEach(async () => {
        vi.resetModules();
        // The browser's cross-window locks and IndexedDB are host boundaries, unavailable in this Node lane.
        vi.doMock('@app/platform/browser/runBrowserLock', () => ({
            heldBrowserLockNames: async () => new Set<string>(),
            holdBrowserLock: async () => () => undefined,
            runBrowserLock: async (_name: string, task: () => Promise<unknown>) => task(),
        }));
        vi.doMock('@app/platform/browser/browserFileHandleStore', () => ({
            fileHandleStore: {
                keys: async () => [],
                get: async () => undefined,
                put: async () => undefined,
                delete: async () => undefined,
            },
        }));
        vi.doMock('@app/platform/browser/browserRecentFilesStore', async (importOriginal) => ({
            ...(await importOriginal<typeof import('@app/platform/browser/browserRecentFilesStore')>()),
            tryReadRecentFilesFromStorage: () => [],
        }));

        root = await mkdtemp(join(tmpdir(), 'browser-recovery-1609-'));
    });
    afterEach(async () => {
        const { browserDocumentStore } = await import('@app/platform/browser/browserDocumentRepository');
        await Promise.all(browserDocumentStore.openEntries().map((entry) => entry.doc?.close()));
        vi.restoreAllMocks();
        await rm(root, { recursive: true, force: true });
        vi.doUnmock('@app/platform/browser/runBrowserLock');
        vi.doUnmock('@app/platform/browser/browserFileHandleStore');
        vi.doUnmock('@app/platform/browser/browserRecentFilesStore');
        vi.resetModules();
    });

    function makeWritableHandle(name: string, initialText: string, initialModified: number) {
        const disk = { bytes: new TextEncoder().encode(initialText), lastModified: initialModified };
        const handle: FileSystemFileHandle = {
            ...createFileSystemFileHandle({
                name,
                getFile: async () => new File([disk.bytes], name, { lastModified: disk.lastModified }),
            }),
            createWritable: async () => {
                const chunks: Uint8Array<ArrayBuffer>[] = [];
                return Object.assign(new WritableStream(), {
                    write: async (chunk: FileSystemWriteChunkType) => {
                        if (!(chunk instanceof ArrayBuffer)) {
                            throw new TypeError('Expected ArrayBuffer chunk');
                        }
                        chunks.push(new Uint8Array(chunk));
                    },
                    close: async () => {
                        disk.bytes = new Uint8Array(await new Blob(chunks).arrayBuffer());
                        disk.lastModified += 1;
                    },
                    abort: async () => {},
                    seek: async () => {},
                    truncate: async () => {},
                }) satisfies FileSystemWritableFileStream;
            },
        };
        return { disk, handle };
    }

    function documentDraft(
        documentInstanceId: string,
        workingCopyRef: IWorkspaceCheckpointAnnotationRecovery['workingCopyRef'],
        workingByteRevision: IWorkspaceCheckpointAnnotationRecovery['workingByteRevision'],
        annotationMutationGeneration: number,
        contents: string,
    ): IWorkspaceCheckpointAnnotationRecovery {
        return {
            artifactId: 'document-drafts',
            documentInstanceId,
            workingCopyRef,
            workingByteRevision,
            annotationMutationGeneration,
            payload: { entities: [{ contents }] },
        };
    }

    async function recovery() {
        const { browserPublication } = await import('@app/platform/browser/browserPublication');
        const { createMemoryStorePort } = await import('@app/platform/browser/browserStorePort');
        const { browserDocumentStore } = await import('@app/platform/browser/browserDocumentRepository');
        const { BrowserLogger } = await import('@app/utils/browserLogger');
        const warn = vi.spyOn(BrowserLogger, 'warn').mockImplementation(() => undefined);
        const error = vi.spyOn(BrowserLogger, 'error');
        const info = vi.spyOn(BrowserLogger, 'info').mockImplementation(() => undefined);
        const debug = vi.spyOn(BrowserLogger, 'debug').mockImplementation(() => undefined);
        const store: IDocumentStore = { port: createNodeStorePort(root), publication: browserPublication };
        const memory: IDocumentStore = { port: createMemoryStorePort(), publication: browserPublication };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({ durable: store, memory });
        const api = await import('@app/platform/browser/browserWorkspaceRecovery');
        const diagnostics = () =>
            [...warn.mock.calls, ...error.mock.calls]
                .map((args) => JSON.stringify(args, (_key, value: unknown) => (value instanceof Error ? value.message : value)))
                .join('\n');
        return { store, repo: browserDocumentStore, api, diagnostics, warn, error, info, debug };
    }

    it('#1609 reports an unreadable browser manifest through diagnostics and the existing recovery notice data', async () => {
        const { store, api, diagnostics } = await recovery();
        const target = 'documents/broken/manifest.json';
        const { fileHandleStore } = await import('@app/platform/browser/browserFileHandleStore');
        const handles = new Set(['retained-recovery-binding']);
        vi.spyOn(fileHandleStore, 'keys').mockImplementation(async () => [...handles]);
        vi.spyOn(fileHandleStore, 'delete').mockImplementation(async (key) => {
            handles.delete(key);
        });
        await store.port.writeAtomic(target, new TextEncoder().encode('{corrupt'));
        const claimed = await api.claimBrowserWorkspaceCheckpoint('recovery-window');
        expect.soft(await fileHandleStore.keys()).toContain('retained-recovery-binding');
        expect.soft(new TextDecoder().decode(await store.port.read(target))).toBe('{corrupt');
        expect.soft(diagnostics()).toContain(target);
        expect
            .soft(diagnostics())
            .toMatch(
                /(?:SyntaxError|Expected property name|Unexpected token|not valid JSON|Unreadable document manifest|parsing|parse error)/iu,
            );
        expect(claimed?.tabs.some((tab) => tab.workingCopyLost)).toBe(true);
    });

    it.each(['rejects', 'finds no entry'])('#1609 never acknowledges unwritten drafts after a durable-entry lookup %s', async (mode) => {
        const { store, api, diagnostics } = await recovery();
        const ref = createBrowserDocumentRef('paper.pdf', 'draft-document');
        const list = store.port.list.bind(store.port);
        if (mode === 'rejects') {
            vi.spyOn(store.port, 'list').mockImplementation((key) =>
                key === 'documents' ? Promise.reject(new Error('NotReadableError injected durable-entry lookup')) : list(key),
            );
        }
        const drafts: IWorkspaceCheckpointAnnotationRecovery = {
            artifactId: 'draft-1609',
            documentInstanceId: 'instance-1609',
            workingCopyRef: ref,
            workingByteRevision: '1',
            annotationMutationGeneration: 1,
            payload: { entities: [] },
        };
        const outcome = await api.setBrowserDocumentDrafts(drafts).then(
            (value) => value,
            () => false,
        );
        expect(outcome, 'true acknowledges a checkpoint whose drafts were never written').toBe(false);
        if (mode === 'rejects') {
            expect.soft(diagnostics()).toContain(ref);
            expect(diagnostics()).toContain('NotReadableError injected durable-entry lookup');
        }
    });

    it('refuses unwritten drafts on a memory-only document so recovery warns the reader while still allowing clears', async () => {
        const { store, repo, api } = await recovery();
        vi.spyOn(store.port, 'copyIn').mockRejectedValue(new DOMException('No space left', 'QuotaExceededError'));
        const sourceRef = await repo.registerFile(new File(['%PDF-1.7'], 'full-disk.pdf', { type: 'application/pdf' }));
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const workingEntry = await repo.requireEntry(workingRef);
        expect(workingEntry.memoryOnly).toBe(true);

        const { effectScope, ref: vueRef, shallowRef } = await import('vue');
        const { AnnotationStore } = await import('@app/modules/pdf-viewer/annotations/domain/annotationStore');
        const { captureCanonicalAnnotationRecovery } = await import('@app/modules/pdf-viewer/annotations/domain/annotationRecovery');
        const { asAnnotationId } = await import('@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity');
        const { requirePageIndex } = await import('@contracts/pageNumbers');
        const { createWorkspaceDocumentRecovery } = await import('@app/modules/workspace-shell/checkpoint/createWorkspaceDocumentRecovery');
        const platformWindowTabs = await import('@app/utils/platformWindowTabs');
        vi.spyOn(platformWindowTabs, 'getWindowTabsCapability').mockReturnValue({
            setDocumentDrafts: api.setBrowserDocumentDrafts,
        } as never);
        const annotationStore = new AnnotationStore();
        const reportFailure = vi.fn();
        const scope = effectScope();
        try {
            const snapshot = vueRef({
                phase: 'presented' as const,
                identity: {
                    documentInstanceId: 'memory-only-instance',
                    workingCopyPath: workingRef,
                    revisionInfo: { token: repo.tokenOf(workingEntry) },
                },
            });
            const recoveryOwner = scope.run(() =>
                createWorkspaceDocumentRecovery({
                    controller: { snapshot } as never,
                    pdfViewer: () => null,
                    pdfDocumentAnnotations: {
                        application: shallowRef({ store: annotationStore }),
                        textBoxDrafts: new Map(),
                        captureCanonicalRecovery: () => captureCanonicalAnnotationRecovery(annotationStore),
                        joinRead: () => null,
                        commentsStatus: vueRef('ready'),
                    } as never,
                    annotations: {
                        captureAnnotationNoteDrafts: () => [],
                        getAnnotationNoteDraftsChangeSignature: () => [],
                        restoreAnnotationNoteDraft: vi.fn(),
                    } as never,
                    metadata: {
                        bookmarkState: { bookmarkItems: vueRef([]) },
                        pageLabelState: { pageLabelRanges: vueRef([]) },
                        captureRecovery: () => ({}),
                    } as never,
                    reportFailure,
                }),
            )!;
            annotationStore.createTextBox({
                kind: 'text-box',
                identity: { id: asAnnotationId('memory-only-box') },
                pageIndex: requirePageIndex(0),
                revision: 0,
                persistedRevision: -1,
                deleted: false,
                createdAt: null,
                modifiedAt: null,
                author: null,
                text: 'Unsaved on full disk',
                rect: {
                    left: 0.1,
                    top: 0.1,
                    width: 0.2,
                    height: 0.1,
                },
                rotation: 0,
                fontSize: 14,
                color: null,
            });

            await expect(recoveryOwner.commitDrafts()).rejects.toThrow('Document drafts could not be stored for the current revision');
            expect(reportFailure).toHaveBeenCalledOnce();
            await expect(
                api.setBrowserDocumentDrafts({
                    artifactId: 'document-drafts',
                    documentInstanceId: 'memory-only-instance',
                    workingCopyRef: workingRef,
                    workingByteRevision: repo.tokenOf(workingEntry),
                    annotationMutationGeneration: 2,
                }),
            ).resolves.toBe(true);
        } finally {
            scope.stop();
        }
    });

    it.each([
        ['chromium', 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/133.0.0.0 Safari/537.36', 1],
        ['firefox', 'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0', 0],
    ] as const)(
        'requests persistent storage silently once on first unsaved work in %s and never on open',
        async (_browser, userAgent, expectedCalls) => {
            const persisted = vi.fn(async () => false);
            const persist = vi.fn(async () => true);
            vi.stubGlobal('navigator', {
                userAgent,
                storage: {
                    persisted,
                    persist,
                },
            });
            try {
                const { repo, api } = await recovery();
                const sourceRef = await repo.registerFile(new File(['%PDF-1.7'], 'paper.pdf', { type: 'application/pdf' }));
                const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
                const workingEntry = await repo.requireEntry(workingRef);
                const revision = repo.tokenOf(workingEntry);

                await Promise.resolve();
                expect(persist).not.toHaveBeenCalled();

                await expect(
                    api.setBrowserDocumentDrafts(documentDraft('instance-persist', workingRef, revision, 1, 'First edit')),
                ).resolves.toBe(true);
                await Promise.resolve();
                await Promise.resolve();
                await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(expectedCalls));

                await expect(
                    api.setBrowserDocumentDrafts(documentDraft('instance-persist', workingRef, revision, 2, 'Second edit')),
                ).resolves.toBe(true);
                await Promise.resolve();
                expect(persist).toHaveBeenCalledTimes(expectedCalls);
            } finally {
                vi.unstubAllGlobals();
            }
        },
    );

    async function closedWindowDraft(store: IDocumentStore, layout: unknown = null) {
        const ref = createBrowserDocumentRef('copy.pdf', 'copy-directory');
        const drafts: IWorkspaceCheckpointAnnotationRecovery = {
            artifactId: 'copy-note',
            documentInstanceId: 'copy-instance',
            workingCopyRef: ref,
            workingByteRevision: 'drt1:browser:copy-directory:1',
            annotationMutationGeneration: 1,
            payload: { entities: [{ contents: 'Copy note' }] },
        };
        const doc = await createDocument(store, { id: 'copy-directory', ext: 'pdf', source: new Blob(['%PDF-1.7']) });
        await doc.setDrafts(1, drafts);
        await doc.close();
        await writeWorkspaceCheckpoint(store.port, 'closed-window', {
            tabs: { 'copy-directory': { directory: 'copy-directory', view: null } },
            layout,
        });
        return ref;
    }

    it('reopens unsaved work no window shows under the reference its drafts were captured with', async () => {
        const { store, api } = await recovery();
        const ref = await closedWindowDraft(store);
        await removeWorkspaceCheckpoint(store.port, 'closed-window');
        const claimed = await api.claimBrowserWorkspaceCheckpoint('later-window');
        expect(claimed?.tabs).toHaveLength(1);
        expect(claimed?.tabs[0]).toMatchObject({
            fileName: 'copy.pdf',
            workingCopyRef: ref,
            annotationRecovery: { workingCopyRef: ref, payload: { entities: [{ contents: 'Copy note' }] } },
        });
    });

    it('keeps the window checkpoint and its layout when startup collection fails', async () => {
        vi.resetModules();
        vi.doMock('@app/platform/browser/runBrowserLock', () => ({
            heldBrowserLockNames: async () => {
                throw new Error('Injected Web Locks query failure');
            },
            holdBrowserLock: async () => () => undefined,
            runBrowserLock: async (_name: string, task: () => Promise<unknown>) => task(),
        }));
        const { store, api } = await recovery();
        const ref = createBrowserDocumentRef('unsaved.pdf', 'unsaved-dir');
        const layout = shownCheckpointLayout(ref, 1_700_000_000_000);
        const doc = await createDocument(store, { id: 'unsaved-dir', ext: 'pdf', source: new Blob(['%PDF-1.7']) });
        await doc.setDrafts(1, {
            artifactId: 'unsaved-note',
            documentInstanceId: 'instance-unsaved',
            workingCopyRef: ref,
            workingByteRevision: 'drt1:browser:unsaved-dir:1',
            annotationMutationGeneration: 1,
            payload: { entities: [{ contents: 'Keep me' }] },
        });
        await doc.close();
        await writeWorkspaceCheckpoint(store.port, 'own-window', {
            tabs: { 'unsaved-dir': { directory: 'unsaved-dir', view: null } },
            layout,
        });

        const claimed = await api.claimBrowserWorkspaceCheckpoint('own-window');
        expect(claimed).toBeNull();

        const checkpoints = await readWorkspaceCheckpoints(store.port);
        expect(checkpoints.get('own-window')).toEqual({
            tabs: { 'unsaved-dir': { directory: 'unsaved-dir', view: null } },
            layout,
        });

        // Startup's automatic layout watcher saves a blank New Tab after a null claim; it must not overwrite the preserved layout.
        const { decodeWorkspaceCheckpoint } = await import('@contracts/workspaceCheckpoint');
        const blankCheckpoint = decodeWorkspaceCheckpoint({
            version: 1,
            capturedAt: 1_700_000_000_500,
            activePaneId: 'pane-blank',
            activeTabId: 'tab-blank',
            layout: { type: 'leaf', paneId: 'pane-blank' },
            panes: [{ paneId: 'pane-blank', tabIds: ['tab-blank'], activeTabId: 'tab-blank' }],
            tabs: [
                {
                    tabId: 'tab-blank',
                    paneId: 'pane-blank',
                    fileName: null,
                    sourceRef: null,
                    workingCopyRef: null,
                    isDirty: false,
                    isDjvu: false,
                    currentPage: null,
                    zoom: null,
                    zoomMode: null,
                },
            ],
        });
        expect(blankCheckpoint).not.toBeNull();
        await api.saveBrowserWorkspaceCheckpoint('own-window', blankCheckpoint!);

        const checkpointsAfterSave = await readWorkspaceCheckpoints(store.port);
        expect(checkpointsAfterSave.get('own-window')).toEqual({
            tabs: { 'unsaved-dir': { directory: 'unsaved-dir', view: null } },
            layout,
        });
    });

    it('replaces the window checkpoint after a successful startup collection of a clean document', async () => {
        const { store, api } = await recovery();
        const doc = await createDocument(store, { id: 'clean-dir', ext: 'pdf', source: new Blob(['%PDF-1.7']), imported: true });
        await doc.close();
        const ref = createBrowserDocumentRef('clean.pdf', 'clean-dir');
        await writeWorkspaceCheckpoint(store.port, 'own-window', {
            tabs: { 'clean-dir': { directory: 'clean-dir', view: null } },
            layout: shownCheckpointLayout(ref, 1_700_000_000_000),
        });

        const claimed = await api.claimBrowserWorkspaceCheckpoint('own-window');
        expect(claimed).toBeNull();

        const checkpoints = await readWorkspaceCheckpoints(store.port);
        expect(checkpoints.has('own-window')).toBe(false);
    });

    it('rejects stale drafts when the document advances to a newer revision while nameEdited awaits', async () => {
        const { repo, api } = await recovery();
        const ref = await repo.createStoredDocument('race.pdf', new TextEncoder().encode('%PDF-1.7 rev1'), {
            mimeType: 'application/pdf',
            kind: 'working',
            saveKind: 'pdf',
        });
        const entry = await repo.requireEntry(ref);
        const rev1Token = repo.tokenOf(entry);
        const rev1Drafts: IWorkspaceCheckpointAnnotationRecovery = documentDraft('instance-race', ref, rev1Token, 1, 'Stale rev 1 draft');

        const nameEditedStarted = Promise.withResolvers<void>();
        const releaseNameEdited = Promise.withResolvers<void>();
        let pauseFirstNameEdited = true;
        repo.onDirectoryEdited = async () => {
            if (!pauseFirstNameEdited) {
                return;
            }
            pauseFirstNameEdited = false;
            nameEditedStarted.resolve();
            await releaseNameEdited.promise;
        };

        const staleWrite = api.setBrowserDocumentDrafts(rev1Drafts);
        await nameEditedStarted.promise;

        await repo.write(ref, new TextEncoder().encode('%PDF-1.7 rev2'), { expectedDocumentRevisionToken: rev1Token });
        const rev2Token = repo.tokenOf(entry);
        expect(rev2Token).not.toBe(rev1Token);

        const rev2Drafts: IWorkspaceCheckpointAnnotationRecovery = documentDraft('instance-race', ref, rev2Token, 2, 'Current rev 2 draft');
        expect(await api.setBrowserDocumentDrafts(rev2Drafts)).toBe(true);

        releaseNameEdited.resolve();
        expect(await staleWrite).toBe(false);
        expect(entry.doc?.state().current?.id).toBe(2);
        expect(entry.doc?.state().drafts).toEqual(rev2Drafts);
    });

    it('passes the pre-await expected revision into setDrafts so a queued revision commit rejects stale drafts', async () => {
        const { repo, api } = await recovery();
        const ref = await repo.createStoredDocument('queued-race.pdf', new TextEncoder().encode('%PDF-1.7 rev1'), {
            mimeType: 'application/pdf',
            kind: 'working',
            saveKind: 'pdf',
        });
        const entry = await repo.requireEntry(ref);
        const doc = entry.doc!;
        const rev1Token = repo.tokenOf(entry);
        const rev1Drafts: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-queued-race',
            ref,
            rev1Token,
            1,
            'Stale rev 1 draft',
        );
        const rev2Drafts = {
            artifactId: 'document-drafts',
            documentInstanceId: 'instance-queued-race',
            workingCopyRef: ref,
            workingByteRevision: `drt1:browser:${doc.id}:2`,
            annotationMutationGeneration: 2,
            payload: { entities: [{ contents: 'Committed rev 2 draft' }] },
        };

        const nameEditedStarted = Promise.withResolvers<void>();
        const releaseNameEdited = Promise.withResolvers<void>();
        repo.onDirectoryEdited = async () => {
            nameEditedStarted.resolve();
            await releaseNameEdited.promise;
        };

        const staleWrite = api.setBrowserDocumentDrafts(rev1Drafts);
        await nameEditedStarted.promise;

        // Start a revision-2 mutation that is still in-flight when nameEdited resumes, so tokenOf(entry) is still rev 1.
        const mutationStarted = Promise.withResolvers<void>();
        const releaseMutation = Promise.withResolvers<void>();
        const mutation = doc.mutate(1, {
            kind: 'rewrite',
            source: async (file) => {
                mutationStarted.resolve();
                await releaseMutation.promise;
                await file.writeAt(0, new TextEncoder().encode('%PDF-1.7 rev2'));
            },
            drafts: { replace: rev2Drafts },
        });
        await mutationStarted.promise;

        const setDraftsQueued = Promise.withResolvers<void>();
        const originalSetDrafts = doc.setDrafts.bind(doc);
        vi.spyOn(doc, 'setDrafts').mockImplementation((expected, drafts) => {
            setDraftsQueued.resolve();
            return originalSetDrafts(expected, drafts);
        });
        releaseNameEdited.resolve();
        await setDraftsQueued.promise;

        releaseMutation.resolve();
        expect(await mutation).toMatchObject({ status: 'committed', revision: { id: 2 } });
        expect(await staleWrite).toBe(false);
        expect(doc.state().current?.id).toBe(2);
        expect(doc.state().drafts).toEqual(rev2Drafts);
    });

    it('rejects a stale draft clear and rejects drafts when the document closes during nameEdited', async () => {
        const { repo, api, store } = await recovery();
        const ref = await repo.createStoredDocument('stale-clear.pdf', new TextEncoder().encode('%PDF-1.7 rev1'), {
            mimeType: 'application/pdf',
            kind: 'working',
            saveKind: 'pdf',
        });
        const entry = await repo.requireEntry(ref);
        const rev1Token = repo.tokenOf(entry);
        await repo.write(ref, new TextEncoder().encode('%PDF-1.7 rev2'), { expectedDocumentRevisionToken: rev1Token });

        expect(
            await api.setBrowserDocumentDrafts({
                artifactId: 'document-drafts',
                documentInstanceId: 'instance-stale-clear',
                workingCopyRef: ref,
                workingByteRevision: rev1Token,
                annotationMutationGeneration: 0,
            }),
        ).toBe(false);

        const rev2Token = repo.tokenOf(entry);
        const nameEditedStarted = Promise.withResolvers<void>();
        const releaseNameEdited = Promise.withResolvers<void>();
        repo.onDirectoryEdited = async () => {
            nameEditedStarted.resolve();
            await releaseNameEdited.promise;
        };

        const closedWrite = api.setBrowserDocumentDrafts(
            documentDraft('instance-stale-clear', ref, rev2Token, 1, 'Closed during nameEdited'),
        );
        await nameEditedStarted.promise;

        const docId = entry.doc!.id;
        await repo.release(ref);
        releaseNameEdited.resolve();

        expect(await closedWrite).toBe(false);
        const manifest = JSON.parse(new TextDecoder().decode(await store.port.read(`documents/${docId}/manifest.json`))) as {
            drafts?: string;
        };
        expect(manifest.drafts).toBeUndefined();
    });

    it('stores drafts when materialize copies an unchanged picked PDF while nameEdited awaits, and rejects foreign bytes', async () => {
        const { repo, api, store } = await recovery();
        const diskBytes = new TextEncoder().encode('%PDF-1.7 picked');
        const lastModified = 1_000;
        const handle = createFileSystemFileHandle({
            name: 'picked.pdf',
            getFile: async () => new File([diskBytes], 'picked.pdf', { lastModified }),
        });
        const sourceRef = await repo.registerFile(new File([diskBytes], 'picked.pdf', { lastModified }), { saveHandle: handle });
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const entry = await repo.requireEntry(workingRef);
        const doc = entry.doc!;
        expect(doc.state().current).toBeNull();
        const rev1Token = repo.tokenOf(entry);

        const rev1Drafts: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-materialize-unchanged',
            workingRef,
            rev1Token,
            1,
            'Valid draft across unchanged materialize',
        );

        const nameEditedStarted = Promise.withResolvers<void>();
        const releaseNameEdited = Promise.withResolvers<void>();
        repo.onDirectoryEdited = async () => {
            nameEditedStarted.resolve();
            await releaseNameEdited.promise;
        };

        const draftWrite = api.setBrowserDocumentDrafts(rev1Drafts);
        await nameEditedStarted.promise;

        // Materializing unchanged baseline bytes transitions current: null -> {id: 1} while keeping token :1.
        expect(await doc.materialize()).toMatchObject({ id: 1, witness: doc.state().baseline });
        expect(repo.tokenOf(entry)).toBe(rev1Token);

        releaseNameEdited.resolve();
        expect(await draftWrite).toBe(true);
        expect(doc.state().drafts).toEqual(rev1Drafts);
        const storedManifest = JSON.parse(new TextDecoder().decode(await store.port.read(`documents/${doc.id}/manifest.json`))) as {
            drafts?: string;
        };
        expect(storedManifest.drafts).toBeDefined();

        // Control: an externally modified picked file materialized with asItIs (witness: undefined) must reject drafts captured on the old baseline.
        let changedBytes = new TextEncoder().encode('%PDF-1.7 original');
        let changedModified = 2_000;
        const changedHandle = createFileSystemFileHandle({
            name: 'changed.pdf',
            getFile: async () => new File([changedBytes], 'changed.pdf', { lastModified: changedModified }),
        });
        const changedSourceRef = await repo.registerFile(new File([changedBytes], 'changed.pdf', { lastModified: changedModified }), {
            saveHandle: changedHandle,
        });
        const changedWorkingRef = await repo.cloneAsWorkingCopy(changedSourceRef);
        const changedEntry = await repo.requireEntry(changedWorkingRef);
        const changedDoc = changedEntry.doc!;
        const changedToken = repo.tokenOf(changedEntry);

        const changedNameEditedStarted = Promise.withResolvers<void>();
        const releaseChangedNameEdited = Promise.withResolvers<void>();
        repo.onDirectoryEdited = async () => {
            changedNameEditedStarted.resolve();
            await releaseChangedNameEdited.promise;
        };

        const staleForeignWrite = api.setBrowserDocumentDrafts(
            documentDraft(
                'instance-materialize-foreign',
                changedWorkingRef,
                changedToken,
                1,
                'Stale draft against externally changed file',
            ),
        );
        await changedNameEditedStarted.promise;

        changedBytes = new TextEncoder().encode('%PDF-1.7 foreign replacement');
        changedModified = 3_000;
        expect(await changedDoc.materialize(true)).toMatchObject({ id: 1, witness: undefined });

        releaseChangedNameEdited.resolve();
        expect(await staleForeignWrite).toBe(false);
        expect(changedDoc.state().drafts).toBeUndefined();
    });

    it('rejects stale drafts across rewrite + undo during nameEdited, and stores post-undo drafts across unchanged materialize', async () => {
        const { repo, api, store } = await recovery();
        const diskBytes = new TextEncoder().encode('%PDF-1.7 picked');
        const lastModified = 1_000;
        const handle = createFileSystemFileHandle({
            name: 'undo-race.pdf',
            getFile: async () => new File([diskBytes], 'undo-race.pdf', { lastModified }),
        });
        const sourceRef = await repo.registerFile(new File([diskBytes], 'undo-race.pdf', { lastModified }), { saveHandle: handle });
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const entry = await repo.requireEntry(workingRef);
        const doc = entry.doc!;
        expect(doc.state().current).toBeNull();
        const rev1Token = repo.tokenOf(entry);

        // 1. Rewrite + undo returns current to null (and token to :1) while nameEdited awaits: stale draft must be rejected.
        const firstNameEditedStarted = Promise.withResolvers<void>();
        const releaseFirstNameEdited = Promise.withResolvers<void>();
        let pauseFirst = true;
        repo.onDirectoryEdited = async () => {
            if (!pauseFirst) {
                return;
            }
            pauseFirst = false;
            firstNameEditedStarted.resolve();
            await releaseFirstNameEdited.promise;
        };

        const staleAcrossUndo = api.setBrowserDocumentDrafts(
            documentDraft('instance-undo-race', workingRef, rev1Token, 1, 'Stale draft before rewrite + undo'),
        );
        await firstNameEditedStarted.promise;

        await repo.write(workingRef, new TextEncoder().encode('%PDF-1.7 rev2'), { expectedDocumentRevisionToken: rev1Token });
        const rev2Token = repo.tokenOf(entry);
        await repo.restoreRevision(workingRef, rev1Token, rev2Token);
        expect(doc.state().current).toBeNull();
        expect(doc.state().byteRevision).toBeGreaterThan(0);
        expect(repo.tokenOf(entry)).toBe(rev1Token);

        releaseFirstNameEdited.resolve();
        expect(await staleAcrossUndo).toBe(false);
        expect(doc.state().drafts).toBeUndefined();
        const manifestAfterUndo = JSON.parse(new TextDecoder().decode(await store.port.read(`documents/${doc.id}/manifest.json`))) as {
            drafts?: string;
        };
        expect(manifestAfterUndo.drafts).toBeUndefined();

        // 2. Fresh draft captured after the earlier undo (next > 2, current === null) must succeed when unchanged baseline materializes (null -> 1).
        const secondNameEditedStarted = Promise.withResolvers<void>();
        const releaseSecondNameEdited = Promise.withResolvers<void>();
        repo.onDirectoryEdited = async () => {
            secondNameEditedStarted.resolve();
            await releaseSecondNameEdited.promise;
        };

        const postUndoDrafts: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-undo-race',
            workingRef,
            rev1Token,
            2,
            'Valid post-undo draft across materialize',
        );
        const postUndoWrite = api.setBrowserDocumentDrafts(postUndoDrafts);
        await secondNameEditedStarted.promise;

        expect(await doc.materialize()).toMatchObject({ id: 1, witness: doc.state().baseline });
        releaseSecondNameEdited.resolve();

        expect(await postUndoWrite).toBe(true);
        expect(doc.state().drafts).toEqual(postUndoDrafts);
        const manifestAfterPostUndo = JSON.parse(new TextDecoder().decode(await store.port.read(`documents/${doc.id}/manifest.json`))) as {
            drafts?: string;
        };
        expect(manifestAfterPostUndo.drafts).toBeDefined();
    });

    it('stores drafts across ownCurrentFile moves, rejects drafts across foreign Save As staging/publication, preserves stageAppend rescue, and accepts drafts on undone untitled r1', async () => {
        const { repo, api } = await recovery();
        const { browserPublication, rememberFileHandle } = await import('@app/platform/browser/browserPublication');

        // 1. S4: ownCurrentFile() moving a retained redo revision must not reject a concurrent draft write.
        const moveRef = await repo.createStoredDocument('move-copy.pdf', new TextEncoder().encode('%PDF-1.7 base'), {
            mimeType: 'application/pdf',
            kind: 'working',
            saveKind: 'pdf',
        });
        const moveEntry = await repo.requireEntry(moveRef);
        const moveDoc = moveEntry.doc!;
        expect(await moveDoc.mutate(1, { kind: 'append', bytes: new TextEncoder().encode('+redo'), drafts: 'clear' })).toMatchObject({
            status: 'committed',
            revision: { id: 2 },
        });
        await moveDoc.retain([1, 2]);
        expect(await moveDoc.restore(2, 1)).toMatchObject({ status: 'committed', revision: { id: 1 } });
        const moveToken = repo.tokenOf(moveEntry);
        const moveDraft: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-move',
            moveRef,
            moveToken,
            1,
            'Draft across ownCurrentFile',
        );
        const moveNameEditedStarted = Promise.withResolvers<void>();
        const releaseMoveNameEdited = Promise.withResolvers<void>();
        repo.onDirectoryEdited = async () => {
            moveNameEditedStarted.resolve();
            await releaseMoveNameEdited.promise;
        };
        const moveWrite = api.setBrowserDocumentDrafts(moveDraft);
        await moveNameEditedStarted.promise;
        await moveDoc.ownCurrentFile();
        releaseMoveNameEdited.resolve();
        expect(await moveWrite).toBe(true);
        expect(moveDoc.state().drafts).toEqual(moveDraft);

        // Reset onDirectoryEdited for subsequent assertions.
        repo.onDirectoryEdited = async () => {};

        // 2. S5: Foreign Save As staging, pendingPublish, conflict/failure rollback, and publication token change.

        const picked = makeWritableHandle('foreign-browser.pdf', '%PDF-1.7 orig', 1_000);
        const copy = makeWritableHandle('foreign-browser-copy.pdf', '', 2_000);
        rememberFileHandle('foreign-browser-copy', copy.handle);
        const sourceRef = await repo.registerFile(
            new File([picked.disk.bytes], 'foreign-browser.pdf', { lastModified: picked.disk.lastModified }),
            { saveHandle: picked.handle },
        );
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const entry = await repo.requireEntry(workingRef);
        const doc = entry.doc!;
        const rev1Token = repo.tokenOf(entry);

        // External replacement on disk.
        picked.disk.bytes = new TextEncoder().encode('%PDF-1.7 foreign replacement');
        picked.disk.lastModified = 3_000;

        // Pause Save As after publish() stages witness into pendingPublish.
        const stagedStarted = Promise.withResolvers<void>();
        const releaseStaged = Promise.withResolvers<void>();
        const realPublish = browserPublication.publish.bind(browserPublication);
        const publishSpy = vi.spyOn(browserPublication, 'publish').mockImplementationOnce(async (dest, src, expected, stage, reserve) =>
            realPublish(
                dest,
                src,
                expected,
                async (witness) => {
                    await stage(witness);
                    stagedStarted.resolve();
                    await releaseStaged.promise;
                },
                reserve,
            ),
        );

        const revisionEvents: string[] = [];
        const stopListening = repo.onDocumentRevisionChanged((event) => revisionEvents.push(`${event.reason}:${event.token}`));

        const saveAsPromise = repo.save(workingRef, rev1Token, { saveAs: 'handle:foreign-browser-copy' });
        await stagedStarted.promise;

        // While foreign-staged (including with staged pendingPublish), old `:1` draft is rejected.
        expect(doc.state().current?.foreign).toBe('staged');
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-foreign-browser', workingRef, rev1Token, 1, 'Rejected during foreign pendingPublish'),
            ),
        ).toBe(false);

        releaseStaged.resolve();
        expect(await saveAsPromise).toMatchObject({ status: 'saved', revision: { id: 1, foreign: 'committed' } });
        publishSpy.mockRestore();
        stopListening();

        const publishedToken = repo.tokenOf(entry);
        expect(publishedToken).toBe(`drt1:browser:${doc.id}:1:f`);
        expect(revisionEvents).toEqual([`save-sync:${publishedToken}`]);

        // Stale pre-Save-As `:1` draft arriving after publication is rejected.
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-foreign-browser', workingRef, rev1Token, 1, 'Rejected stale pre-Save-As draft'),
            ),
        ).toBe(false);

        // Fresh post-publication draft using the new save-sync token succeeds and survives close & reopen.
        const postPublishDraft: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-foreign-browser',
            workingRef,
            publishedToken,
            2,
            'Valid post-Save-As draft',
        );
        expect(await api.setBrowserDocumentDrafts(postPublishDraft)).toBe(true);
        expect(doc.state().drafts).toEqual(postPublishDraft);

        // S5 reopen persistence: published `:1:f` draft survives close & reopen, still rejects `:1`, and matches checkpoint replay.
        await repo.release(workingRef);
        const reopenedEntry = await repo.requireEntry(workingRef);
        expect(repo.tokenOf(reopenedEntry)).toBe(publishedToken);
        expect(reopenedEntry.doc?.state().drafts).toEqual(postPublishDraft);
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-foreign-browser', workingRef, rev1Token, 3, 'Rejected stale :1 after reopen'),
            ),
        ).toBe(false);
        expect(
            await api.setBrowserDocumentDrafts({
                ...postPublishDraft,
                annotationMutationGeneration: 4,
                payload: { entities: [{ contents: 'Accepted :1:f after reopen' }] },
            }),
        ).toBe(true);

        // Mutating to rev 2 and restoring back to publishedToken (:1:f) still parses cleanly.
        await repo.write(workingRef, new TextEncoder().encode('%PDF-1.7 rev2 after foreign saveAs'), {
            expectedDocumentRevisionToken: publishedToken,
        });
        const rev2AfterForeign = repo.tokenOf(reopenedEntry);
        await repo.restoreRevision(workingRef, publishedToken, rev2AfterForeign);
        expect(repo.tokenOf(reopenedEntry)).toBe(publishedToken);

        // S5 reopen persistence (pre-publish): staged foreign bytes survive close & reopen rejecting `:1` drafts (no pendingPublish, un-adopted pendingPublish, and adopted pendingPublish -> `:1:f`).
        const prePublishPicked = makeWritableHandle('pre-publish-foreign.pdf', '%PDF-1.7 pre-orig', 1_000);
        const prePublishCopy = makeWritableHandle('pre-publish-copy.pdf', '', 2_000);
        rememberFileHandle('pre-publish-copy', prePublishCopy.handle);
        const prePublishSource = await repo.registerFile(
            new File([prePublishPicked.disk.bytes], 'pre-publish-foreign.pdf', { lastModified: prePublishPicked.disk.lastModified }),
            { saveHandle: prePublishPicked.handle },
        );
        const prePublishWorking = await repo.cloneAsWorkingCopy(prePublishSource);
        const prePublishEntry = await repo.requireEntry(prePublishWorking);
        const prePublishToken = repo.tokenOf(prePublishEntry);
        prePublishPicked.disk.bytes = new TextEncoder().encode('%PDF-1.7 pre-foreign');
        prePublishPicked.disk.lastModified = 5_000;

        // (a) No pendingPublish across close & reopen.
        expect(await prePublishEntry.doc!.materialize(true)).toMatchObject({ id: 1, foreign: 'staged' });
        await repo.release(prePublishWorking);
        const reopenedPrePublish = await repo.requireEntry(prePublishWorking);
        expect(reopenedPrePublish.doc?.state().current?.foreign).toBe('staged');
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-pre-publish', prePublishWorking, prePublishToken, 1, 'Rejected after pre-publish reopen'),
            ),
        ).toBe(false);

        // (b) Un-adopted pendingPublish across close & reopen keeps foreign: 'staged' and rejects `:1`.
        const unadoptedSpy = vi.spyOn(browserPublication, 'publish').mockImplementationOnce(async (_dest, _src, _expected, stage) => {
            await stage('unmatched-staged-witness');
            throw new Error('crash before write');
        });
        await expect(repo.save(prePublishWorking, prePublishToken, { saveAs: 'handle:pre-publish-copy' })).rejects.toThrow(
            'crash before write',
        );
        unadoptedSpy.mockRestore();
        await repo.release(prePublishWorking);
        const reopenedUnadopted = await repo.requireEntry(prePublishWorking);
        expect(reopenedUnadopted.doc?.state().current?.foreign).toBe('staged');
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-pre-publish', prePublishWorking, prePublishToken, 2, 'Rejected after unadopted reopen'),
            ),
        ).toBe(false);

        // (c) Adopted pendingPublish on reopen transitions foreign: 'staged' -> 'committed' and token to `:1:f`.
        const adoptedSpy = vi.spyOn(browserPublication, 'publish').mockImplementationOnce(async (dest, src, expected, stage, reserve) => {
            await realPublish(dest, src, expected, stage, reserve);
            throw new Error('crash after write before ack');
        });
        await expect(repo.save(prePublishWorking, prePublishToken, { saveAs: 'handle:pre-publish-copy' })).rejects.toThrow(
            'crash after write before ack',
        );
        adoptedSpy.mockRestore();
        await repo.release(prePublishWorking);
        const reopenedAdopted = await repo.requireEntry(prePublishWorking);
        const adoptedToken = repo.tokenOf(reopenedAdopted);
        expect(reopenedAdopted.doc?.state().current?.foreign).toBe('committed');
        expect(adoptedToken).toBe(`drt1:browser:${reopenedAdopted.doc!.id}:1:f`);
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-pre-publish', prePublishWorking, prePublishToken, 3, 'Rejected old :1 after adopted reopen'),
            ),
        ).toBe(false);
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-pre-publish', prePublishWorking, adoptedToken, 4, 'Accepted :1:f after adopted reopen'),
            ),
        ).toBe(true);

        // 3. ADR 0010 rescue + S6 undo after append rescue: stageAppend -> save (conflict) -> Save As of r2 -> undo to r1 restores `:1:f`, rejects `:1`, and accepts `:1:f` across reopen.
        const rescuePicked = makeWritableHandle('rescue.pdf', '%PDF-1.7 rescue-orig', 1_000);
        const rescueCopy = makeWritableHandle('rescue-copy.pdf', '', 2_000);
        rememberFileHandle('rescue-copy', rescueCopy.handle);
        const rescueSource = await repo.registerFile(
            new File([rescuePicked.disk.bytes], 'rescue.pdf', { lastModified: rescuePicked.disk.lastModified }),
            { saveHandle: rescuePicked.handle },
        );
        const rescueWorking = await repo.cloneAsWorkingCopy(rescueSource);
        const rescueEntry = await repo.requireEntry(rescueWorking);
        const rescueToken = repo.tokenOf(rescueEntry);
        rescuePicked.disk.bytes = new TextEncoder().encode('%PDF-1.7 rescue-foreign');
        rescuePicked.disk.lastModified = 4_000;

        const lease = await repo.stageAppend(
            rescueWorking,
            rescueToken,
            async (file, base) => {
                const extra = new TextEncoder().encode(' +edit');
                await file.writeAt(base, extra);
                return base + extra.byteLength;
            },
            { allowForeignBase: true },
        );
        expect(lease).not.toBeNull();
        expect(rescueEntry.doc?.state().current?.foreign).toBe('staged');
        // Drafts remain rejected while foreign bytes are staged for rescue.
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-rescue', rescueWorking, rescueToken, 1, 'Rejected during stageAppend foreign staging'),
            ),
        ).toBe(false);
        expect(await repo.save(rescueWorking, rescueToken, { commit: lease! })).toEqual({ status: 'conflict' });
        const committedRescueToken = repo.tokenOf(rescueEntry);
        expect(committedRescueToken).not.toBe(rescueToken);
        await repo.retainRevisions(rescueWorking, [rescueToken, committedRescueToken]);
        expect(await repo.save(rescueWorking, committedRescueToken, { saveAs: 'handle:rescue-copy' })).toMatchObject({ status: 'saved' });
        expect(new TextDecoder().decode(rescueCopy.disk.bytes)).toBe('%PDF-1.7 rescue-foreign +edit');

        // S6: Undo to r1 restores foreign bytes with token `:1:f`, rejects original `:1` drafts, and accepts `:1:f` drafts (including after reopen).
        await repo.restoreRevision(rescueWorking, rescueToken, committedRescueToken);
        const restoredForeignToken = repo.tokenOf(rescueEntry);
        expect(rescueEntry.doc?.state().current?.foreign).toBe('committed');
        expect(restoredForeignToken).toBe(`drt1:browser:${rescueEntry.doc!.id}:1:f`);
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-rescue', rescueWorking, rescueToken, 2, 'Rejected stale :1 after undo to foreign r1'),
            ),
        ).toBe(false);
        const restoredForeignDraft: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-rescue',
            rescueWorking,
            restoredForeignToken,
            3,
            'Accepted :1:f after undo to foreign r1',
        );
        expect(await api.setBrowserDocumentDrafts(restoredForeignDraft)).toBe(true);
        await repo.release(rescueWorking);
        const reopenedRescue = await repo.requireEntry(rescueWorking);
        expect(repo.tokenOf(reopenedRescue)).toBe(restoredForeignToken);
        expect(reopenedRescue.doc?.state().drafts).toEqual(restoredForeignDraft);
        expect(
            await api.setBrowserDocumentDrafts(
                documentDraft('instance-rescue', rescueWorking, rescueToken, 4, 'Rejected stale :1 after reopen of undone foreign r1'),
            ),
        ).toBe(false);
        expect(
            await api.setBrowserDocumentDrafts({
                ...restoredForeignDraft,
                annotationMutationGeneration: 5,
                payload: { entities: [{ contents: 'Accepted :1:f after reopen of undone foreign r1' }] },
            }),
        ).toBe(true);

        // 4. Untitled working copy -> mutate to r2 -> Save As -> undo to r1 still accepts drafts.
        const untitledCopy = makeWritableHandle('untitled-copy.pdf', '', 1_000);
        rememberFileHandle('untitled-copy', untitledCopy.handle);
        const untitledRef = await repo.createStoredDocument('untitled.pdf', new TextEncoder().encode('%PDF-1.7 untitled r1'), {
            mimeType: 'application/pdf',
            kind: 'working',
            saveKind: 'pdf',
        });
        const untitledEntry = await repo.requireEntry(untitledRef);
        const untitledR1Token = repo.tokenOf(untitledEntry);
        await repo.write(untitledRef, new TextEncoder().encode('%PDF-1.7 untitled r2'), { expectedDocumentRevisionToken: untitledR1Token });
        const untitledR2Token = repo.tokenOf(untitledEntry);
        await repo.retainRevisions(untitledRef, [untitledR1Token, untitledR2Token]);
        expect(await repo.save(untitledRef, untitledR2Token, { saveAs: 'handle:untitled-copy' })).toMatchObject({ status: 'saved' });
        await repo.restoreRevision(untitledRef, untitledR1Token, untitledR2Token);
        expect(untitledEntry.doc?.state().current?.foreign).toBeUndefined();
        const untitledDraft: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-untitled',
            untitledRef,
            untitledR1Token,
            1,
            'Valid draft on undone untitled r1',
        );
        expect(await api.setBrowserDocumentDrafts(untitledDraft)).toBe(true);
        expect(untitledEntry.doc?.state().drafts).toEqual(untitledDraft);
    });

    it('withholds a pre-stageAppend :1 draft during workspace recovery when foreign bytes are staged (:1:s) while keeping ADR 0010 rescue working', async () => {
        const { repo, api, store } = await recovery();
        const { rememberFileHandle } = await import('@app/platform/browser/browserPublication');
        const { nextTick, ref } = await import('vue');
        const { useWorkspaceDocumentSessions } =
            await import('@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions');
        const { restoreWorkspaceCheckpoint } = await import('@app/modules/workspace-shell/checkpoint/restoreWorkspaceCheckpoint');
        const { createWorkspaceExposeFixture } = await import('@tests/unit/app/modules/workspace-shell/workspaceTestFixtures');
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));

        const { disk, handle } = makeWritableHandle('staged-recovery.pdf', '%PDF-1.7 original', 1_000);
        const sourceRef = await repo.registerFile(new File([disk.bytes], 'staged-recovery.pdf', { lastModified: disk.lastModified }), {
            saveHandle: handle,
        });
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const entry = await repo.requireEntry(workingRef);
        const docId = entry.doc!.id;
        const originalToken = repo.tokenOf(entry);
        expect(originalToken).toBe(`drt1:browser:${docId}:1`);

        // 1. Store a valid `:1` draft against the original PDF before external replacement + stageAppend.
        const originalDraft: IWorkspaceCheckpointAnnotationRecovery = documentDraft(
            'instance-staged-recovery',
            workingRef,
            originalToken,
            1,
            'Draft from original PDF before external replacement',
        );
        expect(await api.setBrowserDocumentDrafts(originalDraft)).toBe(true);

        // 2. External program replaces the source PDF; stageAppend stages foreign bytes (`foreign: 'staged'`, token `:1:s`).
        disk.bytes = new TextEncoder().encode('%PDF-1.7 externally replaced');
        disk.lastModified = 2_000;
        const lease = await repo.stageAppend(
            workingRef,
            originalToken,
            async (file, base) => {
                const extra = new TextEncoder().encode(' +staged');
                await file.writeAt(base, extra);
                return base + extra.byteLength;
            },
            { allowForeignBase: true },
        );
        expect(lease).not.toBeNull();
        expect(entry.doc?.state().current?.foreign).toBe('staged');
        expect(repo.tokenOf(entry)).toBe(`drt1:browser:${docId}:1:s`);
        // ADR 0010 callers using pre-staging `:1` token still pass assertDocumentRevisionCurrent and discardAppend.
        await expect(repo.assertDocumentRevisionCurrent(workingRef, originalToken)).resolves.toBeUndefined();
        await repo.discardAppend(workingRef, lease!);

        // 3. Simulate crash/unload and reclaim workspace checkpoint in a fresh recovery pass.
        await repo.release(workingRef);
        const claimed = await api.claimBrowserWorkspaceCheckpoint('recovery-window');
        expect(claimed).not.toBeNull();
        const recoveredTab = claimed!.tabs.find((tab) => tab.workingCopyRef === workingRef);
        expect(recoveredTab?.annotationRecovery).toEqual(originalDraft);

        const reopenedRevision = await repo.getDocumentRevision(workingRef);
        expect(reopenedRevision.token).toBe(`drt1:browser:${docId}:1:s`);
        expect(reopenedRevision.token).not.toBe(originalDraft.workingByteRevision);

        // 4. Exercise restoreWorkspaceCheckpoint (applyAnnotationRecovery): must reject `:1` onto `:1:s`, hold drafts on disk, and not replay.
        const tabs = ref<Array<{ id: string }>>([]);
        const documentSessions = useWorkspaceDocumentSessions({ activeTabId: ref(null), tabs });
        const settleDrafts = vi.fn();
        const restoreCanonicalAnnotationRecovery = vi.fn();
        const restoring = restoreWorkspaceCheckpoint(claimed!, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: (checkpoint) => {
                tabs.value = checkpoint.tabs.map((tab) => ({ id: tab.tabId }));
            },
            activateTab: () => {},
        });
        await nextTick();
        const session = documentSessions.getSession(recoveredTab!.tabId)!;
        session.attachWorkspace(
            recoveredTab!.tabId,
            createWorkspaceExposeFixture({
                holdDocumentDrafts: () => settleDrafts,
                restoreCanonicalAnnotationRecovery,
                handleOpenFileWithResult: async () => {
                    await session.runOpen(
                        {
                            kind: 'restore',
                            target: { fileName: 'staged-recovery.pdf', originalPath: recoveredTab!.sourceRef! },
                        },
                        async () => {
                            session.commitFile({
                                originalPath: recoveredTab!.sourceRef!,
                                workingCopyPath: workingRef,
                                isDjvu: false,
                                revisionInfo: reopenedRevision,
                            });
                            return { presentation: Promise.resolve({ status: 'presented' as const }) };
                        },
                    ).finished;
                    return true;
                },
                getAutomationStateSnapshot: () => ({
                    ...createWorkspaceExposeFixture().getAutomationStateSnapshot(),
                    workingCopyPath: workingRef,
                    documentIdentity: reopenedRevision,
                }),
            }),
        );

        const failedPaths = await restoring;
        expect(failedPaths).toEqual([recoveredTab!.sourceRef ?? workingRef]);
        expect(restoreCanonicalAnnotationRecovery).not.toHaveBeenCalled();
        expect(settleDrafts).toHaveBeenCalledWith(false);

        // Stored `:1` draft stays preserved on disk intact and is not overwritten.
        const reopenedEntry = await repo.requireEntry(workingRef);
        expect(reopenedEntry.doc?.state().drafts).toEqual(originalDraft);
        const manifest = JSON.parse(new TextDecoder().decode(await store.port.read(`documents/${docId}/manifest.json`))) as {
            drafts?: string;
        };
        expect(manifest.drafts).toBeDefined();

        // 5. Confirm ADR 0010 stageAppend -> save conflict -> Save As rescue still succeeds using pre-staging `:1` token.
        const { disk: copyDisk, handle: copyHandle } = makeWritableHandle('staged-recovery-copy.pdf', '', 3_000);
        rememberFileHandle('staged-recovery-copy', copyHandle);
        const rescueLease = await repo.stageAppend(
            workingRef,
            originalToken,
            async (file, base) => {
                const extra = new TextEncoder().encode(' +rescued');
                await file.writeAt(base, extra);
                return base + extra.byteLength;
            },
            { allowForeignBase: true },
        );
        expect(rescueLease).not.toBeNull();
        expect(await repo.save(workingRef, originalToken, { commit: rescueLease! })).toEqual({ status: 'conflict' });
        const rev2Token = repo.tokenOf(reopenedEntry);
        expect(rev2Token).toBe(`drt1:browser:${docId}:2`);
        expect(await repo.save(workingRef, rev2Token, { saveAs: 'handle:staged-recovery-copy' })).toMatchObject({ status: 'saved' });
        expect(new TextDecoder().decode(copyDisk.bytes)).toBe('%PDF-1.7 externally replaced +rescued');
    });

    it('reports failed checkpoint naming honestly, retries after transient failure, and preserves an unnamed first byte edit for recovery', async () => {
        const { store, repo, api } = await recovery();
        const disk = { bytes: new TextEncoder().encode('%PDF-1.7 original'), lastModified: 1_000 };
        const handle = createFileSystemFileHandle({
            name: 'first-edit.pdf',
            getFile: async () => new File([disk.bytes], 'first-edit.pdf', { lastModified: disk.lastModified }),
        });
        const sourceRef = await repo.registerFile(new File([disk.bytes], 'first-edit.pdf', { lastModified: disk.lastModified }), {
            saveHandle: handle,
        });
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const entry = await repo.requireEntry(workingRef);
        const docId = entry.doc!.id;
        const originalToken = repo.tokenOf(entry);

        let failCheckpoints = true;
        const writeAtomic = store.port.writeAtomic.bind(store.port);
        vi.spyOn(store.port, 'writeAtomic').mockImplementation(async (target, bytes) => {
            if (failCheckpoints && target.startsWith('workspaces/')) {
                throw new DOMException('Injected checkpoint write failure', 'QuotaExceededError');
            }
            return writeAtomic(target, bytes);
        });

        const namingOutcomes: boolean[] = [];
        repo.onDirectoryEdited = async (directory) => {
            try {
                const persisted = await api.nameBrowserWorkspaceDirectory('window-fault', directory);
                namingOutcomes.push(persisted);
                return persisted;
            } catch {
                namingOutcomes.push(false);
                return false;
            }
        };

        // First byte edit succeeds even when checkpoint naming fails, and naming acknowledges `false`.
        const lease = await repo.stageAppend(workingRef, originalToken, async (file, base) => {
            const extra = new TextEncoder().encode(' +first-byte-edit');
            await file.writeAt(base, extra);
            return base + extra.byteLength;
        });
        expect(lease).not.toBeNull();
        await repo.commitAppend(workingRef, originalToken, lease!);
        expect(namingOutcomes).toEqual([false]);
        const snap = entry.doc!.snapshot();
        expect(snap.next).toBe(3);
        expect(snap.drafts).toBeUndefined();
        expect(snap.pendingPublish).toBeUndefined();
        expect(snap.unsettled).toBeUndefined();
        expect(await store.port.list('workspaces')).toEqual([]);

        // Once the transient checkpoint fault clears, a subsequent naming call retries and persists.
        failCheckpoints = false;
        expect(await repo.nameEdited(entry)).toBe(true);
        expect(namingOutcomes).toEqual([false, true]);
        const checkpointsAfterRetry = await readWorkspaceCheckpoints(store.port);
        expect(Object.values(checkpointsAfterRetry.get('window-fault')?.tabs ?? {}).map((tab) => tab.directory)).toContain(docId);

        // Even with all checkpoints removed (simulating crash while checkpoint write was failing), recovery preserves the first byte edit.
        await removeWorkspaceCheckpoint(store.port, 'window-fault');
        await repo.release(workingRef);
        const claimed = await api.claimBrowserWorkspaceCheckpoint('recovery-window');
        expect(claimed?.tabs.some((tab) => tab.workingCopyRef === workingRef)).toBe(true);
        expect(new TextDecoder().decode(await repo.read(workingRef))).toBe('%PDF-1.7 original +first-byte-edit');
    });

    it('keeps every recovered unsaved tab named in the checkpoint across consecutive reloads without duplicating tabs', async () => {
        const { store, repo, api } = await recovery();
        const windowId = 'reload-two-tabs';
        const refA = createBrowserDocumentRef('first.pdf', 'dir-a');
        const refB = createBrowserDocumentRef('second.pdf', 'dir-b');
        const docA = await createDocument(store, { id: 'dir-a', name: 'first.pdf', source: new Blob(['%PDF-1.7 A']) });
        const docB = await createDocument(store, { id: 'dir-b', name: 'second.pdf', source: new Blob(['%PDF-1.7 B']) });
        await docA.close();
        await docB.close();
        const layout = {
            version: 1,
            capturedAt: 1_000,
            activePaneId: 'pane-1',
            activeTabId: 'tab-a',
            layout: { type: 'leaf', paneId: 'pane-1' },
            panes: [{ paneId: 'pane-1', tabIds: ['tab-a', 'tab-b'], activeTabId: 'tab-a' }],
            tabs: [
                {
                    tabId: 'tab-a',
                    paneId: 'pane-1',
                    fileName: 'first.pdf',
                    sourceRef: refA,
                    workingCopyRef: refA,
                    isDirty: true,
                    isDjvu: false,
                    currentPage: null,
                    zoom: null,
                    zoomMode: null,
                },
                {
                    tabId: 'tab-b',
                    paneId: 'pane-1',
                    fileName: 'second.pdf',
                    sourceRef: refB,
                    workingCopyRef: refB,
                    isDirty: true,
                    isDjvu: false,
                    currentPage: null,
                    zoom: null,
                    zoomMode: null,
                },
            ],
        };
        await writeWorkspaceCheckpoint(store.port, windowId, {
            tabs: {
                'dir-a': { directory: 'dir-a', view: null },
                'dir-b': { directory: 'dir-b', view: null },
            },
            layout,
        });

        repo.onDirectoryEdited = (directory) => api.nameBrowserWorkspaceDirectory(windowId, directory);
        const firstClaim = await api.claimBrowserWorkspaceCheckpoint(windowId);
        expect(firstClaim?.tabs.map((tab) => tab.workingCopyRef)).toEqual([refA, refB]);
        const afterFirstClaim = (await readWorkspaceCheckpoints(store.port)).get(windowId);
        expect(
            Object.values(afterFirstClaim?.tabs ?? {})
                .map((tab) => tab.directory)
                .sort(),
        ).toEqual(['dir-a', 'dir-b']);
        await api.saveBrowserWorkspaceCheckpoint(windowId, firstClaim!);
        await Promise.all([repo.release(refA), repo.release(refB)]);

        // Second reload in a fresh module instance must recover each tab exactly once.
        vi.resetModules();
        const second = await recovery();
        second.repo.onDirectoryEdited = (directory) => second.api.nameBrowserWorkspaceDirectory(windowId, directory);
        const secondClaim = await second.api.claimBrowserWorkspaceCheckpoint(windowId);
        expect(secondClaim?.tabs.map((tab) => tab.workingCopyRef)).toEqual([refA, refB]);
        expect(secondClaim?.tabs.every((tab) => !tab.workingCopyLost)).toBe(true);
        expect(new TextDecoder().decode(await second.repo.read(refA))).toBe('%PDF-1.7 A');
        expect(new TextDecoder().decode(await second.repo.read(refB))).toBe('%PDF-1.7 B');
    });

    it('restores a two-tab browser checkpoint when one tab has malformed drafts, keeping the sibling tab, reopened document, and draft file intact', async () => {
        const { store, repo, api, diagnostics } = await recovery();
        const windowId = 'two-tab-malformed-draft';
        const healthyRef = createBrowserDocumentRef('healthy.pdf', 'dir-healthy');
        const malformedRef = createBrowserDocumentRef('malformed.pdf', 'dir-malformed');
        const healthyDoc = await createDocument(store, { id: 'dir-healthy', name: 'healthy.pdf', source: new Blob(['%PDF-1.7 HEALTHY']) });
        const malformedDoc = await createDocument(store, {
            id: 'dir-malformed',
            name: 'malformed.pdf',
            source: new Blob(['%PDF-1.7 MALFORMED']),
        });

        const healthyDrafts: IWorkspaceCheckpointAnnotationRecovery = {
            artifactId: 'healthy-draft',
            documentInstanceId: 'instance-healthy',
            workingCopyRef: healthyRef,
            workingByteRevision: 'drt1:browser:dir-healthy:1',
            annotationMutationGeneration: 3,
            payload: { entities: [{ contents: 'Healthy sibling note' }] },
        };
        await healthyDoc.setDrafts(1, healthyDrafts);
        await malformedDoc.setDrafts(1, {
            artifactId: 'invalid id with spaces',
            documentInstanceId: '',
            workingCopyRef: 42,
            workingByteRevision: '',
            annotationMutationGeneration: -5,
            payload: { entities: [{ contents: 'Kept raw draft on disk' }] },
        });

        const malformedManifest = JSON.parse(new TextDecoder().decode(await store.port.read('documents/dir-malformed/manifest.json'))) as {
            drafts?: string;
        };
        expect(malformedManifest.drafts).toBeDefined();
        const malformedDraftPath = `documents/dir-malformed/${malformedManifest.drafts!}`;
        const draftBytesBefore = await store.port.read(malformedDraftPath);

        await healthyDoc.close();
        await malformedDoc.close();

        await writeWorkspaceCheckpoint(store.port, windowId, {
            tabs: {
                'dir-healthy': { directory: 'dir-healthy', view: null },
                'dir-malformed': { directory: 'dir-malformed', view: null },
            },
            layout: {
                version: 1,
                capturedAt: 2_000,
                activePaneId: 'pane-1',
                activeTabId: 'tab-healthy',
                layout: { type: 'leaf', paneId: 'pane-1' },
                panes: [{ paneId: 'pane-1', tabIds: ['tab-healthy', 'tab-malformed'], activeTabId: 'tab-healthy' }],
                tabs: [
                    {
                        tabId: 'tab-healthy',
                        paneId: 'pane-1',
                        fileName: 'healthy.pdf',
                        sourceRef: healthyRef,
                        workingCopyRef: healthyRef,
                        isDirty: true,
                        isDjvu: false,
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: null,
                    },
                    {
                        tabId: 'tab-malformed',
                        paneId: 'pane-1',
                        fileName: 'malformed.pdf',
                        sourceRef: malformedRef,
                        workingCopyRef: malformedRef,
                        isDirty: true,
                        isDjvu: false,
                        currentPage: 2,
                        zoom: 1,
                        zoomMode: null,
                    },
                ],
            },
        });

        const claimed = await api.claimBrowserWorkspaceCheckpoint(windowId);

        expect(claimed).not.toBeNull();
        expect(claimed?.tabs).toHaveLength(2);

        const claimedHealthy = claimed?.tabs.find((tab) => tab.workingCopyRef === healthyRef);
        expect(claimedHealthy).toMatchObject({
            tabId: 'tab-healthy',
            workingCopyRef: healthyRef,
            isDirty: true,
            annotationRecovery: healthyDrafts,
        });
        expect(claimedHealthy?.workingCopyLost).toBeUndefined();
        expect(claimedHealthy?.annotationRecoveryInvalid).toBeUndefined();

        const claimedMalformed = claimed?.tabs.find((tab) => tab.workingCopyRef === malformedRef);
        expect(claimedMalformed).toMatchObject({
            tabId: 'tab-malformed',
            workingCopyRef: malformedRef,
            isDirty: true,
            annotationRecoveryInvalid: true,
        });
        expect(claimedMalformed?.annotationRecovery).toBeUndefined();
        expect(claimedMalformed?.workingCopyLost).toBeUndefined();

        expect(new TextDecoder().decode(await repo.read(healthyRef))).toBe('%PDF-1.7 HEALTHY');
        expect(new TextDecoder().decode(await repo.read(malformedRef))).toBe('%PDF-1.7 MALFORMED');
        expect(await store.port.read(malformedDraftPath)).toEqual(draftBytesBefore);
        expect(diagnostics()).toContain('dir-malformed');

        // Renderer startup finishes opening the malformed tab and sends a payload-free clear;
        // both clears and overwrites must be refused (false) so commitDrafts blocks
        // subsequent page mutations (like rotate) from deleting the original draft file.
        const reopenedMalformedEntry = await repo.requireEntry(malformedRef);
        const reopenedRevision = repo.tokenOf(reopenedMalformedEntry);
        expect(
            await api.setBrowserDocumentDrafts({
                artifactId: 'document-drafts',
                documentInstanceId: 'instance-reopened',
                workingCopyRef: malformedRef,
                workingByteRevision: reopenedRevision,
                annotationMutationGeneration: 0,
            }),
        ).toBe(false);
        expect(await store.port.read(malformedDraftPath)).toEqual(draftBytesBefore);

        expect(
            await api.setBrowserDocumentDrafts(documentDraft('instance-reopened', malformedRef, reopenedRevision, 1, 'must not overwrite')),
        ).toBe(false);
        expect(await store.port.read(malformedDraftPath)).toEqual(draftBytesBefore);

        // Verify the real restoreWorkspaceCheckpoint + createWorkspaceDocumentRecovery flow installs
        // a failed draft hold for annotationRecoveryInvalid tabs, blocking BOTH page mutations
        // (commitDrafts()) and Save (commitDrafts('reported')) while keeping the draft file intact.
        const { nextTick, ref } = await import('vue');
        const { createWorkspaceDocumentRecovery } = await import('@app/modules/workspace-shell/checkpoint/createWorkspaceDocumentRecovery');
        const { restoreWorkspaceCheckpoint } = await import('@app/modules/workspace-shell/checkpoint/restoreWorkspaceCheckpoint');
        const { useWorkspaceDocumentSessions } =
            await import('@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions');
        const { createWorkspaceExposeFixture } = await import('@tests/unit/app/modules/workspace-shell/workspaceTestFixtures');
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        const platformWindowTabs = await import('@app/utils/platformWindowTabs');
        const setDraftsSpy = vi.fn(api.setBrowserDocumentDrafts);
        vi.spyOn(platformWindowTabs, 'getWindowTabsCapability').mockReturnValue({
            setDocumentDrafts: setDraftsSpy,
        } as never);
        const reportFailure = vi.fn();
        const tabs = ref<Array<{ id: string }>>([]);
        const documentSessions = useWorkspaceDocumentSessions({ activeTabId: ref(null), tabs });
        const reopenedHealthyRevision = await repo.getDocumentRevision(healthyRef);
        const reopenedMalformedRevision = await repo.getDocumentRevision(malformedRef);
        const restoreCanonicalHealthy = vi.fn();
        const restoreCanonicalMalformed = vi.fn();

        const restoring = restoreWorkspaceCheckpoint(claimed!, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: (checkpoint) => {
                tabs.value = checkpoint.tabs.map((tab) => ({ id: tab.tabId }));
            },
            activateTab: () => {},
        });
        await nextTick();

        const healthySession = documentSessions.getSession(claimedHealthy!.tabId)!;
        healthySession.attachWorkspace(
            claimedHealthy!.tabId,
            createWorkspaceExposeFixture({
                holdDocumentDrafts: () => () => {},
                restoreCanonicalAnnotationRecovery: restoreCanonicalHealthy,
                handleOpenFileWithResult: async () => {
                    await healthySession.runOpen(
                        {
                            kind: 'restore',
                            target: { fileName: 'healthy.pdf', originalPath: healthyRef },
                        },
                        async () => {
                            healthySession.commitFile({
                                originalPath: healthyRef,
                                workingCopyPath: healthyRef,
                                isDjvu: false,
                                revisionInfo: reopenedHealthyRevision,
                            });
                            return { presentation: Promise.resolve({ status: 'presented' as const }) };
                        },
                    ).finished;
                    return true;
                },
                getAutomationStateSnapshot: () => ({
                    ...createWorkspaceExposeFixture().getAutomationStateSnapshot(),
                    workingCopyPath: healthyRef,
                    documentIdentity: reopenedHealthyRevision,
                }),
            }),
        );

        const malformedSession = documentSessions.getSession(claimedMalformed!.tabId)!;
        const malformedDocRecovery = createWorkspaceDocumentRecovery({
            controller: malformedSession,
            pdfViewer: () =>
                ({
                    captureCanonicalAnnotationRecovery: () => ({
                        version: 1,
                        annotationMutationGeneration: 0,
                        entities: [],
                        drafts: [],
                    }),
                }) as never,
            pdfDocumentAnnotations: {
                application: ref({ store: { subscribe: () => () => undefined } }),
                textBoxDrafts: new Map(),
                joinRead: () => null,
                commentsStatus: ref('ready'),
            } as never,
            annotations: {
                captureAnnotationNoteDrafts: () => [],
                getAnnotationNoteDraftsChangeSignature: () => [],
                restoreAnnotationNoteDraft: () => undefined,
            },
            metadata: {
                bookmarkState: { bookmarkItems: ref([]) },
                pageLabelState: { pageLabelRanges: ref([]) },
                captureRecovery: () => ({}),
                restoreRecovery: () => undefined,
            } as never,
            reportFailure,
        });
        malformedSession.attachWorkspace(
            claimedMalformed!.tabId,
            createWorkspaceExposeFixture({
                holdDocumentDrafts: malformedDocRecovery.holdDrafts,
                restoreCanonicalAnnotationRecovery: restoreCanonicalMalformed,
                handleOpenFileWithResult: async () => {
                    await malformedSession.runOpen(
                        {
                            kind: 'restore',
                            target: { fileName: 'malformed.pdf', originalPath: malformedRef },
                        },
                        async () => {
                            malformedSession.commitFile({
                                originalPath: malformedRef,
                                workingCopyPath: malformedRef,
                                isDjvu: false,
                                revisionInfo: reopenedMalformedRevision,
                            });
                            return { presentation: Promise.resolve({ status: 'presented' as const }) };
                        },
                    ).finished;
                    return true;
                },
                getAutomationStateSnapshot: () => ({
                    ...createWorkspaceExposeFixture().getAutomationStateSnapshot(),
                    workingCopyPath: malformedRef,
                    documentIdentity: reopenedMalformedRevision,
                }),
            }),
        );

        const failedPaths = await restoring;
        expect(failedPaths).toEqual([malformedRef]);
        expect(restoreCanonicalMalformed).not.toHaveBeenCalled();
        expect(setDraftsSpy).not.toHaveBeenCalled();
        await expect(malformedDocRecovery.commitDrafts()).rejects.toThrow('Recovered annotation drafts that were not applied stay stored');
        await expect(malformedDocRecovery.commitDrafts('reported')).rejects.toThrow(
            'Recovered annotation drafts that were not applied stay stored',
        );
        expect(await store.port.read(malformedDraftPath)).toEqual(draftBytesBefore);
    });

    it('persists requiresSaveAsOnFirstSave and re-arms browser signed-original overwrite guard across orphan recovery', async () => {
        const { repo, api, store } = await recovery();
        const {
            getBrowserProtectedSignedOriginal,
            registerBrowserProtectedSignedOriginal,
            resetInMemoryBrowserProtectedSignedOriginalsForTests,
        } = await import('@app/platform/browser/browserSignedOriginalProtection');
        const { savePdfAsFromWorkingCopy, saveWorkingBytesToSource } = await import('@app/platform/browser-api/browserSaveTargets');

        const originalBytes = new TextEncoder().encode('%PDF-1.7 signed-original\n%%EOF\n');
        const editedBytes = new TextEncoder().encode('%PDF-1.7 edited-copy\n%%EOF\n');
        const originalCreateWritable = vi.fn(async () => {
            throw new Error('original handle must never be written');
        });
        const originalHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'signed-orphan.pdf',
                getFile: async () => new File([originalBytes], 'signed-orphan.pdf', { type: 'application/pdf', lastModified: 1_000 }),
                isSameEntry: async (other) => other === originalHandle || other === aliasHandle,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: originalCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;
        const aliasHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'signed-orphan.pdf',
                getFile: async () => new File([originalBytes], 'signed-orphan.pdf', { type: 'application/pdf', lastModified: 1_000 }),
                isSameEntry: async (other) => other === originalHandle || other === aliasHandle,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: originalCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;

        const sourceRef = await repo.registerFile(new File([originalBytes], 'signed-orphan.pdf', { lastModified: 1_000 }), {
            saveHandle: originalHandle,
        });
        const workingRef = await repo.cloneAsWorkingCopy(sourceRef);
        const workingEntry = await repo.requireEntry(workingRef);
        const token = repo.tokenOf(workingEntry);
        await repo.write(workingRef, editedBytes, { expectedDocumentRevisionToken: token });
        await registerBrowserProtectedSignedOriginal(workingRef);
        expect(getBrowserProtectedSignedOriginal(workingRef)).not.toBeNull();

        // Simulate tab restart with NO layout checkpoint mentioning this tab (orphan recovery) and empty in-memory guard map.
        await Promise.all(repo.openEntries().map((entry) => entry.doc?.close()));
        for (const entry of [...repo.openEntries()]) {
            repo.unload(entry.ref);
        }
        resetInMemoryBrowserProtectedSignedOriginalsForTests();
        expect(getBrowserProtectedSignedOriginal(workingRef)).toBeNull();

        // Remove any workspace checkpoint so recovery goes strictly through the orphan-tab path.
        for (const id of await store.port.list('workspaces')) {
            await store.port.remove(`workspaces/${id}`).catch(() => undefined);
        }

        const recovered = await api.claimBrowserWorkspaceCheckpoint('window-restarted');
        expect(recovered).not.toBeNull();
        expect(recovered!.tabs).toHaveLength(1);
        const recoveredTab = recovered!.tabs[0]!;
        expect(recoveredTab.requiresSaveAsOnFirstSave).toBe(true);
        expect(recoveredTab.wasEncrypted).toBeUndefined();
        expect(recoveredTab.workingCopyRef).not.toBeNull();
        expect(getBrowserProtectedSignedOriginal(recoveredTab.workingCopyRef!)).not.toBeNull();

        const recoveredRev = await repo.getDocumentRevision(recoveredTab.workingCopyRef!);
        // Direct Save to the original handle must be rejected.
        await expect(
            saveWorkingBytesToSource(recoveredTab.workingCopyRef!, { expectedDocumentRevisionToken: recoveredRev.token }),
        ).rejects.toThrow('Cannot overwrite the signed original PDF');

        // Save As choosing an alias of the original handle must also be rejected even without forbidOverwriteOriginal.
        const showSaveFilePicker = vi.fn(async () => aliasHandle);
        vi.stubGlobal('window', { showSaveFilePicker });
        try {
            await expect(
                savePdfAsFromWorkingCopy(recoveredTab.workingCopyRef!, undefined, { expectedDocumentRevisionToken: recoveredRev.token }),
            ).rejects.toThrow('Cannot overwrite the signed original PDF');
            expect(originalCreateWritable).not.toHaveBeenCalled();
        } finally {
            vi.unstubAllGlobals();
        }
    });
});

describe('browser recovery claim interleavings', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        vi.doMock('@app/platform/browser/browserFileHandleStore', () => ({
            fileHandleStore: {
                keys: async () => [],
                get: async () => undefined,
                put: async () => undefined,
                delete: async () => undefined,
            },
        }));
        vi.doMock('@app/platform/browser/browserRecentFilesStore', async (importOriginal) => ({
            ...(await importOriginal<typeof import('@app/platform/browser/browserRecentFilesStore')>()),
            tryReadRecentFilesFromStorage: () => [],
        }));
    });

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        vi.doUnmock('@app/platform/browser/browserFileHandleStore');
        vi.doUnmock('@app/platform/browser/browserRecentFilesStore');
        vi.resetModules();
    });

    it('preserves exactly-once claim, persisted checkpoint, and intact drafts across competing window interleavings', async () => {
        const scenarioArb = fc.record({
            windowCount: fc.constantFrom(2, 3),
            externalHolder: fc.constantFrom<'none' | 'closing' | 'live'>('none', 'none', 'closing', 'live'),
            hasShownLayout: fc.boolean(),
        });
        const regressionSamples = fc.sample(fc.tuple(fc.scheduler(), scenarioArb), { seed: 21_061, numRuns: 58 });
        const closingLeaseOutlivesWindowLockExample = regressionSamples[16]!;
        const competingRestartsRaceExample = regressionSamples[57]!;
        const liveHolderKeepsCheckpointExample: [
            fc.Scheduler,
            { windowCount: 2 | 3; externalHolder: 'none' | 'closing' | 'live'; hasShownLayout: boolean },
        ] = [fc.sample(fc.scheduler(), { seed: 21_062, numRuns: 1 })[0]!, { windowCount: 2, externalHolder: 'live', hasShownLayout: true }];

        await fc.assert(
            fc.asyncProperty(fc.scheduler(), scenarioArb, async (scheduler, scenario) => {
                const cluster = createBrowserRecoveryCluster();
                let releaseExternal: (() => void) | null = null;
                try {
                    const copyRef = createBrowserDocumentRef('copy.pdf', 'copy-directory');
                    const layout = scenario.hasShownLayout ? shownCheckpointLayout(copyRef, 1_000) : null;
                    const { ref } = await seedClosedWindowDraft(cluster.basePort, { layout });

                    if (scenario.externalHolder !== 'none') {
                        releaseExternal = await cluster.lockManager.acquireExternal('evb-document:copy-directory');
                        expect(releaseExternal).not.toBeNull();
                    }

                    const windowCount = scenario.externalHolder === 'closing' ? 1 : scenario.windowCount;
                    const windows = [];
                    for (let i = 0; i < windowCount; i += 1) {
                        windows.push(await cluster.spawnWindow(String(101 + i)));
                    }

                    let externalReleased = scenario.externalHolder === 'none';
                    let windowLockRequestedAfterDocRelease = false;
                    let closingReleaseScheduled = false;

                    cluster.setScheduler(scheduler);
                    cluster.lockManager.setHooks({
                        onRequest: async (name) => {
                            await scheduler.schedule(Promise.resolve(), `lock:request:${name}`);
                            if (name === 'evb-window:closed-window' && externalReleased) {
                                windowLockRequestedAfterDocRelease = true;
                            }
                        },
                        onAfterDecision: async (name, granted) => {
                            if (
                                scenario.externalHolder === 'closing' &&
                                !closingReleaseScheduled &&
                                name === 'evb-document:copy-directory' &&
                                !granted
                            ) {
                                closingReleaseScheduled = true;
                                void scheduler.schedule(Promise.resolve(), 'closing:release-doc-lease').then(() => {
                                    releaseExternal?.();
                                    releaseExternal = null;
                                    externalReleased = true;
                                });
                            }
                            await scheduler.schedule(Promise.resolve(), `lock:decision:${name}:${granted}`);
                        },
                        onQuery: async () => {
                            await scheduler.schedule(Promise.resolve(), 'lock:query');
                        },
                    });

                    const claimPromises = windows.map((win) => win.claimWorkspaceCheckpoint());
                    const results = await scheduler.waitFor(Promise.all(claimPromises));
                    cluster.setScheduler(null);

                    const claimers = results.filter((result) => result !== null);
                    // Safety: at most one window may claim the closed window's checkpoint.
                    expect(claimers.length).toBeLessThanOrEqual(1);

                    if (scenario.externalHolder === 'live') {
                        expect(claimers).toHaveLength(0);
                    } else if (scenario.externalHolder === 'none' || windowLockRequestedAfterDocRelease) {
                        // Liveness: when no live holder blocks the document, exactly one window must claim it.
                        expect(claimers).toHaveLength(1);
                    }

                    if (claimers.length === 1) {
                        const tab = claimers[0]!.tabs.find((entry) => entry.workingCopyRef === ref);
                        expect(tab).toBeDefined();
                        expect(tab?.workingCopyLost).not.toBe(true);
                        expect(tab?.annotationRecovery).toMatchObject({
                            workingCopyRef: ref,
                            payload: { entities: [{ contents: 'Copy note' }] },
                        });
                    } else {
                        // Persistence: an unclaimed checkpoint must remain on the port for a later window.
                        const remaining = await readWorkspaceCheckpoints(cluster.basePort);
                        expect(remaining.has('closed-window')).toBe(true);
                    }
                } finally {
                    releaseExternal?.();
                    await cluster.dispose();
                }
            }),
            {
                seed: 21_061,
                numRuns: 14,
                examples: [
                    // Regression #1977 (8a3381828a): closing window's document lease outlives its window lock.
                    closingLeaseOutlivesWindowLockExample,
                    // Regression #1977 (87e855b572): competing restarts contend on transient doc and window locks.
                    competingRestartsRaceExample,
                    // Regression #1639: live window holds the document lease while another window claims.
                    liveHolderKeepsCheckpointExample,
                ],
            },
        );
    });

    it('replays named multi-window recovery regressions under real exclusive lock semantics', async () => {
        // 1. #1977: closing window's document lease outlives its window lock, released when candidate window lock is taken.
        {
            const cluster = createBrowserRecoveryCluster();
            let releaseClosingDoc = await cluster.lockManager.acquireExternal('evb-document:copy-directory');
            try {
                const { ref } = await seedClosedWindowDraft(cluster.basePort);
                const starter = await cluster.spawnWindow('201');
                cluster.lockManager.setHooks({
                    onRequest: (name) => {
                        if (name === 'evb-window:closed-window' && releaseClosingDoc) {
                            releaseClosingDoc();
                            releaseClosingDoc = null;
                        }
                    },
                });
                const claimed = await starter.claimWorkspaceCheckpoint();
                expect(claimed?.tabs).toHaveLength(1);
                expect(claimed?.tabs[0]).toMatchObject({
                    workingCopyRef: ref,
                    annotationRecovery: { workingCopyRef: ref, payload: { entities: [{ contents: 'Copy note' }] } },
                });
            } finally {
                releaseClosingDoc?.();
                await cluster.dispose();
            }
        }

        // 2. #1639: live window holds document lease -> checkpoint stays persisted; later window claims once released.
        {
            const cluster = createBrowserRecoveryCluster();
            let releaseLiveDoc = await cluster.lockManager.acquireExternal('evb-document:copy-directory');
            try {
                const copyRef = createBrowserDocumentRef('copy.pdf', 'copy-directory');
                const { ref } = await seedClosedWindowDraft(cluster.basePort, { layout: shownCheckpointLayout(copyRef, 1_000) });
                const first = await cluster.spawnWindow('202');
                const docLeaseRequests: LockOptions[] = [];
                cluster.lockManager.setHooks({
                    onRequest: (name, options) => {
                        if (name === 'evb-document:copy-directory') {
                            docLeaseRequests.push({ ...options });
                        }
                    },
                });
                expect(await first.claimWorkspaceCheckpoint()).toBeNull();
                cluster.lockManager.setHooks({});
                // Startup recovery must probe the held document lease nonblockingly (no timeout/wait queue).
                expect(docLeaseRequests.length).toBeGreaterThan(0);
                expect(docLeaseRequests.every((options) => options.ifAvailable === true && options.signal === undefined)).toBe(true);
                expect(cluster.lockManager.heldNames().has('evb-document:copy-directory')).toBe(true);
                expect((await readWorkspaceCheckpoints(cluster.basePort)).has('closed-window')).toBe(true);

                releaseLiveDoc?.();
                releaseLiveDoc = null;
                const later = await cluster.spawnWindow('203');
                const claimed = await later.claimWorkspaceCheckpoint();
                expect(claimed?.tabs[0]?.annotationRecovery?.workingCopyRef).toBe(ref);
            } finally {
                releaseLiveDoc?.();
                await cluster.dispose();
            }
        }

        // 3. Reloaded window restores its free unsaved document while another live window holds its sibling document.
        {
            const cluster = createBrowserRecoveryCluster();
            const releaseHeldDoc = await cluster.lockManager.acquireExternal('evb-document:held-directory');
            try {
                const store: IDocumentStore = { port: cluster.basePort, publication: browserPublication };
                const { ref } = await seedClosedWindowDraft(cluster.basePort);
                const heldRef = createBrowserDocumentRef('held.pdf', 'held-directory');
                await (await createDocument(store, { id: 'held-directory', ext: 'pdf', source: new Blob(['%PDF-1.7']) })).close();
                const copyLayout = shownCheckpointLayout(ref, 1_000);
                const heldTab = {
                    ...copyLayout.tabs[0]!,
                    tabId: 'tab-2',
                    fileName: 'held.pdf',
                    sourceRef: heldRef,
                    workingCopyRef: heldRef,
                };
                await writeWorkspaceCheckpoint(cluster.basePort, 'closed-window', {
                    tabs: {
                        'copy-directory': { directory: 'copy-directory', view: null },
                        'held-directory': { directory: 'held-directory', view: null },
                    },
                    layout: {
                        ...copyLayout,
                        panes: [{ paneId: 'pane-1', tabIds: ['tab-1', 'tab-2'], activeTabId: 'tab-1' }],
                        tabs: [...copyLayout.tabs, { ...heldTab, isDirty: false }],
                    },
                });
                const reloaded = await cluster.spawnWindow('204', { directOnly: true });
                const claimed = await reloaded.claimDirect('closed-window');
                expect(claimed?.tabs.map((tab) => tab.workingCopyRef)).toEqual([ref, heldRef]);
                expect(claimed?.tabs[0]).toMatchObject({
                    annotationRecovery: { workingCopyRef: ref, payload: { entities: [{ contents: 'Copy note' }] } },
                });
            } finally {
                releaseHeldDoc?.();
                await cluster.dispose();
            }
        }

        // 4. Passes over a newer checkpoint whose held directory was discarded and claims the older unsaved one.
        {
            const cluster = createBrowserRecoveryCluster();
            let releaseGoneDoc = await cluster.lockManager.acquireExternal('evb-document:gone-directory');
            try {
                const store: IDocumentStore = { port: cluster.basePort, publication: browserPublication };
                const { ref } = await seedClosedWindowDraft(cluster.basePort);
                const goneRef = createBrowserDocumentRef('copy.pdf', 'gone-directory');
                await (await createDocument(store, { id: 'gone-directory', ext: 'pdf', source: new Blob(['%PDF-1.7']) })).close();
                await writeWorkspaceCheckpoint(cluster.basePort, 'newer-window', {
                    tabs: { 'gone-directory': { directory: 'gone-directory', view: null } },
                    layout: shownCheckpointLayout(goneRef, 2_000),
                });
                const starter = await cluster.spawnWindow('205');
                cluster.lockManager.setHooks({
                    onRequest: async (name) => {
                        if (name === 'evb-window:newer-window' && releaseGoneDoc) {
                            await cluster.basePort.remove('documents/gone-directory');
                            releaseGoneDoc();
                            releaseGoneDoc = null;
                        }
                    },
                });
                const claimed = await starter.claimWorkspaceCheckpoint();
                expect(claimed?.tabs).toHaveLength(1);
                expect(claimed?.tabs[0]).toMatchObject({
                    workingCopyRef: ref,
                    annotationRecovery: { workingCopyRef: ref, payload: { entities: [{ contents: 'Copy note' }] } },
                });
                expect(claimed?.tabs.some((tab) => tab.workingCopyLost)).toBe(false);
                expect((await readWorkspaceCheckpoints(cluster.basePort)).has('newer-window')).toBe(false);
            } finally {
                releaseGoneDoc?.();
                await cluster.dispose();
            }
        }
    });

    it('grants consecutive shared waiters after exclusive release and marks rejected FakeObjectStore.put requests done', async () => {
        const locks = new FakeLockManager();
        const releaseExclusive = await locks.acquireExternal('shared-drain');
        expect(releaseExclusive).not.toBeNull();
        const bothHeld = Promise.withResolvers<void>();
        let activeShared = 0;
        let maxShared = 0;
        const waitShared = () =>
            locks.request('shared-drain', { mode: 'shared' }, async () => {
                activeShared += 1;
                maxShared = Math.max(maxShared, activeShared);
                if (activeShared === 2) {
                    bothHeld.resolve();
                }
                await bothHeld.promise;
                activeShared -= 1;
            });
        const first = waitShared();
        const second = waitShared();
        releaseExclusive!();
        await Promise.all([first, second]);
        expect(maxShared).toBe(2);

        const factory = new FakeIndexedDbFactory();
        const db = await new Promise<IDBDatabase>((resolve, reject) => {
            const req = factory.open('put-error-test', 1);
            req.onupgradeneeded = () => req.result.createObjectStore('docs', { keyPath: 'ref' });
            req.onsuccess = () => resolve(req.result);
            req.onerror = () => reject(req.error);
        });
        const putReq = db.transaction('docs', 'readwrite').objectStore('docs').put({ noKey: true });
        await new Promise<void>((resolve) => {
            putReq.onerror = () => resolve();
        });
        expect(putReq.readyState).toBe('done');
        expect(putReq.error).toBeInstanceOf(DOMException);
    });
});
