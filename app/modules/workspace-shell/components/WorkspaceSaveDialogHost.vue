<template>
    <div
        v-show="visible"
        class="workspace-save-dialog-host-root"
    >
        <PdfExportScopeDialog
            :open="presentsDocumentDialogs && exportWorkflow.exportScopeDialogOpen.value"
            :mode="exportWorkflow.exportScopeDialogMode.value"
            :page-labels="metadata.pageLabelState.pageLabels.value"
            :total-pages="totalPages"
            :current-page="currentPage"
            :selected-pages="exportWorkflow.exportScopeDialogSelectedPages.value"
            :selected-page-selection="exportWorkflow.exportScopeDialogPageSelection.value"
            @submit="exportWorkflow.handleExportScopeDialogSubmit"
            @update:open="exportWorkflow.handleExportScopeDialogOpenChange"
        />

        <PdfPrintDialog
            :open="presentsDocumentDialogs && print.printDialogOpen.value"
            :page-labels="metadata.pageLabelState.pageLabels.value"
            :total-pages="totalPages"
            :current-page="currentPage"
            :selected-pages="print.printDialogSelectedPages.value"
            :selected-page-selection="print.printDialogPageSelection.value"
            :default-view-mode="viewMode"
            :supports-advanced-print-options="print.supportsAdvancedPrintOptions.value"
            :supports-first-page-single-print-layout="print.supportsFirstPageSinglePrintLayout.value"
            :is-preparing="print.isPreparingPrint.value"
            :status="print.printStatus.value"
            @submit="print.handlePrintDialogSubmit"
            @update:open="print.handlePrintDialogOpenChange"
        />

        <PdfOptimizeDialog
            :open="isOptimizePresented"
            :session="optimize.optimizeSession.value"
            :file-name="file.fileName.value"
            :has-unsaved-changes="optimize.hasUnsavedChanges.value"
            :inspection="optimize.optimizeInspection.value"
            :is-running="optimize.isOptimizeDialogRunning.value"
            :is-cancelling="optimize.isOptimizeDialogCancelling.value"
            :is-saving="optimize.isOptimizeDialogSaving.value"
            :progress="optimize.optimizeProgress.value"
            :notice="optimize.optimizeNotice.value"
            :candidate="optimize.optimizeCandidate.value?.candidate ?? null"
            :ready-sizes="optimize.optimizeReadySizes.value"
            :load-preview="optimize.loadOptimizePreview"
            :draft="optimize.optimizeDraft.value"
            @draft-options="optimize.handleOptimizeDraftOptions"
            @submit="optimize.handleOptimizeDialogSubmit"
            @cancel="optimize.handleCancelOptimize"
            @hide="optimize.handleHideOptimizeDialog"
            @adjust="optimize.handleAdjustOptimizeSettings"
            @save-copy="optimize.handleSaveOptimizedCopy"
            @update:open="optimize.handleOptimizeDialogOpenChange"
        />

        <PdfCropDialog
            v-if="crop.cropDialogGeometry.value"
            :open="visible && crop.cropDialogOpen.value"
            :page-labels="metadata.pageLabelState.pageLabels.value"
            :total-pages="totalPages"
            :current-page="crop.cropDialogPageNumber.value"
            :selected-pages="selectedThumbnailPages"
            :selected-page-selection="selectedPageSelection"
            :initial-margins="crop.cropDialogMargins.value"
            :geometry="crop.cropDialogGeometry.value"
            @apply="void pageOps.handleCropPages($event.pageSelection ?? $event.pages, $event.margins)"
            @remove="void pageOps.handleRemoveCrop($event.pageSelection ?? $event.pages)"
            @update:open="crop.handleCropDialogOpenChange"
        />

        <DjvuConvertDialog
            v-if="showDjvuConversionUi"
            :open="presentsDocumentDialogs && file.showConvertDialog.value"
            :djvu-path="file.djvuSourcePath.value"
            @convert="file.handleDjvuConvert"
            @update:open="file.setConvertDialogOpen"
        />
    </div>
</template>

<script lang="ts">
import { defineAsyncComponent } from 'vue';

const DjvuConvertDialog = defineAsyncComponent(() =>
    import('@app/modules/djvu-viewer/public').then((componentModule) => componentModule.DjvuConvertDialog),
);
</script>

<script setup lang="ts">
import { PdfCropDialog } from '@app/modules/pdf-viewer/public/component-exports/pdfCropDialog';
import { PdfExportScopeDialog } from '@app/modules/pdf-viewer/public/component-exports/pdfExportScopeDialog';
import { PdfOptimizeDialog } from '@app/modules/pdf-viewer/public/component-exports/pdfOptimizeDialog';
import { PdfPrintDialog } from '@app/modules/pdf-viewer/public/component-exports/pdfPrintDialog';
import { useDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { useDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';

const { visible } = defineProps<{
    visible: boolean;
    showDjvuConversionUi: boolean;
}>();

const {
    exportWorkflow,
    metadata,
    print,
    file,
    save: { optimizeDialog: optimize },
} = useDocumentContext();
const { isActive, view, crop, pageOps } = useDocumentViewContext();
// The document's dialogs open in the active tab's view, the one whose command
// opened them, with its page and layout; another view of the document would
// offer its own page for the same command.
const presentsDocumentDialogs = computed(() => visible && isActive.value);
// Optimize can be revealed from the activity chip over Scan Cleanup as well as reader.
const isOptimizePresented = computed(() => isActive.value && optimize.optimizeDialogOpen.value);
let countedOptimizePresented = false;
function syncOptimizePresented(shown: boolean) {
    if (shown === countedOptimizePresented) {
        return;
    }
    countedOptimizePresented = shown;
    optimize.adjustDialogPresentedCount(shown ? 1 : -1);
}
watch(isOptimizePresented, syncOptimizePresented, { immediate: true });
onScopeDispose(() => {
    syncOptimizePresented(false);
});
const { totalPages, currentPage, viewMode, selectedThumbnailPages, selectedPageSelection } = view;
</script>

<style scoped>
.workspace-save-dialog-host-root {
    display: contents;
}
</style>
