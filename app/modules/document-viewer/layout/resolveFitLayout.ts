import {requirePageNumber} from '@contracts/pageNumbers';
import type {TPageNumber} from '@contracts/pageNumbers';
import type {TPdfViewMode, TZoomMode} from '@contracts/shared';
import type {IPdfPageMetric} from '@app/types/pdfUi';
import {ZOOM} from '@app/constants/pdfLayout';
import {DOCUMENT_PAGE_GUTTER_PX} from '@app/modules/document-viewer/layout/documentPageGutterPx';
import {getPageRowBoundsForViewMode} from '@app/modules/document-viewer/layout/getPageRowBoundsForViewMode';
import {isSparsePageMetricCollection} from '@app/modules/document-viewer/layout/normalizePageMetrics';
import {resolveCurrentSpreadBaseWidth} from '@app/modules/document-viewer/layout/resolveCurrentSpreadBaseWidth';
import {clampDocumentFitScale, clampDocumentManualZoom} from '@app/modules/document-viewer/zoomPolicy';

const MIN_FIT_SCALE = ZOOM.FIT_MIN;
const MAX_FIT_SCALE = ZOOM.MAX;

export interface IRowBaseDimensions {
    readonly start: TPageNumber;
    readonly end: TPageNumber;
    readonly columns: number;
    readonly rowWidth: number;
    readonly rowHeight: number;
}

export interface IPdfFitHeightTrackOverflowSummary {
    /** True when at least one row overflows horizontally even at the minimum fit scale floor. */
    readonly alwaysOverflows: boolean;
    /**
     * Smallest unobstructed available height above which at least one unclamped
     * row overflows horizontally. `Infinity` when no row can overflow.
     */
    readonly minCriticalAvailableHeight: number;
    /** Uniform Fit Height row base when page widths are equalized. */
    readonly uniformRowHeight?: number | undefined;
}

export function resolveFitAvailableWidth(rawWidth: number, columns: number, gutter = DOCUMENT_PAGE_GUTTER_PX) {
    return rawWidth - gutter * (columns + 1);
}

export function resolveFitAvailableHeight(rawHeight: number, gutter = DOCUMENT_PAGE_GUTTER_PX) {
    return rawHeight - gutter * 2;
}

export function resolveFitHeightRowScale(targetRowHeight: number, rowBaseHeight: number, fallbackScale = 1) {
    if (!Number.isFinite(targetRowHeight) || targetRowHeight <= 0 || !Number.isFinite(rowBaseHeight) || rowBaseHeight <= 0) {
        return fallbackScale;
    }
    return clampDocumentFitScale(targetRowHeight / rowBaseHeight);
}

/**
 * Resolves a uniform Fit Height row base when page widths are equalized.
 * Uses the upper median of known row heights so portrait pages fit the viewport
 * height while landscape pages stay aligned at the same width, and extreme
 * aspect-ratio outliers cannot crush the document scale.
 */
export function resolveEqualizedFitHeightBaseDimension(options: {
    readonly metrics: IPdfPageMetric[];
    readonly viewMode: TPdfViewMode;
    readonly totalPages: number;
    readonly fallbackHeight: number;
}): number {
    if (options.totalPages <= 0) {
        return options.fallbackHeight;
    }

    const rowHeights: number[] = [];
    const visited = new Set<number>();
    const samplePages: Iterable<number> = isSparsePageMetricCollection(options.metrics)
        ? options.metrics.knownIndices.length > 0
            ? options.metrics.knownIndices.map((index) => index + 1)
            : [1]
        : Array.from({length: options.totalPages}, (_, index) => index + 1);

    for (const pageNumber of samplePages) {
        if (pageNumber < 1 || pageNumber > options.totalPages) {
            continue;
        }
        const row = getPageRowBoundsForViewMode({
            pageNumber: requirePageNumber(pageNumber, options.totalPages),
            viewMode: options.viewMode,
            totalPages: options.totalPages,
        });
        if (visited.has(row.start)) {
            continue;
        }
        visited.add(row.start);
        let rowHeight = 0;
        for (let rowPage = Number(row.start); rowPage <= row.end; rowPage += 1) {
            rowHeight = Math.max(rowHeight, options.metrics[rowPage - 1]?.height ?? 0);
        }
        if (Number.isFinite(rowHeight) && rowHeight > 0) {
            rowHeights.push(rowHeight);
        }
    }

    if (rowHeights.length === 0) {
        return options.fallbackHeight;
    }
    rowHeights.sort((left, right) => left - right);
    return rowHeights[Math.floor(rowHeights.length / 2)] ?? options.fallbackHeight;
}

export function resolveRowBaseDimensions(options: {
    readonly metrics: readonly IPdfPageMetric[];
    readonly viewMode: TPdfViewMode;
    readonly totalPages: number;
    readonly page: TPageNumber;
}): IRowBaseDimensions {
    const row = getPageRowBoundsForViewMode({
        pageNumber: options.page,
        viewMode: options.viewMode,
        totalPages: options.totalPages,
    });
    const columns = row.end - row.start + 1;
    let rowWidth = 0;
    let rowHeight = 0;
    for (let pageNumber = Number(row.start); pageNumber <= row.end; pageNumber += 1) {
        const metric = options.metrics[pageNumber - 1];
        if (!metric) {
            continue;
        }
        if (Number.isFinite(metric.width) && metric.width > 0) {
            rowWidth += metric.width;
        }
        if (Number.isFinite(metric.height) && metric.height > 0) {
            rowHeight = Math.max(rowHeight, metric.height);
        }
    }
    return {
        start: row.start,
        end: row.end,
        columns,
        rowWidth,
        rowHeight,
    };
}

export function resolveFitScaleForRow(input: {
    readonly zoomMode: TZoomMode;
    readonly manualZoom: number;
    readonly availableWidth: number;
    readonly availableHeight: number;
    readonly rowWidth: number;
    readonly rowHeight: number;
    /** Optional continuous Fit Width scale (ADR 0006) overriding per-row width. */
    readonly continuousFitWidthScale?: number | undefined;
}) {
    const manualZoom = clampDocumentManualZoom(input.manualZoom);
    if (input.zoomMode === 'fit-width') {
        if (
            input.continuousFitWidthScale !== undefined &&
            Number.isFinite(input.continuousFitWidthScale) &&
            input.continuousFitWidthScale > 0
        ) {
            return clampDocumentFitScale(input.continuousFitWidthScale);
        }
        return input.rowWidth > 0 && input.availableWidth > 0 ? clampDocumentFitScale(input.availableWidth / input.rowWidth) : manualZoom;
    }
    if (input.zoomMode === 'fit-height') {
        return input.rowHeight > 0 && input.availableHeight > 0
            ? clampDocumentFitScale(input.availableHeight / input.rowHeight)
            : manualZoom;
    }
    return manualZoom;
}

/**
 * Picks the fit axis that contains the whole opening row inside the viewport.
 */
export function resolveWholePageRowFit(input: {
    readonly viewportWidth: number;
    readonly viewportHeight: number;
    readonly rowWidth: number;
    readonly rowHeight: number;
    readonly columns: number;
    readonly gutter?: number | undefined;
}): 'fit-width' | 'fit-height' {
    const gutter = input.gutter ?? DOCUMENT_PAGE_GUTTER_PX;
    const availableHeight = resolveFitAvailableHeight(input.viewportHeight, gutter);
    const availableWidth = resolveFitAvailableWidth(input.viewportWidth, input.columns, gutter);
    const fitHeightScale = availableHeight / input.rowHeight;
    const fitWidthScale = availableWidth / input.rowWidth;
    return fitHeightScale <= fitWidthScale ? 'fit-height' : 'fit-width';
}

function collectCandidateRowPages(metrics: IPdfPageMetric[], totalPages: number) {
    const candidates = new Set<number>([1, totalPages]);
    if (totalPages >= 2) {
        candidates.add(2);
        candidates.add(totalPages - 1);
    }
    if (isSparsePageMetricCollection(metrics)) {
        let previousIndex: number | undefined;
        for (const index of metrics.knownIndices) {
            candidates.add(index + 1);
            if (index + 2 <= totalPages) {
                candidates.add(index + 2);
            }
            if (previousIndex !== undefined) {
                const boundary = Math.floor((previousIndex + index) / 2) + 1;
                for (let offset = -2; offset <= 2; offset += 1) {
                    candidates.add(boundary + offset);
                }
            }
            previousIndex = index;
        }
    } else {
        for (let pageNumber = 1; pageNumber <= totalPages; pageNumber += 1) {
            candidates.add(pageNumber);
        }
    }
    return candidates;
}

/**
 * Exact track-wide horizontal overflow summary for per-row continuous Fit Height
 * at a given viewport width `rawWidth`. Decided from the unobstructed height
 * before subtracting any classic horizontal scrollbar thickness (I5).
 */
export function resolvePdfFitHeightTrackOverflowSummary(options: {
    readonly metrics: IPdfPageMetric[];
    readonly viewMode: TPdfViewMode;
    readonly totalPages: number;
    readonly rawWidth: number;
    readonly gutter?: number | undefined;
    readonly equalizeWidths?: boolean | undefined;
}): IPdfFitHeightTrackOverflowSummary {
    const gutter = options.gutter ?? DOCUMENT_PAGE_GUTTER_PX;
    const equalizedHeight = options.equalizeWidths
        ? resolveEqualizedFitHeightBaseDimension({
              metrics: options.metrics,
              viewMode: options.viewMode,
              totalPages: options.totalPages,
              fallbackHeight: 0,
          })
        : 0;
    const uniformRowHeight = equalizedHeight > 0 ? equalizedHeight : undefined;
    if (options.totalPages <= 0 || !Number.isFinite(options.rawWidth) || options.rawWidth <= 0) {
        return {
            alwaysOverflows: false,
            minCriticalAvailableHeight: Number.POSITIVE_INFINITY,
            ...(uniformRowHeight !== undefined ? {uniformRowHeight} : {}),
        };
    }

    const candidates = collectCandidateRowPages(options.metrics, options.totalPages);
    const visited = new Set<number>();
    let alwaysOverflows = false;
    let minCriticalAvailableHeight = Number.POSITIVE_INFINITY;

    for (const candidate of candidates) {
        if (candidate < 1 || candidate > options.totalPages) {
            continue;
        }
        const row = getPageRowBoundsForViewMode({
            pageNumber: requirePageNumber(candidate, options.totalPages),
            viewMode: options.viewMode,
            totalPages: options.totalPages,
        });
        if (visited.has(row.start)) {
            continue;
        }
        visited.add(row.start);
        const columns = row.end - row.start + 1;
        const availableWidth = resolveFitAvailableWidth(options.rawWidth, columns, gutter);
        const rowWidth = resolveCurrentSpreadBaseWidth(options.metrics, options.viewMode, options.totalPages, row.start);
        if (!rowWidth || rowWidth <= 0) {
            continue;
        }
        let rowHeight = uniformRowHeight ?? 0;
        if (rowHeight <= 0) {
            for (let pageNumber = Number(row.start); pageNumber <= row.end; pageNumber += 1) {
                rowHeight = Math.max(rowHeight, options.metrics[pageNumber - 1]?.height ?? 0);
            }
        }
        if (rowHeight <= 0) {
            continue;
        }
        if (availableWidth <= 0 || rowWidth * MIN_FIT_SCALE > availableWidth) {
            alwaysOverflows = true;
            break;
        }
        if (rowWidth * MAX_FIT_SCALE <= availableWidth) {
            continue;
        }
        const criticalHeight = (availableWidth * rowHeight) / rowWidth;
        if (criticalHeight < minCriticalAvailableHeight) {
            minCriticalAvailableHeight = criticalHeight;
        }
    }

    return {
        alwaysOverflows,
        minCriticalAvailableHeight,
        ...(uniformRowHeight !== undefined ? {uniformRowHeight} : {}),
    };
}

export function doesPdfFitHeightReserveHorizontalScrollbar(
    summary: IPdfFitHeightTrackOverflowSummary,
    unobstructedAvailableHeight: number,
) {
    if (summary.alwaysOverflows) {
        return true;
    }
    if (!Number.isFinite(unobstructedAvailableHeight) || unobstructedAvailableHeight <= 0) {
        return false;
    }
    return unobstructedAvailableHeight > summary.minCriticalAvailableHeight;
}

export function doesSingleRowFitHeightOverflowWidth(options: {
    readonly rowWidth: number;
    readonly rowHeight: number;
    readonly columns: number;
    readonly rawWidth: number;
    readonly unobstructedRawHeight: number;
    readonly gutter?: number | undefined;
}) {
    const gutter = options.gutter ?? DOCUMENT_PAGE_GUTTER_PX;
    if (
        !Number.isFinite(options.rowWidth) ||
        options.rowWidth <= 0 ||
        !Number.isFinite(options.rowHeight) ||
        options.rowHeight <= 0 ||
        !Number.isFinite(options.rawWidth) ||
        options.rawWidth <= 0 ||
        !Number.isFinite(options.unobstructedRawHeight) ||
        options.unobstructedRawHeight <= 0
    ) {
        return false;
    }
    const availableHeight = resolveFitAvailableHeight(options.unobstructedRawHeight, gutter);
    const availableWidth = resolveFitAvailableWidth(options.rawWidth, options.columns, gutter);
    const scale = clampDocumentFitScale(availableHeight / options.rowHeight);
    return options.rowWidth * scale > availableWidth;
}
