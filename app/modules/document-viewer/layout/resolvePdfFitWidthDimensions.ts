import type { TPageNumber } from '@contracts/pageNumbers';
import type { TPdfViewMode } from '@contracts/shared';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import { getPageRowBoundsForViewMode } from '@app/modules/document-viewer/layout/getPageRowBoundsForViewMode';
import { resolveCurrentSpreadBaseWidth } from '@app/modules/document-viewer/layout/resolveCurrentSpreadBaseWidth';
import { iterateCandidateFitRows, resolveFitAvailableWidth } from '@app/modules/document-viewer/layout/resolveFitLayout';

export interface IPdfFitWidthDimensions {
    readonly availableSize: number;
    readonly baseDimension: number;
}

interface IResolvePdfFitWidthDimensionsOptions {
    readonly metrics: IPdfPageMetric[];
    readonly rawSize: number;
    readonly page: TPageNumber;
    readonly currentWidth: number;
    readonly viewMode: TPdfViewMode;
    readonly totalPages: number;
    readonly continuousScroll: boolean;
    readonly widthRows?: ReadonlyMap<number, number>;
}

function resolveFitWidthAvailableSize(rawSize: number, page: TPageNumber, viewMode: TPdfViewMode, totalPages: number) {
    const row = getPageRowBoundsForViewMode({
        pageNumber: page,
        viewMode,
        totalPages,
    });
    return resolveFitAvailableWidth(rawSize, row.end - row.start + 1);
}

function medianPositive(values: number[]) {
    values.sort((left, right) => left - right);
    const mid = Math.floor(values.length / 2);
    return values.length % 2 === 1 ? values[mid]! : 0.5 * (values[mid - 1]! + values[mid]!);
}

/**
 * Return the continuous Fit Width base width for each row shape, ignoring
 * outlier rows wider than 2x that shape's median width (D48).
 */
export function resolvePdfFitWidthRowWidths(options: {
    readonly metrics: IPdfPageMetric[];
    readonly viewMode: TPdfViewMode;
    readonly totalPages: number;
}) {
    const grouped = new Map<number, number[]>();
    for (const row of iterateCandidateFitRows(options)) {
        const width = resolveCurrentSpreadBaseWidth(options.metrics, options.viewMode, options.totalPages, row.start);
        if (width) {
            const list = grouped.get(row.columns) ?? [];
            list.push(width);
            grouped.set(row.columns, list);
        }
    }
    const widthRows = new Map<number, number>();
    for (const [columns, list] of grouped) {
        const median = medianPositive(list);
        const cap = median * 2 * (1 + 1e-6);
        widthRows.set(
            columns,
            list.reduce((best, width) => (width <= cap && width > best ? width : best), median),
        );
    }
    return widthRows;
}

export function resolvePdfFitWidthDimensions(options: IResolvePdfFitWidthDimensionsOptions): IPdfFitWidthDimensions {
    const currentAvailableSize = resolveFitWidthAvailableSize(options.rawSize, options.page, options.viewMode, options.totalPages);
    if (!options.continuousScroll) {
        return {
            availableSize: currentAvailableSize,
            baseDimension: options.currentWidth,
        };
    }

    const widthRows = options.widthRows ?? resolvePdfFitWidthRowWidths(options);
    let result: IPdfFitWidthDimensions | null = null;
    for (const [columns, width] of widthRows) {
        const availableSize = resolveFitAvailableWidth(options.rawSize, columns);
        if (availableSize <= 0 || width <= 0) {
            continue;
        }
        if (result === null || availableSize / width < result.availableSize / result.baseDimension) {
            result = {
                availableSize,
                baseDimension: width,
            };
        }
    }
    return (
        result ?? {
            availableSize: currentAvailableSize,
            baseDimension: options.currentWidth,
        }
    );
}
