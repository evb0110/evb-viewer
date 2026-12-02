import {requirePageIndex} from '@contracts/pageNumbers';
import {describe, expect, it, vi} from 'vitest';
import type {IPdfPageMetric} from '@app/types/pdfUi';
import {
    buildPageLayoutMetrics,
    createPdfViewportGeometryFromLayout,
    doesPdfFitHeightReserveHorizontalScrollbar,
    getLayoutContentHeight,
    getLayoutContentWidth,
    getLayoutPageHeight,
    getLayoutPageScale,
    getLayoutPageWidth,
    getLayoutRowHeight,
    getLayoutRowScale,
    getLayoutRowTop,
    normalizePageMetrics,
    resolveFitAvailableHeight,
    resolveFitHeightRowScale,
    resolvePdfFitHeightTrackOverflowSummary,
    resolveWholePageRowFit,
    readArrivedViewportClientSize,
} from '@app/modules/document-viewer/public';

describe('resolveFitLayout and per-row continuous Fit Height metrics', () => {
    it('computes exact per-row Fit Height scales, tops, heights, and unified content width on mixed sizes', () => {
        const metrics = [
            {width: 180, height: 260}, // small cover
            {width: 438, height: 632}, // ~2.43x body
            {width: 1100, height: 500}, // wide fold-out
        ];
        const targetRowHeight = 600;
        const layout = buildPageLayoutMetrics({
            pageMetrics: metrics,
            totalPages: metrics.length,
            viewMode: 'single',
            scale: 1,
            rowScaleMode: 'fit-height',
            targetRowHeight,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        })!;

        expect(getLayoutRowScale(layout, 0)).toBeCloseTo(600 / 260, 6);
        expect(getLayoutRowScale(layout, 1)).toBeCloseTo(600 / 632, 6);
        expect(getLayoutRowScale(layout, 2)).toBeCloseTo(600 / 500, 6);

        expect(getLayoutRowHeight(layout, 0)).toBeCloseTo(600, 6);
        expect(getLayoutRowHeight(layout, 1)).toBeCloseTo(600, 6);
        expect(getLayoutRowHeight(layout, 2)).toBeCloseTo(600, 6);

        expect(getLayoutRowTop(layout, 0)).toBeCloseTo(20, 6);
        expect(getLayoutRowTop(layout, 1)).toBeCloseTo(640, 6);
        expect(getLayoutRowTop(layout, 2)).toBeCloseTo(1260, 6);
        expect(getLayoutContentHeight(layout)).toBeCloseTo(20 + 600 * 3 + 20 * 2 + 20, 6);

        const expectedFoldoutWidth = 1100 * (600 / 500);
        expect(getLayoutPageWidth(layout, requirePageIndex(2))).toBeCloseTo(expectedFoldoutWidth, 6);
        expect(getLayoutContentWidth(layout, 900, 20)).toBeCloseTo(expectedFoldoutWidth + 40, 6);

        const geometry = createPdfViewportGeometryFromLayout(layout, {width: 900, height: 640, paddingInline: 20}, 1, 0);
        expect(geometry.contentWidth).toBeCloseTo(expectedFoldoutWidth + 40, 6);
    });

    it('handles clamped rows at both the 1000% ceiling and 10% floor accurately in F2 prefixes', () => {
        const metrics = [
            {width: 40, height: 40}, // 600/40 = 15 -> clamps to 10 (height 400)
            {width: 500, height: 600}, // unclamped -> 1.0 (height 600)
            {width: 5000, height: 8000}, // 600/8000 = 0.075 -> clamps to 0.10 (height 800)
            {width: 500, height: 300}, // unclamped -> 2.0 (height 600)
        ];
        const layout = buildPageLayoutMetrics({
            pageMetrics: metrics,
            totalPages: metrics.length,
            viewMode: 'single',
            scale: 1,
            rowScaleMode: 'fit-height',
            targetRowHeight: 600,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        })!;

        expect(getLayoutRowScale(layout, 0)).toBe(10);
        expect(getLayoutRowScale(layout, 2)).toBe(0.1);

        expect(getLayoutRowHeight(layout, 0)).toBeCloseTo(400, 6);
        expect(getLayoutRowHeight(layout, 1)).toBeCloseTo(600, 6);
        expect(getLayoutRowHeight(layout, 2)).toBeCloseTo(800, 6);
        expect(getLayoutRowHeight(layout, 3)).toBeCloseTo(600, 6);

        expect(getLayoutRowTop(layout, 0)).toBeCloseTo(20, 6);
        expect(getLayoutRowTop(layout, 1)).toBeCloseTo(20 + 400 + 20, 6);
        expect(getLayoutRowTop(layout, 2)).toBeCloseTo(20 + 400 + 20 + 600 + 20, 6);
        expect(getLayoutRowTop(layout, 3)).toBeCloseTo(20 + 400 + 20 + 600 + 20 + 800 + 20, 6);
        expect(getLayoutContentHeight(layout)).toBeCloseTo(20 + 400 + 600 + 800 + 600 + 3 * 20 + 20, 6);
    });

    it('shares one row scale across unequal facing leaves in continuous Fit Height', () => {
        const metrics = [
            {width: 200, height: 300}, // cover (row 0, single)
            {width: 400, height: 600}, // row 1 left
            {width: 500, height: 900}, // row 1 right (taller -> sets row scale)
        ];
        const layout = buildPageLayoutMetrics({
            pageMetrics: metrics,
            totalPages: metrics.length,
            viewMode: 'facing-first-single',
            scale: 1,
            rowScaleMode: 'fit-height',
            targetRowHeight: 600,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        })!;

        expect(getLayoutPageScale(layout, requirePageIndex(0))).toBeCloseTo(2, 6);
        expect(getLayoutPageScale(layout, requirePageIndex(1))).toBeCloseTo(600 / 900, 6);
        expect(getLayoutPageScale(layout, requirePageIndex(2))).toBeCloseTo(600 / 900, 6);
        expect(getLayoutPageHeight(layout, requirePageIndex(1))).toBeCloseTo(400, 6);
        expect(getLayoutPageHeight(layout, requirePageIndex(2))).toBeCloseTo(600, 6);
    });

    it('evaluates F2 sparse per-row Fit Height on 21,601 pages with clamped overrides in O(log K)', () => {
        const totalPages = 21_601;
        const sparse: IPdfPageMetric[] = [];
        sparse[0] = {width: 50, height: 40}; // clamped at 10x -> height 400
        sparse[21_600] = {width: 4000, height: 8000}; // clamped at 0.1x -> height 800
        const normalized = normalizePageMetrics({
            pageMetrics: sparse,
            totalPages,
            fallbackWidth: 600,
            fallbackHeight: 800,
            viewRotation: 0,
        });
        const targetRowHeight = 600;
        const layout = buildPageLayoutMetrics({
            pageMetrics: normalized,
            totalPages,
            viewMode: 'single',
            scale: 1,
            rowScaleMode: 'fit-height',
            targetRowHeight,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        })!;

        expect(layout.base.isSparse).toBe(true);
        expect(getLayoutRowTop(layout, 0)).toBeCloseTo(20, 6);
        expect(getLayoutRowTop(layout, 1)).toBeCloseTo(20 + 400 + 20, 6);
        // Sparse nearest-neighbor estimates split at midpoint 10_801:
        // rows 0..10_800 use page 0's estimate (40pt -> clamped 400px),
        // rows 10_801..21_600 use page 21_600's estimate (8000pt -> clamped 800px).
        const expectedLastRowTop = 20 + 10_801 * 400 + (21_600 - 10_801) * 800 + 21_600 * 20;
        expect(getLayoutRowTop(layout, 21_600)).toBeCloseTo(expectedLastRowTop, 3);
        expect(getLayoutContentHeight(layout)).toBeCloseTo(expectedLastRowTop + 800 + 20, 3);
    });

    it('computes exact track-wide Fit Height horizontal overflow reservation including 10% and 1000% clamps', () => {
        const portraitOnly = [
            {width: 180, height: 260},
            {width: 438, height: 632},
        ];
        const portraitSummary = resolvePdfFitHeightTrackOverflowSummary({
            metrics: portraitOnly,
            viewMode: 'single',
            totalPages: portraitOnly.length,
            rawWidth: 900,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(portraitSummary, resolveFitAvailableHeight(640))).toBe(false);

        const withFoldout = [
            {width: 180, height: 260},
            {width: 1100, height: 500},
        ];
        const foldoutSummary = resolvePdfFitHeightTrackOverflowSummary({
            metrics: withFoldout,
            viewMode: 'single',
            totalPages: withFoldout.length,
            rawWidth: 900,
        });
        // Fold-out critical height = (900 - 40) * 500 / 1100 = 390.9px; at available 600px it overflows.
        expect(doesPdfFitHeightReserveHorizontalScrollbar(foldoutSummary, resolveFitAvailableHeight(640))).toBe(true);
        expect(doesPdfFitHeightReserveHorizontalScrollbar(foldoutSummary, 350)).toBe(false);

        // 10% floor forced overflow: 9000pt wide sheet in 800px viewport needs 900px > 760px even at 0.1x.
        const giantSheet = resolvePdfFitHeightTrackOverflowSummary({
            metrics: [{width: 9000, height: 1000}],
            viewMode: 'single',
            totalPages: 1,
            rawWidth: 800,
        });
        expect(giantSheet.alwaysOverflows).toBe(true);
        expect(doesPdfFitHeightReserveHorizontalScrollbar(giantSheet, 100)).toBe(true);

        // 1000% ceiling non-overflow: 100pt wide x 10pt tall in 1200px viewport caps at 1000px <= 1160px.
        const tinyBanner = resolvePdfFitHeightTrackOverflowSummary({
            metrics: [{width: 100, height: 10}],
            viewMode: 'single',
            totalPages: 1,
            rawWidth: 1200,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(tinyBanner, 1000)).toBe(false);

        // Overflow above 100% zoom (S1): 410x350 at 850x740 -> scale 700/350 = 2.0, width 820 > 810.
        const above100 = resolvePdfFitHeightTrackOverflowSummary({
            metrics: [{width: 410, height: 350}],
            viewMode: 'single',
            totalPages: 1,
            rawWidth: 850,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(above100, resolveFitAvailableHeight(740))).toBe(true);
    });

    it('includes 2-column facing rows in sparse facing-first-single contentWidth on even page counts (S6)', () => {
        const totalPages = 20_002;
        const sparse: IPdfPageMetric[] = [];
        sparse[0] = {width: 410, height: 350};
        const normalized = normalizePageMetrics({
            pageMetrics: sparse,
            totalPages,
            fallbackWidth: 410,
            fallbackHeight: 350,
            viewRotation: 0,
        });
        const layout = buildPageLayoutMetrics({
            pageMetrics: normalized,
            totalPages,
            viewMode: 'facing-first-single',
            scale: 1,
            rowScaleMode: 'fit-height',
            targetRowHeight: 700,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        })!;

        // Row 1 (pages 2-3) at scale 2.0 has rendered width 410*2 + 410*2 + 20 = 1660, plus 40 outer gutters = 1700.
        expect(getLayoutContentWidth(layout, 900, 20)).toBeCloseTo(1700, 6);

        // Reservation scan must also inspect 2-column facing rows on sparse even-page docs (S8):
        // at 1680x740, row 1 needs 1700px > 1680px so the classic bar is reserved.
        const sparseSummary = resolvePdfFitHeightTrackOverflowSummary({
            metrics: normalized,
            viewMode: 'facing-first-single',
            totalPages,
            rawWidth: 1680,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(sparseSummary, resolveFitAvailableHeight(740))).toBe(true);
    });

    it('subtracts reserved classic horizontal bar height on arrived viewport measurement even after shrinkage (S3)', () => {
        const viewport = {
            style: {overflow: 'hidden'},
            classList: {
                contains: (token: string) => token === 'pdfViewer--fit-height-overflow',
            },
            clientWidth: 833,
            offsetWidth: 850,
            scrollWidth: 833,
            clientHeight: 740,
            offsetHeight: 740,
        } as unknown as HTMLElement;
        vi.stubGlobal('getComputedStyle', () => ({
            borderLeftWidth: '0px',
            borderRightWidth: '0px',
            borderTopWidth: '0px',
            borderBottomWidth: '0px',
            getPropertyValue: () => '',
        }));
        try {
            expect(readArrivedViewportClientSize(viewport, false)).toEqual({
                width: 833,
                height: 723,
            });
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('resolves whole-page fit for uneven facing spreads (D3)', () => {
        // Facing pair 200x400 + 800x400 = 1000x400 in 1000x740 viewport:
        // fitHeight = 700/400 = 1.75, fitWidth = 940/1000 = 0.94 -> must choose fit-width.
        expect(
            resolveWholePageRowFit({
                viewportWidth: 1000,
                viewportHeight: 740,
                rowWidth: 1000,
                rowHeight: 400,
                columns: 2,
            }),
        ).toBe('fit-width');
        expect(resolveFitHeightRowScale(600, 0, 1.5)).toBe(1.5);
    });
});
