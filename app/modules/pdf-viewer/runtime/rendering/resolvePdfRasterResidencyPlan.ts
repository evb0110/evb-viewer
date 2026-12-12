import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

import type { IPageRange } from '@app/types/pdfUi';
import { resolveDocumentRasterResidencyPlan, type IDocumentRasterResidencyPlan } from '@app/modules/document-viewer/public';

export interface IPdfRasterResidencyPlanOptions {
    mountedPages: readonly number[];
    visibleRange: IPageRange;
    bufferRadius: number;
    maxBufferPixels: number;
    preferredDirection?: -1 | 0 | 1 | undefined;
    preferPreviousOnTie?: boolean;
    estimatePagePixels: (pageNumber: TPageNumber) => number;
}

/** PDF visibility adapter for the shared document raster admission policy. */
export function resolvePdfRasterResidencyPlan(options: IPdfRasterResidencyPlanOptions): IDocumentRasterResidencyPlan {
    const start = Math.max(1, Math.trunc(options.visibleRange.start));
    const end = Math.max(start, Math.trunc(options.visibleRange.end));
    const visiblePages = Array.from({ length: end - start + 1 }, (_, index) => start + index);
    return resolveDocumentRasterResidencyPlan({
        mountedPages: options.mountedPages,
        visiblePages,
        bufferRadius: options.bufferRadius,
        // Charge the full reading resolution of each candidate. At high zoom
        // the nearest page in the scroll direction may use the whole budget.
        minimumBufferPages: 1,
        maxBufferPixels: options.maxBufferPixels,
        preferPreviousOnTie: options.preferPreviousOnTie ?? false,
        ...(options.preferredDirection === undefined ? {} : { preferredDirection: options.preferredDirection }),
        estimatePagePixels: (pageNumber) => options.estimatePagePixels(requirePageNumber(pageNumber)),
    });
}
