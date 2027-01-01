import { describe, expect, it } from 'vitest';
import {
    resolveDocumentContinuousScrollGeometry,
    resolveDocumentContinuousScrollWindow,
    resolveDocumentVisiblePageForIndicator,
} from '@app/modules/document-viewer/viewport/resolveDocumentContinuousScrollWindow';

describe('resolveDocumentContinuousScrollWindow', () => {
    const pageHeights = Array.from({ length: 12 }, () => 100);

    it('returns an anchored fallback window when the viewport has no height', () => {
        expect(
            resolveDocumentContinuousScrollWindow({
                currentPage: 10,
                pageGapPx: 10,
                pageHeights,
                renderMarginPages: 3,
                scrollTop: 0,
                totalPages: 12,
                viewportHeight: 0,
                overscanViewports: 2,
            }),
        ).toEqual({
            start: 7,
            end: 12,
            mostVisiblePage: 10,
            pageNumbers: [7, 8, 9, 10, 11, 12],
        });
    });

    it('resolves the visible page and render margin from page geometry', () => {
        expect(
            resolveDocumentContinuousScrollWindow({
                currentPage: 5,
                pageGapPx: 10,
                pageHeights,
                renderMarginPages: 1,
                scrollTop: 125,
                totalPages: 12,
                viewportHeight: 100,
                overscanViewports: 1,
            }),
        ).toEqual({
            start: 1,
            end: 3,
            mostVisiblePage: 2,
            pageNumbers: [1, 2, 3],
        });
    });

    it('names a visible page for the indicator, never a nearer page wholly offscreen', () => {
        const geometry = resolveDocumentContinuousScrollGeometry({
            pageGapPx: 16,
            pageHeights: [10_000, 100],
            totalPages: 2,
        });

        expect(
            resolveDocumentVisiblePageForIndicator({
                currentPage: 2,
                pageLayouts: geometry.pageTops.map((top, index) => ({
                    top,
                    height: geometry.pageHeights[index]!,
                    width: 100,
                })),
                scrollLeft: 0,
                viewportWidth: 500,
                scrollTop: 9_000,
                totalPages: 2,
                viewportHeight: 500,
            }),
        ).toBe(1);
    });

    it('does not retain a page outside the horizontal viewport', () => {
        expect(
            resolveDocumentVisiblePageForIndicator({
                currentPage: 1,
                pageLayouts: [
                    {
                        left: 200,
                        top: 20,
                        height: 100,
                        width: 100,
                    },
                    {
                        left: 20,
                        top: 140,
                        height: 100,
                        width: 1000,
                    },
                ],
                scrollTop: 0,
                scrollLeft: 400,
                viewportHeight: 500,
                viewportWidth: 500,
                totalPages: 2,
            }),
        ).toBe(2);
    });

    it('keeps the lower page on an area tie and returns null for a gap with no pixels', () => {
        const pageLayouts = [
            {
                top: 0,
                left: 0,
                height: 100,
                width: 100,
            },
            {
                top: 0,
                left: 120,
                height: 100,
                width: 100,
            },
        ];
        const viewport = {
            pageLayouts,
            scrollTop: 50,
            scrollLeft: 0,
            viewportHeight: 20,
            viewportWidth: 500,
            totalPages: 2,
        };
        expect(
            resolveDocumentVisiblePageForIndicator({
                ...viewport,
                currentPage: 2,
            }),
        ).toBe(1);
        expect(
            resolveDocumentVisiblePageForIndicator({
                ...viewport,
                currentPage: 2,
                scrollTop: 110,
            }),
        ).toBeNull();
    });

    it('matches PDF pageVisibilityScore and atDocumentEnd on mixed-size pages', () => {
        // Tall zoomed page 1 fills 67% of the viewport while shorter page 2 only fills 31%.
        // Using pageVisibilityScore (not raw visible/pageArea fraction) keeps page 1 active.
        expect(
            resolveDocumentVisiblePageForIndicator({
                currentPage: 1,
                pageLayouts: [
                    { top: 0, left: 0, height: 2000, width: 500 },
                    { top: 2016, left: 0, height: 400, width: 500 },
                    { top: 2432, left: 0, height: 1000, width: 500 },
                ],
                scrollTop: 1600,
                scrollLeft: 0,
                viewportHeight: 600,
                viewportWidth: 500,
                totalPages: 3,
            }),
        ).toBe(1);

        // At document end, switches to the final page even when currentPage stays fully visible.
        expect(
            resolveDocumentVisiblePageForIndicator({
                currentPage: 2,
                pageLayouts: [
                    { top: 0, left: 0, height: 100, width: 500 },
                    { top: 116, left: 0, height: 400, width: 500 },
                    { top: 532, left: 0, height: 100, width: 500 },
                ],
                scrollTop: 100,
                scrollLeft: 0,
                viewportHeight: 532,
                viewportWidth: 500,
                totalPages: 3,
            }),
        ).toBe(3);
    });
});
