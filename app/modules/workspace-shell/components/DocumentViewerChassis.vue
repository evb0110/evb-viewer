<template>
    <div
        ref="chassisRoot"
        class="document-viewer-chassis"
        :data-open-surface-presentation="chassisAuthority.openSurface.snapshot.value.presentation"
        :data-open-surface-generation="chassisAuthority.openSurface.snapshot.value.generation"
        :data-open-surface-document-id="chassisAuthority.openSurface.snapshot.value.identity?.documentId ?? ''"
        :data-open-surface-document-revision="chassisAuthority.openSurface.snapshot.value.identity?.documentRevision ?? ''"
        :data-open-surface-has-opening-geometry="chassisAuthority.openSurface.snapshot.value.openingPageGeometry !== null"
        :data-open-surface-has-opening-frame="chassisAuthority.openSurface.snapshot.value.openingPageFrame !== null"
        :data-open-surface-opening-frame-page="chassisAuthority.openSurface.snapshot.value.openingPageFrame?.pageNumber ?? ''"
        :data-open-surface-opening-frame-owner="chassisAuthority.openSurface.snapshot.value.openingPageFrame?.ownerId ?? ''"
        :data-open-surface-has-geometry="chassisAuthority.openSurface.snapshot.value.geometry !== null"
        :data-open-surface-has-render="chassisAuthority.openSurface.snapshot.value.committedRender !== null"
        :data-open-surface-has-viewport="chassisAuthority.openSurface.snapshot.value.committedViewport !== null"
        :data-viewport-requested-page="chassisAuthority.openSurface.viewportSession.value.requestedPage"
        :data-viewport-committed-page="chassisAuthority.openSurface.viewportSession.value.committedPage ?? ''"
        :data-viewport-observed-page="chassisAuthority.openSurface.viewportSession.value.observedPage ?? ''"
        :data-viewport-lifecycle="chassisAuthority.openSurface.viewportSession.value.lifecycle"
        :data-viewport-staged-render-page="chassisAuthority.openSurface.viewportSession.value.stagedRenderFence?.pageNumber ?? ''"
        :data-viewport-staged-viewport-page="chassisAuthority.openSurface.viewportSession.value.stagedViewportFence?.pageNumber ?? ''"
        :data-viewport-visual-kind="chassisAuthority.openSurface.viewportSession.value.visual.kind"
        :data-viewport-visual-page="
            chassisAuthority.openSurface.viewportSession.value.visual.kind === 'page'
                ? chassisAuthority.openSurface.viewportSession.value.visual.pageNumber
                : ''
        "
        :data-viewport-visual-presentation="
            chassisAuthority.openSurface.viewportSession.value.visual.kind === 'page'
                ? chassisAuthority.openSurface.viewportSession.value.visual.presentation
                : ''
        "
        :data-chassis-current-page="chassisAuthority.currentPage.value"
        :data-chassis-resizing="isResizing === true"
        :aria-busy="isOpening ? 'true' : undefined"
        :data-area-zoom="areaZoom.armed.value ? 'armed' : areaZoom.isDragging.value ? 'dragging' : undefined"
        :class="{
            'document-viewer-chassis--fling-backdrop': hasViewportFlingBackdrop,
            'document-viewer-chassis--area-zoom': areaZoom.armed.value || areaZoom.isDragging.value,
        }"
    >
        <DocumentViewerFlingBackdrop v-if="hasViewportFlingBackdrop" />
        <DocumentViewportHost
            :tabindex="isCompactViewport && rendererKind === 'page-source' ? 0 : undefined"
            :viewport-id="viewportId"
            :set-viewport="chassisAuthority.bindViewportElement"
            :opening-page-shell="openingPageFrameAuthority.shell.value"
            :opening-page-visual="chassisAuthority.openingPageVisual.value"
            :set-opening-page="chassisAuthority.bindOpeningPageElement"
            :class="chassisAuthority.viewportClass.value"
            :style="chassisViewportStyle"
            :data-open-surface-phase="chassisAuthority.openSurface.snapshot.value.phase"
            @scroll="handleViewportScroll"
            @wheel="handleViewportWheel"
            @mousedown="handleViewportInteraction('mousedown', $event)"
            @mousemove="chassisAuthority.dispatchViewportEvent('mousemove', $event)"
            @mouseup="chassisAuthority.dispatchViewportEvent('mouseup', $event)"
            @mouseleave="chassisAuthority.dispatchViewportEvent('mouseleave')"
            @click="chassisAuthority.dispatchViewportEvent('click', $event)"
            @dblclick="chassisAuthority.dispatchViewportEvent('dblclick', $event)"
            @contextmenu="chassisAuthority.dispatchViewportEvent('contextmenu', $event)"
            @selectstart="chassisAuthority.dispatchViewportEvent('selectstart', $event)"
            @touch-double-tap="handleTouchDoubleTap"
        >
            <component
                :is="activeFeaturePack"
                ref="activeFeaturePackRef"
                v-bind="attrs"
                :mount-presentation="mountPresentation"
                :is-resizing="isResizing"
                :view-mode="viewMode"
                :view-rotation="viewRotation"
                :equalize-page-widths="equalizePageWidths"
                :continuous-scroll="continuousScroll"
                @update:total-pages="handleTotalPagesUpdate"
            />
        </DocumentViewportHost>
        <div
            v-if="areaZoom.armed.value && !areaZoom.isDragging.value"
            class="document-viewer-area-zoom-hint"
            role="status"
        >
            {{ t('zoom.zoomToAreaHint') }}
        </div>
        <div
            v-if="areaZoom.selectionRect.value"
            class="document-viewer-area-zoom-selection"
            data-area-zoom-selection
            :style="areaZoomSelectionStyle"
        />
    </div>
</template>

<script lang="ts">
import { defineAsyncComponent, type Component } from 'vue';
import { workspaceViewerFeatureChunkLoaders } from '@app/modules/workspace-shell/viewers/workspaceViewerFeatureChunkLoaders';

type TDocumentViewerRendererKind = 'pdf' | 'page-source';

const PdfFeaturePack = defineAsyncComponent(() =>
    workspaceViewerFeatureChunkLoaders.pdf().then((componentModule) => componentModule.PdfViewer),
) as Component;
const DocumentPageSourceFeaturePack = defineAsyncComponent(() =>
    workspaceViewerFeatureChunkLoaders['page-source']().then((componentModule) => componentModule.default),
) as Component;
const featurePacks: Record<TDocumentViewerRendererKind, Component> = {
    pdf: PdfFeaturePack,
    'page-source': DocumentPageSourceFeaturePack,
};
const viewportIds: Record<TDocumentViewerRendererKind, string | undefined> = {
    pdf: 'pdf-viewer',
    'page-source': undefined,
};
</script>

<script setup lang="ts">
import { useCompactViewport } from '@app/composables/useCompactViewport';
import { immersiveScrollSampleKey } from '@app/modules/workspace-shell/composables/useImmersiveScrollChrome';
import { useResizeObserver } from '@vueuse/core';
import {
    DETACHED_ZOOM_ACCESS,
    FIT_WIDTH_ZOOM_STATE,
    getZoomMode,
    type IZoomStateAccess,
    type TPdfViewMode,
    type TPdfViewRotation,
} from '@contracts/shared';
import { getHostCapability } from '@app/utils/getHostCapability';
import { createDocumentViewerExposeForwarder } from '@app/modules/workspace-shell/viewers/createDocumentViewerExposeForwarder';
import {
    injectDocumentOpenSurfaceSession,
    isDocumentOpenEmptySurfaceTransition,
    resolveDocumentOpenSurfaceViewportPolicy,
} from '@app/modules/document-viewer/public/openSurface';
import {
    createDocumentViewerRuntime,
    documentViewerRuntimeKey,
    DocumentViewportHost,
    createDocumentOpeningPageFrame,
    readScrollbarGutterThickness,
    resolveDocumentPinchZoomDeltaPx,
    useDocumentAreaZoomGesture,
} from '@app/modules/document-viewer/public/viewerRuntime';
import { observeDocumentViewportWheelInteraction } from '@app/modules/document-viewer/public/viewportWritePort';
import type { TDocumentPageSourceKind } from '@app/modules/document-viewer/public/pageSource';
import type { IDocumentWheelInteraction } from '@app/modules/document-viewer/public/viewerRuntime';
import DocumentViewerFlingBackdrop from '@app/modules/workspace-shell/components/DocumentViewerFlingBackdrop.vue';
import { usePdfOpeningDimensionRoundStep } from '@app/modules/pdf-viewer/public/outputScale';
import { createPdfPageNavigationRequest } from '@app/modules/pdf-viewer/public/viewerState';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/public/viewerTypes';

defineOptions({ inheritAttrs: false });

const {
    sourceKind,
    rendererKind = 'pdf',
    mountPresentation,
    isResizing,
    viewMode = undefined,
    viewRotation = undefined,
    equalizePageWidths = undefined,
    continuousScroll = undefined,
} = defineProps<{
    sourceKind: TDocumentPageSourceKind;
    rendererKind?: TDocumentViewerRendererKind;
    mountPresentation?: boolean;
    isResizing?: boolean;
    viewMode?: TPdfViewMode | undefined;
    viewRotation?: TPdfViewRotation | undefined;
    equalizePageWidths?: boolean | undefined;
    continuousScroll?: boolean | undefined;
}>();
const sourceKindRef = computed(() => sourceKind);
const attrs = useAttrs();

const activeFeaturePackRef = shallowRef<Record<PropertyKey, unknown> | null>(null);
const { isCompactViewport } = useCompactViewport();
const viewportId = computed(() => viewportIds[rendererKind]);
const activeFeaturePack = computed(() => featurePacks[rendererKind]);
const openingFrameLayoutRevision = ref(0);
const documentOpenSurface = injectDocumentOpenSurfaceSession();
if (!documentOpenSurface) {
    throw new Error('DocumentViewerChassis requires the host-owned document open surface session');
}
const chassisAuthority = createDocumentViewerRuntime(sourceKindRef, documentOpenSurface);
const { t } = useTypedI18n();
const chassisRoot = useTemplateRef<HTMLElement>('chassisRoot');
// The drag belongs to the chassis so PDF and page-source views share it; the
// mounted renderer turns the finished area into its own zoom and anchor.
const areaZoom = useDocumentAreaZoomGesture({
    root: chassisRoot,
    viewport: chassisAuthority.viewportElement,
    observeInteraction: () =>
        chassisAuthority.viewportWritePort.observeUserInteraction(chassisAuthority.viewportElement.value ?? undefined),
    zoomToArea: (area) => {
        const zoomToViewportRect = activeFeaturePackRef.value?.zoomToViewportRect;
        return typeof zoomToViewportRect === 'function' && zoomToViewportRect(area) === true;
    },
});
const areaZoomSelectionStyle = computed(() => {
    const rect = areaZoom.selectionRect.value;
    return rect
        ? {
              transform: `translate(${String(rect.x)}px, ${String(rect.y)}px)`,
              width: `${String(rect.width)}px`,
              height: `${String(rect.height)}px`,
          }
        : undefined;
});
const publishImmersiveScroll = inject(immersiveScrollSampleKey, undefined);
function handleViewportScroll(event: Event) {
    const port = chassisAuthority.viewportWritePort;
    const before = port.interactionEpochSignal.value;
    chassisAuthority.dispatchViewportEvent('scroll', event);
    const viewport = chassisAuthority.viewportElement.value;
    if (viewport && publishImmersiveScroll) {
        publishImmersiveScroll({
            top: viewport.scrollTop,
            max: Math.max(0, viewport.scrollHeight - viewport.clientHeight),
            interactionEpoch: port.interactionEpochSignal.value,
            baselineOnly: port.interactionEpochSignal.value <= before,
        });
    }
}

function handleViewportWheel(interaction: IDocumentWheelInteraction) {
    // Physical scrolling must fence pending authored restores before the
    // browser mutates scrollTop. The inertial tail of a gesture that a newer
    // command superseded is not physical input and reaches no renderer.
    const viewport = chassisAuthority.viewportElement.value;
    const owner = observeDocumentViewportWheelInteraction(chassisAuthority.viewportWritePort, interaction, viewport ?? undefined);
    if (owner === 'command-residue') {
        return;
    }
    // The live PDF track moves with the pinch. Scrolling it here too would
    // pan twice and force a new reading position on every touchmove.
    const opening = openingPageFrameAuthority.shell.value;
    if (interaction.intent === 'zoom' && interaction.pinch && viewport && (opening || rendererKind === 'page-source')) {
        // Horizontal overflow can be locked while a narrower page fits inside a
        // wider document track; skip lateral pinch pan while locked so it never
        // drifts off-center into another page's scroll range. Route the pan
        // through the write port so its scroll event stays part of the gesture.
        const isHorizontalLocked = typeof getComputedStyle === 'function' && getComputedStyle(viewport).overflowX === 'hidden';
        const panX = isHorizontalLocked ? 0 : interaction.pinch.panBy.x;
        const panY = interaction.pinch.panBy.y;
        if (panX !== 0 || panY !== 0) {
            chassisAuthority.viewportWritePort.apply(viewport, {
                intent: chassisAuthority.viewportWritePort.beginIntent('touch-pinch-pan'),
                reason: 'touch-pinch-pan',
                ...(panX !== 0 ? { left: viewport.scrollLeft + panX } : {}),
                ...(panY !== 0 ? { top: viewport.scrollTop + panY } : {}),
            });
        }
    }
    if (interaction.intent === 'zoom' && opening) {
        interaction.event.preventDefault();
        openingPageFrameAuthority.zoomOpeningShell(interaction);
        return;
    }
    chassisAuthority.dispatchViewportWheel(interaction);
}

const TOUCH_DOUBLE_TAP_ZOOM_FACTOR = 1.85;

function handleTouchDoubleTap(point: { clientX: number; clientY: number; timeStamp: number }) {
    const zoom = readZoom();
    if (zoom === DETACHED_ZOOM_ACCESS) {
        return;
    }
    if (zoom.state.kind === 'custom') {
        zoom.set(FIT_WIDTH_ZOOM_STATE);
        return;
    }
    const deltaPx = resolveDocumentPinchZoomDeltaPx(1, TOUCH_DOUBLE_TAP_ZOOM_FACTOR);
    handleViewportWheel({
        deltaPx,
        intent: 'zoom',
        event: {
            cancelable: false,
            clientX: point.clientX,
            clientY: point.clientY,
            defaultPrevented: false,
            deltaX: 0,
            deltaY: deltaPx,
            timeStamp: point.timeStamp,
            preventDefault: () => {},
        },
    });
}

function handleViewportInteraction(type: 'mousedown', event: Event) {
    chassisAuthority.viewportWritePort.observeUserInteraction(chassisAuthority.viewportElement.value ?? undefined);
    chassisAuthority.dispatchViewportEvent(type, event);
}
// The view's zoom owner, passed through to the feature pack as it is.
const readZoom = () => (attrs.zoom as IZoomStateAccess | undefined) ?? DETACHED_ZOOM_ACCESS;
function readZoomPolicy() {
    const { state } = readZoom();
    return {
        fitMode: state.kind === 'fit' ? state.axis : ('width' as const),
        zoom: state.kind === 'custom' ? state.scale : 1,
        zoomMode: getZoomMode(state),
    };
}
function readOpeningViewportSize() {
    const viewport = chassisAuthority.viewportElement.value;
    const viewportWidth = viewport?.clientWidth ?? 0;
    const viewportHeight = viewport?.clientHeight ?? 0;
    if (viewportWidth > 0 && viewportHeight > 0) {
        return {
            width: viewportWidth,
            height: viewportHeight,
        };
    }
    const visibleHost = viewport?.closest<HTMLElement>('.workspace-viewer-host');
    const hostRect = visibleHost?.getBoundingClientRect();
    return {
        width: hostRect?.width ?? 0,
        height: hostRect?.height ?? 0,
    };
}
const pdfOpeningDimensionRoundStep = usePdfOpeningDimensionRoundStep();
const openingPageFrameAuthority = createDocumentOpeningPageFrame({
    instanceId: chassisAuthority.instanceId,
    openSurface: documentOpenSurface,
    readLayoutRevision: () => openingFrameLayoutRevision.value,
    readPolicy: () => ({
        ...readZoomPolicy(),
        viewMode: viewMode === 'facing' || viewMode === 'facing-first-single' ? viewMode : ('single' as const),
        continuousScroll: continuousScroll !== false,
        viewRotation,
        equalizePageWidths: equalizePageWidths === true,
    }),
    readViewportSize: readOpeningViewportSize,
    readViewport: () => chassisAuthority.viewportElement.value,
    readDimensionRoundStep: () => pdfOpeningDimensionRoundStep.value,
    readZoom,
});
const openingFrameResizeTargets = computed(() => {
    const viewport = chassisAuthority.viewportElement.value;
    if (!viewport) {
        return [];
    }
    const layoutHost = viewport.closest<HTMLElement>('.workspace-viewer-host');
    return layoutHost ? [viewport, layoutHost] : [viewport];
});
const scrollbarWidth = ref(0);
useResizeObserver(openingFrameResizeTargets, () => {
    const viewport = chassisAuthority.viewportElement.value;
    scrollbarWidth.value = viewport ? readScrollbarGutterThickness(viewport) : 0;
    openingFrameLayoutRevision.value += 1;
});
watch(
    () => chassisAuthority.viewportElement.value,
    (viewport) => {
        if (!viewport || typeof ResizeObserver === 'undefined') {
            openingFrameLayoutRevision.value += 1;
        }
    },
    {
        flush: 'post',
        immediate: true,
    },
);
// The host knows when a wheel scroll sequence is live. Without it the write
// port infers that from packet timing, which a busy main thread distorts.
const unsubscribeWheelScrollSequenceChange = getHostCapability().onWheelScrollSequenceChange((boundary) => {
    chassisAuthority.viewportWritePort.observeWheelScrollSequence(boundary);
});
onBeforeUnmount(() => {
    // The view is gone. A pane relocation moves it under Teleport instead.
    chassisAuthority.viewportWritePort.retire();
    unsubscribeWheelScrollSequenceChange();
});
const isOpening = computed(() => isDocumentOpenEmptySurfaceTransition(chassisAuthority.openSurface.snapshot.value));

watch(
    [
        () => chassisAuthority.openSurface.snapshot.value.generation,
        () => chassisAuthority.openSurface.snapshot.value.identity?.documentId ?? '',
        () => chassisAuthority.openSurface.snapshot.value.phase,
        () => chassisAuthority.openSurface.snapshot.value.openingPageGeometry,
        () => chassisAuthority.openSurface.navigationTicket.value,
        () => readZoom().state,
        () => viewMode,
        () => viewRotation,
        () => equalizePageWidths,
        () => continuousScroll,
        () => rendererKind,
        // Frame preparation needs a measurable viewport. When geometry is already
        // known before this chassis lays out, the first attempt has nothing to
        // measure, so the layout revision is the retry signal that lands the frame.
        () => openingFrameLayoutRevision.value,
    ],
    ([generation]) => {
        openingPageFrameAuthority.prepareOpeningPageFrame(generation);
    },
    {
        flush: 'sync',
        immediate: true,
    },
);
const chassisViewportStyle = computed(() => {
    const policy = resolveDocumentOpenSurfaceViewportPolicy(chassisAuthority.openSurface.snapshot.value);
    const locked = policy.overflow === 'hidden' || chassisAuthority.viewportWritePort.userScrollSuppressed.value;
    // Chromium gives the compositor and scrollLeft different right limits for
    // empty stable gutters. Keep the mirror outside the scroll range and reserve
    // one real scrollbar even when a wide, short page fits vertically.
    const mirror = rendererKind === 'pdf' && !locked ? scrollbarWidth.value : 0;
    return [
        chassisAuthority.viewportStyle.value,
        {
            overflowX: locked ? 'hidden' : undefined,
            overflowY: locked ? 'hidden' : mirror ? 'scroll' : undefined,
            scrollbarGutter: mirror ? 'stable' : policy.scrollbarGutter,
            borderInlineStart: mirror ? `${mirror}px solid transparent` : undefined,
            '--document-open-surface-margin': policy.committedMargin === null ? undefined : `${String(policy.committedMargin)}px`,
        },
    ];
});
provide(documentViewerRuntimeKey, chassisAuthority);
// The backdrop's row geometry follows every zoom and pane resize; the chassis
// reads only whether there is one, and the backdrop reads the rest itself.
const hasViewportFlingBackdrop = computed(() => chassisAuthority.viewportFlingBackdrop.value !== null);

function handleTotalPagesUpdate(pageCount: number) {
    chassisAuthority.pageCount.value = Math.max(0, Math.trunc(pageCount));
    if (chassisAuthority.pageCount.value > 0) {
        chassisAuthority.openSurface.metadataReady(chassisAuthority.pageCount.value);
    }
}

// Navigation belongs to the stable chassis, so commands remain durable while
// the async feature pack is absent or swapping. When a renderer is mounted it
// must also project that request into the viewport; recording the requested
// page alone does not create or commit a scroll intent. The shell reads the
// source feature packs bind here, and their page count, live.
defineExpose(
    createDocumentViewerExposeForwarder(activeFeaturePackRef, {
        getPageSource: () => chassisAuthority.source.value,
        getPageCount: () => chassisAuthority.pageCount.value,
        getCurrentPage: () => chassisAuthority.currentPage.value,
        getReaderInteractionEpoch: () => chassisAuthority.viewportWritePort.interactionEpochSignal.value,
        observeReaderCommand: () =>
            chassisAuthority.viewportWritePort.observeUserInteraction(chassisAuthority.viewportElement.value ?? undefined),
        toggleAreaZoom: areaZoom.toggle,
        scrollToPage: (pageNumber: number, options?: IScrollToPageOptions) => {
            const request = createPdfPageNavigationRequest(pageNumber, options);
            chassisAuthority.navigate(request);
        },
    }),
);
</script>

<style scoped>
.document-viewer-chassis {
    position: relative;
    display: flex;
    width: 100%;
    height: 100%;
}

[data-document-viewer-chassis-viewport] {
    position: relative;
    display: block;
    box-sizing: border-box;
    flex: 1;
    min-width: 0;
    height: 100%;
    padding: 0;
    gap: 0;
    background: var(--app-document-viewer-bg);

    /* The viewport authority is the only owner of document position. Chromium's
       scroll anchoring must not move the track while an async feature pack
       replaces provisional geometry with its live page layout. */
    overflow-anchor: none;
}

html[data-shell-layout='compact'] [data-document-viewer-chassis-viewport] {
    padding-block-start: var(--app-compact-topbar-inset);
    scroll-padding-block-start: var(--app-compact-topbar-inset);
}

html[data-shell-layout='compact'] [data-document-viewer-chassis-viewport]:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

/* Reserve the scrollbar gutter for the opening skeleton. Keep this default
   below the renderer's fit rules regardless of stylesheet load order. */
:where([data-document-viewer-chassis-viewport]) {
    overflow: auto;
}

/* Armed or dragging, every surface under the pointer shows the zoom cursor.
   The text-selection and hand modes lock their cursors at (0,3,0); this is (0,4,0). */
.document-viewer-chassis.document-viewer-chassis--area-zoom[data-area-zoom],
.document-viewer-chassis.document-viewer-chassis--area-zoom[data-area-zoom] :deep(*) {
    /* css-important-allow: text layers, links, annotation handles and the hand tool lock their own cursors; the armed zoom owns the pointer over all of them. */
    cursor: zoom-in !important;

    /* An armed finger drag draws the area instead of panning. */
    touch-action: none;
}

.document-viewer-area-zoom-selection {
    position: absolute;
    top: 0;
    left: 0;
    z-index: var(--app-z-pdf-selection-overlay);
    box-sizing: border-box;
    border: var(--app-hairline-height) solid var(--app-primary);
    border-radius: var(--app-radius-xs);
    background: color-mix(in oklab, var(--app-primary) 12%, transparent);
    pointer-events: none;
}

.document-viewer-area-zoom-hint {
    position: absolute;
    top: var(--app-space-3xl);
    left: 50%;
    z-index: var(--app-z-pdf-selection-overlay);
    max-width: calc(100% - var(--app-space-12xl));
    padding: var(--app-space-sm) var(--app-space-3xl);
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-full);
    background: var(--app-bg-elevated);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body-sm);
    line-height: 1.2;
    text-align: center;
    box-shadow: var(--app-shadow-popup);
    transform: translateX(-50%);
    pointer-events: none;
}

/* The fling backdrop paints the viewer background and the page shells behind
   the viewport, so tiles the compositor has not rasterized yet stay
   transparent instead of drawing the viewport's own background. */
.document-viewer-chassis--fling-backdrop > [data-document-viewer-chassis-viewport] {
    background: transparent;
}
</style>
