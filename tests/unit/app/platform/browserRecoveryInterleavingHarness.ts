import { createDocument, type IDocumentStore } from '@document-store/documentDirectory';
import type { IStorePort } from '@document-store/storePort';
import { writeWorkspaceCheckpoint } from '@document-store/workspaceCheckpoint';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { browserPublication } from '@app/platform/browser/browserPublication';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import type { IWorkspaceCheckpoint, IWorkspaceCheckpointAnnotationRecovery } from '@contracts/workspaceCheckpoint';
import type fc from 'fast-check';
import { vi } from 'vitest';
import { FakeLockManager } from '@tests/unit/app/platform/browserPlatformTestDoubles';

/** Wraps an `IStorePort` so manifest reads (performed under document locks) yield to `fc.scheduler()`. */
export function createScheduledStorePort(port: IStorePort, scheduler: fc.Scheduler): IStorePort {
    return {
        list: (dir) => port.list(dir),
        read: async (path) => {
            if (path.endsWith('/manifest.json')) {
                await scheduler.schedule(Promise.resolve(), `store:read:${path}`);
            }
            return port.read(path);
        },
        writeAtomic: (path, bytes) => port.writeAtomic(path, bytes),
        open: (path) => port.open(path),
        copyIn: (source, path, witness) => port.copyIn(source, path, witness),
        copy: (from, to) => port.copy(from, to),
        remove: (path) => port.remove(path),
    };
}

export function shownCheckpointLayout(ref: string, capturedAt: number) {
    const tab = { tabId: 'tab-1', paneId: 'pane-1', fileName: 'copy.pdf', sourceRef: ref, workingCopyRef: ref, isDirty: true };
    return {
        version: 1,
        capturedAt,
        activePaneId: 'pane-1',
        activeTabId: 'tab-1',
        layout: { type: 'leaf', paneId: 'pane-1' },
        panes: [{ paneId: 'pane-1', tabIds: ['tab-1'], activeTabId: 'tab-1' }],
        tabs: [{ ...tab, isDjvu: false, currentPage: null, zoom: null, zoomMode: null }],
    };
}

export interface ISeedClosedDraftOptions {
    checkpointId?: string;
    directoryId?: string;
    fileName?: string;
    noteContents?: string;
    layout?: unknown;
}

export async function seedClosedWindowDraft(port: IStorePort, options: ISeedClosedDraftOptions = {}) {
    const checkpointId = options.checkpointId ?? 'closed-window';
    const directoryId = options.directoryId ?? 'copy-directory';
    const fileName = options.fileName ?? 'copy.pdf';
    const noteContents = options.noteContents ?? 'Copy note';
    const ref = createBrowserDocumentRef(fileName, directoryId);
    const store: IDocumentStore = { port, publication: browserPublication };
    const drafts: IWorkspaceCheckpointAnnotationRecovery = {
        artifactId: `${directoryId}-note`,
        documentInstanceId: `${directoryId}-instance`,
        workingCopyRef: ref,
        workingByteRevision: `drt1:browser:${directoryId}:1`,
        annotationMutationGeneration: 1,
        payload: { entities: [{ contents: noteContents }] },
    };
    const doc = await createDocument(store, { id: directoryId, ext: 'pdf', source: new Blob(['%PDF-1.7']) });
    await doc.setDrafts(1, drafts);
    await doc.close();
    await writeWorkspaceCheckpoint(port, checkpointId, {
        tabs: { [directoryId]: { directory: directoryId, view: null } },
        layout: options.layout ?? null,
    });
    return { ref, drafts, checkpointId, directoryId };
}

export interface IBrowserRecoveryWindow {
    claimWorkspaceCheckpoint: () => Promise<IWorkspaceCheckpoint | null>;
    claimDirect: (windowId?: string, inheritedWindowId?: string | null) => Promise<IWorkspaceCheckpoint | null>;
    close: () => Promise<void>;
}

class ClusterBroadcastChannel {
    private readonly listeners = new Set<(event: MessageEvent<unknown>) => void>();
    public readonly name: string;

    public constructor(name: string) {
        this.name = name;
    }

    public addEventListener(type: string, listener: (event: MessageEvent<unknown>) => void) {
        if (type === 'message') {
            this.listeners.add(listener);
        }
    }

    public removeEventListener(type: string, listener: (event: MessageEvent<unknown>) => void) {
        if (type === 'message') {
            this.listeners.delete(listener);
        }
    }

    public postMessage(_data: unknown) {}

    public close() {
        this.listeners.clear();
    }
}

function createWindowStub(href: string) {
    const windowStub = {
        name: '',
        location: { href },
        history: {
            state: null,
            replaceState: (_state: unknown, _title: string, url?: string | URL | null) => {
                if (url) {
                    windowStub.location.href = url.toString();
                }
            },
        },
        setTimeout,
        clearTimeout,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        dispatchEvent: () => true,
    };
    return windowStub;
}

export interface IBrowserRecoveryCluster {
    readonly basePort: IStorePort;
    readonly lockManager: FakeLockManager;
    spawnWindow: (windowId: string, options?: { directOnly?: boolean }) => Promise<IBrowserRecoveryWindow>;
    setScheduler: (scheduler: fc.Scheduler | null) => void;
    dispose: () => Promise<void>;
}

/**
 * Multi-window browser recovery harness backed by a shared `createMemoryStorePort()` and
 * real exclusive `FakeLockManager` on `navigator.locks`.
 */
export function createBrowserRecoveryCluster(): IBrowserRecoveryCluster {
    const basePort = createMemoryStorePort();
    let activePort: IStorePort = basePort;
    const lockManager = new FakeLockManager();
    const windows: IBrowserRecoveryWindow[] = [];

    const dynamicPort: IStorePort = {
        list: (dir) => activePort.list(dir),
        read: (path) => activePort.read(path),
        writeAtomic: (path, bytes) => activePort.writeAtomic(path, bytes),
        open: (path) => activePort.open(path),
        copyIn: (source, path, witness) => activePort.copyIn(source, path, witness),
        copy: (from, to) => activePort.copy(from, to),
        remove: (path) => activePort.remove(path),
    };
    const durableStore: IDocumentStore = { port: dynamicPort, publication: browserPublication };

    vi.stubGlobal('document', { title: 'EVB Viewer Web', cookie: '' });
    vi.stubGlobal('navigator', { locks: lockManager });
    vi.stubGlobal('BroadcastChannel', ClusterBroadcastChannel);

    const setScheduler = (scheduler: fc.Scheduler | null) => {
        activePort = scheduler ? createScheduledStorePort(basePort, scheduler) : basePort;
        lockManager.setHooks(
            scheduler
                ? {
                      onRequest: (name) => scheduler.schedule(Promise.resolve(), `lock:request:${name}`).then(() => undefined),
                      onAfterDecision: (name, granted) =>
                          scheduler.schedule(Promise.resolve(), `lock:decision:${name}:${granted}`).then(() => undefined),
                      onQuery: () => scheduler.schedule(Promise.resolve(), 'lock:query').then(() => undefined),
                  }
                : {},
        );
    };

    const spawnWindow = async (windowId: string, options: { directOnly?: boolean } = {}): Promise<IBrowserRecoveryWindow> => {
        vi.resetModules();
        vi.stubGlobal('window', createWindowStub(`http://localhost:3235/?evbWindowId=${encodeURIComponent(windowId)}`));
        const { browserDocumentStore } = await import('@app/platform/browser/browserDocumentRepository');
        const { BrowserLogger } = await import('@app/utils/browserLogger');
        vi.spyOn(BrowserLogger, 'warn').mockImplementation(() => undefined);
        vi.spyOn(BrowserLogger, 'info').mockImplementation(() => undefined);
        vi.spyOn(BrowserLogger, 'debug').mockImplementation(() => undefined);
        const memoryStore: IDocumentStore = { port: createMemoryStorePort(), publication: browserPublication };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({ durable: durableStore, memory: memoryStore });
        const recoveryApi = await import('@app/platform/browser/browserWorkspaceRecovery');
        const tabsApi = options.directOnly ? null : await import('@app/platform/browserWindowTabs');
        if (tabsApi) {
            tabsApi.getBrowserWindowId();
        }
        const win: IBrowserRecoveryWindow = {
            claimWorkspaceCheckpoint: async () => (await tabsApi?.browserWindowTabsCapability.claimWorkspaceCheckpoint?.()) ?? null,
            claimDirect: (id = windowId, inheritedWindowId = null) => recoveryApi.claimBrowserWorkspaceCheckpoint(id, inheritedWindowId),
            close: async () => {
                await Promise.all(browserDocumentStore.openEntries().map((entry) => entry.doc?.close()));
                await recoveryApi.acknowledgeBrowserWorkspaceCheckpoint(windowId);
            },
        };
        windows.push(win);
        return win;
    };

    const dispose = async () => {
        setScheduler(null);
        await Promise.all(windows.map((win) => win.close().catch(() => undefined)));
        windows.length = 0;
    };

    return { basePort, lockManager, spawnWindow, setScheduler, dispose };
}
