export interface IDocumentPageSourceRenderQueueInput {
    bufferPages: readonly number[];
    concurrency: number;
    currentPage: number;
    inFlightPages: readonly number[];
    mountedPages: readonly number[];
    needsRender: (pageNumber: number) => boolean;
    preferredDirection: -1 | 0 | 1;
    residentPages: readonly number[];
    visiblePages: readonly number[];
}

export interface IDocumentPageSourceRenderQueue {
    pagesToAbort: number[];
    pagesToRender: number[];
}

export function resolveDocumentPageSourceRenderQueue(input: IDocumentPageSourceRenderQueueInput): IDocumentPageSourceRenderQueue {
    const mountedPageSet = new Set(input.mountedPages);
    const inFlightPageSet = new Set(input.inFlightPages);
    const visiblePageSet = new Set(input.visiblePages);
    const bufferPageSet = new Set(input.bufferPages);
    const nonCurrentVisiblePages = input.visiblePages.filter((pageNumber) => pageNumber !== input.currentPage);
    const currentPageIsOutsideVisibleBand =
        input.preferredDirection > 0
            ? (nonCurrentVisiblePages.at(0) ?? input.currentPage) > input.currentPage + 1
            : input.preferredDirection < 0
              ? (nonCurrentVisiblePages.at(-1) ?? input.currentPage) < input.currentPage - 1
              : false;
    const leadingEdge =
        input.preferredDirection < 0 ? (input.visiblePages.at(0) ?? input.currentPage) : (input.visiblePages.at(-1) ?? input.currentPage);
    // Ranks compare by tier, then distance: the reader's page, the rest of the
    // viewport, read-ahead nearest the leading edge, then everything else.
    // A decoder that renders one page at a time paints what is on screen first.
    const rankPage = (pageNumber: number): readonly [number, number] => {
        if (pageNumber === input.currentPage && !currentPageIsOutsideVisibleBand) {
            return [0, 0];
        }
        if (visiblePageSet.has(pageNumber)) {
            return [pageNumber === input.currentPage ? 2 : 1, Math.abs(pageNumber - input.currentPage)];
        }
        const isLeadingBuffer =
            input.preferredDirection !== 0 &&
            bufferPageSet.has(pageNumber) &&
            Math.sign(pageNumber - leadingEdge) === input.preferredDirection;
        if (isLeadingBuffer) {
            return [3, Math.abs(pageNumber - leadingEdge)];
        }
        return [4, Math.abs(pageNumber - input.currentPage)];
    };
    const availableRenderSlots = Math.max(0, input.concurrency - inFlightPageSet.size);
    const pagesToRender = input.residentPages
        .filter((pageNumber) => mountedPageSet.has(pageNumber))
        .map((pageNumber) => ({ pageNumber, rank: rankPage(pageNumber) }))
        .sort((left, right) => left.rank[0] - right.rank[0] || left.rank[1] - right.rank[1])
        .map(({ pageNumber }) => pageNumber)
        .filter((pageNumber) => !inFlightPageSet.has(pageNumber) && input.needsRender(pageNumber))
        .slice(0, availableRenderSlots);
    const residentPageSet = new Set(input.residentPages);
    const pagesToAbort = input.inFlightPages.filter(
        (pageNumber) =>
            !residentPageSet.has(pageNumber) ||
            (input.preferredDirection !== 0 && (pageNumber - input.currentPage) * input.preferredDirection < 0),
    );
    return {
        pagesToAbort,
        pagesToRender,
    };
}
