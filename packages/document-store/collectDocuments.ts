import type { IDocumentStore } from './documentDirectory';
import { decodeManifest, DOCUMENTS_DIR, type IManifest, isDirty, isOpenOnlyManifest, MANIFEST_NAME, STORE_ID_PATTERN } from './manifest';
import type { IStorePort } from './storePort';
import { checkpointWindowId, type IUnreadableEntry, readWorkspaceCheckpoints, WORKSPACES_DIR } from './workspaceCheckpoint';

/**
 * Removes the document directories nothing needs and returns the unsaved ones no window holds, for the recovery
 * offer. `hold` takes a directory, or answers `null` when a window has it; each directory is decided and removed
 * while held, so collection never races a window opening it. A directory `hold` refused is returned in `held`: it
 * was not inspected, so it may be unsaved. Removed: a directory without a manifest (an aborted creation), a clean
 * one no workspace checkpoint names, and an unsaved one no checkpoint names that holds only what an open made. Every
 * other unsaved directory is kept, named or not. What cannot be read is kept and returned in `unreadable`, for the
 * host to report: an unreadable manifest keeps its directory, and an unreadable checkpoint keeps every directory it
 * might name. Temporary files of checkpoint writes that crashed are removed.
 */
export const SIGNED_ORIGINALS_DIR = 'signed-originals';
export const SIGNED_ORIGINAL_FILE_PATTERN = /^([a-zA-Z0-9_-]+)\.json$/u;

/**
 * Reads a document directory's manifest without listing the directory on the happy path.
 * Returns `undefined` when `manifest.json` does not exist (aborted creation), or `null`
 * after recording an unreadable entry when it exists or cannot be confirmed absent.
 */
export async function readDirectoryManifest(
    port: IStorePort,
    id: string,
    unreadable: IUnreadableEntry[],
): Promise<IManifest | undefined | null> {
    const dir = `${DOCUMENTS_DIR}/${id}`;
    const path = `${dir}/${MANIFEST_NAME}`;
    try {
        return decodeManifest(await port.read(path));
    } catch (error: unknown) {
        const listed = await port.list(dir).catch(() => null);
        if (listed !== null && !listed.includes(MANIFEST_NAME)) {
            return undefined;
        }
        unreadable.push({ path, directory: id, error });
        return null;
    }
}

export async function collectDocuments(store: IDocumentStore, hold: (id: string) => Promise<(() => void) | null>) {
    const { port } = store;
    const workspaceEntries = await port.list(WORKSPACES_DIR);
    let removedStaleWorkspaceEntry = false;
    for (const name of workspaceEntries) {
        // A temporary file another window still has open refuses removal; it is that window's to finish.
        if (checkpointWindowId(name) === null) {
            await port.remove(`${WORKSPACES_DIR}/${name}`).catch(() => undefined);
            removedStaleWorkspaceEntry = true;
        }
    }
    const unreadable: IUnreadableEntry[] = [];
    const checkpoints = [
        ...(await readWorkspaceCheckpoints(port, unreadable, removedStaleWorkspaceEntry ? undefined : workspaceEntries)).values(),
    ];
    const referenced = new Set(
        checkpoints.flatMap((checkpoint) => (checkpoint ? Object.values(checkpoint.tabs).map((tab) => tab.directory) : [])),
    );
    const referencesKnown = checkpoints.every((checkpoint) => checkpoint !== null);
    // Listed before the documents: a guard written after this belongs to a directory this pass may not have listed.
    const signedOriginals = await port.list(SIGNED_ORIGINALS_DIR);
    const removed: string[] = [];
    const unsaved: string[] = [];
    const held: string[] = [];
    const surviving = new Set<string>();
    for (const id of await port.list(DOCUMENTS_DIR)) {
        if (!STORE_ID_PATTERN.test(id)) {
            continue;
        }
        const release = await hold(id);
        if (!release) {
            held.push(id);
            surviving.add(id);
            continue;
        }
        try {
            const dir = `${DOCUMENTS_DIR}/${id}`;
            const manifest = await readDirectoryManifest(port, id, unreadable);
            if (manifest === null) {
                surviving.add(id);
                continue;
            }
            const unnamed = referencesKnown && !referenced.has(id);
            if (manifest && isDirty(manifest) && !(unnamed && isOpenOnlyManifest(manifest))) {
                unsaved.push(id);
                surviving.add(id);
            } else if (manifest?.unsettled !== undefined || manifest?.pendingPublish !== undefined) {
                // The discarded work is not an offer, but its publication journal is still needed.
                surviving.add(id);
            } else if (!manifest || unnamed) {
                await port.remove(dir);
                removed.push(id);
            } else {
                surviving.add(id);
            }
        } finally {
            release();
        }
    }
    for (const name of signedOriginals) {
        const match = SIGNED_ORIGINAL_FILE_PATTERN.exec(name);
        if (!match || !STORE_ID_PATTERN.test(match[1]!) || !surviving.has(match[1]!)) {
            await port.remove(`${SIGNED_ORIGINALS_DIR}/${name}`).catch(() => undefined);
        }
    }
    return { removed, unsaved, held, unreadable };
}
