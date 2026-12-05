import {describe, expect, it} from 'vitest';
import {computed, ref} from 'vue';
import type {TPdfViewMode} from '@contracts/shared';
import {
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    usePdfViewerVirtualization,
} from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerVirtualization';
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
        const expectedHeight = 241 * 792 * 3.8 + 242 * 20;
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
});
