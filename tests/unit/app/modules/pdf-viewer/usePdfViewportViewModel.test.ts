// @vitest-environment happy-dom

import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, effectScope, nextTick, ref} from 'vue';
import {usePdfViewportViewModel} from '@app/modules/pdf-viewer/runtime/viewport/usePdfViewportViewModel';
import {createTestPdfViewportWritePort} from '@tests/helpers/createTestPdfViewportWritePort';
import {resolvePdfRenderPerformancePolicy} from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

const performancePolicy = resolvePdfRenderPerformancePolicy({
    lowCpu: false,
    lowMemory: false,
});

class ResizeObserverDouble {
    public static instances: ResizeObserverDouble[] = [];

    public observe = vi.fn();

    public unobserve = vi.fn();

    public disconnect = vi.fn();

    public constructor(private readonly callback: ResizeObserverCallback) {
        ResizeObserverDouble.instances.push(this);
    }

    public trigger() {
        this.callback([], this);
    }
}

describe('usePdfViewportViewModel', () => {
    let originalResizeObserver: typeof ResizeObserver | undefined;

    beforeEach(() => {
        ResizeObserverDouble.instances.length = 0;
        originalResizeObserver = globalThis.ResizeObserver;
        Object.defineProperty(globalThis, 'ResizeObserver', {
            configurable: true,
            value: ResizeObserverDouble,
        });
    });

    afterEach(() => {
        Object.defineProperty(globalThis, 'ResizeObserver', {
            configurable: true,
            value: originalResizeObserver,
        });
        vi.restoreAllMocks();
    });

    it('keeps an outgoing facing spread wide during pending navigation', async () => {
        const scope = effectScope();
        const effectiveScale = ref(1);
        const navigationAnchorPage = ref<number | null>(null);
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        Object.defineProperty(container, 'clientWidth', {
            configurable: true,
            value: 500,
        });
        Object.defineProperty(container, 'scrollWidth', {
            configurable: true,
            value: 700,
        });
        container.scrollLeft = 50;

        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'facing' as const),
                numPages: ref(4),
                currentPage: ref(1),
                continuousScroll: computed(() => false),
                basePageWidth: ref(300),
                basePageHeight: ref(800),
                pageMetrics: ref([
                    {
                        width: 300,
                        height: 800,
                    },
                    {
                        width: 300,
                        height: 800,
                    },
                    {
                        width: 300,
                        height: 800,
                    },
                    {
                        width: 300,
                        height: 800,
                    },
                ]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale,
                scaledMargin: ref(20),
                visibleRange: ref({
                    start: 1,
                    end: 2,
                }),
                navigationAnchorPage: computed(() => navigationAnchorPage.value),
                physicalScrollOrigin: ref(0),
                getCommittedPageScale: (pageNumber) => (pageNumber <= 2 ? 1 : null),
                scaleContainerStyle: computed(() => ({})),
                selectionMarkupStyle: computed(() => null),
                classState: {
                    isAnySaving: computed(() => false),
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'fit-width' as const),
                },
            }),
        );
        try {
            if (!viewModel) {
                throw new Error('Failed to create viewport view model');
            }
            // The spread was laid out at scale 1; the navigation and the
            // narrower fit arrive together.
            await nextTick();
            navigationAnchorPage.value = 3;
            effectiveScale.value = 0.7;

            expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);

            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(container.scrollLeft).toBe(50);
            expect(writePort.writes).toHaveLength(0);
        } finally {
            scope.stop();
        }
    });

    it('never locks horizontal pan on a narrow R1 cover while a wider row is visible and aligns virtual scroll width (D1)', () => {
        const scope = effectScope();
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        Object.defineProperty(container, 'clientWidth', {
            configurable: true,
            value: 900,
        });
        Object.defineProperty(container, 'scrollWidth', {
            configurable: true,
            value: 1400,
        });
        container.scrollLeft = 80;

        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                numPages: ref(3),
                currentPage: ref(1),
                continuousScroll: computed(() => true),
                basePageWidth: ref(180),
                basePageHeight: ref(260),
                pageMetrics: ref([
                    {width: 180, height: 260}, // narrow cover (R1 indicator)
                    {width: 438, height: 632}, // body
                    {width: 1100, height: 500}, // wide fold-out -> 1320px at 600px row height
                ]),
                pageMetricsVersion: ref(0),
                effectiveScale: ref(1),
                rowScaleMode: computed(() => 'fit-height' as const),
                targetRowHeight: ref(600),
                shouldReserveFitHeightHorizontalScrollbar: () => true,
                doesFitHeightSpreadFitWidth: () => false,
                scaledMargin: ref(20),
                visibleRange: ref({
                    start: 1,
                    end: 3,
                }),
                navigationAnchorPage: computed(() => null),
                physicalScrollOrigin: ref(0),
                scaleContainerStyle: computed(() => ({})),
                selectionMarkupStyle: computed(() => null),
                classState: {
                    isAnySaving: computed(() => false),
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'height' as const),
                    zoomMode: computed(() => 'fit-height' as const),
                },
            }),
        )!;
        try {
            expect(viewModel.viewerClass.value['pdfViewer--fit-height-overflow']).toBe(true);
            expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);
            expect(viewModel.isHorizontalScrollLocked.value).toBe(false);
            // Unified horizontal extent: 1100 * (600/500) + 40 = 1360px (not the narrow cover's width!).
            expect(viewModel.containerStyle.value['--pdf-virtual-scroll-width']).toBe('1360px');
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(container.scrollLeft).toBe(80);
        } finally {
            scope.stop();
        }
    });
});
