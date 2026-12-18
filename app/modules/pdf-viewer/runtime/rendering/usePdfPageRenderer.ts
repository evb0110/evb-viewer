import { useFailureToast } from '@app/composables/useFailureToast';
import { getErrorMessage } from '@app/utils/error';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import type { IPageRange, IPdfPageMatches } from '@app/types/pdfUi';
import { BrowserLogger } from '@app/utils/browserLogger';
import { captureRendererFailure } from '@app/utils/failureReporter';
import { runGuardedTask } from '@app/utils/asyncGuard';
import { usePdfTextLayerRenderer } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer';
import { pdfViewportScrollActivity } from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';
import {
    usePdfAnnotationLayerRenderer,
    getParsedPageAnnotations,
} from '@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer';
import type { IPdfPage, IPdfAnnotation } from '@app/types/pdfDocument';
import type { IAcceptedNativeTextBox } from '@app/modules/pdf-viewer/runtime/save/nativeTextBoxMutations';
import type { TPdfPageOperationSettlementCapture } from '@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender';
import { usePdfRendererSearchController } from '@app/modules/pdf-viewer/runtime/rendering/usePdfRendererSearchController';
import {
    ensurePdfPageIdentityScope,
    findPdfPageContainer,
    notifyPdfAnnotationLayerCleared,
    pdfViewerDomSelectors,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import {
    isRenderCancellation,
    usePdfRendererTextLayerController,
    type IPdfLayerStageFailure,
} from '@app/modules/pdf-viewer/runtime/rendering/usePdfRendererTextLayerController';
import { isPdfPageBusy, type IPdfLayerHydration } from '@app/modules/pdf-viewer/runtime/rendering/pdfPageResources';
import { withPageStageTimeout } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/withPageStageTimeout';
import { resolvePdfPageRenderTimeoutMs } from '@app/constants/timeouts';
import { clearPdfSelectionForLayerTeardown } from '@app/modules/pdf-viewer/engine/pdf-selection-cleanup/clearPdfSelectionForLayerTeardown';
import { getActiveDomSelectionIfPresent } from '@app/modules/pdf-viewer/engine/pdf-selection-cleanup/domSelectionPresence';
import { syncTextLayerSelectionHost } from '@app/modules/pdf-viewer/runtime/composables/useTextLayerSelection';
import { syncPdfTextLayerTransformFromPageContainer } from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';
import { createPdfRenderSupervisor } from '@app/modules/pdf-viewer/engine/pdf-render-supervisor/pdfRenderSupervisor';
import type {
    IPdfLayerRenderResult,
    IPdfAnnotationRenderInput,
    IRenderVisiblePagesOptions,
    IUsePdfPageRendererOptions,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
export type { IPageRenderStallPayload } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/pdfPageRenderTimeoutTypes';

const EMPTY_ID_SET: ReadonlySet<string> = new Set<string>();

interface IPdfAnnotationProjection {
    readonly hiddenAnnotationIds: Readonly<Ref<ReadonlySet<string>>>;
    readonly annotationProjectionReady: Readonly<Ref<boolean>>;
    readonly canvasHiddenAnnotationIds: Readonly<Ref<ReadonlySet<string>>>;
    readonly thumbnailHiddenAnnotationIds: Readonly<Ref<ReadonlySet<string>>>;
    /** A page's paint identity, empty for a page without annotations. */
    paintIdentity(pageNumber: number): string;
    preparePagePaint(
        page: IPdfPage,
        annotations: readonly IPdfAnnotation[],
        signal?: AbortSignal,
        reserveAppearanceBytes?: (bytes: number) => void,
        accepted?: IAcceptedNativeTextBox,
    ): IPdfAnnotationRenderInput | undefined | Promise<IPdfAnnotationRenderInput | undefined>;
}

interface ICommittedPdfPageRaster {
    pageNumber: TPageNumber;
    container: HTMLElement;
    renderResult: IPdfLayerRenderResult;
    renderOptions: IRenderVisiblePagesOptions;
    signal?: AbortSignal;
}

/** Publishes the prepared raster with the given layer state; false when it is no longer wanted. */
export type TPdfRasterPublication = (layers: 'hydrating' | 'canvas-only' | 'retain') => boolean;

/**
 * Owns only the disposable DOM projections attached after a canvas commit:
 * text, annotation/editor layers, search highlights, and their cleanup.
 * What a page wants and shows, and who owns its layer work, is the page
 * resource of PdfRenderingSession.
 */
export const usePdfPageRenderer = (options: IUsePdfPageRendererOptions) => {
    const toast = useToast();
    const { presentFailureToast } = useFailureToast();
    const { t } = useTypedI18n();
    const viewport = options.viewport;
    const projection = shallowRef<IPdfAnnotationProjection | null>(null);
    const hiddenAnnotationIds = computed<ReadonlySet<string>>(() => projection.value?.hiddenAnnotationIds.value ?? EMPTY_ID_SET);
    const annotationProjectionReady = computed(() => projection.value?.annotationProjectionReady.value ?? true);
    const canvasHiddenAnnotationIds = computed<ReadonlySet<string>>(
        () => projection.value?.canvasHiddenAnnotationIds.value ?? EMPTY_ID_SET,
    );
    const thumbnailHiddenAnnotationIds = computed<ReadonlySet<string>>(
        () => projection.value?.thumbnailHiddenAnnotationIds.value ?? EMPTY_ID_SET,
    );
    const { pdfDocument, numPages, isLoading } = options.document;
    const searchPageMatches = options.searchPageMatches ?? new Map<number, IPdfPageMatches>();
    const currentSearchMatch = options.currentSearchMatch ?? null;
    const renderSupervisor = options.renderSupervisor ?? createPdfRenderSupervisor();
    const textLayerRenderer = usePdfTextLayerRenderer({
        searchPageMatches,
        currentSearchMatch,
        workingCopyPath: options.workingCopyPath ?? null,
        documentRevisionToken: options.documentRevisionToken ?? null,
        viewportContainer: options.container,
        leasePage: (pageNumber) => options.document.leasePage(pageNumber),
    });
    const annotationLayerRenderer = usePdfAnnotationLayerRenderer({
        numPages,
        currentPage: viewport.currentPage,
        pdfDocument,
        hiddenAnnotationIds,
        annotationProjectionReady,
        navigateToDestination: (dest) => {
            viewport.handleLinkDestination(dest);
        },
        scrollToPage: (pageNumber) => {
            viewport.singlePageScroll.scrollToPage(requirePageNumber(pageNumber));
        },
    });
    const resources = options.pageResources;
    const annotationPaintIdentity = (pageNumber: number) => projection.value?.paintIdentity(pageNumber) ?? '';
    const pendingHydrations = new Set<Promise<void>>();
    const activePageFailureToastIds = new Map<string, string>();
    const lifetime = new AbortController();
    tryOnScopeDispose(() => lifetime.abort());
    const isZoomGestureActive = () => viewport.isZoomGestureActive?.value === true;

    async function waitForZoomGestureSettle(hydration: IPdfLayerHydration) {
        const signal = AbortSignal.any([lifetime.signal, hydration.controller.signal]);
        // A second pinch may already own the view when the continuation runs.
        while (!signal.aborted && isZoomGestureActive()) {
            await new Promise<void>((resolve) => {
                const finish = () => {
                    stop();
                    signal.removeEventListener('abort', finish);
                    resolve();
                };
                const stop = watch(isZoomGestureActive, finish, { flush: 'sync' });
                signal.addEventListener('abort', finish, { once: true });
            });
        }
    }

    type TPageFailureKind = 'canvas' | 'layer';

    function pageFailureKey(pageNumber: TPageNumber, kind: TPageFailureKind) {
        return `${kind}:${String(pageNumber)}`;
    }

    function clearPageFailureToast(pageNumber: TPageNumber, kind: TPageFailureKind) {
        const key = pageFailureKey(pageNumber, kind);
        const toastId = activePageFailureToastIds.get(key);
        if (!toastId) {
            return;
        }
        activePageFailureToastIds.delete(key);
        if (typeof toast.remove === 'function') {
            toast.remove(toastId);
        }
    }

    function clearAllPageFailureToasts() {
        if (activePageFailureToastIds.size === 0) {
            return;
        }
        const toastIds = [...activePageFailureToastIds.values()];
        activePageFailureToastIds.clear();
        if (typeof toast.remove === 'function') {
            for (const toastId of toastIds) {
                toast.remove(toastId);
            }
        }
    }
    async function promoteQueuedTextLayer(pageNumber: TPageNumber) {
        const resource = resources.get(pageNumber);
        if (!resource.textFirst || isPdfPageBusy(resource)) {
            return;
        }
        resources.requestTextFirst(pageNumber, false);
        const promotion = resource.text || resource.layers === 'ready' ? null : resolveLayerPromotionDemand([pageNumber]);
        if (promotion) {
            await renderLayerPromotions(promotion.range, {
                ...promotion.options,
                prioritizeTextLayer: true,
            });
        }
    }
    function renderCommittedPageLayers(commit: ICommittedPdfPageRaster, publishRaster?: TPdfRasterPublication) {
        const pageNumber = commit.pageNumber;
        if (lifetime.signal.aborted || commit.signal?.aborted) {
            return Promise.resolve();
        }
        const hydration = resources.beginHydration(pageNumber);
        const abort = () => hydration.controller.abort();
        commit.signal?.addEventListener('abort', abort, { once: true });
        const pending: Promise<void> = hydrateCommittedLayers(commit, hydration, publishRaster).finally(() => {
            commit.signal?.removeEventListener('abort', abort);
            if (resources.settleHydration(pageNumber, hydration, 'canvas-only')) {
                options.onRenderedPageStateChanged?.(pageNumber);
            }
            pendingHydrations.delete(pending);
            void runGuardedTask(() => promoteQueuedTextLayer(pageNumber), {
                category: 'user-visible-operation',
                scope: 'pdf-renderer',
                message: `Failed to promote the queued text layer for page ${String(pageNumber)}`,
            });
        });
        pendingHydrations.add(pending);
        return pending;
    }
    const getMountedPageContainer = (pageNumber: TPageNumber, root = options.container.value) => findPdfPageContainer(root, pageNumber);
    const clearSelectionBeforePageLayerTeardown = (pageNumber: TPageNumber) =>
        clearPdfSelectionForLayerTeardown({
            target: getMountedPageContainer(pageNumber)?.querySelector<HTMLElement>(pdfViewerDomSelectors.textLayer) ?? null,
            root: options.container.value,
            includeDetached: true,
            includeAnyPdfTextSelection: pageNumber === viewport.currentPage.value,
        });
    const searchController = usePdfRendererSearchController({
        container: options.container,
        isActive: options.isActive ?? true,
        isLoading,
        numPages,
        textLayerRenderer,
        searchPageMatches,
        currentSearchMatch,
        currentSearchMatchNavigationId: options.currentSearchMatchNavigationId ?? 0,
        scrollToPage: (pageNumber, scrollOptions) => viewport.singlePageScroll.scrollToPage(pageNumber, scrollOptions),
        revealSearchNavigationTarget: (pageNumber, revealOptions) =>
            viewport.singlePageScroll.revealSearchNavigationTarget(pageNumber, {
                ...revealOptions,
                searchNavigationId: toValue(options.currentSearchMatchNavigationId ?? 0),
            }),
        endSearchNavigation: () => viewport.singlePageScroll.endSearchNavigation(),
    });
    function releasePageTextLayer(pageNumber: TPageNumber) {
        const resource = resources.get(pageNumber);
        if (!resource.shown || (resource.text === null && resource.hydration === null && resource.layers === 'canvas-only')) {
            return false;
        }
        const root = options.container.value;
        const container = resource.shown.container ?? getMountedPageContainer(pageNumber, root);
        const textLayer = resource.text ?? container?.querySelector<HTMLDivElement>('.text-layer') ?? null;
        if (textLayer?.classList.contains('selecting')) {
            return false;
        }
        if (textLayer) {
            textLayerRenderer.cleanupTextLayerDom(textLayer);
        }
        const demoted = resources.demoteToCanvasOnly(pageNumber);
        if (demoted) {
            options.onRenderedPageStateChanged?.(pageNumber);
        }
        return demoted;
    }
    function releasePageLayers(pageNumber: TPageNumber) {
        const root = options.container.value;
        // The container the page published into: a view released after it unmounted finds nothing under its root,
        // and a text layer left registered for selection would keep the whole view alive.
        const container = resources.get(pageNumber).shown?.container ?? getMountedPageContainer(pageNumber, root);
        const textLayer = container?.querySelector<HTMLDivElement>('.text-layer');
        const annotationLayer = container?.querySelector<HTMLElement>('.annotation-layer');
        const hadTextLayer = resources.get(pageNumber).text !== null || Boolean(textLayer && textLayer.childElementCount > 0);
        if (hadTextLayer || pageNumber === viewport.currentPage.value) {
            clearPdfSelectionForLayerTeardown({
                target: container,
                root,
                includeDetached: true,
                // Without its root the view cannot tell its text from another tab's or pane's.
                includeAnyPdfTextSelection: Boolean(root) && pageNumber === viewport.currentPage.value,
            });
        }
        if (textLayer) {
            textLayerRenderer.cleanupTextLayerDom(textLayer);
        }
        if (annotationLayer) {
            notifyPdfAnnotationLayerCleared(annotationLayer);
            annotationLayer.replaceChildren();
        }
        if (container) {
            delete container.dataset.pageLayerReadiness;
            textLayerRenderer.clearOcrDebug(container);
        }
    }
    function cleanupAllLayers() {
        clearAllPageFailureToasts();
        const pending = Promise.all(pendingHydrations).then(() => undefined);
        for (const pageNumber of [...resources.resources.keys()]) {
            releasePageLayers(pageNumber);
        }
        searchController.invalidatePendingRequests();
        return pending;
    }
    function logNonCriticalStageError(pageNumber: TPageNumber, stage: string, error: unknown) {
        if (isRenderCancellation(error)) {
            return;
        }
        const message = 'Failed to render PDF page stage';
        const data = { pageNumber, stage, error };
        const receipt = captureRendererFailure({
            code: 'RENDERER_PDF_PAGE_RENDER_FAILED',
            local: { source: 'pdf-renderer', message, cause: error, data },
        });
        return BrowserLogger.error('pdf-renderer', message, data, receipt);
    }
    /**
     * Tells the user once that a page could not finish rendering, with a
     * Retry that redraws what failed: its layers when the canvas is on
     * screen, its raster when it is not. A Retry after the document changed
     * does nothing.
     */
    function presentPageFailure(
        pageNumber: TPageNumber,
        kind: TPageFailureKind,
        report: {
            receipt: IFailureReceipt;
            error: unknown;
            description: string;
            retry?: (() => Promise<unknown>) | undefined;
        },
    ) {
        const documentFence = options.document.captureFence();
        const key = pageFailureKey(pageNumber, kind);
        const toastId = activePageFailureToastIds.get(key) ?? report.receipt.eventId;
        activePageFailureToastIds.set(key, toastId);
        presentFailureToast({
            id: toastId,
            failure: report.receipt,
            title: t('common.pdfPage', { page: pageNumber }),
            description: report.description,
            technicalDetails: getErrorMessage(report.error),
            persistent: true,
            onDismiss: () => {
                if (activePageFailureToastIds.get(key) === toastId) {
                    activePageFailureToastIds.delete(key);
                }
            },
            actions: report.retry
                ? [
                      {
                          label: t('common.retry'),
                          onClick: () => {
                              if (!options.document.isCurrent(documentFence) || !report.retry) {
                                  return;
                              }
                              runGuardedTask(report.retry, {
                                  category: 'user-visible-operation',
                                  scope: 'pdf-renderer',
                                  message: `Failed to retry page ${String(pageNumber)}`,
                              });
                          },
                      },
                  ]
                : [],
        });
    }
    const renderTextLayerForPage = usePdfRendererTextLayerController({
        textLayerRenderer,
        logNonCriticalStageError,
    });

    async function renderAnnotationLayerForPage(
        pageNumber: TPageNumber,
        context: {
            container: HTMLElement;
            pdfPage: IPdfPage;
            renderResult: IPdfLayerRenderResult;
        },
        hydration: IPdfLayerHydration,
        shouldContinue: () => boolean,
    ): Promise<boolean | IPdfLayerStageFailure> {
        const annotationLayerDiv = context.container.querySelector<HTMLElement>('.annotation-layer');
        if (!annotationLayerDiv || !shouldContinue()) {
            return shouldContinue();
        }
        const viewportContainer = options.container.value;
        // The scroll tracker bounds this wait even during continuous scrolling.
        if (viewportContainer && pdfViewportScrollActivity.isMotionActive(viewportContainer)) {
            try {
                await pdfViewportScrollActivity.waitUntilSettled(viewportContainer, hydration.controller.signal);
            } catch (error) {
                if (isRenderCancellation(error) || !shouldContinue()) {
                    return false;
                }
                return {
                    error,
                    failure: logNonCriticalStageError(pageNumber, 'annotation layer', error),
                };
            }
            if (!shouldContinue()) {
                return false;
            }
        }
        if (isZoomGestureActive()) {
            await waitForZoomGestureSettle(hydration);
            if (lifetime.signal.aborted || !shouldContinue()) {
                return false;
            }
        }
        const controller = new AbortController();
        const signal = AbortSignal.any([controller.signal, hydration.controller.signal]);
        try {
            await withPageStageTimeout(
                annotationLayerRenderer.renderAnnotationLayer(
                    context.pdfPage,
                    annotationLayerDiv,
                    context.renderResult.viewport,
                    pageNumber,
                    {
                        signal,
                        shouldContinue,
                    },
                ),
                {
                    pageNumber,
                    stage: 'annotation-layer',
                    timeoutMs: resolvePdfPageRenderTimeoutMs(),
                },
                shouldContinue,
                () => controller.abort(),
                undefined,
                renderSupervisor,
                signal,
            );
        } catch (error) {
            if (shouldContinue() && !isRenderCancellation(error)) {
                return {
                    error,
                    failure: logNonCriticalStageError(pageNumber, 'annotation layer', error),
                };
            }
        }
        return shouldContinue();
    }

    // A layer that failed keeps the readable canvas and waits for the
    // user's Retry instead of being promoted again on every frame.
    function settleFailedLayers(pageNumber: TPageNumber, hydration: IPdfLayerHydration, layer: IPdfLayerStageFailure) {
        if (!resources.settleHydration(pageNumber, hydration, 'failed')) {
            return;
        }
        options.onRenderedPageStateChanged?.(pageNumber);
        if (!layer.failure) {
            return;
        }
        presentPageFailure(pageNumber, 'layer', {
            receipt: layer.failure,
            error: layer.error,
            description: t('common.pageInteractionFailed', { page: pageNumber }),
            retry: () =>
                renderLayerPromotions(
                    {
                        start: pageNumber,
                        end: pageNumber,
                    },
                    {
                        contentIntent: 'layers-only-promotion',
                        rasterDemandPages: [pageNumber],
                        prioritizeTextLayer: true,
                    },
                ),
        });
    }

    async function hydrateCommittedLayers(
        commit: ICommittedPdfPageRaster,
        hydration: IPdfLayerHydration,
        publishRaster?: TPdfRasterPublication,
    ) {
        const { pageNumber, container, renderResult, renderOptions } = commit;
        const currentMatchPage = toValue(currentSearchMatch) ? toValue(currentSearchMatch)!.pageIndex + 1 : null;
        // Publish freshly painted canvases immediately instead of holding the
        // raster commit slot across full text-layer extraction and DOM span
        // creation. Connected promotion then hydrates layers asynchronously
        // (and defers/aborts automatically while scroll motion is active).
        // Atomic staging stays active for prioritized text-first targets,
        // idle search matches, annotation commits, and already-ready pages
        // whose text layer can be reused.
        const deferFreshLayerHydration =
            Boolean(publishRaster) &&
            renderOptions.prioritizeTextLayer !== true &&
            !renderOptions.annotationCommit &&
            resources.get(pageNumber).layers !== 'ready' &&
            (currentMatchPage !== pageNumber || isZoomGestureActive());
        if (
            renderOptions.contentIntent === 'canvas-only-buffer' ||
            renderOptions.contentIntent === 'canvas-only-refine' ||
            deferFreshLayerHydration
        ) {
            if (!publishRaster?.(renderOptions.contentIntent === 'canvas-only-refine' ? 'retain' : 'canvas-only')) {
                return;
            }
            options.onRenderedPageStateChanged?.(pageNumber);
            return;
        }
        const documentFence = options.document.captureFence();
        // The owner identity implies the rest: a newer raster, a new render
        // version and a released page each end this hydration's ownership.
        const shouldContinue = () =>
            !hydration.controller.signal.aborted &&
            resources.get(pageNumber).hydration === hydration &&
            options.document.isCurrent(documentFence) &&
            container.isConnected !== false &&
            container.dataset.page === String(pageNumber);
        // Mint the mounted page's identity scope before cloning staging shells
        // so off-DOM text/struct/annotation staging and scale-only reuse share
        // one scope from the first frame.
        ensurePdfPageIdentityScope(container);
        const outgoingText = container.querySelector<HTMLDivElement>('.text-layer');
        const textHost = publishRaster ? (container.cloneNode(false) as HTMLElement) : null;
        let incomingText = outgoingText;
        const outgoingAnnotations = container.querySelector<HTMLElement>('.annotation-layer');
        const incomingAnnotations = textHost && outgoingAnnotations ? (outgoingAnnotations.cloneNode(false) as HTMLElement) : null;
        let lease: Awaited<ReturnType<typeof options.document.leasePage>> | null = null;
        try {
            lease = await options.document.leasePage(pageNumber).catch((error: unknown) => {
                if (isRenderCancellation(error)) {
                    return null;
                }
                throw error;
            });
            if (!lease || !shouldContinue()) {
                return;
            }
            // Keep the mounted spans on scale-only renders. Replacing them
            // collapses every in-flight selection Range, even if the browser's
            // visible selection is restored onto the replacement afterwards.
            if (textHost && outgoingText && !textLayerRenderer.canReuseTextLayer(lease.page, outgoingText)) {
                incomingText = outgoingText.cloneNode(false) as HTMLDivElement;
                const structureHost = document.createElement('div');
                structureHost.className = 'page_canvas__render-layer';
                textHost.append(structureHost, incomingText);
            }
            const context = {
                container,
                pdfPage: lease.page,
                renderResult,
                textLayerDiv: incomingText,
                eagerTextLayer: renderOptions.prioritizeTextLayer === true,
            };
            const textReady = await renderTextLayerForPage(pageNumber, context, hydration.controller.signal, shouldContinue, () => {
                if (!shouldContinue()) {
                    return false;
                }
                if (publishRaster ? !publishRaster('hydrating') : !resources.beginLayers(pageNumber, hydration)) {
                    return false;
                }
                if (incomingAnnotations && outgoingAnnotations) {
                    notifyPdfAnnotationLayerCleared(outgoingAnnotations);
                    outgoingAnnotations.replaceWith(incomingAnnotations);
                }
                if (textHost && outgoingText && incomingText && incomingText !== outgoingText) {
                    let selecting = outgoingText.classList.contains('selecting');
                    if (!selecting) {
                        const activeSelection = getActiveDomSelectionIfPresent(document);
                        selecting = Boolean(activeSelection && outgoingText.contains(activeSelection.anchorNode));
                    }
                    if (selecting && textLayerRenderer.retainSelectedTextLayer(outgoingText, incomingText)) {
                        incomingText = outgoingText;
                    } else {
                        clearSelectionBeforePageLayerTeardown(pageNumber);
                        outgoingText.replaceWith(incomingText);
                        textLayerRenderer.cleanupTextLayerDom(outgoingText);
                    }
                    syncTextLayerSelectionHost(incomingText);
                    syncPdfTextLayerTransformFromPageContainer(container, incomingText);
                    container
                        .querySelector('.page_canvas__render-layer, .page_canvas')
                        ?.append(...textHost.querySelectorAll('.structTree'));
                } else if (incomingText) {
                    syncPdfTextLayerTransformFromPageContainer(container, incomingText);
                }
                options.onRenderedPageStateChanged?.(pageNumber);
                return true;
            });
            if (!textReady) {
                return;
            }
            if (typeof textReady !== 'object' && incomingText) {
                if (!resources.markText(pageNumber, hydration, incomingText)) {
                    return;
                }
                try {
                    textLayerRenderer.applyPageSearchHighlights(container, incomingText, pageNumber, renderResult.viewport);
                } catch (error) {
                    logNonCriticalStageError(pageNumber, 'search highlights', error);
                }
                options.onRenderedPageStateChanged?.(pageNumber);
            }
            const annotation = await renderAnnotationLayerForPage(pageNumber, context, hydration, shouldContinue);
            const failure = typeof textReady === 'object' ? textReady : typeof annotation === 'object' ? annotation : null;
            if (failure) {
                if (shouldContinue()) {
                    settleFailedLayers(pageNumber, hydration, failure);
                }
                return;
            }
            if (!annotation || !shouldContinue()) {
                return;
            }
            const installedAnnotationLayer = container.querySelector<HTMLElement>('.annotation-layer');
            if (incomingText && installedAnnotationLayer) {
                textLayerRenderer.syncStructTreeAnnotationLinks?.(incomingText, installedAnnotationLayer);
            }
            textLayerRenderer.scheduleOcrDebugForPage?.(pageNumber, context);
            if (!shouldContinue() || !resources.settleHydration(pageNumber, hydration, 'ready')) {
                return;
            }
            clearPageFailureToast(pageNumber, 'layer');
            options.onPageLayersCommitted?.(
                {
                    kind: 'page-layer-committed',
                    pageNumber,
                },
                documentFence,
            );
            options.onRenderedPageStateChanged?.(pageNumber);
        } finally {
            if (incomingText && textHost && !incomingText.isConnected) {
                textLayerRenderer.cleanupTextLayerDom(incomingText);
            }
            lease?.release();
        }
    }

    async function renderLayerPromotions(range: IPageRange, renderOptions: IRenderVisiblePagesOptions) {
        if (isZoomGestureActive() && renderOptions.prioritizeTextLayer !== true) {
            return;
        }
        const currentMatchPage = toValue(currentSearchMatch) ? toValue(currentSearchMatch)!.pageIndex + 1 : null;
        const pages = (
            renderOptions.rasterDemandPages ?? Array.from({ length: range.end - range.start + 1 }, (_, index) => range.start + index)
        )
            .filter((pageNumber) => pageNumber >= 1 && pageNumber <= numPages.value)
            .map((pageNumber) => requirePageNumber(pageNumber, numPages.value));
        // Order the active search-match page ahead of sibling visible pages
        // and launch layer promotions concurrently so a scroll-deferred page
        // never blocks a search target or readiness waiter behind it.
        if (currentMatchPage !== null && pages.length > 1) {
            pages.sort((left, right) => Number(right === currentMatchPage) - Number(left === currentMatchPage));
        }
        const layerPromotions: Array<Promise<void>> = [];
        for (const pageNumber of pages) {
            const resource = resources.get(pageNumber);
            const container = getMountedPageContainer(pageNumber, options.container.value);
            const renderResult = options.getCommittedRender(pageNumber);
            // A failed layer is promoted only by the user's Retry.
            if (
                !container ||
                !renderResult ||
                isPdfPageBusy(resource) ||
                (resource.layers !== 'canvas-only' && resource.layers !== 'failed')
            ) {
                continue;
            }
            layerPromotions.push(
                renderCommittedPageLayers({
                    pageNumber,
                    container,
                    renderResult,
                    renderOptions,
                }),
            );
        }
        if (layerPromotions.length > 0) {
            await Promise.all(layerPromotions);
        }
    }

    function resolveLayerPromotionDemand(pages: readonly number[]) {
        const promotionPages = pages
            .map((page) => requirePageNumber(page, numPages.value))
            .filter((page) => {
                const resource = resources.get(page);
                return resource.shown !== null && resource.layers === 'canvas-only' && !isPdfPageBusy(resource);
            });
        if (promotionPages.length === 0) {
            return null;
        }
        const range = {
            start: Math.min(...promotionPages),
            end: Math.max(...promotionPages),
        };
        return {
            range,
            options: {
                bufferOverride: 0,
                contentIntent: 'layers-only-promotion' as const,
                preserveRenderedPages: true,
                rasterDemandPages: promotionPages,
                renderWindowOverride: range,
            },
        };
    }

    /** Promotes the pages' layers text-first now, or as soon as each page is idle. */
    async function promoteTextLayers(pages: readonly number[]) {
        for (const rawPageNumber of pages) {
            textLayerRenderer.wakeDeferredTextLayer?.(rawPageNumber);
        }
        const promotion = resolveLayerPromotionDemand(pages);
        if (promotion) {
            await renderLayerPromotions(promotion.range, {
                ...promotion.options,
                prioritizeTextLayer: true,
            });
            return;
        }
        for (const rawPageNumber of pages) {
            const pageNumber = requirePageNumber(rawPageNumber, numPages.value);
            const resource = resources.get(pageNumber);
            resources.requestTextFirst(pageNumber, !resource.text && resource.layers !== 'ready');
            void promoteQueuedTextLayer(pageNumber);
        }
    }

    return {
        renderCommittedPageLayers,
        renderLayerPromotions,
        presentPageRenderFailure(
            pageNumber: TPageNumber,
            error: unknown,
            retry?: () => Promise<unknown>,
            isVisible: () => boolean = () => true,
        ) {
            const receipt = logNonCriticalStageError(pageNumber, 'canvas', error);
            if (!receipt) {
                return;
            }
            const present = () =>
                presentPageFailure(pageNumber, 'canvas', {
                    receipt,
                    error,
                    description: t('common.pageRenderFailed'),
                    retry,
                });
            if (isVisible()) {
                return present();
            }
            // Told once the page is seen, while its failure lasts: scrolling it into
            // view keeps the failure; a new attempt or render version ends it.
            const version = resources.get(pageNumber).job?.demand.consumerGeneration;
            const stop = watch(
                () => {
                    const { job } = resources.get(pageNumber);
                    return job?.rasterState === 'failed' && job.demand.consumerGeneration === version ? isVisible() : null;
                },
                (visible) => {
                    if (visible !== false) {
                        stop();
                    }
                    if (visible) {
                        present();
                    }
                },
                { flush: 'sync' },
            );
            options.document.registerDisposable(stop);
        },
        clearPageRenderFailure(pageNumber: TPageNumber) {
            clearPageFailureToast(pageNumber, 'canvas');
        },
        resolveLayerPromotionDemand,
        promoteTextLayers,
        cleanupAllLayers,
        dispose() {
            lifetime.abort();
            clearAllPageFailureToasts();
        },
        releasePageLayers,
        releasePageTextLayer,
        applySearchHighlights: searchController.applySearchHighlights,
        annotationProjectionReady,
        annotationPaintIdentity,
        isAnnotationInputCurrent: (pageNumber: TPageNumber, input: IPdfAnnotationRenderInput | undefined) =>
            !input || (input.document === pdfDocument.value && input.signature === annotationPaintIdentity(pageNumber)),
        async prepareCanvasAnnotations(
            page: IPdfPage,
            captureSettlement?: TPdfPageOperationSettlementCapture,
            signal?: AbortSignal,
            reserveAppearanceBytes?: (bytes: number) => void,
            accepted?: IAcceptedNativeTextBox,
        ) {
            const parsed = getParsedPageAnnotations(page);
            captureSettlement?.(
                parsed.then(
                    () => undefined,
                    () => undefined,
                ),
            );
            return projection.value?.preparePagePaint(page, await parsed, signal, reserveAppearanceBytes, accepted);
        },
        cancelPendingSearchScroll: searchController.invalidatePendingRequests,
        // The raster bakes pixels that survive until the page is re-rendered, so it
        // must follow the store alone. Deferring suppression until a managed shape's
        // overlay is mounted — as the annotation layer does, where the decision is
        // revisited on every DOM sync — would bake native ink under the overlay.
        canvasHiddenAnnotationIds,
        thumbnailHiddenAnnotationIds,
        attachAnnotationProjection(attached: IPdfAnnotationProjection) {
            projection.value = attached;
            return () => {
                if (projection.value !== attached) {
                    return;
                }
                projection.value = null;
            };
        },
    };
};
