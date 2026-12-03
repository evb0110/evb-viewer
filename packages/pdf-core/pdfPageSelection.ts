import type {
    IComplementPageSelection,
    IPageMoveRange,
    IPageMoveRangeSegment,
    IPageMoveRanges,
    IMappedPageSelection,
    IPageSelectionIdentitySegment,
    IPredicatePageSelection,
    IPageSelectionBatchOptions,
    TPageMoveOperation,
    TPageSelection,
    TPageSelectionPredicate,
} from '@contracts/pageNumbers';
import {
    createAllPageSelection,
    createComplementPageSelection,
    createEmptyPageSelection,
    createExceptionPageSelection,
    createExplicitPageSelection,
    requirePageNumber,
} from '@contracts/pageNumbers';
import {
    createPageIdentityDeltaPageMapper,
    getPageIdentityDeltaNextPageCount,
    invertPageIdentityDelta,
    type IPageIdentityDelta,
} from '@contracts/electronApiPageOps';

function normalizeSelectionPage(page: number, pageCount: number) {
    if (!Number.isSafeInteger(page) || page < 1 || page > pageCount) {
        throw new RangeError(`Page selection page ${page} is outside 1-${pageCount}`);
    }
    return page;
}

function normalizeSelectionPageCount(pageCount: number) {
    if (!Number.isSafeInteger(pageCount) || pageCount < 0) {
        throw new RangeError('Page selection pageCount must be a non-negative safe integer');
    }
    return pageCount;
}

export function createComplementOfPageSelection(selection: TPageSelection): IComplementPageSelection {
    if (selection.kind === 'explicit') {
        return createComplementPageSelection(selection.pageCount, selection.pages);
    }
    return {
        kind: 'complement',
        pageCount: selection.pageCount,
        excludedSelection: selection,
    };
}

export function createPredicatePageSelection(pageCount: number, predicate: TPageSelectionPredicate): IPredicatePageSelection {
    const normalizedPageCount = normalizeSelectionPageCount(pageCount);
    return {
        kind: 'predicate',
        pageCount: normalizedPageCount,
        predicate,
    };
}

export function createPageMoveRanges(pageCount: number, ranges: readonly IPageMoveRangeSegment[], insertAt: number): IPageMoveRanges {
    const normalizedPageCount = normalizeSelectionPageCount(pageCount);
    if (normalizedPageCount === 0) {
        throw new RangeError('Page move requires a non-empty document');
    }
    if (ranges.length === 0) {
        throw new RangeError('Page move ranges must contain at least one range');
    }
    if (!Number.isSafeInteger(insertAt) || insertAt < 0 || insertAt > normalizedPageCount) {
        throw new RangeError(`Page move insertAt must be a safe integer in 0-${normalizedPageCount}`);
    }

    const normalized = [...ranges].map((segment) => {
        const {startPage, endPage} = segment;
        const normalizedStart = normalizeSelectionPage(startPage, normalizedPageCount);
        const normalizedEnd = normalizeSelectionPage(endPage, normalizedPageCount);
        if (normalizedStart > normalizedEnd) {
            throw new RangeError('Page move range must start before it ends');
        }
        return {
            startPage: normalizedStart,
            endPage: normalizedEnd,
        };
    });
    normalized.sort((left, right) => left.startPage - right.startPage);

    const merged: IPageMoveRangeSegment[] = [];
    for (const segment of normalized) {
        const previous = merged.at(-1);
        if (previous && segment.startPage <= previous.endPage + 1) {
            previous.endPage = Math.max(previous.endPage, segment.endPage);
        } else {
            merged.push(segment);
        }
    }
    return {
        pageCount: normalizedPageCount,
        ranges: merged,
        insertAt,
    };
}

export function createPageMoveRange(pageCount: number, startPage: number, endPage: number, insertAt: number): IPageMoveRange {
    const normalizedPageCount = normalizeSelectionPageCount(pageCount);
    if (normalizedPageCount === 0) {
        throw new RangeError('Page move requires a non-empty document');
    }
    const normalizedStart = normalizeSelectionPage(startPage, normalizedPageCount);
    const normalizedEnd = normalizeSelectionPage(endPage, normalizedPageCount);
    if (normalizedStart > normalizedEnd) {
        throw new RangeError('Page move range must start before it ends');
    }
    if (!Number.isSafeInteger(insertAt) || insertAt < 0 || insertAt > normalizedPageCount) {
        throw new RangeError(`Page move insertAt must be a safe integer in 0-${normalizedPageCount}`);
    }
    return {
        pageCount: normalizedPageCount,
        startPage: normalizedStart,
        endPage: normalizedEnd,
        insertAt,
    };
}

export type {
    IAllPageSelection,
    IComplementPageSelection,
    IEmptyPageSelection,
    IExceptionPageSelection,
    IExplicitPageSelection,
    IPageMoveRange,
    IPageMoveRangeSegment,
    IPageMoveRanges,
    IMappedPageSelection,
    IPageSelectionIdentitySegment,
    IPredicatePageSelection,
    IRangePageSelection,
    IPageSelectionBatchOptions,
    TPageIndex,
    TPageMoveOperation,
    TPageNumber,
    TPageSelection,
    TPageSelectionPredicate,
} from '@contracts/pageNumbers';
export {
    clampPageNumber,
    createAllPageSelection,
    createComplementPageSelection,
    createEmptyPageSelection,
    createExceptionPageSelection,
    createExplicitPageSelection,
    createRangePageSelection,
    pageIndexToPageNumber,
    pageNumberToPageIndex,
    parsePageIndex,
    parsePageNumber,
    requirePageIndex,
    requirePageNumber,
} from '@contracts/pageNumbers';

type TSortedPagesCache = Map<readonly number[], readonly number[]>;

function getSortedUniquePages(pages: readonly number[], cache?: TSortedPagesCache): readonly number[] {
    const cached = cache?.get(pages);
    if (cached !== undefined) {
        return cached;
    }
    let strictlyIncreasing = true;
    for (let index = 1; index < pages.length; index += 1) {
        if (pages[index - 1]! >= pages[index]!) {
            strictlyIncreasing = false;
            break;
        }
    }
    const sorted = strictlyIncreasing ? pages : [...new Set(pages)].sort((left, right) => left - right);
    cache?.set(pages, sorted);
    return sorted;
}

function containsPage(pages: readonly number[], page: number, cache?: TSortedPagesCache) {
    if (!cache) {
        return pages.includes(page);
    }
    const sorted = getSortedUniquePages(pages, cache);
    const index = lowerBoundPage(sorted, page);
    return sorted[index] === page;
}

function isPageSelectedWithCache(selection: TPageSelection, page: number, cache?: TSortedPagesCache): boolean {
    if (!Number.isSafeInteger(page) || page < 1 || page > selection.pageCount) {
        return false;
    }
    switch (selection.kind) {
        case 'none':
            return false;
        case 'all':
            return true;
        case 'explicit':
            return containsPage(selection.pages, page, cache);
        case 'range':
            return page >= selection.startPage && page <= selection.endPage;
        case 'predicate':
            return selection.predicate === 'even' ? page % 2 === 0 : page % 2 !== 0;
        case 'exceptions':
            if (containsPage(selection.excludedPages, page, cache)) {
                return false;
            }
            if (containsPage(selection.includedPages, page, cache)) {
                return true;
            }
            return isPageSelectedWithCache(selection.base, page, cache);
        case 'mapped': {
            const segmentIndex = findFirstMappingEndingAtOrAfter(selection.segments, page);
            const segment = selection.segments[segmentIndex];
            if (!segment || page < segment.toPageNumber) {
                return false;
            }
            const sourcePage = segment.fromPageNumber + page - segment.toPageNumber;
            return isPageSelectedWithCache(selection.source, sourcePage, cache);
        }
        case 'complement':
            if (selection.excludedPages !== undefined) {
                return !containsPage(selection.excludedPages, page, cache);
            }
            return selection.excludedSelection === undefined ? true : !isPageSelectedWithCache(selection.excludedSelection, page, cache);
    }
}

function countPageSelectionInRange(
    selection: TPageSelection,
    startPage: number,
    endPage: number,
    cache: TSortedPagesCache = new Map(),
): number {
    const start = Math.max(1, startPage);
    const end = Math.min(selection.pageCount, endPage);
    if (start > end) {
        return 0;
    }
    switch (selection.kind) {
        case 'none':
            return 0;
        case 'all':
            return end - start + 1;
        case 'explicit': {
            const pages = getSortedUniquePages(selection.pages, cache);
            return lowerBoundPage(pages, end + 1) - lowerBoundPage(pages, start);
        }
        case 'range': {
            const lo = Math.max(start, selection.startPage);
            const hi = Math.min(end, selection.endPage);
            return lo <= hi ? hi - lo + 1 : 0;
        }
        case 'predicate': {
            const first = selection.predicate === 'even' ? (start % 2 === 0 ? start : start + 1) : start % 2 !== 0 ? start : start + 1;
            return first <= end ? Math.floor((end - first) / 2) + 1 : 0;
        }
        case 'complement': {
            const total = end - start + 1;
            if (selection.excludedPages !== undefined) {
                const excluded = getSortedUniquePages(selection.excludedPages, cache);
                return total - (lowerBoundPage(excluded, end + 1) - lowerBoundPage(excluded, start));
            }
            return selection.excludedSelection === undefined
                ? total
                : total - countPageSelectionInRange(selection.excludedSelection, start, end, cache);
        }
        case 'exceptions': {
            const baseCount = countPageSelectionInRange(selection.base, start, end, cache);
            const included = getSortedUniquePages(selection.includedPages, cache);
            const excluded = getSortedUniquePages(selection.excludedPages, cache);
            let added = 0;
            for (let index = lowerBoundPage(included, start); index < included.length; index += 1) {
                const page = included[index]!;
                if (page > end) {
                    break;
                }
                if (!containsPage(excluded, page, cache) && !isPageSelectedWithCache(selection.base, page, cache)) {
                    added += 1;
                }
            }
            let removed = 0;
            for (let index = lowerBoundPage(excluded, start); index < excluded.length; index += 1) {
                const page = excluded[index]!;
                if (page > end) {
                    break;
                }
                if (isPageSelectedWithCache(selection.base, page, cache)) {
                    removed += 1;
                }
            }
            return baseCount + added - removed;
        }
        case 'mapped': {
            let total = 0;
            const firstIndex = findFirstMappingEndingAtOrAfter(selection.segments, start);
            for (let index = firstIndex; index < selection.segments.length; index += 1) {
                const segment = selection.segments[index]!;
                if (segment.toPageNumber > end) {
                    break;
                }
                const overlapStart = Math.max(start, segment.toPageNumber);
                const overlapEnd = Math.min(end, segment.toPageNumber + segment.count - 1);
                const sourceStart = segment.fromPageNumber + overlapStart - segment.toPageNumber;
                const sourceEnd = segment.fromPageNumber + overlapEnd - segment.toPageNumber;
                total += countPageSelectionInRange(selection.source, sourceStart, sourceEnd, cache);
            }
            return total;
        }
    }
}

export function pageSelectionCount(selection: TPageSelection): number {
    switch (selection.kind) {
        case 'none':
            return 0;
        case 'all':
            return selection.pageCount;
        case 'explicit':
            return selection.pages.length;
        case 'range':
            return selection.endPage - selection.startPage + 1;
        case 'predicate': {
            const first = selection.predicate === 'odd' ? 1 : 2;
            if (first > selection.pageCount) {
                return 0;
            }
            return Math.floor((selection.pageCount - first) / 2) + 1;
        }
        case 'exceptions':
            return countPageSelectionInRange(selection, 1, selection.pageCount);
        case 'mapped':
            return selection.selectedCount;
        case 'complement': {
            const excludedCount =
                selection.excludedPages !== undefined
                    ? selection.excludedPages.length
                    : selection.excludedSelection === undefined
                      ? 0
                      : pageSelectionCount(selection.excludedSelection);
            return selection.pageCount - excludedCount;
        }
    }
}

export function isPageSelected(selection: TPageSelection, page: number): boolean {
    return isPageSelectedWithCache(selection, page);
}

type IPageMappingSegment = IPageSelectionIdentitySegment;

function appendPageMapping(mappings: IPageMappingSegment[], fromPageNumber: number, toPageNumber: number, count: number) {
    if (count <= 0) {
        return;
    }
    const previous = mappings.at(-1);
    if (
        previous &&
        previous.fromPageNumber + previous.count === fromPageNumber &&
        previous.toPageNumber + previous.count === toPageNumber
    ) {
        previous.count += count;
        return;
    }
    mappings.push({
        fromPageNumber,
        toPageNumber,
        count,
    });
}

/**
 * Builds destination-ordered source mappings for one move. The ranges stay
 * compact, so composing a move chain never needs a page-count-sized order.
 */
function createPageMoveMappings(move: TPageMoveOperation): IPageMappingSegment[] {
    const selectedRanges: IPageMoveRangeSegment[] = isPageMoveRanges(move)
        ? move.ranges
        : [
              {
                  startPage: move.startPage,
                  endPage: move.endPage,
              },
          ];
    const selectedCount = selectedRanges.reduce((count, segment) => count + segment.endPage - segment.startPage + 1, 0);
    const restInsertIndex = pageMoveRangesRestInsertIndex({
        pageCount: move.pageCount,
        ranges: selectedRanges,
        insertAt: move.insertAt,
    });
    const mappings: IPageMappingSegment[] = [];
    let nextSourcePage = 1;
    let restIndex = 0;
    let destinationPage = 1;
    let inserted = false as boolean;

    const appendSelected = () => {
        for (const segment of selectedRanges) {
            const count = segment.endPage - segment.startPage + 1;
            appendPageMapping(mappings, segment.startPage, destinationPage, count);
            destinationPage += count;
        }
    };

    const appendRestRange = (startPage: number, endPage: number) => {
        if (startPage > endPage) {
            return;
        }
        const rangeCount = endPage - startPage + 1;
        if (!inserted && restInsertIndex <= restIndex + rangeCount) {
            const beforeCount = restInsertIndex - restIndex;
            appendPageMapping(mappings, startPage, destinationPage, beforeCount);
            destinationPage += beforeCount;
            appendSelected();
            appendPageMapping(mappings, startPage + beforeCount, destinationPage, rangeCount - beforeCount);
            destinationPage += rangeCount - beforeCount;
            inserted = true;
        } else {
            appendPageMapping(mappings, startPage, destinationPage, rangeCount);
            destinationPage += rangeCount;
        }
        restIndex += rangeCount;
    };

    for (const segment of selectedRanges) {
        appendRestRange(nextSourcePage, segment.startPage - 1);
        nextSourcePage = segment.endPage + 1;
    }
    appendRestRange(nextSourcePage, move.pageCount);
    if (!inserted) {
        appendSelected();
    }
    if (destinationPage !== move.pageCount + 1 || selectedCount <= 0) {
        throw new RangeError('Page move mappings must cover the document');
    }
    return mappings;
}

function findFirstMappingEndingAtOrAfter(mappings: readonly IPageMappingSegment[], pageNumber: number) {
    let low = 0;
    let high = mappings.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const segment = mappings[middle]!;
        if (segment.toPageNumber + segment.count - 1 < pageNumber) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    return low;
}

function composePageMoveMappings(
    currentMappings: readonly IPageMappingSegment[],
    nextMappings: readonly IPageMappingSegment[],
): IPageMappingSegment[] {
    const composed: IPageMappingSegment[] = [];
    for (const next of nextMappings) {
        const nextEnd = next.fromPageNumber + next.count - 1;
        const firstIndex = findFirstMappingEndingAtOrAfter(currentMappings, next.fromPageNumber);
        for (let index = firstIndex; index < currentMappings.length; index += 1) {
            const current = currentMappings[index]!;
            const currentEnd = current.toPageNumber + current.count - 1;
            if (current.toPageNumber > nextEnd) {
                break;
            }
            const overlapStart = Math.max(current.toPageNumber, next.fromPageNumber);
            const overlapEnd = Math.min(currentEnd, nextEnd);
            if (overlapStart <= overlapEnd) {
                appendPageMapping(
                    composed,
                    current.fromPageNumber + overlapStart - current.toPageNumber,
                    next.toPageNumber + overlapStart - next.fromPageNumber,
                    overlapEnd - overlapStart + 1,
                );
            }
        }
    }
    return composed;
}

function lowerBoundPage(pages: readonly number[], value: number) {
    let low = 0;
    let high = pages.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const middlePage = pages[middle];
        if (middlePage !== undefined && middlePage < value) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    return low;
}

function* iteratePageSelectionRange(
    selection: TPageSelection,
    startPage: number,
    endPage: number,
    sortedCache: TSortedPagesCache = new Map(),
): Generator<number> {
    const start = Math.max(1, startPage);
    const end = Math.min(selection.pageCount, endPage);
    if (start > end) {
        return;
    }
    switch (selection.kind) {
        case 'none':
            return;
        case 'all':
            for (let page = start; page <= end; page += 1) {
                yield page;
            }
            return;
        case 'explicit': {
            const pages = getSortedUniquePages(selection.pages, sortedCache);
            for (let index = lowerBoundPage(pages, start); index < pages.length; index += 1) {
                const page = pages[index]!;
                if (page > end) {
                    break;
                }
                yield page;
            }
            return;
        }
        case 'range': {
            const rangeStart = Math.max(start, selection.startPage);
            const rangeEnd = Math.min(end, selection.endPage);
            for (let page = rangeStart; page <= rangeEnd; page += 1) {
                yield page;
            }
            return;
        }
        case 'predicate': {
            let page = start;
            if (selection.predicate === 'even' && page % 2 !== 0) {
                page += 1;
            }
            if (selection.predicate === 'odd' && page % 2 === 0) {
                page += 1;
            }
            for (; page <= end; page += 2) {
                yield page;
            }
            return;
        }
        case 'complement': {
            if (selection.excludedPages !== undefined) {
                const excludedPages = getSortedUniquePages(selection.excludedPages, sortedCache);
                let nextPage = start;
                for (let index = lowerBoundPage(excludedPages, start); index < excludedPages.length; index += 1) {
                    const excludedPage = excludedPages[index]!;
                    if (excludedPage > end) {
                        break;
                    }
                    for (let page = nextPage; page < excludedPage; page += 1) {
                        yield page;
                    }
                    nextPage = excludedPage + 1;
                }
                for (let page = nextPage; page <= end; page += 1) {
                    yield page;
                }
                return;
            }
            if (selection.excludedSelection === undefined) {
                for (let page = start; page <= end; page += 1) {
                    yield page;
                }
                return;
            }
            let nextPage = start;
            for (const excludedPage of iteratePageSelectionRange(selection.excludedSelection, start, end, sortedCache)) {
                for (let page = nextPage; page < excludedPage; page += 1) {
                    yield page;
                }
                nextPage = excludedPage + 1;
            }
            for (let page = nextPage; page <= end; page += 1) {
                yield page;
            }
            return;
        }
        case 'exceptions': {
            const included = getSortedUniquePages(selection.includedPages, sortedCache);
            const excluded = getSortedUniquePages(selection.excludedPages, sortedCache);
            let includedIndex = lowerBoundPage(included, start);
            let excludedIndex = lowerBoundPage(excluded, start);
            const isExcluded = (page: number) => {
                while (excludedIndex < excluded.length && excluded[excludedIndex]! < page) {
                    excludedIndex += 1;
                }
                return excluded[excludedIndex] === page;
            };
            for (const page of iteratePageSelectionRange(selection.base, start, end, sortedCache)) {
                while (includedIndex < included.length && included[includedIndex]! < page) {
                    const includedPage = included[includedIndex]!;
                    includedIndex += 1;
                    if (!isExcluded(includedPage)) {
                        yield includedPage;
                    }
                }
                if (!isExcluded(page)) {
                    yield page;
                }
                if (includedIndex < included.length && included[includedIndex] === page) {
                    includedIndex += 1;
                }
            }
            while (includedIndex < included.length && included[includedIndex]! <= end) {
                const includedPage = included[includedIndex]!;
                includedIndex += 1;
                if (!isExcluded(includedPage)) {
                    yield includedPage;
                }
            }
            return;
        }
        case 'mapped': {
            const firstIndex = findFirstMappingEndingAtOrAfter(selection.segments, start);
            for (let index = firstIndex; index < selection.segments.length; index += 1) {
                const segment = selection.segments[index]!;
                if (segment.toPageNumber > end) {
                    break;
                }
                const overlapStart = Math.max(start, segment.toPageNumber);
                const overlapEnd = Math.min(end, segment.toPageNumber + segment.count - 1);
                const sourceStart = segment.fromPageNumber + overlapStart - segment.toPageNumber;
                const sourceEnd = segment.fromPageNumber + overlapEnd - segment.toPageNumber;
                const offset = segment.toPageNumber - segment.fromPageNumber;
                for (const sourcePage of iteratePageSelectionRange(selection.source, sourceStart, sourceEnd, sortedCache)) {
                    yield sourcePage + offset;
                }
            }
            return;
        }
    }
}

/** Iterates selected pages without creating a document-sized array. */
export function* iteratePageSelection(selection: TPageSelection): Generator<number> {
    switch (selection.kind) {
        case 'none':
            return;
        case 'all':
            for (let page = 1; page <= selection.pageCount; page += 1) {
                yield page;
            }
            return;
        case 'explicit':
            yield* selection.pages;
            return;
        case 'range':
            for (let page = selection.startPage; page <= selection.endPage; page += 1) {
                yield page;
            }
            return;
        case 'predicate':
            for (let page = selection.predicate === 'even' ? 2 : 1; page <= selection.pageCount; page += 2) {
                yield page;
            }
            return;
        case 'exceptions':
        case 'mapped':
        case 'complement':
            yield* iteratePageSelectionRange(selection, 1, selection.pageCount);
            return;
    }
}

function* mergePageRangeSources(
    left: Iterable<IPageMoveRangeSegment>,
    right: Iterable<IPageMoveRangeSegment>,
): Generator<IPageMoveRangeSegment> {
    const leftIterator = left[Symbol.iterator]();
    const rightIterator = right[Symbol.iterator]();
    let leftNext = leftIterator.next();
    let rightNext = rightIterator.next();
    let pending: IPageMoveRangeSegment | null = null;

    while (!leftNext.done || !rightNext.done) {
        const next = rightNext.done || (!leftNext.done && leftNext.value.startPage <= rightNext.value.startPage) ? leftNext : rightNext;
        if (next === leftNext) {
            leftNext = leftIterator.next();
        } else {
            rightNext = rightIterator.next();
        }

        if (next.done) {
            continue;
        }
        const segment = next.value;
        if (!pending) {
            pending = {
                startPage: segment.startPage,
                endPage: segment.endPage,
            };
        } else if (segment.startPage <= pending.endPage + 1) {
            pending.endPage = Math.max(pending.endPage, segment.endPage);
        } else {
            yield pending;
            pending = {
                startPage: segment.startPage,
                endPage: segment.endPage,
            };
        }
    }

    if (pending) {
        yield pending;
    }
}

function* subtractPageRangePages(
    ranges: Iterable<IPageMoveRangeSegment>,
    excludedPages: readonly number[],
    initialExcludedIndex = 0,
): Generator<IPageMoveRangeSegment> {
    let excludedIndex = initialExcludedIndex;
    for (const range of ranges) {
        let nextPage = range.startPage;
        for (
            let excludedPage = excludedPages[excludedIndex];
            excludedPage !== undefined && excludedPage < nextPage;
            excludedPage = excludedPages[excludedIndex]
        ) {
            excludedIndex += 1;
        }
        for (
            let excludedPage = excludedPages[excludedIndex];
            excludedPage !== undefined && excludedPage <= range.endPage;
            excludedPage = excludedPages[excludedIndex]
        ) {
            if (nextPage < excludedPage) {
                yield {
                    startPage: nextPage,
                    endPage: excludedPage - 1,
                };
            }
            nextPage = excludedPage + 1;
            excludedIndex += 1;
        }
        if (nextPage <= range.endPage) {
            yield {
                startPage: nextPage,
                endPage: range.endPage,
            };
        }
    }
}

function* iterateExplicitPageSelectionRangesWithin(
    pages: readonly number[],
    start: number,
    end: number,
    excludedPages?: readonly number[],
): Generator<IPageMoveRangeSegment> {
    let excludedIndex = excludedPages ? lowerBoundPage(excludedPages, start) : 0;
    let rangeStart: number | null = null;
    let rangeEnd = start;
    for (let index = lowerBoundPage(pages, start); index < pages.length; index += 1) {
        const page = pages[index]!;
        if (page > end) {
            break;
        }
        if (excludedPages) {
            while (excludedIndex < excludedPages.length && excludedPages[excludedIndex]! < page) {
                excludedIndex += 1;
            }
            if (excludedPages[excludedIndex] === page) {
                continue;
            }
        }
        if (rangeStart === null) {
            rangeStart = page;
        } else if (page !== rangeEnd + 1) {
            yield {
                startPage: rangeStart,
                endPage: rangeEnd,
            };
            rangeStart = page;
        }
        rangeEnd = page;
    }
    if (rangeStart !== null) {
        yield {
            startPage: rangeStart,
            endPage: rangeEnd,
        };
    }
}

function* iterateMappedPageSelectionRangesWithin(
    selection: IMappedPageSelection,
    start: number,
    end: number,
    sortedCache: TSortedPagesCache = new Map(),
): Generator<IPageMoveRangeSegment> {
    let pending: IPageMoveRangeSegment | null = null;
    const firstIndex = findFirstMappingEndingAtOrAfter(selection.segments, start);
    for (let index = firstIndex; index < selection.segments.length; index += 1) {
        const segment = selection.segments[index]!;
        if (segment.toPageNumber > end) {
            break;
        }
        const overlapStart = Math.max(start, segment.toPageNumber);
        const overlapEnd = Math.min(end, segment.toPageNumber + segment.count - 1);
        const sourceStart = segment.fromPageNumber + overlapStart - segment.toPageNumber;
        const sourceEnd = segment.fromPageNumber + overlapEnd - segment.toPageNumber;
        const offset = segment.toPageNumber - segment.fromPageNumber;
        for (const sourceRange of iteratePageSelectionRangesWithin(selection.source, sourceStart, sourceEnd, sortedCache)) {
            const destStart = sourceRange.startPage + offset;
            const destEnd = sourceRange.endPage + offset;
            if (!pending) {
                pending = {
                    startPage: destStart,
                    endPage: destEnd,
                };
            } else if (destStart <= pending.endPage + 1) {
                pending.endPage = Math.max(pending.endPage, destEnd);
            } else {
                yield pending;
                pending = {
                    startPage: destStart,
                    endPage: destEnd,
                };
            }
        }
    }
    if (pending) {
        yield pending;
    }
}

function* iteratePageSelectionRangesWithin(
    selection: TPageSelection,
    startPage: number,
    endPage: number,
    sortedCache: TSortedPagesCache = new Map(),
): Generator<IPageMoveRangeSegment> {
    const start = Math.max(1, startPage);
    const end = Math.min(selection.pageCount, endPage);
    if (start > end) {
        return;
    }
    switch (selection.kind) {
        case 'none':
            return;
        case 'all':
            yield {
                startPage: start,
                endPage: end,
            };
            return;
        case 'explicit': {
            yield* iterateExplicitPageSelectionRangesWithin(getSortedUniquePages(selection.pages, sortedCache), start, end);
            return;
        }
        case 'range':
            if (selection.startPage <= end && selection.endPage >= start) {
                yield {
                    startPage: Math.max(start, selection.startPage),
                    endPage: Math.min(end, selection.endPage),
                };
            }
            return;
        case 'predicate': {
            let page = start;
            if (selection.predicate === 'even' && page % 2 !== 0) {
                page += 1;
            }
            if (selection.predicate === 'odd' && page % 2 === 0) {
                page += 1;
            }
            for (; page <= end; page += 2) {
                yield {
                    startPage: page,
                    endPage: page,
                };
            }
            return;
        }
        case 'complement': {
            const excludedRanges =
                selection.excludedPages === undefined
                    ? selection.excludedSelection === undefined
                        ? []
                        : iteratePageSelectionRangesWithin(selection.excludedSelection, start, end, sortedCache)
                    : iterateExplicitPageSelectionRangesWithin(getSortedUniquePages(selection.excludedPages, sortedCache), start, end);
            let nextPage = start;
            for (const excludedRange of excludedRanges) {
                if (excludedRange.endPage < start) {
                    continue;
                }
                if (excludedRange.startPage > end) {
                    break;
                }
                const excludedStart = Math.max(start, excludedRange.startPage);
                const excludedEnd = Math.min(end, excludedRange.endPage);
                if (nextPage < excludedStart) {
                    yield {
                        startPage: nextPage,
                        endPage: excludedStart - 1,
                    };
                }
                nextPage = excludedEnd + 1;
            }
            if (nextPage <= end) {
                yield {
                    startPage: nextPage,
                    endPage,
                };
            }
            return;
        }
        case 'exceptions': {
            const excludedPages = getSortedUniquePages(selection.excludedPages, sortedCache);
            const includedPages = getSortedUniquePages(selection.includedPages, sortedCache);
            const excludedStartIndex = lowerBoundPage(excludedPages, start);
            yield* mergePageRangeSources(
                subtractPageRangePages(
                    iteratePageSelectionRangesWithin(selection.base, start, end, sortedCache),
                    excludedPages,
                    excludedStartIndex,
                ),
                iterateExplicitPageSelectionRangesWithin(includedPages, start, end, excludedPages),
            );
            return;
        }
        case 'mapped':
            yield* iterateMappedPageSelectionRangesWithin(selection, start, end, sortedCache);
            return;
    }
}

/**
 * Yields selected pages as sorted, contiguous ranges. The iterator keeps
 * select-all, ranges, and complements proportional to their structural
 * descriptions instead of walking every page in the document.
 */
export function* iteratePageSelectionRanges(selection: TPageSelection): Generator<IPageMoveRangeSegment> {
    yield* iteratePageSelectionRangesWithin(selection, 1, selection.pageCount);
}

/**
 * Produces bounded native-operation batches.  The generator itself retains
 * only the current batch, so callers can process select-all on large files.
 */
export function* iteratePageSelectionBatches(selection: TPageSelection, options: IPageSelectionBatchOptions = {}): Generator<number[]> {
    const batchSize = options.batchSize ?? 1_024;
    if (!Number.isSafeInteger(batchSize) || batchSize <= 0) {
        throw new RangeError('Page selection batchSize must be a positive safe integer');
    }
    let batch: number[] = [];
    for (const page of iteratePageSelection(selection)) {
        batch.push(page);
        if (batch.length >= batchSize) {
            yield batch;
            batch = [];
        }
    }
    if (batch.length > 0) {
        yield batch;
    }
}

export function materializePageSelection(selection: TPageSelection, options: IPageSelectionBatchOptions = {}) {
    const pages: number[] = [];
    for (const batch of iteratePageSelectionBatches(selection, options)) {
        pages.push(...batch);
    }
    return pages;
}

export function invertPageSelection(selection: TPageSelection): TPageSelection {
    switch (selection.kind) {
        case 'none':
            return createAllPageSelection(selection.pageCount);
        case 'all':
            return createEmptyPageSelection(selection.pageCount);
        case 'complement':
            if (selection.excludedPages !== undefined) {
                return createExplicitPageSelection(selection.pageCount, selection.excludedPages);
            }
            return selection.excludedSelection ?? createAllPageSelection(selection.pageCount);
        case 'exceptions':
            return createComplementOfPageSelection(selection);
        case 'explicit':
        case 'range':
        case 'predicate':
        case 'mapped':
            return createComplementOfPageSelection(selection);
    }
}

export function togglePageSelection(selection: TPageSelection, page: number): TPageSelection {
    normalizeSelectionPage(page, selection.pageCount);
    if (selection.kind === 'all') {
        return createComplementPageSelection(selection.pageCount, [page]);
    }
    if (selection.kind === 'none') {
        return createExplicitPageSelection(selection.pageCount, [page]);
    }
    if (selection.kind === 'explicit') {
        const next = selection.pages.includes(page)
            ? selection.pages.filter((candidate) => candidate !== page)
            : [...selection.pages, page];
        return createExplicitPageSelection(selection.pageCount, next);
    }
    if (selection.kind === 'complement' && selection.excludedPages !== undefined) {
        const next = selection.excludedPages.includes(page)
            ? selection.excludedPages.filter((candidate) => candidate !== page)
            : [...selection.excludedPages, page];
        return createComplementPageSelection(selection.pageCount, next);
    }
    if (selection.kind === 'exceptions') {
        const included = selection.includedPages.filter((candidate) => candidate !== page);
        const excluded = selection.excludedPages.filter((candidate) => candidate !== page);
        if (isPageSelected(selection, page)) {
            excluded.push(page);
        } else {
            included.push(page);
        }
        return createExceptionPageSelection(selection.base, included, excluded);
    }
    // A range or predicate stays compact when one page is toggled.  The
    // exceptions carry only the changed page and retain the lazy base.
    return isPageSelected(selection, page)
        ? createExceptionPageSelection(selection, [], [page])
        : createExceptionPageSelection(selection, [page], []);
}

function isPageMoveRanges(move: TPageMoveOperation): move is IPageMoveRanges {
    return 'ranges' in move && Array.isArray(move.ranges);
}

function isFullIdentitySegments(segments: readonly IPageSelectionIdentitySegment[], previousPageCount: number, nextPageCount: number) {
    if (previousPageCount !== nextPageCount) {
        return false;
    }
    if (nextPageCount === 0) {
        return segments.length === 0;
    }
    const only = segments[0];
    return (
        segments.length === 1 && only !== undefined && only.fromPageNumber === 1 && only.toPageNumber === 1 && only.count === nextPageCount
    );
}

function normalizeSurvivorSegmentsFromDelta(delta: IPageIdentityDelta, nextPageCount: number): IPageSelectionIdentitySegment[] {
    const previousPageCount = delta.previousPageCount;
    if (previousPageCount <= 0 || nextPageCount <= 0) {
        return [];
    }
    const inverse = invertPageIdentityDelta(delta);
    const rawSegments: IPageSelectionIdentitySegment[] = [];
    for (const range of inverse.ranges ?? []) {
        if (range.kind !== 'retain' && range.kind !== 'move') {
            continue;
        }
        // In `invertPageIdentityDelta(delta).ranges`, `fromPageNumber` is the
        // destination (new) page and `toPageNumber` is the source (old) page.
        const destStart = range.fromPageNumber;
        const sourceStart = range.toPageNumber;
        const count = Math.min(range.count, previousPageCount - sourceStart + 1, nextPageCount - destStart + 1);
        if (sourceStart >= 1 && destStart >= 1 && count > 0) {
            rawSegments.push({
                fromPageNumber: sourceStart,
                toPageNumber: destStart,
                count,
            });
        }
    }
    rawSegments.sort((left, right) => left.toPageNumber - right.toPageNumber);
    const normalized: IPageSelectionIdentitySegment[] = [];
    let lastDestEnd = 0;
    for (const segment of rawSegments) {
        let {fromPageNumber, toPageNumber, count} = segment;
        if (toPageNumber <= lastDestEnd) {
            const trim = lastDestEnd - toPageNumber + 1;
            if (trim >= count) {
                continue;
            }
            fromPageNumber += trim;
            toPageNumber += trim;
            count -= trim;
        }
        appendPageMapping(normalized, fromPageNumber, toPageNumber, count);
        lastDestEnd = toPageNumber + count - 1;
    }
    return normalized;
}

function countMappedSurvivors(
    source: TPageSelection,
    segments: readonly IPageSelectionIdentitySegment[],
    isFullSourceBijection = false,
): number {
    if (isFullSourceBijection) {
        return pageSelectionCount(source);
    }
    const cache: TSortedPagesCache = new Map();
    let total = 0;
    for (const segment of segments) {
        total += countPageSelectionInRange(source, segment.fromPageNumber, segment.fromPageNumber + segment.count - 1, cache);
    }
    return total;
}

function buildMappedPageSelection(
    source: TPageSelection,
    nextSegments: readonly IPageSelectionIdentitySegment[],
    nextPageCount: number,
    isFullSourceBijection = false,
): TPageSelection {
    let base = source;
    let segments: IPageSelectionIdentitySegment[];
    if (source.kind === 'mapped') {
        base = source.source;
        segments = composePageMoveMappings(source.segments, nextSegments);
    } else {
        segments = [...nextSegments];
    }
    if (nextPageCount === 0 || segments.length === 0) {
        return createEmptyPageSelection(nextPageCount);
    }
    if (isFullIdentitySegments(segments, base.pageCount, nextPageCount)) {
        return base;
    }
    const selectedCount = countMappedSurvivors(base, segments, isFullSourceBijection && source.kind !== 'mapped');
    if (selectedCount === 0) {
        return createEmptyPageSelection(nextPageCount);
    }
    if (base.kind === 'all' && selectedCount === nextPageCount) {
        return createAllPageSelection(nextPageCount);
    }
    return {
        kind: 'mapped',
        pageCount: nextPageCount,
        source: base,
        segments,
        selectedCount,
    };
}

export function createMappedPageSelection(source: TPageSelection, move: TPageMoveOperation): TPageSelection {
    if (source.pageCount !== move.pageCount) {
        throw new RangeError('Mapped page selection and move must use the same page count');
    }
    if (isPageMoveOperationNoOp(move) || source.kind === 'none' || source.kind === 'all') {
        return source;
    }
    return buildMappedPageSelection(source, createPageMoveMappings(move), source.pageCount, true);
}

/**
 * Carries a page selection through a structural page-identity delta, keeping
 * only surviving original leaves. Returns `null` when the delta carries no
 * usable next page count, or the original object on a full identity mapping.
 */
export function remapPageSelectionThroughIdentityDelta(
    selection: TPageSelection,
    delta: IPageIdentityDelta,
    fallbackNextPageCount?: number,
): TPageSelection | null {
    const nextPageCount = getPageIdentityDeltaNextPageCount(delta) ?? fallbackNextPageCount;
    if (nextPageCount === undefined || !Number.isSafeInteger(nextPageCount) || nextPageCount < 0) {
        return null;
    }
    if (selection.pageCount !== delta.previousPageCount) {
        return createEmptyPageSelection(nextPageCount);
    }
    const segments = normalizeSurvivorSegmentsFromDelta(delta, nextPageCount);
    if (isFullIdentitySegments(segments, delta.previousPageCount, nextPageCount)) {
        return selection;
    }
    if (selection.kind === 'none' || nextPageCount === 0 || segments.length === 0) {
        return createEmptyPageSelection(nextPageCount);
    }
    if (selection.kind === 'explicit') {
        if (selection.pages.length === 0) {
            return createEmptyPageSelection(nextPageCount);
        }
        const mapPage = createPageIdentityDeltaPageMapper(delta);
        const mappedPages: number[] = [];
        for (const page of selection.pages) {
            const mapped = mapPage(requirePageNumber(page));
            if (mapped !== null && mapped <= nextPageCount) {
                mappedPages.push(mapped);
            }
        }
        return mappedPages.length === 0 ? createEmptyPageSelection(nextPageCount) : createExplicitPageSelection(nextPageCount, mappedPages);
    }
    return buildMappedPageSelection(selection, segments, nextPageCount);
}

function findLastSelectedPageInRange(
    selection: TPageSelection,
    startPage: number,
    endPage: number,
    cache: TSortedPagesCache = new Map(),
): number | null {
    const start = Math.max(1, startPage);
    const end = Math.min(selection.pageCount, endPage);
    if (start > end) {
        return null;
    }
    switch (selection.kind) {
        case 'none':
            return null;
        case 'all':
            return end;
        case 'range':
            return selection.startPage <= end && selection.endPage >= start ? Math.min(end, selection.endPage) : null;
        case 'predicate': {
            const candidate = selection.predicate === 'even' ? (end % 2 === 0 ? end : end - 1) : end % 2 !== 0 ? end : end - 1;
            return candidate >= start ? candidate : null;
        }
        case 'explicit': {
            const pages = getSortedUniquePages(selection.pages, cache);
            const index = lowerBoundPage(pages, end + 1) - 1;
            const candidate = pages[index];
            return candidate !== undefined && candidate >= start ? candidate : null;
        }
        case 'complement': {
            if (selection.excludedPages !== undefined) {
                const excluded = getSortedUniquePages(selection.excludedPages, cache);
                let index = lowerBoundPage(excluded, end + 1) - 1;
                let candidate = end;
                while (index >= 0 && excluded[index] === candidate && candidate >= start) {
                    candidate -= 1;
                    index -= 1;
                }
                return candidate >= start ? candidate : null;
            }
            return selection.excludedSelection === undefined
                ? end
                : findLastUnselectedPageInRange(selection.excludedSelection, start, end, cache);
        }
        case 'exceptions': {
            const included = getSortedUniquePages(selection.includedPages, cache);
            const excluded = getSortedUniquePages(selection.excludedPages, cache);
            let lastIncluded: number | null = null;
            for (let index = lowerBoundPage(included, end + 1) - 1; index >= 0; index -= 1) {
                const page = included[index]!;
                if (page < start) {
                    break;
                }
                if (!containsPage(excluded, page, cache)) {
                    lastIncluded = page;
                    break;
                }
            }
            const minCursor = lastIncluded !== null ? lastIncluded + 1 : start;
            let cursor = end;
            while (cursor >= minCursor) {
                const baseCandidate = findLastSelectedPageInRange(selection.base, minCursor, cursor, cache);
                if (baseCandidate === null) {
                    break;
                }
                if (!containsPage(excluded, baseCandidate, cache)) {
                    return baseCandidate;
                }
                cursor = baseCandidate - 1;
            }
            return lastIncluded;
        }
        case 'mapped': {
            const startIndex = Math.min(findFirstMappingEndingAtOrAfter(selection.segments, end), selection.segments.length - 1);
            for (let index = startIndex; index >= 0; index -= 1) {
                const segment = selection.segments[index]!;
                const segEnd = segment.toPageNumber + segment.count - 1;
                if (segEnd < start) {
                    break;
                }
                if (segment.toPageNumber > end) {
                    continue;
                }
                const overlapStart = Math.max(start, segment.toPageNumber);
                const overlapEnd = Math.min(end, segEnd);
                const sourceStart = segment.fromPageNumber + overlapStart - segment.toPageNumber;
                const sourceEnd = segment.fromPageNumber + overlapEnd - segment.toPageNumber;
                const found = findLastSelectedPageInRange(selection.source, sourceStart, sourceEnd, cache);
                if (found !== null) {
                    return found + segment.toPageNumber - segment.fromPageNumber;
                }
            }
            return null;
        }
    }
}

function findLastUnselectedPageInRange(
    selection: TPageSelection,
    startPage: number,
    endPage: number,
    cache: TSortedPagesCache = new Map(),
): number | null {
    const start = Math.max(1, startPage);
    const end = Math.min(selection.pageCount, endPage);
    if (start > end) {
        return null;
    }
    switch (selection.kind) {
        case 'none':
            return end;
        case 'all':
            return null;
        case 'range':
            if (end > selection.endPage || end < selection.startPage) {
                return end;
            }
            return selection.startPage - 1 >= start ? selection.startPage - 1 : null;
        case 'predicate': {
            const candidate = selection.predicate === 'even' ? (end % 2 !== 0 ? end : end - 1) : end % 2 === 0 ? end : end - 1;
            return candidate >= start ? candidate : null;
        }
        case 'explicit': {
            const pages = getSortedUniquePages(selection.pages, cache);
            let index = lowerBoundPage(pages, end + 1) - 1;
            let candidate = end;
            while (index >= 0 && pages[index] === candidate && candidate >= start) {
                candidate -= 1;
                index -= 1;
            }
            return candidate >= start ? candidate : null;
        }
        case 'complement': {
            if (selection.excludedPages !== undefined) {
                const excluded = getSortedUniquePages(selection.excludedPages, cache);
                const index = lowerBoundPage(excluded, end + 1) - 1;
                const candidate = excluded[index];
                return candidate !== undefined && candidate >= start ? candidate : null;
            }
            return selection.excludedSelection === undefined
                ? null
                : findLastSelectedPageInRange(selection.excludedSelection, start, end, cache);
        }
        case 'exceptions': {
            const included = getSortedUniquePages(selection.includedPages, cache);
            const excluded = getSortedUniquePages(selection.excludedPages, cache);
            const excludedIndex = lowerBoundPage(excluded, end + 1) - 1;
            const lastExcluded = excludedIndex >= 0 && excluded[excludedIndex]! >= start ? excluded[excludedIndex]! : null;
            const minCursor = lastExcluded !== null ? lastExcluded + 1 : start;
            let cursor = end;
            while (cursor >= minCursor) {
                const baseCandidate = findLastUnselectedPageInRange(selection.base, minCursor, cursor, cache);
                if (baseCandidate === null) {
                    break;
                }
                if (!containsPage(included, baseCandidate, cache)) {
                    return baseCandidate;
                }
                cursor = baseCandidate - 1;
            }
            return lastExcluded;
        }
        case 'mapped': {
            let cursor = end;
            const startIndex = Math.min(findFirstMappingEndingAtOrAfter(selection.segments, end), selection.segments.length - 1);
            for (let index = startIndex; index >= 0 && cursor >= start; index -= 1) {
                const segment = selection.segments[index]!;
                const segEnd = segment.toPageNumber + segment.count - 1;
                if (segEnd < start) {
                    break;
                }
                if (segment.toPageNumber > cursor) {
                    continue;
                }
                if (cursor > segEnd) {
                    return cursor;
                }
                const overlapStart = Math.max(start, segment.toPageNumber);
                const overlapEnd = Math.min(cursor, segEnd);
                const sourceStart = segment.fromPageNumber + overlapStart - segment.toPageNumber;
                const sourceEnd = segment.fromPageNumber + overlapEnd - segment.toPageNumber;
                const found = findLastUnselectedPageInRange(selection.source, sourceStart, sourceEnd, cache);
                if (found !== null) {
                    return found + segment.toPageNumber - segment.fromPageNumber;
                }
                cursor = segment.toPageNumber - 1;
            }
            return cursor >= start ? cursor : null;
        }
    }
}

/**
 * Returns the first and last selected page numbers without expanding a large
 * lazy selection into a page array.
 */
export function getPageSelectionEndpoints(selection: TPageSelection): {first: number; last: number} | null {
    if (pageSelectionCount(selection) === 0 || selection.pageCount <= 0) {
        return null;
    }
    const cache: TSortedPagesCache = new Map();
    const firstRange = iteratePageSelectionRangesWithin(selection, 1, selection.pageCount, cache).next().value;
    if (!firstRange) {
        return null;
    }
    const last = findLastSelectedPageInRange(selection, firstRange.startPage, selection.pageCount, cache);
    return last === null ? null : {first: firstRange.startPage, last};
}
export function pageMoveRangeLength(move: IPageMoveRange) {
    return move.endPage - move.startPage + 1;
}

/** Maps an original zero-based insertion slot into the remaining-page list. */
export function pageMoveRestInsertIndex(move: IPageMoveRange) {
    const length = pageMoveRangeLength(move);
    if (move.insertAt < move.startPage - 1) {
        return move.insertAt;
    }
    if (move.insertAt > move.endPage) {
        return move.insertAt - length;
    }
    return move.startPage - 1;
}

export function isPageMoveNoOp(move: IPageMoveRange) {
    return move.insertAt >= move.startPage - 1 && move.insertAt <= move.endPage;
}

export function pageMoveRangesSelectedPageCount(move: IPageMoveRanges) {
    return move.ranges.reduce((count, segment) => count + segment.endPage - segment.startPage + 1, 0);
}

/** Maps an original insertion slot into the remaining-page list. */
export function pageMoveRangesRestInsertIndex(move: IPageMoveRanges) {
    let selectedThroughInsert = 0;
    for (const segment of move.ranges) {
        if (segment.startPage > move.insertAt) {
            break;
        }
        selectedThroughInsert += Math.min(segment.endPage, move.insertAt) - segment.startPage + 1;
    }
    return move.insertAt - selectedThroughInsert;
}

export function isPageMoveRangesNoOp(move: IPageMoveRanges) {
    const [range] = move.ranges;
    return (
        range !== undefined &&
        move.ranges.length === 1 &&
        isPageMoveNoOp({
            pageCount: move.pageCount,
            startPage: range.startPage,
            endPage: range.endPage,
            insertAt: move.insertAt,
        })
    );
}

export function isPageMoveOperationNoOp(move: TPageMoveOperation) {
    return isPageMoveRanges(move) ? isPageMoveRangesNoOp(move) : isPageMoveNoOp(move);
}

function selectedPageAtOffset(offset: number, move: IPageMoveRanges) {
    let remaining = offset;
    for (const segment of move.ranges) {
        const count = segment.endPage - segment.startPage + 1;
        if (remaining < count) {
            return segment.startPage + remaining;
        }
        remaining -= count;
    }
    return null;
}

function restPageAtIndex(restIndex: number, move: IPageMoveRanges) {
    let remaining = restIndex;
    let nextPage = 1;
    for (const segment of move.ranges) {
        const gapCount = segment.startPage - nextPage;
        if (remaining < gapCount) {
            return nextPage + remaining;
        }
        remaining -= gapCount;
        nextPage = segment.endPage + 1;
    }
    return nextPage + remaining <= move.pageCount ? nextPage + remaining : null;
}

/**
 * Resolves the move once so each page maps by binary search; rescanning the
 * ranges per page made mapping a fragmented selection quadratic.
 */
function createPageNumberAfterPageMoveRanges(move: IPageMoveRanges) {
    const restInsertIndex = pageMoveRangesRestInsertIndex(move);
    const selectedCount = pageMoveRangesSelectedPageCount(move);
    const segmentEnds = move.ranges.map((segment) => segment.endPage);
    const selectedBeforeSegment: number[] = [];
    move.ranges.reduce((count, segment) => {
        selectedBeforeSegment.push(count);
        return count + segment.endPage - segment.startPage + 1;
    }, 0);
    return (page: number) => {
        normalizeSelectionPage(page, move.pageCount);
        const index = lowerBoundPage(segmentEnds, page);
        const segment = move.ranges[index];
        const selectedBefore = selectedBeforeSegment[index] ?? selectedCount;
        if (segment && segment.startPage <= page) {
            return restInsertIndex + selectedBefore + page - segment.startPage + 1;
        }
        const restIndex = page - 1 - selectedBefore;
        return restIndex < restInsertIndex ? restIndex + 1 : restIndex + selectedCount + 1;
    };
}

function mapPageNumberBeforePageMoveRanges(page: number, move: IPageMoveRanges) {
    const restInsertIndex = pageMoveRangesRestInsertIndex(move);
    const selectedCount = pageMoveRangesSelectedPageCount(move);
    const destinationStart = restInsertIndex + 1;
    if (page >= destinationStart && page < destinationStart + selectedCount) {
        return selectedPageAtOffset(page - destinationStart, move);
    }
    const restIndex = page < destinationStart ? page - 1 : page - selectedCount - 1;
    return restPageAtIndex(restIndex, move);
}

/** Maps original pages after `move`; create it once to map many pages. */
export function createPageNumberAfterPageMove(move: TPageMoveOperation): (page: number) => number {
    return isPageMoveRanges(move) ? createPageNumberAfterPageMoveRanges(move) : (page) => mapPageNumberAfterPageMove(page, move);
}

export function mapPageNumberAfterPageMove(page: number, move: TPageMoveOperation): number {
    if (isPageMoveRanges(move)) {
        return createPageNumberAfterPageMoveRanges(move)(page);
    }
    normalizeSelectionPage(page, move.pageCount);
    if (isPageMoveNoOp(move)) {
        return page;
    }
    const length = pageMoveRangeLength(move);
    const restInsertIndex = pageMoveRestInsertIndex(move);
    if (page >= move.startPage && page <= move.endPage) {
        return restInsertIndex + page - move.startPage + 1;
    }
    const restIndex = page < move.startPage ? page - 1 : move.startPage - 1 + page - move.endPage - 1;
    return restIndex < restInsertIndex ? restIndex + 1 : restIndex + length + 1;
}

/** Maps a destination page back to its original page after a move. */
export function mapPageNumberBeforePageMove(page: number, move: TPageMoveOperation) {
    if (isPageMoveRanges(move)) {
        normalizeSelectionPage(page, move.pageCount);
        return mapPageNumberBeforePageMoveRanges(page, move);
    }
    normalizeSelectionPage(page, move.pageCount);
    if (isPageMoveNoOp(move)) {
        return page;
    }
    const length = pageMoveRangeLength(move);
    const restInsertIndex = pageMoveRestInsertIndex(move);
    const destinationStart = restInsertIndex + 1;
    if (page >= destinationStart && page < destinationStart + length) {
        return move.startPage + page - destinationStart;
    }
    const restIndex = page < destinationStart ? page - 1 : page - length - 1;
    return restIndex < move.startPage - 1 ? restIndex + 1 : restIndex + length + 1;
}

/** Builds a full permutation for small/browser-only implementations. */
export function buildPageMoveOrder(move: IPageMoveRange) {
    const order: number[] = [];
    const restInsertIndex = pageMoveRestInsertIndex(move);
    let restIndex = 0;
    for (let page = 1; page <= move.pageCount; page += 1) {
        if (page >= move.startPage && page <= move.endPage) {
            continue;
        }
        if (restIndex === restInsertIndex) {
            for (let movedPage = move.startPage; movedPage <= move.endPage; movedPage += 1) {
                order.push(movedPage);
            }
        }
        order.push(page);
        restIndex += 1;
    }
    if (restIndex === restInsertIndex) {
        for (let movedPage = move.startPage; movedPage <= move.endPage; movedPage += 1) {
            order.push(movedPage);
        }
    }
    return order;
}

/** Builds a full permutation for the bounded browser fallback. */
export function buildPageMoveRangesOrder(move: IPageMoveRanges) {
    const selectedPages: number[] = [];
    const restPages: number[] = [];
    let segmentIndex = 0;
    for (let page = 1; page <= move.pageCount; page += 1) {
        const segment = move.ranges[segmentIndex];
        if (segment && page >= segment.startPage && page <= segment.endPage) {
            selectedPages.push(page);
            if (page === segment.endPage) {
                segmentIndex += 1;
            }
        } else {
            restPages.push(page);
        }
    }
    const restInsertIndex = pageMoveRangesRestInsertIndex(move);
    return [...restPages.slice(0, restInsertIndex), ...selectedPages, ...restPages.slice(restInsertIndex)];
}
