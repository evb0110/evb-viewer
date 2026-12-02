import {describe, expect, it} from 'vitest';
import {computed, effectScope, nextTick, ref} from 'vue';
import {DEFAULT_SETTINGS} from '@contracts/settings';
import type {ISettingsData} from '@contracts/shared';
import {DEFAULT_ANNOTATION_SETTINGS} from '@app/constants/annotationDefaults';
import {useWorkspaceViewerDefaults} from '@app/modules/workspace-shell/composables/useWorkspaceViewerDefaults';
import {resolveDocumentPageDisplayLayoutsBounded} from '@app/modules/document-viewer/page-source-renderer/useDocumentPageSourceRuntime';
import {createExplicitPageSelection, createRangePageSelection} from '@contracts/pageNumbers';
import {isPageSelected, pageSelectionCount} from '@app/utils/pdfPageSelection';
import type {IPageIdentityDelta} from '@contracts/electronApiPageOps';
import {useWorkspaceViewerShellState} from '@app/modules/workspace-shell/composables/useWorkspaceViewerShellState';
import {createDocumentOpenSurfaceSession, type IDocumentPageSource} from '@app/modules/document-viewer/public';
import type {IPdfDocument} from '@app/types/pdfDocument';
import {cast} from '@tests/helpers/cast';

// The chassis a view mounts, reporting the page count of what it shows.
function mountViewerWithPageCount(state: ReturnType<typeof useWorkspaceViewerShellState>, pageCount: number) {
    const count = ref(pageCount);
    state.djvuViewerRef.value = {
        getViewerContainer: () => null,
        scrollToPage: () => undefined,
        getPageCount: () => count.value,
    };
    return count;
}

describe('workspace viewer shell state', () => {
    it('derives compatibility modes from one authoritative discriminated state', () => {
        const surface = createDocumentOpenSurfaceSession();
        surface.begin(
            {
                documentId: 'scan.pdf',
                documentRevision: 'revision-1',
            },
            null,
            1,
        );
        const state = useWorkspaceViewerShellState(
            {
                surfaceMode: 'reader',
                currentPage: 42,
                zoom: 1.5,
                zoomMode: 'fit-width',
                fitMode: 'height',
                viewMode: 'single',
                showSidebar: false,
                sidebarTab: 'search',
                sidebarWidth: 396,
                continuousScroll: true,
            },
            surface,
        );
        // The view's page is the page its surface reports.
        surface.observeViewportPage(42);

        expect(state.zoomState.value).toEqual({
            kind: 'fit',
            axis: 'width',
        });
        expect(state.fitMode.value).toBe('width');
        expect(state.sidebarTab.value).toBe('search');
        expect(state.currentPage.value).toBe(42);

        state.setZoomState({kind: 'custom', scale: 2});
        expect(state.zoomState.value).toEqual({
            kind: 'custom',
            scale: 2,
        });

        expect(state.zoomMode.value).toBe('custom');
        state.setZoomState({kind: 'fit', axis: 'height'});
        expect(state.zoomState.value).toEqual({
            kind: 'fit',
            axis: 'height',
        });
    });

    it('keeps the toolbar at the runtime layout zoom when activation yields after reset', async () => {
        const scope = effectScope();
        try {
            const setup = scope.run(() => {
                const state = useWorkspaceViewerShellState(
                    {
                        surfaceMode: 'reader',
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: 'fit-width',
                        fitMode: 'width',
                        viewMode: 'single',
                        showSidebar: false,
                        sidebarTab: 'thumbnails',
                        sidebarWidth: 272,
                        continuousScroll: true,
                    },
                    createDocumentOpenSurfaceSession(),
                );
                const viewportWidth = ref(100);
                const layouts = computed(() =>
                    resolveDocumentPageDisplayLayoutsBounded(
                        [
                            {
                                widthPoints: 10,
                                heightPoints: 20,
                                rotation: 0,
                            },
                        ],
                        100,
                        viewportWidth.value,
                        state.zoom.value,
                        state.zoomMode.value,
                    ),
                );
                const runtime = {
                    getViewerContainer: () => null,
                    scrollToPage: () => {},
                    getEffectiveZoom: () => layouts.value[0]!.scale,
                };
                state.djvuViewerRef.value = runtime;
                const source = ref<unknown>('previous.djvu');
                useWorkspaceViewerDefaults({
                    appSettings: ref<ISettingsData>({
                        ...DEFAULT_SETTINGS,
                        defaultZoomPreset: 'fit-width',
                    }),
                    annotationSettings: ref({...DEFAULT_ANNOTATION_SETTINGS}),
                    viewMode: state.viewMode,
                    viewRotation: state.viewRotation,
                    continuousScroll: state.continuousScroll,
                    zoomState: state.zoomState,
                    setZoomState: state.setZoomState,
                    zoom: state.zoom,
                    effectiveZoom: state.effectiveZoom,
                    pdfSrc: ref(null),
                    documentSourceKey: source,
                });
                return {
                    state,
                    source,
                    runtime,
                    viewportWidth,
                };
            })!;
            expect(setup.state.effectiveZoom.value).toBe(setup.runtime.getEffectiveZoom());
            setup.source.value = null;
            // The release await that preceded source activation in a13d58214.
            await nextTick();
            setup.source.value = 'next.djvu';
            await nextTick();
            expect(setup.runtime.getEffectiveZoom()).toBe(10);
            expect(setup.state.effectiveZoom.value).toBe(setup.runtime.getEffectiveZoom());
            setup.viewportWidth.value = 75;
            await nextTick();
            expect(setup.runtime.getEffectiveZoom()).toBe(7.5);
            expect(setup.state.effectiveZoom.value).toBe(setup.runtime.getEffectiveZoom());
        } finally {
            scope.stop();
        }
    });

    it('reads page count and loading from the viewer it mounts, and none without one', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        const loading = ref(true);
        state.djvuViewerRef.value = {
            getViewerContainer: () => null,
            scrollToPage: () => undefined,
            getPageCount: () => 2,
            isDocumentLoading: () => loading.value,
        };
        expect([state.totalPages.value, state.isLoading.value]).toEqual([2, true]);

        loading.value = false;
        expect(state.isLoading.value).toBe(false);

        state.djvuViewerRef.value = null;
        expect([state.totalPages.value, state.isLoading.value, state.documentPageSource.value]).toEqual([0, false, null]);
    });

    it('renormalizes selected pages when total pages shrinks', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        const pageCount = mountViewerWithPageCount(state, 5);
        state.setSelectedThumbnailPages([2, 4]);
        state.setSelectedPageSelection({kind: 'explicit', pageCount: 5, pages: [2, 4]});

        pageCount.value = 3;

        expect(state.selectedThumbnailPages.value).toEqual([2]);
        expect(state.selectedPageSelection.value).toEqual({kind: 'explicit', pageCount: 3, pages: [2]});
        expect(pageSelectionCount(state.selectedPageSelection.value!)).toBe(1);
    });

    it('keeps the last bounded legacy mirror for an oversized compact selection', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        mountViewerWithPageCount(state, 200_000);
        state.setSelectedThumbnailPages([2, 4]);
        const selection = createRangePageSelection(200_000, 2, 100_002);

        state.setSelectedPageSelection(selection);

        expect(state.selectedPageSelection.value).toEqual(selection);
        expect(state.selectedThumbnailPages.value).toEqual([2, 4]);
    });

    it('remaps selection before the new count arrives, rejects stale old-count gestures, and exposes the mirror once totalPages catches up', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        const pageCount = mountViewerWithPageCount(state, 6);
        state.setSelectedPageSelection(createExplicitPageSelection(6, [4]));

        const deleteFirst: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 5,
            ranges: [
                {kind: 'delete', fromPageNumber: 1, count: 1},
                {kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 5},
            ],
        };
        state.remapSelectedPages(deleteFirst);

        // Model already holds the committed 5-page selection; while totalPages is still 6,
        // the legacy mirror exposes no actionable fallback and stale 6-page gestures are rejected.
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(5, [3]));
        expect(state.selectedThumbnailPages.value).toEqual([]);

        state.setSelectedPageSelection(createExplicitPageSelection(6, [2]));
        state.setSelectedThumbnailPages([2]);
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(5, [3]));

        // Once the viewer publishes the new page count, watch(totalPages) is a no-op and the mirror appears.
        pageCount.value = 5;
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(5, [3]));
        expect(state.selectedThumbnailPages.value).toEqual([3]);
    });

    it('updates selection immediately on a same-count reorder and preserves object identity on rotate', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        mountViewerWithPageCount(state, 6);
        const initial = createExplicitPageSelection(6, [4]);
        state.setSelectedPageSelection(initial);

        // Rotate identity delta keeps the exact selection reference.
        state.remapSelectedPages({
            previousPageCount: 6,
            nextPageCount: 6,
            ranges: [
                {kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 6},
                {kind: 'touch', toPageNumber: 4, count: 1, reason: 'rotate'},
            ],
        });
        expect(state.selectedPageSelection.value).toBe(initial);

        // Reorder swaps page 4 to row 1 without changing totalPages.
        state.remapSelectedPages({
            previousPageCount: 6,
            pages: [
                {fromPageNumber: 4},
                {fromPageNumber: 1},
                {fromPageNumber: 2},
                {fromPageNumber: 3},
                {fromPageNumber: 5},
                {fromPageNumber: 6},
            ],
        });
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(6, [1]));
        expect(state.selectedThumbnailPages.value).toEqual([1]);
    });

    it('preserves large compact selections across count-only shrinking and structural remaps while mapping the bounded mirror', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        const pageCount = mountViewerWithPageCount(state, 200_000);
        state.setSelectedThumbnailPages([1, 4, 150_000]);
        state.setSelectedPageSelection(createRangePageSelection(200_000, 2, 150_000));

        // Count-only shrink without a delta keeps the valid ordinal prefix of the compact range
        // instead of flattening from the bounded mirror.
        pageCount.value = 120_000;
        expect(pageSelectionCount(state.selectedPageSelection.value!)).toBe(119_999);
        expect(isPageSelected(state.selectedPageSelection.value!, 120_000)).toBe(true);
        expect(state.selectedThumbnailPages.value).toEqual([1, 4]);

        // Structural delete of page 1 drops 1 from the mirror and shifts 4 -> 3 while keeping the compact range lazy.
        state.remapSelectedPages({
            previousPageCount: 120_000,
            nextPageCount: 119_999,
            ranges: [
                {kind: 'delete', fromPageNumber: 1, count: 1},
                {kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 119_999},
            ],
        });
        expect(state.selectedThumbnailPages.value).toEqual([]);
        pageCount.value = 119_999;
        expect(pageSelectionCount(state.selectedPageSelection.value!)).toBe(119_999);
        expect(state.selectedThumbnailPages.value).toEqual([3]);
    });

    it('clears selection on actual document replacement even when the replacement has the same page count', () => {
        const state = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
        mountViewerWithPageCount(state, 6);
        state.setSelectedPageSelection(createExplicitPageSelection(6, [2, 4]));

        state.resetSelectedPages();

        expect(state.selectedPageSelection.value).toBeNull();
        expect(state.selectedThumbnailPages.value).toEqual([]);
    });

    it('ignores stale-revision thumbnail gestures during a same-count reload until the displayed revision catches up', () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin(
            {
                documentId: 'split.pdf',
                documentRevision: 'rev-1',
            },
            null,
            1,
        );
        surface.commitGeometry(generation, {
            width: 612,
            height: 792,
            margin: 20,
        });
        const fence = surface.createRenderFence({
            generation,
            documentRevision: 'rev-1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        })!;
        surface.commitCanvas(fence);
        surface.commitViewport({
            ...fence,
            documentGeometryRevision: 1,
            interactionEpoch: 0,
            left: 0,
            top: 0,
        });
        surface.markReady(fence);

        const state = useWorkspaceViewerShellState(null, surface);
        const pageSource = ref<IDocumentPageSource | null>(cast<IDocumentPageSource>({kind: 'pdf', pageCount: 6}));
        const doc1 = cast<IPdfDocument>({numPages: 6});
        const doc2 = cast<IPdfDocument>({numPages: 6});
        state.pdfDocument.value = doc1;
        state.djvuViewerRef.value = {
            getViewerContainer: () => null,
            scrollToPage: () => undefined,
            getPageCount: () => 6,
            getPageSource: () => pageSource.value,
        };

        // Preparation starts before history commits; a gesture made before commit still participates in the remap.
        expect(surface.prepareRevisionSwap({documentId: 'split.pdf', documentRevision: 'rev-2'}, 1, [2, 3])).toBe(true);
        expect(state.isSelectionRevisionPending.value).toBe(false);
        state.setSelectedPageSelection(createExplicitPageSelection(6, [2]));
        expect(state.selectedThumbnailPages.value).toEqual([2]);

        // Sibling commits a same-count reorder swapping rows 2 and 3 while this rail still shows source1/doc1.
        state.remapSelectedPages({
            previousPageCount: 6,
            pages: [
                {fromPageNumber: 1},
                {fromPageNumber: 3},
                {fromPageNumber: 2},
                {fromPageNumber: 4},
                {fromPageNumber: 5},
                {fromPageNumber: 6},
            ],
        });
        expect(state.isSelectionRevisionPending.value).toBe(true);
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(6, [3]));
        expect(state.selectedThumbnailPages.value).toEqual([]);

        // Clicking visible row 2 on the still-old thumbnails must be ignored instead of targeting original leaf 3.
        state.setSelectedPageSelection(createExplicitPageSelection(6, [2]));
        state.setSelectedThumbnailPages([2]);
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(6, [3]));

        // Even if only pdfDocument updates while pageSource or revisionSwap is still pending, stay gated.
        state.pdfDocument.value = doc2;
        expect(state.isSelectionRevisionPending.value).toBe(true);
        state.setSelectedPageSelection(createExplicitPageSelection(6, [2]));
        expect(state.selectedPageSelection.value).toEqual(createExplicitPageSelection(6, [3]));

        // Once the new pageSource binds and the revision swap completes, the rail catches up and accepts gestures.
        pageSource.value = cast<IDocumentPageSource>({kind: 'pdf', pageCount: 6});
        surface.completeRevisionSwap(generation, 'rev-2');
        expect(state.isSelectionRevisionPending.value).toBe(false);
        expect(state.selectedThumbnailPages.value).toEqual([3]);

        state.setSelectedPageSelection(createExplicitPageSelection(6, [5]));
        expect(state.selectedThumbnailPages.value).toEqual([5]);
    });
});
