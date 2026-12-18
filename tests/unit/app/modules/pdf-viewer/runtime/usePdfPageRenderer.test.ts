// @vitest-environment happy-dom

import { requirePageNumber } from '@contracts/pageNumbers';
import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, ref, render, type Ref } from 'vue';
import {
    createPdfPageResources,
    type IPdfPublicationReceipt,
    type IPdfRasterJob,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfPageResources';
import { cast } from '@tests/helpers/cast';
import type { TPdfViewRotation } from '@contracts/shared';
import type { IPdfLayerRenderResult, IUsePdfPageRendererOptions } from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import type { TPdfDocumentView } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import type { TPdfViewportSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfViewportSession';
import { pdfViewportScrollActivity } from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';
import { createPdfDocumentProxy } from '@tests/helpers/createPdfDocumentProxy';
import {
    ensurePdfPageIdentityScope,
    pdfViewerDomSelectors,
    registerPdfAnnotationLayerClearedListener,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';

const rendererFixture = vi.hoisted(() => ({
    canReuseTextLayer: vi.fn(() => false),
    renderTextLayer: vi.fn(),
    syncStructTreeAnnotationLinks: vi.fn(),
    wakeDeferredTextLayer: vi.fn(() => false),
    applyPageSearchHighlights: vi.fn(),
    cleanupTextLayerDom: vi.fn(),
    clearOcrDebug: vi.fn(),
    scheduleOcrDebugForPage: vi.fn(),
}));
const annotationLayerFixture = vi.hoisted(() => ({
    render: vi.fn(),
}));

vi.mock('@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer', () => ({
    usePdfTextLayerRenderer: () => rendererFixture,
}));
vi.mock('@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer', () => ({
    getParsedPageAnnotations: vi.fn(async () => []),
    isLinkAnnotation: (annotation: { annotationType: number }) => annotation.annotationType === 2,
    usePdfAnnotationLayerRenderer: () => ({
        renderAnnotationLayer: annotationLayerFixture.render,
    }),
}));
vi.mock('@app/modules/pdf-viewer/runtime/rendering/usePdfRendererSearchController', () => ({
    usePdfRendererSearchController: () => ({
        applySearchHighlights: vi.fn(),
        invalidatePendingRequests: vi.fn(),
    }),
}));

const toastAdd = vi.fn();
const toastRemove = vi.fn();
vi.stubGlobal('useToast', () => ({ add: toastAdd, remove: toastRemove }));
vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
afterAll(() => vi.unstubAllGlobals());

const { usePdfPageRenderer } = await import('@app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer');

function createDeferred() {
    let resolve!: () => void;
    const promise = new Promise<void>((promiseResolve) => {
        resolve = promiseResolve;
    });
    return {
        promise,
        resolve,
    };
}

type TPdfLeasedPage = Awaited<ReturnType<IUsePdfPageRendererOptions['document']['leasePage']>>['page'];

function createPage(): TPdfLeasedPage {
    const page = {
        rotate: 0,
        getViewport: () => ({
            width: 600,
            height: 800,
            userUnit: 1,
            rawDims: {
                pageWidth: 600,
                pageHeight: 800,
            },
        }),
    };
    // The PDF engine supplies the remaining page proxy methods outside this layer test.
    return Object.assign(Object.create(null), page);
}

function createDocumentFixture(page: TPdfLeasedPage, release: () => void): TPdfDocumentView {
    const fixture = {
        pdfDocument: computed(() => createPdfDocumentProxy()),
        numPages: ref(1),
        isLoading: ref(false),
        captureFence: () => ({
            loadToken: 1,
            documentVersion: 1,
            documentRevision: null,
            openSurfaceGeneration: 0,
        }),
        isCurrent: () => true,
        registerDisposable: vi.fn<(dispose: () => void | Promise<void>) => void>(),
        leasePage: vi.fn(async () => ({
            page,
            release,
        })),
    };
    // Rendering owns the page lease; this fixture omits unrelated session APIs.
    return Object.assign(Object.create(null), fixture);
}

function createViewportFixture(isZoomGestureActive = ref(false)): TPdfViewportSession {
    const fixture = {
        scale: { effectiveScale: ref(1) },
        currentPage: ref(1),
        isZoomGestureActive,
        handleLinkDestination: vi.fn(),
        singlePageScroll: {
            viewportAuthority: {
                phase: ref('idle'),
                activeIntent: ref(null),
            },
            scrollToPage: vi.fn(),
            revealSearchNavigationTarget: vi.fn(),
            endSearchNavigation: vi.fn(),
        },
    };
    // The page renderer reads only these viewport controls.
    return Object.assign(Object.create(null), fixture);
}

function createHarness(options: { isZoomGestureActive?: Ref<boolean>; currentSearchMatch?: Ref<{ pageIndex: number } | null> } = {}) {
    const root = document.createElement('div');
    const pageContainer = document.createElement('div');
    pageContainer.className = 'page_container';
    pageContainer.dataset.page = '1';
    const textLayer = document.createElement('div');
    textLayer.className = 'text-layer';
    const annotationLayer = document.createElement('div');
    annotationLayer.className = 'annotation-layer';
    const canvas = document.createElement('canvas');
    pageContainer.append(canvas, textLayer, annotationLayer);
    root.append(pageContainer);
    document.body.append(root);

    const page = createPage();
    const release = vi.fn();
    const documentSession = createDocumentFixture(page, release);
    const pageResources = createPdfPageResources();
    const onRenderedPageStateChanged = vi.fn();
    const onPageLayersCommitted = vi.fn(() => textLayer.textContent);
    const isZoomGestureActive = options.isZoomGestureActive ?? ref(false);
    const rendererOptions: IUsePdfPageRendererOptions = {
        container: ref(root),
        document: documentSession,
        viewport: createViewportFixture(isZoomGestureActive),
        pageResources,
        ...(options.currentSearchMatch ? { currentSearchMatch: cast(options.currentSearchMatch) } : {}),
        getCommittedRender: () => committedRender,
        onRenderedPageStateChanged,
        onPageLayersCommitted,
    };
    const renderer = usePdfPageRenderer(rendererOptions);
    const renderResult = {
        canvas,
        viewport: page.getViewport({ scale: 1 }),
        paintCompleted: true,
        scaleX: 1,
        scaleY: 1,
        rawDims: {
            pageWidth: 600,
            pageHeight: 800,
        },
        userUnit: 1,
        totalScaleFactor: 1,
    };
    let committedRender = renderResult;
    return {
        setCommittedRender: (value: typeof renderResult) => {
            committedRender = value;
        },
        annotationLayer,
        canvas,
        containerRef: rendererOptions.container,
        document: documentSession,
        isZoomGestureActive,
        onRenderedPageStateChanged,
        onPageLayersCommitted,
        pageContainer,
        pageResources,
        page,
        release,
        renderer,
        renderResult,
        root,
    };
}

beforeEach(() => {
    vi.clearAllMocks();
    annotationLayerFixture.render.mockResolvedValue(null);
});

const page1 = requirePageNumber(1);

function createJob(): IPdfRasterJob {
    return {
        requestId: 11,
        demand: cast<IPdfRasterJob['demand']>({ pageNumber: page1, renderKey: String(Math.random()) }),
        rasterIdentity: 'identity',
        rasterState: 'in-flight',
        renderOptions: {},
        targetOutputScale: 1,
        targetScale: 1,
        targetViewRotation: 0,
    };
}

function publication(
    harness: ReturnType<typeof createHarness>,
    layers: IPdfPublicationReceipt['layers'],
    render: IPdfLayerRenderResult = harness.renderResult,
): IPdfPublicationReceipt {
    return {
        render,
        quality: { requestedPixels: 1, grantedPixels: 1, pixelScaleFactor: 1, wasClamped: false, intent: 'settled' },
        container: harness.pageContainer,
        documentToken: 'document-a',
        version: 1,
        layers,
    };
}

/** Shows the harness raster on page 1 with canvas-only layers, as a buffered raster does. */
function showRaster(harness: ReturnType<typeof createHarness>) {
    const job = createJob();
    harness.pageResources.want(page1, job);
    harness.pageResources.beginRaster(page1, job, harness.pageContainer);
    harness.pageResources.publish(page1, job, publication(harness, 'canvas-only'));
    return job;
}

describe('usePdfPageRenderer layer hydration ownership', () => {
    it.each([false, true])(
        'keeps failed annotation interaction readable and out of automatic promotion (text-first=%s)',
        async (textFirst) => {
            annotationLayerFixture.render.mockRejectedValueOnce(new Error('annotation failure'));
            rendererFixture.renderTextLayer.mockResolvedValue(undefined);
            const harness = createHarness();
            try {
                showRaster(harness);
                await harness.renderer.renderCommittedPageLayers({
                    pageNumber: requirePageNumber(1),
                    container: harness.pageContainer,
                    renderResult: harness.renderResult,
                    renderOptions: { prioritizeTextLayer: textFirst },
                });
                expect(harness.canvas.isConnected).toBe(true);
                expect(harness.pageResources.get(page1).layers).toBe('failed');
                expect(harness.pageResources.get(page1).text?.dataset.pdfTextLayerReady).toBe('true');
                expect(harness.pageContainer.dataset.pageLayerReadiness).toBe('failed');
                expect(harness.renderer.resolveLayerPromotionDemand([1])).toBeNull();
                // A quality refinement can replace the raster while this failure
                // remains current. Retry belongs to the document, not that old canvas.
                const currentCanvas = document.createElement('canvas');
                harness.canvas.replaceWith(currentCanvas);
                harness.setCommittedRender({
                    ...harness.renderResult,
                    canvas: currentCanvas,
                });
                const retry = toastAdd.mock.calls[0]?.[0].actions.find((action: { label: string }) => action.label === 'common.retry');
                expect(retry).toBeDefined();
                retry.onClick();
                await vi.waitFor(() => expect(harness.pageResources.get(page1).layers).toBe('ready'));
                expect(currentCanvas.isConnected).toBe(true);
                expect(harness.pageResources.get(page1).layers).toBe('ready');
                expect(harness.pageContainer.dataset.pageLayerReadiness).toBe('ready');
            } finally {
                harness.root.remove();
            }
        },
    );

    it('tells a page whose raster failed for good, with a Retry that redraws it', async () => {
        const harness = createHarness();
        const isCurrent = vi.fn(() => true);
        harness.document.isCurrent = isCurrent;
        const retry = vi.fn(async () => undefined);
        try {
            harness.renderer.presentPageRenderFailure(requirePageNumber(1), new Error('canvas render failed'), retry);
            const cancelled = Object.assign(new Error('cancelled'), { name: 'RenderingCancelledException' });
            harness.renderer.presentPageRenderFailure(requirePageNumber(1), cancelled, retry);

            expect(toastAdd).toHaveBeenCalledOnce();
            const toast = toastAdd.mock.calls[0]?.[0];
            expect(toast.title).toBe('common.pdfPage:{"page":1}');
            const description = document.createElement('div');
            render(toast.description(), description);
            expect(description.textContent).toContain('common.pageRenderFailed');
            const retryAction = toast.actions.find((action: { label: string }) => action.label === 'common.retry');
            retryAction.onClick();
            await vi.waitFor(() => expect(retry).toHaveBeenCalledOnce());

            // Another document is open now: its pages are not this failure's to redraw.
            isCurrent.mockReturnValue(false);
            retryAction.onClick();
            await Promise.resolve();
            expect(retry).toHaveBeenCalledOnce();
        } finally {
            harness.root.remove();
        }
    });

    it('reuses one toast per page for repeated render failures and clears it on recovery or cleanup', async () => {
        const harness = createHarness();
        const retry = vi.fn(async () => undefined);
        try {
            harness.renderer.presentPageRenderFailure(requirePageNumber(1), new Error('first failure'), retry);
            harness.renderer.presentPageRenderFailure(requirePageNumber(1), new Error('second failure'), retry);

            expect(toastAdd).toHaveBeenCalledTimes(2);
            const firstToast = toastAdd.mock.calls[0]?.[0] as { id: string; 'onUpdate:open'?: (open: boolean) => void };
            const secondToast = toastAdd.mock.calls[1]?.[0] as { id: string; 'onUpdate:open'?: (open: boolean) => void };
            expect(secondToast.id).toBe(firstToast.id);

            // Clearing after a successful raster commit dismisses that page's toast.
            harness.renderer.clearPageRenderFailure(requirePageNumber(1));
            expect(toastRemove).toHaveBeenCalledWith(firstToast.id);

            // A failure after dismissal allocates a fresh toast id instead of colliding with the closing one.
            harness.renderer.presentPageRenderFailure(requirePageNumber(1), new Error('third failure'), retry);
            const thirdToast = toastAdd.mock.calls[2]?.[0] as { id: string };
            expect(thirdToast.id).not.toBe(firstToast.id);

            // Closing or switching documents clears any remaining page failure toasts.
            await harness.renderer.cleanupAllLayers();
            expect(toastRemove).toHaveBeenCalledWith(thirdToast.id);

            harness.renderer.presentPageRenderFailure(requirePageNumber(1), new Error('fourth failure'), retry);
            const fourthToast = toastAdd.mock.calls[3]?.[0] as { id: string };
            harness.renderer.dispose();
            expect(toastRemove).toHaveBeenCalledWith(fourthToast.id);
        } finally {
            harness.root.remove();
        }
    });

    it('does not redo readable text after annotation hydration is cancelled', async () => {
        const annotation = createDeferred();
        annotationLayerFixture.render.mockImplementationOnce(async () => {
            await annotation.promise;
            return null;
        });
        const cancellation = new AbortController();
        // Each text render replaces the layer's spans, so a redo would drop the selectable nodes.
        rendererFixture.renderTextLayer.mockImplementation(async (...args: unknown[]) => {
            const span = document.createElement('span');
            span.textContent = 'Readable selectable text';
            (args[1] as HTMLElement).replaceChildren(span);
        });
        const harness = createHarness();
        let hydration: Promise<void> | null = null;
        try {
            showRaster(harness);
            hydration = harness.renderer.renderCommittedPageLayers({
                pageNumber: requirePageNumber(1),
                container: harness.pageContainer,
                renderResult: harness.renderResult,
                renderOptions: {},
                signal: cancellation.signal,
            });
            await vi.waitFor(() => expect(annotationLayerFixture.render).toHaveBeenCalledOnce());
            const readable = harness.pageContainer.querySelector('.text-layer span');
            await harness.renderer.promoteTextLayers([1]);
            cancellation.abort();
            annotation.resolve();
            await hydration;
            for (let turn = 0; turn < 20; turn += 1) {
                await Promise.resolve();
            }
            expect(readable?.textContent).toBe('Readable selectable text');
            expect(harness.pageContainer.querySelector('.text-layer span')).toBe(readable);
        } finally {
            annotation.resolve();
            await hydration;
            harness.root.remove();
        }
    });

    it('does not strand a page when lease acquisition rejects', async () => {
        const harness = createHarness();
        vi.mocked(harness.document.leasePage).mockRejectedValueOnce(new Error('stale document'));
        try {
            showRaster(harness);

            await expect(
                harness.renderer.renderLayerPromotions(
                    {
                        start: 1,
                        end: 1,
                    },
                    {
                        contentIntent: 'layers-only-promotion',
                        rasterDemandPages: [1],
                        prioritizeTextLayer: true,
                    },
                ),
            ).rejects.toThrow('stale document');

            expect(harness.pageResources.get(page1).layers).toBe('canvas-only');
            expect(harness.renderer.resolveLayerPromotionDemand([1])).not.toBeNull();
        } finally {
            harness.root.remove();
        }
    });

    it('publishes a fresh non-prioritized raster as canvas-only immediately without blocking on text layer extraction', async () => {
        const harness = createHarness();
        const job = createJob();
        harness.pageResources.want(page1, job);
        harness.pageResources.beginRaster(page1, job, harness.pageContainer);
        const publishSpy = vi.fn((layers: IPdfPublicationReceipt['layers']) =>
            harness.pageResources.publish(page1, job, publication(harness, layers)),
        );
        try {
            await harness.renderer.renderCommittedPageLayers(
                {
                    pageNumber: page1,
                    container: harness.pageContainer,
                    renderResult: harness.renderResult,
                    renderOptions: {},
                },
                publishSpy,
            );

            expect(publishSpy).toHaveBeenCalledWith('canvas-only');
            expect(harness.document.leasePage).not.toHaveBeenCalled();
            expect(rendererFixture.renderTextLayer).not.toHaveBeenCalled();
            expect(harness.pageResources.get(page1).layers).toBe('canvas-only');
            expect(harness.renderer.resolveLayerPromotionDemand([1])).not.toBeNull();
        } finally {
            harness.root.remove();
        }
    });

    it('retains one page identity scope across atomic staging and text-layer reuse, and notifies annotation clear on swap and teardown', async () => {
        const harness = createHarness();
        const stagedScopes: string[] = [];
        const clearEvents: string[] = [];
        const unregisterClear = registerPdfAnnotationLayerClearedListener(harness.pageContainer, () => {
            clearEvents.push(harness.pageContainer.querySelector<HTMLElement>(pdfViewerDomSelectors.annotationLayer)?.id ?? 'cleared');
        });
        rendererFixture.renderTextLayer.mockImplementation(
            async (
                _page: unknown,
                textLayerDiv: HTMLElement,
                _viewport: unknown,
                _options: unknown,
                commitOptions?: { beforeCommit?: () => boolean },
            ) => {
                stagedScopes.push(ensurePdfPageIdentityScope(textLayerDiv));
                commitOptions?.beforeCommit?.();
            },
        );
        try {
            const firstJob = createJob();
            harness.pageResources.want(page1, firstJob);
            harness.pageResources.beginRaster(page1, firstJob, harness.pageContainer);
            await harness.renderer.renderCommittedPageLayers(
                {
                    pageNumber: page1,
                    container: harness.pageContainer,
                    renderResult: harness.renderResult,
                    renderOptions: { prioritizeTextLayer: true },
                },
                (layers) => harness.pageResources.publish(page1, firstJob, publication(harness, layers)),
            );

            const initialScope = harness.pageContainer.dataset.pdfPageScope;
            expect(initialScope).toBeTruthy();
            expect(stagedScopes).toEqual([initialScope]);
            expect(clearEvents).toHaveLength(1);
            expect(rendererFixture.syncStructTreeAnnotationLinks).toHaveBeenCalledTimes(1);

            // Second atomic render reuses the mounted text layer (zoom/scale path) and swaps the annotation layer.
            rendererFixture.canReuseTextLayer.mockReturnValue(true);
            const secondJob = createJob();
            harness.pageResources.want(page1, secondJob);
            harness.pageResources.beginRaster(page1, secondJob, harness.pageContainer);
            await harness.renderer.renderCommittedPageLayers(
                {
                    pageNumber: page1,
                    container: harness.pageContainer,
                    renderResult: harness.renderResult,
                    renderOptions: { prioritizeTextLayer: true },
                },
                (layers) => harness.pageResources.publish(page1, secondJob, publication(harness, layers)),
            );

            expect(harness.pageContainer.dataset.pdfPageScope).toBe(initialScope);
            expect(stagedScopes).toEqual([initialScope, initialScope]);
            expect(clearEvents).toHaveLength(2);
            expect(rendererFixture.syncStructTreeAnnotationLinks).toHaveBeenCalledTimes(2);

            await harness.renderer.cleanupAllLayers();
            expect(clearEvents).toHaveLength(3);
        } finally {
            unregisterClear();
            rendererFixture.canReuseTextLayer.mockReturnValue(false);
            harness.root.remove();
        }
    });

    it('keeps the scroll deferral bounded when a reader keeps scrolling over the same page', async () => {
        const harness = createHarness();
        rendererFixture.renderTextLayer.mockResolvedValue(undefined);
        vi.useFakeTimers();
        try {
            showRaster(harness);
            pdfViewportScrollActivity.markMotion(harness.root);
            const pending = harness.renderer.promoteTextLayers([1]);
            await vi.advanceTimersByTimeAsync(0);
            expect(harness.pageResources.get(page1).text?.dataset.pdfTextLayerReady).toBe('true');
            expect(annotationLayerFixture.render).not.toHaveBeenCalled();
            for (let i = 0; i < 21; i += 1) {
                await vi.advanceTimersByTimeAsync(100);
                pdfViewportScrollActivity.markMotion(harness.root);
            }
            expect(harness.pageResources.get(page1).layers).toBe('ready');
            await pending;
        } finally {
            pdfViewportScrollActivity.releaseViewport(harness.root);
            harness.renderer.dispose();
            harness.root.remove();
            vi.useRealTimers();
        }
    });

    it('defers background promotion, search-match fresh hydration, and annotation hydration while a zoom gesture is active', async () => {
        const isZoomGestureActive = ref(true);
        const currentSearchMatch = ref<{ pageIndex: number } | null>({ pageIndex: 0 });
        const harness = createHarness({ isZoomGestureActive, currentSearchMatch });
        rendererFixture.renderTextLayer.mockResolvedValue(undefined);
        try {
            // 1. Fresh raster commit on the active search-match page publishes canvas-only immediately during a zoom gesture.
            const firstJob = createJob();
            harness.pageResources.want(page1, firstJob);
            harness.pageResources.beginRaster(page1, firstJob, harness.pageContainer);
            const publishSpy = vi.fn((layers: IPdfPublicationReceipt['layers']) =>
                harness.pageResources.publish(page1, firstJob, publication(harness, layers)),
            );
            await harness.renderer.renderCommittedPageLayers(
                {
                    pageNumber: page1,
                    container: harness.pageContainer,
                    renderResult: harness.renderResult,
                    renderOptions: {},
                },
                publishSpy,
            );
            expect(publishSpy).toHaveBeenCalledWith('canvas-only');
            expect(harness.document.leasePage).not.toHaveBeenCalled();
            expect(rendererFixture.renderTextLayer).not.toHaveBeenCalled();

            // 2. Non-prioritized background layer promotion skips starting while the zoom gesture is active.
            await harness.renderer.renderLayerPromotions(
                { start: 1, end: 1 },
                { contentIntent: 'layers-only-promotion', rasterDemandPages: [1] },
            );
            expect(harness.document.leasePage).not.toHaveBeenCalled();
            expect(rendererFixture.renderTextLayer).not.toHaveBeenCalled();

            // 3. Prioritized text hydration still builds text immediately, but waits for zoom settle before rendering annotations.
            const prioritized = harness.renderer.renderLayerPromotions(
                { start: 1, end: 1 },
                { contentIntent: 'layers-only-promotion', rasterDemandPages: [1], prioritizeTextLayer: true },
            );
            await vi.waitFor(() => expect(rendererFixture.renderTextLayer).toHaveBeenCalledOnce());
            expect(harness.pageResources.get(page1).text?.dataset.pdfTextLayerReady).toBe('true');
            expect(annotationLayerFixture.render).not.toHaveBeenCalled();

            // 4. Settling the zoom gesture resumes annotation hydration cleanly.
            isZoomGestureActive.value = false;
            await prioritized;
            expect(annotationLayerFixture.render).toHaveBeenCalledOnce();
            expect(harness.pageResources.get(page1).layers).toBe('ready');
        } finally {
            harness.renderer.dispose();
            harness.root.remove();
        }
    });
});

const resourcePage = requirePageNumber(4);

function createResourceJob(targetScale = 1, targetViewRotation: TPdfViewRotation = 0): IPdfRasterJob {
    return {
        requestId: Math.random(),
        demand: cast<IPdfRasterJob['demand']>({ pageNumber: resourcePage, renderKey: String(Math.random()) }),
        rasterIdentity: 'identity',
        rasterState: 'in-flight',
        renderOptions: {},
        targetOutputScale: 1,
        targetScale,
        targetViewRotation,
    };
}

function resourceReceipt(container: HTMLElement, overrides: Partial<IPdfPublicationReceipt> = {}): IPdfPublicationReceipt {
    return {
        render: cast<IPdfLayerRenderResult>({ canvas: document.createElement('canvas') }),
        quality: { requestedPixels: 4, grantedPixels: 4, pixelScaleFactor: 1, wasClamped: false, intent: 'settled' },
        container,
        documentToken: 'document-a',
        version: 1,
        layers: 'hydrating',
        ...overrides,
    };
}

function showResourcePage(resources: ReturnType<typeof createPdfPageResources>, container: HTMLElement, job = createResourceJob()) {
    resources.want(resourcePage, job);
    resources.beginRaster(resourcePage, job, container);
    resources.publish(resourcePage, job, resourceReceipt(container));
    return job;
}

describe('pdf page resources', () => {
    it('keeps old pixels while a same-container replacement renders and blanks a remounted page', () => {
        const resources = createPdfPageResources();
        const container = document.createElement('div');
        showResourcePage(resources, container, createResourceJob(1, 0));
        const rotated = createResourceJob(1, 90);
        resources.want(resourcePage, rotated);
        resources.beginRaster(resourcePage, rotated, container);
        expect(resources.get(resourcePage).shown?.targetViewRotation).toBe(0);
        expect(resources.publish(resourcePage, rotated, resourceReceipt(container))).toBe(true);
        expect(resources.get(resourcePage).shown?.targetViewRotation).toBe(90);

        const remounted = createResourceJob();
        resources.want(resourcePage, remounted);
        resources.beginRaster(resourcePage, remounted, document.createElement('div'));
        expect(resources.get(resourcePage).shown).toBeNull();
    });

    it('publishes only the wanted job and keeps old pixels through a failed replacement', () => {
        const resources = createPdfPageResources();
        const container = document.createElement('div');
        const first = showResourcePage(resources, container);
        const shown = resources.get(resourcePage).shown;
        const successor = createResourceJob(2);
        resources.want(resourcePage, successor);
        expect(resources.publish(resourcePage, first, resourceReceipt(container))).toBe(false);
        resources.beginRaster(resourcePage, successor, container);
        resources.setJobState(resourcePage, successor, 'failed');
        expect(resources.get(resourcePage).shown).toBe(shown);
        expect(resources.get(resourcePage).job?.rasterState).toBe('failed');
    });

    it('guards original and native text-box appearance queries on a completed painted raster', () => {
        const resources = createPdfPageResources();
        const container = document.createElement('div');
        const canvas = document.createElement('canvas');
        container.append(canvas);
        document.body.append(container);
        try {
            const annotationInput = {
                document: createPdfDocumentProxy(),
                annotations: [{ id: '12R', subtype: 'FreeText', hasAppearance: true, hasOwnCanvas: false }],
                semanticInputs: [{ id: 'tb-1', ref: '12R', fingerprint: 'fp-1' }],
                excludedIds: new Set<string>(),
                signature: 'sig-1',
            };
            const job = createResourceJob();
            resources.want(resourcePage, job);
            resources.beginRaster(resourcePage, job, container);

            // Unpainted render fails closed (negative control).
            resources.publish(
                resourcePage,
                job,
                resourceReceipt(container, {
                    render: cast<IPdfLayerRenderResult>({ canvas, annotationInput, paintCompleted: false }),
                }),
            );
            expect(resources.isOriginalAppearance(resourcePage, '12 0 R')).toBe(false);

            // Completed painted render with connected canvas reports original appearance.
            resources.publish(
                resourcePage,
                job,
                resourceReceipt(container, {
                    render: cast<IPdfLayerRenderResult>({ canvas, annotationInput, paintCompleted: true }),
                }),
            );
            expect(resources.isOriginalAppearance(resourcePage, '12 0 R')).toBe(true);
            expect(resources.isNativeTextBoxAppearance(resourcePage, 'tb-1')).toBe(false);

            // Replaced native appearance disables original appearance and enables native appearance.
            resources.publish(
                resourcePage,
                job,
                resourceReceipt(container, {
                    render: cast<IPdfLayerRenderResult>({
                        canvas,
                        paintCompleted: true,
                        annotationInput: {
                            ...annotationInput,
                            nativeAnnotationAppearance: {
                                digest: 'digest-1',
                                pdf: new Uint8Array([1, 2, 3]),
                                annotations: [{ action: 'replace', id: '12R', appearanceIndex: 0 }],
                            },
                        },
                    }),
                }),
            );
            expect(resources.isOriginalAppearance(resourcePage, '12 0 R')).toBe(false);
            expect(resources.isNativeTextBoxAppearance(resourcePage, 'tb-1')).toBe(true);

            // Detached canvas fails closed even when paintCompleted is true.
            canvas.remove();
            expect(resources.isOriginalAppearance(resourcePage, '12 0 R')).toBe(false);
            expect(resources.isNativeTextBoxAppearance(resourcePage, 'tb-1')).toBe(false);
        } finally {
            container.remove();
        }
    });
});
