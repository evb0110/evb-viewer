import { randomUUID } from 'node:crypto';
import { basename } from 'node:path';
import { webContents, type WebContents } from 'electron';
import { decodeManifest, type DocumentDirectory, DOCUMENTS_DIR, isDirty, MANIFEST_NAME } from '@document-store/documentDirectory';
import {
    readWorkspaceCheckpoints,
    removeWorkspaceCheckpoint,
    WORKSPACES_DIR,
    writeWorkspaceCheckpoint,
    type IUnreadableEntry,
    type IWorkspaceCheckpoint as IStoredCheckpoint,
} from '@document-store/workspaceCheckpoint';
import {
    createBlankWorkspaceCheckpointTab as blankTab,
    decodeStoredWorkspaceCheckpoint,
    decodeWorkspaceAnnotationRecovery,
    decodeWorkspaceTabDrafts,
    toStoredWorkspaceCheckpoint,
    type IWorkspaceCheckpoint,
    type IWorkspaceCheckpointAnnotationRecovery,
    type IWorkspaceCheckpointTab,
} from '@contracts/workspaceCheckpoint';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { createPaneId } from '@contracts/editorPanes';
import { createEpochMs } from '@contracts/timestamps';
import { createTabId } from '@contracts/windowTabs';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import {
    getDocumentStore,
    getWorkingCopyBackingEntry,
    hasSessionTouchedDocuments,
    type IOpenDocument,
    openDocuments,
    reopenStoredDocument,
    setDocumentDirectoryNaming,
    setOpenDocumentDrafts,
    unheldUnsavedDocuments,
} from '@electron/file-access/documentStore';
import { findUnshownUnsavedDirectories } from '@electron/file-access/findUnshownUnsavedDirectories';
import { findKeptOriginal, withKeptOriginalReadBatch } from '@electron/file-access/keptOriginalNotices';
import { requireOpenPath } from '@electron/file-access/openPathCapabilities';
import {
    readPersistedProtectedSignedOriginal,
    restoreProtectedSignedOriginal,
} from '@electron/features/documents/main/signedOriginalProtection';
import { touchScanCleanupGeneratedOutput } from '@electron/features/scan-cleanup/public/generatedOutputs';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { onSenderLifetimeEnd } from '@electron/utils/onSenderLifetimeEnd';

const log = createLogger('workspace-checkpoint-store');

type TCheckpointOwnerPhase = 'live' | 'claimed' | 'restoring' | 'discarded';
interface IRestoreInFlight {
    readonly tabIds: Set<string>;
    readonly sourceRefs: Set<string>;
}

interface ICheckpointOwnerRecord {
    phase: TCheckpointOwnerPhase;
    webContents?: WebContents | undefined;
    discardToken?: string | undefined;
    restoreInFlight?: IRestoreInFlight | undefined;
    namedDirectories?: ReadonlySet<string> | undefined;
}

const ownerIdsByWebContents = new WeakMap<WebContents, string>();
const owners = new Map<string, ICheckpointOwnerRecord>();
const editedDocuments = new WeakSet<DocumentDirectory>();
let nextDiscardToken = 1;
let pendingClaims = 0;
let deferredMoreRecoverable = false;
let queue: Promise<unknown> = Promise.resolve();

const port = () => getDocumentStore().port;

async function readRawCheckpointsSnapshot(reportUnreadable = false) {
    const unreadable: IUnreadableEntry[] = [];
    const workspaceEntries = await port().list(WORKSPACES_DIR);
    const checkpoints = await readWorkspaceCheckpoints(port(), unreadable, workspaceEntries);
    if (reportUnreadable) {
        unreadable.forEach(({ path, error }) =>
            log.warn('Kept recovery data that cannot be read', { path, error: getErrorMessage(error) }),
        );
    }
    return { workspaceEntries, checkpoints };
}

async function readRawCheckpoints(reportUnreadable = false) {
    return (await readRawCheckpointsSnapshot(reportUnreadable)).checkpoints;
}

function serialize<T>(operation: () => Promise<T>) {
    const run = queue.then(operation);
    queue = run.then(
        () => undefined,
        () => undefined,
    );
    return run;
}

const isActiveOwner = (ownerId: string, record?: ICheckpointOwnerRecord): record is ICheckpointOwnerRecord =>
    record !== undefined && owners.get(ownerId) === record && record.phase !== 'discarded' && !record.webContents?.isDestroyed();

function watchOwner(ownerId: string, owner: WebContents, record: ICheckpointOwnerRecord) {
    const stop = onSenderLifetimeEnd(
        owner,
        (end) => {
            const interrupted = record.restoreInFlight;
            record.restoreInFlight = undefined;
            if (record.phase !== 'discarded') {
                record.phase = 'live';
            }
            if (end === 'render-process-gone' && interrupted) {
                void serialize(() => closeRestoreDocuments(ownerId, interrupted)).catch((error: unknown) => {
                    log.warn('Could not close the documents of a restore that ended the renderer', { error: getErrorMessage(error) });
                });
            }
            if (end !== 'destroyed') {
                return;
            }
            stop();
            record.webContents = undefined;
            const token = record.discardToken;
            if (record.phase !== 'discarded') {
                owners.delete(ownerId);
            } else {
                void serialize(async () => {
                    if (owners.get(ownerId) === record && record.discardToken === token) {
                        owners.delete(ownerId);
                    }
                });
            }
        },
        { navigation: true },
    );
}

function getOwner(senderId: number, owner?: WebContents, includeDestroyed = false) {
    // A closed window retires under the UUID its checkpoint was written with; never-registered destroyed windows have none.
    const ownerId = owner
        ? (ownerIdsByWebContents.get(owner) ?? (owner.isDestroyed() ? undefined : randomUUID()))
        : `webcontents-${senderId}`;
    if (!ownerId) {
        return { ownerId: undefined, record: undefined };
    }
    let record = owners.get(ownerId);
    if (!record && (includeDestroyed || !owner || !owner.isDestroyed())) {
        const live = owner !== undefined && !owner.isDestroyed();
        record = { phase: 'live', ...(live ? { webContents: owner } : {}) };
        owners.set(ownerId, record);
        if (live) {
            ownerIdsByWebContents.set(owner, ownerId);
            watchOwner(ownerId, owner, record);
        }
    }
    return { ownerId, record };
}

function ownedDocument(ref: TDocumentRef | null | undefined, senderId: number) {
    const entry = ref ? getWorkingCopyBackingEntry(ref, senderId) : null;
    return entry?.ownerWebContentsId === senderId ? entry : null;
}

const decodeStored = (stored: IStoredCheckpoint | null) =>
    stored && isRecord(stored.layout) ? decodeStoredWorkspaceCheckpoint(stored.layout.checkpoint) : null;

async function readOwnerCheckpoint(ownerId: string) {
    const stored = (await readRawCheckpoints()).get(ownerId) ?? null;
    const checkpoint = decodeStored(stored);
    return stored && checkpoint ? { stored, checkpoint } : null;
}

const encodeStored = (checkpoint: IWorkspaceCheckpoint, directories: ReadonlyMap<string, string>): IStoredCheckpoint => ({
    tabs: Object.fromEntries([...directories].map(([tabId, directory]) => [tabId, { directory, view: null }])),
    layout: { checkpoint: toStoredWorkspaceCheckpoint(checkpoint) },
});

async function writeOwnerCheckpoint(ownerId: string, senderId: number | undefined, stored: IStoredCheckpoint) {
    const tabs = { ...stored.tabs };
    const named = new Set(Object.values(tabs).map((tab) => tab.directory));
    for (const { doc, ownerWebContentsId: holder } of openDocuments.values()) {
        if (holder === senderId && holder !== undefined && editedDocuments.has(doc) && !named.has(doc.id)) {
            tabs[doc.id] = { directory: doc.id, view: null };
            named.add(doc.id);
        }
    }
    await writeWorkspaceCheckpoint(port(), ownerId, { ...stored, tabs });
    const record = owners.get(ownerId);
    if (record) {
        record.namedDirectories = named;
    }
}

function removeOwnerCheckpoint(ownerId: string) {
    const record = owners.get(ownerId);
    if (record) {
        record.namedDirectories = undefined;
    }
    return removeWorkspaceCheckpoint(port(), ownerId);
}

function nameEditedDirectory(entry: IOpenDocument) {
    editedDocuments.add(entry.doc);
    const { ownerWebContentsId: senderId } = entry;
    if (senderId === undefined) {
        return Promise.resolve();
    }
    const { ownerId, record } = getOwner(senderId, webContents.fromId(senderId) ?? undefined);
    if (!ownerId || record?.namedDirectories?.has(entry.doc.id)) {
        return Promise.resolve();
    }
    return serialize(async () => {
        if (owners.get(ownerId)?.phase === 'discarded') {
            return;
        }
        const own = (await readRawCheckpoints()).get(ownerId);
        await writeOwnerCheckpoint(ownerId, senderId, own ?? { tabs: {}, layout: null });
    });
}

setDocumentDirectoryNaming(nameEditedDirectory);

async function holdsUnsavedWork(directory: string, expectedSourceRef?: string | null) {
    try {
        const manifest = decodeManifest(await port().read(`${DOCUMENTS_DIR}/${directory}/${MANIFEST_NAME}`));
        return (
            isDirty(manifest) ||
            (expectedSourceRef != null && manifest.destination !== undefined && manifest.destination !== expectedSourceRef)
        );
    } catch (error) {
        return !(isErrnoException(error) && error.code === 'ENOENT');
    }
}

async function unsavedTabIds(stored: IStoredCheckpoint) {
    const entries = Object.entries(stored.tabs);
    const dirty = await Promise.all(entries.map(([, { directory }]) => holdsUnsavedWork(directory)));
    return new Set(entries.filter((_, index) => dirty[index]).map(([tabId]) => tabId));
}

function isAdmittedOpenPath(sourceRef: TDocumentRef, owner: number | WebContents) {
    try {
        requireOpenPath(sourceRef, owner);
        return true;
    } catch {
        return false;
    }
}

export function saveWorkspaceCheckpoint(checkpoint: IWorkspaceCheckpoint, senderId: number, owner?: WebContents) {
    const { ownerId } = getOwner(senderId, owner);
    if (!ownerId) {
        return Promise.resolve(false);
    }
    const admissionOwner = owner ?? senderId;
    const admittedAtEntry = new Set(
        checkpoint.tabs.flatMap((tab) => (tab.sourceRef && isAdmittedOpenPath(tab.sourceRef, admissionOwner) ? [tab.sourceRef] : [])),
    );
    return serialize(async () => {
        if (owners.get(ownerId)?.phase === 'discarded') {
            return false;
        }
        const directories = new Map<string, string>();
        const tabs: IWorkspaceCheckpointTab[] = [];
        for (const tab of checkpoint.tabs) {
            const entry = ownedDocument(tab.workingCopyRef, senderId);
            if (tab.workingCopyRef && !entry) {
                throw new Error('Workspace checkpoint contains an unowned working copy');
            }
            if (entry) {
                directories.set(tab.tabId, entry.doc.id);
            }
            const sourceRef =
                tab.sourceRef &&
                (admittedAtEntry.has(tab.sourceRef) ||
                    tab.sourceRef === entry?.originalPath ||
                    isAdmittedOpenPath(tab.sourceRef, admissionOwner))
                    ? tab.sourceRef
                    : null;
            tabs.push(
                !entry && sourceRef === null && (tab.sourceRef !== null || tab.fileName !== null || tab.linkedToTabId !== undefined)
                    ? blankTab(tab.tabId, tab.paneId)
                    : { ...tab, sourceRef },
            );
            if (sourceRef) {
                void touchScanCleanupGeneratedOutput(sourceRef).catch(() => undefined);
            }
        }
        await writeOwnerCheckpoint(ownerId, senderId, encodeStored({ ...checkpoint, tabs }, directories));
        return true;
    });
}

export async function setWorkspaceDocumentDrafts(drafts: IWorkspaceCheckpointAnnotationRecovery, senderId: number) {
    const entry = ownedDocument(drafts.workingCopyRef, senderId);
    if (!entry) {
        throw new Error('Drafts of an unowned working copy');
    }
    const storedDrafts = entry.doc.state().drafts;
    if (entry.doc.damaged || (drafts.payload === undefined && storedDrafts === undefined)) {
        return true;
    }
    if (
        storedDrafts !== undefined &&
        !decodeWorkspaceAnnotationRecovery(isRecord(storedDrafts) ? storedDrafts.annotationRecovery : undefined).success
    ) {
        return false;
    }
    if (drafts.payload !== undefined) {
        await nameEditedDirectory(entry);
    }
    const status = await setOpenDocumentDrafts(
        entry,
        drafts.workingByteRevision,
        drafts.payload === undefined ? undefined : { annotationRecovery: drafts },
    );
    if (status === 'conflict') {
        throw new Error('Drafts were not stored');
    }
    return status === 'stored';
}

export const flushPendingWorkspaceCheckpointSave = () => serialize(() => Promise.resolve());

function isClaimable(ownerId: string, claimantId: string, allowSelfClaim?: boolean) {
    const record = owners.get(ownerId);
    if (record?.phase === 'discarded') {
        return false;
    }
    return ownerId === claimantId
        ? (allowSelfClaim ?? (record?.phase !== 'claimed' && record?.phase !== 'restoring'))
        : !record?.webContents || record.webContents.isDestroyed();
}

function hasClaimableCheckpoint(checkpoints: ReadonlyMap<string, IStoredCheckpoint | null>, claimantId: string, excludeId?: string) {
    return [...checkpoints].some(([id, stored]) => id !== excludeId && decodeStored(stored) !== null && isClaimable(id, claimantId));
}

async function unshownUnsavedDirectories(checkpoints: ReadonlyMap<string, IStoredCheckpoint | null>, workspaceEntries?: readonly string[]) {
    const shownDirectories = new Set(
        [...checkpoints.values()].flatMap((stored) =>
            (decodeStored(stored)?.tabs ?? []).flatMap((tab) =>
                stored?.tabs[tab.tabId]?.directory ? [stored.tabs[tab.tabId]!.directory] : [],
            ),
        ),
    );
    if (!hasSessionTouchedDocuments()) {
        const prefetchedWorkspaces = workspaceEntries ? { workspaceEntries, checkpoints } : undefined;
        return (await unheldUnsavedDocuments(prefetchedWorkspaces, { excludeOpenOnlyWhenReferencesKnown: true })).filter(
            (directory) => !shownDirectories.has(directory),
        );
    }
    return findUnshownUnsavedDirectories({
        port: port(),
        shownDirectories,
        heldDirectories: new Set([...openDocuments.values()].map((entry) => entry.doc.id)),
        referencesKnown: [...checkpoints.values()].every((stored) => stored !== null),
        settleViaCollection: unheldUnsavedDocuments,
    });
}

async function unshownTab(directory: string, paneId: IWorkspaceCheckpointTab['paneId']): Promise<IWorkspaceCheckpointTab | null> {
    const path = `${DOCUMENTS_DIR}/${directory}/${MANIFEST_NAME}`;
    const manifest = await port()
        .read(path)
        .then(decodeManifest)
        .catch((error: unknown) => {
            if (isErrnoException(error) && error.code === 'ENOENT') {
                return null;
            }
            log.warn('Unsaved work no workspace shows cannot be read', { path, error: getErrorMessage(error) });
            return undefined;
        });
    if (manifest === null || (manifest && manifest.ext !== 'pdf')) {
        return null;
    }
    const destination = manifest?.destination;
    const protectedOriginal = await readPersistedProtectedSignedOriginal(directory);
    return {
        ...blankTab(createTabId(), paneId),
        fileName: destination === undefined ? 'Recovered document.pdf' : basename(destination),
        sourceRef: destination === undefined ? null : requireDocumentRef(destination),
        ...(destination === undefined || protectedOriginal !== null ? { requiresSaveAsOnFirstSave: true } : {}),
        isDirty: true,
    };
}

export function hasRecoverableWorkspaceCheckpoints(senderId: number, owner?: WebContents) {
    const { ownerId: claimantId, record: claimant } = getOwner(senderId, owner);
    return serialize(async () => {
        if (!claimantId || !isActiveOwner(claimantId, claimant)) {
            return false;
        }
        const { workspaceEntries, checkpoints } = await readRawCheckpointsSnapshot();
        return (
            hasClaimableCheckpoint(checkpoints, claimantId) || (await unshownUnsavedDirectories(checkpoints, workspaceEntries)).length > 0
        );
    });
}

async function releaseDocument(ref: string) {
    const entry = openDocuments.get(ref);
    if (entry) {
        openDocuments.delete(ref);
        await entry.doc.close();
    }
}

export function claimWorkspaceCheckpoint(senderId: number, owner?: WebContents, onMoreRecoverable?: () => void) {
    const { ownerId: claimantId, record: claimant } = getOwner(senderId, owner);
    pendingClaims += 1;
    return serialize(async () => {
        let checkedRemaining = false;
        let settled = false;
        let canSelfClaim = false;
        let wroteClaimant = false;
        let newest: { ownerId: string; stored: IStoredCheckpoint; checkpoint: IWorkspaceCheckpoint } | null = null;
        let priorClaimant: IStoredCheckpoint | null = null;
        const priorOwners = new Map([...openDocuments].map(([ref, entry]) => [ref, entry.ownerWebContentsId]));
        const touchedRefs = new Set<string>();
        const removedOwners: Array<readonly [string, IStoredCheckpoint]> = [];
        const abort = async () => {
            for (const [id, candidate] of removedOwners) {
                await writeWorkspaceCheckpoint(port(), id, candidate).catch(() => undefined);
            }
            if (wroteClaimant && newest?.ownerId !== claimantId && claimant) {
                claimant.namedDirectories = undefined;
                await (
                    priorClaimant ? writeWorkspaceCheckpoint(port(), claimantId!, priorClaimant) : removeOwnerCheckpoint(claimantId!)
                ).catch(() => undefined);
            }
            for (const ref of touchedRefs) {
                const entry = openDocuments.get(ref);
                if (!entry) {
                    continue;
                }
                const prior = priorOwners.get(ref);
                if (!priorOwners.has(ref)) {
                    await releaseDocument(ref);
                } else if (prior === undefined) {
                    delete entry.ownerWebContentsId;
                } else {
                    entry.ownerWebContentsId = prior;
                }
            }
            return null;
        };
        try {
            if (!claimantId || !isActiveOwner(claimantId, claimant)) {
                return null;
            }
            const previousPhase = claimant.phase;
            canSelfClaim = previousPhase === 'live';
            if (canSelfClaim) {
                claimant.phase = 'restoring';
            }
            const { workspaceEntries, checkpoints } = await readRawCheckpointsSnapshot(true);
            priorClaimant = checkpoints.get(claimantId) ?? null;
            for (const [ownerId, stored] of checkpoints) {
                const checkpoint = decodeStored(stored);
                if (
                    stored &&
                    checkpoint &&
                    isClaimable(ownerId, claimantId, canSelfClaim) &&
                    (!newest || checkpoint.capturedAt > newest.checkpoint.capturedAt)
                ) {
                    newest = { ownerId, stored, checkpoint };
                }
            }
            const unshown = await unshownUnsavedDirectories(checkpoints, workspaceEntries);
            if ((!newest && unshown.length === 0) || !isActiveOwner(claimantId, claimant)) {
                return null;
            }
            const paneId = createPaneId();
            const workspace: IWorkspaceCheckpoint = newest?.checkpoint ?? {
                version: 1,
                capturedAt: createEpochMs(),
                activePaneId: paneId,
                activeTabId: null,
                layout: { type: 'leaf', paneId },
                panes: [{ paneId, tabIds: [], activeTabId: null }],
                tabs: [],
            };
            const target = workspace.activePaneId ?? workspace.panes[0]?.paneId ?? paneId;
            const stored = { tabs: { ...newest?.stored.tabs }, layout: newest?.stored.layout ?? null };
            const offered: IWorkspaceCheckpointTab[] = [];
            for (const directory of unshown) {
                const tab = await unshownTab(directory, target);
                if (tab) {
                    offered.push(tab);
                }
                stored.tabs[tab?.tabId ?? directory] = { directory, view: null };
            }
            if (!isActiveOwner(claimantId, claimant)) {
                return null;
            }
            const results = await withKeptOriginalReadBatch(() =>
                Promise.allSettled([...workspace.tabs, ...offered].map((tab) => claimTab(tab, stored, senderId, touchedRefs))),
            );
            const reopened: IWorkspaceCheckpointTab[] = [];
            for (const result of results) {
                if (result.status === 'rejected') {
                    throw result.reason;
                }
                reopened.push(result.value);
            }
            if (!isActiveOwner(claimantId, claimant)) {
                return abort();
            }
            const added = reopened.slice(workspace.tabs.length).filter((tab) => tab.workingCopyRef !== null || tab.workingCopyLost);
            const tabs = [...reopened.slice(0, workspace.tabs.length), ...added];
            for (const { workingCopyRef } of tabs) {
                const entry = ownedDocument(workingCopyRef, senderId);
                if (entry) {
                    editedDocuments.add(entry.doc);
                }
            }
            await writeOwnerCheckpoint(claimantId, senderId, stored);
            wroteClaimant = true;
            for (const [ownerId, candidate] of checkpoints) {
                if (!isActiveOwner(claimantId, claimant)) {
                    return abort();
                }
                const taken = ownerId === newest?.ownerId || (candidate !== null && decodeStored(candidate) === null);
                if (taken && ownerId !== claimantId && isClaimable(ownerId, claimantId)) {
                    await removeOwnerCheckpoint(ownerId);
                    if (candidate) {
                        removedOwners.push([ownerId, candidate]);
                    }
                }
            }
            if (!isActiveOwner(claimantId, claimant)) {
                return abort();
            }
            const firstAdded = added[0]?.tabId ?? null;
            const claimed: IWorkspaceCheckpoint = {
                ...workspace,
                activeTabId: workspace.activeTabId ?? firstAdded,
                panes: workspace.panes.map((pane) =>
                    pane.paneId === target
                        ? {
                              ...pane,
                              tabIds: [...pane.tabIds, ...added.map((tab) => tab.tabId)],
                              activeTabId: pane.activeTabId ?? firstAdded,
                          }
                        : pane,
                ),
                tabs,
            };
            settled = true;
            if (claimant.phase === (canSelfClaim ? 'restoring' : previousPhase)) {
                claimant.phase = 'restoring';
                claimant.restoreInFlight = getRestoreOpenedDocuments(claimed);
            }
            checkedRemaining = true;
            const more = hasClaimableCheckpoint(checkpoints, claimantId, newest?.ownerId);
            deferredMoreRecoverable = pendingClaims > 1 && (deferredMoreRecoverable || more);
            if (pendingClaims === 1 && more) {
                onMoreRecoverable?.();
            }
            return claimed;
        } catch (error) {
            await abort();
            throw error;
        } finally {
            if (!settled && canSelfClaim && claimant?.phase === 'restoring') {
                claimant.phase = 'live';
            }
            try {
                if (pendingClaims === 1 && deferredMoreRecoverable && !checkedRemaining) {
                    deferredMoreRecoverable = false;
                    const remaining = await readRawCheckpoints().catch(() => null);
                    if (pendingClaims > 1) {
                        deferredMoreRecoverable = true;
                    } else if (remaining && onMoreRecoverable && hasClaimableCheckpoint(remaining, claimantId ?? '')) {
                        onMoreRecoverable();
                    }
                }
            } finally {
                pendingClaims -= 1;
            }
        }
    });
}

async function claimTab(tab: IWorkspaceCheckpointTab, stored: IStoredCheckpoint, senderId: number, touchedRefs: Set<string>) {
    const claimed = await reopenTab(tab, stored, senderId, touchedRefs);
    const kept = claimed.sourceRef ? await findKeptOriginal(claimed.sourceRef) : undefined;
    return kept ? { ...claimed, keptOriginalPath: requireDocumentRef(kept) } : claimed;
}

async function reopenTab(
    tab: IWorkspaceCheckpointTab,
    stored: IStoredCheckpoint,
    senderId: number,
    touchedRefs: Set<string>,
): Promise<IWorkspaceCheckpointTab> {
    const directory = stored.tabs[tab.tabId]?.directory;
    if (!directory || !(await holdsUnsavedWork(directory, tab.sourceRef))) {
        return tab;
    }
    const { annotationRecovery: _stale, annotationRecoveryInvalid: _staleInvalid, ...rest } = tab;
    try {
        const entry = await reopenStoredDocument(directory, {
            ownerWebContentsId: senderId,
            ...(tab.sourceRef ? { originalPath: tab.sourceRef } : {}),
        });
        touchedRefs.add(entry.ref);
        const state = entry.doc.state();
        if (!state.dirty) {
            await releaseDocument(entry.ref);
            return state.destination && state.destination !== tab.sourceRef
                ? {
                      ...rest,
                      isDirty: false,
                      workingCopyRef: null,
                      sourceRef: requireDocumentRef(state.destination),
                      fileName: basename(state.destination),
                  }
                : tab;
        }
        const ref = requireDocumentRef(entry.ref);
        const fallbackProtectedPath =
            tab.requiresSaveAsOnFirstSave === true ? (state.destination ?? entry.originalPath ?? tab.sourceRef) : null;
        const protectedSignedOriginal = await restoreProtectedSignedOriginal(entry, fallbackProtectedPath);
        const rawDrafts =
            state.drafts === undefined ? undefined : isRecord(state.drafts) ? (state.drafts.annotationRecovery ?? null) : null;
        return {
            ...rest,
            isDirty: true,
            workingCopyRef: ref,
            sourceRef: requireDocumentRef(state.destination ?? entry.originalPath ?? tab.sourceRef ?? entry.ref),
            ...(protectedSignedOriginal ? { requiresSaveAsOnFirstSave: true as const } : {}),
            ...decodeWorkspaceTabDrafts(
                rawDrafts,
                (issue) =>
                    log.warn('Ignored malformed persisted workspace drafts; kept document and draft file', {
                        documentsDir: DOCUMENTS_DIR,
                        directory,
                        issue,
                    }),
                ref,
            ),
            ...(state.damaged ? { workingCopyLost: true as const } : {}),
        };
    } catch (error) {
        log.warn('Unsaved work of a restored tab is unavailable', { error: getErrorMessage(error) });
        return { ...rest, isDirty: false, workingCopyRef: null, workingCopyLost: true };
    }
}

function getRestoreOpenedDocuments(checkpoint: IWorkspaceCheckpoint) {
    const shown = new Set(checkpoint.panes.map((pane) => pane.activeTabId));
    const tabs = checkpoint.tabs.filter(
        (tab) => shown.has(tab.tabId) && !tab.isDirty && (tab.sourceRef !== null || tab.workingCopyRef !== null),
    );
    return {
        tabIds: new Set<string>(tabs.map((tab) => tab.tabId)),
        sourceRefs: new Set(tabs.flatMap((tab) => (tab.sourceRef === null ? [] : [tab.sourceRef]))),
    };
}

async function closeRestoreDocuments(ownerId: string, documents: IRestoreInFlight, shouldContinue?: () => boolean) {
    if (shouldContinue && !shouldContinue()) {
        return false;
    }
    if (owners.get(ownerId)?.phase === 'discarded') {
        return false;
    }
    const own = await readOwnerCheckpoint(ownerId);
    if (!own || (shouldContinue && !shouldContinue())) {
        return false;
    }
    const unsaved = await unsavedTabIds(own.stored);
    if (shouldContinue && !shouldContinue()) {
        return false;
    }
    const notReopened = [...(own.checkpoint.notReopened ?? [])];
    let closedTabCount = 0;
    const tabs = own.checkpoint.tabs.map((tab) => {
        if (
            unsaved.has(tab.tabId) ||
            !(documents.tabIds.has(tab.tabId) || (tab.sourceRef !== null && documents.sourceRefs.has(tab.sourceRef)))
        ) {
            return tab;
        }
        closedTabCount += 1;
        if (!notReopened.some((doc) => doc.sourceRef === tab.sourceRef && doc.fileName === tab.fileName)) {
            notReopened.push({ fileName: tab.fileName, sourceRef: tab.sourceRef });
        }
        return blankTab(tab.tabId, tab.paneId);
    });
    if (closedTabCount === 0) {
        return false;
    }
    log.warn('Renderer ended while restoring; document tabs will not reopen', { closedTabCount });
    const directories = new Map(
        tabs.flatMap((tab) =>
            tab.workingCopyRef !== null && own.stored.tabs[tab.tabId] ? [[tab.tabId, own.stored.tabs[tab.tabId]!.directory] as const] : [],
        ),
    );
    if (shouldContinue && !shouldContinue()) {
        return false;
    }
    await writeOwnerCheckpoint(ownerId, undefined, encodeStored({ ...own.checkpoint, tabs, notReopened }, directories));
    return true;
}

/**
 * Defers automatic reopens of clean shown documents in the window's checkpoint
 * on first renderer OOM recovery while preserving all unsaved/dirty tabs and
 * their stored drafts.
 */
export function deferCleanCheckpointDocumentsForOomRecovery(senderId: number, owner?: WebContents, shouldContinue?: () => boolean) {
    if (shouldContinue && !shouldContinue()) {
        return Promise.resolve(false);
    }
    const { ownerId, record } = getOwner(senderId, owner, true);
    if (!ownerId || !record || record.phase === 'discarded') {
        return Promise.resolve(false);
    }
    return serialize(async () => {
        if (shouldContinue && !shouldContinue()) {
            return false;
        }
        if (owners.get(ownerId)?.phase === 'discarded') {
            return false;
        }
        const own = await readOwnerCheckpoint(ownerId);
        if (!own || (shouldContinue && !shouldContinue())) {
            return false;
        }
        const documents = getRestoreOpenedDocuments(own.checkpoint);
        if (documents.tabIds.size === 0) {
            return false;
        }
        return closeRestoreDocuments(ownerId, { tabIds: documents.tabIds, sourceRefs: new Set() }, shouldContinue);
    });
}

export function acknowledgeWorkspaceCheckpoint(senderId: number, owner?: WebContents) {
    const { ownerId, record } = getOwner(senderId, owner);
    return serialize(async () => {
        if (!ownerId || !record || (record.phase !== 'restoring' && record.phase !== 'claimed')) {
            throw new Error('Workspace checkpoint acknowledgement is not owned by this renderer');
        }
        record.phase = 'claimed';
        record.restoreInFlight = undefined;
        const own = await readOwnerCheckpoint(ownerId);
        if (own && (await unsavedTabIds(own.stored)).size === 0) {
            await removeOwnerCheckpoint(ownerId);
        }
        return own !== null;
    });
}

export function clearWorkspaceCheckpoint() {
    return serialize(async () => {
        for (const ownerId of (await readRawCheckpoints()).keys()) {
            await removeOwnerCheckpoint(ownerId);
        }
        for (const [ownerId, record] of [...owners]) {
            record.restoreInFlight = undefined;
            record.namedDirectories = undefined;
            if (record.phase !== 'discarded') {
                record.phase = 'live';
            }
            if (record.webContents?.isDestroyed()) {
                owners.delete(ownerId);
            }
        }
    });
}

export async function discardWorkspaceCheckpoint(senderId: number, owner?: WebContents) {
    const token = String(nextDiscardToken++);
    const { ownerId, record } = getOwner(senderId, owner, true);
    if (!ownerId || !record) {
        return token;
    }
    const previousPhase = record.phase === 'restoring' ? (record.restoreInFlight ? 'claimed' : 'live') : record.phase;
    const previousToken = record.discardToken;
    record.phase = 'discarded';
    record.discardToken = token;
    record.restoreInFlight = undefined;
    try {
        await serialize(() => removeOwnerCheckpoint(ownerId));
    } catch (error) {
        if (record.phase === 'discarded' && record.discardToken === token) {
            record.phase = previousPhase;
            record.discardToken = previousToken;
        }
        throw error;
    } finally {
        if (
            owner !== undefined &&
            (!record.webContents || record.webContents.isDestroyed()) &&
            owners.get(ownerId) === record &&
            (record.discardToken === token || record.phase !== 'discarded')
        ) {
            owners.delete(ownerId);
        }
    }
    return token;
}

export function resumeWorkspaceCheckpoint(senderId: number, discardToken: string, owner?: WebContents) {
    const { record } = getOwner(senderId, owner);
    if (!record || record.phase !== 'discarded' || record.discardToken !== discardToken) {
        throw new Error('Workspace checkpoint discard token is stale or invalid');
    }
    record.phase = 'live';
    record.discardToken = undefined;
}
