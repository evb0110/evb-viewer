import { clamp } from 'es-toolkit/math';
import { parsePageNumber, requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';
import { measureDevPerf } from '@app/modules/pdf-viewer/engine/devPerf';
import type {
    IViewportVisibilityResult,
    IVisiblePageRange,
} from '@app/modules/pdf-viewer/engine/pdf-scroll-visibility/pdfScrollVisibilityTypes';
import {
    type IPdfPageLayoutMetrics,
    getLayoutPageHeight,
    getLayoutPageTop as getResolvedLayoutPageTop,
    getLayoutPageWidth,
    getLayoutRowHeight,
    getLayoutRowTop as getResolvedLayoutRowTop,
    readDocumentNavigationTopInset,
    pageVisibilityScore,
    atDocumentEnd,
    getLayoutContentHeight,
} from '@app/modules/document-viewer/public';

interface IVisiblePageMetrics {
    range: IVisiblePageRange | null;
    mostVisiblePage: TPageNumber | null;
}

function normalizePageNumber(value: unknown) {
    if (typeof value !== 'string' || value.trim().length === 0) {
        return null;
    }

    const pageNumber = Number.parseInt(value, 10);
    if (!Number.isFinite(pageNumber) || pageNumber < 1) {
        return null;
    }

    return parsePageNumber(pageNumber);
}

export function getPageNumberFromElement(element: HTMLElement) {
    return normalizePageNumber(element.dataset.page);
}

export function isBufferedPageElement(element: HTMLElement) {
    return element.classList.contains('page_container--buffered') === true;
}

function getViewportIntersectionLength(start: number, end: number, viewportStart: number, viewportEnd: number) {
    return Math.max(0, Math.min(end, viewportEnd) - Math.max(start, viewportStart));
}

function getLayoutPageTop(metrics: IPdfPageLayoutMetrics, index: number) {
    return Math.max(0, (getResolvedLayoutPageTop(metrics, requirePageIndex(index)) ?? 0) - metrics.paddingTop);
}

function getLayoutRowTop(metrics: IPdfPageLayoutMetrics, rowIndex: number) {
    return Math.max(0, getResolvedLayoutRowTop(metrics, rowIndex) - metrics.paddingTop);
}

function getLayoutRowBottom(metrics: IPdfPageLayoutMetrics, rowIndex: number) {
    return getLayoutRowTop(metrics, rowIndex) + getLayoutRowHeight(metrics, rowIndex);
}

function getLayoutRowWidth(metrics: IPdfPageLayoutMetrics, rowIndex: number) {
    const rowStartPage = metrics.base.rowStartPages[rowIndex] ?? 1;
    const rowEndPage = metrics.base.rowEndPages[rowIndex] ?? rowStartPage;
    let width = 0;
    for (let pageNumber = rowStartPage; pageNumber <= rowEndPage; pageNumber += 1) {
        width += getLayoutPageWidth(metrics, requirePageIndex(pageNumber - 1));
    }
    return width;
}

function getLayoutPageLeft(metrics: IPdfPageLayoutMetrics, index: number, containerWidth: number) {
    const rowIndex = metrics.base.pageRowIndices[index] ?? 0;
    const rowStartPage = metrics.base.rowStartPages[rowIndex] ?? index + 1;
    let pageLeft = Math.max(0, (containerWidth - getLayoutRowWidth(metrics, rowIndex)) / 2);
    for (let pageNumber = rowStartPage; pageNumber < index + 1; pageNumber += 1) {
        pageLeft += getLayoutPageWidth(metrics, requirePageIndex(pageNumber - 1));
    }
    return pageLeft;
}

function findFirstVisibleLayoutRowIndex(metrics: IPdfPageLayoutMetrics, viewportTop: number) {
    let low = 0;
    let high = metrics.base.rowHeights.length - 1;
    let result = -1;
    while (low <= high) {
        const mid = low + Math.floor((high - low) / 2);
        if (getLayoutRowBottom(metrics, mid) > viewportTop) {
            result = mid;
            high = mid - 1;
        } else {
            low = mid + 1;
        }
    }
    return result;
}

function findLastVisibleLayoutRowIndex(metrics: IPdfPageLayoutMetrics, viewportBottom: number) {
    let low = 0;
    let high = metrics.base.rowHeights.length - 1;
    let result = -1;
    while (low <= high) {
        const mid = low + Math.floor((high - low) / 2);
        if (getLayoutRowTop(metrics, mid) < viewportBottom) {
            result = mid;
            low = mid + 1;
        } else {
            high = mid - 1;
        }
    }
    return result;
}

export function getViewportVisibilityFromLayout(
    container: HTMLElement,
    totalPages: number,
    metrics: IPdfPageLayoutMetrics | null,
    physicalScrollOrigin = 0,
    options?: { trackExtentPx?: number | undefined },
): IViewportVisibilityResult | null {
    if (!metrics || metrics.base.totalPages !== totalPages) {
        return null;
    }
    const viewportTop = Math.max(0, container.scrollTop + Math.max(0, physicalScrollOrigin) - metrics.paddingTop);
    const viewportBottom = viewportTop + container.clientHeight;
    const layoutPageCount = Math.min(totalPages, metrics.base.pageRowIndices.length, metrics.base.pageHeights.length);
    if (layoutPageCount <= 0) {
        return null;
    }
    const firstVisibleRowIndex = findFirstVisibleLayoutRowIndex(metrics, viewportTop);
    const lastVisibleRowIndex = findLastVisibleLayoutRowIndex(metrics, viewportBottom);
    if (firstVisibleRowIndex === -1 || lastVisibleRowIndex === -1 || lastVisibleRowIndex < firstVisibleRowIndex) {
        return null;
    }
    const viewportLeft = Math.max(0, container.scrollLeft);
    const clientWidth = container.clientWidth;
    const viewportRight = viewportLeft + clientWidth;
    const trackExtent =
        options?.trackExtentPx !== undefined && Number.isFinite(options.trackExtentPx) && options.trackExtentPx >= 0
            ? options.trackExtentPx
            : container.scrollWidth;
    const trackWidth = Math.max(clientWidth, trackExtent);
    let firstVisiblePage: TPageNumber | null = null;
    let lastVisiblePage: TPageNumber | null = null;
    let mostVisiblePage: TPageNumber | null = null;
    let bestScore = -1;
    let firstVerticalPage: TPageNumber | null = null;
    let lastVerticalPage: TPageNumber | null = null;
    let mostVerticalPage: TPageNumber | null = null;
    let maxVerticalIntersection = 0;
    const firstVisibleIndex = clamp((metrics.base.rowStartPages[firstVisibleRowIndex] ?? 1) - 1, 0, layoutPageCount - 1);
    const lastVisibleIndex = clamp((metrics.base.rowEndPages[lastVisibleRowIndex] ?? layoutPageCount) - 1, 0, layoutPageCount - 1);
    for (let index = firstVisibleIndex; index <= lastVisibleIndex; index += 1) {
        const pageTop = getLayoutPageTop(metrics, index);
        const pageHeight = getLayoutPageHeight(metrics, requirePageIndex(index));
        const verticalIntersection = getViewportIntersectionLength(pageTop, pageTop + pageHeight, viewportTop, viewportBottom);
        if (verticalIntersection <= 0) {
            continue;
        }
        const pageNumber = requirePageNumber(index + 1, totalPages);
        firstVerticalPage ??= pageNumber;
        lastVerticalPage = pageNumber;
        if (verticalIntersection > maxVerticalIntersection) {
            maxVerticalIntersection = verticalIntersection;
            mostVerticalPage = pageNumber;
        }
        const pageLeft = getLayoutPageLeft(metrics, index, trackWidth);
        const pageWidth = getLayoutPageWidth(metrics, requirePageIndex(index));
        const visibleArea =
            verticalIntersection * getViewportIntersectionLength(pageLeft, pageLeft + pageWidth, viewportLeft, viewportRight);
        if (visibleArea <= 0) {
            continue;
        }
        firstVisiblePage ??= pageNumber;
        lastVisiblePage = pageNumber;
        const score = pageVisibilityScore(visibleArea, pageWidth * pageHeight, clientWidth * container.clientHeight);
        if (score > bestScore) {
            bestScore = score;
            mostVisiblePage = pageNumber;
        }
    }
    const resolvedFirst = firstVisiblePage ?? firstVerticalPage;
    const resolvedLast = lastVisiblePage ?? lastVerticalPage;
    if (resolvedFirst === null || resolvedLast === null) {
        return null;
    }
    const resolvedMost = atDocumentEnd(container.scrollTop + physicalScrollOrigin, container.clientHeight, getLayoutContentHeight(metrics))
        ? requirePageNumber(totalPages)
        : (mostVisiblePage ?? mostVerticalPage);
    return {
        range: {
            start: requirePageNumber(clamp(resolvedFirst, 1, totalPages), totalPages),
            end: requirePageNumber(clamp(resolvedLast, 1, totalPages), totalPages),
        },
        mostVisiblePage: resolvedMost !== null ? requirePageNumber(clamp(resolvedMost, 1, totalPages), totalPages) : null,
    };
}

function collectVisiblePageMetrics(container: HTMLElement): IVisiblePageMetrics {
    const topInset = readDocumentNavigationTopInset(container);
    const viewportTop = container.scrollTop + topInset;
    const viewportBottom = container.scrollTop + container.clientHeight;
    const viewportLeft = container.scrollLeft;
    const viewportRight = viewportLeft + container.clientWidth;
    const pageContainers = container.querySelectorAll<HTMLElement>('.page_container');

    let firstVisiblePage: TPageNumber | null = null;
    let lastVisiblePage: TPageNumber | null = null;
    let mostVisiblePage: TPageNumber | null = null;
    let bestScore = -1;

    for (const pageElement of pageContainers) {
        if (isBufferedPageElement(pageElement)) {
            continue;
        }

        const pageNumber = getPageNumberFromElement(pageElement);
        if (!pageNumber) {
            continue;
        }

        const pageTop = pageElement.offsetTop;
        if (pageTop > viewportBottom) {
            break;
        }
        const pageBottom = pageTop + pageElement.offsetHeight;
        const verticalIntersection = getViewportIntersectionLength(pageTop, pageBottom, viewportTop, viewportBottom);
        if (verticalIntersection <= 0) {
            continue;
        }
        const pageLeft = pageElement.offsetLeft;
        const pageRight = pageLeft + pageElement.offsetWidth;
        const visibleArea = verticalIntersection * getViewportIntersectionLength(pageLeft, pageRight, viewportLeft, viewportRight);

        if (visibleArea > 0) {
            firstVisiblePage ??= pageNumber;
            lastVisiblePage = pageNumber;

            const score = pageVisibilityScore(
                visibleArea,
                pageElement.offsetWidth * pageElement.offsetHeight,
                container.clientWidth * (viewportBottom - viewportTop),
            );
            if (score > bestScore) {
                bestScore = score;
                mostVisiblePage = pageNumber;
            }
        }
    }

    return {
        range:
            firstVisiblePage !== null && lastVisiblePage !== null
                ? {
                      start: firstVisiblePage,
                      end: lastVisiblePage,
                  }
                : null,
        mostVisiblePage,
    };
}

export function getViewportVisibilityFromDom(
    container: HTMLElement,
    totalPages: number,
    metrics: IPdfPageLayoutMetrics | null = null,
    physicalScrollOrigin = 0,
): IViewportVisibilityResult {
    return measureDevPerf(
        'pdf:scroll-visibility',
        () => {
            if (totalPages <= 0) {
                return {
                    range: null,
                    mostVisiblePage: null,
                };
            }

            const visible = collectVisiblePageMetrics(container);
            // During a segment rebase the mounted pages can be empty. Let layout supply the range.
            const height =
                metrics?.base.totalPages === totalPages
                    ? getLayoutContentHeight(metrics)
                    : physicalScrollOrigin === 0
                      ? container.scrollHeight
                      : Infinity;
            if (visible.range && atDocumentEnd(container.scrollTop + physicalScrollOrigin, container.clientHeight, height)) {
                visible.mostVisiblePage = requirePageNumber(totalPages);
            }
            return {
                range: visible.range
                    ? {
                          start: requirePageNumber(clamp(visible.range.start, 1, totalPages), totalPages),
                          end: requirePageNumber(clamp(visible.range.end, 1, totalPages), totalPages),
                      }
                    : null,
                mostVisiblePage:
                    visible.mostVisiblePage !== null ? requirePageNumber(clamp(visible.mostVisiblePage, 1, totalPages), totalPages) : null,
            };
        },
        {
            thresholdMs: 8,
            details: { totalPages },
        },
    );
}

/**
 * What of the document the viewport shows. When `preferLayout` is set (such as
 * during continuous scrolling), pure-math layout projection runs first in
 * O(log N) without touching DOM offset properties, falling back to mounted DOM
 * measurement only when layout metrics are unavailable.
 */
export function getViewportVisibility(
    container: HTMLElement | null,
    totalPages: number,
    metrics: IPdfPageLayoutMetrics | null,
    physicalScrollOrigin = 0,
    options?: { preferLayout?: boolean; trackExtentPx?: number | undefined },
): IViewportVisibilityResult {
    if (!container || totalPages <= 0) {
        return {
            range: null,
            mostVisiblePage: null,
        };
    }
    if (options?.preferLayout) {
        const layoutVisibility = getViewportVisibilityFromLayout(container, totalPages, metrics, physicalScrollOrigin, options);
        if (layoutVisibility && (layoutVisibility.range || layoutVisibility.mostVisiblePage !== null)) {
            return layoutVisibility;
        }
    }
    const domVisibility = getViewportVisibilityFromDom(container, totalPages, metrics, physicalScrollOrigin);
    return domVisibility.range || domVisibility.mostVisiblePage !== null
        ? domVisibility
        : (getViewportVisibilityFromLayout(container, totalPages, metrics, physicalScrollOrigin, options) ?? domVisibility);
}
