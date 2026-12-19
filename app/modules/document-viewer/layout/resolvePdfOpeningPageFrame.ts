import { snapLayoutDimension } from '@app/utils/snapLayoutDimension';
import type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
import type { TFitMode, TDocumentViewMode, TPdfViewRotation, TZoomMode } from '@contracts/shared';
import { requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import { buildPageLayoutMetrics } from '@app/modules/document-viewer/layout/buildPageLayoutMetrics';
import { normalizePageMetrics, projectPdfPageMetricForView } from '@app/modules/document-viewer/layout/normalizePageMetrics';
import { getPageRowBoundsForViewMode } from '@app/modules/document-viewer/layout/getPageRowBoundsForViewMode';
import { resolveCurrentSpreadBaseWidth } from '@app/modules/document-viewer/layout/resolveCurrentSpreadBaseWidth';
import { resolvePdfFitWidthDimensions } from '@app/modules/document-viewer/layout/resolvePdfFitWidthDimensions';
import {
    getLayoutContentHeight,
    getLayoutPageTop,
    getLayoutRowHeight,
    getLayoutRowGap,
    resolveLayoutPhysicalScrollOrigin,
} from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
import {
    doesPdfFitHeightReserveHorizontalScrollbar,
    doesSingleRowFitHeightOverflowWidth,
    resolveFitAvailableHeight,
    resolveFitAvailableWidth,
    resolveFitScaleForRow,
    resolvePdfFitHeightTrackOverflowSummary,
} from '@app/modules/document-viewer/layout/resolveFitLayout';
import {
    createPdfViewportGeometryFromLayout,
    getViewportGeometryRowForPage,
    resolveScrollForPageRect,
    resolveStartAnchorInset,
} from '@app/modules/document-viewer/layout/pdfViewportGeometry';
import { getViewColumnCount } from '@app/utils/pdfViewMode';
import { clampDocumentFitScale, clampDocumentManualZoom } from '@app/modules/document-viewer/zoomPolicy';
import type { IDocumentOpenSurfacePageGeometry } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import { DOCUMENT_PAGE_GUTTER_PX } from '@app/modules/document-viewer/layout/documentPageGutterPx';

export interface IDocumentOpeningPageFramePolicy {
    readonly viewRotation?: TPdfViewRotation | undefined;
    readonly equalizePageWidths?: boolean | undefined;
    readonly fitMode: TFitMode;
    readonly viewMode: TDocumentViewMode;
    readonly zoom: number;
    readonly zoomMode: TZoomMode;
    readonly continuousScroll: boolean;
}

export interface IResolvedOpeningPageFrame {
    readonly style: Readonly<Record<string, string>>;
    readonly scale?: number | undefined;
    readonly targetRowHeight?: number | undefined;
    readonly trailingSpacerHeight?: number | undefined;
}

export function resolvePdfOpeningPageFrameStyle(
    geometry: IDocumentOpenSurfacePageGeometry,
    viewport: {
        width: number;
        height: number;
        scrollbar?: number;
    },
    policy: IDocumentOpeningPageFramePolicy,
    anchor: IPdfSemanticAnchor | undefined,
    dimensionRoundStep: number,
): IResolvedOpeningPageFrame | null {
    const pageMargin = DOCUMENT_PAGE_GUTTER_PX;
    if (
        !Number.isFinite(viewport.width) ||
        !Number.isFinite(viewport.height) ||
        viewport.width <= pageMargin * 2 ||
        viewport.height <= pageMargin * 2
    ) {
        return null;
    }
    const columns = getViewColumnCount(policy.viewMode, geometry.pageCount);
    // The page as the view shows it: a quarter-turned view swaps its sides.
    const viewRotation = policy.viewRotation ?? 0;
    const shown = projectPdfPageMetricForView(geometry, viewRotation);
    // Continuous Fit Width uses one scale for the whole document, set by its
    // widest page as the view shows it (ADR 0006), so the skeleton matches
    // the initial page layout. A quarter turn swaps width and height.
    const fitWidthBase =
        policy.continuousScroll && !policy.equalizePageWidths
            ? Math.max(
                  shown.width,
                  projectPdfPageMetricForView(
                      {
                          width: geometry.widestPageWidth ?? geometry.width,
                          height: geometry.tallestPageHeight ?? geometry.height,
                      },
                      viewRotation,
                  ).width,
              )
            : shown.width;
    const reserveFallbackFitHeightScrollbar =
        policy.zoomMode === 'fit-height' &&
        (viewport.scrollbar ?? 0) > 0 &&
        doesSingleRowFitHeightOverflowWidth({
            rowWidth: shown.width * columns,
            rowHeight: shown.height,
            columns,
            rawWidth: viewport.width,
            unobstructedRawHeight: viewport.height,
            gutter: pageMargin,
        });
    const fallbackFitHeightRawHeight = reserveFallbackFitHeightScrollbar
        ? Math.max(pageMargin * 2 + 1, viewport.height - (viewport.scrollbar ?? 0))
        : viewport.height;
    const availableHeight = resolveFitAvailableHeight(fallbackFitHeightRawHeight, pageMargin);
    const availableWidth = resolveFitAvailableWidth(viewport.width, columns, pageMargin);
    const scale = resolveFitScaleForRow({
        zoomMode: policy.zoomMode,
        manualZoom: policy.zoom,
        availableWidth,
        availableHeight,
        rowWidth: fitWidthBase * columns,
        rowHeight: shown.height,
    });
    const placed = geometry.pages ? placeOnPageLayout(geometry, geometry.pages, policy, anchor, viewport, dimensionRoundStep) : null;
    const width = placed?.width ?? snapLayoutDimension(shown.width * scale, dimensionRoundStep);
    const height = placed?.height ?? snapLayoutDimension(shown.height * scale, dimensionRoundStep);
    if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
        return null;
    }
    return {
        style: Object.freeze({
            '--scale-factor': String(placed?.pageScale ?? scale),
            width: `${String(width)}px`,
            height: `${String(height)}px`,
            ...(placed
                ? {
                      top: `${String(placed.top)}px`,
                      left: `${String(placed.left)}px`,
                  }
                : {}),
        }),
        scale: placed?.scale ?? scale,
        ...(policy.zoomMode === 'fit-height' && policy.continuousScroll
            ? { targetRowHeight: placed?.targetRowHeight ?? availableHeight }
            : {}),
        ...(placed?.trailingSpacerHeight !== undefined ? { trailingSpacerHeight: placed.trailingSpacerHeight } : {}),
    };
}

/**
 * Places the opening page where the viewer will: the document's exact pages
 * laid out as the viewer lays them out (view rotation, rows, spreads), and
 * the open's point placed in that layout. Continuous scroll lays out every
 * row; paged mode shows the page's spread alone. Without every page's shape
 * there is no exact place, and the page keeps the top-centred default.
 */
function placeOnPageLayout(
    geometry: IDocumentOpenSurfacePageGeometry,
    pages: NonNullable<IDocumentOpenSurfacePageGeometry['pages']>,
    policy: IDocumentOpeningPageFramePolicy,
    anchor: IPdfSemanticAnchor | undefined,
    viewport: {
        width: number;
        height: number;
        scrollbar?: number;
    },
    dimensionRoundStep: number,
) {
    if (pages.length !== geometry.pageCount) {
        return null;
    }
    const gutter = DOCUMENT_PAGE_GUTTER_PX;
    const page = requirePageNumber(geometry.pageNumber);
    const metrics = normalizePageMetrics({
        pageMetrics: pages.map((entry) => {
            const turned = entry.rotation === 90 || entry.rotation === 270;
            return {
                width: (turned ? entry.heightPoints : entry.widthPoints) * entry.userUnit,
                height: (turned ? entry.widthPoints : entry.heightPoints) * entry.userUnit,
                rotation: entry.rotation,
                userUnit: entry.userUnit,
            };
        }),
        totalPages: geometry.pageCount,
        fallbackWidth: null,
        fallbackHeight: null,
        viewRotation: policy.viewRotation ?? 0,
        equalizeWidths: policy.equalizePageWidths === true,
    });
    // The viewer's scale: a custom zoom, or the fit of the pages as turned.
    const row = getPageRowBoundsForViewMode({
        pageNumber: page,
        viewMode: policy.viewMode,
        totalPages: geometry.pageCount,
    });
    const isFitHeight = policy.zoomMode === 'fit-height';
    const fitHeightSummary =
        isFitHeight && policy.continuousScroll
            ? resolvePdfFitHeightTrackOverflowSummary({
                  metrics,
                  viewMode: policy.viewMode,
                  totalPages: geometry.pageCount,
                  rawWidth: viewport.width,
                  gutter,
              })
            : null;
    const rowHeight = Math.max(...metrics.slice(row.start - 1, row.end).map((metric) => metric.height));
    const currentSpreadBaseWidth = resolveCurrentSpreadBaseWidth(metrics, policy.viewMode, geometry.pageCount, page) ?? rowHeight;
    const fitWidth = resolvePdfFitWidthDimensions({
        metrics,
        rawSize: viewport.width,
        page,
        currentWidth: currentSpreadBaseWidth,
        viewMode: policy.viewMode,
        totalPages: geometry.pageCount,
        continuousScroll: policy.continuousScroll,
    });
    const isPerRowFitHeight = isFitHeight && policy.continuousScroll;
    let reservedFitHeightScrollbar = false;
    let fitHeightRawHeight = viewport.height;
    if (isFitHeight && (viewport.scrollbar ?? 0) > 0) {
        const shouldReserve =
            policy.continuousScroll && fitHeightSummary
                ? doesPdfFitHeightReserveHorizontalScrollbar(fitHeightSummary, resolveFitAvailableHeight(viewport.height, gutter))
                : doesSingleRowFitHeightOverflowWidth({
                      rowWidth: currentSpreadBaseWidth,
                      rowHeight,
                      columns: row.end - row.start + 1,
                      rawWidth: viewport.width,
                      unobstructedRawHeight: viewport.height,
                      gutter,
                  });
        if (shouldReserve) {
            reservedFitHeightScrollbar = true;
            fitHeightRawHeight = Math.max(gutter * 2 + 1, viewport.height - (viewport.scrollbar ?? 0));
        }
    }
    const availableFitHeight = resolveFitAvailableHeight(fitHeightRawHeight, gutter);
    const scale =
        policy.zoomMode === 'custom'
            ? clampDocumentManualZoom(policy.zoom)
            : clampDocumentFitScale(isFitHeight ? availableFitHeight / rowHeight : fitWidth.availableSize / fitWidth.baseDimension);
    const layout = buildPageLayoutMetrics({
        pageMetrics: metrics,
        totalPages: geometry.pageCount,
        viewMode: policy.viewMode,
        scale,
        ...(isPerRowFitHeight
            ? {
                  rowScaleMode: 'fit-height' as const,
                  targetRowHeight: availableFitHeight,
              }
            : {}),
        dimensionRoundStep,
        gap: gutter,
        scaleRowGap: policy.continuousScroll,
        paddingTop: gutter,
        paddingBottom: gutter,
    });
    if (!layout) {
        return null;
    }
    // The viewport session places its first origin the same way.
    const origin = policy.continuousScroll
        ? resolveLayoutPhysicalScrollOrigin(layout, getLayoutPageTop(layout, requirePageIndex(page - 1)) ?? 0, viewport.height, 0)
        : 0;
    const laidOut = createPdfViewportGeometryFromLayout(
        layout,
        {
            width: viewport.width,
            height: viewport.height,
            paddingInline: gutter,
        },
        0,
        origin,
    );
    const rect = laidOut.pageRects[page - 1];
    const laidOutRow = getViewportGeometryRowForPage(laidOut, page);
    if (!rect || !laidOutRow) {
        return null;
    }
    // Paged mode's content is the page's spread alone, from the top inset.
    const pagedRowLeft = Math.max(gutter, (viewport.width - laidOutRow.rect.width) / 2);
    const placedPage = policy.continuousScroll
        ? {
              ...rect,
              top: rect.top - origin,
          }
        : {
              ...rect,
              left: pagedRowLeft + (rect.left - laidOutRow.rect.left),
              top: rect.top - laidOutRow.rect.top + gutter,
          };
    const contentWidth = policy.continuousScroll ? laidOut.contentWidth : Math.max(viewport.width, laidOutRow.rect.width + gutter * 2);
    // A content wider than the viewport (or a reserved Fit Height overflow bar)
    // brings a horizontal scrollbar, which the viewer's viewport height excludes.
    // The browser compares whole pixels: its scroll width is the content width rounded.
    const viewportHeight =
        reservedFitHeightScrollbar || Math.round(contentWidth) > viewport.width
            ? viewport.height - (viewport.scrollbar ?? 0)
            : viewport.height;
    const content = policy.continuousScroll
        ? {
              width: contentWidth,
              height: Math.max(viewportHeight, laidOut.physicalScrollHeight),
          }
        : {
              width: contentWidth,
              height: laidOutRow.rect.height + gutter * 2,
          };
    const scroll = resolveScrollForPageRect(
        placedPage,
        anchor ?? {
            page: geometry.pageNumber,
            pageXFraction: 0.5,
            pageYFraction: 0,
            viewportXFraction: 0.5,
            viewportYFraction: 0,
            affinity: 'start',
        },
        {
            width: viewport.width,
            height: viewportHeight,
        },
        content,
        policy.continuousScroll ? resolveStartAnchorInset(laidOut, page) : gutter,
    );
    let trailingSpacerHeight: number | undefined;
    if (policy.continuousScroll) {
        const openingRowIndex = layout.base.pageRowIndices[page - 1] ?? -1;
        if (openingRowIndex >= 0 && openingRowIndex < layout.base.rowHeights.length - 1) {
            const rowTop = getLayoutPageTop(layout, requirePageIndex(page - 1)) ?? 0;
            const openingRowHeight = getLayoutRowHeight(layout, openingRowIndex);
            const segmentHeight = laidOut.physicalScrollHeight;
            const fullTrailing = Math.max(
                0,
                getLayoutContentHeight(layout) - gutter - (rowTop + openingRowHeight) - getLayoutRowGap(layout),
            );
            const segmentTrailing = Math.max(0, segmentHeight - (rowTop - origin + openingRowHeight));
            trailingSpacerHeight = Math.min(fullTrailing, segmentTrailing);
        }
    }
    return {
        top: placedPage.top - scroll.top,
        left: placedPage.left - scroll.left,
        width: rect.width,
        height: rect.height,
        // The canvas paints at the equalized page scale. Wheel zoom uses the layout scale.
        pageScale: scale * (metrics[page - 1]?.viewScale ?? 1),
        scale,
        ...(isPerRowFitHeight ? { targetRowHeight: availableFitHeight } : {}),
        ...(trailingSpacerHeight !== undefined ? { trailingSpacerHeight } : {}),
    };
}
