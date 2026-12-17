import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import {
    buildEncodePngRequest,
    buildEncodeTiffPayload,
    parseDecodedPngResponse,
    parseDecodedTiffResponse,
    RASTER_IO_OP_DECODE_PNG,
    RASTER_IO_OP_DECODE_TIFF,
    RASTER_IO_OP_ENCODE_PNG,
    RASTER_IO_OP_ENCODE_TIFF,
    RASTER_IO_REQUEST_HEADER_BYTES,
    toRasterBytes,
    writeRasterIoRequest,
} from '../../packages/contracts/rasterIoCodecFrames.mjs';

const textDecoder = new TextDecoder();

/** @type {{
 *   memory: WebAssembly.Memory,
 *   alloc: (len: number) => number,
 *   free: (ptr: number, len: number) => void,
 *   run: (ptr: number, len: number) => number,
 *   outputPtr: () => number,
 *   outputLen: () => number,
 *   errorPtr: () => number,
 *   errorLen: () => number,
 * } | null} */
let cachedTool = null;

function resolveRasterIoWasmPath() {
    const candidates = [
        resolve(import.meta.dirname, '../../public/wasm/evb-raster-io.wasm'),
        resolve(process.cwd(), 'public/wasm/evb-raster-io.wasm'),
    ];
    const found = candidates.find((candidate) => existsSync(candidate));
    if (!found) {
        throw new Error(
            'Missing public/wasm/evb-raster-io.wasm; build staged WASM artifacts with `node scripts/ensure-wasm-artifacts.mjs`.',
        );
    }
    return found;
}

function getRasterIoTool() {
    if (cachedTool !== null) {
        return cachedTool;
    }
    const wasmBytes = readFileSync(resolveRasterIoWasmPath());
    const instance = new WebAssembly.Instance(new WebAssembly.Module(wasmBytes), {});
    const exports = /** @type {Record<string, unknown>} */ (instance.exports);
    cachedTool = {
        memory: /** @type {WebAssembly.Memory} */ (exports.memory),
        alloc: /** @type {(len: number) => number} */ (exports.evb_raster_io_alloc),
        free: /** @type {(ptr: number, len: number) => void} */ (exports.evb_raster_io_free),
        run: /** @type {(ptr: number, len: number) => number} */ (exports.evb_raster_io_run),
        outputPtr: /** @type {() => number} */ (exports.evb_raster_io_output_ptr),
        outputLen: /** @type {() => number} */ (exports.evb_raster_io_output_len),
        errorPtr: /** @type {() => number} */ (exports.evb_raster_io_error_ptr),
        errorLen: /** @type {() => number} */ (exports.evb_raster_io_error_len),
    };
    return cachedTool;
}

/**
 * @param {number} op
 * @param {number} reserved
 * @param {number} width
 * @param {number} height
 * @param {Uint8Array} payload
 * @returns {Uint8Array<ArrayBuffer>}
 */
function runRasterIoRequest(op, reserved, width, height, payload) {
    const tool = getRasterIoTool();
    const totalBytes = RASTER_IO_REQUEST_HEADER_BYTES + payload.byteLength;
    const pointer = tool.alloc(totalBytes);
    if (pointer === 0) {
        throw new Error('evb-raster-io WASM could not allocate request memory');
    }
    let trapped = false;
    try {
        const allocation = new Uint8Array(tool.memory.buffer, pointer, totalBytes);
        writeRasterIoRequest(op, reserved, width, height, payload, allocation);

        const status = tool.run(pointer, totalBytes);
        if (status !== 0) {
            const errorLength = tool.errorLen();
            let message = `evb-raster-io WASM failed with status ${String(status)}`;
            if (errorLength > 0) {
                const raw = textDecoder.decode(new Uint8Array(tool.memory.buffer, tool.errorPtr(), errorLength));
                try {
                    const parsed = JSON.parse(raw);
                    if (parsed && typeof parsed.message === 'string') {
                        message = parsed.message;
                    } else {
                        message = raw;
                    }
                } catch {
                    message = raw;
                }
            }
            throw new Error(message);
        }
        const outputLength = tool.outputLen();
        const copy = new Uint8Array(new ArrayBuffer(outputLength));
        copy.set(new Uint8Array(tool.memory.buffer, tool.outputPtr(), outputLength));
        return copy;
    } catch (error) {
        if (error instanceof WebAssembly.RuntimeError) {
            trapped = true;
            cachedTool = null;
        }
        throw error;
    } finally {
        if (!trapped) {
            tool.free(pointer, totalBytes);
        }
    }
}

/**
 * Decodes a PNG through the Rust `evb-raster-io` WASM codec, preserving exact
 * bit depth (1/2/4/8/16), channels, palette (+ tRNS alpha), pHYs resolution,
 * tEXt chunks, and per-chunk CRC-32 verification.
 * @param {ArrayBufferView | ArrayBuffer} bytes
 * @param {{ checkCrc?: boolean }} [_options]
 */
export function decodePng(bytes, _options) {
    return parseDecodedPngResponse(runRasterIoRequest(RASTER_IO_OP_DECODE_PNG, 0, 0, 0, toRasterBytes(bytes)));
}

/**
 * Encodes a PNG through the Rust `evb-raster-io` WASM codec across bit depths
 * (1/2/4/8/16), channels (1/2/3/4), palettes (+ alpha), pHYs resolution, and tEXt chunks.
 * @param {import('../../packages/contracts/rasterIoCodecFrames.mjs').IEncodePngInput} image
 * @param {import('../../packages/contracts/rasterIoCodecFrames.mjs').IEncodePngOptions} [options]
 * @returns {Uint8Array<ArrayBuffer>}
 */
export function encodePng(image, options) {
    const { reserved, payload } = buildEncodePngRequest(image, options);
    return runRasterIoRequest(RASTER_IO_OP_ENCODE_PNG, reserved, image.width, image.height, payload);
}

/**
 * Decodes all pages (IFDs) of a TIFF via Rust `tiff` inside `evb-raster-io.wasm`,
 * returning typed IFD metadata and decoded straight-alpha RGBA8 pixels per page.
 * @param {ArrayBufferView | ArrayBuffer} bytes
 */
export function decodeTiff(bytes) {
    return parseDecodedTiffResponse(runRasterIoRequest(RASTER_IO_OP_DECODE_TIFF, 0, 0, 0, toRasterBytes(bytes)));
}

/**
 * Encodes a single-page uncompressed little-endian Classic TIFF via Rust `tiff`
 * inside `evb-raster-io.wasm` (defaults to straight-alpha RGBA8).
 * @param {ArrayBufferView | ArrayBuffer} pixels
 * @param {number} width
 * @param {number} height
 * @param {import('../../packages/contracts/rasterIoCodecFrames.mjs').IEncodeTiffOptions} [options]
 * @returns {Uint8Array<ArrayBuffer>}
 */
export function encodeTiff(pixels, width, height, options = {}) {
    return runRasterIoRequest(RASTER_IO_OP_ENCODE_TIFF, 0, width, height, buildEncodeTiffPayload(pixels, options));
}
