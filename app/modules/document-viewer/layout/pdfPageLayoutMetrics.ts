import { snapLayoutDimension } from '@app/utils/snapLayoutDimension';
import { requirePageIndex, type TPageIndex } from '@contracts/pageNumbers';
import { createLazyIndexedCollection, isLazyIndexedCollection } from '@app/modules/document-viewer/virtualization/pageVirtualization';
import { DOCUMENT_PAGE_GUTTER_PX } from '@app/modules/document-viewer/layout/documentPageGutterPx';
import { resolveFitHeightRowScale } from '@app/modules/document-viewer/layout/resolveFitLayout';
import type { IDocumentViewportWrite, IDocumentViewportWritePort } from '@app/modules/document-viewer/runtime/documentViewportWritePort';

// Match Chromium's subpixel layout grid so repeated CSS gaps and the
// virtual track agree even hundreds of rows into the document.
export function scalePdfRowGap(gap: number, scale: number) {
    return Math.round(gap * scale * 64) / 64;
}

export function getLayoutRowGap(layout: Pick<IPdfPageLayoutMetrics, 'gap' | 'rowGap'>) {
    return layout.rowGap ?? layout.gap;
}

export type TPdfLayoutRowScaleMode = 'uniform' | 'fit-height';

export interface IPdfPerRowHeightPrefix {
    /** Sum of rendered row heights for rows `0 .. rowCountBefore - 1`. */
    sumBefore(rowCountBefore: number): number;
}

export interface IPdfPageLayoutBase {
    totalPages: number;
    /** True when the base uses lazy indexed collections instead of dense arrays. */
    isSparse: boolean;
    maxPageWidth: number;
    maxPageHeight: number;
    minRowHeight?: number;
    maxRowHeight?: number;
    /** Largest base row width per column count (dense layouts). */
    maxRowBaseWidthByColumns?: ReadonlyMap<number, number>;
    /** Sparse piecewise-constant estimated row runs (sparse layouts). */
    estimatedRowStarts?: readonly number[];
    estimatedRowHeights?: readonly number[];
    /** Sorted row indices touched by known exact metrics (sparse layouts). */
    exactRowIndices?: readonly number[];
    pageWidths: readonly number[];
    pageHeights: readonly number[];
    pageHeightPrefixSums: readonly number[];
    pageRowIndices: readonly number[];
    rowStartPages: readonly number[];
    rowEndPages: readonly number[];
    rowHeights: readonly number[];
    rowHeightPrefixSums: readonly number[];
}

export interface IPdfPageLayoutMetrics {
    base: IPdfPageLayoutBase;
    scale: number;
    rightToLeft?: boolean;
    rowScaleMode?: TPdfLayoutRowScaleMode;
    /** Available row height (`rawHeight - 2 * gutter`) when `rowScaleMode === 'fit-height'`. */
    targetRowHeight?: number;
    /** Optional CSS pixel rounding step shared with mounted page boxes (e.g. PDF `--scale-round-y`). */
    dimensionRoundStep?: number;
    /** Vertical row-height prefix evaluator when per-row scaling or pixel-grid snapping is active. */
    perRowHeightPrefix?: IPdfPerRowHeightPrefix;
    /** Cached maximum rendered row width (pages + internal column gaps, excluding outer paddingInline). */
    resolveMaxRenderedRowWidth?: () => number;
    gap: number;
    rowGap?: number;
    paddingTop: number;
    paddingBottom: number;
}

// Physical scrolling needs the vertical rows, independent of page-width policy.
type TLayoutScrollMetrics = Pick<
    IPdfPageLayoutMetrics,
    | 'scale'
    | 'rowScaleMode'
    | 'targetRowHeight'
    | 'dimensionRoundStep'
    | 'perRowHeightPrefix'
    | 'gap'
    | 'rowGap'
    | 'paddingTop'
    | 'paddingBottom'
> & {
    base: Pick<IPdfPageLayoutBase, 'totalPages' | 'rowHeights' | 'rowHeightPrefixSums' | 'rowStartPages' | 'rowEndPages'>;
};
type TDocumentPageHeights = readonly number[] & { readonly sumRange?: (start: number, end: number) => number };

export const PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT = 8_388_608;

// A document taller than the browser can scroll is shown through one physical
// segment at a time. The viewport session owns the segment origin; these
// functions only say which origins are valid and when one has to move.
// Origins sit at row starts, so no mounted row begins above the segment.

function findFirstLayoutRowAtOrAfter(layout: TLayoutScrollMetrics, top: number, strictlyAfter = false) {
    let low = 0;
    let high = layout.base.rowHeights.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const rowTop = getLayoutRowTop(layout, middle);
        if (rowTop < top || (strictlyAfter && rowTop === top)) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    return low;
}

/** The latest row-start origin at or above `top`. */
function alignLayoutPhysicalScrollOrigin(layout: TLayoutScrollMetrics, top: number) {
    const rowIndex = findFirstLayoutRowAtOrAfter(layout, top + layout.paddingTop, true) - 1;
    return rowIndex <= 0 ? 0 : getLayoutRowTop(layout, rowIndex) - layout.paddingTop;
}

function getLayoutMaxPhysicalScrollOrigin(layout: TLayoutScrollMetrics, contentHeight: number) {
    return alignLayoutPhysicalScrollOrigin(layout, contentHeight - PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT);
}

/**
 * The physical segment for an origin, or null when the whole document fits.
 * Its pages are the rows that start inside it; no other row can be placed.
 */
export function getLayoutPhysicalScrollSegment(layout: TLayoutScrollMetrics, origin: number) {
    const contentHeight = getLayoutContentHeight(layout);
    if (contentHeight <= PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT) {
        return null;
    }
    // The last segment ends with the document and may exceed the cap by part of a row.
    const height =
        origin >= getLayoutMaxPhysicalScrollOrigin(layout, contentHeight) ? contentHeight - origin : PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT;
    // One pixel absorbs rounding between an aligned origin and its row's top.
    const firstRow = findFirstLayoutRowAtOrAfter(layout, origin + layout.paddingTop - 1);
    const lastRow = Math.max(firstRow, findFirstLayoutRowAtOrAfter(layout, origin + height) - 1);
    return {
        height,
        origin,
        firstPage: layout.base.rowStartPages[firstRow] ?? 1,
        lastPage: layout.base.rowEndPages[lastRow] ?? layout.base.totalPages,
    };
}

/**
 * Keeps `currentOrigin` while it is still a row start and the viewport at
 * document offset `viewportTop` stays a viewport away from both ends of its
 * segment; otherwise returns the row-start origin that centres the viewport
 * in a new segment.
 */
export function resolveLayoutPhysicalScrollOrigin(
    layout: TLayoutScrollMetrics,
    viewportTop: number,
    viewportHeight: number,
    currentOrigin: number | null,
) {
    const contentHeight = getLayoutContentHeight(layout);
    if (contentHeight <= PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT) {
        return 0;
    }
    const maxOrigin = getLayoutMaxPhysicalScrollOrigin(layout, contentHeight);
    if (
        currentOrigin !== null &&
        currentOrigin >= 0 &&
        currentOrigin <= maxOrigin &&
        alignLayoutPhysicalScrollOrigin(layout, currentOrigin) === currentOrigin
    ) {
        const height = currentOrigin >= maxOrigin ? contentHeight - currentOrigin : PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT;
        const top = viewportTop - currentOrigin;
        const leading = currentOrigin > 0 ? viewportHeight : 0;
        const trailing = currentOrigin < maxOrigin ? viewportHeight : 0;
        if (top >= leading && top + viewportHeight <= height - trailing) {
            return currentOrigin;
        }
    }
    return alignLayoutPhysicalScrollOrigin(
        layout,
        Math.min(maxOrigin, Math.max(0, viewportTop - PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT / 2)),
    );
}

export function getLayoutRowScale(layout: TLayoutScrollMetrics, rowIndex: number) {
    if (layout.rowScaleMode === 'fit-height' && layout.targetRowHeight !== undefined && layout.targetRowHeight > 0) {
        return resolveFitHeightRowScale(layout.targetRowHeight, layout.base.rowHeights[rowIndex] ?? 0, layout.scale);
    }
    return layout.scale;
}

export function getLayoutPageScale(layout: IPdfPageLayoutMetrics, pageIndex: TPageIndex) {
    if (layout.rowScaleMode !== 'fit-height') {
        return layout.scale;
    }
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? -1;
    return rowIndex < 0 ? layout.scale : getLayoutRowScale(layout, rowIndex);
}

export function getLayoutPageWidth(layout: IPdfPageLayoutMetrics, pageIndex: TPageIndex) {
    return snapLayoutDimension((layout.base.pageWidths[pageIndex] ?? 0) * getLayoutPageScale(layout, pageIndex), layout.dimensionRoundStep);
}

export function getLayoutPageHeight(layout: IPdfPageLayoutMetrics, pageIndex: TPageIndex) {
    return snapLayoutDimension(
        (layout.base.pageHeights[pageIndex] ?? 0) * getLayoutPageScale(layout, pageIndex),
        layout.dimensionRoundStep,
    );
}

export function getLayoutRowHeight(layout: TLayoutScrollMetrics, rowIndex: number) {
    return snapLayoutDimension((layout.base.rowHeights[rowIndex] ?? 0) * getLayoutRowScale(layout, rowIndex), layout.dimensionRoundStep);
}

export function getLayoutRowTop(layout: TLayoutScrollMetrics, rowIndex: number) {
    const heightSum = layout.perRowHeightPrefix
        ? layout.perRowHeightPrefix.sumBefore(rowIndex)
        : (layout.base.rowHeightPrefixSums[rowIndex - 1] ?? 0) * layout.scale;
    return layout.paddingTop + heightSum + rowIndex * getLayoutRowGap(layout);
}

export function getLayoutPageTop(layout: IPdfPageLayoutMetrics, pageIndex: TPageIndex) {
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? -1;
    return rowIndex < 0 ? null : getLayoutRowTop(layout, rowIndex);
}

export function getLayoutRowWidth(layout: IPdfPageLayoutMetrics, rowIndex: number) {
    const startPage = layout.base.rowStartPages[rowIndex] ?? rowIndex + 1;
    const endPage = layout.base.rowEndPages[rowIndex] ?? startPage;
    let width = 0;
    for (let page = startPage; page <= endPage; page += 1) {
        width += getLayoutPageWidth(layout, requirePageIndex(page - 1, layout.base.totalPages));
    }
    return width + Math.max(0, endPage - startPage) * layout.gap;
}

export function getLayoutPageLeft(layout: IPdfPageLayoutMetrics, pageIndex: TPageIndex, contentWidth: number, minLeft = 0) {
    const rowIndex = layout.base.pageRowIndices[pageIndex] ?? 0;
    const rowStartPage = layout.base.rowStartPages[rowIndex] ?? pageIndex + 1;
    const rowEndPage = layout.base.rowEndPages[rowIndex] ?? rowStartPage;
    let left = Math.max(minLeft, (contentWidth - getLayoutRowWidth(layout, rowIndex)) / 2);
    if (layout.rightToLeft && rowStartPage < rowEndPage) {
        for (let page = rowEndPage; page > pageIndex + 1; page -= 1) {
            left += getLayoutPageWidth(layout, requirePageIndex(page - 1, layout.base.totalPages)) + layout.gap;
        }
        return left;
    }
    for (let page = rowStartPage; page < pageIndex + 1; page += 1) {
        left += getLayoutPageWidth(layout, requirePageIndex(page - 1, layout.base.totalPages)) + layout.gap;
    }
    return left;
}

export function getLayoutContentHeight(layout: TLayoutScrollMetrics) {
    const rowCount = layout.base.rowHeights.length;
    const heightSum = layout.perRowHeightPrefix
        ? layout.perRowHeightPrefix.sumBefore(rowCount)
        : (layout.base.rowHeightPrefixSums[rowCount - 1] ?? 0) * layout.scale;
    return layout.paddingTop + layout.paddingBottom + heightSum + Math.max(0, rowCount - 1) * getLayoutRowGap(layout);
}

export function collectSparseCandidateRowIndices(
    base: Pick<IPdfPageLayoutBase, 'estimatedRowStarts' | 'exactRowIndices'>,
    rowCount: number,
) {
    const candidateRows = new Set<number>();
    if (rowCount > 0) {
        candidateRows.add(0);
        candidateRows.add(rowCount - 1);
        if (rowCount > 1) {
            candidateRows.add(1);
            candidateRows.add(rowCount - 2);
        }
    }
    for (const start of base.estimatedRowStarts ?? []) {
        if (start >= 0 && start < rowCount) {
            candidateRows.add(start);
            if (start + 1 < rowCount) {
                candidateRows.add(start + 1);
            }
        }
    }
    for (const exactRow of base.exactRowIndices ?? []) {
        if (exactRow >= 0 && exactRow < rowCount) {
            candidateRows.add(exactRow);
        }
    }
    return candidateRows;
}

export function getLayoutContentWidth(layout: IPdfPageLayoutMetrics, viewportWidth: number, paddingInline: number) {
    const safePadding = Math.max(0, paddingInline);
    if (layout.resolveMaxRenderedRowWidth) {
        return Math.max(viewportWidth, layout.resolveMaxRenderedRowWidth() + safePadding * 2);
    }
    if (layout.rowScaleMode !== 'fit-height' && layout.base.maxRowBaseWidthByColumns) {
        let maxRowWidth = 0;
        for (const [columns, baseWidth] of layout.base.maxRowBaseWidthByColumns) {
            const width = baseWidth * layout.scale + Math.max(0, columns - 1) * layout.gap;
            if (width > maxRowWidth) {
                maxRowWidth = width;
            }
        }
        return Math.max(viewportWidth, maxRowWidth + safePadding * 2);
    }
    const resolveRowWidth = (rowIndex: number) => {
        const startPage = layout.base.rowStartPages[rowIndex] ?? rowIndex + 1;
        const endPage = layout.base.rowEndPages[rowIndex] ?? startPage;
        const rowScale = getLayoutRowScale(layout, rowIndex);
        let rowWidth = 0;
        for (let page = startPage; page <= endPage; page += 1) {
            rowWidth += (layout.base.pageWidths[page - 1] ?? 0) * rowScale;
        }
        return rowWidth + Math.max(0, endPage - startPage) * layout.gap;
    };
    const rowCount = layout.base.rowStartPages.length;
    if (layout.base.isSparse) {
        let maxRowWidth = 0;
        for (const rowIndex of collectSparseCandidateRowIndices(layout.base, rowCount)) {
            const width = resolveRowWidth(rowIndex);
            if (width > maxRowWidth) {
                maxRowWidth = width;
            }
        }
        return Math.max(viewportWidth, maxRowWidth + safePadding * 2);
    }
    let maxRowWidth = 0;
    for (let rowIndex = 0; rowIndex < rowCount; rowIndex += 1) {
        const rowWidth = resolveRowWidth(rowIndex);
        if (rowWidth > maxRowWidth) {
            maxRowWidth = rowWidth;
        }
    }
    return Math.max(viewportWidth, maxRowWidth + safePadding * 2);
}

function resolveDocumentPageTopsBounded(heights: TDocumentPageHeights) {
    if (!isLazyIndexedCollection(heights)) {
        let top = DOCUMENT_PAGE_GUTTER_PX;
        return heights.map((height) => {
            const value = top;
            top += height + DOCUMENT_PAGE_GUTTER_PX;
            return value;
        });
    }
    const sumRange = heights.sumRange;
    if (sumRange) {
        return createLazyIndexedCollection({
            cacheValues: false,
            getValue: (index) => DOCUMENT_PAGE_GUTTER_PX + index * DOCUMENT_PAGE_GUTTER_PX + sumRange(0, index),
            length: heights.length,
        });
    }
    const prefixTops = new Map<number, number>([[0, DOCUMENT_PAGE_GUTTER_PX]]);
    const resolvePageTop = (index: number) => {
        const cached = prefixTops.get(index);
        if (cached !== undefined) {
            return cached;
        }
        let nearestIndex = 0;
        let top = DOCUMENT_PAGE_GUTTER_PX;
        for (const [cachedIndex, cachedTop] of prefixTops) {
            if (cachedIndex <= index && cachedIndex >= nearestIndex) {
                nearestIndex = cachedIndex;
                top = cachedTop;
            }
        }
        for (let pageIndex = nearestIndex; pageIndex < index; pageIndex += 1) {
            top += (heights[pageIndex] ?? 0) + DOCUMENT_PAGE_GUTTER_PX;
        }
        prefixTops.set(index, top);
        while (prefixTops.size > 32) {
            const oldest = [...prefixTops.keys()].find((key) => key !== 0 && key !== index);
            if (oldest === undefined) {
                break;
            }
            prefixTops.delete(oldest);
        }
        return top;
    };
    return createLazyIndexedCollection({
        cacheValues: false,
        getValue: resolvePageTop,
        length: heights.length,
    });
}

/** Page-source rows reuse the same physical layout contract as PDF rows. */
export function buildDocumentPageSourceScrollLayout(heights: TDocumentPageHeights) {
    const pageTops = resolveDocumentPageTopsBounded(heights);
    const rows = createLazyIndexedCollection({
        length: heights.length,
        getValue: (index) => index + 1,
    });
    const layout = {
        scale: 1,
        gap: DOCUMENT_PAGE_GUTTER_PX,
        paddingTop: DOCUMENT_PAGE_GUTTER_PX,
        paddingBottom: DOCUMENT_PAGE_GUTTER_PX,
        base: {
            totalPages: heights.length,
            rowHeights: heights,
            rowStartPages: rows,
            rowEndPages: rows,
            rowHeightPrefixSums: createLazyIndexedCollection({
                length: heights.length,
                getValue: (index) =>
                    (pageTops[index] ?? DOCUMENT_PAGE_GUTTER_PX) - DOCUMENT_PAGE_GUTTER_PX * (index + 1) + (heights[index] ?? 0),
            }),
        },
    } satisfies TLayoutScrollMetrics;
    return {
        layout,
        pageTops,
    };
}

/** The viewport session's single origin owner, shared by PDF and page sources. */
export function createLayoutPhysicalScrollSession() {
    const origin = shallowRef(0);
    function place(layout: TLayoutScrollMetrics | null, documentTop: number, height: number, currentOrigin = origin.value) {
        origin.value = layout ? resolveLayoutPhysicalScrollOrigin(layout, documentTop, height, currentOrigin) : 0;
        return origin.value;
    }
    function apply(options: {
        layout: TLayoutScrollMetrics | null;
        container: HTMLElement;
        port: IDocumentViewportWritePort;
        write: IDocumentViewportWrite;
        isCurrent: () => boolean;
        onApplied?: () => void;
    }) {
        const previousOrigin = origin.value;
        const nextOrigin = place(
            options.layout,
            options.write.top ?? previousOrigin + options.container.scrollTop,
            options.container.clientHeight,
        );
        const commit = () => {
            if (!options.isCurrent() || origin.value !== nextOrigin) {
                return false;
            }
            const applied = options.port.apply(options.container, {
                ...options.write,
                ...(options.write.top === undefined ? {} : { top: options.write.top - nextOrigin }),
            });
            if (applied) {
                options.onApplied?.();
            }
            return applied;
        };
        // Vue must install the new physical track before the browser can accept
        // its offset. The existing write intent fences newer commands/input.
        if (nextOrigin !== previousOrigin) {
            void nextTick(commit);
            return true;
        }
        return commit();
    }
    return {
        origin,
        place,
        apply,
    };
}
