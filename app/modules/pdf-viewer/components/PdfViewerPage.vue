<template>
    <div
        ref="pageContainer"
        class="page_container"
        role="group"
        :aria-label="t('pageOps.pageTarget', { page })"
        :aria-busy="showSkeleton && !rendered && !renderFailed ? 'true' : undefined"
        :class="{
            'page_container--spread-single': spreadSingle,
            'page_container--buffered': buffered,
            'page_container--rendered': rendered,
            'page_container--paint-hidden': paintMode === 'hidden',
        }"
        :data-page="page"
        :data-document-page-number="page"
        :data-page-visual="raster === null ? 'none' : 'ready'"
        :data-page-raster="raster ?? undefined"
        :style="[placeholderStyle ?? undefined, pageScaleStyle]"
        @click="handlePageClick"
    >
        <div
            class="page_canvas"
            :class="{ 'page_canvas--shell-owned': paintMode === 'shell-owned' }"
        >
            <div
                class="page_canvas__render-layer canvasWrapper"
                :class="{ 'document-page-visual--committed': raster !== null }"
            ></div>
            <div class="page_canvas__detail-layer"></div>
            <div
                class="page_selection_layer"
                aria-hidden="true"
            ></div>
            <DocumentPageSkeleton
                v-if="showSkeleton && raster === null && !renderFailed"
                :deferred="deferSkeleton"
                :padding="pageSkeletonPadding"
                :content-height="pageSkeletonContentHeight"
            />
            <div
                v-else-if="renderFailed"
                class="pdf-page-render-error"
                role="alert"
            >
                {{ renderErrorLabel }}
            </div>
        </div>
        <div class="text-layer textLayer"></div>
        <div class="annotation-layer annotationLayer"></div>
        <PdfAnnotationEditorLayer
            v-if="shouldMountAnnotationEditorLayer"
            :page-index="page - 1"
            :equalize-page-widths="equalizePageWidths"
        />
        <PdfImagePlacementOverlay
            :placement="placedImage"
            :busy="placedImageBusy"
            :equalize-page-widths="equalizePageWidths"
            @update-rect="emit('update-placed-image-rect', $event)"
            @finalize="emit('finalize-placed-image')"
            @cancel="emit('cancel-placed-image')"
        />
    </div>
</template>

<script setup lang="ts">
import DocumentPageSkeleton from '@app/components/document-viewer/DocumentPageSkeleton.vue';
import PdfAnnotationEditorLayer from '@app/modules/pdf-viewer/components/PdfAnnotationEditorLayer.vue';
import PdfImagePlacementOverlay from '@app/modules/pdf-viewer/components/PdfImagePlacementOverlay.vue';
import { clearPdfSelectionForLayerTeardown } from '@app/modules/pdf-viewer/engine/pdf-selection-cleanup/clearPdfSelectionForLayerTeardown';
import { shouldClearPdfPageSelection } from '@app/modules/pdf-viewer/engine/annotations/shouldClearPdfPageSelection';
import { usePdfSkeletonContext } from '@app/modules/pdf-viewer/runtime/skeleton/usePdfSkeletonInsets';
import type { IPdfImagePlacementDraft, IPdfImagePlacementRectUpdate } from '@app/types/pdfImagePlacement';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { TDocumentLivePagePaintMode } from '@app/modules/document-viewer/public/viewerRuntime';
import { buildPdfPageScaleStyle, type IPdfPageScale } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { syncPdfTextLayerTransformFromPageContainer } from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';
import { annotationEditorSurfaceKey } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';

interface IProps {
    page: TPageNumber;
    shouldShowSkeleton: (page: TPageNumber) => boolean;
    deferSkeleton?: boolean;
    paintMode?: TDocumentLivePagePaintMode;
    isPageRenderFailed: (page: TPageNumber) => boolean;
    renderErrorLabel?: string;
    spreadSingle?: boolean;
    buffered?: boolean;
    /** Painted and, when the viewport needs it, readable; a skeleton never covers a raster. */
    isPageRendered: (page: TPageNumber) => boolean;
    /** A committed raster, at the current scale or stretched from an older one. */
    pageRaster: (page: TPageNumber) => 'current' | 'stale' | null;
    getPageScale: (page: TPageNumber) => IPdfPageScale | null;
    getPagePlaceholderStyle: (page: TPageNumber) => Record<string, string> | null;
    openingPageFrameStyle?: Record<string, string> | null;
    placedImage?: IPdfImagePlacementDraft | null;
    placedImageBusy?: boolean;
    equalizePageWidths?: boolean;
}

const {
    page,
    shouldShowSkeleton,
    deferSkeleton = false,
    paintMode = 'visible',
    isPageRenderFailed,
    renderErrorLabel = '',
    spreadSingle = false,
    buffered = false,
    isPageRendered,
    pageRaster,
    getPageScale,
    getPagePlaceholderStyle,
    openingPageFrameStyle = null,
    placedImage = null,
    placedImageBusy = false,
    equalizePageWidths = false,
} = defineProps<IProps>();
const { t } = useTypedI18n();
const emit = defineEmits<{
    'page-container-mounted': [page: TPageNumber];
    'page-container-unmounted': [page: TPageNumber];
    'update-placed-image-rect': [payload: IPdfImagePlacementRectUpdate];
    'finalize-placed-image': [];
    'cancel-placed-image': [];
}>();
const pageContainer = useTemplateRef<HTMLElement>('pageContainer');
const showSkeleton = computed(() => shouldShowSkeleton(page));
const renderFailed = computed(() => isPageRenderFailed(page));
const rendered = computed(() => isPageRendered(page));
const raster = computed(() => pageRaster(page));
const placeholderStyle = computed(() => openingPageFrameStyle ?? getPagePlaceholderStyle(page));
const pageScaleStyle = computed(() => {
    const resolved = getPageScale(page);
    return resolved ? buildPdfPageScaleStyle(resolved) : undefined;
});

watch(
    () => [placeholderStyle.value?.width, placeholderStyle.value?.height] as const,
    () => {
        const container = pageContainer.value;
        if (container) {
            syncPdfTextLayerTransformFromPageContainer(container);
        }
    },
    { flush: 'post' },
);

const { scaledSkeletonPadding, scaledPageHeight, resolvePageSkeletonMetrics } = usePdfSkeletonContext();
const pageSkeletonMetrics = computed(() => resolvePageSkeletonMetrics(page));
const pageSkeletonPadding = computed(() => pageSkeletonMetrics.value?.padding ?? scaledSkeletonPadding.value ?? undefined);
const pageSkeletonContentHeight = computed(() => pageSkeletonMetrics.value?.height ?? scaledPageHeight.value ?? 760);

const annotationEditorSurface = inject(annotationEditorSurfaceKey, null);
const shouldMountAnnotationEditorLayer = computed(() => {
    if (!annotationEditorSurface) {
        return false;
    }
    if (annotationEditorSurface.activeTool.value !== 'none') {
        return true;
    }
    if (annotationEditorSurface.editingId.value !== null || annotationEditorSurface.selectedIds.value.size > 0) {
        return true;
    }
    const pageEntities = annotationEditorSurface.entitiesByPage.value.get(page - 1);
    if (pageEntities && pageEntities.length > 0) {
        return true;
    }
    return rendered.value && !buffered;
});

function handlePageClick(event: MouseEvent) {
    if (shouldClearPdfPageSelection(event.target)) {
        annotationEditorSurface?.clearSelection();
    }
}

onMounted(() => {
    emit('page-container-mounted', page);
});

onBeforeUnmount(() => {
    clearPdfSelectionForLayerTeardown({ target: pageContainer.value });
    emit('page-container-unmounted', page);
});
</script>

<style scoped>
/* Until an open knows its page shape the viewer shows only its background
   (behavior contract T5). The renderer may already have laid its pages out
   underneath at a scale it has not fitted, at the page it has not reached. */
.page_container--paint-hidden {
    visibility: hidden;
}

/* The opening shell is the sole visible page-frame owner until commit. Hide the
   underlying paper, shadow, and skeleton on every page (including neighbors)
   while keeping the page container laid out for measurement and overlays. */
.page_canvas--shell-owned {
    visibility: hidden;
}

.page_selection_layer {
    position: absolute;
    inset: 0;
    overflow: hidden;
    pointer-events: none;
    border-radius: inherit;
}

.page_container:not(.page_container--rendered) .page_selection_layer {
    opacity: 0;
    pointer-events: none;
}

.page_container[data-page-mutation-preview='rotation'] .page_selection_layer {
    visibility: hidden;
    pointer-events: none;
}

.page_selection_layer :deep(.page_selection_layer__svg) {
    display: block;
    width: 100%;
    height: 100%;
    pointer-events: none;
}

.page_selection_layer :deep(.page_selection_layer__path) {
    fill: var(--app-pdf-text-selection-bg);
    pointer-events: none;
}

.page_container :deep(.text-layer.selection-rendering ::selection) {
    background: transparent;
}

@media (forced-colors: active) {
    .page_selection_layer {
        display: none;
    }

    .page_container :deep(.text-layer.selection-rendering ::selection) {
        background: var(--app-pdf-text-selection-bg);
    }
}
</style>
