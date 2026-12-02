<template>
    <WorkspaceShell :aria-busy="documentContext.isMoving.value">
        <div
            class="workspace-transfer-content"
            :inert="documentContext.isMoving.value"
        >
            <WorkspaceToolbarHost
                :is-active="isActive && surfaceMode === 'reader'"
                :can-teleport="canTeleportToolbar"
            >
                <WorkspacePdfToolbarView
                    :snapshot="workspaceToolbarSnapshot"
                    :has-pdf="presentation.toolbarHasPdf.value"
                    :can-toggle-sidebar="presentation.canToggleSidebar.value"
                    :can-use-ocr="canUseOcr"
                    :is-fullscreen="isFullscreen"
                    :fullscreen-supported="fullscreenSupported"
                    :is-opening-document="presentation.isOpeningDocumentForDisplay.value"
                    :document-busy="presentation.toolbarDocumentBusyForDisplay.value"
                    :controls-disabled="presentation.toolbarControlsDisabled.value"
                    :page-dropdown-total-pages="presentation.documentMetadataReady.value ? totalPages : 0"
                    :page-labels="presentation.toolbarPageLabels.value"
                    :navigation-ticket="documentOpenSurface.navigationTicket.value"
                    :physical-page="physicalToolbarPage"
                    :ocr="documentContext.ocr"
                    :ocr-working-copy-path="file.workingCopyPath.value"
                    :ocr-external-error="docxExportError"
                    :ocr-is-exporting-docx="isExportingDocx"
                    :ocr-popup-open="ocrPopupOpen"
                    :zoom-dropdown-open="zoomDropdownOpen"
                    :page-dropdown-open="pageDropdownOpen"
                    @update:ocr-popup-open="handleDropdownOpen('ocr', $event)"
                    @update:zoom-dropdown-open="handleDropdownOpen('zoom', $event)"
                    @update:page-dropdown-open="handleDropdownOpen('page', $event)"
                    @update:zoom="handleZoomUpdate"
                    @update:view-mode="handleViewModeUpdate"
                    @open-file="fileOps.handleOpenFileFromUi"
                    @open-settings="emit('open-settings')"
                    @open-scan-cleanup="scanCleanup.openScanCleanup"
                    @save="runToolbarAction(handleSaveWithAutomationEvent)"
                    @save-as="runToolbarAction(handleSaveAs)"
                    @print="print.handlePrint"
                    @print-current-page="print.handlePrintCurrentPage"
                    @export-docx="runToolbarAction(handleExportDocx)"
                    @ocr-export-docx="handleExportDocx"
                    @ocr-cancel-docx-export="cancelDocxExportDirect"
                    @undo="runToolbarAction(history.handleUndo)"
                    @redo="runToolbarAction(history.handleRedo)"
                    @navigate-back="runToolbarAction(workspaceExpose.handleNavigateBack)"
                    @navigate-forward="runToolbarAction(workspaceExpose.handleNavigateForward)"
                    @toggle-sidebar="runToolbarAction(workspaceExpose.handleToggleSidebar)"
                    @fit-width="runToolbarAction(workspaceExpose.handleFitWidth)"
                    @fit-height="runToolbarAction(workspaceExpose.handleFitHeight)"
                    @toggle-continuous-scroll="runToolbarAction(workspaceExpose.handleToggleContinuousScroll)"
                    @enable-drag="runToolbarAction(workspaceExpose.handleEnableDragMode)"
                    @disable-drag="runToolbarAction(workspaceExpose.handleDisableDragMode)"
                    @capture-region="runToolbarAction(handleCaptureRegion)"
                    @crop="runToolbarAction(handleCropAction)"
                    @quick-note="runToolbarAction(handleQuickNoteAction)"
                    @toggle-fullscreen="emit('toggle-fullscreen')"
                    @go-to-page="navigation.handleGoToPage"
                />
            </WorkspaceToolbarHost>
            <WorkspaceSidebarHost
                v-show="surfaceMode === 'reader' || !scanCleanup.workspaceMounted.value"
                :show-sidebar="presentation.toolbarShowSidebarForDisplay.value"
                :sidebar-wrapper-style="sidebarWrapperStyle"
                :sidebar-content-width="search.sidebarContentWidth.value"
                :sidebar-max-width="search.sidebarMaxWidth.value"
                :is-resizing-sidebar="isPointerResizingSidebar"
                :resize-aria-label="t('sidebar.resize')"
                @resize-start="startSidebarResize"
                @resize-by="search.resizeSidebarBy"
                @container-resize="setSidebarContainerWidth"
                @slide-start="isSlidingSidebar = true"
                @slide-end="isSlidingSidebar = false"
                @dismiss="showSidebar = false"
            >
                <template #sidebar>
                    <WorkspaceDocumentSidebar
                        :is-open="isSidebarPresented"
                        :is-active="isDocumentSidebarActive"
                        :is-source-resizing="isSourceSidebarResizing"
                        :page-labels="presentation.toolbarPageLabels.value"
                        :document-opening="presentation.isOpeningDocumentForDisplay.value"
                    />
                </template>
                <!-- The document chassis stays laid out while Start covers it, so an
            open presents its first frame at the final geometry. -->
                <div
                    ref="viewerHost"
                    class="workspace-viewer-host"
                    :aria-hidden="!presentation.showWorkspaceViewerDocument.value ? 'true' : undefined"
                    @mousedown.capture="handleViewerMouseSideButton"
                >
                    <WorkspaceDocumentAlerts
                        :visible="surfaceMode === 'reader'"
                        :show-djvu-banner="presentation.showDjvuConversionBanner.value"
                        :djvu-converting="file.conversionState.value.isConverting"
                        @convert="file.openConvertDialog"
                        @dismiss="file.djvuDismissBanner"
                    />
                    <component
                        :is="activeViewerComponent"
                        v-if="mountedDocumentDriver"
                        :ref="bindActiveViewerRef"
                        v-bind="activeViewerProps"
                        v-on="activeViewerListeners"
                    />
                </div>
            </WorkspaceSidebarHost>
            <WorkspaceScanCleanupSurface :can-teleport-toolbar="canTeleportToolbar" />
            <WorkspacePageOpProgressOverlay v-show="surfaceMode === 'reader'" />
            <WorkspaceExportProgressOverlay v-show="surfaceMode === 'reader'" />
            <Teleport
                v-if="isActive && canTeleportStatus"
                to="#editor-global-status-host"
            >
                <PdfStatusBar
                    :file-path="statusBar.statusFilePath.value"
                    :file-size-label="statusBar.statusFileSizeLabel.value"
                    :zoom-label="presentation.statusZoomLabel.value"
                    :materialization-label="statusActivityLabel"
                    :can-show-in-folder="statusBar.statusCanShowInFolder.value"
                    :show-in-folder-tooltip="statusBar.statusShowInFolderTooltip.value"
                    :show-in-folder-aria-label="statusBar.statusShowInFolderAriaLabel.value"
                    :save-dot-class="statusBar.statusSaveDotClass.value"
                    :save-dot-tooltip="statusBar.statusSaveDotTooltip.value"
                    :save-dot-aria-label="statusBar.statusSaveDotAriaLabel.value"
                    :can-save="!documentContext.isMoving.value && statusBar.statusSaveDotCanSave.value"
                    @show-in-folder="statusBar.handleStatusShowInFolderClick"
                    @save="statusBar.handleStatusSaveClick"
                />
            </Teleport>
            <WorkspaceAnnotationOverlays :visible="surfaceMode === 'reader' && !documentContext.isMoving.value" />
            <DjvuConversionOverlay
                v-bind="file.conversionState.value"
                :is-converting="file.conversionState.value.isConverting && isRenderActive"
                :modal="isActive"
                @cancel="file.handleDjvuCancel"
            />
            <WorkspaceSaveDialogHost
                :visible="surfaceMode === 'reader'"
                :show-djvu-conversion-ui="presentation.showDjvuConversionUi.value"
            />
        </div>
        <AppProgressOverlay
            class="workspace-transfer-state"
            :open="documentContext.isMoving.value"
            :title="t('tabs.moving')"
            :value="null"
            :show-indeterminate-bar="false"
        />
    </WorkspaceShell>
</template>

<script setup lang="ts">
import '@app/assets/css/pdfjs-overrides.scss';
import '@app/assets/css/pdf-comment-markers.scss';
import '@app/assets/css/pdf-comment-ui.scss';
import '@app/assets/css/pdf-search-highlights.scss';
import '@app/assets/css/pdf-animations.scss';
import '@app/assets/css/pdf-debug-overlays.scss';
import {PdfStatusBar} from '@app/modules/pdf-viewer/public/component-exports/pdfStatusBar';
import {formatScanCleanupProgress, isScanCleanupRunning, scanCleanupRun} from '@app/modules/scan-cleanup/public/runtime';
import {createWorkspaceExpose} from '@app/modules/workspace-shell/expose/createWorkspaceExpose';
import WorkspaceAnnotationOverlays from '@app/modules/workspace-shell/components/WorkspaceAnnotationOverlays.vue';
import WorkspaceDocumentAlerts from '@app/modules/workspace-shell/components/WorkspaceDocumentAlerts.vue';
import WorkspaceExportProgressOverlay from '@app/modules/workspace-shell/components/WorkspaceExportProgressOverlay.vue';
import WorkspacePageOpProgressOverlay from '@app/modules/workspace-shell/components/WorkspacePageOpProgressOverlay.vue';
import WorkspacePdfToolbarView from '@app/modules/workspace-shell/components/WorkspacePdfToolbarView.vue';
import WorkspaceSaveDialogHost from '@app/modules/workspace-shell/components/WorkspaceSaveDialogHost.vue';
import WorkspaceShell from '@app/modules/workspace-shell/components/layout/WorkspaceShell.vue';
import WorkspaceSidebarHost from '@app/modules/workspace-shell/components/layout/WorkspaceSidebarHost.vue';
import WorkspaceDocumentSidebar from '@app/modules/workspace-shell/components/WorkspaceDocumentSidebar.vue';
import WorkspaceScanCleanupSurface from '@app/modules/workspace-shell/components/WorkspaceScanCleanupSurface.vue';
import WorkspaceToolbarHost from '@app/modules/workspace-shell/components/layout/WorkspaceToolbarHost.vue';
import AppProgressOverlay from '@app/components/AppProgressOverlay.vue';
import {runDetached} from '@app/utils/asyncGuard';
import {isBrowserPlatformActive} from '@app/utils/platform';
import {useDocumentWorkspaceAgent} from '@app/modules/workspace-shell/agent/useDocumentWorkspaceAgent';
import {createDocumentViewContext, documentViewStagedKey} from '@app/modules/workspace-shell/documentViewContext';
import {requirePageNumber} from '@contracts/pageNumbers';
import {useWorkspacePresentation} from '@app/modules/workspace-shell/composables/useWorkspacePresentation';
import {useWorkspaceHostTeleportAvailability} from '@app/modules/workspace-shell/composables/useWorkspaceHostTeleportAvailability';
import {createDefaultWorkspaceViewerCapabilities} from '@app/types/workspaceExpose';
import {createDocumentWorkspaceAutomationHandlers} from '@app/modules/workspace-shell/automation/createDocumentWorkspaceAutomationHandlers';
import {useWorkspaceDocumentLifecycle} from '@app/modules/workspace-shell/composables/useWorkspaceDocumentLifecycle';
import {createTabViewSessionState} from '@app/modules/workspace-shell/tabs/createTabViewSessionState';
import {DjvuConversionOverlay} from '@app/modules/djvu-viewer/public';
import {createDocumentOpenSurfaceSession, documentOpenSurfaceSessionKey} from '@app/modules/document-viewer/public';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TOpenFileResult} from '@contracts/electronApiDocuments';
import type {TPdfViewMode} from '@contracts/shared';
import type {IWorkspaceDocumentController} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
const documentOpenSurface = createDocumentOpenSurfaceSession();
provide(documentOpenSurfaceSessionKey, documentOpenSurface);
const physicalToolbarPage = computed(
    () => documentOpenSurface.viewportSession.value.observedPage ?? documentOpenSurface.viewportSession.value.committedPage ?? 1,
);
const {
    fullscreenSupported,
    isActive,
    isFullscreen,
    isWorkspaceLayoutResizing: isExternalWorkspaceLayoutResizing = false,
    isRenderActive = isActive,
    isTabTransitionBusy,
    documentSession,
    tabId,
} = defineProps<{
    tabId: string;
    isActive: boolean;
    isRenderActive?: boolean | undefined;
    isTabTransitionBusy: boolean;
    isFullscreen: boolean;
    fullscreenSupported: boolean;
    isWorkspaceLayoutResizing?: boolean | undefined;
    documentSession: IWorkspaceDocumentController;
}>();
const emit = defineEmits<{
    'open-in-new-tab': [result: TDocumentRef | TOpenFileResult];
    'request-close-tab': [];
    'open-settings': [];
    'toggle-fullscreen': [];
}>();
const {t} = useTypedI18n();
const {canTeleportStatus, canTeleportToolbar} = useWorkspaceHostTeleportAvailability({
    toolbarHostId: 'editor-global-toolbar-host',
    statusHostId: 'editor-global-status-host',
});
const canUseOcr = useCanUseOcr();
// This mount is one view of the document its DocumentSessionHost holds.
const context = createDocumentViewContext({
    tabId,
    controller: documentSession,
    isActive: computed(() => isActive),
    isShown: computed(() => isActive || isRenderActive),
    openSurface: documentOpenSurface,
    runDocumentOpen: (request, run) => documentLifecycle.runOpen(request, run),
    emitOpenInNewTab: (result) => emit('open-in-new-tab', result),
});
const {document: documentContext, documentView} = context;
const {
    scanCleanup,
    scanCleanup: {surfaceMode},
    view,
    search,
    statusBar,
    navigation,
    navigationHistory,
    handleCaptureRegion,
    fileOps,
    print,
} = context;
const {file, history, save, docxExport} = documentContext;
// A cleanup started from this document keeps running after Done. While the
// reader is shown, the status bar names its step and count beside a spinner,
// so the work is never invisible.
const statusActivityLabel = computed(() => {
    const workingCopyPath = file.workingCopyPath.value;
    const job = scanCleanupRun.jobState;
    if (
        surfaceMode.value === 'reader' &&
        workingCopyPath &&
        job &&
        isScanCleanupRunning.value &&
        scanCleanupRun.ownerDocumentRef === workingCopyPath
    ) {
        return `${t('scanCleanup.button')}: ${formatScanCleanupProgress(job.progress, t).text}`;
    }
    return null;
});
const {zoomDropdownOpen, pageDropdownOpen, ocrPopupOpen, closeAllDropdowns, viewMode, totalPages, showSidebar} = view;
const {sidebarWrapperStyle, isResizingSidebar, isPointerResizingSidebar, isSlidingSidebar, startSidebarResize, setSidebarContainerWidth} =
    search;
const {error: docxExportError, isExporting: isExportingDocx, cancel: cancelDocxExportDirect} = docxExport;
const {
    ensureEditProjection,
    handleDropdownOpen,
    handleExportDocx,
    handleInsertImageFromFile,
    handlePasteImageFromClipboard,
    handleQuickNoteAction,
    handleSaveAs,
    runEdit: runPdfEditAction,
} = context.djvuProjection;
const {openOptimizePdfForInteractionDialog} = save.optimizeDialog;
const presentation = useWorkspacePresentation(documentContext, context);

const isExternalWorkspaceLayoutResizingRef = toRef(() => isExternalWorkspaceLayoutResizing === true);
const isActiveViewerLayoutResizing = computed(
    () => isResizingSidebar.value || isExternalWorkspaceLayoutResizingRef.value || isTabTransitionBusy,
);
const isDocumentSidebarActive = computed(
    () => surfaceMode.value === 'reader' && (isActive || isRenderActive || isActiveViewerLayoutResizing.value),
);
// The panel stays painted through the closing slide so the wrapper covers real
// content instead of an empty strip; the opening slide reveals it the same way.
const isSidebarPresented = computed(() => showSidebar.value || isSlidingSidebar.value);
// The sidebar panels keep their width through the slide. Only a pointer drag or
// a host-level layout change can reflow them.
const isSourceSidebarResizing = computed(
    () =>
        isPointerResizingSidebar.value ||
        isExternalWorkspaceLayoutResizingRef.value ||
        isTabTransitionBusy ||
        (isRenderActive && !isActive),
);
const {handleInitialVisualReady: emitFirstPageRendered, handleSave: handleSaveWithAutomationEvent} =
    createDocumentWorkspaceAutomationHandlers({
        getContext: () => ({
            currentPage: view.currentPage.value,
            documentRevisionToken: file.documentRevisionToken.value,
            path: file.originalPath.value ?? file.workingCopyPath.value,
            tabId,
            totalPages: totalPages.value,
        }),
        handleSave: save.handleSave,
    });
// Keep the PDF feature pack mounted so its document session and page source stay
// durable for scan cleanup. Its reader presentation is separate and can be
// removed while the cleanup surface owns the visible page work.
const {activeViewerComponent, activeViewerProps, activeViewerListeners, bindActiveViewerRef} = context.bindDocumentView({
    mountPresentation: computed(() => surfaceMode.value === 'reader'),
    isRenderActive: computed(() => isRenderActive && surfaceMode.value === 'reader'),
    isWorkspaceLayoutResizing: isActiveViewerLayoutResizing,
    onInitialVisualReady: () => {
        file.notifyPdfInitialVisualReady();
        emitFirstPageRendered();
    },
});
const {mountedDocumentDriver} = documentContext.driver;
const canExportDocx = computed(() => Boolean(file.workingCopyPath.value) && !save.isAnySaving.value && !history.isHistoryBusy.value);
const handleCropAction = () => runPdfEditAction(context.crop.handleCrop);
// A toolbar action closes the open menus and logs its failure.
function runToolbarAction(action: () => unknown) {
    if (documentContext.isMoving.value) {
        return;
    }
    closeAllDropdowns();
    void runDetached(() => Promise.resolve(action()), {
        category: 'user-visible-operation',
        scope: 'workspace',
        message: 'Toolbar action failed',
    });
}
// The zoom control's own edits are the reader moving this view, as a scroll is;
// the workspace's view commands count themselves.
const observeReaderCommand = () => view.documentViewerRef.value?.observeReaderCommand?.();
function handleZoomUpdate(scale: number) {
    observeReaderCommand();
    view.setZoomState({
        kind: 'custom',
        scale,
    });
}
function handleViewModeUpdate(nextViewMode: TPdfViewMode) {
    observeReaderCommand();
    viewMode.value = nextViewMode;
}
function handleViewerMouseSideButton(event: MouseEvent) {
    if (isBrowserPlatformActive() || (event.button !== 3 && event.button !== 4)) {
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (documentContext.isMoving.value || !presentation.toolbarHasPdf.value || presentation.toolbarDocumentBusyForDisplay.value) {
        return;
    }
    if (event.button === 3) {
        navigationHistory.goBack();
    } else {
        navigationHistory.goForward();
    }
}
const viewerCapabilities = computed(() => documentContext.viewerCapabilities.value ?? createDefaultWorkspaceViewerCapabilities());
const {runAgentAction, readAgentResource} = useDocumentWorkspaceAgent(documentContext, context, presentation.waitForDocumentOpenSettled);

const workspaceExpose = createWorkspaceExpose(documentContext, context, {
    ensurePdfProjectionForEdit: ensureEditProjection,
    handleSave: handleSaveWithAutomationEvent,
    handleOptimizePdfForInteraction: () => Promise.resolve(openOptimizePdfForInteractionDialog()),
    handleSaveAs,
    handleExportDocx,
    handleGoToPage: (page, options) => documentLifecycle.goToPage(page, options),
    handleCrop: () => {
        void handleCropAction();
    },
    handleInsertImageFromFile,
    handlePasteImageFromClipboard,
    initialVisualReady: presentation.initialDocumentVisualReady,
    toolbarHasPdf: presentation.toolbarHasPdf,
    documentBusy: presentation.toolbarDocumentBusyForDisplay,
    canToggleSidebar: presentation.canToggleSidebar,
    ocrActionDisabled: presentation.ocrActionDisabled,
    ocrTriggerDisabled: presentation.ocrTriggerDisabled,
    scanCleanupDisabled: presentation.scanCleanupDisabled,
    canRepairSave: presentation.canRepairSave,
    canOptimizePdf: presentation.canOptimizePdf,
    canExportDocx,
    viewerCapabilities,
    waitForDocumentOpenSettled: presentation.waitForDocumentOpenSettled,
    runAgentAction,
    readAgentResource,
});
const workspaceToolbarSnapshot = computed(workspaceExpose.getToolbarSnapshot);
const isTabStaged = inject(documentViewStagedKey, () => false);
const viewerHost = useTemplateRef<HTMLElement>('viewerHost');
function readViewerViewport() {
    const host = viewerHost.value?.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer') ?? viewerHost.value;
    if (!host) {
        return null;
    }
    const rect = host.getBoundingClientRect();
    const width = host.clientWidth > 0 ? host.clientWidth : rect.width;
    const height = host.clientHeight > 0 ? Math.min(host.clientHeight, Math.floor(rect.height || host.clientHeight)) : rect.height;
    return width > 0 && height > 0 ? {width, height} : null;
}
const documentLifecycle = useWorkspaceDocumentLifecycle({
    documentSession,
    documentView,
    openSurface: documentOpenSurface,
    isShown: () => isActive || isRenderActive,
    isStaged: () => isTabStaged(tabId),
    resolveWholePageFit: (shape) =>
        context.viewerDefaults.resolveWholePageFit(
            shape && {
                ...shape,
                pageSize: (pageNumber) => {
                    const entry = shape.pages?.[pageNumber - 1];
                    if (entry) {
                        const turned = entry.rotation === 90 || entry.rotation === 270;
                        return {
                            width: (turned ? entry.heightPoints : entry.widthPoints) * entry.userUnit,
                            height: (turned ? entry.widthPoints : entry.heightPoints) * entry.userUnit,
                        };
                    }
                    return shape;
                },
            },
            readViewerViewport(),
        ),
    measuredWholePageFit: () => {
        const viewer = context.view.pdfViewerRef.value;
        const pageCount = context.view.totalPages.value;
        if (!viewer?.pageMetrics || viewer.pageMetricsVersion === undefined || pageCount < 1) {
            return null;
        }
        const metrics = viewer.pageMetrics;
        const pageSize = (pageNumber: number) => {
            const metric = metrics[pageNumber - 1];
            if (metric && metric.width > 0 && metric.height > 0) {
                return metric;
            }
            void viewer.ensurePageMetricsInRange?.(pageNumber, pageNumber);
            return null;
        };
        return context.viewerDefaults.resolveWholePageFit({pageNumber: requirePageNumber(1), pageCount, pageSize}, readViewerViewport());
    },
    isDjvuMode: file.isDjvuMode,
    documentOpenSettled: presentation.documentOpenSettled,
    readOpenFailure: workspaceExpose.getOpenFailure,
    toolbarSnapshot: workspaceToolbarSnapshot,
    readViewState: () => createTabViewSessionState(workspaceToolbarSnapshot.value, documentView.viewState.value),
    openPath: file.openFileDirectWithViewerLifecycle,
    closeFailedDocument: () => fileOps.handleCloseFileFromUi({persist: false}),
    onOpened: () => {
        presentation.reportDocumentOpened();
        void file.loadRecentFiles();
    },
    hasWorkingCopy: () => file.workingCopyPath.value !== null,
    goToPage: navigation.handleGoToPage,
});
watch(
    () => isActive || isRenderActive,
    (shown, wasShown) => {
        if (wasShown && !shown) {
            documentLifecycle.captureViewState();
        }
    },
    {flush: 'sync'},
);
onMounted(() => {
    documentSession.attachWorkspace(tabId, workspaceExpose);
    documentLifecycle.presentWhenShown();
});
onBeforeUnmount(() => {
    // A cold tab can unmount in the same render that hides it; capture
    // while the workspace is still live.
    documentLifecycle.captureViewState();
    documentSession.detachWorkspace(tabId, workspaceExpose);
});
defineExpose(workspaceExpose);
</script>

<style scoped>
.workspace-transfer-content {
    display: contents;
}

.workspace-viewer-host {
    position: relative;
    width: 100%;
    height: 100%;
}
</style>
