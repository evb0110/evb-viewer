import {describe, expect, it} from 'vitest';
import {
    buildPageMoveOrder,
    buildPageMoveRangesOrder,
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
    pageIndexToPageNumber,
    pageNumberToPageIndex,
    parsePageIndex,
    parsePageNumber,
    remapPageSelectionThroughIdentityDelta,
    requirePageIndex,
    requirePageNumber,
    type TPageSelection,
} from '@pdf-core/pdfPageSelection';
import {clampPageRange} from '@contracts/pageNumbers';
import {invertPageIdentityDelta, type IPageIdentityDelta} from '@contracts/electronApiPageOps';

describe('page number contracts', () => {
    it.each([
        [0, 3, 0],
        [1, 3, 1],
        [2, 3, 2],
    ])('accepts valid zero-based page index %s of %s', (value, pageCount, expected) => {
        expect(parsePageIndex(value, pageCount)).toBe(expected);
    });

    it.each([[-1], [1.5], [Number.NaN], [Number.MAX_SAFE_INTEGER + 1]])('rejects invalid page index %s', (value) => {
        expect(parsePageIndex(value)).toBeNull();
    });

    it('rejects page indexes at or beyond pageCount', () => {
        expect(parsePageIndex(3, 3)).toBeNull();
        expect(parsePageIndex(4, 3)).toBeNull();
    });

    it.each([
        [1, 3, 1],
        [2, 3, 2],
        [3, 3, 3],
    ])('accepts valid one-based page number %s of %s', (value, pageCount, expected) => {
        expect(parsePageNumber(value, pageCount)).toBe(expected);
    });

    it.each([[0], [-1], [1.5], [Number.NaN], [Number.MAX_SAFE_INTEGER + 1]])('rejects invalid page number %s', (value) => {
        expect(parsePageNumber(value)).toBeNull();
    });

    it('rejects page numbers above pageCount', () => {
        expect(parsePageNumber(4, 3)).toBeNull();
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

    it('round-trips page index and page number conversions', () => {
        expect(pageIndexToPageNumber(requirePageIndex(0))).toBe(1);
        expect(pageNumberToPageIndex(requirePageNumber(1))).toBe(0);
        expect(pageNumberToPageIndex(pageIndexToPageNumber(requirePageIndex(4)))).toBe(4);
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
        expect([...iteratePageSelectionBatches(all, {batchSize: 3})].slice(0, 2)).toEqual([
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
        [2, 3, 0, [2, 3, 1, 4]],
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

    it('preserves source order for a small non-contiguous move', () => {
        const move = createPageMoveRanges(
            7,
            [
                {
                    startPage: 2,
                    endPage: 2,
                },
                {
                    startPage: 4,
                    endPage: 4,
                },
            ],
            0,
        );

        expect(buildPageMoveRangesOrder(move)).toEqual([2, 4, 1, 3, 5, 6, 7]);
        for (let page = 1; page <= 7; page += 1) {
            const destination = mapPageNumberAfterPageMove(page, move);
            expect(destination).not.toBeNull();
            expect(mapPageNumberBeforePageMove(destination!, move)).toBe(page);
        }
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

    it('iterates mapped selections in destination order without a full permutation', () => {
        const source = createExplicitPageSelection(8, [1, 4]);
        const mapped = createMappedPageSelection(source, createPageMoveRange(8, 1, 1, 8));

        expect([...iteratePageSelectionBatches(mapped, {batchSize: 8})]).toEqual([[3, 8]]);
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

    it('handles 20,000 alternating exception and mapped explicit selections without quadratic scaling', () => {
        const pageCount = 20_000;
        const evenPages: number[] = [];
        const oddPages: number[] = [];
        for (let page = 1; page <= pageCount; page += 1) {
            if (page % 2 === 0) {
                evenPages.push(page);
            } else {
                oddPages.push(page);
            }
        }

        const exceptionSelection = createExceptionPageSelection(createAllPageSelection(pageCount), [], evenPages);
        const moveRanges = Array.from({length: 1_500}, (_, index) => ({
            startPage: index * 4 + 1,
            endPage: index * 4 + 1,
        }));
        const firstMove = createPageMoveRanges(pageCount, moveRanges, pageCount);
        const secondMove = createPageMoveRanges(
            pageCount,
            moveRanges.map((segment) => ({
                startPage: segment.startPage + 2,
                endPage: segment.endPage + 2,
            })),
            0,
        );
        const mappedExplicit = createMappedPageSelection(
            createMappedPageSelection(createExplicitPageSelection(pageCount, oddPages), firstMove),
            secondMove,
        );

        const startedAt = performance.now();
        const exceptionIterated = [...iteratePageSelection(exceptionSelection)];
        const mappedIterated = [...iteratePageSelection(mappedExplicit)];
        const mappedRanges = [...iteratePageSelectionRanges(mappedExplicit)];
        const elapsedMs = performance.now() - startedAt;

        expect(exceptionIterated).toHaveLength(10_000);
        expect(exceptionIterated[0]).toBe(1);
        expect(exceptionIterated[9_999]).toBe(19_999);
        expect(mappedIterated).toHaveLength(10_000);
        expect(mappedRanges.reduce((sum, segment) => sum + segment.endPage - segment.startPage + 1, 0)).toBe(10_000);
        expect(elapsedMs).toBeLessThan(350);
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

    it('remaps selections through inline and compact identity deltas matching a literal leaf oracle', () => {
        function expandRanges(selection: TPageSelection) {
            return [...iteratePageSelectionRanges(selection)].flatMap((segment) => {
                const pages: number[] = [];
                for (let page = segment.startPage; page <= segment.endPage; page += 1) {
                    pages.push(page);
                }
                return pages;
            });
        }

        function oracleRemap(selectedLeaves: readonly number[], nextOrder: readonly (number | null)[]) {
            const selected = new Set(selectedLeaves);
            const expected: number[] = [];
            nextOrder.forEach((origin, index) => {
                if (origin !== null && selected.has(origin)) {
                    expected.push(index + 1);
                }
            });
            return expected;
        }

        function assertMatchesOracle(selection: TPageSelection, expected: readonly number[], nextPageCount: number) {
            expect(selection.pageCount).toBe(nextPageCount);
            expect(pageSelectionCount(selection)).toBe(expected.length);
            expect([...iteratePageSelection(selection)]).toEqual(expected);
            expect([...iteratePageSelectionBatches(selection, {batchSize: 2})].flat()).toEqual(expected);
            expect(expandRanges(selection)).toEqual(expected);
            for (let page = 1; page <= nextPageCount; page += 1) {
                expect(isPageSelected(selection, page)).toBe(expected.includes(page));
            }
            const endpoints = getPageSelectionEndpoints(selection);
            expect(endpoints).toEqual(expected.length === 0 ? null : {first: expected[0]!, last: expected.at(-1)!});
        }

        const selection = createExplicitPageSelection(6, [2, 4, 6]);

        // Delete {1, 4} -> survivors {2, 3, 5, 6} -> selected {1, 4} on 4 pages.
        const deleteInline: IPageIdentityDelta = {
            previousPageCount: 6,
            pages: [{fromPageNumber: 2}, {fromPageNumber: 3}, {fromPageNumber: 5}, {fromPageNumber: 6}],
        };
        const deleteCompact: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 4,
            ranges: [
                {kind: 'delete', fromPageNumber: 1, count: 1},
                {kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 2},
                {kind: 'delete', fromPageNumber: 4, count: 1},
                {kind: 'retain', fromPageNumber: 5, toPageNumber: 3, count: 2},
            ],
        };
        for (const delta of [deleteInline, deleteCompact]) {
            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
            assertMatchesOracle(remapped, [1, 4], 4);
            // Inverse restores surviving leaves only (deleted leaf 4 stays unselected).
            const undone = remapPageSelectionThroughIdentityDelta(remapped, invertPageIdentityDelta(delta))!;
            assertMatchesOracle(undone, [2, 6], 6);
        }

        // Insert two after old 2 -> [1, 2, null, null, 3, 4, 5, 6] -> {2, 6, 8} on 8 pages.
        const insertInline: IPageIdentityDelta = {
            previousPageCount: 6,
            pages: [
                {fromPageNumber: 1},
                {fromPageNumber: 2},
                {insertedId: 'ins-1'},
                {insertedId: 'ins-2'},
                {fromPageNumber: 3},
                {fromPageNumber: 4},
                {fromPageNumber: 5},
                {fromPageNumber: 6},
            ],
        };
        const insertCompact: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 8,
            ranges: [
                {kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 2},
                {kind: 'insert', toPageNumber: 3, count: 2, identitySeed: 'ins'},
                {kind: 'retain', fromPageNumber: 3, toPageNumber: 5, count: 4},
            ],
        };
        for (const delta of [insertInline, insertCompact]) {
            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
            assertMatchesOracle(remapped, [2, 6, 8], 8);
            const undone = remapPageSelectionThroughIdentityDelta(remapped, invertPageIdentityDelta(delta))!;
            assertMatchesOracle(undone, [2, 4, 6], 6);
        }

        // Reorder [6, 1, 4, 2, 5, 3] -> {1, 3, 4}.
        const reorderInline: IPageIdentityDelta = {
            previousPageCount: 6,
            pages: [
                {fromPageNumber: 6},
                {fromPageNumber: 1},
                {fromPageNumber: 4},
                {fromPageNumber: 2},
                {fromPageNumber: 5},
                {fromPageNumber: 3},
            ],
        };
        const reorderCompact: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 6,
            ranges: [
                {kind: 'move', fromPageNumber: 6, toPageNumber: 1, count: 1},
                {kind: 'move', fromPageNumber: 1, toPageNumber: 2, count: 1},
                {kind: 'move', fromPageNumber: 4, toPageNumber: 3, count: 1},
                {kind: 'move', fromPageNumber: 2, toPageNumber: 4, count: 1},
                {kind: 'retain', fromPageNumber: 5, toPageNumber: 5, count: 1},
                {kind: 'move', fromPageNumber: 3, toPageNumber: 6, count: 1},
            ],
        };
        for (const delta of [reorderInline, reorderCompact]) {
            const remapped = remapPageSelectionThroughIdentityDelta(selection, delta)!;
            assertMatchesOracle(remapped, [1, 3, 4], 6);
            const undone = remapPageSelectionThroughIdentityDelta(remapped, invertPageIdentityDelta(delta))!;
            assertMatchesOracle(undone, [2, 4, 6], 6);
        }

        // Exercise every selection kind across delete, insert, same-count move, and disjoint range move.
        const disjointMoveDelta: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 6,
            ranges: [
                {kind: 'move', fromPageNumber: 2, toPageNumber: 1, count: 1},
                {kind: 'move', fromPageNumber: 5, toPageNumber: 2, count: 1},
                {kind: 'move', fromPageNumber: 1, toPageNumber: 3, count: 1},
                {kind: 'move', fromPageNumber: 3, toPageNumber: 4, count: 2},
                {kind: 'retain', fromPageNumber: 6, toPageNumber: 6, count: 1},
            ],
        };
        const cases: Array<{name: string; delta: IPageIdentityDelta; order: Array<number | null>}> = [
            {name: 'delete', delta: deleteCompact, order: [2, 3, 5, 6]},
            {name: 'insert', delta: insertCompact, order: [1, 2, null, null, 3, 4, 5, 6]},
            {name: 'reorder', delta: reorderInline, order: [6, 1, 4, 2, 5, 3]},
            {name: 'disjoint-move', delta: disjointMoveDelta, order: [2, 5, 1, 3, 4, 6]},
        ];
        const selections: TPageSelection[] = [
            createEmptyPageSelection(6),
            createAllPageSelection(6),
            createRangePageSelection(6, 2, 5),
            createPredicatePageSelection(6, 'even'),
            createPredicatePageSelection(6, 'odd'),
            createExceptionPageSelection(createRangePageSelection(6, 2, 5), [1, 6], [3, 4]),
            createComplementPageSelection(6, [2, 5]),
            createComplementOfPageSelection(createRangePageSelection(6, 3, 4)),
            createMappedPageSelection(createRangePageSelection(6, 1, 3), createPageMoveRange(6, 1, 2, 6)),
        ];

        for (const baseSelection of selections) {
            const initialLeaves = [...iteratePageSelection(baseSelection)];
            for (const {delta, order} of cases) {
                const remapped = remapPageSelectionThroughIdentityDelta(baseSelection, delta)!;
                const expected = oracleRemap(initialLeaves, order);
                assertMatchesOracle(remapped, expected, order.length);
            }
        }
    });

    it('preserves identity on touch-only deltas, rejects mismatched counts, and keeps million-page odd selections lazy', () => {
        const rotateDelta: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 6,
            ranges: [
                {kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 6},
                {kind: 'touch', toPageNumber: 3, count: 1, reason: 'rotate'},
            ],
        };
        const range = createRangePageSelection(6, 2, 4);
        expect(remapPageSelectionThroughIdentityDelta(range, rotateDelta)).toBe(range);

        // Mismatching source count never interprets old ordinals.
        const deleteFirstFromFive: IPageIdentityDelta = {
            previousPageCount: 5,
            nextPageCount: 4,
            ranges: [
                {kind: 'delete', fromPageNumber: 1, count: 1},
                {kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 4},
            ],
        };
        expect(remapPageSelectionThroughIdentityDelta(range, deleteFirstFromFive)).toEqual(createEmptyPageSelection(4));

        // Missing next count returns null unless a fallback committed count is supplied.
        const incompleteDelta: IPageIdentityDelta = {
            previousPageCount: 6,
            ranges: [{kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 6}],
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
                {kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 4},
                {kind: 'insert', toPageNumber: 5, count: 2, identitySeed: 'gap'},
                {kind: 'retain', fromPageNumber: 5, toPageNumber: 7, count: million - 4},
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
        expect(getPageSelectionEndpoints(afterInsert)).toEqual({first: 1, last: 1_000_001});

        // Delete old page 1 (which is currently at row 1) and old page 5 (currently at row 7).
        const deleteRowsOneAndSeven: IPageIdentityDelta = {
            previousPageCount: million + 2,
            nextPageCount: million,
            ranges: [
                {kind: 'delete', fromPageNumber: 1, count: 1},
                {kind: 'retain', fromPageNumber: 2, toPageNumber: 1, count: 5},
                {kind: 'delete', fromPageNumber: 7, count: 1},
                {kind: 'retain', fromPageNumber: 8, toPageNumber: 6, count: million - 5},
            ],
        };
        const afterDelete = remapPageSelectionThroughIdentityDelta(afterInsert, deleteRowsOneAndSeven)!;
        expect(pageSelectionCount(afterDelete)).toBe(499_998);
        expect(getPageSelectionEndpoints(afterDelete)).toEqual({first: 2, last: 999_999});
        expect(iteratePageSelectionBatches(afterDelete, {batchSize: 4}).next().value).toEqual([2, 7, 9, 11]);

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
                {kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 2},
                {kind: 'delete', fromPageNumber: 3, count: 4},
            ],
        };
        const remapped = remapPageSelectionThroughIdentityDelta(inverted, deleteThreeThroughSix)!;

        expect(pageSelectionCount(remapped)).toBe(2);
        expect([...iteratePageSelection(remapped)]).toEqual([1, 2]);
        expect(getPageSelectionEndpoints(remapped)).toEqual({first: 1, last: 2});
    });
});
