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
                v-for="entry in mountedPageEntries"
                :key="entry.pageNumber"
            >
                <Teleport
                    v-if="entry.chassisTarget"
                    :to="entry.chassisTarget"
                >
                    <DocumentPageSourcePageVisual v-bind="getPageVisualProps(entry.pageNumber, true)" />
                </Teleport>
                <section
                    v-else
                    :ref="(element) => setPageElement(entry.pageNumber, element)"
                    class="document-source-viewer__page"
                    :class="{
                        'document-source-viewer__page--hidden': isPagePaintHidden,
                    }"
                    :style="getPageStyle(entry.pageNumber)"
                    :data-page-number="entry.pageNumber"
                    :data-document-page-number="entry.pageNumber"
                    :data-page-source-visual="presentation.getVisual(entry.pageNumber)"
                    data-testid="document-page-source-page"
                >
                    <DocumentPageSourcePageVisual v-bind="getPageVisualProps(entry.pageNumber)" />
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
import type { IDocumentPageSourceSearchMatchEntry } from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceSearchHighlights';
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
const mountedPageEntries = computed(() =>
    mountedPages.value.map((pageNumber) => ({
        pageNumber,
        chassisTarget: getChassisOpeningShellTarget(pageNumber),
    })),
);
const isPagePaintHidden = computed(() => (viewerRuntime?.livePagePaintMode.value ?? 'visible') !== 'visible');
const EMPTY_SEARCH_MATCH_ENTRIES: readonly IDocumentPageSourceSearchMatchEntry[] = Object.freeze([]);
const searchResultsByPageIndex = computed<ReadonlyMap<number, readonly IDocumentPageSourceSearchMatchEntry[]>>(() => {
    const byPage = new Map<number, IDocumentPageSourceSearchMatchEntry[]>();
    searchResults.forEach((result, resultIndex) => {
        const entry: IDocumentPageSourceSearchMatchEntry = { result, resultIndex };
        const existing = byPage.get(result.pageIndex);
        if (existing) {
            existing.push(entry);
        } else {
            byPage.set(result.pageIndex, [entry]);
        }
    });
    return byPage;
});
const currentSearchResultPageIndex = computed(() =>
    currentSearchResultIndex >= 0 ? (searchResults[currentSearchResultIndex]?.pageIndex ?? -1) : -1,
);
function shouldDeferSkeleton(pageNumber: number) {
    const visual = viewerRuntime?.openSurface.viewportSession.value.visual;
    return (
        visual?.kind === 'page' && visual.pageNumber === pageNumber && visual.presentation === 'skeleton' && visual.deferSkeleton === true
    );
}
function getPageVisualProps(pageNumber: number, hostOwnsSkeleton = false) {
    const pageIndex = pageNumber - 1;
    return {
        contentHeight: pageLayouts.value[pageIndex]?.height ?? 760,
        currentSearchResultIndex: currentSearchResultPageIndex.value === pageIndex ? currentSearchResultIndex : -1,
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
        searchResults: searchResultsByPageIndex.value.get(pageIndex) ?? EMPTY_SEARCH_MATCH_ENTRIES,
        surface: presentation.getSurface(pageNumber),
        visual: presentation.getVisual(pageNumber),
    };
}

defineExpose(viewerExpose);
</script>

<style scoped src="./DocumentPageSourceFeaturePack.css"></style>
