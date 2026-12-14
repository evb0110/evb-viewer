import { collectDocuments } from '@document-store/collectDocuments';
import type { IDocumentStore } from '@document-store/documentDirectory';
import { decodeManifest, DOCUMENTS_DIR, isDirty, isOpenOnlyManifest, MANIFEST_NAME, STORE_ID_PATTERN } from '@document-store/manifest';
import { type IUnreadableEntry, readWorkspaceCheckpoints } from '@document-store/workspaceCheckpoint';
import { decodeStoredWorkspaceCheckpoint, type IWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import { isRecord } from '@contracts/runtimeGuards';
import type { IRecentFile } from '@contracts/shared';
import { readLocalStorageItem } from '@app/utils/localStorage';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import { parseRecentFilesPayload } from '@app/utils/recentFilesPersistence';
import { BrowserLogger } from '@app/utils/browserLogger';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import { browserFileHandleLockName, handleKeyOf } from '@app/platform/browser/browserPublication';
import { forgetPickedFileCopies } from '@app/platform/browser/browserPickedFileCopies';
import { holdBrowserLock, runBrowserLock } from '@app/platform/browser/runBrowserLock';
import {
    acquireBrowserDjvuGroupReadLock,
    browserDjvuComponentGroupLockName,
    extractBrowserDjvuGroupLockId,
    getLocalActiveDjvuGroupIds,
    hasBrowserDjvuComponentGroupKey,
    hasLocalActiveDjvuGroupReader,
    listBrowserDjvuComponentGroupKeys,
    onBrowserDjvuLastReaderReleased,
    tryDeleteBrowserDjvuComponentGroup,
    type IBrowserDjvuGroupReadLease,
} from '@app/platform/browser/browserDjvuComponentStore';
import { isManagedPdfId, tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';

export const BROWSER_RECENT_FILES_STORAGE_LOCK_KEY = '__evb_recent_files_storage_lock__';

const RECOVERY_LOG_SECTION = 'workspace-recovery';

const isAbsent = (error: unknown) => isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError');

export interface IBrowserWorkspaceRetentionSource {
    readDurableStore: () => Promise<IDocumentStore | null>;
    readRecentFiles: () => IRecentFile[] | null;
    getPinnedSourceIds: () => ReadonlySet<string>;
}

export interface IBrowserRecentSourceRoots {
    recentIds: Set<string>;
    workspaceSourceIds: Set<string>;
    liveGroupReaderIds: Set<string>;
    protectedIds: Set<string>;
    /** Source roots `collectDocuments` should keep without inspecting; excludes dirty/unreadable or checkpoint-listed working copies so unsaved drafts stay discoverable. */
    collectionProtectedIds: Set<string>;
    recentReadable: boolean;
    checkpointsReadable: boolean;
    allReadable: boolean;
}

let workspaceRetentionSource: IBrowserWorkspaceRetentionSource | null = null;
/** Cross-window shared Web Locks pinning restored background DjVu tabs across claim/ack until a viewer takes over or the tab closes. */
const restoredDjvuPinLeases = new Map<string, IBrowserDjvuGroupReadLease>();
/** Source IDs named by the most recently recorded active workspace layout in this window. */
let trackedLayoutSourceIds = new Set<string>();

/** Registers workspace recovery as the live checkpoint/layout root provider without introducing a module cycle. */
export function registerBrowserWorkspaceRetention(source: IBrowserWorkspaceRetentionSource) {
    workspaceRetentionSource = source;
}

/** Fails closed on unavailable storage or malformed payloads; absent keys and valid empty lists return `[]`. */
export function tryReadRecentFilesFromStorage(): IRecentFile[] | null {
    const result = readLocalStorageItem(BROWSER_RECENT_FILES_STORAGE_KEY);
    if (result.status === 'unavailable') {
        return null;
    }
    if (result.status === 'absent' || result.value === null || result.value === '') {
        return [];
    }
    try {
        const parsed: unknown = JSON.parse(result.value);
        const validShape = Array.isArray(parsed) || (isRecord(parsed) && (Array.isArray(parsed.files) || Array.isArray(parsed.f)));
        if (!validShape) {
            return null;
        }
        return parseRecentFilesPayload(result.value);
    } catch {
        return null;
    }
}

function readRecentFilesStrict(readRecentFiles?: () => IRecentFile[] | null): IRecentFile[] | null {
    const reader = readRecentFiles ?? workspaceRetentionSource?.readRecentFiles ?? tryReadRecentFilesFromStorage;
    try {
        return reader();
    } catch {
        return null;
    }
}

function addRefId(target: Set<string>, ref: string | null | undefined) {
    if (!ref) {
        return;
    }
    const id = tryBrowserDocumentRefId(ref);
    if (id !== null) {
        target.add(id);
    }
}

/** Extracts browser document IDs named as tab `sourceRef`s in a decoded or stored workspace layout. */
export function extractWorkspaceLayoutSourceIds(
    layout: Pick<IWorkspaceCheckpoint, 'tabs'> | { tabs?: ReadonlyArray<{ sourceRef?: string | null | undefined }> } | null | undefined,
) {
    const ids = new Set<string>();
    for (const tab of layout?.tabs ?? []) {
        addRefId(ids, tab.sourceRef);
    }
    return ids;
}

function extractWorkspaceDjvuSourceIds(
    layout:
        | Pick<IWorkspaceCheckpoint, 'tabs'>
        | { tabs?: ReadonlyArray<{ isDjvu?: boolean; sourceRef?: string | null | undefined }> }
        | null
        | undefined,
) {
    const ids = new Set<string>();
    for (const tab of layout?.tabs ?? []) {
        if (tab.isDjvu) {
            addRefId(ids, tab.sourceRef);
        }
    }
    return ids;
}

/**
 * Holds cross-window shared group locks for restored background DjVu tabs before any old checkpoint
 * is retired, so another window cannot delete their index or component group during the handoff.
 */
export async function pinRestoredBrowserDjvuSources(checkpoint: IWorkspaceCheckpoint | null) {
    const nextDjvuIds = extractWorkspaceDjvuSourceIds(checkpoint);
    const nextLayoutIds = extractWorkspaceLayoutSourceIds(checkpoint);
    for (const id of nextDjvuIds) {
        if (!restoredDjvuPinLeases.has(id)) {
            const lease = await acquireBrowserDjvuGroupReadLock(id).catch(() => null);
            if (lease) {
                restoredDjvuPinLeases.set(id, lease);
            }
        }
    }
    for (const [id, lease] of [...restoredDjvuPinLeases]) {
        if (!nextDjvuIds.has(id)) {
            restoredDjvuPinLeases.delete(id);
            lease.release();
        }
    }
    trackedLayoutSourceIds = nextLayoutIds;
}

/** Releases a restored background DjVu pin once a live DjVu worker has acquired its own shared lock. */
export function releaseRestoredBrowserDjvuSourcePin(id: string) {
    const lease = restoredDjvuPinLeases.get(id);
    if (!lease) {
        return;
    }
    restoredDjvuPinLeases.delete(id);
    lease.release();
}

/**
 * Updates tracked active-layout source roots after a durable layout write.
 * Skips IndexedDB reconciliation entirely when no previously pinned or layout source root was retired.
 */
export function syncActiveLayoutSourcePins(layout: { tabs?: ReadonlyArray<{ sourceRef?: string | null | undefined }> } | null | undefined) {
    const nextIds = extractWorkspaceLayoutSourceIds(layout);
    const retiredWithoutPin: string[] = [];
    for (const id of trackedLayoutSourceIds) {
        if (!nextIds.has(id) && !restoredDjvuPinLeases.has(id)) {
            retiredWithoutPin.push(id);
        }
    }
    for (const [id, lease] of [...restoredDjvuPinLeases]) {
        if (!nextIds.has(id)) {
            restoredDjvuPinLeases.delete(id);
            // Releasing the last local reader triggers deferred conditional cleanup automatically.
            lease.release();
        }
    }
    trackedLayoutSourceIds = nextIds;
    if (retiredWithoutPin.length > 0) {
        void forgetDjvuGroupIds(retiredWithoutPin);
    }
}

async function readWorkspaceCheckpointSourceIds(
    durable: IDocumentStore,
): Promise<{ sourceIds: Set<string>; checkpointDirectoryIds: Set<string>; readable: boolean }> {
    const sourceIds = new Set<string>();
    const checkpointDirectoryIds = new Set<string>();
    const unreadable: IUnreadableEntry[] = [];
    let checkpoints: Map<string, Awaited<ReturnType<typeof readWorkspaceCheckpoints>> extends Map<string, infer V> ? V : never>;
    try {
        checkpoints = await readWorkspaceCheckpoints(durable.port, unreadable);
    } catch {
        return { sourceIds, checkpointDirectoryIds, readable: false };
    }
    let readable = unreadable.length === 0;
    for (const checkpoint of checkpoints.values()) {
        if (checkpoint === null) {
            readable = false;
            continue;
        }
        for (const tab of Object.values(checkpoint.tabs)) {
            checkpointDirectoryIds.add(tab.directory);
        }
        if (checkpoint.layout === null || checkpoint.layout === undefined) {
            continue;
        }
        const decoded = decodeStoredWorkspaceCheckpoint(checkpoint.layout);
        if (!decoded) {
            readable = false;
            continue;
        }
        for (const tab of decoded.tabs) {
            addRefId(sourceIds, tab.sourceRef);
        }
    }
    return { sourceIds, checkpointDirectoryIds, readable };
}

/**
 * Checks whether a layout-only `sourceRef` directory holds an unsaved working-copy manifest or an
 * unreadable manifest that `collectDocuments` must inspect rather than skip.
 */
async function shouldInspectWorkspaceSourceDirectory(durable: IDocumentStore, id: string): Promise<boolean> {
    const path = `${DOCUMENTS_DIR}/${id}/${MANIFEST_NAME}`;
    try {
        const manifest = decodeManifest(await durable.port.read(path));
        return isDirty(manifest) && !isOpenOnlyManifest(manifest);
    } catch (error) {
        // Absent directory or manifest -> nothing unsaved to inspect; unreadable manifest -> inspect so it is reported.
        return !isAbsent(error);
    }
}

/**
 * Computes all retention roots for browser recovery: Recent MRU entries, workspace checkpoint
 * layout `sourceRef`s (plus this window's claimed/active layout), and live DjVu component group
 * reader locks. Keeps `recentIds` separate from other protected IDs for recovery offers.
 */
export async function readBrowserRecentSourceRoots(
    durable: IDocumentStore,
    heldLocks: ReadonlySet<string>,
    readRecentFiles?: () => IRecentFile[] | null,
): Promise<IBrowserRecentSourceRoots> {
    const recentFiles = readRecentFilesStrict(readRecentFiles);
    const recentReadable = recentFiles !== null;
    const recentIds = new Set<string>();
    for (const file of recentFiles ?? []) {
        addRefId(recentIds, file.originalPath);
    }
    const {
        sourceIds: workspaceSourceIds,
        checkpointDirectoryIds,
        readable: checkpointsReadable,
    } = await readWorkspaceCheckpointSourceIds(durable);
    for (const pinnedId of workspaceRetentionSource?.getPinnedSourceIds() ?? []) {
        workspaceSourceIds.add(pinnedId);
    }
    const liveGroupReaderIds = new Set<string>([...getLocalActiveDjvuGroupIds(), ...restoredDjvuPinLeases.keys()]);
    for (const lockName of heldLocks) {
        const groupId = extractBrowserDjvuGroupLockId(lockName);
        if (groupId !== null) {
            liveGroupReaderIds.add(groupId);
        }
    }
    const protectedIds = new Set<string>([...recentIds, ...workspaceSourceIds, ...liveGroupReaderIds]);
    const collectionProtectedIds = new Set<string>([...recentIds, ...liveGroupReaderIds]);
    for (const id of workspaceSourceIds) {
        if (checkpointDirectoryIds.has(id) || collectionProtectedIds.has(id)) {
            continue;
        }
        // Dirty orphan working copies (whose sourceRef === workingCopyRef) and unreadable manifests
        // must still be inspected by collectDocuments so their drafts are offered for recovery.
        if (!(await shouldInspectWorkspaceSourceDirectory(durable, id))) {
            collectionProtectedIds.add(id);
        }
    }
    return {
        recentIds,
        workspaceSourceIds,
        liveGroupReaderIds,
        protectedIds,
        collectionProtectedIds,
        recentReadable,
        checkpointsReadable,
        allReadable: recentReadable && checkpointsReadable,
    };
}

/**
 * Re-reads Recent, pinned layouts, and workspace checkpoints while holding BOTH the outer exclusive
 * group lock and the inner Recent mutation lock, and runs `performDelete` before releasing the Recent
 * lock so a concurrent re-add can never interleave with the IndexedDB delete transaction.
 */
async function deleteDjvuGroupIfUnretained(id: string, performDelete: () => Promise<void>): Promise<boolean> {
    return runBrowserLock(BROWSER_RECENT_FILES_STORAGE_LOCK_KEY, async () => {
        const recentFiles = readRecentFilesStrict();
        if (recentFiles === null) {
            return false;
        }
        for (const file of recentFiles) {
            if (tryBrowserDocumentRefId(file.originalPath) === id) {
                return false;
            }
        }
        if (restoredDjvuPinLeases.has(id) || workspaceRetentionSource?.getPinnedSourceIds().has(id)) {
            return false;
        }
        if (workspaceRetentionSource) {
            let durable: IDocumentStore | null;
            try {
                durable = await workspaceRetentionSource.readDurableStore();
            } catch {
                return false;
            }
            if (durable) {
                const { sourceIds, readable } = await readWorkspaceCheckpointSourceIds(durable);
                if (!readable || sourceIds.has(id)) {
                    return false;
                }
            }
        }
        await performDelete();
        return true;
    });
}

async function forgetDjvuGroupIds(ids: readonly string[]) {
    const uniqueIds = new Set(ids);
    for (const id of uniqueIds) {
        try {
            if (!(await hasBrowserDjvuComponentGroupKey(id))) {
                continue;
            }
            await tryDeleteBrowserDjvuComponentGroup(id, deleteDjvuGroupIfUnretained);
        } catch {
            // Best-effort cleanup never overrides a committed Recent mutation.
        }
    }
}

/** Key-only reconciliation for orphan or deferred DjVu component groups. */
export async function reconcileBrowserDjvuComponentGroups(skipIds?: ReadonlySet<string>) {
    let keys: string[];
    try {
        keys = await listBrowserDjvuComponentGroupKeys();
    } catch {
        return;
    }
    for (const key of keys) {
        if (skipIds?.has(key)) {
            continue;
        }
        await tryDeleteBrowserDjvuComponentGroup(key, deleteDjvuGroupIfUnretained).catch(() => undefined);
    }
}

/**
 * Shared post-commit Recent cleanup: preserves Android picked-file copy cleanup and deletes
 * unretained indirect DjVu component groups using key-only checks and nonblocking exclusive locks.
 */
export async function forgetRecentCopies(refs?: readonly string[]) {
    await forgetPickedFileCopies(refs);
    if (refs !== undefined) {
        if (refs.length === 0) {
            return;
        }
        const ids = refs.flatMap((ref) => {
            const id = tryBrowserDocumentRefId(ref);
            return id === null ? [] : [id];
        });
        if (ids.length > 0) {
            await forgetDjvuGroupIds(ids);
        }
        return;
    }
    await reconcileBrowserDjvuComponentGroups();
}

async function readManifestHandleKeys(durable: IDocumentStore, reported: Set<string>, warnOnUnreadable: boolean) {
    const handleKeys = new Set<string>();
    let unreadableFound = false;
    for (const id of await durable.port.list(DOCUMENTS_DIR)) {
        const path = `${DOCUMENTS_DIR}/${id}/${MANIFEST_NAME}`;
        const manifest = await durable.port
            .read(path)
            .then(decodeManifest)
            .catch((error: unknown) => {
                // A held directory's file handles stay; one this collection could not read was reported above.
                if (!isAbsent(error)) {
                    unreadableFound = true;
                    if (warnOnUnreadable && !reported.has(path)) {
                        BrowserLogger.warn(RECOVERY_LOG_SECTION, 'Kept file handles of a document whose manifest cannot be read', {
                            path,
                            error,
                        });
                    }
                    reported.add(path);
                }
                return null;
            });
        for (const destination of [
            manifest?.destination,
            manifest?.pendingPublish?.destination,
            ...(manifest?.unsettled?.map((record) => record.destination) ?? []),
        ]) {
            const key = handleKeyOf(destination ?? null);
            if (key !== null) {
                handleKeys.add(key);
            }
        }
    }
    return { handleKeys, unreadableFound };
}

/**
 * Deletes a candidate stored file handle only while holding nonblocking exclusive per-source locks
 * (coordinating with handle publication, live DjVu readers/leases, and open documents) and after
 * re-verifying current retention roots under the Recent lock.
 */
async function tryDeleteUnreferencedFileHandle(
    key: string,
    durable: IDocumentStore,
    documentLockName: (id: string) => string,
    readRecentFiles?: () => IRecentFile[] | null,
) {
    if (hasLocalActiveDjvuGroupReader(key) || restoredDjvuPinLeases.has(key)) {
        return;
    }
    const releaseHandleLock = await holdBrowserLock(browserFileHandleLockName(key), 0);
    if (!releaseHandleLock) {
        return;
    }
    let releaseGroupLock: (() => void) | null = null;
    let releaseDocLock: (() => void) | null = null;
    try {
        releaseGroupLock = await holdBrowserLock(browserDjvuComponentGroupLockName(key), 0);
        if (!releaseGroupLock) {
            return;
        }
        releaseDocLock = await holdBrowserLock(documentLockName(key), 0);
        if (!releaseDocLock) {
            return;
        }
        await runBrowserLock(BROWSER_RECENT_FILES_STORAGE_LOCK_KEY, async () => {
            const recentFiles = readRecentFilesStrict(readRecentFiles);
            if (recentFiles === null) {
                return;
            }
            if (recentFiles.some((file) => tryBrowserDocumentRefId(file.originalPath) === key)) {
                return;
            }
            if (
                hasLocalActiveDjvuGroupReader(key) ||
                restoredDjvuPinLeases.has(key) ||
                workspaceRetentionSource?.getPinnedSourceIds().has(key)
            ) {
                return;
            }
            const { sourceIds, readable } = await readWorkspaceCheckpointSourceIds(durable);
            if (!readable || sourceIds.has(key)) {
                return;
            }
            const { handleKeys, unreadableFound } = await readManifestHandleKeys(durable, new Set(), false);
            if (unreadableFound || handleKeys.has(key)) {
                return;
            }
            await fileHandleStore.delete(key).catch(() => undefined);
        });
    } finally {
        releaseDocLock?.();
        releaseGroupLock?.();
        releaseHandleLock();
    }
}

/**
 * Removes unreferenced stored file handles and orphan indirect DjVu component groups during startup
 * recovery while preserving every handle or group named by Recent, manifests, workspace layouts, or live readers.
 */
export async function collectBrowserRetentionResources(
    durable: IDocumentStore,
    roots: IBrowserRecentSourceRoots,
    unreadable: readonly IUnreadableEntry[],
    documentLockName: (id: string) => string,
    readRecentFiles?: () => IRecentFile[] | null,
) {
    const reported = new Set(unreadable.map((entry) => entry.path));
    const named = new Set(roots.protectedIds);
    const { handleKeys } = await readManifestHandleKeys(durable, reported, true);
    for (const key of handleKeys) {
        named.add(key);
    }
    // An unreadable manifest or unreadable retention root may name any retained handle or DjVu group.
    if (reported.size === 0 && roots.allReadable) {
        for (const key of await fileHandleStore.keys().catch(() => [])) {
            if (!named.has(key)) {
                await tryDeleteUnreferencedFileHandle(key, durable, documentLockName, readRecentFiles);
            }
        }
        await reconcileBrowserDjvuComponentGroups(named);
    }
}

/**
 * Read-only discovery of unsaved manifests when Recent storage is unavailable: preserves T2 draft
 * recovery offers without deleting any document directory, stored handle, or DjVu component group.
 */
async function discoverUnsavedDocumentsReadOnly(durable: IDocumentStore, documentLockName: (id: string) => string) {
    const unreadable: IUnreadableEntry[] = [];
    const checkpoints = [...(await readWorkspaceCheckpoints(durable.port, unreadable)).values()];
    const referenced = new Set(
        checkpoints.flatMap((checkpoint) => (checkpoint ? Object.values(checkpoint.tabs).map((tab) => tab.directory) : [])),
    );
    const referencesKnown = checkpoints.every((checkpoint) => checkpoint !== null);
    const unsaved: string[] = [];
    const held: string[] = [];
    for (const id of await durable.port.list(DOCUMENTS_DIR)) {
        if (!STORE_ID_PATTERN.test(id)) {
            continue;
        }
        const release = await holdBrowserLock(documentLockName(id), 0);
        if (!release) {
            held.push(id);
            continue;
        }
        try {
            const dir = `${DOCUMENTS_DIR}/${id}`;
            const path = `${dir}/${MANIFEST_NAME}`;
            const manifest = (await durable.port.list(dir)).includes(MANIFEST_NAME)
                ? await durable.port
                      .read(path)
                      .then(decodeManifest)
                      .catch((error: unknown) => {
                          unreadable.push({ path, directory: id, error });
                          return null;
                      })
                : undefined;
            if (manifest === null || manifest === undefined) {
                continue;
            }
            const unnamed = referencesKnown && !referenced.has(id);
            if (isDirty(manifest) && !(unnamed && isOpenOnlyManifest(manifest))) {
                unsaved.push(id);
            }
        } finally {
            release();
        }
    }
    for (const { path, error } of unreadable) {
        BrowserLogger.warn(RECOVERY_LOG_SECTION, 'Kept recovery data that cannot be read', { path, error });
    }
    return {
        unsaved: [...unsaved, ...unreadable.flatMap((entry) => entry.directory ?? [])],
        held,
    };
}

/**
 * Startup document recovery pass: runs destructive collection and handle/group reconciliation when
 * Recent storage is readable, or read-only unsaved-draft discovery when Recent storage is unavailable.
 */
export async function collectOrInspectBrowserDocuments(
    durable: IDocumentStore,
    heldLocks: ReadonlySet<string>,
    documentLockName: (id: string) => string,
    readRecentFiles?: () => IRecentFile[] | null,
) {
    const roots = await readBrowserRecentSourceRoots(durable, heldLocks, readRecentFiles);
    if (!roots.allReadable) {
        return discoverUnsavedDocumentsReadOnly(durable, documentLockName);
    }
    const { unsaved, held, unreadable } = await collectDocuments(durable, (id) =>
        isManagedPdfId(id) || roots.collectionProtectedIds.has(id) ? Promise.resolve(null) : holdBrowserLock(documentLockName(id)),
    );
    for (const { path, error } of unreadable) {
        BrowserLogger.warn(RECOVERY_LOG_SECTION, 'Kept recovery data that cannot be read', { path, error });
    }
    try {
        await collectBrowserRetentionResources(durable, roots, unreadable, documentLockName, readRecentFiles);
    } catch (error) {
        BrowserLogger.warn(RECOVERY_LOG_SECTION, 'Failed to clean up unused browser retention resources', { error });
    }
    return {
        unsaved: [...unsaved, ...unreadable.flatMap((entry) => entry.directory ?? [])],
        held: held.filter((id) => !isManagedPdfId(id) && !roots.recentIds.has(id)),
    };
}

/** Conditional deletion when a DjVu source record is explicitly removed from the store. */
export async function forgetBrowserDjvuComponentGroupForRef(ref: string) {
    const id = tryBrowserDocumentRefId(ref);
    if (id !== null) {
        await forgetDjvuGroupIds([id]);
    }
}

// When the last local reader releases a DjVu component group, re-check retention after the shared Web Lock releases.
onBrowserDjvuLastReaderReleased((id, lockReleased) => {
    void lockReleased
        .catch(() => undefined)
        .then(() => forgetDjvuGroupIds([id]))
        .catch(() => undefined);
});
