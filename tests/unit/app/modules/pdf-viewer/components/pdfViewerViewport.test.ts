// @vitest-environment happy-dom

import { beforeEach, describe, expect, it } from 'vitest';
import {
    flattenPdfVirtualPageSegments,
    groupPdfVirtualPageItems,
} from '@app/modules/pdf-viewer/runtime/composables/flattenPdfVirtualPageSegments';

describe('PdfViewerViewport virtual page identity', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
    });

    it('keeps facing-first-single standalone pages out of adjacent rows', () => {
        const items = flattenPdfVirtualPageSegments([
            {
                start: 1,
                end: 6,
                key: '1:6',
                pages: [1, 2, 3, 4, 5, 6],
                spacerBeforeStyle: null,
            },
        ]);

        const rows = groupPdfVirtualPageItems(items, {
            isFacingMode: true,
            isSpreadSingle: (page) => page === 1 || page === 6,
        });

        expect(rows.map((item) => (item.kind === 'row' ? item.pages.map((page) => page.page) : item.kind))).toEqual([
            [1],
            [2, 3],
            [4, 5],
            [6],
        ]);
    });
});
