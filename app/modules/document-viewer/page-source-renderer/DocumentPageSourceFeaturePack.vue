<template>
    <div
        class="document-source-feature-pack"
        data-document-feature-pack="page-source"
        data-testid="document-page-source-viewer"
    >
        <div
            class="document-source-viewer__surface"
            :style="surfaceStyle"
        >
            <template
                v-for="pageNumber in mountedPages"
                :key="pageNumber"
            >
                <Teleport
                    v-if="getChassisOpeningShellTarget(pageNumber)"
                    :to="getChassisOpeningShellTarget(pageNumber)!"
                >
                    <DocumentPageSourcePageVisual v-bind="getPageVisualProps(pageNumber, true)" />
                </Teleport>
                <section
                    v-else
                    :ref="(element) => setPageElement(pageNumber, element)"
                    class="document-source-viewer__page"
                    :class="{
                        'document-source-viewer__page--hidden': isPagePaintHidden,
                    }"
                    :style="getPageStyle(pageNumber)"
                    :data-page-number="pageNumber"
                    :data-document-page-number="pageNumber"
                    :data-page-source-visual="presentation.getVisual(pageNumber)"
                    data-testid="document-page-source-page"
                >
                    <DocumentPageSourcePageVisual v-bind="getPageVisualProps(pageNumber)" />
                </section>
            </template>
        </div>
    </div>
</template>
<script setup lang="ts">
import { DETACHED_ZOOM_ACCESS, getZoomMode } from '@contracts/shared';
import DocumentPageSourcePageVisual from '@app/modules/document-viewer/page-source-renderer/DocumentPageSourcePageVisual.vue';
import type {
    IDocumentPageSourceFeaturePackEmit,
    IDocumentPageSourceFeaturePackProps,
} from '@app/modules/document-viewer/page-source-renderer/documentPageSourceFeaturePackState';
import { useDocumentPageSourceRuntime } from '@app/modules/document-viewer/page-source-renderer/useDocumentPageSourceRuntime';
import { injectDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';

defineOptions({ inheritAttrs: false });
const {
    continuousScroll = true,
    currentSearchResultIndex = -1,
    documentRevisionToken = null,
    isActive = true,
    isInteractionActive = undefined,
    isResizing = false,
    searchResults = [],
    src,
    viewMode = 'single',
    zoom = DETACHED_ZOOM_ACCESS,
} = defineProps<IDocumentPageSourceFeaturePackProps>();
const emit = defineEmits<IDocumentPageSourceFeaturePackEmit>();
const {
    activeOpenSurfaceGeneration,
    getChassisOpeningShellTarget,
    getPageStyle,
    loadGeneration,
    mountedPages,
    pageLayouts,
    presentation,
    setPageElement,
    surfaceStyle,
    viewerExpose,
} = useDocumentPageSourceRuntime({
    emit,
    readProps: () => ({
        continuousScroll,
        documentRevisionToken,
        isActive,
        isInteractionActive: isInteractionActive ?? isActive,
        isResizing,
        src,
        viewMode,
        zoom: zoom.state.kind === 'custom' ? zoom.state.scale : 1,
        zoomMode: getZoomMode(zoom.state),
    }),
    readZoom: () => zoom,
});
const viewerRuntime = injectDocumentViewerRuntime();
const isPagePaintHidden = computed(() => (viewerRuntime?.livePagePaintMode.value ?? 'visible') !== 'visible');
function shouldDeferSkeleton(pageNumber: number) {
    const visual = viewerRuntime?.openSurface.viewportSession.value.visual;
    return (
        visual?.kind === 'page' && visual.pageNumber === pageNumber && visual.presentation === 'skeleton' && visual.deferSkeleton === true
    );
}
function getPageVisualProps(pageNumber: number, hostOwnsSkeleton = false) {
    return {
        contentHeight: pageLayouts.value[pageNumber - 1]?.height ?? 760,
        currentSearchResultIndex,
        deferSkeleton: shouldDeferSkeleton(pageNumber),
        documentLoadGeneration: loadGeneration.value,
        errorMessage: presentation.getVisualError(pageNumber),
        errorPresentation: presentation.getVisualFailurePresentation(pageNumber),
        hostOwnsSkeleton,
        onRetry: () => presentation.retryPage(pageNumber),
        onSurfaceError: (surface: string, event: Event) => presentation.handleSurfaceError(pageNumber, surface, event),
        onSurfaceLoad: (surface: string, event: Event) => presentation.handleSurfaceLoad(pageNumber, surface, event),
        openSurfaceGeneration: activeOpenSurfaceGeneration.value,
        pageNumber,
        renderGeneration: presentation.getRenderGeneration(pageNumber),
        searchResults,
        surface: presentation.getSurface(pageNumber),
        visual: presentation.getVisual(pageNumber),
    };
}

defineExpose(viewerExpose);
</script>

<style scoped src="./DocumentPageSourceFeaturePack.css"></style>
