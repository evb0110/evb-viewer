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

    it('updates active-spread horizontal lock when the viewer width changes', async () => {
        const scope = effectScope();
        const container = document.createElement('div');
        let clientWidth = 500;
        Object.defineProperty(container, 'clientWidth', {
            configurable: true,
            get: () => clientWidth,
        });
        Object.defineProperty(container, 'scrollWidth', {
            configurable: true,
            get: () => 700,
        });
        container.scrollLeft = 0;
        const isActive = ref(true);

        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => isActive.value),
                viewportWritePort: createTestPdfViewportWritePort().port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                numPages: ref(1),
                currentPage: ref(1),
                continuousScroll: computed(() => false),
                basePageWidth: ref(600),
                basePageHeight: ref(800),
                pageMetrics: ref([
                    {
                        width: 600,
                        height: 800,
                    },
                ]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale: ref(1),
                scaledMargin: ref(20),
                visibleRange: ref({
                    start: 1,
                    end: 1,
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
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'fit-width' as const),
                },
            }),
        );
        if (!viewModel) {
            throw new Error('Failed to create viewport view model');
        }

        expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);

        await nextTick();
        clientWidth = 630;
        container.scrollLeft = 5;
        ResizeObserverDouble.instances[0]?.trigger();

        // The paper fits, but its two 20 px gutters still need scrolling.
        expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);
        expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
        expect(container.scrollLeft).toBe(5);

        clientWidth = 700;
        ResizeObserverDouble.instances[0]?.trigger();

        expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(true);
        expect(viewModel.pagesToRender.value).toEqual([1]);

        isActive.value = false;
        expect(viewModel.pagesToRender.value).toEqual([1]);

        scope.stop();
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

    it('skips horizontal clamping while the current page is outside the live document', () => {
        const scope = effectScope();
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
        const numPages = ref(6);
        const currentPage = ref(5);

        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                numPages,
                currentPage,
                continuousScroll: computed(() => false),
                basePageWidth: ref(600),
                basePageHeight: ref(800),
                pageMetrics: ref([
                    {
                        width: 600,
                        height: 800,
                    },
                ]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale: ref(1),
                scaledMargin: ref(20),
                visibleRange: ref({
                    start: 1,
                    end: 1,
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
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'fit-width' as const),
                },
            }),
        );
        try {
            if (!viewModel) {
                throw new Error('Failed to create viewport view model');
            }

            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);

            numPages.value = 0;
            expect(() => viewModel.syncHorizontalScrollForZoomMode()).not.toThrow();
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);

            numPages.value = 3;
            expect(() => viewModel.syncHorizontalScrollForZoomMode()).not.toThrow();
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);

            numPages.value = 6;
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(writePort.writes).toHaveLength(0);
        } finally {
            scope.stop();
        }
    });

    it('unlocks Fit Width clamp when the active spread widens at the same effective scale and reuses cache when stable', async () => {
        const scope = effectScope();
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        Object.defineProperty(container, 'clientWidth', {
            configurable: true,
            value: 1_000,
        });
        Object.defineProperty(container, 'scrollWidth', {
            configurable: true,
            value: 1_500,
        });
        container.scrollLeft = 0;
        const containerBcr = vi.spyOn(container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 1_000, 800));

        const pageElement = document.createElement('div');
        pageElement.className = 'page_container';
        pageElement.dataset.page = '1';
        pageElement.style.width = '980px';
        let renderedWidth = 980;
        vi.spyOn(pageElement, 'getBoundingClientRect').mockImplementation(() => new DOMRect(10, 0, renderedWidth, 1_200));
        container.append(pageElement);

        const navigationAnchorPage = ref<number | null>(null);
        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                numPages: ref(2),
                currentPage: ref(1),
                continuousScroll: computed(() => true),
                basePageWidth: ref(980),
                basePageHeight: ref(1_200),
                pageMetrics: ref([
                    {width: 980, height: 1_200},
                    {width: 980, height: 1_200},
                ]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale: ref(1),
                scaledMargin: ref(0),
                visibleRange: ref({start: 1, end: 1}),
                navigationAnchorPage: computed(() => navigationAnchorPage.value),
                navigationVisualHandoffTargetPage: computed(() => navigationAnchorPage.value),
                physicalScrollOrigin: ref(0),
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
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(true);
            expect(viewModel.viewerClass.value['pdfViewer--fit-width-page-fits']).toBe(true);
            const callsAfterFirst = containerBcr.mock.calls.length;

            // Stable active spread and unchanged scrollLeft reuse the cached clamp without re-reading layout.
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(true);
            expect(containerBcr.mock.calls.length).toBe(callsAfterFirst);

            // Widening the mounted page box and delivering its ResizeObserver callback
            // unlocks the reactive Fit Width lock class without waiting for a manual sync or scroll.
            renderedWidth = 1_500;
            ResizeObserverDouble.instances[1]?.trigger();
            expect(viewModel.viewerClass.value['pdfViewer--fit-width-page-fits']).toBe(false);
            expect(containerBcr.mock.calls.length).toBeGreaterThan(callsAfterFirst);

            // Remounting the page element also invalidates the cache.
            const callsAfterWiden = containerBcr.mock.calls.length;
            const replacement = document.createElement('div');
            replacement.className = 'page_container';
            replacement.dataset.page = '1';
            replacement.style.width = '980px';
            vi.spyOn(replacement, 'getBoundingClientRect').mockReturnValue(new DOMRect(10, 0, 960, 1_200));
            pageElement.replaceWith(replacement);
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(true);
            expect(containerBcr.mock.calls.length).toBeGreaterThan(callsAfterWiden);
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
