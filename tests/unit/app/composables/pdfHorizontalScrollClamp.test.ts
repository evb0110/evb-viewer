import {describe, expect, it} from 'vitest';
import {resolvePageBoundedHorizontalScroll} from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/resolvePageBoundedHorizontalScroll';

describe('resolvePageBoundedHorizontalScroll', () => {
    it('keeps panning inside a genuinely wide active page bounded by that page, not the document', () => {
        const result = resolvePageBoundedHorizontalScroll({
            scrollLeft: 5000,
            viewportWidth: 1000,
            pageLeft: 20,
            pageWidth: 1400,
            margin: 20,
        });

        expect(result).toEqual({
            minScrollLeft: 0,
            maxScrollLeft: 440,
            scrollLeft: 440,
            shouldLock: false,
        });
    });
});
