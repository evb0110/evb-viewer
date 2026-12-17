import type { TFitMode, TPdfViewRotation, TPdfViewMode, TZoomMode } from '@contracts/shared';
import { parsePageNumber, requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

import { onScopeDispose, type ComputedRef, type Ref } from 'vue';
import { useResizeObserver } from '@vueuse/core';
import {
    getLayoutContentWidth,
    getLayoutRowHeight,
    getLayoutRowTop,
    type TPdfLayoutRowScaleMode,
} from '@app/modules/document-viewer/public';
import { getPageRowBoundsForViewMode } from '@app/modules/document-viewer/public/layout';
import { getCurrentSpreadRenderedBoundsFromMetrics } from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/getCurrentSpreadRenderedBoundsFromMetrics';
import { resolveHorizontalScrollClampForActiveSpread as resolveActiveSpreadHorizontalScrollClamp } from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/resolveHorizontalScrollClampForActiveSpread';
import {
    HORIZONTAL_SCROLL_CLAMP_EPSILON_PX,
    resolvePageBoundedHorizontalScroll,
} from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/resolvePageBoundedHorizontalScroll';
import { usePdfViewerVirtualization } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerVirtualization';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import type { IPdfViewportWritePort } from '@app/modules/pdf-viewer/runtime/viewport/pdfViewportWritePort';
import type { IPdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

interface IUsePdfViewportViewModelOptions {
    performancePolicy: IPdfRenderPerformancePolicy;
    isActive: ComputedRef<boolean>;
    isResizing?: ComputedRef<boolean>;
    viewerContainer: Ref<HTMLElement | null>;
    bufferPages: ComputedRef<number>;
    viewMode: ComputedRef<TPdfViewMode>;
    viewRotation?: ComputedRef<TPdfViewRotation>;
    equalizePageWidths?: ComputedRef<boolean>;
    numPages: Ref<number>;
    currentPage: Ref<number>;
    continuousScroll: ComputedRef<boolean>;
    basePageWidth: Ref<number | null>;
    basePageHeight: Ref<number | null>;
    pageMetrics: Ref<IPdfPageMetric[]>;
    pageMetricsVersion: Ref<number>;
    effectiveScale: Ref<number>;
    outputScale?: Readonly<Ref<number>> | undefined;
    rowScaleMode?: ComputedRef<TPdfLayoutRowScaleMode> | undefined;
    targetRowHeight?: Readonly<Ref<number | null>> | undefined;
    shouldReserveFitHeightHorizontalScrollbar?: ((container: HTMLElement, page: TPageNumber) => boolean) | undefined;
    doesFitHeightSpreadFitWidth: (container: HTMLElement, page: TPageNumber) => boolean;
    scaledMargin: Ref<number>;
    visibleRange: Ref<{
        start: number;
        end: number;
    }>;
    navigationAnchorPage: ComputedRef<number | null>;
    physicalScrollOrigin: Readonly<Ref<number>>;
    navigationVisualHandoffTargetPage?: ComputedRef<number | null> | undefined;
    getCommittedPageScale?: ((pageNumber: TPageNumber) => number | null) | undefined;
    scaleContainerStyle: ComputedRef<Record<string, string>>;
    selectionMarkupStyle: ComputedRef<Record<string, string> | null>;
    viewportWritePort: IPdfViewportWritePort;
    classState: {
        isDragging: Ref<boolean>;
        isViewerPanDragModeActive: ComputedRef<boolean>;
        isSelectionMarkupToolActive: ComputedRef<boolean>;
        isPlacementToolActive: ComputedRef<boolean>;
        isTextSelectionModeActive: ComputedRef<boolean>;
        fitMode: ComputedRef<TFitMode>;
        zoomMode: ComputedRef<TZoomMode>;
    };
}

export const usePdfViewportViewModel = (options: IUsePdfViewportViewModelOptions) => {
    const viewRotation = options.viewRotation ?? computed<TPdfViewRotation>(() => 0);
    const equalizePageWidths = options.equalizePageWidths ?? computed(() => false);
    const fitWidthHorizontalScrollLocked = ref(false);
    const viewportDimensionVersion = ref(0);
    let cachedViewportBox: {
        container: HTMLElement;
        clientWidth: number;
        clientHeight: number;
    } | null = null;

    function refreshCachedViewportBox(container: HTMLElement | null) {
        if (!container) {
            cachedViewportBox = null;
            return;
        }
        cachedViewportBox = {
            container,
            clientWidth: container.clientWidth,
            clientHeight: container.clientHeight,
        };
    }

    function readCachedViewportWidth(container: HTMLElement) {
        if (cachedViewportBox?.container === container && cachedViewportBox.clientWidth > 0) {
            return cachedViewportBox.clientWidth;
        }
        refreshCachedViewportBox(container);
        return cachedViewportBox?.clientWidth ?? 0;
    }

    function readCachedViewportHeight(container: HTMLElement) {
        if (cachedViewportBox?.container === container && cachedViewportBox.clientHeight > 0) {
            return cachedViewportBox.clientHeight;
        }
        refreshCachedViewportBox(container);
        return cachedViewportBox?.clientHeight ?? 0;
    }
    let lastHorizontalClampCache: {
        container: HTMLElement;
        key: string;
        elements: HTMLElement[];
        scrollLeft: number;
        result: { scrollLeft: number; shouldLock: boolean };
    } | null = null;
    const observedActiveRowElements = new Set<HTMLElement>();
    let activeRowGeometryObserver: ResizeObserver | null = null;
    function getActiveRowGeometryObserver() {
        if (activeRowGeometryObserver === null && typeof ResizeObserver !== 'undefined') {
            activeRowGeometryObserver = new ResizeObserver(() => {
                lastHorizontalClampCache = null;
                if (options.isResizing?.value) {
                    return;
                }
                syncHorizontalScrollForZoomMode();
            });
        }
        return activeRowGeometryObserver;
    }
    function clearObservedActiveRowElements() {
        if (observedActiveRowElements.size === 0) {
            return;
        }
        for (const element of observedActiveRowElements) {
            activeRowGeometryObserver?.unobserve(element);
        }
        observedActiveRowElements.clear();
    }
    function syncObservedActiveRowElements(elements: readonly HTMLElement[]) {
        if (elements.length === observedActiveRowElements.size && elements.every((element) => observedActiveRowElements.has(element))) {
            return;
        }
        clearObservedActiveRowElements();
        const observer = getActiveRowGeometryObserver();
        for (const element of elements) {
            observedActiveRowElements.add(element);
            observer?.observe(element);
        }
    }
    function invalidateHorizontalClampCache() {
        lastHorizontalClampCache = null;
        clearObservedActiveRowElements();
    }
    onScopeDispose(() => {
        activeRowGeometryObserver?.disconnect();
        observedActiveRowElements.clear();
    });
    let writeSequence = 0;
    const writeLeft = (container: HTMLElement, left: number, reason: string) => {
        writeSequence += 1;
        const intentId = `viewport-clamp-${writeSequence}`;
        options.viewportWritePort.apply(container, {
            intent: options.viewportWritePort.beginIntent(intentId),
            reason,
            left,
        });
    };

    useResizeObserver(options.viewerContainer, () => {
        refreshCachedViewportBox(options.viewerContainer.value);
        if (options.isResizing?.value) {
            return;
        }
        viewportDimensionVersion.value += 1;
        lastHorizontalClampCache = null;
    });
    watch(options.viewerContainer, (container) => {
        refreshCachedViewportBox(container);
    });
    if (options.isResizing) {
        watch(options.isResizing, (resizing, wasResizing) => {
            if (wasResizing && !resizing) {
                refreshCachedViewportBox(options.viewerContainer.value);
                viewportDimensionVersion.value += 1;
                lastHorizontalClampCache = null;
            }
        });
    }

    const virtualization = usePdfViewerVirtualization({
        performancePolicy: options.performancePolicy,
        isActive: options.isActive,
        bufferPages: options.bufferPages,
        viewMode: options.viewMode,
        viewRotation,
        equalizePageWidths,
        numPages: options.numPages,
        currentPage: options.currentPage,
        continuousScroll: options.continuousScroll,
        basePageWidth: options.basePageWidth,
        basePageHeight: options.basePageHeight,
        pageMetrics: options.pageMetrics,
        pageMetricsVersion: options.pageMetricsVersion,
        effectiveScale: options.effectiveScale,
        outputScale: options.outputScale,
        rowScaleMode: options.rowScaleMode,
        targetRowHeight: options.targetRowHeight,
        scaledMargin: options.scaledMargin,
        visibleRange: options.visibleRange,
        navigationAnchorPage: options.navigationAnchorPage,
        physicalScrollOrigin: options.physicalScrollOrigin,
        navigationVisualHandoffTargetPage: options.navigationVisualHandoffTargetPage,
        getCommittedPageScale: options.getCommittedPageScale,
    });

    function getSpreadMetricScale(pageNumber: TPageNumber) {
        const layoutScale = virtualization.getPageLayoutScale(pageNumber);
        const layoutWidth = virtualization.pageLayout.value?.base.pageWidths[pageNumber - 1];
        const metricWidth = virtualization.getPageLayoutMetric(pageNumber)?.width;
        if (
            layoutWidth !== undefined &&
            metricWidth !== undefined &&
            layoutWidth > 0 &&
            metricWidth > 0 &&
            Math.abs(metricWidth - layoutWidth) > 0.01
        ) {
            return (metricWidth * layoutScale) / layoutWidth;
        }
        return layoutScale;
    }

    function spreadMetrics(container: HTMLElement, viewportWidth?: number) {
        const layout = virtualization.pageLayout.value;
        return {
            container,
            basePageWidth: options.basePageWidth.value,
            basePageHeight: options.basePageHeight.value,
            numPages: options.numPages.value,
            pageWidths: layout?.base.pageWidths ?? [],
            viewMode: options.viewMode.value,
            effectiveScale: options.effectiveScale.value,
            getScaleForPage: getSpreadMetricScale,
            scaledMargin: options.scaledMargin.value,
            viewportWidth,
            dimensionRoundStep: layout?.dimensionRoundStep,
        };
    }

    const renderedSpreadBounds = computed(() => {
        void viewportDimensionVersion.value;
        const container = options.viewerContainer.value;
        const currentPage = parsePageNumber(options.currentPage.value, options.numPages.value);
        return container && currentPage !== null
            ? getCurrentSpreadRenderedBoundsFromMetrics({
                  ...spreadMetrics(container, readCachedViewportWidth(container)),
                  currentPage,
              })
            : null;
    });

    interface ILiveContinuousViewportSnapshot {
        readonly docTop: number;
        readonly viewportHeight: number;
        readonly viewportWidth: number;
    }

    function readLiveContinuousViewportSnapshot(container: HTMLElement): ILiveContinuousViewportSnapshot {
        const viewportWidth = container.clientWidth;
        const viewportHeight = container.clientHeight;
        cachedViewportBox = {
            container,
            clientWidth: viewportWidth,
            clientHeight: viewportHeight,
        };
        return {
            docTop: options.physicalScrollOrigin.value + container.scrollTop,
            viewportHeight,
            viewportWidth,
        };
    }

    function resolveVisibleContinuousSpreadBounds(
        container: HTMLElement,
        currentPage: TPageNumber,
        viewport: { readonly viewportWidth: number; readonly liveSlice?: { readonly docTop: number; readonly viewportHeight: number } },
    ) {
        const layout = virtualization.pageLayout.value;
        const margin = options.scaledMargin.value;
        const trackWidth = virtualScrollWidth.value;
        // Track visibleRange reactively so computed lock state updates as scrolling settles.
        const reactiveRange = options.visibleRange.value;
        if (!layout || !options.continuousScroll.value || options.numPages.value <= 0) {
            return renderedSpreadBounds.value
                ? {
                      left: Math.max(margin, (Math.max(viewport.viewportWidth, trackWidth) - renderedSpreadBounds.value.width) / 2),
                      width: renderedSpreadBounds.value.width,
                      outerWidth: renderedSpreadBounds.value.width + margin * 2,
                  }
                : null;
        }
        let widest: { left: number; width: number; outerWidth: number } | null = null;
        const metrics = spreadMetrics(container, viewport.viewportWidth);
        const visitedRows = new Set<number>();
        const inspectPage = (pageNumber: number) => {
            const normalized = requirePageNumber(pageNumber, options.numPages.value);
            const row = getPageRowBoundsForViewMode({
                pageNumber: normalized,
                viewMode: options.viewMode.value,
                totalPages: options.numPages.value,
            });
            if (visitedRows.has(row.start)) {
                return;
            }
            visitedRows.add(row.start);
            const bounds = getCurrentSpreadRenderedBoundsFromMetrics({ ...metrics, currentPage: row.start, trackWidth });
            if (bounds && (!widest || bounds.width > widest.width)) {
                widest = {
                    ...bounds,
                    outerWidth: bounds.width + margin * 2,
                };
            }
        };
        const rowCount = layout.base.rowStartPages.length;
        if (viewport.liveSlice && viewport.liveSlice.viewportHeight > 0 && rowCount > 0) {
            // Compute intersecting rows from live scrollTop so scroll-time clamping
            // reflects rows currently in view before visibleRange is refreshed.
            const { docTop, viewportHeight } = viewport.liveSlice;
            const docBottom = docTop + viewportHeight;
            let low = 0;
            let high = rowCount;
            while (low < high) {
                const middle = low + Math.floor((high - low) / 2);
                if (getLayoutRowTop(layout, middle) + getLayoutRowHeight(layout, middle) < docTop) {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            for (let rowIndex = low; rowIndex < rowCount; rowIndex += 1) {
                if (getLayoutRowTop(layout, rowIndex) > docBottom) {
                    break;
                }
                const startPage = layout.base.rowStartPages[rowIndex];
                if (startPage !== undefined) {
                    inspectPage(startPage);
                }
            }
            if (widest !== null) {
                return widest;
            }
        }
        inspectPage(currentPage);
        const rangeStart = Math.max(1, Math.min(options.numPages.value, reactiveRange.start));
        const rangeEnd = Math.max(rangeStart, Math.min(options.numPages.value, reactiveRange.end));
        for (let pageNumber = rangeStart; pageNumber <= rangeEnd; pageNumber += 1) {
            inspectPage(pageNumber);
        }
        return widest;
    }

    function resolveVisibleContinuousOuterWidth(
        container: HTMLElement,
        currentPage: TPageNumber,
        viewport: { readonly viewportWidth: number; readonly liveSlice?: { readonly docTop: number; readonly viewportHeight: number } },
    ) {
        return resolveVisibleContinuousSpreadBounds(container, currentPage, viewport)?.outerWidth ?? 0;
    }

    // Output 3 (§5.2): one horizontal content extent shared with pdfViewportGeometry.
    const virtualScrollWidth = computed(() => {
        void viewportDimensionVersion.value;
        const container = options.viewerContainer.value;
        const layout = virtualization.pageLayout.value;
        if (options.continuousScroll.value && layout && container) {
            return getLayoutContentWidth(layout, readCachedViewportWidth(container), options.scaledMargin.value);
        }
        return (renderedSpreadBounds.value?.width ?? 0) + options.scaledMargin.value * 2;
    });

    // Chromium includes empty gutters in its scrollLeft limit. Extend only
    // the spacer by the mirror gutter, or both gutters without a vertical bar.
    const scrollEndGutter = computed(() => {
        void viewportDimensionVersion.value;
        const container = options.viewerContainer.value;
        if (!container?.clientLeft || virtualScrollWidth.value <= readCachedViewportWidth(container)) {
            return 0;
        }
        const layout = virtualization.pageLayout.value;
        const row = options.continuousScroll.value ? undefined : layout?.base.pageRowIndices[options.currentPage.value - 1];
        const height =
            !layout || row === undefined
                ? virtualization.virtualScrollHeight.value
                : getLayoutRowHeight(layout, row) + layout.paddingTop + layout.paddingBottom;
        return container.clientLeft * (Math.round(height) > readCachedViewportHeight(container) ? 1 : 2);
    });

    const scrollTrackExtent = computed(() => virtualScrollWidth.value + scrollEndGutter.value);

    const containerStyle = computed(() => ({
        ...options.scaleContainerStyle.value,
        ...(options.selectionMarkupStyle.value ?? {}),
        '--pdf-virtual-scroll-height': `${virtualization.virtualScrollHeight.value}px`,
        '--pdf-virtual-scroll-width': `${virtualScrollWidth.value}px`,
        '--pdf-scroll-extent': `${scrollTrackExtent.value}px`,
    }));

    // Output 1 (§5.2): classic horizontal scrollbar height reservation (decided
    // from unobstructed height before solving Fit Height to prevent hysteresis).
    const reserveFitHeightHorizontalScrollbar = computed(() => {
        void viewportDimensionVersion.value;
        void options.pageMetricsVersion.value;
        const container = options.viewerContainer.value;
        const currentPage = parsePageNumber(options.currentPage.value, options.numPages.value);
        if (!container || currentPage === null || options.classState.zoomMode.value !== 'fit-height') {
            return false;
        }
        if (options.shouldReserveFitHeightHorizontalScrollbar) {
            return options.shouldReserveFitHeightHorizontalScrollbar(container, currentPage);
        }
        return !options.doesFitHeightSpreadFitWidth(container, currentPage);
    });

    // Output 2 (§5.2): lateral pan availability derived from actual rendered
    // geometry under the active policy, never locking pan while a wider visible
    // row or the reserved track overflows.
    const isActiveSpreadHorizontalScrollLocked = computed(() => {
        void viewportDimensionVersion.value;
        const container = options.viewerContainer.value;
        const currentPage = parsePageNumber(options.currentPage.value, options.numPages.value);
        if (!container || currentPage === null) {
            return false;
        }
        const zoomMode = options.classState.zoomMode.value;
        if (zoomMode === 'fit-height' && reserveFitHeightHorizontalScrollbar.value) {
            return false;
        }
        const viewportWidth = readCachedViewportWidth(container);
        if (options.continuousScroll.value && virtualization.pageLayout.value) {
            const outerWidth =
                zoomMode === 'custom'
                    ? resolveVisibleContinuousOuterWidth(container, currentPage, { viewportWidth })
                    : Math.max(virtualScrollWidth.value, resolveVisibleContinuousOuterWidth(container, currentPage, { viewportWidth }));
            return outerWidth <= viewportWidth + HORIZONTAL_SCROLL_CLAMP_EPSILON_PX;
        }
        return renderedSpreadBounds.value
            ? renderedSpreadBounds.value.width + options.scaledMargin.value * 2 <= viewportWidth + HORIZONTAL_SCROLL_CLAMP_EPSILON_PX
            : container.scrollWidth <= viewportWidth + HORIZONTAL_SCROLL_CLAMP_EPSILON_PX;
    });

    const isHorizontalScrollLocked = computed(() => fitWidthHorizontalScrollLocked.value || isActiveSpreadHorizontalScrollLocked.value);

    const viewerClass = computed(() => ({
        'is-dragging': options.classState.isDragging.value,
        'drag-mode': options.classState.isViewerPanDragModeActive.value,
        'is-selection-markup-tool': options.classState.isSelectionMarkupToolActive.value,
        'is-placement-tool': options.classState.isPlacementToolActive.value,
        'is-text-selection-mode': options.classState.isTextSelectionModeActive.value,
        'pdfViewer--single-page': !options.continuousScroll.value,
        'pdfViewer--mode-single': options.viewMode.value === 'single',
        'pdfViewer--mode-facing': options.viewMode.value === 'facing',
        'pdfViewer--mode-facing-first-single': options.viewMode.value === 'facing-first-single',
        'pdfViewer--fit-width': options.classState.zoomMode.value === 'fit-width',
        'pdfViewer--fit-width-page-fits': fitWidthHorizontalScrollLocked.value,
        'pdfViewer--fit-height': options.classState.fitMode.value === 'height',
        'pdfViewer--fit-height-overflow': reserveFitHeightHorizontalScrollbar.value,
        'pdfViewer--active-spread-fits-width': isActiveSpreadHorizontalScrollLocked.value,
    }));

    function resolveActiveSpreadHorizontalScrollLock() {
        const container = options.viewerContainer.value;
        if (!container) {
            return false;
        }

        const shouldLock = isActiveSpreadHorizontalScrollLocked.value;
        if (shouldLock) {
            const trackWidth = Math.max(container.clientWidth, virtualScrollWidth.value);
            const targetScrollLeft = Math.max(0, (trackWidth - container.clientWidth) / 2);
            if (Math.abs(container.scrollLeft - targetScrollLeft) > HORIZONTAL_SCROLL_CLAMP_EPSILON_PX) {
                writeLeft(container, targetScrollLeft, 'active-spread-fit-clamp');
            }
        }

        return shouldLock;
    }

    function resolveContinuousVisibleHorizontalScrollClamp(
        container: HTMLElement,
        liveViewport = readLiveContinuousViewportSnapshot(container),
    ) {
        if (!options.continuousScroll.value || !virtualization.pageLayout.value) {
            return null;
        }
        const currentPage = parsePageNumber(options.currentPage.value, options.numPages.value);
        if (currentPage === null) {
            fitWidthHorizontalScrollLocked.value = false;
            return null;
        }
        const visibleBounds = resolveVisibleContinuousSpreadBounds(container, currentPage, {
            viewportWidth: liveViewport.viewportWidth,
            liveSlice: liveViewport,
        });
        if (!visibleBounds) {
            fitWidthHorizontalScrollLocked.value = false;
            return null;
        }
        const scrollClamp = resolvePageBoundedHorizontalScroll({
            scrollLeft: container.scrollLeft,
            viewportWidth: liveViewport.viewportWidth,
            pageLeft: visibleBounds.left,
            pageWidth: visibleBounds.width,
            margin: options.scaledMargin.value,
            epsilon: HORIZONTAL_SCROLL_CLAMP_EPSILON_PX,
        });
        if (!scrollClamp) {
            fitWidthHorizontalScrollLocked.value = false;
            return null;
        }
        const preserveFitHeightBar = options.classState.zoomMode.value === 'fit-height' && reserveFitHeightHorizontalScrollbar.value;
        const shouldLock = preserveFitHeightBar ? false : scrollClamp.shouldLock;
        fitWidthHorizontalScrollLocked.value = options.classState.fitMode.value === 'width' ? shouldLock : false;
        return {
            ...scrollClamp,
            shouldLock,
        };
    }

    function resolveHorizontalScrollClampForActiveSpread(prefetchedViewport?: ILiveContinuousViewportSnapshot | null) {
        const container = options.viewerContainer.value;
        const currentPage = parsePageNumber(options.currentPage.value, options.numPages.value);
        const liveViewport = container ? (prefetchedViewport ?? readLiveContinuousViewportSnapshot(container)) : null;
        // A narrow indicator row cannot lock pan while a wider row is visible.
        if (
            !container ||
            !liveViewport ||
            options.classState.fitMode.value !== 'width' ||
            currentPage === null ||
            (options.continuousScroll.value &&
                resolveVisibleContinuousOuterWidth(container, currentPage, {
                    viewportWidth: liveViewport.viewportWidth,
                    liveSlice: liveViewport,
                }) >
                    liveViewport.viewportWidth + HORIZONTAL_SCROLL_CLAMP_EPSILON_PX)
        ) {
            fitWidthHorizontalScrollLocked.value = false;
            invalidateHorizontalClampCache();
            return null;
        }

        const isHandoffActive =
            (options.navigationVisualHandoffTargetPage?.value ?? null) !== null || options.navigationAnchorPage.value !== null;
        const rowBounds = getPageRowBoundsForViewMode({
            pageNumber: currentPage,
            viewMode: options.viewMode.value,
            totalPages: options.numPages.value,
        });
        const activeRowElements: HTMLElement[] = [];
        const activeRowStyleWidths: string[] = [];
        const activeRowScales: number[] = [];
        let canUseStableDomCache = !isHandoffActive;
        for (let pageNumber = Number(rowBounds.start); pageNumber <= rowBounds.end; pageNumber += 1) {
            const normalizedPage = requirePageNumber(pageNumber, options.numPages.value);
            activeRowScales.push(virtualization.getPageLayoutScale(normalizedPage));
            if (!canUseStableDomCache) {
                continue;
            }
            const pageElement = container.querySelector<HTMLElement>(`.page_container[data-page="${normalizedPage}"]`);
            if (!pageElement || pageElement.classList.contains('page_container--buffered')) {
                canUseStableDomCache = false;
                continue;
            }
            activeRowElements.push(pageElement);
            activeRowStyleWidths.push(pageElement.style.width);
        }

        const clampKey = [
            currentPage,
            options.viewMode.value,
            viewRotation.value,
            equalizePageWidths.value ? 1 : 0,
            options.numPages.value,
            options.effectiveScale.value,
            activeRowScales.join(','),
            activeRowStyleWidths.join(','),
            options.scaledMargin.value,
            viewportDimensionVersion.value,
            options.pageMetricsVersion.value,
            container.clientWidth,
        ].join(':');
        if (
            canUseStableDomCache &&
            lastHorizontalClampCache &&
            lastHorizontalClampCache.container === container &&
            lastHorizontalClampCache.key === clampKey &&
            lastHorizontalClampCache.elements.length === activeRowElements.length &&
            lastHorizontalClampCache.elements.every((element, index) => element === activeRowElements[index]) &&
            Math.abs(container.scrollLeft - lastHorizontalClampCache.scrollLeft) <= HORIZONTAL_SCROLL_CLAMP_EPSILON_PX
        ) {
            fitWidthHorizontalScrollLocked.value = lastHorizontalClampCache.result.shouldLock;
            return lastHorizontalClampCache.result;
        }

        const scrollClamp = resolveActiveSpreadHorizontalScrollClamp({
            ...spreadMetrics(container),
            fitMode: options.classState.fitMode.value,
            pageNumber: currentPage,
            epsilon: HORIZONTAL_SCROLL_CLAMP_EPSILON_PX,
            trackWidth: virtualScrollWidth.value,
        });
        fitWidthHorizontalScrollLocked.value = scrollClamp?.shouldLock ?? false;
        if (
            canUseStableDomCache &&
            scrollClamp &&
            Math.abs(container.scrollLeft - scrollClamp.scrollLeft) <= HORIZONTAL_SCROLL_CLAMP_EPSILON_PX
        ) {
            syncObservedActiveRowElements(activeRowElements);
            lastHorizontalClampCache = {
                container,
                key: clampKey,
                elements: activeRowElements,
                scrollLeft: container.scrollLeft,
                result: scrollClamp,
            };
        } else {
            invalidateHorizontalClampCache();
        }
        return scrollClamp;
    }

    function syncHorizontalScrollForZoomMode() {
        const container = options.viewerContainer.value;
        if (!container) {
            fitWidthHorizontalScrollLocked.value = false;
            return false;
        }

        const liveViewport = readLiveContinuousViewportSnapshot(container);
        const continuousClamp = resolveContinuousVisibleHorizontalScrollClamp(container, liveViewport);
        if (continuousClamp) {
            const scrollDelta = Math.abs(container.scrollLeft - continuousClamp.scrollLeft);
            if (scrollDelta > HORIZONTAL_SCROLL_CLAMP_EPSILON_PX) {
                writeLeft(container, continuousClamp.scrollLeft, 'fit-width-clamp');
            }
            return continuousClamp.shouldLock;
        }

        const scrollClamp = resolveHorizontalScrollClampForActiveSpread(liveViewport);
        if (scrollClamp) {
            const scrollDelta = Math.abs(container.scrollLeft - scrollClamp.scrollLeft);
            if (scrollDelta > HORIZONTAL_SCROLL_CLAMP_EPSILON_PX) {
                writeLeft(container, scrollClamp.scrollLeft, 'fit-width-clamp');
            }
            return scrollClamp.shouldLock;
        }

        if (resolveActiveSpreadHorizontalScrollLock()) {
            return true;
        }

        if (
            (options.classState.zoomMode.value === 'fit-width' || options.classState.zoomMode.value === 'fit-height') &&
            container.scrollWidth <= container.clientWidth &&
            container.scrollLeft !== 0
        ) {
            writeLeft(container, 0, 'fit-mode-center');
        }
        return false;
    }

    return {
        ...virtualization,
        containerStyle,
        scrollTrackExtent,
        viewerClass,
        isActiveSpreadHorizontalScrollLocked,
        isHorizontalScrollLocked,
        resolveHorizontalScrollClampForActiveSpread,
        syncHorizontalScrollForZoomMode,
    };
};
