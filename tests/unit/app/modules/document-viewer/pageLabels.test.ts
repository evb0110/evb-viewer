import { describe, expect, it } from 'vitest';
import fc from 'fast-check';
import {
    applySparsePageLabelUpdates,
    buildPageLabelsFromRanges,
    buildWholeDocumentPageLabelRanges,
    countPageLabelDifferences,
    createPageLabelModel,
    derivePageLabelRangesFromLabels,
    findPageByPageLabelInput,
    formatPageIndicatorWithOptions,
    getMaxPageIndicatorLength,
    normalizePageLabelRanges,
} from '@app/modules/document-viewer/pageLabels';
import { ref } from 'vue';
import {
    formatPageLabelForDisplay,
    getPageLabelStartNumberMax,
    replacePageLabelRange,
    replacePageLabelRanges,
} from '@pdf-core/pdfPageLabels';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import { createDocumentAgentPageLabels } from '@app/modules/workspace-shell/agent/createDocumentAgentPageLabels';

describe('document page labels', () => {
    it('reserves enough width for the longest formatted logical label', () => {
        const pageLabels = ['ix', 'x', 'A-12', 'Appendix'];

        const expected = Math.max(...pageLabels.map((_, index) => formatPageIndicatorWithOptions(index + 1, pageLabels).length));

        expect(getMaxPageIndicatorLength(pageLabels.length, pageLabels)).toBe(expected);
    });

    it('falls back to numeric width when labels do not match page count', () => {
        expect(getMaxPageIndicatorLength(120, ['i', 'ii'])).toBe(3);
        expect(getMaxPageIndicatorLength(120, createPageLabelModel(10, [{ startPage: 1, style: 'R', prefix: '', startNumber: 1 }]))).toBe(
            3,
        );
    });

    it('finds the widest Roman numeral inside a range segment instead of only checking endpoints', () => {
        const romanFrontMatter = createPageLabelModel(380, [
            { startPage: 1, style: 'R', prefix: '', startNumber: 1 },
            { startPage: 11, style: 'D', prefix: '', startNumber: 1 },
        ]);
        // Page 8 is "VIII (8)" (8 chars), page 10 is "X (10)" (6 chars), page 380 is "370 (380)" (9 chars).
        expect(getMaxPageIndicatorLength(380, romanFrontMatter)).toBe('370 (380)'.length);

        const romanOnly = createPageLabelModel(10, [{ startPage: 1, style: 'R', prefix: '', startNumber: 1 }]);
        // Endpoints are "I (1)" (5), "II (2)" (6), "X (10)" (6); interior page 8 is "VIII (8)" (8).
        expect(getMaxPageIndicatorLength(10, romanOnly)).toBe('VIII (8)'.length);

        const longRoman = createPageLabelModel(20, [{ startPage: 1, style: 'R', prefix: '', startNumber: 1 }]);
        // Interior page 18 is "XVIII (18)" (10 chars), longer than endpoints "I (1)" and "XX (20)".
        expect(getMaxPageIndicatorLength(20, longRoman)).toBe('XVIII (18)'.length);

        const numericPrefixMatchingEnd = createPageLabelModel(120, [{ startPage: 1, style: null, prefix: '120', startNumber: 1 }]);
        // Page 120 omits "(120)" because label === "120", while page 119 renders "120 (119)" (9 chars).
        expect(getMaxPageIndicatorLength(120, numericPrefixMatchingEnd)).toBe('120 (119)'.length);
    });

    it('prefers numeric page labels over physical page numbers when labels exist', () => {
        const totalPages = 348;
        const pageLabels = Array.from({ length: totalPages }, (_, index) => {
            if (index < 25) {
                return String(index + 1);
            }

            return String(index - 24);
        });

        expect(findPageByPageLabelInput('132', totalPages, pageLabels)).toBe(157);
    });

    it('reverse-maps a label through the known prefix of its numbering segment', () => {
        const cases: Array<{
            label: string;
            page: number;
            ranges: Parameters<typeof createPageLabelModel>[1];
        }> = [
            {
                label: '14',
                page: 4,
                ranges: [
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: '1',
                        startNumber: 1,
                    },
                ],
            },
            {
                label: 'SecD',
                page: 4,
                ranges: [
                    {
                        startPage: 1,
                        style: 'A',
                        prefix: 'Sec',
                        startNumber: 1,
                    },
                ],
            },
            {
                label: 'part-4',
                page: 4,
                ranges: [
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: 'Part-',
                        startNumber: 1,
                    },
                ],
            },
        ];

        for (const { label, page, ranges } of cases) {
            const model = createPageLabelModel(20, ranges);
            expect(model.labelAt(page)).toMatch(new RegExp(`^${label.toLowerCase()}$`, 'i'));
            expect(findPageByPageLabelInput(label, 20, model)).toBe(page);
        }
    });

    it('bounds the label an accepted start value can format into', () => {
        const alphabetic = createPageLabelModel(1, [
            {
                startPage: 1,
                style: 'A',
                prefix: '',
                startNumber: 20_000_000_000,
            },
        ]);
        const roman = createPageLabelModel(1, [
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1_000_000_000,
            },
        ]);
        const decimal = createPageLabelModel(1, [
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 20_000_000_000,
            },
        ]);

        expect(formatPageLabelForDisplay(alphabetic.ranges[0]!)).toHaveLength(65);
        expect(formatPageLabelForDisplay(roman.ranges[0]!)).toHaveLength(65);
        expect(decimal.labelAt(1)).toBe('20000000000');
    });

    it('admits a typed start value only up to the bound its numbering style can print', () => {
        const ranges = replacePageLabelRange(
            1,
            [],
            {
                startPage: 1,
                endPage: 1,
            },
            {
                style: 'A',
                prefix: '',
                startNumber: 20_000_000_000,
            },
        );

        expect(ranges[0]?.startNumber).toBe(getPageLabelStartNumberMax('A'));
    });

    it('keeps the start value an imported range defines, even one the page-numbering field would not admit', () => {
        const ranges = normalizePageLabelRanges(
            [
                {
                    startPage: 1,
                    style: 'A',
                    prefix: '',
                    startNumber: 130,
                },
            ],
            1,
        );

        expect(ranges[0]?.startNumber).toBe(130);
        expect(createPageLabelModel(1, ranges).labelAt(1)).toBe('ZZZZZ');
    });

    it('renumbers only the edited page and keeps the numbering the later pages already had', () => {
        const ranges = replacePageLabelRange(
            150,
            [
                {
                    startPage: 1,
                    style: 'A',
                    prefix: '',
                    startNumber: 1,
                },
            ],
            {
                startPage: 110,
                endPage: 110,
            },
            {
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        );
        const model = createPageLabelModel(150, ranges);

        expect(model.labelAt(109)).toBe('EEEEE');
        expect(model.labelAt(110)).toBe('1');
        expect(model.labelAt(111)).toBe('GGGGG');
    });

    it.each([['001'], ['aA'], ['001', '002', '003']])('infers ranges that print the labels exactly: %j', (...labels) => {
        const ranges = derivePageLabelRangesFromLabels(labels, labels.length);
        const model = createPageLabelModel(labels.length, ranges);

        expect(labels.map((_, index) => model.labelAt(index + 1))).toEqual(labels);
    });

    it('matches an exact label in a later segment before a case-only match in an earlier one', () => {
        const romanModel = createPageLabelModel(20, [
            {
                startPage: 1,
                style: 'R',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 11,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
        ]);
        const alphabeticModel = createPageLabelModel(20, [
            {
                startPage: 1,
                style: 'A',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 11,
                style: 'a',
                prefix: '',
                startNumber: 1,
            },
        ]);

        expect(findPageByPageLabelInput('iv', 20, romanModel)).toBe(14);
        expect(findPageByPageLabelInput('IV', 20, romanModel)).toBe(4);
        expect(findPageByPageLabelInput('a', 20, alphabeticModel)).toBe(11);
        expect(findPageByPageLabelInput('A', 20, alphabeticModel)).toBe(1);
    });

    it('builds whole-document numbering ranges without depending on existing broken labels', () => {
        const ranges = buildWholeDocumentPageLabelRanges(348, {
            style: 'D',
            prefix: '',
            startNumber: 1,
        });

        expect(ranges).toEqual([
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ]);
        expect(buildPageLabelsFromRanges(3, ranges)).toEqual(['1', '2', '3']);
    });

    it('resolves million-page labels from canonical ranges and bounded windows', () => {
        const totalPages = 1_000_000;
        const ranges = [
            {
                startPage: 1,
                style: 'D' as const,
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 500_001,
                style: 'D' as const,
                prefix: 'Appendix ',
                startNumber: 1,
            },
        ];
        const model = createPageLabelModel(totalPages, ranges);

        expect(model.ranges).toEqual(ranges);
        expect(model.segments).toEqual([
            {
                ...ranges[0],
                endPage: 500_000,
            },
            {
                ...ranges[1],
                endPage: totalPages,
            },
        ]);
        expect(model.labelAt(1)).toBe('1');
        expect(model.labelAt(500_000)).toBe('500000');
        expect(model.labelAt(500_001)).toBe('Appendix 1');
        expect(model.labelAt(totalPages)).toBe('Appendix 500000');
        expect(model.labelAt(0)).toBeNull();
        expect(findPageByPageLabelInput('Appendix 500000', totalPages, model)).toBe(totalPages);
        expect(getMaxPageIndicatorLength(totalPages, model)).toBeGreaterThan(String(totalPages).length);
        expect(model.readWindow(499_999, 500_004)).toEqual(['499999', '500000', 'Appendix 1', 'Appendix 2', 'Appendix 3', 'Appendix 4']);
        expect(model.readWindow(500_000, 500_000 + 500)).toHaveLength(128);
    });

    it('edits million-page ranges and counts only the changed span', () => {
        const totalPages = 1_000_000;
        const initialRanges = buildWholeDocumentPageLabelRanges(totalPages, {
            style: 'D',
            prefix: '',
            startNumber: 1,
        });
        const editedRanges = replacePageLabelRange(
            totalPages,
            initialRanges,
            {
                startPage: 400_000,
                endPage: 400_010,
            },
            {
                style: 'R',
                prefix: 'Section ',
                startNumber: 1,
            },
        );
        const editedModel = createPageLabelModel(totalPages, editedRanges);

        expect(editedRanges).toHaveLength(3);
        expect(editedModel.labelAt(399_999)).toBe('399999');
        expect(editedModel.labelAt(400_000)).toBe('Section I');
        expect(editedModel.labelAt(400_010)).toBe('Section XI');
        expect(editedModel.labelAt(400_011)).toBe('400011');
        expect(countPageLabelDifferences(totalPages, initialRanges, editedRanges)).toBe(11);

        const sparseRanges = applySparsePageLabelUpdates(totalPages, initialRanges, [
            {
                page: 123_456,
                label: 'Cover',
            },
            {
                page: 987_654,
                label: 'Back',
            },
        ]);
        const sparseModel = createPageLabelModel(totalPages, sparseRanges);
        expect(sparseModel.labelAt(123_456)).toBe('Cover');
        expect(sparseModel.labelAt(987_654)).toBe('Back');
        expect(sparseRanges.length).toBeLessThan(10);
    });
});

describe('sparse page-label edits', () => {
    it('applies explicit labels supplied out of page order', () => {
        const ranges = applySparsePageLabelUpdates(
            8,
            [],
            [
                { page: 6, label: 'Late' },
                { page: 2, label: 'Early' },
            ],
        );
        expect(buildPageLabelsFromRanges(8, ranges)).toEqual(['1', 'Early', '3', '4', '5', 'Late', '7', '8']);
    });

    it('lets the later edit own the overlap between numbering spans', () => {
        const ranges = replacePageLabelRanges(
            8,
            [],
            [
                {
                    target: { startPage: 2, endPage: 7 },
                    replacement: { style: 'D', prefix: 'A', startNumber: 1 },
                },
                {
                    target: { startPage: 4, endPage: 5 },
                    replacement: { style: 'D', prefix: 'B', startNumber: 1 },
                },
            ],
        );
        expect(buildPageLabelsFromRanges(8, ranges)).toEqual(['1', 'A1', 'A2', 'B1', 'B2', 'A5', 'A6', '8']);
    });

    it('removes an interior numbering break and resumes its numbering after the edit', () => {
        const ranges = replacePageLabelRange(
            8,
            [{ startPage: 4, style: 'D', prefix: 'Old', startNumber: 20 }],
            { startPage: 2, endPage: 6 },
            { style: 'D', prefix: 'A', startNumber: 1 },
        );
        expect(buildPageLabelsFromRanges(8, ranges)).toEqual(['1', 'A1', 'A2', 'A3', 'A4', 'A5', 'Old23', 'Old24']);
    });

    it('matches dense last-write-wins labels for sparse edits', () => {
        const cases = fc.integer({ min: 1, max: 16 }).chain((totalPages) =>
            fc.tuple(
                fc.constant(totalPages),
                fc.array(
                    fc.record({
                        page: fc.integer({ min: 1, max: totalPages }),
                        label: fc.oneof(fc.string({ maxLength: 12 }), fc.integer({ min: 1, max: totalPages }).map(String)),
                    }),
                    { maxLength: 24 },
                ),
            ),
        );
        fc.assert(
            fc.property(cases, ([totalPages, updates]) => {
                const expected = Array.from({ length: totalPages }, (_, index) => String(index + 1));
                for (const { page, label } of updates) {
                    expected[page - 1] = label;
                }
                const ranges = applySparsePageLabelUpdates(totalPages, [], updates);
                expect(buildPageLabelsFromRanges(totalPages, ranges)).toEqual(expected);
            }),
            { seed: 48_321, numRuns: 100 },
        );
    });
});

describe('lossless page-label regressions', () => {
    it('F1 navigates to the full long logical label of page 2', () => {
        const prefix = 'LongPrefix-'.repeat(6);
        const model = createPageLabelModel(3, [
            {
                startPage: 1,
                style: 'D',
                prefix,
                startNumber: 1,
            },
        ]);
        expect(findPageByPageLabelInput(`${prefix}2`, 3, model)).toBe(2);
        expect(findPageByPageLabelInput(formatPageLabelForDisplay(model.ranges[0]!, 1), 3, model)).toBe(2);
    });

    it('F2 preserves untouched literal labels when page 3 is edited for saving', () => {
        const common = 'x'.repeat(64);
        const labels = [`${common}first.`, `${common}second.`, 'tail.'];
        const ranges = derivePageLabelRangesFromLabels(labels, 3);
        const saved = replacePageLabelRange(
            3,
            ranges,
            {
                startPage: 3,
                endPage: 3,
            },
            {
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        );
        expect(buildPageLabelsFromRanges(3, saved)).toEqual([labels[0], labels[1], '1']);
    });

    it('F3 retains complete Unicode characters in the label', () => {
        const prefix = `${'x'.repeat(63)}😀more`;
        const model = createPageLabelModel(1, [
            {
                startPage: 1,
                style: null,
                prefix,
                startNumber: 1,
            },
        ]);
        expect(model.labelAt(1)).toBe(prefix);
        expect(formatPageLabelForDisplay(model.ranges[0]!)).toBe(`${'x'.repeat(63)}😀…`);
        expect(formatPageLabelForDisplay(`${'x'.repeat(63)}e\u0301more`)).toBe(`${'x'.repeat(63)}e\u0301…`);
        expect(formatPageLabelForDisplay(`${'x'.repeat(63)}👨‍👩‍👧‍👦more`)).toBe(`${'x'.repeat(63)}👨‍👩‍👧‍👦…`);
    });

    it('F4 reports all 201 prefixes changed beyond character 64', () => {
        const common = 'x'.repeat(64);
        expect(
            countPageLabelDifferences(
                201,
                [
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: `${common}first.`,
                        startNumber: 1,
                    },
                ],
                [
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: `${common}second.`,
                        startNumber: 1,
                    },
                ],
            ),
        ).toBe(201);
    });
});

describe('page-label presentation and lazy semantics', () => {
    it('refuses a shortened literal target shared by two pages', () => {
        const common = 'x'.repeat(80);
        const model = createPageLabelModel(2, [
            {
                startPage: 1,
                style: null,
                prefix: `${common}first`,
                startNumber: 1,
            },
            {
                startPage: 2,
                style: null,
                prefix: `${common}second`,
                startNumber: 1,
            },
        ]);
        expect(findPageByPageLabelInput(formatPageLabelForDisplay(model.ranges[0]!), 2, model)).toBeNull();
    });

    it('keeps an agent plan over huge imported starts compact and semantically exact', () => {
        const ranges = ref<IPdfPageLabelRange[]>([
            {
                startPage: 1,
                style: 'A',
                prefix: '',
                startNumber: 20_000_000_000,
            },
        ]);
        const agent = createDocumentAgentPageLabels({
            pageLabelRanges: ranges,
            pageLabels: ref(null),
            pageLabelsDirty: ref(false),
            totalPages: ref(3),
            handlePageLabelRangesUpdate: (updated) => {
                ranges.value = updated;
            },
        });
        const result = agent.applyAgentPageLabelPlan(
            {
                segments: [
                    {
                        startPage: 2,
                        endPage: 2,
                        style: 'D',
                        startNumber: 1,
                    },
                ],
            },
            'regression',
        );
        expect(result.plan.diff.changedPageCount).toBe(1);
        expect(result.ranges.find((range) => range.startPage === 3)?.startNumber).toBe(20_000_000_002);
        expect(result.labels).toBeNull();
        expect(result.summary.firstLabel?.length).toBeLessThanOrEqual(65);
    });
});

describe('viewer page-label presentation', () => {
    it('drops past-end and non-positive file-origin page-label ranges instead of clamping onto the last page (L-31)', () => {
        // Matches probe/labels-past-end.pdf: 2-page PDF with Nums [0 << /S /D >> 5 << /P (Late ) >>]
        // (1-based startPage 1 and 6). Page 2 must keep "2" rather than becoming "Late ".
        const pastEndRanges: IPdfPageLabelRange[] = [
            { startPage: 1, style: 'D', prefix: '', startNumber: 1 },
            { startPage: 6, style: null, prefix: 'Late ', startNumber: 1 },
        ];
        const normalized = normalizePageLabelRanges(pastEndRanges, 2);
        expect(normalized).toEqual([{ startPage: 1, style: 'D', prefix: '', startNumber: 1 }]);

        const model = createPageLabelModel(2, pastEndRanges);
        expect(model.labelAt(1)).toBe('1');
        expect(model.labelAt(2)).toBe('2');
        expect(buildPageLabelsFromRanges(2, pastEndRanges)).toEqual(['1', '2']);

        // Non-positive and out-of-range starts are dropped while valid in-range siblings survive.
        const mixedRanges: IPdfPageLabelRange[] = [
            { startPage: 0, style: null, prefix: 'Zero', startNumber: 1 },
            { startPage: -2, style: null, prefix: 'Neg', startNumber: 1 },
            { startPage: 2, style: 'r', prefix: 'p-', startNumber: 4 },
            { startPage: 99, style: null, prefix: 'Overflow', startNumber: 1 },
        ];
        expect(normalizePageLabelRanges(mixedRanges, 3)).toEqual([
            { startPage: 1, style: 'D', prefix: '', startNumber: 1 },
            { startPage: 2, style: 'r', prefix: 'p-', startNumber: 4 },
        ]);
        expect(buildPageLabelsFromRanges(3, mixedRanges)).toEqual(['1', 'p-iv', 'p-v']);
    });
});
