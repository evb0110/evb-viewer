import type { IAnnotationImageReference, IPlacedImageEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { TPdfDocumentView } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import { formatCompactPdfAnnotationRef } from '@app/utils/pdfAnnotationRefs';
import { BrowserLogger } from '@app/utils/browserLogger';
import { pageIndexToPageNumber } from '@contracts/pageNumbers';

// Canvas data URLs contain ASCII base64, so their string length is their byte
// length. Keep one document's resolved stamp images bounded while letting the
// document proxy itself remain weakly referenced.
const MAX_PDF_STAMP_IMAGE_CACHE_BYTES = 32 * 1024 * 1024;
const MAX_STAMP_IMAGE_PIXELS = 16 * 1024 * 1024;
const MAX_STAMP_IMAGE_DIMENSION = 32_768;

export interface IPdfStampImageData {
    readonly width: number;
    readonly height: number;
    readonly pixels: Uint8Array;
}

export interface IPdfStampImageCache {
    readonly byteLength: number;
    get: (imageRef: string) => string | undefined;
    set: (imageRef: string, dataUrl: string) => void;
}

export function createPdfStampImageCache(maxBytes = MAX_PDF_STAMP_IMAGE_CACHE_BYTES): IPdfStampImageCache {
    const entries = new Map<string, string>();
    let byteLength = 0;

    function remove(imageRef: string) {
        const existing = entries.get(imageRef);
        if (existing === undefined) {
            return;
        }
        entries.delete(imageRef);
        byteLength -= existing.length;
    }

    return {
        get byteLength() {
            return byteLength;
        },
        get(imageRef) {
            const dataUrl = entries.get(imageRef);
            if (dataUrl === undefined) {
                return undefined;
            }
            // Map insertion order is the LRU order. A hit becomes most recent.
            entries.delete(imageRef);
            entries.set(imageRef, dataUrl);
            return dataUrl;
        },
        set(imageRef, dataUrl) {
            remove(imageRef);
            if (dataUrl.length > maxBytes) {
                return;
            }
            entries.set(imageRef, dataUrl);
            byteLength += dataUrl.length;
            while (byteLength > maxBytes) {
                const oldestImageRef = entries.keys().next().value;
                if (oldestImageRef === undefined) {
                    byteLength = 0;
                    return;
                }
                remove(oldestImageRef);
            }
        },
    };
}

function formatStampImageCacheKey(sourceImage: IAnnotationImageReference) {
    return `${formatCompactPdfAnnotationRef(sourceImage)}:${sourceImage.byteLength}:${sourceImage.sha256.toLowerCase()}`;
}

export function encodeStampImageDataUrl(image: IPdfStampImageData) {
    if (typeof document === 'undefined') {
        return null;
    }
    const { width, height, pixels } = image;
    if (
        !Number.isSafeInteger(width) ||
        width <= 0 ||
        width > MAX_STAMP_IMAGE_DIMENSION ||
        !Number.isSafeInteger(height) ||
        height <= 0 ||
        height > MAX_STAMP_IMAGE_DIMENSION ||
        width * height > MAX_STAMP_IMAGE_PIXELS ||
        !(pixels instanceof Uint8Array) ||
        pixels.byteLength !== width * height * 4
    ) {
        return null;
    }
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    try {
        const context = canvas.getContext('2d');
        if (!context) {
            return null;
        }
        const output = context.createImageData(width, height);
        output.data.set(pixels);
        context.putImageData(output, 0, 0);
        return canvas.toDataURL('image/png');
    } catch (error) {
        BrowserLogger.warn('annotations', 'Failed to convert imported stamp image', error);
        return null;
    } finally {
        canvas.width = 0;
        canvas.height = 0;
    }
}

function awaitWithAbort<T>(promise: Promise<T>, signal: AbortSignal): Promise<T | null> {
    if (signal.aborted) {
        void promise.catch(() => {});
        return Promise.resolve(null);
    }
    return new Promise<T | null>((resolve, reject) => {
        const onAbort = () => {
            cleanup();
            void promise.catch(() => {});
            resolve(null);
        };
        const cleanup = () => {
            signal.removeEventListener('abort', onAbort);
        };
        signal.addEventListener('abort', onAbort, { once: true });
        promise.then(
            (value) => {
                cleanup();
                resolve(value);
            },
            (error: unknown) => {
                cleanup();
                reject(error);
            },
        );
    });
}

export function createPdfAnnotationStampImageResolver(documentSession: Pick<TPdfDocumentView, 'pdfDocument' | 'leasePage'>) {
    const stampImageCacheByDocument = new WeakMap<object, IPdfStampImageCache>();
    const stampImageRequestsByDocument = new WeakMap<object, Map<string, Promise<string | null>>>();

    return async function resolveStampImage(entity: IPlacedImageEntity) {
        const sourceImage = entity.image;
        if ('kind' in sourceImage) {
            return `data:${sourceImage.mimeType};base64,${sourceImage.dataBase64}`;
        }
        const pdfDocument = documentSession.pdfDocument.value;
        if (!pdfDocument) {
            return null;
        }
        const cacheKey = formatStampImageCacheKey(sourceImage);
        const cachedImages = stampImageCacheByDocument.get(pdfDocument) ?? createPdfStampImageCache();
        stampImageCacheByDocument.set(pdfDocument, cachedImages);
        const cachedImage = cachedImages.get(cacheKey);
        if (cachedImage !== undefined) {
            return cachedImage;
        }
        const requestKey = `${entity.pageIndex}:${cacheKey}`;
        const pendingRequests = stampImageRequestsByDocument.get(pdfDocument) ?? new Map<string, Promise<string | null>>();
        stampImageRequestsByDocument.set(pdfDocument, pendingRequests);
        const pendingRequest = pendingRequests.get(requestKey);
        if (pendingRequest) {
            return pendingRequest;
        }
        const request = (async () => {
            let lease: Awaited<ReturnType<TPdfDocumentView['leasePage']>> | null = null;
            const controller = new AbortController();
            const stopWatchingDocument = watch(
                documentSession.pdfDocument,
                (current) => {
                    if (current !== pdfDocument) {
                        controller.abort();
                    }
                },
                { flush: 'sync' },
            );
            try {
                lease = await documentSession.leasePage(pageIndexToPageNumber(entity.pageIndex), 'transient-background');
                if (documentSession.pdfDocument.value !== pdfDocument || controller.signal.aborted) {
                    return null;
                }
                const stampImage = await awaitWithAbort(
                    lease.page.getStampImage(
                        {
                            num: sourceImage.objectNumber,
                            gen: sourceImage.generationNumber,
                        },
                        controller.signal,
                    ),
                    controller.signal,
                );
                if (!stampImage || documentSession.pdfDocument.value !== pdfDocument || controller.signal.aborted) {
                    return null;
                }
                const dataUrl = encodeStampImageDataUrl(stampImage);
                if (dataUrl && documentSession.pdfDocument.value === pdfDocument && !controller.signal.aborted) {
                    cachedImages.set(cacheKey, dataUrl);
                }
                return dataUrl;
            } catch (error) {
                if (controller.signal.aborted) {
                    return null;
                }
                BrowserLogger.warn('pdf-annotations', 'Failed to resolve persisted stamp image', {
                    pageNumber: entity.pageIndex + 1,
                    error,
                });
                return null;
            } finally {
                stopWatchingDocument();
                lease?.release();
            }
        })();
        pendingRequests.set(requestKey, request);
        try {
            return await request;
        } finally {
            if (pendingRequests.get(requestKey) === request) {
                pendingRequests.delete(requestKey);
            }
        }
    };
}
