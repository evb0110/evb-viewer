import {readFile} from 'node:fs/promises';
import {decode as decodePng} from 'fast-png';
import {encodePnm} from '@ocr-core/ppmRaster';
import type {TOcrEngineImageInput} from '@electron/features/ocr/main/ocrEngineHostProtocol';

export async function readFileBytes(path: string) {
    const buffer = await readFile(path);
    return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
}

/** The engine's input bytes for a page raster: in memory already, or a PNM or 8-bit PNG file. */
export async function readOcrEngineImage(image: TOcrEngineImageInput) {
    if (image instanceof Uint8Array) {
        return image;
    }
    const bytes = await readFileBytes(image.path);
    if (bytes[0] === 0x50) {
        return bytes;
    }
    const png = decodePng(bytes);
    if (png.depth !== 8 || (png.channels !== 1 && png.channels !== 3)) {
        throw new Error(`OCR raster is an unsupported ${png.depth}-bit, ${png.channels}-channel PNG`);
    }
    return encodePnm(png.width, png.height, png.channels, png.data as Uint8Array);
}
