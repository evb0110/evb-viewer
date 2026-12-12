import {
    DEFAULT_TIFF_DECODE_MAX_FRAMES,
    readImageBytesInMemory,
    runImageByteWalker,
    runImageByteWalkerAsync,
    walkTiffFrameDimensions,
    type TImageByteWalker,
    type TTiffByteReader,
} from '@pdf-core/iterateDecodedTiffFrames';

export type TExifOrientation = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8;
export type TRasterImageFormat = 'png' | 'jpeg' | 'tiff' | 'netpbm' | 'gif' | 'bmp' | 'webp' | 'jp2';

/** What a raster image's header says, read without decoding pixels. */
export interface IRasterImageMetadata {
    format: TRasterImageFormat;
    /** Stored pixel size, before any EXIF orientation is applied. */
    width: number;
    height: number;
    /** Samples per pixel, when the header records them. */
    channels: number | null;
    bitsPerSample: number | null;
    /** Density recorded in absolute units (PNG pHYs metres, JPEG JFIF inches or centimetres), or null. */
    dpi: number | null;
    orientation: TExifOrientation;
}

const METERS_PER_INCH = 0.0254;
const CM_PER_INCH = 2.54;
const SNIFF_BYTES = 32;
// Netpbm allows comments before the size; a header this long covers real files.
const NETPBM_HEADER_MAX_BYTES = 64 * 1024;
// Marker segments and PNG chunks are at least four bytes; walks this long cover any real file's metadata.
const MAX_HEADER_SEGMENTS = 65_536;
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const JP2_SIGNATURE = [0, 0, 0, 12, 0x6a, 0x50, 0x20, 0x20, 13, 10, 0x87, 10];

function u16be(data: Uint8Array, offset: number) {
    return (data[offset]! << 8) | data[offset + 1]!;
}

function u16le(data: Uint8Array, offset: number) {
    return data[offset]! | (data[offset + 1]! << 8);
}

function u24le(data: Uint8Array, offset: number) {
    return data[offset]! | (data[offset + 1]! << 8) | (data[offset + 2]! << 16);
}

function u32be(data: Uint8Array, offset: number) {
    return ((data[offset]! << 24) | (data[offset + 1]! << 16) | (data[offset + 2]! << 8) | data[offset + 3]!) >>> 0;
}

function u32le(data: Uint8Array, offset: number) {
    return (data[offset]! | (data[offset + 1]! << 8) | (data[offset + 2]! << 16) | (data[offset + 3]! << 24)) >>> 0;
}

function ascii(data: Uint8Array, start: number, end: number) {
    return String.fromCharCode(...data.subarray(start, end));
}

function startsWith(data: Uint8Array, signature: readonly number[]) {
    return data.length >= signature.length && signature.every((value, index) => data[index] === value);
}

function isExifOrientation(value: number): value is TExifOrientation {
    return Number.isInteger(value) && value >= 1 && value <= 8;
}

/**
 * The orientation a TIFF-structured EXIF block names in IFD0, 1 when it names
 * none or an invalid value, or null when the block is not TIFF-structured.
 */
function readTiffExifOrientation(data: Uint8Array): TExifOrientation | null {
    if (data.length < 8) {
        return null;
    }
    const little = data[0] === 0x49 && data[1] === 0x49;
    if (!little && !(data[0] === 0x4d && data[1] === 0x4d)) {
        return null;
    }
    const read16 = little ? u16le : u16be;
    const read32 = little ? u32le : u32be;
    if (read16(data, 2) !== 42) {
        return null;
    }
    const ifd = read32(data, 4);
    if (ifd < 8 || ifd + 2 > data.length) {
        return null;
    }
    const count = read16(data, ifd);
    for (let entry = ifd + 2; entry < ifd + 2 + count * 12 && entry + 12 <= data.length; entry += 12) {
        if (read16(data, entry) === 0x0112) {
            const value = read16(data, entry + 8);
            return isExifOrientation(value) ? value : 1;
        }
    }
    return 1;
}

/**
 * The orientation an EXIF block names, behind the `Exif\0\0` header (JPEG APP1,
 * most WebP writers) or bare (other WebP writers). A block that is neither, such
 * as XMP sharing APP1, gives null, so a later segment never resets an earlier one.
 */
export function readExifOrientation(block: Uint8Array): TExifOrientation | null {
    return readTiffExifOrientation(block.length >= 14 && ascii(block, 0, 6) === 'Exif\0\0' ? block.subarray(6) : block);
}

function readJfifDpi(payload: Uint8Array) {
    if (payload.length < 12 || ascii(payload, 0, 5) !== 'JFIF\0') {
        return null;
    }
    const density = Math.max(u16be(payload, 8), u16be(payload, 10));
    if (density <= 0) {
        return null;
    }
    const units = payload[7];
    return units === 1 ? density : units === 2 ? Math.round(density * CM_PER_INCH) : null;
}

function isJpegSofMarker(marker: number) {
    return (
        (marker >= 0xc0 && marker <= 0xc3) ||
        (marker >= 0xc5 && marker <= 0xc7) ||
        (marker >= 0xc9 && marker <= 0xcb) ||
        (marker >= 0xcd && marker <= 0xcf)
    );
}

/** Walks JPEG marker segments up to the first scan, skipping fill bytes and standalone markers. */
function* walkJpeg(size: number): TImageByteWalker<IRasterImageMetadata | null> {
    let width = 0;
    let height = 0;
    let channels: number | null = null;
    let bitsPerSample: number | null = null;
    let dpi: number | null = null;
    let orientation: TExifOrientation = 1;
    let offset = 2;
    for (let segment = 0; segment < MAX_HEADER_SEGMENTS && offset + 4 <= size; segment += 1) {
        const header = yield { offset, length: 4 };
        if (header.length < 4 || header[0] !== 0xff) {
            break;
        }
        const marker = header[1]!;
        if (marker === 0xff) {
            offset += 1;
            continue;
        }
        if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) {
            offset += 2;
            continue;
        }
        if (marker === 0xda || marker === 0xd9) {
            break;
        }
        const length = u16be(header, 2);
        if (length < 2 || offset + 2 + length > size) {
            break;
        }
        if (marker === 0xe0 && dpi === null) {
            dpi = readJfifDpi(yield { offset: offset + 4, length: Math.min(length - 2, 14) });
        } else if (marker === 0xe1) {
            orientation = readExifOrientation(yield { offset: offset + 4, length: length - 2 }) ?? orientation;
        } else if (isJpegSofMarker(marker) && width === 0 && length >= 8) {
            const frame = yield { offset: offset + 4, length: 6 };
            if (frame.length === 6) {
                bitsPerSample = frame[0]!;
                height = u16be(frame, 1);
                width = u16be(frame, 3);
                channels = frame[5]! > 0 ? frame[5]! : null;
            }
        }
        offset += 2 + length;
    }
    return { format: 'jpeg', width, height, channels, bitsPerSample, dpi, orientation };
}

function pngChannels(colorType: number) {
    return colorType === 0 ? 1 : colorType === 4 ? 2 : colorType === 6 ? 4 : 3;
}

/** Reads IHDR, then walks the chunks before the image data for pHYs. */
function* walkPng(header: Uint8Array, size: number): TImageByteWalker<IRasterImageMetadata | null> {
    if (header.length < 26 || u32be(header, 8) !== 13 || ascii(header, 12, 16) !== 'IHDR') {
        return null;
    }
    let dpi: number | null = null;
    let offset = 33;
    for (let chunk = 0; chunk < MAX_HEADER_SEGMENTS && offset + 12 <= size; chunk += 1) {
        const chunkHeader = yield { offset, length: 8 };
        if (chunkHeader.length < 8) {
            break;
        }
        const length = u32be(chunkHeader, 0);
        const type = ascii(chunkHeader, 4, 8);
        if (type === 'IDAT' || type === 'IEND' || offset + 12 + length > size) {
            break;
        }
        if (type === 'pHYs' && length === 9) {
            const phys = yield { offset: offset + 8, length: 9 };
            const pixelsPerMeter = phys.length === 9 && phys[8] === 1 ? Math.max(u32be(phys, 0), u32be(phys, 4)) : 0;
            dpi = Math.round(pixelsPerMeter * METERS_PER_INCH) || null;
            break;
        }
        offset += 12 + length;
    }
    return {
        format: 'png',
        width: u32be(header, 16),
        height: u32be(header, 20),
        channels: pngChannels(header[25]!),
        bitsPerSample: header[24]!,
        dpi,
        orientation: 1,
    };
}

function isAsciiWhitespace(byte: number) {
    return byte === 0x20 || (byte >= 0x09 && byte <= 0x0d);
}

/** Parses a binary Netpbm (P4, P5, P6) header, with `#` comments, up to its maxval. */
function* walkNetpbm(size: number): TImageByteWalker<IRasterImageMetadata | null> {
    const header = yield { offset: 0, length: Math.min(size, NETPBM_HEADER_MAX_BYTES) };
    const magic = header[1];
    if (header.length < 4 || (!isAsciiWhitespace(header[2]!) && header[2] !== 0x23)) {
        return null;
    }
    let offset = 2;
    const readToken = (allowCommentTerminator: boolean) => {
        while (offset < header.length && (isAsciiWhitespace(header[offset]!) || header[offset] === 0x23)) {
            if (header[offset] === 0x23) {
                while (offset < header.length && header[offset] !== 0x0a && header[offset] !== 0x0d) {
                    offset += 1;
                }
            }
            offset += 1;
        }
        let value = 0;
        let digits = 0;
        for (; offset < header.length; offset += 1) {
            const byte = header[offset]!;
            if (byte >= 0x30 && byte <= 0x39 && digits < 9) {
                value = value * 10 + (byte - 0x30);
                digits += 1;
                continue;
            }
            const terminated = isAsciiWhitespace(byte) || (allowCommentTerminator && byte === 0x23);
            if (isAsciiWhitespace(byte)) {
                offset += 1;
            }
            return terminated && digits > 0 ? value : null;
        }
        return null;
    };
    const bilevel = magic === 0x34;
    const width = readToken(true);
    const height = readToken(!bilevel);
    const maxValue = bilevel ? 1 : readToken(false);
    if (width === null || height === null || maxValue === null || maxValue <= 0 || maxValue > 65_535) {
        return null;
    }
    return {
        format: 'netpbm',
        width,
        height,
        channels: magic === 0x36 ? 3 : 1,
        bitsPerSample: bilevel ? 1 : maxValue > 255 ? 16 : 8,
        dpi: null,
        orientation: 1,
    };
}

function readBmpSize(header: Uint8Array, size: number) {
    if (header.length < 26) {
        return null;
    }
    const dibSize = u32le(header, 14);
    if (dibSize > size - 14) {
        return null;
    }
    if (dibSize === 12) {
        return { width: u16le(header, 18), height: u16le(header, 20) };
    }
    if (dibSize === 16 || dibSize === 64) {
        return { width: u32le(header, 18), height: u32le(header, 22) };
    }
    const width = u32le(header, 18) | 0;
    const height = u32le(header, 22) | 0;
    return dibSize >= 40 && width > 0 && height !== 0 && height !== -2147483648 ? { width, height: Math.abs(height) } : null;
}

function readWebpSize(header: Uint8Array) {
    if (header.length < 30 || ascii(header, 8, 12) !== 'WEBP') {
        return null;
    }
    switch (ascii(header, 12, 16)) {
        case 'VP8 ':
            return { width: u16le(header, 26) & 0x3fff, height: u16le(header, 28) & 0x3fff };
        case 'VP8L': {
            const bits = u32le(header, 21);
            return { width: 1 + (bits & 0x3fff), height: 1 + ((bits >>> 14) & 0x3fff) };
        }
        case 'VP8X':
            return { width: 1 + u24le(header, 24), height: 1 + u24le(header, 27) };
        default:
            return null;
    }
}

/** Finds `jp2h/ihdr`; the native reader owns profile support and codestream validation. */
function* walkJp2(size: number): TImageByteWalker<{ width: number; height: number } | null> {
    let offset = JP2_SIGNATURE.length;
    let end = size;
    let inHeader = false;
    for (let box = 0; box < MAX_HEADER_SEGMENTS && offset + 8 <= end; box += 1) {
        const boxHeader = yield { offset, length: 16 };
        if (boxHeader.length < 8) {
            return null;
        }
        let length = u32be(boxHeader, 0);
        let headerLength = 8;
        if (length === 1) {
            if (boxHeader.length < 16) {
                return null;
            }
            length = u32be(boxHeader, 8) * 0x1_0000_0000 + u32be(boxHeader, 12);
            headerLength = 16;
        } else if (length === 0) {
            length = end - offset;
        }
        if (!Number.isSafeInteger(length) || length < headerLength || length > end - offset) {
            return null;
        }
        const type = ascii(boxHeader, 4, 8);
        if (!inHeader && type === 'jp2h') {
            inHeader = true;
            end = offset + length;
            offset += headerLength;
            continue;
        }
        if (inHeader && type === 'ihdr') {
            const ihdr = yield { offset: offset + headerLength, length: 8 };
            return length - headerLength >= 14 && ihdr.length === 8 ? { height: u32be(ihdr, 0), width: u32be(ihdr, 4) } : null;
        }
        offset += length;
    }
    return null;
}

/** The first frame's size; a damaged directory chain has none. */
function* walkTiff(): TImageByteWalker<{ width: number; height: number } | null> {
    try {
        return (yield* walkTiffFrameDimensions({ maxFrames: DEFAULT_TIFF_DECODE_MAX_FRAMES }))[0] ?? null;
    } catch {
        return null;
    }
}

function fromSize(format: TRasterImageFormat, size: { width: number; height: number } | null): IRasterImageMetadata | null {
    return size === null ? null : { format, ...size, channels: null, bitsPerSample: null, dpi: null, orientation: 1 };
}

function* walkMetadata(size: number): TImageByteWalker<IRasterImageMetadata | null> {
    const header = yield { offset: 0, length: SNIFF_BYTES };
    if (startsWith(header, PNG_SIGNATURE)) {
        return yield* walkPng(header, size);
    }
    if (header[0] === 0xff && header[1] === 0xd8) {
        return yield* walkJpeg(size);
    }
    if (header[0] === 0x50 && (header[1] === 0x34 || header[1] === 0x35 || header[1] === 0x36)) {
        return yield* walkNetpbm(size);
    }
    if ((header[0] === 0x49 && header[1] === 0x49) || (header[0] === 0x4d && header[1] === 0x4d)) {
        return fromSize('tiff', yield* walkTiff());
    }
    if (header.length >= 10 && ascii(header, 0, 3) === 'GIF') {
        return fromSize('gif', { width: u16le(header, 6), height: u16le(header, 8) });
    }
    if (header[0] === 0x42 && header[1] === 0x4d) {
        return fromSize('bmp', readBmpSize(header, size));
    }
    if (ascii(header, 0, 4) === 'RIFF') {
        return fromSize('webp', readWebpSize(header));
    }
    if (startsWith(header, JP2_SIGNATURE)) {
        return fromSize('jp2', yield* walkJp2(size));
    }
    return null;
}

function* walkRasterImageMetadata(size: number): TImageByteWalker<IRasterImageMetadata | null> {
    const metadata = yield* walkMetadata(size);
    return metadata !== null && metadata.width > 0 && metadata.height > 0 ? metadata : null;
}

/**
 * Reads a raster image's format, stored size, density and EXIF orientation
 * from its header, identifying the format by signature. Returns null for an
 * unknown, truncated or zero-sized header.
 */
export function readRasterImageMetadata(bytes: Uint8Array): IRasterImageMetadata | null {
    return runImageByteWalker(walkRasterImageMetadata(bytes.length), readImageBytesInMemory(bytes));
}

/** readRasterImageMetadata over a file of `size` bytes read range by range, synchronously. */
export function readRasterImageMetadataByRange(size: number, read: (offset: number, length: number) => Uint8Array) {
    return runImageByteWalker(walkRasterImageMetadata(size), read);
}

/** readRasterImageMetadata over a file of `size` bytes read range by range from an async handle. */
export function readRasterImageMetadataByRangeAsync(size: number, read: TTiffByteReader) {
    return runImageByteWalkerAsync(walkRasterImageMetadata(size), read);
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
