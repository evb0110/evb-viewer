import { describe, expect, it } from 'vitest';
import { findOcrCustomRangeProblem, parseOcrPageSelection, parsePageRange } from '@app/utils/ocr/parsePageRange';

describe('parsePageRange', () => {
    it('keeps a wide custom range scalar instead of expanding every page', () => {
        const selection = parseOcrPageSelection('custom', '1-1000001', 1, 1_000_001);

        expect(selection).toEqual({
            kind: 'range',
            firstPage: 1,
            lastPage: 1_000_001,
        });
    });

    describe('rangeType "current"', () => {
        it('returns only the current page', () => {
            expect(parsePageRange('current', '', 5, 10)).toEqual([5]);
        });

        it('returns no pages when current is outside the document bounds', () => {
            expect(parsePageRange('current', '', 0, 10)).toEqual([]);
            expect(parsePageRange('current', '', 11, 10)).toEqual([]);
        });
    });

    describe('rangeType "all"', () => {
        it('returns all pages from 1 to totalPages', () => {
            expect(parsePageRange('all', '', 1, 5)).toEqual([1, 2, 3, 4, 5]);
        });
    });

    describe('rangeType "custom"', () => {
        it('parses mixed ranges and individual pages', () => {
            expect(parsePageRange('custom', '1, 3-5, 8', 1, 10)).toEqual([1, 3, 4, 5, 8]);
        });

        it('deduplicates overlapping ranges', () => {
            expect(parsePageRange('custom', '1-3, 2-4', 1, 10)).toEqual([1, 2, 3, 4]);
        });

        it('clamps ranges to totalPages', () => {
            expect(parsePageRange('custom', '8-15', 1, 10)).toEqual([8, 9, 10]);
        });

        it('ignores page numbers above totalPages', () => {
            expect(parsePageRange('custom', '10, 11, 12', 1, 10)).toEqual([10]);
        });

        it('ignores non-numeric values', () => {
            expect(parsePageRange('custom', 'abc, 2, xyz', 1, 10)).toEqual([2]);
        });

        it('rejects tokens that only start with a valid page number', () => {
            expect(parsePageRange('custom', '1abc, 2-4x, 3..5, 6', 1, 10)).toEqual([6]);
        });

        it('rejects malformed and reversed ranges instead of partially parsing them', () => {
            expect(parsePageRange('custom', '1-3-5, 7 - 4, 8', 1, 10)).toEqual([8]);
        });
    });
});

describe('findOcrCustomRangeProblem', () => {
    it.each([Number.NaN, Number.POSITIVE_INFINITY, 0, -1, 1.5])(
        'refuses every custom range when the document page count is %s, before reading the range',
        (totalPages) => {
            for (const customRange of ['1', '1-2', '1-999999', ' , ']) {
                expect(findOcrCustomRangeProblem(customRange, totalPages)).toBe(
                    `customRange cannot be checked: the document's page count ${totalPages} is not a positive whole number`,
                );
            }
        },
    );

    it('accepts pages of a document with a whole page count', () => {
        expect(findOcrCustomRangeProblem('1, 2-3', 3)).toBeNull();
        expect(findOcrCustomRangeProblem('1-4', 3)).toBe('customRange part "1-4" is outside the document\'s pages 1-3');
    });
});
