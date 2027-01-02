import { clampPageNumber, requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

import type { ComputedRef, Ref } from 'vue';
import { range } from 'es-toolkit/math';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import type { TPdfViewMode, TPdfViewRotation } from '@contracts/shared';
import {
    buildPageLayoutMetrics,
    getIndexedValue,
    getPageMetricMaximum,
    normalizePageMetrics,
    getLayoutContentHeight,
    getLayoutPageScale,
    getLayoutPhysicalScrollSegment,
    getLayoutRowHeight,
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    createAnchorPageWindow,
    type IPdfPageLayoutMetrics,
    type TPdfLayoutRowScaleMode,
} from '@app/modules/document-viewer/public';
import { getPageRowBoundsForViewMode } from '@app/modules/document-viewer/public/layout';
import {
    getLeadingSpacerHeightForPage,
    getInterSegmentSpacerHeight,
    getPageRowBounds,
    getTrailingSpacerHeightForPage,
    getPageTop,
} from '@app/modules/pdf-viewer/engine/pdfPageLayout';
import {
    buildPdfPageScaleStyle,
    createPdfPageScale,
    resolvePdfPagePixelGrid,
    resolvePdfPageScaleRounding,
} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import type { IPdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

export interface IPdfVirtualPageSegment {
    end: number;
    key: string;
    pages: number[];
    spacerBeforeStyle: Record<string, string> | null;
    start: number;
}

interface IUsePdfViewerVirtualizationOptions {
    performancePolicy: IPdfRenderPerformancePolicy;
    // The document session stays mounted while another workspace surface owns
    // the document. Do not turn a stale hidden viewport range into page VNodes.
    isActive?: Ref<boolean>;
    bufferPages: ComputedRef<number>;
    viewMode: ComputedRef<TPdfViewMode>;
    rightToLeft?: ComputedRef<boolean>;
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
    scaledMargin: Ref<number>;
    visibleRange: Ref<{
        start: number;
        end: number;
    }>;
    navigationAnchorPage: Ref<number | null>;
    /** Document offset of the page track's top, owned by the viewport session. */
    physicalScrollOrigin: Readonly<Ref<number>>;
    navigationVisualHandoffTargetPage?: Readonly<Ref<number | null>> | undefined;
    getCommittedPageScale?: ((pageNumber: TPageNumber) => number | null) | undefined;
}

const VIRTUAL_MOUNT_BUFFER_MIN = 6;
const PAGED_MOUNT_ROW_BUFFER_BEFORE_MIN = 1;
const PAGED_MOUNT_ROW_BUFFER_AFTER_MIN = 2;
export { PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT };

interface IPageWindow {
    start: number;
    end: number;
}

function mergePdfRowWindows(layout: NonNullable<ReturnType<typeof buildPageLayoutMetrics>>, windows: readonly IPageWindow[]) {
    const rowWindows = windows
        .map((window) => ({
            start: getPageRowBounds(layout, requirePageNumber(window.start, layout.base.totalPages))?.start ?? window.start,
            end: getPageRowBounds(layout, requirePageNumber(window.end, layout.base.totalPages))?.end ?? window.end,
        }))
        .sort((left, right) => left.start - right.start);
    const mergedWindows: IPageWindow[] = [];
    for (const window of rowWindows) {
        const previous = mergedWindows.at(-1);
        if (previous && window.start <= previous.end + 1) {
            previous.end = Math.max(previous.end, window.end);
        } else {
            mergedWindows.push({ ...window });
        }
    }
    return mergedWindows;
}

function createVirtualSpacerStyle(height: number) {
    const value = `${height}px`;
    return {
        height: value,
        minHeight: value,
        flexBasis: value,
    };
}

export const usePdfViewerVirtualization = (options: IUsePdfViewerVirtualizationOptions) => {
    const {
        performancePolicy,
        bufferPages,
        viewMode,
        rightToLeft: providedRightToLeft,
        viewRotation: providedViewRotation,
        equalizePageWidths: providedEqualizePageWidths,
        numPages,
        currentPage,
        continuousScroll,
        basePageWidth,
        basePageHeight,
        pageMetrics,
        pageMetricsVersion,
        effectiveScale,
        rowScaleMode: providedRowScaleMode,
        targetRowHeight: providedTargetRowHeight,
        scaledMargin,
        visibleRange,
        navigationAnchorPage,
        navigationVisualHandoffTargetPage,
        getCommittedPageScale,
        physicalScrollOrigin,
    } = options;
    const rightToLeft = providedRightToLeft ?? computed(() => false);
    const viewRotation = providedViewRotation ?? computed<TPdfViewRotation>(() => 0);
    const equalizePageWidths = providedEqualizePageWidths ?? computed(() => false);
    const rowScaleMode = providedRowScaleMode ?? computed<TPdfLayoutRowScaleMode>(() => 'uniform');
    const targetRowHeight = providedTargetRowHeight ?? computed<number | null>(() => null);

    const pageMetricsSnapshot = computed(() => ({
        metrics: pageMetrics.value,
        version: pageMetricsVersion.value,
    }));

    const normalizedPageMetrics = computed(() =>
        normalizePageMetrics({
            pageMetrics: pageMetricsSnapshot.value.metrics,
            totalPages: numPages.value,
            fallbackWidth: basePageWidth.value,
            fallbackHeight: basePageHeight.value,
            viewRotation: viewRotation.value,
            equalizeWidths: equalizePageWidths.value,
        }),
    );

    const maxBasePageHeight = computed(() => getPageMetricMaximum(normalizedPageMetrics.value, 'height'));
    const pageHeightEstimate = computed(() => {
        if (rowScaleMode.value === 'fit-height' && targetRowHeight.value !== null && targetRowHeight.value > 0) {
            return targetRowHeight.value;
        }
        return maxBasePageHeight.value * effectiveScale.value;
    });

    const pageLayout = computed(() => {
        if (numPages.value <= 0 || pageHeightEstimate.value <= 0) {
            return null;
        }

        const isPerRowHeight = rowScaleMode.value === 'fit-height' && targetRowHeight.value !== null && targetRowHeight.value > 0;
        const { scaleRoundY } = resolvePdfPageScaleRounding(options.outputScale?.value);
        return buildPageLayoutMetrics({
            pageMetrics: normalizedPageMetrics.value,
            pageMetricsVersion: pageMetricsSnapshot.value.version,
            totalPages: numPages.value,
            viewMode: viewMode.value,
            ...(rightToLeft.value ? { rightToLeft: true } : {}),
            scale: effectiveScale.value,
            rowScaleMode: isPerRowHeight ? 'fit-height' : 'uniform',
            ...(isPerRowHeight ? { targetRowHeight: targetRowHeight.value } : {}),
            dimensionRoundStep: scaleRoundY,
            gap: scaledMargin.value,
            scaleRowGap: continuousScroll.value,
            paddingTop: scaledMargin.value,
            paddingBottom: scaledMargin.value,
        });
    });

    const physicalScrollSegment = computed(() => {
        const layout = pageLayout.value;
        return layout && continuousScroll.value ? getLayoutPhysicalScrollSegment(layout, physicalScrollOrigin.value) : null;
    });

    function shouldPreserveCommittedPageGeometry(pageNumber: TPageNumber) {
        if (numPages.value <= 0) {
            return false;
        }

        const targetPage = readHandoffTargetPage();
        if (targetPage === null) {
            return false;
        }

        if (pageNumber === targetPage) {
            return false;
        }

        // Continuous scroll can show both the outgoing and destination pages.
        // Keep an outgoing page at its painted size while its older raster
        // stretches; a new current-scale raster already owns its page box.
        // The target itself always prepares at the destination scale.
        if (continuousScroll.value) {
            return true;
        }

        const targetRow = getPageRowBoundsForViewMode({
            pageNumber: clampPageNumber(targetPage, numPages.value),
            viewMode: viewMode.value,
            totalPages: numPages.value,
        });
        return pageNumber < targetRow.start || pageNumber > targetRow.end;
    }

    function readHandoffTargetPage() {
        return navigationVisualHandoffTargetPage === undefined ? navigationAnchorPage.value : navigationVisualHandoffTargetPage.value;
    }

    // The layout page boxes were last laid out with before a handoff began.
    // Capturing the full published layout snapshot keeps outgoing mixed-size
    // rows and both leaves of a retained facing spread at their pre-handoff
    // box scales while their canvases stretch. The post flush observes the
    // layout after the DOM patch, and a change in the same tick as a
    // navigation is not recorded because the handoff is already active.
    let paintedLayout: IPdfPageLayoutMetrics | null = pageLayout.value;
    let paintedNormalizedMetrics: IPdfPageMetric[] = normalizedPageMetrics.value;
    let paintedLayoutScale = effectiveScale.value;
    let paintedOutputScale = options.outputScale?.value;
    watch(
        [pageLayout, normalizedPageMetrics, effectiveScale, readHandoffTargetPage],
        ([layout, metrics, scale, targetPage]) => {
            if (targetPage === null) {
                paintedLayout = layout;
                paintedNormalizedMetrics = metrics;
                paintedLayoutScale = scale;
                paintedOutputScale = options.outputScale?.value;
            }
        },
        { flush: 'post' },
    );

    function getPageProjectedMetric(pageNumber: TPageNumber) {
        if (numPages.value <= 0) {
            return undefined;
        }
        return getIndexedValue(normalizedPageMetrics.value, clampPageNumber(pageNumber, numPages.value) - 1);
    }

    function getPageViewScale(pageNumber: TPageNumber) {
        if (!equalizePageWidths.value) {
            return 1;
        }
        const viewScale = getPageProjectedMetric(pageNumber)?.viewScale;
        return typeof viewScale === 'number' && Number.isFinite(viewScale) && viewScale > 0 ? viewScale : 1;
    }

    function getTargetPageScale(pageNumber: TPageNumber) {
        const layout = pageLayout.value;
        if (!layout || numPages.value <= 0) {
            return effectiveScale.value;
        }
        return getLayoutPageScale(layout, requirePageIndex(clampPageNumber(pageNumber, numPages.value) - 1, layout.base.totalPages));
    }

    function getPaintedPageScale(pageNumber: TPageNumber) {
        if (paintedLayout && paintedLayout.base.totalPages >= pageNumber) {
            return getLayoutPageScale(paintedLayout, requirePageIndex(pageNumber - 1, paintedLayout.base.totalPages));
        }
        return paintedLayoutScale;
    }

    function shouldUsePaintedPageGeometry(pageNumber: TPageNumber) {
        if (!shouldPreserveCommittedPageGeometry(pageNumber)) {
            return false;
        }
        const committedScale = getCommittedPageScale?.(pageNumber);
        if (committedScale === null || committedScale === undefined || !Number.isFinite(committedScale) || committedScale <= 0) {
            return false;
        }
        const targetRenderScale = getTargetPageScale(pageNumber) * getPageViewScale(pageNumber);
        return committedScale !== targetRenderScale || paintedLayout?.dimensionRoundStep !== pageLayout.value?.dimensionRoundStep;
    }

    function getPageOutputScale(pageNumber: TPageNumber) {
        return shouldUsePaintedPageGeometry(pageNumber) ? paintedOutputScale : options.outputScale?.value;
    }

    function getPageLayoutScale(pageNumber: TPageNumber) {
        return shouldUsePaintedPageGeometry(pageNumber) ? getPaintedPageScale(pageNumber) : getTargetPageScale(pageNumber);
    }

    function getPageLayoutMetric(pageNumber: TPageNumber) {
        if (shouldUsePaintedPageGeometry(pageNumber)) {
            return (
                getIndexedValue(paintedNormalizedMetrics, pageNumber - 1) ?? getIndexedValue(normalizedPageMetrics.value, pageNumber - 1)
            );
        }
        return getIndexedValue(normalizedPageMetrics.value, pageNumber - 1);
    }

    function getPageScale(pageNumber: TPageNumber) {
        const metric = getPageLayoutMetric(pageNumber);
        if (!metric) {
            return null;
        }

        return createPdfPageScale(
            getPageLayoutScale(pageNumber) * (metric.viewScale ?? 1),
            metric.userUnit,
            getPageOutputScale(pageNumber),
        );
    }

    function getPagePlaceholderStyle(pageNumber: TPageNumber): Record<string, string> | null {
        const metric = getPageLayoutMetric(pageNumber);
        if (!metric) {
            return null;
        }
        const boxScale = getPageLayoutScale(pageNumber);
        const currentOutputScale = getPageOutputScale(pageNumber);
        const pageScale = createPdfPageScale(boxScale * (metric.viewScale ?? 1), metric.userUnit, currentOutputScale);
        const { cssWidth, cssHeight } = resolvePdfPagePixelGrid(metric.width * boxScale, metric.height * boxScale, currentOutputScale);

        const width = `${cssWidth}px`;
        const height = `${cssHeight}px`;
        return {
            width,
            height,
            '--pdf-page-width': width,
            '--pdf-page-height': height,
            ...buildPdfPageScaleStyle(pageScale),
        };
    }

    const virtualizedContinuousMode = computed(() => continuousScroll.value && numPages.value > 0 && pageHeightEstimate.value > 0);

    const isNavigationAnchorActive = computed(() => navigationAnchorPage.value !== null);

    const virtualMountBuffer = computed(() =>
        isNavigationAnchorActive.value
            ? Math.max(performancePolicy.navigationAnchorRadius, VIRTUAL_MOUNT_BUFFER_MIN, bufferPages.value + 2)
            : Math.max(VIRTUAL_MOUNT_BUFFER_MIN, bufferPages.value + 2),
    );

    const pagedWindowBounds = computed(() => {
        if (numPages.value <= 0) {
            return {
                start: 1,
                end: 0,
            };
        }

        const anchorPage = clampPageNumber(navigationAnchorPage.value ?? currentPage.value, numPages.value);
        return getPageRowBoundsForViewMode({
            pageNumber: anchorPage,
            viewMode: viewMode.value,
            totalPages: numPages.value,
        });
    });

    const pagedPresentationWindowBounds = computed(() => {
        if (numPages.value <= 0) {
            return pagedWindowBounds.value;
        }
        if (navigationVisualHandoffTargetPage?.value === null || navigationVisualHandoffTargetPage?.value === undefined) {
            return pagedWindowBounds.value;
        }
        return getPageRowBoundsForViewMode({
            pageNumber: clampPageNumber(currentPage.value, numPages.value),
            viewMode: viewMode.value,
            totalPages: numPages.value,
        });
    });

    const pagedMountRowsBefore = computed(() => Math.max(PAGED_MOUNT_ROW_BUFFER_BEFORE_MIN, Math.trunc(bufferPages.value) - 1));

    const pagedMountRowsAfter = computed(() => Math.max(PAGED_MOUNT_ROW_BUFFER_AFTER_MIN, Math.trunc(bufferPages.value)));

    const pagedMountedWindowBounds = computed(() => {
        const activeBounds = pagedWindowBounds.value;
        if (activeBounds.end < activeBounds.start) {
            return activeBounds;
        }

        let startBounds = activeBounds;
        for (let rowOffset = 0; rowOffset < pagedMountRowsBefore.value; rowOffset += 1) {
            if (startBounds.start <= 1) {
                break;
            }
            startBounds = getPageRowBoundsForViewMode({
                pageNumber: requirePageNumber(startBounds.start - 1, numPages.value),
                viewMode: viewMode.value,
                totalPages: numPages.value,
            });
        }

        let endBounds = activeBounds;
        for (let rowOffset = 0; rowOffset < pagedMountRowsAfter.value; rowOffset += 1) {
            if (endBounds.end >= numPages.value) {
                break;
            }
            endBounds = getPageRowBoundsForViewMode({
                pageNumber: requirePageNumber(endBounds.end + 1, numPages.value),
                viewMode: viewMode.value,
                totalPages: numPages.value,
            });
        }

        return {
            start: startBounds.start,
            end: endBounds.end,
        };
    });

    function getPagedPagesToRender() {
        const demandBounds = pagedMountedWindowBounds.value;
        const demandPages = demandBounds.end >= demandBounds.start ? range(demandBounds.start, demandBounds.end + 1) : [];
        if (navigationVisualHandoffTargetPage?.value === null || navigationVisualHandoffTargetPage?.value === undefined) {
            return demandPages;
        }
        const presentationBounds = pagedPresentationWindowBounds.value;
        return Array.from(new Set([...demandPages, ...range(presentationBounds.start, presentationBounds.end + 1)])).sort(
            (left, right) => left - right,
        );
    }

    function isPageBuffered(pageNumber: TPageNumber) {
        if (continuousScroll.value) {
            return false;
        }

        const activeBounds = pagedPresentationWindowBounds.value;
        return pageNumber < activeBounds.start || pageNumber > activeBounds.end;
    }

    const baseVirtualWindowStart = computed(() => {
        if (!virtualizedContinuousMode.value) {
            return pagedWindowBounds.value.start;
        }
        return Math.max(1, visibleRange.value.start - virtualMountBuffer.value);
    });

    const baseVirtualWindowEnd = computed(() => {
        if (!virtualizedContinuousMode.value) {
            return pagedWindowBounds.value.end;
        }
        return Math.min(numPages.value, visibleRange.value.end + virtualMountBuffer.value);
    });

    const navigationAnchorWindow = computed<{
        start: number;
        end: number;
    } | null>(() => {
        const anchorPage = navigationAnchorPage.value;
        if (!virtualizedContinuousMode.value || numPages.value <= 0 || anchorPage === null) {
            return null;
        }

        return createAnchorPageWindow({
            anchorPage,
            totalPages: numPages.value,
            radiusPages: virtualMountBuffer.value,
        });
    });

    const virtualWindowStart = computed(() => {
        if (!virtualizedContinuousMode.value) {
            return pagedWindowBounds.value.start;
        }
        if (navigationAnchorWindow.value) {
            return Math.min(baseVirtualWindowStart.value, navigationAnchorWindow.value.start);
        }
        return baseVirtualWindowStart.value;
    });

    const virtualWindowEnd = computed(() => {
        if (!virtualizedContinuousMode.value) {
            return pagedWindowBounds.value.end;
        }
        if (navigationAnchorWindow.value) {
            return Math.max(baseVirtualWindowEnd.value, navigationAnchorWindow.value.end);
        }
        return baseVirtualWindowEnd.value;
    });

    const topVirtualSpacerStyle = computed<Record<string, string> | null>(() => {
        if (!virtualizedContinuousMode.value) {
            return null;
        }
        const layout = pageLayout.value;
        if (!layout) {
            return null;
        }
        const spacerHeight = Math.max(
            0,
            getLeadingSpacerHeightForPage(layout, virtualWindowStartPage.value) - (physicalScrollSegment.value?.origin ?? 0),
        );
        if (spacerHeight <= 0) {
            return null;
        }

        return createVirtualSpacerStyle(spacerHeight);
    });

    const bottomVirtualSpacerStyle = computed<Record<string, string> | null>(() => {
        if (!virtualizedContinuousMode.value) {
            return null;
        }
        const layout = pageLayout.value;
        if (!layout) {
            return null;
        }
        const lastRenderedPage = virtualPageSegments.value.at(-1)?.end ?? virtualWindowEndPage.value;
        const virtualWindowEndPageNumber = requirePageNumber(lastRenderedPage, numPages.value);
        let spacerHeight = getTrailingSpacerHeightForPage(layout, virtualWindowEndPageNumber);
        const segment = physicalScrollSegment.value;
        if (segment) {
            const pageTop = getPageTop(layout, virtualWindowEndPageNumber) ?? segment.origin;
            const rowIndex = layout.base.pageRowIndices[virtualWindowEndPageNumber - 1] ?? -1;
            const rowHeight = rowIndex >= 0 ? getLayoutRowHeight(layout, rowIndex) : 0;
            spacerHeight = Math.min(spacerHeight, Math.max(0, segment.height - (pageTop - segment.origin + rowHeight)));
        }
        if (spacerHeight <= 0) {
            return null;
        }

        return createVirtualSpacerStyle(spacerHeight);
    });

    const pagesToRender = computed<number[]>((previous) => {
        if (numPages.value <= 0) {
            return [];
        }
        if (options.isActive?.value === false) {
            // Keep only the already-mounted visible page(s) while a warm tab is
            // hidden, so returning to the tab paints immediately without
            // materializing a stale range or retaining offscreen buffer pages.
            if (!previous?.length) {
                return [];
            }
            if (!continuousScroll.value) {
                const bounds = pagedPresentationWindowBounds.value;
                return previous.filter((page) => page >= bounds.start && page <= bounds.end && page <= numPages.value);
            }
            const layout = pageLayout.value;
            const rangeStart = Math.max(1, Math.min(numPages.value, visibleRange.value.start));
            const rangeEnd = Math.max(rangeStart, Math.min(numPages.value, visibleRange.value.end));
            const startBounds = layout
                ? getPageRowBounds(layout, requirePageNumber(rangeStart, numPages.value))
                : getPageRowBoundsForViewMode({
                      pageNumber: requirePageNumber(rangeStart, numPages.value),
                      viewMode: viewMode.value,
                      totalPages: numPages.value,
                  });
            const endBounds = layout
                ? getPageRowBounds(layout, requirePageNumber(rangeEnd, numPages.value))
                : getPageRowBoundsForViewMode({
                      pageNumber: requirePageNumber(rangeEnd, numPages.value),
                      viewMode: viewMode.value,
                      totalPages: numPages.value,
                  });
            const minPage = startBounds?.start ?? rangeStart;
            const maxPage = endBounds?.end ?? rangeEnd;
            return previous.filter((page) => page >= minPage && page <= maxPage && page <= numPages.value);
        }

        const layout = pageLayout.value;
        if (!layout) {
            if (!continuousScroll.value) {
                return getPagedPagesToRender();
            }
            const anchorPage = clampPageNumber(navigationAnchorPage.value ?? currentPage.value, numPages.value);
            const window = createAnchorPageWindow({
                anchorPage,
                totalPages: numPages.value,
                radiusPages: performancePolicy.layoutPendingRadius,
            });
            if (!window) {
                return [];
            }
            const startBounds = getPageRowBoundsForViewMode({
                pageNumber: requirePageNumber(window.start, numPages.value),
                viewMode: viewMode.value,
                totalPages: numPages.value,
            });
            const endBounds = getPageRowBoundsForViewMode({
                pageNumber: requirePageNumber(window.end, numPages.value),
                viewMode: viewMode.value,
                totalPages: numPages.value,
            });
            return range(startBounds.start, endBounds.end + 1);
        }

        if (!continuousScroll.value) {
            return getPagedPagesToRender();
        }

        const anchorWindow = navigationAnchorWindow.value;
        if (anchorWindow) {
            // This list is intentionally non-contiguous. Consumers that need
            // DOM spacing use virtualPageSegments below; raster demand may
            // safely iterate the flattened page identities.
            return mergePdfRowWindows(layout, [
                {
                    start: baseVirtualWindowStart.value,
                    end: baseVirtualWindowEnd.value,
                },
                anchorWindow,
            ]).flatMap((window) => range(window.start, window.end + 1));
        }

        const startBounds = getPageRowBounds(layout, requirePageNumber(virtualWindowStart.value, numPages.value));
        const endBounds = getPageRowBounds(layout, requirePageNumber(virtualWindowEnd.value, numPages.value));
        const renderStartPage = startBounds?.start ?? virtualWindowStart.value;
        const renderEndPage = endBounds?.end ?? virtualWindowEnd.value;

        return range(renderStartPage, renderEndPage + 1);
    });

    const virtualPageSegments = computed<IPdfVirtualPageSegment[]>(() => {
        const pages = pagesToRender.value;
        if (!virtualizedContinuousMode.value || pages.length === 0) {
            const start = pages[0];
            const end = pages.at(-1);
            return start === undefined || end === undefined
                ? []
                : [
                      {
                          end,
                          key: `${start}:${end}`,
                          pages,
                          spacerBeforeStyle: null,
                          start,
                      },
                  ];
        }

        const layout = pageLayout.value;
        if (!layout) {
            return [
                {
                    end: pages.at(-1) ?? 0,
                    key: `${pages[0] ?? 0}:${pages.at(-1) ?? 0}`,
                    pages,
                    spacerBeforeStyle: null,
                    start: pages[0] ?? 0,
                },
            ];
        }

        let requestedWindows: Array<{
            start: number;
            end: number;
        }>;
        if (options.isActive?.value === false) {
            requestedWindows = [];
            for (const page of pages) {
                const last = requestedWindows.at(-1);
                if (last && page === last.end + 1) {
                    last.end = page;
                } else {
                    requestedWindows.push({
                        start: page,
                        end: page,
                    });
                }
            }
        } else if (navigationAnchorWindow.value) {
            // Keep the physically visible committed row mounted while the
            // requested row paints in a disjoint offscreen segment. Once the
            // viewport write lands, visibleRange moves to the target and the
            // two windows collapse into one without mounting the pages between.
            requestedWindows = physicalScrollSegment.value
                ? [navigationAnchorWindow.value]
                : [
                      {
                          start: baseVirtualWindowStart.value,
                          end: baseVirtualWindowEnd.value,
                      },
                      navigationAnchorWindow.value,
                  ];
        } else {
            requestedWindows = [
                {
                    start: baseVirtualWindowStart.value,
                    end: baseVirtualWindowEnd.value,
                },
            ];
        }

        // A row outside the physical segment has no place in the track.
        const segment = physicalScrollSegment.value;
        const mergedWindows = mergePdfRowWindows(layout, requestedWindows).flatMap((window) => {
            const start = Math.max(window.start, segment?.firstPage ?? window.start);
            const end = Math.min(window.end, segment?.lastPage ?? window.end);
            return start <= end
                ? [
                      {
                          start,
                          end,
                      },
                  ]
                : [];
        });

        return mergedWindows.map((window, index) => {
            const previous = mergedWindows[index - 1];
            let spacerHeight = getLeadingSpacerHeightForPage(layout, window.start);
            if (index === 0) {
                spacerHeight -= segment?.origin ?? 0;
            }
            if (previous) {
                spacerHeight = getInterSegmentSpacerHeight(
                    layout,
                    requirePageNumber(previous.end, numPages.value),
                    requirePageNumber(window.start, numPages.value),
                );
            }
            return {
                ...window,
                key: `${window.start}:${window.end}`,
                pages: range(window.start, window.end + 1),
                spacerBeforeStyle: spacerHeight > 0 ? createVirtualSpacerStyle(spacerHeight) : null,
            };
        });
    });

    // The scheduler consumes page identities, not a continuous numeric range.
    const disjointPagesToRender = computed(() => virtualPageSegments.value.flatMap((segment) => segment.pages));

    const virtualWindowStartPage = computed(() => {
        if (!virtualizedContinuousMode.value) {
            return pagedWindowBounds.value.start;
        }
        const layout = pageLayout.value;
        if (!layout) {
            return virtualWindowStart.value;
        }
        return getPageRowBounds(layout, requirePageNumber(virtualWindowStart.value, numPages.value))?.start ?? virtualWindowStart.value;
    });

    const virtualWindowEndPage = computed(() => {
        if (!virtualizedContinuousMode.value) {
            return pagedWindowBounds.value.end;
        }

        const layout = pageLayout.value;
        if (!layout) {
            return virtualWindowEnd.value;
        }
        return getPageRowBounds(layout, requirePageNumber(virtualWindowEnd.value, numPages.value))?.end ?? virtualWindowEnd.value;
    });

    const virtualScrollHeight = computed(() => {
        const layout = pageLayout.value;
        return virtualizedContinuousMode.value && layout ? (physicalScrollSegment.value?.height ?? getLayoutContentHeight(layout)) : 0;
    });

    return {
        pageHeightEstimate,
        virtualScrollHeight,
        pageLayout,
        getPageProjectedMetric,
        getPageViewScale,
        getPageLayoutMetric,
        getPageLayoutScale,
        getPageScale,
        getPagePlaceholderStyle,
        virtualizedContinuousMode,
        navigationAnchorWindow,
        virtualWindowStart,
        virtualWindowEnd,
        virtualWindowStartPage,
        virtualWindowEndPage,
        topVirtualSpacerStyle,
        bottomVirtualSpacerStyle,
        pagesToRender: disjointPagesToRender,
        virtualPageSegments,
        isPageBuffered,
    };
};
