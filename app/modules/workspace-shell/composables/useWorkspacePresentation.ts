import { whenever } from '@vueuse/core';
import type { TSharePdfState } from '@app/types/workspaceExpose';
import { resolveVisiblePageLabelsDuringMetadataRefresh } from '@app/modules/pdf-viewer/public/viewerState';
import { isDocumentOpenEmptySurfaceTransition } from '@app/modules/document-viewer/public/openSurface';
import type { TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import type { TDocumentContext } from '@app/modules/workspace-shell/documentContext';
import type { TDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';
import { emitAutomationEvent } from '@app/modules/workspace-shell/automation/automationReadinessEvents';
import { useDocumentOpenVisualSettle } from '@app/modules/workspace-shell/composables/useDocumentOpenVisualSettle';
import { useDocumentWorkspaceRestoreState } from '@app/modules/workspace-shell/composables/useDocumentWorkspaceRestoreState';
import { useScopedConditionWait } from '@app/modules/workspace-shell/composables/useScopedConditionWait';
import { useWorkspaceRestoreTracker } from '@app/modules/workspace-shell/composables/useWorkspaceRestoreTracker';
import { useWorkspaceSidebarOpenGeneration } from '@app/modules/workspace-shell/composables/useWorkspaceSidebarOpenGeneration';
import { dispatchStartupOpenVisualReady } from '@app/modules/workspace-shell/composables/useWorkspaceStartupReadiness';

/**
 * What the workspace shows while a document opens, restores or converts:
 * which surface is visible, which controls are live, and when the open has
 * settled for the tab controller and automation.
 */
export const useWorkspacePresentation = (document: TDocumentContext, viewContext: TDocumentViewContext) => {
    const { file, save, history, isOpeningDocument } = document;
    const { tabId, openSurface, view, search } = viewContext;
    const { isExternallyRestoring } = useDocumentWorkspaceRestoreState({
        tabId,
        workspaceRestoreTracker: useWorkspaceRestoreTracker(),
        initFromStorage: file.initFromStorage,
        cleanupSidebarResizeListeners: search.cleanupSidebarResizeListeners,
    });

    const capabilities = document.viewerCapabilities;
    const driverView = computed(() => document.driver.activeDocumentDriver.value?.view);
    const showsPdfSidebar = computed(() => driverView.value?.showPdfSidebar === true);
    const showsDjvuSource = computed(() => driverView.value?.showDjvuSource === true);
    const isDjvuOpening = computed(() => Boolean(file.djvuOpeningPath.value) && !showsDjvuSource.value);
    const isRestoring = isExternallyRestoring;
    const isOpeningForToolbar = computed(() => isOpeningDocument.value || isDjvuOpening.value || isRestoring.value);
    // Reading controls wait only for an open, a conversion or a tab move. A
    // running OCR or export locks commits alone, through `isMutationLocked`.
    const toolbarDocumentBusy = computed(
        () => document.isMoving.value || file.conversionState.value.isConverting || isOpeningForToolbar.value,
    );
    const toolbarHasPdf = computed(
        () => file.hasPdf.value || isOpeningDocument.value || showsDjvuSource.value || isDjvuOpening.value || isRestoring.value,
    );
    // Whether a sidebar may exist at all: the user's persisted preference and
    // the active driver's capability. Which document generation is allowed to
    // present one is decided by `useWorkspaceSidebarOpenGeneration`.
    const sidebarPresentationEnabled = computed(() => view.showSidebar.value && capabilities.value?.sidebar === true);
    const canToggleSidebar = computed(() => toolbarHasPdf.value && capabilities.value?.sidebar === true && !toolbarDocumentBusy.value);

    const { documentOpenSettled, initialDocumentVisualReady } = useDocumentOpenVisualSettle({
        isLoading: view.isLoading,
        pdfError: file.pdfError,
        djvuError: file.djvuError,
        showDjvuSource: showsDjvuSource,
        openSurface,
    });
    const hasOpenError = computed(() => Boolean(file.pdfError.value) || Boolean(file.djvuError.value));
    const { toolbarShowSidebarForDisplay } = useWorkspaceSidebarOpenGeneration({
        sidebarPresentationEnabled,
        isOpeningDocumentForToolbar: isOpeningForToolbar,
        initialDocumentVisualReady,
        hasDocumentOpenError: hasOpenError,
        openSurfaceSnapshot: openSurface.snapshot,
    });

    const isReaderSurface = computed(() => viewContext.scanCleanup.surfaceMode.value === 'reader');
    // Until the first page paints, the document is still opening for every
    // control, even after its source has loaded.
    const initialVisualPending = computed(
        () =>
            isReaderSurface.value &&
            toolbarHasPdf.value &&
            view.isLoading.value &&
            !initialDocumentVisualReady.value &&
            !hasOpenError.value,
    );
    const isOpeningDocumentForDisplay = computed(() => isOpeningForToolbar.value || initialVisualPending.value);
    const toolbarDocumentBusyForDisplay = computed(() => toolbarDocumentBusy.value || initialVisualPending.value);
    // Operations that take a snapshot of the current PDF must wait for edits and OCR.
    const isPdfIdle = computed(
        () =>
            file.hasPdf.value &&
            !toolbarDocumentBusy.value &&
            !document.isMutationLocked.value &&
            !save.isAnySaving.value &&
            !history.isHistoryBusy.value &&
            !initialVisualPending.value,
    );
    const canRepairSave = computed(() => isPdfIdle.value && capabilities.value?.repairSave === true);
    const canOptimizePdf = computed(
        () => isPdfIdle.value && capabilities.value?.optimizePdf === true && typeof file.optimizeWorkingCopyAsCopy === 'function',
    );
    const documentMetadataReady = computed(() => toolbarHasPdf.value && view.totalPages.value > 0 && !isOpeningDocumentForDisplay.value);
    const sharePdfState = computed<TSharePdfState | undefined>(() => {
        if (!capabilities.value?.pdfDocument || file.isDjvuMode.value || !save.sharePdfAvailable.value || hasOpenError.value) {
            return undefined;
        }
        if (save.isSharingPdf.value) {
            return 'sharing';
        }
        return isPdfIdle.value && documentMetadataReady.value && !viewContext.pageOps.isPageOperationInProgress.value
            ? 'ready'
            : 'disabled';
    });
    const { pageLabelState } = document.metadata;
    const toolbarPageLabels = computed<TDocumentPageLabelLookup>(() => {
        if (!documentMetadataReady.value) {
            return null;
        }
        // The label state resets its model for another document, so a model
        // of the right size stays valid while a new revision's labels reread.
        const model = pageLabelState.pageLabelModel.value;
        return model?.totalPages === view.totalPages.value
            ? model
            : resolveVisiblePageLabelsDuringMetadataRefresh({
                  pageLabels: pageLabelState.pageLabels.value,
                  pageLabelsResolved: pageLabelState.pageLabelsResolved.value,
                  isSaving: save.isAnySaving.value,
                  totalPages: view.totalPages.value,
              });
    });
    const toolbarControlsDisabled = computed(() => !documentMetadataReady.value || toolbarDocumentBusyForDisplay.value);
    const ocrActionDisabled = computed(
        () => toolbarControlsDisabled.value || save.isAnySaving.value || history.isHistoryBusy.value || document.isMutationLocked.value,
    );

    const showDjvuConversionUi = computed(
        () =>
            capabilities.value?.conversionBanner === true ||
            capabilities.value?.conversionDialog === true ||
            document.pendingDjvuDocumentOpen.value ||
            Boolean(file.djvuOpeningPath.value) ||
            file.conversionState.value.isConverting,
    );
    // Reserve the banner's space before the first page settles, avoiding a late viewport resize.
    const djvuBannerState = computed(() => {
        if (!showDjvuConversionUi.value || !showsDjvuSource.value || !file.djvuShowBanner.value) {
            return 'absent';
        }
        return openSurface.snapshot.value.phase === 'ready' && initialDocumentVisualReady.value ? 'ready' : 'pending';
    });
    // The document chassis stays laid out while Start covers it, so an open
    // presents its first frame at the final geometry.
    const showWorkspaceViewerDocument = computed(
        () =>
            (capabilities.value?.closeableDocument === true && (showsPdfSidebar.value || showsDjvuSource.value)) ||
            isDocumentOpenEmptySurfaceTransition(openSurface.snapshot.value),
    );

    const { waitForCondition } = useScopedConditionWait();
    const documentOpenIdle = computed(
        () => !isOpeningDocument.value && (documentOpenSettled.value || !toolbarHasPdf.value || !isReaderSurface.value),
    );
    /** Resolves once no open is in flight and any document shows its first page. */
    async function waitForDocumentOpenSettled() {
        await waitForCondition(() => documentOpenIdle.value);
    }
    /** Tells automation that an open this view ran finished with its document. */
    function reportDocumentOpened() {
        const path = file.originalPath.value ?? file.workingCopyPath.value;
        if (path) {
            emitAutomationEvent('document-opened', {
                currentPage: view.currentPage.value,
                path,
                tabId,
                totalPages: view.totalPages.value,
            });
        }
    }
    whenever(hasOpenError, () => {
        dispatchStartupOpenVisualReady('document-error', true);
    });

    return {
        toolbarHasPdf,
        canToggleSidebar,
        toolbarShowSidebarForDisplay,
        documentOpenSettled,
        initialDocumentVisualReady,
        isOpeningDocumentForDisplay,
        toolbarDocumentBusyForDisplay,
        canRepairSave,
        canOptimizePdf,
        sharePdfState,
        documentMetadataReady,
        toolbarPageLabels,
        toolbarControlsDisabled,
        ocrActionDisabled,
        // A running or applying OCR can always be opened to see its progress or cancel it.
        ocrTriggerDisabled: computed(() => ocrActionDisabled.value && !document.ocr.isActive.value),
        scanCleanupDisabled: computed(() => ocrActionDisabled.value || !file.workingCopyPath.value),
        showDjvuConversionUi,
        djvuBannerState,
        showWorkspaceViewerDocument,
        waitForDocumentOpenSettled,
        reportDocumentOpened,
    };
};
