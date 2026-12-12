import { describe, expect, it } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IOcrSearchablePdfPage } from '@contracts/electronApiOcr';
import {
    assertOcrPageSelectionWithinDocument,
    getLastOcrSelectionPage,
    normalizeOcrPageSelection,
    OcrPayloadValidationError,
} from '@contracts/ocrRequestValidation';

function page(pageNumber: number, languages: string[] = ['eng']): IOcrSearchablePdfPage {
    return {
        pageNumber: requirePageNumber(pageNumber),
        languages,
    };
}

describe('OCR request validation', () => {
    it('accepts 100,000 explicit pages and rejects the next page at admission', () => {
        const languages = ['eng'];
        const pages = Array.from({ length: 100_000 }, (_, index) => ({ pageNumber: index + 1, languages }));
        const selection = normalizeOcrPageSelection(pages);
        expect(selection).toHaveLength(100_000);
        expect(getLastOcrSelectionPage(selection)).toBe(100_000);

        pages.push({ pageNumber: 100_001, languages });
        expect(() => normalizeOcrPageSelection(pages)).toThrow(
            expect.objectContaining({ code: 'OCR_INVALID_PAYLOAD', message: 'pages exceeds maximum size (100000)' }),
        );
    });

    it('accepts 100,000 ranges and rejects one more even when all ranges select the same page', () => {
        const ranges = Array.from({ length: 100_000 }, () => ({ firstPage: 1, lastPage: 1 }));
        const request = { kind: 'ranges', ranges, languages: ['eng'] };
        expect(normalizeOcrPageSelection(request)).toEqual({
            kind: 'ranges',
            ranges: [{ firstPage: 1, lastPage: 1 }],
            languages: ['eng'],
        });

        ranges.push({ firstPage: 1, lastPage: 1 });
        expect(() => normalizeOcrPageSelection(request)).toThrow(
            expect.objectContaining({ code: 'OCR_INVALID_PAYLOAD', message: 'pages.ranges exceeds maximum size (100000)' }),
        );
    });

    it('honors the declared selection kind when other selection fields are present', () => {
        expect(() => normalizeOcrPageSelection({ kind: 'all', pageCount: 0, languages: ['eng'], pages: [page(1)] })).toThrow(
            'pages.pageCount must be a positive safe integer',
        );
        expect(() => normalizeOcrPageSelection({ kind: 'unknown', ranges: [{ firstPage: 1, lastPage: 1 }], languages: ['eng'] })).toThrow(
            'pages.kind must be all, range, ranges, or pages',
        );
    });

    it('rejects an inverted interval and admits a singleton', () => {
        const request = { kind: 'range', firstPage: 4, lastPage: 4, languages: ['eng'] };
        expect(normalizeOcrPageSelection(request)).toEqual(request);
        expect(() => normalizeOcrPageSelection({ ...request, lastPage: 3 })).toThrow(
            'pages.lastPage must be greater than or equal to firstPage',
        );
    });

    it('checks the document bound after merging adjacent intervals into one range', () => {
        const selection = normalizeOcrPageSelection({
            kind: 'ranges',
            ranges: [
                { firstPage: 1, lastPage: 3 },
                { firstPage: 4, lastPage: 5 },
            ],
            languages: ['eng'],
        });
        expect(selection).toEqual({ kind: 'ranges', ranges: [{ firstPage: 1, lastPage: 5 }], languages: ['eng'] });
        expect(() => assertOcrPageSelectionWithinDocument(selection, 4)).toThrow(
            'pages: page 5 is outside the document, which has 4 pages',
        );
        expect(() => assertOcrPageSelectionWithinDocument(selection, 5)).not.toThrow();
    });

    it('ends a normalized selection on its highest page, so the document bound checks that page', () => {
        const selection = normalizeOcrPageSelection({
            kind: 'ranges',
            ranges: [
                { firstPage: 4, lastPage: 5 },
                { firstPage: 1, lastPage: 2 },
            ],
            languages: ['eng'],
        });
        expect(getLastOcrSelectionPage(selection)).toBe(5);
        expect(getLastOcrSelectionPage(normalizeOcrPageSelection([page(9), page(2)]))).toBe(9);

        expect(() => assertOcrPageSelectionWithinDocument(selection, 5)).not.toThrow();
        expect(() => assertOcrPageSelectionWithinDocument(selection, 4)).toThrow(
            new OcrPayloadValidationError('pages: page 5 is outside the document, which has 4 pages'),
        );
        expect(() => assertOcrPageSelectionWithinDocument({ kind: 'all', pageCount: 2, languages: ['eng'] }, 1)).toThrow(
            'pages: page 2 is outside the document, which has 1 page',
        );
    });

    it('accepts 1 to 4 distinct languages in order and rejects 0, >4, duplicate, or invalid codes', () => {
        expect(normalizeOcrPageSelection({ kind: 'all', pageCount: 2, languages: ['heb', 'eng', 'ell', 'rus'] })).toEqual({
            kind: 'all',
            pageCount: 2,
            languages: ['heb', 'eng', 'ell', 'rus'],
        });
        expect(normalizeOcrPageSelection([page(1, ['eng', 'rus']), page(2, ['ell', 'heb'])])).toEqual([
            page(1, ['eng', 'rus']),
            page(2, ['ell', 'heb']),
        ]);

        expect(() => normalizeOcrPageSelection({ kind: 'all', pageCount: 2, languages: [] })).toThrow(
            'Choose an OCR language to recognize',
        );
        expect(() => normalizeOcrPageSelection({ kind: 'all', pageCount: 2, languages: ['eng', 'eng'] })).toThrow(
            'Duplicate OCR language: eng',
        );
        expect(() => normalizeOcrPageSelection({ kind: 'all', pageCount: 2, languages: ['hebx'] })).toThrow(
            'Unsupported OCR language: hebx',
        );
        expect(() => normalizeOcrPageSelection({ kind: 'all', pageCount: 2, languages: ['hebx', 'eng'] })).toThrow(
            'Unsupported OCR language: hebx',
        );
        expect(() => normalizeOcrPageSelection({ kind: 'all', pageCount: 2, languages: ['eng', 'rus', 'ell', 'heb', 'deu'] })).toThrow(
            'OCR recognition accepts at most 4 languages per request',
        );
        expect(() => normalizeOcrPageSelection([page(1, ['eng', 'rus']), page(2, ['ell', 'heb']), page(3, ['deu'])])).toThrow(
            'OCR recognition accepts at most 4 languages per request',
        );
    });
});
