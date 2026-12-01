import {describe, expect, it} from 'vitest';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {IOcrSearchablePdfPage} from '@contracts/electronApiOcr';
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
    it('finds the last page for every selection shape', () => {
        expect(getLastOcrSelectionPage([page(4), page(9)])).toBe(9);
        expect(getLastOcrSelectionPage({kind: 'all', pageCount: 12, languages: ['eng']})).toBe(12);
        expect(getLastOcrSelectionPage({kind: 'range', firstPage: 3, lastPage: 7, languages: ['eng']})).toBe(7);
        expect(
            getLastOcrSelectionPage({
                kind: 'ranges',
                ranges: [
                    {firstPage: 2, lastPage: 4},
                    {firstPage: 10, lastPage: 11},
                ],
                languages: ['eng'],
            }),
        ).toBe(11);
        expect(getLastOcrSelectionPage({kind: 'pages', pages: [page(6)]})).toBe(6);
        expect(getLastOcrSelectionPage([])).toBe(0);
    });

    it('ends a normalized selection on its highest page, so the document bound checks that page', () => {
        const selection = normalizeOcrPageSelection({
            kind: 'ranges',
            ranges: [
                {firstPage: 4, lastPage: 5},
                {firstPage: 1, lastPage: 2},
            ],
            languages: ['eng'],
        });
        expect(getLastOcrSelectionPage(selection)).toBe(5);
        expect(getLastOcrSelectionPage(normalizeOcrPageSelection([page(9), page(2)]))).toBe(9);

        expect(() => assertOcrPageSelectionWithinDocument(selection, 5)).not.toThrow();
        expect(() => assertOcrPageSelectionWithinDocument(selection, 4)).toThrow(
            new OcrPayloadValidationError('pages: page 5 is outside the document, which has 4 pages'),
        );
        expect(() => assertOcrPageSelectionWithinDocument({kind: 'all', pageCount: 2, languages: ['eng']}, 1)).toThrow(
            'pages: page 2 is outside the document, which has 1 page',
        );
    });

    it('accepts 1 to 4 distinct languages in order and rejects 0, >4, duplicate, or invalid codes', () => {
        expect(normalizeOcrPageSelection({kind: 'all', pageCount: 2, languages: ['heb', 'eng', 'ell', 'rus']})).toEqual({
            kind: 'all',
            pageCount: 2,
            languages: ['heb', 'eng', 'ell', 'rus'],
        });
        expect(normalizeOcrPageSelection([page(1, ['eng', 'rus']), page(2, ['ell', 'heb'])])).toEqual([
            page(1, ['eng', 'rus']),
            page(2, ['ell', 'heb']),
        ]);

        expect(() => normalizeOcrPageSelection({kind: 'all', pageCount: 2, languages: []})).toThrow('Choose an OCR language to recognize');
        expect(() => normalizeOcrPageSelection({kind: 'all', pageCount: 2, languages: ['eng', 'eng']})).toThrow(
            'Duplicate OCR language: eng',
        );
        expect(() => normalizeOcrPageSelection({kind: 'all', pageCount: 2, languages: ['hebx']})).toThrow('Unsupported OCR language: hebx');
        expect(() => normalizeOcrPageSelection({kind: 'all', pageCount: 2, languages: ['hebx', 'eng']})).toThrow(
            'Unsupported OCR language: hebx',
        );
        expect(() => normalizeOcrPageSelection({kind: 'all', pageCount: 2, languages: ['eng', 'rus', 'ell', 'heb', 'deu']})).toThrow(
            'OCR recognition accepts at most 4 languages per request',
        );
        expect(() => normalizeOcrPageSelection([page(1, ['eng', 'rus']), page(2, ['ell', 'heb']), page(3, ['deu'])])).toThrow(
            'OCR recognition accepts at most 4 languages per request',
        );
    });
});
