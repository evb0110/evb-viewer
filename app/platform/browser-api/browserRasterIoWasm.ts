import {
    compileWasmModuleOnce,
    exceedsWasmMemoryHighWater,
    loadWasmWithDeadline,
    resolveWasmUrl,
} from '@app/platform/browser/loadWasmWithDeadline';
import {readNativeWasmTool, type INativeWasmTool} from '@app/platform/browser/nativeWasmTool';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA} from '@contracts/nativeErrors';
import {
    RASTER_IO_OP_ENCODE_RGB_PNG_FAST,
    RASTER_IO_OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE,
    RASTER_IO_REQUEST_HEADER_BYTES,
    RASTER_IO_REQUEST_HEADER_HEIGHT_OFFSET,
    RASTER_IO_REQUEST_HEADER_OP_OFFSET,
    RASTER_IO_REQUEST_HEADER_RESERVED_OFFSET,
    RASTER_IO_REQUEST_HEADER_VERSION_OFFSET,
    RASTER_IO_REQUEST_HEADER_WIDTH_OFFSET,
    RASTER_IO_REQUEST_VERSION,
} from '@contracts/rasterIoWasm.generated';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';
import {getErrorMessage} from '@app/utils/error';

export const BROWSER_RASTER_IO_WASM_PATH = '/wasm/evb-raster-io.wasm';

const RASTER_IO_WASM_DESCRIPTOR = {
    path: BROWSER_RASTER_IO_WASM_PATH,
    prefix: 'evb_raster_io',
    runExport: 'run',
    label: 'raster I/O WASM',
    maxRequestBytes: 256 * 1024 * 1024,
    maxOutputBytes: 256 * 1024 * 1024,
} as const;

let readyModule: WebAssembly.Module | null = null;
let loadedTool: INativeWasmTool | null = null;
let pendingLoad: Promise<INativeWasmTool> | null = null;

function isMatchingRasterIoPath(path: string) {
    if (path === BROWSER_RASTER_IO_WASM_PATH) {
        return true;
    }
    try {
        const resolved = resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH);
        return path === resolved || new URL(path, resolved).pathname.endsWith(BROWSER_RASTER_IO_WASM_PATH);
    } catch {
        return path.endsWith(BROWSER_RASTER_IO_WASM_PATH);
    }
}

function isWasmRuntimeError(error: unknown): boolean {
    return (
        (typeof WebAssembly !== 'undefined' &&
            typeof WebAssembly.RuntimeError === 'function' &&
            error instanceof WebAssembly.RuntimeError) ||
        (error instanceof Error && error.name === 'RuntimeError')
    );
}

function readToolErrorMessage(tool: INativeWasmTool, resultCode: number): string {
    const length = tool.errorLen();
    const encoded =
        length === 0
            ? null
            : new TextDecoder().decode(
                  getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, RASTER_IO_WASM_DESCRIPTOR.label).slice(),
              );
    const envelope = decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, {allowBareJsonString: true});
    return envelope?.message ?? encoded ?? `${RASTER_IO_WASM_DESCRIPTOR.label} failed with result code ${resultCode}`;
}

function instantiateFromModule(module: WebAssembly.Module): INativeWasmTool {
    const instance = new WebAssembly.Instance(module, {});
    const tool = readNativeWasmTool(instance.exports, RASTER_IO_WASM_DESCRIPTOR);
    if (!tool) {
        throw new Error(`The ${RASTER_IO_WASM_DESCRIPTOR.label} does not match this version of the app`);
    }
    return tool;
}

function discardTool(target?: INativeWasmTool) {
    if (target !== undefined && loadedTool !== target) {
        return;
    }
    loadedTool = null;
    pendingLoad = null;
}

function runDirectRequest(tool: INativeWasmTool, op: number, width: number, height: number, payload: Uint8Array): Uint8Array<ArrayBuffer> {
    const totalBytes = RASTER_IO_REQUEST_HEADER_BYTES + payload.byteLength;
    if (totalBytes <= RASTER_IO_REQUEST_HEADER_BYTES || totalBytes > RASTER_IO_WASM_DESCRIPTOR.maxRequestBytes) {
        throw new Error(`${RASTER_IO_WASM_DESCRIPTOR.label} request exceeds the admission ceiling`);
    }
    const pointer = tool.alloc(totalBytes);
    if (pointer === 0) {
        throw new Error(`${RASTER_IO_WASM_DESCRIPTOR.label} could not allocate request memory`);
    }
    let trapped = false;
    try {
        const allocation = getCheckedWasmMemoryView(tool.memory, pointer, totalBytes, `${RASTER_IO_WASM_DESCRIPTOR.label} allocation`);
        const header = new DataView(allocation.buffer, allocation.byteOffset, RASTER_IO_REQUEST_HEADER_BYTES);
        header.setUint8(RASTER_IO_REQUEST_HEADER_VERSION_OFFSET, RASTER_IO_REQUEST_VERSION);
        header.setUint8(RASTER_IO_REQUEST_HEADER_OP_OFFSET, op);
        header.setUint16(RASTER_IO_REQUEST_HEADER_RESERVED_OFFSET, 0, true);
        header.setUint32(RASTER_IO_REQUEST_HEADER_WIDTH_OFFSET, width, true);
        header.setUint32(RASTER_IO_REQUEST_HEADER_HEIGHT_OFFSET, height, true);
        allocation.set(payload, RASTER_IO_REQUEST_HEADER_BYTES);

        const resultCode = tool.run(pointer, totalBytes);
        if (resultCode !== 0) {
            throw new Error(readToolErrorMessage(tool, resultCode));
        }
        const outputLength = tool.outputLen();
        if (outputLength === 0 || outputLength > RASTER_IO_WASM_DESCRIPTOR.maxOutputBytes) {
            throw new Error(`${RASTER_IO_WASM_DESCRIPTOR.label} returned an invalid output envelope`);
        }
        return toTransferableUint8Array(
            getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, RASTER_IO_WASM_DESCRIPTOR.label).slice(),
        );
    } catch (error) {
        trapped = isWasmRuntimeError(error);
        if (trapped) {
            discardTool(tool);
        }
        throw error;
    } finally {
        if (!trapped) {
            tool.free(pointer, totalBytes);
            if (loadedTool === tool && exceedsWasmMemoryHighWater(tool.memory)) {
                discardTool(tool);
            }
        }
    }
}

/**
 * Registers a precompiled `WebAssembly.Module` received from the parent thread
 * so synchronous Wasm callers (such as preview PNG encoding) can use it without
 * waiting on a fetch or compile.
 */
export function registerReadyBrowserRasterIoWasmModule(path: string, module: WebAssembly.Module): boolean {
    if (!isMatchingRasterIoPath(path)) {
        return false;
    }
    readyModule = module;
    return true;
}

/** Whether `evb-raster-io.wasm` is already instantiated or has a compiled module ready synchronously. */
export function isBrowserRasterIoWasmReady(): boolean {
    return loadedTool !== null || readyModule !== null;
}

/**
 * Encodes RGB8 pixels as a fast Up-filtered PNG synchronously ONLY when
 * `evb-raster-io.wasm` is already compiled/instantiated on this thread.
 * Returns `null` immediately on cache miss, load failure, or runtime error so
 * the caller can fall back to the JS path without delaying first draw.
 */
export function tryEncodeRgbPngFastWithReadyWasm(width: number, height: number, rgb: Uint8Array): Uint8Array<ArrayBuffer> | null {
    if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width <= 0 || height <= 0) {
        return null;
    }
    let tool = loadedTool;
    if (tool === null) {
        if (readyModule === null) {
            return null;
        }
        try {
            tool = instantiateFromModule(readyModule);
            loadedTool = tool;
        } catch {
            readyModule = null;
            return null;
        }
    }
    try {
        return runDirectRequest(tool, RASTER_IO_OP_ENCODE_RGB_PNG_FAST, width, height, rgb);
    } catch {
        discardTool(tool);
        return null;
    }
}

/** Loads `evb-raster-io.wasm` asynchronously for callers that run inside a dedicated worker (such as staged TIFF). */
export async function loadBrowserRasterIoWasmTool(): Promise<INativeWasmTool> {
    if (loadedTool !== null) {
        return loadedTool;
    }
    if (readyModule !== null) {
        loadedTool = instantiateFromModule(readyModule);
        return loadedTool;
    }
    const current = (pendingLoad ??= (async () => {
        if (typeof WebAssembly === 'undefined' || typeof fetch !== 'function') {
            throw new Error('This browser cannot run WebAssembly');
        }
        const instantiated = await loadWasmWithDeadline(resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH));
        const instance = 'instance' in instantiated ? instantiated.instance : instantiated;
        if ('module' in instantiated && instantiated.module instanceof WebAssembly.Module) {
            readyModule = instantiated.module;
        }
        const tool = readNativeWasmTool(instance.exports, RASTER_IO_WASM_DESCRIPTOR);
        if (!tool) {
            throw new Error(`The ${RASTER_IO_WASM_DESCRIPTOR.label} does not match this version of the app`);
        }
        return tool;
    })());
    try {
        const tool = await current;
        if (pendingLoad === current) {
            loadedTool = tool;
        }
        return tool;
    } catch (error) {
        if (pendingLoad === current) {
            pendingLoad = null;
        }
        throw new Error(`The ${RASTER_IO_WASM_DESCRIPTOR.label} could not be loaded: ${getErrorMessage(error)}`, {cause: error});
    }
}

/** Encodes tightly packed RGB8 pixels as a fast Up-filtered PNG with a loaded tool. */
export function encodeRgbPngFastWithWasm(tool: INativeWasmTool, width: number, height: number, rgb: Uint8Array): Uint8Array<ArrayBuffer> {
    return runDirectRequest(tool, RASTER_IO_OP_ENCODE_RGB_PNG_FAST, width, height, rgb);
}

/**
 * Compresses one RGBA8 TIFF strip (up to 64 rows) using horizontal differencing
 * (TIFF Predictor 2) and fast Adobe Deflate (`zlib-rs`, TIFF Compression 8).
 */
export function encodeTiffRgbaStripDeflateWithWasm(
    tool: INativeWasmTool,
    width: number,
    height: number,
    rgba: Uint8Array,
): Uint8Array<ArrayBuffer> {
    return runDirectRequest(tool, RASTER_IO_OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE, width, height, rgba);
}

/** Starts compiling `evb-raster-io.wasm` in the background; resolves to the compiled module or `null` on failure. */
export function compileBrowserRasterIoWasmOnce(): Promise<{module: WebAssembly.Module; digest: string | null} | null> {
    if (typeof WebAssembly === 'undefined' || typeof fetch !== 'function') {
        return Promise.resolve(null);
    }
    return compileWasmModuleOnce(BROWSER_RASTER_IO_WASM_PATH).catch(() => null);
}

/** Test-only reset for thread-local cached module and instance state. */
export function resetBrowserRasterIoWasmForTests() {
    readyModule = null;
    loadedTool = null;
    pendingLoad = null;
}
