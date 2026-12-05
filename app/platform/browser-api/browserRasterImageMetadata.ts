export interface IBrowserRasterImageMetadata {
    width: number;
    height: number;
    dpi: number;
    orientation: 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8;
    iccProfile?: Uint8Array;
    compressedIccProfile?: Uint8Array;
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
const CM_PER_INCH = 2.54;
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
export const BROWSER_RASTER_MAX_ICC_PROFILE_BYTES = 16 * 1024 * 1024;

function readByte(data: Uint8Array, offset: number) {
    const value = data[offset];
    if (value === undefined) {
        throw new RangeError('ERR_BROWSER_IMAGE_DATA_TRUNCATED');
    }
    return value;
}

function u16be(data: Uint8Array, offset: number) {
    return (readByte(data, offset) << 8) | readByte(data, offset + 1);
}

function u16le(data: Uint8Array, offset: number) {
    return readByte(data, offset) | (readByte(data, offset + 1) << 8);
}

function u24le(data: Uint8Array, offset: number) {
    return readByte(data, offset) | (readByte(data, offset + 1) << 8) | (readByte(data, offset + 2) << 16);
}

function u32be(data: Uint8Array, offset: number) {
    return (
        ((readByte(data, offset) << 24) |
            (readByte(data, offset + 1) << 16) |
            (readByte(data, offset + 2) << 8) |
            readByte(data, offset + 3)) >>>
        0
    );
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

function readPng(data: Uint8Array): IBrowserRasterImageMetadata | null {
    if (data.length < 24 || data[0] !== 0x89 || data[1] !== 0x50 || data[2] !== 0x4e || data[3] !== 0x47) {
        return null;
    }
    let dpi = DEFAULT_DPI;
    let offset = 8;
    let compressedIccProfile: Uint8Array | undefined;
    while (offset + 12 <= data.length) {
        const length = u32be(data, offset);
        if (offset + 12 + length > data.length) {
            break;
        }
        if (
            length === 9 &&
            data[offset + 4] === 0x70 &&
            data[offset + 5] === 0x48 &&
            data[offset + 6] === 0x59 &&
            data[offset + 7] === 0x73 &&
            data[offset + 16] === 1
        ) {
            dpi = Math.max(1, Math.round(Math.max(u32be(data, offset + 8), u32be(data, offset + 12)) * METERS_PER_INCH));
        }
        if (data[offset + 4] === 0x69 && data[offset + 5] === 0x43 && data[offset + 6] === 0x43 && data[offset + 7] === 0x50) {
            const chunk = data.subarray(offset + 8, offset + 8 + length);
            const nameEnd = chunk.indexOf(0);
            if (nameEnd > 0 && chunk[nameEnd + 1] === 0) {
                compressedIccProfile = chunk.slice(nameEnd + 2);
            }
        }
        offset += 12 + length;
    }
    return {
        width: u32be(data, 16),
        height: u32be(data, 20),
        dpi,
        orientation: 1,
        ...(compressedIccProfile ? {compressedIccProfile} : {}),
    };
}

function readTiffExifOrientation(data: Uint8Array, tiff: number, length: number): 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | null {
    if (length < 8 || tiff + length > data.length) {
        return null;
    }
    const little = data[tiff] === 0x49 && data[tiff + 1] === 0x49;
    if (!little && !(data[tiff] === 0x4d && data[tiff + 1] === 0x4d)) {
        return null;
    }
    const read16 = little ? u16le : u16be;
    const read32 = little ? u32le : u32be;
    if (read16(data, tiff + 2) !== 42) {
        return null;
    }
    const ifdOffset = read32(data, tiff + 4);
    if (ifdOffset < 8 || ifdOffset + 2 > length) {
        return null;
    }
    const ifd = tiff + ifdOffset;
    const count = read16(data, ifd);
    for (let index = 0; index < count; index += 1) {
        const entry = ifd + 2 + index * 12;
        if (entry + 12 > tiff + length) {
            break;
        }
        if (read16(data, entry) === 0x0112) {
            const value = read16(data, entry + 8);
            return value === 2 || value === 3 || value === 4 || value === 5 || value === 6 || value === 7 || value === 8 ? value : 1;
        }
    }
    return 1;
}

/**
 * The orientation an APP1 segment's EXIF names, or null when the segment is not EXIF (XMP shares the marker)
 * or names none, so a later segment never resets what an earlier EXIF one said.
 */
function readExifOrientation(data: Uint8Array, start: number, length: number): 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | null {
    if (length < 14 || String.fromCharCode(...data.subarray(start, start + 6)) !== 'Exif\0\0') {
        return null;
    }
    return readTiffExifOrientation(data, start + 6, length - 6);
}

function readWebpExifOrientation(data: Uint8Array, start: number, length: number): 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | null {
    if (length >= 14 && String.fromCharCode(...data.subarray(start, start + 6)) === 'Exif\0\0') {
        return readTiffExifOrientation(data, start + 6, length - 6);
    }
    return readTiffExifOrientation(data, start, length);
}

function readJpeg(data: Uint8Array): IBrowserRasterImageMetadata | null {
    if (data.length < 4 || data[0] !== 0xff || data[1] !== 0xd8) {
        return null;
    }
    let width = 0;
    let height = 0;
    let dpi = DEFAULT_DPI;
    let orientation: 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 = 1;
    let offset = 2;
    const iccChunks: Array<{
        sequence: number;
        total: number;
        data: Uint8Array;
    }> = [];
    while (offset + 4 <= data.length) {
        if (data[offset] !== 0xff) {
            break;
        }
        const marker = readByte(data, offset + 1);
        if (marker === 0xda || marker === 0xd9) {
            break;
        }
        const length = u16be(data, offset + 2);
        if (length < 2 || offset + 2 + length > data.length) {
            break;
        }
        const payload = offset + 4;
        if (marker === 0xe0 && length >= 14 && String.fromCharCode(...data.subarray(payload, payload + 5)) === 'JFIF\0') {
            const units = readByte(data, payload + 7);
            const density = Math.max(u16be(data, payload + 8), u16be(data, payload + 10));
            if (units === 1 && density > 0) {
                dpi = density;
            }
            if (units === 2 && density > 0) {
                dpi = Math.round(density * CM_PER_INCH);
            }
        } else if (marker === 0xe1) {
            orientation = readExifOrientation(data, payload, length - 2) ?? orientation;
        } else if (marker === 0xe2 && length >= 16 && String.fromCharCode(...data.subarray(payload, payload + 12)) === 'ICC_PROFILE\0') {
            iccChunks.push({
                sequence: readByte(data, payload + 12),
                total: readByte(data, payload + 13),
                data: data.slice(payload + 14, offset + 2 + length),
            });
        } else if (
            (marker >= 0xc0 && marker <= 0xc3) ||
            (marker >= 0xc5 && marker <= 0xc7) ||
            (marker >= 0xc9 && marker <= 0xcb) ||
            (marker >= 0xcd && marker <= 0xcf)
        ) {
            height = u16be(data, payload + 1);
            width = u16be(data, payload + 3);
        }
        offset += 2 + length;
    }
    const expectedChunks = iccChunks[0]?.total ?? 0;
    const orderedChunks = [...iccChunks].sort((a, b) => a.sequence - b.sequence);
    let iccProfile: Uint8Array | undefined;
    if (
        expectedChunks > 0 &&
        orderedChunks.length === expectedChunks &&
        orderedChunks.every((chunk, index) => chunk.total === expectedChunks && chunk.sequence === index + 1)
    ) {
        const profileBytes = orderedChunks.reduce((total, chunk) => total + chunk.data.byteLength, 0);
        if (profileBytes > BROWSER_RASTER_MAX_ICC_PROFILE_BYTES) {
            throw new Error('ERR_BROWSER_PDF_COMBINE_ICC_PROFILE_TOO_LARGE');
        }
        iccProfile = new Uint8Array(profileBytes);
        let profileOffset = 0;
        for (const chunk of orderedChunks) {
            iccProfile.set(chunk.data, profileOffset);
            profileOffset += chunk.data.byteLength;
        }
    }
    return width > 0 && height > 0
        ? {
              width,
              height,
              dpi,
              orientation,
              ...(iccProfile ? {iccProfile} : {}),
          }
        : null;
}

function readJp2(data: Uint8Array): IBrowserRasterImageMetadata | null {
    const signature = [0, 0, 0, 12, 0x6a, 0x50, 0x20, 0x20, 13, 10, 0x87, 10];
    if (!signature.every((value, index) => data[index] === value)) {
        return null;
    }
    // Only inspect dimensions for browser resource admission. The native WASM
    // reader owns profile support and complete codestream validation.
    function readBoxes(start: number, end: number): IBrowserRasterImageMetadata | null {
        for (let offset = start; offset + 8 <= end;) {
            let length = u32be(data, offset);
            let headerLength = 8;
            if (length === 1) {
                if (offset + 16 > end) {
                    return null;
                }
                length = u32be(data, offset + 8) * 0x1_0000_0000 + u32be(data, offset + 12);
                headerLength = 16;
            } else if (length === 0) {
                length = end - offset;
            }
            if (!Number.isSafeInteger(length) || length < headerLength || length > end - offset) {
                return null;
            }
            const type = String.fromCharCode(...data.subarray(offset + 4, offset + 8));
            const payload = offset + headerLength;
            if (type === 'jp2h' && start === signature.length) {
                return readBoxes(payload, offset + length);
            }
            if (type === 'ihdr' && start !== signature.length) {
                if (length - headerLength < 14) {
                    return null;
                }
                return {
                    height: u32be(data, payload),
                    width: u32be(data, payload + 4),
                    dpi: DEFAULT_DPI,
                    orientation: 1,
                };
            }
            offset += length;
        }
        return null;
    }
    return readBoxes(signature.length, data.length);
}

function readSimple(data: Uint8Array, extension: string): IBrowserRasterImageMetadata | null {
    let width = 0;
    let height = 0;
    if (extension === '.gif' && data.length >= 10 && String.fromCharCode(...data.subarray(0, 3)) === 'GIF') {
        width = u16le(data, 6);
        height = u16le(data, 8);
    } else if (extension === '.bmp' && data.length >= 26 && data[0] === 0x42 && data[1] === 0x4d) {
        const dibSize = u32le(data, 14);
        if (dibSize > data.length - 14) {
            return null;
        }
        if (dibSize === 12) {
            width = u16le(data, 18);
            height = u16le(data, 20);
        } else if (dibSize === 16 || dibSize === 64) {
            width = u32le(data, 18);
            height = u32le(data, 22);
        } else if (dibSize >= 40) {
            const rawWidth = u32le(data, 18) | 0;
            const rawHeight = u32le(data, 22) | 0;
            if (rawWidth > 0 && rawHeight !== 0 && rawHeight !== -2147483648) {
                width = rawWidth;
                height = Math.abs(rawHeight);
            }
        }
    } else if (
        extension === '.webp' &&
        data.length >= 30 &&
        String.fromCharCode(...data.subarray(0, 4)) === 'RIFF' &&
        String.fromCharCode(...data.subarray(8, 12)) === 'WEBP'
    ) {
        const kind = String.fromCharCode(...data.subarray(12, 16));
        if (kind === 'VP8 ') {
            width = u16le(data, 26) & 0x3fff;
            height = u16le(data, 28) & 0x3fff;
        } else if (kind === 'VP8L') {
            const bits = u32le(data, 21);
            width = 1 + (bits & 0x3fff);
            height = 1 + ((bits >>> 14) & 0x3fff);
        } else if (kind === 'VP8X') {
            width = 1 + u24le(data, 24);
            height = 1 + u24le(data, 27);
        }
    }
    return width > 0 && height > 0
        ? {
              width,
              height,
              dpi: DEFAULT_DPI,
              orientation: 1,
          }
        : null;
}

type TExifOrientation = IBrowserRasterImageMetadata['orientation'];

// A JPEG's marker segments are at least four bytes; a walk this long covers any real file's metadata.
const MAX_JPEG_METADATA_SEGMENTS = 65_536;

/**
 * A stored JPEG's EXIF orientation, read as `readBrowserRasterImageMetadata` reads it but segment by segment
 * through `read(at, length)`, so metadata that runs past any fixed prefix (a file padded with comment segments)
 * is found without holding the file. The walk ends at the first scan.
 */
export function readBrowserJpegOrientationByRange(size: number, read: (at: number, length: number) => Uint8Array): TExifOrientation {
    const start = read(0, Math.min(size, 2));
    if (start[0] !== 0xff || start[1] !== 0xd8) {
        return 1;
    }
    let orientation: TExifOrientation = 1;
    let offset = 2;
    for (let segment = 0; segment < MAX_JPEG_METADATA_SEGMENTS && offset + 4 <= size; segment += 1) {
        const header = read(offset, 4);
        if (header[0] !== 0xff) {
            break;
        }
        const marker = readByte(header, 1);
        if (marker === 0xda || marker === 0xd9) {
            break;
        }
        const length = u16be(header, 2);
        if (length < 2 || offset + 2 + length > size) {
            break;
        }
        if (marker === 0xe1) {
            orientation = readExifOrientation(read(offset + 4, length - 2), 0, length - 2) ?? orientation;
        }
        offset += 2 + length;
    }
    return orientation;
}

/** The page transform that shows an image with EXIF `orientation` upright; 360 and above also mirror it. */
export function exifOrientationRotationDegrees(orientation: TExifOrientation): 0 | 90 | 180 | 270 | 360 | 450 | 540 | 630 {
    switch (orientation) {
        case 1:
            return 0;
        case 2:
            return 360;
        case 3:
            return 180;
        case 4:
            return 540;
        case 5:
            return 450;
        case 6:
            return 90;
        case 7:
            return 630;
        case 8:
            return 270;
    }
}

export function readBrowserRasterImageMetadata(data: Uint8Array, extension: string) {
    if (extension === '.jp2') {
        return readJp2(data);
    }
    if (extension === '.png') {
        return readPng(data);
    }
    if (extension === '.jpg' || extension === '.jpeg') {
        return readJpeg(data);
    }
    return readSimple(data, extension);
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
            const orientation = readWebpExifOrientation(data, payloadStart, chunkSize);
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

function readTiffResolutionValue(value: unknown): number {
    if (typeof value === 'number') {
        return value;
    }
    if (Array.isArray(value)) {
        if (value.length >= 2 && typeof value[0] === 'number' && typeof value[1] === 'number' && value[1] !== 0) {
            return value[0] / value[1];
        }
        return readTiffResolutionValue(value[0]);
    }
    return 0;
}

export function readBrowserTiffFrameDpi(frame: Record<string, unknown>) {
    const resolution = Math.max(readTiffResolutionValue(frame.t282), readTiffResolutionValue(frame.t283));
    const unit = typeof frame.t296 === 'number' ? frame.t296 : 2;
    return resolution > 0 ? (unit === 3 ? Math.round(resolution * 2.54) : resolution) : 72;
}
