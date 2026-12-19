import { pageNumberToPageIndex, requirePageNumber, type TPageNumber } from '@contracts/pageNumbers';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import {
    getLayoutContentHeight,
    getLayoutPageHeight,
    getLayoutPageTop,
    getLayoutPageWidth,
    getLayoutRowHeight,
    getLayoutRowGap,
    getLayoutRowTop,
    getPageMetricMaximum,
    type IDocumentViewportFlingBackdrop,
    type IPdfLazyIndexedCollection,
    type IPdfPageLayoutMetrics,
} from '@app/modules/document-viewer/public';

export function getPageTop(layout: IPdfPageLayoutMetrics, pageNumber: TPageNumber) {
    return getLayoutPageTop(layout, pageNumberToPageIndex(pageNumber));
}

export function getPageHeight(layout: IPdfPageLayoutMetrics, pageNumber: TPageNumber) {
    const pageIndex = pageNumberToPageIndex(pageNumber);
    return pageIndex < layout.base.pageHeights.length ? getLayoutPageHeight(layout, pageIndex) : null;
}

export function getPageRowBounds(
    layout: IPdfPageLayoutMetrics,
    pageNumber: TPageNumber,
): {
    start: number;
    end: number;
} | null {
    if (!Number.isFinite(pageNumber) || pageNumber < 1) {
        return null;
    }

    const pageIndex = Math.min(layout.base.totalPages, Math.floor(pageNumber)) - 1;
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? -1;
    if (!Number.isFinite(rowIndex) || rowIndex < 0) {
        return null;
    }

    const fallbackPage = Math.max(1, pageIndex + 1);
    return {
        start: layout.base.rowStartPages[rowIndex] ?? fallbackPage,
        end: layout.base.rowEndPages[rowIndex] ?? fallbackPage,
    };
}

export function getLeadingSpacerHeightForPage(layout: IPdfPageLayoutMetrics, firstVisiblePage: number) {
    if (!Number.isFinite(firstVisiblePage) || firstVisiblePage < 1) {
        return 0;
    }

    const pageIndex = Math.min(layout.base.totalPages, Math.floor(firstVisiblePage)) - 1;
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? -1;
    if (!Number.isFinite(rowIndex) || rowIndex <= 0) {
        return 0;
    }

    return Math.max(0, getLayoutRowTop(layout, rowIndex) - layout.paddingTop - getLayoutRowGap(layout));
}

export function getTrailingSpacerHeightForPage(layout: IPdfPageLayoutMetrics, lastVisiblePage: number) {
    if (!Number.isFinite(lastVisiblePage) || lastVisiblePage < 1) {
        return 0;
    }

    const pageIndex = Math.min(layout.base.totalPages, Math.floor(lastVisiblePage)) - 1;
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? -1;
    if (!Number.isFinite(rowIndex) || rowIndex < 0) {
        return 0;
    }

    const rowCount = layout.base.rowHeights.length;
    if (rowIndex >= rowCount - 1) {
        return 0;
    }

    const rowBottom = getLayoutRowTop(layout, rowIndex) + getLayoutRowHeight(layout, rowIndex);
    return Math.max(0, getLayoutContentHeight(layout) - layout.paddingBottom - rowBottom - getLayoutRowGap(layout));
}

/**
 * Returns the physical spacer height between two non-contiguous mounted rows.
 *
 * The page track owns a CSS gap between every pair of direct children. An
 * inter-segment spacer is itself a child, so the browser contributes one gap
 * before it and another after it. Those two gaps already belong to the
 * analytical distance between the mounted rows and must not be counted again
 * in the spacer box.
 */
export function getInterSegmentSpacerHeight(layout: IPdfPageLayoutMetrics, previousVisiblePage: TPageNumber, nextVisiblePage: TPageNumber) {
    if (
        !Number.isFinite(previousVisiblePage) ||
        !Number.isFinite(nextVisiblePage) ||
        previousVisiblePage < 1 ||
        nextVisiblePage <= previousVisiblePage ||
        layout.base.totalPages <= 0
    ) {
        return 0;
    }

    const previousPageIndex = pageNumberToPageIndex(
        requirePageNumber(Math.min(layout.base.totalPages, Math.floor(previousVisiblePage)), layout.base.totalPages),
    );
    const nextPageIndex = pageNumberToPageIndex(
        requirePageNumber(Math.min(layout.base.totalPages, Math.floor(nextVisiblePage)), layout.base.totalPages),
    );
    const previousRowIndex = layout.base.pageRowIndices[previousPageIndex] ?? -1;
    const nextRowIndex = layout.base.pageRowIndices[nextPageIndex] ?? -1;
    if (previousRowIndex < 0 || nextRowIndex <= previousRowIndex) {
        return 0;
    }

    const previousTop = getLayoutPageTop(layout, previousPageIndex) ?? 0;
    const previousHeight = getLayoutRowHeight(layout, previousRowIndex);
    const nextTop = getLayoutPageTop(layout, nextPageIndex) ?? previousTop + previousHeight;
    return Math.max(0, nextTop - previousTop - previousHeight - 2 * getLayoutRowGap(layout));
}

export function resolveDocumentBaseMetric(
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    dimension: 'width' | 'height',
) {
    const maxValue = getPageMetricMaximum(pageMetrics, dimension);
    return maxValue > 0 ? maxValue : null;
}

interface IPdfLayoutRowShapePage {
    height: number;
    width: number;
}

interface IPdfLayoutRowShape {
    pages: IPdfLayoutRowShapePage[];
    /** Distance between the tops of this row and the next one. */
    pitch: number;
    /** Row top in layout coordinates, including the track's top padding. */
    top: number;
}

/** The painted shape of the row that holds a page, as the page track lays it out. */
function resolvePdfLayoutRowShape(layout: IPdfPageLayoutMetrics, page: TPageNumber): IPdfLayoutRowShape | null {
    const totalPages = layout.base.totalPages;
    if (totalPages <= 0) {
        return null;
    }
    const pageIndex = pageNumberToPageIndex(requirePageNumber(Math.min(totalPages, Math.max(1, Math.trunc(page))), totalPages));
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? -1;
    if (rowIndex < 0) {
        return null;
    }
    const rowStart = layout.base.rowStartPages[rowIndex] ?? pageIndex + 1;
    const rowEnd = layout.base.rowEndPages[rowIndex] ?? rowStart;
    const pages: IPdfLayoutRowShapePage[] = [];
    for (let pageNumber = rowStart; pageNumber <= rowEnd; pageNumber += 1) {
        const index = pageNumberToPageIndex(requirePageNumber(pageNumber, totalPages));
        pages.push({
            height: getLayoutPageHeight(layout, index),
            width: getLayoutPageWidth(layout, index),
        });
    }
    const pitch = getLayoutRowHeight(layout, rowIndex) + getLayoutRowGap(layout);
    if (
        pages.length === 0 ||
        !Number.isFinite(pitch) ||
        pitch <= getLayoutRowGap(layout) ||
        pages.some((shapePage) => !(shapePage.width > 0 && shapePage.height > 0))
    ) {
        return null;
    }
    return {
        pages,
        pitch,
        top: getLayoutRowTop(layout, rowIndex),
    };
}

/**
 * Describes the current row for the chassis fling backdrop. The page track sits
 * at the top of the scroll content, so a layout row top less the active
 * physical scroll-segment origin is its scroll-content coordinate.
 */
export function resolvePdfFlingBackdrop(
    layout: IPdfPageLayoutMetrics,
    page: TPageNumber,
    physicalScrollOrigin: number,
): IDocumentViewportFlingBackdrop | null {
    const shape = resolvePdfLayoutRowShape(layout, page);
    if (!shape) {
        return null;
    }
    return {
        pages: shape.pages,
        columnGap: layout.gap,
        pitch: shape.pitch,
        rowTop: shape.top - physicalScrollOrigin,
    };
}
