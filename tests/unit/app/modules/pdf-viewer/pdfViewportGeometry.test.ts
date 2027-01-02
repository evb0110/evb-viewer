import {
    resolveAnchorFromScroll,
    resolvePageIndicatorFromScroll,
    resolveScrollForAnchor,
    buildPageLayoutMetrics,
    createPdfViewportGeometryFromLayout,
    getLayoutContentHeight,
    getLayoutPhysicalScrollSegment,
    resolveLayoutPhysicalScrollOrigin,
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    normalizePageMetrics,
} from '@app/modules/document-viewer/public';
import { describe, expect, it } from 'vitest';
import edges from '../../../../../desktop/tests/fixtures/page-indicator-edges.json';
import {
    getViewportVisibilityFromLayout,
    getViewportVisibilityFromDom,
} from '@app/modules/pdf-viewer/engine/pdf-scroll-visibility/getViewportVisibilityFromDom';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import type { TPdfViewMode } from '@contracts/shared';
import type { IPdfViewportGeometry } from '@app/modules/document-viewer/layout/pdfViewportGeometry';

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
    it.each([...edges.map((edge) => ({ ...edge, facing: false })), { height: 100, top: 400, page: 10, facing: true }])(
        'chooses page $page at scroll $top with height $height',
        ({ height, top, page, facing }) => {
            const pages = Array.from({ length: 10 }, () => ({ width: 180, height: 100 }));
            const options = { gap: 0, viewMode: facing ? ('facing' as const) : ('single' as const) };
            const geometry = computePdfViewportGeometry({
                ...options,
                revision: 1,
                pages,
                viewportWidth: 180,
                viewportHeight: height,
                zoom: 1,
                padding: 0,
            });
            const layout = buildPageLayoutMetrics({
                ...options,
                pageMetrics: pages,
                totalPages: 10,
                scale: 1,
                paddingTop: 0,
                paddingBottom: 0,
            });
            const container = Object.assign(Object.create(null), {
                clientWidth: 180,
                clientHeight: height,
                scrollWidth: facing ? 360 : 180,
                scrollHeight: geometry.contentHeight,
                scrollLeft: 0,
                scrollTop: top,
                querySelectorAll: () =>
                    pages.map((_, i) => ({
                        dataset: { page: String(i + 1) },
                        classList: { contains: () => false },
                        offsetTop: geometry.pageRects[i]!.top,
                        offsetLeft: geometry.pageRects[i]!.left,
                        offsetWidth: 180,
                        offsetHeight: 100,
                    })),
            });
            expect(resolvePageIndicatorFromScroll(geometry, { left: 0, top }, 9)).toBe(page);
            if (facing) {
                expect(getViewportVisibilityFromDom(container, 10).range).toEqual({ start: 9, end: 9 });
                expect(getViewportVisibilityFromLayout(container, 10, layout)?.range).toEqual({ start: 9, end: 9 });
            }
            expect(getViewportVisibilityFromLayout(container, 10, layout)?.mostVisiblePage).toBe(page);
            expect(getViewportVisibilityFromDom(container, 10).mostVisiblePage).toBe(page);
        },
    );

    it('projects page and viewport coverage with reading-order ties independently of the center anchor', () => {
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
        ).toBe(1);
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

    it('holds an off-centre divider point when zoom adds or removes a horizontal scrollbar', () => {
        const anchor = {
            page: 1,
            pageXFraction: 0.5,
            pageYFraction: 1,
            viewportXFraction: 0.5,
            viewportYFraction: 0.75,
            affinity: 'center',
            rowGapFraction: 0.25,
            pointerY: 450,
        } as const;
        for (const [scale, height] of [
            [1, 600],
            [2, 585],
        ] as const) {
            const layout = buildPageLayoutMetrics({
                pageMetrics: pages,
                totalPages: pages.length,
                viewMode: 'single',
                scale,
                gap: 20,
                scaleRowGap: true,
                paddingTop: 20,
            })!;
            const geometry = createPdfViewportGeometryFromLayout(layout, { width: 800, height }, 1);
            const { top } = resolveScrollForAnchor(geometry, anchor);
            const first = geometry.pageRects[0]!;
            expect(first.top + first.height + 5 * scale - top).toBe(450);
        }
    });

    it('keeps a scaled divider, not the top padding, above a start-aligned later page', () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: pages,
            totalPages: pages.length,
            viewMode: 'single',
            scale: 0.5,
            gap: 20,
            scaleRowGap: true,
            paddingTop: 20,
        })!;
        const geometry = createPdfViewportGeometryFromLayout(layout, { width: 800, height: 600, navigationTopInset: 48 }, 1);
        const start = (page: number) =>
            resolveScrollForAnchor(geometry, {
                page,
                pageXFraction: 0.5,
                pageYFraction: 0,
                viewportXFraction: 0.5,
                viewportYFraction: 0,
                affinity: 'start',
            }).top;
        const first = geometry.pageRects[0]!;
        const second = geometry.pageRects[1]!;
        // The previous page ends exactly at the topbar inset.
        expect(first.top + first.height - start(2)).toBe(48);
        expect(second.top - start(2)).toBe(48 + 10);
        expect(start(1)).toBe(0);
    });

    it('resolves the visible page from the session-owned physical scroll origin', () => {
        const pageMetrics = Array.from({ length: 20_000 }, () => ({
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

    it('centers mixed-width pages on one track centerline and bounds anchor scrollLeft to visible rows', () => {
        const mixedPages = [
            { width: 560, height: 1000 }, // narrow page 1 (fitting at 53%, slightly overflowing at 63%)
            { width: 440, height: 1000 }, // narrower page 2
            { width: 1312, height: 900 }, // wide page 3 (off-screen while viewing page 1)
        ];

        // At 53% zoom on a 360px viewport: page 1 (296.8px + 32px = 328.8px) fits,
        // while off-screen page 3 (695.36px + 32px = 727.36px) sets contentWidth.
        const layout53 = buildPageLayoutMetrics({
            pageMetrics: mixedPages,
            totalPages: mixedPages.length,
            viewMode: 'single',
            scale: 0.53,
            gap: 16,
            paddingTop: 16,
            paddingBottom: 16,
        })!;
        const geometry53 = createPdfViewportGeometryFromLayout(layout53, { width: 360, height: 500, paddingInline: 16 }, 1, 0);
        const trackCenter53 = geometry53.contentWidth / 2;
        for (const rect of geometry53.pageRects) {
            expect(rect.left + rect.width / 2).toBeCloseTo(trackCenter53, 4);
        }

        // Off-center pinch on fitting page 1 still centers scrollLeft at (contentWidth - viewportWidth) / 2.
        const scroll53 = resolveScrollForAnchor(geometry53, {
            page: 1,
            pageXFraction: 0.85,
            pageYFraction: 0.4,
            viewportXFraction: 0.25,
            viewportYFraction: 0.4,
            affinity: 'center',
        });
        expect(scroll53.left).toBeCloseTo((geometry53.contentWidth - 360) / 2, 4);

        // At 63% zoom: page 1 (352.8px + 32px = 384.8px) slightly overflows 360px,
        // while off-screen page 3 (826.56px + 32px = 858.56px) sets a much wider track.
        const layout63 = buildPageLayoutMetrics({
            pageMetrics: mixedPages,
            totalPages: mixedPages.length,
            viewMode: 'single',
            scale: 0.63,
            gap: 16,
            paddingTop: 16,
            paddingBottom: 16,
        })!;
        const geometry63 = createPdfViewportGeometryFromLayout(layout63, { width: 360, height: 500, paddingInline: 16 }, 2, 0);
        const page1Rect63 = geometry63.pageRects[0]!;
        const page1MinLeft = page1Rect63.left - 16;
        const page1MaxLeft = page1Rect63.left + page1Rect63.width + 16 - 360;
        expect(page1MinLeft).toBeGreaterThan(200);
        expect(page1MaxLeft - page1MinLeft).toBeCloseTo(352.8 + 32 - 360, 4);

        // Extreme left/right anchors on page 1 clamp strictly to page 1's bounds, never empty track space.
        const scroll63Right = resolveScrollForAnchor(geometry63, {
            page: 1,
            pageXFraction: 1,
            pageYFraction: 0.3,
            viewportXFraction: 0.1,
            viewportYFraction: 0.3,
            affinity: 'center',
        });
        expect(scroll63Right.left).toBeCloseTo(page1MaxLeft, 4);

        const scroll63Left = resolveScrollForAnchor(geometry63, {
            page: 1,
            pageXFraction: 0,
            pageYFraction: 0.3,
            viewportXFraction: 0.9,
            viewportYFraction: 0.3,
            affinity: 'center',
        });
        expect(scroll63Left.left).toBeCloseTo(page1MinLeft, 4);
    });

    it('keeps a zoomed-out page on the viewport edges it filled before the zoom', () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 3 }, () => ({ width: 600, height: 800 })),
            totalPages: 3,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        })!;
        const geometry = createPdfViewportGeometryFromLayout(layout, { width: 700, height: 1_000, paddingInline: 20 }, 0, 0);
        const page2 = geometry.pageRects[1]!;
        const centrePoint = (pageYFraction: number) =>
            ({
                page: 2,
                pageXFraction: 0.5,
                pageYFraction,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
                affinity: 'center',
            }) as const;

        // The centre point alone pulls page 1 in above page 2.
        expect(resolveScrollForAnchor(geometry, centrePoint(0.3)).top).toBe(page2.top + 240 - 500);
        // Page 2 filled the top edge: its top stays at the gutter.
        expect(resolveScrollForAnchor(geometry, centrePoint(0.3), { top: true, bottom: false }).top).toBe(page2.top - 20);
        // Page 2 filled the bottom edge: its bottom stays at the bottom gutter.
        expect(resolveScrollForAnchor(geometry, centrePoint(0.8), { top: false, bottom: true }).top).toBe(page2.top + 800 + 20 - 1_000);
        // Page 2 filled the viewport and now fits: it sits at the top, as page navigation places it.
        expect(resolveScrollForAnchor(geometry, centrePoint(0.8), { top: true, bottom: true }).top).toBe(page2.top - 20);
    });
});

function createPhysicalScrollLayout(mixedHeights: boolean, scale = 2) {
    const totalPages = 21_601;
    const layout = buildPageLayoutMetrics({
        pageMetrics: normalizePageMetrics({
            pageMetrics: Array.from({ length: totalPages }, (_, index) => ({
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
])('physical scroll segments with $name pages', ({ mixedHeights }) => {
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

    it('matches scrollWidth visibility when trackExtentPx is supplied without reading container.scrollWidth', () => {
        const mixedPages = [
            { width: 400, height: 800 },
            { width: 1_200, height: 800 },
            { width: 600, height: 800 },
        ];
        const layout = buildPageLayoutMetrics({
            pageMetrics: mixedPages,
            totalPages: mixedPages.length,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected mixed-width page layout');
        }
        const computedTrackExtent = Math.max(800, 1_200 + 40);
        let scrollWidthReads = 0;
        const container = {
            clientHeight: 800,
            clientWidth: 800,
            scrollTop: 820,
            scrollLeft: 220,
            get scrollWidth() {
                scrollWidthReads += 1;
                return computedTrackExtent;
            },
        } as unknown as HTMLElement;

        const withTrackExtent = getViewportVisibilityFromLayout(container, mixedPages.length, layout, 0, {
            trackExtentPx: computedTrackExtent,
        });
        expect(scrollWidthReads).toBe(0);

        const withDomScrollWidth = getViewportVisibilityFromLayout(container, mixedPages.length, layout, 0);
        expect(scrollWidthReads).toBe(1);
        expect(withTrackExtent).toEqual(withDomScrollWidth);
    });

    it('mirrors two-page pairs for right-to-left books while leaving single, cover, and last odd pages centered', () => {
        for (const viewMode of ['single', 'facing', 'facing-first-single'] as const) {
            for (const count of [1, 4, 5]) {
                const pages = Array.from({ length: count }, (_v, i) => ({ width: 400 + (i + 1) * 10, height: 600 }));
                const makeGeometry = (rightToLeft: boolean) => {
                    const layout = buildPageLayoutMetrics({
                        pageMetrics: pages,
                        totalPages: count,
                        viewMode,
                        rightToLeft,
                        scale: 1,
                        gap: 20,
                        paddingTop: 20,
                        paddingBottom: 20,
                    });
                    return createPdfViewportGeometryFromLayout(layout!, { width: 1_200, height: 700, paddingInline: 20 }, 1);
                };
                const ltr = makeGeometry(false);
                const rtl = makeGeometry(true);
                expect(rtl.rows.length).toBe(ltr.rows.length);
                for (let r = 0; r < ltr.rows.length; r += 1) {
                    const ltrRow = ltr.rows[r]!;
                    const rtlRow = rtl.rows[r]!;
                    expect(rtlRow.rect).toEqual(ltrRow.rect);
                    if (ltrRow.startPage === ltrRow.endPage) {
                        expect(rtl.pageRects[ltrRow.startPage - 1]).toEqual(ltr.pageRects[ltrRow.startPage - 1]);
                    } else {
                        const ltrFirst = ltr.pageRects[ltrRow.startPage - 1]!;
                        const ltrSecond = ltr.pageRects[ltrRow.endPage - 1]!;
                        const rtlFirst = rtl.pageRects[ltrRow.startPage - 1]!;
                        const rtlSecond = rtl.pageRects[ltrRow.endPage - 1]!;
                        expect(rtlSecond.left).toBe(ltrFirst.left);
                        expect(rtlFirst.left).toBe(ltrSecond.left + ltrSecond.width - ltrFirst.width);
                        expect(rtlFirst.left).toBeGreaterThan(rtlSecond.left);
                    }
                }
            }
        }
    });
});
