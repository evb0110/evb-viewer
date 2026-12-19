import { describe, expect, it } from 'vitest';
import { computed, nextTick, ref } from 'vue';
import type { TPdfViewMode } from '@contracts/shared';
import {
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    usePdfViewerVirtualization,
} from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerVirtualization';
import { getLeadingSpacerHeightForPage, getPageHeight, getPageTop } from '@app/modules/pdf-viewer/engine/pdfPageLayout';
import { applyPagePlaceholderStyles } from '@app/modules/pdf-viewer/engine/pdf-page-buffer-manager/setupPagePlaceholderSizes';
import { getLayoutRowTop, resolveLayoutPhysicalScrollOrigin } from '@app/modules/document-viewer/public';
import { getPageRowBoundsForViewMode } from '@app/modules/document-viewer/public/layout';
import { resolvePdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import { requirePageNumber } from '@contracts/pageNumbers';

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
        Array.from({ length: 20 }, () => ({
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
        const expectedHeight = 241 * Math.floor(792 * 3.8) + 240 * 76 + 2 * 20;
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
        expect(virtualization.topVirtualSpacerStyle.value).toMatchObject({ height: '100px' });
        expect(virtualization.bottomVirtualSpacerStyle.value).toMatchObject({ height: '220px' });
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
                { width: 300, height: 400, userUnit: 1 },
                { width: 600, height: 800, userUnit: 1 },
                { width: 1_200, height: 800, userUnit: 1 },
            ]),
            pageMetricsVersion: ref(1),
            effectiveScale,
            scaledMargin: ref(20),
            visibleRange: ref({ start: 1, end: 3 }),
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

        // An imperative refresh must preserve the painted outgoing page too.
        const style: Record<string, string> = {};
        const page = {
            dataset: { page: '1' },
            style: {
                setProperty: (name: string, value: string) => {
                    style[name] = value;
                },
            },
        };
        const root = { querySelectorAll: () => [page] } as unknown as HTMLElement;
        applyPagePlaceholderStyles(root, virtualization.getPagePlaceholderStyle);
        expect(style).toMatchObject({ width: '300px', height: '400px', '--scale-factor': '1' });
    });

    it('retains the painted pixel grid only on the outgoing page during a display change', async () => {
        const outputScale = ref(1.25);
        const navigationAnchorPage = ref<number | null>(null);
        const viewer = usePdfViewerVirtualization({
            physicalScrollOrigin: ref(0),
            performancePolicy: normalPerformancePolicy,
            bufferPages: computed(() => 2),
            viewMode: computed(() => 'single'),
            numPages: ref(2),
            currentPage: ref(1),
            continuousScroll: computed(() => true),
            basePageWidth: ref(803),
            basePageHeight: ref(1003),
            pageMetrics: ref([
                { width: 803, height: 1003 },
                { width: 803, height: 1003 },
            ]),
            pageMetricsVersion: ref(1),
            effectiveScale: ref(1),
            outputScale,
            scaledMargin: ref(20),
            visibleRange: ref({ start: 1, end: 2 }),
            navigationAnchorPage,
            getCommittedPageScale: () => 1,
        });
        const first = requirePageNumber(1);
        expect(viewer.getPagePlaceholderStyle(first)?.width).toBe('802.4px');
        navigationAnchorPage.value = 2;
        outputScale.value = 1.5;
        await nextTick();
        expect(viewer.getPagePlaceholderStyle(first)).toMatchObject({ width: '802.4px', height: '1002.4px' });
        expect(viewer.getPageScale(first)?.scaleRoundX).toBe(0.8);
        const nextWidth = `${String(1204 / 1.5)}px`;
        expect(viewer.getPagePlaceholderStyle(requirePageNumber(2))?.width).toBe(nextWidth);
        navigationAnchorPage.value = null;
        await nextTick();
        expect(viewer.getPagePlaceholderStyle(first)?.width).toBe(nextWidth);
    });

    it('snaps placeholder boxes and emits --scale-round-x/y identically across virtualization, imperative refresh, rotation, UserUnit, and width equalization', () => {
        const outputScale = ref(1.25);
        const viewRotation = ref<0 | 90 | 180 | 270>(90);
        const equalizePageWidths = ref(true);
        const effectiveScale = ref(1.39);
        // Raw PDF page 1: 300x400 points with userUnit=2 -> viewport@scale=1 is 600x800.
        // Page 2: 595.28x841.89 points with userUnit=1.
        const pageMetrics = ref<IPdfPageMetric[]>([
            { width: 600, height: 800, userUnit: 2 },
            { width: 595.28, height: 841.89, userUnit: 1 },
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
            visibleRange: ref({ start: 1, end: 2 }),
            navigationAnchorPage: ref(null),
        });

        for (const dpr of [1, 1.25, 1.5, 2, 3]) {
            outputScale.value = dpr;
            const layout = virtualization.pageLayout.value!;
            for (const pageNum of [1, 2]) {
                const pageNumber = requirePageNumber(pageNum);
                const style = virtualization.getPagePlaceholderStyle(pageNumber)!;
                const pageScale = virtualization.getPageScale(pageNumber)!;

                const width = Number.parseFloat(style.width!);
                const height = Number.parseFloat(style.height!);
                const roundX = Number.parseFloat(style['--scale-round-x']!);
                const roundY = Number.parseFloat(style['--scale-round-y']!);

                expect(roundX).toBe(pageScale.scaleRoundX);
                expect(roundY).toBe(pageScale.scaleRoundY);
                expect(getPageHeight(layout, pageNumber)).toBe(height);
                expect(roundX).toBe(1 / dpr);
                expect(Math.abs(width * dpr - Math.round(width * dpr))).toBeLessThan(1e-9);
                expect(Math.abs(height * dpr - Math.round(height * dpr))).toBeLessThan(1e-9);

                // The rotated UserUnit 2 page must retain its 834px edge at 139%
                // even though 1.39 * 600 evaluates to 833.9999999999999.
                if (pageNum === 1) {
                    expect(width).toBe(1112);
                    expect(height).toBe(dpr === 1.25 ? 833.6 : 834);
                }
                expect(style['--pdf-page-width']).toBe(style.width);
                expect(style['--pdf-page-height']).toBe(style.height);

                const domStyle: Record<string, string> & { setProperty?: (name: string, value: string) => void } = {};
                domStyle.setProperty = (name: string, value: string) => {
                    domStyle[name] = value;
                };
                const root = {
                    querySelectorAll: () => [{ dataset: { page: String(pageNum) }, style: domStyle }],
                } as unknown as HTMLElement;
                applyPagePlaceholderStyles(root, virtualization.getPagePlaceholderStyle);
                expect(domStyle.width).toBe(style.width);
                expect(domStyle.height).toBe(style.height);
                expect(domStyle['--scale-factor']).toBe(style['--scale-factor']);
                expect(domStyle['--user-unit']).toBe(style['--user-unit']);
                expect(domStyle['--scale-round-x']).toBe(style['--scale-round-x']);
                expect(domStyle['--scale-round-y']).toBe(style['--scale-round-y']);
            }
            // Page 2 top and leading spacer match mounted page 1 height + gap with zero jump.
            const page1Height = Number.parseFloat(virtualization.getPagePlaceholderStyle(requirePageNumber(1))!.height!);
            expect(getPageTop(layout, requirePageNumber(2))).toBe(20 + page1Height + 27.796875);
            expect(getLeadingSpacerHeightForPage(layout, 2)).toBe(page1Height);
        }
    });
});
