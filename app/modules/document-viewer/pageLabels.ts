import type { IDocumentPageLabelRange, IDocumentPageRange, TDocumentPageLabelLookup } from '@pdf-core/pdfPageLabels';
import {
    buildPageLabelsFromRanges,
    buildPageLabelSegments,
    findPageLabelSegment,
    formatPageLabelForDisplay,
    isImplicitDefaultPageLabels,
} from '@pdf-core/pdfPageLabels';
import { pageLabelMatchesText } from '@pdf-core/pdfPageLabelFormatting';

/**
 * The viewer requests page labels as a whole array. Keep that shape only for the
 * small renderer compatibility path. Desktop document state uses ranges for
 * every page count, including documents above this boundary.
 */
export const PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES = 200;
export const PAGE_LABEL_DENSE_READ_MAX_PAGES = 100_000;

export type {
    IDocumentPageLabelModel,
    IDocumentPageLabelRange,
    IDocumentPageRange,
    TDocumentPageLabelLookup,
} from '@pdf-core/pdfPageLabels';
export {
    applyPageLabelRange,
    applySparsePageLabelUpdates,
    buildPageLabelSegments,
    buildPageLabelsFromRanges,
    buildWholeDocumentPageLabelRanges,
    countPageLabelDifferences,
    createPageLabelModel,
    derivePageLabelRangesFromLabels,
    findPageByPageLabelInput,
    getPageLabelWindow,
    isImplicitDefaultPageLabels,
    normalizePageLabelRanges,
} from '@pdf-core/pdfPageLabels';

function isPageLabelArray(pageLabels: TDocumentPageLabelLookup): pageLabels is readonly string[] {
    return Array.isArray(pageLabels);
}

/** Materialize labels only for the existing small-document compatibility path. */
export function materializePageLabelsForCompatibility(
    totalPages: number,
    ranges: readonly IDocumentPageLabelRange[],
    existingLabels: readonly string[] | null = null,
): string[] | null {
    if (totalPages <= 0 || totalPages > PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES || isImplicitDefaultPageLabels(ranges, totalPages)) {
        return null;
    }

    const fitsPresentation = buildPageLabelSegments(totalPages, ranges).every((segment) =>
        [0, segment.endPage - segment.startPage].every((offset) =>
            pageLabelMatchesText(segment, offset, formatPageLabelForDisplay(segment, offset)),
        ),
    );
    if (!fitsPresentation) {
        return null;
    }

    if (existingLabels && existingLabels.length === totalPages) {
        return [...existingLabels];
    }

    return buildPageLabelsFromRanges(totalPages, ranges);
}

export function getVisiblePageLabel(page: number, pageLabels: TDocumentPageLabelLookup) {
    if (isPageLabelArray(pageLabels)) {
        return formatPageLabelForDisplay((pageLabels[page - 1] ?? '').trim()) || null;
    }
    const segment = pageLabels ? findPageLabelSegment(pageLabels.segments, page) : undefined;
    return segment ? formatPageLabelForDisplay(segment, page - segment.startPage).trim() || null : null;
}

export interface IPageIndicatorFormatOptions {
    compactPhysicalPage?: boolean;
}

export function formatPageIndicatorWithOptions(
    page: number,
    pageLabels: TDocumentPageLabelLookup,
    options: IPageIndicatorFormatOptions = {},
) {
    return formatPageIndicatorLabel(page, getVisiblePageLabel(page, pageLabels), options);
}

function formatPageIndicatorLabel(page: number, logical: string | null, options: IPageIndicatorFormatOptions) {
    if (!logical || logical === String(page)) {
        return String(page);
    }

    const physicalPage = options.compactPhysicalPage ? `(${page})` : ` (${page})`;

    return `${logical}${physicalPage}`;
}

export function getMaxPageIndicatorLength(
    totalPages: number,
    pageLabels: TDocumentPageLabelLookup,
    options: IPageIndicatorFormatOptions = {},
) {
    if (totalPages <= 0) {
        return 0;
    }

    if (!pageLabels || (isPageLabelArray(pageLabels) ? pageLabels.length !== totalPages : pageLabels.totalPages !== totalPages)) {
        return String(totalPages).length;
    }

    if (!isPageLabelArray(pageLabels)) {
        let maxLength = String(totalPages).length;
        for (const segment of pageLabels.segments) {
            if (segment.style === 'R' || segment.style === 'r') {
                // Roman lengths are non-monotonic mod 1000 (e.g. VIII > X, LXXXVIII > C),
                // while +1000 only appends M and increases physical page width.
                const windowStart = Math.max(segment.startPage, segment.endPage - 999);
                for (let page = windowStart; page <= segment.endPage; page += 1) {
                    maxLength = Math.max(
                        maxLength,
                        formatPageIndicatorLabel(page, formatPageLabelForDisplay(segment, page - segment.startPage).trim(), options).length,
                    );
                }
                continue;
            }
            // A one-page segment, the usual shape of literal labels, has one candidate.
            // Include endPage - 1 so a prefix-only label matching String(endPage) still measures its widest physical suffix.
            const candidatePages = new Set([
                segment.startPage,
                Math.min(segment.endPage, segment.startPage + 1),
                Math.max(segment.startPage, segment.endPage - 1),
                segment.endPage,
            ]);
            for (const page of candidatePages) {
                maxLength = Math.max(
                    maxLength,
                    formatPageIndicatorLabel(page, formatPageLabelForDisplay(segment, page - segment.startPage).trim(), options).length,
                );
            }
        }
        return maxLength;
    }

    let maxLength = 0;
    for (let page = 1; page <= totalPages; page += 1) {
        maxLength = Math.max(maxLength, formatPageIndicatorWithOptions(page, pageLabels, options).length);
    }

    return maxLength;
}

const PAGE_INDICATOR_MIN_TOTAL_WIDTH_CH = 3;

export function getPageIndicatorLayoutMetrics(
    totalPages: number,
    pageLabels: TDocumentPageLabelLookup,
    showTotal: boolean,
    options: IPageIndicatorFormatOptions = {},
) {
    const currentMinimumWidth = PAGE_INDICATOR_MIN_TOTAL_WIDTH_CH;
    const currentWidthCh = Math.max(currentMinimumWidth, getMaxPageIndicatorLength(totalPages, pageLabels, options));

    if (!showTotal) {
        return {
            currentWidthCh,
            totalWidthCh: 0,
            separatorWidthCh: 0,
            displayWidthCh: currentWidthCh + 2,
        };
    }

    const totalWidthCh = Math.max(PAGE_INDICATOR_MIN_TOTAL_WIDTH_CH, String(totalPages).length);
    const separatorWidthCh = 1;

    return {
        currentWidthCh,
        totalWidthCh,
        separatorWidthCh,
        displayWidthCh: currentWidthCh + totalWidthCh + separatorWidthCh + 2,
    };
}

export function parsePageRangeInput(input: string, totalPages: number): IDocumentPageRange | null {
    if (totalPages <= 0) {
        return null;
    }

    const normalized = input.trim().replace(/[–—]/g, '-').replace(/\.\./g, '-').replace(/\s+/g, '');

    if (!normalized) {
        return null;
    }

    const match = /^(\d+)(?:-(\d+))?$/.exec(normalized);
    if (!match) {
        return null;
    }

    const first = Number.parseInt(match[1] ?? '', 10);
    if (!Number.isFinite(first) || first < 1 || first > totalPages) {
        return null;
    }

    const secondToken = match[2];
    if (!secondToken) {
        return {
            startPage: first,
            endPage: first,
        };
    }

    const second = Number.parseInt(secondToken, 10);
    if (!Number.isFinite(second) || second < 1 || second > totalPages) {
        return null;
    }

    const startPage = Math.min(first, second);
    const endPage = Math.max(first, second);

    return {
        startPage,
        endPage,
    };
}

export function formatPageRange(range: IDocumentPageRange) {
    if (range.startPage === range.endPage) {
        return String(range.startPage);
    }
    return `${range.startPage}-${range.endPage}`;
}
