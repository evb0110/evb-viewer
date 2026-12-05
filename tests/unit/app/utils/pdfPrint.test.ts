import {beforeEach, describe, expect, it, vi} from 'vitest';
import {
    renderPdfDocumentPagesForBrowserPrint,
    renderPdfPagesForBrowserPrint,
    resolveAdaptiveBrowserPrintDpi,
    resolveBrowserPrintAggregatePixelBudget,
    shouldPrintPageMetricsDirectly,
    type IBrowserPrintDpiAdjustment,
} from '@app/utils/pdfPrint';
import {
    buildBrowserPrintFrameMarkup,
    parsePrintPageRangeInput,
    parsePrintPageRangeSelectionInput,
    type IBrowserPrintDocument,
} from '@app/utils/pdfPrintShared';
import {cast} from '@tests/helpers/cast';

const pdfjsModule = vi.hoisted(
    (): {
        version: string;
        GlobalWorkerOptions: {workerSrc?: string};
        PDFDataRangeTransport: () => void;
        VerbosityLevel: {ERRORS: number};
        getDocument: ReturnType<typeof vi.fn>;
    } => ({
        version: '6.3.311',
        GlobalWorkerOptions: {},
        PDFDataRangeTransport: function MockPdfDataRangeTransport() {},
        VerbosityLevel: {ERRORS: 0},
        getDocument: vi.fn(),
    }),
);

vi.mock('pdfjs-dist', () => pdfjsModule);

describe('pdfPrint', () => {
    beforeEach(() => {
        delete (pdfjsModule.GlobalWorkerOptions as Partial<typeof pdfjsModule.GlobalWorkerOptions>).workerSrc;
        pdfjsModule.getDocument.mockReset();
    });

    it('parses comma-separated page ranges into unique sorted page numbers', () => {
        expect(parsePrintPageRangeInput('1-3, 7, 10-12, 3', 12)).toEqual([1, 2, 3, 7, 10, 11, 12]);
    });

    it('keeps a million-page print range compact', () => {
        expect(parsePrintPageRangeSelectionInput('1-1000000', 1_000_000)).toEqual({
            kind: 'range',
            pageCount: 1_000_000,
            startPage: 1,
            endPage: 1_000_000,
        });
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
    function createPrintEnvironment({maxCanvasPixels = Number.POSITIVE_INFINITY} = {}) {
        const root = {
            append: vi.fn(),
            replaceChildren: vi.fn(),
        };
        const head = {appendChild: vi.fn()};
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
                    queueMicrotask(() => callback(new Blob([`${canvas.width}x${canvas.height}`], {type: 'image/png'}))),
                getContext: () => ({
                    canvas,
                    fillRect: () => {
                        if (canvas.width * canvas.height <= maxCanvasPixels) {
                            corner = [255, 0, 0, 255];
                        }
                    },
                    getImageData: () => ({data: Uint8ClampedArray.from(corner)}),
                }),
            };
            canvases.push(canvas);
            return canvas;
        }
        const createdObjectUrls: string[] = [];
        const revokedObjectUrls: string[] = [];
        const targetDocument = cast<IBrowserPrintDocument & {head: typeof head}>({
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
                    return {textContent: ''};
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
            getViewport: ({scale}: {scale: number}) => ({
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
            head,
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
        const pages = Array.from({length: 40}, () => environment.createPage(612, 792));
        pdfjsModule.getDocument.mockReturnValue({
            destroy: vi.fn(async () => {}),
            promise: Promise.resolve({
                getPage: async (pageNumber: number) => pages[pageNumber - 1],
                numPages: pages.length,
            }),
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
        // PDF.js picks annotations by their Print flag only with print intent.
        expect(pages[0]!.render).toHaveBeenCalledWith(expect.objectContaining({intent: 'print'}));
        vi.unstubAllGlobals();
    });

    it('prints a page larger than the browser can back at the largest scale it holds', async () => {
        vi.stubGlobal('document', undefined);
        const maxCanvasPixels = 64 * 1024 * 1024;
        const environment = createPrintEnvironment({maxCanvasPixels});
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

    it('prints mixed page sizes and orientations with per-page rules', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        const pages = [environment.createPage(100, 200), environment.createPage(200, 100)];
        pdfjsModule.getDocument.mockReturnValue({
            destroy: vi.fn(async () => {}),
            promise: Promise.resolve({
                getPage: async (pageNumber: number) => pages[pageNumber - 1],
                numPages: 2,
            }),
        });

        await renderPdfPagesForBrowserPrint(environment.targetDocument, new Blob([Uint8Array.of(1, 2, 3)]));

        expect(pdfjsModule.getDocument.mock.calls[0]?.[0]?.data).toEqual(Uint8Array.of(1, 2, 3));
        expect(environment.head.appendChild).toHaveBeenNthCalledWith(
            1,
            expect.objectContaining({textContent: expect.stringContaining('size: 100pt 200pt')}),
        );
        expect(environment.head.appendChild).toHaveBeenNthCalledWith(
            2,
            expect.objectContaining({textContent: expect.stringContaining('size: 200pt 100pt')}),
        );
        expect(environment.images.map((image) => image.style)).toEqual([
            {
                width: '1.3889in',
                height: '2.7778in',
            },
            {
                width: '2.7778in',
                height: '1.3889in',
            },
        ]);
        vi.unstubAllGlobals();
    });

    it('builds a browser-print frame shell with a dedicated print root', () => {
        const markup = buildBrowserPrintFrameMarkup('report - page 4.pdf');

        expect(markup).toContain('<title>report - page 4.pdf</title>');
        expect(markup).toContain('data-browser-print-root');
        expect(markup).toContain('.browser-print-page');
        expect(markup).toContain('break-before: page');
        expect(markup).toContain('max-height: 100%');
    });

    it('escapes the browser-print title before inserting it into markup', () => {
        expect(buildBrowserPrintFrameMarkup('one & <two>.pdf')).toContain('<title>one &amp; &lt;two&gt;.pdf</title>');
    });

    it('adapts DPI smoothly for 300-500 page browser prints on low-tier hosts and emits a single warning', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        const pageCount = 400;
        const pages = Array.from({length: pageCount}, () => environment.createPage(612, 792));
        const adjustments: IBrowserPrintDpiAdjustment[] = [];
        const lowTierBudget = resolveBrowserPrintAggregatePixelBudget({
            tier: 'low',
            mobile: false,
        });

        await renderPdfDocumentPagesForBrowserPrint(
            environment.targetDocument,
            {
                getPage: async (pageNumber: number) => pages[pageNumber - 1],
                numPages: pageCount,
            } as never,
            Array.from({length: pageCount}, (_, index) => index + 1),
            {
                performanceProfile: {
                    tier: 'low',
                    mobile: false,
                },
                onDpiAdjusted: (adjustment) => adjustments.push(adjustment),
            },
        );

        expect(environment.images).toHaveLength(pageCount);
        expect(adjustments).toHaveLength(1);
        expect(adjustments[0]).toMatchObject({
            baseDpi: 300,
            pageCount,
            aggregatePixelBudget: lowTierBudget,
        });
        expect(adjustments[0]!.effectiveDpi).toBeGreaterThanOrEqual(72);
        expect(adjustments[0]!.effectiveDpi).toBeLessThan(150);

        const totalRenderedPixels = environment.renderedCanvasSizes.reduce((sum, size) => sum + size.width * size.height, 0);
        // Smooth adaptive DPI keeps aggregate RGBA bitmap area tightly bounded near the low-tier budget.
        expect(totalRenderedPixels).toBeLessThanOrEqual(lowTierBudget * 1.15);
        expect(environment.images[0]?.style).toEqual({
            width: '8.5in',
            height: '11in',
        });
        expect(environment.peakCanvasesHoldingPixels()).toBe(1);
        vi.unstubAllGlobals();
    });

    it('keeps 500 A3 sheets on low-tier hosts and 500 A4 sheets on mobile strictly within the aggregate pixel budget', async () => {
        vi.stubGlobal('document', undefined);
        try {
            const lowA3Env = createPrintEnvironment();
            const lowA3Budget = resolveBrowserPrintAggregatePixelBudget({
                tier: 'low',
                mobile: false,
            });
            const a3Pages = Array.from({length: 500}, () => lowA3Env.createPage(842, 1191));
            await renderPdfDocumentPagesForBrowserPrint(
                lowA3Env.targetDocument,
                {
                    getPage: async (pageNumber: number) => a3Pages[pageNumber - 1],
                    numPages: 500,
                } as never,
                Array.from({length: 500}, (_, index) => index + 1),
                {
                    performanceProfile: {
                        tier: 'low',
                        mobile: false,
                    },
                },
            );
            const lowA3TotalPixels = lowA3Env.renderedCanvasSizes.reduce((sum, size) => sum + size.width * size.height, 0);
            expect(lowA3TotalPixels).toBeLessThanOrEqual(lowA3Budget);

            const mobileA4Env = createPrintEnvironment();
            const mobileBudget = resolveBrowserPrintAggregatePixelBudget({
                tier: 'low',
                mobile: true,
            });
            const a4Pages = Array.from({length: 500}, () => mobileA4Env.createPage(595, 842));
            await renderPdfDocumentPagesForBrowserPrint(
                mobileA4Env.targetDocument,
                {
                    getPage: async (pageNumber: number) => a4Pages[pageNumber - 1],
                    numPages: 500,
                } as never,
                Array.from({length: 500}, (_, index) => index + 1),
                {
                    performanceProfile: {
                        tier: 'low',
                        mobile: true,
                    },
                },
            );
            const mobileA4TotalPixels = mobileA4Env.renderedCanvasSizes.reduce((sum, size) => sum + size.width * size.height, 0);
            expect(mobileA4TotalPixels).toBeLessThanOrEqual(mobileBudget);

            // Even at the 5,000-sheet browser layout limit, adaptive DPI scales below 24 DPI to honor mobile memory bounds.
            const extremeDpi = resolveAdaptiveBrowserPrintDpi(595, 842, 5_000, 5_000, mobileBudget);
            expect(extremeDpi).toBeLessThan(24);
            const extremePixelsPerPage = Math.ceil((595 * extremeDpi) / 72) * Math.ceil((842 * extremeDpi) / 72);
            expect(extremePixelsPerPage * 5_000).toBeLessThanOrEqual(mobileBudget);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('preserves full 300 DPI and emits no warning for small print jobs on low-tier hosts', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        const pages = Array.from({length: 10}, () => environment.createPage(612, 792));
        const onDpiAdjusted = vi.fn();

        await renderPdfDocumentPagesForBrowserPrint(
            environment.targetDocument,
            {
                getPage: async (pageNumber: number) => pages[pageNumber - 1],
                numPages: pages.length,
            } as never,
            Array.from({length: pages.length}, (_, index) => index + 1),
            {
                performanceProfile: {
                    tier: 'low',
                    mobile: false,
                },
                onDpiAdjusted,
            },
        );

        expect(onDpiAdjusted).not.toHaveBeenCalled();
        expect(environment.renderedCanvasSizes[0]).toEqual({
            width: Math.ceil(612 * (300 / 72)),
            height: Math.ceil(792 * (300 / 72)),
        });
        expect(resolveAdaptiveBrowserPrintDpi(612, 792, 1, 1, 1_000)).toBe(300);
        vi.unstubAllGlobals();
    });

    it('revokes object URLs and releases canvases when browser print is canceled mid-run', async () => {
        vi.stubGlobal('document', undefined);
        const environment = createPrintEnvironment();
        const controller = new AbortController();
        const pages = Array.from({length: 5}, () => environment.createPage(612, 792));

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
                {signal: controller.signal},
            ),
        ).rejects.toMatchObject({name: 'AbortError'});

        expect(environment.createdObjectUrls).toHaveLength(3);
        expect(environment.revokedObjectUrls).toEqual(environment.createdObjectUrls);
        expect(environment.canvases.every((canvas) => canvas.width === 0 && canvas.height === 0)).toBe(true);
        expect(environment.root.replaceChildren).toHaveBeenCalledTimes(2);
        vi.unstubAllGlobals();
    });

    it('renders only the selected page from a prepared two-page Blob while preserving its native point dimensions', async () => {
        vi.stubGlobal('document', undefined);
        try {
            const environment = createPrintEnvironment();
            const pages = [environment.createPage(612, 792), environment.createPage(360, 240)];
            const getPage = vi.fn(async (pageNumber: number) => pages[pageNumber - 1]);
            const destroy = vi.fn(async () => {});
            pdfjsModule.getDocument.mockReturnValue({
                destroy,
                promise: Promise.resolve({
                    getPage,
                    numPages: 2,
                }),
            });

            await renderPdfPagesForBrowserPrint(environment.targetDocument, new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]), {
                pageNumbers: [2],
            });

            expect(getPage).toHaveBeenCalledTimes(1);
            expect(getPage).toHaveBeenCalledWith(2);
            expect(environment.sections.map((section) => section.className)).toEqual(['browser-print-page browser-print-page-2']);
            expect(environment.head.appendChild).toHaveBeenCalledTimes(1);
            expect(environment.head.appendChild).toHaveBeenCalledWith(
                expect.objectContaining({textContent: expect.stringContaining('size: 360pt 240pt')}),
            );
            expect(environment.images).toHaveLength(1);
            expect(environment.images[0]?.style).toEqual({
                width: '5in',
                height: '3.3333in',
            });
            expect(destroy).toHaveBeenCalledTimes(1);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('opens large prepared Blobs through PDF.js range loading without reading the full Blob into memory and tears down on range failure', async () => {
        vi.stubGlobal('document', undefined);
        try {
            const environment = createPrintEnvironment();
            const largeBlob = new Blob([new Uint8Array(2 * 1024 * 1024)]);
            const fullArrayBufferSpy = vi.spyOn(largeBlob, 'arrayBuffer');
            const destroy = vi.fn(async () => {});
            const page = environment.createPage(360, 240);
            pdfjsModule.getDocument.mockImplementationOnce((init: {range?: {requestDataRange?: (begin: number, end: number) => void}}) => {
                expect(init.range).toBeDefined();
                expect(fullArrayBufferSpy).not.toHaveBeenCalled();
                return {
                    destroy,
                    promise: Promise.resolve({
                        getPage: async () => page,
                        numPages: 1,
                    }),
                };
            });

            await renderPdfPagesForBrowserPrint(environment.targetDocument, largeBlob, {pageNumbers: [1]});
            expect(fullArrayBufferSpy).not.toHaveBeenCalled();
            expect(environment.images).toHaveLength(1);
            expect(destroy).toHaveBeenCalledTimes(1);

            // Range failure after opening propagates into teardown and destroys the loading task.
            const failingBlob = new Blob([new Uint8Array(2 * 1024 * 1024)]);
            const originalSlice = failingBlob.slice.bind(failingBlob);
            let sliceCount = 0;
            vi.spyOn(failingBlob, 'slice').mockImplementation((start, end, contentType) => {
                sliceCount += 1;
                if (sliceCount > 2) {
                    return {
                        arrayBuffer: async () => {
                            throw new Error('Range read failed');
                        },
                    } as unknown as Blob;
                }
                return originalSlice(start, end, contentType);
            });
            const destroyOnFailure = vi.fn(async () => {});
            let capturedRange: {requestDataRange: (begin: number, end: number) => void} | undefined;
            pdfjsModule.getDocument.mockImplementationOnce((init: {range?: {requestDataRange: (begin: number, end: number) => void}}) => {
                capturedRange = init.range;
                return {
                    destroy: destroyOnFailure,
                    promise: Promise.resolve({
                        getPage: async () => {
                            capturedRange?.requestDataRange(512 * 1024, 1024 * 1024);
                            return new Promise(() => undefined);
                        },
                        numPages: 1,
                    }),
                };
            });

            await expect(renderPdfPagesForBrowserPrint(environment.targetDocument, failingBlob, {pageNumbers: [1]})).rejects.toThrow(
                'Range read failed',
            );
            expect(destroyOnFailure).toHaveBeenCalledTimes(1);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('rejects promptly and destroys the loading task when aborted while loadingTask.promise stays pending', async () => {
        vi.stubGlobal('document', undefined);
        try {
            const environment = createPrintEnvironment();
            const abortController = new AbortController();
            const destroy = vi.fn(async () => {});
            let notifyOpened: (() => void) | undefined;
            const opened = new Promise<void>((resolve) => {
                notifyOpened = resolve;
            });
            pdfjsModule.getDocument.mockImplementationOnce(() => {
                notifyOpened?.();
                return {
                    destroy,
                    promise: new Promise(() => undefined),
                };
            });

            const pendingPrint = renderPdfPagesForBrowserPrint(environment.targetDocument, Uint8Array.of(1, 2, 3), {
                pageNumbers: [1],
                signal: abortController.signal,
            });
            await opened;
            abortController.abort();

            await expect(pendingPrint).rejects.toMatchObject({name: 'AbortError'});
            expect(destroy).toHaveBeenCalledTimes(1);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('drains an aborted range before its caller releases the Blob, with no stale render or delivery', async () => {
        vi.stubGlobal('document', undefined);
        const heldRead = Promise.withResolvers<void>();
        const reading = Promise.withResolvers<void>();
        const disposed = Promise.withResolvers<void>();
        const events: string[] = [];
        const environment = createPrintEnvironment();
        const controller = new AbortController();
        const source = new Blob([new Uint8Array(4 * 1024 * 1024)]);
        const readWhole = vi.spyOn(source, 'arrayBuffer').mockRejectedValue(new Error('Read by range'));
        const slice = source.slice.bind(source);
        const lengths: number[] = [];
        vi.spyOn(source, 'slice').mockImplementation((begin, end) => {
            const part = slice(begin, end);
            lengths.push(part.size);
            if (lengths.length === 3) {
                const read = part.arrayBuffer.bind(part);
                vi.spyOn(part, 'arrayBuffer').mockImplementationOnce(async () => {
                    reading.resolve();
                    await heldRead.promise;
                    const bytes = await read();
                    events.push('range settled');
                    return bytes;
                });
            }
            return part;
        });
        const delivered = vi.fn();
        const page = environment.createPage(360, 240);
        const getPage = vi.fn(async () => page);
        const loaded = Promise.withResolvers<{numPages: number; getPage: typeof getPage}>();
        const destroy = vi.fn(async () => {
            events.push('task destroyed');
            disposed.resolve();
        });
        let chunkSize = 0;
        pdfjsModule.getDocument.mockImplementationOnce(
            (init: {
                range: {requestDataRange(begin: number, end: number): void; onDataRange: typeof delivered};
                rangeChunkSize: number;
            }) => {
                chunkSize = init.rangeChunkSize;
                init.range.onDataRange = delivered;
                init.range.requestDataRange(chunkSize, 3 * chunkSize);
                return {destroy, promise: loaded.promise};
            },
        );
        const print = renderPdfPagesForBrowserPrint(environment.targetDocument, source, {signal: controller.signal}).finally(() => {
            events.push('caller released');
        });
        const outcome = print.catch((error: unknown) => error);
        try {
            await Promise.race([
                reading.promise,
                print.then(() => {
                    throw new Error('Print completed before the requested range started');
                }),
            ]);
            controller.abort();
            await disposed.promise;
            expect(events).toEqual(['task destroyed']);
            loaded.resolve({numPages: 1, getPage});
            heldRead.resolve();
            expect(await outcome).toMatchObject({name: 'AbortError'});
            expect(events).toEqual(['task destroyed', 'range settled', 'caller released']);
            expect(destroy).toHaveBeenCalledTimes(1);
            expect(lengths).toHaveLength(3);
            expect(Math.max(...lengths)).toBe(chunkSize);
            expect(readWhole).not.toHaveBeenCalled();
            expect(delivered).not.toHaveBeenCalled();
            expect(getPage).not.toHaveBeenCalled();
            expect(environment.images).toHaveLength(0);
        } finally {
            heldRead.resolve();
            await outcome;
            vi.unstubAllGlobals();
        }
    });

    it('keeps the original initialization error and drains the other initial read before releasing', async () => {
        vi.stubGlobal('document', undefined);
        const tail = Promise.withResolvers<ArrayBuffer>();
        const tailStarted = Promise.withResolvers<void>();
        const headFailed = Promise.withResolvers<void>();
        const source = new Blob([new Uint8Array(4 * 1024 * 1024)]);
        const failure = new Error('Head failed');
        const slice = source.slice.bind(source);
        vi.spyOn(source, 'slice').mockImplementation((begin, end) => {
            const part = slice(begin, end);
            vi.spyOn(part, 'arrayBuffer').mockImplementationOnce(async () => {
                if (begin === 0) {
                    headFailed.resolve();
                    throw failure;
                }
                tailStarted.resolve();
                return tail.promise;
            });
            return part;
        });
        const release = vi.fn();
        const outcome = renderPdfPagesForBrowserPrint(createPrintEnvironment().targetDocument, source)
            .finally(release)
            .catch((error: unknown) => error);
        try {
            await Promise.all([tailStarted.promise, headFailed.promise]);
            // Let the head rejection propagate while the source's tail stays blocked.
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(release).not.toHaveBeenCalled();
            tail.reject(new Error('Tail failed too'));
            expect(await outcome).toBe(failure);
            expect(release).toHaveBeenCalledTimes(1);
            expect(pdfjsModule.getDocument).not.toHaveBeenCalled();
        } finally {
            tail.resolve(new ArrayBuffer(0));
            await outcome;
            vi.unstubAllGlobals();
        }
    });
});
