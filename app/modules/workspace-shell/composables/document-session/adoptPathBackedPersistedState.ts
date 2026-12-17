import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import type { IDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import type { TDocumentRef } from '@contracts/documentRef';
import { isPathPdfSource } from '@app/modules/pdf-viewer/public/documentSession';

export function hasPathBackedSource(state: IDocumentSessionState, path: TDocumentRef) {
    return [state.pdfSrc.value, state.pdfReloadSrc.value].some((source) => isPathPdfSource(source) && source.path === path);
}

async function readPersistedSource(path: TDocumentRef) {
    const documentFiles = getDocumentFilesCapability();
    for (let attempt = 0; attempt < 2; attempt += 1) {
        const before = await documentFiles.getDocumentRevision(path);
        const { size } = await documentFiles.statFile(path);
        const revisionInfo = await documentFiles.getDocumentRevision(path);
        if (before.token === revisionInfo.token) {
            return {
                source: { kind: 'path' as const, path, size, revision: revisionInfo.token },
                revisionInfo,
            };
        }
    }
    throw new Error('Working-copy revision changed while adopting the saved path');
}

export async function adoptStablePathBackedPersistedState(state: IDocumentSessionState, path: TDocumentRef, preserveLoadedSource: boolean) {
    const { source, revisionInfo } = await readPersistedSource(path);
    if (!state.isActiveWorkingCopy(path)) {
        return false;
    }

    // Each open path reader captures its revision. Mutating the descriptor cannot
    // retarget it, even when the new bytes occupy exactly the same length.
    const loaded = state.pdfSrc.value;
    const sameLoadedPath = isPathPdfSource(loaded) && loaded.path === path;
    const unchanged = sameLoadedPath && loaded.size === source.size && loaded.revision === source.revision;
    state.documentRevisionInfo.value = revisionInfo;
    state.pdfData.value = null;
    if (preserveLoadedSource && (unchanged || loaded instanceof Blob)) {
        state.pdfReloadSrc.value = source;
        return {};
    }
    return {
        adoption: state.publishPdfSource(source, preserveLoadedSource && sameLoadedPath ? 'adopt-preserved' : 'adopt').finished,
    };
}
