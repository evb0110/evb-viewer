// @vitest-environment happy-dom

import { ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { resolveBoundedRasterDimensions } from '@app/modules/document-viewer/public';
import { resolvePdfPagePixelGrid } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { coveredWindow, missingRegion } from '@app/modules/pdf-viewer/runtime/sessions/pdfRasterCoverage';
import { createPdfDetailRaster, resolvePdfDetailArea } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDetailRaster';
import { createPdfRasterQualityRefineGate } from '@app/modules/pdf-viewer/runtime/sessions/createPdfRasterQualityRefineGate';
import { createPdfPageResources } from '@app/modules/pdf-viewer/runtime/rendering/pdfPageResources';
import type { IPdfPageRasterScheduler } from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import type { usePdfCanvasRenderer } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';
import { cast } from '@tests/helpers/cast';

// An A4 page at 1000 % on a 2x display, with the default tier's detail budget.
const page = {
    pageWidth: 5960,
    pageHeight: 8420,
    outputScale: 2,
    budgetPixels: 2 ** 24,
};
const visible = {
    x0: 0.4,
    y0: 0.4,
    x1: 0.55,
    y1: 0.45,
};

describe('resolvePdfDetailArea', () => {
    it('sharpens small zoom steps on expensive pages without redrawing large offscreen margins', () => {
        const area = resolvePdfDetailArea({
            ...page,
            visible,
            baseDensity: 0.95,
            preferDetail: true,
        });
        if (!area) {
            throw new Error('Expected a sharper region');
        }
        expect(area.x0).toBeLessThan(visible.x0);
        expect(area.y0).toBeLessThan(visible.y0);
        expect(area.x1).toBeGreaterThan(visible.x1);
        expect(area.y1).toBeGreaterThan(visible.y1);
        const visibleArea = (visible.x1 - visible.x0) * (visible.y1 - visible.y0);
        expect((area.x1 - area.x0) * (area.y1 - area.y0)).toBeLessThan(visibleArea * 1.4);
    });

    it('defers constrained repaints through repeated wheel input', () => {
        vi.useFakeTimers();
        let epoch = 0;
        const reconcile = vi.fn();
        const gate = createPdfRasterQualityRefineGate({
            getInteractionEpoch: () => epoch,
            getClampedVisibleRefineMode: () => 'input-idle',
            hasActiveTransaction: () => false,
            requestReconcileFrame: reconcile,
        });
        try {
            for (let i = 0; i < 20; i++) {
                epoch++;
                expect(gate.canRefineVisibleRaster()).toBe(false);
                vi.advanceTimersByTime(32);
            }
            expect(reconcile).not.toHaveBeenCalled();
            vi.advanceTimersByTime(350);
            expect(reconcile).toHaveBeenCalledOnce();
            expect(gate.canRefineVisibleRaster()).toBe(true);
        } finally {
            gate.clearIdleTimer();
            vi.useRealTimers();
        }
    });

    it('waits for the last zoom packet even when all packets share one anchor epoch', () => {
        vi.useFakeTimers();
        let zooming = true;
        const reconcile = vi.fn();
        const gate = createPdfRasterQualityRefineGate({
            getInteractionEpoch: () => 1,
            getClampedVisibleRefineMode: () => 'input-idle',
            hasActiveTransaction: () => false,
            isZoomGestureActive: () => zooming,
            requestReconcileFrame: reconcile,
        });
        try {
            for (let i = 0; i < 12; i++) {
                vi.advanceTimersByTime(25);
                gate.synchronizeViewportInteractionEpoch();
            }
            zooming = false;
            vi.advanceTimersByTime(110);
            expect(gate.canRefineVisibleRaster()).toBe(false);
            vi.advanceTimersByTime(55);
            expect(reconcile).toHaveBeenCalledOnce();
            expect(gate.canRefineVisibleRaster()).toBe(true);
        } finally {
            gate.clearIdleTimer();
            vi.useRealTimers();
        }
    });

    it('blocks refines during active scroll motion and reconciles immediately on scroll settle without polling delay', async () => {
        let motionActive = true;
        const settle = Promise.withResolvers<void>();
        const waitForScrollSettle = vi.fn((signal: AbortSignal) => {
            if (signal.aborted) {
                return Promise.reject(new DOMException('Aborted', 'AbortError'));
            }
            return new Promise<void>((resolve, reject) => {
                signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
                void settle.promise.then(resolve, reject);
            });
        });
        const reconcile = vi.fn();
        const gate = createPdfRasterQualityRefineGate({
            getInteractionEpoch: () => 1,
            getClampedVisibleRefineMode: () => 'immediate',
            hasActiveTransaction: () => false,
            isScrollMotionActive: () => motionActive,
            waitForScrollSettle,
            requestReconcileFrame: reconcile,
        });
        try {
            expect(gate.canRefineVisibleRaster()).toBe(false);
            // Only one settle waiter is subscribed while scroll remains active.
            expect(waitForScrollSettle).toHaveBeenCalledOnce();
            expect(reconcile).not.toHaveBeenCalled();

            motionActive = false;
            settle.resolve();
            await Promise.resolve();
            await Promise.resolve();

            expect(reconcile).toHaveBeenCalledOnce();
            expect(gate.canRefineVisibleRaster()).toBe(true);
        } finally {
            gate.clearIdleTimer();
        }
    });

    it('aborts a pending scroll-settle refine subscription on clearIdleTimer', async () => {
        const capturedSignals: AbortSignal[] = [];
        const reconcile = vi.fn();
        const gate = createPdfRasterQualityRefineGate({
            getInteractionEpoch: () => 1,
            getClampedVisibleRefineMode: () => 'immediate',
            hasActiveTransaction: () => false,
            isScrollMotionActive: () => true,
            waitForScrollSettle: (signal) => {
                capturedSignals.push(signal);
                return new Promise<void>((_resolve, reject) => {
                    signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
                });
            },
            requestReconcileFrame: reconcile,
        });
        expect(gate.canRefineVisibleRaster()).toBe(false);
        expect(capturedSignals).toHaveLength(1);
        expect(capturedSignals[0]?.aborted).toBe(false);
        gate.clearIdleTimer();
        expect(capturedSignals[0]?.aborted).toBe(true);
        await Promise.resolve();
        expect(reconcile).not.toHaveBeenCalled();
    });

    it('adds a margin of half the visible size around a small visible part', () => {
        const area = resolvePdfDetailArea({
            ...page,
            visible,
            baseDensity: 0.3,
        });
        expect(area).toEqual({
            x0: 3874 / 11920,
            y0: 6315 / 16840,
            x1: 7450 / 11920,
            y1: 7999 / 16840,
        });
    });

    it('clips the region to the page edge', () => {
        const area = resolvePdfDetailArea({
            ...page,
            visible: {
                x0: 0,
                y0: 0.95,
                x1: 0.1,
                y1: 1,
            },
            baseDensity: 0.3,
        });
        expect(area).toEqual({
            x0: 0,
            y0: 15577 / 16840,
            x1: 1788 / 11920,
            y1: 1,
        });
    });

    it('reuses every covered pixel even when the leading margin has run out', () => {
        const painted = { x0: 0.32, y0: 0.36, x1: 0.62, y1: 0.49 };
        const pan = { x0: 0.47, y0: 0.4, x1: 0.62, y1: 0.45 };
        expect(missingRegion(pan, [painted])).toBeNull();
        expect(missingRegion({ ...pan, x1: 0.67 }, [painted])).toEqual({ ...pan, x0: 0.62, x1: 0.67 });
    });

    it('snaps detail regions to integer device-pixel edges on the page grid across DPRs 1..3', () => {
        for (const outputScale of [1, 1.25, 1.5, 2, 2.25, 2.625, 3]) {
            const rawWidth = 595.28 * 10;
            const rawHeight = 841.89 * 10;
            const grid = resolvePdfPagePixelGrid(rawWidth, rawHeight, outputScale);
            const region = resolvePdfDetailArea({
                visible: {
                    x0: 0.313,
                    y0: 0.417,
                    x1: 0.463,
                    y1: 0.471,
                },
                pageWidth: rawWidth,
                pageHeight: rawHeight,
                outputScale,
                budgetPixels: 2 ** 24,
                baseDensity: 0.3,
            });
            expect(region).not.toBeNull();
            if (region) {
                expect(region.x0).toBeLessThanOrEqual(0.313);
                expect(region.y0).toBeLessThanOrEqual(0.417);
                expect(region.x1).toBeGreaterThanOrEqual(0.463);
                expect(region.y1).toBeGreaterThanOrEqual(0.471);
                const edges = [region.x0, region.x1].map((x) => x * grid.pixelWidth);
                for (const edge of [...edges, region.y0 * grid.pixelHeight, region.y1 * grid.pixelHeight]) {
                    expect(Math.round(edge)).toBeCloseTo(edge, 9);
                }
            }
        }
    });

    it('makes no detail when the budget leaves it no sharper than the page raster', () => {
        // The visible part alone exceeds the budget: 0.9 of a 2x A4 page at
        // 1000 % is 1.8e8 device pixels against 1.7e7.
        expect(
            resolvePdfDetailArea({
                ...page,
                visible: {
                    x0: 0,
                    y0: 0,
                    x1: 0.9,
                    y1: 1,
                },
                baseDensity: 0.3,
            }),
        ).toBeNull();
    });

    it('bounds detail margin and density with the shared edge cap as well as area', () => {
        // Tall page edge-clamped to 4,096 px: visible region is 3,200 x 800 device px,
        // so adding a full 0.5 X margin would exceed 4,096 px and degrade density.
        const area = resolvePdfDetailArea({
            visible: { x0: 0.2, y0: 0.4, x1: 0.6, y1: 0.5 },
            pageWidth: 8_000,
            pageHeight: 8_000,
            outputScale: 1,
            budgetPixels: 2 ** 23,
            maxDimension: 4_096,
            baseDensity: 0.512,
        });
        expect(area).not.toBeNull();

        if (area) {
            expect((area.x1 - area.x0) * 8_000).toBeLessThanOrEqual(4_096);
            expect((area.y1 - area.y0) * 8_000).toBeLessThanOrEqual(4_096);
        }

        // If the visible region itself is edge-clamped to the exact same density as the base,
        // detail offers no sharpness gain and is skipped.
        expect(
            resolvePdfDetailArea({
                visible: { x0: 0, y0: 0, x1: 1, y1: 0.5 },
                pageWidth: 8_000,
                pageHeight: 1_000,
                outputScale: 1,
                budgetPixels: 2 ** 23,
                maxDimension: 4_096,
                baseDensity: 4_096 / 8_000,
            }),
        ).toBeNull();
    });

    it('keeps resolveBoundedRasterDimensions consistent across zoom steps under area and edge caps', () => {
        const at4x = resolveBoundedRasterDimensions({
            width: 1_600,
            height: 6_400,
            maxPixels: 2 ** 23,
            maxDimension: 4_096,
        });
        const at8x = resolveBoundedRasterDimensions({
            width: 3_200,
            height: 12_800,
            maxPixels: 2 ** 23,
            maxDimension: 4_096,
        });

        expect(at4x).toMatchObject({ width: 1_024, height: 4_096, pixels: 4_194_304, wasClamped: true });
        expect(at8x).toMatchObject({ width: 1_024, height: 4_096, pixels: 4_194_304, wasClamped: true });
        expect(at8x.scale).toBeCloseTo(4_096 / 12_800, 6);
    });

    it('keeps viewport detail active for edge-clamped DjVu-derived PDFs and drops it once base covers source pixels', () => {
        const viewerContainer = document.createElement('div');
        Object.defineProperties(viewerContainer, {
            clientLeft: { value: 0 },
            clientTop: { value: 0 },
            clientWidth: { value: 1_000 },
            clientHeight: { value: 1_000 },
            getBoundingClientRect: {
                value: () => ({ left: 0, top: 0, right: 1_000, bottom: 1_000, width: 1_000, height: 1_000 }),
            },
        });
        const pageContainer = document.createElement('div');
        const pageCanvas = document.createElement('div');
        pageCanvas.className = 'page_canvas';
        Object.defineProperty(pageContainer, 'getBoundingClientRect', {
            value: () => ({ left: 0, top: 0, right: 4_000, bottom: 10_000, width: 4_000, height: 10_000 }),
        });
        const detailHost = document.createElement('div');
        pageContainer.append(pageCanvas, detailHost);
        const pageResources = createPdfPageResources();
        const pageNumber = requirePageNumber(1);
        const setDemand = vi.fn();
        const scheduler = cast<IPdfPageRasterScheduler>({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: null },
            setDemand,
            invalidate: vi.fn(),
            cancelSource: vi.fn(async () => {}),
            releaseSource: vi.fn(async () => {}),
        });
        const baseCanvas = document.createElement('canvas');
        baseCanvas.width = 1_638;
        baseCanvas.height = 4_096;
        const job = cast<Parameters<typeof pageResources.want>[1]>({
            requestId: 1,
            demand: {
                pageNumber,
                renderKey: 'base:1',
                lane: 'viewport-visible',
                ordinal: 0,
                estimatedPixels: 1_638 * 4_096,
                retention: 'render-cache',
                documentFence: scheduler.documentFence,
                consumerGeneration: 1,
            },
            rasterIdentity: 'base',
            rasterState: 'current',
            renderOptions: {},
            targetOutputScale: 1,
            targetScale: 4,
            targetViewRotation: 0,
        });
        pageResources.want(pageNumber, job);
        // Source DjVu image is 2,000 x 5,000 = 10,000,000 px (below 16M settledMaxCanvasPixels),
        // but base was edge-clamped at 4,096 px (grantedPixels = 6,709,248 < 10,000,000).
        pageResources.publish(pageNumber, job!, {
            render: cast({ canvas: baseCanvas }),
            quality: {
                requestedPixels: 4_000 * 10_000,
                grantedPixels: 1_638 * 4_096,
                pixelScaleFactor: 4_096 / 10_000,
                wasClamped: true,
                intent: 'settled',
            },
            container: pageContainer,
            documentToken: 'doc',
            version: 1,
            layers: 'canvas-only',
        });

        let sourceMaxPixels = 10_000_000;
        const detail = createPdfDetailRaster({
            sourceId: 'detail-test',
            budgetPixels: 4_194_304,
            settledMaxCanvasPixels: 16_777_216,
            maxCanvasDimension: 4_096,
            canvasRenderer: cast<ReturnType<typeof usePdfCanvasRenderer>>({
                cleanupCanvasRenderResult: vi.fn(),
                prepareCanvasRender: vi.fn(),
            }),
            pageResources,
            viewerContainer: ref(viewerContainer),
            isActive: ref(true),
            getScheduler: () => scheduler,
            getDocument: () => ({ id: 'doc' }),
            getAnnotationSignature: () => '',
            canPaintFirst: () => false,
            onPresented: vi.fn(),
            getMountedTarget: () => ({ container: pageContainer, detailHost }),
            getScale: () => 4,
            getOutputScale: () => 1,
            getRotation: () => 0,
            getHiddenAnnotationIds: () => new Set(),
            getSourceMaxPixels: () => sourceMaxPixels,
            isCommittedVisual: () => true,
            canStartWork: () => true,
            requestReconcileFrame: vi.fn(),
        });

        detail.reconcile([pageNumber], true);
        expect(setDemand).toHaveBeenCalledTimes(1);
        expect(setDemand.mock.calls[0]?.[0].input).toHaveLength(1);

        // Once the committed base already holds all source pixels, detail is skipped.
        sourceMaxPixels = 1_638 * 4_096;
        detail.reconcile([pageNumber], true);
        expect(setDemand).toHaveBeenCalledTimes(2);
        expect(setDemand.mock.calls[1]?.[0].input).toEqual([]);
    });

    it('skips detail-first pre-emption for small unclamped edge-sliver pages while keeping it for large sheets', () => {
        const viewerContainer = document.createElement('div');
        Object.defineProperties(viewerContainer, {
            clientLeft: { value: 0 },
            clientTop: { value: 0 },
            clientWidth: { value: 390 },
            clientHeight: { value: 844 },
            getBoundingClientRect: {
                value: () => ({ left: 0, top: 0, right: 390, bottom: 844, width: 390, height: 844 }),
            },
        });
        const pageContainer = document.createElement('div');
        const pageCanvas = document.createElement('div');
        pageCanvas.className = 'page_canvas';
        const detailHost = document.createElement('div');
        pageContainer.append(pageCanvas, detailHost);
        viewerContainer.append(pageContainer);
        document.body.append(viewerContainer);

        const setDemand = vi.fn();
        const scheduler: IPdfPageRasterScheduler = {
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-1' },
            setDemand,
            request: vi.fn(),
            invalidate: vi.fn(),
            cancelSource: vi.fn(async () => {}),
            releaseSource: vi.fn(async () => {}),
            snapshot: vi.fn(),
            dispose: vi.fn(async () => {}),
        };
        const pageNumber = requirePageNumber(4, 10);
        const pageResources = createPdfPageResources();
        let rect = { left: 0, top: 760, right: 390, bottom: 1038, width: 390, height: 278 };
        Object.defineProperty(pageContainer, 'getBoundingClientRect', {
            value: () => rect,
        });

        const detail = createPdfDetailRaster({
            sourceId: 'detail-sliver-test',
            budgetPixels: 16_777_216,
            settledMaxCanvasPixels: 33_554_432,
            maxCanvasDimension: 4_096,
            canvasRenderer: cast<ReturnType<typeof usePdfCanvasRenderer>>({
                cleanupCanvasRenderResult: vi.fn(),
                prepareCanvasRender: vi.fn(),
            }),
            pageResources,
            viewerContainer: ref(viewerContainer),
            isActive: ref(true),
            getScheduler: () => scheduler,
            getDocument: () => ({ id: 'doc' }),
            getAnnotationSignature: () => '',
            canPaintFirst: () => true,
            onPresented: vi.fn(),
            getMountedTarget: () => ({ container: pageContainer, detailHost }),
            getScale: () => 0.5,
            getOutputScale: () => 3,
            getRotation: () => 0,
            getHiddenAnnotationIds: () => new Set(),
            getSourceMaxPixels: () => null,
            isCommittedVisual: () => false,
            canStartWork: () => true,
            requestReconcileFrame: vi.fn(),
        });

        // A small 390x278 @ 3x (0.98 MP) edge sliver must not schedule a viewport-detail pre-empt pass.
        detail.reconcile([pageNumber], true);
        expect(setDemand).toHaveBeenCalledTimes(1);
        expect(setDemand.mock.calls[0]?.[0].input).toEqual([]);

        // A tall zoomed sheet (420x7000 @ 3x >> 4 MP) still schedules detail-first for its visible window.
        rect = { left: 0, top: 0, right: 420, bottom: 7000, width: 420, height: 7000 };
        detail.reconcile([pageNumber], true);
        expect(setDemand).toHaveBeenCalledTimes(2);
        expect(setDemand.mock.calls[1]?.[0].input).toHaveLength(1);
    });
});

describe('coverage of the visible PDF page', () => {
    it('keeps the first compositor pan sharp across a fully painted margin', () => {
        const visible = { x0: 0.35, y0: 0.4, x1: 0.65, y1: 0.6 };
        const painted = [
            { x0: 0.3, x1: 0.7, y0: 0.2, y1: 0.35 },
            { x0: 0.7, x1: 0.9, y0: 0.2, y1: 0.8 },
            { x0: 0.1, x1: 0.3, y0: 0.2, y1: 0.8 },
            { x0: 0.3, x1: 0.7, y0: 0.35, y1: 0.65 },
        ];
        expect(coveredWindow(visible, painted)).toEqual({ x0: 0.1, x1: 0.9, y0: 0.2, y1: 0.65 });
    });

    it('allows a native scroll across adjacent strips but stops before an unpainted corner', () => {
        const center = { x0: 0.25, x1: 0.55, y0: 0.25, y1: 0.55 };
        const painted = [
            { x0: 0.1, x1: 0.6, y0: 0.15, y1: 0.85 },
            { x0: 0.6, x1: 1, y0: 0.15, y1: 0.6 },
        ];
        const window = coveredWindow(center, painted)!;
        expect(missingRegion(window, painted)).toBeNull();
        expect(missingRegion(center, [window])).toBeNull();
        const across = { ...center, x0: 0.45, x1: 0.75 };
        expect(coveredWindow(across, painted)).toEqual({ x0: 0.1, x1: 1, y0: 0.15, y1: 0.6 });
        expect(coveredWindow({ ...across, y1: 0.61 }, painted)).toBeNull();
        expect(coveredWindow(center, [])).toBeNull();
    });

    it('keeps painted strips on reversals and fills real gaps between them', () => {
        const first = { x0: 0, x1: 0.4, y0: 0, y1: 0.5 };
        const moved = { ...first, x0: 0.25, x1: 0.65 };
        const strip = missingRegion(moved, [first])!;
        expect(strip).toEqual({ ...moved, x0: first.x1 });
        expect(missingRegion(first, [strip, first])).toBeNull();
        expect(missingRegion(moved, [first, strip])).toBeNull();
        const lower = { ...moved, y0: 0.25, y1: 0.75 };
        expect(missingRegion(lower, [first, strip])).toEqual({ ...lower, y0: first.y1 });
        const gap = { x0: 0.4, x1: 0.45, y0: 0.2, y1: 0.4 };
        const neighbors = [first, { ...strip, x0: gap.x1 }, { ...strip, y1: gap.y0 }, { ...strip, y0: gap.y1 }];
        expect(missingRegion(moved, neighbors)).toEqual(gap);
        expect(missingRegion(moved, [...neighbors, gap])).toBeNull();
    });
});
