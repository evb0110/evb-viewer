import { requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

import { clamp } from 'es-toolkit/math';
import type { IPdfPageLayoutMetrics } from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
import {
    getLayoutContentHeight,
    getLayoutContentWidth,
    getLayoutPageHeight,
    getLayoutPageTop,
    getLayoutPageWidth,
    getLayoutPhysicalScrollSegment,
    getLayoutRowHeight,
    getLayoutRowGap,
} from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
import { createLazyIndexedCollection } from '@app/modules/document-viewer/virtualization/pageVirtualization';
import { holdPageEdges, type IPageEdgeHold } from '@app/modules/document-viewer/layout/pageEdgeHold';

import type { IPdfSemanticAnchor as IReadingAnchor } from '@contracts/recentReadingView';

export interface IPdfSemanticAnchor extends IReadingAnchor {
    /** Signed distance from the nearest page edge inside a divider, for live zoom only. */
    readonly rowGapFraction?: number;
    /** A scrollbar can change the client height without moving the pointer. */
    readonly pointerY?: number;
}
export interface IPdfViewportRect {
    left: number;
    top: number;
    width: number;
    height: number;
}

/**
 * Adapts the immutable layout sensor snapshot to the geometry consumed by the
 * viewport authority.  Navigation decisions must not consult live DOM layout.
 */
export function createPdfViewportGeometryFromLayout(
    metrics: IPdfPageLayoutMetrics,
    viewport: {
        width: number;
        height: number;
        paddingInline?: number;
        paddingBlockStart?: number;
        navigationTopInset?: number;
    },
    revision: number,
    physicalScrollOrigin = 0,
): IPdfViewportGeometry {
    const paddingInline = Math.max(0, viewport.paddingInline ?? 0);
    // The compact shell pads the scroller above the page track. Mounted
    // anchors already include it; use the same origin and extent on relayout.
    const paddingBlockStart = Math.max(0, viewport.paddingBlockStart ?? 0);
    const navigationTopInset = Math.max(0, Math.min(viewport.navigationTopInset ?? 0, viewport.height));
    let cachedContentWidth: number | undefined;
    const getContentWidth = () => (cachedContentWidth ??= getLayoutContentWidth(metrics, viewport.width, paddingInline));
    const getPageRect = (index: number): IPdfViewportRect => {
        const rowIndex = metrics.base.pageRowIndices[index] ?? 0;
        const rowStartPage = metrics.base.rowStartPages[rowIndex] ?? index + 1;
        const rowEndPage = metrics.base.rowEndPages[rowIndex] ?? index + 1;
        let rowWidth = 0;
        for (let page = rowStartPage; page <= rowEndPage; page += 1) {
            rowWidth += getLayoutPageWidth(metrics, requirePageIndex(page - 1, metrics.base.totalPages));
        }
        rowWidth += Math.max(0, rowEndPage - rowStartPage) * metrics.gap;
        let left = Math.max(paddingInline, (getContentWidth() - rowWidth) / 2);
        for (let page = rowStartPage; page < index + 1; page += 1) {
            left += getLayoutPageWidth(metrics, requirePageIndex(page - 1, metrics.base.totalPages)) + metrics.gap;
        }
        const pageIndex = requirePageIndex(index, metrics.base.totalPages);
        return {
            left,
            top: paddingBlockStart + (getLayoutPageTop(metrics, pageIndex) ?? 0),
            width: getLayoutPageWidth(metrics, pageIndex),
            height: getLayoutPageHeight(metrics, pageIndex),
        };
    };
    const pageRects = createLazyIndexedCollection<IPdfViewportRect>({
        length: metrics.base.totalPages,
        getValue: getPageRect,
        cacheValues: false,
    });
    const getRow = (rowIndex: number) => {
        const startPage = metrics.base.rowStartPages[rowIndex] ?? rowIndex + 1;
        const endPage = metrics.base.rowEndPages[rowIndex] ?? startPage;
        const first = pageRects[startPage - 1] ?? {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
        };
        const last = pageRects[endPage - 1] ?? first;
        return {
            startPage,
            endPage,
            rect: {
                left: first.left,
                top: first.top,
                width: last.left + last.width - first.left,
                height: getLayoutRowHeight(metrics, rowIndex) || first.height,
            },
        };
    };
    const rows = createLazyIndexedCollection<IPdfViewportGeometry['rows'][number]>({
        length: metrics.base.rowStartPages.length,
        getValue: getRow,
        cacheValues: false,
    });
    return {
        revision,
        insetTop: metrics.paddingTop,
        rowGap: getLayoutRowGap(metrics),
        insetInline: paddingInline,
        navigationTopInset,
        viewportWidth: viewport.width,
        viewportHeight: viewport.height,
        // Native scroll needs only indexed page/row reads. Authored anchor
        // placement asks for the exact horizontal extent when clamping it.
        get contentWidth() {
            return getContentWidth();
        },
        contentHeight: Math.max(viewport.height, paddingBlockStart + getLayoutContentHeight(metrics)),
        physicalScrollOrigin: Math.max(0, physicalScrollOrigin),
        physicalScrollHeight:
            paddingBlockStart +
            (getLayoutPhysicalScrollSegment(metrics, Math.max(0, physicalScrollOrigin))?.height ?? getLayoutContentHeight(metrics)),
        pageRects,
        rows,
    };
}

export interface IPdfViewportGeometry {
    revision: number;
    insetTop: number;
    rowGap?: number;
    insetInline?: number;
    navigationTopInset?: number;
    viewportWidth: number;
    viewportHeight: number;
    contentWidth: number;
    contentHeight: number;
    physicalScrollOrigin: number;
    /** Scroll extent of the physical segment at `physicalScrollOrigin`. */
    physicalScrollHeight: number;
    pageRects: readonly IPdfViewportRect[];
    rows: ReadonlyArray<{
        startPage: number;
        endPage: number;
        rect: IPdfViewportRect;
    }>;
}

/**
 * Resolves a row without iterating the row collection. Sparse layouts expose
 * a virtual row array, so callers that need one page's mounted row must use
 * this indexed lookup rather than Array.prototype.find or a spread.
 */
export function getViewportGeometryRowForPage(geometry: IPdfViewportGeometry, pageNumber: TPageNumber) {
    const rowCount = geometry.rows.length;
    if (rowCount === 0) {
        return null;
    }

    const page = Number.isFinite(pageNumber) ? clamp(Math.trunc(pageNumber), 1, Math.max(1, geometry.pageRects.length)) : 1;
    let low = 0;
    let high = rowCount - 1;
    while (low <= high) {
        const middle = low + Math.floor((high - low) / 2);
        const row = geometry.rows[middle];
        if (!row) {
            break;
        }
        if (page < row.startPage) {
            high = middle - 1;
        } else if (page > row.endPage) {
            low = middle + 1;
        } else {
            return row;
        }
    }

    return geometry.rows[clamp(low, 0, rowCount - 1)] ?? null;
}

/**
 * The scroll that puts an anchor's page point at its viewport fraction, kept
 * inside the content; a start anchor keeps the content's top inset above it.
 * `page` is in scroll coordinates.
 */
export function resolveScrollForPageRect(
    page: IPdfViewportRect,
    anchor: IPdfSemanticAnchor,
    viewport: {
        width: number;
        height: number;
    },
    content: {
        width: number;
        height: number;
    },
    startInset: number,
    navigationTopInset = 0,
) {
    // Keep the shell's fixed topbar clearance in pixels rather than encoding it
    // into `viewportYFraction`, so viewport height changes (e.g. soft-keyboard
    // dismissal) never scale the clearance and shift a placed navigation.
    const topClearance = anchor.affinity === 'start' ? startInset + (anchor.viewportYFraction === 0 ? navigationTopInset : 0) : 0;
    return {
        left: clamp(
            page.left + clamp(anchor.pageXFraction, 0, 1) * page.width - clamp(anchor.viewportXFraction, 0, 1) * viewport.width,
            0,
            Math.max(0, content.width - viewport.width),
        ),
        top: clamp(
            page.top +
                clamp(anchor.pageYFraction, 0, 1) * page.height -
                (anchor.pointerY ?? clamp(anchor.viewportYFraction, 0, 1) * viewport.height) -
                topClearance,
            0,
            Math.max(0, content.height - viewport.height),
        ),
    };
}

/**
 * Bounds horizontal scrolling to the rows visible at `scrollTop` (plus the
 * anchor row when supplied), so an off-screen wider page never pulls a fitting
 * row off-center or exposes empty track space beside narrower visible rows.
 */
export function resolveVisibleHorizontalScrollBounds(geometry: IPdfViewportGeometry, scrollTop: number, anchorPage?: number) {
    const maxTrackScrollLeft = Math.max(0, geometry.contentWidth - geometry.viewportWidth);
    if (maxTrackScrollLeft <= 0 || geometry.rows.length === 0) {
        return {
            minLeft: 0,
            maxLeft: 0,
        };
    }
    const margin = Math.max(0, geometry.insetInline ?? geometry.insetTop);
    const docTop = scrollTop + geometry.physicalScrollOrigin;
    const docBottom = docTop + geometry.viewportHeight;
    let low = 0;
    let high = geometry.rows.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const row = geometry.rows[middle]!;
        if (row.rect.top + row.rect.height < docTop) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let widestRowWidth = 0;
    let widestRowLeft = 0;
    const inspectRow = (row: IPdfViewportGeometry['rows'][number] | undefined) => {
        if (!row) {
            return;
        }
        if (row.rect.width > widestRowWidth) {
            widestRowWidth = row.rect.width;
            widestRowLeft = row.rect.left;
        }
    };
    for (let rowIndex = low; rowIndex < geometry.rows.length; rowIndex += 1) {
        const row = geometry.rows[rowIndex]!;
        if (row.rect.top > docBottom) {
            break;
        }
        inspectRow(row);
    }
    if (anchorPage !== undefined && Number.isFinite(anchorPage)) {
        const boundedPage = requirePageNumber(clamp(Math.trunc(anchorPage), 1, Math.max(1, geometry.pageRects.length)));
        inspectRow(getViewportGeometryRowForPage(geometry, boundedPage) ?? undefined);
    }
    if (widestRowWidth <= 0) {
        return {
            minLeft: 0,
            maxLeft: maxTrackScrollLeft,
        };
    }
    const contentViewportWidth = Math.max(0, geometry.viewportWidth - margin * 2);
    if (widestRowWidth <= contentViewportWidth) {
        const centeredLeft = clamp(widestRowLeft - Math.max(0, (geometry.viewportWidth - widestRowWidth) / 2), 0, maxTrackScrollLeft);
        return {
            minLeft: centeredLeft,
            maxLeft: centeredLeft,
        };
    }
    const minLeft = clamp(widestRowLeft - margin, 0, maxTrackScrollLeft);
    const maxLeft = clamp(widestRowLeft + widestRowWidth + margin - geometry.viewportWidth, minLeft, maxTrackScrollLeft);
    return {
        minLeft,
        maxLeft,
    };
}

/**
 * The space a start anchor keeps above its row: the top padding for the first
 * row, else the divider, which scales with zoom in continuous scroll.
 */
export function resolveStartAnchorInset(geometry: IPdfViewportGeometry, pageNumber: TPageNumber) {
    return (getViewportGeometryRowForPage(geometry, pageNumber)?.startPage ?? 1) > 1
        ? (geometry.rowGap ?? geometry.insetTop)
        : geometry.insetTop;
}

/** The scroll that shows `anchor`, keeping its page on the edges `edgeHold` names. */
export function resolveScrollForAnchor(geometry: IPdfViewportGeometry, anchor: IPdfSemanticAnchor, edgeHold?: IPageEdgeHold | null) {
    const pageNumber = clamp(Math.trunc(anchor.page), 1, geometry.pageRects.length);
    const rect = geometry.pageRects[pageNumber - 1];
    if (!rect) {
        return {
            left: 0,
            top: 0,
        };
    }
    const page = {
        ...rect,
        top: rect.top - geometry.physicalScrollOrigin + (anchor.rowGapFraction ?? 0) * (geometry.rowGap ?? 0),
    };
    const contentHeight = Math.max(geometry.viewportHeight, geometry.physicalScrollHeight);
    const scroll = resolveScrollForPageRect(
        page,
        anchor,
        {
            width: geometry.viewportWidth,
            height: geometry.viewportHeight,
        },
        {
            width: geometry.contentWidth,
            height: contentHeight,
        },
        resolveStartAnchorInset(geometry, requirePageNumber(pageNumber)),
        geometry.navigationTopInset ?? 0,
    );
    const top = edgeHold
        ? clamp(
              holdPageEdges(scroll.top, page, geometry.viewportHeight, geometry.insetTop, edgeHold),
              0,
              Math.max(0, contentHeight - geometry.viewportHeight),
          )
        : scroll.top;
    const horizontalBounds = resolveVisibleHorizontalScrollBounds(geometry, top, anchor.page);
    return {
        left: clamp(scroll.left, horizontalBounds.minLeft, horizontalBounds.maxLeft),
        top,
    };
}

/** The larger of page coverage and viewport coverage. Round away layout noise before comparing in reading order. */
export function pageVisibilityScore(visibleArea: number, pageArea: number, viewportArea: number) {
    return Math.round((visibleArea / Math.min(pageArea, viewportArea)) * 1_000_000);
}

/** Compare the document offset, not the end of an intermediate physical scroll segment. */
export function atDocumentEnd(top: number, height: number, contentHeight: number) {
    return top > 0 && contentHeight > height && top + height >= contentHeight - 0.5;
}

/** The semantic center anchor remains independent of the page indicator. */
export function resolvePageIndicatorFromScroll(
    geometry: IPdfViewportGeometry,
    scroll: {
        left: number;
        top: number;
    },
    previousPage: number,
) {
    const left = scroll.left;
    const top = scroll.top + geometry.physicalScrollOrigin;
    const right = left + geometry.viewportWidth;
    const bottom = top + geometry.viewportHeight;
    if (geometry.pageRects.length && atDocumentEnd(top, geometry.viewportHeight, geometry.contentHeight)) {
        return geometry.pageRects.length;
    }
    // Only intersecting rows are candidates, including both facing pages.
    let low = 0;
    let high = geometry.rows.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const row = geometry.rows[middle]!;
        if (row.rect.top + row.rect.height < top) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let page = previousPage;
    let fraction = -1;
    for (let rowIndex = low; rowIndex < geometry.rows.length; rowIndex += 1) {
        const row = geometry.rows[rowIndex]!;
        if (row.rect.top > bottom) {
            break;
        }
        for (let candidate = row.startPage; candidate <= row.endPage; candidate += 1) {
            const rect = geometry.pageRects[candidate - 1]!;
            const width = Math.max(0, Math.min(right, rect.left + rect.width) - Math.max(left, rect.left));
            const height = Math.max(0, Math.min(bottom, rect.top + rect.height) - Math.max(top, rect.top));
            if (width <= 0 || height <= 0) {
                continue;
            }
            const visibleFraction = pageVisibilityScore(
                width * height,
                rect.width * rect.height,
                geometry.viewportWidth * geometry.viewportHeight,
            );
            if (visibleFraction > fraction) {
                page = candidate;
                fraction = visibleFraction;
            }
        }
    }
    return page;
}

export function resolveAnchorFromScroll(
    geometry: IPdfViewportGeometry,
    scroll: {
        left: number;
        top: number;
    },
    viewportFraction = {
        x: 0.5,
        y: 0.5,
    },
): IPdfSemanticAnchor {
    const x = scroll.left + geometry.viewportWidth * viewportFraction.x;
    const y = scroll.top + geometry.physicalScrollOrigin + geometry.viewportHeight * viewportFraction.y;
    const rowCount = geometry.rows.length;
    if (rowCount === 0 || geometry.pageRects.length === 0) {
        return {
            page: 1,
            pageXFraction: clamp(x, 0, 1),
            pageYFraction: clamp(y, 0, 1),
            viewportXFraction: clamp(viewportFraction.x, 0, 1),
            viewportYFraction: clamp(viewportFraction.y, 0, 1),
            affinity: 'center',
        };
    }
    let low = 0;
    let high = rowCount - 1;
    let containingRowIndex = -1;
    while (low <= high) {
        const middle = low + Math.floor((high - low) / 2);
        const row = geometry.rows[middle];
        if (!row) {
            break;
        }
        if (y < row.rect.top) {
            high = middle - 1;
        } else if (y > row.rect.top + row.rect.height) {
            low = middle + 1;
        } else {
            containingRowIndex = middle;
            break;
        }
    }

    const candidateRowIndexes: number[] = [];
    if (containingRowIndex >= 0) {
        const previousRowIndex = containingRowIndex - 1;
        const previousRow = geometry.rows[previousRowIndex];
        if (previousRow && y >= previousRow.rect.top && y <= previousRow.rect.top + previousRow.rect.height) {
            candidateRowIndexes.push(previousRowIndex);
        }
        candidateRowIndexes.push(containingRowIndex);
        const nextRowIndex = containingRowIndex + 1;
        const nextRow = geometry.rows[nextRowIndex];
        if (nextRow && y >= nextRow.rect.top && y <= nextRow.rect.top + nextRow.rect.height) {
            candidateRowIndexes.push(nextRowIndex);
        }
    } else {
        candidateRowIndexes.push(clamp(high, 0, Math.max(0, rowCount - 1)), clamp(low, 0, Math.max(0, rowCount - 1)));
    }
    let containingPageIndex = -1;
    let horizontalCandidate: {
        index: number;
        distance: number;
    } | null = null;
    let nearestPageIndex = -1;
    let nearestPageDistance = Number.POSITIVE_INFINITY;
    const seenRows = new Set<number>();
    for (const rowIndex of candidateRowIndexes) {
        if (seenRows.has(rowIndex)) {
            continue;
        }
        seenRows.add(rowIndex);
        const row = geometry.rows[rowIndex];
        if (!row) {
            continue;
        }
        for (let page = row.startPage; page <= row.endPage; page += 1) {
            const pageIndex = page - 1;
            const rect = geometry.pageRects[pageIndex];
            if (!rect) {
                continue;
            }
            const verticallyContains = y >= rect.top && y <= rect.top + rect.height;
            const verticalDistance = verticallyContains ? 0 : Math.abs(rect.top + rect.height / 2 - y);
            if (verticalDistance < nearestPageDistance) {
                nearestPageDistance = verticalDistance;
                nearestPageIndex = pageIndex;
            }
            if (!verticallyContains) {
                continue;
            }
            if (x >= rect.left && x <= rect.left + rect.width) {
                containingPageIndex = pageIndex;
                break;
            }
            const horizontalDistance = Math.abs(rect.left + rect.width / 2 - x);
            if (!horizontalCandidate || horizontalDistance < horizontalCandidate.distance) {
                horizontalCandidate = {
                    index: pageIndex,
                    distance: horizontalDistance,
                };
            }
        }
        if (containingPageIndex >= 0) {
            break;
        }
    }
    const pageIndex = containingPageIndex >= 0 ? containingPageIndex : (horizontalCandidate?.index ?? nearestPageIndex);
    const rect = geometry.pageRects[pageIndex] ?? {
        left: 0,
        top: 0,
        width: 1,
        height: 1,
    };
    return {
        page: pageIndex + 1,
        pageXFraction: clamp((x - rect.left) / Math.max(1, rect.width), 0, 1),
        pageYFraction: clamp((y - rect.top) / Math.max(1, rect.height), 0, 1),
        viewportXFraction: clamp(viewportFraction.x, 0, 1),
        viewportYFraction: clamp(viewportFraction.y, 0, 1),
        affinity: 'center',
    };
}

export function resolveRetainedAnchorFromScroll(
    geometry: IPdfViewportGeometry,
    scroll: {
        left: number;
        top: number;
    },
    committedAnchor: IPdfSemanticAnchor | null,
    tolerance = 1,
) {
    if (committedAnchor) {
        const projected = resolveScrollForAnchor(geometry, committedAnchor);
        if (Math.abs(projected.left - scroll.left) <= tolerance && Math.abs(projected.top - scroll.top) <= tolerance) {
            return committedAnchor;
        }
    }
    return resolveAnchorFromScroll(geometry, scroll);
}
