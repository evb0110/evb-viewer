import { isEqual } from 'es-toolkit/predicate';
import { guardAsync } from '@app/utils/asyncGuard';
import type { IWorkspaceShellState } from '@app/modules/workspace-shell/composables/useWorkspaceShellState';
import type { IWorkspaceDocumentView } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { getDocumentMenuCapability } from '@app/utils/platformDocuments';
import type { IApplicationMenuDocumentState } from '@contracts/electronApiDocuments';
import type { Ref } from 'vue';
import type { ITabContextAvailability } from '@app/types/tabContextMenu';

interface IUseMenuSyncDeps {
    activeDocumentView: Readonly<Ref<IWorkspaceDocumentView | null>>;
    activePaneId: Readonly<Ref<string | null>>;
    assistantPanelEnabled: Readonly<Ref<boolean>>;
    shellState: IWorkspaceShellState;
    tabContextAvailabilityByPane: Readonly<Ref<Record<string, ITabContextAvailability>>>;
    canMaximizePane?: Readonly<Ref<boolean>>;
    isPaneMaximized?: Readonly<Ref<boolean>>;
    penTabletMode?: Readonly<Ref<boolean>>;
}

function sendMenuUpdate(update: Promise<void>, message: string) {
    guardAsync(update, { category: 'background-diagnostic', scope: 'menu-sync', message });
}

/**
 * Reports the active document's menu state and the tab count to the
 * application menu. Each is sent only when one of its own fields changes, so
 * reading (paging, zooming) sends nothing until it moves a menu item.
 */
export const useMenuSync = (deps: IUseMenuSyncDeps) => {
    const { shellState } = deps;
    const menuDocumentState = computed<IApplicationMenuDocumentState>((previous) => {
        const toolbar = deps.activeDocumentView.value?.toolbarSnapshot.value;
        const capabilities = toolbar?.viewerCapabilities;
        const availability = deps.activePaneId.value ? deps.tabContextAvailabilityByPane.value[deps.activePaneId.value] : undefined;
        const hasDocument = shellState.hasDocument.value;
        const documentInteractive = shellState.activeWorkspaceInteractive.value;
        const isAnySaving = toolbar?.isAnySaving === true;
        const isHistoryBusy = toolbar?.isHistoryBusy === true;
        // A job that owns the document (OCR, DjVu conversion, a long export) disables what the toolbar disables.
        const isDocumentBusy = !documentInteractive || isAnySaving || isHistoryBusy || toolbar?.isMutationLocked === true;
        const supportsPdfMutation = capabilities?.pdfMutationActions === true;
        const next: IApplicationMenuDocumentState = {
            hasDocument,
            interactive: documentInteractive,
            canSave: shellState.activeWorkspaceCanSave.value && !isDocumentBusy,
            supportsSaveAs: capabilities?.saveAs === true,
            canSaveAs: shellState.activeWorkspaceCanSaveAs.value && !isDocumentBusy,
            supportsRepairSave: capabilities?.repairSave === true,
            canRepairSave: shellState.activeWorkspaceCanRepairSave.value && !isDocumentBusy,
            supportsOptimizePdf: capabilities?.optimizePdf === true,
            canOptimizePdf: shellState.activeWorkspaceCanOptimizePdf.value && !isDocumentBusy,
            supportsPrint: capabilities?.print === true,
            canPrint: shellState.activeWorkspaceCanPrint.value && !isDocumentBusy && toolbar?.isPreparingPrint !== true,
            supportsExportDocx: capabilities?.pdfDocument === true,
            canExportDocx: (!isDocumentBusy && toolbar?.canExportDocx === true) || toolbar?.isExportingDocx === true,
            isExportingDocx: toolbar?.isExportingDocx === true,
            supportsRasterExport: hasDocument,
            canExportRaster: !isDocumentBusy,
            canUndo: !isDocumentBusy && toolbar?.canUndo === true,
            canRedo: !isDocumentBusy && toolbar?.canRedo === true,
            canNavigateBack: documentInteractive && toolbar?.canNavigateBack === true,
            canNavigateForward: documentInteractive && toolbar?.canNavigateForward === true,
            supportsPdfMutation,
            canMutatePages: supportsPdfMutation && !isDocumentBusy && toolbar?.isPageOperationInProgress !== true,
            selectedPageCount: toolbar?.selectedPageCount ?? 0,
            totalPages: toolbar?.totalPages ?? 0,
            canOpenOcr: toolbar?.ocrTriggerDisabled === false,
            canOpenScanCleanup: toolbar?.scanCleanupDisabled === false,
            supportsTextReview: capabilities?.pdfDocument === true && !toolbar?.isDjvuMode,
            showTextReview: toolbar?.showTextReview === true,
            supportsContinuousScroll: capabilities?.continuousScroll === true,
            canContinuousScroll: documentInteractive && capabilities?.continuousScroll === true,
            continuousScroll: toolbar?.continuousScroll ?? false,
            supportsViewMode: capabilities?.viewMode === true,
            viewMode: toolbar?.viewMode ?? 'single',
            supportsViewRotation: capabilities?.viewRotation === true,
            viewRotation: toolbar?.viewRotation ?? 0,
            isActualSizeActive: toolbar?.zoomMode === 'custom' && Math.abs(toolbar.effectiveZoom - 1) < 0.0001,
            isFitWidthActive: toolbar?.isFitWidthActive ?? false,
            isFitHeightActive: toolbar?.isFitHeightActive ?? false,
            canToggleAssistant: documentInteractive && deps.assistantPanelEnabled.value,
            canCreatePane: availability?.splitEmpty.right === true || availability?.splitEmpty.down === true,
            canMaximizePane: deps.canMaximizePane?.value === true || deps.isPaneMaximized?.value === true,
            isPaneMaximized: deps.isPaneMaximized?.value === true,
            penTabletMode: deps.penTabletMode?.value === true,
            canCloseTab: availability?.canClose === true,
            canTransferActiveTab: availability?.canMoveToWindow === true,
        };
        // Keeping the previous value stops the update here: the watcher below
        // runs only when a field the menu shows has changed.
        return previous && isEqual(previous, next) ? previous : next;
    });

    watch(
        shellState.tabCount,
        (tabCount) => sendMenuUpdate(getDocumentMenuCapability().setMenuTabCount(tabCount), 'Failed to sync menu tab count'),
        { immediate: true },
    );
    watch(
        menuDocumentState,
        (state) => sendMenuUpdate(getDocumentMenuCapability().setMenuDocumentState(state), 'Failed to sync menu document state'),
        { immediate: true },
    );
};
