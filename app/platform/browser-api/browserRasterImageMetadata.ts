import {
    readRasterImageMetadata,
    readExifOrientation,
    type IRasterImageMetadata,
    type TExifOrientation,
} from '@pdf-core/rasterImageMetadata';

export interface IBrowserRasterImageMetadata {
    width: number;
    height: number;
    dpi: number;
    orientation: TExifOrientation;
}

export interface IBrowserDirectWasmImageClassification {
    /** Whether the browser combine worker may pass these bytes directly to WASM without Canvas PNG conversion. */
    canDirectDecode: boolean;
    /**
     * Whether flat WASM combine must supply an explicit 72 DPI page size for this input
     * so its PDF MediaBox matches the shipping Canvas PNG baseline rather than embedded BMP density.
     */
    needsExplicit72DpiPageSize: boolean;
}

const DEFAULT_DPI = 72;
const METERS_PER_INCH = 0.0254;
const BMP_BI_RGB = 0;
const BMP_BI_RLE8 = 1;
const BMP_BI_RLE4 = 2;
const BMP_BI_BITFIELDS = 3;
const BMP_BI_ALPHABITFIELDS = 6;
const BMP_LCS_SRGB = 0x73524742;
const BMP_LCS_WINDOWS_COLOR_SPACE = 0x57696e20;
const WEBP_VP8X_FLAG_ICC = 0x20;
const WEBP_VP8X_FLAG_EXIF = 0x08;
const WEBP_VP8X_FLAG_ANIMATION = 0x02;
const FORMAT_BY_EXTENSION: Record<string, IRasterImageMetadata['format']> = {
    '.bmp': 'bmp',
    '.gif': 'gif',
    '.jp2': 'jp2',
    '.jpeg': 'jpeg',
    '.jpg': 'jpeg',
    '.png': 'png',
    '.webp': 'webp',
};

function readByte(data: Uint8Array, offset: number) {
    const value = data[offset];
    if (value === undefined) {
        throw new RangeError('ERR_BROWSER_IMAGE_DATA_TRUNCATED');
    }
    return value;
}

function u16le(data: Uint8Array, offset: number) {
    return readByte(data, offset) | (readByte(data, offset + 1) << 8);
}

function u24le(data: Uint8Array, offset: number) {
    return readByte(data, offset) | (readByte(data, offset + 1) << 8) | (readByte(data, offset + 2) << 16);
}

function u32le(data: Uint8Array, offset: number) {
    return (
        (readByte(data, offset) |
            (readByte(data, offset + 1) << 8) |
            (readByte(data, offset + 2) << 16) |
            (readByte(data, offset + 3) << 24)) >>>
        0
    );
}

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

const CANVAS_RETAINED_CLASSIFICATION: IBrowserDirectWasmImageClassification = {
    canDirectDecode: false,
    needsExplicit72DpiPageSize: false,
};

function isSupportedDirectBmpCompression(compression: number, bitsPerPixel: number) {
    switch (compression) {
        case BMP_BI_RGB:
            return (
                bitsPerPixel === 1 ||
                bitsPerPixel === 4 ||
                bitsPerPixel === 8 ||
                bitsPerPixel === 16 ||
                bitsPerPixel === 24 ||
                bitsPerPixel === 32
            );
        case BMP_BI_RLE8:
            return bitsPerPixel === 8;
        case BMP_BI_RLE4:
            return bitsPerPixel === 4;
        case BMP_BI_BITFIELDS:
        case BMP_BI_ALPHABITFIELDS:
            return bitsPerPixel === 16 || bitsPerPixel === 32;
        default:
            return false;
    }
}

function classifyDirectBmp(data: Uint8Array): IBrowserDirectWasmImageClassification {
    if (data.length < 54 || data[0] !== 0x42 || data[1] !== 0x4d) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const dibSize = u32le(data, 14);
    if (dibSize < 40 || 14 + dibSize > data.length) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const rawWidth = u32le(data, 18) | 0;
    const rawHeight = u32le(data, 22) | 0;
    if (rawWidth <= 0 || rawHeight === 0 || rawHeight === -2147483648) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const planes = u16le(data, 26);
    if (planes !== 1) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const bitsPerPixel = u16le(data, 28);
    const compression = u32le(data, 30);
    if (!isSupportedDirectBmpCompression(compression, bitsPerPixel)) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    // Keep color-managed V4/V5 BMPs (calibrated endpoints, embedded/linked ICC profiles) on Canvas
    // because the Rust BMP decoder currently discards embedded color profiles.
    if (dibSize >= 108) {
        const csType = u32le(data, 14 + 56);
        if (csType !== BMP_LCS_SRGB && csType !== BMP_LCS_WINDOWS_COLOR_SPACE) {
            return CANVAS_RETAINED_CLASSIFICATION;
        }
    }
    if (dibSize >= 124 && u32le(data, 14 + 116) > 0) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const xPpm = u32le(data, 38) | 0;
    const yPpm = u32le(data, 42) | 0;
    let needsExplicit72DpiPageSize = false;
    if (xPpm > 0 && yPpm > 0) {
        const dpiX = Math.round(xPpm * METERS_PER_INCH);
        const dpiY = Math.round(yPpm * METERS_PER_INCH);
        needsExplicit72DpiPageSize = dpiX > 0 && dpiY > 0 && (dpiX !== DEFAULT_DPI || dpiY !== DEFAULT_DPI);
    }
    return {
        canDirectDecode: true,
        needsExplicit72DpiPageSize,
    };
}

// GIF ICC Profile application extension header: Extension Introducer (0x21),
// Application Extension Label (0xff), Block Size (0x0b), "ICCRGBG1012".
const GIF_ICC_PROFILE_EXTENSION = new Uint8Array([0x21, 0xff, 0x0b, 0x49, 0x43, 0x43, 0x52, 0x47, 0x42, 0x47, 0x31, 0x30, 0x31, 0x32]);

function hasGifIccProfileExtension(data: Uint8Array) {
    const markerLen = GIF_ICC_PROFILE_EXTENSION.length;
    if (data.length < 13 + markerLen) {
        return false;
    }
    const limit = data.length - markerLen;
    for (let offset = 13; offset <= limit; offset += 1) {
        if (data[offset] !== 0x21 || data[offset + 1] !== 0xff || data[offset + 2] !== 0x0b) {
            continue;
        }
        let matches = true;
        for (let index = 3; index < markerLen; index += 1) {
            if (data[offset + index] !== GIF_ICC_PROFILE_EXTENSION[index]) {
                matches = false;
                break;
            }
        }
        if (matches) {
            return true;
        }
    }
    return false;
}

function classifyDirectGif(data: Uint8Array): IBrowserDirectWasmImageClassification {
    if (data.length < 13) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const signature = String.fromCharCode(...data.subarray(0, 6));
    if (signature !== 'GIF87a' && signature !== 'GIF89a') {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const width = u16le(data, 6);
    const height = u16le(data, 8);
    if (width <= 0 || height <= 0) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    if (hasGifIccProfileExtension(data)) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    return {
        canDirectDecode: true,
        needsExplicit72DpiPageSize: false,
    };
}

function classifyDirectWebp(data: Uint8Array): IBrowserDirectWasmImageClassification {
    if (
        data.length < 30 ||
        String.fromCharCode(...data.subarray(0, 4)) !== 'RIFF' ||
        String.fromCharCode(...data.subarray(8, 12)) !== 'WEBP'
    ) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const kind = String.fromCharCode(...data.subarray(12, 16));
    if (kind === 'VP8 ' || kind === 'VP8L') {
        return {
            canDirectDecode: true,
            needsExplicit72DpiPageSize: false,
        };
    }
    if (kind !== 'VP8X') {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const vp8xSize = u32le(data, 16);
    if (vp8xSize < 10) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const flags = readByte(data, 20);
    // Keep ICC-bearing WebP on Canvas so color conversion and embedded PDF color space match the shipping baseline.
    if ((flags & WEBP_VP8X_FLAG_ICC) !== 0) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    const hasExif = (flags & WEBP_VP8X_FLAG_EXIF) !== 0;
    const isAnimated = (flags & WEBP_VP8X_FLAG_ANIMATION) !== 0;
    const canvasWidth = 1 + u24le(data, 24);
    const canvasHeight = 1 + u24le(data, 27);
    const riffSize = u32le(data, 4);
    const limit = Math.min(data.length, 8 + riffSize);

    let offset = 20 + vp8xSize + (vp8xSize & 1);
    let sawExif = false;
    let sawFirstAnmf = false;
    while (offset + 8 <= limit) {
        const fourcc = String.fromCharCode(...data.subarray(offset, offset + 4));
        const chunkSize = u32le(data, offset + 4);
        const payloadStart = offset + 8;
        const payloadEnd = payloadStart + chunkSize;
        if (payloadEnd > data.length) {
            break;
        }
        if (fourcc === 'ICCP') {
            return CANVAS_RETAINED_CLASSIFICATION;
        }
        if (fourcc === 'EXIF') {
            sawExif = true;
            const orientation = readExifOrientation(data.subarray(payloadStart, payloadEnd));
            if (orientation !== 1) {
                return CANVAS_RETAINED_CLASSIFICATION;
            }
        }
        if (isAnimated && !sawFirstAnmf && fourcc === 'ANMF') {
            sawFirstAnmf = true;
            if (chunkSize < 24) {
                return CANVAS_RETAINED_CLASSIFICATION;
            }
            const frameX = u24le(data, payloadStart) * 2;
            const frameY = u24le(data, payloadStart + 3) * 2;
            const frameWidth = u24le(data, payloadStart + 6) + 1;
            const frameHeight = u24le(data, payloadStart + 9) + 1;
            // Animated WebP whose first frame is smaller than the canvas without alpha composites
            // differently in Rust (black outside frame) vs browser Canvas (transparent -> white).
            if (frameX !== 0 || frameY !== 0 || frameWidth !== canvasWidth || frameHeight !== canvasHeight) {
                return CANVAS_RETAINED_CLASSIFICATION;
            }
        }
        const nextOffset = payloadEnd + (chunkSize & 1);
        if (nextOffset <= offset) {
            break;
        }
        offset = nextOffset;
    }
    if ((hasExif && !sawExif) || (isAnimated && !sawFirstAnmf)) {
        return CANVAS_RETAINED_CLASSIFICATION;
    }
    return {
        canDirectDecode: true,
        needsExplicit72DpiPageSize: false,
    };
}

export function classifyBrowserDirectWasmImage(data: Uint8Array, extension: string): IBrowserDirectWasmImageClassification {
    if (extension === '.bmp') {
        return classifyDirectBmp(data);
    }
    if (extension === '.gif') {
        return classifyDirectGif(data);
    }
    if (extension === '.webp') {
        return classifyDirectWebp(data);
    }
    return CANVAS_RETAINED_CLASSIFICATION;
}
