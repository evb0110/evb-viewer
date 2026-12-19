// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, nextTick, ref } from 'vue';
import { usePdfViewportViewModel } from '@app/modules/pdf-viewer/runtime/viewport/usePdfViewportViewModel';
import { createTestPdfViewportWritePort } from '@tests/helpers/createTestPdfViewportWritePort';
import { resolvePdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

const performancePolicy = resolvePdfRenderPerformancePolicy({
    lowCpu: false,
    lowMemory: false,
});

class ResizeObserverDouble {
    public static instances: ResizeObserverDouble[] = [];

    public observe = vi.fn();

    public unobserve = vi.fn();

    public disconnect = vi.fn();
    private readonly callback: ResizeObserverCallback;

    public constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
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
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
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
                    { width: 180, height: 260 }, // narrow cover (R1 indicator)
                    { width: 438, height: 632 }, // body
                    { width: 1100, height: 500 }, // wide fold-out -> 1320px at 600px row height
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
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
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

    it('centers fitting narrow pages and bounds slightly overflowing narrow pages in custom zoom on mixed-width documents', () => {
        const scope = effectScope();
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        const effectiveScale = ref(0.53);
        Object.defineProperty(container, 'clientWidth', {
            configurable: true,
            value: 360,
        });
        Object.defineProperty(container, 'scrollWidth', {
            configurable: true,
            get: () => Math.max(360, Math.round(1312 * effectiveScale.value + 32)),
        });
        container.scrollLeft = 0;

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
                basePageWidth: ref(560),
                basePageHeight: ref(1000),
                pageMetrics: ref([
                    { width: 560, height: 1000 }, // narrow active page
                    { width: 440, height: 1000 }, // narrower neighbor
                    { width: 1312, height: 900 }, // wide off-screen page
                ]),
                pageMetricsVersion: ref(0),
                effectiveScale,
                doesFitHeightSpreadFitWidth: () => false,
                scaledMargin: ref(16),
                visibleRange: ref({
                    start: 1,
                    end: 2,
                }),
                navigationAnchorPage: computed(() => null),
                physicalScrollOrigin: ref(0),
                scaleContainerStyle: computed(() => ({})),
                selectionMarkupStyle: computed(() => null),
                classState: {
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'custom' as const),
                },
            }),
        )!;
        try {
            // At 53%, visible pages 1-2 fit inside 360px, while off-screen page 3
            // makes the snapped track 727px wide. Horizontal pan stays locked and centered.
            const trackWidth53 = Math.floor(1312 * 0.53) + 32;
            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(true);
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(true);
            expect(container.scrollLeft).toBeCloseTo((trackWidth53 - 360) / 2, 4);

            // At 63%, page 1 (352px + 32px = 384px) overflows 360px by 24px.
            // Pan unlocks, and scrollLeft clamps strictly to page 1's bounds rather than
            // exposing empty track space from off-screen page 3 (858px wide).
            effectiveScale.value = 0.63;
            const page1Width63 = Math.floor(560 * 0.63);
            const trackWidth63 = Math.floor(1312 * 0.63) + 32;
            const page1Left63 = (trackWidth63 - page1Width63) / 2;
            const page1MinScrollLeft = page1Left63 - 16;
            const page1MaxScrollLeft = page1Left63 + page1Width63 + 16 - 360;

            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(false);
            container.scrollLeft = 0;
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(container.scrollLeft).toBeCloseTo(page1MinScrollLeft, 4);

            container.scrollLeft = trackWidth63 - 360;
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(container.scrollLeft).toBeCloseTo(page1MaxScrollLeft, 4);
        } finally {
            scope.stop();
        }
    });

    it('derives continuous horizontal scroll bounds from live scrollTop before visibleRange refreshes', () => {
        const scope = effectScope();
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        Object.defineProperties(container, {
            clientWidth: { configurable: true, value: 400 },
            clientHeight: { configurable: true, value: 400 },
            scrollWidth: { configurable: true, value: 1440 },
        });
        // Row 1 is 600x500 (top 20..520), row 2 is 1400x500 (top 540..1040).
        // A diagonal scroll brings row 2 into view while visibleRange still holds [1, 1].
        container.scrollTop = 300;
        container.scrollLeft = 800;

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
                basePageWidth: ref(600),
                basePageHeight: ref(500),
                pageMetrics: ref([
                    { width: 600, height: 500 },
                    { width: 1400, height: 500 },
                ]),
                pageMetricsVersion: ref(0),
                effectiveScale: ref(1),
                doesFitHeightSpreadFitWidth: () => false,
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
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'custom' as const),
                },
            }),
        )!;
        try {
            // Row 2 intersects [300, 700], so horizontal bounds are [0, 1040] and 800 stays unclamped.
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
            expect(container.scrollLeft).toBe(800);
        } finally {
            scope.stop();
        }
    });

    it('invalidates the horizontal clamp cache when equalizePageWidths toggles and preserves handoff spread bounds', async () => {
        const scope = effectScope();
        const equalizePageWidths = ref(false);
        const navigationAnchorPage = ref<number | null>(null);
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        Object.defineProperty(container, 'clientWidth', { configurable: true, value: 500 });
        Object.defineProperty(container, 'scrollWidth', { configurable: true, value: 700 });
        container.scrollLeft = 0;

        const page1 = document.createElement('div');
        page1.className = 'page_container';
        page1.dataset.page = '1';
        page1.style.width = '300px';
        page1.getBoundingClientRect = () => new DOMRect(100, 0, 300, 400);
        container.getBoundingClientRect = () => new DOMRect(0, 0, 500, 800);
        container.append(page1);

        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                equalizePageWidths: computed(() => equalizePageWidths.value),
                numPages: ref(3),
                currentPage: ref(1),
                continuousScroll: computed(() => false),
                basePageWidth: ref(600),
                basePageHeight: ref(800),
                pageMetrics: ref([
                    { width: 300, height: 400 },
                    { width: 600, height: 800 },
                    { width: 600, height: 800 },
                ]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale: ref(1),
                scaledMargin: ref(20),
                visibleRange: ref({ start: 1, end: 1 }),
                navigationAnchorPage: computed(() => navigationAnchorPage.value),
                physicalScrollOrigin: ref(0),
                getCommittedPageScale: (pageNumber) => (pageNumber === 1 ? 1 : null),
                scaleContainerStyle: computed(() => ({})),
                selectionMarkupStyle: computed(() => null),
                classState: {
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'custom' as const),
                },
            }),
        )!;
        try {
            // Prime DOM clamp cache while page 1 is 300px (fits 500px viewport -> locked).
            await nextTick();
            expect(viewModel.resolveHorizontalScrollClampForActiveSpread()?.shouldLock).toBe(true);

            // Mid-handoff toggle: page 1 keeps its preserved 300px width (<= 500px -> active spread still fits).
            navigationAnchorPage.value = 2;
            equalizePageWidths.value = true;
            expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(true);

            // After handoff ends, page 1 projects to 600px (> 500px -> unlocked) and clamp cache must not return stale lock.
            navigationAnchorPage.value = null;
            page1.getBoundingClientRect = () => new DOMRect(0, 0, 600, 800);
            expect(viewModel.viewerClass.value['pdfViewer--active-spread-fits-width']).toBe(false);
            expect(viewModel.resolveHorizontalScrollClampForActiveSpread()?.shouldLock).toBe(false);
        } finally {
            scope.stop();
        }
    });

    it('uses the snapped placeholder width to clamp horizontal pan before page mount at fractional display scales', () => {
        const scope = effectScope();
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        const outputScale = ref(1.25);
        Object.defineProperties(container, {
            clientWidth: { configurable: true, value: 864 },
            clientHeight: { configurable: true, value: 1209 },
            clientLeft: { value: 15 },
        });

        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                numPages: ref(1),
                currentPage: ref(1),
                continuousScroll: computed(() => false),
                basePageWidth: ref(593.31),
                basePageHeight: ref(841.89),
                pageMetrics: ref([{ width: 593.31, height: 841.89 }]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale: ref(1.39),
                outputScale,
                scaledMargin: ref(20),
                visibleRange: ref({ start: 1, end: 1 }),
                navigationAnchorPage: computed(() => null),
                physicalScrollOrigin: ref(0),
                scaleContainerStyle: computed(() => ({})),
                selectionMarkupStyle: computed(() => null),
                classState: {
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'custom' as const),
                },
            }),
        )!;
        try {
            expect(viewModel.getPagePlaceholderStyle(1 as never)).toMatchObject({
                width: '824px',
                height: '1169.6px',
                '--scale-round-x': '0.8px',
                '--scale-round-y': '0.8px',
            });
            // Before mount, the 824.70px raw page snaps to 824px. With gutters it fits exactly.
            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(true);
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(true);
            expect(viewModel.scrollTrackExtent.value).toBe(864);
            outputScale.value = 1.5;
            const width = 1237 / 1.5;
            expect(viewModel.getPagePlaceholderStyle(1 as never)).toMatchObject({
                width: `${String(width)}px`,
                height: '1170px',
                '--scale-round-x': `${String(1 / 1.5)}px`,
                '--scale-round-y': `${String(1 / 1.5)}px`,
            });
            expect(viewModel.containerStyle.value['--pdf-virtual-scroll-width']).toBe(`${String(width + 40)}px`);
            expect(viewModel.scrollTrackExtent.value).toBe(width + 40);
            // The new grid moves the page edge by less than one device pixel, inside the clamp slack.
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(true);
            // A disappearing scrollbar cannot change the width of the page track.
            Object.defineProperty(container, 'clientHeight', { value: 1210 });
            ResizeObserverDouble.instances[0]!.trigger();
            expect(viewModel.scrollTrackExtent.value).toBe(width + 40);
            // Narrowing past the horizontal clamp slack unlocks horizontal scrolling.
            Object.defineProperty(container, 'clientWidth', { value: 862 });
            ResizeObserverDouble.instances[0]!.trigger();
            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(false);
            expect(viewModel.syncHorizontalScrollForZoomMode()).toBe(false);
        } finally {
            scope.stop();
        }
    });

    it('evaluates isActiveSpreadHorizontalScrollLocked on visibleRange changes without mid-render DOM layout reads', async () => {
        const scope = effectScope();
        const writePort = createTestPdfViewportWritePort();
        const container = document.createElement('div');
        let clientWidthReads = 0;
        let clientHeightReads = 0;
        let scrollTopReads = 0;
        let scrollWidthReads = 0;
        let currentClientWidth = 700;
        let currentClientHeight = 800;
        Object.defineProperty(container, 'clientWidth', {
            configurable: true,
            get: () => {
                clientWidthReads += 1;
                return currentClientWidth;
            },
        });
        Object.defineProperty(container, 'clientHeight', {
            configurable: true,
            get: () => {
                clientHeightReads += 1;
                return currentClientHeight;
            },
        });
        Object.defineProperty(container, 'scrollTop', {
            configurable: true,
            get: () => {
                scrollTopReads += 1;
                return 0;
            },
        });
        Object.defineProperty(container, 'scrollWidth', {
            configurable: true,
            get: () => {
                scrollWidthReads += 1;
                return 1_100;
            },
        });

        const visibleRange = ref({ start: 1, end: 1 });
        const currentPage = ref(1);
        const isResizing = ref(false);
        const viewModel = scope.run(() =>
            usePdfViewportViewModel({
                performancePolicy,
                isActive: computed(() => true),
                isResizing: computed(() => isResizing.value),
                viewportWritePort: writePort.port,
                viewerContainer: ref(container),
                bufferPages: computed(() => 2),
                viewMode: computed(() => 'single' as const),
                numPages: ref(3),
                currentPage,
                continuousScroll: computed(() => true),
                basePageWidth: ref(500),
                basePageHeight: ref(800),
                pageMetrics: ref([
                    { width: 500, height: 800 },
                    { width: 900, height: 800 },
                    { width: 500, height: 800 },
                ]),
                pageMetricsVersion: ref(0),
                doesFitHeightSpreadFitWidth: () => false,
                effectiveScale: ref(1),
                scaledMargin: ref(20),
                visibleRange,
                navigationAnchorPage: computed(() => null),
                physicalScrollOrigin: ref(0),
                scaleContainerStyle: computed(() => ({})),
                selectionMarkupStyle: computed(() => null),
                classState: {
                    isDragging: ref(false),
                    isViewerPanDragModeActive: computed(() => false),
                    isSelectionMarkupToolActive: computed(() => false),
                    isPlacementToolActive: computed(() => false),
                    isTextSelectionModeActive: computed(() => false),
                    fitMode: computed(() => 'width' as const),
                    zoomMode: computed(() => 'custom' as const),
                },
            }),
        )!;
        try {
            // Seed ResizeObserver cache once, then reset read counters.
            ResizeObserverDouble.instances[0]!.trigger();
            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(true);
            clientWidthReads = 0;
            clientHeightReads = 0;
            scrollTopReads = 0;
            scrollWidthReads = 0;

            // Scrolling onto wide page 2 recomputes lock state using cached box + reactive visibleRange only.
            visibleRange.value = { start: 2, end: 2 };
            currentPage.value = 2;
            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(false);
            expect(clientWidthReads).toBe(0);
            expect(clientHeightReads).toBe(0);
            expect(scrollTopReads).toBe(0);
            expect(scrollWidthReads).toBe(0);

            // ResizeObserver refreshes cached box even while isResizing is true.
            isResizing.value = true;
            await nextTick();
            currentClientWidth = 1_000;
            currentClientHeight = 900;
            ResizeObserverDouble.instances[0]!.trigger();
            expect(clientWidthReads).toBe(1);
            expect(clientHeightReads).toBe(0);
            isResizing.value = false;
            await nextTick();
            expect(viewModel.isActiveSpreadHorizontalScrollLocked.value).toBe(true);
        } finally {
            scope.stop();
        }
    });
});
