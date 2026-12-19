import type { IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';
import { findInitialRenderAuthorityViolations } from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import type * as PdfPageRendererModule from '@app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer';
import type { IPdfDocument, IPdfPage } from '@app/types/pdfDocument';
// @vitest-environment happy-dom

import { requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import { getLayoutPageTop } from '@app/modules/document-viewer/public';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { computed, createApp, defineComponent, nextTick, ref, shallowRef, toValue, watch } from 'vue';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import type { IPdfDocumentTransition, TPdfDocumentView } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import { createPdfViewportSession, type IPdfViewportDemand } from '@app/modules/pdf-viewer/runtime/sessions/createPdfViewportSession';
import { createPdfPageRasterScheduler } from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import { createWorkspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import { pdfViewportScrollActivity } from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';
import { createPdfRenderingSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfRenderingSession';
import type { IPdfPageRasterScheduler } from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import { resolvePdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import * as performanceProfileModule from '@app/utils/performanceProfile';
import {
    createDocumentOpenSurfaceSession,
    type IDocumentOpenSurfaceSession,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import { createDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import {
    createPageNavigationRequest,
    type IDocumentNavigationTicket,
} from '@app/modules/document-viewer/navigation/documentNavigationRequest';
import {
    createDocumentViewportWritePort,
    fenceDocumentViewportPaneRelocationScroll,
    observeDocumentViewportWheelInteraction,
} from '@app/modules/document-viewer/runtime/documentViewportWritePort';
import { resolveDocumentPinchZoomDeltaPx } from '@app/modules/document-viewer/input/documentWheelInteraction';
import type { IPdfViewportWritePort } from '@app/modules/pdf-viewer/runtime/viewport/pdfViewportWritePort';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { IDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import { createTestPdfViewportWritePort } from '@tests/helpers/createTestPdfViewportWritePort';
import { usePdfViewerWheelZoom } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerWheelZoom';
import { ZOOM } from '@app/constants/pdfLayout';
import type { IFailureToastTarget } from '@app/composables/useFailureToast';
import { renderToString } from 'vue/server-renderer';
import { requireEpochMs } from '@contracts/timestamps';
import { cast } from '@tests/helpers/cast';

// Nuxt supplies these globals when the renderer owns its failure presenter.
const toasts: Array<Parameters<IFailureToastTarget['add']>[0]> = [];
vi.stubGlobal('useToast', () => ({ add: (toast: Parameters<IFailureToastTarget['add']>[0]) => toasts.push(toast) }));
vi.mock('@app/utils/appLocaleRuntime', async (importOriginal) => importOriginal());
afterAll(() => vi.unstubAllGlobals());

vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        diagnostic: vi.fn(),
        diagnosticThrottled: vi.fn(),
        error: vi.fn(),
        warn: vi.fn(),
        warnThrottled: vi.fn(),
        debug: vi.fn(),
    },
    setBrowserLogSink: vi.fn(),
}));

vi.mock('@app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer', async (importOriginal) => {
    const original = await importOriginal<typeof PdfPageRendererModule>();
    return {
        usePdfPageRenderer: (...args: Parameters<typeof original.usePdfPageRenderer>) => {
            const renderer = original.usePdfPageRenderer(...args);
            if (typeof args[0].document.leasePage === 'function') {
                return renderer;
            }
            return {
                ...renderer,
                // These canvas behavior fixtures do not acquire pages for optional DOM layers.
                renderLayerPromotions: async () => {},
                renderCommittedPageLayers: async (
                    _commit: Parameters<ReturnType<typeof original.usePdfPageRenderer>['renderCommittedPageLayers']>[0],
                    publishRaster?: (layers: 'canvas-only') => boolean,
                ) => {
                    publishRaster?.('canvas-only');
                },
            };
        },
    };
});

const performancePolicy = resolvePdfRenderPerformancePolicy({
    lowCpu: false,
    lowMemory: false,
});

function defineDimension(element: HTMLElement, property: string, value: number) {
    Object.defineProperty(element, property, {
        configurable: true,
        value,
    });
}

function appendPageBox(
    container: HTMLElement,
    page: number,
    box: {
        height: number;
        left?: number;
        top: number;
        width?: number;
    },
) {
    const element = document.createElement('div');
    element.className = 'page_container';
    element.dataset.page = String(page);
    defineDimension(element, 'offsetTop', box.top);
    defineDimension(element, 'offsetHeight', box.height);
    defineDimension(element, 'offsetLeft', box.left ?? 0);
    defineDimension(element, 'offsetWidth', box.width ?? 600);
    container.append(element);
    return element;
}

/**
 * Records what a session observes; `deliver` reports a layout change to the
 * observers of `element`, as the browser does after layout.
 */
function installGeometryObservers() {
    const original = globalThis.ResizeObserver;
    const observers = new Set<{ callback: ResizeObserverCallback; elements: Set<Element>; observer: ResizeObserver }>();
    globalThis.ResizeObserver = class {
        private readonly record;
        constructor(callback: ResizeObserverCallback) {
            this.record = {
                callback,
                elements: new Set<Element>(),
                observer: this as unknown as ResizeObserver,
            };
            observers.add(this.record);
        }
        observe(element: Element) {
            this.record.elements.add(element);
        }
        unobserve(element: Element) {
            this.record.elements.delete(element);
        }
        disconnect() {
            this.record.elements.clear();
        }
    } as unknown as typeof ResizeObserver;
    return {
        isObserved: (element: Element) => [...observers].some((record) => record.elements.has(element)),
        deliver(element: Element) {
            for (const record of observers) {
                if (record.elements.has(element)) {
                    record.callback([{ target: element } as ResizeObserverEntry], record.observer);
                }
            }
        },
        restore() {
            globalThis.ResizeObserver = original;
        },
    };
}

function createDocumentFixture(pageCount = 100) {
    const subscribers: Array<(transition: IPdfDocumentTransition) => void | Promise<void>> = [];
    const pageMetrics = ref(
        Array.from({ length: pageCount }, () => ({
            width: 600,
            height: 900,
        })),
    );
    const pageMetricsVersion = ref(0);
    const document = { numPages: pageCount } as IPdfDocument;
    const loadToken = ref(1);
    const loadedPageMetrics = new Set<number>();
    const fixture = {
        pdfDocument: shallowRef<IPdfDocument | null>(document),
        numPages: ref(pageCount),
        isLoading: ref(false),
        basePageWidth: ref<number | null>(600),
        basePageHeight: ref<number | null>(900),
        pageMetrics,
        pageMetricsVersion,
        acceptedSource: computed(() => new Blob(['pdf'], { type: 'application/pdf' })),
        ensurePageMetricsInRange: vi.fn(async (start: number, end: number) => {
            for (let page = start; page <= end; page += 1) {
                loadedPageMetrics.add(page);
            }
            return true;
        }),
        /** Pages whose metrics the document has read from the PDF. */
        loadedPageMetrics,
        hasExactPageGeometry: vi.fn(() => true),
        captureFence: () => ({
            loadToken: loadToken.value,
            documentVersion: 1,
            documentRevision: 'revision-1',
            openSurfaceGeneration: 1,
        }),
        isCurrent: () => true,
        loadToken,
        getRenderVersion: () => 1,
        subscribe(callback: (transition: IPdfDocumentTransition) => void | Promise<void>) {
            subscribers.push(callback);
            return () => {
                const index = subscribers.indexOf(callback);
                if (index >= 0) {
                    subscribers.splice(index, 1);
                }
            };
        },
        disposers: [] as Array<() => void | Promise<void>>,
        registerDisposable(disposer: () => void | Promise<void>) {
            this.disposers.push(disposer);
        },
        // Read by the rendering session when a fixture attaches one.
        rasterScheduler: null as IPdfPageRasterScheduler | null,
        pendingPageMutationRevisionSwap: null as {
            revision: string;
            invalidatedPages: readonly number[];
            preservePageMetrics: boolean;
        } | null,
        activeLoadPlan: {
            isSelectiveReload: false,
            preserveVisibleContent: false,
        },
        openSurfaceGeneration: 1,
        openSurfaceRevision: 'revision-1',
        evictPage: vi.fn(),
        nextReloadPreservesVisibleContent: false,
        preserveNextReloadVisibleContent(shouldPreserve: boolean) {
            this.nextReloadPreservesVisibleContent = shouldPreserve;
        },
        carryAnchorThroughPageMutation: vi.fn((anchor: unknown) => anchor),
        async emit(transition: IPdfDocumentTransition) {
            for (const subscriber of [...subscribers]) {
                await subscriber(transition);
            }
        },
    };
    // The fixture supplies the document-session methods used by the viewport
    // session while keeping the page-source work out of these behavior tests.
    return fixture as typeof fixture & TPdfDocumentView;
}

function createChassisAuthority(surface: IDocumentOpenSurfaceSession) {
    return createDocumentViewerRuntime(ref('pdf'), surface);
}

function createViewportFixture(
    input: {
        bufferPages?: number;
        documentRevisionToken?: Ref<TDocumentRevisionToken | null>;
        chassisAuthority?: IDocumentViewerRuntime;
        continuousScroll?: boolean | Ref<boolean>;
        fitMode?: Ref<'width' | 'height'>;
        isActive?: Ref<boolean>;
        isResizing?: Ref<boolean>;
        isPageFreshlyRenderedForNavigation?: (pageNumber: number) => boolean;
        pageCount?: number;
        pageMetrics?: Array<{ width: number; height: number }>;
        settledMaxCanvasPixels?: number;
        settledMaxCanvasDimension?: number;
        /** Holds every page-metric read until it settles, from before the view mounts. */
        /** Attaches a rendering session whose rasters go through this scheduler. */
        rasterScheduler?: IPdfPageRasterScheduler;
        rasterDemand?: Ref<IPdfViewportDemand>;
        zoomGesture?: Ref<boolean>;
        leasePage?: TPdfDocumentView['leasePage'];
        /** The view's real write port, for sequences whose verdict the port owns. */
        viewportWritePort?: IPdfViewportWritePort;
        viewMode?: 'single' | 'facing' | 'facing-first-single';
        viewRotation?: Ref<0 | 90 | 180 | 270>;
        equalizePageWidths?: Ref<boolean>;
        outputScale?: Ref<number>;
        zoom?: Ref<number>;
        zoomMode?: 'custom' | 'fit-width' | 'fit-height';
    } = {},
) {
    const container = document.createElement('div');
    defineDimension(container, 'clientHeight', 800);
    defineDimension(container, 'clientWidth', 800);
    defineDimension(container, 'scrollHeight', 120_000);
    container.scrollTop = 0;
    const viewerContainer = ref<HTMLElement | null>(container);
    const documentSession = createDocumentFixture(input.pageCount);
    if (input.leasePage) {
        documentSession.leasePage = input.leasePage;
    }
    if (input.pageMetrics) {
        documentSession.pageMetrics.value = input.pageMetrics;
    }
    const zoom = input.zoom ?? ref(1);
    const outputScale = input.outputScale ?? ref(1);
    const zoomMode = ref(input.zoomMode ?? 'fit-width');
    const viewMode = ref(input.viewMode ?? 'single');
    const viewRotation = input.viewRotation ?? ref<0 | 90 | 180 | 270>(0);
    const equalizePageWidths = input.equalizePageWidths ?? ref(false);
    const fitMode = input.fitMode ?? ref<'width' | 'height'>('width');
    const isActive = input.isActive ?? ref(true);
    const emittedPages: number[] = [];
    const viewportWrites = createTestPdfViewportWritePort();
    const port = input.viewportWritePort ?? viewportWrites.port;
    let rendering: ReturnType<typeof createPdfRenderingSession> | undefined;
    // The viewport hands superseded rasters to the renderer, as the feature controller wires it.
    const cancelSupersededRasters = vi.fn(() => rendering?.cancelSupersededRasters());
    let viewport: ReturnType<typeof createPdfViewportSession> | undefined;
    const root = document.createElement('div');
    const app = createApp(
        defineComponent({
            name: 'PdfViewportSessionBehaviorFixture',
            setup() {
                viewport = createPdfViewportSession({
                    document: documentSession,
                    chassisAuthority: input.chassisAuthority ?? null,
                    performancePolicy,
                    settledMaxCanvasPixels: input.settledMaxCanvasPixels ?? 1_000_000,
                    ...(input.settledMaxCanvasDimension === undefined
                        ? {}
                        : { settledMaxCanvasDimension: input.settledMaxCanvasDimension }),
                    viewerContainer,
                    viewportWritePort: port,
                    zoom: computed(() => zoom.value),
                    zoomMode: computed(() => zoomMode.value),
                    fitMode: computed(() => fitMode.value),
                    viewMode: computed(() => viewMode.value),
                    viewRotation: computed(() => viewRotation.value),
                    equalizePageWidths: computed(() => equalizePageWidths.value),
                    continuousScroll: computed(() => toValue(input.continuousScroll ?? true)),
                    bufferPages: computed(() => input.bufferPages ?? 3),
                    isActive: computed(() => isActive.value),
                    isResizing: computed(() => input.isResizing?.value ?? false),
                    outputScale,
                    isPageFreshlyRenderedForNavigation: input.isPageFreshlyRenderedForNavigation ?? (() => true),
                    cancelSupersededRasters,
                    adoptResidentCanvas: (pageNumber) => rendering?.adoptResidentCanvas(pageNumber),
                    reconcileCommittedVisual: () => rendering?.reconcileCommittedVisual(),
                    selectionMarkupStyle: computed(() => null),
                    classState: {
                        isDragging: ref(false),
                        isViewerPanDragModeActive: computed(() => false),
                        isSelectionMarkupToolActive: computed(() => false),
                        isPlacementToolActive: computed(() => false),
                        isTextSelectionModeActive: computed(() => false),
                        fitMode: computed(() => fitMode.value),
                        zoomMode: computed(() => zoomMode.value),
                    },
                    emitZoomState: (state) => {
                        if (state.kind === 'custom') {
                            zoomMode.value = 'custom';
                            zoom.value = state.scale;
                        } else if (state.kind === 'fit') {
                            zoomMode.value = state.axis === 'width' ? 'fit-width' : 'fit-height';
                            fitMode.value = state.axis;
                        }
                    },
                    summarizeViewerStateForLog: vi.fn(),
                });
                watch(viewport.currentPage, (page) => emittedPages.push(page), {
                    flush: 'sync',
                    immediate: true,
                });
                if (input.rasterScheduler) {
                    documentSession.rasterScheduler = input.rasterScheduler;
                    rendering = createPdfRenderingSession({
                        document: documentSession,
                        viewport: {
                            ...viewport,
                            demand: input.rasterDemand ?? viewport.demand,
                            isZoomGestureActive: input.zoomGesture ?? viewport.isZoomGestureActive,
                        },
                        chassisAuthority: null,
                        openSurfaceRenderOwner: undefined,
                        performancePolicy,
                        viewerContainer,
                        isActive: computed(() => isActive.value),
                        isResizing: computed(() => input.isResizing?.value ?? false),
                        viewMode: computed(() => viewMode.value),
                        viewRotation: computed(() => viewRotation.value),
                        equalizePageWidths: computed(() => equalizePageWidths.value),
                        outputScale,
                        rasterDisplayProfile: computed(() => null),
                        bufferPages: computed(() => input.bufferPages ?? 3),
                        searchPageMatches: computed(() => new Map()),
                        currentSearchMatch: computed(() => null),
                        currentSearchMatchNavigationId: computed(() => 0),
                        workingCopyPath: computed(() => null),
                        documentRevisionToken: computed(() => input.documentRevisionToken?.value ?? null),
                        emitInitialVisualReady: vi.fn(),
                        emitLoadError: vi.fn(),
                    });
                }
                return () => null;
            },
        }),
    );
    app.mount(root);
    if (!viewport) {
        throw new Error('Failed to create PDF viewport session fixture');
    }
    return {
        app,
        container,
        // Unmounts and runs what the sessions registered, newest first, as closing the document does.
        async dispose() {
            app.unmount();
            for (const disposer of documentSession.disposers.splice(0).reverse()) {
                await disposer();
            }
        },
        cancelSupersededRasters,
        documentSession,
        emittedPages,
        fitMode,
        isActive,
        outputScale,
        viewerContainer,
        viewport,
        viewportWrites,
        rendering,
        equalizePageWidths,
        viewMode,
        zoom,
        zoomMode,
    };
}

/** Two real text layers on canvases whose replacement or text read we can hold in flight. */
function createZoomLayerFixture(options: {
    visible: number[];
    render?: (page: number) => { promise: Promise<void>; cancel: () => void };
    beforeText?: (page: number) => Promise<void>;
}) {
    const zoom = ref(1);
    const active = ref(false);
    const demand = shallowRef<IPdfViewportDemand>({
        revision: 1,
        visibleRange: { start: 1, end: options.visible.length },
        requiredPages: options.visible,
        nearbyPages: [],
        residentPages: options.visible,
        mountedPages: [1, 2],
        currentPage: 1,
        destinationPage: null,
        operational: true,
        mandatoryRaster: null,
    });
    const pages = [1, 2].map((pageNumber) =>
        cast<IPdfPage>({
            pageNumber,
            rotate: 0,
            getViewport: ({ scale }: { scale: number }) => ({
                width: 400 * scale,
                height: 500 * scale,
                scale,
                userUnit: 1,
                transform: [scale, 0, 0, -scale, 0, 500 * scale],
                rawDims: { pageWidth: 400, pageHeight: 500 },
            }),
            getAnnotations: async () => [],
            getTextContent: async () => {
                await options.beforeText?.(pageNumber);
                return {
                    items: [{ str: `Page ${pageNumber}`, transform: [12, 0, 0, 12, 10, 20], width: 40, height: 12, fontName: 'f1' }],
                    styles: { f1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2, vertical: false } },
                };
            },
            render: () => options.render?.(pageNumber) ?? { cancel() {}, promise: Promise.resolve() },
        }),
    );
    const leasePage = async (pageNumber: number) => ({ page: pages[pageNumber - 1]!, release() {} });
    const scheduler = createPdfPageRasterScheduler({
        documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'revision-1' },
        surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        leasePage,
    });
    const fixture = createViewportFixture({
        pageCount: 2,
        pageMetrics: pages.map(() => ({ width: 400, height: 500 })),
        zoomMode: 'custom',
        zoom,
        rasterScheduler: scheduler,
        rasterDemand: demand,
        zoomGesture: active,
        leasePage,
    });
    const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(() =>
        cast<CanvasRenderingContext2D>({
            drawImage: vi.fn(),
            isContextLost: () => false,
            measureText: () => ({ width: 20, fontBoundingBoxAscent: 10, fontBoundingBoxDescent: 2 }),
        }),
    );
    document.body.append(fixture.container);
    function mountPage(page: number) {
        const box = appendPageBox(fixture.container, page, { width: 400, height: 500, top: (page - 1) * 520 });
        for (const name of ['page_canvas__render-layer', 'text-layer', 'annotation-layer']) {
            const layer = document.createElement('div');
            layer.className = name;
            box.append(layer);
        }
        return box.querySelector<HTMLElement>('.text-layer')!;
    }
    const first = mountPage(1);
    const second = mountPage(2);
    function show(visible: number[]) {
        demand.value = {
            ...demand.value,
            revision: demand.value.revision + 1,
            visibleRange: { start: 1, end: visible.length },
            requiredPages: visible,
            residentPages: visible,
        };
    }
    show(options.visible);
    return {
        active,
        first,
        second,
        show,
        zoom,
        rendering: fixture.rendering!,
        async dispose() {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
        },
    };
}

/** Mounts a page with the raster host the rendering session paints into. */
function appendRasterTarget(container: HTMLElement, page: number) {
    const host = document.createElement('div');
    host.className = 'page_canvas__render-layer';
    appendPageBox(container, page, {
        height: 900,
        top: (page - 1) * 920,
    }).append(host);
}

function setCurrentPage(viewport: ReturnType<typeof createPdfViewportSession>, page: number) {
    // The user has moved the viewport to the top of this page.
    viewport.singlePageScroll.cancelProgrammaticNavigation('test-user-scroll', {
        affinity: 'start',
        page,
        pageXFraction: 0,
        pageYFraction: 0,
        viewportXFraction: 0,
        viewportYFraction: 0,
    });
}

function transition(phase: IPdfDocumentTransition['phase'], plan: IPdfDocumentTransition['plan']): IPdfDocumentTransition {
    return {
        phase,
        isSameDocumentRewrite: false,
        fence: {
            loadToken: 2,
            documentVersion: 2,
            documentRevision: 'revision-2',
            openSurfaceGeneration: 2,
        },
        plan,
        reason: 'test',
        isCurrent: () => true,
    };
}

describe('PdfViewportSession behavior', () => {
    it.each(['zoom', 'Retry', 'relayout after failure'] as const)(
        'keeps a queued %s raster alive when demand is published again',
        async (reason) => {
            const lease = Promise.withResolvers<undefined>();
            const signals: AbortSignal[] = [];
            let fail = reason !== 'zoom';
            const page = Object.assign(Object.create(null), {
                pageNumber: 1,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({ scale }: { scale: number }) => ({
                    width: 600 * scale,
                    height: 900 * scale,
                    userUnit: 1,
                    rawDims: {
                        pageWidth: 600,
                        pageHeight: 900,
                    },
                }),
                render: () => ({
                    promise: fail ? Promise.reject(new Error('page failed')) : Promise.resolve(),
                    cancel() {},
                }),
            });
            let holdLease = false;
            const scheduler = createPdfPageRasterScheduler({
                documentFence: {
                    loadToken: 1,
                    documentVersion: 1,
                    documentRevision: 'revision-1',
                },
                maxConcurrency: 1,
                leasePage: async (_page, _retention, signal) => {
                    if (holdLease) {
                        signals.push(signal!);
                        await lease.promise;
                    }
                    return {
                        page,
                        release() {},
                    };
                },
                surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
            });
            const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
            const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
            const fixture = createViewportFixture({
                pageCount: 1,
                bufferPages: 0,
                rasterScheduler: scheduler,
                zoomMode: 'custom',
            });
            document.body.append(fixture.container);
            appendRasterTarget(fixture.container, 1);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));
            const rendering = fixture.rendering!;
            try {
                await rendering.renderVisiblePages({
                    start: 1,
                    end: 1,
                });
                expect(rendering.isPageRenderFailed(requirePageNumber(1))).toBe(fail);
                const previousCanvas = fixture.container.querySelector('canvas');
                fail = false;
                holdLease = true;
                fixture.zoom.value = 2;
                const raster = rendering.renderVisiblePages(
                    {
                        start: 1,
                        end: 1,
                    },
                    { forceRerender: reason === 'Retry' },
                );
                await expect.poll(() => signals.length).toBe(1);
                const republished = rendering.renderVisiblePages({
                    start: 1,
                    end: 1,
                });
                await nextTick();
                await Promise.resolve();
                expect(signals[0]!.aborted).toBe(false);
                lease.resolve(undefined);
                await Promise.all([raster, republished]);
                expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
                expect(rendering.isPageRenderFailed(requirePageNumber(1))).toBe(false);
                const canvas = fixture.container.querySelector('canvas');
                expect(canvas).not.toBe(previousCanvas);
                expect(canvas!.width * canvas!.height).toBeGreaterThan(0);
            } finally {
                lease.resolve(undefined);
                await fixture.dispose();
                await scheduler.dispose();
                fixture.container.remove();
                context.mockRestore();
                animation.mockRestore();
            }
        },
    );

    it.each([false, true])(
        'explains an invalid viewport without re-demanding it, and redraws it on Retry (relayout: %s)',
        async (relayout) => {
            toasts.length = 0;
            vi.mocked(BrowserLogger.error).mockReturnValue({
                eventId: '0123456789abcdef0123456789abcdef',
                code: 'RENDERER_PDF_PAGE_RENDER_FAILED',
                occurredAt: requireEpochMs(Date.now()),
                severity: 'error',
            });
            let invalid = true;
            let hold = false;
            const held = Promise.withResolvers<undefined>();
            const started = Promise.withResolvers<undefined>();
            const cancelled = new Error('Render cancelled by Retry');
            cancelled.name = 'RenderingCancelledException';
            const page = cast<IPdfPage>({
                pageNumber: 1,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({ scale }: { scale: number }) => ({
                    width: invalid ? Infinity : 600 * scale,
                    height: invalid ? Infinity : 900 * scale,
                    userUnit: 1,
                    rawDims: {
                        pageWidth: 600,
                        pageHeight: 900,
                    },
                }),
                render: () => {
                    if (!hold) {
                        return {
                            promise: Promise.resolve(),
                            cancel() {},
                        };
                    }
                    started.resolve(undefined);
                    return {
                        promise: held.promise,
                        cancel: () => held.reject(cancelled),
                    };
                },
            });
            const scheduler = createPdfPageRasterScheduler({
                documentFence: {
                    loadToken: 1,
                    documentVersion: 1,
                    documentRevision: 'revision-1',
                },
                leasePage: async () => ({
                    page,
                    release() {},
                }),
                surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
            });
            const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
            const fixture = createViewportFixture({
                pageCount: 1,
                bufferPages: 0,
                rasterScheduler: scheduler,
            });
            document.body.append(fixture.container);
            appendRasterTarget(fixture.container, 1);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));
            try {
                let settled = false;
                const raster = fixture
                    .rendering!.renderVisiblePages({
                        start: 1,
                        end: 1,
                    })
                    .then(() => {
                        settled = true;
                    });
                await expect.poll(() => toasts.length, { timeout: 1_000 }).toBe(1);
                await expect.poll(() => settled, { timeout: 500 }).toBe(true);
                await raster;
                expect(fixture.rendering!.isPageRenderFailed(requirePageNumber(1))).toBe(true);
                expect(fixture.container.querySelector('canvas')).toBeNull();
                const description = toasts[0]!.description;
                if (typeof description !== 'function') {
                    throw new Error('Expected a failure description');
                }
                expect(await renderToString(description())).toContain('Unable to render this page');
                const retry = toasts[0]!.actions?.find((action) => action.label === 'Retry');
                expect(retry).toBeDefined();
                await new Promise((resolve) => window.requestAnimationFrame(() => window.requestAnimationFrame(resolve)));
                expect(toasts).toHaveLength(1);
                expect(fixture.rendering!.isPageRenderFailed(requirePageNumber(1))).toBe(true);
                invalid = false;
                if (relayout) {
                    hold = true;
                    fixture.zoomMode.value = 'custom';
                    fixture.zoom.value = 2;
                    await nextTick();
                    void fixture.rendering!.renderVisiblePages({
                        start: 1,
                        end: 1,
                    });
                    await started.promise;
                    hold = false;
                }
                retry!.onClick();
                await expect.poll(() => fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
                expect(fixture.rendering!.isPageRenderFailed(requirePageNumber(1))).toBe(false);
                expect(fixture.container.querySelector('canvas')!.width).toBeGreaterThan(0);
            } finally {
                if (relayout) {
                    held.reject(cancelled);
                }
                await fixture.dispose();
                await scheduler.dispose();
                fixture.container.remove();
                context.mockRestore();
                vi.mocked(BrowserLogger.error).mockReset();
            }
        },
    );

    it('keeps the opening render authority when annotations become ready before its canvas', async () => {
        const projectionReady = ref(false);
        const ownership = Promise.withResolvers<undefined>();
        const preparationStarted = Promise.withResolvers<undefined>();
        const traceWindow = Object.assign(window, {
            __pdfRenderTrace: true,
            __pdfRenderTraceBuffer: new Array<IPdfRenderTraceEntry>(),
        });
        const page = Object.assign(Object.create(null), {
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [{ annotationType: 13 }],
            getViewport: ({ scale }: { scale: number }) => ({
                width: 600 * scale,
                height: 900 * scale,
                userUnit: 1,
                rawDims: {
                    pageWidth: 600,
                    pageHeight: 900,
                },
            }),
            render: ({ canvas, annotations }: { canvas: HTMLCanvasElement; annotations?: 'include' | 'exclude' }) => {
                canvas.dataset.annotations = String(annotations !== 'exclude');
                preparationStarted.resolve(undefined);
                return {
                    promise: Promise.resolve(),
                    cancel() {},
                };
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {
                loadToken: 1,
                documentVersion: 1,
                documentRevision: 'revision-1',
            },
            maxConcurrency: 1,
            leasePage: async () => ({
                page,
                release() {},
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
        });
        const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            pageCount: 1,
            bufferPages: 0,
            rasterScheduler: scheduler,
        });
        document.body.append(fixture.container);
        appendRasterTarget(fixture.container, 1);
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        fixture.viewport.markPageMounted(requirePageNumber(1));
        const rendering = fixture.rendering!;
        const projection = {
            annotationProjectionReady: projectionReady,
            hiddenAnnotationIds: ref(new Set<string>()),
            canvasHiddenAnnotationIds: ref(new Set<string>()),
            thumbnailHiddenAnnotationIds: ref(new Set<string>()),
            paintIdentity: () => '',
            async preparePagePaint() {
                preparationStarted.resolve(undefined);
                await ownership.promise;
                projectionReady.value = true;
                return undefined;
            },
        };
        rendering.attachAnnotationProjection(projection);
        try {
            const raster = rendering.renderVisiblePages({
                start: 1,
                end: 1,
            });
            await preparationStarted.promise;
            for (let turn = 0; turn < 20; turn += 1) {
                await Promise.resolve();
            }
            expect(fixture.container.querySelector('canvas')).toBeNull();
            ownership.resolve(undefined);
            await raster;
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
            const canvas = fixture.container.querySelector('canvas');
            expect(canvas?.dataset.annotations).toBe('true');
            expect((canvas?.width ?? 0) * (canvas?.height ?? 0)).toBeGreaterThan(0);
            // The real-app opening contract counts authority through the first
            // mounted pixels, including a preparation superseded by annotations.
            expect(findInitialRenderAuthorityViolations(traceWindow.__pdfRenderTraceBuffer, 1)).toEqual([]);
        } finally {
            ownership.resolve(undefined);
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            animation.mockRestore();
            traceWindow.__pdfRenderTrace = false;
            traceWindow.__pdfRenderTraceBuffer = [];
        }
    });

    it('retains the wanted page while the measured visible range catches up', async () => {
        let pageDimensions = {
            width: 590,
            height: 900,
        };
        const replacementRaster = Promise.withResolvers<undefined>();
        let rasterCompletion: Promise<unknown> = Promise.resolve();
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({ scale }: { scale: number }) => ({
                width: pageDimensions.width * scale,
                height: pageDimensions.height * scale,
                userUnit: 1,
                rawDims: {
                    pageWidth: pageDimensions.width,
                    pageHeight: pageDimensions.height,
                },
            }),
            render: () => ({
                promise: rasterCompletion,
                cancel() {},
            }),
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {
                loadToken: 1,
                documentVersion: 1,
                documentRevision: 'revision-1',
            },
            leasePage: async () => ({
                page,
                release() {},
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
        });
        const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const demand = shallowRef<IPdfViewportDemand>({
            revision: 1,
            visibleRange: {
                start: 1,
                end: 1,
            },
            requiredPages: [1],
            nearbyPages: [],
            residentPages: [1],
            mountedPages: [1],
            currentPage: 1,
            destinationPage: null,
            operational: true,
            mandatoryRaster: null,
        });
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(requireDocumentRevisionToken('before-save'));
        const fixture = createViewportFixture({
            documentRevisionToken,
            rasterDemand: demand,
            pageCount: 2,
            bufferPages: 0,
            rasterScheduler: scheduler,
        });
        document.body.append(fixture.container);
        appendRasterTarget(fixture.container, 1);
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        fixture.viewport.markPageMounted(requirePageNumber(1));
        const presented = computed(() => fixture.rendering!.isPageRenderedForClass(requirePageNumber(1)));
        expect(presented.value).toBe(false);
        try {
            await fixture.rendering!.renderVisiblePages({
                start: 1,
                end: 1,
            });
            const canvas = fixture.container.querySelector('canvas')!;
            expect(canvas.width * canvas.height).toBeGreaterThan(0);
            expect(presented.value).toBe(true);
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            await fixture.rendering!.renderVisiblePages({
                start: 1,
                end: 1,
            });
            expect(fixture.container.querySelector('canvas')).toBe(canvas);
            documentRevisionToken.value = requireDocumentRevisionToken('after-save');
            expect(presented.value).toBe(true);
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(false);
            await nextTick();
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            fixture.documentSession.pendingPageMutationRevisionSwap = {
                revision: 'staged-mutation',
                invalidatedPages: [1],
                preservePageMetrics: true,
            };
            documentRevisionToken.value = requireDocumentRevisionToken('staged-mutation');
            await nextTick();
            expect(presented.value).toBe(true);
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(false);
            fixture.documentSession.pendingPageMutationRevisionSwap = null;
            rasterCompletion = replacementRaster.promise;
            pageDimensions = {
                width: 1_000,
                height: 500,
            };
            documentRevisionToken.value = requireDocumentRevisionToken('after-delete');
            fixture.documentSession.pageMetrics.value[0] = pageDimensions;
            expect(presented.value).toBe(false);
            expect(canvas.isConnected).toBe(true);
            const replacement = fixture.rendering!.renderVisiblePages({
                start: 1,
                end: 1,
            });
            await nextTick();
            expect(presented.value).toBe(false);
            replacementRaster.resolve(undefined);
            await replacement;
            expect(presented.value).toBe(true);
            const replacementCanvas = fixture.container.querySelector('canvas')!;
            expect(replacementCanvas).not.toBe(canvas);
            expect(replacementCanvas.width / replacementCanvas.height).toBeCloseTo(2, 1);
            // The same transient contract as the real paged First Page input:
            // the desired page is mounted before the measured range catches up.
            demand.value = {
                ...demand.value,
                currentPage: 1,
                visibleRange: {
                    start: 2,
                    end: 2,
                },
                requiredPages: [],
                residentPages: [],
                mandatoryRaster: null,
            };
            await fixture.rendering!.renderVisiblePages(
                {
                    start: 2,
                    end: 2,
                },
                {
                    rasterDemandPages: [],
                    suppressResidentRasterDemand: true,
                },
            );
            expect(fixture.container.querySelector('canvas')).toBe(replacementCanvas);
            expect(replacementCanvas.width * replacementCanvas.height).toBeGreaterThan(0);
            expect(fixture.rendering!.isPageRenderedForClass(requirePageNumber(1))).toBe(true);
        } finally {
            replacementRaster.resolve(undefined);
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            animation.mockRestore();
            context.mockRestore();
        }
    });

    it.each([
        {
            retained: true,
            publication: true,
        },
    ])(
        'settles failed annotation rendering once with retained=$retained and publication=$publication',
        async ({ retained, publication }) => {
            const projectionReady = ref(!retained);
            let failRender = !retained;
            let failedAttempts = 0;
            let rejectPendingAttempt!: (error: Error) => void;
            const page = Object.assign(Object.create(null), {
                pageNumber: 1,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({ scale }: { scale: number }) => ({
                    width: 600 * scale,
                    height: 900 * scale,
                    userUnit: 1,
                    rawDims: {
                        pageWidth: 600,
                        pageHeight: 900,
                    },
                }),
                render: () => {
                    let promise = Promise.resolve();
                    if (failRender) {
                        failedAttempts += 1;
                        promise = new Promise<void>((_resolve, reject) => {
                            rejectPendingAttempt = reject;
                        });
                    }
                    return {
                        promise,
                        cancel() {},
                    };
                },
            });
            const scheduler = createPdfPageRasterScheduler({
                documentFence: {
                    loadToken: 1,
                    documentVersion: 1,
                    documentRevision: 'revision-1',
                },
                maxConcurrency: 1,
                leasePage: async () => ({
                    page,
                    release() {},
                }),
                surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
            });
            const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
            const fixture = createViewportFixture({
                pageCount: 1,
                bufferPages: 0,
                rasterScheduler: scheduler,
            });
            const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
            document.body.append(fixture.container);
            appendRasterTarget(fixture.container, 1);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));
            const rendering = fixture.rendering!;
            const projection = {
                annotationProjectionReady: projectionReady,
                hiddenAnnotationIds: ref(new Set<string>()),
                canvasHiddenAnnotationIds: ref(new Set<string>()),
                thumbnailHiddenAnnotationIds: ref(new Set<string>()),
                paintIdentity: () => '',
                preparePagePaint: () => undefined,
            };
            rendering.attachAnnotationProjection(projection);
            try {
                if (retained) {
                    await rendering.renderVisiblePages({
                        start: 1,
                        end: 1,
                    });
                    expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
                    expect(rendering.isPageRenderedForClass(requirePageNumber(1))).toBe(true);
                }
                const oldCanvas = fixture.container.querySelector('canvas');
                expect(Boolean(oldCanvas)).toBe(retained);
                projectionReady.value = true;
                failRender = true;
                expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(retained);
                let settled = false;
                const wait = rendering
                    .renderVisiblePages(
                        {
                            start: 1,
                            end: 1,
                        },
                        { forceRerender: true },
                    )
                    .then(() => {
                        settled = true;
                    });
                await expect.poll(() => failedAttempts).toBe(1);
                expect(settled).toBe(false);
                rejectPendingAttempt(new Error('annotation appearance failed'));
                await expect.poll(() => settled, { timeout: 1_000 }).toBe(true);
                // A failed render is not tried again until demand changes.
                expect(failedAttempts).toBe(1);
                await wait;
                expect(rendering.isPageRenderFailed(requirePageNumber(1))).toBe(true);
                expect(fixture.container.querySelector('canvas')).toBe(oldCanvas);
                if (oldCanvas) {
                    expect(oldCanvas.width * oldCanvas.height).toBeGreaterThan(0);
                }
                failRender = false;
                if (publication) {
                    await expect(
                        rendering.publishAnnotationPaint(requirePageNumber(1), {
                            signature: '',
                            prepare: async () => ({
                                document: fixture.documentSession.pdfDocument.value!,
                                original: null,
                                annotations: [],
                                semanticInputs: [],
                                excludedIds: new Set<string>(),
                                signature: '',
                            }),
                            isCurrent: () => true,
                            commit: () => undefined,
                        }),
                    ).resolves.toBe(true);
                } else {
                    await rendering.renderVisiblePages(
                        {
                            start: 1,
                            end: 1,
                        },
                        { forceRerender: true },
                    );
                }
                expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
                expect(rendering.isPageRenderFailed(requirePageNumber(1))).toBe(false);
                expect(fixture.container.querySelector('canvas')).not.toBe(oldCanvas);
            } finally {
                rejectPendingAttempt?.(new Error('test cleanup'));
                await fixture.dispose();
                await scheduler.dispose();
                fixture.container.remove();
                context.mockRestore();
                animation.mockRestore();
            }
        },
    );

    it('keeps a shown nearby raster charged when demand narrows and disposes it under budget pressure', async () => {
        const pages = [1, 2].map((pageNumber) =>
            cast<IPdfPage>({
                pageNumber,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({ scale }: { scale: number }) => ({
                    width: 600 * scale,
                    height: 900 * scale,
                    userUnit: 1,
                    rawDims: {
                        pageWidth: 600,
                        pageHeight: 900,
                    },
                }),
                render: () => ({
                    promise: Promise.resolve(),
                    cancel() {},
                }),
            }),
        );
        const budget = createWorkspaceSurfaceBudgetController(100_000_000);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {
                loadToken: 1,
                documentVersion: 1,
                documentRevision: 'revision-1',
            },
            leasePage: async (pageNumber) => ({
                page: pages[pageNumber - 1]!,
                release() {},
            }),
            surfaceBudget: budget,
        });
        const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            rasterDemand: shallowRef<IPdfViewportDemand>({
                revision: 1,
                visibleRange: {
                    start: 1,
                    end: 1,
                },
                requiredPages: [1],
                nearbyPages: [2],
                residentPages: [1, 2],
                mountedPages: [1, 2],
                currentPage: 1,
                destinationPage: null,
                operational: true,
                mandatoryRaster: null,
            }),
            pageCount: 2,
            bufferPages: 0,
            rasterScheduler: scheduler,
        });
        document.body.append(fixture.container);
        appendRasterTarget(fixture.container, 1);
        appendRasterTarget(fixture.container, 2);
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        const rendering = fixture.rendering!;
        try {
            await rendering.renderVisiblePages({
                start: 1,
                end: 1,
            });
            await vi.waitFor(() => expect(fixture.container.querySelector('[data-page="2"] canvas')).not.toBeNull());
            const visibleCanvas = fixture.container.querySelector('[data-page="1"] canvas');
            const nearbyCanvas = fixture.container.querySelector<HTMLCanvasElement>('[data-page="2"] canvas')!;
            const charged = budget.getSnapshot().reservedBytes;
            // A narrower raster request drops the nearby page from the scheduler's demand, not the view's.
            await rendering.renderVisiblePages(
                {
                    start: 1,
                    end: 1,
                },
                {
                    bufferOverride: 0,
                    suppressResidentRasterDemand: true,
                },
            );
            expect(fixture.container.querySelector('[data-page="2"] canvas')).toBe(nearbyCanvas);
            expect(budget.getSnapshot().reservedBytes).toBe(charged);
            expect(
                budget.tryReserve({
                    scopeId: 'pressure',
                    category: 'pdf-thumbnail-canvas',
                    bytes: 100_000_000 - charged + 1,
                }),
            ).not.toBeNull();
            expect(fixture.container.querySelector('[data-page="2"] canvas')).toBeNull();
            expect(nearbyCanvas.width * nearbyCanvas.height).toBe(0);
            expect(fixture.container.querySelector('[data-page="1"] canvas')).toBe(visibleCanvas);
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            animation.mockRestore();
        }
    });

    it('remeasures continuous facing visibility as newly mounted rows settle without user scroll', async () => {
        const geometry = installGeometryObservers();
        const fixture = createViewportFixture({
            bufferPages: 0,
            continuousScroll: true,
            pageCount: 30,
            viewMode: 'facing',
            zoomMode: 'custom',
        });
        try {
            setCurrentPage(fixture.viewport, 9);
            fixture.viewport.visibleRange.value = {
                start: 9,
                end: 10,
            };
            await nextTick();

            const settlingRow: HTMLElement[] = [];
            for (const [page, top] of [
                [9, 0],
                [10, 0],
                [11, 400],
                [12, 400],
                [13, 810],
                [14, 810],
            ] as const) {
                const element = appendPageBox(fixture.container, page, {
                    height: 390,
                    top,
                });
                if (page >= 13) {
                    settlingRow.push(element);
                }
                fixture.viewport.markPageMounted(requirePageNumber(page));
            }
            await new Promise((resolve) => window.requestAnimationFrame(resolve));
            expect(fixture.viewport.visibleRange.value).toEqual({
                start: 9,
                end: 12,
            });
            // Row 11-12 settles 20px shorter; the browser reports its resize.
            settlingRow.forEach((element) => defineDimension(element, 'offsetTop', 790));
            const settledRowAbove = fixture.container.querySelector('.page_container[data-page="11"]')!;
            expect(geometry.isObserved(settledRowAbove)).toBe(true);
            geometry.deliver(settledRowAbove);

            // Derived at the notification, with no frame drained.
            expect(fixture.viewport.visibleRange.value).toEqual({
                start: 9,
                end: 14,
            });
            expect(fixture.viewport.demand.value.visibleRange).toEqual({
                start: 9,
                end: 14,
            });
            expect(fixture.viewport.demand.value.requiredPages).toEqual([9, 10, 11, 12, 13, 14]);

            // An unmounted page is no longer observed.
            fixture.viewport.markPageUnmounted(requirePageNumber(11));
            expect(geometry.isObserved(settledRowAbove)).toBe(false);
        } finally {
            fixture.app.unmount();
            geometry.restore();
        }
    });

    it('requests a navigation target again when its raster pass ends without its pixels', async () => {
        const paintedPages = new Set<number>();
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: (page) => paintedPages.has(page),
            pageCount: 100,
        });
        const nextMandatoryRaster = async (afterId: number) => {
            let id = 0;
            await vi.waitFor(() => {
                const mandatory = fixture.viewport.demand.value.mandatoryRaster;
                expect(mandatory?.id).toBeGreaterThan(afterId);
                expect(mandatory?.range).toEqual({
                    start: 64,
                    end: 64,
                });
                id = mandatory!.id;
            });
            return id;
        };
        try {
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.markPageMounted(requirePageNumber(64));
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);

            // The pass discarded its raster: Fit Width moved the scale under it.
            const discardedId = await nextMandatoryRaster(0);
            fixture.viewport.settleMandatoryRaster(discardedId, false);

            const paintedId = await nextMandatoryRaster(discardedId);
            paintedPages.add(64);
            fixture.viewport.settleMandatoryRaster(paintedId, true);
            await vi.waitFor(() => {
                expect(fixture.viewport.currentPage.value).toBe(64);
                expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            });
            expect(fixture.viewport.demand.value.mandatoryRaster).toBeNull();
        } finally {
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            fixture.app.unmount();
        }
    });

    it('projects trusted native scroll into the visible page and demand', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({ length: 100 }, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            const epoch = fixture.viewport.viewportWritePort.getInteractionEpoch();

            fixture.container.scrollTop = 10_000;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);

            expect(fixture.viewport.viewportWritePort.getInteractionEpoch()).toBe(epoch + 1);
            expect(fixture.viewport.currentPage.value).toBeGreaterThan(1);
            expect(fixture.viewport.visibleRange.value.start).toBeGreaterThan(1);
            expect(fixture.emittedPages.at(-1)).toBe(fixture.viewport.currentPage.value);
        } finally {
            fixture.app.unmount();
        }
    });

    it('keeps the reading point when late metrics grow the rows above it', async () => {
        const fixture = createViewportFixture({
            pageCount: 100,
            zoomMode: 'custom',
        });
        try {
            await nextTick();
            fixture.container.scrollTop = 27_400;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            await nextTick();
            const page = fixture.viewport.currentPage.value;
            expect(page).toBeGreaterThan(20);
            const before = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
            const layoutBefore = fixture.viewport.viewModel.pageLayout.value!;
            const scrollBefore = fixture.container.scrollTop;

            // A sparse PDF learns that its first ten pages are twice as tall.
            fixture.documentSession.pageMetrics.value = fixture.documentSession.pageMetrics.value.map((metric, index) =>
                index < 10
                    ? {
                          ...metric,
                          height: 1_800,
                      }
                    : metric,
            );
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            const layoutAfter = fixture.viewport.viewModel.pageLayout.value!;
            const shift =
                getLayoutPageTop(layoutAfter, requirePageIndex(page - 1))! - getLayoutPageTop(layoutBefore, requirePageIndex(page - 1))!;
            expect(shift).toBeGreaterThan(0);
            expect(fixture.container.scrollTop).toBeCloseTo(scrollBefore + shift, 0);
            expect(fixture.viewport.currentPage.value).toBe(page);
            expect(fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()).toMatchObject({
                page: before.page,
                pageYFraction: expect.closeTo(before.pageYFraction, 3),
            });
        } finally {
            fixture.app.unmount();
        }
    });

    it('does not publish a pane-deactivation scroll reset as user navigation', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({ length: 100 }, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            fixture.container.scrollTop = 300;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            setCurrentPage(fixture.viewport, 4);
            const interactionEpoch = fixture.viewport.viewportWritePort.getInteractionEpoch();
            const visibleRange = { ...fixture.viewport.visibleRange.value };
            expect(fixture.viewport.currentPage.value).toBe(4);

            fixture.isActive.value = false;
            await nextTick();
            fixture.container.scrollTop = 0;
            fenceDocumentViewportPaneRelocationScroll(fixture.container);
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);

            expect(fixture.viewport.viewportWritePort.getInteractionEpoch()).toBe(interactionEpoch);
            expect(fixture.viewport.currentPage.value).toBe(4);
            expect(fixture.viewport.visibleRange.value).toEqual(visibleRange);
        } finally {
            fixture.app.unmount();
        }
    });

    it('keeps the committed page and offset through a resize gesture begun while inactive', async () => {
        const isResizing = ref(false);
        const fixture = createViewportFixture({
            isResizing,
            zoomMode: 'custom',
        });
        try {
            await nextTick();
            fixture.container.scrollTop = 28_000;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            await nextTick();
            const page = fixture.viewport.currentPage.value;
            const top = fixture.container.scrollTop;
            expect(page).toBeGreaterThan(1);
            fixture.isActive.value = false;
            await nextTick();
            fixture.container.scrollTop = 0;
            defineDimension(fixture.container, 'clientWidth', 0);
            defineDimension(fixture.container, 'clientHeight', 0);
            isResizing.value = true;
            await nextTick();
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            fixture.isActive.value = true;
            await nextTick();
            isResizing.value = false;
            await nextTick();
            expect(fixture.viewport.currentPage.value).toBe(page);
            expect(fixture.container.scrollTop).toBeCloseTo(top, 0);
        } finally {
            fixture.app.unmount();
        }
    });

    it('keeps the committed horizontal centre when container width shrinks before isResizing turns true', async () => {
        const isResizing = ref(false);
        const fixture = createViewportFixture({
            isResizing,
            zoom: ref(2),
            zoomMode: 'custom',
        });
        try {
            await nextTick();
            defineDimension(fixture.container, 'clientWidth', 870);
            defineDimension(fixture.container, 'scrollWidth', 1240);
            await fixture.viewport.whenLayoutPlaced();
            // Centre horizontally on the 1200px page (+20px margin each side): scrollLeft = (1240 - 870) / 2 = 185.
            fixture.container.scrollTop = 28_000;
            fixture.container.scrollLeft = 185;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            await nextTick();
            const committedBefore = fixture.viewport.singlePageScroll.captureRelayoutAnchor();
            expect(committedBefore?.pageXFraction).toBeCloseTo(0.5, 2);

            // Simulate a sidebar layout patch shrinking the viewport before slide-start raises isResizing.
            defineDimension(fixture.container, 'clientWidth', 590);
            isResizing.value = true;
            await nextTick();
            await fixture.viewport.whenLayoutPlaced();
            isResizing.value = false;
            await nextTick();

            // Shrinking by 280px must shift scrollLeft right by +140px (185 -> 325) to preserve the 0.5 horizontal centre.
            expect(fixture.container.scrollLeft).toBeCloseTo(325, 0);
            expect(fixture.viewport.singlePageScroll.captureRelayoutAnchor()?.pageXFraction).toBeCloseTo(0.5, 2);
        } finally {
            fixture.app.unmount();
        }
    });

    it('rebases a scrollbar at a segment end under the same document offset', async () => {
        const fixture = createViewportFixture({
            pageCount: 20_000,
            zoomMode: 'custom',
        });
        try {
            fixture.documentSession.pageMetrics.value = Array.from({ length: 20_000 }, () => ({
                width: 600,
                height: 1_000,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            // Pages are 1,000 px with a 20 px gutter above each row.
            const pitch = 1_020;
            const viewportHeight = fixture.container.clientHeight;
            const documentTop = 8_388_608 - viewportHeight;
            const visibleArea = (page: number) => {
                const top = 20 + (page - 1) * pitch;
                return Math.max(0, Math.min(top + 1_000, documentTop + viewportHeight) - Math.max(top, documentTop));
            };
            const firstVisible = Math.floor((documentTop - 20) / pitch) + 1;
            const expectedPage = [firstVisible, firstVisible + 1, firstVisible + 2].reduce((best, page) =>
                visibleArea(page) > visibleArea(best) ? page : best,
            );

            fixture.container.scrollTop = documentTop;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            await nextTick();

            // The physical offset moved away from both segment ends, onto a
            // row-start origin, and the reader still sees the same page.
            const scrollTop = fixture.container.scrollTop;
            expect(scrollTop).toBeGreaterThan(viewportHeight);
            expect(scrollTop).toBeLessThan(8_388_608 - 2 * viewportHeight);
            expect((documentTop - scrollTop) % pitch).toBe(0);
            expect(fixture.viewport.currentPage.value).toBe(expectedPage);
            expect(fixture.viewport.visibleRange.value.start).toBeLessThanOrEqual(expectedPage);
            expect(fixture.viewport.visibleRange.value.end).toBeGreaterThanOrEqual(expectedPage);
        } finally {
            fixture.app.unmount();
        }
    });

    it('releases a retained navigation row when a direct scroll moves the viewport', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({ length: 100 }, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(1));
            await vi.waitFor(() => {
                expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBe(1);
            });
            await yieldToBrowser();
            await yieldToBrowser();

            fixture.container.scrollTop = 10_000;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);

            expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBeNull();
            expect(fixture.viewport.currentPage.value).toBeGreaterThan(1);
            expect(fixture.viewport.visibleRange.value.start).toBeGreaterThan(1);
            expect(fixture.viewport.viewModel.pagesToRender.value).toContain(fixture.viewport.visibleRange.value.start);
            expect(fixture.viewport.viewModel.pagesToRender.value).not.toContain(1);
        } finally {
            fixture.app.unmount();
        }
    });

    describe('one physical-interaction stream', () => {
        // 100 pages of 100 px in an 800 px viewport.
        async function createStreamFixture(port: IPdfViewportWritePort = createDocumentViewportWritePort()) {
            const fixture = createViewportFixture({
                bufferPages: 0,
                pageCount: 100,
                viewportWritePort: port,
            });
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({ length: 100 }, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            return fixture;
        }
        function readStream(fixture: ReturnType<typeof createViewportFixture>) {
            const port = fixture.viewport.viewportWritePort;
            return {
                epoch: port.getInteractionEpoch(),
                signal: port.interactionEpochSignal.value,
                demandRevision: fixture.viewport.demand.value.revision,
            };
        }
        function zoomPacket(timeStamp: number) {
            return {
                intent: 'zoom' as const,
                deltaPx: -40,
                event: {
                    timeStamp,
                    clientX: 400,
                    clientY: 400,
                    deltaX: 0,
                    deltaY: -40,
                    cancelable: true,
                    defaultPrevented: false,
                    preventDefault: vi.fn(),
                },
            };
        }

        it('does not count the clamp that a navigation handoff release causes', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                // A navigation wrote page 34 while earlier pages kept their
                // painted scale; the browser echoes the write.
                port.apply(fixture.container, {
                    intent: port.beginIntent('navigation-handoff'),
                    reason: 'test-navigation',
                    top: 3_341,
                });
                fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
                const before = readStream(fixture);

                // Releasing them shortens the document under that offset.
                defineDimension(fixture.container, 'scrollHeight', 3_333);
                fixture.container.scrollTop = 2_533;
                fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
                await nextTick();
                expect(readStream(fixture)).toMatchObject({
                    epoch: before.epoch,
                    signal: before.signal,
                });

                // The reader's own scroll at that end and above it is input.
                fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
                expect(port.getInteractionEpoch()).toBe(before.epoch + 1);
                fixture.container.scrollTop = 2_400;
                fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
                expect(port.getInteractionEpoch()).toBe(before.epoch + 2);
            } finally {
                fixture.app.unmount();
            }
        });

        it('does not count a residue scroll echo of a superseded gesture', async () => {
            const viewportWrites = createTestPdfViewportWritePort();
            const fixture = await createStreamFixture(viewportWrites.port);
            try {
                fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(40));
                await vi.waitFor(() => {
                    expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBe(40);
                });
                const before = readStream(fixture);

                // The compositor applies one more inertial delta of the
                // gesture the navigation superseded.
                viewportWrites.setCommandResidueLive(true);
                fixture.container.scrollTop += 30;
                fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
                await nextTick();
                expect(readStream(fixture).epoch).toBe(before.epoch);
                expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBe(40);

                // A later scroll of the reader's own takes the viewport.
                viewportWrites.setCommandResidueLive(false);
                fixture.container.scrollTop += 300;
                fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
                expect(readStream(fixture).epoch).toBe(before.epoch + 1);
                expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBeNull();
            } finally {
                fixture.app.unmount();
            }
        });

        it('lets a pinch at the zoom limit take the view from a navigation, counted once', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                const setZoom = vi.fn();
                const { handleViewerWheel } = usePdfViewerWheelZoom({
                    viewerContainer: fixture.viewerContainer,
                    isReady: () => true,
                    effectiveScale: ref(ZOOM.MAX),
                    readZoom: () => ({
                        state: {
                            kind: 'custom',
                            scale: ZOOM.MAX,
                        },
                        manualScale: ZOOM.MAX,
                        set: setZoom,
                    }),
                    handlePagedWheel: fixture.viewport.singlePageScroll.handleWheel,
                    cancelPendingSearchScroll: () => {},
                    markUserViewportInteraction: fixture.viewport.markUserViewportInteraction,
                    captureRelayoutAnchor: fixture.viewport.singlePageScroll.captureRelayoutAnchor,
                    relayout: fixture.viewport.singlePageScroll.relayout,
                    isSnipActive: () => false,
                });
                fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(40));
                await vi.waitFor(() => {
                    expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBe(40);
                });
                const before = port.getInteractionEpoch();

                // The chassis reports each pinch packet, then the viewer handles it.
                for (const timeStamp of [1_000, 1_016, 1_032]) {
                    const packet = zoomPacket(timeStamp);
                    observeDocumentViewportWheelInteraction(port, packet, fixture.container);
                    handleViewerWheel(packet);
                }

                expect(setZoom).not.toHaveBeenCalled();
                expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBeNull();
                expect(port.getInteractionEpoch()).toBe(before + 1);
            } finally {
                fixture.app.unmount();
            }
        });
    });

    it('protects the complete facing-page target row and stops layout writes after cancellation', async () => {
        const fixture = createViewportFixture({
            continuousScroll: false,
            pageCount: 10,
            viewMode: 'facing',
            zoomMode: 'fit-height',
        });
        try {
            setCurrentPage(fixture.viewport, 4);
            fixture.viewport.visibleRange.value = {
                start: 1,
                end: 2,
            };
            const metrics = Promise.withResolvers<boolean>();
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValue(metrics.promise);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(4))).toBe(true);

            expect(fixture.viewport.getProtectedVisibleRange()).toEqual({
                start: 3,
                end: 4,
            });

            // Cancel while the target row is still being measured.
            await yieldToBrowser();
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cancel');
            const writesAtCancel = fixture.viewportWrites.writes.length;
            metrics.resolve(true);
            await yieldToBrowser();

            expect(fixture.viewportWrites.writes).toHaveLength(writesAtCancel);
            expect(fixture.viewport.demand.value.destinationPage).toBeNull();
            expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
        } finally {
            fixture.app.unmount();
        }
    });

    it('projects a retained navigation destination into a document that lost it', async () => {
        const fixture = createViewportFixture({
            continuousScroll: false,
            pageCount: 2,
        });
        try {
            const metrics = Promise.withResolvers<boolean>();
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValue(metrics.promise);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(2))).toBe(true);
            expect(fixture.viewport.getProtectedVisibleRange()).toEqual({
                start: 2,
                end: 2,
            });

            fixture.documentSession.numPages.value = 1;

            expect(fixture.viewport.getProtectedVisibleRange()).toEqual({
                start: 1,
                end: 1,
            });
            expect(fixture.viewport.demand.value.destinationPage).toBe(1);
            metrics.resolve(false);
        } finally {
            await fixture.dispose();
        }
    });

    it('places the opening page before the document reports its length', async () => {
        const fixture = createViewportFixture({ pageCount: 0 });
        try {
            await fixture.documentSession.emit(
                transition('loading', {
                    isReload: false,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                }),
            );

            expect(fixture.emittedPages).toEqual([1]);

            fixture.documentSession.numPages.value = 12;
            await nextTick();

            expect(fixture.emittedPages).toEqual([1]);
        } finally {
            fixture.app.unmount();
        }
    });

    it('keeps the restored in-page point when a Blob reload becomes ready', async () => {
        const fixture = createViewportFixture({
            pageCount: 8,
            zoomMode: 'custom',
        });
        const reloadPlan = {
            isReload: true,
            isSelectiveReload: false,
            pagesToInvalidate: null,
            preserveVisibleContent: false,
            preservePageStructure: false,
        };
        const stop = watch(
            fixture.viewport.demand,
            (demand) => {
                if (demand.mandatoryRaster) {
                    fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                }
            },
            { flush: 'post' },
        );
        try {
            appendPageBox(fixture.container, 2, {
                height: 900,
                top: 940,
            });
            fixture.viewport.markPageMounted(requirePageNumber(2));
            setCurrentPage(fixture.viewport, 2);
            await fixture.documentSession.emit(transition('loading', reloadPlan));
            expect(
                fixture.viewport.singlePageScroll.submitNavigationRequest(
                    createPageNavigationRequest(2, 'restore', {
                        page: 2,
                        pageXFraction: 0.5,
                        pageYFraction: (230 + 400) / 900,
                        viewportXFraction: 0.5,
                        viewportYFraction: 0.5,
                        affinity: 'center',
                    }),
                ),
            ).toBe(true);
            await vi.waitFor(() => {
                expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
                expect(fixture.container.scrollTop).toBe(1_170);
            });

            await fixture.documentSession.emit(transition('ready', reloadPlan));

            expect(fixture.container.scrollTop).toBe(1_170);
            expect(fixture.viewport.currentPage.value).toBe(2);
        } finally {
            stop();
            await fixture.dispose();
        }
    });

    it('keeps reload target and custom display zoom while fit reloads retain their fit mode', async () => {
        const customZoom = ref(1.94);
        const fixture = createViewportFixture({
            continuousScroll: false,
            pageCount: 300,
            zoom: customZoom,
            zoomMode: 'custom',
        });
        try {
            const settleReadyPlacement = async () => {
                const ready = fixture.documentSession.emit(transition('ready', reloadPlan));
                let rasterId = 0;
                await vi.waitFor(() => {
                    const mandatory = fixture.viewport.demand.value.mandatoryRaster;
                    expect(mandatory).not.toBeNull();
                    expect(mandatory?.options.suppressResidentRasterDemand).toBe(true);
                    rasterId = mandatory!.id;
                });
                fixture.viewport.settleMandatoryRaster(rasterId, true);
                await vi.waitFor(() => {
                    const mandatory = fixture.viewport.demand.value.mandatoryRaster;
                    expect(mandatory?.id).toBeGreaterThan(rasterId);
                    expect(mandatory?.options.suppressResidentRasterDemand).toBe(true);
                    rasterId = mandatory!.id;
                });
                fixture.viewport.settleMandatoryRaster(rasterId, true);
                await ready;
            };
            setCurrentPage(fixture.viewport, 200);
            const reloadPlan = {
                isReload: true,
                isSelectiveReload: false,
                pagesToInvalidate: null,
                preserveVisibleContent: false,
                preservePageStructure: false,
            };
            await fixture.documentSession.emit(transition('loading', reloadPlan));
            await settleReadyPlacement();

            expect(fixture.zoom.value).toBe(1.94);
            expect(fixture.emittedPages.at(-1)).toBe(200);

            fixture.zoomMode.value = 'fit-width';
            await fixture.documentSession.emit(transition('loading', reloadPlan));
            await settleReadyPlacement();
            expect(fixture.zoomMode.value).toBe('fit-width');
            expect(fixture.emittedPages.at(-1)).toBe(200);
        } finally {
            fixture.app.unmount();
        }
    });

    it('reconciles a staged opening canvas when viewport layout publishes later', async () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin({
            documentId: 'warm-open.pdf',
            documentRevision: 'revision-1',
        });
        surface.metadataReady(10);
        expect(
            surface.commitGeometry(generation, {
                width: 600,
                height: 900,
                margin: 20,
            }),
        ).toBe(true);
        const fixture = createViewportFixture({
            chassisAuthority: createChassisAuthority(surface),
            pageCount: 0,
        });
        try {
            const renderFence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 3,
                pageNumber: 1,
            });
            expect(renderFence).not.toBeNull();
            expect(surface.commitCanvas(renderFence!)).toBe(true);
            await nextTick();
            expect(surface.snapshot.value.committedViewport).toBeNull();

            fixture.container.scrollTop = 4_000;
            fixture.documentSession.numPages.value = 10;
            fixture.documentSession.pageMetrics.value = Array.from({ length: 10 }, () => ({
                width: 600,
                height: 900,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;

            await vi.waitFor(() =>
                expect(surface.snapshot.value.committedViewport).toMatchObject({
                    documentRevision: 'revision-1',
                    pageNumber: 1,
                    viewportIntentId: renderFence!.viewportIntentId,
                }),
            );
            expect(fixture.container.scrollTop).toBe(0);
        } finally {
            fixture.app.unmount();
        }
    });

    it('does not restore a staged opening page after navigation supersedes it', async () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin({
            documentId: 'superseded-open.pdf',
            documentRevision: 'revision-1',
        });
        surface.metadataReady(10);
        expect(
            surface.commitGeometry(generation, {
                width: 600,
                height: 900,
                margin: 20,
            }),
        ).toBe(true);
        const fixture = createViewportFixture({
            chassisAuthority: createChassisAuthority(surface),
            pageCount: 0,
        });
        try {
            const renderFence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 4,
                pageNumber: 1,
            });
            expect(renderFence).not.toBeNull();
            expect(surface.commitCanvas(renderFence!)).toBe(true);
            await nextTick();
            expect(surface.snapshot.value.committedViewport).toBeNull();

            fixture.container.scrollTop = 4_000;
            expect(surface.requestNavigation(2)).toBe(2);
            expect(surface.viewportSession.value.requestedPage).toBe(2);
            fixture.documentSession.numPages.value = 10;
            fixture.documentSession.pageMetrics.value = Array.from({ length: 10 }, () => ({
                width: 600,
                height: 900,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            expect(surface.snapshot.value.committedViewport).toBeNull();
            expect(surface.viewportSession.value.requestedPage).toBe(2);
            expect(fixture.container.scrollTop).toBe(4_000);
        } finally {
            fixture.app.unmount();
        }
    });

    it('does not land a navigation from the previous document in the next one', async () => {
        const surface = createDocumentOpenSurfaceSession();
        surface.begin({
            documentId: 'stale-navigation.pdf',
            documentRevision: 'revision-1',
        });
        const fixture = createViewportFixture({
            chassisAuthority: createChassisAuthority(surface),
            pageCount: 10,
        });
        const metrics = Promise.withResolvers<boolean>();
        try {
            fixture.viewport.markPageMounted(requirePageNumber(2));
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(2))).toBe(surface.navigationTicket.value);
            await vi.waitFor(() => expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true));

            // Another document starts loading in this viewer.
            surface.begin({
                documentId: 'replacement.pdf',
                documentRevision: 'revision-2',
            });
            fixture.documentSession.loadToken.value = 2;
            await fixture.documentSession.emit(
                transition('loading', {
                    isReload: false,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                }),
            );
            expect(fixture.viewport.demand.value.destinationPage).not.toBe(2);

            // The old navigation's layout arrives after the new load began; it
            // must not carry the new document to the old destination.
            metrics.resolve(true);
            await yieldToBrowser();
            await yieldToBrowser();
            expect(fixture.emittedPages).not.toContain(2);
        } finally {
            metrics.resolve(true);
            fixture.app.unmount();
        }
    });

    describe('one opening reconciliation', () => {
        function beginOpening(documentId: string, initialPage = 1) {
            const surface = createDocumentOpenSurfaceSession();
            const generation = surface.begin(
                {
                    documentId,
                    documentRevision: 'revision-1',
                },
                null,
                initialPage,
            );
            surface.metadataReady(10);
            expect(
                surface.commitGeometry(generation, {
                    width: 600,
                    height: 900,
                    margin: 20,
                }),
            ).toBe(true);
            const placements = vi.spyOn(surface, 'commitViewport');
            return {
                surface,
                generation,
                openingTicket: surface.navigationTicket.value!,
                /** Pages the opening placed, in order. */
                placedPages: () => placements.mock.calls.map(([commit]) => commit.pageNumber),
                /** The distinct places the view was put, in order. */
                placedPositions: () => [
                    ...new Set(placements.mock.calls.map(([commit]) => `${String(commit.pageNumber)}@${String(commit.top)}`)),
                ],
            };
        }
        /** A view whose page raster is fresh only once the test paints it. */
        function createOpeningFixture(surface: IDocumentOpenSurfaceSession) {
            const paintedPages = new Set<number>();
            const fixture = createViewportFixture({
                bufferPages: 0,
                chassisAuthority: createChassisAuthority(surface),
                isPageFreshlyRenderedForNavigation: (page) => paintedPages.has(page),
                pageCount: 10,
            });
            return {
                fixture,
                paintedPages,
            };
        }
        /** The opening canvas lands and the placement's raster settles, as the renderer does. */
        async function paintOpening(view: ReturnType<typeof createOpeningFixture>, opening: ReturnType<typeof beginOpening>, page: number) {
            let rasterId = 0;
            await vi.waitFor(() => {
                const raster = view.fixture.viewport.demand.value.mandatoryRaster;
                expect(raster?.range.start).toBeLessThanOrEqual(page);
                expect(raster?.range.end).toBeGreaterThanOrEqual(page);
                rasterId = raster!.id;
            });
            const fence = commitOpeningCanvas(opening.surface, opening.generation, page);
            view.paintedPages.add(page);
            view.fixture.viewport.settleMandatoryRaster(rasterId, true);
            await vi.waitFor(() => expect(opening.surface.snapshot.value.committedViewport?.pageNumber).toBe(page));
            expect(opening.surface.markReady(fence)).toBe(true);
        }
        function commitOpeningCanvas(surface: IDocumentOpenSurfaceSession, generation: number, page: number) {
            const fence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: page,
                pageNumber: page,
            });
            expect(fence).not.toBeNull();
            expect(surface.commitCanvas(fence!)).toBe(true);
            return fence!;
        }

        it('leaves a settled opening where the reader then moves it', async () => {
            const opening = beginOpening('reader-after-open.pdf');
            const view = createOpeningFixture(opening.surface);
            try {
                await paintOpening(view, opening, 1);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({ kind: 'arrived' });

                view.fixture.container.scrollTop = 3_700;
                setCurrentPage(view.fixture.viewport, 5);
                view.fixture.documentSession.pageMetricsVersion.value += 1;
                await yieldToBrowser();
                await yieldToBrowser();

                expect(opening.placedPages()).toEqual([1]);
                expect(view.fixture.container.scrollTop).toBe(3_700);
                expect(view.fixture.viewport.currentPage.value).toBe(5);
                expect(opening.surface.viewportSession.value.observedPage).toBe(5);
            } finally {
                await view.fixture.dispose();
            }
        });

        it('restores the requested page once when a search that replaced the opening is withdrawn', async () => {
            const opening = beginOpening('withdrawn-search.pdf');
            const view = createOpeningFixture(opening.surface);
            const metrics = Promise.withResolvers<boolean>();
            try {
                await vi.waitFor(() => expect(view.fixture.viewport.demand.value.mandatoryRaster).not.toBeNull());
                view.fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
                const search = view.fixture.viewport.singlePageScroll.revealSearchNavigationTarget(3);
                expect(search).toBe(opening.surface.navigationTicket.value);
                await vi.waitFor(() =>
                    expect(view.fixture.viewport.singlePageScroll.viewportAuthority.activeIntent.value?.kind).toBe('search'),
                );

                // The reader closes search before its page was placed.
                view.fixture.viewport.singlePageScroll.endSearchNavigation();
                await expect((search as IDocumentNavigationTicket).finished).resolves.toMatchObject({ kind: 'superseded' });
                metrics.resolve(true);
                const restore = opening.surface.navigationTicket.value;
                expect(restore?.request).toMatchObject({
                    source: 'restore',
                    target: { page: 3 },
                });

                await paintOpening(view, opening, 3);
                await expect(restore!.finished).resolves.toMatchObject({
                    kind: 'arrived',
                    page: 3,
                });
                await yieldToBrowser();

                expect(opening.placedPositions()).toEqual([`3@${String(view.fixture.container.scrollTop)}`]);
                expect(opening.surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: 3,
                });
                expect(view.fixture.viewport.currentPage.value).toBe(3);
            } finally {
                metrics.resolve(true);
                await view.fixture.dispose();
            }
        });

        it('ends an unplaced opening cleanly when its only document closes', async () => {
            const opening = beginOpening('closed-during-open.pdf', 6);
            const view = createOpeningFixture(opening.surface);
            try {
                await vi.waitFor(() => expect(view.fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true));

                opening.surface.reset();
                view.fixture.documentSession.numPages.value = 0;
                view.fixture.documentSession.pageMetrics.value = [];
                view.fixture.documentSession.pdfDocument.value = null;
                await view.fixture.documentSession.emit(
                    transition('invalidated', {
                        isReload: false,
                        isSelectiveReload: false,
                        pagesToInvalidate: null,
                        preserveVisibleContent: false,
                        preservePageStructure: false,
                    }),
                );
                await expect(opening.openingTicket.finished).resolves.toEqual({ kind: 'document-ended' });
                await yieldToBrowser();

                expect(opening.placedPages()).toEqual([]);
                expect(opening.surface.viewportSession.value.lifecycle).toBe('empty');
                expect(view.fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            } finally {
                await view.fixture.dispose();
            }
        });

        it('refines a placed navigation through a zoom while its raster is pending', async () => {
            const opening = beginOpening('relayout-during-navigation.pdf');
            const view = createOpeningFixture(opening.surface);
            try {
                await paintOpening(view, opening, 1);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({ kind: 'arrived' });
                const { viewport } = view.fixture;

                const ticket = viewport.singlePageScroll.scrollToPage(requirePageNumber(6));
                if (!ticket || ticket === true) {
                    throw new Error('Expected a navigation ticket');
                }
                await vi.waitFor(() => {
                    expect(viewport.singlePageScroll.viewportAuthority.phase.value).toBe('awaiting-visual');
                    expect(viewport.currentPage.value).toBe(6);
                });
                const placedTop = view.fixture.container.scrollTop;
                expect(placedTop).toBeGreaterThan(0);

                // The reader zooms in before page 6 has pixels. The new layout
                // is placed in the flush that patches it, as the navigation's
                // own commit; nothing else writes the destination later.
                const receipt = await viewport.singlePageScroll.relayout(() => {
                    view.fixture.zoomMode.value = 'custom';
                    view.fixture.zoom.value = 2;
                });
                const refinedTop = view.fixture.container.scrollTop;
                expect(receipt).toMatchObject({
                    outcome: 'placed',
                    commit: {
                        intentId: ticket.id,
                        intentKind: 'navigate',
                        page: 6,
                        top: refinedTop,
                    },
                });
                expect(refinedTop).toBeGreaterThan(placedTop * 1.3);
                expect(opening.surface.navigationTicket.value).toBe(ticket);

                let rasterId = 0;
                await vi.waitFor(() => {
                    const raster = viewport.demand.value.mandatoryRaster;
                    expect(raster?.range.start).toBeLessThanOrEqual(6);
                    expect(raster?.range.end).toBeGreaterThanOrEqual(6);
                    rasterId = raster!.id;
                });
                commitOpeningCanvas(opening.surface, opening.generation, 6);
                view.paintedPages.add(6);
                viewport.settleMandatoryRaster(rasterId, true);
                await expect(ticket.finished).resolves.toMatchObject({
                    kind: 'arrived',
                    page: 6,
                });
                await yieldToBrowser();
                expect(view.fixture.container.scrollTop).toBe(refinedTop);
                expect(viewport.currentPage.value).toBe(6);
            } finally {
                await view.fixture.dispose();
            }
        });
    });

    describe('an admitted reload', () => {
        const reloadPlan = {
            isReload: true,
            isSelectiveReload: false,
            pagesToInvalidate: null,
            preserveVisibleContent: false,
            preservePageStructure: false,
        };

        async function reloadWithAdmission(
            readerMovesDuringReload: boolean,
            prepare?: (documentSession: ReturnType<typeof createViewportFixture>['documentSession']) => void,
        ) {
            const fixture = createViewportFixture({ pageCount: 20 });
            prepare?.(fixture.documentSession);
            const stop = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                { flush: 'post' },
            );
            try {
                fixture.container.scrollTop = 4_000;
                const read = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
                const admission = fixture.viewport.admitReload((page) => page + 1);
                await fixture.documentSession.emit(transition('invalidated', reloadPlan));
                await fixture.documentSession.emit(transition('loading', reloadPlan));
                if (readerMovesDuringReload) {
                    fixture.viewportWrites.port.observeUserInteraction();
                }
                const writesBeforeReady = fixture.viewportWrites.writes.length;
                await fixture.documentSession.emit(transition('ready', reloadPlan));
                return {
                    fixture,
                    outcome: await admission.finished,
                    read,
                    placedWrites: fixture.viewportWrites.writes
                        .slice(writesBeforeReady)
                        .filter((write) => write.reason === 'document-restore'),
                };
            } catch (error) {
                await fixture.dispose();
                throw error;
            } finally {
                stop();
            }
        }

        it('places the reading point on the page its map moves it to, then reports it placed', async () => {
            const { fixture, outcome, read, placedWrites } = await reloadWithAdmission(false);
            try {
                expect(read.page).toBeGreaterThan(1);
                expect(outcome).toBe('placed');
                expect(placedWrites).toHaveLength(1);
                expect(fixture.viewport.currentPage.value).toBe(read.page + 1);
                expect(fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()).toMatchObject({
                    page: read.page + 1,
                    pageYFraction: expect.closeTo(read.pageYFraction, 2),
                });
            } finally {
                await fixture.dispose();
            }
        });

        it('updates visible range and required pages when a paged selective reload mounts a mapped page at the same scroll offset', async () => {
            const fixture = createViewportFixture({
                bufferPages: 0,
                continuousScroll: false,
                pageCount: 20,
            });
            const pageBox = (page: number) => {
                const el = document.createElement('div');
                el.className = 'page_container';
                el.dataset.page = String(page);
                Object.defineProperties(el, {
                    offsetTop: { value: 0 },
                    offsetLeft: { value: 0 },
                    offsetWidth: { value: 600 },
                    offsetHeight: { value: 900 },
                });
                return el;
            };
            let mountedEl = pageBox(1);
            fixture.container.replaceChildren(mountedEl);
            fixture.viewport.markPageMounted(requirePageNumber(1));
            const stopMount = watch(
                () => `${fixture.viewport.currentPage.value}:${fixture.viewport.viewModel.pagesToRender.value.join(',')}`,
                () => {
                    const nextPage = fixture.viewport.currentPage.value;
                    if (!fixture.viewport.viewModel.pagesToRender.value.includes(nextPage) || Number(mountedEl.dataset.page) === nextPage) {
                        return;
                    }
                    const oldPage = requirePageNumber(Number(mountedEl.dataset.page));
                    mountedEl = pageBox(nextPage);
                    fixture.container.replaceChildren(mountedEl);
                    fixture.viewport.markPageUnmounted(oldPage);
                    fixture.viewport.markPageMounted(requirePageNumber(nextPage));
                },
                { flush: 'post' },
            );
            const stopRaster = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                { flush: 'post' },
            );
            try {
                const selectiveReorderPlan = {
                    isReload: true,
                    isSelectiveReload: true,
                    pagesToInvalidate: [12],
                    preserveVisibleContent: true,
                    preservePageStructure: false,
                };
                const admission = fixture.viewport.admitReload((page) => (page === 1 ? 12 : page));
                await fixture.documentSession.emit(transition('invalidated', selectiveReorderPlan));
                await fixture.documentSession.emit(transition('loading', selectiveReorderPlan));
                await fixture.documentSession.emit(transition('ready', selectiveReorderPlan));

                expect(await admission.finished).toBe('placed');
                expect(fixture.viewport.currentPage.value).toBe(12);
                expect(fixture.viewport.visibleRange.value).toEqual({
                    start: 12,
                    end: 12,
                });
                expect(fixture.viewport.demand.value.requiredPages).toEqual([12]);
            } finally {
                stopMount();
                stopRaster();
                await fixture.dispose();
            }
        });

        it('leaves the view where the reader moved it during the reload', async () => {
            const { fixture, outcome, read, placedWrites } = await reloadWithAdmission(true);
            try {
                expect(outcome).toBe('superseded');
                expect(placedWrites).toHaveLength(0);
                expect(fixture.viewport.currentPage.value).not.toBe(read.page + 1);
                expect(fixture.viewport.viewportWork.activeWorkKind.value).toBeNull();
            } finally {
                await fixture.dispose();
            }
        });

        it('retargets the page-top ticket a reloaded surface generation opens with to the reading point', async () => {
            const surface = createDocumentOpenSurfaceSession();
            surface.begin({
                documentId: 'reloaded.pdf',
                documentRevision: 'revision-1',
            });
            const fixture = createViewportFixture({
                chassisAuthority: createChassisAuthority(surface),
                pageCount: 20,
            });
            const stop = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                { flush: 'post' },
            );
            try {
                fixture.container.scrollTop = 4_000;
                const read = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
                const admission = fixture.viewport.admitReload((page) => page + 1);
                await fixture.documentSession.emit(transition('invalidated', reloadPlan));
                // A revision the views could not stage opens a new generation at the page-top of its current page.
                surface.begin(
                    {
                        documentId: 'reloaded.pdf',
                        documentRevision: 'revision-2',
                    },
                    null,
                    read.page,
                );
                const openingTicket = surface.navigationTicket.value;
                await fixture.documentSession.emit(transition('loading', reloadPlan));

                const ticket = surface.navigationTicket.value;
                expect(ticket).not.toBe(openingTicket);
                expect(ticket?.request.target).toMatchObject({
                    kind: 'page',
                    page: read.page + 1,
                    anchor: {
                        page: read.page + 1,
                        pageYFraction: read.pageYFraction,
                    },
                });
                await fixture.documentSession.emit(transition('ready', reloadPlan));
                // The ticket's execution places the point; its terminal outcome settles the admission.
                await vi.waitFor(() =>
                    expect(fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()).toMatchObject({
                        page: read.page + 1,
                        pageYFraction: expect.closeTo(read.pageYFraction, 2),
                    }),
                );
                const outcome = await ticket!.finished;
                await expect(admission.finished).resolves.toBe(outcome.kind === 'arrived' ? 'placed' : 'superseded');
            } finally {
                stop();
                await fixture.dispose();
            }
        });

        it('settles an admission that is still waiting when the view closes', async () => {
            const fixture = createViewportFixture({ pageCount: 20 });
            const admission = fixture.viewport.admitReload((page) => page);
            await fixture.dispose();
            await expect(admission.finished).resolves.toBe('superseded');
        });
    });

    it('does not let ambient viewport echoes veto an opening surface generation', async () => {
        const surface = createDocumentOpenSurfaceSession();
        surface.begin({
            documentId: 'ambient-opening.pdf',
            documentRevision: 'revision-1',
        });
        const fixture = createViewportFixture({
            chassisAuthority: createChassisAuthority(surface),
            pageCount: 10,
        });
        try {
            fixture.fitMode.value = 'height';
            fixture.viewMode.value = 'facing';
            fixture.outputScale.value = 2;
            fixture.isActive.value = false;
            await nextTick();
            fixture.isActive.value = true;
            await nextTick();

            expect(surface.viewportSession.value.lifecycle).toBe('opening');
            expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            expect(fixture.viewportWrites.writes).toHaveLength(0);
        } finally {
            fixture.app.unmount();
        }
    });

    it('advances observed page on user vertical scroll in Fit Width under classic both-edges scrollbar gutters', async () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin({
            documentId: 'classic-gutter.pdf',
            documentRevision: 'revision-1',
        });
        surface.metadataReady(10);
        surface.commitGeometry(generation, {
            width: 612,
            height: 792,
            margin: 20,
        });
        const renderFence = surface.createRenderFence({
            generation,
            documentRevision: 'revision-1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        });
        expect(renderFence).not.toBeNull();
        expect(surface.commitCanvas(renderFence!)).toBe(true);
        const chassisAuthority = createChassisAuthority(surface);
        const writePort = createDocumentViewportWritePort();
        const fixture = createViewportFixture({
            chassisAuthority,
            isPageFreshlyRenderedForNavigation: () => true,
            pageCount: 10,
            viewportWritePort: writePort,
            zoomMode: 'fit-width',
        });
        try {
            // Classic 15px scrollbar gutter on both edges (UI-59):
            // outer box 1440px, clientLeft 15px, clientWidth 1410px, page width 1370px.
            defineDimension(fixture.container, 'offsetWidth', 1440);
            defineDimension(fixture.container, 'clientLeft', 15);
            defineDimension(fixture.container, 'clientWidth', 1410);
            defineDimension(fixture.container, 'clientHeight', 800);
            defineDimension(fixture.container, 'scrollWidth', 1410);
            defineDimension(fixture.container, 'scrollHeight', 20_000);
            vi.spyOn(fixture.container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 1440, 800));

            const page1 = appendPageBox(fixture.container, 1, { height: 1773, left: 20, top: 20, width: 1370 });
            vi.spyOn(page1, 'getBoundingClientRect').mockReturnValue(new DOMRect(35, 20, 1370, 1773));

            await vi.waitFor(() => expect(surface.snapshot.value.committedViewport?.pageNumber).toBe(1));
            expect(surface.markReady(renderFence!)).toBe(true);
            await vi.waitFor(() => expect(surface.viewportSession.value.lifecycle).toBe('ready'));
            await fixture.viewport.whenLayoutPlaced();
            expect(fixture.viewport.currentPage.value).toBe(1);

            const applySpy = vi.spyOn(writePort, 'apply');
            const layout = fixture.viewport.viewModel.pageLayout.value!;
            const page2Top = getLayoutPageTop(layout, requirePageIndex(1, 10))!;
            fixture.container.scrollTop = page2Top + 100;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            await nextTick();

            expect(applySpy).not.toHaveBeenCalled();
            expect(fixture.viewport.currentPage.value).toBe(2);
            expect(chassisAuthority.currentPage.value).toBe(2);
            expect(surface.viewportSession.value.observedPage).toBe(2);
        } finally {
            fixture.app.unmount();
            vi.restoreAllMocks();
        }
    });
});

// happy-dom delivers no ResizeObserver callbacks: the receipt must not wait for one.
describe('PdfViewportSession layout placement receipt', () => {
    function resize(fixture: ReturnType<typeof createViewportFixture>, width: number, height = 800) {
        defineDimension(fixture.container, 'clientWidth', width);
        defineDimension(fixture.container, 'clientHeight', height);
        defineDimension(fixture.container, 'offsetWidth', width);
    }

    /** Records when the receipt settles, without awaiting it. */
    function track(receipt: Promise<void>) {
        const state = { settled: false };
        void receipt.then(() => {
            state.settled = true;
        });
        return state;
    }

    it('settles at once for an unchanged box and after the relayout for a resized one', async () => {
        const fixture = createViewportFixture();
        try {
            await nextTick();
            // The first reading of the box is its baseline: nothing to place.
            await fixture.viewport.whenLayoutPlaced();
            fixture.container.scrollTop = 27_400;
            fixture.viewport.handleTrustedScroll({ isTrusted: true } as Event);
            await nextTick();
            const page = fixture.viewport.currentPage.value;
            expect(page).toBeGreaterThan(20);
            const writes = fixture.viewportWrites.writes.length;

            const unchanged = track(fixture.viewport.whenLayoutPlaced());
            await Promise.resolve();
            await Promise.resolve();
            expect(unchanged.settled).toBe(true);
            expect(fixture.viewportWrites.writes).toHaveLength(writes);

            // A split halves the pane. Fit width shrinks the pages, and the
            // reading point is placed in the new layout before the receipt settles.
            const before = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
            resize(fixture, 400);
            const resized = track(fixture.viewport.whenLayoutPlaced());
            expect(resized.settled).toBe(false);
            await vi.waitFor(() => expect(resized.settled).toBe(true));
            expect(fixture.viewportWrites.writes.length).toBeGreaterThan(writes);
            expect(fixture.container.scrollTop).toBeLessThan(27_400);
            expect(fixture.viewport.currentPage.value).toBe(page);
            expect(fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()).toMatchObject({
                page: before.page,
                pageYFraction: expect.closeTo(before.pageYFraction, 2),
            });
        } finally {
            fixture.app.unmount();
        }
    });

    it('settles when the view closes while its relayout waits for the flush', async () => {
        const fixture = createViewportFixture();
        await nextTick();
        await fixture.viewport.whenLayoutPlaced();
        resize(fixture, 400);
        const receipt = fixture.viewport.whenLayoutPlaced();

        fixture.app.unmount();

        await expect(receipt).resolves.toBeUndefined();
    });

    it('hides a page immediately on visible contextlost, waits for contextrestored, and repaints onto a fresh canvas', async () => {
        const geometry = installGeometryObservers();
        const lostByCanvas = new WeakMap<HTMLCanvasElement, boolean>();
        let gpuContextLost = false;
        let probeCanvas: HTMLCanvasElement | null = null;
        const captureProbeCanvas = (canvas: HTMLCanvasElement) => {
            probeCanvas = canvas;
        };
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({ scale }: { scale: number }) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: { pageWidth: 400, pageHeight: 600 },
            }),
            render: () => ({ promise: Promise.resolve(), cancel() {} }),
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-1' },
            leasePage: async () => ({ page, release() {} }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (this: HTMLCanvasElement) {
            if (gpuContextLost && !probeCanvas && !this.isConnected) {
                captureProbeCanvas(this);
            }
            return {
                isContextLost: () => gpuContextLost || lostByCanvas.get(this) === true,
            } as unknown as CanvasRenderingContext2D;
        });
        const fixture = createViewportFixture({
            pageCount: 1,
            bufferPages: 0,
            rasterScheduler: scheduler,
            viewportWritePort: createDocumentViewportWritePort(),
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            const pageBox = appendPageBox(fixture.container, 1, { height: 600, top: 0, width: 400 });
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            const firstCanvas = canvasHost.querySelector<HTMLCanvasElement>('canvas')!;
            expect(firstCanvas).toBeTruthy();

            // Simulate process-wide GPU context loss while visible: old canvas clears immediately (showing skeleton)
            // and a 1x1 probe waits for contextrestored before repainting.
            gpuContextLost = true;
            lostByCanvas.set(firstCanvas, true);
            firstCanvas.dispatchEvent(new Event('contextlost', { cancelable: true }));
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(false);
            await expect.poll(() => probeCanvas !== null, { timeout: 2_000 }).toBe(true);
            expect(probeCanvas!.width).toBe(1);
            expect(probeCanvas!.height).toBe(1);

            // Once restored, the page repaints with a fresh canvas and the detached probe is zeroed.
            gpuContextLost = false;
            probeCanvas!.dispatchEvent(new Event('contextrestored'));
            await expect
                .poll(
                    () => {
                        const current = canvasHost.querySelector<HTMLCanvasElement>('canvas');
                        return current !== null && current !== firstCanvas && fixture.rendering!.isPagePainted(requirePageNumber(1));
                    },
                    { timeout: 2_000 },
                )
                .toBe(true);
            expect(probeCanvas!.width).toBe(0);
            expect(probeCanvas!.height).toBe(0);

            // Returning from a short hide with the old canvas still natively lost (and no contextrestored)
            // immediately replaces it with a fresh canvas instead of waiting indefinitely.
            const secondCanvas = canvasHost.querySelector<HTMLCanvasElement>('canvas')!;
            Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
            document.dispatchEvent(new Event('visibilitychange'));
            lostByCanvas.set(secondCanvas, true);
            Reflect.deleteProperty(document, 'visibilityState');
            document.dispatchEvent(new Event('visibilitychange'));
            await expect
                .poll(
                    () => {
                        const current = canvasHost.querySelector<HTMLCanvasElement>('canvas');
                        return current !== null && current !== secondCanvas && fixture.rendering!.isPagePainted(requirePageNumber(1));
                    },
                    { timeout: 2_000 },
                )
                .toBe(true);
        } finally {
            Reflect.deleteProperty(document, 'visibilityState');
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('recovers when an in-flight first render finishes while its 2D context is still lost until contextrestored', async () => {
        const geometry = installGeometryObservers();
        const lostByCanvas = new WeakMap<HTMLCanvasElement, boolean>();
        let firstCanvas: HTMLCanvasElement | null = null;
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({ scale }: { scale: number }) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: { pageWidth: 400, pageHeight: 600 },
            }),
            render: ({ canvas }: { canvas: HTMLCanvasElement }) => {
                renderCalls += 1;
                if (renderCalls === 1) {
                    firstCanvas = canvas;
                    lostByCanvas.set(canvas, true);
                    canvas.dispatchEvent(new Event('contextlost', { cancelable: true }));
                }
                return { promise: Promise.resolve(), cancel() {} };
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-1' },
            leasePage: async () => ({ page, release() {} }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (this: HTMLCanvasElement) {
            return {
                isContextLost: () => lostByCanvas.get(this) === true,
            } as unknown as CanvasRenderingContext2D;
        });
        const fixture = createViewportFixture({
            pageCount: 1,
            bufferPages: 0,
            rasterScheduler: scheduler,
            viewportWritePort: createDocumentViewportWritePort(),
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            const pageBox = appendPageBox(fixture.container, 1, { height: 600, top: 0, width: 400 });
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => renderCalls, { timeout: 2_000 }).toBe(1);
            await yieldToBrowser();
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(false);
            expect(firstCanvas).toBeTruthy();

            // Restoring the lost context after discard must wake the session and repaint the page.
            lostByCanvas.set(firstCanvas!, false);
            firstCanvas!.dispatchEvent(new Event('contextrestored'));
            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            expect(renderCalls).toBe(2);
            expect(fixture.rendering!.isPageRenderFailed(requirePageNumber(1))).toBe(false);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('moves the spare raster slot on wheel reversal before the visible page changes', async () => {
        const fixture = createViewportFixture({ bufferPages: 2, pageCount: 9, zoomMode: 'custom', settledMaxCanvasPixels: 1_700_000 });
        try {
            const { viewport, container } = fixture;
            setCurrentPage(viewport, 5);
            viewport.visibleRange.value = { start: 5, end: 5 };
            container.scrollTop = 4 * 920;
            for (const page of [3, 4, 5, 6, 7]) {
                appendRasterTarget(container, page);
                viewport.markPageMounted(requirePageNumber(page));
            }
            // At the top of page 5, the reader reaches page 3 sooner than page 7.
            await expect.poll(() => viewport.demand.value.nearbyPages).toEqual([4, 6, 3]);

            viewport.markUserViewportInteraction(600);
            expect(viewport.demand.value.nearbyPages).toEqual([6, 7, 4]);
            viewport.markUserViewportInteraction(-600);
            expect(viewport.demand.value.nearbyPages).toEqual([4, 3, 6]);
            expect(viewport.demand.value.requiredPages).toEqual([5]);
            expect(container.scrollTop).toBe(4 * 920);
        } finally {
            await fixture.dispose();
        }
    });

    it('applies unified area and edge caps when planning viewport buffer residency for wide pages', async () => {
        const wideMetrics = Array.from({ length: 4 }, () => ({ width: 8_000, height: 800 }));
        const edgeClampedFixture = createViewportFixture({
            pageCount: 4,
            pageMetrics: wideMetrics,
            bufferPages: 3,
            zoomMode: 'custom',
            zoom: ref(1),
            settledMaxCanvasPixels: 8_388_608,
            settledMaxCanvasDimension: 4_096,
        });
        const fullEdgeFixture = createViewportFixture({
            pageCount: 4,
            pageMetrics: wideMetrics,
            bufferPages: 3,
            zoomMode: 'custom',
            zoom: ref(1),
            settledMaxCanvasPixels: 8_388_608,
            settledMaxCanvasDimension: 16_384,
        });
        try {
            for (const page of [1, 2, 3, 4]) {
                edgeClampedFixture.viewport.markPageMounted(requirePageNumber(page));
                fullEdgeFixture.viewport.markPageMounted(requirePageNumber(page));
            }

            // With edge cap 4,096, each wide page estimates 4,096 x 410 = 1,679,360 px so all three neighbors fit.
            await expect.poll(() => edgeClampedFixture.viewport.demand.value.nearbyPages, { timeout: 2_000 }).toEqual([2, 3, 4]);
            // With full 16,384 edge cap, each wide page estimates 6,400,000 px so only one neighbor fits at reading resolution.
            await expect.poll(() => fullEdgeFixture.viewport.demand.value.nearbyPages, { timeout: 2_000 }).toEqual([2]);
        } finally {
            await edgeClampedFixture.dispose();
            await fullEdgeFixture.dispose();
        }
    });

    it('scales getPageRenderScale by viewScale, wakes demand on toggle, avoids sparse double-scaling, and guards custom zoom snap', async () => {
        const equalizePageWidths = ref(false);
        const sparseMetrics: Array<{ width: number; height: number }> = [];
        sparseMetrics[0] = { width: 300, height: 600 };
        sparseMetrics[2] = { width: 600, height: 600 };
        sparseMetrics[3] = { width: 1_200, height: 600 };
        const fixture = createViewportFixture({
            pageCount: 4,
            pageMetrics: sparseMetrics,
            viewMode: 'facing',
            continuousScroll: true,
            zoomMode: 'custom',
            zoom: ref(0.75),
            equalizePageWidths,
        });
        try {
            // Viewport clientWidth 960 with 3x20px gutters: known widths [300, 600, 1200] -> median 600;
            // equalized facing rows become 600+600=1200 -> fit 0.75.
            defineDimension(fixture.container, 'clientWidth', 960);
            fixture.documentSession.basePageWidth.value = 600;
            fixture.documentSession.basePageHeight.value = 600;
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.markPageMounted(requirePageNumber(1));
            await nextTick();

            expect(fixture.zoomMode.value).toBe('custom');
            expect(fixture.viewport.getPageRenderScale(requirePageNumber(1))).toBeCloseTo(0.75, 6);
            const demandRevisionBefore = fixture.viewport.demand.value.revision;

            // Toggling equalizePageWidths ON in custom zoom 0.75 must wake demand, multiply render scale by viewScale (2),
            // shrink oversized page 4 by 0.5x (0.375), and NOT snap custom zoom into fit-width mode even though 0.75 now equals equalized fit-width.
            equalizePageWidths.value = true;
            await nextTick();
            await nextTick();

            expect(fixture.zoomMode.value).toBe('custom');
            expect(fixture.viewport.demand.value.revision).toBeGreaterThan(demandRevisionBefore);
            expect(fixture.viewport.getPageRenderScale(requirePageNumber(1))).toBeCloseTo(1.5, 6);
            expect(fixture.viewport.getPageRenderScale(requirePageNumber(3))).toBeCloseTo(0.75, 6);
            expect(fixture.viewport.getPageRenderScale(requirePageNumber(4))).toBeCloseTo(0.375, 6);

            // Sparse missing page 2 inherits nearest known page 1 (300x600 -> projected 600x1200, viewScale 2).
            // Estimated CSS dimensions must be projectedEstimate * boxScale = (600*0.75) x (1200*0.75) = 450 x 900,
            // NOT documentMax (600x600) * renderScale (1.5) = 900 x 900.
            const missingEstimate = fixture.viewport.getPageEstimatedCssDimensions(requirePageNumber(2));
            expect(missingEstimate.width).toBeCloseTo(450, 6);
            expect(missingEstimate.height).toBeCloseTo(900, 6);
        } finally {
            await fixture.dispose();
        }
    });

    it('fences stretch-first-paint reuse when equalizePageWidths toggles mid-resize', async () => {
        const geometry = installGeometryObservers();
        const equalizePageWidths = ref(false);
        const isResizing = ref(false);
        const firstRenderGate = Promise.withResolvers<void>();
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({ scale }: { scale: number }) => ({
                width: 300 * scale,
                height: 400 * scale,
                userUnit: 1,
                rawDims: { pageWidth: 300, pageHeight: 400 },
            }),
            render: () => {
                renderCalls += 1;
                if (renderCalls === 1) {
                    return { promise: firstRenderGate.promise, cancel() {} };
                }
                return { promise: Promise.resolve(), cancel() {} };
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-1' },
            leasePage: async () => ({ page, release() {} }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(
            () =>
                ({
                    isContextLost: () => false,
                }) as unknown as CanvasRenderingContext2D,
        );
        const fixture = createViewportFixture({
            pageCount: 3,
            pageMetrics: [
                { width: 300, height: 400 },
                { width: 600, height: 800 },
                { width: 600, height: 800 },
            ],
            bufferPages: 0,
            rasterScheduler: scheduler,
            viewportWritePort: createDocumentViewportWritePort(),
            zoomMode: 'custom',
            zoom: ref(1),
            isResizing,
            equalizePageWidths,
        });
        document.body.append(fixture.container);
        try {
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            const pageBox = appendPageBox(fixture.container, 1, { height: 400, top: 0, width: 300 });
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => renderCalls, { timeout: 2_000 }).toBe(1);

            // Enter resize stretch-and-settle and toggle equalization while the first render (equalize=false, scale=1) is in flight.
            isResizing.value = true;
            equalizePageWidths.value = true;
            firstRenderGate.resolve();
            await yieldToBrowser();
            await yieldToBrowser();
            // The old policy's in-flight raster must NOT be adopted as stretch first paint across the toggle.
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(false);

            // Once resize settles, the new equalized render (scale=2) paints cleanly.
            isResizing.value = false;
            await expect.poll(() => fixture.rendering!.getCommittedPageScale(requirePageNumber(1)), { timeout: 2_000 }).toBeCloseTo(2, 6);
            expect(renderCalls).toBe(2);
        } finally {
            firstRenderGate.resolve();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('suppresses custom-to-fit-width snap when equalizePageWidths toggles mid-gesture', async () => {
        const equalizePageWidths = ref(false);
        const zoom = ref(0.8);
        const fixture = createViewportFixture({
            pageCount: 3,
            pageMetrics: [
                { width: 600, height: 600 },
                { width: 300, height: 600 },
                { width: 600, height: 600 },
            ],
            viewMode: 'facing',
            continuousScroll: true,
            zoomMode: 'custom',
            zoom,
            equalizePageWidths,
        });
        try {
            // Facing row 600+300=900 fits 960px at 1.0; equalized 600+600=1200 fits 960px at 0.75.
            defineDimension(fixture.container, 'clientWidth', 960);
            fixture.documentSession.basePageWidth.value = 600;
            fixture.documentSession.basePageHeight.value = 600;
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.markPageMounted(requirePageNumber(1));
            await nextTick();

            fixture.viewport.markZoomGestureActivity(() => {
                zoom.value = 0.75;
            });
            expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

            equalizePageWidths.value = true;
            await nextTick();
            await nextTick();

            expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            expect(fixture.zoomMode.value).toBe('custom');
        } finally {
            await fixture.dispose();
        }
    });

    it('recomputes continuous fit-width scale when sparse hydration shifts the median width under equalization', async () => {
        const equalizePageWidths = ref(true);
        const sparseMetrics: IPdfPageMetric[] = [];
        sparseMetrics[0] = { width: 500, height: 700 };
        sparseMetrics[1] = { width: 500, height: 700 };
        const fixture = createViewportFixture({
            pageCount: 21_001,
            pageMetrics: sparseMetrics,
            viewMode: 'facing',
            continuousScroll: true,
            zoomMode: 'fit-width',
            fitMode: ref('width'),
            equalizePageWidths,
        });
        try {
            // Viewport clientWidth 1060 with 3x20px gutters -> 1000px available for 2-column facing rows.
            // Initially median width is 500 -> facing row 500+500=1000 -> fit scale 1.0.
            defineDimension(fixture.container, 'clientWidth', 1060);
            defineDimension(fixture.container, 'clientHeight', 800);
            fixture.documentSession.basePageWidth.value = 500;
            fixture.documentSession.basePageHeight.value = 700;
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.scale.computeFitWidthScale(fixture.container);
            await nextTick();

            expect(fixture.viewport.scale.effectiveScale.value).toBeCloseTo(1, 6);

            // A single oversized outlier does NOT shift the median away from 500pt.
            sparseMetrics[21_000] = { width: 1_280, height: 906 };
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            expect(fixture.viewport.scale.effectiveScale.value).toBeCloseTo(1, 6);

            // Hydrating additional 600pt pages shifts the lower median from 500pt to 600pt -> facing rows become 1200pt.
            // Continuous fit-width must recompute from 1.0 to 1000/1200 (~0.8333) via the shared metric watcher.
            sparseMetrics[10_000] = { width: 600, height: 700 };
            sparseMetrics[10_001] = { width: 600, height: 700 };
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            expect(fixture.viewport.scale.effectiveScale.value).toBeCloseTo(1000 / 1200, 6);
        } finally {
            await fixture.dispose();
        }
    });

    it('keeps every page fitted to viewport height under equalized Fit Height in continuous and single-page modes', async () => {
        const equalizePageWidths = ref(true);
        const continuousScroll = ref(true);
        const pageMetrics: IPdfPageMetric[] = [
            { width: 416.5, height: 603.7 },
            { width: 390.8, height: 613.1 },
            { width: 456.85, height: 704 },
            { width: 456.85, height: 704 },
        ];
        const fixture = createViewportFixture({
            pageCount: 4,
            pageMetrics,
            viewMode: 'single',
            continuousScroll,
            zoomMode: 'fit-height',
            fitMode: ref('height'),
            equalizePageWidths,
        });
        try {
            defineDimension(fixture.container, 'clientWidth', 1_200);
            defineDimension(fixture.container, 'clientHeight', 893);
            fixture.container.getBoundingClientRect = () => new DOMRect(0, 0, 1_200, 893);
            fixture.documentSession.basePageWidth.value = 416.5;
            fixture.documentSession.basePageHeight.value = 603.7;
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.scale.computeFitWidthScale(fixture.container);
            await nextTick();

            // Continuous Fit Height fits every volume's row to full available height (853px),
            // never shrinking Vol 1 (603.7pt) to Vol 3's median equalized height (641.8pt).
            expect(fixture.viewport.scale.isPerRowFitHeight.value).toBe(true);
            expect(fixture.viewport.displayEffectiveScale.value).toBeCloseTo(853 / 603.7, 6);
            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(1))?.height).toBe('853px');
            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(2))?.height).toBe('853px');
            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(3))?.height).toBe('853px');

            // Toggling to single-page mode keeps page 1 at exact 853px height (no bottom gap).
            continuousScroll.value = false;
            await nextTick();
            await nextTick();

            expect(fixture.viewport.scale.isPerRowFitHeight.value).toBe(false);
            expect(fixture.viewport.scale.effectiveScale.value).toBeCloseTo(853 / 603.7, 6);
            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(1))?.height).toBe('853px');

            // Late metric updates that shift median width still trigger a single-page Fit Height refit
            // so page 1 stays at full 853px height.
            pageMetrics[2] = { width: 600, height: 900 };
            pageMetrics[3] = { width: 600, height: 900 };
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            await nextTick();

            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(1))?.height).toBe('853px');
        } finally {
            await fixture.dispose();
        }
    });

    it('equalizes side-by-side spread widths while fitting row height in facing Fit Height', async () => {
        const equalizePageWidths = ref(true);
        const pageMetrics: IPdfPageMetric[] = [
            { width: 300, height: 400 },
            { width: 600, height: 800 },
            { width: 600, height: 800 },
        ];
        const fixture = createViewportFixture({
            pageCount: 3,
            pageMetrics,
            viewMode: 'facing',
            continuousScroll: true,
            zoomMode: 'fit-height',
            fitMode: ref('height'),
            equalizePageWidths,
        });
        try {
            defineDimension(fixture.container, 'clientWidth', 1_600);
            defineDimension(fixture.container, 'clientHeight', 840);
            fixture.container.getBoundingClientRect = () => new DOMRect(0, 0, 1_600, 840);
            fixture.documentSession.basePageWidth.value = 300;
            fixture.documentSession.basePageHeight.value = 400;
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.scale.computeFitWidthScale(fixture.container);
            await nextTick();

            // Row [1, 2]: equalized to median width 600 -> both pages render 600x800 filling full 800px height.
            expect(fixture.viewport.scale.isPerRowFitHeight.value).toBe(true);
            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(1))).toMatchObject({
                width: '600px',
                height: '800px',
            });
            expect(fixture.viewport.viewModel.getPagePlaceholderStyle(requirePageNumber(2))).toMatchObject({
                width: '600px',
                height: '800px',
            });
        } finally {
            await fixture.dispose();
        }
    });

    it('keeps mounted canvases and scroll visible through preserved save adoption while marking replaced-document pixels stale until repainted', async () => {
        const geometry = installGeometryObservers();
        const rev1 = requireDocumentRevisionToken('rev-1');
        const rev2 = requireDocumentRevisionToken('rev-2');
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(rev1);
        let activeDocTag: 'doc-1' | 'doc-2' = 'doc-1';
        const renderedByDoc: Array<{ doc: 'doc-1' | 'doc-2'; page: number }> = [];
        const holdDoc2Render = Promise.withResolvers<void>();
        const makePage = (pageNumber: number, docTag: 'doc-1' | 'doc-2') =>
            cast<IPdfPage>({
                pageNumber,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({ scale, rotation = 0 }: { scale: number; rotation?: number }) => {
                    const quarterTurn = ((rotation % 360) + 360) % 360;
                    const swapped = quarterTurn === 90 || quarterTurn === 270;
                    return {
                        width: (swapped ? 600 : 400) * scale,
                        height: (swapped ? 400 : 600) * scale,
                        rotation: quarterTurn,
                        userUnit: 1,
                        rawDims: { pageWidth: 400, pageHeight: 600 },
                    };
                },
                render: () => {
                    renderedByDoc.push({ doc: docTag, page: pageNumber });
                    if (docTag === 'doc-2') {
                        return { promise: holdDoc2Render.promise, cancel() {} };
                    }
                    return { promise: Promise.resolve(), cancel() {} };
                },
            });
        const budget = createWorkspaceSurfaceBudgetController(256 * 1024 * 1024);
        const scheduler1 = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: rev1 },
            leasePage: async (pageNumber) => ({ page: makePage(pageNumber, 'doc-1'), release() {} }),
            surfaceBudget: budget,
        });
        const scheduler2 = createPdfPageRasterScheduler({
            documentFence: { loadToken: 2, documentVersion: 2, documentRevision: rev2 },
            leasePage: async (pageNumber) => ({ page: makePage(pageNumber, 'doc-2'), release() {} }),
            surfaceBudget: budget,
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(
            () =>
                ({
                    isContextLost: () => false,
                }) as unknown as CanvasRenderingContext2D,
        );
        const surface = createDocumentOpenSurfaceSession();
        const authority = createChassisAuthority(surface);
        const openGeneration = surface.begin({ documentId: '/tmp/save.pdf', documentRevision: rev1 }, null, 1);
        surface.metadataReady(2);
        surface.commitGeometry(openGeneration, { width: 400, height: 600, margin: 16 });
        const initialFence = surface.createRenderFence({
            generation: openGeneration,
            documentRevision: rev1,
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        })!;
        surface.commitCanvas(initialFence);
        surface.commitViewport({
            generation: openGeneration,
            documentRevision: rev1,
            viewportIntentId: initialFence.viewportIntentId,
            documentGeometryRevision: 1,
            interactionEpoch: 0,
            pageNumber: 1,
            left: 0,
            top: 280,
        });
        expect(surface.markReady(initialFence)).toBe(true);

        const fixture = createViewportFixture({
            pageCount: 2,
            pageMetrics: [
                { width: 400, height: 600 },
                { width: 400, height: 600 },
            ],
            bufferPages: 1,
            documentRevisionToken,
            chassisAuthority: authority,
            rasterScheduler: scheduler1,
            viewportWritePort: authority.viewportWritePort,
            zoomMode: 'custom',
            zoom: ref(1),
        });
        document.body.append(fixture.container);
        try {
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 500);
            const mountPage = (pageNumber: number, top: number) => {
                const pageBox = appendPageBox(fixture.container, pageNumber, { height: 600, top, width: 400 });
                const pageCanvas = document.createElement('div');
                pageCanvas.className = 'page_canvas';
                const canvasHost = document.createElement('div');
                canvasHost.className = 'page_canvas__render-layer';
                pageCanvas.append(canvasHost);
                pageBox.append(pageCanvas);
                fixture.viewport.markPageMounted(requirePageNumber(pageNumber));
                return canvasHost;
            };
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            const canvasHost1 = mountPage(1, 0);
            const canvasHost2 = mountPage(2, 620);

            await expect.poll(() => fixture.rendering!.isPageVisualReady(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(2)), { timeout: 2_000 }).toBe(true);
            const firstCanvas1 = canvasHost1.querySelector<HTMLCanvasElement>('canvas')!;
            const firstCanvas2 = canvasHost2.querySelector<HTMLCanvasElement>('canvas')!;
            expect(firstCanvas1).toBeTruthy();
            expect(firstCanvas2).toBeTruthy();

            // Simulate user scroll to y=280 on page 1 before Save commits.
            fixture.container.scrollTop = 280;
            fixture.viewport.handleTrustedScroll(new Event('scroll'));

            const preservedPlan = {
                isReload: true,
                isSelectiveReload: false,
                pagesToInvalidate: null,
                preserveVisibleContent: true,
                preservePageStructure: true,
                preservePageMetrics: true,
            };
            const fence2 = {
                loadToken: 2,
                documentVersion: 2,
                documentRevision: rev2,
                openSurfaceGeneration: openGeneration,
            };
            expect(surface.prepareRevisionSwap({ documentId: '/tmp/save.pdf', documentRevision: rev2 }, 1, [])).toBe(true);
            documentRevisionToken.value = rev2;
            fixture.documentSession.openSurfaceRevision = rev2;
            fixture.documentSession.activeLoadPlan = preservedPlan;

            // 1) Invalidation + loading keep mounted canvases and scroll intact.
            await fixture.documentSession.emit({
                phase: 'invalidated',
                fence: fence2,
                plan: preservedPlan,
                reason: 'source-replaced',
                isSameDocumentRewrite: true,
                isCurrent: () => true,
            });
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
            expect(canvasHost1.contains(firstCanvas1)).toBe(true);
            expect(fixture.container.scrollTop).toBe(280);

            await fixture.documentSession.emit({
                phase: 'loading',
                fence: fence2,
                plan: preservedPlan,
                reason: 'reload',
                isSameDocumentRewrite: false,
                isCurrent: () => true,
            });
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
            expect(canvasHost1.contains(firstCanvas1)).toBe(true);
            expect(fixture.container.scrollTop).toBe(280);
            expect(authority.livePagePaintMode.value).toBe('visible');

            // 2) Replacement reader opens: old canvases remain visibly painted, but MUST be
            //    marked stale (not blanket current) so stale pixels cannot survive content edits.
            fixture.documentSession.pdfDocument.value = null;
            await nextTick();
            activeDocTag = 'doc-2';
            fixture.documentSession.rasterScheduler = scheduler2;
            fixture.documentSession.pdfDocument.value = cast<IPdfDocument>({ numPages: 2, tag: activeDocTag });
            await nextTick();

            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
            expect(fixture.rendering!.isPagePainted(requirePageNumber(2))).toBe(true);
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(false);
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(2))).toBe(false);
            expect(canvasHost1.contains(firstCanvas1)).toBe(true);
            expect(canvasHost2.contains(firstCanvas2)).toBe(true);

            // 3) Ready transition schedules replacement renders from doc-2 and swaps canvases atomically.
            const readyDone = fixture.documentSession.emit({
                phase: 'ready',
                fence: fence2,
                plan: preservedPlan,
                reason: 'reload',
                isSameDocumentRewrite: false,
                isCurrent: () => true,
            });
            await expect
                .poll(() => renderedByDoc.some((entry) => entry.doc === 'doc-2' && entry.page === 1), { timeout: 2_000 })
                .toBe(true);
            // Still visible while doc-2 paints offscreen.
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
            expect(canvasHost1.contains(firstCanvas1)).toBe(true);

            holdDoc2Render.resolve();
            await readyDone;
            await expect.poll(() => fixture.rendering!.isPageVisualReady(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            const swappedCanvas1 = canvasHost1.querySelector<HTMLCanvasElement>('canvas');
            expect(swappedCanvas1).not.toBeNull();
            expect(swappedCanvas1).not.toBe(firstCanvas1);
            expect(fixture.container.scrollTop).toBe(280);
            expect(surface.completeRevisionSwap(openGeneration, rev2)).toBe(true);
        } finally {
            holdDoc2Render.resolve();
            await fixture.dispose();
            await scheduler1.dispose();
            await scheduler2.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it.each([false, true])('keeps zoom and NoZoom content sharp (large drawing %s)', async (largeContentSpan) => {
        const geometry = installGeometryObservers();
        const rev1 = requireDocumentRevisionToken('rev-supersample-1');
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(rev1);
        const renderScalesByPage = new Map<number, number[]>();
        const firstDetail = Promise.withResolvers<void>();
        const lastDetail = Promise.withResolvers<void>();
        const cancelDetail = vi.fn(() => firstDetail.reject(new DOMException('Cancelled', 'AbortError')));
        const pageAnnotations = new Map<number, Array<{ id: string; annotationFlags?: number }>>([
            [1, []],
            [2, [{ id: 'nozoom-note', annotationFlags: 1 << 3 }]],
        ]);
        const makePage = (pageNumber: number) =>
            cast<IPdfPage>({
                pageNumber,
                largeContentSpan,
                hasAnnotations: pageNumber !== 1,
                rotate: 0,
                getAnnotations: async () => pageAnnotations.get(pageNumber) ?? [],
                getViewport: ({ scale, rotation = 0 }: { scale: number; rotation?: number }) => {
                    const quarterTurn = ((rotation % 360) + 360) % 360;
                    const swapped = quarterTurn === 90 || quarterTurn === 270;
                    return {
                        width: (swapped ? 600 : 400) * scale,
                        height: (swapped ? 400 : 600) * scale,
                        rotation: quarterTurn,
                        userUnit: 1,
                        rawDims: { pageWidth: 400, pageHeight: 600 },
                    };
                },
                render: ({ viewport }: { viewport: { width: number } }) => {
                    const list = renderScalesByPage.get(pageNumber) ?? [];
                    list.push(Number((viewport.width / 400).toFixed(3)));
                    renderScalesByPage.set(pageNumber, list);
                    if (largeContentSpan && pageNumber === 1) {
                        if (list.length === 2) {
                            return { promise: firstDetail.promise, cancel: cancelDetail };
                        }
                        if (list.length === 3) {
                            return { promise: lastDetail.promise, cancel: lastDetail.resolve };
                        }
                    }
                    return { promise: Promise.resolve(), cancel() {} };
                },
            });
        const pages = [makePage(1), makePage(2)];
        const budget = createWorkspaceSurfaceBudgetController(256 * 1024 * 1024);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: rev1 },
            leasePage: async (pageNumber) => ({ page: pages[pageNumber - 1]!, release() {} }),
            surfaceBudget: budget,
        });
        const downsample = vi.fn();
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(
            () =>
                ({
                    isContextLost: () => false,
                    drawImage: downsample,
                    save: () => {},
                    restore: () => {},
                    scale: () => {},
                    setTransform: () => {},
                    clearRect: () => {},
                }) as unknown as CanvasRenderingContext2D,
        );
        const zoom = ref(1.2);
        const viewRotation = ref<0 | 90 | 180 | 270>(0);
        const fixture = createViewportFixture({
            pageCount: 2,
            pageMetrics: [
                { width: 400, height: 600 },
                { width: 400, height: 600 },
            ],
            bufferPages: 1,
            documentRevisionToken,
            rasterScheduler: scheduler,
            zoomMode: 'custom',
            zoom,
            viewRotation,
        });
        document.body.append(fixture.container);
        try {
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 1400);
            const mountPage = (pageNumber: number, top: number) => {
                const pageBox = appendPageBox(fixture.container, pageNumber, { height: 720, top, width: 480 });
                const pageCanvas = document.createElement('div');
                pageCanvas.className = 'page_canvas';
                const canvasHost = document.createElement('div');
                canvasHost.className = 'page_canvas__render-layer';
                const detailHost = document.createElement('div');
                detailHost.className = 'page_canvas__detail-layer';
                pageCanvas.append(canvasHost, detailHost);
                pageBox.getBoundingClientRect = () => new DOMRect(0, top, 400 * zoom.value, 600 * zoom.value);
                pageCanvas.getBoundingClientRect = pageBox.getBoundingClientRect;
                pageBox.append(pageCanvas);
                fixture.viewport.markPageMounted(requirePageNumber(pageNumber));
                return canvasHost;
            };
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            const canvasHost1 = mountPage(1, 0);
            const canvasHost2 = mountPage(2, 740);

            await expect.poll(() => fixture.rendering!.isPageVisualReady(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            await expect.poll(() => fixture.rendering!.isPageVisualReady(requirePageNumber(2)), { timeout: 2_000 }).toBe(true);
            const initialCanvas1 = canvasHost1.querySelector<HTMLCanvasElement>('canvas')!;
            const initialCanvas2 = canvasHost2.querySelector<HTMLCanvasElement>('canvas')!;
            expect(initialCanvas1).toBeTruthy();
            expect(initialCanvas2).toBeTruthy();
            expect(renderScalesByPage.get(1)).toHaveLength(1);
            expect(renderScalesByPage.get(2)).toHaveLength(1);

            // 1) Moderate shrink (1.2 -> 1.0, ratio 1.2 <= 1.35, similar to Fit Width sidebar open):
            //    Page 1 has no NoZoom annotations and reuses its supersampled canvas without re-rendering.
            //    Page 2 has a NoZoom annotation and MUST re-render at the new scale.
            zoom.value = 1.0;
            await nextTick();
            await expect.poll(() => renderScalesByPage.get(2)?.length ?? 0, { timeout: 2_000 }).toBe(2);
            await yieldToBrowser();
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            expect(renderScalesByPage.get(1)).toHaveLength(1);
            expect(canvasHost1.querySelector('canvas')).toBe(initialCanvas1);
            expect(canvasHost2.querySelector('canvas')).not.toBe(initialCanvas2);

            // 2) Bounce back to original scale (1.0 -> 1.2, sidebar close):
            //    Page 1 already holds the exact 1.2x canvas and does zero re-rendering.
            zoom.value = 1.2;
            await nextTick();
            await expect.poll(() => renderScalesByPage.get(2)?.length ?? 0, { timeout: 2_000 }).toBe(3);
            await yieldToBrowser();
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            expect(renderScalesByPage.get(1)).toHaveLength(1);
            expect(canvasHost1.querySelector('canvas')).toBe(initialCanvas1);

            // 3) Zoom in above the committed scale. Large drawings keep the
            // backdrop and reach the target density through a detail raster.
            // A layer promotion during the input idle window must leave that
            // detail scheduled, even without any further user interaction.
            fixture.viewport.viewportWritePort.observeUserInteraction(fixture.container);
            zoom.value = 1.4;
            await nextTick();
            await expect.poll(() => renderScalesByPage.get(1)?.length ?? 0, { timeout: 2_000 }).toBe(2);
            const upscaledCanvas1 = canvasHost1.querySelector<HTMLCanvasElement>('canvas')!;
            const detail = () => canvasHost1.parentElement?.querySelector<HTMLCanvasElement>('.page_canvas__detail-layer canvas');
            if (largeContentSpan) {
                expect(upscaledCanvas1).toBe(initialCanvas1);
                // Resume zooming after the first detail has started. Aborting
                // it would discard the worker's prepared drawing.
                fixture.viewport.viewportWritePort.observeUserInteraction(fixture.container);
                zoom.value = 1.5;
                await nextTick();
                await expect.poll(() => renderScalesByPage.get(2)?.at(-1)).toBe(1.5);
                expect(cancelDetail).not.toHaveBeenCalled();
                expect(canvasHost1.querySelector('canvas')).toBe(initialCanvas1);
                firstDetail.resolve();
                await expect.poll(() => renderScalesByPage.get(1)?.at(-1)).toBe(1.5);
                // The obsolete 1.4x detail must never replace the visible page.
                expect(detail()).toBeNull();
                lastDetail.resolve();
                await expect.poll(() => detail()?.width).toBe(600);
                expect(detail()?.height).toBe(900);

                // Returning to a warm drawing should show the sharp region
                // immediately. While hidden it must yield to the active tab.
                const sharp = detail()!;
                fixture.isActive.value = false;
                await expect.poll(() => scheduler.snapshot().residentPages.every((page) => page.lane === 'prefetch')).toBe(true);
                expect(sharp.isConnected).toBe(true);
                const inactive = budget.getSnapshot();
                expect(inactive.reservedBytes).toBeGreaterThanOrEqual(sharp.width * sharp.height * 4);
                expect(inactive.reclaimableBytes).toBe(inactive.reservedBytes);
                fixture.isActive.value = true;
                await expect.poll(() => scheduler.snapshot().residentPages.some((page) => page.lane === 'viewport-detail')).toBe(true);
                expect(detail()).toBe(sharp);
                expect(renderScalesByPage.get(1)).toEqual([1.2, 1.4, 1.5]);
            } else {
                expect(upscaledCanvas1).not.toBe(initialCanvas1);
                expect(detail()).toBeNull();
            }

            // 4) A large zoom out must release the oversized canvas. An
            //    unannotated drawing can shrink it without replaying the PDF.
            const oldWidth = upscaledCanvas1.width;
            zoom.value = 0.6;
            await nextTick();
            await expect.poll(() => canvasHost1.querySelector('canvas')).not.toBe(upscaledCanvas1);
            await expect.poll(detail).toBeNull();
            const smaller = canvasHost1.querySelector<HTMLCanvasElement>('canvas')!;
            expect(smaller.width).toBeGreaterThan(0);
            expect(smaller.width).toBeLessThan(oldWidth);
            if (largeContentSpan) {
                expect(downsample).toHaveBeenCalledWith(upscaledCanvas1, 0, 0, smaller.width, smaller.height);
            } else {
                expect(downsample).not.toHaveBeenCalled();
            }
            const paintsBeforeRotation = 3;
            expect(renderScalesByPage.get(1)).toHaveLength(paintsBeforeRotation);

            // 5) 90-degree rotated portrait page: supersampled reuse must project page metrics
            //    for viewRotation instead of comparing rotated canvas dims against unrotated dims.
            viewRotation.value = 90;
            zoom.value = 1.2;
            await nextTick();
            await expect.poll(() => renderScalesByPage.get(1)?.length ?? 0, { timeout: 2_000 }).toBe(paintsBeforeRotation + 1);
            const rotatedCanvas1 = canvasHost1.querySelector<HTMLCanvasElement>('canvas')!;
            expect(rotatedCanvas1).toBeTruthy();
            zoom.value = 1.0;
            await nextTick();
            await expect.poll(() => renderScalesByPage.get(2)?.length ?? 0, { timeout: 2_000 }).toBeGreaterThanOrEqual(5);
            await yieldToBrowser();
            expect(renderScalesByPage.get(1)).toHaveLength(paintsBeforeRotation + 1);
            expect(canvasHost1.querySelector('canvas')).toBe(rotatedCanvas1);
        } finally {
            firstDetail.resolve();
            lastDetail.resolve();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('renders newly entering pages directly at full Retina resolution during active scroll motion without a 1x preview pass', async () => {
        const renderedSizes: Array<{ page: number; width: number; height: number }> = [];
        const outputScale = ref(2);
        const demand = ref<IPdfViewportDemand>({
            revision: 1,
            visibleRange: { start: 1, end: 1 },
            requiredPages: [1],
            nearbyPages: [],
            residentPages: [1],
            mountedPages: [1],
            currentPage: 1,
            destinationPage: null,
            operational: true,
            mandatoryRaster: null,
        });
        const budget = createWorkspaceSurfaceBudgetController(256 * 1024 * 1024);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-fast-scroll' },
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({
                    pageNumber,
                    rotate: 0,
                    getViewport: ({ scale }: { scale: number }) =>
                        cast({
                            width: 400 * scale,
                            height: 500 * scale,
                            scale,
                            userUnit: 1,
                            transform: [scale, 0, 0, -scale, 0, 500 * scale],
                            rawDims: { pageWidth: 400, pageHeight: 500 },
                        }),
                    getAnnotations: async () => [],
                    getTextContent: async () => ({ items: [] }),
                    render: (renderOptions: { canvas?: HTMLCanvasElement; canvasContext?: { canvas: HTMLCanvasElement } }) => {
                        const canvas = renderOptions.canvasContext?.canvas ?? renderOptions.canvas;
                        if (canvas) {
                            renderedSizes.push({ page: pageNumber, width: canvas.width, height: canvas.height });
                        }
                        return { cancel() {}, promise: Promise.resolve() };
                    },
                }),
                release() {},
            }),
        });
        const fixture = createViewportFixture({
            pageCount: 2,
            pageMetrics: [
                { width: 400, height: 500 },
                { width: 400, height: 500 },
            ],
            zoomMode: 'custom',
            zoom: ref(1),
            outputScale,
            rasterScheduler: scheduler,
            rasterDemand: demand,
            settledMaxCanvasPixels: 16_000_000,
        });
        const context = vi
            .spyOn(HTMLCanvasElement.prototype, 'getContext')
            .mockImplementation(() => cast<CanvasRenderingContext2D>({ drawImage: vi.fn(), isContextLost: () => false }));
        document.body.append(fixture.container);
        try {
            const page1 = document.createElement('div');
            page1.className = 'page_container';
            page1.dataset.page = '1';
            const canvasHost1 = document.createElement('div');
            canvasHost1.className = 'page_canvas__render-layer';
            page1.append(canvasHost1);
            fixture.container.append(page1);

            // Simulate active scroll motion on a 2x Retina display.
            pdfViewportScrollActivity.markMotion(fixture.container);
            demand.value = { ...demand.value, revision: 2 };

            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            expect(renderedSizes).toEqual([{ page: 1, width: 800, height: 1000 }]);

            // Settling scroll must not trigger a second refine pass because page 1 is already full 2x Retina.
            pdfViewportScrollActivity.flushSettled(fixture.container);
            await yieldToBrowser();
            expect(renderedSizes).toEqual([{ page: 1, width: 800, height: 1000 }]);
        } finally {
            pdfViewportScrollActivity.reset();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
        }
    });

    it('prefetches buffer pages at full Retina resolution and reuses them without re-rendering when scrolled into view', async () => {
        const renderedSizes: Array<{ page: number; width: number; height: number }> = [];
        const outputScale = ref(2);
        const demand = ref<IPdfViewportDemand>({
            revision: 1,
            visibleRange: { start: 1, end: 1 },
            requiredPages: [1],
            nearbyPages: [2, 3, 4, 5],
            residentPages: [1, 2, 3, 4, 5],
            mountedPages: [1, 2, 3, 4, 5],
            currentPage: 1,
            destinationPage: null,
            operational: true,
            mandatoryRaster: null,
        });
        const budget = createWorkspaceSurfaceBudgetController(256 * 1024 * 1024);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-prefetch-full-res' },
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({
                    pageNumber,
                    rotate: 0,
                    getViewport: ({ scale }: { scale: number }) =>
                        cast({
                            width: 400 * scale,
                            height: 500 * scale,
                            scale,
                            userUnit: 1,
                            transform: [scale, 0, 0, -scale, 0, 500 * scale],
                            rawDims: { pageWidth: 400, pageHeight: 500 },
                        }),
                    getAnnotations: async () => [],
                    getTextContent: async () => ({ items: [] }),
                    render: (renderOptions: { canvas?: HTMLCanvasElement; canvasContext?: { canvas: HTMLCanvasElement } }) => {
                        const canvas = renderOptions.canvasContext?.canvas ?? renderOptions.canvas;
                        if (canvas) {
                            renderedSizes.push({ page: pageNumber, width: canvas.width, height: canvas.height });
                        }
                        return { cancel() {}, promise: Promise.resolve() };
                    },
                }),
                release() {},
            }),
        });
        const fixture = createViewportFixture({
            pageCount: 5,
            pageMetrics: Array.from({ length: 5 }, () => ({ width: 400, height: 500 })),
            zoomMode: 'custom',
            zoom: ref(1),
            outputScale,
            rasterScheduler: scheduler,
            rasterDemand: demand,
            settledMaxCanvasPixels: 16_000_000,
        });
        const context = vi
            .spyOn(HTMLCanvasElement.prototype, 'getContext')
            .mockImplementation(() => cast<CanvasRenderingContext2D>({ drawImage: vi.fn(), isContextLost: () => false }));
        document.body.append(fixture.container);
        try {
            for (let page = 1; page <= 5; page += 1) {
                const container = document.createElement('div');
                container.className = 'page_container';
                container.dataset.page = String(page);
                const canvasHost = document.createElement('div');
                canvasHost.className = 'page_canvas__render-layer';
                container.append(canvasHost);
                fixture.container.append(container);
            }

            demand.value = { ...demand.value, revision: 2 };
            await expect
                .poll(() => [1, 2, 3, 4, 5].every((page) => fixture.rendering!.isPagePainted(requirePageNumber(page))), {
                    timeout: 2_000,
                })
                .toBe(true);

            // Every resident page (visible, nearby, and prefetch) renders once at full 2x Retina.
            expect(renderedSizes).toHaveLength(5);
            for (const entry of renderedSizes) {
                expect({ width: entry.width, height: entry.height }).toEqual({ width: 800, height: 1000 });
            }

            // Scrolling a prefetched page (page 4) into view reuses its crisp 2x canvas without re-rendering.
            pdfViewportScrollActivity.markMotion(fixture.container);
            demand.value = {
                ...demand.value,
                revision: 3,
                visibleRange: { start: 4, end: 4 },
                requiredPages: [4],
                nearbyPages: [2, 3, 5],
                residentPages: [2, 3, 4, 5],
                currentPage: 4,
            };
            await yieldToBrowser();
            pdfViewportScrollActivity.flushSettled(fixture.container);
            await yieldToBrowser();

            expect(renderedSizes).toHaveLength(5);
            expect(fixture.rendering!.isPagePainted(requirePageNumber(4))).toBe(true);
        } finally {
            pdfViewportScrollActivity.reset();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
        }
    });

    it('does not cancel or restart an in-flight Retina render when scroll motion starts or settles', async () => {
        const renderedSizes: Array<{ page: number; width: number; height: number }> = [];
        const holdPage2Render = Promise.withResolvers<void>();
        const outputScale = ref(2);
        const demand = ref<IPdfViewportDemand>({
            revision: 1,
            visibleRange: { start: 1, end: 1 },
            requiredPages: [1],
            nearbyPages: [2],
            residentPages: [1, 2],
            mountedPages: [1, 2],
            currentPage: 1,
            destinationPage: null,
            operational: true,
            mandatoryRaster: null,
        });
        const budget = createWorkspaceSurfaceBudgetController(256 * 1024 * 1024);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-no-motion-restart' },
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({
                    pageNumber,
                    rotate: 0,
                    getViewport: ({ scale }: { scale: number }) =>
                        cast({
                            width: 400 * scale,
                            height: 500 * scale,
                            scale,
                            userUnit: 1,
                            transform: [scale, 0, 0, -scale, 0, 500 * scale],
                            rawDims: { pageWidth: 400, pageHeight: 500 },
                        }),
                    getAnnotations: async () => [],
                    getTextContent: async () => ({ items: [] }),
                    render: (renderOptions: { canvas?: HTMLCanvasElement; canvasContext?: { canvas: HTMLCanvasElement } }) => {
                        const canvas = renderOptions.canvasContext?.canvas ?? renderOptions.canvas;
                        if (canvas) {
                            renderedSizes.push({ page: pageNumber, width: canvas.width, height: canvas.height });
                        }
                        return {
                            cancel() {},
                            promise: pageNumber === 2 ? holdPage2Render.promise : Promise.resolve(),
                        };
                    },
                }),
                release() {},
            }),
        });
        const fixture = createViewportFixture({
            pageCount: 2,
            pageMetrics: [
                { width: 400, height: 500 },
                { width: 400, height: 500 },
            ],
            zoomMode: 'custom',
            zoom: ref(1),
            outputScale,
            rasterScheduler: scheduler,
            rasterDemand: demand,
            settledMaxCanvasPixels: 16_000_000,
        });
        const context = vi
            .spyOn(HTMLCanvasElement.prototype, 'getContext')
            .mockImplementation(() => cast<CanvasRenderingContext2D>({ drawImage: vi.fn(), isContextLost: () => false }));
        document.body.append(fixture.container);
        try {
            for (const page of [1, 2]) {
                const container = document.createElement('div');
                container.className = 'page_container';
                container.dataset.page = String(page);
                const canvasHost = document.createElement('div');
                canvasHost.className = 'page_canvas__render-layer';
                container.append(canvasHost);
                fixture.container.append(container);
            }

            demand.value = { ...demand.value, revision: 2 };
            await expect.poll(() => renderedSizes.some((entry) => entry.page === 2), { timeout: 2_000 }).toBe(true);

            // Toggle scroll motion on and off while page 2's 2x render is still in flight.
            pdfViewportScrollActivity.markMotion(fixture.container);
            demand.value = { ...demand.value, revision: 3 };
            await yieldToBrowser();
            pdfViewportScrollActivity.flushSettled(fixture.container);
            demand.value = { ...demand.value, revision: 4 };
            await yieldToBrowser();

            holdPage2Render.resolve();
            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(2)), { timeout: 2_000 }).toBe(true);

            expect(renderedSizes.filter((entry) => entry.page === 2)).toEqual([{ page: 2, width: 800, height: 1000 }]);
        } finally {
            holdPage2Render.resolve();
            pdfViewportScrollActivity.reset();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
        }
    });

    it('prioritizes currentPage when refining multiple visible budget-limited rasters', async () => {
        const lowTierProfile = {
            ...performanceProfileModule.getPerformanceProfile(),
            tier: 'low' as const,
            lowMemory: true,
            lowCpu: true,
            softwareGpu: false,
            settledMaxCanvasPixels: 16_000_000,
            settledMaxCanvasDimension: 4_096,
        };
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowTierProfile);
        const renders: Array<{ page: number; width: number; height: number }> = [];
        const outputScale = ref(2);
        const demand = ref<IPdfViewportDemand>({
            revision: 1,
            visibleRange: { start: 1, end: 2 },
            requiredPages: [1, 2],
            nearbyPages: [],
            residentPages: [1, 2],
            mountedPages: [1, 2],
            currentPage: 2,
            destinationPage: null,
            operational: true,
            mandatoryRaster: null,
        });
        // Full 2x page is 800x1000 = 3.2 MiB. Reserve a tight budget first so both visible pages
        // commit as budget-limited, then release the external lease to leave room for both full 2x pages.
        const budget = createWorkspaceSurfaceBudgetController(10 * 1024 * 1024);
        const blockerLease = budget.reserve({
            scopeId: 'external-pressure',
            category: 'pdf-page-canvas',
            bytes: 8 * 1024 * 1024,
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-refine-order' },
            surfaceBudget: budget,
            maxConcurrency: 1,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({
                    pageNumber,
                    rotate: 0,
                    getViewport: ({ scale }: { scale: number }) =>
                        cast({
                            width: 400 * scale,
                            height: 500 * scale,
                            scale,
                            userUnit: 1,
                            transform: [scale, 0, 0, -scale, 0, 500 * scale],
                            rawDims: { pageWidth: 400, pageHeight: 500 },
                        }),
                    getAnnotations: async () => [],
                    getTextContent: async () => ({ items: [] }),
                    render: (renderOptions: { canvas?: HTMLCanvasElement; canvasContext?: { canvas: HTMLCanvasElement } }) => {
                        const canvas = renderOptions.canvasContext?.canvas ?? renderOptions.canvas;
                        if (canvas) {
                            renders.push({ page: pageNumber, width: canvas.width, height: canvas.height });
                        }
                        return { cancel() {}, promise: Promise.resolve() };
                    },
                }),
                release() {},
            }),
        });
        const fixture = createViewportFixture({
            pageCount: 2,
            pageMetrics: [
                { width: 400, height: 500 },
                { width: 400, height: 500 },
            ],
            zoomMode: 'custom',
            zoom: ref(1),
            outputScale,
            rasterScheduler: scheduler,
            rasterDemand: demand,
            settledMaxCanvasPixels: 16_000_000,
        });
        const context = vi
            .spyOn(HTMLCanvasElement.prototype, 'getContext')
            .mockImplementation(() => cast<CanvasRenderingContext2D>({ drawImage: vi.fn(), isContextLost: () => false }));
        document.body.append(fixture.container);
        try {
            for (const page of [1, 2]) {
                const container = document.createElement('div');
                container.className = 'page_container';
                container.dataset.page = String(page);
                const canvasHost = document.createElement('div');
                canvasHost.className = 'page_canvas__render-layer';
                container.append(canvasHost);
                fixture.container.append(container);
            }

            demand.value = { ...demand.value, revision: 2 };
            await expect
                .poll(
                    () => fixture.rendering!.isPagePainted(requirePageNumber(1)) && fixture.rendering!.isPagePainted(requirePageNumber(2)),
                    {
                        timeout: 2_000,
                    },
                )
                .toBe(true);
            const initialRenders = [...renders];
            expect(initialRenders.every((entry) => entry.width < 800)).toBe(true);

            // Free surface headroom so both visible budget-limited pages refine; currentPage (2) must refine first.
            blockerLease.release();
            await expect
                .poll(() => renders.filter((entry) => entry.width === 800 && entry.height === 1000).length, {
                    timeout: 2_000,
                })
                .toBe(2);

            const refinedOrder = renders.filter((entry) => entry.width === 800 && entry.height === 1000).map((entry) => entry.page);
            expect(refinedOrder).toEqual([2, 1]);
        } finally {
            blockerLease.release();
            profileSpy.mockRestore();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
        }
    });

    it('cancels a replacement raster and keeps the neighboring scan and text intact through a quick zoom reversal', async () => {
        const replacement = Promise.withResolvers<void>();
        const cancel = vi.fn();
        let firstPageRenders = 0;
        const fixture = createZoomLayerFixture({
            visible: [1, 2],
            render: (page) =>
                page === 1 && ++firstPageRenders === 2
                    ? { cancel, promise: replacement.promise }
                    : { cancel() {}, promise: Promise.resolve() },
        });
        try {
            const { first, second, zoom, active, show, rendering } = fixture;
            await expect.poll(() => first.dataset.pdfTextLayerReady).toBe('true');
            await expect.poll(() => second.dataset.pdfTextLayerReady).toBe('true');
            const word = second.querySelector('span');
            expect(word).not.toBeNull();
            zoom.value = 2;
            show([1, 2]);
            await expect.poll(() => firstPageRenders).toBe(2);

            active.value = true;
            show([1]);
            expect(cancel).toHaveBeenCalledOnce();
            replacement.resolve();
            await yieldToBrowser();
            expect(rendering.getCommittedPageScale(requirePageNumber(1))).toBeCloseTo(1, 6);
            expect(rendering.isPagePainted(requirePageNumber(2))).toBe(true);
            expect(second.dataset.pdfTextLayerReady).toBe('true');
            expect(second.querySelector('span')).toBe(word);

            // No new scroll or demand event is needed to finish the release.
            active.value = false;
            await expect.poll(() => rendering.getCommittedPageScale(requirePageNumber(1))).toBeCloseTo(2, 6);
            await expect.poll(() => second.dataset.pdfTextLayerReady).toBeUndefined();
        } finally {
            replacement.resolve();
            await fixture.dispose();
        }
    });

    it('pauses a pending text build during pinch but paints a newly visible page and fills in both text layers on release', async () => {
        const textGate = Promise.withResolvers<void>();
        const started = Promise.withResolvers<void>();
        const fixture = createZoomLayerFixture({
            visible: [1],
            beforeText: async (page) => {
                if (page === 1) {
                    started.resolve();
                    await textGate.promise;
                }
            },
        });
        try {
            const { first, second, active, show, rendering } = fixture;
            await started.promise;
            active.value = true;
            show([1, 2]);
            textGate.resolve();
            await expect.poll(() => rendering.isPagePainted(requirePageNumber(2))).toBe(true);
            expect(first.dataset.pdfTextLayerReady).toBeUndefined();
            expect(second.dataset.pdfTextLayerReady).toBeUndefined();

            active.value = false;
            await expect.poll(() => first.dataset.pdfTextLayerReady).toBe('true');
            await expect.poll(() => second.dataset.pdfTextLayerReady).toBe('true');
        } finally {
            textGate.resolve();
            await fixture.dispose();
        }
    });

    it('restores the original pixels on scroll-back without repainting or presenting a thumbnail', async () => {
        let renderCount = 0;
        const demand = ref<IPdfViewportDemand>({
            revision: 1,
            visibleRange: { start: 1, end: 1 },
            requiredPages: [1],
            nearbyPages: [],
            residentPages: [1],
            mountedPages: [1],
            currentPage: 1,
            destinationPage: null,
            operational: true,
            mandatoryRaster: null,
        });
        const budget = createWorkspaceSurfaceBudgetController(256 * 1024 * 1024);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-snap' },
            surfaceBudget: budget,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({
                    pageNumber,
                    rotate: 0,
                    getViewport: ({ scale }: { scale: number }) =>
                        cast({
                            width: 400 * scale,
                            height: 500 * scale,
                            scale,
                            userUnit: 1,
                            transform: [scale, 0, 0, -scale, 0, 500 * scale],
                            rawDims: { pageWidth: 400, pageHeight: 500 },
                        }),
                    getAnnotations: async () => [],
                    getTextContent: async () => ({ items: [] }),
                    render: () => {
                        renderCount += 1;
                        return {
                            cancel() {},
                            promise: Promise.resolve(),
                        };
                    },
                }),
                release() {},
            }),
        });
        const fixture = createViewportFixture({
            pageCount: 2,
            pageMetrics: [
                { width: 400, height: 500 },
                { width: 400, height: 500 },
            ],
            zoomMode: 'custom',
            zoom: ref(1),
            rasterScheduler: scheduler,
            rasterDemand: demand,
        });
        const context = vi
            .spyOn(HTMLCanvasElement.prototype, 'getContext')
            .mockImplementation(() => cast<CanvasRenderingContext2D>({ drawImage: vi.fn(), isContextLost: () => false }));
        document.body.append(fixture.container);
        try {
            const page1 = document.createElement('div');
            page1.className = 'page_container';
            page1.dataset.page = '1';
            const canvasHost1 = document.createElement('div');
            canvasHost1.className = 'page_canvas__render-layer';
            page1.append(canvasHost1);
            fixture.container.append(page1);

            demand.value = { ...demand.value, revision: 2 };
            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);

            const original = canvasHost1.querySelector('canvas');
            expect(original).not.toBeNull();
            const originalSize = [original?.width, original?.height];
            fixture.rendering!.releaseUnmountedPage(requirePageNumber(1));
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(false);
            expect(canvasHost1.childElementCount).toBe(0);
            expect(budget.getSnapshot().reclaimableBytes).toBeGreaterThan(0);
            demand.value = { ...demand.value, revision: 3 };
            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), { timeout: 2_000 }).toBe(true);
            expect(canvasHost1.querySelector('canvas')).toBe(original);
            expect([original?.width, original?.height]).toEqual(originalSize);
            expect(renderCount).toBe(1);
            expect(canvasHost1.querySelectorAll('canvas')).toHaveLength(1);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
        }
        expect(budget.getSnapshot().reservedBytes).toBe(0);
    });

    describe('touch pinch release settlement', () => {
        function installPinchPreviewDom(container: HTMLElement, pageWidth = 400, pageHeight = 600) {
            defineDimension(container, 'clientWidth', 440);
            defineDimension(container, 'clientHeight', 700);
            defineDimension(container, 'scrollWidth', 440);
            defineDimension(container, 'scrollHeight', 1300);
            container.getBoundingClientRect = () =>
                cast<DOMRect>({ left: 0, top: 0, right: 440, bottom: 700, width: 440, height: 700, x: 0, y: 0 });

            const host = document.createElement('div');
            host.dataset.pdfViewerHost = '';
            const track = document.createElement('div');
            track.dataset.pdfPageTrack = '';
            track.getBoundingClientRect = () =>
                cast<DOMRect>({ left: 0, top: 0, right: 440, bottom: 1300, width: 440, height: 1300, x: 0, y: 0 });
            const page = document.createElement('div');
            page.className = 'page_container';
            page.dataset.page = '1';
            page.dataset.pageRaster = 'current';
            const presentation = document.createElement('div');
            presentation.className = 'page_presentation';
            page.append(presentation);
            page.getBoundingClientRect = () =>
                cast<DOMRect>({
                    left: 20,
                    top: 20,
                    right: 20 + pageWidth,
                    bottom: 20 + pageHeight,
                    width: pageWidth,
                    height: pageHeight,
                    x: 20,
                    y: 20,
                });
            track.append(page);
            host.append(track);
            container.append(host);
            return { host, track, page, presentation };
        }

        function stubWebAnimations() {
            const originalKeyframeEffect = globalThis.KeyframeEffect;
            const originalAnimation = globalThis.Animation;
            class FakeKeyframeEffect {
                setKeyframes() {}
            }
            class FakeAnimation {
                currentTime = 0;
                cancel() {}
            }
            Object.defineProperty(globalThis, 'KeyframeEffect', { configurable: true, writable: true, value: FakeKeyframeEffect });
            Object.defineProperty(globalThis, 'Animation', { configurable: true, writable: true, value: FakeAnimation });
            return () => {
                Object.defineProperty(globalThis, 'KeyframeEffect', { configurable: true, writable: true, value: originalKeyframeEffect });
                Object.defineProperty(globalThis, 'Animation', { configurable: true, writable: true, value: originalAnimation });
            };
        }

        function createPinchInteraction(signal: AbortSignal, deltaPx: number, clientX = 220, clientY = 320) {
            return {
                intent: 'zoom' as const,
                deltaPx,
                pinch: {
                    signal,
                    panBy: { x: 0, y: 0 },
                },
                event: {
                    cancelable: true,
                    clientX,
                    clientY,
                    defaultPrevented: false,
                    deltaX: 0,
                    deltaY: deltaPx,
                    timeStamp: 1,
                    preventDefault: () => {},
                },
            };
        }

        it('ends touch pinch zoom gesture immediately on release without arming the 180 ms wheel grace timer', async () => {
            vi.useFakeTimers();
            const restoreAnimations = stubWebAnimations();
            const zoom = ref(1);
            const fixture = createViewportFixture({
                pageCount: 2,
                pageMetrics: [
                    { width: 400, height: 600 },
                    { width: 400, height: 600 },
                ],
                continuousScroll: true,
                zoomMode: 'custom',
                zoom,
            });
            try {
                installPinchPreviewDom(fixture.container);
                fixture.documentSession.basePageWidth.value = 400;
                fixture.documentSession.basePageHeight.value = 600;
                fixture.documentSession.pageMetricsVersion.value += 1;
                fixture.viewport.markPageMounted(requirePageNumber(1));
                await nextTick();

                const controller = new AbortController();
                expect(fixture.viewport.previewPinch(createPinchInteraction(controller.signal, -120))).toBe(true);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

                // Lifting fingers commits the custom zoom and ends the gesture after relayout with zero timer wait.
                controller.abort();
                expect(zoom.value).toBeGreaterThan(1);
                expect(fixture.viewport.zoomPresentation.pending).toBe(false);

                await nextTick();
                await nextTick();
                expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
                expect(fixture.viewport.zoomPresentation.pending).toBe(false);

                // Wheel zoom keeps the 180 ms grace window intact.
                fixture.viewport.markZoomGestureActivity(() => {
                    zoom.value = 1.5;
                });
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);
                await vi.advanceTimersByTimeAsync(179);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);
                await vi.advanceTimersByTimeAsync(1);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            } finally {
                await fixture.dispose();
                restoreAnimations();
                vi.useRealTimers();
            }
        });

        it('snaps a touch pinch landing on continuous fit-width immediately without triggering discrete zoom hold', async () => {
            vi.useFakeTimers();
            const restoreAnimations = stubWebAnimations();
            // Client width 440 with 2x20px gutters -> 400px available -> fit-width scale 1.0.
            // Start at 0.5x custom zoom and pinch in so scale lands on 1.0x (fit-width).
            const zoom = ref(0.5);
            const fixture = createViewportFixture({
                pageCount: 2,
                pageMetrics: [
                    { width: 400, height: 600 },
                    { width: 400, height: 600 },
                ],
                continuousScroll: true,
                zoomMode: 'custom',
                zoom,
            });
            try {
                const { page } = installPinchPreviewDom(fixture.container, 200, 300);
                fixture.documentSession.basePageWidth.value = 400;
                fixture.documentSession.basePageHeight.value = 600;
                fixture.documentSession.pageMetricsVersion.value += 1;
                fixture.viewport.markPageMounted(requirePageNumber(1));
                await nextTick();

                const controller = new AbortController();
                const fitWidthScale = fixture.viewport.scale.resolveContinuousFitWidthScale(fixture.container)!;
                expect(fitWidthScale).toBeGreaterThan(0.5);
                const deltaPx = resolveDocumentPinchZoomDeltaPx(0.5, fitWidthScale);
                expect(fixture.viewport.previewPinch(createPinchInteraction(controller.signal, deltaPx, 120, 170))).toBe(true);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

                // Update the mock DOM box when scale changes so post-relayout fit-width sees the patched geometry.
                page.getBoundingClientRect = () => {
                    const width = 400 * fixture.viewport.scale.effectiveScale.value;
                    const height = 600 * fixture.viewport.scale.effectiveScale.value;
                    return cast<DOMRect>({ left: 20, top: 20, right: 20 + width, bottom: 20 + height, width, height, x: 20, y: 20 });
                };

                controller.abort();
                // Pre-flush must not trigger a discrete presentation hold against stale geometry.
                expect(fixture.viewport.zoomPresentation.pending).toBe(false);

                await nextTick();
                await nextTick();
                await nextTick();

                expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
                expect(fixture.zoomMode.value).toBe('fit-width');
                expect(fixture.viewport.zoomPresentation.pending).toBe(false);
            } finally {
                await fixture.dispose();
                restoreAnimations();
                vi.useRealTimers();
            }
        });

        it('keeps a new touch pinch active when it starts immediately after a prior release', async () => {
            vi.useFakeTimers();
            const restoreAnimations = stubWebAnimations();
            const zoom = ref(1);
            const fixture = createViewportFixture({
                pageCount: 2,
                pageMetrics: [
                    { width: 400, height: 600 },
                    { width: 400, height: 600 },
                ],
                continuousScroll: true,
                zoomMode: 'custom',
                zoom,
            });
            try {
                installPinchPreviewDom(fixture.container);
                fixture.documentSession.basePageWidth.value = 400;
                fixture.documentSession.basePageHeight.value = 600;
                fixture.documentSession.pageMetricsVersion.value += 1;
                fixture.viewport.markPageMounted(requirePageNumber(1));
                await nextTick();

                const first = new AbortController();
                expect(fixture.viewport.previewPinch(createPinchInteraction(first.signal, -120))).toBe(true);
                first.abort();

                // Start a second pinch synchronously before the first release's post-flush settles.
                const second = new AbortController();
                expect(fixture.viewport.previewPinch(createPinchInteraction(second.signal, -80))).toBe(true);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

                await nextTick();
                await nextTick();
                // The first release must not end the active second pinch.
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

                // Releasing the second pinch with no net scale change ends the gesture immediately too.
                second.abort();
                await nextTick();
                await nextTick();
                expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            } finally {
                await fixture.dispose();
                restoreAnimations();
                vi.useRealTimers();
            }
        });

        it('ends a non-committed pan-only touch pinch immediately on release', async () => {
            vi.useFakeTimers();
            const restoreAnimations = stubWebAnimations();
            const zoom = ref(1);
            const fixture = createViewportFixture({
                pageCount: 2,
                pageMetrics: [
                    { width: 400, height: 600 },
                    { width: 400, height: 600 },
                ],
                continuousScroll: true,
                zoomMode: 'custom',
                zoom,
            });
            try {
                installPinchPreviewDom(fixture.container);
                fixture.documentSession.basePageWidth.value = 400;
                fixture.documentSession.basePageHeight.value = 600;
                fixture.documentSession.pageMetricsVersion.value += 1;
                fixture.viewport.markPageMounted(requirePageNumber(1));
                await nextTick();

                const controller = new AbortController();
                expect(fixture.viewport.previewPinch(createPinchInteraction(controller.signal, 0))).toBe(true);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

                controller.abort();
                expect(zoom.value).toBe(1);
                expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            } finally {
                await fixture.dispose();
                restoreAnimations();
                vi.useRealTimers();
            }
        });
    });
});
