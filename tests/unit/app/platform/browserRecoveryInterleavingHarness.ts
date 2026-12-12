import { createDocument, type IDocumentStore } from '@document-store/documentDirectory';
import type { IStorePort } from '@document-store/storePort';
import { writeWorkspaceCheckpoint } from '@document-store/workspaceCheckpoint';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { browserPublication } from '@app/platform/browser/browserPublication';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import type { IWorkspaceCheckpoint, IWorkspaceCheckpointAnnotationRecovery } from '@contracts/workspaceCheckpoint';
import type fc from 'fast-check';
import { vi } from 'vitest';

interface ILockEntry {
    mode: LockMode;
    count: number;
}

interface ILockWaiter {
    mode: LockMode;
    grant: () => void;
    reject: (error: unknown) => void;
    cleanup?: () => void;
}

export interface ITestLockManagerHooks {
    onRequest?: (name: string, options: LockOptions) => Promise<void> | void;
    onAfterDecision?: (name: string, granted: boolean) => Promise<void> | void;
    onQuery?: () => Promise<void> | void;
}

/**
 * In-memory Web Locks `LockManager` with real exclusive/shared exclusion, `ifAvailable`,
 * blocking FIFO queues, `AbortSignal`, and `query()`.
 */
export class TestLockManager implements LockManager {
    private readonly held = new Map<string, ILockEntry>();
    private readonly waiters = new Map<string, ILockWaiter[]>();
    private hooks: ITestLockManagerHooks;

    public constructor(hooks: ITestLockManagerHooks = {}) {
        this.hooks = hooks;
    }

    public setHooks(hooks: ITestLockManagerHooks) {
        this.hooks = hooks;
    }

    public heldNames(): Set<string> {
        return new Set(this.held.keys());
    }

    public acquireExternal(name: string): Promise<(() => void) | null> {
        return new Promise((resolve) => {
            let release: () => void = () => {};
            const heldPromise = new Promise<void>((resolveHeld) => {
                release = resolveHeld;
            });
            void this.request(name, { ifAvailable: true }, (lock) => {
                resolve(lock ? release : null);
                return lock ? heldPromise : undefined;
            });
        });
    }

    public request<T>(name: string, callback: LockGrantedCallback<T>): Promise<T>;
    public request<T>(name: string, options: LockOptions, callback: LockGrantedCallback<T>): Promise<T>;
    public async request<T>(
        name: string,
        optionsOrCallback: LockOptions | LockGrantedCallback<T>,
        maybeCallback?: LockGrantedCallback<T>,
    ): Promise<T> {
        const options: LockOptions = typeof optionsOrCallback === 'function' ? {} : optionsOrCallback;
        const callback: LockGrantedCallback<T> = typeof optionsOrCallback === 'function' ? optionsOrCallback : maybeCallback!;
        const mode: LockMode = options.mode ?? 'exclusive';

        if (options.signal?.aborted) {
            throw options.signal.reason ?? new DOMException('The lock request was aborted.', 'AbortError');
        }

        await this.hooks.onRequest?.(name, options);

        if (options.signal?.aborted) {
            throw options.signal.reason ?? new DOMException('The lock request was aborted.', 'AbortError');
        }

        if (options.ifAvailable) {
            if (!this.canGrant(name, mode)) {
                await this.hooks.onAfterDecision?.(name, false);
                return (await callback(null)) as T;
            }
            return this.runGranted(name, mode, callback, false);
        }

        if (this.canGrant(name, mode)) {
            return this.runGranted(name, mode, callback, false);
        }

        await new Promise<void>((resolve, reject) => {
            const queue = this.waiters.get(name) ?? [];
            const waiter: ILockWaiter = {
                mode,
                grant: () => {
                    waiter.cleanup?.();
                    resolve();
                },
                reject: (error) => {
                    waiter.cleanup?.();
                    reject(error);
                },
            };
            if (options.signal) {
                const onAbort = () => {
                    const current = this.waiters.get(name);
                    if (current) {
                        const index = current.indexOf(waiter);
                        if (index !== -1) {
                            current.splice(index, 1);
                            if (current.length === 0) {
                                this.waiters.delete(name);
                            }
                        }
                    }
                    waiter.reject(options.signal?.reason ?? new DOMException('The lock request was aborted.', 'AbortError'));
                };
                options.signal.addEventListener('abort', onAbort, { once: true });
                waiter.cleanup = () => options.signal?.removeEventListener('abort', onAbort);
            }
            queue.push(waiter);
            this.waiters.set(name, queue);
        });

        return this.runGranted(name, mode, callback, true);
    }

    public async query(): Promise<LockManagerSnapshot> {
        await this.hooks.onQuery?.();
        const held: LockInfo[] = [];
        for (const [name, entry] of this.held) {
            for (let i = 0; i < entry.count; i += 1) {
                held.push({ name, mode: entry.mode });
            }
        }
        const pending: LockInfo[] = [];
        for (const [name, queue] of this.waiters) {
            for (const waiter of queue) {
                pending.push({ name, mode: waiter.mode });
            }
        }
        return { held, pending };
    }

    private canGrant(name: string, mode: LockMode): boolean {
        const current = this.held.get(name);
        if (!current) {
            return true;
        }
        return mode === 'shared' && current.mode === 'shared' && (this.waiters.get(name)?.length ?? 0) === 0;
    }

    private acquire(name: string, mode: LockMode) {
        const current = this.held.get(name);
        if (current) {
            current.count += 1;
        } else {
            this.held.set(name, { mode, count: 1 });
        }
    }

    private release(name: string) {
        const current = this.held.get(name);
        if (!current) {
            return;
        }
        current.count -= 1;
        if (current.count <= 0) {
            this.held.delete(name);
        }
        this.drainWaiters(name);
    }

    private drainWaiters(name: string) {
        const queue = this.waiters.get(name);
        while (queue && queue.length > 0 && this.canGrant(name, queue[0]!.mode)) {
            const next = queue.shift()!;
            if (queue.length === 0) {
                this.waiters.delete(name);
            }
            // Reserve the lock synchronously before resuming the waiter so no racing request can jump ahead.
            this.acquire(name, next.mode);
            next.grant();
        }
    }

    private async runGranted<T>(name: string, mode: LockMode, callback: LockGrantedCallback<T>, alreadyAcquired: boolean): Promise<T> {
        if (!alreadyAcquired) {
            this.acquire(name, mode);
        }
        try {
            return (await callback({ name, mode })) as T;
        } finally {
            this.release(name);
        }
    }
}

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
    readonly windowId: string;
    claimWorkspaceCheckpoint: () => Promise<IWorkspaceCheckpoint | null>;
    claimDirect: (windowId?: string, inheritedWindowId?: string | null) => Promise<IWorkspaceCheckpoint | null>;
    acknowledge: () => Promise<void>;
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
    readonly lockManager: TestLockManager;
    spawnWindow: (windowId: string, options?: { directOnly?: boolean }) => Promise<IBrowserRecoveryWindow>;
    setScheduler: (scheduler: fc.Scheduler | null) => void;
    dispose: () => Promise<void>;
}

/**
 * Multi-window browser recovery harness backed by a shared `createMemoryStorePort()` and
 * real exclusive `TestLockManager` on `navigator.locks`.
 */
export function createBrowserRecoveryCluster(): IBrowserRecoveryCluster {
    const basePort = createMemoryStorePort();
    let activePort: IStorePort = basePort;
    const lockManager = new TestLockManager();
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
            windowId,
            claimWorkspaceCheckpoint: async () => (await tabsApi?.browserWindowTabsCapability.claimWorkspaceCheckpoint?.()) ?? null,
            claimDirect: (id = windowId, inheritedWindowId = null) => recoveryApi.claimBrowserWorkspaceCheckpoint(id, inheritedWindowId),
            acknowledge: async () => {
                if (tabsApi?.browserWindowTabsCapability.acknowledgeWorkspaceCheckpoint) {
                    await tabsApi.browserWindowTabsCapability.acknowledgeWorkspaceCheckpoint();
                } else {
                    await recoveryApi.acknowledgeBrowserWorkspaceCheckpoint(windowId);
                }
            },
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
