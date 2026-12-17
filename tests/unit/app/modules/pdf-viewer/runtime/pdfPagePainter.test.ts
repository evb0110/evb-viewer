import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
import type { IPdfDocument, IPdfPage, IPdfRenderTask, TPdfPageRenderOptions } from '@app/types/pdfDocument';
import { recordPdfDocumentLoadedRevision } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import { computeImageTargetDimensions, createPdfPagePainter } from '@app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter';
import { createPdfDocumentPageCache } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import { PDF_PAGE_IMAGE_CACHE_BYTES } from '@app/modules/pdf-viewer/runtime/rendering/pdfPageImageBitmapCache';
import { cast } from '@tests/helpers/cast';

const read = vi.hoisted(() => vi.fn());
const readImage = vi.hoisted(() => vi.fn());
const decodeBitmapSpy = vi.hoisted(() => vi.fn());
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentFilesCapability: () => ({ getPdfPageDisplayList: read, getPdfPageImage: readImage }),
}));
vi.mock('@app/modules/pdf-viewer/runtime/rendering/decodePdfPageImageBitmap', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/modules/pdf-viewer/runtime/rendering/decodePdfPageImageBitmap')>();
    return {
        ...actual,
        decodePdfPageImageBitmap: (...args: Parameters<typeof actual.decodePdfPageImageBitmap>) => {
            decodeBitmapSpy(...args);
            return actual.decodePdfPageImageBitmap(...args);
        },
    };
});

const commands: TPdfPageDisplayList = [
    { op: 'setFillColor', rgb: [255, 0, 0] },
    { op: 'paint', path: { ops: [3], coords: [1, 2, 3, 4] }, fill: 'evenodd' },
];
const revision = requireDocumentRevisionToken('revision-1');
const path = requireDocumentRef('/managed/example.pdf');
const withImage: TPdfPageDisplayList = [
    ...commands,
    { op: 'image', resource: 'Fm/Im0', width: 1, height: 1, matrix: [10, 0, 0, 10, 0, 0] },
];

function setup() {
    const document = cast<IPdfDocument>({});
    recordPdfDocumentLoadedRevision(document, revision);
    const source: ReturnType<Parameters<typeof createPdfPagePainter>[0]> = {
        document,
        source: new Blob(['PDF']),
        path,
        revision,
    };
    const fallback: IPdfRenderTask = { promise: Promise.resolve(), cancel: vi.fn() };
    const render = vi.fn(() => fallback);
    const page = cast<IPdfPage>({ pageNumber: 1, render });
    const context = {
        canvas: { width: 400, height: 200 },
        transform: vi.fn(),
        save: vi.fn(),
        restore: vi.fn(),
        beginPath: vi.fn(),
        fillRect: vi.fn(),
        rect: vi.fn(),
        fill: vi.fn(),
    };
    const options: TPdfPageRenderOptions = {
        canvas: cast(context.canvas),
        canvasContext: cast(context),
        viewport: createPdfPageViewport({ viewBox: [0, 0, 200, 100], scale: 1, rotation: 0 }),
        transform: [2, 0, 0, 2, -40, -20],
    };
    const paint = createPdfPagePainter(() => source);
    return { paint, source, page, render, context, options, fallback };
}

describe('PDF page painting on a scheduler lease', () => {
    beforeEach(() => {
        read.mockReset().mockResolvedValue({ commands });
        readImage.mockReset();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it.each([null, new Uint8Array(3)])(
        'falls back before painting any paths if the image is unavailable or incomplete (%s)',
        async (pixels) => {
            const { paint, page, render, context, options } = setup();
            read.mockResolvedValueOnce({ commands: withImage });
            readImage.mockResolvedValueOnce({ pixels });
            await paint(page, options).promise;
            expect(readImage).toHaveBeenCalledWith(path, {
                expectedDocumentRevisionToken: revision,
                request: { pageNumber: 1, resource: 'Fm/Im0', width: 1, height: 1 },
                signal: expect.any(AbortSignal),
            });
            expect(render).toHaveBeenCalledTimes(1);
            expect(context.fillRect).not.toHaveBeenCalled();
        },
    );

    it('releases a bitmap that finishes converting after cancellation without painting or falling back', async () => {
        const { paint, page, render, context, options } = setup();
        read.mockResolvedValueOnce({ commands: withImage });
        readImage.mockResolvedValueOnce({ pixels: new Uint8Array([0, 255, 0, 255]) });
        const started = Promise.withResolvers<void>();
        const bitmap = Promise.withResolvers<{ close: () => void }>();
        const close = vi.fn();
        vi.stubGlobal('ImageData', class {});
        vi.stubGlobal('createImageBitmap', () => {
            started.resolve();
            return bitmap.promise;
        });
        const task = paint(page, options);
        await started.promise;
        task.cancel();
        bitmap.resolve({ close });
        await expect(task.promise).rejects.toMatchObject({ name: 'AbortError' });
        expect(close).toHaveBeenCalledTimes(1);
        expect(context.fillRect).not.toHaveBeenCalled();
        expect(render).not.toHaveBeenCalled();
    });

    it('replays one display list at the requested device grid, zoom and thumbnail scale for linked views', async () => {
        const { paint, source, page, render, context, options } = setup();
        await paint(page, options).promise;
        expect(read).toHaveBeenCalledWith(path, {
            expectedDocumentRevisionToken: revision,
            pageNumber: 1,
            signal: expect.any(AbortSignal),
        });
        expect(context.transform.mock.calls).toEqual([options.transform, options.viewport.transform]);
        expect(context.fillRect).toHaveBeenCalledWith(0, 0, 400, 200);
        expect(context.rect).toHaveBeenCalledWith(1, 2, 3, 4);
        expect(context.fill).toHaveBeenCalledWith('evenodd');
        const other = createPdfPagePainter(() => source);
        for (const scale of [3, 0.2]) {
            const viewport = options.viewport.clone({ scale });
            await other(page, { ...options, transform: undefined, viewport }).promise;
            expect(context.transform).toHaveBeenLastCalledWith(...viewport.transform);
        }
        expect(read).toHaveBeenCalledTimes(1);
        expect(render).not.toHaveBeenCalled();
    });

    it('distinguishes a supported blank page from a declined one and retries temporary failures', async () => {
        const { paint, page, render, context, options } = setup();
        read.mockRejectedValueOnce(new Error('worker busy')).mockResolvedValueOnce({ commands: [] });
        await paint(page, options).promise;
        await paint(page, options).promise;
        expect(render).toHaveBeenCalledTimes(1);
        expect(context.fillRect).toHaveBeenCalledTimes(1);
        expect(context.fill).not.toHaveBeenCalled();
        const next = { ...page, pageNumber: 2 };
        read.mockResolvedValueOnce({ commands: null });
        await paint(next, options).promise;
        await paint(next, options).promise;
        expect(read).toHaveBeenCalledTimes(3);
        expect(render).toHaveBeenCalledTimes(3);
    });

    it('never substitutes newer working-copy bytes or a different document for the leased page', async () => {
        const { paint, page, source, render, context, options } = setup();
        const pending = paint(page, options);
        source.revision = requireDocumentRevisionToken('revision-2');
        await pending.promise;
        await paint(page, options).promise;
        source.revision = revision;
        source.source = { kind: 'path', path: requireDocumentRef('/managed/other.pdf'), size: 300 };
        await paint(page, options).promise;
        source.source = { kind: 'path', path, size: 300, revision: requireDocumentRevisionToken('other') };
        await paint(page, options).promise;
        source.document = cast<IPdfDocument>({});
        source.source = new Blob(['other']);
        await paint(page, options).promise;
        expect(read).toHaveBeenCalledTimes(1);
        expect(render).toHaveBeenCalledTimes(5);
        expect(context.fillRect).not.toHaveBeenCalled();
    });

    it('preserves native annotation appearance inputs and edits on a cached page', async () => {
        const { paint, source, page, render, options } = setup();
        await paint(page, options).promise;
        const appearance = { digest: 'new', pdf: new Uint8Array([1, 2, 3]), annotations: [] };
        await paint(page, { ...options, nativeAnnotationAppearance: appearance }).promise;
        await paint(page, options, cast({ document: source.document, semanticInputs: [{ id: 'new' }] })).promise;
        expect(render).toHaveBeenCalledWith(expect.objectContaining({ nativeAnnotationAppearance: appearance }));
        expect(render).toHaveBeenCalledTimes(2);
    });

    it('settles cancellation immediately even if a worker ignores it, and ignores the late reply', async () => {
        const response = Promise.withResolvers<{ commands: TPdfPageDisplayList }>();
        read.mockReturnValueOnce(response.promise);
        const { paint, page, render, context, options } = setup();
        const task = paint(page, options);
        task.cancel();
        await expect(task.promise).rejects.toMatchObject({ name: 'AbortError' });
        expect(read.mock.calls[0]![1].signal.aborted).toBe(true);
        response.resolve({ commands });
        await response.promise;
        expect(context.fillRect).not.toHaveBeenCalled();
        expect(render).not.toHaveBeenCalled();
        await paint(page, options).promise;
        expect(context.fillRect).toHaveBeenCalledTimes(1);
        expect(read).toHaveBeenCalledTimes(2);
    });

    it('uses the scheduler continuation without letting a cancelled continuation paint', async () => {
        const { paint, page, render, context, options } = setup();
        const queued = Promise.withResolvers<() => void>();
        const task = paint(page, options);
        task.onContinue = queued.resolve;
        const resume = await queued.promise;
        expect(context.fillRect).not.toHaveBeenCalled();
        task.cancel();
        resume();
        await expect(task.promise).rejects.toMatchObject({ name: 'AbortError' });
        expect(context.fillRect).not.toHaveBeenCalled();
        expect(render).not.toHaveBeenCalled();
    });

    it('keeps cancellations and continuation attached to a deferred fallback', async () => {
        const { paint, page, fallback, render, options } = setup();
        const settled = Promise.withResolvers<void>();
        const started = Promise.withResolvers<void>();
        read.mockResolvedValueOnce({ commands: null });
        render.mockImplementation(() => {
            started.resolve();
            return { ...fallback, promise: settled.promise };
        });
        const task = paint(page, options);
        task.onContinue = vi.fn();
        await started.promise;
        expect(render.mock.results[0]!.value.onContinue).toBe(task.onContinue);
        task.cancel(7);
        task.cancel();
        expect(fallback.cancel).toHaveBeenCalledExactlyOnceWith(7);
        settled.reject(new Error('render cancelled'));
        await expect(task.promise).rejects.toThrow('render cancelled');
    });
});

describe('decoded page images across repaints', () => {
    const bitmaps: Array<{ width: number; height: number; close: ReturnType<typeof vi.fn> }> = [];

    beforeEach(() => {
        bitmaps.length = 0;
        render.mockClear();
        decodeBitmapSpy.mockClear();
        read.mockReset().mockImplementation((_path, { pageNumber }: { pageNumber: number }) =>
            Promise.resolve({ commands: imagePage(pageNumber === 9 ? 'Im9' : 'Im0') }),
        );
        readImage
            .mockReset()
            .mockImplementation(
                (_path, { request }: { request: { width: number; height: number; targetWidth?: number; targetHeight?: number } }) => {
                    const w = request.targetWidth ?? request.width;
                    const h = request.targetHeight ?? request.height;
                    return Promise.resolve({ pixels: new Uint8Array(w * h * 4) });
                },
            );
        vi.stubGlobal(
            'ImageData',
            class {
                readonly data: Uint8ClampedArray;
                readonly width: number;
                readonly height: number;

                constructor(data: Uint8ClampedArray, width: number, height: number) {
                    this.data = data;
                    this.width = width;
                    this.height = height;
                }
            },
        );
        vi.stubGlobal('OffscreenCanvas', class {});
        vi.stubGlobal('createImageBitmap', ({ width, height }: { width: number; height: number }) => {
            const bitmap = { width, height, close: vi.fn() };
            bitmaps.push(bitmap);
            return Promise.resolve(bitmap);
        });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    // 1024 x 1024 RGBA is 4 MiB: six fill the 24 MiB budget.
    const SIDE = 1024;
    function imagePage(resource: string): TPdfPageDisplayList {
        return [{ op: 'image', resource, width: SIDE, height: SIDE, matrix: [SIDE, 0, 0, SIDE, 0, 0] }];
    }

    function openDocument(name: string) {
        const document = cast<IPdfDocument>({
            numPages: 20,
            getPage: (pageNumber: number) => Promise.resolve(cast<IPdfPage>({ pageNumber, cleanup: vi.fn(), render })),
        });
        const documentRevision = requireDocumentRevisionToken(name);
        recordPdfDocumentLoadedRevision(document, documentRevision);
        const pages = createPdfDocumentPageCache({ getDocument: () => document, getRenderVersion: () => 1, maxCachedPages: 20 });
        return { document, revision: documentRevision, pages };
    }

    const fallback: IPdfRenderTask = { promise: Promise.resolve(), cancel: vi.fn() };
    const render = vi.fn(() => fallback);

    function createView(initial: ReturnType<typeof openDocument>, canvas = { width: 1200, height: 900 }) {
        let shown = initial;
        const context = {
            canvas,
            transform: vi.fn(),
            save: vi.fn(),
            restore: vi.fn(),
            fillRect: vi.fn(),
            beginPath: vi.fn(),
            drawImage: vi.fn(),
            scale: vi.fn(),
            setTransform: vi.fn(),
            getTransform() {
                const identity = { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0, inverse: () => identity };
                return identity;
            },
        };
        const paint = createPdfPagePainter(() => ({
            document: shown.document,
            source: new Blob(['PDF']),
            path,
            revision: shown.revision,
        }));
        return {
            show(next: ReturnType<typeof openDocument>) {
                shown = next;
            },
            async paint(pageNumber: number, scale = 1) {
                const page = await shown.pages.getPage(pageNumber);
                await paint(page, {
                    canvas: cast(context.canvas),
                    canvasContext: cast(context),
                    viewport: createPdfPageViewport({ viewBox: [0, 0, 200, 100], scale, rotation: 0 }),
                }).promise;
            },
            context,
        };
    }

    it('decodes an image once across zoom levels and linked views, and releases it when the document closes', async () => {
        const opened = openDocument('revision-a');
        const view = createView(opened);
        const linked = createView(opened);
        for (const scale of [1, 1.5, 2, 4]) {
            await view.paint(1, scale);
        }
        await linked.paint(1, 3);
        expect(readImage).toHaveBeenCalledTimes(1);
        expect(view.context.drawImage).toHaveBeenCalledTimes(4);
        expect(linked.context.drawImage).toHaveBeenCalledTimes(1);
        expect(bitmaps[0]!.close).not.toHaveBeenCalled();

        opened.pages.cleanupAll();
        expect(bitmaps[0]!.close).toHaveBeenCalledOnce();
        // A page leased after the teardown starts empty instead of painting a closed bitmap.
        await view.paint(1, 2);
        expect(readImage).toHaveBeenCalledTimes(2);
        expect(bitmaps).toHaveLength(2);
    });

    it('never serves an image decoded from another revision of the same path', async () => {
        const first = openDocument('revision-a');
        const view = createView(first);
        await view.paint(1);
        const second = openDocument('revision-b');
        view.show(second);
        await view.paint(1);
        expect(readImage).toHaveBeenCalledTimes(2);
        expect(readImage.mock.calls.map(([, options]) => options.expectedDocumentRevisionToken)).toEqual([first.revision, second.revision]);
        first.pages.cleanupAll();
        expect(bitmaps[0]!.close).toHaveBeenCalledOnce();
        expect(bitmaps[1]!.close).not.toHaveBeenCalled();
        second.pages.cleanupAll();
    });

    it('keeps decoded images within one byte budget and closes the oldest first', async () => {
        const opened = openDocument('revision-a');
        const view = createView(opened);
        const pagesWithinBudget = Math.floor(PDF_PAGE_IMAGE_CACHE_BYTES / (SIDE * SIDE * 4));
        for (let pageNumber = 1; pageNumber <= pagesWithinBudget + 1; pageNumber += 1) {
            await view.paint(pageNumber);
        }
        expect(bitmaps.map((bitmap) => bitmap.close.mock.calls.length)).toEqual([1, ...Array<number>(pagesWithinBudget).fill(0)]);
        // The newest pages repaint from the cache; the evicted one decodes again.
        await view.paint(pagesWithinBudget + 1);
        await view.paint(2);
        expect(readImage).toHaveBeenCalledTimes(pagesWithinBudget + 1);
        await view.paint(1);
        expect(readImage).toHaveBeenCalledTimes(pagesWithinBudget + 2);
        opened.pages.cleanupAll();
        expect(bitmaps.every((bitmap) => bitmap.close.mock.calls.length === 1)).toBe(true);
    });

    it('keeps an image a running paint still uses until that paint releases it', async () => {
        const opened = openDocument('revision-a');
        const view = createView(opened);
        await view.paint(1);
        view.context.drawImage.mockImplementationOnce(() => {
            // The document closes while this paint holds the cached bitmap.
            opened.pages.cleanupAll();
            expect(bitmaps[0]!.close).not.toHaveBeenCalled();
        });
        await view.paint(1);
        expect(bitmaps[0]!.close).toHaveBeenCalledOnce();
    });

    it('draws a thumbnail of an undecoded scan with the tile renderer and reuses images the page view decoded', async () => {
        const opened = openDocument('revision-a');
        const thumbnails = createView(opened, { width: 240, height: 340 });
        await thumbnails.paint(2, 1);
        expect(readImage).not.toHaveBeenCalled();
        expect(render).toHaveBeenCalledOnce();
        expect(thumbnails.context.fillRect).not.toHaveBeenCalled();

        await createView(opened).paint(1);
        await thumbnails.paint(1, 1);
        expect(readImage).toHaveBeenCalledOnce();
        expect(render).toHaveBeenCalledOnce();
        expect(thumbnails.context.drawImage).toHaveBeenCalledOnce();
        opened.pages.cleanupAll();
    });

    it('sends a page whose codec declines an image straight to the tile renderer on later repaints', async () => {
        const opened = openDocument('revision-a');
        const view = createView(opened);
        readImage.mockResolvedValue({ pixels: null });
        await view.paint(9);
        await view.paint(9, 2);
        await view.paint(9, 3);
        expect(readImage).toHaveBeenCalledOnce();
        expect(render).toHaveBeenCalledTimes(3);
        expect(view.context.fillRect).not.toHaveBeenCalled();
    });

    it('requests targetWidth/targetHeight when downscaling and takes max size across multi-draw occurrences', async () => {
        const opened = openDocument('revision-a');
        const view = createView(opened);
        read.mockResolvedValueOnce({
            commands: [
                { op: 'image', resource: 'ImShared', width: 2000, height: 1000, matrix: [200, 0, 0, 100, 0, 0] },
                { op: 'image', resource: 'ImShared', width: 2000, height: 1000, matrix: [500, 0, 0, 250, 0, 0] },
                { op: 'image', resource: 'ImFull', width: 400, height: 300, matrix: [600, 0, 0, 450, 0, 0] },
            ],
        });
        await view.paint(5, 1);
        expect(readImage).toHaveBeenCalledTimes(2);
        const requests = readImage.mock.calls.map(([, opts]) => opts.request);
        expect(requests).toContainEqual({
            pageNumber: 5,
            resource: 'ImShared',
            width: 2000,
            height: 1000,
            targetWidth: 500,
            targetHeight: 250,
        });
        expect(requests).toContainEqual({
            pageNumber: 5,
            resource: 'ImFull',
            width: 400,
            height: 300,
        });
        opened.pages.cleanupAll();
    });

    it('fetches multiple missing images concurrently with bounded concurrency of 3', async () => {
        const opened = openDocument('revision-a');
        const view = createView(opened);
        read.mockResolvedValueOnce({
            commands: [
                { op: 'image', resource: 'Im1', width: 100, height: 100, matrix: [100, 0, 0, 100, 0, 0] },
                { op: 'image', resource: 'Im2', width: 100, height: 100, matrix: [100, 0, 0, 100, 0, 0] },
                { op: 'image', resource: 'Im3', width: 100, height: 100, matrix: [100, 0, 0, 100, 0, 0] },
                { op: 'image', resource: 'Im4', width: 100, height: 100, matrix: [100, 0, 0, 100, 0, 0] },
            ],
        });
        let inFlight = 0;
        let maxInFlight = 0;
        const gates: Array<ReturnType<typeof Promise.withResolvers<{ pixels: Uint8Array }>>> = [];
        readImage.mockImplementation(() => {
            inFlight += 1;
            maxInFlight = Math.max(maxInFlight, inFlight);
            const gate = Promise.withResolvers<{ pixels: Uint8Array }>();
            gates.push(gate);
            return gate.promise.finally(() => {
                inFlight -= 1;
            });
        });

        const pending = view.paint(6, 1);
        await vi.waitFor(() => {
            expect(gates).toHaveLength(3);
        });
        expect(maxInFlight).toBe(3);

        gates[0]!.resolve({ pixels: new Uint8Array(100 * 100 * 4) });
        await vi.waitFor(() => {
            expect(gates).toHaveLength(4);
        });
        for (const gate of gates.slice(1)) {
            gate.resolve({ pixels: new Uint8Array(100 * 100 * 4) });
        }
        await pending;
        expect(maxInFlight).toBe(3);
        expect(view.context.drawImage).toHaveBeenCalledTimes(4);
        opened.pages.cleanupAll();
    });

    it('classifies stencil decode hints in one pass across mixed orders, nested save/restore, gray/color/alpha, and normal images', async () => {
        const opened = openDocument('revision-stencil');
        const view = createView(opened);
        const rawCommands: TPdfPageDisplayList = [
            // Default black fill
            { op: 'image', resource: 'BlackOnly', width: 64, height: 64, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'image', resource: 'BlackOnly', width: 64, height: 64, matrix: [64, 0, 0, 64, 10, 0], mask: true },
            // black -> white -> black => white
            { op: 'image', resource: 'BlackWhiteBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'setFillColor', rgb: [255, 255, 255] },
            { op: 'image', resource: 'BlackWhiteBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            // white -> black => white
            { op: 'image', resource: 'WhiteBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'setFillColor', rgb: [0, 0, 0] },
            { op: 'image', resource: 'BlackWhiteBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'image', resource: 'WhiteBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            // Nested save/restore
            { op: 'save' },
            { op: 'setFillColor', rgb: [220, 20, 60] },
            { op: 'image', resource: 'NestedColorThenBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'save' },
            { op: 'setFillColor', rgb: [0, 0, 0] },
            { op: 'image', resource: 'NestedBlackOnly', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'restore' },
            { op: 'image', resource: 'RestoredColor', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'restore' },
            { op: 'image', resource: 'NestedColorThenBlack', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            { op: 'image', resource: 'NestedBlackOnly', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            // Gray and color nonblack
            { op: 'setFillColor', rgb: [128, 128, 128] },
            { op: 'image', resource: 'GrayMask', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            // Black fill with alpha stays black
            { op: 'setFillColor', rgb: [0, 0, 0] },
            { op: 'setFillAlpha', alpha: 0.5 },
            { op: 'image', resource: 'BlackAlphaMask', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0], mask: true },
            // Normal image receives no stencil hint
            { op: 'image', resource: 'NormalImage', width: 32, height: 32, matrix: [32, 0, 0, 32, 0, 0] },
        ];
        // Stub OffscreenCanvas 2D context so paintPdfPageImage can tint colored masks in unit tests.
        vi.stubGlobal(
            'OffscreenCanvas',
            class {
                width: number;
                height: number;
                constructor(width: number, height: number) {
                    this.width = width;
                    this.height = height;
                }
                getContext() {
                    return {
                        canvas: this,
                        drawImage: vi.fn(),
                        fillRect: vi.fn(),
                        globalCompositeOperation: 'source-over',
                        fillStyle: '#000',
                    };
                }
            },
        );
        const fetchedOrder: string[] = [];
        readImage.mockImplementation(
            (
                _path,
                { request }: { request: { resource: string; width: number; height: number; targetWidth?: number; targetHeight?: number } },
            ) => {
                fetchedOrder.push(request.resource);
                const w = request.targetWidth ?? request.width;
                const h = request.targetHeight ?? request.height;
                return Promise.resolve({ pixels: new Uint8Array(w * h * 4) });
            },
        );
        read.mockResolvedValueOnce({ commands: rawCommands });

        await view.paint(7, 1);

        const hints = new Map<string, unknown>();
        fetchedOrder.forEach((resource, index) => {
            hints.set(resource, decodeBitmapSpy.mock.calls[index]?.[3]);
        });
        expect(Object.fromEntries(hints)).toEqual({
            BlackOnly: 'black',
            BlackWhiteBlack: 'white',
            WhiteBlack: 'white',
            NestedColorThenBlack: 'white',
            NestedBlackOnly: 'black',
            RestoredColor: 'white',
            GrayMask: 'white',
            BlackAlphaMask: 'black',
            NormalImage: undefined,
        });
        // Max transformed dimensions preserved across multi-draw BlackOnly (32x32 and 64x64).
        expect(readImage.mock.calls.find(([, opts]) => opts.request.resource === 'BlackOnly')?.[1].request).toEqual({
            pageNumber: 7,
            resource: 'BlackOnly',
            width: 64,
            height: 64,
        });
        opened.pages.cleanupAll();
    });

    it('scans the command list once during image preparation regardless of cold mask count', async () => {
        const opened = openDocument('revision-visits');
        const view = createView(opened);
        const rawCommands: TPdfPageDisplayList = [{ op: 'setFillColor', rgb: [0, 0, 0] }];
        for (let i = 0; i < 32; i += 1) {
            rawCommands.push({ op: 'image', resource: `M${i}`, width: 8, height: 8, matrix: [8, 0, 0, 8, i * 8, 0], mask: true });
        }
        for (let i = 0; i < 200; i += 1) {
            rawCommands.push({ op: 'setLineWidth', width: 1 });
        }
        let visits = 0;
        const counted = new Proxy(rawCommands, {
            get(target, prop, receiver) {
                if (typeof prop === 'string' && /^\d+$/.test(prop)) {
                    visits += 1;
                }
                return Reflect.get(target, prop, receiver);
            },
        });
        vi.stubGlobal(
            'OffscreenCanvas',
            class {
                width: number;
                height: number;
                constructor(width: number, height: number) {
                    this.width = width;
                    this.height = height;
                }
                getContext() {
                    return {
                        canvas: this,
                        drawImage: vi.fn(),
                        fillRect: vi.fn(),
                        globalCompositeOperation: 'source-over',
                        fillStyle: '#000',
                    };
                }
            },
        );
        read.mockResolvedValueOnce({ commands: counted });

        await view.paint(8, 1);
        const coldVisits = visits;
        expect(readImage).toHaveBeenCalledTimes(32);

        // Warm repaint visits the same command count (discovery + playback) with zero extra fetches.
        visits = 0;
        readImage.mockClear();
        await view.paint(8, 1);
        expect(readImage).not.toHaveBeenCalled();
        expect(coldVisits).toBe(visits);
        opened.pages.cleanupAll();
    });
});

describe('computeImageTargetDimensions', () => {
    it('computes exact device dimensions across normal, rotated, and upscaled transforms without upscaling beyond native size', () => {
        const item = { width: 2000, height: 1000, matrix: [600, 0, 0, 400, 0, 0] as const };

        // Normal 1x viewport with 2x device transform -> 1200 x 800
        expect(computeImageTargetDimensions(item, [1, 0, 0, -1, 0, 800], [2, 0, 0, 2, 0, 0])).toEqual({
            width: 1200,
            height: 800,
        });

        // 90-degree viewport rotation (0, 1, -1, 0) with 1.5x device transform -> 900 x 600
        expect(computeImageTargetDimensions(item, [0, 1, -1, 0, 800, 0], [1.5, 0, 0, 1.5, 0, 0])).toEqual({
            width: 900,
            height: 600,
        });

        // 180-degree viewport rotation (-1, 0, 0, 1) -> 600 x 400
        expect(computeImageTargetDimensions(item, [-1, 0, 0, 1, 600, 0])).toEqual({
            width: 600,
            height: 400,
        });

        // 270-degree viewport rotation (0, -1, 1, 0) -> 600 x 400
        expect(computeImageTargetDimensions(item, [0, -1, 1, 0, 0, 600])).toEqual({
            width: 600,
            height: 400,
        });

        // Upscaled beyond native dimensions -> clamped to native 2000 x 1000 (no upscaling)
        expect(computeImageTargetDimensions(item, [4, 0, 0, -4, 0, 3200], [2, 0, 0, 2, 0, 0])).toEqual({
            width: 2000,
            height: 1000,
        });

        // Tiny sub-pixel draw -> clamped to at least 1 x 1
        expect(computeImageTargetDimensions(item, [0.0001, 0, 0, -0.0001, 0, 1])).toEqual({
            width: 1,
            height: 1,
        });
    });
});
