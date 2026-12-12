import { readFile } from 'node:fs/promises';
import type { TOcrEngineImageInput } from '@electron/features/ocr/main/ocrEngineHostProtocol';

/** A Desktop OCR page raster that is not the binary PBM, PGM or PPM Poppler and scan cleanup write. */
export class OcrRasterFormatError extends Error {
    readonly code = 'OCR_RASTER_NOT_PNM';
    readonly path: string;

    constructor(path: string) {
        super(`OCR page raster is not a binary PBM, PGM or PPM (P4/P5/P6): ${path}`);
        this.name = 'OcrRasterFormatError';
        this.path = path;
    }
}

const PNM_RASTER_HEADER_PROBE_BYTES = 64;
const PNM_RASTER_HEADER = /^(?:P4\n([1-9]\d*) ([1-9]\d*)\n|P[56]\n([1-9]\d*) ([1-9]\d*)\n255\n)/u;

/** The size in a binary P4, P5 or P6 header; anything else is an `OcrRasterFormatError`. */
export function readOcrPnmRasterSize(header: Uint8Array, path: string) {
    const match = PNM_RASTER_HEADER.exec(new TextDecoder('latin1').decode(header.subarray(0, PNM_RASTER_HEADER_PROBE_BYTES)));
    if (!match) {
        throw new OcrRasterFormatError(path);
    }
    return {
        width: Number(match[1] ?? match[3]),
        height: Number(match[2] ?? match[4]),
    };
}

export async function readFileBytes(path: string) {
    const buffer = await readFile(path);
    return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
}

/** The engine's input bytes for a page raster: in memory already, or a binary PNM file. */
export async function readOcrEngineImage(image: TOcrEngineImageInput) {
    if (image instanceof Uint8Array) {
        return image;
    }
    const bytes = await readFileBytes(image.path);
    readOcrPnmRasterSize(bytes, image.path);
    return bytes;
}
