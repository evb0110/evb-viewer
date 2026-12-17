import { requirePageNumber } from '@contracts/pageNumbers';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { ref } from 'vue';
import { usePdfScale } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfScale';
import { ZOOM } from '@app/constants/pdfLayout';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import type { TPdfViewMode, TPdfViewRotation, TFitMode, TZoomMode } from '@contracts/shared';

function createContainer(width: number, height: number, physicalHeight = height) {
    return {
        clientWidth: width,
        clientHeight: height,
        getBoundingClientRect: () => ({
            width,
            height: physicalHeight,
        }),
    } as HTMLElement;
}

function createScaleComposable(options: {
    width: number;
    height: number;
    pageMetrics?: IPdfPageMetric[];
    mode?: TFitMode;
    zoomMode?: TZoomMode;
    zoom?: number;
    viewMode?: TPdfViewMode;
    viewRotation?: TPdfViewRotation;
    currentPage?: number;
    continuousScroll?: boolean;
    equalizePageWidths?: boolean;
}) {
    const zoom = ref(options.zoom ?? 1);
    const fitMode = ref<TFitMode>(options.mode ?? 'width');
    const zoomMode = ref<TZoomMode>(options.zoomMode ?? (fitMode.value === 'height' ? 'fit-height' : 'fit-width'));
    const viewMode = ref<TPdfViewMode>(options.viewMode ?? 'single');
    const viewRotation = ref<TPdfViewRotation>(options.viewRotation ?? 0);
    const continuousScroll = ref(options.continuousScroll ?? false);
    const equalizePageWidths = ref(options.equalizePageWidths ?? false);
    const pageMetrics = ref(
        options.pageMetrics ?? [
            {
                width: options.width,
                height: options.height,
            },
        ],
    );
    const pageMetricsVersion = ref(0);
    const numPages = ref(pageMetrics.value.length);
    const baseWidth = ref(options.width);
    const baseHeight = ref(options.height);
    const currentPage = ref(options.currentPage ?? 1);

    return {
        baseWidth,
        baseHeight,
        pageMetrics,
        currentPage,
        continuousScroll,
        equalizePageWidths,
        scale: usePdfScale(
            zoom,
            zoomMode,
            fitMode,
            viewMode,
            viewRotation,
            numPages,
            pageMetrics,
            pageMetricsVersion,
            baseWidth,
            baseHeight,
            currentPage,
            continuousScroll,
            equalizePageWidths,
        ),
    };
}

describe('usePdfScale', () => {
    it('seeds the canonical first render from the prepared opening frame scale', () => {
        const { scale } = createScaleComposable({
            width: 612,
            height: 792,
            mode: 'width',
        });

        expect(scale.seedOpeningFitScale(845 / 612)).toBe(true);
        expect(scale.effectiveScale.value * 612).toBeCloseTo(845, 6);
        expect(scale.seedOpeningFitScale(Number.NaN)).toBe(false);
    });

    it('fits inside the fractional viewport height without rounding up into overflow', () => {
        const { scale } = createScaleComposable({
            width: 338,
            height: 593.3,
            mode: 'height',
        });
        const container = createContainer(1_000, 546, 545.6015625);

        scale.computeFitWidthScale(container);

        expect(scale.effectiveScale.value * 593.3 + 40).toBeLessThanOrEqual(545.6015625);
    });

    it('fits the projected page width after a quarter-turn view rotation', () => {
        const { scale } = createScaleComposable({
            width: 600,
            height: 800,
            mode: 'width',
            viewRotation: 90,
        });

        scale.computeFitWidthScale(createContainer(1_000, 900));

        expect(scale.effectiveScale.value * 800).toBeCloseTo(960, 6);
    });

    it('fits the current page width instead of the widest page in single-page mode', () => {
        const { scale } = createScaleComposable({
            width: 400,
            height: 500,
            pageMetrics: [
                {
                    width: 400,
                    height: 500,
                },
                {
                    width: 180,
                    height: 500,
                },
                {
                    width: 700,
                    height: 500,
                },
            ],
            mode: 'width',
            currentPage: 2,
        });
        const container = createContainer(1000, 900);

        scale.computeFitWidthScale(container);

        expect(scale.effectiveScale.value * 180).toBeCloseTo(960, 6);
    });

    it('fits the current spread width in facing-page mode', () => {
        const pageMetrics = [
            {
                width: 300,
                height: 500,
            },
            {
                width: 220,
                height: 500,
            },
            {
                width: 280,
                height: 500,
            },
            {
                width: 600,
                height: 500,
            },
        ] satisfies IPdfPageMetric[];
        const { scale } = createScaleComposable({
            width: 300,
            height: 500,
            pageMetrics,
            mode: 'width',
            viewMode: 'facing',
            currentPage: 2,
        });
        const container = createContainer(1000, 900);

        scale.computeFitWidthScale(container);

        expect(scale.effectiveScale.value * (pageMetrics[0]!.width + pageMetrics[1]!.width)).toBeCloseTo(940, 6);
    });

    it('can fit-height against a pending navigation target before current page commits', () => {
        const pageMetrics = [
            {
                width: 320,
                height: 500,
            },
            {
                width: 600,
                height: 860,
            },
            {
                width: 600,
                height: 1_000,
            },
        ] satisfies IPdfPageMetric[];
        const { scale, currentPage } = createScaleComposable({
            width: 320,
            height: 500,
            pageMetrics,
            mode: 'height',
            currentPage: 1,
        });
        const container = createContainer(1536, 900);

        scale.computeFitWidthScale(container, { page: 3 });

        expect(currentPage.value).toBe(1);
        expect(scale.effectiveScale.value * pageMetrics[2]!.height).toBeCloseTo(860, 6);
    });

    it('keeps custom zoom absolute after fit scale recomputes', () => {
        const { scale } = createScaleComposable({
            width: 500,
            height: 700,
            mode: 'width',
            zoomMode: 'custom',
            zoom: 1,
        });
        const container = createContainer(1_000, 900);

        scale.computeFitWidthScale(container);

        expect(scale.fitWidthScale.value).toBeCloseTo(1.92, 6);
        expect(scale.effectiveScale.value).toBe(1);
    });

    it('fits the page below the compact browser top inset', () => {
        vi.stubGlobal('getComputedStyle', () => ({ paddingTop: '44px' }));
        onTestFinished(() => {
            vi.unstubAllGlobals();
        });
        const { scale } = createScaleComposable({ width: 500, height: 700, mode: 'height' });
        scale.computeFitWidthScale(createContainer(390, 600));
        expect(scale.effectiveScale.value * 700).toBeCloseTo(600 - 44 - 40, 6);
    });

    it('preserves a tall-page fit-height scale when switching to manual zoom', () => {
        const { scale } = createScaleComposable({
            width: 4_766.9,
            height: 6_355.86,
            mode: 'height',
        });
        const container = createContainer(1_100, 820);

        scale.computeFitWidthScale(container);

        const expectedScale = (820 - 40) / 6_355.86;
        expect(expectedScale).toBeGreaterThan(ZOOM.MIN);
        const manual = createScaleComposable({
            width: 4_766.9,
            height: 6_355.86,
            mode: 'height',
            zoomMode: 'custom',
            zoom: expectedScale,
        });
        manual.scale.computeFitWidthScale(container);
        expect(manual.scale.effectiveScale.value).toBeCloseTo(expectedScale, 6);
        expect(scale.fitWidthScale.value).toBeCloseTo(expectedScale, 6);
        expect(scale.effectiveScale.value).toBeCloseTo(expectedScale, 6);
    });

    it('clamps fit-height scale to the fit minimum zoom level', () => {
        const { scale } = createScaleComposable({
            width: 10_000,
            height: 10_000,
            mode: 'height',
        });
        const container = createContainer(1_000, 100);

        scale.computeFitWidthScale(container);

        expect(scale.fitWidthScale.value).toBe(ZOOM.MIN);
        expect(scale.isFitWidthScaleCurrent(container)).toBe(true);
    });

    it('keeps continuous fit-width stable across mixed-width pages', () => {
        const { scale, currentPage } = createScaleComposable({
            width: 300,
            height: 500,
            continuousScroll: true,
            pageMetrics: [
                {
                    width: 300,
                    height: 500,
                },
                {
                    width: 1200,
                    height: 800,
                },
                {
                    width: 600,
                    height: 500,
                },
            ],
        });
        const container = createContainer(1000, 900);
        scale.computeFitWidthScale(container);
        expect(scale.effectiveScale.value * 1200).toBeCloseTo(960, 6);
        const openingScale = scale.effectiveScale.value;
        currentPage.value = 3;
        scale.computeFitWidthScale(container);
        expect(scale.effectiveScale.value).toBe(openingScale);
        expect(scale.isFitWidthScaleCurrent(container)).toBe(true);
    });

    it('includes the extra gutter when a facing spread is narrower than the cover', () => {
        const { scale } = createScaleComposable({
            width: 1000,
            height: 500,
            continuousScroll: true,
            viewMode: 'facing-first-single',
            pageMetrics: [
                {
                    width: 1000,
                    height: 500,
                },
                {
                    width: 495,
                    height: 500,
                },
                {
                    width: 495,
                    height: 500,
                },
            ],
        });
        scale.computeFitWidthScale(createContainer(1000, 900));
        expect(scale.effectiveScale.value * 990 + 60).toBeCloseTo(1000, 6);
        expect(scale.effectiveScale.value * 1000 + 40).toBeLessThan(1000);

        // Only the cover has usable content width in an extremely narrow pane.
        const narrowContainer = createContainer(50, 900);
        expect(scale.computeFitWidthScale(narrowContainer)).toBe(true);
        expect(scale.effectiveScale.value).toBe(ZOOM.MIN);
        expect(scale.isFitWidthScaleCurrent(narrowContainer)).toBe(true);
    });

    it('fits the widest estimated row without materializing a million pages', () => {
        const pageMetrics: IPdfPageMetric[] = [];
        pageMetrics[0] = {
            width: 300,
            height: 500,
        };
        pageMetrics[999_999] = {
            width: 1200,
            height: 800,
        };
        const { scale } = createScaleComposable({
            width: 300,
            height: 500,
            pageMetrics,
            continuousScroll: true,
        });
        scale.computeFitWidthScale(createContainer(1000, 900));
        expect(scale.effectiveScale.value * 1200).toBeCloseTo(960, 6);
    });

    it('computes per-row continuous Fit Height scales and track-wide overflow reservation (D1)', () => {
        const { scale, currentPage } = createScaleComposable({
            width: 180,
            height: 260,
            pageMetrics: [
                { width: 180, height: 260 }, // small cover
                { width: 438, height: 632 }, // 2.43x body
                { width: 1100, height: 500 }, // wide fold-out
            ],
            mode: 'height',
            zoomMode: 'fit-height',
            continuousScroll: true,
        });
        const container = createContainer(900, 640);
        expect(scale.computeFitWidthScale(container)).toBe(true);
        expect(scale.perRowFitHeightTarget.value).toBe(600);
        expect(scale.getScaleForPage(requirePageNumber(1))).toBeCloseTo(600 / 260, 6);
        expect(scale.getScaleForPage(requirePageNumber(2))).toBeCloseTo(600 / 632, 6);
        expect(scale.getScaleForPage(requirePageNumber(3))).toBeCloseTo(600 / 500, 6);

        // Changing currentPage does not invalidate layoutScaleKey in continuous Fit Height.
        const keyBefore = scale.layoutScaleKey.value;
        currentPage.value = 2;
        expect(scale.layoutScaleKey.value).toBe(keyBefore);

        // Even while viewing the narrow cover, track-wide overflow reserves the horizontal bar for the fold-out.
        expect(scale.shouldReserveFitHeightHorizontalScrollbar(container, requirePageNumber(1))).toBe(true);

        // While opening suppresses overflow (`overflow: hidden`) on a classic scrollbar host,
        // computeFitWidthScale subtracts the reserved horizontal bar thickness so initial fit
        // matches the opening frame and arrived clientHeight (S3).
        const openingContainer = {
            clientWidth: 883,
            offsetWidth: 900,
            clientHeight: 640,
            offsetHeight: 640,
            style: { overflow: 'hidden' },
            getBoundingClientRect: () => ({ width: 900, height: 640 }),
        } as unknown as HTMLElement;
        scale.invalidateScaleCache();
        expect(scale.computeFitWidthScale(openingContainer)).toBe(true);
        expect(scale.perRowFitHeightTarget.value).toBe(640 - 17 - 40);
    });

    it('returns false on unusable dimensions and checks explicit continuous width-fit for auto-snap (D6)', () => {
        const { scale } = createScaleComposable({
            width: 300,
            height: 600,
            pageMetrics: [
                { width: 300, height: 600 },
                { width: 600, height: 600 },
            ],
            mode: 'height',
            zoomMode: 'custom',
            zoom: 1,
            continuousScroll: true,
        });
        expect(scale.isFitWidthScaleCurrent(null)).toBe(false);
        expect(scale.isFitWidthScaleCurrent(createContainer(0, 0))).toBe(false);
        expect(scale.resolveContinuousFitWidthScale(createContainer(0, 600))).toBeNull();
        // Continuous Fit Width fits the 600pt page into 960px -> 1.6x regardless of remembered fitMode='height'.
        expect(scale.resolveContinuousFitWidthScale(createContainer(1000, 600))).toBeCloseTo(960 / 600, 6);
    });

    it('recomputes Fit Width to median width and invalidates facing Fit Width when equalizePageWidths toggles', () => {
        const container = createContainer(960, 800);
        const continuousSingle = createScaleComposable({
            width: 600,
            height: 600,
            pageMetrics: [
                { width: 300, height: 600 },
                { width: 600, height: 600 },
                { width: 1_200, height: 600 },
            ],
            mode: 'width',
            zoomMode: 'fit-width',
            viewMode: 'single',
            continuousScroll: true,
            equalizePageWidths: false,
        });
        expect(continuousSingle.scale.computeFitWidthScale(container)).toBe(true);
        // Without equalization, widest page (1200pt) sets continuous Fit Width to 920 / 1200.
        expect(continuousSingle.scale.effectiveScale.value).toBeCloseTo(920 / 1_200, 6);
        continuousSingle.equalizePageWidths.value = true;
        // With equalization, median width is 600pt so Fit Width expands to 920 / 600.
        expect(continuousSingle.scale.computeFitWidthScale(container)).toBe(true);
        expect(continuousSingle.scale.effectiveScale.value).toBeCloseTo(920 / 600, 6);

        // In facing spread ([600, 300], [600]), median width is 600pt so row 0 becomes 600+600=1200
        // (with 3x20px gutters in 960px viewport): Fit Width drops from 1.0 to 0.75.
        const facing = createScaleComposable({
            width: 600,
            height: 600,
            pageMetrics: [
                { width: 600, height: 600 },
                { width: 300, height: 600 },
                { width: 600, height: 600 },
            ],
            mode: 'width',
            zoomMode: 'fit-width',
            viewMode: 'facing',
            continuousScroll: true,
            equalizePageWidths: false,
        });
        facing.scale.computeFitWidthScale(container);
        expect(facing.scale.effectiveScale.value).toBeCloseTo(1, 6);
        facing.equalizePageWidths.value = true;
        expect(facing.scale.computeFitWidthScale(container)).toBe(true);
        expect(facing.scale.effectiveScale.value).toBeCloseTo(0.75, 6);
    });

    it('keeps per-row continuous Fit Height and active-row single-page Fit Height when equalizePageWidths is enabled', () => {
        const container = createContainer(960, 893);
        // Multi-volume aspect ratios: Vol 1 (416.5x603.7), Vol 2 (390.8x613.1), Vol 3 (456.85x704).
        // Equalized to median width 416.5: heights become [603.7, 653.4, 641.8].
        const volumes = createScaleComposable({
            width: 416.5,
            height: 603.7,
            pageMetrics: [
                { width: 416.5, height: 603.7 },
                { width: 390.8, height: 613.1 },
                { width: 456.85, height: 704 },
            ],
            mode: 'height',
            zoomMode: 'fit-height',
            viewMode: 'single',
            continuousScroll: true,
            equalizePageWidths: true,
        });

        expect(volumes.scale.isPerRowFitHeight.value).toBe(true);
        expect(volumes.scale.computeFitWidthScale(container)).toBe(true);
        expect(volumes.scale.perRowFitHeightTarget.value).toBe(853);
        expect(volumes.scale.getScaleForPage(requirePageNumber(1))).toBeCloseTo(853 / 603.7, 6);
        expect(volumes.scale.getScaleForPage(requirePageNumber(2))).toBeCloseTo(853 / ((613.1 * 416.5) / 390.8), 6);
        expect(volumes.scale.getScaleForPage(requirePageNumber(3))).toBeCloseTo(853 / ((704 * 416.5) / 456.85), 6);
        expect(volumes.scale.isFitWidthScaleCurrent(container)).toBe(true);

        // Single-page Fit Height must fit the active page's own height rather than a document median,
        // avoiding both empty bottom gaps on shorter volumes and vertical clipping on taller volumes.
        volumes.continuousScroll.value = false;
        expect(volumes.scale.isPerRowFitHeight.value).toBe(false);
        expect(volumes.scale.computeFitWidthScale(container, { page: 1 })).toBe(true);
        expect(volumes.scale.perRowFitHeightTarget.value).toBeNull();
        expect(volumes.scale.effectiveScale.value).toBeCloseTo(853 / 603.7, 6);
        expect(volumes.scale.computeFitWidthScale(container, { page: 2 })).toBe(true);
        expect(volumes.scale.effectiveScale.value).toBeCloseTo(853 / ((613.1 * 416.5) / 390.8), 6);
        expect(volumes.scale.computeFitWidthScale(container, { page: 3 })).toBe(true);
        expect(volumes.scale.effectiveScale.value).toBeCloseTo(853 / ((704 * 416.5) / 456.85), 6);

        // With mixed landscape/portrait scans, per-row Fit Height still detects horizontal overflow accurately.
        const mixed = createScaleComposable({
            width: 595,
            height: 842,
            pageMetrics: [
                { width: 595, height: 842 },
                { width: 595, height: 842 },
                { width: 358, height: 505 },
                { width: 933, height: 1_280 },
                { width: 1_280, height: 906 },
            ],
            mode: 'height',
            zoomMode: 'fit-height',
            viewMode: 'single',
            continuousScroll: true,
            equalizePageWidths: true,
        });
        const tallContainer = createContainer(960, 882);
        expect(mixed.scale.computeFitWidthScale(tallContainer)).toBe(true);
        expect(mixed.scale.isPerRowFitHeight.value).toBe(true);
        expect(mixed.scale.perRowFitHeightTarget.value).toBe(842);
        // Landscape page 5 (1280x906) scaled to height 842 has width ~1189px > 920px -> reserves horizontal scrollbar.
        expect(mixed.scale.shouldReserveFitHeightHorizontalScrollbar(tallContainer, requirePageNumber(1))).toBe(true);
    });
});
