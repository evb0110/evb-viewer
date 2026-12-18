import { decodeJson, decodeManifest, DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/documentDirectory';
import type { IDocumentStore } from '@document-store/documentDirectory';
import {
    browserDocumentRefId,
    createBrowserDocumentRef,
    getBrowserDocumentFileName,
    managedPdfSource,
} from '@app/platform/browser/browserDocumentRefs';
import { browserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { destinationFileName, handleKeyOf } from '@app/platform/browser/browserPublication';
import {
    readPersistedBrowserProtectedSignedOriginal,
    restoreBrowserProtectedSignedOriginal,
} from '@app/platform/browser/browserSignedOriginalProtection';
import type { TDocumentRef } from '@contracts/documentRef';
import { createTabId } from '@contracts/windowTabs';
import {
    createBlankWorkspaceCheckpointTab,
    decodeWorkspaceAnnotationRecovery,
    decodeWorkspaceTabDrafts,
    type IWorkspaceCheckpointTab,
} from '@contracts/workspaceCheckpoint';
import { isRecord } from '@contracts/runtimeGuards';
import { BrowserLogger } from '@app/utils/browserLogger';

const LOG_SECTION = 'workspace-recovery';
export const isAbsent = (error: unknown) => isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError');

export function browserRecoveryDirectoryOf(ref: string | null) {
    try {
        return ref ? browserDocumentRefId(ref) : null;
    } catch {
        return null;
    }
}

/**
 * The tab an unsaved directory its window's checkpoint names, but whose layout never showed, comes back in, named
 * after its destination, else the name it was created under, with the working reference its drafts were captured
 * with so they replay. One whose manifest cannot be read comes back as a notice that its work was not found.
 */
export async function buildOrphanBrowserRecoveryTab(
    durable: IDocumentStore | null,
    id: string,
    paneId: IWorkspaceCheckpointTab['paneId'],
): Promise<IWorkspaceCheckpointTab | null> {
    const path = `${DOCUMENTS_DIR}/${id}/${MANIFEST_NAME}`;
    const manifest =
        durable &&
        (await durable.port
            .read(path)
            .then(decodeManifest)
            .catch((error: unknown) => {
                if (isAbsent(error)) {
                    return null;
                }
                BrowserLogger.warn(LOG_SECTION, 'Unsaved work no workspace shows cannot be read', { path, error });
                return undefined;
            }));
    const base = createBlankWorkspaceCheckpointTab(createTabId(), paneId);
    if (manifest === undefined) {
        return { ...base, fileName: 'Recovered document.pdf', workingCopyLost: true };
    }
    if (!durable || manifest?.ext !== 'pdf') {
        return null;
    }
    const draftsRef =
        manifest.drafts === undefined
            ? null
            : await durable.port
                  .read(`${DOCUMENTS_DIR}/${id}/${manifest.drafts}`)
                  .then((bytes) => {
                      const drafts = decodeWorkspaceAnnotationRecovery(decodeJson(bytes));
                      return drafts.success && browserRecoveryDirectoryOf(drafts.output.workingCopyRef) === id
                          ? drafts.output.workingCopyRef
                          : null;
                  })
                  .catch(() => null);
    const destination = manifest.destination ?? null;
    const managed = managedPdfSource(destination);
    const writableExternal = getExternalDocuments()?.isWritableDestination?.(destination) === true;
    const key = handleKeyOf(destination);
    const stored = key === null ? undefined : await fileHandleStore.get(key).catch(() => undefined);
    const protectedOriginal = await readPersistedBrowserProtectedSignedOriginal(id, durable.port);
    const fileName =
        stored?.name ??
        destinationFileName(destination) ??
        (draftsRef && getBrowserDocumentFileName(draftsRef)) ??
        manifest.name ??
        'Recovered document.pdf';
    const workingCopyRef = draftsRef ?? createBrowserDocumentRef(fileName, id);
    return {
        ...base,
        fileName,
        sourceRef: stored ? createBrowserDocumentRef(stored.name, key!) : (protectedOriginal?.sourceRef ?? managed ?? workingCopyRef),
        workingCopyRef,
        requiresSaveAsOnFirstSave: (key === null && !managed && !writableExternal) || protectedOriginal !== null,
        isDirty: true,
    };
}

/** Opens a tab's unsaved directory here, re-arms any persisted signed-original guard, and puts its drafts back on the tab. */
export async function restoreUnsavedBrowserRecoveryTab(
    { annotationRecovery: _, annotationRecoveryInvalid: _i, ...tab }: IWorkspaceCheckpointTab,
    ref: TDocumentRef,
    durable: IDocumentStore | null,
): Promise<IWorkspaceCheckpointTab> {
    browserDocumentStore.nameSource(ref, tab.sourceRef ?? ref);
    const doc = await browserDocumentStore.documentOf(ref);
    if (!doc) {
        return { ...tab, workingCopyLost: true };
    }
    const protectedSignedOriginal = await restoreBrowserProtectedSignedOriginal(ref, doc.id, tab, durable?.port ?? null);
    return {
        ...tab,
        ...(protectedSignedOriginal ? { requiresSaveAsOnFirstSave: true } : {}),
        isDirty: true,
        ...decodeWorkspaceTabDrafts(doc.state().drafts, (issue) =>
            BrowserLogger.warn(LOG_SECTION, 'Ignored malformed drafts', { directory: doc.id, ref, issue }),
        ),
    };
}
