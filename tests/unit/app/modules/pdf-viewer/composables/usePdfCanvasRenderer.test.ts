import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Ref } from 'vue';
import type { IPdfPage, TPdfPageRenderOptions } from '@app/types/pdfDocument';
import type { IPdfLayerRenderResult } from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import { AnnotationMode } from '@app/types/pdfDocument';
import {
    isNativeCanvas2dContextLost,
    tryDownsamplePdfDrawing,
    usePdfCanvasRenderer,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';
import { resolvePdfPagePixelGrid } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { cast } from '@tests/helpers/cast';

const DEFAULT_VIEWPORT = {
    width: 200,
    height: 100,
    userUnit: 1,
    rawDims: {
        pageWidth: 200,
        pageHeight: 100,
    },
};

function createCanvas() {
    return {
        width: 0,
        height: 0,
        style: {
            setProperty(property: string, value: string) {
                Reflect.set(this, property, value);
            },
        } as CSSStyleDeclaration,
        getContext: vi.fn(() => ({})),
        remove: vi.fn(),
        setAttribute: vi.fn(),
    };
}

function installCanvasDocument(canvas = createCanvas()) {
    const createElement = vi.fn(() => canvas);
    (globalThis as Record<string, unknown>).document = Object.assign(new EventTarget(), {
        createElement,
        visibilityState: 'visible',
    });
    return {
        canvas,
        createElement,
    };
}

function createPdfPage<T extends Record<string, unknown>>(overrides?: T) {
    const renderTask = {
        cancel: vi.fn(),
        promise: Promise.resolve(),
    };
    return {
        pageNumber: 1,
        getViewport: vi.fn(() => DEFAULT_VIEWPORT),
        getOperatorList: vi.fn(async () => ({
            fnArray: [],
            argsArray: [],
        })),
        render: vi.fn((_context: Record<string, unknown>) => renderTask),
        ...overrides,
    };
}

async function renderScenario({
    outputScale = 1,
    rendererOptions = {},
    renderOptions,
    viewport = DEFAULT_VIEWPORT,
    zoom = 1,
}: {
    outputScale?: number | Ref<number>;
    rendererOptions?: Omit<Parameters<typeof usePdfCanvasRenderer>[0], 'outputScale'>;
    renderOptions?: Parameters<ReturnType<typeof usePdfCanvasRenderer>['renderCanvas']>[2];
    viewport?: typeof DEFAULT_VIEWPORT;
    zoom?: number;
} = {}) {
    const { canvas } = installCanvasDocument();
    const pdfPage = createPdfPage({ getViewport: vi.fn(() => viewport) });
    const renderer = usePdfCanvasRenderer({
        outputScale,
        ...rendererOptions,
    });
    const result = await renderer.renderCanvas(pdfPage as never, zoom, renderOptions);
    return {
        canvas,
        pdfPage,
        renderer,
        result,
    };
}

describe('usePdfCanvasRenderer', () => {
    afterEach(() => {
        vi.restoreAllMocks();
        delete (globalThis as Record<string, unknown>).document;
    });

    it.each([
        [
            'invalid viewport size',
            {
                width: Infinity,
                height: Infinity,
            },
        ],
        [
            'invalid canvas scale',
            {
                width: Number.MAX_VALUE,
                height: Number.MAX_VALUE,
            },
        ],
    ] as const)('rejects a permanent %s instead of discarding the attempt', async (reason, dimensions) => {
        installCanvasDocument();
        const page = createPdfPage({
            getViewport: () => ({
                ...DEFAULT_VIEWPORT,
                ...dimensions,
            }),
        });
        const renderer = usePdfCanvasRenderer({ outputScale: 2 });
        await expect(renderer.prepareCanvasRender(page as never, 1)).rejects.toThrow(reason);
    });

    it('rejects a missing 2D context and releases its reserved surface', async () => {
        const { canvas } = installCanvasDocument();
        canvas.getContext.mockReturnValue(null as never);
        const release = vi.fn();
        const renderer = usePdfCanvasRenderer({ outputScale: 1 });
        await expect(renderer.prepareCanvasRender(createPdfPage() as never, 1, { reserveSurface: () => ({ release }) })).rejects.toThrow(
            '2D context',
        );
        expect(release).toHaveBeenCalledOnce();
    });

    it('awaits the canonical projection before painting annotation appearances', async () => {
        installCanvasDocument();
        const prepared = Promise.withResolvers<undefined>();
        const started = Promise.withResolvers<undefined>();
        const pdfPage = createPdfPage({ getOperatorList: vi.fn() });
        const renderer = usePdfCanvasRenderer({
            outputScale: 1,
            prepareAnnotations: async () => {
                started.resolve(undefined);
                await prepared.promise;
            },
        });
        const raster = renderer.renderCanvas(pdfPage as never, 1);
        try {
            await started.promise;
            expect(pdfPage.render).not.toHaveBeenCalled();
            prepared.resolve(undefined);
            const result = await raster;
            expect(result?.paintsAnnotations).toBe(true);
            expect(pdfPage.render).toHaveBeenCalledWith(expect.objectContaining({ annotationMode: AnnotationMode.ENABLE }));
        } finally {
            prepared.resolve(undefined);
            await raster;
        }
    });

    it('applies the settled-render default canvas pixel budget', async () => {
        const { canvas, result } = await renderScenario({
            outputScale: 2,
            rendererOptions: { defaultMaxCanvasPixels: 20_000 },
        });

        expect(canvas.width).toBe(200);
        expect(canvas.height).toBe(100);
        expect(canvas.style.width).toBeUndefined();
        expect(canvas.style.height).toBeUndefined();
        expect(canvas.getContext).toHaveBeenCalledWith('2d', { alpha: false });
        expect(result).toMatchObject({
            requestedPixels: 80_000,
            grantedPixels: 20_000,
            pixelScaleFactor: 0.5,
            wasClamped: true,
        });
    });

    it('never exceeds a strict canvas budget after axis rounding', async () => {
        const { canvas, result } = await renderScenario({
            viewport: {
                width: 1_690,
                height: 2_187,
                userUnit: 1,
                rawDims: {
                    pageWidth: 1_690,
                    pageHeight: 2_187,
                },
            },
            renderOptions: { maxCanvasPixels: 2_500_000 },
        });

        expect(result?.grantedPixels).toBeLessThanOrEqual(2_500_000);
        expect(canvas.width * canvas.height).toBeLessThanOrEqual(2_500_000);
    });

    it.each([
        {
            name: 'the Georgievsky raster page under high zoom and DPR',
            rendererOptions: { defaultMaxCanvasPixels: 64_000_000 },
            renderOptions: { sourceMaxPixels: 1293 * 1966 },
            outputScale: 2,
            zoom: 6,
            viewport: {
                width: 1861.92,
                height: 2831.04,
                userUnit: 1,
                rawDims: {
                    pageWidth: 310.32,
                    pageHeight: 471.84,
                },
            },
            expectedCanvas: [1293, 1966],
            expectedResult: {
                requestedPixels: 21_085_288,
                grantedPixels: 2_542_038,
                wasClamped: true,
            },
        },
    ])('caps $name at source pixels', async ({ expectedCanvas, expectedResult, ...scenario }) => {
        const { canvas, result } = await renderScenario(scenario);

        expect([canvas.width, canvas.height]).toEqual(expectedCanvas);
        expect(result).toMatchObject(expectedResult);
    });

    describe('across zoom steps over the canvas cap', () => {
        const a4AtZoom = (zoom: number) => ({
            width: 595.28 * zoom,
            height: 841.89 * zoom,
            userUnit: 1,
            rawDims: {
                pageWidth: 595.28,
                pageHeight: 841.89,
            },
        });
        const renderOptions = { maxCanvasPixels: 2 ** 24 };

        it('bounds the first large drawing backdrop at a saved high zoom without limiting the sharp region', async () => {
            installCanvasDocument();
            const page = createPdfPage({ largeContentSpan: true, getViewport: vi.fn(() => a4AtZoom(10)) });
            const renderer = usePdfCanvasRenderer({ outputScale: 2, defaultMaxCanvasPixels: 2 ** 26 });
            const base = await renderer.renderCanvas(page as never, 10);
            expect(base?.preferDetail).toBe(true);
            expect(base?.wasClamped).toBe(true);
            expect(base!.grantedPixels).toBeLessThanOrEqual(2 ** 24);
            expect(base!.grantedPixels).toBeGreaterThan(16_000_000);
            const detail = await renderer.renderCanvas(page as never, 10, {
                region: { area: { x0: 0, y0: 0, x1: 0.35, y1: 0.35 }, base: base! },
            });
            expect(detail!.grantedPixels).toBeGreaterThan(2 ** 24);
            expect(detail?.wasClamped).toBe(false);
        });

        it('keeps an expensive page as the zoom backdrop and charges only the pixels it actually holds', async () => {
            const clock = vi.spyOn(performance, 'now').mockReturnValue(0);
            const { canvas } = installCanvasDocument();
            const page = createPdfPage({ getViewport: vi.fn(() => a4AtZoom(1)) });
            const renderer = usePdfCanvasRenderer({ outputScale: 2 });
            const first = await renderer.prepareCanvasRender(page as never, 1, renderOptions);
            const paint = first!.startRender();
            clock.mockReturnValue(1200);
            await paint.promise;
            const pixels = canvas.width * canvas.height;
            page.getViewport.mockReturnValue(a4AtZoom(2));
            const larger = await renderer.renderCanvas(page as never, 2, { ...renderOptions, reuseCanvasOf: first! });
            expect(page.render).toHaveBeenCalledOnce();
            expect(larger?.canvas).toBe(canvas);
            expect(larger?.grantedPixels).toBe(pixels);
            expect(larger?.requestedPixels).toBeGreaterThan(3.9 * pixels);
            expect(larger?.pixelScaleFactor).toBeCloseTo(0.5, 2);
            expect(larger?.scaleX).toBe(canvas.width / a4AtZoom(2).width);
            expect(larger?.wasClamped).toBe(true);
            page.getViewport.mockReturnValue(a4AtZoom(0.8));
            const smaller = await renderer.renderCanvas(page as never, 0.8, { ...renderOptions, reuseCanvasOf: larger! });
            expect(page.render).toHaveBeenCalledOnce();
            expect(smaller?.grantedPixels).toBe(pixels);
            expect(smaller?.wasClamped).toBe(false);
            expect(smaller?.pixelScaleFactor).toBe(1);
            const bounded = await renderer.renderCanvas(page as never, 0.8, { maxCanvasPixels: pixels / 2, reuseCanvasOf: smaller! });
            expect(page.render).toHaveBeenCalledTimes(2);
            expect(bounded!.grantedPixels).toBeLessThanOrEqual(pixels / 2);
        });

        it('keeps painting a new full-resolution canvas on ordinary zooms', async () => {
            const { pdfPage, renderer, result } = await renderScenario({ viewport: a4AtZoom(1), outputScale: 2 });
            pdfPage.getViewport.mockReturnValue(a4AtZoom(2));
            const larger = await renderer.renderCanvas(pdfPage as never, 2, { ...renderOptions, reuseCanvasOf: result! });
            expect(pdfPage.render).toHaveBeenCalledTimes(2);
            expect(larger?.wasClamped).toBe(false);
        });

        it('keeps the clamped canvas size of the page shape and cap', async () => {
            // Rounding the requested axes first gave a US Letter page 3601x4659
            // at 600 % and 3600x4660 at 601 %.
            const sizes = new Set<string>();
            for (const zoom of [6, 6.01, 6.06, 9.75]) {
                const { canvas } = await renderScenario({
                    outputScale: 2,
                    renderOptions,
                    viewport: {
                        width: 612 * zoom,
                        height: 792 * zoom,
                        userUnit: 1,
                        rawDims: {
                            pageWidth: 612,
                            pageHeight: 792,
                        },
                    },
                    zoom,
                });
                sizes.add(`${String(canvas.width)}x${String(canvas.height)}`);
            }
            expect([...sizes]).toEqual(['3601x4659']);
        });

        it('reuses the committed canvas unpainted when the clamped size is equal', async () => {
            const {
                pdfPage,
                renderer,
                result: committed,
            } = await renderScenario({
                outputScale: 2,
                renderOptions,
                viewport: a4AtZoom(9.75),
                zoom: 9.75,
            });
            pdfPage.getViewport.mockReturnValue(a4AtZoom(10));
            pdfPage.render.mockClear();
            const prepared = await renderer.prepareCanvasRender(pdfPage as never, 10, {
                ...renderOptions,
                reuseCanvasOf: committed!,
            });
            await prepared?.startRender().promise;

            expect(prepared?.canvas).toBe(committed?.canvas);
            expect(pdfPage.render).not.toHaveBeenCalled();
            expect(prepared).toMatchObject({
                totalScaleFactor: 10,
                wasClamped: true,
                scaleX: 3444 / 5952.8,
            });
        });
    });

    it.each([false])('bounds the long canvas axis (landscape=%s)', async (landscape) => {
        const viewport = {
            ...DEFAULT_VIEWPORT,
            width: landscape ? 36_000 : 180,
            height: landscape ? 180 : 36_000,
        };
        const { canvas, result } = await renderScenario({
            viewport,
            outputScale: 2,
            rendererOptions: { defaultMaxCanvasPixels: 2 ** 25 },
        });
        expect([canvas.width, canvas.height]).toEqual(landscape ? [16_384, 82] : [82, 16_384]);
        expect(result).toMatchObject({
            requestedPixels: 25_920_000,
            wasClamped: true,
        });
        expect(result?.pixelScaleFactor).toBeCloseTo(16_384 / 72_000, 12);
        expect(result?.grantedPixels).toBe(canvas.width * canvas.height);
    });

    it('bounds region canvases even without an area cap and keeps their exact transform', async () => {
        const { canvas } = installCanvasDocument();
        const page = createPdfPage({
            getViewport: () => ({
                ...DEFAULT_VIEWPORT,
                width: 360,
                height: 72_000,
            }),
        });
        const renderer = usePdfCanvasRenderer({ outputScale: 2 });
        const result = await renderer.renderCanvas(page as never, 5, {
            region: {
                area: {
                    x0: 0.25,
                    y0: 0.25,
                    x1: 0.75,
                    y1: 0.75,
                },
                base: cast({}),
            },
        });
        expect([canvas.width, canvas.height]).toEqual([82, 16_384]);
        expect(result?.wasClamped).toBe(true);
        expect(page.render.mock.calls[0]?.[0].transform).toEqual([82 / 180, 0, 0, 16_384 / 36_000, -41, -8_192]);
    });

    it('cleans the prepared page canvas when renderCanvas fails before mounting', async () => {
        const { canvas } = installCanvasDocument();
        const renderError = new Error('cancelled');
        const pdfPage = createPdfPage({
            render: vi.fn(() => ({
                cancel: vi.fn(),
                promise: Promise.reject(renderError),
            })),
        });

        const renderer = usePdfCanvasRenderer({ outputScale: 1 });

        await expect(renderer.renderCanvas(pdfPage as never, 1)).rejects.toBe(renderError);
        expect([canvas.width, canvas.height]).toEqual([0, 0]);
        expect(canvas.remove).toHaveBeenCalled();
    });

    it('reclaims the page canvas and reservation on discard and never reuses an unpainted raster', async () => {
        const created: Array<ReturnType<typeof createCanvas>> = [];
        const createElement = vi.fn(() => {
            const nextCanvas = createCanvas();
            created.push(nextCanvas);
            return nextCanvas;
        });
        (globalThis as Record<string, unknown>).document = Object.assign(new EventTarget(), {
            createElement,
            visibilityState: 'visible',
        });
        const release = vi.fn();
        const page = createPdfPage({ largeContentSpan: true });
        const renderer = usePdfCanvasRenderer({ outputScale: 1 });
        const prepared = await renderer.prepareCanvasRender(page as never, 1, {
            reserveSurface: () => ({ release }),
        });
        expect(prepared).not.toBeNull();
        expect(prepared?.preferDetail).toBe(true);
        expect(prepared?.paintCompleted).toBe(false);
        expect('annotationCanvasMap' in prepared!).toBe(false);

        // An unpainted raster is never reused even when preferDetail matches.
        const next = await renderer.prepareCanvasRender(page as never, 1, {
            reuseCanvasOf: prepared!,
        });
        expect(next?.canvas).not.toBe(prepared!.canvas);
        expect(createElement).toHaveBeenCalledTimes(2);
        await next!.startRender().promise;
        expect(next?.paintCompleted).toBe(true);
        expect(page.render).toHaveBeenCalledTimes(1);

        // Once painted, the same raster can be reused without painting again.
        const reused = await renderer.prepareCanvasRender(page as never, 1, {
            reuseCanvasOf: next!,
        });
        expect(reused?.canvas).toBe(next!.canvas);
        expect(reused?.paintCompleted).toBe(true);
        await reused!.startRender().promise;
        expect(page.render).toHaveBeenCalledTimes(1);

        renderer.cleanupCanvasRenderResult(prepared!);
        expect([created[0]!.width, created[0]!.height]).toEqual([0, 0]);
        expect(created[0]!.remove).toHaveBeenCalled();
        expect(release).toHaveBeenCalledOnce();
        renderer.cleanupCanvasRenderResult(next!);
    });

    it('downsamples a large unannotated drawing only when paintCompleted is true', () => {
        const drawImage = vi.fn();
        const targetContext = { imageSmoothingQuality: 'low', drawImage };
        const targetCanvas = { width: 100, height: 50, getContext: vi.fn(() => targetContext) };
        const sourceCanvas = { width: 400, height: 200, getContext: vi.fn(() => ({})) };
        const page = cast<IPdfPage>({ pageNumber: 1, largeContentSpan: true, hasAnnotations: false });
        const targetOptions = cast<TPdfPageRenderOptions>({
            canvas: targetCanvas,
            canvasContext: targetContext,
            viewport: { rotation: 0 },
        });
        const baseSource = cast<IPdfLayerRenderResult>({
            canvas: sourceCanvas,
            viewport: { rotation: 0 },
            paintCompleted: false,
        });

        expect(tryDownsamplePdfDrawing(page, baseSource, targetOptions)).toBeNull();
        expect(drawImage).not.toHaveBeenCalled();

        const paintedSource = cast<IPdfLayerRenderResult>({
            canvas: sourceCanvas,
            viewport: { rotation: 0 },
            paintCompleted: true,
        });
        const task = tryDownsamplePdfDrawing(page, paintedSource, targetOptions);
        expect(task).not.toBeNull();
        expect(drawImage).toHaveBeenCalledWith(sourceCanvas, 0, 0, 100, 50);
    });

    // PDF.js matches hiddenAnnotationIds against the ids getAnnotations()
    // reports, so every form the store holds reaches it in that one form.
    it('asks PDF.js to leave the hidden annotations out, in its own id form', async () => {
        installCanvasDocument();
        const pdfPage = createPdfPage({
            render: vi.fn(() => ({
                cancel: vi.fn(),
                promise: Promise.resolve(),
            })),
        });
        const renderer = usePdfCanvasRenderer({ outputScale: 1 });

        await renderer.renderCanvas(pdfPage as never, 1, { hiddenAnnotationIds: new Set(['12R0', '7 0 R', '']) });
        await renderer.renderCanvas(pdfPage as never, 1, { hiddenAnnotationIds: new Set() });

        expect(pdfPage.render).toHaveBeenCalledTimes(2);
        const renderContexts = cast<Array<[Record<string, unknown>]>>(pdfPage.render.mock.calls);
        expect(renderContexts[0]?.[0]).toEqual(
            expect.objectContaining({
                annotationMode: AnnotationMode.ENABLE,
                hiddenAnnotationIds: new Set(['12R', '7R']),
            }),
        );
        expect(renderContexts[1]?.[0]).not.toHaveProperty('hiddenAnnotationIds');
    });

    it('does not allocate a canvas when preparation is aborted', async () => {
        const { createElement } = installCanvasDocument();
        const abortController = new AbortController();
        const pdfPage = createPdfPage({
            pageNumber: 4,
            render: vi.fn(),
        });
        const renderer = usePdfCanvasRenderer({ outputScale: 1 });
        const preparePromise = renderer.prepareCanvasRender(pdfPage as never, 1, {
            hiddenAnnotationIds: new Set(['12R0']),
            pageRenderCoordination: {
                owner: 'viewer',
                priority: 100,
                signal: abortController.signal,
                shouldContinue: () => !abortController.signal.aborted,
            },
        });

        await Promise.resolve();
        abortController.abort();

        await expect(preparePromise).resolves.toBeNull();
        expect(createElement).not.toHaveBeenCalled();
        expect(pdfPage.render).not.toHaveBeenCalled();
        expect(pdfPage.getOperatorList).not.toHaveBeenCalled();
    });

    it('returns null and releases reservation when a newly acquired 2D context is already lost', async () => {
        const canvas = createCanvas();
        canvas.getContext.mockReturnValue({ isContextLost: () => true });
        installCanvasDocument(canvas);
        const release = vi.fn();
        const renderer = usePdfCanvasRenderer({ outputScale: 1 });

        await expect(
            renderer.prepareCanvasRender(createPdfPage() as never, 1, { reserveSurface: () => ({ release }) }),
        ).resolves.toBeNull();
        expect(release).toHaveBeenCalledOnce();
        expect(canvas.width).toBe(0);
        expect(canvas.height).toBe(0);
    });

    it('creates opaque 2D contexts for whole-page and detail renders while keeping context-loss probes side-effect-free', async () => {
        const whole = await renderScenario({ outputScale: 2 });
        expect(whole.canvas.getContext).toHaveBeenCalledWith('2d', { alpha: false });

        const detail = await renderScenario({
            outputScale: 2,
            renderOptions: {
                region: {
                    area: { x0: 0.25, y0: 0.25, x1: 0.75, y1: 0.75 },
                    base: cast({}),
                },
            },
        });
        expect(detail.canvas.getContext).toHaveBeenCalledWith('2d', { alpha: false });

        const probeCanvas = createCanvas();
        probeCanvas.getContext.mockReturnValue({ isContextLost: () => false });
        expect(isNativeCanvas2dContextLost(probeCanvas as never)).toBe(false);
        expect(probeCanvas.getContext).toHaveBeenCalledWith('2d');
    });

    it('aligns unclamped canvas backing stores 1:1 to snapped device pixels across DPRs 1..3 and zoom sweep 87%-212%', async () => {
        const dprs = [1, 1.25, 1.5, 2, 3];
        const zooms = [0.87, 1.12, 1.37, 1.39, 1.62, 1.87, 2.12];

        for (const dpr of dprs) {
            for (const zoom of zooms) {
                const rawWidth = 595.28 * zoom;
                const rawHeight = 841.89 * zoom;
                const expectedGrid = resolvePdfPagePixelGrid(rawWidth, rawHeight, dpr);
                const { canvas, pdfPage, result } = await renderScenario({
                    outputScale: dpr,
                    zoom,
                    viewport: {
                        width: rawWidth,
                        height: rawHeight,
                        userUnit: 1,
                        rawDims: {
                            pageWidth: 595.28,
                            pageHeight: 841.89,
                        },
                    },
                });

                expect(canvas.width).toBe(expectedGrid.pixelWidth);
                expect(canvas.height).toBe(expectedGrid.pixelHeight);
                expect(canvas.width).toBe(expectedGrid.cssWidth * dpr);
                expect(canvas.height).toBe(expectedGrid.cssHeight * dpr);
                expect(canvas.style.width).toBeUndefined();
                expect(canvas.style.height).toBeUndefined();
                expect(result?.wasClamped).toBe(false);
                const expectedScaleX = expectedGrid.pixelWidth / rawWidth;
                const expectedScaleY = expectedGrid.pixelHeight / rawHeight;
                expect(result?.scaleX).toBeCloseTo(expectedScaleX, 12);
                expect(result?.scaleY).toBeCloseTo(expectedScaleY, 12);
                if (expectedScaleX === 1 && expectedScaleY === 1) {
                    expect(pdfPage.render.mock.calls[0]?.[0].transform).toBeUndefined();
                } else {
                    const transform = pdfPage.render.mock.calls[0]?.[0].transform as number[];
                    expect(transform).toHaveLength(6);
                    expect(transform[0]).toBeCloseTo(expectedScaleX, 12);
                    expect(transform[1]).toBe(0);
                    expect(transform[2]).toBe(0);
                    expect(transform[3]).toBeCloseTo(expectedScaleY, 12);
                    expect(transform[4]).toBe(0);
                    expect(transform[5]).toBe(0);
                }
            }
        }
    });

    it('aligns detail region backing dimensions and render transforms to the snapped page pixel grid', async () => {
        // A4 at 1000% zoom, DPR 1.5: raw viewport is 5952.8 x 8418.9 -> snapped page grid is 5952 x 8418 (8928 x 12627 device px).
        const rawWidth = 595.28 * 10;
        const rawHeight = 841.89 * 10;
        const dpr = 1.5;
        const grid = resolvePdfPagePixelGrid(rawWidth, rawHeight, dpr);
        // Region aligned to den=2 CSS px steps: x in [2000, 3200], y in [3000, 4200]
        const area = {
            x0: 2000 / grid.cssWidth,
            y0: 3000 / grid.cssHeight,
            x1: 3200 / grid.cssWidth,
            y1: 4200 / grid.cssHeight,
        };
        const { canvas, pdfPage, result } = await renderScenario({
            outputScale: dpr,
            zoom: 10,
            viewport: {
                width: rawWidth,
                height: rawHeight,
                userUnit: 1,
                rawDims: {
                    pageWidth: 595.28,
                    pageHeight: 841.89,
                },
            },
            renderOptions: {
                region: {
                    area,
                    base: cast({}),
                },
            },
        });

        expect(canvas.width).toBe(1200 * dpr);
        expect(canvas.height).toBe(1200 * dpr);
        expect(result?.wasClamped).toBe(false);
        const expectedRegionScaleX = (1200 * dpr) / (rawWidth * (area.x1 - area.x0));
        const expectedRegionScaleY = (1200 * dpr) / (rawHeight * (area.y1 - area.y0));
        expect(result?.scaleX).toBeCloseTo(expectedRegionScaleX, 12);
        expect(result?.scaleY).toBeCloseTo(expectedRegionScaleY, 12);
        const transform = pdfPage.render.mock.calls[0]?.[0].transform as number[];
        expect(transform).toHaveLength(6);
        expect(transform[0]).toBeCloseTo(expectedRegionScaleX, 12);
        expect(transform[1]).toBe(0);
        expect(transform[2]).toBe(0);
        expect(transform[3]).toBeCloseTo(expectedRegionScaleY, 12);
        expect(transform[4]).toBeCloseTo(-area.x0 * rawWidth * expectedRegionScaleX, 10);
        expect(transform[5]).toBeCloseTo(-area.y0 * rawHeight * expectedRegionScaleY, 10);
        expect(canvas.style.left).toBe(`${String(area.x0 * 100)}%`);
        expect(canvas.style.top).toBe(`${String(area.y0 * 100)}%`);
        expect(canvas.style.width).toBe(`${String((area.x1 - area.x0) * 100)}%`);
        expect(canvas.style.height).toBe(`${String((area.y1 - area.y0) * 100)}%`);
    });

    it('preserves exact snapped detail region backing width on Windows 225% scaling', async () => {
        const dpr = 2.25;
        const grid = resolvePdfPagePixelGrid(595.28 * 4, 841.89 * 4, dpr);
        const area = {
            x0: 400 / grid.cssWidth,
            y0: 200 / grid.cssHeight,
            x1: 1200 / grid.cssWidth,
            y1: 1000 / grid.cssHeight,
        };
        const { canvas } = await renderScenario({
            outputScale: dpr,
            zoom: 4,
            viewport: {
                width: 595.28 * 4,
                height: 841.89 * 4,
                userUnit: 1,
                rawDims: { pageWidth: 595.28, pageHeight: 841.89 },
            },
            renderOptions: {
                region: {
                    area,
                    base: cast({}),
                },
            },
        });
        expect(canvas.width).toBe(800 * dpr);
        expect(canvas.height).toBe(800 * dpr);
    });
});
