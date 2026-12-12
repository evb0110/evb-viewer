// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { getCurrentSpreadRenderedBoundsFromDom } from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/getCurrentSpreadRenderedBoundsFromDom';
import { resolveHorizontalScrollClampForActiveSpread } from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/resolveHorizontalScrollClampForActiveSpread';
import { resolvePageBoundedHorizontalScroll } from '@app/modules/pdf-viewer/engine/pdf-horizontal-scroll-clamp/resolvePageBoundedHorizontalScroll';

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

    it('subtracts container clientLeft from DOM spread bounds under classic both-edges scrollbar gutters', () => {
        const container = document.createElement('div');
        Object.defineProperties(container, {
            clientLeft: { configurable: true, value: 15 },
            clientWidth: { configurable: true, value: 1410 },
            scrollLeft: { configurable: true, value: 0, writable: true },
        });
        vi.spyOn(container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 1440, 800));

        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '500';
        // 15px left gutter (clientLeft) + 20px page gutter = 35px visual left.
        vi.spyOn(page, 'getBoundingClientRect').mockReturnValue(new DOMRect(35, 20, 1370, 1773));
        container.append(page);

        const bounds = getCurrentSpreadRenderedBoundsFromDom({
            container,
            pageNumber: requirePageNumber(500),
            viewMode: 'single',
            totalPages: 1200,
        });
        expect(bounds).toEqual({
            left: 20,
            width: 1370,
        });

        const clamp = resolveHorizontalScrollClampForActiveSpread({
            container,
            fitMode: 'width',
            pageNumber: requirePageNumber(500),
            viewMode: 'single',
            numPages: 1200,
            basePageWidth: 612,
            basePageHeight: 792,
            pageWidths: [],
            effectiveScale: 1370 / 612,
            scaledMargin: 20,
            epsilon: 1.5,
        });
        expect(clamp).toEqual({
            minScrollLeft: 0,
            maxScrollLeft: 0,
            scrollLeft: 0,
            shouldLock: true,
        });
    });
});
