import type {IPdfRenderTraceEntry} from '@contracts/pdfDiagnostics';
import {findInitialRenderAuthorityViolations} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import type * as PdfPageRendererModule from '@app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer';
import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
// @vitest-environment happy-dom

import {requirePageIndex, requirePageNumber} from '@contracts/pageNumbers';
import {getLayoutPageTop} from '@app/modules/document-viewer/public';
import {requireDocumentRevisionToken, type TDocumentRevisionToken} from '@contracts/documentRevision';
import {computed, createApp, defineComponent, nextTick, ref, shallowRef, watch} from 'vue';
import {afterAll, describe, expect, it, vi} from 'vitest';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';
import type {IPdfDocumentTransition, TPdfDocumentView} from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import {createPdfViewportSession, type IPdfViewportDemand} from '@app/modules/pdf-viewer/runtime/sessions/createPdfViewportSession';
import {createPdfPageRasterScheduler} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import {usePdfViewerNavigationDiagnostics} from '@app/modules/pdf-viewer/runtime/lifecycle/usePdfViewerNavigationDiagnostics';
import {createWorkspaceSurfaceBudgetController} from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import {createPdfRenderingSession} from '@app/modules/pdf-viewer/runtime/sessions/createPdfRenderingSession';
import {renderPdfDocumentThumbnail} from '@app/modules/pdf-viewer/runtime/renderPdfDocumentThumbnail';
import {createDocumentThumbnailScheduler} from '@app/modules/document-viewer/thumbnails/createDocumentThumbnailScheduler';
import type {
    IPdfPageRasterScheduler,
    IPdfRasterDemand,
    IPdfRasterDemandPolicy,
    IPdfRasterRenderTarget,
    TPdfRasterOutcome,
} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import {resolvePdfRenderPerformancePolicy} from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import {
    createDocumentOpenSurfaceSession,
    type IDocumentOpenSurfaceSession,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import {createDocumentViewerRuntime} from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import {
    createPageNavigationRequest,
    type IDocumentNavigationTicket,
    type TDocumentNavigationOutcome,
} from '@app/modules/document-viewer/navigation/documentNavigationRequest';
import {
    createDocumentViewportWritePort,
    fenceDocumentViewportPaneRelocationScroll,
    observeDocumentViewportWheelInteraction,
} from '@app/modules/document-viewer/runtime/documentViewportWritePort';
import type {IPdfViewportWritePort} from '@app/modules/pdf-viewer/runtime/viewport/pdfViewportWritePort';
import {BrowserLogger} from '@app/utils/browserLogger';
import type {IDocumentViewerRuntime} from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import {createTestPdfViewportWritePort} from '@tests/helpers/createTestPdfViewportWritePort';
import {usePdfViewerWheelZoom} from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerWheelZoom';
import {ZOOM} from '@app/constants/pdfLayout';
import type {IFailureToastTarget} from '@app/composables/useFailureToast';
import {renderToString} from 'vue/server-renderer';
import {requireEpochMs} from '@contracts/timestamps';
import {cast} from '@tests/helpers/cast';

// Nuxt supplies these globals when the renderer owns its failure presenter.
const toasts: Array<Parameters<IFailureToastTarget['add']>[0]> = [];
vi.stubGlobal('useToast', () => ({add: (toast: Parameters<IFailureToastTarget['add']>[0]) => toasts.push(toast)}));
vi.mock('vue-i18n', async () => {
    const {default: messages} = await import('@i18n-app/messages/en');
    return {
        useI18n: () => ({
            locale: ref('en'),
            t: (key: string) => key,
            getLocaleMessage: () => messages,
        }),
    };
});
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
        usePdfPageRenderer: (...args: Parameters<typeof original.usePdfPageRenderer>) => ({
            ...original.usePdfPageRenderer(...args),
            // These canvas behavior fixtures do not acquire pages for optional DOM layers.
            renderLayerPromotions: async () => {},
            renderCommittedPageLayers: async (
                _commit: Parameters<ReturnType<typeof original.usePdfPageRenderer>['renderCommittedPageLayers']>[0],
                publishRaster?: (layers: 'canvas-only') => boolean,
            ) => {
                publishRaster?.('canvas-only');
            },
        }),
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
    const observers = new Set<{callback: ResizeObserverCallback; elements: Set<Element>; observer: ResizeObserver}>();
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
                    record.callback([{target: element} as ResizeObserverEntry], record.observer);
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
        Array.from({length: pageCount}, () => ({
            width: 600,
            height: 900,
        })),
    );
    const pageMetricsVersion = ref(0);
    const document = {numPages: pageCount} as IPdfDocument;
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
        acceptedSource: computed(() => new Blob(['pdf'], {type: 'application/pdf'})),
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
        continuousScroll?: boolean;
        fitMode?: Ref<'width' | 'height'>;
        isActive?: Ref<boolean>;
        isResizing?: Ref<boolean>;
        isPageFreshlyRenderedForNavigation?: (pageNumber: number) => boolean;
        pageCount?: number;
        /** Holds every page-metric read until it settles, from before the view mounts. */
        pageMetricsGate?: Promise<boolean>;
        /** Attaches a rendering session whose rasters go through this scheduler. */
        rasterScheduler?: IPdfPageRasterScheduler;
        rasterDemand?: Ref<IPdfViewportDemand>;
        /** The view's real write port, for sequences whose verdict the port owns. */
        viewportWritePort?: IPdfViewportWritePort;
        viewMode?: 'single' | 'facing' | 'facing-first-single';
        viewRotation?: Ref<0 | 90 | 180 | 270>;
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
    if (input.pageMetricsGate) {
        documentSession.ensurePageMetricsInRange.mockReturnValue(input.pageMetricsGate);
    }
    const zoom = input.zoom ?? ref(1);
    const outputScale = ref(1);
    const zoomMode = ref(input.zoomMode ?? 'fit-width');
    const viewMode = ref(input.viewMode ?? 'single');
    const viewRotation = input.viewRotation ?? ref<0 | 90 | 180 | 270>(0);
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
                    maxBufferCanvasPixels: 100,
                    settledMaxCanvasPixels: 1_000_000,
                    viewerContainer,
                    viewportWritePort: port,
                    zoom: computed(() => zoom.value),
                    zoomMode: computed(() => zoomMode.value),
                    fitMode: computed(() => fitMode.value),
                    viewMode: computed(() => viewMode.value),
                    viewRotation: computed(() => viewRotation.value),
                    continuousScroll: computed(() => input.continuousScroll ?? true),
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
                        isAnySaving: computed(() => false),
                        isDragging: ref(false),
                        isViewerPanDragModeActive: computed(() => false),
                        isSelectionMarkupToolActive: computed(() => false),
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
                        },
                        chassisAuthority: null,
                        openSurfaceRenderOwner: undefined,
                        performancePolicy,
                        viewerContainer,
                        isActive: computed(() => isActive.value),
                        isResizing: computed(() => false),
                        viewMode: computed(() => viewMode.value),
                        viewRotation: computed(() => viewRotation.value),
                        outputScale,
                        rasterDisplayProfile: computed(() => null),
                        bufferPages: computed(() => input.bufferPages ?? 3),
                        searchPageMatches: computed(() => new Map()),
                        currentSearchMatch: computed(() => null),
                        currentSearchMatchNavigationId: computed(() => 0),
                        workingCopyPath: computed(() => null),
                        documentRevisionToken: computed(() => input.documentRevisionToken?.value ?? null),
                        maxBufferCanvasPixels: 100,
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
        viewMode,
        zoom,
        zoomMode,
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

/** A scheduler whose every raster ends without pixels, as a discarded one does. */
function createDiscardingRasterScheduler() {
    const discard = <TPrepared>(demand: IPdfRasterDemand, target: IPdfRasterRenderTarget<TPrepared>) => {
        target.release(demand.pageNumber, 'raster-not-committed');
    };
    const scheduler: IPdfPageRasterScheduler = {
        documentFence: {
            loadToken: 1,
            documentVersion: 1,
            documentRevision: 'revision-1',
        },
        setDemand: <TInput, TPrepared>(request: {
            input: TInput;
            policy: IPdfRasterDemandPolicy<TInput>;
            target: IPdfRasterRenderTarget<TPrepared>;
        }) => request.policy.expand(request.input).forEach((demand) => discard(demand, request.target)),
        request: async <TPrepared>(request: {
            demand: IPdfRasterDemand;
            target: IPdfRasterRenderTarget<TPrepared>;
        }): Promise<TPdfRasterOutcome> => {
            discard(request.demand, request.target);
            return {
                status: 'discarded',
                demand: request.demand,
            };
        },
        invalidate: vi.fn(),
        cancelSource: async () => {},
        releaseSource: async () => {},
        snapshot: () => {
            throw new Error('Not used by these tests');
        },
        dispose: async () => {},
    };
    return scheduler;
}

/** Collects the ids of the mandatory raster requests the viewport publishes. */
function recordMandatoryRasterRequests(viewport: ReturnType<typeof createPdfViewportSession>) {
    const ids = new Set<number>();
    const stop = watch(
        viewport.demand,
        (demand) => {
            if (demand.mandatoryRaster) {
                ids.add(demand.mandatoryRaster.id);
            }
        },
        {
            flush: 'sync',
            immediate: true,
        },
    );
    return {
        ids,
        stop,
    };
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
                getViewport: ({scale}: {scale: number}) => ({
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
                    {forceRerender: reason === 'Retry'},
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
                getViewport: ({scale}: {scale: number}) => ({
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
                await expect.poll(() => toasts.length, {timeout: 1_000}).toBe(1);
                await expect.poll(() => settled, {timeout: 500}).toBe(true);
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

    it('lets deliberate navigation present its failure after replacing a failed buffer', async () => {
        toasts.length = 0;
        vi.mocked(BrowserLogger.error).mockReturnValue({
            eventId: '0123456789abcdef0123456789abcdef',
            code: 'RENDERER_PDF_PAGE_RENDER_FAILED',
            occurredAt: requireEpochMs(Date.now()),
            severity: 'error',
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {
                loadToken: 1,
                documentVersion: 1,
                documentRevision: 'revision-1',
            },
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({
                    pageNumber,
                    rotate: 0,
                    getAnnotations: async () => [],
                    getViewport: ({scale}: {scale: number}) => ({
                        width: pageNumber === 2 ? Infinity : 600 * scale,
                        height: pageNumber === 2 ? Infinity : 900 * scale,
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
                release() {},
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            pageCount: 2,
            bufferPages: 1,
            isPageFreshlyRenderedForNavigation: () => false,
            rasterScheduler: scheduler,
        });
        document.body.append(fixture.container);
        appendRasterTarget(fixture.container, 1);
        appendRasterTarget(fixture.container, 2);
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        fixture.viewport.markPageMounted(requirePageNumber(1));
        fixture.viewport.markPageMounted(requirePageNumber(2));
        const navigationMetrics = Promise.withResolvers<boolean>();
        try {
            await fixture.rendering!.renderVisiblePages({
                start: 1,
                end: 1,
            });
            await expect.poll(() => fixture.rendering!.isPageRenderFailed(requirePageNumber(2))).toBe(true);
            expect(toasts).toHaveLength(0);
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValue(navigationMetrics.promise);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(2))).toBe(true);
            await nextTick();
            expect(toasts).toHaveLength(0);
            navigationMetrics.resolve(false);
            await expect.poll(() => toasts.length).toBe(1);
            await new Promise((resolve) => window.requestAnimationFrame(() => window.requestAnimationFrame(resolve)));
            expect(toasts).toHaveLength(1);
            const description = toasts[0]!.description;
            if (typeof description !== 'function') {
                throw new Error('Expected a failure description');
            }
            expect(await renderToString(description())).toContain('Unable to render this page');
            expect(toasts[0]!.actions?.filter((action) => action.label === 'Retry')).toHaveLength(1);
            expect(fixture.container.querySelector('[data-page="2"] canvas')).toBeNull();
        } finally {
            navigationMetrics.resolve(false);
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            vi.mocked(BrowserLogger.error).mockReset();
        }
    });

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
            getAnnotations: async () => [{annotationType: 13}],
            getViewport: ({scale}: {scale: number}) => ({
                width: 600 * scale,
                height: 900 * scale,
                userUnit: 1,
                rawDims: {
                    pageWidth: 600,
                    pageHeight: 900,
                },
            }),
            render: ({canvas, annotationMode}: {canvas: HTMLCanvasElement; annotationMode: number}) => {
                canvas.dataset.annotations = String(annotationMode !== 0);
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
            getViewport: ({scale}: {scale: number}) => ({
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
            retained: false,
            publication: false,
        },
        {
            retained: true,
            publication: false,
        },
        {
            retained: true,
            publication: true,
        },
    ])('settles failed annotation rendering once with retained=$retained and publication=$publication', async ({retained, publication}) => {
        const projectionReady = ref(!retained);
        let failRender = !retained;
        let failedAttempts = 0;
        let rejectPendingAttempt!: (error: Error) => void;
        const page = Object.assign(Object.create(null), {
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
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
                    {forceRerender: true},
                )
                .then(() => {
                    settled = true;
                });
            await expect.poll(() => failedAttempts).toBe(1);
            expect(settled).toBe(false);
            rejectPendingAttempt(new Error('annotation appearance failed'));
            await expect.poll(() => settled, {timeout: 1_000}).toBe(true);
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
                    {forceRerender: true},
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
    });

    it('keeps a page current when only another page changes its annotation paint', async () => {
        const pages = [1, 2].map((pageNumber) =>
            cast<IPdfPage>({
                pageNumber,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({scale}: {scale: number}) => ({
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
            surfaceBudget: createWorkspaceSurfaceBudgetController(10_000_000),
        });
        const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            rasterDemand: shallowRef<IPdfViewportDemand>({
                revision: 1,
                visibleRange: {
                    start: 1,
                    end: 2,
                },
                requiredPages: [1, 2],
                nearbyPages: [],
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
        const paintIdentities = ref(
            new Map([
                [1, 'first page note'],
                [2, 'second page note'],
            ]),
        );
        rendering.attachAnnotationProjection({
            annotationProjectionReady: ref(true),
            hiddenAnnotationIds: ref(new Set<string>()),
            canvasHiddenAnnotationIds: ref(new Set<string>()),
            thumbnailHiddenAnnotationIds: ref(new Set<string>()),
            paintIdentity: (pageNumber) => paintIdentities.value.get(pageNumber) ?? '',
            preparePagePaint: (page) => ({
                document: fixture.documentSession.pdfDocument.value!,
                original: null,
                annotations: [],
                semanticInputs: [],
                excludedIds: new Set<string>(),
                signature: paintIdentities.value.get(page.pageNumber) ?? '',
            }),
        });
        try {
            await rendering.renderVisiblePages({
                start: 1,
                end: 2,
            });
            const secondCanvas = fixture.container.querySelector('[data-page="2"] canvas');
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
            expect(rendering.isPageVisualReady(requirePageNumber(2))).toBe(true);
            paintIdentities.value = new Map([
                [1, 'first page note, moved'],
                [2, 'second page note'],
            ]);
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(false);
            expect(rendering.isPageVisualReady(requirePageNumber(2))).toBe(true);
            await rendering.renderVisiblePages({
                start: 1,
                end: 2,
            });
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
            expect(secondCanvas).not.toBeNull();
            expect(fixture.container.querySelector('[data-page="2"] canvas')).toBe(secondCanvas);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            animation.mockRestore();
        }
    });

    it('keeps a shown nearby raster charged when demand narrows and disposes it under budget pressure', async () => {
        const pages = [1, 2].map((pageNumber) =>
            cast<IPdfPage>({
                pageNumber,
                rotate: 0,
                getAnnotations: async () => [],
                getViewport: ({scale}: {scale: number}) => ({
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

    it('keeps a warm tab page canvas across deactivation and promotes its resident on return without rerendering', async () => {
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 600 * scale,
                height: 900 * scale,
                userUnit: 1,
                rawDims: {
                    pageWidth: 600,
                    pageHeight: 900,
                },
            }),
            render: () => {
                renderCalls += 1;
                return {
                    promise: Promise.resolve(),
                    cancel() {},
                };
            },
        });
        const budget = createWorkspaceSurfaceBudgetController(100_000_000);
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
            surfaceBudget: budget,
        });
        const animation = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(0);
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const isActive = ref(true);
        const rasterDemand = shallowRef<IPdfViewportDemand>({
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
        const fixture = createViewportFixture({
            isActive,
            rasterDemand,
            pageCount: 1,
            bufferPages: 0,
            rasterScheduler: scheduler,
        });
        document.body.append(fixture.container);
        appendRasterTarget(fixture.container, 1);
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        const rendering = fixture.rendering!;
        try {
            fixture.viewport.scale.computeFitWidthScale(fixture.container);
            await rendering.renderVisiblePages({
                start: 1,
                end: 1,
            });
            const canvas = fixture.container.querySelector('[data-page="1"] canvas');
            expect(canvas).not.toBeNull();
            expect(renderCalls).toBe(1);
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
            const chargedBeforeDeactivation = budget.getSnapshot().reservedBytes;
            expect(chargedBeforeDeactivation).toBeGreaterThan(0);

            isActive.value = false;
            rasterDemand.value = {
                ...rasterDemand.value,
                revision: 2,
                operational: false,
                requiredPages: [],
                residentPages: [],
                mountedPages: [],
            };
            await fixture.documentSession.emit({
                phase: 'invalidated',
                reason: 'deactivated',
                fence: fixture.documentSession.captureFence(),
                plan: {
                    isReload: false,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                },
                isSameDocumentRewrite: false,
                isCurrent: () => true,
            });

            expect(fixture.container.querySelector('[data-page="1"] canvas')).toBe(canvas);
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);

            isActive.value = true;
            rasterDemand.value = {
                ...rasterDemand.value,
                revision: 3,
                operational: true,
                requiredPages: [1],
                residentPages: [1],
                mountedPages: [1],
            };
            await rendering.renderVisiblePages({
                start: 1,
                end: 1,
            });

            expect(fixture.container.querySelector('[data-page="1"] canvas')).toBe(canvas);
            expect(renderCalls).toBe(1);
            expect(budget.getSnapshot().reservedBytes).toBe(chargedBeforeDeactivation);

            // A pending resume revalidation marks the shown raster stale; switching
            // tabs before its replacement commits must not re-authorize it.
            document.dispatchEvent(new Event('resume'));
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(false);

            isActive.value = false;
            rasterDemand.value = {
                ...rasterDemand.value,
                revision: 4,
                operational: false,
                requiredPages: [],
                residentPages: [],
                mountedPages: [],
            };
            await fixture.documentSession.emit({
                phase: 'invalidated',
                reason: 'deactivated',
                fence: fixture.documentSession.captureFence(),
                plan: {
                    isReload: false,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                },
                isSameDocumentRewrite: false,
                isCurrent: () => true,
            });
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(false);

            isActive.value = true;
            rasterDemand.value = {
                ...rasterDemand.value,
                revision: 5,
                operational: true,
                requiredPages: [1],
                residentPages: [1],
                mountedPages: [1],
            };
            await rendering.renderVisiblePages({
                start: 1,
                end: 1,
            });

            expect(renderCalls).toBe(2);
            expect(fixture.container.querySelector('[data-page="1"] canvas')).not.toBe(canvas);
            expect(rendering.isPageVisualReady(requirePageNumber(1))).toBe(true);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            animation.mockRestore();
        }
    });

    it('publishes visible raster demand synchronously for effective zoom and DPR changes', () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            continuousScroll: true,
            pageCount: 10,
            zoomMode: 'custom',
        });
        try {
            appendPageBox(fixture.container, 1, {
                height: 900,
                top: 0,
            });
            fixture.viewport.markPageMounted(requirePageNumber(1));
            const initialRevision = fixture.viewport.demand.value.revision;

            fixture.zoom.value = 3.02;
            const zoomRevision = fixture.viewport.demand.value.revision;
            expect(zoomRevision).toBeGreaterThan(initialRevision);
            expect(fixture.viewport.demand.value.requiredPages).toEqual([1]);

            fixture.outputScale.value = 2;
            expect(fixture.viewport.demand.value.revision).toBeGreaterThan(zoomRevision);
            expect(fixture.viewport.demand.value.requiredPages).toEqual([1]);
        } finally {
            fixture.app.unmount();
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

    it('shows and demands the rows a vanished horizontal scrollbar exposes', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            continuousScroll: true,
            pageCount: 30,
            zoomMode: 'custom',
        });
        try {
            defineDimension(fixture.container, 'offsetWidth', 815);
            await fixture.viewport.whenLayoutPlaced();
            // A horizontal scrollbar appears; its fit settles the layout.
            defineDimension(fixture.container, 'clientHeight', 785);
            await fixture.viewport.whenLayoutPlaced();
            for (const [page, top] of [
                [1, 0],
                [2, 795],
            ] as const) {
                appendPageBox(fixture.container, page, {
                    height: 790,
                    top,
                });
                fixture.viewport.markPageMounted(requirePageNumber(page));
            }
            expect(fixture.viewport.visibleRange.value).toEqual({
                start: 1,
                end: 1,
            });

            // The scrollbar goes away: the viewport is 15px taller and shows
            // the top of page 2, with no scroll, no row resize and no new layout.
            defineDimension(fixture.container, 'clientHeight', 800);
            await fixture.viewport.whenLayoutPlaced();

            expect(fixture.viewport.visibleRange.value).toEqual({
                start: 1,
                end: 2,
            });
            expect(fixture.viewport.demand.value.requiredPages).toEqual([1, 2]);
        } finally {
            fixture.app.unmount();
        }
    });

    it('republishes render demand when the viewport transaction ends, so a held refine runs', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: () => false,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);
            await vi.waitFor(() => {
                expect(fixture.viewport.viewportWork.activeWorkKind.value).toBe('navigation');
            });
            const published: number[] = [];
            const stop = watch(fixture.viewport.demand, (demand) => published.push(demand.revision), {flush: 'sync'});

            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-transaction-end');

            expect(fixture.viewport.viewportWork.activeWorkKind.value).toBeNull();
            // The renderer's one demand subscription sees the end at once.
            expect(published.length).toBeGreaterThan(0);
            stop();
        } finally {
            fixture.app.unmount();
        }
    });

    it('orders required and nearby mounted demand within the shared pixel budget', async () => {
        const fixture = createViewportFixture({
            bufferPages: 4,
            continuousScroll: false,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageWidth.value = 2;
            fixture.documentSession.basePageHeight.value = 20;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, (_, index) => ({
                width: 2,
                height: index === 42 ? 500 : 20,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            setCurrentPage(fixture.viewport, 43);
            fixture.viewport.visibleRange.value = {
                start: 43,
                end: 43,
            };
            for (let page = 39; page <= 47; page += 1) {
                fixture.viewport.markPageMounted(requirePageNumber(page));
            }
            await new Promise((resolve) => window.requestAnimationFrame(resolve));
            await nextTick();

            expect(fixture.viewport.demand.value.requiredPages).toEqual([43]);
            expect(fixture.viewport.demand.value.nearbyPages).toEqual([44, 42]);
            expect(fixture.viewport.demand.value.residentPages).toEqual([43, 44, 42]);

            fixture.viewport.markPageUnmounted(requirePageNumber(44));
            expect(fixture.viewport.demand.value.residentPages).toEqual([43, 42, 45]);
            expect(fixture.viewport.demand.value.residentPages).not.toContain(44);
        } finally {
            fixture.app.unmount();
        }
    });

    it.each(['wheel', 'scroll'] as const)('retains the physical raster until %s supersedes a distant navigation', async (interaction) => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: () => false,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.visibleRange.value = {
                start: 1,
                end: 1,
            };
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.markPageMounted(requirePageNumber(64));

            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);
            await vi.waitFor(() => {
                expect(fixture.viewport.demand.value.requiredPages).toContain(64);
            });
            expect(fixture.viewport.demand.value.residentPages).toEqual(expect.arrayContaining([1, 64]));
            const cancellations = fixture.cancelSupersededRasters.mock.calls.length;
            if (interaction === 'wheel') {
                // The chassis reports the packet to the write port first.
                fixture.viewport.viewportWritePort.observeUserInteraction(fixture.container);
                fixture.viewport.markUserViewportInteraction();
            } else {
                fixture.container.scrollTop = 200;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            }
            expect(fixture.cancelSupersededRasters).toHaveBeenCalledTimes(cancellations + 1);
        } finally {
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            fixture.app.unmount();
        }
    });

    it('keeps a distant navigation alive through the inertial tail of an older fling', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: () => false,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            fixture.viewport.visibleRange.value = {
                start: 1,
                end: 1,
            };
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.markPageMounted(requirePageNumber(64));

            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);
            // The command declares itself newer than any gesture in flight.
            expect(fixture.viewportWrites.commandFences).toHaveLength(1);
            await vi.waitFor(() => {
                expect(fixture.viewport.demand.value.requiredPages).toContain(64);
            });
            const cancellations = fixture.cancelSupersededRasters.mock.calls.length;

            // The compositor applies one more inertial delta before scroll
            // suppression reaches it.
            fixture.viewportWrites.setCommandResidueLive(true);
            fixture.container.scrollTop = 200;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

            expect(fixture.cancelSupersededRasters).toHaveBeenCalledTimes(cancellations);
            expect(fixture.viewport.demand.value.destinationPage).toBe(64);
            expect(fixture.viewport.demand.value.requiredPages).toContain(64);
        } finally {
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            fixture.app.unmount();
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

    it('keeps asking for a navigation target whose raster was discarded at a stale scale', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: () => false,
            pageCount: 100,
            rasterScheduler: createDiscardingRasterScheduler(),
        });
        appendRasterTarget(fixture.container, 64);
        const requests = recordMandatoryRasterRequests(fixture.viewport);
        try {
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.markPageMounted(requirePageNumber(64));
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);

            await vi.waitFor(() => expect(requests.ids.size).toBeGreaterThan(1));
            expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true);
            expect(fixture.viewport.demand.value.destinationPage).toBe(64);
        } finally {
            requests.stop();
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            await fixture.dispose();
        }
    });

    it('asks once for a navigation target whose page awaits its rotated revision', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: () => false,
            pageCount: 100,
            rasterScheduler: createDiscardingRasterScheduler(),
        });
        // Page 64 was rotated; its raster waits for the rewritten revision.
        fixture.documentSession.pendingPageMutationRevisionSwap = {
            revision: 'revision-2',
            invalidatedPages: [64],
            preservePageMetrics: true,
        };
        appendRasterTarget(fixture.container, 64);
        const requests = recordMandatoryRasterRequests(fixture.viewport);
        try {
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.markPageMounted(requirePageNumber(64));
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);

            await vi.waitFor(() => {
                expect(fixture.viewport.currentPage.value).toBe(64);
                expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            });
            expect(requests.ids.size).toBe(1);
        } finally {
            requests.stop();
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            await fixture.dispose();
        }
    });

    it('asks once for a navigation target that has no mounted raster target', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            isPageFreshlyRenderedForNavigation: () => false,
            pageCount: 100,
            rasterScheduler: createDiscardingRasterScheduler(),
        });
        // Page 64 is in the layout, but no page container for it is in the DOM.
        const requests = recordMandatoryRasterRequests(fixture.viewport);
        try {
            fixture.viewport.markPageMounted(requirePageNumber(1));
            fixture.viewport.markPageMounted(requirePageNumber(64));
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(64))).toBe(true);

            await vi.waitFor(() => {
                expect(fixture.viewport.currentPage.value).toBe(64);
                expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            });
            expect(requests.ids.size).toBe(1);
        } finally {
            requests.stop();
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            await fixture.dispose();
        }
    });

    it('recomputes the mounted geometry window from the active scroll offset', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            pageCount: 100,
        });
        try {
            fixture.container.scrollTop = 10_000;
            fixture.viewport.visibleRange.value = {
                start: 1,
                end: 1,
            };
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            const provisionalStart = fixture.viewport.visibleRange.value.start;
            expect(provisionalStart).toBeGreaterThan(1);
            expect(fixture.viewport.viewModel.pagesToRender.value).toContain(provisionalStart);

            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            expect(fixture.viewport.visibleRange.value.start).toBeGreaterThan(provisionalStart);
            expect(fixture.viewport.viewModel.pagesToRender.value).toContain(fixture.viewport.visibleRange.value.start);
            expect(fixture.viewport.viewModel.pagesToRender.value).not.toContain(provisionalStart);
        } finally {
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            const epoch = fixture.viewport.viewportWritePort.getInteractionEpoch();

            fixture.container.scrollTop = 10_000;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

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
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            fixture.container.scrollTop = 300;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            setCurrentPage(fixture.viewport, 4);
            const interactionEpoch = fixture.viewport.viewportWritePort.getInteractionEpoch();
            const visibleRange = {...fixture.viewport.visibleRange.value};
            expect(fixture.viewport.currentPage.value).toBe(4);

            fixture.isActive.value = false;
            await nextTick();
            fixture.container.scrollTop = 0;
            fenceDocumentViewportPaneRelocationScroll(fixture.container);
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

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
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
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

    it('keeps an inactive pane user scroll authoritative after relocation is fenced', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();

            fixture.container.scrollTop = 300;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            setCurrentPage(fixture.viewport, 4);
            fixture.isActive.value = false;
            await nextTick();
            const interactionEpoch = fixture.viewport.viewportWritePort.getInteractionEpoch();
            expect(fixture.viewport.currentPage.value).toBe(4);

            fixture.container.scrollTop = 700;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

            expect(fixture.viewport.viewportWritePort.getInteractionEpoch()).toBe(interactionEpoch + 1);
            expect(fixture.viewport.currentPage.value).toBeGreaterThan(4);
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 20_000}, () => ({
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
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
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

    it('observes physical wheel scrolling while a sidebar resize is active', async () => {
        const fixture = createViewportFixture({isResizing: ref(true)});
        try {
            await nextTick();
            fixture.viewport.viewportWritePort.observeUserInteraction(fixture.container);
            fixture.viewport.markUserViewportInteraction();
            const epoch = fixture.viewport.viewportWritePort.getInteractionEpoch();
            fixture.container.scrollTop = 2_000;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.viewportWritePort.getInteractionEpoch()).toBe(epoch + 1);
            expect(fixture.viewport.currentPage.value).toBeGreaterThan(1);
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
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
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

            expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBeNull();
            expect(fixture.viewport.currentPage.value).toBeGreaterThan(1);
            expect(fixture.viewport.visibleRange.value.start).toBeGreaterThan(1);
            expect(fixture.viewport.viewModel.pagesToRender.value).toContain(fixture.viewport.visibleRange.value.start);
            expect(fixture.viewport.viewModel.pagesToRender.value).not.toContain(1);
        } finally {
            fixture.app.unmount();
        }
    });

    it('keeps an authored scroll passive and observes the next user scroll', async () => {
        const fixture = createViewportFixture({
            bufferPages: 0,
            pageCount: 100,
        });
        try {
            fixture.documentSession.basePageHeight.value = 100;
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
                width: 600,
                height: 100,
            }));
            fixture.documentSession.pageMetricsVersion.value += 1;
            await nextTick();
            // The write port recognizes the first scroll as the echo of the
            // viewer's own write.
            vi.spyOn(fixture.viewport.viewportWritePort, 'consumeAuthorityScroll').mockReturnValueOnce(true).mockReturnValue(false);
            const epoch = fixture.viewport.viewportWritePort.getInteractionEpoch();

            // The echo moves the rendered range but does not reinterpret the
            // page the viewer placed.
            fixture.container.scrollTop = 5_000;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.viewportWritePort.getInteractionEpoch()).toBe(epoch);
            expect(fixture.viewport.visibleRange.value.start).toBeGreaterThan(1);
            expect(fixture.viewport.currentPage.value).toBe(1);

            // The user's own scroll moves the page indicator onto a visible page.
            fixture.container.scrollTop = 7_500;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.viewportWritePort.getInteractionEpoch()).toBe(epoch + 1);
            expect(fixture.viewport.currentPage.value).toBeGreaterThanOrEqual(fixture.viewport.visibleRange.value.start);
            expect(fixture.viewport.currentPage.value).toBeLessThanOrEqual(fixture.viewport.visibleRange.value.end);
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 100}, () => ({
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
        /** Delivers a clamp in the same frame as an authored write, before its scroll event. */
        function writeThenClamp(fixture: ReturnType<typeof createViewportFixture>, top: number, maxTop: number) {
            const port = fixture.viewport.viewportWritePort;
            port.apply(fixture.container, {
                intent: port.beginIntent('navigation-placement'),
                reason: 'test-navigation',
                top,
            });
            defineDimension(fixture.container, 'scrollHeight', maxTop + 800);
            fixture.container.scrollTop = maxTop;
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
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                const before = readStream(fixture);

                // Releasing them shortens the document under that offset.
                defineDimension(fixture.container, 'scrollHeight', 3_333);
                fixture.container.scrollTop = 2_533;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                await nextTick();
                expect(readStream(fixture)).toMatchObject({
                    epoch: before.epoch,
                    signal: before.signal,
                });

                // The reader's own scroll at that end and above it is input.
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                expect(port.getInteractionEpoch()).toBe(before.epoch + 1);
                fixture.container.scrollTop = 2_400;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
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
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                await nextTick();
                expect(readStream(fixture).epoch).toBe(before.epoch);
                expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBe(40);

                // A later scroll of the reader's own takes the viewport.
                viewportWrites.setCommandResidueLive(false);
                fixture.container.scrollTop += 300;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                expect(readStream(fixture).epoch).toBe(before.epoch + 1);
                expect(fixture.viewport.singlePageScroll.navigationAnchorPage.value).toBeNull();
            } finally {
                fixture.app.unmount();
            }
        });

        it('counts a zoom gesture once, at its start', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                const before = readStream(fixture);

                observeDocumentViewportWheelInteraction(port, zoomPacket(1_000), fixture.container);
                observeDocumentViewportWheelInteraction(port, zoomPacket(1_016), fixture.container);
                observeDocumentViewportWheelInteraction(port, zoomPacket(1_032), fixture.container);
                await nextTick();

                // The render demand, and the raster refine window it
                // restarts, follow the same single interaction.
                expect(readStream(fixture)).toEqual({
                    epoch: before.epoch + 1,
                    signal: before.signal + 1,
                    demandRevision: before.demandRevision + 1,
                });
            } finally {
                fixture.app.unmount();
            }
        });

        it('does not count a clamp that lands before the authored write echoes', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                fixture.container.scrollTop = 2_000;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                const before = port.getInteractionEpoch();

                // One scroll event reports both the write and the clamp.
                writeThenClamp(fixture, 3_341, 2_533);
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

                expect(port.getInteractionEpoch()).toBe(before);
            } finally {
                fixture.app.unmount();
            }
        });

        it('reads a drag to the end of a shorter next document as reader input', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                fixture.container.scrollTop = 3_500;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                await fixture.documentSession.emit(
                    transition('invalidated', {
                        isReload: false,
                        isSelectiveReload: false,
                        pagesToInvalidate: null,
                        preserveVisibleContent: false,
                        preservePageStructure: false,
                    }),
                );
                const before = port.getInteractionEpoch();

                defineDimension(fixture.container, 'scrollHeight', 1_800);
                fixture.container.scrollTop = 1_000;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

                expect(port.getInteractionEpoch()).toBe(before + 1);
            } finally {
                fixture.app.unmount();
            }
        });

        it('reads a drag to the end of a replacement viewport as reader input', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                fixture.container.scrollTop = 3_500;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

                const replacement = document.createElement('div');
                defineDimension(replacement, 'clientHeight', 800);
                defineDimension(replacement, 'clientWidth', 800);
                defineDimension(replacement, 'scrollHeight', 1_800);
                fixture.viewerContainer.value = replacement;
                const before = port.getInteractionEpoch();
                replacement.scrollTop = 1_000;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);

                expect(port.getInteractionEpoch()).toBe(before + 1);
            } finally {
                fixture.app.unmount();
            }
        });

        it('lets a pinch at the zoom limit take the view from a navigation, counted once', async () => {
            const fixture = await createStreamFixture();
            try {
                const port = fixture.viewport.viewportWritePort;
                const setZoom = vi.fn();
                const {handleViewerWheel} = usePdfViewerWheelZoom({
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

        it('counts a scrollbar drag that no wheel packet announced', async () => {
            const fixture = await createStreamFixture();
            try {
                const before = readStream(fixture);

                fixture.container.scrollTop = 450;
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                await nextTick();

                const after = readStream(fixture);
                expect(after.epoch).toBe(before.epoch + 1);
                expect(after.signal).toBe(after.epoch);
                expect(after.demandRevision).toBeGreaterThan(before.demandRevision);
                expect(fixture.viewport.currentPage.value).toBeGreaterThan(1);
            } finally {
                fixture.app.unmount();
            }
        });

        it('treats keyboard paging as a command, not reader input', async () => {
            const fixture = await createStreamFixture();
            try {
                const before = readStream(fixture);

                // PageDown reaches the viewer as a page navigation.
                fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(30));
                await vi.waitFor(() => {
                    expect(fixture.viewport.currentPage.value).toBe(30);
                });
                // The browser echoes the navigation's own write.
                fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
                await nextTick();

                expect(fixture.container.scrollTop).toBeGreaterThan(0);
                expect(readStream(fixture).epoch).toBe(before.epoch);
                expect(fixture.viewport.currentPage.value).toBe(30);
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

    it('projects a visible final page into a document that lost it', async () => {
        const fixture = createViewportFixture({pageCount: 2});
        try {
            fixture.viewport.visibleRange.value = {
                start: 1,
                end: 2,
            };
            fixture.documentSession.numPages.value = 1;

            expect(fixture.viewport.getProtectedVisibleRange()).toEqual({
                start: 1,
                end: 1,
            });
            expect(fixture.viewport.demand.value.visibleRange).toEqual({
                start: 1,
                end: 1,
            });
        } finally {
            await fixture.dispose();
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
        const fixture = createViewportFixture({pageCount: 0});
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
            {flush: 'post'},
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

    it('does not hydrate a large reload metric prefix before restoring a distant page', async () => {
        const fixture = createViewportFixture({
            continuousScroll: false,
            pageCount: 20_001,
            zoomMode: 'custom',
        });
        const reloadPlan = {
            isReload: true,
            isSelectiveReload: false,
            pagesToInvalidate: null,
            preserveVisibleContent: false,
            preservePageStructure: false,
        };
        try {
            setCurrentPage(fixture.viewport, 20_001);
            await fixture.documentSession.emit(transition('loading', reloadPlan));
            const ready = fixture.documentSession.emit(transition('ready', reloadPlan));

            await vi.waitFor(() => expect(fixture.documentSession.loadedPageMetrics.has(20_001)).toBe(true));

            let rasterId = 0;
            await vi.waitFor(() => {
                const mandatory = fixture.viewport.demand.value.mandatoryRaster;
                expect(mandatory).not.toBeNull();
                rasterId = mandatory!.id;
            });
            fixture.viewport.settleMandatoryRaster(rasterId, true);
            await vi.waitFor(() => {
                const mandatory = fixture.viewport.demand.value.mandatoryRaster;
                expect(mandatory?.id).toBeGreaterThan(rasterId);
                rasterId = mandatory!.id;
            });
            fixture.viewport.settleMandatoryRaster(rasterId, true);
            await ready;
            expect([...fixture.documentSession.loadedPageMetrics]).toEqual([20_001]);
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 10}, () => ({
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

    it('names the placed PDF page when the shared opening surface becomes ready', async () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin({
            documentId: 'ready-reprojection.pdf',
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
        expect(surface.requestNavigation(6)).toBe(6);
        const fixture = createViewportFixture({
            chassisAuthority: createChassisAuthority(surface),
            pageCount: 10,
        });
        try {
            expect(fixture.viewport.scale.seedOpeningFitScale(845 / 612)).toBe(true);
            await nextTick();
            // The PDF viewer settles on page 6 while the shared surface still
            // holds its unplaced opening ticket. A user scroll is held back in
            // that state, so seed the viewer's page directly.
            fixture.viewport.singlePageScroll.viewportAuthority.observeUserScroll({
                affinity: 'start',
                page: 6,
                pageXFraction: 0,
                pageYFraction: 0,
                viewportXFraction: 0,
                viewportYFraction: 0,
            });
            await nextTick();
            expect(surface.viewportSession.value.observedPage).toBeNull();
            const renderFence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 1,
                pageNumber: 6,
            });
            expect(renderFence).not.toBeNull();
            expect(surface.commitCanvas(renderFence!)).toBe(true);
            expect(
                surface.commitViewport({
                    generation,
                    documentRevision: 'revision-1',
                    viewportIntentId: renderFence!.viewportIntentId,
                    documentGeometryRevision: 1,
                    interactionEpoch: 0,
                    pageNumber: 6,
                    left: 0,
                    top: 0,
                }),
            ).toBe(true);
            expect(surface.viewportSession.value.lifecycle).toBe('opening');

            expect(surface.markReady(renderFence!)).toBe(true);

            // The placement commit already named the page the viewport settled on.
            expect(surface.viewportSession.value.observedPage ?? surface.viewportSession.value.committedPage).toBe(6);
            expect(fixture.viewport.scale.effectiveScale.value).toBeCloseTo(845 / 612);
            expect(
                surface.reportNavigation(surface.navigationTicket.value!, {
                    kind: 'arrived',
                    page: 6,
                }),
            ).toBe(true);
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
            fixture.documentSession.pageMetrics.value = Array.from({length: 10}, () => ({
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

    it('keeps an opening restore in charge while its previous PDF intent retires', async () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin({
            documentId: 'save-as.pdf',
            documentRevision: 'revision-1',
        });
        surface.metadataReady(8);
        surface.commitGeometry(generation, {
            width: 600,
            height: 900,
            margin: 20,
        });
        const fixture = createViewportFixture({
            chassisAuthority: createChassisAuthority(surface),
            pageCount: 8,
            zoomMode: 'custom',
        });
        const metrics = Promise.withResolvers<boolean>();
        try {
            fixture.container.scrollTop = 1_170;
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
            surface.navigate(
                createPageNavigationRequest(2, 'restore', {
                    page: 2,
                    pageXFraction: 0.5,
                    pageYFraction: 0.7,
                    viewportXFraction: 0.5,
                    viewportYFraction: 0.5,
                    affinity: 'center',
                }),
            );
            await vi.waitFor(() => expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true));
            const renderFence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 6,
                pageNumber: 2,
            });
            fixture.documentSession.loadToken.value = 2;
            expect(surface.commitCanvas(renderFence!)).toBe(true);
            await nextTick();

            expect(fixture.container.scrollTop).toBe(1_170);
            expect(surface.snapshot.value.committedViewport).toBeNull();
            expect(surface.navigationTicket.value?.request.source).toBe('restore');
        } finally {
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            metrics.resolve(true);
            await fixture.dispose();
        }
    });

    it('preserves destination navigation while the matching opening canvas waits for it', async () => {
        const surface = createDocumentOpenSurfaceSession();
        const generation = surface.begin({
            documentId: 'navigation-owned-open.pdf',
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
            pageCount: 10,
        });
        const metrics = Promise.withResolvers<boolean>();
        try {
            fixture.viewport.markPageMounted(requirePageNumber(2));
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(2))).toBe(surface.navigationTicket.value);
            await vi.waitFor(() => expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true));
            const navigation = surface.navigationTicket.value;
            expect(navigation?.request.target).toEqual({
                kind: 'page',
                page: 2,
            });
            const renderFence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 5,
                pageNumber: 2,
            });
            expect(renderFence).not.toBeNull();
            expect(surface.commitCanvas(renderFence!)).toBe(true);
            await nextTick();

            // The canvas does not settle the open while the navigation that
            // asked for page 2 is still on its way there.
            expect(surface.snapshot.value.committedViewport).toBeNull();
            expect(surface.navigationTicket.value).toBe(navigation);
            expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true);
        } finally {
            fixture.viewport.singlePageScroll.cancelProgrammaticNavigation('test-cleanup');
            metrics.resolve(true);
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
        function createOpeningFixture(
            surface: IDocumentOpenSurfaceSession,
            input: {
                isActive?: Ref<boolean>;
                pageMetricsGate?: Promise<boolean>;
            } = {},
        ) {
            const paintedPages = new Set<number>();
            const fixture = createViewportFixture({
                bufferPages: 0,
                chassisAuthority: createChassisAuthority(surface),
                isPageFreshlyRenderedForNavigation: (page) => paintedPages.has(page),
                pageCount: 10,
                ...input,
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

        it.each([1, 6])('places a cold open at page %i once and does not place it again once ready', async (page) => {
            const opening = beginOpening(`cold-open-${String(page)}.pdf`, page);
            const view = createOpeningFixture(opening.surface);
            try {
                await paintOpening(view, opening, page);
                const placedTop = view.fixture.container.scrollTop;
                await expect(opening.openingTicket.finished).resolves.toMatchObject({
                    kind: 'arrived',
                    page,
                });

                // Layout and metric publication after the open settled.
                view.fixture.documentSession.pageMetricsVersion.value += 1;
                await yieldToBrowser();
                await yieldToBrowser();

                expect(opening.placedPages()).toEqual([page]);
                expect(opening.surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: page,
                });
                expect(view.fixture.viewport.currentPage.value).toBe(page);
                expect(view.fixture.container.scrollTop).toBe(placedTop);
            } finally {
                await view.fixture.dispose();
            }
        });

        it('leaves a settled opening where the reader then moves it', async () => {
            const opening = beginOpening('reader-after-open.pdf');
            const view = createOpeningFixture(opening.surface);
            try {
                await paintOpening(view, opening, 1);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({kind: 'arrived'});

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

        it('places only the newer navigation that replaced an unplaced opening', async () => {
            const opening = beginOpening('navigated-during-open.pdf');
            const view = createOpeningFixture(opening.surface);
            try {
                await vi.waitFor(() => expect(view.fixture.viewport.demand.value.mandatoryRaster).not.toBeNull());
                const navigation = view.fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(4));
                expect(navigation).toBe(opening.surface.navigationTicket.value);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({kind: 'superseded'});

                await paintOpening(view, opening, 4);
                await expect((navigation as IDocumentNavigationTicket).finished).resolves.toMatchObject({
                    kind: 'arrived',
                    page: 4,
                });
                await yieldToBrowser();

                // The navigation reports its one place again when its raster
                // settles; the view is put on page 4 once and never on page 1.
                expect(opening.placedPages().every((page) => page === 4)).toBe(true);
                expect(opening.placedPositions()).toEqual([`4@${String(view.fixture.container.scrollTop)}`]);
                expect(opening.surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: 4,
                });
                expect(view.fixture.viewport.currentPage.value).toBe(4);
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
                await expect((search as IDocumentNavigationTicket).finished).resolves.toMatchObject({kind: 'superseded'});
                metrics.resolve(true);
                const restore = opening.surface.navigationTicket.value;
                expect(restore?.request).toMatchObject({
                    source: 'restore',
                    target: {page: 3},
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

        it('restores the requested page when a withdrawn search was no longer running', async () => {
            const opening = beginOpening('withdrawn-idle-search.pdf');
            const view = createOpeningFixture(opening.surface);
            const metrics = Promise.withResolvers<boolean>();
            try {
                await vi.waitFor(() => expect(view.fixture.viewport.demand.value.mandatoryRaster).not.toBeNull());
                view.fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
                const search = view.fixture.viewport.singlePageScroll.revealSearchNavigationTarget(3);
                const authority = view.fixture.viewport.singlePageScroll.viewportAuthority;
                await vi.waitFor(() => expect(authority.activeIntent.value?.kind).toBe('search'));
                // Its attempt ends first; the ticket waits for its next attempt.
                authority.suspend();
                expect(authority.activeIntent.value).toBeNull();
                expect(opening.surface.navigationTicket.value).toBe(search);

                view.fixture.viewport.singlePageScroll.endSearchNavigation();
                metrics.resolve(true);
                await yieldToBrowser();

                expect(opening.surface.navigationTicket.value?.request).toMatchObject({
                    source: 'restore',
                    target: {page: 3},
                });
                await paintOpening(view, opening, 3);
                expect(opening.surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: 3,
                });
            } finally {
                metrics.resolve(true);
                await view.fixture.dispose();
            }
        });

        it('does not restore again after a restore fails', async () => {
            const opening = beginOpening('failed-restore.pdf');
            const view = createOpeningFixture(opening.surface);
            const metrics = Promise.withResolvers<boolean>();
            try {
                await vi.waitFor(() => expect(view.fixture.viewport.demand.value.mandatoryRaster).not.toBeNull());
                view.fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
                view.fixture.viewport.singlePageScroll.revealSearchNavigationTarget(3);
                await vi.waitFor(() =>
                    expect(view.fixture.viewport.singlePageScroll.viewportAuthority.activeIntent.value?.kind).toBe('search'),
                );
                view.fixture.documentSession.ensurePageMetricsInRange.mockRejectedValue(new Error('metrics unreadable'));
                view.fixture.viewport.singlePageScroll.endSearchNavigation();
                metrics.resolve(true);

                await vi.waitFor(() => expect(opening.surface.viewportSession.value.lifecycle).toBe('failed'));
                const readsAfterFailure = view.fixture.documentSession.ensurePageMetricsInRange.mock.calls.length;
                await yieldToBrowser();
                await yieldToBrowser();

                expect(opening.surface.navigationTicket.value).toBeNull();
                expect(view.fixture.documentSession.ensurePageMetricsInRange.mock.calls.length).toBe(readsAfterFailure);
                expect(opening.placedPages()).toEqual([]);
            } finally {
                metrics.resolve(true);
                await view.fixture.dispose();
            }
        });

        it('restores the requested page when open, search, and withdrawal happen before the post flush', async () => {
            const surface = createDocumentOpenSurfaceSession();
            const view = createOpeningFixture(surface);
            try {
                expect(surface.navigationTicket.value).toBeNull();
                const generation = surface.begin(
                    {
                        documentId: 'same-tick-withdraw.pdf',
                        documentRevision: 'revision-1',
                    },
                    null,
                    1,
                );
                surface.metadataReady(10);
                expect(
                    surface.commitGeometry(generation, {
                        width: 600,
                        height: 900,
                        margin: 20,
                    }),
                ).toBe(true);
                const search = surface.navigate(createPageNavigationRequest(3, 'search'));
                expect(search).not.toBeNull();
                expect(
                    surface.reportNavigation(search!, {
                        kind: 'abandoned',
                        by: 'command',
                    }),
                ).toBe(true);
                expect(surface.navigationTicket.value).toBeNull();

                await yieldToBrowser();

                expect(surface.navigationTicket.value?.request).toMatchObject({
                    source: 'restore',
                    target: {page: 3},
                });
                const opening = {
                    surface,
                    generation,
                    openingTicket: surface.navigationTicket.value!,
                    placedPages: () => [] as number[],
                    placedPositions: () => [] as string[],
                };
                await paintOpening(view, opening, 3);
                expect(surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: 3,
                });
            } finally {
                await view.fixture.dispose();
            }
        });

        it('restores the requested page when the viewport mounts after an unplaced search was withdrawn', async () => {
            const opening = beginOpening('mounted-after-withdraw.pdf', 1);
            const search = opening.surface.navigate(createPageNavigationRequest(3, 'search'));
            expect(search).not.toBeNull();
            expect(
                opening.surface.reportNavigation(search!, {
                    kind: 'abandoned',
                    by: 'command',
                }),
            ).toBe(true);
            expect(opening.surface.navigationTicket.value).toBeNull();

            const view = createOpeningFixture(opening.surface);
            try {
                await yieldToBrowser();

                expect(opening.surface.navigationTicket.value?.request).toMatchObject({
                    source: 'restore',
                    target: {page: 3},
                });
                await paintOpening(view, opening, 3);
                expect(opening.surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: 3,
                });
            } finally {
                await view.fixture.dispose();
            }
        });

        it('restores the requested page when an earlier opening ticket committed another page before search withdrew', async () => {
            const opening = beginOpening('stale-opening-placement.pdf', 1);
            const view = createOpeningFixture(opening.surface);
            const metrics = Promise.withResolvers<boolean>();
            try {
                let rasterId = 0;
                await vi.waitFor(() => {
                    const raster = view.fixture.viewport.demand.value.mandatoryRaster;
                    expect(raster?.range.start).toBeLessThanOrEqual(1);
                    expect(raster?.range.end).toBeGreaterThanOrEqual(1);
                    rasterId = raster!.id;
                });
                commitOpeningCanvas(opening.surface, opening.generation, 1);
                view.paintedPages.add(1);
                view.fixture.viewport.settleMandatoryRaster(rasterId, true);
                await vi.waitFor(() => expect(opening.surface.snapshot.value.committedViewport?.pageNumber).toBe(1));
                expect(opening.surface.viewportSession.value.lifecycle).toBe('opening');

                view.fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
                const search = view.fixture.viewport.singlePageScroll.revealSearchNavigationTarget(3);
                expect(search).toBe(opening.surface.navigationTicket.value);
                await vi.waitFor(() =>
                    expect(view.fixture.viewport.singlePageScroll.viewportAuthority.activeIntent.value?.kind).toBe('search'),
                );

                view.fixture.viewport.singlePageScroll.endSearchNavigation();
                metrics.resolve(true);
                await yieldToBrowser();

                expect(opening.surface.navigationTicket.value?.request).toMatchObject({
                    source: 'restore',
                    target: {page: 3},
                });
                await paintOpening(view, opening, 3);
                expect(opening.surface.viewportSession.value).toMatchObject({
                    lifecycle: 'ready',
                    committedPage: 3,
                });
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
                await expect(opening.openingTicket.finished).resolves.toEqual({kind: 'document-ended'});
                await yieldToBrowser();

                expect(opening.placedPages()).toEqual([]);
                expect(opening.surface.viewportSession.value.lifecycle).toBe('empty');
                expect(view.fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            } finally {
                await view.fixture.dispose();
            }
        });

        it('ends an opening cleanly when its view closes before the surface does', async () => {
            const opening = beginOpening('view-closed-during-open.pdf', 6);
            const view = createOpeningFixture(opening.surface);
            try {
                await vi.waitFor(() => expect(view.fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true));
            } finally {
                await view.fixture.dispose();
            }
            opening.surface.reset();
            await expect(opening.openingTicket.finished).resolves.toEqual({kind: 'document-ended'});
            await yieldToBrowser();

            expect(opening.placedPages()).toEqual([]);
        });

        it('places an opening restored in an inactive tab once, and not again when the tab returns', async () => {
            const isActive = ref(false);
            const opening = beginOpening('inactive-tab.pdf', 6);
            const view = createOpeningFixture(opening.surface, {isActive});
            try {
                await paintOpening(view, opening, 6);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({
                    kind: 'arrived',
                    page: 6,
                });
                const placedTop = view.fixture.container.scrollTop;

                isActive.value = true;
                await yieldToBrowser();
                await yieldToBrowser();

                expect(opening.placedPages()).toEqual([6]);
                expect(view.fixture.container.scrollTop).toBe(placedTop);
                expect(view.fixture.viewport.currentPage.value).toBe(6);
            } finally {
                await view.fixture.dispose();
            }
        });

        it('places an opening once when its page metrics hydrate after its intent began', async () => {
            const opening = beginOpening('late-metrics.pdf', 6);
            const metrics = Promise.withResolvers<boolean>();
            const view = createOpeningFixture(opening.surface, {pageMetricsGate: metrics.promise});
            try {
                await vi.waitFor(() => expect(view.fixture.documentSession.ensurePageMetricsInRange).toHaveBeenCalled());
                await yieldToBrowser();
                // The opening waits on its page's metrics: no raster, no placement.
                expect(view.fixture.viewport.demand.value.mandatoryRaster).toBeNull();
                expect(opening.surface.snapshot.value.committedViewport).toBeNull();

                metrics.resolve(true);
                await paintOpening(view, opening, 6);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({
                    kind: 'arrived',
                    page: 6,
                });

                expect(opening.placedPages()).toEqual([6]);
                expect(view.fixture.viewport.currentPage.value).toBe(6);
            } finally {
                metrics.resolve(true);
                await view.fixture.dispose();
            }
        });
        it('refines a placed navigation through a zoom while its raster is pending', async () => {
            const opening = beginOpening('relayout-during-navigation.pdf');
            const view = createOpeningFixture(opening.surface);
            try {
                await paintOpening(view, opening, 1);
                await expect(opening.openingTicket.finished).resolves.toMatchObject({kind: 'arrived'});
                const {viewport} = view.fixture;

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

    it.each([false, true])('closes with pending navigation after metadata clears (continuous: %s)', async (continuousScroll) => {
        const fixture = createViewportFixture({
            pageCount: 100,
            continuousScroll,
        });
        const metrics = Promise.withResolvers<boolean>();
        try {
            setCurrentPage(fixture.viewport, 38);
            fixture.viewport.markPageMounted(requirePageNumber(38));
            fixture.documentSession.ensurePageMetricsInRange.mockReturnValueOnce(metrics.promise);
            expect(fixture.viewport.singlePageScroll.scrollToPage(requirePageNumber(39))).toBe(true);
            await vi.waitFor(() => expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(true));

            fixture.documentSession.numPages.value = 0;
            fixture.documentSession.pageMetrics.value = [];
            fixture.documentSession.pdfDocument.value = null;
            await fixture.documentSession.emit(
                transition('invalidated', {
                    isReload: false,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                }),
            );

            expect(fixture.viewport.singlePageScroll.isProgrammaticNavigationActive.value).toBe(false);
            expect(fixture.viewport.demand.value.operational).toBe(false);
        } finally {
            metrics.resolve(true);
            fixture.app.unmount();
        }
    });

    it('holds the last picture when a page operation rewrites the open document', async () => {
        const fixture = createViewportFixture({pageCount: 10});
        try {
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await fixture.documentSession.emit({
                ...transition('invalidated', {
                    isReload: true,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                }),
                isSameDocumentRewrite: true,
            });

            expect(fixture.documentSession.nextReloadPreservesVisibleContent).toBe(true);
        } finally {
            fixture.app.unmount();
        }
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
            const fixture = createViewportFixture({pageCount: 20});
            prepare?.(fixture.documentSession);
            const stop = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                {flush: 'post'},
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
            const {fixture, outcome, read, placedWrites} = await reloadWithAdmission(false);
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

        it('places the reading point once at the custom zoom the reload began with', async () => {
            const fixture = createViewportFixture({
                pageCount: 20,
                zoom: ref(1.5),
                zoomMode: 'custom',
            });
            const stop = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                {flush: 'post'},
            );
            try {
                const firstPage = appendPageBox(fixture.container, 1, {
                    height: 900,
                    top: 0,
                });
                fixture.container.scrollTop = 4_000;
                const read = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
                const admission = fixture.viewport.admitReload((page) => page);
                await fixture.documentSession.emit(transition('invalidated', reloadPlan));
                await fixture.documentSession.emit(transition('loading', reloadPlan));
                // The owner's zoom moved while the document reloaded.
                fixture.zoom.value = 1;
                await nextTick();
                const writesBeforeReady = fixture.viewportWrites.writes.length;

                await fixture.documentSession.emit(transition('ready', reloadPlan));

                expect(await admission.finished).toBe('placed');
                expect(fixture.zoom.value).toBe(1.5);
                // The relayout the restored zoom asked for yields to the reload's one placement.
                expect(fixture.viewportWrites.writes.slice(writesBeforeReady).map((write) => write.reason)).toEqual(['document-restore']);
                expect(firstPage.style.width).toBe('900px');
                expect(firstPage.style.height).toBe('1350px');
                expect(fixture.viewport.currentPage.value).toBe(read.page);
                expect(fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()).toMatchObject({
                    page: read.page,
                    pageYFraction: expect.closeTo(read.pageYFraction, 2),
                });
            } finally {
                stop();
                await fixture.dispose();
            }
        });

        it('places an in-place page rotation reload and rasters the page it placed', async () => {
            const fixture = createViewportFixture({pageCount: 20});
            const mandatoryRanges: Array<{
                start: number;
                end: number;
            }> = [];
            const stop = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        mandatoryRanges.push({...demand.mandatoryRaster.range});
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                {flush: 'post'},
            );
            try {
                fixture.container.scrollTop = 4_000;
                const read = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
                const rotationPlan = {
                    isReload: true,
                    isSelectiveReload: true,
                    pagesToInvalidate: [read.page],
                    preserveVisibleContent: true,
                    preservePageStructure: true,
                };
                const admission = fixture.viewport.admitReload((page) => page);
                await fixture.documentSession.emit(transition('invalidated', rotationPlan));
                await fixture.documentSession.emit(transition('loading', rotationPlan));
                const writesBeforeReady = fixture.viewportWrites.writes.length;
                const rangesBeforeReady = mandatoryRanges.length;

                await fixture.documentSession.emit(transition('ready', rotationPlan));

                expect(await admission.finished).toBe('placed');
                expect(fixture.viewportWrites.writes.slice(writesBeforeReady).map((write) => write.reason)).toEqual(['document-restore']);
                expect(fixture.viewport.currentPage.value).toBe(read.page);
                expect(mandatoryRanges[rangesBeforeReady]).toEqual({
                    start: read.page,
                    end: read.page,
                });
                expect(fixture.viewport.visibleRange.value.start).toBeLessThanOrEqual(read.page);
                expect(fixture.viewport.visibleRange.value.end).toBeGreaterThanOrEqual(read.page);
            } finally {
                stop();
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
                    offsetTop: {value: 0},
                    offsetLeft: {value: 0},
                    offsetWidth: {value: 600},
                    offsetHeight: {value: 900},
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
                {flush: 'post'},
            );
            const stopRaster = watch(
                fixture.viewport.demand,
                (demand) => {
                    if (demand.mandatoryRaster) {
                        fixture.viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
                    }
                },
                {flush: 'post'},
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
            const {fixture, outcome, read, placedWrites} = await reloadWithAdmission(true);
            try {
                expect(outcome).toBe('superseded');
                expect(placedWrites).toHaveLength(0);
                expect(fixture.viewport.currentPage.value).not.toBe(read.page + 1);
                expect(fixture.viewport.viewportWork.activeWorkKind.value).toBeNull();
            } finally {
                await fixture.dispose();
            }
        });

        it('resolves a withdrawn admission at once and does not map the next reload', async () => {
            const fixture = createViewportFixture({pageCount: 20});
            try {
                fixture.container.scrollTop = 4_000;
                const read = fixture.viewport.singlePageScroll.captureCurrentSemanticAnchor()!;
                const admission = fixture.viewport.admitReload((page) => page + 1);
                admission.withdraw();
                await expect(admission.finished).resolves.toBe('withdrawn');
                await fixture.documentSession.emit(transition('invalidated', reloadPlan));
                await fixture.documentSession.emit(transition('loading', reloadPlan));
                expect(fixture.viewport.singlePageScroll.renderTargetPage.value).toBe(read.page);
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
                {flush: 'post'},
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

        it.each([false, true])(
            'settles a retargeted opening ticket as superseded once the reader moved (input after issue: %s)',
            async (readerMoves) => {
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
                    {flush: 'post'},
                );
                const arrival = Promise.withResolvers<TDocumentNavigationOutcome>();
                try {
                    fixture.container.scrollTop = 4_000;
                    const admission = fixture.viewport.admitReload((page) => page + 1);
                    await fixture.documentSession.emit(transition('invalidated', reloadPlan));
                    surface.begin(
                        {
                            documentId: 'reloaded.pdf',
                            documentRevision: 'revision-2',
                        },
                        null,
                        3,
                    );
                    const navigate = vi
                        .spyOn(surface, 'navigate')
                        .mockReturnValue(cast<IDocumentNavigationTicket>({finished: arrival.promise}));
                    await fixture.documentSession.emit(transition('loading', reloadPlan));
                    expect(navigate).toHaveBeenCalledOnce();
                    if (readerMoves) {
                        fixture.viewportWrites.port.observeUserInteraction();
                    }
                    await fixture.documentSession.emit(transition('ready', reloadPlan));
                    arrival.resolve({
                        kind: 'arrived',
                        page: 4,
                    });
                    await expect(admission.finished).resolves.toBe(readerMoves ? 'superseded' : 'placed');
                } finally {
                    stop();
                    await fixture.dispose();
                }
            },
        );

        it('maps a view that did not stage the pending page mutation through the admitted map', async () => {
            const {fixture, outcome, read} = await reloadWithAdmission(false, (documentSession) => {
                // Another linked view staged the swap; this one did not, so its carry keeps the page.
                documentSession.pendingPageMutationRevisionSwap = cast({
                    revision: 'revision-2',
                    invalidatedPages: [1],
                    preservePageMetrics: false,
                    pageIdentityDelta: {
                        previousPageCount: 20,
                        pages: [],
                    },
                });
            });
            try {
                expect(outcome).toBe('placed');
                expect(fixture.documentSession.carryAnchorThroughPageMutation).not.toHaveBeenCalled();
                expect(fixture.viewport.currentPage.value).toBe(read.page + 1);
            } finally {
                await fixture.dispose();
            }
        });

        it('settles an admission that is still waiting when the view closes', async () => {
            const fixture = createViewportFixture({pageCount: 20});
            const admission = fixture.viewport.admitReload((page) => page);
            await fixture.dispose();
            await expect(admission.finished).resolves.toBe('superseded');
        });
    });

    it('does not hold the last picture when a different document replaces it', async () => {
        const fixture = createViewportFixture({pageCount: 10});
        try {
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await fixture.documentSession.emit(
                transition('invalidated', {
                    isReload: true,
                    isSelectiveReload: false,
                    pagesToInvalidate: null,
                    preserveVisibleContent: false,
                    preservePageStructure: false,
                }),
            );

            expect(fixture.documentSession.nextReloadPreservesVisibleContent).toBe(false);
        } finally {
            fixture.app.unmount();
        }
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
        const state = {settled: false};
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
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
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

    it("settles at once for a hidden view, whose box is not the reader's", async () => {
        const fixture = createViewportFixture();
        try {
            await nextTick();
            await fixture.viewport.whenLayoutPlaced();
            fixture.isActive.value = false;
            await nextTick();
            const writes = fixture.viewportWrites.writes.length;
            resize(fixture, 0, 0);

            await fixture.viewport.whenLayoutPlaced();

            expect(fixture.viewportWrites.writes).toHaveLength(writes);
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

    it('skips identical visibleRange publication and batches markPageMounted with initial geometry delivery per frame', async () => {
        const geometry = installGeometryObservers();
        const fixture = createViewportFixture({
            bufferPages: 0,
            continuousScroll: true,
            pageCount: 20,
            zoomMode: 'custom',
        });
        try {
            let visibleRangeWrites = 0;
            const stopVisible = watch(
                fixture.viewport.visibleRange,
                () => {
                    visibleRangeWrites += 1;
                },
                {flush: 'sync'},
            );
            fixture.viewport.visibleRange.value = {
                start: 2,
                end: 4,
            };
            expect(visibleRangeWrites).toBe(1);
            fixture.viewport.visibleRange.value = {
                start: 2,
                end: 4,
            };
            expect(visibleRangeWrites).toBe(1);
            stopVisible();
            await nextTick();

            const demandRevisions: number[] = [];
            const stopDemand = watch(
                fixture.viewport.demand,
                (demand) => {
                    demandRevisions.push(demand.revision);
                },
                {flush: 'sync'},
            );
            const mountedElements: HTMLElement[] = [];
            for (let page = 1; page <= 8; page += 1) {
                mountedElements.push(
                    appendPageBox(fixture.container, page, {
                        height: 300,
                        top: (page - 1) * 310,
                    }),
                );
                fixture.viewport.markPageMounted(requirePageNumber(page));
            }
            // No synchronous per-page demand churn while mounting in the same frame.
            expect(demandRevisions).toHaveLength(0);

            await new Promise((resolve) => window.requestAnimationFrame(resolve));
            expect(demandRevisions).toHaveLength(1);
            expect(fixture.viewport.demand.value.mountedPages).toEqual(expect.arrayContaining([1, 2, 3]));

            // Initial ResizeObserver delivery with identical geometry does not double-publish.
            geometry.deliver(mountedElements[0]!);
            expect(demandRevisions).toHaveLength(1);

            // A subsequent mount batch whose initial ResizeObserver fires before the rAF coalesces to one publish.
            const page9 = appendPageBox(fixture.container, 9, {
                height: 300,
                top: 8 * 310,
            });
            fixture.viewport.markPageMounted(requirePageNumber(9));
            geometry.deliver(page9);
            await new Promise((resolve) => window.requestAnimationFrame(resolve));
            expect(demandRevisions).toHaveLength(2);
            stopDemand();
        } finally {
            fixture.app.unmount();
            geometry.restore();
        }
    });

    it('stretches shown rasters across a sustained >180ms zoom gesture, preserves in-flight first paint, protects promoted buffer pages, and guards stale stretch passes', async () => {
        vi.useFakeTimers();
        const frames: FrameRequestCallback[] = [];
        const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
            frames.push(cb);
            return frames.length;
        });
        const flushFrames = () => {
            while (frames.length > 0) {
                const pending = frames.splice(0, frames.length);
                for (const cb of pending) {
                    cb(performance.now());
                }
            }
        };
        const renderedPages: Array<{page: number; scale: number; cancelled: boolean}> = [];
        let holdPage1: ReturnType<typeof Promise.withResolvers<void>> | null = null;
        let holdPage3: ReturnType<typeof Promise.withResolvers<void>> | null = null;
        let holdPage4: ReturnType<typeof Promise.withResolvers<void>> | null = null;
        const createStubPage = (pageNumber: number) =>
            cast<IPdfPage>({
                pageNumber,
                rotate: 0,
                view: [0, 0, 600, 800],
                getAnnotations: vi.fn(async () => []),
                getTextContent: vi.fn(async () => ({items: [], styles: {}})),
                getViewport: ({scale = 1}: {scale?: number}) => ({
                    width: 600 * scale,
                    height: 800 * scale,
                    rotation: 0,
                    scale,
                    userUnit: 1,
                    rawDims: {pageWidth: 600, pageHeight: 800},
                }),
                render: ({viewport}: {viewport: {scale: number}}) => {
                    const entry = {page: pageNumber, scale: viewport.scale, cancelled: false};
                    renderedPages.push(entry);
                    return {
                        cancel() {
                            entry.cancelled = true;
                        },
                        promise: (async () => {
                            if (pageNumber === 1 && holdPage1) {
                                await holdPage1.promise;
                            }
                            if (pageNumber === 3 && holdPage3) {
                                await holdPage3.promise;
                            }
                            if (pageNumber === 4 && holdPage4) {
                                await holdPage4.promise;
                            }
                            if (entry.cancelled) {
                                const err = new Error('cancelled');
                                err.name = 'RenderingCancelledException';
                                throw err;
                            }
                        })(),
                    };
                },
            });
        const pages = new Map<number, IPdfPage>([
            [1, createStubPage(1)],
            [2, createStubPage(2)],
            [3, createStubPage(3)],
            [4, createStubPage(4)],
        ]);
        // Tight surface budget: fits ~2.5 pages at scale 1 so an unprotected buffer page entering view
        // would be evicted when a missing visible page reserves memory.
        const pageBytes = 600 * 800 * 4;
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: null},
            maxConcurrency: 2,
            leasePage: async (pageNumber) => ({
                page: pages.get(pageNumber)!,
                release() {},
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(Math.floor(pageBytes * 2.5)),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            pageCount: 4,
            bufferPages: 1,
            continuousScroll: true,
            rasterScheduler: scheduler,
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        for (const page of [1, 2, 3, 4]) {
            appendRasterTarget(fixture.container, page);
            fixture.viewport.markPageMounted(requirePageNumber(page));
        }
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        fixture.viewport.visibleRange.value = {start: 1, end: 1};
        flushFrames();
        try {
            // Paint page 1 (visible) and page 2 (buffer: viewport-nearby).
            await fixture.rendering!.renderVisiblePages({start: 1, end: 1});
            await vi.waitFor(() => {
                expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
                expect(fixture.rendering!.isPagePainted(requirePageNumber(2))).toBe(true);
            });
            expect(scheduler.snapshot().residentPages.find((entry) => entry.pageNumber === 2)?.lane).toBe('viewport-nearby');
            expect(fixture.rendering!.isPagePainted(requirePageNumber(3))).toBe(false);
            const initialRenders = renderedPages.length;

            // Sustained >180ms zoom gesture including a 170ms gap (within shared 180ms wheel grace).
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 1.15;
            });
            flushFrames();
            await vi.advanceTimersByTimeAsync(170);
            expect(fixture.viewport.isZoomGestureActive.value).toBe(true);

            // Zoom out / expose buffered page 2 + blank page 3 while gesture is active and metrics are hydrating:
            // buffered page 2 must be promoted to visible priority SYNCHRONOUSLY before metrics resolve!
            const page3Metrics = Promise.withResolvers<boolean>();
            let page3MetricsEntered = false;
            fixture.documentSession.ensurePageMetricsInRange.mockImplementationOnce(async () => {
                page3MetricsEntered = true;
                return page3Metrics.promise;
            });
            holdPage3 = Promise.withResolvers<void>();
            defineDimension(fixture.container, 'clientHeight', 2500);
            fixture.viewport.visibleRange.value = {start: 1, end: 3};
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 1.3;
            });
            flushFrames();
            expect(scheduler.snapshot().residentPages.find((entry) => entry.pageNumber === 2)?.lane).toBe('viewport-visible');
            await vi.waitFor(() => {
                expect(page3MetricsEntered).toBe(true);
            });
            page3Metrics.resolve(false);
            await vi.waitFor(() => {
                expect(renderedPages.slice(initialRenders).some((entry) => entry.page === 3)).toBe(true);
            });
            // Buffered page 2 remained painted and NOT evicted by tight budget when page 3 reserved.
            expect(fixture.rendering!.isPagePainted(requirePageNumber(2))).toBe(true);
            expect(scheduler.snapshot().residentPages.find((entry) => entry.pageNumber === 2)?.lane).toBe('viewport-visible');

            // Further zoom packets change scale beyond tolerance while page 3's first paint is still in-flight:
            // page 3's first paint must NOT be cancelled and restarted mid-gesture!
            for (const nextZoom of [1.45, 1.6, 1.75]) {
                await vi.advanceTimersByTimeAsync(40);
                fixture.viewport.markZoomGestureActivity(() => {
                    fixture.zoom.value = nextZoom;
                });
                flushFrames();
                await Promise.resolve();
            }
            const page3DuringGesture = renderedPages.slice(initialRenders).filter((entry) => entry.page === 3);
            expect(page3DuringGesture).toHaveLength(1);
            expect(page3DuringGesture[0]!.cancelled).toBe(false);
            // Page 1 and page 2 were stretched without replacement renders during the gesture.
            expect(renderedPages.slice(initialRenders).filter((entry) => entry.page === 1 || entry.page === 2)).toHaveLength(0);

            // Let page 3's first paint commit while gesture is still active: page 3 becomes painted (stretched).
            holdPage3.resolve();
            holdPage3 = null;
            await vi.waitFor(() => {
                expect(fixture.rendering!.isPagePainted(requirePageNumber(3))).toBe(true);
            });

            // Expose blank page 4 at the final gesture scale (1.9) and settle while page 4 is still in-flight:
            // repairing stretched sibling pages must NOT drop page 4's scale-current in-flight first paint!
            holdPage4 = Promise.withResolvers<void>();
            defineDimension(fixture.container, 'clientHeight', 3400);
            fixture.viewport.visibleRange.value = {start: 1, end: 4};
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 1.9;
            });
            flushFrames();
            await vi.waitFor(() => {
                expect(renderedPages.slice(initialRenders).some((entry) => entry.page === 4)).toBe(true);
            });
            // Settle after 180ms quiet while page 4 is still in-flight at 1.9.
            await vi.advanceTimersByTimeAsync(190);
            expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            flushFrames();
            await vi.waitFor(() => {
                expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            });
            // Page 4's scale-current first paint was NOT cancelled by sibling repair!
            const page4Renders = renderedPages.slice(initialRenders).filter((entry) => entry.page === 4);
            expect(page4Renders).toHaveLength(1);
            expect(page4Renders[0]!.cancelled).toBe(false);
            holdPage4.resolve();
            holdPage4 = null;
            await vi.waitFor(() => {
                expect(fixture.rendering!.isPageVisualReady(requirePageNumber(4))).toBe(true);
            });
            // Page 1 reconciled once at the final settled scale (1.9).
            const postGesturePage1Renders = renderedPages.slice(initialRenders).filter((entry) => entry.page === 1);
            expect(postGesturePage1Renders).toHaveLength(1);
            expect(postGesturePage1Renders[0]!.scale).toBeCloseTo(1.9, 2);

            // Stale stretch pass awaiting metrics must NOT overwrite settled demand after gesture ends.
            const slowStretchMetrics = Promise.withResolvers<boolean>();
            let stretchMetricsEntered = false;
            fixture.documentSession.ensurePageMetricsInRange.mockImplementationOnce(async () => {
                stretchMetricsEntered = true;
                return slowStretchMetrics.promise;
            });
            fixture.rendering!.releaseUnmountedPage(requirePageNumber(4));
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 2.05;
            });
            flushFrames();
            // Wait until the stretch pass is actually suspended on ensurePageMetricsInRange.
            await vi.waitFor(() => {
                expect(stretchMetricsEntered).toBe(true);
            });
            // Sub-deadzone/clamped markZoomGestureActivity() must NOT suppress a synchronous non-gesture zoom write.
            // Hold the settled 2.5 render on page 1 so a stale stretch pass overwriting scheduler demand would cancel it.
            holdPage1 = Promise.withResolvers<void>();
            fixture.viewport.markZoomGestureActivity();
            fixture.zoom.value = 2.5;
            expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            flushFrames();
            await vi.waitFor(() => {
                expect(renderedPages.some((entry) => entry.page === 1 && Math.abs(entry.scale - 2.5) < 0.01)).toBe(true);
            });
            const settledPage1Entry = renderedPages.filter((entry) => entry.page === 1 && Math.abs(entry.scale - 2.5) < 0.01).at(-1)!;
            slowStretchMetrics.resolve(false);
            await vi.advanceTimersByTimeAsync(20);
            expect(settledPage1Entry.cancelled).toBe(false);
            holdPage1.resolve();
            holdPage1 = null;
            await vi.waitFor(() => {
                expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            });
            const finalPage1Render = renderedPages.filter((entry) => entry.page === 1).at(-1);
            expect(finalPage1Render?.scale).toBeCloseTo(2.5, 2);

            // Ordinary settled pass awaiting metrics when a new zoom gesture starts must NOT overwrite stretch demand.
            const slowOrdinaryMetrics = Promise.withResolvers<boolean>();
            let ordinaryMetricsEntered = false;
            fixture.documentSession.ensurePageMetricsInRange.mockImplementationOnce(async () => {
                ordinaryMetricsEntered = true;
                return slowOrdinaryMetrics.promise;
            });
            fixture.zoom.value = 2.75;
            flushFrames();
            await vi.waitFor(() => {
                expect(ordinaryMetricsEntered).toBe(true);
            });
            const rendersBeforeGestureOverride = renderedPages.length;
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 2.9;
            });
            expect(fixture.viewport.isZoomGestureActive.value).toBe(true);
            slowOrdinaryMetrics.resolve(false);
            await Promise.resolve();
            await Promise.resolve();
            expect(renderedPages.slice(rendersBeforeGestureOverride)).toHaveLength(0);
            fixture.viewport.endZoomGesture();
        } finally {
            holdPage1?.resolve();
            holdPage3?.resolve();
            holdPage4?.resolve();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            rafSpy.mockRestore();
            vi.useRealTimers();
        }
    });

    it('keeps a pending canvas-only-buffer first paint across stretch and settle while a stale sibling repairs', async () => {
        vi.useFakeTimers();
        const frames: FrameRequestCallback[] = [];
        const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
            frames.push(cb);
            return frames.length;
        });
        const flushFrames = () => {
            while (frames.length > 0) {
                const pending = frames.splice(0, frames.length);
                for (const cb of pending) {
                    cb(performance.now());
                }
            }
        };
        const renderedPages: Array<{page: number; scale: number; cancelled: boolean}> = [];
        let holdPage5: ReturnType<typeof Promise.withResolvers<void>> | null = null;
        const createStubPage = (pageNumber: number) =>
            cast<IPdfPage>({
                pageNumber,
                rotate: 0,
                view: [0, 0, 600, 800],
                getAnnotations: vi.fn(async () => []),
                getTextContent: vi.fn(async () => ({items: [], styles: {}})),
                getViewport: ({scale = 1}: {scale?: number}) => ({
                    width: 600 * scale,
                    height: 800 * scale,
                    rotation: 0,
                    scale,
                    userUnit: 1,
                    rawDims: {pageWidth: 600, pageHeight: 800},
                }),
                render: ({viewport}: {viewport: {scale: number}}) => {
                    const entry = {page: pageNumber, scale: viewport.scale, cancelled: false};
                    renderedPages.push(entry);
                    return {
                        cancel() {
                            entry.cancelled = true;
                        },
                        promise: (async () => {
                            if (pageNumber === 5 && holdPage5) {
                                await holdPage5.promise;
                            }
                            if (entry.cancelled) {
                                const err = new Error('cancelled');
                                err.name = 'RenderingCancelledException';
                                throw err;
                            }
                        })(),
                    };
                },
            });
        const pages = new Map<number, IPdfPage>([
            [1, createStubPage(1)],
            [2, createStubPage(2)],
            [3, createStubPage(3)],
            [4, createStubPage(4)],
            [5, createStubPage(5)],
        ]);
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: null},
            maxConcurrency: 2,
            leasePage: async (pageNumber) => ({
                page: pages.get(pageNumber)!,
                release() {},
            }),
            surfaceBudget: createWorkspaceSurfaceBudgetController(64 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            pageCount: 5,
            bufferPages: 1,
            continuousScroll: true,
            rasterScheduler: scheduler,
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        for (const page of [1, 2, 3, 4, 5]) {
            appendRasterTarget(fixture.container, page);
            fixture.viewport.markPageMounted(requirePageNumber(page));
        }
        fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
        fixture.viewport.visibleRange.value = {start: 1, end: 1};
        flushFrames();
        try {
            // Paint page 1 at scale 1.0.
            await fixture.rendering!.renderVisiblePages({start: 1, end: 1});
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);

            // Move to visibleRange [3..4] at scale 1.5 (buffer = [2, 5]) so page 1 stays painted at stale scale 1.0,
            // while page 5 starts an in-flight canvas-only-buffer first paint at scale 1.5.
            holdPage5 = Promise.withResolvers<void>();
            setCurrentPage(fixture.viewport, 3);
            fixture.zoom.value = 1.5;
            await nextTick();
            defineDimension(fixture.container, 'scrollTop', 1840);
            defineDimension(fixture.container, 'clientHeight', 1600);
            fixture.viewport.visibleRange.value = {start: 3, end: 4};
            flushFrames();
            await vi.waitFor(() => {
                flushFrames();
                expect(fixture.rendering!.isPageVisualReady(requirePageNumber(3))).toBe(true);
                expect(fixture.rendering!.isPageVisualReady(requirePageNumber(4))).toBe(true);
            });
            await vi.waitFor(() => {
                flushFrames();
                expect(renderedPages.some((entry) => entry.page === 5 && entry.scale === 1.5)).toBe(true);
            });
            const bufferPage5Entry = renderedPages.filter((entry) => entry.page === 5 && entry.scale === 1.5).at(-1)!;
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
            expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(false);

            // Bring stale-scale page 1 (1.0) and pending buffer page 5 (1.5) into view during a stretch gesture,
            // move away to 1.7 and back to 1.5, then settle while page 5 is still pending.
            defineDimension(fixture.container, 'scrollTop', 0);
            defineDimension(fixture.container, 'clientHeight', 4600);
            fixture.viewport.visibleRange.value = {start: 1, end: 5};
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 1.7;
            });
            flushFrames();
            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = 1.5;
            });
            flushFrames();
            await vi.advanceTimersByTimeAsync(190);
            expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            flushFrames();
            await vi.waitFor(() => {
                flushFrames();
                expect(fixture.rendering!.isPageVisualReady(requirePageNumber(1))).toBe(true);
            });
            // Sibling page 1 repaired to 1.5 without cancelling page 5's scale-current buffer first paint!
            expect(bufferPage5Entry.cancelled).toBe(false);
            holdPage5.resolve();
            holdPage5 = null;
            await vi.waitFor(() => {
                expect(fixture.rendering!.isPagePainted(requirePageNumber(5))).toBe(true);
            });
        } finally {
            holdPage5?.resolve();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            rafSpy.mockRestore();
            vi.useRealTimers();
        }
    });

    it('defers automatic Fit Width snap until a live wheel zoom gesture settles', async () => {
        vi.useFakeTimers();
        const fixture = createViewportFixture({
            bufferPages: 0,
            continuousScroll: true,
            pageCount: 2,
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            fixture.viewport.scale.computeFitWidthScale(fixture.container, {page: 1});
            const fitWidthScale = fixture.viewport.scale.fitWidthScale.value;
            expect(fitWidthScale).toBeGreaterThan(0);

            fixture.viewport.markZoomGestureActivity(() => {
                fixture.zoom.value = fitWidthScale;
            });
            await nextTick();
            // Still in live gesture: must not snap zoomMode to fit-width mid-pinch.
            expect(fixture.viewport.isZoomGestureActive.value).toBe(true);
            expect(fixture.zoomMode.value).toBe('custom');

            await vi.advanceTimersByTimeAsync(190);
            await nextTick();
            expect(fixture.viewport.isZoomGestureActive.value).toBe(false);
            expect(fixture.zoomMode.value).toBe('fit-width');
        } finally {
            await fixture.dispose();
            fixture.container.remove();
            vi.useRealTimers();
        }
    });

    it('publishes demand when viewRotation or pageMetricsVersion changes on a custom-zoom single-page document', async () => {
        const viewRotation = ref<0 | 90 | 180 | 270>(0);
        const fixture = createViewportFixture({
            bufferPages: 0,
            continuousScroll: true,
            pageCount: 1,
            viewRotation,
            zoom: ref(2.62),
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            appendPageBox(fixture.container, 1, {height: 800, top: 0});
            fixture.viewport.markPageMounted(requirePageNumber(1));
            await new Promise((resolve) => window.requestAnimationFrame(resolve));
            const settledRevision = fixture.viewport.demand.value.revision;

            // Rotating in custom zoom mode keeps effectiveScale (2.62) and visibleRange ({1,1}) identical;
            // demand must still advance so the renderer repaints page 1 at the new rotation.
            viewRotation.value = 270;
            expect(fixture.viewport.demand.value.revision).toBeGreaterThan(settledRevision);
            const afterRotationRevision = fixture.viewport.demand.value.revision;

            fixture.documentSession.pageMetricsVersion.value += 1;
            expect(fixture.viewport.demand.value.revision).toBeGreaterThan(afterRotationRevision);
        } finally {
            await fixture.dispose();
            fixture.container.remove();
        }
    });

    it('short-circuits redundant equal-demand publishes without advancing demand revision', async () => {
        const fixture = createViewportFixture({
            bufferPages: 1,
            continuousScroll: true,
            pageCount: 5,
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            appendPageBox(fixture.container, 1, {height: 800, top: 0});
            fixture.viewport.markPageMounted(requirePageNumber(1));
            await new Promise((resolve) => window.requestAnimationFrame(resolve));
            const settledRevision = fixture.viewport.demand.value.revision;

            // Unmounting an unmounted page leaves demand identical and does not churn revision.
            fixture.viewport.markPageUnmounted(requirePageNumber(5));
            expect(fixture.viewport.demand.value.revision).toBe(settledRevision);
        } finally {
            await fixture.dispose();
            fixture.container.remove();
        }
    });

    it('advances scrollClipRevision on same-page hand-tool pans and updates residency direction on vertical pan', async () => {
        const fixture = createViewportFixture({
            bufferPages: 2,
            continuousScroll: true,
            pageCount: 10,
            viewportWritePort: createDocumentViewportWritePort(),
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            defineDimension(fixture.container, 'scrollWidth', 2_400);
            defineDimension(fixture.container, 'scrollHeight', 10_000);
            for (let page = 1; page <= 10; page += 1) {
                appendPageBox(fixture.container, page, {height: 900, top: (page - 1) * 920});
                fixture.viewport.markPageMounted(requirePageNumber(page));
            }
            await new Promise((resolve) => window.requestAnimationFrame(resolve));

            // Scroll downward inside page 5 ([3_680, 4_580]) so preferredDirection becomes +1.
            fixture.container.scrollTop = 3_760;
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            await nextTick();
            const demandRevisionBeforePan = fixture.viewport.demand.value.revision;
            const clipRevisionBeforePan = fixture.viewport.scrollClipRevision.value;

            // Same-page horizontal hand-tool pan leaves whole-page demand unchanged
            // while advancing scrollClipRevision so detail rasters can reconcile.
            fixture.viewport.viewportWritePort.apply(fixture.container, {
                intent: fixture.viewport.viewportWritePort.beginIntent('pan-drag:1'),
                reason: 'user-pan-drag',
                left: 350,
                top: fixture.container.scrollTop,
            });
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.demand.value.revision).toBe(demandRevisionBeforePan);
            expect(fixture.viewport.scrollClipRevision.value).toBeGreaterThan(clipRevisionBeforePan);

            // Vertical upward hand-tool pan *within the same page* (still page 5)
            // flips preferredDirection to -1 and republishes residency demand so
            // tight-budget nearbyPages prioritizes the page above (4) over below (6).
            fixture.viewport.viewportWritePort.apply(fixture.container, {
                intent: fixture.viewport.viewportWritePort.beginIntent('pan-drag:2'),
                reason: 'user-pan-drag',
                left: fixture.container.scrollLeft,
                top: 3_700,
            });
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            await nextTick();
            expect(fixture.viewport.demand.value.visibleRange).toEqual({start: 5, end: 5});
            expect(fixture.viewport.demand.value.nearbyPages[0]).toBe(4);
        } finally {
            await fixture.dispose();
            fixture.container.remove();
        }
    });

    it('reconciles detail rasters after a same-page hand-tool pan beyond the detail margin and invalidates painted state on release', async () => {
        const geometry = installGeometryObservers();
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 1_000 * scale,
                height: 1_000 * scale,
                userUnit: 1,
                rawDims: {
                    pageWidth: 1_000,
                    pageHeight: 1_000,
                },
            }),
            render: () => ({
                promise: Promise.resolve(),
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
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(Object.create(null));
        const fixture = createViewportFixture({
            pageCount: 1,
            bufferPages: 0,
            rasterScheduler: scheduler,
            viewportWritePort: createDocumentViewportWritePort(),
            zoomMode: 'custom',
        });
        document.body.append(fixture.container);
        try {
            fixture.zoom.value = 10;
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            defineDimension(fixture.container, 'scrollWidth', 10_000);
            defineDimension(fixture.container, 'scrollHeight', 10_000);
            vi.spyOn(fixture.container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 800, 800));

            const pageBox = appendPageBox(fixture.container, 1, {height: 10_000, top: 0});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            const detailHost = document.createElement('div');
            detailHost.className = 'page_canvas__detail-layer';
            pageCanvas.append(canvasHost, detailHost);
            pageBox.append(pageCanvas);
            let rowVerticalShift = 0;
            const pageRect = () =>
                new DOMRect(-fixture.container.scrollLeft, -fixture.container.scrollTop - rowVerticalShift, 10_000, 10_000);
            vi.spyOn(pageBox, 'getBoundingClientRect').mockImplementation(pageRect);
            vi.spyOn(pageCanvas, 'getBoundingClientRect').mockImplementation(pageRect);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            const pageOnePainted = computed(() => fixture.rendering!.isPagePainted(requirePageNumber(1)));
            await expect.poll(() => pageOnePainted.value, {timeout: 2_000}).toBe(true);
            await expect.poll(() => detailHost.querySelector('canvas'), {timeout: 2_000}).not.toBeNull();
            const initialDetailCanvas = detailHost.querySelector<HTMLCanvasElement>('canvas')!;
            const initialLeftStyle = initialDetailCanvas.style.left;
            const demandRevisionBeforePan = fixture.viewport.demand.value.revision;

            // Pan across the same page well past the detail canvas margin using the hand tool.
            fixture.viewport.viewportWritePort.apply(fixture.container, {
                intent: fixture.viewport.viewportWritePort.beginIntent('pan-drag:detail'),
                reason: 'user-pan-drag',
                left: 6_000,
                top: 0,
            });
            fixture.viewport.handleTrustedScroll({isTrusted: true} as Event);
            expect(fixture.viewport.demand.value.revision).toBe(demandRevisionBeforePan);
            await expect
                .poll(
                    () => {
                        const left = detailHost.querySelector<HTMLCanvasElement>('canvas')?.style.left;
                        return Boolean(left) && left !== initialLeftStyle;
                    },
                    {timeout: 2_000},
                )
                .toBe(true);

            // A same-range mounted-row geometry shift (without scroll or viewport resize)
            // also advances scrollClipRevision so pixels exposed outside the detail tile repaint.
            const topStyleBeforeShift = detailHost.querySelector<HTMLCanvasElement>('canvas')!.style.top;
            const demandRevisionBeforeShift = fixture.viewport.demand.value.revision;
            rowVerticalShift = 5_000;
            geometry.deliver(pageBox);
            expect(fixture.viewport.demand.value.revision).toBe(demandRevisionBeforeShift);
            await expect
                .poll(
                    () => {
                        const top = detailHost.querySelector<HTMLCanvasElement>('canvas')?.style.top;
                        return Boolean(top) && top !== topStyleBeforeShift;
                    },
                    {timeout: 2_000},
                )
                .toBe(true);

            // A scrollbar-only clientHeight change also advances scrollClipRevision so
            // newly exposed pixels reconcile detail coverage even if offsets and range hold steady.
            defineDimension(fixture.container, 'offsetWidth', 816);
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            geometry.deliver(fixture.container);
            const clipRevisionBeforeResize = fixture.viewport.scrollClipRevision.value;
            const demandRevisionBeforeResize = fixture.viewport.demand.value.revision;
            defineDimension(fixture.container, 'clientHeight', 784);
            geometry.deliver(fixture.container);
            expect(fixture.viewport.demand.value.revision).toBe(demandRevisionBeforeResize);
            expect(fixture.viewport.scrollClipRevision.value).toBeGreaterThan(clipRevisionBeforeResize);

            // Releasing an unmounted page reactively invalidates per-page readers.
            fixture.rendering!.releaseUnmountedPage(requirePageNumber(1));
            expect(pageOnePainted.value).toBe(false);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('skips summarizeViewerStateForLog when navigation diagnostic logging is inactive', async () => {
        const summarize = vi.fn(() => ({scrollTop: 0}));
        const currentPage = ref(1);
        const visibleRange = ref({start: 1, end: 1});
        const scope = effectScope();
        try {
            scope.run(() =>
                usePdfViewerNavigationDiagnostics({
                    currentPage,
                    visibleRange,
                    isLoading: ref(false),
                    continuousScroll: computed(() => true),
                    fitMode: computed(() => 'width'),
                    viewMode: computed(() => 'single'),
                    zoom: computed(() => 1),
                    navigationAnchorWindow: computed(() => null),
                    virtualizedContinuousMode: computed(() => false),
                    virtualWindowStart: computed(() => 1),
                    virtualWindowEnd: computed(() => 5),
                    searchNavigationTargetPage: ref(null),
                    searchNavigationState: ref('idle'),
                    getRasterSchedulerSnapshot: () => null,
                    summarizeViewerStateForLog: summarize,
                }),
            );
            currentPage.value = 2;
            visibleRange.value = {start: 2, end: 3};
            await nextTick();
            expect(summarize).not.toHaveBeenCalled();
        } finally {
            scope.stop();
        }
    });

    it('hides a page immediately on visible contextlost, waits for contextrestored, and repaints onto a fresh canvas', async () => {
        const geometry = installGeometryObservers();
        const lostByCanvas = new WeakMap<HTMLCanvasElement, boolean>();
        let gpuContextLost = false;
        let probeCanvas: HTMLCanvasElement | null = null;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 400, pageHeight: 600},
            }),
            render: () => ({promise: Promise.resolve(), cancel() {}}),
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (this: HTMLCanvasElement) {
            if (gpuContextLost && !probeCanvas && !this.isConnected) {
                probeCanvas = this;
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
            const pageBox = appendPageBox(fixture.container, 1, {height: 600, top: 0, width: 400});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), {timeout: 2_000}).toBe(true);
            const firstCanvas = canvasHost.querySelector<HTMLCanvasElement>('canvas')!;
            expect(firstCanvas).toBeTruthy();

            // Simulate process-wide GPU context loss while visible: old canvas clears immediately (showing skeleton)
            // and a 1x1 probe waits for contextrestored before repainting.
            gpuContextLost = true;
            lostByCanvas.set(firstCanvas, true);
            firstCanvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(false);
            await expect.poll(() => probeCanvas !== null, {timeout: 2_000}).toBe(true);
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
                    {timeout: 2_000},
                )
                .toBe(true);
            expect(probeCanvas!.width).toBe(0);
            expect(probeCanvas!.height).toBe(0);

            // Returning from a short hide with the old canvas still natively lost (and no contextrestored)
            // immediately replaces it with a fresh canvas instead of waiting indefinitely.
            const secondCanvas = canvasHost.querySelector<HTMLCanvasElement>('canvas')!;
            Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => 'hidden'});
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
                    {timeout: 2_000},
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

    it('rejects an in-flight render that loses context before commit and recovers cleanly', async () => {
        const geometry = installGeometryObservers();
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 400, pageHeight: 600},
            }),
            render: ({canvas}: {canvas: HTMLCanvasElement}) => {
                renderCalls += 1;
                if (renderCalls === 1) {
                    canvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
                    canvas.dispatchEvent(new Event('contextrestored'));
                }
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
            isContextLost: () => false,
        } as unknown as CanvasRenderingContext2D);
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
            const pageBox = appendPageBox(fixture.container, 1, {height: 600, top: 0, width: 400});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), {timeout: 2_000}).toBe(true);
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

    it('seamlessly revalidates shown canvases after prolonged backgrounding without re-rendering on brief visibility toggles', async () => {
        const geometry = installGeometryObservers();
        let nowMs = 100_000;
        const nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => nowMs);
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 400, pageHeight: 600},
            }),
            render: () => {
                renderCalls += 1;
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
            isContextLost: () => false,
        } as unknown as CanvasRenderingContext2D);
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
            const pageBox = appendPageBox(fixture.container, 1, {height: 600, top: 0, width: 400});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), {timeout: 2_000}).toBe(true);
            const initialCanvas = canvasHost.querySelector<HTMLCanvasElement>('canvas')!;
            expect(renderCalls).toBe(1);

            // A brief <5 s tab hide does not needlessly re-render healthy canvases.
            Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => 'hidden'});
            document.dispatchEvent(new Event('visibilitychange'));
            nowMs += 1_000;
            Reflect.deleteProperty(document, 'visibilityState');
            document.dispatchEvent(new Event('visibilitychange'));
            await yieldToBrowser();
            expect(renderCalls).toBe(1);
            expect(canvasHost.querySelector('canvas')).toBe(initialCanvas);

            // A prolonged >=5 s background hide keeps the old canvas on screen while repainting a fresh one.
            Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => 'hidden'});
            document.dispatchEvent(new Event('visibilitychange'));
            nowMs += 6_000;
            Reflect.deleteProperty(document, 'visibilityState');
            document.dispatchEvent(new Event('visibilitychange'));
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(true);
            await expect
                .poll(
                    () => {
                        const current = canvasHost.querySelector<HTMLCanvasElement>('canvas');
                        return current !== null && current !== initialCanvas && fixture.rendering!.isPageVisualReady(requirePageNumber(1));
                    },
                    {timeout: 2_000},
                )
                .toBe(true);
            expect(renderCalls).toBe(2);
        } finally {
            Reflect.deleteProperty(document, 'visibilityState');
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            nowSpy.mockRestore();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('invalidates a PDF thumbnail lease when its canvas loses context, deferring while hidden', async () => {
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getViewport: ({scale}: {scale: number}) => ({
                width: 200 * scale,
                height: 300 * scale,
                userUnit: 1,
            }),
            render: () => ({promise: Promise.resolve(), cancel() {}}),
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(64 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
            isContextLost: () => false,
        } as unknown as CanvasRenderingContext2D);
        const controller = new AbortController();
        let lease: Awaited<ReturnType<typeof renderPdfDocumentThumbnail>> | null = null;
        try {
            lease = await renderPdfDocumentThumbnail({
                scheduler,
                sourceId: 'thumb-context-loss',
                request: {
                    pageNumber: 1,
                    widthPx: 120,
                    priority: 'visible',
                    signal: controller.signal,
                },
                surfaceBudget: createWorkspaceSurfaceBudgetController(64 * 1024 * 1024),
                rotation: 0,
                hiddenAnnotationIds: new Set(),
            });
            const onInvalidated = vi.fn();
            lease.onInvalidated?.(onInvalidated);
            const canvas = lease.surface as HTMLCanvasElement;

            Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => 'hidden'});
            canvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
            canvas.dispatchEvent(new Event('contextrestored'));
            expect(onInvalidated).not.toHaveBeenCalled();

            Reflect.deleteProperty(document, 'visibilityState');
            document.dispatchEvent(new Event('visibilitychange'));
            expect(onInvalidated).toHaveBeenCalledOnce();
        } finally {
            lease?.release();
            Reflect.deleteProperty(document, 'visibilityState');
            controller.abort();
            await scheduler.dispose();
            context.mockRestore();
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
            getViewport: ({scale}: {scale: number}) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 400, pageHeight: 600},
            }),
            render: ({canvas}: {canvas: HTMLCanvasElement}) => {
                renderCalls += 1;
                if (renderCalls === 1) {
                    firstCanvas = canvas;
                    lostByCanvas.set(canvas, true);
                    canvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
                }
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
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
            const pageBox = appendPageBox(fixture.container, 1, {height: 600, top: 0, width: 400});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => renderCalls, {timeout: 2_000}).toBe(1);
            await yieldToBrowser();
            expect(fixture.rendering!.isPagePainted(requirePageNumber(1))).toBe(false);
            expect(firstCanvas).toBeTruthy();

            // Restoring the lost context after discard must wake the session and repaint the page.
            lostByCanvas.set(firstCanvas!, false);
            firstCanvas!.dispatchEvent(new Event('contextrestored'));
            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), {timeout: 2_000}).toBe(true);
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

    it('rejects and retries a page whose annotation appearance canvas lost and restored context before commit', async () => {
        const geometry = installGeometryObservers();
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 400 * scale,
                height: 600 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 400, pageHeight: 600},
            }),
            render: ({annotationCanvasMap}: {annotationCanvasMap?: Map<string, HTMLCanvasElement>}) => {
                renderCalls += 1;
                const appearanceCanvas = document.createElement('canvas');
                appearanceCanvas.width = 40;
                appearanceCanvas.height = 40;
                annotationCanvasMap?.set('annot-1', appearanceCanvas);
                if (renderCalls === 1) {
                    appearanceCanvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
                    appearanceCanvas.dispatchEvent(new Event('contextrestored'));
                }
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(256 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
            isContextLost: () => false,
        } as unknown as CanvasRenderingContext2D);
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
            const pageBox = appendPageBox(fixture.container, 1, {height: 600, top: 0, width: 400});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            pageCanvas.append(canvasHost);
            pageBox.append(pageCanvas);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => fixture.rendering!.isPagePainted(requirePageNumber(1)), {timeout: 2_000}).toBe(true);
            expect(renderCalls).toBe(2);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('retains thumbnail demand and retries when a thumbnail loses context during rendering while hidden', async () => {
        let renderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getViewport: ({scale}: {scale: number}) => ({
                width: 200 * scale,
                height: 300 * scale,
                userUnit: 1,
            }),
            render: ({canvas}: {canvas: HTMLCanvasElement}) => {
                renderCalls += 1;
                if (renderCalls === 1) {
                    canvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
                    canvas.dispatchEvent(new Event('contextrestored'));
                }
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const rasterScheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(64 * 1024 * 1024),
        });
        const surfaceBudget = createWorkspaceSurfaceBudgetController(64 * 1024 * 1024);
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
            isContextLost: () => false,
        } as unknown as CanvasRenderingContext2D);
        const committedSurfaces = new Map<number, HTMLCanvasElement | null>();
        const thumbnailScheduler = createDocumentThumbnailScheduler({
            maxConcurrency: 1,
            onStateChange(pageNumber, state) {
                committedSurfaces.set(pageNumber, (state?.surface as HTMLCanvasElement | undefined) ?? null);
            },
            prepareSurface: async () => undefined,
            render: (request) =>
                renderPdfDocumentThumbnail({
                    scheduler: rasterScheduler,
                    sourceId: 'thumb-in-flight-context-loss',
                    request,
                    surfaceBudget,
                    rotation: 0,
                    hiddenAnnotationIds: new Set(),
                }),
        });
        try {
            Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => 'hidden'});
            thumbnailScheduler.reconcile([
                {
                    distance: 0,
                    pageNumber: 1,
                    priority: 'visible',
                    rank: 0,
                    revision: 'rev-1',
                    widthPx: 120,
                },
            ]);
            await expect.poll(() => renderCalls, {timeout: 2_000}).toBe(1);
            const firstSurface = committedSurfaces.get(1);
            expect(firstSurface).toBeTruthy();

            Reflect.deleteProperty(document, 'visibilityState');
            document.dispatchEvent(new Event('visibilitychange'));
            await expect
                .poll(() => renderCalls === 2 && committedSurfaces.get(1) !== null && committedSurfaces.get(1) !== firstSurface, {
                    timeout: 2_000,
                })
                .toBe(true);
        } finally {
            Reflect.deleteProperty(document, 'visibilityState');
            thumbnailScheduler.dispose();
            await rasterScheduler.dispose();
            context.mockRestore();
        }
    });

    it('recovers a zoom-detail raster after in-flight context loss and swaps healthy details atomically on resume', async () => {
        const geometry = installGeometryObservers();
        let nowMs = 200_000;
        const nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => nowMs);
        const lostByCanvas = new WeakMap<HTMLCanvasElement, boolean>();
        let detailRenderCalls = 0;
        let lostDetailCanvas: HTMLCanvasElement | null = null;
        const heldDetail: {resolve: (() => void) | null} = {resolve: null};
        let holdNextDetail = false;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 1_000 * scale,
                height: 1_000 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 1_000, pageHeight: 1_000},
            }),
            render: ({canvas, transform}: {canvas: HTMLCanvasElement; transform?: number[]}) => {
                const isDetail = Boolean(transform && (transform[4] !== 0 || transform[5] !== 0 || canvas.style.left !== ''));
                if (isDetail) {
                    detailRenderCalls += 1;
                    if (detailRenderCalls === 1) {
                        lostDetailCanvas = canvas;
                        lostByCanvas.set(canvas, true);
                        canvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
                        return {promise: Promise.resolve(), cancel() {}};
                    }
                    if (holdNextDetail) {
                        holdNextDetail = false;
                        return {
                            promise: new Promise<void>((resolve) => {
                                heldDetail.resolve = resolve;
                            }),
                            cancel() {},
                        };
                    }
                }
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(512 * 1024 * 1024),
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
            fixture.zoom.value = 10;
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            defineDimension(fixture.container, 'scrollWidth', 10_000);
            defineDimension(fixture.container, 'scrollHeight', 10_000);
            vi.spyOn(fixture.container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 800, 800));
            const pageBox = appendPageBox(fixture.container, 1, {height: 10_000, top: 0, width: 10_000});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            const detailHost = document.createElement('div');
            detailHost.className = 'page_canvas__detail-layer';
            pageCanvas.append(canvasHost, detailHost);
            pageBox.append(pageCanvas);
            const pageRect = () => new DOMRect(0, 0, 10_000, 10_000);
            vi.spyOn(pageBox, 'getBoundingClientRect').mockImplementation(pageRect);
            vi.spyOn(pageCanvas, 'getBoundingClientRect').mockImplementation(pageRect);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            // First detail render loses context in-flight and stays lost until restored.
            await expect.poll(() => detailRenderCalls, {timeout: 2_000}).toBe(1);
            await yieldToBrowser();
            expect(detailHost.querySelector('canvas')).toBeNull();
            expect(lostDetailCanvas).toBeTruthy();

            // Restoring the lost context must not stay refused; detail renders and mounts.
            lostByCanvas.set(lostDetailCanvas!, false);
            lostDetailCanvas!.dispatchEvent(new Event('contextrestored'));
            await expect.poll(() => detailHost.querySelector('canvas') !== null, {timeout: 2_000}).toBe(true);
            const healthyDetailCanvas = detailHost.querySelector<HTMLCanvasElement>('canvas')!;
            expect(detailRenderCalls).toBe(2);

            // Prolonged background resume keeps the healthy detail mounted while repainting a fresh detail, then swaps atomically.
            holdNextDetail = true;
            Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => 'hidden'});
            document.dispatchEvent(new Event('visibilitychange'));
            nowMs += 6_000;
            Reflect.deleteProperty(document, 'visibilityState');
            document.dispatchEvent(new Event('visibilitychange'));

            await expect.poll(() => detailRenderCalls, {timeout: 2_000}).toBe(3);
            expect(detailHost.querySelector('canvas')).toBe(healthyDetailCanvas);

            heldDetail.resolve?.();
            await expect
                .poll(
                    () => {
                        const current = detailHost.querySelector<HTMLCanvasElement>('canvas');
                        return current !== null && current !== healthyDetailCanvas;
                    },
                    {timeout: 2_000},
                )
                .toBe(true);

            // Losing native context on a mounted shown detail keeps the detached canvas at 1x1 while awaiting restore.
            const swappedDetailCanvas = detailHost.querySelector<HTMLCanvasElement>('canvas')!;
            lostByCanvas.set(swappedDetailCanvas, true);
            swappedDetailCanvas.dispatchEvent(new Event('contextlost', {cancelable: true}));
            expect(detailHost.querySelector('canvas')).toBeNull();
            expect(swappedDetailCanvas.width).toBe(1);
            expect(swappedDetailCanvas.height).toBe(1);

            lostByCanvas.set(swappedDetailCanvas, false);
            swappedDetailCanvas.dispatchEvent(new Event('contextrestored'));
            await expect
                .poll(
                    () => {
                        const current = detailHost.querySelector<HTMLCanvasElement>('canvas');
                        return current !== null && current !== swappedDetailCanvas;
                    },
                    {timeout: 2_000},
                )
                .toBe(true);
            expect(swappedDetailCanvas.width).toBe(0);
            expect(swappedDetailCanvas.height).toBe(0);
        } finally {
            Reflect.deleteProperty(document, 'visibilityState');
            heldDetail.resolve?.();
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            nowSpy.mockRestore();
            context.mockRestore();
            geometry.restore();
        }
    });

    it('recovers a zoom-detail raster when its 2D context is already lost at canvas acquisition', async () => {
        const geometry = installGeometryObservers();
        const lostByCanvas = new WeakMap<HTMLCanvasElement, boolean>();
        let canvasCreateCount = 0;
        let acquiredLostDetailCanvas: HTMLCanvasElement | null = null;
        let detailRenderCalls = 0;
        const page = cast<IPdfPage>({
            pageNumber: 1,
            rotate: 0,
            getAnnotations: async () => [],
            getViewport: ({scale}: {scale: number}) => ({
                width: 1_000 * scale,
                height: 1_000 * scale,
                userUnit: 1,
                rawDims: {pageWidth: 1_000, pageHeight: 1_000},
            }),
            render: ({canvas, transform}: {canvas: HTMLCanvasElement; transform?: number[]}) => {
                const isDetail = Boolean(transform && (transform[4] !== 0 || transform[5] !== 0 || canvas.style.left !== ''));
                if (isDetail) {
                    detailRenderCalls += 1;
                }
                return {promise: Promise.resolve(), cancel() {}};
            },
        });
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage: async () => ({page, release() {}}),
            surfaceBudget: createWorkspaceSurfaceBudgetController(512 * 1024 * 1024),
        });
        const context = vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (this: HTMLCanvasElement) {
            if (!lostByCanvas.has(this)) {
                canvasCreateCount += 1;
                // Canvas #1 is the base raster; canvas #2 is the first detail raster, already lost on acquisition.
                const isAlreadyLost = canvasCreateCount === 2;
                lostByCanvas.set(this, isAlreadyLost);
                if (isAlreadyLost) {
                    acquiredLostDetailCanvas = this;
                }
            }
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
            fixture.zoom.value = 10;
            defineDimension(fixture.container, 'clientWidth', 800);
            defineDimension(fixture.container, 'clientHeight', 800);
            defineDimension(fixture.container, 'scrollWidth', 10_000);
            defineDimension(fixture.container, 'scrollHeight', 10_000);
            vi.spyOn(fixture.container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 800, 800));
            const pageBox = appendPageBox(fixture.container, 1, {height: 10_000, top: 0, width: 10_000});
            const pageCanvas = document.createElement('div');
            pageCanvas.className = 'page_canvas';
            const canvasHost = document.createElement('div');
            canvasHost.className = 'page_canvas__render-layer';
            const detailHost = document.createElement('div');
            detailHost.className = 'page_canvas__detail-layer';
            pageCanvas.append(canvasHost, detailHost);
            pageBox.append(pageCanvas);
            const pageRect = () => new DOMRect(0, 0, 10_000, 10_000);
            vi.spyOn(pageBox, 'getBoundingClientRect').mockImplementation(pageRect);
            vi.spyOn(pageCanvas, 'getBoundingClientRect').mockImplementation(pageRect);
            fixture.documentSession.ensurePageMetricsInRange.mockResolvedValue(false);
            fixture.viewport.markPageMounted(requirePageNumber(1));

            await expect.poll(() => acquiredLostDetailCanvas !== null, {timeout: 2_000}).toBe(true);
            await yieldToBrowser();
            expect(detailRenderCalls).toBe(0);
            expect(detailHost.querySelector('canvas')).toBeNull();

            // Restoring the lost canvas context must wake the detail raster instead of leaving the key refused.
            lostByCanvas.set(acquiredLostDetailCanvas!, false);
            acquiredLostDetailCanvas!.dispatchEvent(new Event('contextrestored'));
            await expect.poll(() => detailHost.querySelector('canvas') !== null, {timeout: 2_000}).toBe(true);
            expect(detailRenderCalls).toBe(1);
        } finally {
            await fixture.dispose();
            await scheduler.dispose();
            fixture.container.remove();
            context.mockRestore();
            geometry.restore();
        }
    });
});
