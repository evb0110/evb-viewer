import { getParamsObject } from '@electron/features/agent/mcp/mcpRequestParams';

export const MAX_READ_DOCUMENT_PAGES_PER_REQUEST = 50;
export const MAX_SEARCH_DOCUMENT_FILTER_PAGES = 50_000;
const MAX_NORMALIZED_PAGE_NUMBER = 2_147_483_647;

interface IRequestedPageSet {
    explicitPages: number[];
    range: {
        start: number;
        end: number;
    } | null;
}

export interface IDocumentPageReadPlan {
    pages: number[];
    requestedPageCount: number;
    remainingPageCount: number;
    truncated: boolean;
    nextStartPage?: number;
    nextEndPage?: number;
    nextPages?: number[];
}

export function normalizePageNumber(value: unknown, pageCount: number | null = null): number | null {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        return null;
    }

    const page = Math.min(MAX_NORMALIZED_PAGE_NUMBER, Math.max(1, Math.trunc(value)));
    return pageCount === null ? page : Math.min(page, pageCount);
}

function parseRequestedPageSet(params: unknown, fallbackPage: number | null, pageCount: number | null): IRequestedPageSet {
    const paramsObject = getParamsObject(params);
    const explicitSet = new Set<number>();
    if (Array.isArray(paramsObject.pages)) {
        for (const page of paramsObject.pages) {
            const normalizedPage = normalizePageNumber(page, pageCount);
            if (normalizedPage !== null) {
                explicitSet.add(normalizedPage);
            }
        }
    }

    const startPage = normalizePageNumber(paramsObject.startPage, pageCount);
    const endPage = normalizePageNumber(paramsObject.endPage, pageCount);
    const range =
        startPage !== null || endPage !== null
            ? {
                  start: Math.min(startPage ?? endPage ?? 1, endPage ?? startPage ?? 1),
                  end: Math.max(startPage ?? endPage ?? 1, endPage ?? startPage ?? 1),
              }
            : null;

    if (explicitSet.size === 0 && range === null) {
        const normalizedFallback = normalizePageNumber(fallbackPage, pageCount);
        if (normalizedFallback !== null) {
            explicitSet.add(normalizedFallback);
        }
    }

    return {
        explicitPages: Array.from(explicitSet).sort((left, right) => left - right),
        range,
    };
}

function countRequestedPages(set: IRequestedPageSet): number {
    if (set.range === null) {
        return set.explicitPages.length;
    }
    const { start, end } = set.range;
    let count = end - start + 1;
    for (const page of set.explicitPages) {
        if (page < start || page > end) {
            count += 1;
        }
    }
    return count;
}

function takePages(set: IRequestedPageSet, limit: number, afterPage = 0): number[] {
    const result: number[] = [];
    let explicitIndex = 0;
    while (explicitIndex < set.explicitPages.length && set.explicitPages[explicitIndex]! <= afterPage) {
        explicitIndex += 1;
    }
    let rangeCursor = set.range === null ? null : Math.max(set.range.start, afterPage + 1);
    const rangeEnd = set.range?.end ?? -1;

    while (result.length < limit) {
        const nextExplicit = explicitIndex < set.explicitPages.length ? set.explicitPages[explicitIndex]! : null;
        const nextRange = rangeCursor !== null && rangeCursor <= rangeEnd ? rangeCursor : null;
        if (nextExplicit === null && nextRange === null) {
            break;
        }
        if (nextRange === null || (nextExplicit !== null && nextExplicit < nextRange)) {
            result.push(nextExplicit!);
            explicitIndex += 1;
        } else if (nextExplicit === null || nextRange < nextExplicit) {
            result.push(nextRange);
            rangeCursor = nextRange + 1;
        } else {
            result.push(nextRange);
            explicitIndex += 1;
            rangeCursor = nextRange + 1;
        }
    }
    return result;
}

export function planDocumentPageRead(params: unknown, fallbackPage: number | null, pageCount: number | null): IDocumentPageReadPlan {
    const set = parseRequestedPageSet(params, fallbackPage, pageCount);
    const requestedPageCount = countRequestedPages(set);
    const pages = takePages(set, MAX_READ_DOCUMENT_PAGES_PER_REQUEST);
    const remainingPageCount = requestedPageCount - pages.length;
    if (remainingPageCount <= 0) {
        return {
            pages,
            requestedPageCount,
            remainingPageCount: 0,
            truncated: false,
        };
    }

    const lastReturned = pages.at(-1)!;
    const firstRemaining = takePages(set, 1, lastReturned)[0]!;
    const lastRemaining = Math.max(set.explicitPages.at(-1) ?? 0, set.range?.end ?? 0);
    const remainingIsContiguous = lastRemaining - firstRemaining + 1 === remainingPageCount;

    if (remainingIsContiguous && (set.range !== null || remainingPageCount > MAX_READ_DOCUMENT_PAGES_PER_REQUEST)) {
        return {
            pages,
            requestedPageCount,
            remainingPageCount,
            truncated: true,
            nextStartPage: firstRemaining,
            nextEndPage: lastRemaining,
        };
    }

    const remainingRange =
        set.range !== null && set.range.end > lastReturned
            ? {
                  start: Math.max(set.range.start, lastReturned + 1),
                  end: set.range.end,
              }
            : null;
    const nextPages = set.explicitPages.filter(
        (page) => page > lastReturned && (remainingRange === null || page < remainingRange.start || page > remainingRange.end),
    );

    return {
        pages,
        requestedPageCount,
        remainingPageCount,
        truncated: true,
        ...(remainingRange === null
            ? {}
            : {
                  nextStartPage: remainingRange.start,
                  nextEndPage: remainingRange.end,
              }),
        ...(nextPages.length === 0 ? {} : { nextPages }),
    };
}

export function getDocumentSearchPages(params: unknown, pageCount: number | null): number[] {
    const set = parseRequestedPageSet(params, null, pageCount);
    const totalCount = countRequestedPages(set);
    if (totalCount === 0) {
        return [];
    }
    if (pageCount !== null && totalCount === pageCount && totalCount > MAX_READ_DOCUMENT_PAGES_PER_REQUEST) {
        return [];
    }
    if (totalCount > MAX_SEARCH_DOCUMENT_FILTER_PAGES) {
        throw new Error(
            `Too many pages requested for a scoped search; maximum is ${MAX_SEARCH_DOCUMENT_FILTER_PAGES} pages (omit pages/startPage/endPage to search the entire document).`,
        );
    }
    return takePages(set, totalCount);
}
