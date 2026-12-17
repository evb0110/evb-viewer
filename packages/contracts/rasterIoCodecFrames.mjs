export const RASTER_IO_REQUEST_VERSION = 1;
export const RASTER_IO_REQUEST_HEADER_BYTES = 12;
export const RASTER_IO_OP_DECODE_PNG = 3;
export const RASTER_IO_OP_ENCODE_PNG = 4;
export const RASTER_IO_OP_DECODE_TIFF = 5;
export const RASTER_IO_OP_ENCODE_TIFF = 6;

const PNG_FLAG_HAS_RESOLUTION = 1 << 0;
const PNG_FLAG_HAS_PALETTE = 1 << 1;
const PNG_FLAG_PALETTE_HAS_ALPHA = 1 << 2;
const PNG_ENCODE_FLAG_FAST = 1 << 1;

const textDecoder = new TextDecoder();
const textEncoder = new TextEncoder();

/** @param {ArrayBufferView | ArrayBuffer} input */
export function toRasterBytes(input) {
    if (input instanceof Uint8Array) {
        return input;
    }
    if (input instanceof ArrayBuffer) {
        return new Uint8Array(input);
    }
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
}

/**
 * @param {number} op
 * @param {number} reserved
 * @param {number} width
 * @param {number} height
 * @param {Uint8Array} payload
 * @param {Uint8Array} target
 */
export function writeRasterIoRequest(op, reserved, width, height, payload, target) {
    const header = new DataView(target.buffer, target.byteOffset, RASTER_IO_REQUEST_HEADER_BYTES);
    header.setUint8(0, RASTER_IO_REQUEST_VERSION);
    header.setUint8(1, op);
    header.setUint16(2, reserved, true);
    header.setUint32(4, width, true);
    header.setUint32(8, height, true);
    target.set(payload, RASTER_IO_REQUEST_HEADER_BYTES);
}

/** @param {Uint8Array} raw */
export function parseDecodedPngResponse(raw) {
    const view = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    const width = view.getUint32(0, true);
    const height = view.getUint32(4, true);
    const depth = raw[8];
    const channels = raw[9];
    const flags = raw[11];
    const hasResolution = (flags & PNG_FLAG_HAS_RESOLUTION) !== 0;
    const hasPalette = (flags & PNG_FLAG_HAS_PALETTE) !== 0;
    const paletteHasAlpha = (flags & PNG_FLAG_PALETTE_HAS_ALPHA) !== 0;
    const resX = view.getUint32(12, true);
    const resY = view.getUint32(16, true);
    const resUnit = raw[20];
    const paletteEntries = view.getUint16(22, true);
    const dataByteLen = view.getUint32(24, true);
    const textCount = view.getUint32(28, true);

    let offset = 32;
    /** @type {number[][] | undefined} */
    let palette;
    if (hasPalette) {
        const stride = paletteHasAlpha ? 4 : 3;
        palette = [];
        for (let index = 0; index < paletteEntries; index += 1) {
            const entry = paletteHasAlpha
                ? [raw[offset], raw[offset + 1], raw[offset + 2], raw[offset + 3]]
                : [raw[offset], raw[offset + 1], raw[offset + 2]];
            palette.push(entry);
            offset += stride;
        }
    }

    const pixelCopy = new Uint8Array(new ArrayBuffer(dataByteLen));
    pixelCopy.set(raw.subarray(offset, offset + dataByteLen));
    offset += dataByteLen;
    /** @type {Uint8Array<ArrayBuffer> | Uint16Array<ArrayBuffer>} */
    const data = depth === 16 ? new Uint16Array(pixelCopy.buffer) : pixelCopy;

    /** @type {Record<string, string>} */
    const text = {};
    for (let index = 0; index < textCount; index += 1) {
        const keyLen = view.getUint32(offset, true);
        offset += 4;
        const key = textDecoder.decode(raw.subarray(offset, offset + keyLen));
        offset += keyLen;
        const valLen = view.getUint32(offset, true);
        offset += 4;
        const val = textDecoder.decode(raw.subarray(offset, offset + valLen));
        offset += valLen;
        text[key] = val;
    }

    return {
        width,
        height,
        depth,
        channels,
        data,
        ...(palette !== undefined ? { palette } : {}),
        ...(hasResolution ? { resolution: { x: resX, y: resY, unit: resUnit } } : {}),
        text,
    };
}

/**
 * @param {{
 *   width: number,
 *   height: number,
 *   data: Uint8Array | Uint16Array | Uint8ClampedArray | number[],
 *   channels?: number,
 *   depth?: number,
 *   palette?: number[][],
 *   resolution?: { x: number, y: number, unit?: number },
 *   text?: Record<string, string>,
 * }} image
 * @param {{ zlib?: { level?: number } }} [options]
 */
export function buildEncodePngRequest(image, options) {
    const is16BitInput = image.data instanceof Uint16Array;
    const depth = image.depth ?? (is16BitInput ? 16 : 8);
    const hasPalette = Array.isArray(image.palette) && image.palette.length > 0;
    const channels = image.channels ?? (hasPalette ? 1 : 4);
    const colorType = hasPalette ? 3 : channels === 1 ? 0 : channels === 2 ? 4 : channels === 3 ? 2 : channels === 4 ? 6 : -1;
    if (colorType < 0) {
        throw new Error(`Unsupported PNG channel count: ${String(channels)}`);
    }

    const paletteEntries = hasPalette ? image.palette.length : 0;
    const paletteHasAlpha = hasPalette && image.palette.some((entry) => entry.length >= 4);
    const paletteStride = paletteHasAlpha ? 4 : 3;
    const paletteBytes = new Uint8Array(paletteEntries * paletteStride);
    if (hasPalette) {
        for (let index = 0; index < paletteEntries; index += 1) {
            const entry = image.palette[index];
            const dst = index * paletteStride;
            paletteBytes[dst] = entry[0] ?? 0;
            paletteBytes[dst + 1] = entry[1] ?? 0;
            paletteBytes[dst + 2] = entry[2] ?? 0;
            if (paletteHasAlpha) {
                paletteBytes[dst + 3] = entry[3] ?? 255;
            }
        }
    }

    /** @type {Uint8Array} */
    let pixelBytes;
    if (depth === 16) {
        const samples = image.data instanceof Uint16Array ? image.data : Uint16Array.from(image.data);
        pixelBytes = new Uint8Array(samples.byteLength);
        const sampleView = new DataView(pixelBytes.buffer);
        for (let index = 0; index < samples.length; index += 1) {
            sampleView.setUint16(index * 2, samples[index], true);
        }
    } else if (image.data instanceof Uint8Array) {
        pixelBytes = image.data;
    } else if (image.data instanceof Uint8ClampedArray) {
        pixelBytes = new Uint8Array(image.data.buffer, image.data.byteOffset, image.data.byteLength);
    } else {
        pixelBytes = Uint8Array.from(image.data);
    }

    const textEntries = image.text
        ? Object.entries(image.text).map(([key, val]) => [textEncoder.encode(key), textEncoder.encode(val)])
        : [];
    const textBytesLen = textEntries.reduce((sum, [k, v]) => sum + 8 + k.byteLength + v.byteLength, 0);

    const payload = new Uint8Array(20 + paletteBytes.byteLength + pixelBytes.byteLength + textBytesLen);
    const view = new DataView(payload.buffer);
    let flags = 0;
    if (image.resolution) {
        flags |= PNG_FLAG_HAS_RESOLUTION;
    }
    if (options?.zlib?.level === 1) {
        flags |= PNG_ENCODE_FLAG_FAST;
    }
    if (paletteHasAlpha) {
        flags |= PNG_FLAG_PALETTE_HAS_ALPHA;
    }
    payload[0] = colorType;
    payload[1] = flags;
    view.setUint16(2, paletteEntries, true);
    view.setUint32(4, image.resolution?.x ?? 0, true);
    view.setUint32(8, image.resolution?.y ?? 0, true);
    payload[12] = image.resolution?.unit ?? 1;
    payload[13] = 0;
    view.setUint16(14, textEntries.length, true);
    view.setUint32(16, pixelBytes.byteLength, true);

    let offset = 20;
    payload.set(paletteBytes, offset);
    offset += paletteBytes.byteLength;
    payload.set(pixelBytes, offset);
    offset += pixelBytes.byteLength;
    for (const [keyBytes, valBytes] of textEntries) {
        view.setUint32(offset, keyBytes.byteLength, true);
        offset += 4;
        payload.set(keyBytes, offset);
        offset += keyBytes.byteLength;
        view.setUint32(offset, valBytes.byteLength, true);
        offset += 4;
        payload.set(valBytes, offset);
        offset += valBytes.byteLength;
    }

    return {
        reserved: (channels & 0xff) | ((depth & 0xff) << 8),
        payload,
    };
}

/** @param {Uint8Array} raw */
export function parseDecodedTiffResponse(raw) {
    const view = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    const pageCount = view.getUint32(0, true);
    let offset = 4;
    const pages = [];
    for (let pageIndex = 0; pageIndex < pageCount; pageIndex += 1) {
        const width = view.getUint32(offset, true);
        const height = view.getUint32(offset + 4, true);
        const compression = view.getUint16(offset + 8, true);
        const samplesPerPixel = view.getUint16(offset + 10, true);
        const resolutionUnit = view.getUint16(offset + 12, true);
        const predictor = view.getUint16(offset + 14, true);
        const rowsPerStrip = view.getUint32(offset + 16, true);
        const hasDpi = raw[offset + 20];
        const xNum = view.getUint32(offset + 24, true);
        const xDen = view.getUint32(offset + 28, true);
        const yNum = view.getUint32(offset + 32, true);
        const yDen = view.getUint32(offset + 36, true);
        offset += 40;

        const stripOffsetsCount = view.getUint32(offset, true);
        offset += 4;
        const stripOffsets = [];
        for (let i = 0; i < stripOffsetsCount; i += 1) {
            stripOffsets.push(view.getUint32(offset, true));
            offset += 4;
        }

        const stripByteCountsCount = view.getUint32(offset, true);
        offset += 4;
        const stripByteCounts = [];
        for (let i = 0; i < stripByteCountsCount; i += 1) {
            stripByteCounts.push(view.getUint32(offset, true));
            offset += 4;
        }

        const extraSamplesCount = view.getUint32(offset, true);
        offset += 4;
        const extraSamples = [];
        for (let i = 0; i < extraSamplesCount; i += 1) {
            extraSamples.push(view.getUint16(offset, true));
            offset += 2;
        }

        const rgbaLen = view.getUint32(offset, true);
        offset += 4;
        const rgba = new Uint8Array(new ArrayBuffer(rgbaLen));
        rgba.set(raw.subarray(offset, offset + rgbaLen));
        offset += rgbaLen;

        const xResolution = (hasDpi & 1) !== 0 && xDen > 0 ? xNum / xDen : undefined;
        const yResolution = (hasDpi & 2) !== 0 && yDen > 0 ? yNum / yDen : undefined;
        pages.push({
            width,
            height,
            compression,
            samplesPerPixel,
            rowsPerStrip,
            resolutionUnit,
            predictor,
            xResolution,
            yResolution,
            stripOffsets,
            stripByteCounts,
            extraSamples,
            rgba,
        });
    }
    return pages;
}

/**
 * @param {ArrayBufferView | ArrayBuffer} pixels
 * @param {{ channels?: 1 | 3 | 4, dpiX?: number, dpiY?: number, resolutionUnit?: number }} [options]
 */
export function buildEncodeTiffPayload(pixels, options = {}) {
    const channels = options.channels ?? 4;
    const pixelBytes = toRasterBytes(pixels);
    const payload = new Uint8Array(20 + pixelBytes.byteLength);
    const view = new DataView(payload.buffer);
    const hasDpi = options.dpiX !== undefined || options.dpiY !== undefined || options.resolutionUnit !== undefined;
    const unit = options.resolutionUnit ?? (hasDpi ? 2 : 0);
    const dpiScale = 10_000;
    const encodeRational = (value) => {
        if (value === undefined) {
            return [0, 0];
        }
        if (Number.isInteger(value) && value > 0) {
            return [value, 1];
        }
        return [Math.max(1, Math.round(value * dpiScale)), dpiScale];
    };
    const [xNum, xDen] = encodeRational(options.dpiX);
    const [yNum, yDen] = encodeRational(options.dpiY ?? options.dpiX);
    view.setUint32(0, xNum, true);
    view.setUint32(4, xDen, true);
    view.setUint32(8, yNum, true);
    view.setUint32(12, yDen, true);
    view.setUint16(16, unit, true);
    payload[18] = channels;
    payload[19] = 0;
    payload.set(pixelBytes, 20);
    return payload;
}
