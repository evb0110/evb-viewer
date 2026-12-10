// @vitest-environment happy-dom

import {ref} from 'vue';
import {describe, expect, it, vi} from 'vitest';
import {requirePageNumber} from '@contracts/pageNumbers';
import {resolveBoundedRasterDimensions} from '@app/modules/document-viewer/public';
import {createPdfDetailRaster, resolvePdfDetailArea} from '@app/modules/pdf-viewer/runtime/sessions/createPdfDetailRaster';
import {createPdfPageResources} from '@app/modules/pdf-viewer/runtime/rendering/pdfPageResources';
import type {IPdfPageRasterScheduler} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import type {usePdfCanvasRenderer} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';
import {cast} from '@tests/helpers/cast';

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
    it('adds a margin of half the visible size around a small visible part', () => {
        const area = resolvePdfDetailArea({
            ...page,
            visible,
            baseDensity: 0.3,
            current: null,
        });
        expect(area).toEqual({
            x0: 0.325,
            y0: 0.375,
            x1: 0.625,
            y1: 0.475,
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
            current: null,
        });
        expect(area).toEqual({
            x0: 0,
            y0: 0.925,
            x1: 0.15,
            y1: 1,
        });
    });

    it('re-centres once the margin ahead of a pan falls under a third of the one behind', () => {
        expect(
            resolvePdfDetailArea({
                ...page,
                visible: {
                    x0: 0.47,
                    y0: 0.4,
                    x1: 0.62,
                    y1: 0.45,
                },
                baseDensity: 0.3,
                current: {
                    x0: 0.325,
                    y0: 0.375,
                    x1: 0.625,
                    y1: 0.475,
                },
            }),
        ).toEqual({
            x0: 0.395,
            y0: 0.375,
            x1: 0.695,
            y1: 0.475,
        });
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
                current: null,
            }),
        ).toBeNull();
    });

    it('bounds detail margin and density with the shared edge cap as well as area', () => {
        // Tall page edge-clamped to 4,096 px: visible region is 3,200 x 800 device px,
        // so adding a full 0.5 X margin would exceed 4,096 px and degrade density.
        const area = resolvePdfDetailArea({
            visible: {x0: 0.2, y0: 0.4, x1: 0.6, y1: 0.5},
            pageWidth: 8_000,
            pageHeight: 8_000,
            outputScale: 1,
            budgetPixels: 2 ** 23,
            maxDimension: 4_096,
            baseDensity: 0.512,
            current: null,
        });
        expect(area).not.toBeNull();
        expect(area).not.toBe('current');
        if (area && area !== 'current') {
            expect((area.x1 - area.x0) * 8_000).toBeLessThanOrEqual(4_096);
            expect((area.y1 - area.y0) * 8_000).toBeLessThanOrEqual(4_096);
        }

        // If the visible region itself is edge-clamped to the exact same density as the base,
        // detail offers no sharpness gain and is skipped.
        expect(
            resolvePdfDetailArea({
                visible: {x0: 0, y0: 0, x1: 1, y1: 0.5},
                pageWidth: 8_000,
                pageHeight: 1_000,
                outputScale: 1,
                budgetPixels: 2 ** 23,
                maxDimension: 4_096,
                baseDensity: 4_096 / 8_000,
                current: null,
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

        expect(at4x).toMatchObject({width: 1_024, height: 4_096, pixels: 4_194_304, wasClamped: true});
        expect(at8x).toMatchObject({width: 1_024, height: 4_096, pixels: 4_194_304, wasClamped: true});
        expect(at8x.scale).toBeCloseTo(4_096 / 12_800, 6);
    });

    it('keeps viewport detail active for edge-clamped DjVu-derived PDFs and drops it once base covers source pixels', () => {
        const viewerContainer = document.createElement('div');
        Object.defineProperties(viewerContainer, {
            clientLeft: {value: 0},
            clientTop: {value: 0},
            clientWidth: {value: 1_000},
            clientHeight: {value: 1_000},
            getBoundingClientRect: {
                value: () => ({left: 0, top: 0, right: 1_000, bottom: 1_000, width: 1_000, height: 1_000}),
            },
        });
        const pageContainer = document.createElement('div');
        const pageCanvas = document.createElement('div');
        pageCanvas.className = 'page_canvas';
        Object.defineProperty(pageCanvas, 'getBoundingClientRect', {
            value: () => ({left: 0, top: 0, right: 4_000, bottom: 10_000, width: 4_000, height: 10_000}),
        });
        const detailHost = document.createElement('div');
        pageContainer.append(pageCanvas, detailHost);
        const pageResources = createPdfPageResources();
        const pageNumber = requirePageNumber(1);
        const setDemand = vi.fn();
        const scheduler = cast<IPdfPageRasterScheduler>({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: null},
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
            render: cast({canvas: baseCanvas}),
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
            getScheduler: () => scheduler,
            getDocument: () => ({id: 'doc'}),
            getMountedTarget: () => ({container: pageContainer, detailHost}),
            getScale: () => 4,
            getOutputScale: () => 1,
            getRotation: () => 0,
            getHiddenAnnotationIds: () => new Set(),
            getSourceMaxPixels: () => sourceMaxPixels,
            isCommittedVisual: () => true,
            canStartWork: () => true,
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
});
