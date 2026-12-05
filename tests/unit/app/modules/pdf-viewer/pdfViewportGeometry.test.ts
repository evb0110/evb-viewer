import {
    resolveAnchorFromScroll,
    resolvePageIndicatorFromScroll,
    buildPageLayoutMetrics,
    getLayoutContentHeight,
    getLayoutPhysicalScrollSegment,
    resolveLayoutPhysicalScrollOrigin,
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    normalizePageMetrics,
} from '@app/modules/document-viewer/public';
import {describe, expect, it} from 'vitest';
import {getViewportVisibilityFromLayout} from '@app/modules/pdf-viewer/engine/pdf-scroll-visibility/getViewportVisibilityFromDom';
import type {IPdfPageMetric} from '@app/types/pdfUi';
import type {TPdfViewMode} from '@contracts/shared';
import {type IPdfViewportGeometry} from '@app/modules/document-viewer/layout/pdfViewportGeometry';

interface IComputePdfViewportGeometryOptions {
    revision: number;
    pages: readonly Pick<IPdfPageMetric, 'width' | 'height'>[];
    viewportWidth: number;
    viewportHeight: number;
    zoom: number;
    viewMode: TPdfViewMode;
    gap: number;
    padding: number;
}
function getRowEnd(startIndex: number, total: number, mode: TPdfViewMode) {
    if (mode === 'single' || total <= 1) {
        return startIndex;
    }
    if (mode === 'facing-first-single' && startIndex === 0) {
        return 0;
    }
    return Math.min(total - 1, startIndex + 1);
}
/** A simple eager geometry for these pure scroll and anchor projections. */
function computePdfViewportGeometry(options: IComputePdfViewportGeometryOptions): IPdfViewportGeometry {
    const scale = Math.max(0.01, options.zoom);
    const gap = Math.max(0, options.gap);
    const padding = Math.max(0, options.padding);
    const pageRects: Array<IPdfViewportGeometry['pageRects'][number]> = [];
    const rows: Array<IPdfViewportGeometry['rows'][number]> = [];
    let top = padding;
    let contentWidth = options.viewportWidth;

    for (let start = 0; start < options.pages.length;) {
        const end = getRowEnd(start, options.pages.length, options.viewMode);
        const rowPages = options.pages.slice(start, end + 1);
        const widths = rowPages.map((page) => Math.max(0, page.width * scale));
        const heights = rowPages.map((page) => Math.max(0, page.height * scale));
        const rowWidth = widths.reduce((sum, width) => sum + width, 0) + gap * (widths.length - 1);
        const rowHeight = Math.max(0, ...heights);
        let left = Math.max(padding, (options.viewportWidth - rowWidth) / 2);
        for (let offset = 0; offset < rowPages.length; offset += 1) {
            const width = widths[offset];
            const height = heights[offset];
            if (width === undefined || height === undefined) {
                continue;
            }
            pageRects[start + offset] = {
                left,
                top,
                width,
                height,
            };
            left += width + gap;
        }
        rows.push({
            startPage: start + 1,
            endPage: end + 1,
            rect: {
                left: Math.max(padding, (options.viewportWidth - rowWidth) / 2),
                top,
                width: rowWidth,
                height: rowHeight,
            },
        });
        contentWidth = Math.max(contentWidth, rowWidth + padding * 2);
        top += rowHeight + gap;
        start = end + 1;
    }

    return {
        revision: options.revision,
        insetTop: padding,
        viewportWidth: options.viewportWidth,
        viewportHeight: options.viewportHeight,
        contentWidth,
        contentHeight: Math.max(options.viewportHeight, top - (rows.length ? gap : 0) + padding),
        physicalScrollOrigin: 0,
        physicalScrollHeight: Math.max(options.viewportHeight, top - (rows.length ? gap : 0) + padding),
        pageRects,
        rows,
    };
}

describe('pdfViewportGeometry', () => {
    it('projects R1 retention, qualifying fractions and facing ties independently of the center anchor', () => {
        const mixed = computePdfViewportGeometry({
            revision: 1,
            pages: [
                {
                    width: 400,
                    height: 200,
                },
                {
                    width: 400,
                    height: 1_000,
                },
            ],
            viewportWidth: 450,
            viewportHeight: 600,
            zoom: 1,
            viewMode: 'single',
            gap: 20,
            padding: 20,
        });
        expect(
            resolveAnchorFromScroll(mixed, {
                left: 0,
                top: 20,
            }).page,
        ).toBe(2);
        expect(
            resolvePageIndicatorFromScroll(
                mixed,
                {
                    left: 0,
                    top: 20,
                },
                1,
            ),
        ).toBe(1);
        expect(
            resolvePageIndicatorFromScroll(
                mixed,
                {
                    left: 0,
                    top: 80,
                },
                1,
            ),
        ).toBe(1);
        expect(
            resolvePageIndicatorFromScroll(
                mixed,
                {
                    left: 0,
                    top: 180,
                },
                1,
            ),
        ).toBe(2);
        expect(
            resolvePageIndicatorFromScroll(
                {
                    ...mixed,
                    physicalScrollOrigin: 240,
                },
                {
                    left: 0,
                    top: 0,
                },
                1,
            ),
        ).toBe(2);
        const spread = computePdfViewportGeometry({
            revision: 2,
            pages: [
                {
                    width: 200,
                    height: 800,
                },
                {
                    width: 200,
                    height: 800,
                },
            ],
            viewportWidth: 450,
            viewportHeight: 600,
            zoom: 1,
            viewMode: 'facing',
            gap: 20,
            padding: 20,
        });
        expect(
            resolvePageIndicatorFromScroll(
                spread,
                {
                    left: 0,
                    top: 0,
                },
                2,
            ),
        ).toBe(1);
        expect(
            resolvePageIndicatorFromScroll(
                spread,
                {
                    left: 220,
                    top: 0,
                },
                1,
            ),
        ).toBe(2);
        const visibleSpread = {
            ...spread,
            viewportHeight: 1_000,
        };
        expect(
            resolvePageIndicatorFromScroll(
                visibleSpread,
                {
                    left: 0,
                    top: 0,
                },
                2,
            ),
        ).toBe(2);
    });

    const pages = [
        {
            width: 600,
            height: 800,
        },
        {
            width: 800,
            height: 600,
        },
        {
            width: 600,
            height: 1_200,
        },
    ];

    it('resolves the visible page from the session-owned physical scroll origin', () => {
        const pageMetrics = Array.from({length: 20_000}, () => ({
            width: 600,
            height: 1_000,
        }));
        const layout = buildPageLayoutMetrics({
            pageMetrics,
            totalPages: pageMetrics.length,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected segmented page layout');
        }

        const origin = resolveLayoutPhysicalScrollOrigin(layout, 10_200_020, 1_000, null);
        const visibility = getViewportVisibilityFromLayout(
            {
                clientHeight: 1_000,
                clientWidth: 1_000,
                scrollTop: 10_200_020 - origin,
                scrollLeft: 0,
            } as HTMLElement,
            pageMetrics.length,
            layout,
            origin,
        );

        expect(visibility).toEqual({
            range: {
                start: 10_001,
                end: 10_001,
            },
            mostVisiblePage: 10_001,
        });
    });

    it('builds facing rows atomically and keeps DPR outside CSS geometry', () => {
        const geometry = computePdfViewportGeometry({
            revision: 3,
            pages,
            viewportWidth: 1_400,
            viewportHeight: 800,
            zoom: 1,
            viewMode: 'facing-first-single',
            gap: 12,
            padding: 16,
        });
        expect(geometry.rows.map((row) => [row.startPage, row.endPage])).toEqual([
            [1, 1],
            [2, 3],
        ]);
        expect(geometry.pageRects).toHaveLength(3);
        const rightPage = geometry.pageRects[2]!;
        const rightPageAnchor = resolveAnchorFromScroll(geometry, {
            left: Math.max(0, rightPage.left + rightPage.width / 2 - geometry.viewportWidth / 2),
            top: rightPage.top,
        });
        expect(rightPageAnchor.page).toBe(3);
    });
});

function createPhysicalScrollLayout(mixedHeights: boolean, scale = 2) {
    const totalPages = 21_601;
    const layout = buildPageLayoutMetrics({
        pageMetrics: normalizePageMetrics({
            pageMetrics: Array.from({length: totalPages}, (_, index) => ({
                width: 595,
                height: mixedHeights && index % 3 === 1 ? 595 : 842,
            })),
            totalPages,
            fallbackWidth: 595,
            fallbackHeight: 842,
        }),
        totalPages,
        viewMode: 'single',
        scale,
        gap: 20,
        paddingTop: 20,
        paddingBottom: 20,
    });
    if (!layout) {
        throw new Error('Expected page layout');
    }
    return layout;
}

describe.each([
    {
        name: 'uniform',
        mixedHeights: false,
    },
    {
        name: 'mixed-height',
        mixedHeights: true,
    },
])('physical scroll segments with $name pages', ({mixedHeights}) => {
    const viewportHeight = 1_000;

    it('keeps the owned origin until a viewport enters an end margin and then recentres the same document offset', () => {
        const layout = createPhysicalScrollLayout(mixedHeights);
        const origin = resolveLayoutPhysicalScrollOrigin(
            layout,
            PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT + viewportHeight,
            viewportHeight,
            null,
        );
        expect(origin).toBeGreaterThan(0);
        for (const top of [
            origin + viewportHeight,
            origin + PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT / 2,
            origin + PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT - 2 * viewportHeight,
        ]) {
            expect(resolveLayoutPhysicalScrollOrigin(layout, top, viewportHeight, origin)).toBe(origin);
        }

        for (const top of [origin + viewportHeight - 1, origin + PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT - 2 * viewportHeight + 1]) {
            const nextOrigin = resolveLayoutPhysicalScrollOrigin(layout, top, viewportHeight, origin);
            if (top < origin + viewportHeight) {
                expect(nextOrigin).toBeLessThan(origin);
            } else {
                expect(nextOrigin).toBeGreaterThan(origin);
            }
            const physicalTop = top - nextOrigin;
            expect(physicalTop).toBeGreaterThanOrEqual(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT / 2);
            expect(physicalTop).toBeLessThan(
                PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT / 2 + layout.base.maxPageHeight * layout.scale + layout.gap,
            );
            expect(resolveLayoutPhysicalScrollOrigin(layout, top, viewportHeight, nextOrigin)).toBe(nextOrigin);
        }
    });

    it('reaches both document endpoints and ends the last whole-row segment exactly at the content height', () => {
        const layout = createPhysicalScrollLayout(mixedHeights);
        const contentHeight = getLayoutContentHeight(layout);
        const lastOrigin = resolveLayoutPhysicalScrollOrigin(layout, contentHeight - viewportHeight, viewportHeight, 0);
        const last = getLayoutPhysicalScrollSegment(layout, lastOrigin);
        if (!last) {
            throw new Error('Expected last physical scroll segment');
        }
        expect(last.origin + last.height).toBe(contentHeight);
        expect(last.lastPage).toBe(layout.base.totalPages);
        expect(last.height).toBeGreaterThan(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT);
        expect(last.height).toBeLessThan(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT + layout.base.maxPageHeight * layout.scale + layout.gap);
        expect(resolveLayoutPhysicalScrollOrigin(layout, contentHeight - viewportHeight, viewportHeight, lastOrigin)).toBe(lastOrigin);

        const firstOrigin = resolveLayoutPhysicalScrollOrigin(layout, 0, viewportHeight, lastOrigin);
        expect(firstOrigin).toBe(0);
        expect(getLayoutPhysicalScrollSegment(layout, firstOrigin)?.firstPage).toBe(1);
        expect(resolveLayoutPhysicalScrollOrigin(layout, 0, viewportHeight, firstOrigin)).toBe(0);
    });
});
