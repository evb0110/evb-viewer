import type { Ref } from 'vue';
import type { IPdfDocument } from '@app/types/pdfDocument';
// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { createApp, effectScope, h, nextTick, queuePostFlushCb, ref, shallowRef } from 'vue';
import {
    buildPageLayoutMetrics,
    createDocumentViewerRuntime,
    createPdfViewportGeometryFromLayout,
    getLayoutPageTop,
    resolveScrollForAnchor,
    type IPdfPageLayoutMetrics,
    type IPdfSemanticAnchor,
} from '@app/modules/document-viewer/public';
import { BrowserLogger } from '@app/utils/browserLogger';
import { createPdfOpenSurfaceViewportCallbacks } from '@app/modules/pdf-viewer/runtime/viewport/createPdfOpenSurfaceViewportCallbacks';
import { usePdfSinglePageNavigationController } from '@app/modules/pdf-viewer/runtime/navigation/usePdfSinglePageNavigationController';
import { getRequestAnchor } from '@app/modules/pdf-viewer/runtime/navigation/pdfNavigationRequestAnchors';
import { createTestPdfViewportWritePort } from '@tests/helpers/createTestPdfViewportWritePort';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import { requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';

function requireLayoutPageTop(layout: IPdfPageLayoutMetrics, pageIndex: number) {
    const top = getLayoutPageTop(layout, requirePageIndex(pageIndex));
    if (top === null) {
        throw new Error(`Expected a layout top for page index ${String(pageIndex)}`);
    }
    return top;
}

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

describe('usePdfSinglePageNavigationController', () => {
    it('lands a search result once the layer its readiness names is ready', async () => {
        const scope = effectScope();
        const viewer = document.createElement('div');
        Object.defineProperties(viewer, {
            clientHeight: { value: 700 },
            clientWidth: { value: 900 },
            scrollLeft: {
                value: 0,
                writable: true,
            },
            scrollTop: {
                value: 0,
                writable: true,
            },
        });
        const pages = new Map<number, HTMLElement>();
        for (let pageNumber = 1; pageNumber <= 3; pageNumber += 1) {
            const page = document.createElement('div');
            page.className = 'page_container';
            page.dataset.page = String(pageNumber);
            page.innerHTML =
                pageNumber === 1
                    ? '<div class="page_canvas"><canvas width="600" height="800"></canvas></div>'
                    : '<div class="document-page-skeleton"></div>';
            viewer.append(page);
            pages.set(pageNumber, page);
        }
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 3 }, () => ({
                width: 600,
                height: 800,
            })),
            totalPages: 3,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected PDF layout metrics');
        }
        const freshPages = new Set([1]);
        // The renderer paints a canvas; a page's text layer is built later and
        // reports ready only when this test builds it.
        const textLayerBuilt = createDeferred();
        const viewportWrites = createTestPdfViewportWritePort();
        let pageIndicator: Readonly<Ref<number>> = ref(1);

        try {
            const controller = scope.run(() =>
                usePdfSinglePageNavigationController({
                    viewerContainer: ref(viewer),
                    numPages: ref(3),
                    currentPage: ref(1),
                    scaledMargin: ref(20),
                    viewMode: ref('single'),
                    continuousScroll: ref(true),
                    isLoading: ref(false),
                    pdfDocument: shallowRef({ numPages: 3 } as IPdfDocument),
                    updateVisibleRange: vi.fn(),
                    renderVisiblePages: async (range) => {
                        pages.get(range.start)!.innerHTML = '<div class="page_canvas"><canvas width="600" height="800"></canvas></div>';
                        freshPages.add(range.start);
                        return true;
                    },
                    waitForPageTextLayerReady: async () => {
                        await textLayerBuilt.promise;
                        return true;
                    },
                    isPageFreshlyRenderedForNavigation: (pageNumber) => freshPages.has(pageNumber),
                    visibleRange: ref({
                        start: 1,
                        end: 1,
                    }),
                    viewportWritePort: viewportWrites.port,
                    getPageLayoutMetrics: () => layout,
                    getPhysicalScrollOrigin: () => 0,
                    getDocumentRevision: () => 1,
                    getGeometryRevision: () => 1,
                }),
            );
            if (!controller) {
                throw new Error('Expected navigation controller');
            }
            pageIndicator = controller.viewportAuthority.currentPage;

            expect(
                controller.submitNavigationRequest({
                    target: {
                        kind: 'rect',
                        page: 2,
                        rect: {
                            left: 0.25,
                            top: 0.75,
                            width: 0.1,
                            height: 0.05,
                        },
                    },
                    alignment: 'rect-center',
                    readiness: 'page-canvas',
                    source: 'search',
                    supersession: 'latest-wins',
                }),
            ).toBe(true);
            // A canvas-ready result lands without its text layer.
            await vi.waitFor(() => {
                expect(pageIndicator.value).toBe(2);
                expect(controller.isProgrammaticNavigationActive.value).toBe(false);
            });
            expect(pages.get(2)!.querySelector('canvas')).not.toBeNull();

            expect(
                controller.submitNavigationRequest({
                    target: {
                        kind: 'rect',
                        page: 3,
                        rect: {
                            left: 0.25,
                            top: 0.75,
                            width: 0.1,
                            height: 0.05,
                        },
                    },
                    alignment: 'rect-center',
                    readiness: 'text-layer',
                    source: 'search',
                    supersession: 'latest-wins',
                }),
            ).toBe(true);
            // A result that needs its text layer for the highlight is still
            // navigating once its canvas is painted.
            await vi.waitFor(() => {
                expect(pages.get(3)!.querySelector('canvas')).not.toBeNull();
            });
            await yieldToBrowser();
            expect(controller.isProgrammaticNavigationActive.value).toBe(true);

            pages.get(3)!.insertAdjacentHTML('beforeend', '<div class="text-layer" data-pdf-text-layer-ready="true"></div>');
            textLayerBuilt.resolve();
            await vi.waitFor(() => {
                expect(pageIndicator.value).toBe(3);
                expect(controller.isProgrammaticNavigationActive.value).toBe(false);
            });
        } finally {
            scope.stop();
        }
    });

    it.each([
        { continuous: false, count: 3, destination: 3, focus: null },
        { continuous: true, count: 3, destination: 3, focus: null },
        { continuous: true, count: 10, destination: 7, focus: null },
        { continuous: true, count: 3, destination: 3, focus: 3 },
        { continuous: true, count: 3, destination: 3, focus: 2 },
    ])(
        'holds page $destination of $count while visible (continuous $continuous, focus $focus)',
        async ({ continuous, count, destination, focus }) => {
            let height = 700;
            const scope = effectScope();
            const viewer = document.createElement('div');
            Object.defineProperties(viewer, {
                clientHeight: { get: () => height },
                clientWidth: { value: 900 },
                scrollHeight: { get: () => (count === 10 ? height : continuous ? 860 : 840) },
                scrollWidth: { value: 900 },
                scrollLeft: {
                    value: 0,
                    writable: true,
                },
                scrollTop: {
                    value: 0,
                    writable: true,
                },
            });
            for (let pageNumber = 1; pageNumber <= count; pageNumber += 1) {
                const page = document.createElement('div');
                page.className = 'page_container page_container--rendered';
                page.dataset.page = String(pageNumber);
                page.innerHTML = '<div class="page_canvas"><canvas width="600" height="800"></canvas></div>';
                viewer.append(page);
            }
            const makeLayout = (scale: number) =>
                buildPageLayoutMetrics({
                    pageMetrics: Array.from({ length: count }, () => ({
                        width: 600,
                        height: count === 10 ? 40 : continuous ? 260 : 800,
                    })),
                    totalPages: count,
                    viewMode: 'single',
                    scale,
                    gap: 20,
                    paddingTop: 20,
                    paddingBottom: 20,
                });
            let layout = makeLayout(1);
            if (!layout) {
                throw new Error('Expected PDF layout metrics');
            }
            const viewportWrites = createTestPdfViewportWritePort();
            let pageIndicator: Readonly<Ref<number>> = ref(1);

            try {
                const controller = scope.run(() =>
                    usePdfSinglePageNavigationController({
                        viewerContainer: ref(viewer),
                        numPages: ref(count),
                        currentPage: ref(1),
                        scaledMargin: ref(20),
                        viewMode: ref('single'),
                        continuousScroll: ref(continuous),
                        isLoading: ref(false),
                        pdfDocument: shallowRef({ numPages: count } as IPdfDocument),
                        updateVisibleRange: vi.fn(),
                        renderVisiblePages: vi.fn(async () => true),
                        isPageFreshlyRenderedForNavigation: vi.fn(() => true),
                        visibleRange: ref({
                            start: 1,
                            end: 1,
                        }),
                        viewportWritePort: viewportWrites.port,
                        getPageLayoutMetrics: () => layout,
                        getPhysicalScrollOrigin: () => 0,
                        getDocumentRevision: () => 1,
                        getGeometryRevision: () => 1,
                    }),
                );
                if (!controller) {
                    throw new Error('Expected navigation controller');
                }
                pageIndicator = controller.viewportAuthority.currentPage;

                expect(controller.scrollToPage(requirePageNumber(destination))).toBe(true);
                await vi.waitFor(() => {
                    expect(pageIndicator.value).toBe(destination);
                });
                if (focus !== null) {
                    const pointer = controller.captureRelayoutAnchor({ x: 450, y: focus === 3 ? 550 : 270 });
                    expect(pointer?.page).toBe(focus);
                    await controller.relayout(() => {
                        layout = makeLayout(5);
                    }, pointer);
                    expect(pageIndicator.value).toBe(focus);
                    return;
                }
                if (count === 10) {
                    await controller.relayout(() => {
                        height = 900;
                    });
                    controller.cancelProgrammaticNavigation('pointer-down');
                    expect(pageIndicator.value).toBe(7);
                    return;
                }
                if (continuous) {
                    expect(viewer.scrollTop).toBe(160);
                    controller.cancelProgrammaticNavigation('pointer-down');
                    expect(pageIndicator.value).toBe(destination);
                    viewer.scrollTop -= 1;
                    controller.cancelProgrammaticNavigation('viewer-scroll-interaction');
                    expect(pageIndicator.value).toBe(2);
                    return;
                }
                expect(getLayoutPageTop(layout, requirePageIndex(2))).toBeGreaterThan(viewer.scrollHeight);
                expect(viewportWrites.writes.at(-1)?.top).toBe(0);
                expect(viewer.scrollTop).toBe(0);
            } finally {
                scope.stop();
            }
        },
    );

    it('accumulates sustained paged wheel intent while earlier pages are still preparing', async () => {
        const scope = effectScope();
        const viewer = document.createElement('div');
        Object.defineProperties(viewer, {
            clientHeight: { value: 700 },
            clientWidth: { value: 900 },
            scrollHeight: { value: 700 },
            scrollWidth: { value: 900 },
            scrollLeft: {
                value: 0,
                writable: true,
            },
            scrollTop: {
                value: 0,
                writable: true,
            },
        });
        for (let pageNumber = 1; pageNumber <= 5; pageNumber += 1) {
            const page = document.createElement('div');
            page.className = 'page_container page_container--rendered';
            page.dataset.page = String(pageNumber);
            page.innerHTML = '<div class="page_canvas"><canvas width="600" height="800"></canvas></div>';
            viewer.append(page);
        }
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 5 }, () => ({
                width: 600,
                height: 800,
            })),
            totalPages: 5,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected PDF layout metrics');
        }
        const preparation = createDeferred();
        const viewportWrites = createTestPdfViewportWritePort();
        let pageIndicator: Readonly<Ref<number>> = ref(1);
        let navigationTargetPage: Readonly<Ref<number | null>> = ref(null);
        const preventDefault = vi.fn();

        try {
            const controller = scope.run(() =>
                usePdfSinglePageNavigationController({
                    viewerContainer: ref(viewer),
                    numPages: ref(5),
                    currentPage: ref(1),
                    scaledMargin: ref(20),
                    viewMode: ref('single'),
                    continuousScroll: ref(false),
                    isLoading: ref(false),
                    pdfDocument: shallowRef({ numPages: 5 } as IPdfDocument),
                    updateVisibleRange: vi.fn(),
                    renderVisiblePages: vi.fn(async () => true),
                    prepareNavigationLayout: async () => preparation.promise,
                    isPageFreshlyRenderedForNavigation: vi.fn(() => true),
                    visibleRange: ref({
                        start: 1,
                        end: 1,
                    }),
                    viewportWritePort: viewportWrites.port,
                    getPageLayoutMetrics: () => layout,
                    getPhysicalScrollOrigin: () => 0,
                    getDocumentRevision: () => 1,
                    getGeometryRevision: () => 1,
                }),
            );
            if (!controller) {
                throw new Error('Expected navigation controller');
            }
            pageIndicator = controller.viewportAuthority.currentPage;
            navigationTargetPage = controller.navigationAnchorPage;

            for (const timeStamp of [1_000, 1_200, 1_400]) {
                expect(
                    controller.handleWheel({
                        deltaX: 0,
                        deltaY: 180,
                        preventDefault,
                        timeStamp,
                    }),
                ).toBe(true);
            }
            // Three flips are acknowledged as one destination while the
            // viewport waits on page 1 for the layout.
            expect(navigationTargetPage.value).toBe(4);
            expect(preventDefault).toHaveBeenCalledTimes(3);
            await yieldToBrowser();
            expect(pageIndicator.value).toBe(1);
            expect(viewportWrites.writes).toHaveLength(0);

            preparation.resolve();
            await vi.waitFor(() => {
                expect(pageIndicator.value).toBe(4);
                expect(navigationTargetPage.value).toBeNull();
            });
            expect(viewportWrites.writes).toHaveLength(1);
            expect(
                controller.handleWheel({
                    deltaX: 0,
                    deltaY: 0,
                    preventDefault,
                    timeStamp: 1_600,
                }),
            ).toBe(false);
        } finally {
            scope.stop();
        }
    });

    it('blocks native momentum tails at the page edge and flips immediately on post-momentum active input', async () => {
        const scope = effectScope();
        const viewer = document.createElement('div');
        Object.defineProperties(viewer, {
            clientHeight: { value: 700 },
            clientWidth: { value: 900 },
            scrollHeight: { value: 1_040 },
            scrollWidth: { value: 900 },
            scrollLeft: {
                value: 0,
                writable: true,
            },
            scrollTop: {
                value: 0,
                writable: true,
            },
        });
        for (let pageNumber = 1; pageNumber <= 5; pageNumber += 1) {
            const page = document.createElement('div');
            page.className = 'page_container page_container--rendered';
            page.dataset.page = String(pageNumber);
            page.innerHTML = '<div class="page_canvas"><canvas width="500" height="1000"></canvas></div>';
            Object.defineProperties(page, {
                offsetHeight: { value: 1_000 },
                offsetTop: { value: 20 },
            });
            viewer.append(page);
        }
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 5 }, () => ({
                width: 500,
                height: 1_000,
            })),
            totalPages: 5,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected PDF layout metrics');
        }
        const viewportWrites = createTestPdfViewportWritePort();

        try {
            const controller = scope.run(() =>
                usePdfSinglePageNavigationController({
                    viewerContainer: ref(viewer),
                    numPages: ref(5),
                    currentPage: ref(1),
                    scaledMargin: ref(20),
                    viewMode: ref('single'),
                    continuousScroll: ref(false),
                    isLoading: ref(false),
                    pdfDocument: shallowRef({ numPages: 5 } as IPdfDocument),
                    updateVisibleRange: vi.fn(),
                    renderVisiblePages: vi.fn(async () => true),
                    isPageFreshlyRenderedForNavigation: vi.fn(() => true),
                    visibleRange: ref({
                        start: 1,
                        end: 1,
                    }),
                    viewportWritePort: viewportWrites.port,
                    getPageLayoutMetrics: () => layout,
                    getPhysicalScrollOrigin: () => 0,
                    getDocumentRevision: () => 1,
                    getGeometryRevision: () => 1,
                }),
            );
            if (!controller) {
                throw new Error('Expected navigation controller');
            }

            const makeEvent = (timeStamp: number, deltaY: number, momentum: boolean) => ({
                cancelable: true,
                deltaMode: 0,
                deltaX: 0,
                deltaY,
                momentum,
                timeStamp,
                preventDefault: vi.fn(),
            });

            // 1. Interior scroll on a tall page.
            expect(controller.handleWheel(makeEvent(0, 40, false), 40)).toBe(false);

            // 2. Reaching the bottom edge with active input flips once to page 2.
            viewer.scrollTop = 340;
            expect(controller.handleWheel(makeEvent(40, 120, false), 120)).toBe(true);
            await vi.waitFor(() => {
                expect(controller.viewportAuthority.currentPage.value).toBe(2);
                expect(controller.isProgrammaticNavigationActive.value).toBe(false);
            });

            // 3. Native momentum tail stays blocked even across a >200ms gap.
            viewer.scrollTop = 340;
            expect(controller.handleWheel(makeEvent(300, 60, true), 60)).toBe(true);
            await yieldToBrowser();
            expect(controller.viewportAuthority.currentPage.value).toBe(2);

            // 4. Active input immediately after momentum flips to page 3 with no idle wait.
            expect(controller.handleWheel(makeEvent(340, 40, false), 40)).toBe(true);
            await vi.waitFor(() => {
                expect(controller.viewportAuthority.currentPage.value).toBe(3);
            });
        } finally {
            scope.stop();
        }
    });

    it.each([0, 1])('keeps the reading point through a fit or %i quarter turns before one flush', async (turns) => {
        const scope = effectScope();
        const viewer = document.createElement('div');
        Object.defineProperties(viewer, {
            clientHeight: { value: 700 },
            clientWidth: { value: 900 },
            scrollHeight: { value: 50_000 },
            scrollWidth: { value: 5_000 },
            scrollLeft: {
                value: 0,
                writable: true,
            },
            scrollTop: {
                value: 0,
                writable: true,
            },
        });
        for (let pageNumber = 1; pageNumber <= 6; pageNumber += 1) {
            const page = document.createElement('div');
            page.className = 'page_container page_container--rendered';
            page.dataset.page = String(pageNumber);
            page.innerHTML = '<div class="page_canvas"><canvas width="600" height="800"></canvas></div>';
            viewer.append(page);
        }
        const buildLayout = (scale: number, rotated = false) => {
            const layout = buildPageLayoutMetrics({
                pageMetrics: Array.from({ length: 6 }, () => ({
                    width: rotated ? 2_400 : 600,
                    height: rotated ? 600 : 2_400,
                })),
                totalPages: 6,
                viewMode: 'single',
                scale,
                gap: 20,
                paddingTop: 20,
                paddingBottom: 20,
            });
            if (!layout) {
                throw new Error('Expected PDF layout metrics');
            }
            return layout;
        };
        const wideLayout = buildLayout(2);
        const targetLayout = buildLayout(turns === 0 ? 1.4 : 2, Math.abs(turns) % 2 === 1);
        let layout = wideLayout;
        const viewportWrites = createTestPdfViewportWritePort();
        let pageIndicator: Readonly<Ref<number>> = ref(1);

        try {
            const controller = scope.run(() =>
                usePdfSinglePageNavigationController({
                    viewerContainer: ref(viewer),
                    numPages: ref(6),
                    currentPage: ref(1),
                    scaledMargin: ref(20),
                    viewMode: ref('single'),
                    continuousScroll: ref(true),
                    isLoading: ref(false),
                    pdfDocument: shallowRef({ numPages: 6 } as IPdfDocument),
                    updateVisibleRange: vi.fn(),
                    renderVisiblePages: vi.fn(async () => true),
                    isPageFreshlyRenderedForNavigation: vi.fn(() => true),
                    visibleRange: ref({
                        start: 3,
                        end: 3,
                    }),
                    viewportWritePort: viewportWrites.port,
                    getPageLayoutMetrics: () => layout,
                    getPhysicalScrollOrigin: () => 0,
                    getDocumentRevision: () => 1,
                    getGeometryRevision: () => 1,
                }),
            );
            if (!controller) {
                throw new Error('Expected navigation controller');
            }
            pageIndicator = controller.viewportAuthority.currentPage;

            // The user scrolls into page 3. getLayoutPageTop takes a
            // zero-based row index.
            viewer.scrollTop = requireLayoutPageTop(wideLayout, 2) + 1_000;
            viewer.scrollLeft = 170;
            controller.cancelProgrammaticNavigation('viewer-scroll-interaction');
            await nextTick();
            expect(pageIndicator.value).toBe(3);

            const before = controller.captureRelayoutAnchor()!;
            let expectedX = before.pageXFraction;
            let expectedY = before.pageYFraction;
            const receipts: Array<Promise<unknown>> = [];
            if (turns === 0) {
                receipts.push(
                    controller.relayout(() => {
                        layout = targetLayout;
                    }),
                );
            }
            for (let step = 0; step < Math.abs(turns); step += 1) {
                [expectedX, expectedY] = turns > 0 ? [1 - expectedY, expectedX] : [expectedY, 1 - expectedX];
                receipts.push(
                    controller.relayout(
                        () => {
                            layout = targetLayout;
                        },
                        (anchor) => ({
                            ...anchor,
                            pageXFraction: turns > 0 ? 1 - anchor.pageYFraction : anchor.pageYFraction,
                            pageYFraction: turns > 0 ? anchor.pageXFraction : 1 - anchor.pageXFraction,
                        }),
                    ),
                );
            }
            const answered: unknown[] = [];
            for (const receipt of receipts) {
                void receipt.then((result) => answered.push(result));
            }
            const writesBefore = viewportWrites.writes.length;
            await nextTick();
            // Every change of the flush is answered by its one placement, in
            // that flush, before the browser paints the new layout.
            expect(viewportWrites.writes).toHaveLength(writesBefore + 1);
            expect(answered).toHaveLength(receipts.length);
            expect(new Set(answered).size).toBe(1);
            expect(answered[0]).toMatchObject({
                outcome: 'placed',
                commit: {
                    intentKind: 'relayout',
                    page: 3,
                    top: viewer.scrollTop,
                },
            });
            expect(pageIndicator.value).toBe(3);
            const targetWidth = (Math.abs(turns) % 2 === 1 ? 2_400 : 600) * targetLayout.scale;
            const targetHeight = (Math.abs(turns) % 2 === 1 ? 600 : 2_400) * targetLayout.scale;
            expect(viewer.scrollTop).toBeCloseTo(requireLayoutPageTop(targetLayout, 2) + expectedY * targetHeight - 350);
            expect(viewer.scrollLeft).toBeCloseTo(Math.max(0, 20 + expectedX * targetWidth - 450));
            // View/scroll mode may still explicitly request page-top placement.
            controller.relayout(undefined, getRequestAnchor(undefined, 3));
            await nextTick();
            expect(viewer.scrollTop).toBe(requireLayoutPageTop(targetLayout, 2) - 20);
        } finally {
            scope.stop();
        }
    });

    it.each([
        {
            cause: 'reader input',
            outcome: 'superseded',
        },
        {
            cause: 'the document closing',
            outcome: 'cancelled',
        },
        {
            cause: 'the view closing',
            outcome: 'cancelled',
        },
    ] as const)('answers a layout change that $cause took over before its flush without placing it', async ({ cause, outcome }) => {
        const view = createRelayoutView();
        try {
            await view.readAt(1_200);
            const writesBefore = view.writes.length;

            const receipt = view.controller.relayout(() => view.setScale(1.5));
            if (cause === 'reader input') {
                view.port.observeUserInteraction(view.viewer);
            } else if (cause === 'the document closing') {
                view.isLoading.value = true;
            } else {
                view.scope.stop();
            }

            await expect(receipt).resolves.toEqual({ outcome });
            expect(view.writes.slice(writesBefore).map((write) => write.reason)).not.toContain('relayout');
            if (cause === 'reader input') {
                expect(view.viewer.scrollTop).toBe(1_200);
            }
        } finally {
            view.dispose();
        }
    });

    it('turns the shown point with its page while a staged navigation waits for its raster', async () => {
        const raster = createDeferred();
        const view = createRelayoutView({
            renderVisiblePages: async () => {
                await raster.promise;
                return true;
            },
            freshPages: new Set([1, 2, 3, 4]),
        });
        try {
            const shown = {
                page: 3,
                pageXFraction: 0.2,
                pageYFraction: 0.3,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
                affinity: 'center' as const,
            };
            view.controller.cancelProgrammaticNavigation('viewer-scroll-interaction', shown);
            // A ticketless navigation stages: it places only once its raster is ready.
            expect(view.controller.scrollToPage(requirePageNumber(6))).toBe(true);
            await vi.waitFor(() => expect(view.controller.viewportAuthority.phase.value).toBe('awaiting-visual'));

            const turned = {
                ...shown,
                pageXFraction: 1 - shown.pageYFraction,
                pageYFraction: shown.pageXFraction,
            };
            await expect(
                view.controller.relayout(
                    () => view.setScale(1, true),
                    (anchor) => ({
                        ...anchor,
                        pageXFraction: 1 - anchor.pageYFraction,
                        pageYFraction: anchor.pageXFraction,
                    }),
                ),
            ).resolves.toEqual({ outcome: 'superseded' });
            expect(view.controller.viewportAuthority.committedAnchor.value).toMatchObject(turned);
            expect(view.viewer.scrollTop).toBeCloseTo(view.scrollFor(turned).top, 0);
            expect(view.viewer.scrollLeft).toBeCloseTo(view.scrollFor(turned).left, 0);
        } finally {
            raster.resolve();
            view.dispose();
        }
    });

    it('keeps a compact-topbar navigation pinned when viewport height grows mid-navigation (soft keyboard dismissal)', async () => {
        const scope = effectScope();
        const topInset = 90;
        let clientHeight = 450;
        const viewer = document.createElement('div');
        viewer.style.paddingTop = `${topInset}px`;
        viewer.style.scrollPaddingBlockStart = `${topInset}px`;
        document.body.append(viewer);
        Object.defineProperties(viewer, {
            clientHeight: { get: () => clientHeight },
            clientWidth: { value: 400 },
            scrollHeight: { value: 10_000 },
            scrollWidth: { value: 400 },
            scrollLeft: {
                value: 0,
                writable: true,
            },
            scrollTop: {
                value: 0,
                writable: true,
            },
        });
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 6 }, () => ({
                width: 380,
                height: 600,
            })),
            totalPages: 6,
            viewMode: 'single',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected PDF layout metrics');
        }
        const pages = new Map<number, HTMLElement>();
        for (let pageNumber = 1; pageNumber <= 6; pageNumber += 1) {
            const page = document.createElement('div');
            page.className = 'page_container';
            page.dataset.page = String(pageNumber);
            page.innerHTML = '<div class="page_canvas"><canvas width="380" height="600"></canvas></div>';
            const pageTop = topInset + requireLayoutPageTop(layout, pageNumber - 1);
            vi.spyOn(page, 'getBoundingClientRect').mockImplementation(() => new DOMRect(10, pageTop - viewer.scrollTop, 380, 600));
            viewer.append(page);
            pages.set(pageNumber, page);
        }
        vi.spyOn(viewer, 'getBoundingClientRect').mockImplementation(() => new DOMRect(0, 0, 400, clientHeight));

        const chassisAuthority = scope.run(() => createDocumentViewerRuntime(ref('pdf')));
        if (!chassisAuthority) {
            throw new Error('Expected chassis authority');
        }
        const generation = chassisAuthority.openSurface.begin(
            {
                documentId: 'browser://documents/test.pdf',
                documentRevision: '1',
            },
            null,
            1,
        );
        chassisAuthority.openSurface.metadataReady(6);
        chassisAuthority.openSurface.commitGeometry(generation, {
            width: 380,
            height: 600,
            margin: 20,
        });
        const openingFence = chassisAuthority.openSurface.createRenderFence({
            generation,
            documentRevision: '1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        })!;
        chassisAuthority.openSurface.commitCanvas(openingFence);
        chassisAuthority.openSurface.commitViewport({
            generation,
            documentRevision: '1',
            viewportIntentId: openingFence.viewportIntentId,
            documentGeometryRevision: 1,
            interactionEpoch: 0,
            pageNumber: 1,
            left: 0,
            top: 0,
        });
        chassisAuthority.openSurface.markReady(openingFence);
        if (chassisAuthority.openSurface.navigationTicket.value) {
            chassisAuthority.openSurface.reportNavigation(chassisAuthority.openSurface.navigationTicket.value, {
                kind: 'arrived',
                page: 1,
            });
        }

        const freshPages = new Set([1]);
        const raster = createDeferred();
        const visibleRange = ref({ start: 1, end: 1 });
        const viewportWrites = createTestPdfViewportWritePort();
        const expectedPage4ScrollTop = requireLayoutPageTop(layout, 3) - 20;

        try {
            const controller = scope.run(() =>
                usePdfSinglePageNavigationController({
                    chassisAuthority,
                    viewerContainer: ref(viewer),
                    numPages: ref(6),
                    currentPage: ref(1),
                    scaledMargin: ref(20),
                    viewMode: ref('single'),
                    continuousScroll: ref(true),
                    isLoading: ref(false),
                    pdfDocument: shallowRef({ numPages: 6 } as IPdfDocument),
                    updateVisibleRange: () => {
                        visibleRange.value = { start: 4, end: 5 };
                    },
                    renderVisiblePages: async (range) => {
                        await raster.promise;
                        for (let pageNumber = range.start; pageNumber <= range.end; pageNumber += 1) {
                            freshPages.add(pageNumber);
                        }
                        return true;
                    },
                    isPageFreshlyRenderedForNavigation: (pageNumber) => freshPages.has(pageNumber),
                    visibleRange,
                    viewportWritePort: viewportWrites.port,
                    getPageLayoutMetrics: () => layout,
                    getPhysicalScrollOrigin: () => 0,
                    getDocumentRevision: () => 1,
                    getGeometryRevision: () => 1,
                    onPageVisualReady: (pageNumber) => {
                        const fence = chassisAuthority.openSurface.createRenderFence({
                            generation,
                            documentRevision: '1',
                            renderVersion: 1,
                            requestId: pageNumber + 10,
                            pageNumber,
                        });
                        if (fence) {
                            chassisAuthority.openSurface.commitCanvas(fence);
                            chassisAuthority.openSurface.markReady(fence);
                        }
                    },
                    ...createPdfOpenSurfaceViewportCallbacks(chassisAuthority, () => undefined),
                }),
            );
            if (!controller) {
                throw new Error('Expected navigation controller');
            }

            // 1. Navigate to page 4 while the soft keyboard holds clientHeight at 450px.
            const ticket = controller.scrollToPage(requirePageNumber(4));
            expect(ticket).toBeTruthy();
            await vi.waitFor(() => expect(controller.viewportAuthority.phase.value).toBe('awaiting-visual'));
            expect(viewer.scrollTop).toBeCloseTo(expectedPage4ScrollTop, 1);

            // 2. Soft keyboard dismisses: clientHeight grows from 450px to 850px and relayout refines the active navigation.
            clientHeight = 850;
            const receipt = await controller.relayout();
            expect(receipt.outcome).toBe('placed');
            // Page 4 must stay pinned right below the fixed topbar inset with zero downward drift.
            expect(viewer.scrollTop).toBeCloseTo(expectedPage4ScrollTop, 1);

            // 3. Visual rendering finishes and refineAfterVisual runs: no final upward snap.
            raster.resolve();
            await vi.waitFor(() => expect(controller.viewportAuthority.phase.value).toBe('settled'));
            expect(viewer.scrollTop).toBeCloseTo(expectedPage4ScrollTop, 1);
            expect(pages.get(4)!.getBoundingClientRect().top).toBeCloseTo(topInset + 20, 1);
        } finally {
            raster.resolve();
            scope.stop();
            viewer.remove();
        }
    });

    it('answers a layout change whose placement throws without stranding other post-flush work', async () => {
        const errors = vi.spyOn(BrowserLogger, 'error');
        const view = createRelayoutView();
        try {
            await view.readAt(1_200);
            const receipt = view.controller.relayout(() => view.setScale(1.5));
            view.onVisibleRangeUpdate(() => {
                throw new Error('visible range projection failed');
            });
            const sibling = vi.fn();
            queuePostFlushCb(sibling);

            await expect(receipt).resolves.toEqual({ outcome: 'cancelled' });
            await nextTick();
            expect(sibling).toHaveBeenCalledOnce();
            expect(errors).toHaveBeenCalledOnce();
        } finally {
            errors.mockRestore();
            view.dispose();
        }
    });
});

/**
 * Six 600x800 pages in continuous scroll, whose layout scale and rotation the
 * test changes, behind a recording write port.
 */
function createRelayoutView(
    input: {
        renderVisiblePages?: () => Promise<boolean>;
        freshPages?: Set<number>;
        /** The scale comes from a Vue-rendered element, read when the layout is. */
        renderedScale?: boolean;
    } = {},
) {
    const scope = effectScope();
    const viewer = document.createElement('div');
    Object.defineProperties(viewer, {
        clientHeight: { value: 700 },
        clientWidth: { value: 900 },
        scrollHeight: { value: 50_000 },
        scrollWidth: { value: 5_000 },
        scrollLeft: {
            value: 0,
            writable: true,
        },
        scrollTop: {
            value: 0,
            writable: true,
        },
    });
    for (let pageNumber = 1; pageNumber <= 6; pageNumber += 1) {
        const page = document.createElement('div');
        page.className = 'page_container page_container--rendered';
        page.dataset.page = String(pageNumber);
        page.innerHTML = '<div class="page_canvas"><canvas width="600" height="800"></canvas></div>';
        viewer.append(page);
    }
    const scale = ref(1);
    let rotated = false;
    const root = document.createElement('div');
    const app = input.renderedScale ? createApp({ render: () => h('div', { 'data-scale': String(scale.value) }) }) : null;
    app?.mount(root);
    const renderedScale = () => (root.firstElementChild as HTMLElement | null)?.dataset.scale ?? String(scale.value);
    const buildLayout = () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: Array.from({ length: 6 }, () => ({
                width: rotated ? 800 : 600,
                height: rotated ? 600 : 800,
            })),
            totalPages: 6,
            viewMode: 'single',
            scale: Number(renderedScale()),
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });
        if (!layout) {
            throw new Error('Expected PDF layout metrics');
        }
        return layout;
    };
    const isLoading = ref(false);
    const documentRevision = ref(1);
    const viewportWrites = createTestPdfViewportWritePort();
    let onVisibleRangeUpdate = () => {};
    const freshPages = input.freshPages;
    const controller = scope.run(() =>
        usePdfSinglePageNavigationController({
            viewerContainer: ref(viewer),
            numPages: ref(6),
            currentPage: ref(1),
            scaledMargin: ref(20),
            viewMode: ref('single'),
            continuousScroll: ref(true),
            isLoading,
            pdfDocument: shallowRef({ numPages: 6 } as IPdfDocument),
            updateVisibleRange: () => onVisibleRangeUpdate(),
            renderVisiblePages: input.renderVisiblePages ?? (async () => true),
            isPageFreshlyRenderedForNavigation: (page) => freshPages?.has(page) ?? true,
            visibleRange: ref({
                start: 2,
                end: 2,
            }),
            viewportWritePort: viewportWrites.port,
            getPageLayoutMetrics: buildLayout,
            getPhysicalScrollOrigin: () => 0,
            getDocumentRevision: () => documentRevision.value,
            getGeometryRevision: () => 1,
        }),
    );
    if (!controller) {
        throw new Error('Expected navigation controller');
    }
    return {
        scope,
        viewer,
        controller,
        port: viewportWrites.port,
        writes: viewportWrites.writes,
        isLoading,
        renderedScale,
        setScale(next: number, turn = false) {
            scale.value = next;
            if (turn) {
                rotated = !rotated;
            }
        },
        onVisibleRangeUpdate(callback: () => void) {
            onVisibleRangeUpdate = callback;
        },
        /** The reader scrolls the view to this offset. */
        async readAt(top: number) {
            viewer.scrollTop = top;
            controller.cancelProgrammaticNavigation('viewer-scroll-interaction');
            await nextTick();
        },
        scrollFor(anchor: IPdfSemanticAnchor) {
            return resolveScrollForAnchor(
                createPdfViewportGeometryFromLayout(
                    buildLayout(),
                    {
                        width: 900,
                        height: 700,
                        paddingInline: 20,
                    },
                    1,
                    0,
                ),
                anchor,
            );
        },
        dispose() {
            scope.stop();
            app?.unmount();
        },
    };
}
