/**
 * Pages one Poppler run renders for OCR: enough to spread the process start
 * and page-tree seek over several pages, few enough that a lane's prefetched
 * rasters stay a small amount of scratch. The one owner of OCR raster batch
 * size, on every host that renders OCR pages in batches.
 */
export const OCR_RASTER_BATCH_CHUNK_SIZE = 6;

/**
 * Pages the first raster run of a job renders: small, so the first page
 * reaches recognition after a short run while later runs render behind it.
 */
export const OCR_RASTER_FIRST_BATCH_MAX_PAGES = 2;

/**
 * Pages a later raster run renders when every page's geometry is known in
 * advance, so its scratch peak is planned exactly. Pages whose geometry the
 * host must probe keep `OCR_RASTER_BATCH_CHUNK_SIZE`.
 */
export const OCR_RASTER_STEADY_BATCH_MAX_PAGES = 10;

export interface IOcrRasterBatchCandidate {
    pageNumber: number;
    /**
     * What pages sharing a run must have in common: everything that decides
     * the page's pixels apart from the page itself (the resolved render
     * switches), and whatever else makes the host read them one after
     * another, such as their language set; null for a page that must render
     * alone.
     */
    renderKey: string | null;
    /** The page's raster on disk while it waits for recognition. */
    rasterBytes: number;
}

/**
 * Groups the pages left to render into raster batches: runs of consecutive
 * page numbers with one render key, at most `maxPages` pages (by default
 * `OCR_RASTER_BATCH_CHUNK_SIZE`) whose rasters together fit
 * `scratchBudgetBytes`. Every page lands in
 * exactly one batch, in page order; a page that cannot share a run is a
 * batch of one.
 */
export function planOcrRasterBatches<TPage extends IOcrRasterBatchCandidate>(
    pages: readonly TPage[],
    scratchBudgetBytes = Number.POSITIVE_INFINITY,
    maxPages = OCR_RASTER_BATCH_CHUNK_SIZE,
): TPage[][] {
    const pageCap = Math.max(1, Math.trunc(maxPages));
    const batches: TPage[][] = [];
    let current: TPage[] = [];
    let currentBytes = 0;
    for (const page of [...pages].sort((left, right) => left.pageNumber - right.pageNumber)) {
        const previous = current.at(-1);
        const joins =
            previous !== undefined &&
            page.renderKey !== null &&
            previous.renderKey === page.renderKey &&
            page.pageNumber === previous.pageNumber + 1 &&
            current.length < pageCap &&
            currentBytes + page.rasterBytes <= scratchBudgetBytes;
        if (!joins && current.length > 0) {
            batches.push(current);
            current = [];
            currentBytes = 0;
        }
        current.push(page);
        currentBytes += page.rasterBytes;
    }
    if (current.length > 0) {
        batches.push(current);
    }
    return batches;
}
