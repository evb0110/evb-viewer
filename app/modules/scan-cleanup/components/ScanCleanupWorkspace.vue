<template>
    <Teleport
        v-if="toolbarActive"
        to="#editor-global-toolbar-host"
        :disabled="!canTeleportToolbar"
    >
        <ScanCleanupToolbar
            :compact="isCompactViewport"
            :activity="activity"
            :activity-timeline="activityTimeline"
            :can-run="canRun"
            :cancel-requested="cancelRequested"
            :cancel-status-text="cancelStatusText"
            :detection-cancel-requested="detectionCancelRequested"
            :detection-error="detectionError"
            :run-error="runError"
            :is-detecting="detectionPending"
            :finishing="finishing"
            :is-running="isRunning"
            :output-estimate="outputEstimate"
            :run-label="runLabel"
            :run-disabled-reason="runDisabledReason"
            :other-document-run="otherDocumentRun"
            @cancel="cancel"
            @cancel-detection="cancelDetection"
            @cancel-other-document-run="cancelOtherDocumentRun"
            @dismiss-run-error="dismissRunError"
            @done="done"
            @run="run"
            @show-other-document-run="showOtherDocumentRun"
        />
    </Teleport>
    <main
        ref="workspaceSurface"
        class="scan-cleanup-surface"
        :aria-label="t('scanCleanup.workspaceTitle')"
        :data-compact-footer-teleported="toolbarActive && isCompactViewport && canTeleportToolbar"
        :data-detection-status="detectionTerminalStatus ?? (detectionPending ? 'pending' : 'idle')"
    >
        <h1
            v-if="isCompactViewport"
            class="app-visually-hidden"
            >{{ t('scanCleanup.workspaceTitle') }}</h1
        >
        <!-- Mount this portal before settings portals so their menus and popovers paint above the phone sheet backdrop. -->
        <AppModal
            v-model:open="controlsOpen"
            :title="t('scanCleanup.workspaceTitle')"
            :fullscreen="isCompactViewport"
            :transition="!isCompactViewport"
            @after:enter="focusCompactSizeFindings"
            @after:leave="focusCompactCropPreview"
            body-class="app-task-page-panel"
        >
            <template #close>
                <AppButton
                    data-slot="close"
                    class="app-task-back"
                    icon="i-ph-arrow-left"
                    :aria-label="t('common.back')"
                    variant="ghost"
                    color="neutral"
                />
            </template>
            <template #body>
                <div
                    class="compact-scan-controls-switch"
                    role="group"
                    :aria-label="t('menu.view')"
                >
                    <AppButton
                        color="neutral"
                        variant="ghost"
                        class="app-choice-toggle"
                        :aria-pressed="controlsView === 'settings'"
                        :label="t('toolbar.settings')"
                        @click="controlsView = 'settings'"
                    />
                    <AppButton
                        color="neutral"
                        variant="ghost"
                        class="app-choice-toggle"
                        :aria-pressed="controlsView === 'pages'"
                        :label="t('menu.pages')"
                        @click="controlsView = 'pages'"
                    />
                </div>
                <div
                    ref="controlsTarget"
                    class="compact-scan-controls-target"
                />
            </template>
        </AppModal>
        <div
            class="scan-cleanup-workspace app-scrollbar"
            :inert="controlsOpen"
            :aria-hidden="controlsOpen ? 'true' : undefined"
            :style="{
                '--scan-cleanup-settings-width': `${String(settingsPresentedWidth)}px`,
                '--scan-cleanup-page-list-width': `${String(pageListPresentedWidth)}px`,
            }"
            :aria-busy="isRunning"
        >
            <!-- The sash stays outside the fieldset, so the rail can be resized
            while a cleanup runs and its controls are disabled. -->
            <div class="scan-cleanup-settings-host">
                <AppResizeSash
                    class="scan-cleanup-settings-sash"
                    edge="start"
                    data-scan-settings-sash
                    :active="isResizingSettings"
                    :label="t('sidebar.resize')"
                    :value-min="SCAN_CLEANUP_SETTINGS_WIDTH.MIN_WIDTH"
                    :value-max="settingsMaxWidth"
                    :value-now="settingsPresentedWidth"
                    @resize-start="startSettingsResize"
                    @resize-by="resizeSettingsBy"
                />
                <Teleport
                    :to="controlsTarget"
                    :disabled="!isCompactViewport || !controlsTarget"
                >
                    <fieldset
                        v-show="!isCompactViewport || (controlsOpen && controlsView === 'settings')"
                        class="scan-cleanup-options-rail"
                        :disabled="isRunning"
                    >
                        <ScanCleanupSettingsPanel
                            :compact="isCompactViewport"
                            :output-estimate="outputEstimate"
                            :alignment-items="alignmentItems"
                            :apply-scope-items="applyScopeItems"
                            :blank-page-count="blankPageCount"
                            :can-run-selection="canRunSelection"
                            :changed-settings="changedSettings"
                            :content-boxes="scopeContentBoxes"
                            :disabled="isRunning"
                            :has-document-overrides="hasDocumentOverrides"
                            :has-page-overrides="hasPageTabOverrides"
                            :layout="scopeLayout"
                            :layout-items="scopeLayoutItems"
                            :manual-split="scopeManualSplit"
                            :manual-skew="scopeManualSkew"
                            :detected-skew-degrees="scopeDetectedSkewDegrees"
                            :margins="scopeMargins"
                            :margins-linked="scopeMarginsLinked"
                            :output-items="outputItems"
                            :output-mode-override="scopeOutputModeOverride"
                            :output-mode-override-items="scopeOutputModeOverrideItems"
                            :override-counts="scopeOverrideCounts"
                            :page-facts="pageFacts"
                            :page-number="selectionLeader"
                            :placement-alignment="scopePlacementAlignment"
                            :preview-output-mode="previewOutputMode"
                            :reading-order-items="readingOrderItems"
                            :rotation="scopeRotation"
                            :rotation-items="scopeRotationItems"
                            :selected-count="selectedPages.size"
                            :selection-run-disabled-reason="selectionRunDisabledReason"
                            :selection-run-label="selectionRunLabel"
                            :settings="settings"
                            :show-reading-order="showReadingOrder"
                            :tab="settingsTab"
                            :total-pages="previewTotalPages"
                            @reset-content-boxes="resetScopeContentBoxes"
                            @reset-control-override="resetControlOverride"
                            @reset-manual-split="resetScopeManualSplit"
                            @reset-manual-skew="resetScopeManualSkew"
                            @reset-page-overrides="resetPageTabOverrides"
                            @reset-settings="resetSettingsToDefaults"
                            @margin-interaction="marginBoundaryVisible = $event"
                            @run-selection="runSelection"
                            @thickness-input="handleThicknessInput"
                            @update-document-output="updateDocumentOutput"
                            @update-layout="handleScopeLayout"
                            @update-margin="updateScopeMargins"
                            @update-manual-skew="updateScopeManualSkew"
                            @update-output-mode="handleScopeOutputMode"
                            @update:margins-linked="setScopeMarginsLinked"
                            @update-placement="updateScopePlacement"
                            @update-rotation="handleScopeRotation"
                            @update-setting="updateDocumentSetting"
                            @update:tab="setSettingsTab"
                            @check-crop="checkCrop"
                            @keep-size="keepSize"
                            @keep-half="keepSuggestedHalf"
                        />
                    </fieldset>
                </Teleport>
            </div>

            <div class="scan-cleanup-page-list-host">
                <Teleport
                    :to="controlsTarget"
                    :disabled="!isCompactViewport || !controlsTarget"
                >
                    <ScanCleanupThumbnailRail
                        v-show="!isCompactViewport || (controlsOpen && controlsView === 'pages')"
                        ref="thumbnailRail"
                        :active="workspaceActive"
                        :source="pageSource"
                        :source-pending="pageSourcePending"
                        :total-pages="previewTotalPages"
                        :selection-leader="selectionLeader"
                        :selected-pages="selectedPages"
                        :overrides="settings.pageOverrides"
                        :page-override-defaults="settings.pageOverrideDefaults"
                        :margins-mm="settings.marginsMm"
                        :classifications="authoritativeLayoutByPage"
                        :confidences="detectedLayoutConfidenceByPage"
                        :document-output-mode="settings.outputMode"
                        :preserve-original-quality="settings.preserveOriginalQuality === true"
                        :recommended-output-modes="recommendedOutputModeByPage"
                        :text-axes="detectedTextAxisByPage"
                        :review-evidence="reviewEvidenceByPage"
                        :layout-reviews="layoutReviewByPage"
                        :size-reviews="sizeReviewByPage"
                        :disabled="isRunning"
                        :can-redetect="canDetectAll && !detectionPending"
                        :processed-pages="processedPages"
                        :active-pages="activePages"
                        :detection-active="detectionPending"
                        :settled-pages="detectionSettledPages"
                        @inspect-page="inspectPage"
                        @redetect="detectAllPages"
                        @select-page="selectPage"
                        @update:excluded="updatePagesExcluded"
                    />
                </Teleport>
                <AppResizeSash
                    class="scan-cleanup-page-list-sash"
                    edge="end"
                    data-scan-page-list-sash
                    :active="isResizingPageList"
                    :label="t('scanCleanup.pages.resize')"
                    :value-min="SCAN_CLEANUP_PAGE_LIST_WIDTH.MIN_WIDTH"
                    :value-max="pageListMaxWidth"
                    :value-now="pageListPresentedWidth"
                    @resize-start="startPageListResize"
                    @resize-by="resizePageListBy"
                />
            </div>

            <div class="scan-cleanup-preview-hero">
                <ScanCleanupPreviewPane
                    ref="previewPane"
                    :result="previewResult"
                    :result-current="previewResultCurrent"
                    :result-presentation-key="previewResultPresentationKey"
                    :detail-result="previewDetailResult"
                    :raw-result="previewRawResult"
                    :loading="previewLoading"
                    :error="previewError"
                    :source="pageSource"
                    :layout-classification="authoritativeLayoutByPage.get(previewPage)"
                    :layout-detection-complete="layoutDetectionComplete"
                    :layout-detection-interrupted="detectionTerminalStatus === 'canceled' || detectionTerminalStatus === 'failed'"
                    :rotation-degrees="currentPageOverride.rotationDegrees"
                    :view-mode="previewViewMode"
                    :match-page-size="settings.matchPageSize"
                    :alignment="settings.pageAlignment"
                    :page-number="previewPage"
                    :total-pages="previewTotalPages"
                    :show-margin-boundary="marginBoundaryVisible"
                    :manual-split="currentPageOverride.manualSplit"
                    :reading-order="settings.readingOrder"
                    :manual-content-boxes="currentPageOverride.manualContentBoxes ?? {}"
                    :manual-zones="currentPageOverride.manualZones"
                    :output-mode="previewOutputMode"
                    :placement-overrides="currentPageOverride.placementOverrides ?? {}"
                    :lossless="settings.preserveOriginalQuality === true"
                    :zone-editing="zoneEditing"
                    :compare-original-held="compareOriginalHeld"
                    :disabled="isRunning"
                    :activity="activity"
                    :activity-timeline="activityTimeline"
                    :size-review-jump="sizeReviewJump"
                    @review-size="reviewSizePage"
                    @previous="navigatePreview(-1)"
                    @next="navigatePreview(1)"
                    @retry="retryPreview"
                    @invalidate-detail="clearPreviewDetail"
                    @request-detail="requestPreviewDetail"
                    @update:view-mode="previewViewMode = $event"
                    @update:zone-editing="zoneEditing = $event"
                    @update:manual-split="updateCurrentManualSplit"
                    @update:manual-content-box="updateCurrentManualContentBox"
                    @update:manual-zones="updateCurrentManualZones"
                    @update:placement="updateCurrentPlacement"
                    @use-mixed-output="useMixedOutput"
                />
            </div>
        </div>
        <Teleport
            v-if="toolbarActive && isCompactViewport"
            to="#compact-bottom-modebar-host"
            :disabled="!canTeleportToolbar"
        >
            <div
                class="compact-scan-mode-bar"
                role="group"
                :aria-label="t('scanCleanup.workspaceTitle')"
            >
                <AppButton
                    ref="controlsTrigger"
                    variant="outline"
                    color="neutral"
                    :label="t('mobile.cleanupControls')"
                    icon="i-ph-sliders-horizontal"
                    aria-haspopup="dialog"
                    @click="controlsOpen = true"
                />
                <AppButton
                    v-if="isRunning"
                    variant="outline"
                    color="neutral"
                    :label="cancelLabel"
                    :disabled="cancelRequested || finishing"
                    @click="cancel"
                />
                <AppButton
                    v-else
                    color="primary"
                    :label="runLabel"
                    :disabled="!canRun"
                    :title="runDisabledReason || undefined"
                    @click="run"
                />
            </div>
        </Teleport>
    </main>
</template>

<script setup lang="ts">
import { useEventListener, useResizeObserver, whenever } from '@vueuse/core';
import { useFailureToast } from '@app/composables/useFailureToast';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { BrowserLogger } from '@app/utils/browserLogger';
import { hasNoShortcutModifiers } from '@app/utils/shortcutKey';
import type { TDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import type {
    IScanCleanupOptions,
    TScanCleanupOutputHalf,
    TScanCleanupOutputMode,
    TScanCleanupPageLayoutOverride,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { resolveScanCleanupEffectiveOutputMode } from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    resetScanCleanupOptionsToDefaults,
    resolveScanCleanupNonDefaultSettings,
} from '@app/modules/scan-cleanup/runtime/scanCleanupSettingsBadges';
import { formatScanCleanupSettingsBadge } from '@app/modules/scan-cleanup/runtime/formatScanCleanupSettingsBadge';
import {
    areScanCleanupMarginsMmEqual,
    createScanCleanupPageOverride,
    getScanCleanupPageOverride,
    isDefaultScanCleanupPageOverride,
} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    resolveScanCleanupMarginsMm,
    resolveScanCleanupOutputPlacement,
    resolveScanCleanupPageLayout,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import type { IScanCleanupPdfPageBorrow } from '@app/utils/desktopScanCleanupPdfPageBorrow';
import type { IDocumentPageSource } from '@app/modules/document-viewer/public/pageSource';
import type { IScanCleanupTabSessionState } from '@app/modules/workspace-shell/public';
import ScanCleanupPreviewPane from '@app/modules/scan-cleanup/components/preview/PreviewShell.vue';
import ScanCleanupThumbnailRail from '@app/modules/scan-cleanup/components/ScanCleanupThumbnailRail.vue';
import ScanCleanupToolbar from '@app/modules/scan-cleanup/components/ScanCleanupToolbar.vue';
import { resolveScanCleanupCancelStateKey } from '@app/modules/scan-cleanup/runtime/formatScanCleanupProgress';
import ScanCleanupSettingsPanel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingsPanel.vue';
import AppResizeSash from '@app/components/AppResizeSash.vue';
import { useResizablePanelWidth } from '@app/composables/useResizablePanelWidth';
import {
    resolveScanCleanupPageListContainerWidth,
    SCAN_CLEANUP_PAGE_LIST_BOUNDS,
    SCAN_CLEANUP_PAGE_LIST_WIDTH,
    SCAN_CLEANUP_SETTINGS_BOUNDS,
    SCAN_CLEANUP_SETTINGS_WIDTH,
    useScanCleanupPageListWidth,
    useScanCleanupSettingsWidth,
} from '@app/modules/scan-cleanup/composables/useScanCleanupPanelWidths';
import { useScanCleanupWorkspaceSession } from '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession';
import {
    resolveScanCleanupPageFindingEvidence,
    resolveScanCleanupSizeReviewJump,
    scanCleanupOutputModeLabel,
    type IScanCleanupPageFacts,
} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import {
    resolveScanCleanupMixedValue,
    updateScanCleanupPageOverrideRotation,
} from '@app/modules/scan-cleanup/runtime/scanCleanupSelectionOverrides';

const { t } = useTypedI18n();
// The settings rail is docked at the window's end, so its sash stands on the
// rail's start edge and a leftward drag widens it.
const {
    presentedWidth: settingsPresentedWidth,
    effectiveMaxWidth: settingsMaxWidth,
    isDragging: isResizingSettings,
    startDrag: startSettingsResize,
    resizeBy: resizeSettingsBy,
    setContainerWidth: setSettingsContainerWidth,
} = useResizablePanelWidth({
    width: useScanCleanupSettingsWidth(),
    bounds: SCAN_CLEANUP_SETTINGS_BOUNDS,
    edge: 'start',
});
// The page list is docked at the window's start, like the viewer's sidebar.
// It takes the room the settings rail leaves, so it gives way first.
const {
    presentedWidth: pageListPresentedWidth,
    effectiveMaxWidth: pageListMaxWidth,
    isDragging: isResizingPageList,
    startDrag: startPageListResize,
    resizeBy: resizePageListBy,
    setContainerWidth: setPageListContainerWidth,
} = useResizablePanelWidth({
    width: useScanCleanupPageListWidth(),
    bounds: SCAN_CLEANUP_PAGE_LIST_BOUNDS,
    edge: 'end',
});
const workspaceSurface = useTemplateRef<HTMLElement>('workspaceSurface');
const { isCompactViewport } = useCompactViewport();
const controlsOpen = ref(false);
const controlsView = ref<'settings' | 'pages'>('settings');
useBackDismissal(
    () => isCompactViewport.value && controlsOpen.value,
    () => {
        controlsOpen.value = false;
    },
);
const controlsTarget = useTemplateRef<HTMLElement>('controlsTarget');
const controlsTrigger = useTemplateRef<{ $el: HTMLElement }>('controlsTrigger');
let compactSizeFindingsPage: number | undefined;
let compactCropPreviewHalf: TScanCleanupOutputHalf | undefined;
watch(isCompactViewport, (compact) => {
    if (!compact) {
        controlsOpen.value = false;
    }
});
const workspaceWidth = ref(0);
useResizeObserver(workspaceSurface, (entries) => {
    const width = entries[0]?.contentRect.width;
    if (width !== undefined) {
        workspaceWidth.value = width;
        setSettingsContainerWidth(width);
    }
});
// A hidden tab measures zero; the panels then keep their last real bounds.
watch(
    [workspaceWidth, settingsPresentedWidth],
    ([width, settingsWidth]) => {
        if (width > 0) {
            setPageListContainerWidth(resolveScanCleanupPageListContainerWidth(width, settingsWidth));
        }
    },
    { immediate: true },
);
const {
    sourcePath,
    currentPage = 1,
    totalPages = 1,
    documentKey = null,
    documentSessionKey = null,
    documentRevision = null,
    sourceSha256 = null,
    pageSource = null,
    pageSourcePending = false,
    pdfPageBorrow = null,
    ownerId = null,
    sessionState = null,
    active = undefined,
    toolbarActive = true,
    canTeleportToolbar = false,
} = defineProps<{
    sourcePath: TDocumentRef | null;
    currentPage?: number;
    totalPages?: number;
    documentKey?: string | null;
    documentSessionKey?: string | null;
    documentRevision?: string | null;
    sourceSha256?: string | null;
    pageSource?: IDocumentPageSource | null;
    pageSourcePending?: boolean;
    pdfPageBorrow?: IScanCleanupPdfPageBorrow | null;
    /** Stable per-tab owner id when view session state starts fresh. */
    ownerId?: string | null;
    sessionState?: IScanCleanupTabSessionState | null;
    /** Whether this workspace is visible on screen (even when another split pane has focus). */
    active?: boolean | undefined;
    toolbarActive?: boolean;
    canTeleportToolbar?: boolean;
}>();
const emit = defineEmits<{
    done: [];
    ready: [];
    'update:busy': [busy: boolean];
    'update:session-state': [state: IScanCleanupTabSessionState];
}>();
onMounted(() => emit('ready'));
// Inactive tabs stay mounted so their settings, selection, owner id, acquired
// source hash, and background detection survive a round trip. Only live page
// preview rendering pauses when this workspace is hidden off-screen.
const workspaceActive = computed(() => sourcePath !== null && (active ?? toolbarActive));
const previewPane = useTemplateRef<{
    isDragging: () => boolean;
    scheduleDetailRequest: () => void;
    focusContentBox: (half: TScanCleanupOutputHalf) => Promise<void>;
}>('previewPane');
const thumbnailRail = useTemplateRef<{ showNeedsReview: () => void }>('thumbnailRail');
const workspaceSession = useScanCleanupWorkspaceSession({
    // Losing the source ends the session: detection and preview cancel instead
    // of queueing IPC against a working copy the main process has already
    // retired. Switching tabs pauses that work without changing identity.
    active: () => workspaceActive.value,
    holdSameKeyRebuild: () => previewPane.value?.isDragging() === true,
    sourcePath: () => sourcePath,
    documentKey: () => documentKey,
    documentSessionKey: () => documentSessionKey,
    documentRevision: () => documentRevision,
    pageMapping: () => sessionState?.pageMapping,
    sourceSha256: () => sourceSha256,
    ownerId: () => sessionState?.ownerId ?? ownerId ?? undefined,
    currentPage: () => currentPage,
    totalPages: () => totalPages,
    initialPreviewPage: () => sessionState?.previewPage,
    initialPreviewViewMode: () => sessionState?.previewViewMode,
    pdfPageBorrow: () => pdfPageBorrow,
    saveViewState: (state) => emit('update:session-state', state),
});
const {
    alignmentItems,
    documentSettingsLoadFailure,
    handleThicknessInput,
    layoutItems,
    loadingDocument: documentSettingsLoading,
    marginsLinked: documentMarginsLinked,
    outputItems,
    readingOrderItems,
    resetPageOverrides,
    values: settings,
    editDocumentSettings,
} = workspaceSession.settings;
const { presentFailureToast, presentNoticeToast } = useFailureToast();
let toldSettingsLoadFailure: typeof documentSettingsLoadFailure.value = null;
// Settings that did not load are told once, with Retry, when this workspace
// is the one on screen; the rail keeps its defaults meanwhile.
watch(
    [documentSettingsLoadFailure, () => workspaceActive.value],
    ([failure, active]) => {
        if (failure && active && failure !== toldSettingsLoadFailure) {
            toldSettingsLoadFailure = failure;
            presentFailureToast(failure);
        }
    },
    { immediate: true },
);
const {
    applyLeaderOverrides,
    currentPageOverride,
    inspectPage: inspectSelectionPage,
    keepSuggestedHalf,
    leader: selectionLeader,
    pageTabPageNumbers,
    resetControlOverride,
    resetPageTabOverrides,
    selectedPages,
    selectPage,
    setMarginsLinked: setScopeMarginsLinked,
    setSettingsTab,
    settingsTab,
    updateCurrentManualContentBox,
    updateCurrentManualSplit,
    updateCurrentManualZones,
    updateCurrentPlacement,
    updatePageOverride,
    updatePagesExcluded,
    updateScopeLayout,
    updateScopeMargins,
    updateScopeOverrides,
    updateScopePlacement,
} = workspaceSession.selection;
const previewPage = selectionLeader;
const {
    activePages: detectionActivePages,
    authoritativeLayoutByPage,
    blankPageCount,
    canDetectAll,
    cancel: cancelDetection,
    cancelRequested: detectionCancelRequested,
    confidenceByPage: detectedLayoutConfidenceByPage,
    detectAllPages,
    detectionResultStoreId,
    error: detectionError,
    errorCode: detectionErrorCode,
    layoutDetectionComplete,
    outputEstimate,
    pending: detectionPending,
    scheduledPending: detectionScheduledPending,
    terminalStatus: detectionTerminalStatus,
    settledPages: detectionSettledPages,
    recommendedOutputModeByPage,
    recommendedOutputModeConfidenceByPage,
    recommendedOutputModeReasonByPage,
    reviewEvidenceByPage,
    layoutReviewByPage,
    textAxisByPage: detectedTextAxisByPage,
} = workspaceSession.detection;
const { acknowledgeSizeOutlier, sizeReviewByPage } = workspaceSession.review;
const {
    clearDetail: clearPreviewDetail,
    error: previewError,
    detailError: previewDetailError,
    detailResult: previewDetailResult,
    loading: previewLoading,
    metadataByPage: previewMetadataByPage,
    navigate: navigatePreview,
    result: previewResult,
    rawResult: previewRawResult,
    resultCurrent: previewResultCurrent,
    resultPresentationKey: previewResultPresentationKey,
    retry: retryPreview,
    requestDetail: requestPreviewDetail,
    totalPages: previewTotalPages,
    viewMode: previewViewMode,
} = workspaceSession.preview;
const {
    activePages: runActivePages,
    cancel,
    cancelRequested,
    cancelStatusText,
    canRun,
    canRunSelection,
    dismissError: dismissRunError,
    error: runError,
    finishing,
    isRunning,
    otherDocumentRun,
    cancelOtherDocumentRun,
    showOtherDocumentRun,
    processedPages,
    runLabel,
    runDisabledReason,
    run,
    runSelection,
    selectionRunDisabledReason,
    selectionRunLabel,
    starting: runStarting,
    waitingForDetection,
} = workspaceSession.run;
const cancelLabel = computed(() => t(resolveScanCleanupCancelStateKey(finishing.value, cancelRequested.value) ?? 'common.cancel'));
const hasBackgroundWork = computed(
    () =>
        detectionPending.value ||
        detectionScheduledPending.value ||
        waitingForDetection.value ||
        runStarting.value ||
        (sourcePath !== null && documentSettingsLoading.value),
);
watch(hasBackgroundWork, (busy) => emit('update:busy', busy), { immediate: true });
onBeforeUnmount(() => emit('update:busy', false));
// A failed analysis is told once, when this workspace is the one on screen: an
// expected refusal as a warning, a defect with its Error ID. The toolbar keeps
// the reason on its status line meanwhile.
const EXPECTED_DETECTION_REFUSALS = new Set(['insufficient-scratch', 'encrypted', 'needs-password', 'too-large', 'source-missing']);
let toldDetectionError = '';
watch(
    [detectionError, () => workspaceActive.value],
    ([message, active]) => {
        if (message === '') {
            toldDetectionError = '';
            return;
        }
        if (message === toldDetectionError) {
            return;
        }
        // A cleanup queued behind this analysis reports the failure as its own,
        // whether or not this workspace is on screen when it fails.
        if (isRunning.value) {
            toldDetectionError = message;
            return;
        }
        if (!active) {
            return;
        }
        toldDetectionError = message;
        if (EXPECTED_DETECTION_REFUSALS.has(detectionErrorCode.value ?? '')) {
            presentNoticeToast({
                tone: 'warning',
                title: t('scanCleanup.detectAll.failed'),
                description: message,
            });
            return;
        }
        presentFailureToast({
            failure: BrowserLogger.error('scan-cleanup', 'Scan cleanup page analysis failed', message, {
                code: 'RENDERER_SCAN_CLEANUP_OPERATION_FAILED',
            }),
            title: t('scanCleanup.detectAll.failed'),
            description: message,
        });
    },
    { immediate: true },
);
// A failed detail tile leaves the cleaned base on screen and usable, so it is
// told once as a toast, not inside the preview. A newer demand, a rendered
// tile or a closed source clears the failure and with it its toast, so fast
// scrolling cannot stack them. Retry asks for the viewport on screen now.
const toast = useToast();
let toldDetailFailureId: string | null = null;
function dismissDetailFailure() {
    if (toldDetailFailureId !== null) {
        toast.remove(toldDetailFailureId);
    }
    toldDetailFailureId = null;
}
watch(previewDetailError, (failure) => {
    dismissDetailFailure();
    if (!failure) {
        return;
    }
    const told = {
        title: t('scanCleanup.preview.detailUnavailable'),
        description: failure.message,
        actions: [
            {
                label: t('scanCleanup.preview.retry'),
                color: 'neutral' as const,
                variant: 'outline' as const,
                onClick: () => previewPane.value?.scheduleDetailRequest(),
            },
        ],
    };
    if (EXPECTED_DETECTION_REFUSALS.has(failure.code)) {
        toldDetailFailureId = `scan-cleanup-detail-failure:${sourcePath}`;
        presentNoticeToast({
            ...told,
            id: toldDetailFailureId,
            tone: 'warning',
        });
        return;
    }
    const receipt = BrowserLogger.error('scan-cleanup', 'Scan cleanup detail preview failed', failure.message, {
        code: 'RENDERER_SCAN_CLEANUP_OPERATION_FAILED',
    });
    toldDetailFailureId = receipt.eventId;
    presentFailureToast({
        ...told,
        failure: receipt,
    });
});
onBeforeUnmount(dismissDetailFailure);
const marginBoundaryVisible = ref(false);
const { activity, activityTimeline } = workspaceSession;
const activePages = computed<ReadonlySet<number>>(() =>
    isRunning.value && !waitingForDetection.value ? runActivePages.value : detectionActivePages.value,
);
// Settings persist from one document to the next, so the rail names the ones
// that differ from the defaults where they can be reset in one click.
const changedSettings = computed(() =>
    resolveScanCleanupNonDefaultSettings(settings).map((setting) => formatScanCleanupSettingsBadge(t, setting.key, setting.value)),
);
const zoneEditing = ref(false);
// Holding C shows the original page while held. The preview derives the view
// from it, so the comparison mode the tab saves stays the one the user chose.
const compareOriginalHeld = ref(false);
const compareOriginalAvailable = computed(() => workspaceActive.value && toolbarActive && settings.preserveOriginalQuality !== true);
// C is also typeahead in menus, listboxes and comboboxes and a letter in
// dialogs, so the hold starts only when no such control owns the keyboard.
// A control without typeahead, such as the pages rail, opts back in.
const COMPARE_HOLD_BLOCKING_SELECTOR = [
    'input',
    'textarea',
    'select',
    '[contenteditable]:not([contenteditable="false"])',
    '[role="menu"]',
    '[role="menubar"]',
    '[role="menuitem"]',
    '[role="menuitemcheckbox"]',
    '[role="menuitemradio"]',
    '[role="listbox"]',
    '[role="option"]',
    '[role="combobox"]',
    '[role="dialog"]',
    '[role="alertdialog"]',
    '[aria-modal="true"]',
    '[aria-haspopup][data-state="open"]',
    '[aria-expanded="true"][aria-haspopup]',
].join(', ');
function keyboardOwnedByControl(event: KeyboardEvent) {
    return [event.target, document.activeElement].some((element) => {
        const owner = element instanceof Element ? element.closest(COMPARE_HOLD_BLOCKING_SELECTOR) : null;
        return owner !== null && owner.closest('[data-compare-hold-allowed]') === null;
    });
}
useEventListener('keydown', (event: KeyboardEvent) => {
    if (
        compareOriginalAvailable.value &&
        event.code === 'KeyC' &&
        hasNoShortcutModifiers(event) &&
        !event.repeat &&
        !event.isComposing &&
        !event.defaultPrevented &&
        !keyboardOwnedByControl(event)
    ) {
        compareOriginalHeld.value = true;
    }
});
// Release ends the hold even after focus or modifiers changed mid-press.
useEventListener('keyup', (event: KeyboardEvent) => {
    if (event.code === 'KeyC') {
        compareOriginalHeld.value = false;
    }
});
useEventListener('blur', () => {
    compareOriginalHeld.value = false;
});
watch(compareOriginalAvailable, (available) => {
    if (!available) {
        compareOriginalHeld.value = false;
    }
});

const allScopeDefaultOverride = computed(() => settings.pageOverrideDefaults ?? createScanCleanupPageOverride());

function resetSettingsToDefaults() {
    if (isRunning.value) {
        return;
    }
    resetPageOverrides();
    editDocumentSettings([], () => resetScanCleanupOptionsToDefaults(settings));
}

// The Document tab edits the values pages inherit, so only the Pages tab has
// pages of its own to read and mark.
const documentTab = computed(() => settingsTab.value === 'document');
const singlePageTab = computed(() => !documentTab.value && selectedPages.value.size < 2);
const scopePageNumbers = computed<readonly number[]>(() => (documentTab.value ? [] : pageTabPageNumbers.value));
function getPageOverride(page: number) {
    return getScanCleanupPageOverride(settings.pageOverrides, requirePageNumber(page), settings.pageOverrideDefaults, settings.marginsMm);
}
function existingOverridePages() {
    return Object.keys(settings.pageOverrides)
        .map(Number)
        .filter((page) => Number.isSafeInteger(page) && page >= 1 && page <= previewTotalPages.value);
}

const scopePageOverrides = computed(() => scopePageNumbers.value.map((page) => getPageOverride(page)));

function resolveAllPageOverrideValue<T>(defaultValue: T, read: (override: ReturnType<typeof getScanCleanupPageOverride>) => T) {
    const values = [settings.pageOverrideDefaults === undefined ? defaultValue : read(allScopeDefaultOverride.value)];
    for (const page of existingOverridePages()) {
        values.push(read(getPageOverride(page)));
    }
    return resolveScanCleanupMixedValue(values);
}
const scopeLayout = computed(() =>
    documentTab.value
        ? resolveScanCleanupMixedValue([settings.layoutMode])
        : resolveScanCleanupMixedValue(scopePageOverrides.value.map((override) => override.layoutOverride)),
);
const scopeRotation = computed(() =>
    documentTab.value
        ? resolveScanCleanupMixedValue([allScopeDefaultOverride.value.rotationDegrees])
        : resolveScanCleanupMixedValue(scopePageOverrides.value.map((override) => override.rotationDegrees)),
);
// A page whose mode matches the one pages inherit, which a copy to all pages
// may have set, follows the document; only a different mode is its own.
const scopeOutputModeOverride = computed(() => {
    if (documentTab.value) {
        return resolveAllPageOverrideValue(undefined, (override) => override.outputModeOverride);
    }
    const inherited = allScopeDefaultOverride.value.outputModeOverride;
    return resolveScanCleanupMixedValue(
        scopePageOverrides.value.map((override) => (override.outputModeOverride === inherited ? undefined : override.outputModeOverride)),
    );
});
const scopeManualSplit = computed(() =>
    documentTab.value
        ? resolveAllPageOverrideValue(null, (override) => override.manualSplit)
        : resolveScanCleanupMixedValue(scopePageOverrides.value.map((override) => override.manualSplit)),
);
const scopeManualSkew = computed(() =>
    documentTab.value
        ? resolveAllPageOverrideValue(undefined, (override) => override.manualSkewDegrees)
        : resolveScanCleanupMixedValue(scopePageOverrides.value.map((override) => override.manualSkewDegrees)),
);
// A preview rendered with a manual angle reports that angle as detected, so it
// cannot seed the stepper after the page returns to Automatic.
const scopeDetectedSkewDegrees = computed(() => {
    const metadata = singlePageTab.value ? previewMetadataByPage.get(selectionLeader.value) : undefined;
    return metadata && metadata.manualSkew !== true ? metadata.detectedSkewDegrees : undefined;
});
const scopeContentBoxes = computed(() =>
    documentTab.value
        ? resolveAllPageOverrideValue({}, (override) => override.manualContentBoxes ?? {})
        : resolveScanCleanupMixedValue(scopePageOverrides.value.map((override) => override.manualContentBoxes ?? {})),
);
const scopeMargins = computed(() =>
    documentTab.value
        ? resolveScanCleanupMixedValue([resolveScanCleanupMarginsMm(settings.marginsMm, allScopeDefaultOverride.value)])
        : resolveScanCleanupMixedValue(
              scopePageOverrides.value.map((override) => resolveScanCleanupMarginsMm(settings.marginsMm, override)),
          ),
);
const scopePlacementAlignment = computed(() =>
    documentTab.value
        ? resolveScanCleanupMixedValue(
              (['full', 'left', 'right'] as const).map((half) =>
                  resolveScanCleanupOutputPlacement(settings.pageAlignment, allScopeDefaultOverride.value, half),
              ),
          )
        : resolveScanCleanupMixedValue(
              scopePageOverrides.value.flatMap((override) =>
                  (['full', 'left', 'right'] as const).map((half) =>
                      resolveScanCleanupOutputPlacement(settings.pageAlignment, override, half),
                  ),
              ),
          ),
);
const scopeMarginsLinked = computed(() => documentMarginsLinked.value);
// Only the Pages tab marks a control as overridden: the Document tab edits the
// defaults that every page without its own setting follows.
const scopeOverrideCounts = computed(() => {
    const counts = {
        layout: 0,
        margins: 0,
        outputMode: 0,
        placement: 0,
        rotation: 0,
    };
    if (documentTab.value) {
        return counts;
    }
    const documentRotation = allScopeDefaultOverride.value.rotationDegrees;
    const pages = scopePageNumbers.value;
    for (const page of pages) {
        if (!Number.isSafeInteger(page) || page < 1 || page > previewTotalPages.value) {
            continue;
        }
        const override = getPageOverride(page);
        if (resolveScanCleanupPageLayout(settings.layoutMode, override.layoutOverride) !== settings.layoutMode) {
            counts.layout += 1;
        }
        if (override.rotationDegrees !== documentRotation) {
            counts.rotation += 1;
        }
        if (override.outputModeOverride !== allScopeDefaultOverride.value.outputModeOverride) {
            counts.outputMode += 1;
        }
        if (override.marginsMm && !areScanCleanupMarginsMmEqual(override.marginsMm, settings.marginsMm)) {
            counts.margins += 1;
        }
        if (Object.values(override.placementOverrides ?? {}).some((alignment) => alignment !== settings.pageAlignment)) {
            counts.placement += 1;
        }
    }
    return counts;
});
const hasDocumentOverrides = computed(
    () => Object.keys(settings.pageOverrides).length > 0 || !isDefaultScanCleanupPageOverride(allScopeDefaultOverride.value),
);
const hasPageTabOverrides = computed(() => pageTabPageNumbers.value.some((page) => settings.pageOverrides[String(page)] !== undefined));
// Reading order only decides which half of a cut page comes first, so it shows
// once a page is, or may be, cut into two: by the layout settings, a manual
// cutter, or detection. A large document's detection keeps only a bounded
// window of verdicts, so pages it has not reported may be spreads when they
// inherit Auto or were set back to Auto on their own.
const showReadingOrder = computed(() => {
    if (settings.layoutMode === 'force-two-page' || settings.pageOverrideDefaults?.layoutOverride === 'spread') {
        return true;
    }
    if (Object.values(settings.pageOverrides).some((override) => override.layoutOverride === 'spread' || override.manualSplit !== null)) {
        return true;
    }
    const layoutByPage = authoritativeLayoutByPage.value;
    for (const classification of layoutByPage.values()) {
        if (classification === 'two-page-spread') {
            return true;
        }
    }
    if (settings.layoutMode !== 'auto' || detectionResultStoreId.value === null || layoutByPage.size >= previewTotalPages.value) {
        return false;
    }
    return (
        (settings.pageOverrideDefaults?.layoutOverride ?? 'auto') === 'auto' ||
        existingOverridePages().some((page) => !layoutByPage.has(page) && settings.pageOverrides[String(page)]?.layoutOverride === 'auto')
    );
});
const scopeLayoutItems = computed(() =>
    documentTab.value
        ? layoutItems.value
        : [
              ...(scopeLayout.value.mixed
                  ? [
                        {
                            value: 'mixed' as const,
                            label: t('scanCleanup.settings.mixed'),
                            disabled: true,
                        },
                    ]
                  : []),
              {
                  value: 'auto' as const,
                  label: t('scanCleanup.pages.override.auto'),
              },
              {
                  value: 'single' as const,
                  label: t('scanCleanup.pages.override.single'),
              },
              {
                  value: 'spread' as const,
                  label: t('scanCleanup.pages.override.spread'),
              },
              {
                  value: 'keep-left' as const,
                  label: t('scanCleanup.pages.override.keepLeft'),
              },
              {
                  value: 'keep-right' as const,
                  label: t('scanCleanup.pages.override.keepRight'),
              },
          ],
);
const scopeRotationItems = computed(() => [
    ...(scopeRotation.value.mixed
        ? [
              {
                  value: 'mixed' as const,
                  label: t('scanCleanup.settings.mixed'),
                  disabled: true,
              },
          ]
        : []),
    ...([0, 90, 180, 270] as const).map((value) => ({
        value: String(value),
        label: t('scanCleanup.settings.rotationDegrees', { value }),
    })),
]);
// A single page names the mode it inherits, so "Follow document" says what it
// follows: the page defaults a copy to all pages set, else the document's
// mode. Several pages, or an Auto page detection has not decided yet, cannot
// name one, and an unresolved Auto is never presented as B&W.
const inheritedOutputMode = computed(() =>
    singlePageTab.value
        ? resolveScanCleanupEffectiveOutputMode({
              options: {
                  outputMode: settings.outputMode,
                  preserveOriginalQuality: false,
              },
              pageOverride: allScopeDefaultOverride.value,
              detectedOutputMode: recommendedOutputModeByPage.value.get(selectionLeader.value),
          })
        : undefined,
);
const scopeOutputModeOverrideItems = computed(() => [
    ...(scopeOutputModeOverride.value.mixed
        ? [
              {
                  value: 'mixed-values' as const,
                  label: t('scanCleanup.settings.mixed'),
                  disabled: true,
              },
          ]
        : []),
    {
        value: 'auto' as const,
        label:
            inheritedOutputMode.value === undefined
                ? t('scanCleanup.pages.outputModeFollowDocument')
                : t('scanCleanup.pages.outputModeFollowDocumentWithMode', {
                      mode: scanCleanupOutputModeLabel(t, inheritedOutputMode.value),
                  }),
    },
    {
        value: 'bw' as const,
        label: t('scanCleanup.output.bw'),
    },
    {
        value: 'grayscale' as const,
        label: t('scanCleanup.output.grayscale'),
    },
    {
        value: 'color' as const,
        label: t('scanCleanup.output.color'),
    },
    {
        value: 'mixed' as const,
        label: t('scanCleanup.output.mixed'),
    },
]);
const previewOutputMode = computed<TScanCleanupOutputMode | undefined>(() =>
    resolveScanCleanupEffectiveOutputMode({
        options: settings,
        pageOverride: currentPageOverride.value,
        detectedOutputMode: recommendedOutputModeByPage.value.get(previewPage.value),
        renderedOutputMode:
            previewResultCurrent.value && previewResult.value?.pageNumber === previewPage.value
                ? (previewResult.value.outputs[0]?.metadata.outputMode ?? previewResult.value.pageMetadata.recommendedOutputMode)
                : undefined,
    }),
);
const applyScopeItems = computed(() => {
    const actions = (
        [
            ['all', 'allPages'],
            ['from-here', 'fromHere'],
            ['every-other', 'everyOther'],
            ...(selectedPages.value.size >= 2 ? [['selected', 'selectedPages'] as const] : []),
        ] as const
    ).map(([scope, label]) => ({
        label: t(`scanCleanup.settings.applyScopes.${label}`),
        onSelect: () => applyLeaderOverrides(scope),
    }));
    return [
        {
            type: 'label' as const,
            label: t('scanCleanup.settings.applyScopes.menuLabel'),
        },
        ...actions,
    ];
});

function inspectPage(page: number) {
    if (!isRunning.value) {
        inspectSelectionPage(page);
    }
}

// The preview names the page the matched size depends on unless that page is
// the one on screen and the only one.
const sizeReviewJump = computed(() => {
    const jump = resolveScanCleanupSizeReviewJump(sizeReviewByPage.value);
    return jump === null || (jump.count === 1 && jump.page === previewPage.value) ? null : jump;
});

// The jump from the preview narrows the rail to the pages that need review,
// keeps their source order, and opens the principal page with its findings
// focused, so a stacked layout scrolls them into view.
async function reviewSizePage(page: number) {
    if (isRunning.value) {
        return;
    }
    inspectPage(page);
    thumbnailRail.value?.showNeedsReview();
    if (isCompactViewport.value) {
        compactSizeFindingsPage = page;
        controlsView.value = 'settings';
        controlsOpen.value = true;
        return;
    }
    await nextTick();
    focusSizeFindings(workspaceSurface.value, page);
}

function focusSizeFindings(surface: HTMLElement | null, page: number) {
    (
        surface?.querySelector<HTMLElement>(`[data-page-findings="${String(page)}"]`) ??
        surface?.querySelector<HTMLElement>('[data-settings-tab-panel="pages"]')
    )?.focus();
}

function focusCompactSizeFindings() {
    const page = compactSizeFindingsPage;
    compactSizeFindingsPage = undefined;
    if (page !== undefined && controlsView.value === 'settings') {
        focusSizeFindings(controlsTarget.value, page);
    }
}

function focusCompactCropPreview() {
    const half = compactCropPreviewHalf;
    compactCropPreviewHalf = undefined;
    if (half !== undefined && !controlsOpen.value) {
        void previewPane.value?.focusContentBox(half);
    } else if (isCompactViewport.value && !controlsOpen.value) {
        controlsTrigger.value?.$el.focus();
    }
}

function checkCrop(half: TScanCleanupOutputHalf) {
    if (isCompactViewport.value && controlsOpen.value) {
        compactCropPreviewHalf = half;
        controlsOpen.value = false;
        return;
    }
    void previewPane.value?.focusContentBox(half);
}

function keepSize() {
    acknowledgeSizeOutlier(selectionLeader.value);
}

const pageFacts = computed<IScanCleanupPageFacts | null>(() => {
    if (!singlePageTab.value) {
        return null;
    }
    const page = selectionLeader.value;
    const evidence = resolveScanCleanupPageFindingEvidence(
        page,
        detectedLayoutConfidenceByPage.value,
        detectedTextAxisByPage.value,
        reviewEvidenceByPage.value,
        layoutReviewByPage.value,
    );
    return {
        ...evidence,
        classification: authoritativeLayoutByPage.value.get(page) ?? evidence.classification,
        sizeReview: sizeReviewByPage.value.get(page),
        diagnostics: previewMetadataByPage.get(page),
        override: currentPageOverride.value,
        recommendedOutputMode: recommendedOutputModeByPage.value.get(page),
        recommendedOutputModeConfidence: recommendedOutputModeConfidenceByPage.value.get(page),
        recommendedOutputModeReason: recommendedOutputModeReasonByPage.value.get(page),
    };
});

function done() {
    emit('done');
}

function updateDocumentSetting(key: keyof IScanCleanupOptions, value: IScanCleanupOptions[keyof IScanCleanupOptions]) {
    editDocumentSettings([], () => Object.assign(settings, { [key]: value }));
}

// Original images and a raster mode are one choice in the rail, stored as
// `preserveOriginalQuality` beside the raster mode it leaves untouched.
function updateDocumentOutput(value: string | number) {
    const output = String(value);
    if (output === 'original') {
        editDocumentSettings([], () => {
            settings.preserveOriginalQuality = true;
        });
        return;
    }
    if (outputItems.value.some((item) => item.value === output)) {
        editDocumentSettings([], () => {
            settings.preserveOriginalQuality = false;
            settings.outputMode = output as IScanCleanupOptions['outputMode'];
        });
    }
}

function useMixedOutput() {
    editDocumentSettings([], () => {
        settings.preserveOriginalQuality = false;
    });
    updatePageOverride(previewPage.value, {
        ...currentPageOverride.value,
        outputModeOverride: 'mixed',
    });
}

function handleScopeLayout(value: string | number) {
    const layout = String(value);
    if (documentTab.value) {
        updateScopeLayout(layout as IScanCleanupOptions['layoutMode']);
        return;
    }
    if (scopeLayoutItems.value.some((item) => item.value === layout && !('disabled' in item && item.disabled === true))) {
        updateScopeLayout(layout as TScanCleanupPageLayoutOverride);
    }
}

function handleScopeOutputMode(value: string | number) {
    const outputMode = String(value);
    // "Follow document" is the output reset: both return to the inherited mode.
    if (outputMode === 'auto') {
        resetControlOverride('output-mode');
        return;
    }
    if (['bw', 'mixed', 'grayscale', 'color'].includes(outputMode)) {
        updateScopeOverrides((current) => ({
            ...current,
            outputModeOverride: outputMode as TScanCleanupOutputMode,
        }));
    }
}

function handleScopeRotation(value: string | number) {
    const rotation = Number(value) as TScanCleanupPageRotation;
    if ([0, 90, 180, 270].includes(rotation)) {
        updateScopeOverrides((current) => updateScanCleanupPageOverrideRotation(current, rotation));
    }
}

function resetScopeManualSplit() {
    updateScopeOverrides((current) => ({
        ...current,
        manualSplit: null,
    }));
}

function resetScopeManualSkew() {
    updateScopeManualSkew(undefined);
}

function updateScopeManualSkew(value: number | undefined) {
    updateScopeOverrides((current) => ({
        ...current,
        ...(value === undefined ? { manualSkewDegrees: undefined } : { manualSkewDegrees: value }),
    }));
}

function resetScopeContentBoxes() {
    updateScopeOverrides((current) => ({
        ...current,
        manualContentBoxes: {},
    }));
}

whenever(isRunning, () => {
    zoneEditing.value = false;
    marginBoundaryVisible.value = false;
});
</script>

<style scoped>
.scan-cleanup-surface {
    grid-area: 1 / 1;
    display: flex;
    min-width: 0;
    min-height: 0;
    flex: 1;
    flex-direction: column;
    background: var(--app-bg);
    container-type: inline-size;
}

/* The settings column is the width the user gave the rail plus its sash; the
   workspace clamps that width so the preview beside it stays usable. */
.scan-cleanup-workspace {
    display: grid;
    min-height: 0;
    flex: 1;
    grid-template:
        'thumbnails preview settings' minmax(0, 1fr) / calc(var(--scan-cleanup-page-list-width) + var(--app-editor-sash-width))
        minmax(0, 1fr)
        calc(var(--scan-cleanup-settings-width) + var(--app-editor-sash-width));
    overflow: hidden;
}

/* Constrained widths (split panes, narrow windows): the panel bounds let the
   page list give way first so the center preview keeps a usable width while
   every control stays reachable through its rail's own scrolling. Below 40rem
   the settings stack under the preview, and the page rail keeps the left edge
   at its narrowest width. */
@container (width < 40rem) {
    .scan-cleanup-workspace {
        grid-template:
            'thumbnails preview' minmax(16rem, 2fr)
            'thumbnails settings' minmax(12rem, 3fr) / 8rem minmax(0, 1fr);
        overflow: auto;
        overscroll-behavior: contain;
    }

    .scan-cleanup-settings-sash,
    .scan-cleanup-page-list-sash {
        display: none;
    }

    .scan-cleanup-options-rail {
        border-block-start: var(--app-hairline-height) solid var(--app-border);
    }

    /* The page list's edge, once its sash is gone. */
    .scan-cleanup-page-list-host {
        border-inline-end: var(--app-hairline-height) solid var(--app-border);
    }
}

.scan-cleanup-settings-host {
    grid-area: settings;
    display: flex;
    min-width: 0;
    min-height: 0;
}

.scan-cleanup-options-rail {
    box-sizing: border-box;
    height: 100%;
    min-width: 0;
    min-height: 0;
    flex: 1;
    align-self: stretch;
    overflow: hidden;
    overscroll-behavior: contain;
    border: 0;
    padding: 0;
}

.scan-cleanup-page-list-host {
    grid-area: thumbnails;
    display: flex;
    min-width: 0;
    min-height: 0;
}

:deep(.scan-thumbnail-rail) {
    min-width: 0;
    flex: 1;
}

.scan-cleanup-preview-hero {
    grid-area: preview;
}

/* Keep running-state setting values legible instead of dimming the whole rail. */
.scan-cleanup-options-rail:disabled :deep(button[role='combobox']:disabled),
.scan-cleanup-options-rail:disabled :deep(input[data-slot='base']:disabled),
.scan-cleanup-options-rail:disabled :deep(.scan-cleanup-placement-trigger:disabled) {
    opacity: 1;
    background: var(--app-bg-muted);
    color: var(--app-text-toned);
    cursor: not-allowed;
}

.scan-cleanup-preview-hero {
    position: relative;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .scan-cleanup-workspace {
        grid-template: 'preview' minmax(0, 1fr) / minmax(0, 1fr);
        overflow: hidden;
    }

    html[data-shell-runtime='browser'] .scan-cleanup-settings-host,
    html[data-shell-runtime='browser'] .scan-cleanup-page-list-host,
    html[data-shell-runtime='browser'] .scan-cleanup-settings-sash,
    html[data-shell-runtime='browser'] .scan-cleanup-page-list-sash {
        display: none;
    }
}

.scan-cleanup-surface[data-compact-footer-teleported='true'] {
    padding-block-end: var(--app-bottom-lane-inset);
}

.compact-scan-mode-bar {
    display: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .compact-scan-mode-bar {
        display: grid;
        grid-template-columns: repeat(2, minmax(0, 1fr));
        align-items: stretch;
        gap: var(--app-space-3xl);
        min-block-size: var(--app-compact-modebar-height);
        padding: var(--app-space-3xl) var(--app-compact-page-inset);
        background: var(--app-toolbar-bg);
        border-block-start: var(--app-hairline-height) solid var(--app-toolbar-border);
    }

    html[data-shell-runtime='browser'] .compact-scan-mode-bar :deep(button),
    html[data-shell-runtime='browser'] .compact-scan-controls-switch :deep(button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        max-inline-size: var(--app-context-menu-preferred-width);
        height: auto;
        flex: 1 1 auto;
        justify-content: center;
        white-space: normal;
        line-height: var(--app-line-height-text);
    }

    html[data-shell-runtime='browser'] .compact-scan-mode-bar :deep(button) {
        inline-size: 100%;
        max-inline-size: none;
    }

    html[data-shell-runtime='browser'] .compact-scan-mode-bar :deep(button [data-slot='label']),
    html[data-shell-runtime='browser'] .compact-scan-controls-switch :deep(button [data-slot='label']) {
        overflow: visible;
        white-space: normal;
        text-overflow: clip;
    }
}

.compact-scan-controls-switch {
    display: flex;
    flex-wrap: wrap;
    align-items: stretch;
    gap: var(--app-compact-modebar-gap);
    margin-block-end: var(--app-space-md);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .compact-scan-controls-switch :deep(button) {
        transition: none;
    }
}

.compact-scan-controls-target {
    display: flex;
    min-block-size: 0;
    flex: 1;
    overflow: hidden;
}

.compact-scan-controls-target :is(.scan-cleanup-options-rail, .scan-thumbnail-rail) {
    min-block-size: 0;
    inline-size: 100%;
    overflow: hidden;
}
</style>
