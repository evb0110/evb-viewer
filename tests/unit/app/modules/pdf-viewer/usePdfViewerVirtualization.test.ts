import {describe, expect, it} from 'vitest';
import {computed, nextTick, ref} from 'vue';
import type {TPdfViewMode} from '@contracts/shared';
import {
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    usePdfViewerVirtualization,
} from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerVirtualization';
import {getLeadingSpacerHeightForPage, getPageHeight, getPageTop} from '@app/modules/pdf-viewer/engine/pdfPageLayout';
import {setupPagePlaceholderSizes} from '@app/modules/pdf-viewer/engine/pdf-page-buffer-manager/setupPagePlaceholderSizes';
import {getLayoutRowTop, getPageRowBoundsForViewMode, resolveLayoutPhysicalScrollOrigin} from '@app/modules/document-viewer/public';
import {resolvePdfRenderPerformancePolicy} from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import type {IPdfPageMetric} from '@app/types/pdfUi';
import {requirePageNumber} from '@contracts/pageNumbers';

const normalPerformancePolicy = resolvePdfRenderPerformancePolicy({
    lowCpu: false,
    lowMemory: false,
});
describe('getPageRowBoundsForViewMode', () => {
    it('keeps the first page single in facing-first-single mode', () => {
        expect(
            getPageRowBoundsForViewMode({
                pageNumber: requirePageNumber(1),
                viewMode: 'facing-first-single',
                totalPages: 20,
            }),
        ).toEqual({
            start: 1,
            end: 1,
        });
    });
});

function createVirtualizationHarness(viewMode: TPdfViewMode) {
    const numPages = ref(20);
    const currentPage = ref(9);
    const pageMetrics = ref(
        Array.from({length: 20}, () => ({
            width: 300,
            height: 100,
        })),
    );

    return usePdfViewerVirtualization({
        physicalScrollOrigin: ref(0),
        performancePolicy: normalPerformancePolicy,
        bufferPages: computed(() => 0),
        viewMode: computed(() => viewMode),
        numPages,
        currentPage,
        continuousScroll: computed(() => true),
        basePageWidth: ref(300),
        basePageHeight: ref(100),
        pageMetrics,
        pageMetricsVersion: ref(0),
        effectiveScale: ref(1),
        scaledMargin: ref(20),
        visibleRange: ref({
            start: 9,
            end: 10,
        }),
        navigationAnchorPage: ref(null),
    });
}

describe('usePdfViewerVirtualization', () => {
    it('keeps the full scroll extent through a disjoint navigation handoff', () => {
        const currentPage = ref(1);
        const navigationAnchorPage = ref<number | null>(241);
        const visibleRange = ref({
            start: 1,
            end: 1,
        });
        const effectiveScale = ref(3.8);
        const continuousScroll = ref(true);
        const virtualization = usePdfViewerVirtualization({
            physicalScrollOrigin: ref(0),
            performancePolicy: normalPerformancePolicy,
            bufferPages: computed(() => 2),
            viewMode: computed(() => 'single'),
            numPages: ref(241),
            currentPage,
            continuousScroll: computed(() => continuousScroll.value),
            basePageWidth: ref(612),
            basePageHeight: ref(792),
            pageMetrics: ref([]),
            pageMetricsVersion: ref(0),
            effectiveScale,
            scaledMargin: ref(20),
            visibleRange,
            navigationAnchorPage,
        });
        const expectedHeight = 241 * Math.floor(792 * 3.8) + 242 * 20;
        expect(virtualization.virtualPageSegments.value).toHaveLength(2);
        expect(virtualization.virtualScrollHeight.value).toBeCloseTo(expectedHeight);
        visibleRange.value = {
            start: 241,
            end: 241,
        };
        currentPage.value = 241;
        navigationAnchorPage.value = null;
        expect(virtualization.virtualPageSegments.value).toHaveLength(1);
        expect(virtualization.virtualScrollHeight.value).toBeCloseTo(expectedHeight);
        effectiveScale.value = 1;
        expect(virtualization.virtualScrollHeight.value).toBe(241 * 792 + 242 * 20);
        continuousScroll.value = false;
        expect(virtualization.virtualScrollHeight.value).toBe(0);
    });

    it('keeps virtualization enabled for facing spread modes and aligns render rows', () => {
        const virtualization = createVirtualizationHarness('facing');

        expect(virtualization.virtualizedContinuousMode.value).toBe(true);
        expect(virtualization.virtualWindowStartPage.value).toBe(3);
        expect(virtualization.virtualWindowEndPage.value).toBe(16);
        expect(virtualization.pagesToRender.value).toEqual([3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        expect(virtualization.topVirtualSpacerStyle.value).toMatchObject({height: '100px'});
        expect(virtualization.bottomVirtualSpacerStyle.value).toMatchObject({height: '220px'});
    });

    it('places far navigation targets inside the session-owned bounded physical scroll segment', () => {
        const totalPages = 138_000;
        const physicalScrollOrigin = ref(0);
        const pageMetrics = ref<IPdfPageMetric[]>([]);
        pageMetrics.value[0] = {
            width: 64,
            height: 64,
        };
        pageMetrics.value[totalPages - 1] = {
            width: 64,
            height: 64,
        };
        const virtualization = usePdfViewerVirtualization({
            physicalScrollOrigin,
            performancePolicy: normalPerformancePolicy,
            bufferPages: computed(() => 2),
            viewMode: computed(() => 'single'),
            numPages: ref(totalPages),
            currentPage: ref(1),
            continuousScroll: computed(() => true),
            basePageWidth: ref(64),
            basePageHeight: ref(64),
            pageMetrics,
            pageMetricsVersion: ref(1),
            effectiveScale: ref(10),
            scaledMargin: ref(20),
            visibleRange: ref({
                start: 1,
                end: 1,
            }),
            navigationAnchorPage: ref(69_001),
        });

        const layout = virtualization.pageLayout.value;
        if (!layout) {
            throw new Error('Expected segmented page layout');
        }
        const targetRow = layout.base.pageRowIndices[69_000]!;
        physicalScrollOrigin.value = resolveLayoutPhysicalScrollOrigin(layout, getLayoutRowTop(layout, targetRow), 1_000, null);

        expect(virtualization.virtualPageSegments.value).toHaveLength(1);
        expect(virtualization.pagesToRender.value).toContain(69_001);
        expect(virtualization.pagesToRender.value.length).toBeLessThan(100);
        const leadingHeight = Number.parseFloat(virtualization.virtualPageSegments.value[0]?.spacerBeforeStyle?.height ?? '0');
        const trailingHeight = Number.parseFloat(virtualization.bottomVirtualSpacerStyle.value?.height ?? '0');
        expect(leadingHeight).toBeLessThan(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT);
        expect(trailingHeight).toBeLessThan(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT);
        expect(virtualization.virtualScrollHeight.value).toBe(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT);
    });

    it('separates box scale from CSS render scale and preserves outgoing handoff geometry across equalization toggles', async () => {
        const equalizePageWidths = ref(true);
        const effectiveScale = ref(1.5);
        const navigationAnchorPage = ref<number | null>(null);
        let committedPage1Scale: number | null = 3; // render scale = 1.5 * 2
        const virtualization = usePdfViewerVirtualization({
            physicalScrollOrigin: ref(0),
            performancePolicy: normalPerformancePolicy,
            bufferPages: computed(() => 2),
            viewMode: computed(() => 'single'),
            equalizePageWidths: computed(() => equalizePageWidths.value),
            numPages: ref(3),
            currentPage: ref(1),
            continuousScroll: computed(() => true),
            basePageWidth: ref(600),
            basePageHeight: ref(800),
            pageMetrics: ref([
                {width: 300, height: 400, userUnit: 1},
                {width: 600, height: 800, userUnit: 1},
                {width: 1_200, height: 800, userUnit: 1},
            ]),
            pageMetricsVersion: ref(1),
            effectiveScale,
            scaledMargin: ref(20),
            visibleRange: ref({start: 1, end: 3}),
            navigationAnchorPage,
            getCommittedPageScale: (pageNumber) => (pageNumber === 1 ? committedPage1Scale : null),
        });

        // Funnel 2: median width is 600pt. Page 1 (300pt) scales up 2x (renderScale 3),
        // and oversized page 3 (1200pt) shrinks 0.5x (renderScale 0.75) to the same 900px box width.
        expect(virtualization.getPageLayoutScale(requirePageNumber(1))).toBeCloseTo(1.5, 6);
        expect(virtualization.getPageScale(requirePageNumber(1))?.scaleFactor).toBeCloseTo(3, 6);
        expect(virtualization.getPageScale(requirePageNumber(3))?.scaleFactor).toBeCloseTo(0.75, 6);
        expect(virtualization.getPagePlaceholderStyle(requirePageNumber(1))).toMatchObject({
            width: '900px',
            height: '1200px',
            '--scale-factor': '3',
        });
        expect(virtualization.getPagePlaceholderStyle(requirePageNumber(3))).toMatchObject({
            width: '900px',
            height: '600px',
            '--scale-factor': '0.75',
        });

        // Funnel 3: committed render scale 3 matches targetBoxScale (1.5) * viewScale (2) = 3,
        // so page 1 stays on target scale during handoff when already current.
        await nextTick();
        navigationAnchorPage.value = 2;
        expect(virtualization.getPageLayoutScale(requirePageNumber(1))).toBeCloseTo(1.5, 6);

        // Outgoing handoff preservation across mid-handoff toggle:
        // Start settled with equalization OFF (page 1 is 300x400 at boxScale 1, renderScale 1).
        navigationAnchorPage.value = null;
        equalizePageWidths.value = false;
        effectiveScale.value = 1;
        committedPage1Scale = 1;
        await nextTick();

        // Enter handoff to page 2 and toggle equalization ON (new target is 600x800, boxScale 1, renderScale 2).
        navigationAnchorPage.value = 2;
        equalizePageWidths.value = true;
        // Page 1 must preserve its prior painted box (300x400) and prior CSS render scale (1) while handoff is live.
        expect(virtualization.getPageLayoutScale(requirePageNumber(1))).toBeCloseTo(1, 6);
        expect(virtualization.getPageScale(requirePageNumber(1))?.scaleFactor).toBeCloseTo(1, 6);
        expect(virtualization.getPagePlaceholderStyle(requirePageNumber(1))).toMatchObject({
            width: '300px',
            height: '400px',
            '--scale-factor': '1',
        });

        // Funnel 4: imperative setupPagePlaceholderSizes uses render scale for --scale-factor and honors getMetricForPage.
        const page1Style: Record<string, string> & {setProperty?: (name: string, value: string) => void} = {};
        page1Style.setProperty = (name: string, value: string) => {
            page1Style[name] = value;
        };
        const page2Style: Record<string, string> & {setProperty?: (name: string, value: string) => void} = {};
        page2Style.setProperty = (name: string, value: string) => {
            page2Style[name] = value;
        };
        const containerRoot = {
            querySelectorAll: () => [
                {dataset: {page: '1'}, style: page1Style},
                {dataset: {page: '2'}, style: page2Style},
            ],
        } as unknown as HTMLElement;
        setupPagePlaceholderSizes(
            containerRoot,
            [
                {width: 600, height: 800, viewScale: 2, userUnit: 1},
                {width: 600, height: 800, viewScale: 1, userUnit: 1},
            ],
            1.5,
        );
        expect(page1Style.width).toBe('900px');
        expect(page1Style.height).toBe('1200px');
        expect(page1Style['--scale-factor']).toBe('3');
        expect(page2Style.width).toBe('900px');
        expect(page2Style['--scale-factor']).toBe('1.5');
    });

    it('snaps placeholder boxes and emits --scale-round-x/y identically across virtualization, setupPagePlaceholderSizes, rotation, UserUnit, and width equalization', () => {
        const outputScale = ref(1.25);
        const viewRotation = ref<0 | 90 | 180 | 270>(90);
        const equalizePageWidths = ref(true);
        const effectiveScale = ref(1.39);
        // Raw PDF page 1: 300x400 points with userUnit=2 -> viewport@scale=1 is 600x800.
        // Page 2: 595.28x841.89 points with userUnit=1.
        const pageMetrics = ref<IPdfPageMetric[]>([
            {width: 600, height: 800, userUnit: 2},
            {width: 595.28, height: 841.89, userUnit: 1},
        ]);
        const virtualization = usePdfViewerVirtualization({
            physicalScrollOrigin: ref(0),
            performancePolicy: normalPerformancePolicy,
            bufferPages: computed(() => 2),
            viewMode: computed(() => 'single'),
            viewRotation: computed(() => viewRotation.value),
            equalizePageWidths: computed(() => equalizePageWidths.value),
            numPages: ref(2),
            currentPage: ref(1),
            continuousScroll: computed(() => true),
            basePageWidth: ref(841.89),
            basePageHeight: ref(600),
            pageMetrics,
            pageMetricsVersion: ref(1),
            effectiveScale,
            outputScale,
            scaledMargin: ref(20),
            visibleRange: ref({start: 1, end: 2}),
            navigationAnchorPage: ref(null),
        });

        for (const dpr of [1, 1.25, 1.5, 2, 3]) {
            outputScale.value = dpr;
            const layout = virtualization.pageLayout.value!;
            for (const pageNum of [1, 2]) {
                const pageNumber = requirePageNumber(pageNum);
                const style = virtualization.getPagePlaceholderStyle(pageNumber)!;
                const metric = virtualization.getPageLayoutMetric(pageNumber)!;
                const boxScale = virtualization.getPageLayoutScale(pageNumber);
                const pageScale = virtualization.getPageScale(pageNumber)!;

                const width = Number.parseFloat(style.width!);
                const height = Number.parseFloat(style.height!);
                const roundX = Number.parseFloat(style['--scale-round-x']!);
                const roundY = Number.parseFloat(style['--scale-round-y']!);

                expect(roundX).toBe(pageScale.scaleRoundX);
                expect(roundY).toBe(pageScale.scaleRoundY);
                expect(getPageHeight(layout, pageNumber)).toBe(height);
                expect(width % roundX).toBe(0);
                expect(height % roundY).toBe(0);
                expect(Number.isInteger(width * dpr)).toBe(true);
                expect(Number.isInteger(height * dpr)).toBe(true);

                // Verify PDF.js TextLayer/AnnotationLayer formula round(down, totalScaleFactor * rawDim, scaleRound)
                // matches the snapped container box (accounting for 90-deg view rotation).
                const rawUnrotated = pageMetrics.value[pageNum - 1]!;
                const userUnit = rawUnrotated.userUnit ?? 1;
                const rawPageWidth = rawUnrotated.height / userUnit; // rotated 90deg -> width came from unrotated height
                const rawPageHeight = rawUnrotated.width / userUnit;
                expect(Math.floor((pageScale.totalScaleFactor * rawPageWidth) / roundX) * roundX).toBe(width);
                expect(Math.floor((pageScale.totalScaleFactor * rawPageHeight) / roundY) * roundY).toBe(height);

                // Verify imperative setupPagePlaceholderSizes matches Vue placeholder style identically.
                const domStyle: Record<string, string> & {setProperty?: (name: string, value: string) => void} = {};
                domStyle.setProperty = (name: string, value: string) => {
                    domStyle[name] = value;
                };
                const root = {
                    querySelectorAll: () => [{dataset: {page: String(pageNum)}, style: domStyle}],
                } as unknown as HTMLElement;
                setupPagePlaceholderSizes(
                    root,
                    [],
                    boxScale,
                    () => boxScale,
                    () => metric,
                    dpr,
                );
                expect(domStyle.width).toBe(style.width);
                expect(domStyle.height).toBe(style.height);
                expect(domStyle['--scale-factor']).toBe(style['--scale-factor']);
                expect(domStyle['--user-unit']).toBe(style['--user-unit']);
                expect(domStyle['--scale-round-x']).toBe(style['--scale-round-x']);
                expect(domStyle['--scale-round-y']).toBe(style['--scale-round-y']);
            }
            // Page 2 top and leading spacer match mounted page 1 height + gap with zero jump.
            const page1Height = Number.parseFloat(virtualization.getPagePlaceholderStyle(requirePageNumber(1))!.height!);
            expect(getPageTop(layout, requirePageNumber(2))).toBe(20 + page1Height + 20);
            expect(getLeadingSpacerHeightForPage(layout, 2)).toBe(page1Height);
        }
    });
});
