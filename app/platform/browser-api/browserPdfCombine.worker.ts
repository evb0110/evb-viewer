import '@app/platform/legacyBrowserBuiltins';
import { createWasmIdentityObserver, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { DEFAULT_TIFF_DECODE_MAX_FRAMES, readTiffFrameDimensionsFromBytes } from '@pdf-core/iterateDecodedTiffFrames';
import type {
    IBrowserPdfCombineInput,
    IBrowserPdfCombineWasmImagePreprocessing,
    IBrowserPdfCombineWasmPageSpec,
    TBrowserPdfCombineWorkerRequest,
    TBrowserPdfCombineWorkerResponse,
} from '@contracts/browserPdfCombineWorker';
import {
    BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS,
    BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES,
    getBrowserPdfCombineWorkerRequestId,
    parseBrowserPdfCombineWorkerRequest,
} from '@contracts/browserPdfCombineWorker';
import {
    BROWSER_COMBINE_IMAGE_EXTENSIONS,
    getBrowserFileExtension,
    buildBrowserByteLimitError,
} from '@app/platform/browser-api/browserPlatformHelpers';
import {
    tryCombineImageInputsWithWasm,
    type ITryCombineImageInputsWasmOptions,
} from '@app/platform/browser-api/tryCombineImageInputsWithWasm';
import { handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { getErrorMessage } from '@app/utils/error';
import { classifyBrowserDirectWasmImage, readBrowserRasterImageMetadata } from '@app/platform/browser-api/browserRasterImageMetadata';
import { exifOrientationRotationDegrees } from '@pdf-core/rasterImageMetadata';
import { findSerializableErrorEnvelope, SerializableError } from '@contracts/serializableError';
import { NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { createBrowserPdfCombineOutputError } from '@app/platform/browser-api/browserPdfCombineLimits';
import { createPdfCombineOutputTooLargeError } from '@contracts/pdfCombineOutputPolicy';
import { combineImageFilesIntoStoreFile, readImageCombineHostMemorySample } from '@app/platform/browser-api/browserPdfImageCombineHost';

const MAX_INPUT_BYTES = BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES;
function assertImageDimensions(width: number, height: number, fileName: string) {
    if (width < 1 || height < 1 || width > BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS / height) {
        throw new Error(`ERR_BROWSER_PDF_COMBINE_IMAGE_TOO_LARGE:${fileName}`);
    }
}

function isNetpbmExtension(extension: string) {
    return extension === '.pbm' || extension === '.pgm' || extension === '.ppm';
}

async function convertWorkerImageBytesToPng(fileName: string, bytes: Uint8Array) {
    if (typeof createImageBitmap !== 'function' || typeof OffscreenCanvas === 'undefined') {
        throw new Error('ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_IMAGE_RUNTIME');
    }

    const extension = getBrowserFileExtension(fileName);
    const metadata = readBrowserRasterImageMetadata(bytes, extension);
    if (!metadata) {
        throw new Error(`ERR_BROWSER_PDF_COMBINE_UNREADABLE_IMAGE_HEADER:${fileName}`);
    }
    assertImageDimensions(metadata.width, metadata.height, fileName);
    const blob = new Blob([
        bytes.buffer instanceof ArrayBuffer ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength) : Uint8Array.from(bytes),
    ]);
    const bitmap = await createImageBitmap(blob);

    try {
        assertImageDimensions(bitmap.width, bitmap.height, fileName);
        const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
        const context = canvas.getContext('2d');
        if (!context) {
            throw new Error('ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_IMAGE_RUNTIME');
        }
        context.drawImage(bitmap, 0, 0);
        const pngBlob = await canvas.convertToBlob({ type: 'image/png' });
        return new Uint8Array(await pngBlob.arrayBuffer());
    } finally {
        bitmap.close();
    }
}

function validateWorkerInput(input: IBrowserPdfCombineInput) {
    const extension = getBrowserFileExtension(input.fileName);
    if (isNetpbmExtension(extension)) {
        return;
    }
    if (extension === '.tif' || extension === '.tiff') {
        // Frame sizes come from the page directories; WASM decodes one frame at a time, as desktop does.
        const frames = readTiffFrameDimensionsFromBytes(input.data, {
            maxFrames: DEFAULT_TIFF_DECODE_MAX_FRAMES,
            maxPixels: BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS,
            sourceLabel: input.fileName,
        });
        for (const { width, height } of frames) {
            assertImageDimensions(width, height, input.fileName);
        }
        if (frames.length === 0) {
            throw new Error(`ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_INPUT:${input.fileName}`);
        }
        return;
    }

    if (!BROWSER_COMBINE_IMAGE_EXTENSIONS.has(extension)) {
        throw new Error(`ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_INPUT:${input.fileName}`);
    }
    const metadata = readBrowserRasterImageMetadata(input.data, extension);
    if (!metadata) {
        throw new Error(`ERR_BROWSER_PDF_COMBINE_UNREADABLE_IMAGE_HEADER:${input.fileName}`);
    }
    assertImageDimensions(metadata.width, metadata.height, input.fileName);
}

function getExifRotationDegrees(input: IBrowserPdfCombineInput) {
    const metadata = readBrowserRasterImageMetadata(input.data, getBrowserFileExtension(input.fileName));
    return metadata ? exifOrientationRotationDegrees(metadata.orientation) : 0;
}

function buildExifRotationPreprocessing(inputs: IBrowserPdfCombineInput[]): IBrowserPdfCombineWasmImagePreprocessing | undefined {
    if (!inputs.some((input) => getExifRotationDegrees(input) !== 0)) {
        return undefined;
    }
    const pageSizes = inputs.map((input) => {
        const metadata = readBrowserRasterImageMetadata(input.data, getBrowserFileExtension(input.fileName));
        if (!metadata) {
            throw new Error(`ERR_BROWSER_PDF_COMBINE_UNREADABLE_IMAGE_HEADER:${input.fileName}`);
        }
        const dpi = metadata.dpi > 0 ? metadata.dpi : 72;
        return {
            widthPoints: (metadata.width * 72) / dpi,
            heightPoints: (metadata.height * 72) / dpi,
        };
    });
    return {
        pageSizes,
        pageSpecs: inputs.map((input, index) => ({
            kind: 'image' as const,
            pageSize: pageSizes[index]!,
            rotationDegrees: getExifRotationDegrees(input),
            image: input,
        })),
    };
}

function buildFlatBmpPageSizePreprocessing(inputs: IBrowserPdfCombineInput[]): ITryCombineImageInputsWasmOptions | undefined {
    let hasOverride = false;
    const flatPageSizes = inputs.map((input) => {
        const extension = getBrowserFileExtension(input.fileName);
        if (extension !== '.bmp') {
            return null;
        }
        const classification = classifyBrowserDirectWasmImage(input.data, extension);
        if (!classification.canDirectDecode || !classification.needsExplicit72DpiPageSize) {
            return null;
        }
        const metadata = readBrowserRasterImageMetadata(input.data, extension);
        if (!metadata) {
            throw new Error(`ERR_BROWSER_PDF_COMBINE_UNREADABLE_IMAGE_HEADER:${input.fileName}`);
        }
        hasOverride = true;
        return {
            widthPoints: metadata.width,
            heightPoints: metadata.height,
        };
    });
    return hasOverride ? { flatPageSizes } : undefined;
}

async function prepareWorkerInput(input: IBrowserPdfCombineInput, allowDirectRaster = true): Promise<IBrowserPdfCombineInput> {
    validateWorkerInput(input);
    const extension = getBrowserFileExtension(input.fileName);
    if (extension !== '.bmp' && extension !== '.gif' && extension !== '.webp') {
        return input;
    }
    if (allowDirectRaster && classifyBrowserDirectWasmImage(input.data, extension).canDirectDecode) {
        return input;
    }

    return {
        fileName: `${input.fileName.slice(0, -extension.length)}.png`,
        data: await convertWorkerImageBytesToPng(input.fileName, input.data),
    };
}

async function preparePageSpec(spec: IBrowserPdfCombineWasmPageSpec): Promise<IBrowserPdfCombineWasmPageSpec> {
    const prepared: IBrowserPdfCombineWasmPageSpec = { ...spec };
    if (spec.image) {
        const allowDirectRaster = spec.kind === 'image' && (spec.ppiCap ?? 0) === 0 && (spec.jpegQuality ?? 0) === 0;
        prepared.image = await prepareWorkerInput(spec.image, allowDirectRaster);
    }
    if (spec.background) {
        prepared.background = await prepareWorkerInput(spec.background, false);
    }
    if (spec.mask) {
        prepared.mask = await prepareWorkerInput(spec.mask, false);
    }
    return prepared;
}

// A request is admitted up to the WASM32 allocation boundary. Page specs are
// a generated plan, so exceeding it is an output too large to build in one
// request rather than an oversized user input.
function addInputBytes(total: number, input: IBrowserPdfCombineInput, isPageSpecPlan = false) {
    if (input.data.byteLength > MAX_INPUT_BYTES || total > MAX_INPUT_BYTES - input.data.byteLength) {
        if (isPageSpecPlan) {
            throw createPdfCombineOutputTooLargeError('Image combine WASM request exceeds the admission ceiling');
        }
        throw buildBrowserByteLimitError('Combining these files', MAX_INPUT_BYTES, 'inputs');
    }
    return total + input.data.byteLength;
}

async function handleCombinePdfsRequest(
    request: Extract<TBrowserPdfCombineWorkerRequest, { type: 'combinePdfs' }>,
    observeIdentity?: TObserveWasmIdentity,
) {
    let totalInputBytes = 0;
    for (const input of request.payload.inputs) {
        totalInputBytes = addInputBytes(totalInputBytes, input);
    }

    const inputs: IBrowserPdfCombineInput[] = [];
    for (const input of request.payload.inputs) {
        inputs.push(await prepareWorkerInput(input));
    }
    let wasmImagePreprocessing = request.payload.wasmImagePreprocessing;
    if (wasmImagePreprocessing?.pageSpecs) {
        const pageSpecs = [];
        for (const pageSpec of wasmImagePreprocessing.pageSpecs) {
            pageSpecs.push(await preparePageSpec(pageSpec));
        }
        wasmImagePreprocessing = {
            ...wasmImagePreprocessing,
            pageSpecs,
        };
        for (const pageSpec of pageSpecs) {
            for (const input of [pageSpec.image, pageSpec.background, pageSpec.mask]) {
                if (input) {
                    totalInputBytes = addInputBytes(totalInputBytes, input, request.payload.inputs.length === 0);
                }
            }
        }
    }

    // PDFs are merged by the page tool, which reads them in place; this worker builds PDFs from images.
    let flatWasmPreprocessing: ITryCombineImageInputsWasmOptions | undefined = wasmImagePreprocessing;
    // Pages from manifest lines or page specs carry their own placement.
    if (!flatWasmPreprocessing?.pageSpecs && !flatWasmPreprocessing?.compactManifestLines) {
        flatWasmPreprocessing = buildExifRotationPreprocessing(inputs) ?? buildFlatBmpPageSizePreprocessing(inputs);
    }
    const imagePageWidthPoints = request.payload.imagePageWidthPoints;
    const wasmOptions: ITryCombineImageInputsWasmOptions | undefined =
        imagePageWidthPoints === undefined
            ? flatWasmPreprocessing
            : {
                  ...flatWasmPreprocessing,
                  imagePageWidthPoints,
              };
    const wasmResult = await tryCombineImageInputsWithWasm(inputs, wasmOptions, undefined, observeIdentity);
    if (wasmResult.status === 'success') {
        if (wasmResult.data.byteLength === 0) {
            throw createBrowserPdfCombineOutputError();
        }
        return { data: toTransferableUint8Array(wasmResult.data) };
    }
    if (wasmResult.status === 'fatal') {
        throw new SerializableError(wasmResult.error);
    }
    if (wasmResult.status === 'unavailable') {
        throw new Error('ERR_BROWSER_PDF_COMBINE_WASM_UNAVAILABLE');
    }
    throw new Error('ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_INPUT');
}

async function handleRequest(
    request: TBrowserPdfCombineWorkerRequest,
    observeIdentity?: TObserveWasmIdentity,
): Promise<TBrowserPdfCombineWorkerResponse> {
    if (request.type === 'combineImageFiles') {
        const data = await combineImageFilesIntoStoreFile(request.payload.inputs, request.payload.output, {
            observeIdentity,
            onProgress: (processed, total) => self.postMessage({ id: request.id, type: 'progress', processed, total }),
            ...(request.payload.imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints: request.payload.imagePageWidthPoints }),
        });
        return { id: request.id, type: request.type, ok: true, data };
    }
    const data = await handleCombinePdfsRequest(request, observeIdentity);
    return { id: request.id, type: request.type, ok: true, data: data.data };
}

self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    const postResponse = (response: TBrowserPdfCombineWorkerResponse, transfer: Transferable[] = [], engineSha256?: string) => {
        const memory = readImageCombineHostMemorySample();
        self.postMessage({ ...response, memory, ...(engineSha256 ? { engineSha256 } : {}) }, transfer);
    };
    const request = parseBrowserPdfCombineWorkerRequest(event.data);
    if (request === null) {
        const id = getBrowserPdfCombineWorkerRequestId(event.data);
        if (id !== null) {
            self.postMessage({
                id,
                ok: false,
                error: 'Invalid browser PDF combine worker request',
            } satisfies TBrowserPdfCombineWorkerResponse);
        }
        return;
    }

    try {
        const identity = createWasmIdentityObserver(request.requireEngineIdentity === true);
        const response = await handleRequest(request, identity.observe);
        const engineSha256 = response.ok ? identity.finish(response.data) : undefined;
        postResponse(response, response.ok && response.type === 'combinePdfs' ? [response.data.buffer] : [], engineSha256);
    } catch (error) {
        const errorEnvelope = findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA);
        const response = {
            id: request.id,
            ok: false,
            error: getErrorMessage(error),
            ...(errorEnvelope === null
                ? {}
                : {
                      errorEnvelope: {
                          code: errorEnvelope.code,
                          message: errorEnvelope.message,
                      },
                  }),
        } satisfies TBrowserPdfCombineWorkerResponse;
        postResponse(response);
    }
});
