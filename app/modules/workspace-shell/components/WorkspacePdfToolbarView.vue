<template>
    <PdfToolbar
        :has-pdf="toolbarHasPdf"
        :can-save="snapshot.canSave"
        :can-save-as="snapshot.viewerCapabilities.saveAs"
        :can-print="snapshot.viewerCapabilities.print"
        :can-toggle-continuous-scroll="snapshot.viewerCapabilities.continuousScroll"
        :can-undo="snapshot.canUndo"
        :can-redo="snapshot.canRedo"
        :can-navigate-back="snapshot.canNavigateBack === true"
        :can-navigate-forward="snapshot.canNavigateForward === true"
        :can-export-docx="snapshot.canExportDocx"
        :is-saving="snapshot.isSaving"
        :is-saving-as="snapshot.isSavingAs"
        :is-any-saving="snapshot.isAnySaving"
        :is-history-busy="snapshot.isHistoryBusy"
        :is-exporting-docx="snapshot.isExportingDocx"
        :is-opening-document="isOpeningDocument"
        :is-preparing-print="snapshot.isPreparingPrint"
        :is-preparing-current-page-print="snapshot.isPreparingCurrentPagePrint"
        :is-fit-width-active="snapshot.isFitWidthActive"
        :is-fit-height-active="snapshot.isFitHeightActive"
        :show-sidebar="snapshot.showSidebar"
        :can-toggle-sidebar="toolbarCanToggleSidebar"
        :drag-mode="snapshot.dragMode"
        :continuous-scroll="snapshot.continuousScroll"
        :is-djvu-mode="snapshot.viewerCapabilities.conversionBanner"
        :is-capturing-region="snapshot.isCapturingRegion"
        :is-crop-selecting="snapshot.isCropSelecting"
        :is-placing-page-note="snapshot.isPlacingPageNote"
        :document-busy="toolbarDocumentBusy"
        :mutation-locked="snapshot.isMutationLocked"
        :surface="toolbarSurface"
        :is-fullscreen="isFullscreen"
        :fullscreen-supported="fullscreenSupported"
        @open-file="emit('open-file')"
        @open-settings="emit('open-settings')"
        @save="emit('save')"
        @save-as="emit('save-as')"
        @print="emit('print')"
        @print-current-page="emit('print-current-page')"
        @export-docx="emit('export-docx')"
        @undo="emit('undo')"
        @redo="emit('redo')"
        @navigate-back="emit('navigate-back')"
        @navigate-forward="emit('navigate-forward')"
        @toggle-sidebar="emit('toggle-sidebar')"
        @fit-width="emit('fit-width')"
        @fit-height="emit('fit-height')"
        @toggle-continuous-scroll="emit('toggle-continuous-scroll')"
        @enable-drag="emit('enable-drag')"
        @disable-drag="emit('disable-drag')"
        @capture-region="emit('capture-region')"
        @crop="emit('crop')"
        @quick-note="emit('quick-note')"
        @toggle-fullscreen="emit('toggle-fullscreen')"
    >
        <!-- Every slot is passed unconditionally: a conditional slot makes PdfToolbar
             re-render slotted components on each of its own updates. -->
        <template #scan-cleanup>
            <span class="scan-cleanup-trigger-wrap running-trigger-wrap">
                <ToolbarButton
                    :tooltip="scanCleanupTrigger.label"
                    :active="scanCleanupTrigger.running"
                    :disabled="snapshot.scanCleanupDisabled"
                    @click="emit('open-scan-cleanup')"
                >
                    <ScanCleanupScissorsIcon class="size-full" />
                </ToolbarButton>
                <span
                    v-if="scanCleanupTrigger.running"
                    class="scan-cleanup-running-dot running-dot"
                    aria-hidden="true"
                />
            </span>
        </template>
        <template #ocr>
            <!-- A hidden run stays reachable: the trigger reopens its dialog at the live progress. -->
            <span class="running-trigger-wrap">
                <ToolbarButton
                    :icon="getReaderCommandToolbarIcon('ocr')"
                    :active="ocrPopupOpen"
                    :tooltip="t('ocr.button')"
                    :disabled="snapshot.ocrTriggerDisabled"
                    @click="emit('update:ocrPopupOpen', true)"
                />
                <span
                    v-if="ocr?.isActive.value"
                    class="ocr-running-dot running-dot"
                    aria-hidden="true"
                />
            </span>
        </template>
        <template #zoom-dropdown>
            <PdfZoomDropdown
                v-model:zoom="zoom"
                v-model:zoom-mode="zoomMode"
                v-model:fit-mode="fitMode"
                v-model:view-mode="viewMode"
                :effective-zoom="effectiveZoom"
                :open="zoomDropdownOpen"
                :disabled="toolbarControlsDisabled"
                :has-zoom="toolbarHasPdf && snapshot.totalPages > 0 && !isOpeningDocument"
                :can-use-view-modes="snapshot.viewerCapabilities.viewMode"
                @update:open="emit('update:zoomDropdownOpen', $event)"
                @fit-width="emit('fit-width')"
                @fit-height="emit('fit-height')"
            />
        </template>
        <template #page-dropdown>
            <PdfPageDropdown
                :model-value="currentPage"
                :open="pageDropdownOpen"
                :total-pages="pageDropdownTotalPages"
                :view-mode="effectiveViewMode"
                :page-labels="pageLabels"
                :navigation-page="navigationPage"
                :disabled="pageNavigationDisabled"
                @go-to-page="handleGoToPage"
                @update:open="emit('update:pageDropdownOpen', $event)"
            />
        </template>
        <template #persistent-actions>
            <!-- The dialog for the document's OCR run; the toolbar slot above is its trigger. -->
            <OcrPopup
                v-if="canUseOcr && ocr"
                :key="ocrPopupKey(ocr)"
                :presenter="ocr"
                :current-page="snapshot.currentPage"
                :total-pages="snapshot.totalPages"
                :working-copy-path="ocrWorkingCopyPath"
                :open="ocrPopupOpen"
                :is-exporting-docx="ocrIsExportingDocx"
                :external-error="ocrExternalError"
                :disabled="snapshot.ocrActionDisabled"
                @update:open="emit('update:ocrPopupOpen', $event)"
                @export-docx="emit('ocr-export-docx', $event)"
                @cancel-docx-export="emit('ocr-cancel-docx-export')"
            />
        </template>
    </PdfToolbar>
</template>

<script setup lang="ts">
import {useCanUseScanCleanup} from '@app/composables/useCanUseScanCleanup';

import type {TDocumentRef} from '@contracts/documentRef';
import type {TFitMode, TPdfViewMode, TZoomMode} from '@contracts/shared';
import {PdfPageDropdown} from '@app/modules/pdf-viewer/public/component-exports/pdfPageDropdown';
import {PdfToolbar} from '@app/modules/pdf-viewer/public/component-exports/pdfToolbar';
import {PdfZoomDropdown} from '@app/modules/pdf-viewer/public/component-exports/pdfZoomDropdown';
import ToolbarButton from '@app/components/ToolbarButton.vue';
import {useWorkspaceToolbarPageModel} from '@app/modules/workspace-shell/composables/useWorkspaceToolbarPageModel';
import type {TOcrPopupPresenter} from '@app/modules/ocr-panel/public/runtime';
import type {IWorkspaceToolbarSnapshot} from '@app/types/workspaceExpose';
import type {IDocumentNavigationTicket, TDocumentPageLabelLookup} from '@app/modules/document-viewer/public';
import {describeScanCleanupTrigger, ScanCleanupScissorsIcon} from '@app/modules/scan-cleanup/public/runtime';
import {getReaderCommandToolbarIcon} from '@app/utils/readerCommandIcons';
import {createReaderToolbarSurface} from '@app/utils/readerCommandSurface';
import {resolveWorkspaceViewerViewMode} from '@app/modules/workspace-shell/viewers/workspaceViewerAdapters';

const OcrPopup = defineAsyncComponent(() => import('@app/modules/ocr-panel/public').then((componentModule) => componentModule.OcrPopup));
const {t} = useTypedI18n();
// The window keeps this toolbar across documents; the OCR dialog belongs to
// one document's run, so another document's run gets a dialog of its own.
const ocrPopupKeys = new WeakMap<TOcrPopupPresenter, number>();
let nextOcrPopupKey = 0;
function ocrPopupKey(presenter: TOcrPopupPresenter) {
    let key = ocrPopupKeys.get(presenter);
    if (key === undefined) {
        key = ++nextOcrPopupKey;
        ocrPopupKeys.set(presenter, key);
    }
    return key;
}

const {
    canToggleSidebar = undefined,
    canUseOcr,
    controlsDisabled = undefined,
    documentBusy = undefined,
    fullscreenSupported,
    hasPdf = undefined,
    isOpeningDocument,
    isFullscreen,
    ocrExternalError = null,
    ocrIsExportingDocx: ocrIsExportingDocxProp = undefined,
    ocr = undefined,
    ocrPopupOpen,
    ocrWorkingCopyPath = null,
    pageDropdownOpen,
    pageDropdownTotalPages: pageDropdownTotalPagesProp = undefined,
    pageLabels = null,
    navigationTicket = null,
    physicalPage = undefined,
    snapshot,
    zoomDropdownOpen,
} = defineProps<{
    snapshot: IWorkspaceToolbarSnapshot;
    hasPdf?: boolean | undefined;
    canToggleSidebar?: boolean | undefined;
    canUseOcr: boolean;
    isFullscreen: boolean;
    fullscreenSupported: boolean;
    documentBusy?: boolean | undefined;
    /**
     * The owning workspace's opening state. A document accepted before its
     * first page paints, such as a generated cleanup output, is not opening.
     */
    isOpeningDocument: boolean;
    controlsDisabled?: boolean | undefined;
    pageDropdownTotalPages?: number | undefined;
    pageLabels?: TDocumentPageLabelLookup | undefined;
    navigationTicket?: IDocumentNavigationTicket | null | undefined;
    physicalPage?: number | undefined;
    ocrWorkingCopyPath?: TDocumentRef | null | undefined;
    ocrExternalError?: string | null | undefined;
    ocrIsExportingDocx?: boolean | undefined;
    /** The document's OCR run; absent where no document is open. */
    ocr?: TOcrPopupPresenter | undefined;
    ocrPopupOpen: boolean;
    zoomDropdownOpen: boolean;
    pageDropdownOpen: boolean;
}>();

const emit = defineEmits<{
    'update:ocrPopupOpen': [open: boolean];
    'update:zoomDropdownOpen': [open: boolean];
    'update:pageDropdownOpen': [open: boolean];
    'update:zoom': [zoom: number];
    'update:zoomMode': [mode: TZoomMode];
    'update:fitMode': [mode: TFitMode];
    'update:viewMode': [mode: TPdfViewMode];
    'open-file': [];
    'open-settings': [];
    'open-scan-cleanup': [];
    save: [];
    'save-as': [];
    print: [];
    'print-current-page': [];
    'export-docx': [];
    'ocr-export-docx': [selectedLanguages: string[]];
    'ocr-cancel-docx-export': [];
    undo: [];
    redo: [];
    'navigate-back': [];
    'navigate-forward': [];
    'toggle-sidebar': [];
    'fit-width': [];
    'fit-height': [];
    'toggle-continuous-scroll': [];
    'enable-drag': [];
    'disable-drag': [];
    'capture-region': [];
    crop: [];
    'quick-note': [];
    'toggle-fullscreen': [];
    'go-to-page': [page: number];
}>();

const toolbarHasPdf = computed(() => hasPdf ?? snapshot.hasPdf);
const canUseScanCleanup = useCanUseScanCleanup();
const toolbarSurface = computed(() =>
    createReaderToolbarSurface({
        ocr: canUseOcr,
        scanCleanup: canUseScanCleanup.value,
    }),
);
const toolbarDocumentBusy = computed(() => documentBusy ?? isOpeningDocument);
const toolbarCanToggleSidebar = computed(() => canToggleSidebar ?? true);
const toolbarControlsDisabled = computed(
    () => controlsDisabled ?? (!toolbarHasPdf.value || toolbarDocumentBusy.value || snapshot.totalPages <= 0),
);
const pageNavigationDisabled = computed(() => (toolbarDocumentBusy.value ? false : toolbarControlsDisabled.value));
const pageDropdownTotalPages = computed(() => pageDropdownTotalPagesProp ?? snapshot.totalPages);
const ocrIsExportingDocx = computed(() => ocrIsExportingDocxProp ?? snapshot.isExportingDocx);
const scanCleanupTrigger = computed(() => describeScanCleanupTrigger(ocrWorkingCopyPath, snapshot.totalPages, t));

const zoom = computed({
    get: () => snapshot.zoom,
    set: (value) => emit('update:zoom', value),
});
const effectiveZoom = computed(() => snapshot.effectiveZoom);
const zoomMode = computed({
    get: () => snapshot.zoomMode,
    set: (value) => emit('update:zoomMode', value),
});
const fitMode = computed({
    get: () => snapshot.fitMode,
    set: (value) => emit('update:fitMode', value),
});
const viewMode = computed({
    get: () => snapshot.viewMode,
    set: (value) => emit('update:viewMode', value),
});
const effectiveViewMode = computed(() => resolveWorkspaceViewerViewMode(snapshot.viewerCapabilities, snapshot.viewMode));
const {currentPage, navigationPage, handleGoToPage} = useWorkspaceToolbarPageModel({
    sourcePage: () => snapshot.currentPage,
    physicalPage: () => physicalPage ?? snapshot.currentPage,
    navigationTicket: () => navigationTicket,
    goToPage: (page) => emit('go-to-page', page),
});
</script>

<style scoped>
.running-trigger-wrap {
    position: relative;
    display: inline-flex;
}

.running-dot {
    position: absolute;
    inset-inline-end: var(--app-space-xs);
    inset-block-end: var(--app-space-xs);
    width: var(--app-space-3xl);
    height: var(--app-space-3xl);
    border: 1px solid var(--ui-bg);
    border-radius: var(--app-radius-full);
    background: var(--ui-primary);
    animation: running-dot-pulse 1.4s ease-in-out infinite;
    pointer-events: none;
}

@media (prefers-reduced-motion: reduce) {
    .running-dot {
        animation: none;
    }
}

@keyframes running-dot-pulse {
    50% {
        opacity: 0.45;
        transform: scale(0.8);
    }
}
</style>
