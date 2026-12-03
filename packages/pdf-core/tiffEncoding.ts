import {sumBy} from 'es-toolkit/math';

export interface ITiffEncoderBinaryWriter {
    writeUint(buffer: Uint8Array, offset: number, value: number): void;
    writeUshort(buffer: Uint8Array, offset: number, value: number): void;
}

export interface ITiffEncoderModule {
    _binBE: ITiffEncoderBinaryWriter;
    _writeIFD(bin: ITiffEncoderBinaryWriter, data: Uint8Array, offset: number, ifd: Record<string, unknown>): [number, number];
    ttypes: Record<number, number | undefined>;
}

export interface ITiffImageDescriptor {
    width: number;
    height: number;
    dataLength: number;
    /** Pixels per inch written to XResolution/YResolution. */
    dpiX?: number;
    dpiY?: number;
}

export const TIFF_TYPE_BYTES: Record<number, number> = {
    1: 1,
    2: 1,
    3: 2,
    4: 4,
    5: 8,
    12: 8,
};

export function buildTiffImageIfd(page: ITiffImageDescriptor, dataOffset: number) {
    const dpiX = Number.isFinite(page.dpiX) && page.dpiX! > 0 ? page.dpiX! : 72;
    const dpiY = Number.isFinite(page.dpiY) && page.dpiY! > 0 ? page.dpiY! : dpiX;
    return {
        t256: [page.width],
        t257: [page.height],
        t258: [8, 8, 8, 8],
        t259: [1],
        t262: [2],
        t273: [dataOffset],
        t277: [4],
        t278: [page.height],
        t279: [page.dataLength],
        t282: [dpiX],
        t283: [dpiY],
        t284: [1],
        t286: [0],
        t287: [0],
        t296: [2],
        t305: ['EVB Viewer'],
        t338: [1],
    };
}

export function getTiffValueCount(value: unknown) {
    if (Array.isArray(value)) {
        return value.length;
    }

    if (
        ArrayBuffer.isView(value) &&
        'BYTES_PER_ELEMENT' in value &&
        typeof value.BYTES_PER_ELEMENT === 'number' &&
        value.BYTES_PER_ELEMENT > 0
    ) {
        return Math.floor(value.byteLength / value.BYTES_PER_ELEMENT);
    }

    return 1;
}

export function measureTiffIfdSize(ifd: Record<string, unknown>, ttypes: Record<number, number | undefined>) {
    const keys = Object.keys(ifd);
    let extraDataLength = 0;

    for (const key of keys) {
        const tag = Number.parseInt(key.slice(1), 10);
        const type = ttypes[tag];
        if (!type) {
            throw new Error(`Unsupported TIFF tag type for tag ${tag}`);
        }

        const rawValue = ifd[key];
        const valueLength =
            type === 2
                ? `${String(Array.isArray(rawValue) ? (rawValue[0] ?? '') : (rawValue ?? ''))}\0`.length
                : getTiffValueCount(rawValue);
        const dataLength = (TIFF_TYPE_BYTES[type] ?? 0) * valueLength;
        if (dataLength > 4) {
            extraDataLength += dataLength + (dataLength & 1);
        }
    }

    return 2 + keys.length * 12 + 4 + extraDataLength;
}

export function encodeTiffIfds(ifds: Array<Record<string, unknown>>, encoder: ITiffEncoderModule) {
    const capacity = 8 + sumBy(ifds, (ifd) => measureTiffIfdSize(ifd, encoder.ttypes));
    const data = new Uint8Array(capacity);
    const bin = encoder._binBE;

    data[0] = 77;
    data[1] = 77;
    data[3] = 42;

    let ifdOffset = 8;
    bin.writeUint(data, 4, ifdOffset);

    for (let index = 0; index < ifds.length; index += 1) {
        const [nextIfdPointerOffset, nextIfdOffset] = encoder._writeIFD(bin, data, ifdOffset, ifds[index]!);
        ifdOffset = nextIfdOffset;
        if (index < ifds.length - 1) {
            bin.writeUint(data, nextIfdPointerOffset, ifdOffset);
        }
    }

    return data.slice(0, ifdOffset);
}

export const CLASSIC_TIFF_MAX_BYTE_LENGTH = 0xffffffff;
export const CLASSIC_TIFF_MAX_BYTE_LENGTH_BIGINT = 0xffffffffn;
export const CLASSIC_TIFF_HEADER_BYTES = 8n;
export const TIFF_DEFLATE_ROWS_PER_STRIP = 64;

const TIFF_TAG_IMAGE_WIDTH = 256;
const TIFF_TAG_IMAGE_LENGTH = 257;
const TIFF_TAG_BITS_PER_SAMPLE = 258;
const TIFF_TAG_COMPRESSION = 259;
const TIFF_TAG_PHOTOMETRIC_INTERPRETATION = 262;
const TIFF_TAG_STRIP_OFFSETS = 273;
const TIFF_TAG_SAMPLES_PER_PIXEL = 277;
const TIFF_TAG_ROWS_PER_STRIP = 278;
const TIFF_TAG_STRIP_BYTE_COUNTS = 279;
const TIFF_TAG_X_RESOLUTION = 282;
const TIFF_TAG_Y_RESOLUTION = 283;
const TIFF_TAG_PLANAR_CONFIGURATION = 284;
const TIFF_TAG_RESOLUTION_UNIT = 296;
const TIFF_TAG_SOFTWARE = 305;
const TIFF_TAG_PREDICTOR = 317;
const TIFF_TAG_EXTRA_SAMPLES = 338;

const TIFF_FIELD_TYPE_ASCII = 2;
const TIFF_FIELD_TYPE_SHORT = 3;
const TIFF_FIELD_TYPE_LONG = 4;
const TIFF_FIELD_TYPE_RATIONAL = 5;

const TIFF_COMPRESSION_ADOBE_DEFLATE = 8;
const TIFF_PREDICTOR_HORIZONTAL = 2;
const TIFF_SOFTWARE_BYTES = new TextEncoder().encode('EVB Viewer\0');
const TIFF_SOFTWARE_PADDED_BYTES = BigInt(TIFF_SOFTWARE_BYTES.byteLength + (TIFF_SOFTWARE_BYTES.byteLength & 1));
const CLASSIC_DEFLATE_IFD_ENTRY_COUNT = 16;
const CLASSIC_DEFLATE_IFD_TABLE_BYTES = BigInt(2 + CLASSIC_DEFLATE_IFD_ENTRY_COUNT * 12 + 4);

export interface IClassicDeflateTiffPageLayoutInput {
    width: number;
    height: number;
    rowsPerStrip: number;
    stripByteLengths: readonly number[];
}

export interface IClassicDeflateTiffPageLayout {
    payloadStart: bigint;
    stripOffsets: bigint[];
    ifdOffset: bigint;
    nextIfdPointerOffset: bigint;
    ifdBlockByteLength: number;
    nextPartBytes: bigint;
}

export interface IClassicDeflateTiffIfdInput {
    width: number;
    height: number;
    rowsPerStrip: number;
    dpiX?: number;
    dpiY?: number;
    stripOffsets: readonly bigint[];
    stripByteLengths: readonly number[];
    ifdOffset: bigint;
}

function alignEvenBigInt(value: bigint): bigint {
    return (value + 1n) & ~1n;
}

function assertUint32BigInt(value: bigint, label: string): number {
    if (value < 0n || value > CLASSIC_TIFF_MAX_BYTE_LENGTH_BIGINT) {
        throw new RangeError(`${label} exceeds Classic TIFF 32-bit offset limits`);
    }
    return Number(value);
}

/** Creates an 8-byte Big-Endian Classic TIFF header with a zero initial IFD offset. */
export function createClassicTiffHeader(): Uint8Array<ArrayBuffer> {
    const header = new Uint8Array(8);
    header[0] = 0x4d;
    header[1] = 0x4d;
    header[2] = 0x00;
    header[3] = 0x2a;
    return header;
}

/** Encodes a checked Classic TIFF 32-bit Big-Endian offset or byte count. */
export function encodeBigEndianUint32(value: bigint, label = 'TIFF offset'): Uint8Array<ArrayBuffer> {
    const checked = assertUint32BigInt(value, label);
    const bytes = new Uint8Array(4);
    new DataView(bytes.buffer).setUint32(0, checked, false);
    return bytes;
}

/** Encodes a positive DPI axis as a Classic TIFF unsigned rational `[numerator, denominator]`. */
export function encodeTiffResolutionRational(dpi: number | undefined, fallback = 72): [number, number] {
    const resolved = Number.isFinite(dpi) && dpi! > 0 ? dpi! : fallback;
    const rounded = Math.round(resolved);
    if (Math.abs(resolved - rounded) <= 1e-6) {
        return [Math.min(CLASSIC_TIFF_MAX_BYTE_LENGTH, Math.max(1, rounded)), 1];
    }
    const denominator = 10_000;
    const numerator = Math.round(resolved * denominator);
    if (numerator <= CLASSIC_TIFF_MAX_BYTE_LENGTH) {
        return [Math.max(1, numerator), denominator];
    }
    return [Math.min(CLASSIC_TIFF_MAX_BYTE_LENGTH, Math.max(1, rounded)), 1];
}

/**
 * Computes the exact byte offsets and resulting Classic TIFF file length for
 * appending one compressed RGBA8 page at `currentPartBytes` using checked wide
 * `BigInt` arithmetic before any 32-bit offset is serialized.
 */
export function planClassicDeflateTiffPageLayout(
    currentPartBytes: bigint,
    page: IClassicDeflateTiffPageLayoutInput,
): IClassicDeflateTiffPageLayout {
    if (currentPartBytes < CLASSIC_TIFF_HEADER_BYTES) {
        throw new RangeError('Classic TIFF part length must be at least 8 bytes');
    }
    if (
        !Number.isSafeInteger(page.width) ||
        !Number.isSafeInteger(page.height) ||
        !Number.isSafeInteger(page.rowsPerStrip) ||
        page.width <= 0 ||
        page.height <= 0 ||
        page.rowsPerStrip <= 0 ||
        page.width > CLASSIC_TIFF_MAX_BYTE_LENGTH ||
        page.height > CLASSIC_TIFF_MAX_BYTE_LENGTH ||
        page.rowsPerStrip > CLASSIC_TIFF_MAX_BYTE_LENGTH
    ) {
        throw new RangeError('Invalid TIFF page dimensions for Classic Deflate layout');
    }
    const expectedStripCount = Math.ceil(page.height / page.rowsPerStrip);
    if (page.stripByteLengths.length !== expectedStripCount || expectedStripCount === 0) {
        throw new RangeError(
            `Expected ${expectedStripCount} compressed TIFF strips for height ${page.height} (rowsPerStrip=${page.rowsPerStrip}), got ${page.stripByteLengths.length}`,
        );
    }

    const payloadStart = alignEvenBigInt(currentPartBytes);
    const stripOffsets: bigint[] = [];
    let cursor = payloadStart;
    for (const stripLength of page.stripByteLengths) {
        if (!Number.isSafeInteger(stripLength) || stripLength <= 0 || stripLength > CLASSIC_TIFF_MAX_BYTE_LENGTH) {
            throw new RangeError(`Invalid compressed TIFF strip byte length: ${stripLength}`);
        }
        stripOffsets.push(cursor);
        cursor += BigInt(stripLength);
    }

    const ifdOffset = alignEvenBigInt(cursor);
    const nextIfdPointerOffset = ifdOffset + BigInt(2 + CLASSIC_DEFLATE_IFD_ENTRY_COUNT * 12);
    const extraStart = ifdOffset + CLASSIC_DEFLATE_IFD_TABLE_BYTES;
    const stripArraysBytes = expectedStripCount > 1 ? BigInt(expectedStripCount) * 8n : 0n;
    const extraBytes = 8n + stripArraysBytes + 8n + 8n + TIFF_SOFTWARE_PADDED_BYTES;
    const ifdBlockBytes = CLASSIC_DEFLATE_IFD_TABLE_BYTES + extraBytes;
    const nextPartBytes = extraStart + extraBytes;

    return {
        payloadStart,
        stripOffsets,
        ifdOffset,
        nextIfdPointerOffset,
        ifdBlockByteLength: Number(ifdBlockBytes),
        nextPartBytes,
    };
}

/**
 * Serializes a Classic TIFF Big-Endian IFD and its out-of-line tag payloads
 * for an RGBA8 Adobe Deflate + horizontal-differencing page positioned at
 * `input.ifdOffset`. Every 32-bit offset is range-checked before writing.
 */
export function encodeClassicDeflateTiffIfdBlock(input: IClassicDeflateTiffIfdInput): Uint8Array<ArrayBuffer> {
    const stripCount = input.stripOffsets.length;
    if (stripCount === 0 || stripCount !== input.stripByteLengths.length) {
        throw new RangeError('TIFF strip offsets and byte counts must be non-empty and equal in length');
    }
    if ((input.ifdOffset & 1n) !== 0n) {
        throw new RangeError('Classic TIFF IFD offset must be word-aligned');
    }

    const stripArraysBytes = stripCount > 1 ? BigInt(stripCount) * 8n : 0n;
    const extraBytes = 8n + stripArraysBytes + 8n + 8n + TIFF_SOFTWARE_PADDED_BYTES;
    const totalBlockBytes = CLASSIC_DEFLATE_IFD_TABLE_BYTES + extraBytes;
    const endOffset = input.ifdOffset + totalBlockBytes;
    assertUint32BigInt(endOffset, 'Classic TIFF IFD end offset');

    const dpiX = encodeTiffResolutionRational(input.dpiX, 72);
    const dpiY = encodeTiffResolutionRational(input.dpiY, dpiX[0] / dpiX[1]);

    const extraStart = input.ifdOffset + CLASSIC_DEFLATE_IFD_TABLE_BYTES;
    let extraFileOffset = extraStart;
    const bitsPerSampleOffset = extraFileOffset;
    extraFileOffset += 8n;
    const stripOffsetsArrayOffset = stripCount > 1 ? extraFileOffset : 0n;
    if (stripCount > 1) {
        extraFileOffset += BigInt(stripCount) * 4n;
    }
    const stripByteCountsArrayOffset = stripCount > 1 ? extraFileOffset : 0n;
    if (stripCount > 1) {
        extraFileOffset += BigInt(stripCount) * 4n;
    }
    const xResolutionOffset = extraFileOffset;
    extraFileOffset += 8n;
    const yResolutionOffset = extraFileOffset;
    extraFileOffset += 8n;
    const softwareOffset = extraFileOffset;

    const buffer = new Uint8Array(Number(totalBlockBytes));
    const view = new DataView(buffer.buffer);
    let pos = 0;

    view.setUint16(pos, CLASSIC_DEFLATE_IFD_ENTRY_COUNT, false);
    pos += 2;

    const writeShortInline = (tag: number, value: number) => {
        view.setUint16(pos, tag, false);
        view.setUint16(pos + 2, TIFF_FIELD_TYPE_SHORT, false);
        view.setUint32(pos + 4, 1, false);
        view.setUint16(pos + 8, value, false);
        view.setUint16(pos + 10, 0, false);
        pos += 12;
    };
    const writeLongOrOffset = (tag: number, type: number, count: number, valueOrOffset: number) => {
        view.setUint16(pos, tag, false);
        view.setUint16(pos + 2, type, false);
        view.setUint32(pos + 4, count, false);
        view.setUint32(pos + 8, valueOrOffset, false);
        pos += 12;
    };

    // Entries MUST be in strictly ascending tag order per TIFF 6.0.
    writeLongOrOffset(TIFF_TAG_IMAGE_WIDTH, TIFF_FIELD_TYPE_LONG, 1, input.width);
    writeLongOrOffset(TIFF_TAG_IMAGE_LENGTH, TIFF_FIELD_TYPE_LONG, 1, input.height);
    writeLongOrOffset(TIFF_TAG_BITS_PER_SAMPLE, TIFF_FIELD_TYPE_SHORT, 4, assertUint32BigInt(bitsPerSampleOffset, 'BitsPerSample offset'));
    writeShortInline(TIFF_TAG_COMPRESSION, TIFF_COMPRESSION_ADOBE_DEFLATE);
    writeShortInline(TIFF_TAG_PHOTOMETRIC_INTERPRETATION, 2);
    writeLongOrOffset(
        TIFF_TAG_STRIP_OFFSETS,
        TIFF_FIELD_TYPE_LONG,
        stripCount,
        stripCount === 1
            ? assertUint32BigInt(input.stripOffsets[0]!, 'StripOffsets[0]')
            : assertUint32BigInt(stripOffsetsArrayOffset, 'StripOffsets array offset'),
    );
    writeShortInline(TIFF_TAG_SAMPLES_PER_PIXEL, 4);
    writeLongOrOffset(TIFF_TAG_ROWS_PER_STRIP, TIFF_FIELD_TYPE_LONG, 1, input.rowsPerStrip);
    writeLongOrOffset(
        TIFF_TAG_STRIP_BYTE_COUNTS,
        TIFF_FIELD_TYPE_LONG,
        stripCount,
        stripCount === 1
            ? assertUint32BigInt(BigInt(input.stripByteLengths[0]!), 'StripByteCounts[0]')
            : assertUint32BigInt(stripByteCountsArrayOffset, 'StripByteCounts array offset'),
    );
    writeLongOrOffset(TIFF_TAG_X_RESOLUTION, TIFF_FIELD_TYPE_RATIONAL, 1, assertUint32BigInt(xResolutionOffset, 'XResolution offset'));
    writeLongOrOffset(TIFF_TAG_Y_RESOLUTION, TIFF_FIELD_TYPE_RATIONAL, 1, assertUint32BigInt(yResolutionOffset, 'YResolution offset'));
    writeShortInline(TIFF_TAG_PLANAR_CONFIGURATION, 1);
    writeShortInline(TIFF_TAG_RESOLUTION_UNIT, 2);
    writeLongOrOffset(
        TIFF_TAG_SOFTWARE,
        TIFF_FIELD_TYPE_ASCII,
        TIFF_SOFTWARE_BYTES.byteLength,
        assertUint32BigInt(softwareOffset, 'Software offset'),
    );
    writeShortInline(TIFF_TAG_PREDICTOR, TIFF_PREDICTOR_HORIZONTAL);
    writeShortInline(TIFF_TAG_EXTRA_SAMPLES, 1);

    // Next-IFD offset starts at 0 and is patched when a following page is appended.
    view.setUint32(pos, 0, false);
    pos += 4;

    // Out-of-line tag values in the exact order accounted above.
    view.setUint16(pos, 8, false);
    view.setUint16(pos + 2, 8, false);
    view.setUint16(pos + 4, 8, false);
    view.setUint16(pos + 6, 8, false);
    pos += 8;

    if (stripCount > 1) {
        for (const offset of input.stripOffsets) {
            view.setUint32(pos, assertUint32BigInt(offset, 'StripOffset'), false);
            pos += 4;
        }
        for (const length of input.stripByteLengths) {
            view.setUint32(pos, assertUint32BigInt(BigInt(length), 'StripByteCount'), false);
            pos += 4;
        }
    }

    view.setUint32(pos, dpiX[0], false);
    view.setUint32(pos + 4, dpiX[1], false);
    pos += 8;

    view.setUint32(pos, dpiY[0], false);
    view.setUint32(pos + 4, dpiY[1], false);
    pos += 8;

    buffer.set(TIFF_SOFTWARE_BYTES, pos);
    return buffer;
}

function tiffHeaderByteLength(pages: ITiffImageDescriptor[], encoder: ITiffEncoderModule) {
    return 8 + sumBy(pages, (page) => measureTiffIfdSize(buildTiffImageIfd(page, 0), encoder.ttypes));
}

function alignTiffDataOffset(headerByteLength: number) {
    return Math.ceil(headerByteLength / 8) * 8;
}

export function estimateMultiPageTiffByteLength(pages: ITiffImageDescriptor[], encoder: ITiffEncoderModule) {
    return alignTiffDataOffset(tiffHeaderByteLength(pages, encoder)) + sumBy(pages, (page) => page.dataLength);
}

export function encodeMultiPageTiffHeader(pages: ITiffImageDescriptor[], encoder: ITiffEncoderModule) {
    const firstDataOffset = alignTiffDataOffset(tiffHeaderByteLength(pages, encoder));
    const totalByteLength = firstDataOffset + sumBy(pages, (page) => page.dataLength);
    if (totalByteLength > CLASSIC_TIFF_MAX_BYTE_LENGTH) {
        throw new Error('Multi-page TIFF export exceeds the Classic TIFF 4GB limit');
    }
    let offset = firstDataOffset;
    const ifds = pages.map((page) => {
        const ifd = buildTiffImageIfd(page, offset);
        offset += page.dataLength;
        return ifd;
    });
    return {
        header: encodeTiffIfds(ifds, encoder),
        firstDataOffset,
        totalByteLength,
    };
}

export function splitTiffPageDescriptorsForClassicLimit<TPage extends ITiffImageDescriptor>(
    pages: TPage[],
    encoder: ITiffEncoderModule,
    maxByteLength = CLASSIC_TIFF_MAX_BYTE_LENGTH,
) {
    const groups: TPage[][] = [];
    let group: TPage[] = [];
    let headerBytes = 8;
    let dataBytes = 0;
    for (const page of pages) {
        const ifdBytes = measureTiffIfdSize(buildTiffImageIfd(page, 0), encoder.ttypes);
        if (alignTiffDataOffset(8 + ifdBytes) + page.dataLength > maxByteLength) {
            throw new Error('A single TIFF page exceeds the Classic TIFF 4GB limit');
        }
        if (group.length && alignTiffDataOffset(headerBytes + ifdBytes) + dataBytes + page.dataLength > maxByteLength) {
            groups.push(group);
            group = [];
            headerBytes = 8;
            dataBytes = 0;
        }
        group.push(page);
        headerBytes += ifdBytes;
        dataBytes += page.dataLength;
    }
    if (group.length) {
        groups.push(group);
    }
    return groups;
}

function readTiffByteOrder(bytes: Uint8Array): boolean | null {
    if (bytes.byteLength < 8) {
        return null;
    }
    const littleEndian = bytes[0] === 0x49 && bytes[1] === 0x49 ? true : bytes[0] === 0x4d && bytes[1] === 0x4d ? false : null;
    if (littleEndian === null) {
        return null;
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    return view.getUint16(2, littleEndian) === 42 ? littleEndian : null;
}

/**
 * Rewrites XResolution (282), YResolution (283), and ResolutionUnit (296 = inches)
 * in every IFD of a classic TIFF buffer. Returns null when any IFD lacks in-place
 * rational resolution tags so the caller can fall back to re-encoding.
 */
export function rewriteTiffResolutionDpi(tiffBytes: Uint8Array, dpi: number): Uint8Array | null {
    if (!Number.isFinite(dpi) || dpi <= 0) {
        return null;
    }
    const littleEndian = readTiffByteOrder(tiffBytes);
    if (littleEndian === null) {
        return null;
    }
    const output = tiffBytes.slice();
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const rounded = Math.round(dpi);
    const isInteger = Math.abs(dpi - rounded) <= 1e-6;
    const numerator = isInteger ? Math.max(1, rounded) : Math.max(1, Math.round(dpi * 10_000));
    const denominator = isInteger ? 1 : 10_000;
    const visited = new Set<number>();
    let ifdOffset = view.getUint32(4, littleEndian);
    if (ifdOffset === 0) {
        return null;
    }
    while (ifdOffset !== 0) {
        if (visited.has(ifdOffset) || ifdOffset + 2 > output.byteLength) {
            return null;
        }
        visited.add(ifdOffset);
        const entryCount = view.getUint16(ifdOffset, littleEndian);
        const nextIfdPointerOffset = ifdOffset + 2 + entryCount * 12;
        if (nextIfdPointerOffset + 4 > output.byteLength) {
            return null;
        }
        let rewroteX = false;
        let rewroteY = false;
        for (let index = 0; index < entryCount; index += 1) {
            const entryOffset = ifdOffset + 2 + index * 12;
            const tag = view.getUint16(entryOffset, littleEndian);
            const type = view.getUint16(entryOffset + 2, littleEndian);
            const count = view.getUint32(entryOffset + 4, littleEndian);
            if ((tag === 282 || tag === 283) && type === 5 && count >= 1) {
                const valueOffset = view.getUint32(entryOffset + 8, littleEndian);
                if (valueOffset + 8 > output.byteLength) {
                    return null;
                }
                view.setUint32(valueOffset, numerator, littleEndian);
                view.setUint32(valueOffset + 4, denominator, littleEndian);
                if (tag === 282) {
                    rewroteX = true;
                } else {
                    rewroteY = true;
                }
            } else if (tag === 296 && type === 3 && count >= 1) {
                view.setUint16(entryOffset + 8, 2, littleEndian);
            }
        }
        if (!rewroteX || !rewroteY) {
            return null;
        }
        ifdOffset = view.getUint32(nextIfdPointerOffset, littleEndian);
    }
    return output;
}

/** Reads the first IFD's DPI density from a classic TIFF buffer, or null when absent. */
export function readTiffResolutionDpi(tiffBytes: Uint8Array): {xDpi: number; yDpi: number} | null {
    const littleEndian = readTiffByteOrder(tiffBytes);
    if (littleEndian === null) {
        return null;
    }
    const view = new DataView(tiffBytes.buffer, tiffBytes.byteOffset, tiffBytes.byteLength);
    const ifdOffset = view.getUint32(4, littleEndian);
    if (ifdOffset === 0 || ifdOffset + 2 > tiffBytes.byteLength) {
        return null;
    }
    const entryCount = view.getUint16(ifdOffset, littleEndian);
    if (ifdOffset + 2 + entryCount * 12 > tiffBytes.byteLength) {
        return null;
    }
    let xRaw: number | null = null;
    let yRaw: number | null = null;
    let unit = 2;
    for (let index = 0; index < entryCount; index += 1) {
        const entryOffset = ifdOffset + 2 + index * 12;
        const tag = view.getUint16(entryOffset, littleEndian);
        const type = view.getUint16(entryOffset + 2, littleEndian);
        const count = view.getUint32(entryOffset + 4, littleEndian);
        if ((tag === 282 || tag === 283) && type === 5 && count >= 1) {
            const valueOffset = view.getUint32(entryOffset + 8, littleEndian);
            if (valueOffset + 8 > tiffBytes.byteLength) {
                return null;
            }
            const numerator = view.getUint32(valueOffset, littleEndian);
            const denominator = view.getUint32(valueOffset + 4, littleEndian);
            if (denominator === 0) {
                return null;
            }
            if (tag === 282) {
                xRaw = numerator / denominator;
            } else {
                yRaw = numerator / denominator;
            }
        } else if (tag === 296 && type === 3 && count >= 1) {
            unit = view.getUint16(entryOffset + 8, littleEndian);
        }
    }
    if (xRaw === null || yRaw === null || xRaw <= 0 || yRaw <= 0) {
        return null;
    }
    const multiplier = unit === 3 ? 2.54 : unit === 2 ? 1 : 0;
    return multiplier > 0 ? {xDpi: xRaw * multiplier, yDpi: yRaw * multiplier} : null;
}
