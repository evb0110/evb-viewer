import { admitNativeWasmTool, type INativeWasmStandardExports } from '@contracts/admitNativeWasmTool';
import { getCheckedWasmMemoryView } from '@contracts/getCheckedWasmMemoryView';
import {
    parseDecodedPngResponse,
    RASTER_IO_OP_DECODE_PNG,
    RASTER_IO_REQUEST_HEADER_BYTES,
    toRasterBytes,
    writeRasterIoRequest,
    type IDecodedPng,
} from '@contracts/rasterIoCodecFrames.mjs';
import { loadVerifiedWasmModule, resolvePackagedOrDevWasmPath } from './verifiedWasmLoader';

const RASTER_IO_ABI = {
    prefix: 'evb_raster_io',
    runExport: 'run',
} as const;

const RASTER_IO_MAX_BYTES = 256 * 1024 * 1024;
const textDecoder = new TextDecoder();

let cachedToolPromise: Promise<INativeWasmStandardExports> | null = null;

async function getVerifiedRasterIoTool(): Promise<INativeWasmStandardExports> {
    if (cachedToolPromise !== null) {
        return cachedToolPromise;
    }
    const pending = (async () => {
        const filePath = resolvePackagedOrDevWasmPath({
            fileName: 'evb-raster-io.wasm',
            currentDir: import.meta.dirname,
        });
        if (!filePath) {
            throw new Error('Missing evb-raster-io.wasm; build staged WASM artifacts with `node scripts/ensure-wasm-artifacts.mjs`.');
        }
        const { module: wasmModule } = await loadVerifiedWasmModule({
            role: 'raster-io',
            filePath,
        });
        const instance = await WebAssembly.instantiate(wasmModule, {});
        const admitted = admitNativeWasmTool(instance.exports, RASTER_IO_ABI);
        if (!admitted.ok) {
            throw new Error('evb-raster-io.wasm does not match this version of the app');
        }
        return admitted.tool;
    })();
    cachedToolPromise = pending;
    void pending.catch(() => {
        if (cachedToolPromise === pending) {
            cachedToolPromise = null;
        }
    });
    return pending;
}

/**
 * Decodes a PNG asynchronously through the SHA-256 verified `evb-raster-io.wasm`
 * module for Node/Electron runtime callers.
 */
export async function decodePngWithWasm(bytes: ArrayBufferView | ArrayBuffer): Promise<IDecodedPng> {
    const tool = await getVerifiedRasterIoTool();
    const payload = toRasterBytes(bytes);
    const totalBytes = RASTER_IO_REQUEST_HEADER_BYTES + payload.byteLength;
    if (totalBytes <= RASTER_IO_REQUEST_HEADER_BYTES || totalBytes > RASTER_IO_MAX_BYTES) {
        throw new Error('evb-raster-io WASM request exceeds the admission ceiling');
    }
    const pointer = tool.alloc(totalBytes);
    if (pointer === 0) {
        throw new Error('evb-raster-io WASM could not allocate request memory');
    }
    let trapped = false;
    try {
        const allocation = getCheckedWasmMemoryView(tool.memory, pointer, totalBytes, 'evb-raster-io allocation');
        writeRasterIoRequest(RASTER_IO_OP_DECODE_PNG, 0, 0, 0, payload, allocation);
        const status = tool.run(pointer, totalBytes);
        if (status !== 0) {
            const errorLength = tool.errorLen();
            let message = `evb-raster-io WASM failed with status ${String(status)}`;
            if (errorLength > 0) {
                const raw = textDecoder.decode(
                    getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), errorLength, 'evb-raster-io error').slice(),
                );
                try {
                    const parsed: unknown = JSON.parse(raw);
                    message =
                        parsed && typeof parsed === 'object' && typeof Reflect.get(parsed, 'message') === 'string'
                            ? String(Reflect.get(parsed, 'message'))
                            : raw;
                } catch {
                    message = raw;
                }
            }
            throw new Error(message);
        }
        const outputLength = tool.outputLen();
        if (outputLength === 0 || outputLength > RASTER_IO_MAX_BYTES) {
            throw new Error('evb-raster-io WASM returned an invalid output envelope');
        }
        const output = getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, 'evb-raster-io output').slice();
        return parseDecodedPngResponse(output);
    } catch (error) {
        if (error instanceof WebAssembly.RuntimeError) {
            trapped = true;
            cachedToolPromise = null;
        }
        throw error;
    } finally {
        if (!trapped) {
            tool.free(pointer, totalBytes);
        }
    }
}
