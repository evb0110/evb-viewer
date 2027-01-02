import { decodeManifest, DOCUMENTS_DIR, isDirty, MANIFEST_NAME } from '@document-store/manifest';
import {
    type IWorkspaceCheckpoint as ICoreWorkspaceCheckpoint,
    readWorkspaceCheckpoints,
    removeWorkspaceCheckpoint,
    writeWorkspaceCheckpoint,
} from '@document-store/workspaceCheckpoint';
import { browserDocumentLockName, browserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { tryReadRecentFilesFromStorage } from '@app/platform/browser/browserRecentFilesStore';
import {
    collectOrInspectBrowserDocuments,
    extractWorkspaceLayoutSourceIds,
    pinRestoredBrowserDjvuSources,
    reconcileBrowserDjvuComponentGroups,
    registerBrowserWorkspaceRetention,
    syncActiveLayoutSourcePins,
} from '@app/platform/browser/browserRecentSourceRoots';
import {
    browserRecoveryDirectoryOf as directoryOf,
    buildOrphanBrowserRecoveryTab,
    isAbsent,
    restoreUnsavedBrowserRecoveryTab,
} from '@app/platform/browser/browserWorkspaceRecoveryTab';
import { heldBrowserLockNames, holdBrowserLock } from '@app/platform/browser/runBrowserLock';
import { createPaneId } from '@contracts/editorPanes';
import { createEpochMs } from '@contracts/timestamps';
import {
    decodeStoredWorkspaceCheckpoint,
    decodeWorkspaceAnnotationRecovery,
    decodeWorkspaceCheckpoint,
    type IWorkspaceCheckpoint,
    type IWorkspaceCheckpointAnnotationRecovery,
    type IWorkspaceCheckpointTab,
    toStoredWorkspaceCheckpoint,
} from '@contracts/workspaceCheckpoint';
import { BrowserLogger } from '@app/utils/browserLogger';

const WINDOW_LOCK_PREFIX = 'evb-window:';
const LOG_SECTION = 'workspace-recovery';

const durableStore = () => browserDocumentStore.stores().then(({ durable }) => durable);

/** The lock a live window holds; a checkpoint whose window lock is free belongs to a window that is gone. */
export const browserWindowLockName = (windowId: string) => `${WINDOW_LOCK_PREFIX}${windowId}`;

let collection: Promise<{ unsaved: string[]; held: string[] } | null> | null = null;
let claimed: { windowId: string; release: () => void } | null = null;
let restoredSourceIds = new Set<string>();

/**
 * Once per window, before it restores anything, removes what nothing needs (see `collectOrInspectBrowserDocuments`)
 * and returns the unsaved or unreadable directories and those a window held. `null` without Web Locks or on failure.
 */
function collectOnce() {
    collection ??= (async () => {
        const durable = await durableStore();
        const heldLocks = await heldBrowserLockNames();
        if (!durable || !heldLocks) {
            return null;
        }
        return await collectOrInspectBrowserDocuments(durable, heldLocks, browserDocumentLockName, tryReadRecentFilesFromStorage);
    })().catch((error: unknown) => {
        BrowserLogger.warn(LOG_SECTION, 'Document collection stopped; unsaved documents stay but are not offered', {
            store: DOCUMENTS_DIR,
            error,
        });
        return null;
    });
    return collection;
}

/**
 * Restores a tab's unsaved directory, and the unsaved directories the checkpoint names that its layout does
 * not show. Whether a directory is unsaved comes from its manifest, so an edit the layout recorded no tab
 * change for yet comes back too.
 */
async function completeCheckpoint(checkpoint: IWorkspaceCheckpoint | null, orphans: string[], unsaved: Set<string>) {
    const durable = await durableStore();
    const paneId = checkpoint?.activePaneId ?? checkpoint?.panes[0]?.paneId ?? createPaneId();
    const tabs: IWorkspaceCheckpointTab[] = [];
    for (const tab of checkpoint?.tabs ?? []) {
        const ref = tab.workingCopyRef;
        const directory = directoryOf(ref);
        tabs.push(ref && directory !== null && unsaved.has(directory) ? await restoreUnsavedBrowserRecoveryTab(tab, ref, durable) : tab);
    }
    for (const id of orphans) {
        const tab = await buildOrphanBrowserRecoveryTab(durable, id, paneId);
        const restored = tab?.workingCopyRef ? await restoreUnsavedBrowserRecoveryTab(tab, tab.workingCopyRef, durable) : tab;
        // One another window opened first stays there; one that cannot be read is reported.
        if (restored && (tab?.workingCopyLost || !restored.workingCopyLost)) {
            tabs.push(restored);
        }
    }
    // Recovered work takes the place of an empty New Tab that was the only tab, and shows.
    const [only, ...recovered] = tabs;
    if (checkpoint?.tabs.length === 1 && recovered.length > 0 && !only!.sourceRef && !only!.workingCopyRef) {
        tabs.shift();
        checkpoint = {
            ...checkpoint,
            activeTabId: null,
            tabs: [],
            panes: checkpoint.panes.map((pane) => ({ ...pane, tabIds: [], activeTabId: null })),
        };
    }
    if (tabs.length === 0) {
        return null;
    }
    const panes = checkpoint?.panes.length ? [...checkpoint.panes] : [{ paneId, tabIds: [], activeTabId: null }];
    const added = tabs.filter((tab) => !checkpoint?.tabs.some((existing) => existing.tabId === tab.tabId));
    const pane = panes.find((entry) => entry.paneId === paneId) ?? panes[0]!;
    panes[panes.indexOf(pane)] = {
        ...pane,
        tabIds: [...pane.tabIds, ...added.map((tab) => tab.tabId)],
        activeTabId: pane.activeTabId ?? added[0]?.tabId ?? null,
    };
    return decodeWorkspaceCheckpoint({
        version: 1,
        capturedAt: checkpoint?.capturedAt ?? createEpochMs(),
        activePaneId: checkpoint?.activePaneId ?? paneId,
        activeTabId: checkpoint?.activeTabId ?? tabs[0]!.tabId,
        layout: checkpoint?.layout ?? { type: 'leaf', paneId },
        panes,
        tabs,
        ...(checkpoint?.notReopened ? { notReopened: checkpoint.notReopened } : {}),
    });
}

const namesOf = (checkpoint: ICoreWorkspaceCheckpoint | null | undefined) =>
    Object.values(checkpoint?.tabs ?? {}).map((tab) => tab.directory);

/**
 * The workspace this window restores at startup: its own checkpoint after a reload, else the one of the page
 * this page replaced in its tab, else the newest one whose window is gone, taken by holding that window's lock
 * so no other window takes it too. Under it, what the collection found held is read again. Only one that names
 * unsaved work is restored; one that names none is kept while a directory it names is held, else removed.
 * Unsaved directories no checkpoint names join it or form their own.
 */
export async function claimBrowserWorkspaceCheckpoint(windowId: string, inheritedWindowId: string | null = null) {
    const collected = await collectOnce();
    const durable = await durableStore();
    if (!collected || !durable) {
        return null;
    }
    const unsaved = new Set(collected.unsaved);
    const checkpoints = [...(await readWorkspaceCheckpoints(durable.port))];
    const named = new Set(checkpoints.flatMap(([, checkpoint]) => namesOf(checkpoint)));
    const unnamed = [...unsaved].filter((id) => !named.has(id));
    const candidates = checkpoints
        .flatMap(([id, checkpoint]) =>
            checkpoint ? [{ id, names: namesOf(checkpoint), workspace: decodeStoredWorkspaceCheckpoint(checkpoint.layout) }] : [],
        )
        .sort(
            (left, right) =>
                Number(right.id === windowId) - Number(left.id === windowId) ||
                Number(right.id === inheritedWindowId) - Number(left.id === inheritedWindowId) ||
                (right.workspace?.capturedAt ?? 0) - (left.workspace?.capturedAt ?? 0),
        );
    let restored: IWorkspaceCheckpoint | null = null;
    let removedDeadCheckpoint = false;
    for (const candidate of candidates) {
        const release = candidate.id === windowId ? () => undefined : await holdBrowserLock(browserWindowLockName(candidate.id));
        if (!release) {
            continue;
        }
        let live = false;
        for (const id of candidate.names.filter((id) => collected.held.includes(id))) {
            const lease = await holdBrowserLock(browserDocumentLockName(id));
            const manifest = lease && durable.port.read(`${DOCUMENTS_DIR}/${id}/${MANIFEST_NAME}`).then(decodeManifest);
            if (await manifest?.then(isDirty, (error) => !isAbsent(error))) {
                unsaved.add(id);
            }
            lease?.();
            live ||= !lease;
        }
        if (!candidate.names.some((id) => unsaved.has(id))) {
            if (!live && candidate.id !== windowId) {
                await removeWorkspaceCheckpoint(durable.port, candidate.id).catch(() => undefined);
                removedDeadCheckpoint = true;
            }
            release();
            continue;
        }
        claimed = { windowId: candidate.id, release };
        const shown = new Set(candidate.workspace?.tabs.map((tab) => directoryOf(tab.workingCopyRef)));
        restored = await completeCheckpoint(
            candidate.workspace,
            [...candidate.names.filter((id) => unsaved.has(id) && !shown.has(id)), ...unnamed],
            unsaved,
        );
        break;
    }
    restored ??= await completeCheckpoint(null, unnamed, unsaved);
    restoredSourceIds = extractWorkspaceLayoutSourceIds(restored);
    await pinRestoredBrowserDjvuSources(restored);
    layout = restored ? toStoredWorkspaceCheckpoint(restored) : layout;
    // What this window's checkpoint named before is restored and held now, or was clean.
    startCheckpoint = Promise.resolve(null);
    await writeWindowCheckpoint(windowId);
    if (removedDeadCheckpoint) {
        void reconcileBrowserDjvuComponentGroups();
    }
    return restored;
}

/** A restore that succeeded makes the claimed checkpoint this window's: its own next checkpoint replaces it. */
export async function acknowledgeBrowserWorkspaceCheckpoint(windowId: string) {
    const taken = claimed;
    claimed = null;
    if (!taken) {
        return;
    }
    const durable = await durableStore();
    if (durable && taken.windowId !== windowId) {
        await removeWorkspaceCheckpoint(durable.port, taken.windowId).catch(() => undefined);
    }
    taken.release();
    if (taken.windowId !== windowId) {
        void reconcileBrowserDjvuComponentGroups();
    }
}

/** Whether this window's checkpoint names unsaved work it restores. */
export async function hasBrowserWorkspaceCheckpoint(windowId: string) {
    const unsaved = new Set((await collectOnce())?.unsaved);
    const durable = await durableStore();
    return durable !== null && namesOf((await readWorkspaceCheckpoints(durable.port)).get(windowId)).some((id) => unsaved.has(id));
}

/** Each directory this page named: `'persisted'` once written, its in-flight write promise, or `null` to retry. */
const directoryNaming = new Map<string, 'persisted' | Promise<boolean> | null>();
let persistedWindowId: string | null = null;
/** This window's checkpoint as the page found it, named on until the page has claimed what it restores. */
let startCheckpoint: Promise<ICoreWorkspaceCheckpoint | null | undefined> | null = null;
/** The layout this page recorded last. */
let layout: ReturnType<typeof toStoredWorkspaceCheckpoint> | null = null;
let written: Promise<boolean> = Promise.resolve(false);

/** Writes this window's checkpoint: the directories it names, then the layout last recorded. One write at a time. */
function writeWindowCheckpoint(windowId: string): Promise<boolean> {
    if (persistedWindowId !== windowId) {
        persistedWindowId = windowId;
        for (const dir of directoryNaming.keys()) {
            directoryNaming.set(dir, null);
        }
    }
    const run = written
        .catch(() => false)
        .then(async () => {
            const durable = await durableStore();
            const included = [...directoryNaming.keys()];
            const clearPending = () => {
                for (const dir of included) {
                    if (directoryNaming.get(dir) === run) {
                        directoryNaming.set(dir, null);
                    }
                }
            };
            if (!durable) {
                clearPending();
                return false;
            }
            try {
                startCheckpoint ??= readWorkspaceCheckpoints(durable.port)
                    .then((checkpoints) => checkpoints.get(windowId))
                    .catch((error: unknown) => {
                        startCheckpoint = null;
                        throw error;
                    });
                const start = await startCheckpoint;
                const directories = new Set([...namesOf(start), ...included]);
                if (directories.size === 0) {
                    await removeWorkspaceCheckpoint(durable.port, windowId);
                    return true;
                }
                await writeWorkspaceCheckpoint(durable.port, windowId, {
                    tabs: Object.fromEntries([...directories].map((dir) => [dir, { directory: dir, view: null }])),
                    layout: start?.layout ?? layout ?? null,
                });
                if (persistedWindowId === windowId) {
                    for (const dir of included) {
                        directoryNaming.set(dir, 'persisted');
                    }
                }
                return true;
            } catch (error) {
                clearPending();
                throw error;
            }
        });
    written = run;
    return run;
}

/** Names a directory in this window's checkpoint before its first edit; retries if a prior write failed. */
export function nameBrowserWorkspaceDirectory(windowId: string, directory: string): Promise<boolean> {
    const state = persistedWindowId === windowId ? directoryNaming.get(directory) : undefined;
    if (state === 'persisted') {
        return Promise.resolve(true);
    }
    if (state) {
        return state;
    }
    directoryNaming.set(directory, null);
    const run = writeWindowCheckpoint(windowId);
    directoryNaming.set(directory, run);
    return run;
}

/** Records this window's layout. */
export async function saveBrowserWorkspaceCheckpoint(windowId: string, checkpoint: IWorkspaceCheckpoint) {
    // A record that names a working copy this window has closed since was captured before the change; the
    // record after it describes the window, so this one writes nothing.
    const open = new Set(browserDocumentStore.openEntries().map((entry) => entry.ref));
    if (checkpoint.tabs.some((tab) => tab.isDirty && tab.workingCopyRef && !open.has(tab.workingCopyRef))) {
        return;
    }
    layout = toStoredWorkspaceCheckpoint(checkpoint);
    restoredSourceIds = new Set();
    await writeWindowCheckpoint(windowId);
    syncActiveLayoutSourcePins(layout);
}

registerBrowserWorkspaceRetention({
    readDurableStore: durableStore,
    readRecentFiles: tryReadRecentFilesFromStorage,
    getPinnedSourceIds: () => new Set([...restoredSourceIds, ...extractWorkspaceLayoutSourceIds(layout)]),
});

/** Commits a document's drafts, or clears them without a payload. False for an outdated revision: the renderer sends them again. */
export async function setBrowserDocumentDrafts(drafts: IWorkspaceCheckpointAnnotationRecovery) {
    const { workingCopyRef } = drafts;
    const entry = workingCopyRef
        ? await browserDocumentStore.ensureEntry(workingCopyRef).catch((error: unknown) => {
              BrowserLogger.warn(LOG_SECTION, 'Drafts were not stored: their document could not be looked up', {
                  ref: workingCopyRef,
                  error,
              });
              return undefined;
          })
        : null;
    const clear = drafts.payload === undefined;
    // Unwritten drafts are never acknowledged, including when storage fell back to memory-only.
    if (entry === undefined || (!clear && (!entry?.doc || entry.memoryOnly))) {
        return false;
    }
    if (!entry?.doc || entry.memoryOnly) {
        return true;
    }
    const doc = entry.doc;
    if (browserDocumentStore.tokenOf(entry) !== drafts.workingByteRevision) {
        return false;
    }
    const state = doc.state();
    if (state.current?.foreign === 'staged') {
        return false;
    }
    if (clear && state.drafts === undefined) {
        return true;
    }
    if (state.drafts !== undefined && !decodeWorkspaceAnnotationRecovery(state.drafts).success) {
        return false;
    }
    if (!clear) {
        await browserDocumentStore.nameEdited(entry);
    }
    if (
        !browserDocumentStore.openEntries().includes(entry) ||
        doc.state().current?.foreign === 'staged' ||
        browserDocumentStore.tokenOf(entry) !== drafts.workingByteRevision
    ) {
        return false;
    }
    const stored = await doc.setDrafts(state.current?.id ?? null, clear ? undefined : drafts, {
        byteRevision: state.byteRevision,
        baseline: state.baseline,
        foreignStaged: false,
    });
    if (stored.status === 'conflict') {
        throw new Error('Drafts were not stored');
    }
    return stored.status === 'stored';
}
