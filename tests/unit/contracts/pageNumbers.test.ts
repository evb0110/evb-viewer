import { describe, expect, it } from 'vitest';
import fc from 'fast-check';
import {
    buildPageMoveOrder,
    clampPageNumber,
    createAllPageSelection,
    createComplementOfPageSelection,
    createComplementPageSelection,
    createEmptyPageSelection,
    createExceptionPageSelection,
    createExplicitPageSelection,
    createMappedPageSelection,
    createPageMoveRange,
    createPageMoveRanges,
    createPredicatePageSelection,
    createRangePageSelection,
    getPageSelectionEndpoints,
    invertPageSelection,
    isPageMoveNoOp,
    isPageSelected,
    iteratePageSelection,
    iteratePageSelectionBatches,
    iteratePageSelectionRanges,
    mapPageNumberAfterPageMove,
    mapPageNumberBeforePageMove,
    pageMoveRangesSelectedPageCount,
    pageSelectionCount,
    parsePageIndex,
    parsePageNumber,
    remapPageSelectionThroughIdentityDelta,
    type TPageSelection,
} from '@pdf-core/pdfPageSelection';
import { clampPageRange } from '@contracts/pageNumbers';
import { invertPageIdentityDelta, type IPageIdentityDelta, type TPageIdentityRangeOperation } from '@contracts/electronApiPageOps';

describe('page number contracts', () => {
    it.each([[-1], [Number.NaN]])('rejects invalid page index %s', (value) => {
        expect(parsePageIndex(value)).toBeNull();
    });

    it('rejects page indexes at or beyond pageCount', () => {
        expect(parsePageIndex(3, 3)).toBeNull();
        expect(parsePageIndex(4, 3)).toBeNull();
    });

    it.each([[0], [Number.NaN]])('rejects invalid page number %s', (value) => {
        expect(parsePageNumber(value)).toBeNull();
    });

    it('clamps a viewport reading instead of rejecting it', () => {
        expect(clampPageNumber(7, 0)).toBe(7);
        expect(clampPageNumber(7, 3)).toBe(3);
        expect(clampPageNumber(0)).toBe(1);
        expect(clampPageNumber(-4, 10)).toBe(1);
        expect(clampPageNumber(2.8, 10)).toBe(2);
        expect(clampPageNumber(Number.NaN)).toBe(1);
        expect(clampPageNumber(Number.POSITIVE_INFINITY, 12)).toBe(12);
        expect(clampPageNumber(Number.NEGATIVE_INFINITY, 12)).toBe(1);
        expect(clampPageNumber(Number.MAX_SAFE_INTEGER * 2)).toBe(Number.MAX_SAFE_INTEGER);
    });

    it('clamps both ends of a viewport range and never lets the end come first', () => {
        expect(
            clampPageRange(
                {
                    start: 297,
                    end: 298,
                },
                150,
            ),
        ).toEqual({
            start: 150,
            end: 150,
        });
        expect(
            clampPageRange(
                {
                    start: 2.8,
                    end: 4.2,
                },
                10,
            ),
        ).toEqual({
            start: 2,
            end: 4,
        });
        expect(
            clampPageRange(
                {
                    start: 5,
                    end: 3,
                },
                10,
            ),
        ).toEqual({
            start: 5,
            end: 5,
        });
        expect(
            clampPageRange({
                start: Number.NaN,
                end: 0,
            }),
        ).toEqual({
            start: 1,
            end: 1,
        });
    });

    it('keeps million-page complements and predicates scalar until a batch is read', () => {
        const pageCount = 1_000_000;
        const all = createAllPageSelection(pageCount);
        const inverted = createComplementOfPageSelection(createRangePageSelection(pageCount, 10, 20));
        const even = createPredicatePageSelection(pageCount, 'even');

        expect(pageSelectionCount(all)).toBe(pageCount);
        expect(pageSelectionCount(inverted)).toBe(pageCount - 11);
        expect(pageSelectionCount(even)).toBe(500_000);
        expect(isPageSelected(inverted, 9)).toBe(true);
        expect(isPageSelected(inverted, 10)).toBe(false);
        expect([...iteratePageSelectionBatches(all, { batchSize: 3 })].slice(0, 2)).toEqual([
            [1, 2, 3],
            [4, 5, 6],
        ]);
        expect([...iteratePageSelectionRanges(all)]).toEqual([
            {
                startPage: 1,
                endPage: pageCount,
            },
        ]);
        expect([...iteratePageSelectionRanges(inverted)]).toEqual([
            {
                startPage: 1,
                endPage: 9,
            },
            {
                startPage: 21,
                endPage: pageCount,
            },
        ]);
    });

    it('inverts an explicit selection without losing its compact representation', () => {
        const selection = createExplicitPageSelection(8, [2, 4, 4]);
        const inverted = invertPageSelection(selection);

        expect(inverted).toEqual({
            kind: 'complement',
            pageCount: 8,
            excludedPages: [2, 4],
        });
        expect(pageSelectionCount(inverted)).toBe(6);
    });

    it.each([
        [1, 1, 4, [2, 3, 4, 1]],
        [2, 2, 4, [1, 3, 4, 2]],
    ])('maps a contiguous move %s-%s into the expected order', (start, end, insertAt, expected) => {
        const move = createPageMoveRange(4, start, end, insertAt);
        expect(buildPageMoveOrder(move)).toEqual(expected);
        expect(isPageMoveNoOp(move)).toBe(false);
    });

    it('keeps a move inside its source range as a no-op', () => {
        const move = createPageMoveRange(100, 20, 30, 25);
        expect(isPageMoveNoOp(move)).toBe(true);
        expect(mapPageNumberAfterPageMove(25, move)).toBe(25);
    });

    it('maps non-contiguous moves without requiring a document-sized permutation', () => {
        const move = createPageMoveRanges(
            1_000_000,
            [
                {
                    startPage: 900_000,
                    endPage: 900_000,
                },
                {
                    startPage: 900_002,
                    endPage: 900_002,
                },
            ],
            0,
        );

        expect(pageMoveRangesSelectedPageCount(move)).toBe(2);
        expect(move.ranges).toEqual([
            {
                startPage: 900_000,
                endPage: 900_000,
            },
            {
                startPage: 900_002,
                endPage: 900_002,
            },
        ]);
        expect(mapPageNumberAfterPageMove(900_000, move)).toBe(1);
        expect(mapPageNumberAfterPageMove(900_002, move)).toBe(2);
        expect(mapPageNumberBeforePageMove(1, move)).toBe(900_000);
        expect(mapPageNumberBeforePageMove(2, move)).toBe(900_002);
    });

    it('maps lazy selections through repeated moves without flattening them', () => {
        const source = createPredicatePageSelection(1_000_000, 'odd');
        const firstMove = createPageMoveRange(1_000_000, 2, 2, 1_000_000);
        const secondMove = createPageMoveRange(1_000_000, 10, 20, 0);
        const mapped = createMappedPageSelection(createMappedPageSelection(source, firstMove), secondMove);

        expect(mapped).toMatchObject({
            kind: 'mapped',
            pageCount: 1_000_000,
            source,
            selectedCount: 500_000,
        });
        expect(mapped.kind === 'mapped' ? mapped.segments.length : 0).toBeLessThanOrEqual(8);
        expect(mapPageNumberBeforePageMove(1_000_000, firstMove)).toBe(2);
        expect(isPageSelected(mapped, 999_999)).toBe(false);
        expect(pageSelectionCount(mapped)).toBe(pageSelectionCount(source));
    });

    it('preserves exact outputs for exceptions, complements, and chained multi-range moves', () => {
        const base = createRangePageSelection(12, 2, 10);
        // Includes 1 (outside base), 5 (already in base), 6 (also excluded -> stays excluded), 12 (outside base).
        const exceptions = createExceptionPageSelection(base, [1, 5, 6, 12], [3, 6, 9]);
        const expectedExceptionPages = [1, 2, 4, 5, 7, 8, 10, 12];
        expect([...iteratePageSelection(exceptions)]).toEqual(expectedExceptionPages);
        expect([...iteratePageSelectionRanges(exceptions)]).toEqual([
            {
                startPage: 1,
                endPage: 2,
            },
            {
                startPage: 4,
                endPage: 5,
            },
            {
                startPage: 7,
                endPage: 8,
            },
            {
                startPage: 10,
                endPage: 10,
            },
            {
                startPage: 12,
                endPage: 12,
            },
        ]);
        for (let page = 1; page <= 12; page += 1) {
            expect(isPageSelected(exceptions, page)).toBe(expectedExceptionPages.includes(page));
        }

        const move1 = createPageMoveRanges(
            12,
            [
                {
                    startPage: 2,
                    endPage: 3,
                },
                {
                    startPage: 8,
                    endPage: 9,
                },
            ],
            12,
        );
        const move2 = createPageMoveRanges(
            12,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
                {
                    startPage: 5,
                    endPage: 6,
                },
            ],
            0,
        );
        const mappedComplement = createMappedPageSelection(
            createMappedPageSelection(createComplementPageSelection(12, [2, 4, 7, 11]), move1),
            move2,
        );
        const mappedPages = [...iteratePageSelection(mappedComplement)];
        const mappedFromRanges = [...iteratePageSelectionRanges(mappedComplement)].flatMap((segment) => {
            const pages: number[] = [];
            for (let page = segment.startPage; page <= segment.endPage; page += 1) {
                pages.push(page);
            }
            return pages;
        });
        expect(mappedPages).toEqual(mappedFromRanges);
        for (let page = 1; page <= 12; page += 1) {
            expect(isPageSelected(mappedComplement, page)).toBe(mappedPages.includes(page));
        }
    });

    it('normalizes raw unsorted complement exclusions without duplicating or leaking excluded pages', () => {
        const rawComplement = {
            kind: 'complement' as const,
            pageCount: 5,
            excludedPages: [4, 2],
        };

        expect([...iteratePageSelection(rawComplement)]).toEqual([1, 3, 5]);
        expect([...iteratePageSelectionRanges(rawComplement)]).toEqual([
            {
                startPage: 1,
                endPage: 1,
            },
            {
                startPage: 3,
                endPage: 3,
            },
            {
                startPage: 5,
                endPage: 5,
            },
        ]);
        expect(isPageSelected(rawComplement, 1)).toBe(true);
        expect(isPageSelected(rawComplement, 2)).toBe(false);
        expect(isPageSelected(rawComplement, 3)).toBe(true);
        expect(isPageSelected(rawComplement, 4)).toBe(false);
        expect(isPageSelected(rawComplement, 5)).toBe(true);

        // Mutating the public excludedPages array in place must not observe stale cached results.
        rawComplement.excludedPages[0] = 1;
        expect([...iteratePageSelection(rawComplement)]).toEqual([3, 4, 5]);
        expect([...iteratePageSelectionRanges(rawComplement)]).toEqual([
            {
                startPage: 3,
                endPage: 5,
            },
        ]);
        expect(isPageSelected(rawComplement, 1)).toBe(false);
        expect(isPageSelected(rawComplement, 2)).toBe(false);
        expect(isPageSelected(rawComplement, 3)).toBe(true);
        expect(isPageSelected(rawComplement, 4)).toBe(true);
        expect(isPageSelected(rawComplement, 5)).toBe(true);
    });

    it('matches a dense page-identity oracle across moves and inline/compact identity deltas', () => {
        const MAX_PAGES = 16;

        function expandRanges(selection: TPageSelection) {
            return [...iteratePageSelectionRanges(selection)].flatMap((segment) => {
                const pages: number[] = [];
                for (let page = segment.startPage; page <= segment.endPage; page += 1) {
                    pages.push(page);
                }
                return pages;
            });
        }

        function assertMatchesOracle(selection: TPageSelection, identities: readonly number[], selectedIds: ReadonlySet<number>) {
            const expected: number[] = [];
            const expectedSet = new Set<number>();
            for (let index = 0; index < identities.length; index += 1) {
                if (selectedIds.has(identities[index]!)) {
                    const page = index + 1;
                    expected.push(page);
                    expectedSet.add(page);
                }
            }
            if (selection.pageCount !== identities.length) {
                expect(selection.pageCount).toBe(identities.length);
            }
            if (pageSelectionCount(selection) !== expected.length) {
                expect(pageSelectionCount(selection)).toBe(expected.length);
            }
            const iterated = [...iteratePageSelection(selection)];
            if (iterated.length !== expected.length || iterated.some((page, i) => page !== expected[i])) {
                expect(iterated).toEqual(expected);
            }
            const batched = [...iteratePageSelectionBatches(selection, { batchSize: 3 })].flat();
            if (batched.length !== expected.length || batched.some((page, i) => page !== expected[i])) {
                expect(batched).toEqual(expected);
            }
            const ranged = expandRanges(selection);
            if (ranged.length !== expected.length || ranged.some((page, i) => page !== expected[i])) {
                expect(ranged).toEqual(expected);
            }
            for (let page = 1; page <= identities.length; page += 1) {
                const actual = isPageSelected(selection, page);
                const want = expectedSet.has(page);
                if (actual !== want) {
                    expect(actual).toBe(want);
                }
            }
            const endpoints = getPageSelectionEndpoints(selection);
            const expectedEndpoints = expected.length === 0 ? null : { first: expected[0]!, last: expected.at(-1)! };
            if (
                (endpoints === null) !== (expectedEndpoints === null) ||
                (endpoints !== null &&
                    expectedEndpoints !== null &&
                    (endpoints.first !== expectedEndpoints.first || endpoints.last !== expectedEndpoints.last))
            ) {
                expect(endpoints).toEqual(expectedEndpoints);
            }
        }

        function buildCompactDelta(previousPageCount: number, nextOrder: readonly (number | null)[], seedTag: string): IPageIdentityDelta {
            const ranges: TPageIdentityRangeOperation[] = [];
            const survivingSources = new Set<number>();
            for (const source of nextOrder) {
                if (source !== null) {
                    survivingSources.add(source);
                }
            }
            // Emit delete runs for removed source pages.
            let source = 1;
            while (source <= previousPageCount) {
                if (survivingSources.has(source)) {
                    source += 1;
                    continue;
                }
                const start = source;
                while (source <= previousPageCount && !survivingSources.has(source)) {
                    source += 1;
                }
                ranges.push({ kind: 'delete', fromPageNumber: start, count: source - start });
            }
            // Emit retain/move/insert runs over nextOrder.
            let destIndex = 0;
            while (destIndex < nextOrder.length) {
                const origin = nextOrder[destIndex]!;
                if (origin === null) {
                    const start = destIndex;
                    while (destIndex < nextOrder.length && nextOrder[destIndex] === null) {
                        destIndex += 1;
                    }
                    ranges.push({
                        kind: 'insert',
                        toPageNumber: start + 1,
                        count: destIndex - start,
                        identitySeed: `${seedTag}-${String(start)}`,
                    });
                    continue;
                }
                const kind = origin === destIndex + 1 ? 'retain' : 'move';
                const startDest = destIndex;
                let count = 1;
                while (
                    destIndex + count < nextOrder.length &&
                    nextOrder[destIndex + count] === origin + count &&
                    (nextOrder[destIndex + count] === destIndex + count + 1 ? 'retain' : 'move') === kind
                ) {
                    count += 1;
                }
                ranges.push({
                    kind,
                    fromPageNumber: origin,
                    toPageNumber: startDest + 1,
                    count,
                });
                destIndex += count;
            }
            return {
                previousPageCount,
                nextPageCount: nextOrder.length,
                ranges,
            };
        }

        function buildInlineDelta(previousPageCount: number, nextOrder: readonly (number | null)[], seedTag: string): IPageIdentityDelta {
            return {
                previousPageCount,
                pages: nextOrder.map((origin, index) =>
                    origin === null ? { insertedId: `${seedTag}-${String(index)}` } : { fromPageNumber: origin },
                ),
            };
        }

        function buildSelection(
            pageCount: number,
            kind: 'none' | 'all' | 'explicit' | 'range' | 'even' | 'odd' | 'complement-pages' | 'complement-range' | 'exceptions',
            mask: number,
            a: number,
            b: number,
            incMask: number,
            excMask: number,
        ): TPageSelection {
            const pagesFromMask = (bits: number) => {
                const pages: number[] = [];
                for (let page = 1; page <= pageCount; page += 1) {
                    if (((bits >>> (page - 1)) & 1) === 1) {
                        pages.push(page);
                    }
                }
                return pages;
            };
            const lo = Math.min((a % pageCount) + 1, (b % pageCount) + 1);
            const hi = Math.max((a % pageCount) + 1, (b % pageCount) + 1);
            switch (kind) {
                case 'none':
                    return createEmptyPageSelection(pageCount);
                case 'all':
                    return createAllPageSelection(pageCount);
                case 'explicit':
                    return createExplicitPageSelection(pageCount, pagesFromMask(mask));
                case 'range':
                    return createRangePageSelection(pageCount, lo, hi);
                case 'even':
                    return createPredicatePageSelection(pageCount, 'even');
                case 'odd':
                    return createPredicatePageSelection(pageCount, 'odd');
                case 'complement-pages':
                    return createComplementPageSelection(pageCount, pagesFromMask(mask));
                case 'complement-range':
                    return createComplementOfPageSelection(createRangePageSelection(pageCount, lo, hi));
                case 'exceptions':
                    return createExceptionPageSelection(
                        createRangePageSelection(pageCount, lo, hi),
                        pagesFromMask(incMask),
                        pagesFromMask(excMask),
                    );
            }
        }

        const selectionKindArb = fc.constantFrom<
            'none' | 'all' | 'explicit' | 'range' | 'even' | 'odd' | 'complement-pages' | 'complement-range' | 'exceptions'
        >('none', 'all', 'explicit', 'range', 'even', 'odd', 'complement-pages', 'complement-range', 'exceptions');

        const eventArb = fc.oneof(
            fc.record({
                kind: fc.constant('move-range' as const),
                a: fc.integer({ min: 0, max: 63 }),
                b: fc.integer({ min: 0, max: 63 }),
                insertAt: fc.integer({ min: 0, max: 64 }),
            }),
            fc.record({
                kind: fc.constant('move-ranges' as const),
                mask: fc.integer({ min: 1, max: 0xffff }),
                insertAt: fc.integer({ min: 0, max: 64 }),
            }),
            fc.record({
                kind: fc.constant('delete' as const),
                mask: fc.integer({ min: 1, max: 0xffff }),
                compact: fc.boolean(),
            }),
            fc.record({
                kind: fc.constant('insert' as const),
                at: fc.integer({ min: 0, max: 64 }),
                count: fc.integer({ min: 1, max: 3 }),
                compact: fc.boolean(),
            }),
            fc.record({
                kind: fc.constant('reorder' as const),
                stride: fc.integer({ min: 1, max: 15 }),
                offset: fc.integer({ min: 0, max: 15 }),
                reverse: fc.boolean(),
                compact: fc.boolean(),
            }),
            fc.record({
                kind: fc.constant('touch' as const),
                target: fc.integer({ min: 0, max: 63 }),
                reason: fc.constantFrom<'rotate' | 'crop' | 'remove-crop'>('rotate', 'crop', 'remove-crop'),
            }),
        );

        fc.assert(
            fc.property(
                fc.integer({ min: 1, max: MAX_PAGES }),
                selectionKindArb,
                fc.integer({ min: 0, max: 0xffff }),
                fc.integer({ min: 0, max: 63 }),
                fc.integer({ min: 0, max: 63 }),
                fc.integer({ min: 0, max: 0xffff }),
                fc.integer({ min: 0, max: 0xffff }),
                fc.array(eventArb, { minLength: 1, maxLength: 6 }),
                (initialPageCount, selectionKind, mask, a, b, incMask, excMask, events) => {
                    let identities = Array.from({ length: initialPageCount }, (_, index) => index + 1);
                    let nextInsertedId = initialPageCount + 1;
                    let selection = buildSelection(initialPageCount, selectionKind, mask, a, b, incMask, excMask);
                    const selectedIds = new Set<number>([...iteratePageSelection(selection)].map((page) => identities[page - 1]!));
                    assertMatchesOracle(selection, identities, selectedIds);

                    for (let step = 0; step < events.length; step += 1) {
                        const event = events[step]!;
                        const count = identities.length;

                        if (event.kind === 'move-range') {
                            if (count === 0) {
                                continue;
                            }
                            const startPage = Math.min((event.a % count) + 1, (event.b % count) + 1);
                            const endPage = Math.max((event.a % count) + 1, (event.b % count) + 1);
                            const insertAt = event.insertAt % (count + 1);
                            const move = createPageMoveRange(count, startPage, endPage, insertAt);
                            const order = buildPageMoveOrder(move);
                            const nextIdentities = order.map((oldPage) => identities[oldPage - 1]!);

                            for (let oldPage = 1; oldPage <= count; oldPage += 1) {
                                const newPage = mapPageNumberAfterPageMove(oldPage, move);
                                const roundTrip = mapPageNumberBeforePageMove(newPage, move);
                                if (roundTrip !== oldPage) {
                                    expect(roundTrip).toBe(oldPage);
                                }
                                if (nextIdentities[newPage - 1] !== identities[oldPage - 1]) {
                                    expect(nextIdentities[newPage - 1]).toBe(identities[oldPage - 1]);
                                }
                            }
                            for (let newPage = 1; newPage <= count; newPage += 1) {
                                const oldPage = mapPageNumberBeforePageMove(newPage, move);
                                if (oldPage !== order[newPage - 1]) {
                                    expect(oldPage).toBe(order[newPage - 1]);
                                }
                                const roundTrip = mapPageNumberAfterPageMove(oldPage!, move);
                                if (roundTrip !== newPage) {
                                    expect(roundTrip).toBe(newPage);
                                }
                            }

                            const selectionBeforeMove = selection;
                            selection = createMappedPageSelection(selection, move);
                            // Also verify the committed-delta path on the same disjoint multi-range permutation.
                            const moveDelta = buildCompactDelta(count, order, `move-${String(step)}`);
                            const deltaRemapped = remapPageSelectionThroughIdentityDelta(selectionBeforeMove, moveDelta)!;
                            assertMatchesOracle(deltaRemapped, nextIdentities, selectedIds);
                            const deltaUndone = remapPageSelectionThroughIdentityDelta(deltaRemapped, invertPageIdentityDelta(moveDelta))!;
                            assertMatchesOracle(deltaUndone, identities, selectedIds);
                            identities = nextIdentities;
                            assertMatchesOracle(selection, identities, selectedIds);
                            continue;
                        }

                        if (event.kind === 'move-ranges') {
                            if (count === 0) {
                                continue;
                            }
                            const picked: number[] = [];
                            for (let page = 1; page <= count; page += 1) {
                                if (((event.mask >>> (page - 1)) & 1) === 1) {
                                    picked.push(page);
                                }
                            }
                            if (picked.length === 0) {
                                picked.push((event.insertAt % count) + 1);
                            }
                            const ranges = picked.map((page) => ({ startPage: page, endPage: page }));
                            const insertAt = event.insertAt % (count + 1);
                            const move = createPageMoveRanges(count, ranges, insertAt);

                            const pickedSet = new Set(picked);
                            const rest = Array.from({ length: count }, (_, i) => i + 1).filter((p) => !pickedSet.has(p));
                            const restBeforeInsert = rest.filter((p) => p <= insertAt).length;
                            const order = [...rest.slice(0, restBeforeInsert), ...picked, ...rest.slice(restBeforeInsert)];
                            expect(buildPageMoveOrder(move)).toEqual(order);
                            const nextIdentities = order.map((oldPage) => identities[oldPage - 1]!);

                            for (let oldPage = 1; oldPage <= count; oldPage += 1) {
                                const newPage = mapPageNumberAfterPageMove(oldPage, move);
                                const roundTrip = mapPageNumberBeforePageMove(newPage, move);
                                if (roundTrip !== oldPage) {
                                    expect(roundTrip).toBe(oldPage);
                                }
                                if (nextIdentities[newPage - 1] !== identities[oldPage - 1]) {
                                    expect(nextIdentities[newPage - 1]).toBe(identities[oldPage - 1]);
                                }
                            }
                            for (let newPage = 1; newPage <= count; newPage += 1) {
                                const oldPage = mapPageNumberBeforePageMove(newPage, move);
                                if (oldPage !== order[newPage - 1]) {
                                    expect(oldPage).toBe(order[newPage - 1]);
                                }
                                const roundTrip = mapPageNumberAfterPageMove(oldPage!, move);
                                if (roundTrip !== newPage) {
                                    expect(roundTrip).toBe(newPage);
                                }
                            }

                            const selectionBeforeMove = selection;
                            selection = createMappedPageSelection(selection, move);
                            // Also verify the committed-delta path on the same disjoint multi-range permutation.
                            const moveDelta = buildCompactDelta(count, order, `move-${String(step)}`);
                            const deltaRemapped = remapPageSelectionThroughIdentityDelta(selectionBeforeMove, moveDelta)!;
                            assertMatchesOracle(deltaRemapped, nextIdentities, selectedIds);
                            const deltaUndone = remapPageSelectionThroughIdentityDelta(deltaRemapped, invertPageIdentityDelta(moveDelta))!;
                            assertMatchesOracle(deltaUndone, identities, selectedIds);
                            identities = nextIdentities;
                            assertMatchesOracle(selection, identities, selectedIds);
                            continue;
                        }

                        if (event.kind === 'delete') {
                            if (count === 0) {
                                continue;
                            }
                            const nextOrder: number[] = [];
                            for (let page = 1; page <= count; page += 1) {
                                if (((event.mask >>> (page - 1)) & 1) === 0) {
                                    nextOrder.push(page);
                                }
                            }
                            const delta = event.compact
                                ? buildCompactDelta(count, nextOrder, `del-${String(step)}`)
                                : buildInlineDelta(count, nextOrder, `del-${String(step)}`);
                            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
                            const nextIdentities = nextOrder.map((oldPage) => identities[oldPage - 1]!);
                            assertMatchesOracle(remapped, nextIdentities, selectedIds);

                            // Inverse restores surviving selected leaves only; deleted pages stay unselected.
                            const survivingIds = new Set(nextIdentities);
                            const survivingSelected = new Set([...selectedIds].filter((id) => survivingIds.has(id)));
                            const undone = remapPageSelectionThroughIdentityDelta(remapped, invertPageIdentityDelta(delta))!;
                            assertMatchesOracle(undone, identities, survivingSelected);

                            selection = remapped;
                            identities = nextIdentities;
                            continue;
                        }

                        if (event.kind === 'insert') {
                            const addCount = Math.min(event.count, MAX_PAGES - count);
                            if (addCount <= 0) {
                                continue;
                            }
                            const insertAt = event.at % (count + 1);
                            const nextOrder: Array<number | null> = [];
                            const nextIdentities: number[] = [];
                            for (let page = 1; page <= insertAt; page += 1) {
                                nextOrder.push(page);
                                nextIdentities.push(identities[page - 1]!);
                            }
                            for (let k = 0; k < addCount; k += 1) {
                                nextOrder.push(null);
                                nextIdentities.push(nextInsertedId);
                                nextInsertedId += 1;
                            }
                            for (let page = insertAt + 1; page <= count; page += 1) {
                                nextOrder.push(page);
                                nextIdentities.push(identities[page - 1]!);
                            }
                            const delta = event.compact
                                ? buildCompactDelta(count, nextOrder, `ins-${String(step)}`)
                                : buildInlineDelta(count, nextOrder, `ins-${String(step)}`);
                            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
                            assertMatchesOracle(remapped, nextIdentities, selectedIds);

                            const undone = remapPageSelectionThroughIdentityDelta(remapped, invertPageIdentityDelta(delta))!;
                            assertMatchesOracle(undone, identities, selectedIds);

                            selection = remapped;
                            identities = nextIdentities;
                            continue;
                        }

                        if (event.kind === 'reorder') {
                            if (count <= 1) {
                                continue;
                            }
                            const pages = Array.from({ length: count }, (_, i) => i + 1);
                            const shift = event.offset % count;
                            const rotated = [...pages.slice(shift), ...pages.slice(0, shift)];
                            const nextOrder = event.reverse ? rotated.reverse() : rotated;
                            const delta = event.compact
                                ? buildCompactDelta(count, nextOrder, `reo-${String(step)}`)
                                : buildInlineDelta(count, nextOrder, `reo-${String(step)}`);
                            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
                            const nextIdentities = nextOrder.map((oldPage) => identities[oldPage - 1]!);
                            assertMatchesOracle(remapped, nextIdentities, selectedIds);

                            const undone = remapPageSelectionThroughIdentityDelta(remapped, invertPageIdentityDelta(delta))!;
                            assertMatchesOracle(undone, identities, selectedIds);

                            selection = remapped;
                            identities = nextIdentities;
                            continue;
                        }

                        if (event.kind === 'touch' && count > 0) {
                            const touchPage = (event.target % count) + 1;
                            const delta: IPageIdentityDelta = {
                                previousPageCount: count,
                                nextPageCount: count,
                                ranges: [
                                    { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count },
                                    { kind: 'touch', toPageNumber: touchPage, count: 1, reason: event.reason },
                                ],
                            };
                            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
                            expect(remapped).toBe(selection);
                            assertMatchesOracle(remapped, identities, selectedIds);
                        }
                    }
                },
            ),
            { seed: 21_063, numRuns: 100 },
        );
    });

    it('preserves identity on touch-only deltas, rejects mismatched counts, and keeps million-page odd selections lazy', () => {
        const rotateDelta: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 6,
            ranges: [
                { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 6 },
                { kind: 'touch', toPageNumber: 3, count: 1, reason: 'rotate' },
            ],
        };
        const range = createRangePageSelection(6, 2, 4);
        expect(remapPageSelectionThroughIdentityDelta(range, rotateDelta)).toBe(range);

        // Mismatching source count never interprets old ordinals.
        const deleteFirstFromFive: IPageIdentityDelta = {
            previousPageCount: 5,
            nextPageCount: 4,
            ranges: [
                { kind: 'delete', fromPageNumber: 1, count: 1 },
                { kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 4 },
            ],
        };
        expect(remapPageSelectionThroughIdentityDelta(range, deleteFirstFromFive)).toEqual(createEmptyPageSelection(4));

        // Missing next count returns null unless a fallback committed count is supplied.
        const incompleteDelta: IPageIdentityDelta = {
            previousPageCount: 6,
            ranges: [{ kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 6 }],
        };
        expect(remapPageSelectionThroughIdentityDelta(range, incompleteDelta)).toBeNull();
        expect(remapPageSelectionThroughIdentityDelta(range, incompleteDelta, 6)).toBe(range);

        // Million-page odd selection across insert, delete, and repeated moves stays O(runs).
        const million = 1_000_000;
        const odd = createPredicatePageSelection(million, 'odd');
        const insertTwoAtFive: IPageIdentityDelta = {
            previousPageCount: million,
            nextPageCount: million + 2,
            ranges: [
                { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 4 },
                { kind: 'insert', toPageNumber: 5, count: 2, identitySeed: 'gap' },
                { kind: 'retain', fromPageNumber: 5, toPageNumber: 7, count: million - 4 },
            ],
        };
        const afterInsert = remapPageSelectionThroughIdentityDelta(odd, insertTwoAtFive)!;
        expect(pageSelectionCount(afterInsert)).toBe(500_000);
        // Before gap: 1 (old 1, odd) = true, 2 (old 2) = false, 3 (old 3, odd) = true, 4 (old 4) = false.
        expect(isPageSelected(afterInsert, 3)).toBe(true);
        expect(isPageSelected(afterInsert, 4)).toBe(false);
        // Inside gap: 5 and 6 are newly inserted -> unselected.
        expect(isPageSelected(afterInsert, 5)).toBe(false);
        expect(isPageSelected(afterInsert, 6)).toBe(false);
        // After gap: 7 (old 5, odd) = true, 8 (old 6) = false, 1_000_001 (old 999_999, odd) = true, 1_000_002 (old 1_000_000) = false.
        expect(isPageSelected(afterInsert, 7)).toBe(true);
        expect(isPageSelected(afterInsert, 8)).toBe(false);
        expect(isPageSelected(afterInsert, 1_000_001)).toBe(true);
        expect(isPageSelected(afterInsert, 1_000_002)).toBe(false);
        expect(getPageSelectionEndpoints(afterInsert)).toEqual({ first: 1, last: 1_000_001 });

        // Delete old page 1 (which is currently at row 1) and old page 5 (currently at row 7).
        const deleteRowsOneAndSeven: IPageIdentityDelta = {
            previousPageCount: million + 2,
            nextPageCount: million,
            ranges: [
                { kind: 'delete', fromPageNumber: 1, count: 1 },
                { kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 5 },
                { kind: 'delete', fromPageNumber: 7, count: 1 },
                { kind: 'retain', fromPageNumber: 8, toPageNumber: 6, count: million - 5 },
            ],
        };
        const afterDelete = remapPageSelectionThroughIdentityDelta(afterInsert, deleteRowsOneAndSeven)!;
        expect(pageSelectionCount(afterDelete)).toBe(499_998);
        expect(getPageSelectionEndpoints(afterDelete)).toEqual({ first: 2, last: 999_999 });
        expect(iteratePageSelectionBatches(afterDelete, { batchSize: 4 }).next().value).toEqual([2, 7, 9, 11]);

        // Repeated moves keep segments compact and preserve count.
        const moved = createMappedPageSelection(
            createMappedPageSelection(afterDelete, createPageMoveRange(million, 1, 10, million)),
            createPageMoveRange(million, 500_000, 500_100, 0),
        );
        expect(pageSelectionCount(moved)).toBe(499_998);
        expect(moved.kind === 'mapped' ? moved.segments.length : 0).toBeLessThanOrEqual(12);
    });

    it('returns exact endpoints when a complement of a tail range is remapped to a prefix before that range', () => {
        // Select 4-6 on 6 pages, invert -> {1, 2, 3}, then delete 3-6 -> survivors {1, 2} on 2 pages.
        const inverted = invertPageSelection(createRangePageSelection(6, 4, 6));
        const deleteThreeThroughSix: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 2,
            ranges: [
                { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 2 },
                { kind: 'delete', fromPageNumber: 3, count: 4 },
            ],
        };
        const remapped = remapPageSelectionThroughIdentityDelta(inverted, deleteThreeThroughSix)!;

        expect(pageSelectionCount(remapped)).toBe(2);
        expect([...iteratePageSelection(remapped)]).toEqual([1, 2]);
        expect(getPageSelectionEndpoints(remapped)).toEqual({ first: 1, last: 2 });
    });
});
