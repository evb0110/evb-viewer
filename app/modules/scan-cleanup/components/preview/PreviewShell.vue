<template>
    <section
        class="preview-pane"
        :aria-label="t('scanCleanup.preview.title')"
        :aria-disabled="disabled || undefined"
        :tabindex="disabled ? -1 : 0"
        @keydown="handlePaneKeydown"
    >
        <header class="preview-header">
            <span
                v-if="disabled"
                class="preview-inactive-label"
                >{{ t('scanCleanup.preview.title') }}</span
            >
            <ScanCleanupStableWidthText
                class="page-label"
                align="start"
                :text="t('scanCleanup.preview.page', { page: pageNumber, total: totalPages })"
                :widest="t('scanCleanup.preview.page', { page: totalPages, total: totalPages })"
            />
            <div class="preview-controls">
                <AppTooltip
                    :disabled="disabled"
                    :text="t('scanCleanup.zones.toggleHint')"
                    usefulness="always"
                >
                    <AppButton
                        class="preview-zone-editor-toggle"
                        type="button"
                        color="neutral"
                        variant="ghost"
                        size="sm"
                        square
                        icon="i-ph-bounding-box"
                        :aria-label="t('scanCleanup.zones.toggle')"
                        :aria-pressed="zoneEditing === true"
                        :disabled="disabled"
                        @click="emit('update:zoneEditing', zoneEditing !== true)"
                    />
                </AppTooltip>
                <div
                    class="preview-zoom-controls app-toolbar-group"
                    role="group"
                    :aria-label="t('scanCleanup.preview.zoomControls')"
                >
                    <AppTooltip
                        :disabled="disabled"
                        :text="t('scanCleanup.preview.zoomOut')"
                        usefulness="always"
                    >
                        <button
                            type="button"
                            class="preview-zoom-button"
                            :aria-label="t('scanCleanup.preview.zoomOut')"
                            :disabled="zoomControlsDisabled || !canZoomOut"
                            @click="stepPreviewZoom(-1)"
                        >
                            <AppIcon
                                name="i-ph-minus"
                                class="preview-zoom-icon"
                            />
                        </button>
                    </AppTooltip>
                    <AppTooltip
                        :disabled="disabled"
                        :text="t('scanCleanup.preview.toggleZoom', { zoom: previewZoomLabel })"
                        usefulness="always"
                    >
                        <button
                            type="button"
                            class="preview-zoom-value"
                            :aria-label="t('scanCleanup.preview.toggleZoom', { zoom: previewZoomLabel })"
                            :disabled="zoomControlsDisabled"
                            @click="toggleFitAndActualSize"
                        >
                            <AppIcon
                                v-if="isCompactViewport"
                                name="i-ph-corners-out"
                                aria-hidden="true"
                            />
                            <template v-else>{{ previewZoomLabel }}</template>
                        </button>
                    </AppTooltip>
                    <AppTooltip
                        :disabled="disabled"
                        :text="t('scanCleanup.preview.zoomIn')"
                        usefulness="always"
                    >
                        <button
                            type="button"
                            class="preview-zoom-button"
                            :aria-label="t('scanCleanup.preview.zoomIn')"
                            :disabled="zoomControlsDisabled || !canZoomIn"
                            @click="stepPreviewZoom(1)"
                        >
                            <AppIcon
                                name="i-ph-plus"
                                class="preview-zoom-icon"
                            />
                        </button>
                    </AppTooltip>
                </div>
                <template v-if="!lossless">
                    <AppTooltip
                        :disabled="disabled"
                        :text="t('scanCleanup.preview.comparisonHint')"
                        usefulness="always"
                    >
                        <AppSegmentedControl
                            class="preview-comparison-control"
                            :aria-describedby="comparisonHintId"
                            :model-value="effectiveViewMode"
                            :items="viewModes"
                            :disabled="disabled"
                            :group-label="t('scanCleanup.preview.comparison')"
                            @update:model-value="updateViewMode"
                        />
                    </AppTooltip>
                    <!-- Focus on a radio does not reach the tooltip trigger, so
                         the group and each radio name the hold-C hint as their
                         description. -->
                    <span
                        :id="comparisonHintId"
                        class="app-visually-hidden"
                        >{{ t('scanCleanup.preview.comparisonHint') }}</span
                    >
                </template>
            </div>
        </header>
        <!-- One quiet line when the matched page size depends on a page that
             needs review: it names that page and goes to it. -->
        <button
            v-if="sizeReviewNotice && isCompactViewport"
            type="button"
            class="preview-size-review preview-size-review-compact"
            :disabled="disabled"
            data-size-review-notice
            data-size-review-action
            @click="emit('reviewSize', sizeReviewNotice.page)"
        >
            <AppIcon
                name="i-ph-warning"
                class="preview-size-review-icon"
                aria-hidden="true"
            />
            <span class="preview-size-review-text">{{ sizeReviewNotice.message }}</span>
            <span>{{ sizeReviewNotice.action }}</span>
        </button>
        <div
            v-else-if="sizeReviewNotice"
            class="preview-size-review"
            role="status"
            data-size-review-notice
        >
            <AppIcon
                name="i-ph-warning"
                class="preview-size-review-icon"
                aria-hidden="true"
            />
            <span class="preview-size-review-text">{{ sizeReviewNotice.message }}</span>
            <AppButton
                type="button"
                class="preview-size-review-action"
                color="neutral"
                variant="outline"
                size="xs"
                :label="sizeReviewNotice.action"
                :disabled="disabled"
                data-size-review-action
                @click="emit('reviewSize', sizeReviewNotice.page)"
            />
        </div>
        <ZoneEditorControls
            v-if="zoneEditing"
            :inert="!previewEditsEnabled"
            :output-mode="outputMode"
            :selected-layer="selectedPictureLayer"
            :zone-count="zoneCount"
            :zone-kind="zoneKind"
            @update:selected-layer="updateSelectedPictureLayer"
            @update:zone-kind="zoneKind = $event"
            @use-mixed-output="emit('useMixedOutput')"
        />

        <div
            ref="previewSurface"
            class="preview-surface"
            :class="{
                'is-disabled': disabled,
                'is-stale-page': isStalePage,
                'can-pan-preview': canPanPreview,
                'is-panning-preview': panGesture !== null,
            }"
            :data-preview-zoom-mode="previewZoomMode"
            :data-preview-zoom-percent="previewZoomPercent"
            :aria-disabled="disabled || undefined"
            aria-live="polite"
            @dblclick="handlePreviewDoubleClick"
            @pointercancel="finishPreviewPan"
            @pointerdown="startPreviewPan"
            @pointermove="movePreviewPan"
            @pointerup="finishPreviewPan"
            @lostpointercapture="finishPreviewPan"
            @wheel="handlePreviewWheel"
        >
            <div
                v-if="resultLayerVisible"
                class="preview-result-layer"
                :data-testid="resultLayerTestId"
                :class="{
                    'is-cutter-source-dimmed': cutterSourceUnderlayVisible,
                    'is-source-underlay-dimmed': sourceUnderlayVisible,
                }"
            >
                <div
                    v-if="emptyResultVisible"
                    class="preview-message"
                    :class="{ 'is-stale-content': isStalePage }"
                >
                    <span>{{ emptyResultMessage }}</span>
                </div>
                <div
                    v-else
                    class="preview-viewport-layout"
                >
                    <div
                        ref="cutterStage"
                        class="cutter-stage"
                        :class="{ 'is-stale-content': isStalePage }"
                        :style="previewTransformStyle"
                    >
                        <OriginalCanvas
                            v-if="rawLayerVisible"
                            class="preview-comparison-layer"
                            :class="{ 'is-visible': originalLayerVisible }"
                            :aria-hidden="!originalLayerVisible"
                            :alt="originalAltText"
                            :crop-overlay-styles="losslessCropOverlayStyles"
                            :inert="!originalLayerVisible"
                            :pixel-swap="rawPixelSwap"
                            @complete="completeRawPixelSwap"
                            @load="loadRawPixelSwap"
                        />
                        <CleanedCanvas
                            v-if="cleanedCanvasVisible"
                            class="preview-comparison-layer"
                            :class="{ 'is-visible': cleanedLayerVisible }"
                            :aria-hidden="!cleanedLayerVisible"
                            :active-placement-half="activePlacementHalf"
                            :alt-by-half="cleanedAltByHalf"
                            :detail-styles="detailRegionStyles"
                            :detail-urls="activeDetailPixelUrls"
                            :editable="previewEditsEnabled"
                            :inert="!cleanedLayerVisible"
                            :match-page-size="matchPageSize"
                            :outputs="renderedOutputs"
                            :show-margin-boundary="showMarginBoundary"
                            @set-canvas="setOutputCanvas"
                            @set-fit-area="setOutputFitArea"
                        >
                            <template
                                v-if="previewEditsShown"
                                #paper-overlay="{ output }"
                            >
                                <PlacementOverlay
                                    :anchors="placementAnchors"
                                    :enabled="matchPageSize"
                                    :labels="placementLabels"
                                    :outputs="placementOverlayOutputFor(output.metadata.half)"
                                    @abort="dragTransaction.abort"
                                    @cancel="dragTransaction.cancel"
                                    @finish="finishPlacementDrag"
                                    @lost-pointer-capture="dragTransaction.lostPointerCapture"
                                    @move="dragTransaction.move"
                                    @nudge="nudgePlacement"
                                    @start="startPlacementDrag"
                                />
                                <ContentBoxOverlay
                                    :group-labels="contentGroupLabels"
                                    :handle-labels="contentHandleLabels"
                                    :handles="contentHandles"
                                    :outputs="contentOverlayOutputFor(output.metadata.half)"
                                    :pass-through="matchPageSize"
                                    @abort="dragTransaction.abort"
                                    @cancel="dragTransaction.cancel"
                                    @finish="dragTransaction.finish"
                                    @lost-pointer-capture="dragTransaction.lostPointerCapture"
                                    @move="dragTransaction.move"
                                    @nudge="nudgeContentBox"
                                    @reset="emit('update:manualContentBox', $event, null)"
                                    @start="startContentDrag"
                                />
                            </template>
                        </CleanedCanvas>
                    </div>
                    <span
                        class="preview-viewport-caption"
                        :class="{ 'is-cleaning': liveStageStatus !== null }"
                        :aria-hidden="viewportCaptionHidden"
                        :data-canvas-notice="viewportCaptionNoticeKind"
                        :data-processing-stage="liveStageStatus?.stage"
                    >
                        <template v-if="liveStageStatus !== null">
                            <span class="preview-viewport-status">
                                <AppIcon
                                    name="i-ph-circle-notch"
                                    class="preview-viewport-spinner is-spinning"
                                    aria-hidden="true"
                                />
                                <ScanCleanupStableWidthText
                                    v-if="liveStageStatus.elapsed"
                                    class="preview-viewport-elapsed-slot"
                                    align="start"
                                    value-class="preview-viewport-elapsed"
                                    aria-hidden="true"
                                    :text="liveStageStatus.elapsed"
                                    widest="8:88:88"
                                />
                                <AppTooltip
                                    :text="liveStageStatus.label"
                                    usefulness="overflow"
                                >
                                    <ScanCleanupStableWidthText
                                        class="preview-viewport-stage-slot"
                                        align="start"
                                        value-class="preview-viewport-stage"
                                        :text="liveStageStatus.label"
                                        :widest="widestStageLabel"
                                    />
                                </AppTooltip>
                            </span>
                            <AppTooltip
                                v-if="canvasNotice"
                                :text="canvasNotice"
                                usefulness="overflow"
                            >
                                <span class="preview-viewport-notice">{{ canvasNotice }}</span>
                            </AppTooltip>
                        </template>
                        <template v-else-if="canvasNotice">
                            {{ canvasNotice }}
                        </template>
                    </span>
                </div>
                <div
                    v-if="loading && isStalePage"
                    class="page-loading-overlay"
                    role="status"
                >
                    <AppIcon
                        name="i-ph-circle-notch"
                        class="preview-status-icon is-spinning"
                    />
                    <span>{{ t('scanCleanup.preview.loadingPage', { page: pageNumber }) }}</span>
                </div>
                <div
                    v-else-if="loading"
                    class="refresh-indicator"
                    role="status"
                >
                    <AppProgressBar
                        variant="edge"
                        aria-hidden="true"
                    />
                    <span class="app-visually-hidden">{{ t('scanCleanup.preview.refreshing') }}</span>
                </div>
                <div
                    v-if="refreshErrorVisible"
                    class="preview-refresh-error"
                    role="alert"
                >
                    <span>{{ t('scanCleanup.preview.unavailable') }}</span>
                    <AppButton
                        type="button"
                        color="neutral"
                        variant="outline"
                        size="xs"
                        :label="t('common.retry')"
                        :disabled="disabled"
                        @click="emit('retry')"
                    />
                    <details class="preview-error-disclosure">
                        <summary>
                            <span>{{ t('errors.runtime.details') }}</span>
                            <AppIcon
                                name="i-ph-caret-right"
                                class="preview-error-disclosure-caret"
                                aria-hidden="true"
                            />
                        </summary>
                        <span class="preview-error-detail">{{ effectiveError }}</span>
                    </details>
                </div>
            </div>
            <div
                v-if="emptyLayerVisible"
                class="preview-empty-layer"
            >
                <div
                    v-if="!effectiveError"
                    class="preview-viewport-layout preview-loading"
                    role="status"
                >
                    <div
                        ref="cutterStage"
                        class="cutter-stage"
                    >
                        <div
                            class="cleaned-outputs preview-skeleton-outputs"
                            :class="{ 'is-spread': loadingFrames.length > 1 }"
                        >
                            <div
                                v-for="output in loadingFrames"
                                :key="output.half"
                                class="output-column"
                            >
                                <div
                                    :ref="(element) => setOutputFitArea(output.half, element)"
                                    class="output-fit-area"
                                    :data-output-half="output.half"
                                >
                                    <div
                                        class="uniform-canvas preview-skeleton-page"
                                        :style="output.style"
                                        :data-frame-width="output.width"
                                        :data-frame-height="output.height"
                                    >
                                        <div
                                            class="preview-skeleton-fill"
                                            aria-hidden="true"
                                        />
                                    </div>
                                </div>
                            </div>
                        </div>
                    </div>
                    <span
                        class="preview-viewport-caption"
                        :class="{ 'is-cleaning': skeletonLiveStageStatus !== null }"
                        :data-processing-stage="skeletonLiveStageStatus?.stage"
                    >
                        <template v-if="skeletonLiveStageStatus !== null">
                            <span class="preview-viewport-status">
                                <AppIcon
                                    name="i-ph-circle-notch"
                                    class="preview-viewport-spinner is-spinning"
                                    aria-hidden="true"
                                />
                                <ScanCleanupStableWidthText
                                    v-if="skeletonLiveStageStatus.elapsed"
                                    class="preview-viewport-elapsed-slot"
                                    align="start"
                                    value-class="preview-viewport-elapsed"
                                    aria-hidden="true"
                                    :text="skeletonLiveStageStatus.elapsed"
                                    widest="8:88:88"
                                />
                                <ScanCleanupStableWidthText
                                    class="preview-viewport-stage-slot"
                                    align="start"
                                    value-class="preview-viewport-stage"
                                    :text="skeletonLiveStageStatus.label"
                                    :widest="widestStageLabel"
                                />
                            </span>
                        </template>
                        <template v-else>
                            {{ t('scanCleanup.preview.loading') }}
                        </template>
                    </span>
                </div>
                <div
                    v-else
                    class="preview-message is-error"
                    role="alert"
                >
                    <AppIcon
                        name="i-ph-warning-circle"
                        class="preview-status-icon"
                    />
                    <span>{{ t('scanCleanup.preview.unavailable') }}</span>
                    <AppButton
                        type="button"
                        color="neutral"
                        variant="outline"
                        size="sm"
                        :label="t('common.retry')"
                        :disabled="disabled"
                        @click="emit('retry')"
                    />
                    <details class="preview-error-disclosure">
                        <summary>
                            <span>{{ t('errors.runtime.details') }}</span>
                            <AppIcon
                                name="i-ph-caret-right"
                                class="preview-error-disclosure-caret"
                                aria-hidden="true"
                            />
                        </summary>
                        <span class="preview-error-detail">{{ effectiveError }}</span>
                    </details>
                </div>
            </div>
            <div
                v-if="previewEditsShown"
                class="drag-overlay-layer"
                :inert="!previewEditsEnabled"
                :style="[dragOverlayStyle, previewTransformStyle]"
            >
                <div
                    v-if="sourceUnderlayVisible"
                    class="cutter-source-underlay"
                    :style="cutterSourceFrameStyle"
                    aria-hidden="true"
                >
                    <img
                        :src="rawPixelSwap.currentUrl"
                        :style="cutterSourceImageStyle"
                    />
                </div>

                <CutterOverlay
                    :hint="t('scanCleanup.preview.cutterHint')"
                    :label="t('scanCleanup.preview.cutter')"
                    :horizontal="originalCutterAxis.horizontal"
                    :refreshing="loading && !cutterSourceDraftActive"
                    :style="cutterStyle"
                    :visible="showCutter"
                    @abort="dragTransaction.abort"
                    @cancel="dragTransaction.cancel"
                    @finish="dragTransaction.finish"
                    @lost-pointer-capture="dragTransaction.lostPointerCapture"
                    @move="dragTransaction.move"
                    @nudge="nudgeCutter"
                    @reset="emit('update:manualSplit', null)"
                    @start="startCutterDrag"
                />

                <ZoneEditorOverlay
                    v-if="zoneEditing"
                    :disabled="!previewEditsEnabled"
                    :frame="cutterSourceFitPlacement"
                    :manual-zones="manualZones"
                    :rotation-degrees="rotationDegrees ?? 0"
                    :selected="selectedZone"
                    :zone-kind="zoneKind"
                    @update:manual-zones="emit('update:manualZones', $event)"
                    @update:selected="selectedZone = $event"
                />
            </div>
        </div>

        <img
            v-for="incoming in incomingPixels"
            :key="incoming.url"
            class="preview-cleaned-pixel-preload"
            :src="incoming.url"
            alt=""
            aria-hidden="true"
            @error="failIncomingPixel(incoming.half, incoming.url)"
            @load="loadIncomingPixel(incoming.half, incoming.url)"
        />
    </section>
</template>

<script setup lang="ts">
import { useIntervalFn, useNow, useTimeoutFn } from '@vueuse/core';
import { SCAN_CLEANUP_DETAIL_REQUEST_DEBOUNCE_MS } from '@app/constants/timeouts';
import { useWindowDevicePixelRatio } from '@app/composables/useWindowDevicePixelRatio';
import type {
    IScanCleanupManualZones,
    IScanCleanupNormalizedRect,
    IScanCleanupNormalizedSplit,
    IScanCleanupNormalizedZonePolygon,
    IScanCleanupPreviewMetadata,
    IScanCleanupPreviewRequest,
    IScanCleanupPixelRect,
    IScanCleanupRawPreviewResult,
    IScanCleanupPreviewResult,
    TScanCleanupPictureZoneLayer,
    TScanCleanupOutputHalf,
    TScanCleanupOutputMode,
    TScanCleanupPageAlignment,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { CSSProperties, MaybeRefOrGetter } from 'vue';
import type { IDocumentPageSource } from '@app/modules/document-viewer/public/pageSource';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import ScanCleanupStableWidthText from '@app/modules/scan-cleanup/components/ScanCleanupStableWidthText.vue';
import CleanedCanvas from '@app/modules/scan-cleanup/components/preview/CleanedCanvas.vue';
import ContentBoxOverlay from '@app/modules/scan-cleanup/components/preview/ContentBoxOverlay.vue';
import CutterOverlay from '@app/modules/scan-cleanup/components/preview/CutterOverlay.vue';
import OriginalCanvas from '@app/modules/scan-cleanup/components/preview/OriginalCanvas.vue';
import PlacementOverlay from '@app/modules/scan-cleanup/components/preview/PlacementOverlay.vue';
import ZoneEditorControls from '@app/modules/scan-cleanup/components/preview/ZoneEditorControls.vue';
import ZoneEditorOverlay from '@app/modules/scan-cleanup/components/preview/ZoneEditorOverlay.vue';
import type {
    IRenderedScanCleanupOutput,
    IScanCleanupContentOverlayOutput,
    IScanCleanupPlacementOverlayOutput,
    TScanCleanupContentHandle,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreviewPresentation';
import {
    type IScanCleanupDragRect,
    useScanCleanupDragTransaction,
} from '@app/modules/scan-cleanup/composables/useScanCleanupDragTransaction';
import { useScanCleanupViewportFrame } from '@app/modules/scan-cleanup/composables/useScanCleanupViewportFrame';
import {
    cloneScanCleanupZonePolygon,
    type IScanCleanupZoneSelection,
    type TScanCleanupZoneKind,
} from '@app/modules/scan-cleanup/geometry/zoneGeometry';
import {
    clampPreviewRect,
    expandPreviewRectByMargins,
    previewPointToSourceHalf,
    normalizeManualSplitX,
    normalizePreviewContentBox,
    resolveNormalizedContentBox,
    resolveNormalizedManualSplitX,
    scanCleanupAnalysisWidth,
    scanCleanupCutterRatio,
    scanCleanupCutterXFromRatio,
    transformPreviewContentBox,
    transformPreviewSourceHalfRect,
    unrotatePreviewRect,
} from '@app/modules/scan-cleanup/geometry/coordinates';
import { SCAN_CLEANUP_MANUAL_SPLIT_MAX, SCAN_CLEANUP_MANUAL_SPLIT_MIN } from '@contracts/scan-cleanup/geometry';
import {
    resolvePreviewCutterStyle,
    resolvePreviewFitPlacement,
    resolvePreviewOutputFitSizes,
} from '@app/modules/scan-cleanup/geometry/viewport';
import {
    resolvePreviewMetadataPlacement,
    toPreviewSourceCropStyle,
    toPreviewStyleRect,
} from '@app/modules/scan-cleanup/geometry/placement';
import { useScanCleanupPreviewFrameOwner } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewFrameOwner';
import { useScanCleanupPreviewZoom } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewZoom';
import { useScanCleanupPreviewOverlayGeometry } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewOverlayGeometry';
import type { IScanCleanupActivityTimeline } from '@app/modules/scan-cleanup/composables/useScanCleanupActivityTimeline';
import { formatScanCleanupDuration, resolveScanCleanupStageWidestText } from '@app/modules/scan-cleanup/runtime/formatScanCleanupProgress';
import type { IScanCleanupActivity } from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import { scanCleanupSizeReviewJumpText, type IScanCleanupSizeReviewJump } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';

interface IUseScanCleanupZoneEditorOptions {
    editing: MaybeRefOrGetter<boolean | undefined>;
    manualZones: MaybeRefOrGetter<IScanCleanupManualZones | undefined>;
    pageNumber: MaybeRefOrGetter<number>;
    updateManualZones: (value: IScanCleanupManualZones) => void;
}

const useScanCleanupZoneEditor = (options: IUseScanCleanupZoneEditorOptions) => {
    const selectedZone = shallowRef<IScanCleanupZoneSelection | null>(null);
    const zoneKind = ref<TScanCleanupZoneKind>('picture');
    const zoneCount = computed(
        () => (toValue(options.manualZones)?.picture.length ?? 0) + (toValue(options.manualZones)?.fill.length ?? 0),
    );
    const selectedPictureLayer = computed<TScanCleanupPictureZoneLayer | null>(() => {
        if (selectedZone.value?.kind !== 'picture') {
            return null;
        }
        return toValue(options.manualZones)?.picture[selectedZone.value.index]?.layer ?? null;
    });

    function updateSelectedPictureLayer(layer: TScanCleanupPictureZoneLayer) {
        if (selectedZone.value?.kind !== 'picture') {
            return;
        }
        const manualZones = toValue(options.manualZones);
        const next = {
            picture: (manualZones?.picture ?? []).map((zone) => ({
                layer: zone.layer,
                polygon: cloneScanCleanupZonePolygon(zone.polygon),
            })),
            fill: (manualZones?.fill ?? []).map(cloneScanCleanupZonePolygon),
        };
        const zone = next.picture[selectedZone.value.index];
        if (!zone) {
            return;
        }
        next.picture[selectedZone.value.index] = {
            ...zone,
            layer,
        };
        options.updateManualZones(next);
    }

    const zonePolygonSignature = (polygon: IScanCleanupNormalizedZonePolygon) =>
        `${polygon.rotationDegrees}:${polygon.points.map((point) => `${point.xNormalized},${point.yNormalized}`).join(';')}`;

    watch(
        () => {
            const manualZones = toValue(options.manualZones);
            return [
                toValue(options.pageNumber),
                toValue(options.editing),
                (manualZones?.picture ?? []).map((zone) => `${zone.layer}:${zonePolygonSignature(zone.polygon)}`),
                (manualZones?.fill ?? []).map(zonePolygonSignature),
            ] as const;
        },
        (
            [pageNumber, editing, pictureSignatures, fillSignatures],
            [previousPageNumber, previousEditing, previousPictureSignatures, previousFillSignatures],
        ) => {
            if (pageNumber !== previousPageNumber || editing !== previousEditing) {
                selectedZone.value = null;
                return;
            }
            const selection = selectedZone.value;
            if (!selection) {
                return;
            }
            const signatures = selection.kind === 'picture' ? pictureSignatures : fillSignatures;
            const previousSignatures = selection.kind === 'picture' ? previousPictureSignatures : previousFillSignatures;
            if (signatures.length < previousSignatures.length || selection.index >= signatures.length) {
                selectedZone.value = null;
                return;
            }
            if (signatures.length > previousSignatures.length) {
                const selectedSignature = previousSignatures[selection.index];
                if (selectedSignature !== undefined && signatures[selection.index] !== selectedSignature) {
                    const relocatedIndex = signatures.indexOf(selectedSignature, selection.index + 1);
                    const fallbackIndex = relocatedIndex >= 0 ? relocatedIndex : signatures.indexOf(selectedSignature);
                    selectedZone.value =
                        fallbackIndex >= 0
                            ? {
                                  kind: selection.kind,
                                  index: fallbackIndex,
                              }
                            : null;
                }
            }
        },
    );

    return {
        selectedPictureLayer,
        selectedZone,
        updateSelectedPictureLayer,
        zoneCount,
        zoneKind,
    };
};

interface ICutterDragGeometry {
    kind: 'cutter';
    value: IScanCleanupNormalizedSplit;
}
interface IContentDragGeometry {
    half: TScanCleanupOutputHalf;
    kind: 'content';
    value: IScanCleanupNormalizedRect;
}
interface IPlacementDragGeometry {
    alignment: TScanCleanupPageAlignment;
    half: TScanCleanupOutputHalf;
    kind: 'placement';
    left: number;
    top: number;
}
type TScanCleanupDragGeometry = ICutterDragGeometry | IContentDragGeometry | IPlacementDragGeometry;
const {
    result,
    resultCurrent,
    resultPresentationKey,
    detailResult,
    rawResult,
    loading,
    error,
    viewMode,
    matchPageSize,
    alignment,
    pageNumber,
    totalPages,
    showMarginBoundary,
    manualSplit,
    readingOrder,
    manualContentBoxes,
    manualZones,
    placementOverrides,
    outputMode,
    zoneEditing,
    compareOriginalHeld,
    disabled,
    lossless,
    source,
    layoutClassification,
    layoutDetectionComplete,
    layoutDetectionInterrupted,
    rotationDegrees,
    activity,
    activityTimeline,
    sizeReviewJump = null,
} = defineProps<{
    result: IScanCleanupPreviewResult | null;
    resultCurrent?: boolean;
    resultPresentationKey?: string;
    detailResult?: IScanCleanupPreviewResult | null;
    rawResult?: IScanCleanupRawPreviewResult | null;
    loading: boolean;
    error: string;
    viewMode?: 'original' | 'cleaned';
    matchPageSize: boolean;
    alignment: TScanCleanupPageAlignment;
    pageNumber: number;
    totalPages: number;
    showMarginBoundary?: boolean;
    manualSplit: IScanCleanupNormalizedSplit | null;
    readingOrder: 'ltr' | 'rtl';
    manualContentBoxes?: Partial<Record<TScanCleanupOutputHalf, IScanCleanupNormalizedRect>>;
    manualZones?: IScanCleanupManualZones | undefined;
    placementOverrides?: Partial<Record<TScanCleanupOutputHalf, TScanCleanupPageAlignment>>;
    outputMode?: TScanCleanupOutputMode | undefined;
    zoneEditing?: boolean;
    /** Hold-to-compare shows the original without changing the chosen view mode. */
    compareOriginalHeld?: boolean;
    disabled?: boolean;
    lossless?: boolean;
    source?: IDocumentPageSource | null;
    layoutClassification?: IScanCleanupPreviewMetadata['layoutClassification'] | undefined;
    layoutDetectionComplete?: boolean;
    layoutDetectionInterrupted?: boolean;
    rotationDegrees?: TScanCleanupPageRotation;
    activity?: IScanCleanupActivity | null;
    activityTimeline?: IScanCleanupActivityTimeline | null;
    /** The page the matched size most depends on, while that needs review. */
    sizeReviewJump?: IScanCleanupSizeReviewJump | null;
}>();
const emit = defineEmits<{
    reviewSize: [page: number];
    previous: [];
    next: [];
    retry: [];
    'update:viewMode': [value: 'original' | 'cleaned'];
    'update:zoneEditing': [value: boolean];
    'update:manualSplit': [value: IScanCleanupNormalizedSplit | null];
    'update:manualContentBox': [half: TScanCleanupOutputHalf, value: IScanCleanupNormalizedRect | null];
    'update:manualZones': [value: IScanCleanupManualZones];
    'update:placement': [half: TScanCleanupOutputHalf, value: TScanCleanupPageAlignment];
    useMixedOutput: [];
    invalidateDetail: [];
    requestDetail: [viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']];
}>();
const { t } = useTypedI18n();
const { isCompactViewport } = useCompactViewport();
const sizeReviewNotice = computed(() =>
    sizeReviewJump === null ? null : { page: sizeReviewJump.page, ...scanCleanupSizeReviewJumpText(t, sizeReviewJump) },
);
const previewSurface = useTemplateRef<HTMLElement>('previewSurface');
const cutterStage = useTemplateRef<HTMLElement>('cutterStage');
const dragTransaction = useScanCleanupDragTransaction<TScanCleanupDragGeometry>();
const contentHandles: readonly TScanCleanupContentHandle[] = ['n', 'ne', 'e', 'se', 's', 'sw', 'w', 'nw'];
// The unscaled cutter stage, positioned in the preview surface; its width and
// height are the stage size.
const dragOverlayBounds = reactive<IScanCleanupDragRect>({
    x: 0,
    y: 0,
    width: 0,
    height: 0,
});

interface IScanCleanupDisplayedFramePresentation {
    resultCurrent: boolean;
    settled: boolean;
}

function captureFramePresentation(): IScanCleanupDisplayedFramePresentation {
    // A frame built while the document plan is still open remains provisional
    // even if live detection settles while it is pinned.
    return {
        resultCurrent: resultCurrent === true,
        settled: layoutDetectionComplete === true,
    };
}

// The pane's one frame owner: one presented frame, at most one incoming
// frame decoding off screen. A drag holds the presented frame, so the gesture,
// its ghost and the canvas under it all read the same pixels.
const {
    cleanedFrameError,
    completeRawPixelSwap,
    detailPixelUrls,
    failIncomingPixel,
    incomingPixels,
    loadIncomingPixel,
    loadRawPixelSwap,
    presentedFrame: displayedCleanedFrame,
    presentedFrameCurrent: displayedCleanedFrameCurrent,
    rawPixelSwap,
    revealLatestFrame,
} = useScanCleanupPreviewFrameOwner({
    result: () => result,
    rawResult: () => rawResult ?? null,
    detailResult: () => detailResult ?? null,
    captureFramePresentation,
    presentationTransitionKey: () => resultPresentationKey,
    frameIsSettled: (presentation) => presentation.resultCurrent && presentation.settled,
    // A stopped or failed run cannot send a settled plan. Show the latest
    // valid pair, still marked provisional, so a later run may settle it.
    revealProvisional: () => layoutDetectionInterrupted === true && resultCurrent === true && result?.pageNumber === pageNumber,
    holdPresented: () => dragTransaction.active.value,
    onPresentedChanged: (hadPreviousFrame) => {
        void nextTick(() => {
            pruneOutputElementRefs();
            if (!hadPreviousFrame) {
                observeCutterStage();
            }
        });
    },
});
const presentationResult = computed(() => displayedCleanedFrame.value?.result ?? null);
const effectiveError = computed(() => cleanedFrameError.value || error);
const displayedPresentation = computed(() => displayedCleanedFrame.value?.presentation ?? captureFramePresentation());
// The displayed frame is the live session frame: its result and its
// presentation key are both the ones the session publishes now.
const displayedFrameIdentityCurrent = computed(
    () => resultPresentationKey === undefined || displayedCleanedFrame.value?.transitionKey === resultPresentationKey,
);
// This is the only renderer-facing presentation-current decision. The preview
// request coordinator owns request freshness, while the image owner owns the
// displayed frame; the pane combines those facts once for edits, notices, and
// detail tiles.
const previewPresentationCurrent = computed(
    () =>
        resultCurrent !== false &&
        displayedFrameIdentityCurrent.value &&
        (resultPresentationKey === undefined
            ? displayedCleanedFrame.value?.result.pageNumber === pageNumber
            : displayedCleanedFrameCurrent.value),
);
const previewPresentationNoticeCurrent = computed(
    () =>
        resultCurrent !== false &&
        (resultPresentationKey === undefined || (displayedPresentation.value.resultCurrent && displayedFrameIdentityCurrent.value)),
);
// Crop outlines, the split line and zones belong to the displayed pixels.
// A same-page refresh can pin those pixels until detection settles. Keep
// their overlays on screen together, but never start edits on a stale frame.
const previewEditsShown = computed(() => presentationResult.value?.pageNumber === pageNumber && effectiveError.value === '' && !disabled);
const previewEditsEnabled = computed(() => previewEditsShown.value && previewPresentationCurrent.value);
// A keyboard nudge itself makes the editors inert. Browsers blur a focused
// descendant in that case. Restore only the same surviving control on the
// same page, and never take focus back from a user who moved elsewhere.
let suspendedEditor: HTMLElement | null = null;
watch([previewEditsEnabled, previewEditsShown, () => pageNumber], ([enabled, shown, page], [wasEnabled, , previousPage]) => {
    if (!shown || page !== previousPage) {
        suspendedEditor = null;
        return;
    }
    if (!enabled && wasEnabled) {
        const focused = document.activeElement;
        suspendedEditor =
            focused instanceof HTMLElement &&
            previewSurface.value?.contains(focused) &&
            focused.matches('.content-handle, .content-overlay, .placement-control, .cutter-control')
                ? focused
                : null;
    }
});
watch(
    previewEditsEnabled,
    (enabled) => {
        if (enabled && suspendedEditor) {
            const target = suspendedEditor;
            suspendedEditor = null;
            if (document.activeElement === document.body && target.isConnected && !target.closest('[inert]')) {
                target.focus({ preventScroll: true });
            }
        }
    },
    { flush: 'post' },
);
const {
    canPanPreview,
    canZoomIn,
    canZoomOut,
    clampPreviewPan,
    finishPreviewPan,
    handlePreviewDoubleClick,
    handlePreviewWheel,
    movePreviewPan,
    panGesture,
    previewEffectiveZoom,
    previewPan,
    previewTransformScale,
    previewTransformStyle,
    previewZoomLabel,
    previewZoomMode,
    startPreviewPan,
    stepPreviewZoom,
    toggleFitAndActualSize,
} = useScanCleanupPreviewZoom({
    disabled: () => disabled === true,
    dragActive: dragTransaction.active,
    formatFitLabel: () => t('optimizePdf.preview.fit'),
    formatZoomLabel: (zoom) => t('scanCleanup.preview.zoomValue', { zoom }),
    overlayBounds: dragOverlayBounds,
    result: () => presentationResult.value ?? rawResult ?? null,
    surface: previewSurface,
    updateGeometry: () => updateOverlayGeometry(),
});
const {
    currentStageRect,
    observeCutterStage,
    outputCanvasRects,
    outputFitAreaSizes,
    placementAnchors: outerPlacementAnchors,
    pruneOutputElementRefs,
    setOutputCanvas,
    setOutputFitArea,
    updateOutputFitAreaSizes,
    updateOverlayGeometry,
} = useScanCleanupPreviewOverlayGeometry({
    activeDrag: dragTransaction.active,
    clampPan: clampPreviewPan,
    cutterStage,
    dragOverlayBounds,
    previewPan,
    previewSurface,
    result: () => presentationResult.value,
    transformScale: previewTransformScale,
});
// A drag keeps the view it started in: pointer-down and pointer-up must read
// the same frame and axis, so the C hold only takes effect between gestures.
const compareHoldApplied = ref(false);
watch(
    [() => compareOriginalHeld === true, () => dragTransaction.active.value],
    ([held, dragging]) => {
        if (!dragging) {
            compareHoldApplied.value = held;
        }
    },
    { flush: 'sync', immediate: true },
);
const chosenViewMode = computed(() => (lossless ? 'original' : (viewMode ?? 'cleaned')));
const effectiveViewMode = computed(() => (compareHoldApplied.value ? 'original' : chosenViewMode.value));
const zoomControlsDisabled = computed(() => disabled === true || (presentationResult.value ?? rawResult ?? null) === null);
const devicePixelScale = useWindowDevicePixelRatio();
// Detail rendering starts as soon as the fixed-DPI base raster is stretched
// past one device pixel per raster pixel; the display density (not a zoom
// percentage) decides when the base bitmap runs out of resolution.
const detailDensityExceeded = computed(() => previewEffectiveZoom.value * devicePixelScale.value > 1.001);
// The C hold only hides the cleaned layer, so its detail tiles stay mounted
// and appear crisp again the moment the hold ends.
const detailLayerEligible = computed(
    () =>
        chosenViewMode.value === 'cleaned' &&
        lossless !== true &&
        // Deliberate degradation while pinned: detail tiles describe the live
        // generation and must not be composited onto a different displayed base.
        previewPresentationCurrent.value &&
        displayedCleanedFrameCurrent.value &&
        Boolean(presentationResult.value?.outputs.length) &&
        detailDensityExceeded.value,
);
const detailResultMatchesPage = computed(
    () => detailLayerEligible.value && detailResult?.pageNumber === presentationResult.value?.pageNumber,
);
const activeDetailPixelUrls = computed(() => (detailResultMatchesPage.value ? detailPixelUrls : {}));
const detailRegionStyles = computed<Partial<Record<TScanCleanupOutputHalf, CSSProperties>>>(() => {
    if (!detailResultMatchesPage.value) {
        return {};
    }
    const styles: Partial<Record<TScanCleanupOutputHalf, CSSProperties>> = {};
    for (const output of detailResult?.outputs ?? []) {
        const region = output.metadata.renderRegion;
        if (!region) {
            styles[output.metadata.half] = { inset: '0' };
            continue;
        }
        styles[output.metadata.half] = {
            left: `${(region.xPx / output.metadata.outputWidthPx) * 100}%`,
            top: `${(region.yPx / output.metadata.outputHeightPx) * 100}%`,
            width: `${(region.widthPx / output.metadata.outputWidthPx) * 100}%`,
            height: `${(region.heightPx / output.metadata.outputHeightPx) * 100}%`,
        };
    }
    return styles;
});
const isStalePage = computed(() => Boolean(result && result.pageNumber !== pageNumber));
// A source sheet is not a cleaned output. Until this page's cleaned result
// exists, Cleaned mode owns a topology-aware loading shell; the raw sheet is
// available only through Original mode. This prevents an unsplit landscape
// raster from ever masquerading as the first portrait output.
const requestedPageLoadingVisible = computed(
    () => effectiveViewMode.value === 'cleaned' && error === '' && presentationResult.value?.pageNumber !== pageNumber,
);
const rawLayerVisible = computed(
    () =>
        (rawResult?.pageNumber === pageNumber &&
            (effectiveViewMode.value === 'original' || (result?.pageNumber === pageNumber && rawResult.pageNumber === pageNumber))) ||
        Boolean(lossless && result),
);
const resultLayerVisible = computed(
    () => !requestedPageLoadingVisible.value && (Boolean(presentationResult.value) || rawLayerVisible.value),
);
const emptyLayerVisible = computed(() => requestedPageLoadingVisible.value || (!result && !rawLayerVisible.value));
const resultLayerTestId = computed(() => (presentationResult.value ? undefined : 'scan-cleanup-original-only'));
const emptyResultVisible = computed(
    () => Boolean(presentationResult.value) && presentationResult.value?.outputs.length === 0 && effectiveViewMode.value === 'cleaned',
);
const emptyResultMessage = computed(() =>
    presentationResult.value?.pageMetadata.excluded ? t('scanCleanup.preview.excluded') : t('scanCleanup.preview.blankSkipped'),
);
const originalAltText = computed(() =>
    t('scanCleanup.preview.originalAlt', {
        page: (rawResult ?? result)?.pageNumber ?? pageNumber,
    }),
);
const cleanedCanvasVisible = computed(() => Boolean(presentationResult.value) && !lossless);
const refreshErrorVisible = computed(() => Boolean(effectiveError.value) && effectiveViewMode.value === 'cleaned');
const previewZoomPercent = computed(() => Math.round(previewEffectiveZoom.value * 100));
const originalLayerVisible = computed(() => rawLayerVisible.value && effectiveViewMode.value === 'original');
const cleanedLayerVisible = computed(() => Boolean(presentationResult.value) && !originalLayerVisible.value);
/**
 * Why the page the user is looking at may not be on the size they asked for.
 * Matched page size draws every page on one rectangle, measured from the
 * document's geometry and from the layouts detection has settled, so two things
 * can move it — and each is named here rather than left to be discovered as an
 * unexplained relayout. The caption reserves one line and can grow on compact screens.
 */
const canvasNoticeKind = computed(() => {
    if (!presentationResult.value) {
        return '';
    }
    // This describes the displayed frame, not whichever detection generation
    // is live now. A frame rendered from an open plan stays provisional while
    // pinned. Once layout has settled, an older frame instead says that the
    // preview is updating and its placement still reflects previous settings.
    if (resultPresentationKey !== undefined && !displayedPresentation.value.settled) {
        return 'provisional';
    }
    if (
        dragTransaction.active.value ||
        (resultPresentationKey !== undefined &&
            (displayedCleanedFrame.value?.transitionKey !== resultPresentationKey || !previewPresentationNoticeCurrent.value))
    ) {
        return 'updating';
    }
    if (!matchPageSize) {
        return '';
    }
    // The main process could not measure this document, so it dropped matching
    // for the request and drew the page at its own size.
    if (presentationResult.value.outputs.some((output) => output.metadata.canvasPolicy === 'intrinsic')) {
        return 'unavailable';
    }
    return '';
});
const canvasNotice = computed(() => {
    if (canvasNoticeKind.value === 'unavailable') {
        return t('scanCleanup.preview.matchedCanvasUnavailable');
    }
    if (canvasNoticeKind.value === 'updating') {
        return t('scanCleanup.preview.updatingPreviousPlacement');
    }
    return canvasNoticeKind.value === 'provisional' ? t('scanCleanup.preview.matchedCanvasProvisional') : '';
});
const {
    now: liveClock,
    pause: pauseLiveClock,
    resume: resumeLiveClock,
} = useNow({
    controls: true,
    scheduler: (callback) => useIntervalFn(callback, 1000, { immediate: false }),
});
watch(
    () => activity !== null && activity !== undefined,
    (active) => {
        if (active) {
            liveClock.value = new Date();
            resumeLiveClock();
        } else {
            pauseLiveClock();
        }
    },
    { immediate: true },
);
const widestStageLabel = computed(() => resolveScanCleanupStageWidestText(t));
const LIVE_STAGE_MIN_DWELL_MS = 1_200;
type TLiveStageKey =
    | {
          step: NonNullable<typeof activity>['step'];
          kind: 'subPage';
          stage: NonNullable<NonNullable<typeof activity>['activeSubPageStage']>;
      }
    | {
          step: NonNullable<typeof activity>['step'];
          kind: 'detail';
          stage: NonNullable<typeof activity>['detail'];
      };
const rawLiveStage = computed<TLiveStageKey | null>(() => {
    const currentActivity = activity;
    if (!currentActivity) {
        return null;
    }
    if (!currentActivity.run && (currentActivity.activeSubPageStage === undefined || canvasNotice.value !== '')) {
        return null;
    }
    const subPageStage = currentActivity.activeSubPageStage;
    return subPageStage === undefined
        ? {
              step: currentActivity.step,
              kind: 'detail',
              stage: currentActivity.detail,
          }
        : {
              step: currentActivity.step,
              kind: 'subPage',
              stage: subPageStage,
          };
});
// Parallel worker pages report sub-page stages faster than a user can read,
// and clear the sub-page stage momentarily between pages within the same step.
// Hold each displayed label for a calm minimum dwell within the same step,
// then settle onto the latest active stage; step transitions and idle update
// immediately. Keep only the stage key so locale switches translate on render.
const settledLiveStage = shallowRef<TLiveStageKey | null>(null);
const liveStageDwellDelayMs = ref(LIVE_STAGE_MIN_DWELL_MS);
let liveStageShownAtMs = 0;
const liveStageDwellTimer = useTimeoutFn(
    () => {
        const latest = rawLiveStage.value;
        settledLiveStage.value = latest;
        liveStageShownAtMs = latest === null ? 0 : performance.now();
    },
    liveStageDwellDelayMs,
    { immediate: false },
);
watch(
    [rawLiveStage, () => activity?.step ?? null, () => activity?.run ?? false, canvasNotice],
    ([next]) => {
        const shown = settledLiveStage.value;
        if (next === null) {
            const currentActivity = activity;
            const sameBackgroundStepGap =
                shown !== null &&
                currentActivity !== null &&
                currentActivity !== undefined &&
                !currentActivity.run &&
                canvasNotice.value === '' &&
                currentActivity.step === shown.step;
            if (sameBackgroundStepGap) {
                const elapsedMs = performance.now() - liveStageShownAtMs;
                if (elapsedMs < LIVE_STAGE_MIN_DWELL_MS) {
                    if (!liveStageDwellTimer.isPending.value) {
                        liveStageDwellDelayMs.value = Math.max(0, LIVE_STAGE_MIN_DWELL_MS - elapsedMs);
                        liveStageDwellTimer.start();
                    }
                    return;
                }
            }
            liveStageDwellTimer.stop();
            settledLiveStage.value = null;
            liveStageShownAtMs = 0;
            return;
        }
        if (shown === null || (shown.step === next.step && shown.kind === next.kind && shown.stage === next.stage)) {
            liveStageDwellTimer.stop();
            settledLiveStage.value = next;
            if (shown === null) {
                liveStageShownAtMs = performance.now();
            }
            return;
        }
        const nowMs = performance.now();
        const elapsedMs = nowMs - liveStageShownAtMs;
        if (shown.step !== next.step || elapsedMs >= LIVE_STAGE_MIN_DWELL_MS) {
            liveStageDwellTimer.stop();
            settledLiveStage.value = next;
            liveStageShownAtMs = nowMs;
            return;
        }
        if (!liveStageDwellTimer.isPending.value) {
            liveStageDwellDelayMs.value = Math.max(0, LIVE_STAGE_MIN_DWELL_MS - elapsedMs);
            liveStageDwellTimer.start();
        }
    },
    { immediate: true },
);
const liveStageStatus = computed(() => {
    const currentActivity = activity;
    const displayed = settledLiveStage.value;
    if (!currentActivity || !displayed) {
        return null;
    }
    const label =
        displayed.kind === 'subPage'
            ? t(`scanCleanup.activity.subPageStage.${displayed.stage}`)
            : t(`scanCleanup.activity.detail.${displayed.stage}`);
    const startedAtMs = activityTimeline?.steps[currentActivity.step]?.startedAtMs ?? activityTimeline?.startedAtMs;
    const elapsedMs = startedAtMs === undefined ? null : Math.max(0, liveClock.value.getTime() - startedAtMs);
    const elapsed = elapsedMs === null ? '' : formatScanCleanupDuration(elapsedMs);
    return {
        stage: displayed.stage,
        label,
        elapsed,
    };
});
// Keep the initial preview skeleton's "Building cleanup preview…" caption during
// background detection; only replace it when an active cleanup run is underway.
const skeletonLiveStageStatus = computed(() => (activity?.run === true ? liveStageStatus.value : null));
const viewportCaptionHidden = computed(() => liveStageStatus.value === null && canvasNotice.value === '');
const viewportCaptionNoticeKind = computed(() => (liveStageStatus.value !== null ? 'cleaning' : canvasNoticeKind.value));
// Original images output is the source itself, so it has nothing to compare.
const comparisonHintId = useId();
const viewModes = computed(() => [
    {
        value: 'original' as const,
        label: t('scanCleanup.preview.original'),
        attrs: { 'aria-describedby': comparisonHintId },
    },
    {
        value: 'cleaned' as const,
        label: t('scanCleanup.preview.cleaned'),
        attrs: { 'aria-describedby': comparisonHintId },
    },
]);

function updateViewMode(value: string) {
    if (value === 'original' || value === 'cleaned') {
        emit('update:viewMode', value);
    }
}
const dragOutputSnapshot = shallowRef<IRenderedScanCleanupOutput[] | null>(null);

const { selectedPictureLayer, selectedZone, updateSelectedPictureLayer, zoneCount, zoneKind } = useScanCleanupZoneEditor({
    editing: () => zoneEditing,
    manualZones: () => manualZones,
    pageNumber: () => pageNumber,
    updateManualZones: (value) => emit('update:manualZones', value),
});
const { frame: frozenViewportFrame, placeholderHalves } = useScanCleanupViewportFrame({
    activeDrag: dragTransaction.active,
    layoutClassification: () => layoutClassification,
    requestedPage: () => pageNumber,
    result: () => presentationResult.value,
    rotationDegrees: () => rotationDegrees ?? 0,
    source: () => source ?? null,
});

const loadingFrames = computed(() => {
    const orderedHalves =
        readingOrder === 'rtl' && placeholderHalves.value.length > 1 ? [...placeholderHalves.value].reverse() : placeholderHalves.value;
    const frames = orderedHalves.map((half) => ({
        half,
        ...(frozenViewportFrame.value.outputs[half] ?? {
            width: 1,
            height: Math.SQRT2,
        }),
    }));
    const sizes = resolvePreviewOutputFitSizes(
        frames.map(
            (frame) =>
                outputFitAreaSizes[frame.half] ?? {
                    width: 0,
                    height: 0,
                },
        ),
        frames,
    );
    return frames.map((frame, index) => {
        const fitArea = outputFitAreaSizes[frame.half];
        const size = sizes[index];
        const width = size?.width ?? 0;
        const height = size?.height ?? 0;
        const measured = (fitArea?.width ?? 0) > 0 && (fitArea?.height ?? 0) > 0 && width > 0 && height > 0;
        const style: CSSProperties = measured
            ? {
                  width: `${width}px`,
                  height: `${height}px`,
              }
            : {
                  width: 'auto',
                  maxWidth: '100%',
                  height: 'var(--app-scan-preview-skeleton-height)',
                  maxHeight: '100%',
                  aspectRatio: `${frame.width} / ${frame.height}`,
              };
        return {
            ...frame,
            style,
        };
    });
});

const analysisWidth = computed(() => {
    const metadata = presentationResult.value?.pageMetadata;
    if (!metadata) {
        return 1;
    }
    return scanCleanupAnalysisWidth(metadata, presentationResult.value.rawWidthPx, presentationResult.value.rawHeightPx);
});
const analysisHeight = computed(() => {
    const rotation = presentationResult.value?.pageMetadata.rotationDegrees ?? 0;
    return rotation === 90 || rotation === 270 ? (presentationResult.value?.rawWidthPx ?? 1) : (presentationResult.value?.rawHeightPx ?? 1);
});
const draftGeometry = computed(() => dragTransaction.draftGeometry.value);
const activeCutterDraft = computed(() => (draftGeometry.value?.kind === 'cutter' ? draftGeometry.value : null));
const activePlacementHalf = computed(() => (draftGeometry.value?.kind === 'placement' ? draftGeometry.value.half : null));
const cutterXPx = computed(
    () =>
        resolveNormalizedManualSplitX(manualSplit, analysisWidth.value) ??
        presentationResult.value?.pageMetadata.cutterXPx ??
        analysisWidth.value / 2,
);
const displayedCutterX = computed(() =>
    activeCutterDraft.value
        ? (resolveNormalizedManualSplitX(activeCutterDraft.value.value, analysisWidth.value) ?? cutterXPx.value)
        : cutterXPx.value,
);
// The split is a column of the rotated analysis plane, but Original shows the
// raw scan. After a quarter turn that column is a raw row, read from raw Y; a
// clockwise quarter turn and a half turn also reverse the raw axis.
const cutterRotation = computed(() => presentationResult.value?.pageMetadata.rotationDegrees ?? 0);
const originalCutterAxis = computed(() => {
    const original = effectiveViewMode.value === 'original';
    return {
        horizontal: original && (cutterRotation.value === 90 || cutterRotation.value === 270),
        mirrored: original && (cutterRotation.value === 90 || cutterRotation.value === 180),
    };
});
const showCutter = computed(
    () =>
        zoneEditing !== true &&
        (activeCutterDraft.value !== null ||
            (Boolean(presentationResult.value) &&
                (presentationResult.value?.pageMetadata.layoutClassification === 'two-page-spread' || manualSplit !== null))),
);
const originalFitPlacement = computed(() =>
    resolvePreviewFitPlacement(
        dragOverlayBounds.width,
        dragOverlayBounds.height,
        presentationResult.value?.rawWidthPx ?? 1,
        presentationResult.value?.rawHeightPx ?? 1,
    ),
);
const cutterSourceFitPlacement = computed(() =>
    resolvePreviewFitPlacement(dragOverlayBounds.width, dragOverlayBounds.height, analysisWidth.value, analysisHeight.value),
);
const cutterSourceDraftActive = computed(() => activeCutterDraft.value !== null && effectiveViewMode.value === 'cleaned');
const hasCurrentRawImage = computed(
    () => previewEditsShown.value && !isStalePage.value && rawResult?.pageNumber === pageNumber && Boolean(rawPixelSwap.value.currentUrl),
);
const cutterSourceUnderlayVisible = computed(() => cutterSourceDraftActive.value && hasCurrentRawImage.value);
const sourceUnderlayVisible = computed(() => hasCurrentRawImage.value && (zoneEditing === true || cutterSourceDraftActive.value));
const dragOverlayStyle = computed<CSSProperties>(() => ({
    left: `${dragOverlayBounds.x}px`,
    top: `${dragOverlayBounds.y}px`,
    width: `${dragOverlayBounds.width}px`,
    height: `${dragOverlayBounds.height}px`,
}));
const cutterSourceFrameStyle = computed<CSSProperties>(() => ({
    left: `${cutterSourceFitPlacement.value.left}px`,
    top: `${cutterSourceFitPlacement.value.top}px`,
    width: `${cutterSourceFitPlacement.value.width}px`,
    height: `${cutterSourceFitPlacement.value.height}px`,
}));
const cutterSourceImageStyle = computed<CSSProperties>(() => {
    const rotation = presentationResult.value?.pageMetadata.rotationDegrees ?? 0;
    const swapsAxes = rotation === 90 || rotation === 270;
    return {
        width: `${swapsAxes ? cutterSourceFitPlacement.value.height : cutterSourceFitPlacement.value.width}px`,
        height: `${swapsAxes ? cutterSourceFitPlacement.value.width : cutterSourceFitPlacement.value.height}px`,
        transform: `translate(-50%, -50%) rotate(${rotation}deg)`,
    };
});
const losslessCropOverlayStyles = computed(() => {
    const currentResult = presentationResult.value;
    if (!lossless || !currentResult || originalFitPlacement.value.width <= 0) {
        return [];
    }
    return currentResult.outputs.map((output) => {
        const metadata = output.metadata;
        const content = resolveNormalizedContentBox(metadata, manualContentBoxes?.[metadata.half]) ?? metadata.contentBox;
        const local = content
            ? expandPreviewRectByMargins(content, metadata.appliedMargins)
            : {
                  xPx: 0,
                  yPx: 0,
                  widthPx: metadata.sourceRegion.widthPx,
                  heightPx: metadata.sourceRegion.heightPx,
              };
        const rawRect = unrotatePreviewRect(
            {
                xPx: metadata.sourceRegion.xPx + local.xPx,
                yPx: metadata.sourceRegion.yPx + local.yPx,
                widthPx: local.widthPx,
                heightPx: local.heightPx,
            },
            metadata,
        );
        return {
            insetInlineStart: `${originalFitPlacement.value.left + (rawRect.xPx / currentResult.rawWidthPx) * originalFitPlacement.value.width}px`,
            insetBlockStart: `${originalFitPlacement.value.top + (rawRect.yPx / currentResult.rawHeightPx) * originalFitPlacement.value.height}px`,
            width: `${(rawRect.widthPx / currentResult.rawWidthPx) * originalFitPlacement.value.width}px`,
            height: `${(rawRect.heightPx / currentResult.rawHeightPx) * originalFitPlacement.value.height}px`,
        };
    });
});
const cutterStyle = computed(() => {
    const analysisRatio = scanCleanupCutterRatio(displayedCutterX.value, analysisWidth.value);
    const sourceRatio = originalCutterAxis.value.mirrored ? 1 - analysisRatio : analysisRatio;
    const outputs = presentationResult.value?.outputs ?? [];
    if (originalCutterAxis.value.horizontal) {
        const frame = originalFitPlacement.value;
        return {
            insetInlineStart: `${frame.left}px`,
            insetBlockStart: `${frame.top + frame.height * sourceRatio}px`,
            insetBlockEnd: 'auto',
            width: `${frame.width}px`,
        };
    }
    return resolvePreviewCutterStyle({
        canvases: frozenViewportFrame.value.outputs,
        fallbackCanvas: {
            width: analysisWidth.value / Math.max(1, outputs.length),
            height: analysisHeight.value,
        },
        fitAreas: outputFitAreaSizes,
        originalPlacement: originalFitPlacement.value,
        originalVisible: effectiveViewMode.value === 'original' && originalFitPlacement.value.width > 0,
        outputs: outputs.map((output) => output.metadata.half),
        readingOrder,
        sourcePlacement: cutterSourceFitPlacement.value,
        sourceRatio,
        sourceUnderlayVisible: cutterSourceDraftActive.value,
    });
});
function navigateFromKeyboard(direction: 'previous' | 'next') {
    if (disabled) {
        return;
    }
    if (direction === 'previous' && pageNumber > 1) {
        emit('previous');
    }
    if (direction === 'next' && pageNumber < totalPages) {
        emit('next');
    }
}
function handlePaneKeydown(event: KeyboardEvent) {
    if (event.target !== event.currentTarget) {
        return;
    }
    if (event.key === 'ArrowLeft') {
        event.preventDefault();
        navigateFromKeyboard('previous');
    } else if (event.key === 'ArrowRight') {
        event.preventDefault();
        navigateFromKeyboard('next');
    }
}

function captureDragOutputSnapshot() {
    dragOutputSnapshot.value = renderedOutputs.value.map((output) => ({
        ...output,
        canvasStyle: { ...output.canvasStyle },
        imageStyle: { ...output.imageStyle },
        placement: { ...output.placement },
    }));
}

function outputHalfLabel(half: TScanCleanupOutputHalf) {
    return t(`scanCleanup.preview.outputHalf.${half}`);
}

function contentHandleLabel(handle: TScanCleanupContentHandle, half: TScanCleanupOutputHalf) {
    return t('scanCleanup.preview.resizeContent', {
        direction: t(`scanCleanup.preview.resizeDirections.${handle}`),
        half: outputHalfLabel(half),
    });
}

const outputHalves = computed(() => presentationResult.value?.outputs.map((output) => output.metadata.half) ?? []);
const cleanedAltByHalf = computed(() =>
    Object.fromEntries(
        outputHalves.value.map((half) => [
            half,
            t('scanCleanup.preview.cleanedAlt', {
                page: presentationResult.value?.pageNumber ?? pageNumber,
                half: outputHalfLabel(half),
            }),
        ]),
    ),
);
const placementLabels = computed(() =>
    Object.fromEntries(outputHalves.value.map((half) => [half, t('scanCleanup.preview.placement', { half: outputHalfLabel(half) })])),
);
const contentGroupLabels = computed(() =>
    Object.fromEntries(outputHalves.value.map((half) => [half, t('scanCleanup.preview.contentBoxFor', { half: outputHalfLabel(half) })])),
);
const contentHandleLabels = computed(() =>
    Object.fromEntries(
        outputHalves.value.map((half) => [
            half,
            Object.fromEntries(contentHandles.map((handle) => [handle, contentHandleLabel(handle, half)])),
        ]),
    ),
);

function startCutterDrag(event: PointerEvent) {
    updateOverlayGeometry(true);
    const stageRect = currentStageRect();
    const sourceFrame = effectiveViewMode.value === 'cleaned' ? cutterSourceFitPlacement.value : originalFitPlacement.value;
    if (!stageRect || sourceFrame.width <= 0) {
        return;
    }
    const rotation = presentationResult.value?.pageMetadata.rotationDegrees ?? 0;
    const transformScale = Math.max(0.001, previewTransformScale.value);
    const canonicalGeometry: ICutterDragGeometry = {
        kind: 'cutter',
        value: manualSplit ? { ...manualSplit } : normalizeManualSplitX(cutterXPx.value, analysisWidth.value, rotation),
    };
    // The handle is drawn where the cut lands in the shown view, which in
    // Cleaned is the gap between the output pages rather than the source
    // column. The pointer's travel from the press moves the canonical cut, so a
    // press anywhere on the handle never jumps the cut to that screen X.
    const canonicalRatio = canonicalGeometry.value.xNormalized;
    const started = dragTransaction.start(event, {
        canonicalGeometry,
        stageRect,
        fitScale: (sourceFrame.width * transformScale) / Math.max(1, analysisWidth.value),
        update: (pointerEvent, snapshot) => {
            const { horizontal, mirrored } = originalCutterAxis.value;
            const frameDelta = horizontal
                ? (pointerEvent.clientY - snapshot.pointerStart.y) / Math.max(0.001, sourceFrame.height * transformScale)
                : (pointerEvent.clientX - snapshot.pointerStart.x) / snapshot.fitScale / Math.max(1, analysisWidth.value);
            const ratio = canonicalRatio + (mirrored ? -frameDelta : frameDelta);
            return {
                kind: 'cutter',
                value: normalizeManualSplitX(scanCleanupCutterXFromRatio(ratio, analysisWidth.value), analysisWidth.value, rotation),
            };
        },
        commit: (geometry) => {
            if (geometry.kind === 'cutter') {
                emit('update:manualSplit', geometry.value);
            }
        },
    });
    if (started) {
        captureDragOutputSnapshot();
        dragTransaction.move(event);
    }
}

function nudgeCutter(direction: -1 | 1, coarse: boolean) {
    // An arrow moves the line the way it points on screen.
    const step = analysisWidth.value * (coarse ? 0.05 : 0.01) * (originalCutterAxis.value.mirrored ? -1 : 1);
    emit(
        'update:manualSplit',
        normalizeManualSplitX(
            Math.min(
                analysisWidth.value * SCAN_CLEANUP_MANUAL_SPLIT_MAX,
                Math.max(analysisWidth.value * SCAN_CLEANUP_MANUAL_SPLIT_MIN, cutterXPx.value + direction * step),
            ),
            analysisWidth.value,
            presentationResult.value?.pageMetadata.rotationDegrees ?? 0,
        ),
    );
}

function sourcePointFromClient(clientX: number, clientY: number, output: IRenderedScanCleanupOutput, rect: IScanCleanupDragRect) {
    // Back through the normalization the page is presented under, so a pointer
    // lands on the raster pixel the metadata is written in.
    return previewPointToSourceHalf(output.metadata, {
        x: (((clientX - rect.x) / rect.width) * output.placement.canvasWidthPx - output.placement.left) / output.placement.scaleX,
        y: (((clientY - rect.y) / rect.height) * output.placement.canvasHeightPx - output.placement.top) / output.placement.scaleY,
    });
}

function startContentDrag(event: PointerEvent, output: IScanCleanupContentOverlayOutput, handle: TScanCleanupContentHandle) {
    updateOverlayGeometry(true);
    const canvasClientRect = outputCanvasRects[output.metadata.half] ?? output.canvasClientRect;
    if (!output.contentRect || canvasClientRect.width <= 0 || canvasClientRect.height <= 0) {
        return;
    }
    const startRect = { ...output.contentRect };
    const manualContentBox = manualContentBoxes?.[output.metadata.half];
    const canonicalGeometry: IContentDragGeometry = {
        kind: 'content',
        half: output.metadata.half,
        value: manualContentBox ? { ...manualContentBox } : normalizePreviewContentBox(output.metadata, startRect),
    };
    const stageRect = currentStageRect();
    if (!stageRect) {
        return;
    }
    // The grabbed edge moves by the pointer's travel from the press, so a press
    // a few pixels off the handle's center never snaps the edge to the pointer.
    const pressPoint = sourcePointFromClient(event.clientX, event.clientY, output, canvasClientRect);
    const startEdge = contentHandleEdgePoint(startRect, handle);
    const started = dragTransaction.start(event, {
        canonicalGeometry,
        stageRect,
        fitScale: canvasClientRect.width / Math.max(1, output.placement.canvasWidthPx),
        update: (pointerEvent) => {
            const point = sourcePointFromClient(pointerEvent.clientX, pointerEvent.clientY, output, canvasClientRect);
            const edge =
                point && pressPoint
                    ? {
                          x: startEdge.x + point.x - pressPoint.x,
                          y: startEdge.y + point.y - pressPoint.y,
                      }
                    : null;
            return {
                kind: 'content',
                half: output.metadata.half,
                value: normalizePreviewContentBox(
                    output.metadata,
                    edge ? resizedContentRect(startRect, handle, edge, output.metadata) : startRect,
                ),
            };
        },
        commit: (geometry) => {
            if (geometry.kind === 'content') {
                emit('update:manualContentBox', geometry.half, geometry.value);
            }
        },
    });
    if (started) {
        captureDragOutputSnapshot();
        dragTransaction.move(event);
    }
}

function contentHandleEdgePoint(rect: IScanCleanupPixelRect, handle: TScanCleanupContentHandle) {
    return {
        x: handle.includes('w') ? rect.xPx : rect.xPx + rect.widthPx,
        y: handle.includes('n') ? rect.yPx : rect.yPx + rect.heightPx,
    };
}

function resizedContentRect(
    rect: IScanCleanupPixelRect,
    handle: TScanCleanupContentHandle,
    point: {
        x: number;
        y: number;
    },
    metadata: IScanCleanupPreviewMetadata,
) {
    const minimum = Math.max(1, Math.min(metadata.sourceRegion.widthPx, metadata.sourceRegion.heightPx) * 0.02);
    let left = rect.xPx;
    let top = rect.yPx;
    let right = rect.xPx + rect.widthPx;
    let bottom = rect.yPx + rect.heightPx;
    if (handle.includes('w')) {
        left = Math.min(right - minimum, point.x);
    }
    if (handle.includes('e')) {
        right = Math.max(left + minimum, point.x);
    }
    if (handle.includes('n')) {
        top = Math.min(bottom - minimum, point.y);
    }
    if (handle.includes('s')) {
        bottom = Math.max(top + minimum, point.y);
    }
    left = Math.max(0, left);
    top = Math.max(0, top);
    right = Math.min(metadata.sourceRegion.widthPx, right);
    bottom = Math.min(metadata.sourceRegion.heightPx, bottom);
    return clampPreviewRect(
        {
            xPx: left,
            yPx: top,
            widthPx: Math.max(minimum, right - left),
            heightPx: Math.max(minimum, bottom - top),
        },
        metadata.sourceRegion.widthPx,
        metadata.sourceRegion.heightPx,
    );
}

function nudgeContentBox(event: KeyboardEvent, output: IRenderedScanCleanupOutput, handle: TScanCleanupContentHandle) {
    if (!output.contentRect || !event.key.startsWith('Arrow')) {
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    const step = Math.max(
        1,
        Math.min(output.metadata.sourceRegion.widthPx, output.metadata.sourceRegion.heightPx) * (event.shiftKey ? 0.05 : 0.01),
    );
    const point = contentHandleEdgePoint(output.contentRect, handle);
    if (event.key === 'ArrowLeft') {
        point.x -= step;
    }
    if (event.key === 'ArrowRight') {
        point.x += step;
    }
    if (event.key === 'ArrowUp') {
        point.y -= step;
    }
    if (event.key === 'ArrowDown') {
        point.y += step;
    }
    emit(
        'update:manualContentBox',
        output.metadata.half,
        normalizePreviewContentBox(output.metadata, resizedContentRect(output.contentRect, handle, point, output.metadata)),
    );
}

function alignmentFromOffset(left: number, top: number, reference: ReturnType<typeof resolvePlacementDragReferenceRect>) {
    const relativeLeft = left - reference.originX;
    const relativeTop = top - reference.originY;
    const horizontal =
        reference.spanX <= 0 || relativeLeft / reference.spanX < 0.25 ? 'left' : relativeLeft / reference.spanX > 0.75 ? 'right' : 'center';
    const vertical =
        reference.spanY <= 0 || relativeTop / reference.spanY < 0.25 ? 'top' : relativeTop / reference.spanY > 0.75 ? 'bottom' : 'center';
    return vertical === 'center' && horizontal === 'center'
        ? ('center' as const)
        : (`${vertical}-${horizontal}` as TScanCleanupPageAlignment);
}

function resolvePlacementDragReferenceRect(metadata: IScanCleanupPreviewMetadata, retainedWidthPx: number, contentHeightPx: number) {
    const matchedCanvas = metadata.matchedCanvasContentWidthPx != null || metadata.matchedCanvasContentHeightPx != null;
    const originX = matchedCanvas ? metadata.appliedMargins.leftPx : 0;
    const originY = matchedCanvas ? metadata.appliedMargins.topPx : 0;
    const horizontalInsets = matchedCanvas ? metadata.appliedMargins.leftPx + metadata.appliedMargins.rightPx : 0;
    const verticalInsets = matchedCanvas ? metadata.appliedMargins.topPx + metadata.appliedMargins.bottomPx : 0;
    return {
        originX,
        originY,
        spanX: Math.max(0, metadata.canvasWidthPx - horizontalInsets - retainedWidthPx),
        spanY: Math.max(0, metadata.canvasHeightPx - verticalInsets - contentHeightPx),
    };
}

function resolveRetainedPlacementGeometry(output: IRenderedScanCleanupOutput) {
    const foldClipLeftPx = output.metadata.foldClipLeftPx ?? 0;
    const foldClipRightPx = output.metadata.foldClipRightPx ?? 0;
    const retainedWidthPx = Math.max(1, output.placement.contentWidthPx - foldClipLeftPx - foldClipRightPx);
    return {
        foldClipLeftPx,
        retainedWidthPx,
        reference: resolvePlacementDragReferenceRect(output.metadata, retainedWidthPx, output.placement.contentHeightPx),
    };
}

function startPlacementDrag(event: PointerEvent, output: IScanCleanupPlacementOverlayOutput) {
    // At navigation zoom dragging the cleaned page pans the viewport; placement
    // still moves via keyboard nudge or by dragging at fit zoom.
    if (canPanPreview.value) {
        return;
    }
    updateOverlayGeometry(true);
    const canvasClientRect = outputCanvasRects[output.metadata.half] ?? output.canvasClientRect;
    if (!matchPageSize || canvasClientRect.width <= 0 || canvasClientRect.height <= 0) {
        return;
    }
    const { foldClipLeftPx, reference: alignmentReference } = resolveRetainedPlacementGeometry(output);
    const initialRetainedLeft = output.placement.left + foldClipLeftPx;
    const canonicalGeometry: IPlacementDragGeometry = {
        kind: 'placement',
        half: output.metadata.half,
        alignment: output.alignment,
        left: output.placement.left,
        top: output.placement.top,
    };
    const stageRect = currentStageRect();
    if (!stageRect) {
        return;
    }
    const fitScale = canvasClientRect.width / Math.max(1, output.placement.canvasWidthPx);
    const started = dragTransaction.start(event, {
        canonicalGeometry,
        stageRect,
        fitScale,
        update: (pointerEvent, snapshot) => {
            const retainedLeft = Math.min(
                alignmentReference.originX + alignmentReference.spanX,
                Math.max(
                    alignmentReference.originX,
                    initialRetainedLeft + (pointerEvent.clientX - snapshot.pointerStart.x) / snapshot.fitScale,
                ),
            );
            const left = retainedLeft - foldClipLeftPx;
            const top = Math.min(
                alignmentReference.originY + alignmentReference.spanY,
                Math.max(
                    alignmentReference.originY,
                    output.placement.top + (pointerEvent.clientY - snapshot.pointerStart.y) / snapshot.fitScale,
                ),
            );
            return {
                kind: 'placement',
                half: output.metadata.half,
                alignment: alignmentFromOffset(retainedLeft, top, alignmentReference),
                left,
                top,
            };
        },
        commit: (geometry) => {
            if (geometry.kind === 'placement') {
                emit('update:placement', geometry.half, geometry.alignment);
            }
        },
    });
    if (started) {
        captureDragOutputSnapshot();
        dragTransaction.move(event);
    }
}

function finishPlacementDrag(event: PointerEvent) {
    const snapshot = dragTransaction.snapshot.value;
    dragTransaction.move(event);
    const draft = dragTransaction.draftGeometry.value;
    if (
        snapshot?.pointerId === event.pointerId &&
        snapshot.canonicalGeometry.kind === 'placement' &&
        draft?.kind === 'placement' &&
        draft.half === snapshot.canonicalGeometry.half &&
        draft.left === snapshot.canonicalGeometry.left &&
        draft.top === snapshot.canonicalGeometry.top
    ) {
        dragTransaction.cancel();
        return;
    }
    dragTransaction.finish(event);
}

function nudgePlacement(event: KeyboardEvent, output: IRenderedScanCleanupOutput) {
    if (!matchPageSize || !event.key.startsWith('Arrow')) {
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    const current = placementOverrides?.[output.metadata.half] ?? alignment;
    // `ink` is not on the nine-way compass. A nudge steps off it from the
    // compass position nearest to where the output was actually placed.
    const resolvedInkAlignment = () => {
        const { foldClipLeftPx, reference } = resolveRetainedPlacementGeometry(output);
        return alignmentFromOffset(output.placement.left + foldClipLeftPx, output.placement.top, reference);
    };
    const [vertical, horizontal = vertical] = (current === 'ink' ? resolvedInkAlignment() : current).split('-');
    const axes = ['left', 'center', 'right'] as const;
    const verticalAxes = ['top', 'center', 'bottom'] as const;
    let x = axes.indexOf(horizontal as (typeof axes)[number]);
    let y = verticalAxes.indexOf(vertical as (typeof verticalAxes)[number]);
    if (event.key === 'ArrowLeft') {
        x = Math.max(0, x - 1);
    }
    if (event.key === 'ArrowRight') {
        x = Math.min(2, x + 1);
    }
    if (event.key === 'ArrowUp') {
        y = Math.max(0, y - 1);
    }
    if (event.key === 'ArrowDown') {
        y = Math.min(2, y + 1);
    }
    const nextVertical = verticalAxes[y] ?? 'center';
    const nextHorizontal = axes[x] ?? 'center';
    const next = x === 1 && y === 1 ? 'center' : `${nextVertical}-${nextHorizontal}`;
    emit('update:placement', output.metadata.half, next as TScanCleanupPageAlignment);
}

// Check crop: a crop is edited in the cleaned view with the Zone Editor
// closed, so both follow and focus lands on the half's content box, a Tab
// from its handles. A page still being drawn has no box yet, so the request
// waits for its editable frame; turning the page drops it.
let pendingContentBoxFocus: TScanCleanupOutputHalf | null = null;
async function focusPendingContentBox() {
    const half = pendingContentBoxFocus;
    if (half === null) {
        return;
    }
    await nextTick();
    const boxes = [...(previewSurface.value?.querySelectorAll<HTMLElement>('.content-overlay') ?? [])];
    const label = contentGroupLabels.value[half];
    const target = boxes.find((box) => box.getAttribute('aria-label') === label) ?? boxes[0];
    if (target && previewEditsEnabled.value && pendingContentBoxFocus === half) {
        pendingContentBoxFocus = null;
        target.focus();
    }
}
function focusContentBox(half: TScanCleanupOutputHalf) {
    if (chosenViewMode.value !== 'cleaned') {
        emit('update:viewMode', 'cleaned');
    }
    emit('update:zoneEditing', false);
    pendingContentBoxFocus = half;
    void focusPendingContentBox();
}

defineExpose({
    focusContentBox,
    isDragging: () => dragTransaction.active.value,
    revealLatestFrame,
    scheduleDetailRequest,
});

const detailRequest = useTimeoutFn(
    () => {
        updateOverlayGeometry();
        const surfaceRect = previewSurface.value?.getBoundingClientRect();
        if (!surfaceRect) {
            return;
        }
        const quantizeDown = (value: number) => Math.floor(value * 64) / 64;
        const quantizeUp = (value: number) => Math.ceil(value * 64) / 64;
        const viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports'] = {};
        for (const output of renderedOutputs.value) {
            const canvasRect = outputCanvasRects[output.metadata.half];
            if (!canvasRect || canvasRect.width <= 0 || canvasRect.height <= 0) {
                continue;
            }
            const imageRect = {
                x: canvasRect.x + (output.placement.left / output.placement.canvasWidthPx) * canvasRect.width,
                y: canvasRect.y + (output.placement.top / output.placement.canvasHeightPx) * canvasRect.height,
                width: (output.placement.contentWidthPx / output.placement.canvasWidthPx) * canvasRect.width,
                height: (output.placement.contentHeightPx / output.placement.canvasHeightPx) * canvasRect.height,
            };
            const left = Math.max(0, Math.min(1, (surfaceRect.left - imageRect.x) / imageRect.width));
            const top = Math.max(0, Math.min(1, (surfaceRect.top - imageRect.y) / imageRect.height));
            const right = Math.max(left, Math.min(1, (surfaceRect.right - imageRect.x) / imageRect.width));
            const bottom = Math.max(top, Math.min(1, (surfaceRect.bottom - imageRect.y) / imageRect.height));
            if (right <= left || bottom <= top) {
                continue;
            }
            const xNormalized = quantizeDown(left);
            const yNormalized = quantizeDown(top);
            viewports[output.metadata.half] = {
                xNormalized,
                yNormalized,
                widthNormalized: Math.max(1 / 64, Math.min(1, quantizeUp(right)) - xNormalized),
                heightNormalized: Math.max(1 / 64, Math.min(1, quantizeUp(bottom)) - yNormalized),
                rotationDegrees: presentationResult.value?.pageMetadata.rotationDegrees ?? 0,
            };
        }
        if (Object.keys(viewports).length > 0) {
            emit('requestDetail', viewports);
        }
    },
    SCAN_CLEANUP_DETAIL_REQUEST_DEBOUNCE_MS,
    { immediate: false },
);

// Demand that arose while C was held runs when the hold ends.
let detailDeferredByHold = false;

function scheduleDetailRequest() {
    emit('invalidateDetail');
    requestDetailIfEligible();
}

function requestDetailIfEligible() {
    detailRequest.stop();
    if (compareHoldApplied.value) {
        detailDeferredByHold = true;
        return;
    }
    if (
        effectiveViewMode.value !== 'cleaned' ||
        lossless === true ||
        !presentationResult.value ||
        presentationResult.value.outputs.length === 0 ||
        !previewPresentationCurrent.value ||
        !displayedCleanedFrameCurrent.value ||
        loading ||
        isStalePage.value ||
        !detailDensityExceeded.value ||
        panGesture.value !== null ||
        dragTransaction.active.value ||
        dragOverlayBounds.width <= 0 ||
        dragOverlayBounds.height <= 0
    ) {
        return;
    }
    detailRequest.start();
}

// The C hold is transient: it neither invalidates detail tiles nor requests
// new ones, and only replays a request it deferred.
watch(compareHoldApplied, (held) => {
    if (held) {
        if (detailRequest.isPending.value) {
            detailRequest.stop();
            detailDeferredByHold = true;
        }
        return;
    }
    if (detailDeferredByHold) {
        detailDeferredByHold = false;
        requestDetailIfEligible();
    }
});
watch(
    [
        chosenViewMode,
        isStalePage,
        previewEffectiveZoom,
        devicePixelScale,
        () => previewPan.x,
        () => previewPan.y,
        panGesture,
        () => dragTransaction.active.value,
        () => loading,
        () => presentationResult.value?.pageNumber,
        previewPresentationCurrent,
        () => displayedCleanedFrame.value?.transitionKey,
    ],
    scheduleDetailRequest,
);

watch(
    () => dragTransaction.active.value,
    (active) => {
        if (!active) {
            dragOutputSnapshot.value = null;
            void nextTick(updateOverlayGeometry);
        }
    },
);
watch(
    // A replan may temporarily make the pinned frame read-only. A gesture
    // already captured on those exact pixels owns its snapshot until release.
    // Retiring the frame, changing user intent, hiding the editors or leaving
    // the page still aborts it.
    [() => pageNumber, () => resultPresentationKey, () => displayedCleanedFrame.value?.result, previewEditsShown],
    () => dragTransaction.cancel(),
);
watch(
    [previewTransformScale, () => presentationResult.value?.pageNumber],
    ([scale, currentPageNumber], [previousScale, previousPageNumber]) => {
        const scaleChanged = scale !== previousScale;
        const pageChanged = currentPageNumber !== previousPageNumber;
        void nextTick(() => {
            if (scaleChanged) {
                updateOutputFitAreaSizes();
            } else {
                updateOverlayGeometry();
            }
            if (pageChanged) {
                clampPreviewPan();
            }
        });
    },
);
const renderedOutputs = computed(() => {
    if (dragTransaction.active.value && dragOutputSnapshot.value) {
        return dragOutputSnapshot.value;
    }
    if (!presentationResult.value) {
        return [];
    }
    const outputs = presentationResult.value.outputs.map((output): IRenderedScanCleanupOutput => {
        const metadata = output.metadata;
        const placement = resolvePreviewMetadataPlacement(metadata);
        const imageStyle = toPreviewStyleRect(
            {
                xPx: 0,
                yPx: 0,
                widthPx: metadata.outputWidthPx,
                heightPx: metadata.outputHeightPx,
            },
            placement,
        );
        const marginBoundaryStyle = {
            left: `${(metadata.appliedMargins.leftPx / Math.max(1, metadata.canvasWidthPx)) * 100}%`,
            top: `${(metadata.appliedMargins.topPx / Math.max(1, metadata.canvasHeightPx)) * 100}%`,
            right: `${(metadata.appliedMargins.rightPx / Math.max(1, metadata.canvasWidthPx)) * 100}%`,
            bottom: `${(metadata.appliedMargins.bottomPx / Math.max(1, metadata.canvasHeightPx)) * 100}%`,
        };
        const manualContentRect = resolveNormalizedContentBox(metadata, manualContentBoxes?.[metadata.half]);
        const contentRect = manualContentRect ?? metadata.contentBox;
        const content = manualContentRect ? transformPreviewSourceHalfRect(metadata, contentRect) : transformPreviewContentBox(metadata);
        return {
            metadata,
            pixelUrl: displayedCleanedFrame.value?.urls[metadata.half] ?? '',
            placement,
            sourceCropStyle: toPreviewSourceCropStyle(metadata),
            imageStyle,
            marginBoundaryStyle,
            contentRect,
            contentStyle: content ? toPreviewStyleRect(content, placement) : null,
            canvasStyle: {},
        };
    });
    const ordered = readingOrder === 'rtl' && outputs.length > 1 ? outputs.reverse() : outputs;
    const sizes = resolvePreviewOutputFitSizes(
        ordered.map(
            (output) =>
                outputFitAreaSizes[output.metadata.half] ?? {
                    width: 0,
                    height: 0,
                },
        ),
        ordered.map((output) => ({
            width: output.placement.canvasWidthPx,
            height: output.placement.canvasHeightPx,
        })),
    );
    return ordered.map((output, index) => ({
        ...output,
        canvasStyle: {
            width: `${sizes[index]?.width ?? 0}px`,
            height: `${sizes[index]?.height ?? 0}px`,
        },
    }));
});

function activeStageRect() {
    return (
        dragTransaction.snapshot.value?.stageRect ??
        currentStageRect() ?? {
            x: 0,
            y: 0,
            width: dragOverlayBounds.width,
            height: dragOverlayBounds.height,
        }
    );
}

const contentOverlayOutputs = computed<IScanCleanupContentOverlayOutput[]>(() => {
    if (activeCutterDraft.value || zoneEditing) {
        return [];
    }
    const stageRect = activeStageRect();
    const draft = draftGeometry.value?.kind === 'content' ? draftGeometry.value : null;
    return renderedOutputs.value.flatMap((output) => {
        const canvasClientRect = outputCanvasRects[output.metadata.half] ?? {
            x: stageRect.x,
            y: stageRect.y,
            width: 0,
            height: 0,
        };
        const normalized = draft?.half === output.metadata.half ? draft.value : manualContentBoxes?.[output.metadata.half];
        const contentRect = resolveNormalizedContentBox(output.metadata, normalized) ?? output.contentRect;
        const transformed = normalized
            ? transformPreviewSourceHalfRect(output.metadata, contentRect)
            : transformPreviewContentBox(output.metadata);
        if (!contentRect || !transformed) {
            return [];
        }
        return [
            {
                ...output,
                canvasClientRect: { ...canvasClientRect },
                contentRect,
                style: toPreviewStyleRect(transformed, output.placement),
            },
        ];
    });
});

const placementOverlayOutputs = computed<IScanCleanupPlacementOverlayOutput[]>(() => {
    const stageRect = activeStageRect();
    if (!matchPageSize || activeCutterDraft.value || zoneEditing) {
        return [];
    }
    const draft = draftGeometry.value?.kind === 'placement' ? draftGeometry.value : null;
    return renderedOutputs.value.flatMap((output) => {
        const canvasClientRect = outputCanvasRects[output.metadata.half] ?? {
            x: stageRect.x,
            y: stageRect.y,
            width: 0,
            height: 0,
        };
        const active = draft?.half === output.metadata.half;
        const placement = active
            ? {
                  ...output.placement,
                  left: draft.left,
                  top: draft.top,
              }
            : output.placement;
        return [
            {
                ...output,
                active,
                alignment: active ? draft.alignment : (placementOverrides?.[output.metadata.half] ?? alignment),
                canvasClientRect: { ...canvasClientRect },
                canvasStyle: { inset: '0' },
                imageStyle: toPreviewStyleRect(
                    {
                        xPx: 0,
                        yPx: 0,
                        widthPx: output.metadata.outputWidthPx,
                        heightPx: output.metadata.outputHeightPx,
                    },
                    placement,
                ),
            },
        ];
    });
});

function placementAnchorPosition(axis: string, origin: number, span: number, contentSize: number) {
    const ratio = axis === 'left' || axis === 'top' ? 0 : axis === 'right' || axis === 'bottom' ? 1 : 0.5;
    return origin + (span + contentSize) * ratio;
}

const placementAnchors = computed(() => {
    const output = placementOverlayOutputs.value.find((candidate) => candidate.active);
    if (!output) {
        return outerPlacementAnchors;
    }
    const { reference, retainedWidthPx } = resolveRetainedPlacementGeometry(output);
    return outerPlacementAnchors.map((anchor) => {
        const axes = anchor.alignment.split('-');
        const vertical = axes[0] ?? 'center';
        const horizontal = axes[1] ?? vertical;
        return {
            alignment: anchor.alignment,
            style: {
                left: `${
                    (placementAnchorPosition(horizontal, reference.originX, reference.spanX, retainedWidthPx) /
                        Math.max(1, output.placement.canvasWidthPx)) *
                    100
                }%`,
                top: `${
                    (placementAnchorPosition(vertical, reference.originY, reference.spanY, output.placement.contentHeightPx) /
                        Math.max(1, output.placement.canvasHeightPx)) *
                    100
                }%`,
            },
        };
    });
});

function contentOverlayOutputFor(half: TScanCleanupOutputHalf) {
    const output = contentOverlayOutputs.value.find((candidate) => candidate.metadata.half === half);
    return output ? [output] : [];
}

function placementOverlayOutputFor(half: TScanCleanupOutputHalf) {
    const output = placementOverlayOutputs.value.find((candidate) => candidate.metadata.half === half);
    return output ? [output] : [];
}
// A pending Check crop focus lands once this page's editable frame is drawn.
watch([previewEditsEnabled, cleanedLayerVisible, contentOverlayOutputs], () => void focusPendingContentBox(), { flush: 'post' });
watch(
    () => pageNumber,
    () => {
        pendingContentBoxFocus = null;
    },
);
</script>

<style scoped src="./PreviewShell.css"></style>
<style scoped>
.preview-pane {
    --app-color-white: #fff;
}

.preview-status-icon {
    width: var(--app-control-icon-lg);
    height: var(--app-control-icon-lg);
}

:deep(.raw-preview),
:deep(.cutter-grab-handle) {
    display: flex;
    align-items: center;
}

:deep(.raw-preview) {
    position: relative;
    width: 100%;
    height: 100%;
    min-height: 0;
    justify-content: center;
}

:deep(.lossless-crop-overlay) {
    position: absolute;
    z-index: var(--app-z-local-raised);
    box-sizing: border-box;
    border: var(--app-hairline-height) solid var(--app-primary);
    background: color-mix(in srgb, var(--app-primary) 8%, transparent);
    pointer-events: none;
}

:deep(.placement-overlay-canvas) {
    position: absolute;
    pointer-events: none;
}

:deep(.cutter-control) {
    position: absolute;
    inset-block: 0;
    z-index: var(--app-z-local-raised);
    width: var(--app-space-9xl);
    border: 0;
    border-radius: var(--app-radius-md);
    background: transparent;
    cursor: col-resize;
    pointer-events: auto;
    touch-action: none;
    transform: translateX(-50%);
}

:deep(.cutter-control.is-refreshing) {
    opacity: var(--app-scan-preview-stale-opacity);
}

:deep(.cutter-control.is-horizontal) {
    inset-block: auto;
    width: auto;
    height: var(--app-space-9xl);
    transform: translateY(-50%);
}

:deep(.cutter-line.is-horizontal) {
    inset-block: auto;
    inset-block-start: 50%;
    inset-inline: 0;
    width: auto;
    height: var(--app-space-xs);
    transform: translateY(-50%);
}

:deep(.cutter-grab-handle.is-horizontal) {
    transform: translate(-50%, -50%) rotate(90deg);
}

:deep(.cutter-line) {
    position: absolute;
    inset-block: 0;
    inset-inline-start: 50%;
    width: var(--app-space-xs);
    background: var(--app-primary);
    box-shadow: 0 0 0 var(--app-hairline-height) var(--app-bg);
    transform: translateX(-50%);
    transition:
        background-color var(--app-transition-fast),
        width var(--app-transition-fast);
}

:deep(.cutter-control:hover .cutter-line),
:deep(.cutter-control:focus-visible .cutter-line) {
    width: var(--app-space-sm);
    background: var(--app-primary-hover);
}

:deep(.cutter-control.is-horizontal:hover .cutter-line),
:deep(.cutter-control.is-horizontal:focus-visible .cutter-line) {
    width: auto;
    height: var(--app-space-sm);
}

:deep(.cutter-grab-handle) {
    position: absolute;
    inset-inline-start: 50%;
    inset-block-start: 50%;
    width: var(--app-space-16xl);
    height: var(--app-space-13xl);
    justify-content: center;
    border: var(--app-hairline-height) solid var(--app-primary);
    border-radius: var(--app-radius-md);
    background: var(--app-bg);
    color: var(--app-primary);
    box-shadow: var(--app-shadow-sm);
    transform: translate(-50%, -50%);
}

:deep(.cutter-control:focus-visible) {
    outline: 2px solid var(--app-primary);
    outline-offset: var(--app-space-xs);
}

:deep(.cleaned-outputs) {
    display: grid;
    width: 100%;
    height: 100%;
    min-height: 0;
    grid-auto-columns: minmax(0, 1fr);
    grid-auto-flow: column;
}

:deep(.raw-preview img) {
    display: block;
    max-width: 100%;
    max-height: 100%;
    border-radius: var(--app-document-page-radius);
    object-fit: contain;
    box-shadow: var(--app-document-page-shadow);
}

:deep(.raw-preview .preview-pixel) {
    position: absolute;
    inset: 0;
    margin: auto;
}

:deep(.output-column) {
    box-sizing: border-box;
    display: flex;
    min-width: 0;
    min-height: 0;
    max-width: 100%;
    flex-direction: column;
    align-items: center;
    gap: var(--app-space-sm);
    padding-inline: calc(var(--app-space-3xl) / 2);
}

:deep(.output-fit-area) {
    display: grid;
    width: 100%;
    min-height: 0;
    flex: 1;
    place-items: center;
}

/* The final PDF and its cleaned preview use white paper even in dark
   mode. Keep the dark-on-white editor ink with the paper, not the chrome.
   The loading skeleton below uses the themed page surface. */
:deep(.uniform-canvas) {
    --paper-ink: var(--app-color-brand-700);

    position: relative;
    min-height: 0;
    flex: none;
    border: 0;
    border-radius: var(--app-document-page-radius);
    background: var(--app-color-white);
    box-shadow: var(--app-document-page-shadow);
    overflow: hidden;
}

.preview-skeleton-page {
    background: var(--app-document-page-bg);
}

.preview-skeleton-page .preview-skeleton-fill {
    animation: preview-skeleton-pulse 2s var(--app-ease-standard) infinite;
    position: absolute;
    inset: 0;
    width: auto;
    height: auto;
    background: var(--app-bg-accented);
    border-radius: inherit;
}

:deep(.placed-image),
:deep(.content-overlay),
:deep(.placement-control) {
    position: absolute;
    touch-action: none;
}

:deep(.placement-control),
:deep(.content-overlay),
:deep(.content-handle) {
    border: 0;
    background: transparent;
    pointer-events: auto;
}

:deep(.placed-image.is-draggable) {
    cursor: grab;
}

:deep(.placed-image.is-draggable:active) {
    cursor: grabbing;
}

:deep(.placed-image.is-drag-placeholder) {
    opacity: var(--app-scan-preview-stale-opacity);
}

:deep(.placement-control) {
    cursor: grab;
}

:deep(.placement-control.is-active) {
    box-shadow: var(--app-document-page-shadow);
    cursor: grabbing;
}

:deep(.placement-control:focus-visible),
:deep(.placed-image:focus-visible),
:deep(.content-overlay:focus-visible) {
    outline: var(--app-hairline-height) solid var(--paper-ink);
    outline-offset: var(--app-space-xs);
}

:deep(.placement-snap-anchor) {
    position: absolute;
    width: var(--app-space-sm);
    height: var(--app-space-sm);
    border: var(--app-hairline-height) solid var(--app-primary);
    border-radius: var(--app-radius-full);
    background: var(--app-bg);
    opacity: var(--app-scan-preview-stale-opacity);
    transform: translate(-50%, -50%);
}

:deep(.placement-snap-anchor.is-nearest) {
    background: var(--app-primary);
    opacity: 1;
}

:deep(.cleaned-image) {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: fill;
    pointer-events: none;
}

:deep(.fold-clipped-pixels),
:deep(.fold-clipped-pixels > .preview-pixel) {
    position: absolute;
    inset: 0;
}

:deep(.preview-detail-pixel) {
    position: absolute;
    pointer-events: none;
}

:deep(.preview-pixel) {
    transition: opacity var(--app-scan-preview-crossfade-duration);
}

:deep(.preview-pixel.is-incoming),
:deep(.preview-pixel.is-outgoing) {
    opacity: 0;
}

:deep(.preview-pixel.is-entering) {
    opacity: 1;
}

:deep(.margin-overlay),
:deep(.margin-boundary-overlay) {
    position: absolute;
    box-sizing: border-box;
    border: var(--app-hairline-height) solid var(--app-warning);
    pointer-events: none;
}

:deep(.margin-overlay) {
    inset: 0;
}

:deep(.margin-boundary-overlay) {
    z-index: var(--app-z-local-raised);
    border-radius: max(0px, calc(var(--app-document-page-radius) - var(--app-hairline-height)));
}

:deep(.content-overlay) {
    box-sizing: border-box;
    outline: var(--app-hairline-height) solid var(--paper-ink);
}

/* Keep the edge in place under the offset keyboard focus ring. */
:deep(.content-overlay:focus-visible) {
    box-shadow: 0 0 0 var(--app-hairline-height) var(--paper-ink);
}

/* Forced colors suppress shadows and can paint the divider as its
   background. System outlines preserve both guides without moving them. */
@media (forced-colors: active) {
    :deep(.content-overlay),
    :deep(.cutter-line) {
        outline: var(--app-hairline-height) solid Highlight;
    }
}

:deep(.content-overlay.is-pass-through) {
    pointer-events: none;
}

:deep(.content-handle) {
    --handle-offset: calc(-0.5 * var(--app-scan-content-handle-hit-size));

    position: absolute;
    width: var(--app-scan-content-handle-hit-size);
    height: var(--app-scan-content-handle-hit-size);
    padding: 0;
    touch-action: none;
}

:deep(.content-handle::after) {
    position: absolute;
    inset: 50% auto auto 50%;
    width: var(--app-space-9xl);
    height: var(--app-space-9xl);
    border: var(--app-hairline-height) solid var(--paper-ink);
    border-radius: var(--app-radius-xs);
    background: var(--app-color-white);
    content: '';
    opacity: 0;
    transform: translate(-50%, -50%);
    transition: opacity var(--app-transition-fast);
}

:deep(.content-handle.is-n),
:deep(.content-handle.is-s) {
    left: 50%;
    cursor: ns-resize;
    transform: translateX(-50%);
}

:deep(.content-handle.is-e),
:deep(.content-handle.is-w) {
    top: 50%;
    cursor: ew-resize;
    transform: translateY(-50%);
}

:deep(.content-handle.is-n),
:deep(.content-handle.is-ne),
:deep(.content-handle.is-nw) {
    top: var(--handle-offset);
}

:deep(.content-handle.is-s),
:deep(.content-handle.is-se),
:deep(.content-handle.is-sw) {
    bottom: var(--handle-offset);
}

:deep(.content-handle.is-e),
:deep(.content-handle.is-ne),
:deep(.content-handle.is-se) {
    right: var(--handle-offset);
}

:deep(.content-handle.is-w),
:deep(.content-handle.is-nw),
:deep(.content-handle.is-sw) {
    left: var(--handle-offset);
}

:deep(.content-handle.is-ne),
:deep(.content-handle.is-sw) {
    cursor: nesw-resize;
}

:deep(.content-handle.is-nw),
:deep(.content-handle.is-se) {
    cursor: nwse-resize;
}

:deep(.content-overlay:hover .content-handle::after),
:deep(.content-overlay:focus-within .content-handle::after),
:deep(.content-handle:focus-visible::after) {
    opacity: 1;
}

@media (hover: none) {
    :deep(.content-handle::after) {
        opacity: 1;
    }
}

.preview-error-disclosure {
    font-size: var(--app-text-size-body-sm);
    text-align: center;
}

.preview-error-detail {
    text-align: start;
}

.preview-error-disclosure > summary {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-3xl);
    border-radius: var(--app-radius-md);
    color: var(--app-text-toned);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
    list-style: none;
}

.preview-error-disclosure > summary::-webkit-details-marker {
    display: none;
}

.preview-error-disclosure > summary:hover {
    color: var(--app-text);
}

.preview-error-disclosure > summary:focus-visible {
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);
}

.preview-error-disclosure-caret {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    color: var(--app-text-dimmed);
    transition: transform var(--app-transition-standard);
}

.preview-error-disclosure[open] .preview-error-disclosure-caret {
    transform: rotate(90deg);
}

@media (prefers-reduced-motion: reduce) {
    .preview-error-disclosure-caret {
        transition: none;
    }
}

.preview-surface.is-disabled .preview-result-layer :deep(*),
.preview-surface.is-disabled .preview-empty-layer :deep(*) {
    pointer-events: none;
}

html[data-shell-layout='compact'] .preview-viewport-stage-slot :deep(.scan-cleanup-stable-width-value) {
    overflow: visible;
    white-space: normal;
    overflow-wrap: anywhere;
}

html[data-shell-layout='compact'] .preview-header :deep(button) {
    min-width: var(--app-compact-touch-target);
    min-height: var(--app-compact-touch-target);
}

@keyframes preview-skeleton-pulse {
    50% {
        opacity: 0.5;
    }
}

@media (prefers-reduced-motion: reduce) {
    .preview-skeleton-page .preview-skeleton-fill {
        animation: none;
    }
}
</style>
