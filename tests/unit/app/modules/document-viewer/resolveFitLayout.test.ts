import { requirePageIndex } from '@contracts/pageNumbers';
import { describe, expect, it, vi } from 'vitest';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import {
    PAGE_WIDTH_EQUALIZATION_MAX_FACTOR,
    PAGE_WIDTH_EQUALIZATION_MIN_FACTOR,
    isSparsePageMetricCollection,
} from '@app/modules/document-viewer/layout/normalizePageMetrics';
import { resolveEqualizedFitHeightBaseDimension } from '@app/modules/document-viewer/layout/resolveFitLayout';
import {
    buildPageLayoutMetrics,
    createPdfViewportGeometryFromLayout,
    doesPdfFitHeightReserveHorizontalScrollbar,
    getLayoutContentHeight,
    getLayoutContentWidth,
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
            { width: 180, height: 260 }, // small cover
            { width: 438, height: 632 }, // ~2.43x body
            { width: 1100, height: 500 }, // wide fold-out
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

        const geometry = createPdfViewportGeometryFromLayout(layout, { width: 900, height: 640, paddingInline: 20 }, 1, 0);
        expect(geometry.contentWidth).toBeCloseTo(expectedFoldoutWidth + 40, 6);
    });

    it('handles clamped rows at both the 1000% ceiling and 10% floor accurately in F2 prefixes', () => {
        const metrics = [
            { width: 40, height: 40 }, // 600/40 = 15 -> clamps to 10 (height 400)
            { width: 500, height: 600 }, // unclamped -> 1.0 (height 600)
            { width: 5000, height: 8000 }, // 600/8000 = 0.075 -> clamps to 0.10 (height 800)
            { width: 500, height: 300 }, // unclamped -> 2.0 (height 600)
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

    it('evaluates F2 sparse per-row Fit Height on 21,601 pages with clamped overrides in O(log K)', () => {
        const totalPages = 21_601;
        const sparse: IPdfPageMetric[] = [];
        sparse[0] = { width: 50, height: 40 }; // clamped at 10x -> height 400
        sparse[21_600] = { width: 4000, height: 8000 }; // clamped at 0.1x -> height 800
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
            { width: 180, height: 260 },
            { width: 438, height: 632 },
        ];
        const portraitSummary = resolvePdfFitHeightTrackOverflowSummary({
            metrics: portraitOnly,
            viewMode: 'single',
            totalPages: portraitOnly.length,
            rawWidth: 900,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(portraitSummary, resolveFitAvailableHeight(640))).toBe(false);

        const withFoldout = [
            { width: 180, height: 260 },
            { width: 1100, height: 500 },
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
            metrics: [{ width: 9000, height: 1000 }],
            viewMode: 'single',
            totalPages: 1,
            rawWidth: 800,
        });
        expect(giantSheet.alwaysOverflows).toBe(true);
        expect(doesPdfFitHeightReserveHorizontalScrollbar(giantSheet, 100)).toBe(true);

        // 1000% ceiling non-overflow: 100pt wide x 10pt tall in 1200px viewport caps at 1000px <= 1160px.
        const tinyBanner = resolvePdfFitHeightTrackOverflowSummary({
            metrics: [{ width: 100, height: 10 }],
            viewMode: 'single',
            totalPages: 1,
            rawWidth: 1200,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(tinyBanner, 1000)).toBe(false);

        // Overflow above 100% zoom (S1): 410x350 at 850x740 -> scale 700/350 = 2.0, width 820 > 810.
        const above100 = resolvePdfFitHeightTrackOverflowSummary({
            metrics: [{ width: 410, height: 350 }],
            viewMode: 'single',
            totalPages: 1,
            rawWidth: 850,
        });
        expect(doesPdfFitHeightReserveHorizontalScrollbar(above100, resolveFitAvailableHeight(740))).toBe(true);
    });

    it('includes 2-column facing rows in sparse facing-first-single contentWidth on even page counts (S6)', () => {
        const totalPages = 20_002;
        const sparse: IPdfPageMetric[] = [];
        sparse[0] = { width: 410, height: 350 };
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
            style: { overflow: 'hidden' },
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

describe('normalizePageMetrics width equalization', () => {
    it('emits identical metrics with no viewScale key when equalizeWidths is false', () => {
        const metrics = normalizePageMetrics({
            pageMetrics: [
                { width: 300, height: 400, rotation: 90, userUnit: 2 },
                { width: 600, height: 800 },
            ],
            totalPages: 2,
            fallbackWidth: 600,
            fallbackHeight: 800,
            equalizeWidths: false,
        });

        expect(metrics).toEqual([
            { width: 300, height: 400, rotation: 90, userUnit: 2 },
            { width: 600, height: 800 },
        ]);
        expect('viewScale' in metrics[0]!).toBe(false);
        expect('viewScale' in metrics[1]!).toBe(false);
    });

    it('projects dense pages to lower median width with proportional heights, viewScale, and neighbor estimates', () => {
        const raw: IPdfPageMetric[] = [];
        raw[0] = { width: 300, height: 400, rotation: 0, userUnit: 1.5 };
        raw[2] = { width: 600, height: 700, rotation: 180 };
        raw[4] = { width: 1_200, height: 900, rotation: 0 };

        const metrics = normalizePageMetrics({
            pageMetrics: raw,
            totalPages: 5,
            fallbackWidth: null,
            fallbackHeight: null,
            equalizeWidths: true,
        });

        // Known widths [300, 600, 1200] -> lower median 600.
        // Narrow page 0 scales up 2x, normal page 2 stays 1x, oversized page 4 shrinks 0.5x.
        expect(metrics[0]).toEqual({ width: 600, height: 800, rotation: 0, userUnit: 1.5, viewScale: 2 });
        expect(metrics[1]).toEqual({ width: 600, height: 800, rotation: 0, userUnit: 1.5, viewScale: 2 });
        expect(metrics[2]).toEqual({ width: 600, height: 700, rotation: 180, viewScale: 1 });
        expect(metrics[3]).toEqual({ width: 600, height: 700, rotation: 180, viewScale: 1 });
        expect(metrics[4]).toEqual({ width: 600, height: 450, rotation: 0, viewScale: 0.5 });
    });

    it('equalizes after view rotation 90 and clamps extreme factors at both equalization bounds', () => {
        const rotated = normalizePageMetrics({
            pageMetrics: [
                { width: 600, height: 400 },
                { width: 300, height: 800 },
                { width: 500, height: 800 },
            ],
            totalPages: 3,
            fallbackWidth: null,
            fallbackHeight: null,
            viewRotation: 90,
            equalizeWidths: true,
        });
        // After 90-degree turn: 400x600, 800x300, 800x500 -> median W_ref = 800.
        expect(rotated[0]).toEqual({ width: 800, height: 1200, viewScale: 2 });
        expect(rotated[1]).toEqual({ width: 800, height: 300, viewScale: 1 });
        expect(rotated[2]).toEqual({ width: 800, height: 500, viewScale: 1 });

        const clamped = normalizePageMetrics({
            pageMetrics: [
                { width: 20, height: 30 },
                { width: 1_000, height: 500 },
                { width: 20_000, height: 8_000 },
            ],
            totalPages: 3,
            fallbackWidth: null,
            fallbackHeight: null,
            equalizeWidths: true,
        });
        // Known widths [20, 1000, 20000] -> median 1000.
        expect(clamped[0]).toEqual({
            width: 20 * PAGE_WIDTH_EQUALIZATION_MAX_FACTOR,
            height: 30 * PAGE_WIDTH_EQUALIZATION_MAX_FACTOR,
            viewScale: PAGE_WIDTH_EQUALIZATION_MAX_FACTOR,
        });
        expect(clamped[1]).toEqual({ width: 1_000, height: 500, viewScale: 1 });
        expect(clamped[2]).toEqual({
            width: 20_000 * PAGE_WIDTH_EQUALIZATION_MIN_FACTOR,
            height: 8_000 * PAGE_WIDTH_EQUALIZATION_MIN_FACTOR,
            viewScale: PAGE_WIDTH_EQUALIZATION_MIN_FACTOR,
        });
    });

    it('projects sparse collections consistently across maximumWidth, estimate, estimateRange, and indexed reads', () => {
        const sparse: IPdfPageMetric[] = [];
        sparse[0] = { width: 300, height: 400 };
        sparse[5] = { width: 600, height: 500 };
        sparse[9] = { width: 1_200, height: 800 };

        const normalized = normalizePageMetrics({
            pageMetrics: sparse,
            totalPages: 10,
            fallbackWidth: 300,
            fallbackHeight: 400,
            equalizeWidths: true,
            sparse: true,
        });

        expect(isSparsePageMetricCollection(normalized)).toBe(true);
        if (!isSparsePageMetricCollection(normalized)) {
            return;
        }
        // Known widths [300, 600, 1200] -> lower median 600.
        // Projected entries: [0]=600x800 (2x), [5]=600x500 (1x), [9]=600x400 (0.5x).
        expect(normalized.maximumWidth).toBe(600);
        expect(normalized.maximumHeight).toBe(800);
        expect(normalized.estimate(2)).toEqual({ width: 600, height: 800, viewScale: 2 });
        expect(normalized.estimate(5)).toEqual({ width: 600, height: 500, viewScale: 1 });
        expect(normalized.estimate(8)).toEqual({ width: 600, height: 400, viewScale: 0.5 });
        expect(normalized[2]).toEqual({ width: 600, height: 800, viewScale: 2 });
        expect(normalized[5]).toEqual({ width: 600, height: 500, viewScale: 1 });
        expect(normalized[8]).toEqual({ width: 600, height: 400, viewScale: 0.5 });
        // Split midpoints: 0..2 -> height 800 (3), 3..7 -> height 500 (5), 8..9 -> height 400 (2).
        expect(normalized.estimateRange(0, 10, 'width')).toBe(600 * 10);
        expect(normalized.estimateRange(0, 10, 'height')).toBe(800 * 3 + 500 * 5 + 400 * 2);
    });

    it('resolves upper median row height for equalized Fit Height on dense and sparse mixed-orientation docs', () => {
        const dense = normalizePageMetrics({
            pageMetrics: [
                { width: 595, height: 842 },
                { width: 842, height: 595 },
            ],
            totalPages: 2,
            fallbackWidth: null,
            fallbackHeight: null,
            equalizeWidths: true,
        });
        // Equalized to 595: [595x842, 595x420.5] -> upper median row height is 842 (portrait fits height, landscape aligns width).
        expect(
            resolveEqualizedFitHeightBaseDimension({
                metrics: dense,
                viewMode: 'single',
                totalPages: 2,
                fallbackHeight: 842,
            }),
        ).toBeCloseTo(842, 6);

        // Extreme tall outlier cannot crush the Fit Height scale for standard portrait pages.
        const withOutlier = normalizePageMetrics({
            pageMetrics: [
                { width: 595, height: 842 },
                { width: 595, height: 842 },
                { width: 595, height: 3_000 },
            ],
            totalPages: 3,
            fallbackWidth: null,
            fallbackHeight: null,
            equalizeWidths: true,
        });
        expect(
            resolveEqualizedFitHeightBaseDimension({
                metrics: withOutlier,
                viewMode: 'single',
                totalPages: 3,
                fallbackHeight: 842,
            }),
        ).toBeCloseTo(842, 6);
    });
});
