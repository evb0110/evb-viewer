import type { Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TPaneDirection } from '@contracts/editorPanes';
import { getDocumentWindowCapability } from '@app/utils/platformDocuments';

interface IUseNewWhiteboardDeps {
    /** Whether the active tab shows a document, which the whiteboard then opens beside. */
    hasActiveDocument: Readonly<Ref<boolean>>;
    canOpenNewPane: (direction: TPaneDirection) => boolean;
    openNewPane: (direction: TPaneDirection) => Promise<void> | void;
    openPathInAppropriateTab: (path: TDocumentRef) => Promise<boolean>;
}

/**
 * New Whiteboard: a blank PDF, opened in a new pane to the right of the
 * document being read, or in the current tab when it holds none. Its view arms
 * the draw tool, and its tab saves on close without asking.
 */
export function useNewWhiteboard(deps: IUseNewWhiteboardDeps) {
    async function openNewWhiteboard() {
        const whiteboard = await getDocumentWindowCapability().createWhiteboard();
        if (deps.hasActiveDocument.value && deps.canOpenNewPane('right')) {
            await deps.openNewPane('right');
        }
        return deps.openPathInAppropriateTab(whiteboard);
    }

    return { openNewWhiteboard };
}
