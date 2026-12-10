export interface IPnmHeaderInfo {
    format: 'P5' | 'P6';
    channels: 1 | 3;
    width: number;
    height: number;
    maxValue: 255;
    headerBytes: number;
    pixelBytes: number;
    expectedTotalBytes: number;
}

/** Encodes the canonical binary PGM (P5) or PPM (P6) header for 8-bit samples. */
export function encodePnmHeader(width: number, height: number, channels: 1 | 3 = 3) {
    if (!Number.isSafeInteger(width) || width < 1 || !Number.isSafeInteger(height) || height < 1) {
        throw new RangeError(`Invalid Netpbm dimensions: ${width}x${height}`);
    }
    return new TextEncoder().encode(`${channels === 1 ? 'P5' : 'P6'}\n${width} ${height}\n255\n`);
}

/** Exact header, pixel, and total byte lengths for an 8-bit binary P5/P6 file. */
export function computePnmByteLength(width: number, height: number, channels: 1 | 3 = 3) {
    const header = encodePnmHeader(width, height, channels);
    const pixelBytes = width * height * channels;
    const totalBytes = header.byteLength + pixelBytes;
    if (!Number.isSafeInteger(pixelBytes) || !Number.isSafeInteger(totalBytes)) {
        throw new RangeError(`Netpbm raster byte length exceeds safe integer range for ${width}x${height}x${channels}`);
    }
    return {
        header,
        headerBytes: header.byteLength,
        pixelBytes,
        totalBytes,
    };
}

/**
 * Packs one row of RGBA pixels into contiguous 8-bit binary P5 (BT.601 luma) or
 * P6 (RGB) bytes. Shared by both the full-buffer encoder and the streaming OPFS
 * tile-row sink.
 */
export function packRgbaRowToPnm(
    rgba: Uint8ClampedArray | Uint8Array,
    sourceOffset: number,
    pixelCount: number,
    channels: 1 | 3,
    target: Uint8Array,
    targetOffset = 0,
) {
    if (
        !Number.isSafeInteger(pixelCount) ||
        pixelCount < 0 ||
        !Number.isSafeInteger(sourceOffset) ||
        sourceOffset < 0 ||
        sourceOffset + pixelCount * 4 > rgba.byteLength
    ) {
        throw new RangeError('RGBA source slice is out of bounds');
    }
    if (!Number.isSafeInteger(targetOffset) || targetOffset < 0 || targetOffset + pixelCount * channels > target.byteLength) {
        throw new RangeError('Netpbm target row buffer is out of bounds');
    }
    let source = sourceOffset;
    let destination = targetOffset;
    if (channels === 1) {
        for (let column = 0; column < pixelCount; column += 1) {
            const red = rgba[source++]!;
            const green = rgba[source++]!;
            const blue = rgba[source++]!;
            source += 1;
            // Integer BT.601 luma, rounded. Poppler's own gray is not proven equal.
            target[destination++] = (77 * red + 150 * green + 29 * blue + 128) >> 8;
        }
    } else {
        for (let column = 0; column < pixelCount; column += 1) {
            target[destination++] = rgba[source++]!;
            target[destination++] = rgba[source++]!;
            target[destination++] = rgba[source++]!;
            source += 1;
        }
    }
}

/**
 * Parses and validates the leading header of a binary P5/P6 8-bit Netpbm file.
 * Returns null if the header is malformed, truncated, or exceeds safe integer bounds.
 */
export function parsePnmHeader(bytes: Uint8Array): IPnmHeaderInfo | null {
    const probeLength = Math.min(bytes.byteLength, 64);
    const decoded = new TextDecoder('latin1').decode(bytes.subarray(0, probeLength));
    const match = /^(P[56])\n([1-9]\d*) ([1-9]\d*)\n255\n/u.exec(decoded);
    if (!match) {
        return null;
    }
    const format = match[1] as 'P5' | 'P6';
    const channels: 1 | 3 = format === 'P5' ? 1 : 3;
    const width = Number(match[2]);
    const height = Number(match[3]);
    const headerBytes = match[0].length;
    const pixelBytes = width * height * channels;
    const expectedTotalBytes = headerBytes + pixelBytes;
    if (
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        !Number.isSafeInteger(pixelBytes) ||
        !Number.isSafeInteger(expectedTotalBytes)
    ) {
        return null;
    }
    return {
        format,
        channels,
        width,
        height,
        maxValue: 255,
        headerBytes,
        pixelBytes,
        expectedTotalBytes,
    };
}

/**
 * The same on-white Netpbm bytes, whether pixels arrive on the UI or a worker:
 * RGB PPM by default, or one-channel PGM.
 */
export function createPpmRaster(width: number, height: number, channels: 1 | 3 = 3) {
    const {header, headerBytes, totalBytes} = computePnmByteLength(width, height, channels);
    const image = new Uint8Array(totalBytes);
    image.set(header);
    return {
        image,
        offset: headerBytes,
        channels,
    };
}

export function writePpmTile(
    target: ReturnType<typeof createPpmRaster>,
    width: number,
    pixels: Uint8ClampedArray,
    left: number,
    top: number,
    tileWidth: number,
    tileHeight: number,
) {
    const {channels} = target;
    for (let row = 0; row < tileHeight; row += 1) {
        packRgbaRowToPnm(
            pixels,
            row * tileWidth * 4,
            tileWidth,
            channels,
            target.image,
            target.offset + ((top + row) * width + left) * channels,
        );
    }
}

/** A Netpbm page from its pixels: PGM for one channel, PPM for three. */
export function encodePnm(width: number, height: number, channels: 1 | 3, pixels: Uint8Array) {
    const raster = createPpmRaster(width, height, channels);
    if (pixels.byteLength !== raster.image.byteLength - raster.offset) {
        throw new Error('OCR page pixels do not match the page size');
    }
    raster.image.set(pixels, raster.offset);
    return raster.image;
}

/** The size in the header `createPpmRaster` and Poppler write. */
export function readPnmSize(image: Uint8Array) {
    const match = /^P[56]\n(\d+) (\d+)\n255\n/u.exec(new TextDecoder().decode(image.subarray(0, 32)));
    if (!match) {
        throw new Error('OCR page raster is not a binary PGM or PPM');
    }
    return {
        width: Number(match[1]),
        height: Number(match[2]),
    };
}

/**
 * Whether a page raster is already bilevel: a PBM, or a PGM whose every
 * sample is black or white, as the cleanup engine writes a binarized page.
 * A color PPM, a gray scan or a raw render is not.
 */
export function isBilevelPnm(image: Uint8Array) {
    const header = /^(P[456])\s+(\d+)\s+(\d+)\s(?:(\d+)\s)?/u.exec(new TextDecoder('latin1').decode(image.subarray(0, 64)));
    if (!header) {
        return false;
    }
    if (header[1] === 'P4') {
        return true;
    }
    if (header[1] !== 'P5' || header[4] !== '255') {
        return false;
    }
    for (let index = header[0].length; index < image.byteLength; index += 1) {
        const sample = image[index]!;
        if (sample !== 0 && sample !== 255) {
            return false;
        }
    }
    return true;
}

/**
 * Crops a binary PGM (`P5`) or PPM (`P6`) byte buffer to `[left, top, right, bottom]`
 * in pixel coordinates, returning a valid Netpbm buffer or `null` when the input
 * is not a supported binary Netpbm or the clamped crop box is empty.
 */
export function cropPnmBytes(
    bytes: Uint8Array,
    cropBox: readonly [number, number, number, number],
): {bytes: Uint8Array<ArrayBuffer>; left: number; top: number; width: number; height: number} | null {
    const header = parsePnmHeader(bytes);
    if (header === null || bytes.byteLength < header.expectedTotalBytes) {
        return null;
    }
    const left = Math.max(0, Math.min(header.width - 1, Math.floor(cropBox[0])));
    const top = Math.max(0, Math.min(header.height - 1, Math.floor(cropBox[1])));
    const right = Math.max(left, Math.min(header.width, Math.ceil(cropBox[2])));
    const bottom = Math.max(top, Math.min(header.height, Math.ceil(cropBox[3])));
    const width = right - left;
    const height = bottom - top;
    if (width < 4 || height < 4) {
        return null;
    }
    const target = createPpmRaster(width, height, header.channels);
    const srcRowStride = header.width * header.channels;
    const dstRowStride = width * header.channels;
    const srcBase = header.headerBytes + top * srcRowStride + left * header.channels;
    for (let row = 0; row < height; row += 1) {
        const srcStart = srcBase + row * srcRowStride;
        target.image.set(bytes.subarray(srcStart, srcStart + dstRowStride), target.offset + row * dstRowStride);
    }
    return {bytes: target.image, left, top, width, height};
}
