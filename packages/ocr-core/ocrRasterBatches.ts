/**
 * Pages one Poppler run renders for OCR: enough to spread the process start
 * and page-tree seek over several pages, few enough that a lane's prefetched
 * rasters stay a small amount of scratch. The one owner of OCR raster batch
 * size, on every host that renders OCR pages in batches.
 */
export const OCR_RASTER_BATCH_CHUNK_SIZE = 6;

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
 * page numbers with one render key, at most `OCR_RASTER_BATCH_CHUNK_SIZE`
 * pages whose rasters together fit `scratchBudgetBytes`. Every page lands in
 * exactly one batch, in page order; a page that cannot share a run is a
 * batch of one.
 */
export function planOcrRasterBatches<TPage extends IOcrRasterBatchCandidate>(
    pages: readonly TPage[],
    scratchBudgetBytes = Number.POSITIVE_INFINITY,
): TPage[][] {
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
            current.length < OCR_RASTER_BATCH_CHUNK_SIZE &&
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
