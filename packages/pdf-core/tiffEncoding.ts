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
