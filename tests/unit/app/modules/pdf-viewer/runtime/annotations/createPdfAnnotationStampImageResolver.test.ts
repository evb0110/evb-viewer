import { computed, ref, shallowRef } from 'vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { IPlacedImageEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import {
    createPdfAnnotationStampImageResolver,
    createPdfStampImageCache,
    encodeStampImageDataUrl,
    type IPdfStampImageData,
} from '@app/modules/pdf-viewer/runtime/annotations/createPdfAnnotationStampImageResolver';
import type { IPdfDocument, IPdfPage, IPdfRef } from '@app/types/pdfDocument';
import { setBrowserLogSink } from '@app/utils/browserLogger';

const baseEntity = {
    kind: 'placed-image',
    identity: { id: 'stamp-1' },
    pageIndex: 0,
    revision: 0,
    persistedRevision: -1,
    deleted: false,
    createdAt: null,
    modifiedAt: null,
    author: null,
    rect: {
        left: 0,
        top: 0,
        width: 0.2,
        height: 0.2,
    },
    rotation: 37,
    image: {
        objectNumber: 11,
        generationNumber: 0,
        byteLength: 8,
        sha256: 'a'.repeat(64),
    },
} as IPlacedImageEntity;

function stubCanvas(dataUrl = 'data:image/png;base64,stamp') {
    const outputs: Array<{ width: number; height: number; data: Uint8ClampedArray }> = [];
    const context = {
        createImageData: vi.fn((width: number, height: number) => {
            const output = { width, height, data: new Uint8ClampedArray(width * height * 4) };
            outputs.push(output);
            return output;
        }),
        putImageData: vi.fn(),
    };
    const canvas = {
        width: 0,
        height: 0,
        getContext: vi.fn(() => context),
        toDataURL: vi.fn(() => dataUrl),
    };
    vi.stubGlobal('document', { createElement: vi.fn(() => canvas) });
    return { canvas, context, outputs };
}

function createStampPageFixture(getStampImage: (ref: IPdfRef, signal: AbortSignal) => Promise<IPdfStampImageData | null>) {
    const page = {
        pageNumber: 1,
        rotate: 90,
        view: [0, 0, 100, 100],
        getStampImage: vi.fn(getStampImage),
        getViewport: vi.fn(),
        getTextContent: vi.fn(),
        streamTextContent: vi.fn(),
        getAnnotations: vi.fn(),
        getSourceDpi: vi.fn(),
        render: vi.fn(),
        cleanup: vi.fn(),
    } satisfies IPdfPage;
    const pdfDoc: IPdfDocument = {
        numPages: 1,
        getPage: vi.fn(async () => page),
        getPageLabels: vi.fn(),
        getDestination: vi.fn(),
        getPageIndex: vi.fn(),
        cleanup: vi.fn(),
        loadingTask: { destroy: vi.fn() },
    };
    const activeDocument = shallowRef<IPdfDocument | null>(pdfDoc);
    const pdfDocument = computed(() => activeDocument.value);
    const release = vi.fn();
    const leasePage = vi.fn(async () => ({
        page,
        release,
    }));
    return { page, pdfDoc, activeDocument, pdfDocument, release, leasePage };
}

describe('createPdfAnnotationStampImageResolver', () => {
    afterEach(() => {
        setBrowserLogSink(() => {});
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('displays an unsaved raster from canonical bytes without reading the PDF', async () => {
        const leasePage = vi.fn();
        const resolveImage = createPdfAnnotationStampImageResolver({
            pdfDocument: computed(() => null),
            leasePage,
        });
        const raster: IPlacedImageEntity = {
            ...baseEntity,
            image: {
                kind: 'raster',
                mimeType: 'image/png',
                dataBase64: 'AQID',
                byteLength: 3,
                sha256: 'a'.repeat(64),
                width: 2,
                height: 1,
            },
        };
        expect(await resolveImage(raster)).toBe('data:image/png;base64,AQID');
        expect(leasePage).not.toHaveBeenCalled();
    });

    it('resolves a persisted stamp via page.getStampImage, preserves straight RGBA alpha, caches by content identity, and releases the lease', async () => {
        const { canvas, context, outputs } = stubCanvas('data:image/png;base64,alpha-stamp');
        const pixels = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 128]);
        const fixture = createStampPageFixture(async () => ({
            width: 2,
            height: 1,
            pixels,
        }));
        const resolveImage = createPdfAnnotationStampImageResolver(fixture);

        await expect(resolveImage(baseEntity)).resolves.toBe('data:image/png;base64,alpha-stamp');
        expect(fixture.leasePage).toHaveBeenCalledWith(1, 'transient-background');
        expect(fixture.page.getStampImage).toHaveBeenCalledOnce();
        expect(fixture.page.getStampImage).toHaveBeenCalledWith({ num: 11, gen: 0 }, expect.any(AbortSignal));
        expect(fixture.page.render).not.toHaveBeenCalled();
        expect(context.createImageData).toHaveBeenCalledWith(2, 1);
        expect(outputs[0]?.data).toEqual(new Uint8ClampedArray([255, 0, 0, 255, 0, 255, 0, 128]));
        expect(context.putImageData).toHaveBeenCalledWith(outputs[0], 0, 0);
        expect(canvas.width).toBe(0);
        expect(canvas.height).toBe(0);
        expect(fixture.release).toHaveBeenCalledOnce();

        // Second call with same object ref and content identity (case-insensitive sha256) hits cache.
        const sameContentUpperSha: IPlacedImageEntity = {
            ...baseEntity,
            image: {
                objectNumber: 11,
                generationNumber: 0,
                byteLength: 8,
                sha256: 'A'.repeat(64),
            },
        };
        await expect(resolveImage(sameContentUpperSha)).resolves.toBe('data:image/png;base64,alpha-stamp');
        expect(fixture.leasePage).toHaveBeenCalledOnce();

        // Different content identity for the same object ref does not collide in cache.
        const differentContent: IPlacedImageEntity = {
            ...baseEntity,
            image: {
                objectNumber: 11,
                generationNumber: 0,
                byteLength: 8,
                sha256: 'b'.repeat(64),
            },
        };
        await expect(resolveImage(differentContent)).resolves.toBe('data:image/png;base64,alpha-stamp');
        expect(fixture.leasePage).toHaveBeenCalledTimes(2);
        expect(fixture.release).toHaveBeenCalledTimes(2);
    });

    it('deduplicates concurrent in-flight requests for the same stamp on the same page', async () => {
        stubCanvas('data:image/png;base64,deduped');
        const deferred = Promise.withResolvers<IPdfStampImageData | null>();
        const fixture = createStampPageFixture(() => deferred.promise);
        const resolveImage = createPdfAnnotationStampImageResolver(fixture);

        const first = resolveImage(baseEntity);
        const second = resolveImage(baseEntity);
        await vi.waitFor(() => expect(fixture.page.getStampImage).toHaveBeenCalledOnce());
        deferred.resolve({ width: 1, height: 1, pixels: new Uint8Array([10, 20, 30, 40]) });

        await expect(Promise.all([first, second])).resolves.toEqual(['data:image/png;base64,deduped', 'data:image/png;base64,deduped']);
        expect(fixture.leasePage).toHaveBeenCalledOnce();
        expect(fixture.release).toHaveBeenCalledOnce();
    });

    it('does not resolve or cache a stamp after the document changes during getStampImage', async () => {
        const { canvas } = stubCanvas('data:image/png;base64,stale');
        const firstDocument = {};
        const replacementDocument = {};
        const pdfDocument = ref<object | null>(firstDocument);
        const deferred = Promise.withResolvers<IPdfStampImageData | null>();
        let capturedSignal: AbortSignal | undefined;
        const page = {
            pageNumber: 1,
            getStampImage: vi.fn((_ref: IPdfRef, signal: AbortSignal) => {
                capturedSignal = signal;
                return deferred.promise;
            }),
        };
        const release = vi.fn();
        const documentSession = {
            pdfDocument,
            leasePage: vi.fn(async () => ({
                page,
                release,
            })),
        };
        const resolveStampImage = createPdfAnnotationStampImageResolver(documentSession as never);

        const request = resolveStampImage(baseEntity);
        await vi.waitFor(() => expect(page.getStampImage).toHaveBeenCalledOnce());
        pdfDocument.value = replacementDocument;

        await expect(request).resolves.toBeNull();
        expect(capturedSignal?.aborted).toBe(true);
        expect(canvas.toDataURL).not.toHaveBeenCalled();
        expect(release).toHaveBeenCalledOnce();

        deferred.resolve({ width: 1, height: 1, pixels: new Uint8Array([1, 2, 3, 255]) });
        await deferred.promise;
        expect(release).toHaveBeenCalledOnce();
        expect(canvas.toDataURL).not.toHaveBeenCalled();
    });

    it('releases the page immediately when the document closes before getStampImage settles', async () => {
        const { canvas } = stubCanvas('data:image/png;base64,closed');
        const deferred = Promise.withResolvers<IPdfStampImageData | null>();
        let capturedSignal: AbortSignal | undefined;
        const fixture = createStampPageFixture((_ref, signal) => {
            capturedSignal = signal;
            return deferred.promise;
        });
        const resolveImage = createPdfAnnotationStampImageResolver(fixture);

        const request = resolveImage(baseEntity);
        await vi.waitFor(() => expect(fixture.page.getStampImage).toHaveBeenCalledOnce());
        fixture.activeDocument.value = null;

        await expect(request).resolves.toBeNull();
        expect(capturedSignal?.aborted).toBe(true);
        expect(fixture.release).toHaveBeenCalledOnce();
        expect(canvas.toDataURL).not.toHaveBeenCalled();

        deferred.reject(new Error('late worker abort'));
        await Promise.resolve();
        expect(fixture.release).toHaveBeenCalledOnce();
        expect(canvas.toDataURL).not.toHaveBeenCalled();
    });

    it('returns null without caching when getStampImage returns null or throws', async () => {
        const retained: string[] = [];
        setBrowserLogSink((entry) => {
            if (entry.level === 'warn' || entry.level === 'error') {
                retained.push(JSON.stringify(entry));
            }
        });
        vi.stubGlobal('window', {});

        const nullFixture = createStampPageFixture(async () => null);
        const resolveNull = createPdfAnnotationStampImageResolver(nullFixture);
        await expect(resolveNull(baseEntity)).resolves.toBeNull();
        expect(nullFixture.release).toHaveBeenCalledOnce();

        const failFixture = createStampPageFixture(async () => {
            throw new Error('WASM stamp decode failed');
        });
        const resolveFail = createPdfAnnotationStampImageResolver(failFixture);
        await expect(resolveFail(baseEntity)).resolves.toBeNull();
        expect(failFixture.release).toHaveBeenCalledOnce();
        expect(retained.join(' ')).toContain('WASM stamp decode failed');
    });

    it('encodes sub-view Uint8Array slices and rejects invalid dimensions or mismatched pixel buffers', () => {
        const { outputs } = stubCanvas('data:image/png;base64,subview');
        const backing = new Uint8Array([99, 99, 1, 2, 3, 4, 5, 6, 7, 8, 88]);
        const subview = backing.subarray(2, 10);
        expect(encodeStampImageDataUrl({ width: 2, height: 1, pixels: subview })).toBe('data:image/png;base64,subview');
        expect(outputs[0]?.data).toEqual(new Uint8ClampedArray([1, 2, 3, 4, 5, 6, 7, 8]));

        expect(encodeStampImageDataUrl({ width: 0, height: 1, pixels: new Uint8Array(0) })).toBeNull();
        expect(encodeStampImageDataUrl({ width: 32_769, height: 1, pixels: new Uint8Array(0) })).toBeNull();
        expect(encodeStampImageDataUrl({ width: 4096, height: 4097, pixels: new Uint8Array(0) })).toBeNull();
        expect(encodeStampImageDataUrl({ width: 2, height: 1, pixels: new Uint8Array(4) })).toBeNull();
    });

    it('keeps the stamp data-url cache within its byte budget using LRU eviction', () => {
        const cache = createPdfStampImageCache(10);

        cache.set('first', '1234');
        cache.set('second', '5678');
        expect(cache.byteLength).toBe(8);

        expect(cache.get('first')).toBe('1234');
        cache.set('third', 'abcd');

        expect(cache.get('second')).toBeUndefined();
        expect(cache.get('first')).toBe('1234');
        expect(cache.get('third')).toBe('abcd');
        expect(cache.byteLength).toBe(8);

        cache.set('too-large', '12345678901');
        expect(cache.get('too-large')).toBeUndefined();
        expect(cache.byteLength).toBe(8);
    });

    it('#1608 retains the image conversion cause when an imported stamp cannot be drawn', () => {
        const retained: string[] = [];
        setBrowserLogSink((entry) => {
            if (entry.level === 'warn' || entry.level === 'error') {
                retained.push(JSON.stringify(entry));
            }
        });
        vi.stubGlobal('window', {});
        vi.stubGlobal('document', {
            createElement: () => ({
                width: 0,
                height: 0,
                getContext: () => ({
                    createImageData: () => ({ data: new Uint8ClampedArray(8) }),
                    putImageData: () => {
                        throw new Error('Stamp canvas detached');
                    },
                }),
            }),
        });
        expect(encodeStampImageDataUrl({ width: 2, height: 1, pixels: new Uint8Array(8) })).toBeNull();
        expect(retained.join(' ')).toContain('Stamp canvas detached');
    });
});
