export type TScanCleanupSelectionIntent = 'single' | 'toggle' | 'range';

/**
 * A page order that can answer position lookups without materializing every
 * page. Natural order and a filter's listed pages both use this contract.
 */
export interface IScanCleanupPageOrder {
    readonly length: number;
    pageAt: (position: number) => number | undefined;
    positionOf: (page: number) => number;
}

export type TScanCleanupOrderedPages = readonly number[] | IScanCleanupPageOrder;

export interface IScanCleanupSelectionState {
    anchor: number;
    leader: number;
    selectedPages: ReadonlySet<number>;
}

export function resolveScanCleanupSelection(
    state: IScanCleanupSelectionState,
    page: number,
    intent: TScanCleanupSelectionIntent,
    orderedPages: TScanCleanupOrderedPages,
): IScanCleanupSelectionState {
    if (intent === 'toggle') {
        const selectedPages = new Set(state.selectedPages);
        if (selectedPages.has(page)) {
            selectedPages.delete(page);
        } else {
            selectedPages.add(page);
        }
        return {
            anchor: page,
            leader: page,
            selectedPages,
        };
    }
    if (intent === 'range') {
        // A filter can hide the anchor; the range then starts from the
        // leader, the page the user last acted on, if the list still shows it.
        const anchor = pageOrderPositionOf(orderedPages, state.anchor) >= 1 ? state.anchor : state.leader;
        const anchorIndex = pageOrderPositionOf(orderedPages, anchor);
        const pageIndex = pageOrderPositionOf(orderedPages, page);
        if (anchorIndex >= 1 && pageIndex >= 1) {
            const start = Math.min(anchorIndex, pageIndex);
            const end = Math.max(anchorIndex, pageIndex);
            return {
                anchor,
                leader: page,
                selectedPages: new Set(pageOrderPages(orderedPages, start, end)),
            };
        }
    }
    return {
        anchor: page,
        leader: page,
        selectedPages: new Set([page]),
    };
}

export function createScanCleanupNaturalPageOrder(pageCount: number): IScanCleanupPageOrder {
    const length = Math.max(0, Math.trunc(pageCount));
    return {
        length,
        pageAt: (position) => (position >= 1 && position <= length ? position : undefined),
        positionOf: (page) => (page >= 1 && page <= length ? page : -1),
    };
}

/**
 * An order over a few listed pages in ascending page order, such as the pages
 * a rail filter keeps. Lookups touch only the listed pages, never the whole
 * document.
 */
export function createScanCleanupListedPageOrder(pages: readonly number[]): IScanCleanupPageOrder {
    const positionByPage = new Map(pages.map((page, index) => [page, index + 1] as const));
    return {
        length: pages.length,
        pageAt: (position) => (Number.isInteger(position) ? pages[position - 1] : undefined),
        positionOf: (page) => positionByPage.get(page) ?? -1,
    };
}

function isPageNumberArray(orderedPages: TScanCleanupOrderedPages): orderedPages is readonly number[] {
    return Array.isArray(orderedPages);
}

function pageOrderPositionOf(orderedPages: TScanCleanupOrderedPages, page: number) {
    return isPageNumberArray(orderedPages) ? orderedPages.indexOf(page) + 1 : orderedPages.positionOf(page);
}

function pageOrderPages(orderedPages: TScanCleanupOrderedPages, start: number, end: number) {
    if (isPageNumberArray(orderedPages)) {
        return orderedPages.slice(start - 1, end);
    }
    const pages: number[] = [];
    for (let position = start; position <= end; position += 1) {
        const page = orderedPages.pageAt(position);
        if (page === undefined) {
            break;
        }
        pages.push(page);
    }
    return pages;
}
