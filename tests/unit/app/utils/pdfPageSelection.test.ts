import { describe, expect, it } from 'vitest';
import { normalizeSelectedPageNumbers, shouldSelectPageFromThumbnailClick } from '@app/utils/pdfPageSelection';

describe('pdf page selection helpers', () => {
    it('normalizes selected pages by removing duplicates and invalid pages', () => {
        expect(normalizeSelectedPageNumbers([4, 2, 2, 0, 3.5, 6, 1], 4)).toEqual([1, 2, 4]);
    });

    it('treats plain thumbnail clicks as navigation-only', () => {
        expect(
            shouldSelectPageFromThumbnailClick({
                shiftKey: false,
                metaKey: false,
                ctrlKey: false,
            }),
        ).toBe(false);
    });

    it.each([{ shiftKey: true }, { metaKey: true }, { ctrlKey: true }])(
        'selects pages from thumbnail clicks with selection modifier %#',
        (modifiers) => {
            expect(shouldSelectPageFromThumbnailClick(modifiers)).toBe(true);
        },
    );
});
