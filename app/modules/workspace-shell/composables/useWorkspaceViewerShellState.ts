import type { Ref } from 'vue';
import {
    createZoomState,
    getZoomMode,
    type IZoomStateAccess,
    type TFitMode,
    type TPdfViewRotation,
    type TPdfViewMode,
    type TPdfZoomState,
    type TZoomMode,
} from '@contracts/shared';
import {
    createPageIdentityDeltaPageMapper,
    getPageIdentityDeltaNextPageCount,
    type IPageIdentityDelta,
} from '@contracts/electronApiPageOps';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { ITabViewSessionState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import { useDropdownManager } from '@app/modules/workspace-shell/composables/useDropdownManager';
import type { IDocumentViewerExpose, IPdfViewerExpose } from '@app/modules/pdf-viewer/public/viewerTypes';
import type { IPdfDocument } from '@app/types/pdfDocument';
import { resolveDocumentViewportCurrentPage, type IDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import type { IDocumentPageSource } from '@app/modules/document-viewer/public/pageSource';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/public/sidebar';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import {
    createEmptyPageSelection,
    createExplicitPageSelection,
    materializePageSelection,
    pageSelectionCount,
    remapPageSelectionThroughIdentityDelta,
} from '@pdf-core/pdfPageSelection';

const LEGACY_SELECTION_MATERIALIZATION_LIMIT = 100_000;

/** The mounted chassis, whose source, page count and loading the shell reads live. */
interface IMountedDocumentViewer extends IDocumentViewerExpose {
    getPageSource?: () => IDocumentPageSource | null;
    getPageCount?: () => number;
    isDocumentLoading?: () => boolean;
}

/**
 * One view's presentation in the shell. Its page is the page its open
 * surface reports, and its source, page count and loading are its mounted
 * viewer's; the shell keeps no copy of them.
 */
export const useWorkspaceViewerShellState = (
    initialState: ITabViewSessionState | null | undefined,
    openSurface: Pick<IDocumentOpenSurfaceSession, 'viewportSession'> & Partial<Pick<IDocumentOpenSurfaceSession, 'snapshot'>>,
    /** The count the shell shows of the viewer's, given the last one it showed. */
    admitPageCount: (count: number, previous: number) => number = (count) => count,
) => {
    const pdfViewerRef = shallowRef<IPdfViewerExpose | null>(null);
    const djvuViewerRef = shallowRef<IMountedDocumentViewer | null>(null);
    const documentViewerRef = computed<IMountedDocumentViewer | null>(() => pdfViewerRef.value ?? djvuViewerRef.value);
    const zoomDropdownOpen = ref(false);
    const pageDropdownOpen = ref(false);
    const ocrPopupOpen = ref(false);

    const pdfDocument = shallowRef<IPdfDocument | null>(null);
    const documentPageSource = computed(() => documentViewerRef.value?.getPageSource?.() ?? null);
    const totalPages = computed<number>((previous) => admitPageCount(documentViewerRef.value?.getPageCount?.() ?? 0, previous ?? 0));
    const boundedMirror = shallowRef<number[]>([]);
    const selectedPageSelection = shallowRef<TPageSelection | null>(null);
    const pendingDisplayedRevision = shallowRef<{
        expectedPageCount: number;
        stalePageSource: IDocumentPageSource | null;
        stalePdfDocument: IPdfDocument | null;
    } | null>(null);
    // True after a structural edit commits until this view's displayed source,
    // document proxy, page count, and revision swap catch up to the new revision.
    const isSelectionRevisionPending = computed(() => {
        const pending = pendingDisplayedRevision.value;
        if (!pending) {
            return false;
        }
        if (totalPages.value !== pending.expectedPageCount) {
            return true;
        }
        if (openSurface.snapshot?.value.revisionSwapPending === true) {
            return true;
        }
        const currentSource = documentPageSource.value;
        if (pending.stalePageSource !== null && (currentSource === null || currentSource === pending.stalePageSource)) {
            return true;
        }
        const currentPdfDocument = pdfDocument.value;
        if (pending.stalePdfDocument !== null && (currentPdfDocument === null || currentPdfDocument === pending.stalePdfDocument)) {
            return true;
        }
        return false;
    });
    watch(
        isSelectionRevisionPending,
        (pending) => {
            if (!pending && pendingDisplayedRevision.value !== null) {
                pendingDisplayedRevision.value = null;
            }
        },
        { flush: 'sync' },
    );
    // While the mounted viewer still presents the previous revision after a
    // committed remap, expose no actionable fallback from the next shape's mirror.
    const selectedThumbnailPages: Readonly<Ref<number[]>> = computed(() => {
        if (isSelectionRevisionPending.value) {
            return [];
        }
        const selection = selectedPageSelection.value;
        if (selection && selection.pageCount !== totalPages.value) {
            return [];
        }
        return boundedMirror.value;
    });
    const thumbnailInvalidationRequest = shallowRef<{
        id: number;
        pages: number[];
        expectedDocumentRevision?: string;
        rotationOnly?: boolean;
    } | null>(null);
    let thumbnailInvalidationRequestId = 0;

    function publishSelection(selection: TPageSelection, fallbackMirror?: number[] | (() => number[])) {
        selectedPageSelection.value = selection;
        if (pageSelectionCount(selection) <= LEGACY_SELECTION_MATERIALIZATION_LIMIT) {
            boundedMirror.value = materializePageSelection(selection);
        } else if (fallbackMirror !== undefined) {
            boundedMirror.value = typeof fallbackMirror === 'function' ? fallbackMirror() : [...fallbackMirror];
        }
        // An empty legacy array means "all pages" to older consumers. Keep
        // the last bounded mirror when the compact model cannot fit there.
    }

    function armPendingDisplayedRevision(expectedPageCount: number) {
        const existing = pendingDisplayedRevision.value;
        const stalePageSource = existing?.stalePageSource ?? documentPageSource.value;
        const stalePdfDocument = existing?.stalePdfDocument ?? pdfDocument.value;
        const shouldWait =
            expectedPageCount !== totalPages.value ||
            openSurface.snapshot?.value.revisionSwapPending === true ||
            stalePageSource !== null ||
            stalePdfDocument !== null;
        pendingDisplayedRevision.value = shouldWait
            ? {
                  expectedPageCount,
                  stalePageSource,
                  stalePdfDocument,
              }
            : null;
    }

    function resetSelectedPages() {
        pendingDisplayedRevision.value = null;
        selectedPageSelection.value = null;
        boundedMirror.value = [];
    }

    function clearCommittedSelection(pageCount: number) {
        publishSelection(createEmptyPageSelection(pageCount));
    }

    function setSelectedThumbnailPages(pages: number[]) {
        if (isSelectionRevisionPending.value) {
            return;
        }
        const count = totalPages.value;
        const normalized = pages.filter((page) => Number.isSafeInteger(page) && page >= 1 && page <= count);
        publishSelection(createExplicitPageSelection(count, normalized));
    }

    function setSelectedPageSelection(selection: TPageSelection) {
        if (isSelectionRevisionPending.value) {
            return;
        }
        publishSelection(selection);
    }

    function remapSelectedPages(delta: IPageIdentityDelta) {
        const nextCount = getPageIdentityDeltaNextPageCount(delta);
        if (nextCount === undefined) {
            resetSelectedPages();
            return;
        }
        const current = selectedPageSelection.value;
        const mapMirror = () => {
            if (boundedMirror.value.length === 0) {
                return [];
            }
            const mapPage = createPageIdentityDeltaPageMapper(delta);
            const nextPages: number[] = [];
            for (const page of boundedMirror.value) {
                const mapped = mapPage(requirePageNumber(page));
                if (mapped !== null && mapped <= nextCount) {
                    nextPages.push(mapped);
                }
            }
            return [...new Set(nextPages)].sort((left, right) => left - right);
        };
        if (!current) {
            if (boundedMirror.value.length === 0) {
                const probe = createEmptyPageSelection(delta.previousPageCount);
                const isIdentity = remapPageSelectionThroughIdentityDelta(probe, delta) === probe;
                if (!isIdentity) {
                    if (nextCount !== totalPages.value) {
                        publishSelection(createEmptyPageSelection(nextCount));
                    }
                    armPendingDisplayedRevision(nextCount);
                }
                return;
            }
            const mappedPages = mapMirror();
            publishSelection(
                mappedPages.length === 0 ? createEmptyPageSelection(nextCount) : createExplicitPageSelection(nextCount, mappedPages),
            );
            armPendingDisplayedRevision(nextCount);
            return;
        }
        const remapped = remapPageSelectionThroughIdentityDelta(current, delta);
        if (remapped === null) {
            resetSelectedPages();
            return;
        }
        if (remapped === current) {
            return;
        }
        publishSelection(remapped, mapMirror);
        armPendingDisplayedRevision(nextCount);
    }

    function requestThumbnailInvalidation(pages: number[], expectedDocumentRevision?: string, options: { rotationOnly?: boolean } = {}) {
        thumbnailInvalidationRequestId += 1;
        thumbnailInvalidationRequest.value = {
            id: thumbnailInvalidationRequestId,
            pages: [...pages],
            ...(expectedDocumentRevision === undefined ? {} : { expectedDocumentRevision }),
            ...(options.rotationOnly ? { rotationOnly: true } : {}),
        };
    }

    const { closeAllDropdowns, closeOtherDropdowns, handleDropdownOpenChange, openDropdown } = useDropdownManager({
        zoomOpen: zoomDropdownOpen,
        pageOpen: pageDropdownOpen,
        ocrOpen: ocrPopupOpen,
    });

    const effectiveZoom = computed(() => documentViewerRef.value?.getEffectiveZoom?.() ?? 1);
    // The view's one requested zoom. Beside it is history: the last manual
    // scale and the last fit axis outlive a request of the other kind.
    const zoomState = shallowRef<TPdfZoomState>(createZoomState(initialState?.zoomMode ?? 'fit-width', initialState?.zoom ?? 1));
    const manualScale = ref(initialState?.zoom ?? 1);
    const rememberedFitAxis = ref<TFitMode>(
        initialState?.zoomMode === 'fit-height'
            ? 'height'
            : initialState?.zoomMode === 'fit-width'
              ? 'width'
              : (initialState?.fitMode ?? 'width'),
    );
    /** The one write path for zoom: commands, wheel and the viewer's own fit snaps. */
    function setZoomState(state: TPdfZoomState) {
        // The request first: projections of both change with this one write.
        zoomState.value = state;
        if (state.kind === 'custom') {
            manualScale.value = state.scale;
        } else {
            rememberedFitAxis.value = state.axis;
        }
    }
    const zoom = computed(() => (zoomState.value.kind === 'custom' ? zoomState.value.scale : manualScale.value));
    const zoomMode = computed<TZoomMode>(() => getZoomMode(zoomState.value));
    const fitMode = computed<TFitMode>(() => (zoomState.value.kind === 'fit' ? zoomState.value.axis : rememberedFitAxis.value));
    const zoomAccess: IZoomStateAccess = {
        get state() {
            return zoomState.value;
        },
        get manualScale() {
            return zoom.value;
        },
        set: setZoomState,
    };
    const viewMode = ref<TPdfViewMode>(initialState?.viewMode ?? 'single');
    const viewRotation = ref<TPdfViewRotation>(initialState?.viewRotation ?? 0);
    const currentPage = computed(() => resolveDocumentViewportCurrentPage(openSurface.viewportSession.value));
    // A count-only correction without a delta keeps the valid ordinal prefix.
    watch(
        totalPages,
        (count) => {
            const current = selectedPageSelection.value;
            if (current?.pageCount === count) {
                return;
            }
            pendingDisplayedRevision.value = null;
            if (current) {
                const prefixCount = Math.min(current.pageCount, count);
                const prefixDelta: IPageIdentityDelta = {
                    previousPageCount: current.pageCount,
                    nextPageCount: count,
                    ranges:
                        prefixCount > 0
                            ? [
                                  {
                                      kind: 'retain',
                                      fromPageNumber: requirePageNumber(1),
                                      toPageNumber: requirePageNumber(1),
                                      count: prefixCount,
                                  },
                              ]
                            : [],
                };
                const remapped = remapPageSelectionThroughIdentityDelta(current, prefixDelta);
                publishSelection(
                    remapped ?? createEmptyPageSelection(count),
                    boundedMirror.value.filter((page) => page >= 1 && page <= count),
                );
                return;
            }
            const pages = boundedMirror.value.filter((page) => page >= 1 && page <= count);
            publishSelection(createExplicitPageSelection(count, pages));
        },
        { flush: 'sync' },
    );
    const isLoading = computed(() => documentViewerRef.value?.isDocumentLoading?.() ?? false);
    // Default to text selection so reopened annotations remain immediately
    // discoverable and interactable without an extra mode switch.
    const dragMode = ref(false);
    const continuousScroll = ref(initialState?.continuousScroll ?? true);
    const showSidebar = ref(initialState?.showSidebar ?? false);
    const showTextReview = ref(initialState?.showTextReview ?? false);
    const textReviewWidth = ref(initialState?.textReviewWidth);
    const sidebarTab = ref<TDocumentSidebarTab>(initialState?.sidebarTab ?? 'thumbnails');

    return {
        pdfViewerRef,
        djvuViewerRef,
        documentViewerRef,
        zoomDropdownOpen,
        pageDropdownOpen,
        ocrPopupOpen,
        closeAllDropdowns,
        closeOtherDropdowns,
        handleDropdownOpenChange,
        openDropdown,
        selectedThumbnailPages,
        selectedPageSelection,
        isSelectionRevisionPending,
        thumbnailInvalidationRequest,
        setSelectedThumbnailPages,
        setSelectedPageSelection,
        clearCommittedSelection,
        remapSelectedPages,
        resetSelectedPages,
        requestThumbnailInvalidation,
        zoom,
        effectiveZoom,
        zoomState,
        setZoomState,
        zoomAccess,
        zoomMode,
        fitMode,
        viewMode,
        viewRotation,
        currentPage,
        totalPages,
        pdfDocument,
        documentPageSource,
        isLoading,
        dragMode,
        continuousScroll,
        showSidebar,
        sidebarTab,
        showTextReview,
        textReviewWidth,
    };
};
