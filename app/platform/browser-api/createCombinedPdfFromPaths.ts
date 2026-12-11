import {clamp} from 'es-toolkit/math';
import {ensurePdfExtension, getExtension, isDjvuFileName, isPdfFileName} from '@app/platform/browser-api/browserFileName';
import {BROWSER_COMBINE_IMAGE_EXTENSIONS, buildBrowserByteLimitError} from '@app/platform/browser-api/browserPlatformHelpers';
import {
    BrowserPdfCombineWorkerUnavailableError,
    canUseBrowserPdfCombineWorker,
    cloneCombineWorkerInput,
    combineBrowserImageFilesIntoStoreFile,
    runBrowserPdfCombineWorkerRequest,
} from '@app/platform/browser-api/browserPdfCombineWorkerClient';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';
import {browserDjvuCapability} from '@app/platform/browser-api/browserDjvuCapability';
import {runBrowserDjvuConversion} from '@app/platform/browser-api/browserDjvuConversionPipeline';
import {emitBrowserOpenDocumentDirectBatchProgress} from '@app/platform/browser-api/documentsMenuCapability';
import type {TOpenBatchProgressOperation} from '@contracts/electronApiDocuments';
import {browserDocumentStore, getBrowserDocumentFileName} from '@app/platform/browserDocumentStore';
import {isNativeLegacyDocumentRef, parseDocumentRef} from '@contracts/documentRef';
import {createJobId, parseRequestId} from '@contracts/shared';
import {PdfCombineCapabilityError} from '@contracts/pdfCombineErrors';
import {PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS} from '@contracts/pdfCombineOutputPolicy';
import {createBrowserPdfCombineOutputError} from '@app/platform/browser-api/browserPdfCombineLimits';
import {
    BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES,
    canCombineImageFilesFromStore,
    type IBrowserPdfCombineFileInput,
} from '@contracts/browserPdfCombineWorker';
import {BrowserLogger} from '@app/utils/browserLogger';
import type {ICreateStoredDocumentOptions} from '@app/platform/browser/browserDocumentRepository';
import {writePageStructureDocument} from '@app/platform/browser-api/createBrowserPageOpsCapability';

export interface IBrowserBatchOpenProgress {
    processed: number;
    total: number;
    percent: number;
    elapsedMs: number;
    estimatedRemainingMs: number | null;
}

export interface IBrowserBatchOpenProgressOptions {
    requestId?: string;
    operation?: TOpenBatchProgressOperation;
    onProgress?: (progress: IBrowserBatchOpenProgress) => void;
    signal?: AbortSignal;
    matchImagePageWidths?: boolean;
}

function throwIfCombineAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new DOMException('PDF combine was canceled.', 'AbortError');
    }
}

function assertBrowserCombineSources(paths: string[]) {
    const nativePath = paths.find((path) => isNativeLegacyDocumentRef(path));
    if (!nativePath) {
        return;
    }

    throw new PdfCombineCapabilityError('native-unavailable', `Browser PDF combine cannot process a native document path: ${nativePath}`, {
        operation: 'pdf-combine',
    });
}

/** The stored document a combine writes: by default a transient output its caller removes. */
export interface ICombinedPdfDocument extends Omit<ICreateStoredDocumentOptions, 'mimeType' | 'saveKind'> {
    fileName: string;
}

export function assertBrowserCombinedPdfOutputBytes(bytes: Uint8Array) {
    if (bytes.byteLength === 0) {
        throw createBrowserPdfCombineOutputError();
    }
}

export function emitBatchOpenProgress(
    options: IBrowserBatchOpenProgressOptions | undefined,
    processed: number,
    total: number,
    startedAt: number,
    percentCap = 100,
) {
    const requestId = options?.requestId ? parseRequestId(options.requestId) : null;
    const safeTotal = Math.max(total, 0);
    const safeProcessed = safeTotal > 0 ? clamp(processed, 0, safeTotal) : 0;
    const elapsedMs = Math.max(0, Date.now() - startedAt);
    const percent = safeTotal > 0 ? (safeProcessed / safeTotal) * percentCap : percentCap;
    const estimatedRemainingMs =
        safeProcessed > 0 && safeProcessed < safeTotal
            ? Math.max(0, Math.round((elapsedMs / safeProcessed) * (safeTotal - safeProcessed)))
            : null;
    const progress = {
        processed: safeProcessed,
        total: safeTotal,
        percent,
        elapsedMs,
        estimatedRemainingMs,
    };

    options?.onProgress?.(progress);

    if (!requestId) {
        return;
    }

    emitBrowserOpenDocumentDirectBatchProgress({
        operation: options?.operation ?? 'document-open',
        requestId,
        ...progress,
    });
}

function canCombineBrowserPathsOffThread(paths: string[]) {
    return (
        paths.length > 0 &&
        paths.every((path) => {
            const fileName = getBrowserDocumentFileName(path);
            return isPdfFileName(fileName) || BROWSER_COMBINE_IMAGE_EXTENSIONS.has(getExtension(fileName));
        })
    );
}

async function createBrowserPdfFromDjvuForCombine(path: string, signal?: AbortSignal) {
    throwIfCombineAborted(signal);
    const fileName = getBrowserDocumentFileName(path);
    const outputName = ensurePdfExtension(fileName.replace(/\.[^.]+$/u, ''));
    const outputRef = await browserDocumentStore.createStoredDocument(outputName, new Uint8Array(), {
        mimeType: 'application/pdf',
        saveKind: 'pdf',
        kind: 'output',
        retention: 'transient',
    });
    const jobId = createJobId('browser-pdf-combine-djvu');
    const cancel = () => {
        void browserDjvuCapability.cancel(jobId);
    };
    signal?.addEventListener('abort', cancel, {once: true});
    try {
        let result;
        try {
            throwIfCombineAborted(signal);
            const documentRef = parseDocumentRef(path);
            if (!documentRef) {
                throw new Error(`Invalid browser document reference: ${path}`);
            }
            result = await runBrowserDjvuConversion(documentRef, outputRef, {
                jobId,
                pdfStrategy: 'compact-djvu-aware',
                subsample: 2,
                preserveBookmarks: true,
            });
            throwIfCombineAborted(signal);
        } finally {
            signal?.removeEventListener('abort', cancel);
        }

        if (!result.success) {
            throw new Error(result.error ?? `Failed to convert DjVu file: ${fileName}`);
        }
        return outputRef;
    } catch (error) {
        await browserDocumentStore.remove(outputRef).catch(() => undefined);
        throw error;
    }
}

async function createBrowserCombineInputPaths(paths: string[], signal?: AbortSignal) {
    const convertedRefs: string[] = [];
    const combinePaths: string[] = [];

    try {
        for (let index = 0; index < paths.length; index += 1) {
            throwIfCombineAborted(signal);
            if (index > 0) {
                await yieldToBrowser();
            }

            const path = paths[index]!;
            const fileName = getBrowserDocumentFileName(path);
            if (!isDjvuFileName(fileName)) {
                combinePaths.push(path);
                continue;
            }

            const convertedRef = await createBrowserPdfFromDjvuForCombine(path, signal);
            convertedRefs.push(convertedRef);
            combinePaths.push(convertedRef);
        }

        return {
            combinePaths,
            convertedRefs,
        };
    } catch (error) {
        await Promise.allSettled(convertedRefs.map((ref) => browserDocumentStore.remove(ref)));
        throw error;
    }
}

/** Combines the files at `paths` into the new stored document `output` and returns its ref. */
export async function createCombinedPdfFromPaths(
    paths: string[],
    progressOptions?: IBrowserBatchOpenProgressOptions,
    output: ICombinedPdfDocument = {fileName: 'combined.pdf', kind: 'output', retention: 'transient'},
) {
    throwIfCombineAborted(progressOptions?.signal);
    assertBrowserCombineSources(paths);
    const {combinePaths, convertedRefs} = await createBrowserCombineInputPaths(paths, progressOptions?.signal);
    try {
        return await createCombinedPdfFromPreparedPaths(combinePaths, output, progressOptions);
    } finally {
        if (convertedRefs.length > 0) {
            await Promise.allSettled(convertedRefs.map((ref) => browserDocumentStore.remove(ref)));
        }
    }
}

function toCombineCapabilityError(error: unknown) {
    if (error instanceof BrowserPdfCombineWorkerUnavailableError) {
        return new PdfCombineCapabilityError('native-unavailable', 'Browser PDF combine worker failed to start', {
            operation: 'pdf-combine',
            cause: error,
        });
    }
    return error;
}

/** Combines images in memory, in one wasm32 request: their total stays within what one request holds. */
async function combineImages(paths: string[], signal: AbortSignal | undefined, imagePageWidthPoints?: number) {
    const imageBytes = (await Promise.all(paths.map((path) => browserDocumentStore.stat(path)))).reduce((total, {size}) => total + size, 0);
    if (imageBytes > BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES) {
        throw buildBrowserByteLimitError('Combining these images', BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES, 'inputs');
    }
    const inputs = [];
    for (const path of paths) {
        throwIfCombineAborted(signal);
        inputs.push(
            cloneCombineWorkerInput(
                getBrowserDocumentFileName(path),
                await browserDocumentStore.read(path, {maxBytes: BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES}),
            ),
        );
    }
    try {
        const result = await runBrowserPdfCombineWorkerRequest(
            'combinePdfs',
            {
                inputs,
                ...(imagePageWidthPoints === undefined ? {} : {imagePageWidthPoints}),
            },
            signal,
        );
        assertBrowserCombinedPdfOutputBytes(result.data);
        return result.data;
    } catch (error) {
        throw toCombineCapabilityError(error);
    }
}

class FileBackedCombineUnavailableError extends Error {}

const PDF_DOCUMENT_OPTIONS = {mimeType: 'application/pdf', saveKind: 'pdf'} as const;

/**
 * Combines the stored images at `paths` into the new stored document `fileName` with the file-backed engine,
 * which reads each image where it is stored and writes a scratch file the store promotes to a revision, so
 * neither their total nor the PDF is bounded by one wasm32 request. Null when this browser cannot (a store
 * without files, or no file-backed engine); the caller then combines them in memory.
 */
async function combineImagesIntoStoredDocument(
    paths: string[],
    fileName: string,
    options: ICreateStoredDocumentOptions,
    signal: AbortSignal | undefined,
    onProgress?: (processed: number, total: number) => void,
    imagePageWidthPoints?: number,
) {
    const fileNames = paths.map((path) => getBrowserDocumentFileName(path));
    if (!canCombineImageFilesFromStore(fileNames)) {
        return null;
    }
    const inputs: IBrowserPdfCombineFileInput[] = [];
    for (const [index, path] of paths.entries()) {
        throwIfCombineAborted(signal);
        inputs.push({fileName: fileNames[index]!, blob: await browserDocumentStore.readableBlob(path)});
    }
    const ref = await browserDocumentStore.createStoredDocument(fileName, new Uint8Array(), options);
    try {
        await browserDocumentStore.rewrite(
            ref,
            // The new document's own revision, which a working copy requires.
            (await browserDocumentStore.getDocumentRevision(ref)).token,
            async (_empty, output) => {
                if (output === null) {
                    throw new FileBackedCombineUnavailableError('This document store keeps no files');
                }
                const result = await combineBrowserImageFilesIntoStoreFile(inputs, output, {
                    ...(signal ? {signal} : {}),
                    ...(onProgress ? {onProgress} : {}),
                    ...(imagePageWidthPoints === undefined ? {} : {imagePageWidthPoints}),
                });
                if (result.status === 'unavailable') {
                    throw new FileBackedCombineUnavailableError(result.reason);
                }
                if (result.status === 'storage-full') {
                    throw new DOMException("The browser's storage is full. Free space for this site and try again.", 'QuotaExceededError');
                }
                return undefined;
            },
            {imported: true, combineScratch: true},
        );
        return ref;
    } catch (error) {
        await browserDocumentStore.remove(ref).catch(() => undefined);
        if (error instanceof FileBackedCombineUnavailableError) {
            BrowserLogger.info('browser-wasm', 'Combining images in memory: the file-backed combine is unavailable', {
                reason: error.message,
            });
            return null;
        }
        throw toCombineCapabilityError(error);
    }
}

/**
 * PDFs are merged by the page tool, which reads each where it is and writes the output into the stored
 * document; each run of images becomes one PDF first.
 */
async function createCombinedPdfFromPreparedPaths(
    paths: string[],
    output: ICombinedPdfDocument,
    progressOptions?: IBrowserBatchOpenProgressOptions,
) {
    const signal = progressOptions?.signal;
    throwIfCombineAborted(signal);
    const startedAt = Date.now();

    if (!canCombineBrowserPathsOffThread(paths)) {
        throw new PdfCombineCapabilityError('native-unavailable', 'Browser PDF combine does not support this input set', {
            operation: 'pdf-combine',
        });
    }

    if (!canUseBrowserPdfCombineWorker()) {
        throw new PdfCombineCapabilityError('native-unavailable', 'Browser PDF combine worker is unavailable', {operation: 'pdf-combine'});
    }

    const isPdf = (path: string) => isPdfFileName(getBrowserDocumentFileName(path));
    const isTiff = (path: string) => {
        const extension = getExtension(getBrowserDocumentFileName(path));
        return extension === '.tif' || extension === '.tiff';
    };
    const images = paths.filter((path) => !isPdf(path));
    const imagePageWidthPoints = progressOptions?.matchImagePageWidths === true ? PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS : undefined;
    const {fileName, ...stored} = output;
    const options = {...stored, ...PDF_DOCUMENT_OPTIONS};
    if (images.length === paths.length) {
        // The file-backed engine takes TIFF frames and EXIF-rotated JPEGs in one request, as desktop does.
        const ref = await combineImagesIntoStoredDocument(
            paths,
            fileName,
            options,
            signal,
            (processed, total) => emitBatchOpenProgress(progressOptions, processed, total, startedAt, 95),
            imagePageWidthPoints,
        );
        if (ref !== null) {
            emitBatchOpenProgress(progressOptions, paths.length, paths.length, startedAt, 95);
            return ref;
        }
    }
    // Keep TIFF runs separate from other images so EXIF-rotated JPEGs use V5 page specs
    // without breaking TIFF frame streaming (V1).
    const splitsTiffFromOtherImages = images.some(isTiff) && images.some((path) => !isTiff(path));
    if (images.length === paths.length && !splitsTiffFromOtherImages) {
        const data = await combineImages(paths, signal, imagePageWidthPoints);
        emitBatchOpenProgress(progressOptions, paths.length, paths.length, startedAt, 95);
        return browserDocumentStore.createStoredDocument(fileName, data, options);
    }

    const sources: Blob[] = [];
    const runRefs: string[] = [];
    try {
        for (let index = 0; index < paths.length;) {
            throwIfCombineAborted(signal);
            if (isPdf(paths[index]!)) {
                sources.push(await browserDocumentStore.readableBlob(paths[index]!));
                index += 1;
            } else {
                const chunkIsTiff = isTiff(paths[index]!);
                let end = index;
                while (end < paths.length && !isPdf(paths[end]!) && isTiff(paths[end]!) === chunkIsTiff) {
                    end += 1;
                }
                const run = paths.slice(index, end);
                const runRef = await combineImagesIntoStoredDocument(
                    run,
                    'combined-images.pdf',
                    {kind: 'output', retention: 'transient', ...PDF_DOCUMENT_OPTIONS},
                    signal,
                    undefined,
                    imagePageWidthPoints,
                );
                if (runRef === null) {
                    sources.push(new Blob([(await combineImages(run, signal, imagePageWidthPoints)) as Uint8Array<ArrayBuffer>]));
                } else {
                    runRefs.push(runRef);
                    sources.push(await browserDocumentStore.readableBlob(runRef));
                }
                index = end;
            }
            emitBatchOpenProgress(progressOptions, index, paths.length, startedAt, 80);
        }
        const ref = await browserDocumentStore.createStoredDocument(fileName, new Uint8Array(), options);
        try {
            await writePageStructureDocument(ref, {kind: 'merge'}, sources, signal);
        } catch (error) {
            await browserDocumentStore.remove(ref).catch(() => undefined);
            throw error;
        }
        emitBatchOpenProgress(progressOptions, paths.length, paths.length, startedAt, 95);
        return ref;
    } finally {
        await Promise.allSettled(runRefs.map((ref) => browserDocumentStore.remove(ref)));
    }
}
