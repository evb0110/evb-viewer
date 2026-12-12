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

/**
 * Return the largest base width for each row shape in a continuous document.
 */
export function resolvePdfFitWidthRowWidths(options: {
    readonly metrics: IPdfPageMetric[];
    readonly viewMode: TPdfViewMode;
    readonly totalPages: number;
}) {
    const widthRows = new Map<number, number>();
    for (const row of iterateCandidateFitRows(options)) {
        const width = resolveCurrentSpreadBaseWidth(options.metrics, options.viewMode, options.totalPages, row.start);
        if (width) {
            widthRows.set(row.columns, Math.max(widthRows.get(row.columns) ?? 0, width));
        }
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
    let result: IPdfFitWidthDimensions = {
        availableSize: currentAvailableSize,
        baseDimension: options.currentWidth,
    };
    for (const [columns, width] of widthRows) {
        const availableSize = resolveFitAvailableWidth(options.rawSize, columns);
        if (availableSize <= 0) {
            continue;
        }
        if (result.availableSize <= 0 || availableSize / width < result.availableSize / result.baseDimension) {
            result = {
                availableSize,
                baseDimension: width,
            };
        }
    }
    return result;
}
