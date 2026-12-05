import {existsSync} from 'node:fs';
import {readFile} from 'node:fs/promises';
import {totalmem} from 'node:os';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import type {TNativeErrorCode} from '@contracts/nativeErrors';
import {
    PDF_SEARCH_WASM_EXPORT_PREFIX,
    PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
    PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
} from '@contracts/searchIndexWire';
import {
    callNativeWasmToolWithRecovery,
    exceedsNativeWasmHighWater,
    instantiateNativeWasmTool,
    type INativeWasmCallRecovery,
    type INativeWasmTool,
} from '@wasm-runtime/nativeWasmTool';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MIB;
const PDF_SEARCH_WASM_TOOL = {
    prefix: PDF_SEARCH_WASM_EXPORT_PREFIX,
    runExport: 'run',
    label: 'evb-pdf-search',
    maxRequestBytes: PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
    maxOutputBytes: PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
};

export function defaultDesktopWasmHighWaterBytes() {
    return totalmem() > FOUR_GIB ? 256 * MIB : 128 * MIB;
}

export class PdfSearchNativeError extends Error {
    readonly code: TNativeErrorCode;

    constructor(code: TNativeErrorCode, message: string) {
        super(message);
        this.name = 'PdfSearchNativeError';
        this.code = code;
    }
}


/**
 * Reusable single-threaded runner over one compiled `evb-pdf-search.wasm`
 * module. Drops its instance whenever linear memory grows past the high-water
 * mark or after a trap/panic so V8 can reclaim linear memory.
 */
export function createPdfSearchWasmRunner(wasmModule: WebAssembly.Module, options: {highWaterBytes?: number} = {}) {
    const highWaterBytes = options.highWaterBytes ?? defaultDesktopWasmHighWaterBytes();
    let tool: INativeWasmTool | null = null;

    function getTool() {
        tool ??= instantiateNativeWasmTool(wasmModule, PDF_SEARCH_WASM_TOOL);
        if (tool === null) {
            throw new PdfSearchNativeError('native-failure', 'evb-pdf-search.wasm does not match this version of the app');
        }
        return tool;
    }

    function dispose() {
        tool = null;
    }

    const recovery: INativeWasmCallRecovery = {
        onAllocationFailure: dispose,
        onRunError(error) {
            dispose();
            throw new PdfSearchNativeError(
                error instanceof WebAssembly.RuntimeError ? 'panic' : 'native-failure',
                error instanceof Error ? error.message : String(error),
            );
        },
        onFreeError: dispose,
    };

    function run(request: Uint8Array): Uint8Array<ArrayBuffer> {
        const byteLength = request.byteLength;
        if (byteLength === 0 || byteLength > PDF_SEARCH_WASM_MAX_REQUEST_BYTES) {
            throw new PdfSearchNativeError('too-large', 'evb-pdf-search request exceeds the admission ceiling');
        }
        const active = getTool();
        const outcome = callNativeWasmToolWithRecovery(active, PDF_SEARCH_WASM_TOOL, request, recovery);
        if ((outcome.status === 'failed' && outcome.error.code === 'panic') || exceedsNativeWasmHighWater(active.memory, highWaterBytes)) {
            dispose();
        }
        if (outcome.status === 'failed') {
            throw new PdfSearchNativeError(outcome.error.code, outcome.error.message);
        }
        return outcome.output;
    }

    return {
        run,
        dispose,
        memoryBytes: () => tool?.memory.buffer.byteLength ?? 0,
    };
}

let cachedModulePromise: Promise<WebAssembly.Module> | null = null;

export function resolvePdfSearchWasmPath(
    options: {
        currentDir?: string;
        isPackaged?: boolean;
        resourcesPath?: string;
    } = {},
) {
    const currentDir = options.currentDir ?? __dirname;
    const isPackaged = options.isPackaged ?? currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = options.resourcesPath ?? process.resourcesPath;
        const asarPath = join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'wasm', 'evb-pdf-search.wasm');
        if (existsSync(asarPath)) {
            return asarPath;
        }
        return join(currentDir, '..', 'nuxt-output', 'public', 'wasm', 'evb-pdf-search.wasm');
    }
    const candidates = [
        join(currentDir, '..', 'public', 'wasm', 'evb-pdf-search.wasm'),
        join(currentDir, '..', '..', '..', 'public', 'wasm', 'evb-pdf-search.wasm'),
        join(process.cwd(), 'public', 'wasm', 'evb-pdf-search.wasm'),
    ];
    return candidates.find((candidate) => existsSync(candidate)) ?? candidates.at(-1)!;
}

export function loadPdfSearchWasmModule(wasmPath?: string): Promise<WebAssembly.Module> {
    if (wasmPath !== undefined) {
        return readFile(wasmPath).then((bytes) => WebAssembly.compile(bytes));
    }
    const pending = (cachedModulePromise ??= readFile(resolvePdfSearchWasmPath())
        .then((bytes) => WebAssembly.compile(bytes))
        .catch((error: unknown) => {
            if (cachedModulePromise === pending) {
                cachedModulePromise = null;
            }
            throw error;
        }));
    return pending;
}
