import {createWriteStream, type WriteStream} from 'fs';
import {readFile, rm} from 'fs/promises';
import {once} from 'node:events';
import {dirname} from 'node:path';
import {finished} from 'node:stream/promises';
import {fileURLToPath} from 'node:url';
import UTIF, {type IUtifFrame} from 'utif';
import {encodeMultiPageTiffHeader} from '@pdf-core/tiffEncoding';
import type {ITiffImageDescriptor} from '@pdf-core/tiffEncoding';
import {atomicReplace, makeSiblingTempPath} from '@electron/utils/atomicReplace';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {
    PdfImageCombineHostNativeError,
    runPdfImageCombineHostTiffInWorker,
    tryResolvePdfImageCombineHostWasmPath,
} from '@node-runtime/pdfImageCombineHostWasmRunner';

const __dirname = dirname(fileURLToPath(import.meta.url));
const logger = createLogger('combinePagesIntoMultiPageTiffLocal');

interface ITiffPageRgba {
    width: number;
    height: number;
    rgba: Uint8Array;
}

type TTiffOrientation = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8;

interface ILocalTiffPageDescriptor extends ITiffImageDescriptor {
    orientation: TTiffOrientation;
    path: string;
    sourceHeight: number;
    sourceWidth: number;
}

interface ICombinePagesIntoMultiPageTiffLocalOptions {
    cancelGroup?: string;
    combineThreads?: number;
    deleteSourcePages?: boolean;
    defaultDpi?: number;
    signal?: AbortSignal;
    // The temporary file the caller already recorded, beside the output.
    tempPath?: string;
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

async function removeSourcePages(pagePaths: string[]) {
    await Promise.all(pagePaths.map((pagePath) => rm(pagePath, {force: true}).catch(() => undefined)));
}

interface IIndexedArrayBufferView extends ArrayBufferView {
    readonly length: number;
    readonly [index: number]: unknown;
}

function isIndexedArrayBufferView(value: ArrayBufferView): value is IIndexedArrayBufferView {
    return 'length' in value && typeof value.length === 'number';
}

function toPositiveInteger(value: unknown) {
    if (typeof value === 'number' && Number.isFinite(value) && value > 0) {
        return Math.floor(value);
    }
    if (typeof value === 'bigint' && value > 0n) {
        return Number(value);
    }
    return null;
}

function resolveTiffDimensionValue(value: unknown) {
    const direct = toPositiveInteger(value);
    if (direct) {
        return direct;
    }

    if (Array.isArray(value) && value.length > 0) {
        return toPositiveInteger(value[0]);
    }

    if (ArrayBuffer.isView(value) && isIndexedArrayBufferView(value) && value.length > 0) {
        return toPositiveInteger(value[0]);
    }

    return null;
}

function resolveTiffDimension(ifd: IUtifFrame, candidates: Array<string | number>) {
    const record = ifd as Record<string | number, unknown>;

    for (const key of candidates) {
        const resolved = resolveTiffDimensionValue(record[key]);
        if (resolved) {
            return resolved;
        }
    }

    return null;
}

function resolveTiffNumber(value: unknown): number | null {
    if (typeof value === 'number' && Number.isFinite(value)) {
        return value;
    }
    if (Array.isArray(value)) {
        if (value.length >= 2 && typeof value[0] === 'number' && typeof value[1] === 'number' && value[1] !== 0) {
            return value[0] / value[1];
        }
        return resolveTiffNumber(value[0]);
    }
    if (ArrayBuffer.isView(value) && isIndexedArrayBufferView(value) && value.length > 0) {
        return resolveTiffNumber(value[0]);
    }
    return null;
}

function resolveTiffOrientation(ifd: IUtifFrame): TTiffOrientation {
    const value = resolveTiffNumber((ifd as Record<string | number, unknown>).t274);
    return value === 2 || value === 3 || value === 4 || value === 5 || value === 6 || value === 7 || value === 8 ? value : 1;
}

function resolveTiffDpi(ifd: IUtifFrame, defaultDpi: number) {
    const record = ifd as Record<string | number, unknown>;
    const unit = resolveTiffNumber(record.t296) ?? 2;
    const unitMultiplier = unit === 3 ? 2.54 : unit === 2 ? 1 : 0;
    const dpiX = (resolveTiffNumber(record.t282) ?? 0) * unitMultiplier;
    const dpiY = (resolveTiffNumber(record.t283) ?? 0) * unitMultiplier;
    return {
        dpiX: dpiX > 0 ? dpiX : defaultDpi,
        dpiY: dpiY > 0 ? dpiY : defaultDpi,
    };
}

function swapsTiffOrientationDimensions(orientation: TTiffOrientation) {
    return orientation >= 5;
}

function createTiffOrientationMapper(width: number, height: number, orientation: TTiffOrientation, outputWidth: number) {
    switch (orientation) {
        case 1:
            return (sourceX: number, sourceY: number) => (sourceY * outputWidth + sourceX) * 4;
        case 2:
            return (sourceX: number, sourceY: number) => (sourceY * outputWidth + width - 1 - sourceX) * 4;
        case 3:
            return (sourceX: number, sourceY: number) => ((height - 1 - sourceY) * outputWidth + width - 1 - sourceX) * 4;
        case 4:
            return (sourceX: number, sourceY: number) => ((height - 1 - sourceY) * outputWidth + sourceX) * 4;
        case 5:
            return (sourceX: number, sourceY: number) => (sourceX * outputWidth + sourceY) * 4;
        case 6:
            return (sourceX: number, sourceY: number) => (sourceX * outputWidth + height - 1 - sourceY) * 4;
        case 7:
            return (sourceX: number, sourceY: number) => ((width - 1 - sourceX) * outputWidth + height - 1 - sourceY) * 4;
        case 8:
            return (sourceX: number, sourceY: number) => ((width - 1 - sourceX) * outputWidth + sourceY) * 4;
    }
}

function transformTiffRgba(rgba: Uint8Array, width: number, height: number, orientation: TTiffOrientation) {
    if (orientation === 1) {
        return {
            width,
            height,
            rgba,
        };
    }

    const swapsDimensions = swapsTiffOrientationDimensions(orientation);
    const outputWidth = swapsDimensions ? height : width;
    const outputHeight = swapsDimensions ? width : height;
    const output = new Uint8Array(outputWidth * outputHeight * 4);
    const mapTarget = createTiffOrientationMapper(width, height, orientation, outputWidth);
    for (let sourceY = 0; sourceY < height; sourceY += 1) {
        for (let sourceX = 0; sourceX < width; sourceX += 1) {
            const sourceOffset = (sourceY * width + sourceX) * 4;
            const targetOffset = mapTarget(sourceX, sourceY);
            output[targetOffset] = rgba[sourceOffset]!;
            output[targetOffset + 1] = rgba[sourceOffset + 1]!;
            output[targetOffset + 2] = rgba[sourceOffset + 2]!;
            output[targetOffset + 3] = rgba[sourceOffset + 3]!;
        }
    }
    return {
        width: outputWidth,
        height: outputHeight,
        rgba: output,
    };
}

function readTiffDimensions(ifd: IUtifFrame) {
    const width = resolveTiffDimension(ifd, ['width', 't256', 'ImageWidth', 256]);
    const height = resolveTiffDimension(ifd, ['height', 't257', 'ImageLength', 257]);

    if (!width || !height) {
        return null;
    }

    return {
        width,
        height,
    };
}

function decodeSinglePageTiffMetadata(tiffBytes: Uint8Array, defaultDpi: number) {
    const ifds = UTIF.decode(tiffBytes);

    for (const ifd of ifds) {
        const dimensions = readTiffDimensions(ifd);
        if (!dimensions) {
            continue;
        }

        const orientation = resolveTiffOrientation(ifd);
        const resolution = resolveTiffDpi(ifd, defaultDpi);
        return {
            ...dimensions,
            ...resolution,
            orientation,
        };
    }

    throw new Error('Failed to decode TIFF page metadata');
}

function decodeSinglePageTiffRgba(tiffBytes: Uint8Array, page: ILocalTiffPageDescriptor): ITiffPageRgba {
    const ifds = UTIF.decode(tiffBytes);

    for (const ifd of ifds) {
        const dimensions = readTiffDimensions(ifd);
        if (!dimensions) {
            continue;
        }

        if (dimensions.width !== page.sourceWidth || dimensions.height !== page.sourceHeight) {
            continue;
        }

        UTIF.decodeImage(tiffBytes, ifd);

        const rgba = UTIF.toRGBA8(ifd);
        if (rgba.length !== page.sourceWidth * page.sourceHeight * 4) {
            continue;
        }

        return transformTiffRgba(rgba, page.sourceWidth, page.sourceHeight, page.orientation);
    }

    throw new Error('Failed to decode TIFF page data');
}

export async function readTiffPageDescriptors(pagePaths: string[], signal?: AbortSignal, defaultDpi = 72) {
    const pages: ILocalTiffPageDescriptor[] = [];

    for (const pagePath of pagePaths) {
        throwIfAborted(signal);
        const tiffBytes = await readFile(pagePath);
        throwIfAborted(signal);
        const metadata = decodeSinglePageTiffMetadata(tiffBytes, defaultDpi);
        const swapsDimensions = swapsTiffOrientationDimensions(metadata.orientation);
        pages.push({
            path: pagePath,
            width: swapsDimensions ? metadata.height : metadata.width,
            height: swapsDimensions ? metadata.width : metadata.height,
            dataLength: metadata.width * metadata.height * 4,
            dpiX: swapsDimensions ? metadata.dpiY : metadata.dpiX,
            dpiY: swapsDimensions ? metadata.dpiX : metadata.dpiY,
            orientation: metadata.orientation,
            sourceWidth: metadata.width,
            sourceHeight: metadata.height,
        });
    }

    return pages;
}

async function writeChunkToStream(stream: WriteStream, chunk: Uint8Array, streamCompletion: Promise<unknown>) {
    if (chunk.length === 0) {
        return;
    }

    if (stream.write(chunk)) {
        return;
    }

    const drain = new Promise<void>((resolve, reject) => {
        const handleDrain = () => {
            stream.off('error', handleError);
            resolve();
        };
        const handleError = (error: Error) => {
            stream.off('drain', handleDrain);
            reject(error);
        };

        stream.once('drain', handleDrain);
        stream.once('error', handleError);
    });
    await Promise.race([drain, streamCompletion]);
}

function isStagingAlreadyExistsError(error: unknown): boolean {
    if (error instanceof PdfImageCombineHostNativeError) {
        return error.errnoCode === 'EEXIST' || error.message.includes('EEXIST');
    }
    if (error && typeof error === 'object' && 'code' in error && (error as NodeJS.ErrnoException).code === 'EEXIST') {
        return true;
    }
    return getErrorMessage(error).includes('EEXIST');
}

async function tryCombinePagesWithHostWasmTiffCombiner(
    pagePaths: string[],
    outputPath: string,
    tempOutputPath: string,
    signal: AbortSignal | undefined,
    defaultDpi: number,
) {
    const wasmPath = tryResolvePdfImageCombineHostWasmPath({
        currentDir: __dirname,
        isPackaged: __dirname.includes('app.asar'),
    });
    if (!wasmPath) {
        return false;
    }
    try {
        await runPdfImageCombineHostTiffInWorker({
            wasmPath,
            inputPaths: pagePaths,
            outputPath,
            stagedOutputPath: tempOutputPath,
            dpi: defaultDpi,
            ...(signal ? {signal} : {}),
        });
        return true;
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        if (isAbortError(error) || (error instanceof PdfImageCombineHostNativeError && error.cancelled)) {
            throw error;
        }
        // S4: Never fall back or unlink when the supplied staged temp path already exists.
        if (isStagingAlreadyExistsError(error)) {
            throw error;
        }
        logger.debug('Host WASM TIFF combine failed, falling back to UTIF writer', {error: getErrorMessage(error)});
        return false;
    }
}

export async function combinePagesIntoMultiPageTiffLocal(
    pagePaths: string[],
    outputPath: string,
    options: ICombinePagesIntoMultiPageTiffLocalOptions | AbortSignal = {},
) {
    const signal = options instanceof AbortSignal ? options : options.signal;
    const defaultDpi = options instanceof AbortSignal ? 72 : (options.defaultDpi ?? 72);
    const deleteSourcePages = !(options instanceof AbortSignal) && options.deleteSourcePages === true;
    const tempPath = options instanceof AbortSignal ? undefined : options.tempPath;
    const tempOutputPath = tempPath ?? makeSiblingTempPath(outputPath);
    if (pagePaths.length === 0) {
        throw new Error('No pages available for TIFF export');
    }
    throwIfAborted(signal);
    if (await tryCombinePagesWithHostWasmTiffCombiner(pagePaths, outputPath, tempOutputPath, signal, defaultDpi)) {
        if (deleteSourcePages) {
            await removeSourcePages(pagePaths);
        }
        return;
    }

    throwIfAborted(signal);
    const pages = await readTiffPageDescriptors(pagePaths, signal, defaultDpi);
    throwIfAborted(signal);
    const {firstDataOffset, header} = encodeMultiPageTiffHeader(pages, UTIF);
    // S4: Open exclusively ('wx') and track strict ownership so EEXIST never overwrites or unlinks a pre-existing file.
    const stream = createWriteStream(tempOutputPath, {flags: 'wx'});
    const streamCompletion = finished(stream);
    void streamCompletion.catch(() => undefined);
    let createdTempFile = false;
    stream.once('open', () => {
        createdTempFile = true;
    });
    const streamOpened = once(stream, 'open');
    void streamOpened.catch(() => undefined);
    const abortStream = signal ? () => stream.destroy(abortErrorFromSignal(signal)) : null;
    if (abortStream) {
        signal?.addEventListener('abort', abortStream, {once: true});
    }
    let replacedOutput = false;

    try {
        await Promise.race([streamOpened, streamCompletion]);
        throwIfAborted(signal);
        await writeChunkToStream(stream, header, streamCompletion);

        const paddingLength = firstDataOffset - header.length;
        if (paddingLength > 0) {
            await writeChunkToStream(stream, new Uint8Array(paddingLength), streamCompletion);
        }

        for (const page of pages) {
            throwIfAborted(signal);
            const tiffBytes = await readFile(page.path);
            throwIfAborted(signal);
            const decoded = decodeSinglePageTiffRgba(tiffBytes, page);

            if (decoded.rgba.length !== page.dataLength) {
                throw new Error('Decoded TIFF page size did not match computed descriptor size');
            }

            await writeChunkToStream(stream, decoded.rgba, streamCompletion);
        }

        stream.end();
        await streamCompletion;
        throwIfAborted(signal);
        await atomicReplace(tempOutputPath, outputPath);
        replacedOutput = true;
        if (deleteSourcePages) {
            await removeSourcePages(pages.map((page) => page.path));
        }
    } catch (error) {
        stream.destroy();
        await streamCompletion.catch(() => undefined);
        throw error;
    } finally {
        if (abortStream) {
            signal?.removeEventListener('abort', abortStream);
        }
        if (createdTempFile && !replacedOutput) {
            await rm(tempOutputPath, {force: true}).catch(() => undefined);
        }
    }
}
