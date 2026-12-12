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
    const { header, headerBytes, totalBytes } = computePnmByteLength(width, height, channels);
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
    const { channels } = target;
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
): { bytes: Uint8Array<ArrayBuffer>; left: number; top: number; width: number; height: number } | null {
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
    return { bytes: target.image, left, top, width, height };
}

/** Clockwise quarter-turn rotation angles. */
export type TQuarterTurnDegrees = 90 | 180 | 270;

/**
 * Rotates a binary PGM (`P5`) or PPM (`P6`) byte buffer clockwise by `90`, `180`,
 * or `270` degrees, returning the rotated Netpbm buffer and its new dimensions,
 * or `null` when the input is not a valid 8-bit binary PNM.
 */
export function rotatePnmQuarterTurns(
    bytes: Uint8Array,
    clockwiseDegrees: TQuarterTurnDegrees,
): { bytes: Uint8Array<ArrayBuffer>; width: number; height: number } | null {
    const header = parsePnmHeader(bytes);
    if (header === null || bytes.byteLength < header.expectedTotalBytes) {
        return null;
    }
    const { width: srcW, height: srcH, channels, headerBytes: srcOffset } = header;
    const dstW = clockwiseDegrees === 180 ? srcW : srcH;
    const dstH = clockwiseDegrees === 180 ? srcH : srcW;
    const target = createPpmRaster(dstW, dstH, channels);
    const dst = target.image;
    const dstOffset = target.offset;

    if (channels === 1) {
        if (clockwiseDegrees === 90) {
            // dst(dx, dy) <- src(dy, srcH - 1 - dx)
            for (let dy = 0; dy < dstH; dy += 1) {
                const dstRow = dstOffset + dy * dstW;
                for (let dx = 0; dx < dstW; dx += 1) {
                    dst[dstRow + dx] = bytes[srcOffset + (srcH - 1 - dx) * srcW + dy]!;
                }
            }
        } else if (clockwiseDegrees === 180) {
            // dst(dx, dy) <- src(srcW - 1 - dx, srcH - 1 - dy)
            for (let dy = 0; dy < dstH; dy += 1) {
                const dstRow = dstOffset + dy * dstW;
                const srcRow = srcOffset + (srcH - 1 - dy) * srcW;
                for (let dx = 0; dx < dstW; dx += 1) {
                    dst[dstRow + dx] = bytes[srcRow + (srcW - 1 - dx)]!;
                }
            }
        } else {
            // 270° CW (= 90° CCW): dst(dx, dy) <- src(srcW - 1 - dy, dx)
            for (let dy = 0; dy < dstH; dy += 1) {
                const dstRow = dstOffset + dy * dstW;
                const sx = srcW - 1 - dy;
                for (let dx = 0; dx < dstW; dx += 1) {
                    dst[dstRow + dx] = bytes[srcOffset + dx * srcW + sx]!;
                }
            }
        }
    } else if (clockwiseDegrees === 90) {
        for (let dy = 0; dy < dstH; dy += 1) {
            const dstRow = dstOffset + dy * dstW * 3;
            const sx3 = dy * 3;
            for (let dx = 0; dx < dstW; dx += 1) {
                const sIdx = srcOffset + (srcH - 1 - dx) * srcW * 3 + sx3;
                const dIdx = dstRow + dx * 3;
                dst[dIdx] = bytes[sIdx]!;
                dst[dIdx + 1] = bytes[sIdx + 1]!;
                dst[dIdx + 2] = bytes[sIdx + 2]!;
            }
        }
    } else if (clockwiseDegrees === 180) {
        for (let dy = 0; dy < dstH; dy += 1) {
            const dstRow = dstOffset + dy * dstW * 3;
            const srcRow = srcOffset + (srcH - 1 - dy) * srcW * 3;
            for (let dx = 0; dx < dstW; dx += 1) {
                const sIdx = srcRow + (srcW - 1 - dx) * 3;
                const dIdx = dstRow + dx * 3;
                dst[dIdx] = bytes[sIdx]!;
                dst[dIdx + 1] = bytes[sIdx + 1]!;
                dst[dIdx + 2] = bytes[sIdx + 2]!;
            }
        }
    } else {
        // 270° CW (= 90° CCW): dst(dx, dy) <- src(srcW - 1 - dy, dx)
        for (let dy = 0; dy < dstH; dy += 1) {
            const dstRow = dstOffset + dy * dstW * 3;
            const sx3 = (srcW - 1 - dy) * 3;
            for (let dx = 0; dx < dstW; dx += 1) {
                const sIdx = srcOffset + dx * srcW * 3 + sx3;
                const dIdx = dstRow + dx * 3;
                dst[dIdx] = bytes[sIdx]!;
                dst[dIdx + 1] = bytes[sIdx + 1]!;
                dst[dIdx + 2] = bytes[sIdx + 2]!;
            }
        }
    }
    return { bytes: dst, width: dstW, height: dstH };
}

/**
 * Inverse 2D affine `[a, b, c, d, e, f]` mapping upright OCR coordinates
 * `(x_ocr, y_ocr)` back into pre-rotation `(srcW, srcH)` pixel coordinates after
 * correcting a page scanned with clockwise rotation `detectedDegrees`
 * (by rotating the raster `(360 - detectedDegrees) % 360` degrees clockwise).
 */
export function quarterTurnInverseAffine(
    srcW: number,
    srcH: number,
    detectedDegrees: TQuarterTurnDegrees,
): [number, number, number, number, number, number] {
    if (detectedDegrees === 90) {
        // Applied 270° CW (90° CCW): x_src = srcW - y_ocr, y_src = x_ocr.
        return [0, 1, -1, 0, srcW, 0];
    }
    if (detectedDegrees === 180) {
        // Applied 180° CW: x_src = srcW - x_ocr, y_src = srcH - y_ocr.
        return [-1, 0, 0, -1, srcW, srcH];
    }
    // detectedDegrees === 270 -> applied 90° CW: x_src = y_ocr, y_src = srcH - x_ocr.
    return [0, -1, 1, 0, 0, srcH];
}

/** Composes two OCR affines `outer(inner(x, y))` in `[a, b, c, d, e, f]` order. */
export function composeOcrAffines(
    outer: readonly [number, number, number, number, number, number],
    inner: readonly [number, number, number, number, number, number],
): [number, number, number, number, number, number] {
    const [a1, b1, c1, d1, e1, f1] = outer;
    const [a2, b2, c2, d2, e2, f2] = inner;
    return [a1 * a2 + c1 * b2, b1 * a2 + d1 * b2, a1 * c2 + c1 * d2, b1 * c2 + d1 * d2, a1 * e2 + c1 * f2 + e1, b1 * e2 + d1 * f2 + f1];
}

/** A four-fifths reread of the same page. Sample at pixel centres to retain thin strokes and dots. */
export function reducePnmForReread(source: Uint8Array) {
    const header = parsePnmHeader(source);
    if (!header || header.expectedTotalBytes !== source.byteLength) {
        throw new Error('Invalid OCR reread raster');
    }
    const { width, height, channels, headerBytes } = header;
    const w = Math.max(1, Math.round(width * 0.8));
    const h = Math.max(1, Math.round(height * 0.8));
    const { image, offset } = createPpmRaster(w, h, channels);
    const stride = width * channels;
    let dest = offset;
    for (let y = 0; y < h; y += 1) {
        const v = ((y + 0.5) * height) / h - 0.5;
        const top = Math.floor(v);
        const fy = v - top;
        const row = headerBytes + top * stride;
        const next = top + 1 < height ? row + stride : row;
        for (let x = 0; x < w; x += 1) {
            const u = ((x + 0.5) * width) / w - 0.5;
            const left = Math.floor(u);
            const fx = u - left;
            const right = Math.min(width - 1, left + 1);
            for (let c = 0; c < channels; c += 1) {
                const a = left * channels + c;
                const b = right * channels + c;
                const above = source[row + a]! * (1 - fx) + source[row + b]! * fx;
                const below = source[next + a]! * (1 - fx) + source[next + b]! * fx;
                image[dest++] = Math.round(above * (1 - fy) + below * fy);
            }
        }
    }
    return image;
}
