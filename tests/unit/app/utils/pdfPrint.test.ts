import { beforeEach, describe, expect, it, vi } from 'vitest';
import { renderPdfDocumentPagesForBrowserPrint, renderPdfPagesForBrowserPrint, shouldPrintPageMetricsDirectly } from '@app/utils/pdfPrint';
import { buildBrowserPrintFrameMarkup, parsePrintPageRangeInput, type IBrowserPrintDocument } from '@app/utils/pdfPrintShared';
import { cast } from '@tests/helpers/cast';

const openDocument = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/public', () => ({ loadBrowserPdfDocument: openDocument }));

describe('pdfPrint', () => {
    beforeEach(() => {
        openDocument.mockReset();
    });

    it('parses comma-separated page ranges into unique sorted page numbers', () => {
        expect(parsePrintPageRangeInput('1-3, 7, 10-12, 3', 12)).toEqual([1, 2, 3, 7, 10, 11, 12]);
    });

    it('rejects invalid page ranges', () => {
        expect(parsePrintPageRangeInput('0-3', 12)).toBeNull();
        expect(parsePrintPageRangeInput('4-20', 12)).toBeNull();
        expect(parsePrintPageRangeInput('2,a', 12)).toBeNull();
    });

    it('can decide direct-print safety from loaded page metrics without reparsing the PDF', () => {
        expect(
            shouldPrintPageMetricsDirectly(
                [
                    {
                        width: 612,
                        height: 792,
                    },
                ],
                {
                    viewMode: 'single',
                    orientation: 'auto',
                },
            ),
        ).toBe(true);

        expect(
            shouldPrintPageMetricsDirectly(
                [
                    {
                        width: 734.4,
                        height: 1113.12,
                    },
                ],
                {
                    viewMode: 'single',
                    orientation: 'auto',
                },
            ),
        ).toBe(false);
    });

    // A fake print frame: canvases hold pixels up to `maxCanvasPixels`, as a
    // browser past its canvas limit hands out a context that draws nothing.
    function createPrintEnvironment({ maxCanvasPixels = Number.POSITIVE_INFINITY } = {}) {
        const root = {
            append: vi.fn(),
            replaceChildren: vi.fn(),
        };
        const head = { appendChild: vi.fn() };
        const sections: Array<{
            children: unknown[];
            className: string;
        }> = [];
        const images: Array<{
            src: string;
            style: Record<string, string>;
            loaded: boolean;
        }> = [];
        const canvases: Array<{
            width: number;
            height: number;
        }> = [];
        let peakCanvasesHoldingPixels = 0;
        const renderedCanvasSizes: Array<{
            width: number;
            height: number;
        }> = [];
        function createCanvas() {
            let corner: number[] = [0, 0, 0, 255];
            const canvas = {
                width: 0,
                height: 0,
                style: {},
                toBlob: (callback: (blob: Blob | null) => void) =>
                    queueMicrotask(() => callback(new Blob([`${canvas.width}x${canvas.height}`], { type: 'image/png' }))),
                getContext: () => ({
                    canvas,
                    fillRect: () => {
                        if (canvas.width * canvas.height <= maxCanvasPixels) {
                            corner = [255, 0, 0, 255];
                        }
                    },
                    getImageData: () => ({ data: Uint8ClampedArray.from(corner) }),
                }),
            };
            canvases.push(canvas);
            return canvas;
        }
        const createdObjectUrls: string[] = [];
        const revokedObjectUrls: string[] = [];
        const targetDocument = cast<IBrowserPrintDocument & { head: typeof head }>({
            defaultView: {
                URL: {
                    createObjectURL: (blob: Blob) => {
                        const url = `blob:print-page-${images.length}-${blob.size}`;
                        createdObjectUrls.push(url);
                        return url;
                    },
                    revokeObjectURL: (url: string) => {
                        revokedObjectUrls.push(url);
                    },
                },
            },
            head,
            querySelector: () => root,
            createElement: (tag: 'canvas' | 'section' | 'img' | 'style') => {
                if (tag === 'style') {
                    return { textContent: '' };
                }
                if (tag === 'canvas') {
                    return createCanvas();
                }
                if (tag === 'img') {
                    const image = {
                        loaded: false,
                        style: {} as Record<string, string>,
                        onload: null as null | (() => void),
                        onerror: null as null | (() => void),
                        get src() {
                            return this._src;
                        },
                        set src(value: string) {
                            this._src = value;
                            queueMicrotask(() => {
                                this.loaded = true;
                                this.onload?.();
                            });
                        },
                        _src: '',
                    };
                    images.push(image);
                    return image;
                }
                const section = {
                    children: [] as unknown[],
                    className: '',
                    append: (...nodes: unknown[]) => section.children.push(...nodes),
                };
                sections.push(section);
                return section;
            },
        });
        const createPage = (width: number, height: number) => ({
            cleanup: vi.fn(),
            getViewport: ({ scale }: { scale: number }) => ({
                width: width * scale,
                height: height * scale,
                scale,
            }),
            render: vi.fn(
                ({
                    canvas,
                }: {
                    canvas: {
                        width: number;
                        height: number;
                    };
                }) => {
                    renderedCanvasSizes.push({
                        width: canvas.width,
                        height: canvas.height,
                    });
                    peakCanvasesHoldingPixels = Math.max(
                        peakCanvasesHoldingPixels,
                        canvases.filter((candidate) => candidate.width > 0 && candidate.height > 0).length,
                    );
                    return {
                        promise: Promise.resolve(),
                        cancel: vi.fn(),
                    };
                },
            ),
        });
        return {
            root,
            sections,
            images,
            canvases,
            createdObjectUrls,
            revokedObjectUrls,
            targetDocument,
            createPage,
            renderedCanvasSizes,
            peakCanvasesHoldingPixels: () => peakCanvasesHoldingPixels,
        };
    }

    it('puts every page into the print document as a loaded image while one canvas at a time holds pixels', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        // Forty letter pages at 300 DPI: 1.3 GB of RGBA if every canvas stayed resident.
        const pages = Array.from({ length: 40 }, () => environment.createPage(612, 792));
        const destroy = vi.fn(async () => {});
        openDocument.mockResolvedValueOnce({
            loadingTask: { destroy },
            getPage: async (pageNumber: number) => pages[pageNumber - 1],
            numPages: pages.length,
        });

        await renderPdfPagesForBrowserPrint(environment.targetDocument, Uint8Array.of(1, 2, 3));

        expect(environment.sections).toHaveLength(40);
        expect(environment.sections.map((section) => section.className)).toEqual(
            pages.map((_page, index) => `browser-print-page browser-print-page-${index + 1}`),
        );
        expect(environment.sections.every((section, index) => section.children[0] === environment.images[index])).toBe(true);
        expect(environment.images.every((image) => image.loaded && image.src.startsWith('blob:print-page-'))).toBe(true);
        expect(environment.images[0]?.style).toEqual({
            width: '8.5in',
            height: '11in',
        });
        expect(environment.renderedCanvasSizes[0]).toEqual({
            width: Math.ceil(612 * (300 / 72)),
            height: Math.ceil(792 * (300 / 72)),
        });
        expect(environment.peakCanvasesHoldingPixels()).toBe(1);
        expect(destroy).toHaveBeenCalledOnce();
        const [input] = openDocument.mock.calls[0]!;
        expect(input).toBeInstanceOf(Blob);
        expect(new Uint8Array(await input.arrayBuffer())).toEqual(Uint8Array.of(1, 2, 3));
        expect(pages[0]!.render).toHaveBeenCalledWith(expect.objectContaining({ intent: 'print' }));
        vi.unstubAllGlobals();
    });

    it('draws a composed sheet with the pixels of an A4 page at 300 DPI', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        // The sheet the engine makes of two A4 pages, a little larger than A3.
        const page = environment.createPage(1221.83, 864);

        await renderPdfDocumentPagesForBrowserPrint(environment.targetDocument, { getPage: async () => page, numPages: 1 } as never, [1], {
            composed: true,
        });

        const { width, height } = environment.renderedCanvasSizes[0]!;
        expect((width * height) / (2481 * 3508)).toBeCloseTo(1, 1);
        vi.unstubAllGlobals();
    });

    it('prints a page larger than the browser can back at the largest scale it holds', async () => {
        vi.stubGlobal('document', undefined);
        const maxCanvasPixels = 64 * 1024 * 1024;
        const environment = createPrintEnvironment({ maxCanvasPixels });
        // A 100-inch square page needs 30,000 px per edge at 300 DPI.
        const page = environment.createPage(7200, 7200);

        await renderPdfDocumentPagesForBrowserPrint(
            environment.targetDocument,
            {
                getPage: async () => page,
                numPages: 1,
            } as never,
            [1],
        );

        expect(environment.images).toHaveLength(1);
        expect(environment.images[0]?.style).toEqual({
            width: '100in',
            height: '100in',
        });
        const [rendered] = environment.renderedCanvasSizes;
        expect(rendered!.width * rendered!.height).toBeLessThanOrEqual(maxCanvasPixels);
        expect(rendered!.width * rendered!.height).toBeGreaterThan(maxCanvasPixels * 0.75 * 0.75);
        vi.unstubAllGlobals();
    });

    it('escapes the browser-print title before inserting it into markup', () => {
        expect(buildBrowserPrintFrameMarkup('one & <two>.pdf')).toContain('<title>one &amp; &lt;two&gt;.pdf</title>');
    });

    it('revokes object URLs and releases canvases when browser print is canceled mid-run', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        const controller = new AbortController();
        const pages = Array.from({ length: 5 }, () => environment.createPage(612, 792));

        await expect(
            renderPdfDocumentPagesForBrowserPrint(
                environment.targetDocument,
                {
                    getPage: async (pageNumber: number) => {
                        if (pageNumber === 4) {
                            controller.abort();
                        }
                        return pages[pageNumber - 1];
                    },
                    numPages: pages.length,
                } as never,
                [1, 2, 3, 4, 5],
                { signal: controller.signal },
            ),
        ).rejects.toMatchObject({ name: 'AbortError' });

        expect(environment.createdObjectUrls).toHaveLength(3);
        expect(environment.revokedObjectUrls).toEqual(environment.createdObjectUrls);
        expect(environment.canvases.every((canvas) => canvas.width === 0 && canvas.height === 0)).toBe(true);
        expect(environment.root.replaceChildren).toHaveBeenCalledTimes(2);
        vi.unstubAllGlobals();
    });

    it('sends the original large Blob to the range reader and releases the print document on a failed read', async () => {
        const environment = createPrintEnvironment();
        const source = new Blob([new Uint8Array(9 * 1024 * 1024)]);
        const readWhole = vi.spyOn(source, 'arrayBuffer').mockRejectedValue(new Error('Read by range'));
        const failure = new Error('Failed to read the print source');
        const page = environment.createPage(612, 792);
        const destroy = vi.fn(async () => {});
        openDocument.mockImplementationOnce(async (input: Blob) => {
            expect(input).toBe(source);
            return {
                numPages: 3,
                getPage: async (pageNumber: number) => {
                    if (pageNumber === 3) {
                        throw failure;
                    }
                    return page;
                },
                loadingTask: { destroy },
            };
        });

        await expect(renderPdfPagesForBrowserPrint(environment.targetDocument, source, { pageNumbers: [1, 3] })).rejects.toBe(failure);
        expect(readWhole).not.toHaveBeenCalled();
        expect(page.render).toHaveBeenCalledOnce();
        expect(page.cleanup).toHaveBeenCalledOnce();
        expect(environment.revokedObjectUrls).toEqual(environment.createdObjectUrls);
        expect(environment.canvases.every((canvas) => canvas.width === 0 && canvas.height === 0)).toBe(true);
        expect(destroy).toHaveBeenCalledOnce();
    });

    it('cancels an in-flight range request before releasing the source and never renders a stale page', async () => {
        const environment = createPrintEnvironment();
        const source = new Blob([new Uint8Array(9 * 1024 * 1024)]);
        const readWhole = vi.spyOn(source, 'arrayBuffer').mockRejectedValue(new Error('Read by range'));
        const controller = new AbortController();
        const page = environment.createPage(612, 792);
        const started = Promise.withResolvers<void>();
        const pending = Promise.withResolvers<typeof page>();
        const events: string[] = [];
        openDocument.mockImplementationOnce(async (blob: Blob, { signal }: { signal: AbortSignal }) => {
            expect(blob).toBe(source);
            return {
                numPages: 1,
                getPage: () => {
                    signal.addEventListener(
                        'abort',
                        () => {
                            events.push('read canceled');
                            pending.reject(signal.reason);
                        },
                        { once: true },
                    );
                    started.resolve();
                    return pending.promise;
                },
                loadingTask: {
                    destroy: async () => {
                        events.push('document closed');
                    },
                },
            };
        });
        const print = renderPdfPagesForBrowserPrint(environment.targetDocument, source, { signal: controller.signal }).finally(() =>
            events.push('caller released'),
        );
        await started.promise;
        controller.abort();
        await expect(print).rejects.toMatchObject({ name: 'AbortError' });
        expect(events).toEqual(['read canceled', 'document closed', 'caller released']);
        expect(readWhole).not.toHaveBeenCalled();
        expect(page.render).not.toHaveBeenCalled();
        expect(environment.images).toHaveLength(0);
    });

    it('propagates initialization errors and starts no work for a pre-aborted print', async () => {
        const environment = createPrintEnvironment();
        const source = new Blob([new Uint8Array(9 * 1024 * 1024)]);
        const failure = new Error('Initial read failed');
        openDocument.mockRejectedValueOnce(failure);
        await expect(renderPdfPagesForBrowserPrint(environment.targetDocument, source)).rejects.toBe(failure);
        await expect(
            renderPdfPagesForBrowserPrint(environment.targetDocument, source, { signal: AbortSignal.abort() }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(openDocument).toHaveBeenCalledOnce();
        expect(environment.createdObjectUrls).toHaveLength(0);
    });
});
