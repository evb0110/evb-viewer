import { spawnSync } from 'node:child_process';
import { closeSync, existsSync, mkdtempSync, openSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';

const FIXTURE_CODEC_BINARY = process.platform === 'win32' ? 'fixture-codec.exe' : 'fixture-codec';
const FIXTURE_CODEC_RELATIVE_PATH = `native/target/test-fast/examples/${FIXTURE_CODEC_BINARY}`;
const FIXTURE_CODEC_BUILD_HINT =
    'cargo build --locked --profile test-fast --manifest-path native/Cargo.toml -p evb-raster-io --example fixture-codec';
const MAX_CODEC_STDIO_BYTES = 280 * 1024 * 1024;
const CODEC_TIMEOUT_MS = 60_000;

const PNG_FLAG_HAS_RESOLUTION = 1 << 0;
const PNG_FLAG_HAS_PALETTE = 1 << 1;
const PNG_FLAG_PALETTE_HAS_ALPHA = 1 << 2;
const PNG_ENCODE_FLAG_FAST = 1 << 1;

const IS_LITTLE_ENDIAN = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;
const textDecoder = new TextDecoder();
const textEncoder = new TextEncoder();

/** @type {string | null} */
let cachedBinaryPath = null;

function resolveFixtureCodecPath() {
    if (cachedBinaryPath !== null) {
        return cachedBinaryPath;
    }
    const envTargetDir = process.env.CARGO_TARGET_DIR?.trim();
    const candidates = [
        ...(envTargetDir ? [resolve(envTargetDir, 'test-fast/examples', FIXTURE_CODEC_BINARY)] : []),
        resolve(import.meta.dirname, '../..', FIXTURE_CODEC_RELATIVE_PATH),
        resolve(process.cwd(), FIXTURE_CODEC_RELATIVE_PATH),
    ];
    const found = candidates.find((candidate) => existsSync(candidate));
    if (!found) {
        throw new Error(`Missing ${FIXTURE_CODEC_RELATIVE_PATH}; build it with \`${FIXTURE_CODEC_BUILD_HINT}\`.`);
    }
    cachedBinaryPath = found;
    return found;
}

/** @param {ArrayBufferView | ArrayBuffer} input */
function toRasterBytes(input) {
    if (input instanceof Uint8Array) {
        return input;
    }
    if (input instanceof ArrayBuffer) {
        return new Uint8Array(input);
    }
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
}

/**
 * @param {Uint8Array} bytes
 * @returns {Uint8Array<ArrayBuffer>}
 */
function copyToOwnedBytes(bytes) {
    const copy = new Uint8Array(new ArrayBuffer(bytes.byteLength));
    copy.set(bytes);
    return copy;
}

/**
 * @param {'decode-png' | 'encode-png' | 'decode-tiff' | 'encode-tiff'} op
 * @param {Uint8Array} input
 * @returns {Buffer}
 */
function runFixtureCodec(op, input) {
    const binaryPath = resolveFixtureCodecPath();
    // macOS can leave a large spawnSync stdin pipe open after the last byte.
    // A regular file gives the codec a definite EOF on every platform.
    const directory = mkdtempSync(resolve(tmpdir(), 'evb-fixture-codec-'));
    let result;
    try {
        const path = resolve(directory, 'input');
        writeFileSync(path, input);
        const fd = openSync(path, 'r');
        try {
            result = spawnSync(binaryPath, [op], {
                stdio: [fd, 'pipe', 'pipe'],
                maxBuffer: MAX_CODEC_STDIO_BYTES,
                timeout: CODEC_TIMEOUT_MS,
                windowsHide: true,
            });
        } finally {
            closeSync(fd);
        }
    } finally {
        rmSync(directory, { recursive: true, force: true });
    }
    if (result.error) {
        const errno = /** @type {NodeJS.ErrnoException} */ (result.error);
        if (errno.code === 'ENOENT') {
            cachedBinaryPath = null;
            throw new Error(`Missing ${FIXTURE_CODEC_RELATIVE_PATH}; build it with \`${FIXTURE_CODEC_BUILD_HINT}\`.`, {
                cause: result.error,
            });
        }
        throw new Error(`evb-raster-io fixture-codec (${op}) failed: ${result.error.message}`, {
            cause: result.error,
        });
    }
    if (result.signal) {
        throw new Error(`evb-raster-io fixture-codec (${op}) terminated by signal ${result.signal}`);
    }
    if (result.status !== 0) {
        const stderr = result.stderr ? result.stderr.toString('utf8').trim() : '';
        throw new Error(stderr || `evb-raster-io fixture-codec (${op}) failed with status ${String(result.status)}`);
    }
    return result.stdout;
}

/** @param {Uint8Array} raw */
function parseDecodedPngResponse(raw) {
    const view = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    const width = view.getUint32(0, true);
    const height = view.getUint32(4, true);
    const depth = view.getUint8(8);
    const channels = view.getUint8(9);
    const flags = view.getUint8(10);
    const resUnit = view.getUint8(11);
    const resX = view.getUint32(12, true);
    const resY = view.getUint32(16, true);
    const paletteEntries = view.getUint16(20, true);
    const dataByteLen = view.getUint32(22, true);
    const textCount = view.getUint32(26, true);

    const hasResolution = (flags & PNG_FLAG_HAS_RESOLUTION) !== 0;
    const hasPalette = (flags & PNG_FLAG_HAS_PALETTE) !== 0;
    const paletteHasAlpha = (flags & PNG_FLAG_PALETTE_HAS_ALPHA) !== 0;

    let offset = 30;
    /** @type {number[][] | undefined} */
    let palette;
    if (hasPalette) {
        const stride = paletteHasAlpha ? 4 : 3;
        palette = [];
        for (let index = 0; index < paletteEntries; index += 1) {
            palette.push(Array.from(raw.subarray(offset, offset + stride)));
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
 * @param {import('./raster-io-codec.d.mts').IEncodePngInput} image
 * @param {import('./raster-io-codec.d.mts').IEncodePngOptions} [options]
 * @returns {Uint8Array}
 */
function buildEncodePngPayload(image, options) {
    const is16BitInput = image.data instanceof Uint16Array;
    const depth = image.depth ?? (is16BitInput ? 16 : 8);
    const palette = Array.isArray(image.palette) && image.palette.length > 0 ? image.palette : null;
    const channels = image.channels ?? (palette ? 1 : 4);
    const colorType = palette ? 3 : channels === 1 ? 0 : channels === 2 ? 4 : channels === 3 ? 2 : channels === 4 ? 6 : -1;
    if (colorType < 0) {
        throw new Error(`Unsupported PNG channel count: ${String(channels)}`);
    }
    if (palette && channels !== 1) {
        throw new Error(`PNG encode channels ${String(channels)} do not match color type 3`);
    }

    const paletteEntries = palette ? palette.length : 0;
    const paletteHasAlpha = palette !== null && palette.some((entry) => entry.length >= 4);
    const paletteStride = paletteHasAlpha ? 4 : 3;
    const paletteBytes = new Uint8Array(paletteEntries * paletteStride);
    if (palette) {
        for (const [index, entry] of palette.entries()) {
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
        if (IS_LITTLE_ENDIAN) {
            pixelBytes = new Uint8Array(samples.buffer, samples.byteOffset, samples.byteLength);
        } else {
            pixelBytes = new Uint8Array(samples.byteLength);
            const sampleView = new DataView(pixelBytes.buffer);
            for (const [index, sample] of samples.entries()) {
                sampleView.setUint16(index * 2, sample, true);
            }
        }
    } else if (image.data instanceof Uint8Array) {
        pixelBytes = image.data;
    } else if (image.data instanceof Uint8ClampedArray) {
        pixelBytes = new Uint8Array(image.data.buffer, image.data.byteOffset, image.data.byteLength);
    } else {
        pixelBytes = Uint8Array.from(image.data);
    }

    /** @type {Array<[Uint8Array, Uint8Array]>} */
    const textEntries = image.text
        ? Object.entries(image.text).map(([key, val]) => [textEncoder.encode(key), textEncoder.encode(val)])
        : [];
    const textBytesLen = textEntries.reduce((sum, [k, v]) => sum + 8 + k.byteLength + v.byteLength, 0);

    const payload = new Uint8Array(28 + paletteBytes.byteLength + pixelBytes.byteLength + textBytesLen);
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
    view.setUint32(0, image.width, true);
    view.setUint32(4, image.height, true);
    payload[8] = depth;
    payload[9] = colorType;
    payload[10] = flags;
    payload[11] = image.resolution?.unit ?? 1;
    view.setUint32(12, image.resolution?.x ?? 0, true);
    view.setUint32(16, image.resolution?.y ?? 0, true);
    view.setUint16(20, paletteEntries, true);
    view.setUint16(22, textEntries.length, true);
    view.setUint32(24, pixelBytes.byteLength, true);

    let offset = 28;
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

    return payload;
}

/** @param {Uint8Array} raw */
function parseDecodedTiffResponse(raw) {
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
        const hasDpi = view.getUint8(offset + 20);
        const xNum = view.getUint32(offset + 21, true);
        const xDen = view.getUint32(offset + 25, true);
        const yNum = view.getUint32(offset + 29, true);
        const yDen = view.getUint32(offset + 33, true);
        offset += 37;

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
 * @param {number} width
 * @param {number} height
 * @param {import('./raster-io-codec.d.mts').IEncodeTiffOptions} [options]
 */
function buildEncodeTiffPayload(pixels, width, height, options = {}) {
    const channels = options.channels ?? 4;
    const pixelBytes = toRasterBytes(pixels);
    const payload = new Uint8Array(27 + pixelBytes.byteLength);
    const view = new DataView(payload.buffer);
    const hasDpi = options.dpiX !== undefined || options.dpiY !== undefined || options.resolutionUnit !== undefined;
    const unit = options.resolutionUnit ?? (hasDpi ? 2 : 0);
    const dpiScale = 10_000;
    /**
     * @param {number | undefined} value
     * @returns {[number, number]}
     */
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
    view.setUint32(0, width, true);
    view.setUint32(4, height, true);
    view.setUint32(8, xNum, true);
    view.setUint32(12, xDen, true);
    view.setUint32(16, yNum, true);
    view.setUint32(20, yDen, true);
    view.setUint16(24, unit, true);
    payload[26] = channels;
    payload.set(pixelBytes, 27);
    return payload;
}

/**
 * Decodes a PNG through the native Rust `evb-raster-io` `fixture-codec`,
 * preserving exact bit depth (1/2/4/8/16), channels, palette (+ tRNS alpha),
 * pHYs resolution, tEXt chunks, and per-chunk CRC-32 verification.
 * @param {ArrayBufferView | ArrayBuffer} bytes
 * @param {import('./raster-io-codec.d.mts').IDecodePngOptions} [_options]
 */
export function decodePng(bytes, _options) {
    return parseDecodedPngResponse(runFixtureCodec('decode-png', toRasterBytes(bytes)));
}

/**
 * Encodes a PNG through the native Rust `evb-raster-io` `fixture-codec` across
 * bit depths (1/2/4/8/16), channels (1/2/3/4), palettes (+ alpha), pHYs
 * resolution, and tEXt chunks.
 * @param {import('./raster-io-codec.d.mts').IEncodePngInput} image
 * @param {import('./raster-io-codec.d.mts').IEncodePngOptions} [options]
 * @returns {Uint8Array<ArrayBuffer>}
 */
export function encodePng(image, options) {
    return copyToOwnedBytes(runFixtureCodec('encode-png', buildEncodePngPayload(image, options)));
}

/**
 * Decodes all pages (IFDs) of a TIFF via Rust `tiff` inside `fixture-codec`,
 * returning typed IFD metadata and decoded straight-alpha RGBA8 pixels per page.
 * @param {ArrayBufferView | ArrayBuffer} bytes
 */
export function decodeTiff(bytes) {
    return parseDecodedTiffResponse(runFixtureCodec('decode-tiff', toRasterBytes(bytes)));
}

/**
 * Encodes a single-page uncompressed little-endian Classic TIFF via Rust `tiff`
 * inside `fixture-codec` (defaults to straight-alpha RGBA8).
 * @param {ArrayBufferView | ArrayBuffer} pixels
 * @param {number} width
 * @param {number} height
 * @param {import('./raster-io-codec.d.mts').IEncodeTiffOptions} [options]
 * @returns {Uint8Array<ArrayBuffer>}
 */
export function encodeTiff(pixels, width, height, options = {}) {
    return copyToOwnedBytes(runFixtureCodec('encode-tiff', buildEncodeTiffPayload(pixels, width, height, options)));
}
