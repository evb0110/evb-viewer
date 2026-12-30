import { readRasterImageMetadata, type IRasterImageMetadata, type TExifOrientation } from '@pdf-core/rasterImageMetadata';

export interface IBrowserRasterImageMetadata {
    width: number;
    height: number;
    dpi: number;
    orientation: TExifOrientation;
}

const DEFAULT_DPI = 72;
const FORMAT_BY_EXTENSION: Record<string, IRasterImageMetadata['format']> = {
    '.bmp': 'bmp',
    '.gif': 'gif',
    '.jp2': 'jp2',
    '.jpeg': 'jpeg',
    '.jpg': 'jpeg',
    '.png': 'png',
    '.webp': 'webp',
};

/** The shared header reader's result when the bytes are the format their extension names, with 72 DPI for no density. */
export function readBrowserRasterImageMetadata(data: Uint8Array, extension: string): IBrowserRasterImageMetadata | null {
    const expectedFormat = FORMAT_BY_EXTENSION[extension];
    const metadata = expectedFormat === undefined ? null : readRasterImageMetadata(data);
    if (metadata === null || metadata.format !== expectedFormat) {
        return null;
    }
    return {
        width: metadata.width,
        height: metadata.height,
        dpi: metadata.dpi ?? DEFAULT_DPI,
        orientation: metadata.orientation,
    };
}
