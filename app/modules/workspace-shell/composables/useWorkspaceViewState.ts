import type { Ref } from 'vue';
import type { TFitMode, TPdfZoomState, TZoomMode } from '@contracts/shared';
import type { IDocumentViewerExpose, IScrollToPageOptions } from '@app/modules/pdf-viewer/public/viewerTypes';
import type { IDocumentNavigationRequest, IDocumentNavigationTicket } from '@app/modules/document-viewer/public/navigation';
import { createPdfPageNavigationRequest } from '@app/modules/pdf-viewer/public/viewerState';
import { logPdfRenderTrace } from '@app/utils/pdfRenderTrace';

interface IWorkspaceViewStateDeps {
    zoomMode: Readonly<Ref<TZoomMode>>;
    setZoomState: (state: TPdfZoomState) => void;
    dragMode: Ref<boolean>;
    hasOpenAnnotationNotes: Ref<boolean>;
    currentPage: Ref<number>;
    totalPages: Ref<number>;
    requestPageNavigation: (request: IDocumentNavigationRequest) => IDocumentNavigationTicket | null;
    documentViewerRef: Ref<IDocumentViewerExpose | null>;
}

export const useWorkspaceViewState = (deps: IWorkspaceViewStateDeps) => {
    const isFitWidthActive = computed(() => deps.zoomMode.value === 'fit-width');
    const isFitHeightActive = computed(() => deps.zoomMode.value === 'fit-height');
    const annotationCursorMode = computed(() => {
        if (deps.hasOpenAnnotationNotes.value) {
            return true;
        }

        // In text-select mode we still want existing PDF annotations and
        // overlay-managed drawings to remain interactable/selectable. Hand tool
        // is the only state that should fully disable annotation interaction.
        return !deps.dragMode.value;
    });

    function handleFitMode(mode: TFitMode) {
        // Fit is a viewport-state intent, not a navigation cancellation. The
        // viewer authority must preserve the current/pending semantic page
        // while the new geometry is computed; cancelling here sampled the old
        // scroll layout and could silently move page 2 to page 3. It is the
        // reader's command (toolbar, menu, keyboard), a move of the view.
        deps.documentViewerRef.value?.observeReaderCommand?.();
        deps.setZoomState({
            kind: 'fit',
            axis: mode,
        });
    }

    function normalizeNavigationPage(page: number) {
        const requestedPage = Number.isFinite(page) ? Math.trunc(page) : deps.currentPage.value;
        const positivePage = Math.max(requestedPage, 1);
        if (deps.totalPages.value <= 0) {
            // Metadata is the sole clamp authority. Keep the raw positive
            // command while an opening session has no authoritative pageCount.
            return positivePage;
        }
        return Math.min(positivePage, Math.max(1, Math.trunc(deps.totalPages.value)));
    }

    /**
     * A page command goes to the view's open surface, the one route for
     * navigation and restores. Same-page commands are forwarded too: the page
     * can stay current while its slot or canvas was evicted, and a thumbnail
     * or First Page replay heals that.
     */
    function handleGoToPage(page: number, options?: IScrollToPageOptions) {
        const targetPage = normalizeNavigationPage(page);
        logPdfRenderTrace('workspace-go-to-page', {
            requestedPage: page,
            targetPage,
            currentPageBefore: deps.currentPage.value,
        });
        return deps.requestPageNavigation(createPdfPageNavigationRequest(targetPage, options));
    }

    return {
        isFitWidthActive,
        isFitHeightActive,
        annotationCursorMode,
        handleFitMode,
        handleGoToPage,
    };
};
