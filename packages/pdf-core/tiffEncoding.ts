import { sumBy } from 'es-toolkit/math';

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

/**
 * ExtraSamples code for unassociated (straight) alpha. Canvas `getImageData`
 * and the host renderer both produce straight RGBA, so every RGBA page this
 * package writes is labeled 2, never 1 (associated, premultiplied) alpha.
 */
export const TIFF_EXTRA_SAMPLES_UNASSOCIATED_ALPHA = 2;

/** One Classic TIFF IFD keyed `t<tag>`, with ASCII values given as one string. */
export type TClassicTiffIfd = Readonly<Record<string, readonly number[] | readonly string[]>>;

const TIFF_TAG_IMAGE_WIDTH = 256;
const TIFF_TAG_IMAGE_LENGTH = 257;
const TIFF_TAG_BITS_PER_SAMPLE = 258;
const TIFF_TAG_COMPRESSION = 259;
const TIFF_TAG_PHOTOMETRIC_INTERPRETATION = 262;
const TIFF_TAG_STRIP_OFFSETS = 273;
const TIFF_TAG_ORIENTATION = 274;
const TIFF_TAG_SAMPLES_PER_PIXEL = 277;
const TIFF_TAG_ROWS_PER_STRIP = 278;
const TIFF_TAG_STRIP_BYTE_COUNTS = 279;
const TIFF_TAG_X_RESOLUTION = 282;
const TIFF_TAG_Y_RESOLUTION = 283;
const TIFF_TAG_PLANAR_CONFIGURATION = 284;
const TIFF_TAG_X_POSITION = 286;
const TIFF_TAG_Y_POSITION = 287;
const TIFF_TAG_RESOLUTION_UNIT = 296;
const TIFF_TAG_SOFTWARE = 305;
const TIFF_TAG_EXTRA_SAMPLES = 338;

const TIFF_FIELD_TYPE_ASCII = 2;
const TIFF_FIELD_TYPE_SHORT = 3;
const TIFF_FIELD_TYPE_LONG = 4;
const TIFF_FIELD_TYPE_RATIONAL = 5;

const CLASSIC_IFD_FIELD_TYPES: Readonly<Record<number, number>> = {
    [TIFF_TAG_IMAGE_WIDTH]: TIFF_FIELD_TYPE_LONG,
    [TIFF_TAG_IMAGE_LENGTH]: TIFF_FIELD_TYPE_LONG,
    [TIFF_TAG_BITS_PER_SAMPLE]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_COMPRESSION]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_PHOTOMETRIC_INTERPRETATION]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_STRIP_OFFSETS]: TIFF_FIELD_TYPE_LONG,
    [TIFF_TAG_ORIENTATION]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_SAMPLES_PER_PIXEL]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_ROWS_PER_STRIP]: TIFF_FIELD_TYPE_LONG,
    [TIFF_TAG_STRIP_BYTE_COUNTS]: TIFF_FIELD_TYPE_LONG,
    [TIFF_TAG_X_RESOLUTION]: TIFF_FIELD_TYPE_RATIONAL,
    [TIFF_TAG_Y_RESOLUTION]: TIFF_FIELD_TYPE_RATIONAL,
    [TIFF_TAG_PLANAR_CONFIGURATION]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_X_POSITION]: TIFF_FIELD_TYPE_RATIONAL,
    [TIFF_TAG_Y_POSITION]: TIFF_FIELD_TYPE_RATIONAL,
    [TIFF_TAG_RESOLUTION_UNIT]: TIFF_FIELD_TYPE_SHORT,
    [TIFF_TAG_SOFTWARE]: TIFF_FIELD_TYPE_ASCII,
    [TIFF_TAG_EXTRA_SAMPLES]: TIFF_FIELD_TYPE_SHORT,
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
        t338: [TIFF_EXTRA_SAMPLES_UNASSOCIATED_ALPHA],
    } satisfies TClassicTiffIfd;
}

interface IClassicIfdEntry {
    tag: number;
    type: number;
    count: number;
    byteLength: number;
    numbers: readonly number[];
    ascii: Uint8Array | null;
}

const textEncoder = new TextEncoder();

function resolveClassicIfdEntries(ifd: TClassicTiffIfd): IClassicIfdEntry[] {
    const entries = Object.entries(ifd).map(([key, values]): IClassicIfdEntry => {
        const tag = Number.parseInt(key.slice(1), 10);
        const type = CLASSIC_IFD_FIELD_TYPES[tag];
        if (type === undefined) {
            throw new Error(`Unsupported TIFF tag type for tag ${tag}`);
        }
        if (type === TIFF_FIELD_TYPE_ASCII) {
            const ascii = textEncoder.encode(`${String(values[0] ?? '')}\0`);
            return { tag, type, count: ascii.byteLength, byteLength: ascii.byteLength, numbers: [], ascii };
        }
        const numbers = values.map((value) => {
            if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
                throw new RangeError(`Invalid TIFF value for tag ${tag}`);
            }
            return value;
        });
        return { tag, type, count: numbers.length, byteLength: TIFF_TYPE_BYTES[type]! * numbers.length, numbers, ascii: null };
    });
    // TIFF 6.0 requires entries in ascending tag order.
    return entries.sort((left, right) => left.tag - right.tag);
}

function measureClassicIfdEntries(entries: readonly IClassicIfdEntry[]) {
    const outOfLineBytes = sumBy(entries, (entry) => (entry.byteLength > 4 ? entry.byteLength + (entry.byteLength & 1) : 0));
    return 2 + entries.length * 12 + 4 + outOfLineBytes;
}

/** Bytes one IFD occupies: its entry table, next-IFD pointer and word-aligned out-of-line values. */
export function measureClassicIfdBytes(ifd: TClassicTiffIfd) {
    return measureClassicIfdEntries(resolveClassicIfdEntries(ifd));
}

function encodeClassicRational(value: number): [number, number] {
    const rounded = Math.round(value);
    if (Math.abs(value - rounded) <= 1e-6 && rounded <= CLASSIC_TIFF_MAX_BYTE_LENGTH) {
        return [rounded, 1];
    }
    const numerator = Math.round(value * 10_000);
    return numerator <= CLASSIC_TIFF_MAX_BYTE_LENGTH ? [numerator, 10_000] : [Math.min(rounded, CLASSIC_TIFF_MAX_BYTE_LENGTH), 1];
}

function writeClassicIfdValues(view: DataView, output: Uint8Array, offset: number, entry: IClassicIfdEntry) {
    if (entry.ascii) {
        output.set(entry.ascii, offset);
        return;
    }
    for (const [index, value] of entry.numbers.entries()) {
        if (entry.type === TIFF_FIELD_TYPE_SHORT) {
            view.setUint16(offset + index * 2, value, false);
        } else if (entry.type === TIFF_FIELD_TYPE_LONG) {
            view.setUint32(offset + index * 4, value, false);
        } else {
            const [numerator, denominator] = encodeClassicRational(value);
            view.setUint32(offset + index * 8, numerator, false);
            view.setUint32(offset + index * 8 + 4, denominator, false);
        }
    }
}

/**
 * Serializes a Big-Endian Classic TIFF header followed by chained IFDs, each
 * directly followed by its out-of-line values. Strip offsets inside the IFDs
 * are the caller's: the uncompressed pixel data they point at is written after
 * this block.
 */
export function writeClassicUncompressedIfds(ifds: readonly TClassicTiffIfd[]): Uint8Array<ArrayBuffer> {
    const resolved = ifds.map(resolveClassicIfdEntries);
    const output = new Uint8Array(8 + sumBy(resolved, measureClassicIfdEntries));
    output.set(createClassicTiffHeader());
    const view = new DataView(output.buffer);
    let ifdOffset = 8;
    if (resolved.length > 0) {
        view.setUint32(4, ifdOffset, false);
    }

    for (const [index, entries] of resolved.entries()) {
        view.setUint16(ifdOffset, entries.length, false);
        let entryOffset = ifdOffset + 2;
        let outOfLineOffset = entryOffset + entries.length * 12 + 4;
        for (const entry of entries) {
            view.setUint16(entryOffset, entry.tag, false);
            view.setUint16(entryOffset + 2, entry.type, false);
            view.setUint32(entryOffset + 4, entry.count, false);
            if (entry.byteLength > 4) {
                view.setUint32(entryOffset + 8, outOfLineOffset, false);
                writeClassicIfdValues(view, output, outOfLineOffset, entry);
                outOfLineOffset += entry.byteLength + (entry.byteLength & 1);
            } else {
                writeClassicIfdValues(view, output, entryOffset + 8, entry);
            }
            entryOffset += 12;
        }
        view.setUint32(entryOffset, index < resolved.length - 1 ? outOfLineOffset : 0, false);
        ifdOffset = outOfLineOffset;
    }

    return output;
}

export const CLASSIC_TIFF_MAX_BYTE_LENGTH = 0xffffffff;

/** Creates an 8-byte Big-Endian Classic TIFF header with a zero initial IFD offset. */
export function createClassicTiffHeader(): Uint8Array<ArrayBuffer> {
    const header = new Uint8Array(8);
    header[0] = 0x4d;
    header[1] = 0x4d;
    header[2] = 0x00;
    header[3] = 0x2a;
    return header;
}

function tiffHeaderByteLength(pages: readonly ITiffImageDescriptor[]) {
    return 8 + sumBy(pages, (page) => measureClassicIfdBytes(buildTiffImageIfd(page, 0)));
}

function alignTiffDataOffset(headerByteLength: number) {
    return Math.ceil(headerByteLength / 8) * 8;
}

export function estimateMultiPageTiffByteLength(pages: readonly ITiffImageDescriptor[]) {
    return alignTiffDataOffset(tiffHeaderByteLength(pages)) + sumBy(pages, (page) => page.dataLength);
}

export function encodeMultiPageTiffHeader(pages: readonly ITiffImageDescriptor[]) {
    const firstDataOffset = alignTiffDataOffset(tiffHeaderByteLength(pages));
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
        header: writeClassicUncompressedIfds(ifds),
        firstDataOffset,
        totalByteLength,
    };
}

/**
 * Groups pages into Classic TIFF parts sized on uncompressed RGBA pixel data,
 * the conservative bound for every writer: Deflate output of the same samples
 * stays below it, so a group never overflows 32-bit offsets.
 */
export function splitTiffPageDescriptorsForClassicLimit<TPage extends ITiffImageDescriptor>(
    pages: readonly TPage[],
    maxByteLength = CLASSIC_TIFF_MAX_BYTE_LENGTH,
) {
    const groups: TPage[][] = [];
    let group: TPage[] = [];
    let headerBytes = 8;
    let dataBytes = 0;
    for (const page of pages) {
        const ifdBytes = measureClassicIfdBytes(buildTiffImageIfd(page, 0));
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
export function readTiffResolutionDpi(tiffBytes: Uint8Array): { xDpi: number; yDpi: number } | null {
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
    return multiplier > 0 ? { xDpi: xRaw * multiplier, yDpi: yRaw * multiplier } : null;
}
