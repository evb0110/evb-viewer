import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { Ref } from 'vue';
import type {
    IWorkspaceSaveBaseline,
    IWorkspaceSaveDirtyState,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionSupport';

export interface IWorkspaceSaveStateDependencies {
    pdf?: { viewer: Readonly<Ref<{ getAnnotationDirtyEntityCount?: (() => number) | undefined } | null>> };
    annotations: {
        dirty: Ref<boolean>;
        getDirtyEntityCount?: () => number;
        hasChanges: () => boolean;
        hasPendingDeletes?: () => boolean;
        getSaveStateToken?: () => unknown;
    };
    metadata: {
        pageLabelsDirty: Ref<boolean>;
        bookmarksDirty: Ref<boolean>;
        openingPageDirty?: Ref<boolean>;
        getPageLabelsSaveStateToken?: () => unknown;
        getBookmarksSaveStateToken?: () => unknown;
        getOpeningPageSaveStateToken?: () => unknown;
        pageLabelRanges?: Ref<IPdfPageLabelRange[]>;
        bookmarkItems?: Ref<IPdfBookmarkEntry[]>;
        openingPage?: Ref<number | null>;
    };
    shapes: { hasChanges: () => boolean };
}

export function collectDirtyState(deps: IWorkspaceSaveStateDependencies): IWorkspaceSaveDirtyState {
    const dirtyEntityCount = deps.annotations.getDirtyEntityCount?.() ?? deps.pdf?.viewer.value?.getAnnotationDirtyEntityCount?.() ?? 0;
    return {
        annotationDirty: deps.annotations.dirty.value || dirtyEntityCount > 0,
        annotationChanges: deps.annotations.hasChanges(),
        bookmarks: deps.metadata.bookmarksDirty.value,
        pageLabels: deps.metadata.pageLabelsDirty.value,
        openingPage: deps.metadata.openingPageDirty?.value ?? false,
        pendingDeletes: deps.annotations.hasPendingDeletes?.() ?? false,
        shapes: deps.shapes.hasChanges(),
    };
}

export function captureBaseline(deps: IWorkspaceSaveStateDependencies): IWorkspaceSaveBaseline {
    return {
        annotations: deps.annotations.getSaveStateToken?.(),
        pageLabels: deps.metadata.getPageLabelsSaveStateToken?.(),
        bookmarks: deps.metadata.getBookmarksSaveStateToken?.(),
        openingPage: deps.metadata.getOpeningPageSaveStateToken?.(),
        writtenPageLabelRanges: deps.metadata.pageLabelRanges?.value,
        writtenBookmarkItems: deps.metadata.bookmarkItems?.value,
        ...(deps.metadata.openingPage ? { writtenOpeningPage: deps.metadata.openingPage.value } : {}),
    };
}

export function resolveOperationKind(request: { kind: string }) {
    if (request.kind === 'save-as') {
        return 'save-as' as const;
    }
    if (request.kind === 'repair') {
        return 'repair-save' as const;
    }
    if (request.kind === 'optimize' || request.kind === 'optimize-copy') {
        return 'optimize-pdf' as const;
    }
    return 'save' as const;
}

export function isSaveAsRequest(request: { kind: string }) {
    return request.kind === 'save-as' || request.kind === 'optimize-copy';
}
