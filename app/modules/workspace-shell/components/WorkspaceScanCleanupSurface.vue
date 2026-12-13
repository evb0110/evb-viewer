<template>
    <div
        v-if="scanCleanup.surfaceMode.value === 'scan-cleanup'"
        class="scan-cleanup-workspace-boundary"
    >
        <ScanCleanupWorkspace
            :source-path="file.workingCopyPath.value"
            :page-source="view.documentPageSource.value"
            :page-source-pending="view.documentPageSource.value === null && view.isLoading.value"
            :pdf-page-borrow="pdfPageBorrow"
            :document-key="file.documentKey.value"
            :document-session-key="controller.snapshot.value.identity.documentSessionKey"
            :document-revision="file.documentRevisionToken.value"
            :source-sha256="scanCleanupSourceSha256"
            :current-page="view.currentPage.value"
            :total-pages="totalPages"
            :owner-id="documentView.tabId"
            :session-state="scanCleanup.scanCleanupSessionState.value"
            :active="isShown"
            :toolbar-active="isActive"
            :can-teleport-toolbar="canTeleportToolbar"
            @done="scanCleanup.closeScanCleanup"
            @ready="scanCleanup.workspaceMounted.value = true"
            @update:busy="setMountHold"
            @update:session-state="scanCleanup.updateScanCleanupSessionState"
        />
    </div>
</template>

<script lang="ts">
import { defineAsyncComponent } from 'vue';
import ScanCleanupWorkspaceLoading from '@app/modules/workspace-shell/components/ScanCleanupWorkspaceLoading.vue';

const ScanCleanupWorkspace = defineAsyncComponent({
    loader: () => import('@app/modules/scan-cleanup/public/workspace').then((module) => module.ScanCleanupWorkspace),
    loadingComponent: ScanCleanupWorkspaceLoading,
    delay: 0,
});
</script>

<script setup lang="ts">
import type { IScanCleanupPdfPageBorrow } from '@app/utils/desktopScanCleanupPdfPageBorrow';
import { useDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { workspaceCommandSinkKey } from '@app/types/workspaceCommand';
import { useDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';

defineProps<{ canTeleportToolbar: boolean }>();

const { controller, file, metadata, pdfDocumentSessionSlot } = useDocumentContext();
provide(workspaceCommandSinkKey, metadata.workspaceCommandSink);
const { documentView, scanCleanup, scanCleanupSourceSha256, view, isActive, isShown } = useDocumentViewContext();
let releaseMountHold: (() => void) | null = null;
function setMountHold(busy: boolean) {
    if (busy) {
        releaseMountHold ??= documentView.holdMounted('scan-cleanup');
        return;
    }
    releaseMountHold?.();
    releaseMountHold = null;
}
watch(
    () => scanCleanup.surfaceMode.value === 'scan-cleanup',
    (inScanCleanup) => {
        if (!inScanCleanup) {
            setMountHold(false);
        }
    },
);
onScopeDispose(() => setMountHold(false));
const pdfPageBorrow: IScanCleanupPdfPageBorrow = {
    borrowPage(sourcePath, documentRevision, pageNumber, signal) {
        const session = pdfDocumentSessionSlot.session.value;
        if (!session) {
            return Promise.reject(new DOMException('PDF document session is unavailable for preview borrow', 'AbortError'));
        }
        return session.borrowActivePageForPreview(sourcePath, documentRevision, pageNumber, signal);
    },
};
// A PDF's pages are counted by its document, which a returning view's provisional
// page does not stand for; a page source is counted by its view.
const totalPages = computed(() =>
    controller.file.value.isDjvu ? view.totalPages.value : (pdfDocumentSessionSlot.session.value?.document.value?.numPages ?? 0),
);
</script>

<style scoped>
.scan-cleanup-workspace-boundary {
    position: absolute;
    z-index: var(--app-z-local-overlay);
    inset: 0;
    display: grid;
    min-width: 0;
    min-height: 0;
    container-type: inline-size;
}
</style>
