import {
    PdfEngineError,
    PdfRangeJspiUnavailableError,
    awaitWithAbort,
    getErrorMessage,
    type IPdfEngineErrorEnvelope,
    type TPdfEngineErrorCode,
} from './errors';
import { decodePdfEngineErrorEnvelope } from './schemas';
import type { TWasmBinarySource } from './types';

export const WASM_REQUEST_ALLOCATION_ABI_VERSION = 1;
export const DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES = 128 * 1024 * 1024;
export const WASM_ENGINE_FAULT = -2;

const WASM_I32_MIN = -0x8000_0000;
const WASM_I32_MAX = 0x7fff_ffff;
const WASM_U32_MAX = 0xffff_ffff;
const MAX_CRYPTO_RANDOM_CHUNK_BYTES = 65_536;

export interface IWasmToolExports {
    readonly memory: WebAssembly.Memory;
    readonly prefix: string;
    alloc(byteLength: number): number;
    free(pointer: number, byteLength: number): void;
    run(pointer: number, byteLength: number): number;
    outputPtr(): number;
    outputLen(): number;
    errorPtr(): number;
    errorLen(): number;
    dispose?: (() => void) | undefined;
}

export interface IWasmToolAbi {
    readonly prefix?: string | undefined;
    readonly prefixes?: readonly string[] | undefined;
    readonly runExport: string;
    readonly abiVersion?: { readonly export: string; readonly version: number } | undefined;
}

export interface IWasmCallLimits {
    readonly label: string;
    readonly maxRequestBytes: number;
    readonly maxOutputBytes: number;
}

export interface IWasmCallOptions {
    readonly afterRun?: (() => void) | undefined;
    readonly scrubRange?: { readonly offset: number; readonly length: number } | undefined;
}

export type TWasmRequestWriter = (target: Uint8Array) => void;

export type TWasmCallResult =
    | { readonly status: 'succeeded'; readonly output: Uint8Array<ArrayBuffer> }
    | { readonly status: 'failed'; readonly error: IPdfEngineErrorEnvelope };

export interface IWasmJspiApi {
    readonly Suspending: new <TArgs extends readonly unknown[], TResult>(fn: (...args: TArgs) => Promise<TResult>) => unknown;
    readonly promising: <TArgs extends readonly unknown[], TResult>(
        fn: (...args: TArgs) => TResult,
    ) => (...args: TArgs) => Promise<TResult>;
}

/** Reads WebAssembly JSPI primitives (`WebAssembly.Suspending` and `WebAssembly.promising`) when supported. */
export function readWasmJspiApi(): IWasmJspiApi | null {
    if (typeof WebAssembly === 'undefined') {
        return null;
    }
    const suspending: unknown = Reflect.get(WebAssembly, 'Suspending');
    const promising: unknown = Reflect.get(WebAssembly, 'promising');
    if (typeof suspending !== 'function' || typeof promising !== 'function') {
        return null;
    }
    return {
        Suspending: suspending as IWasmJspiApi['Suspending'],
        promising: promising as IWasmJspiApi['promising'],
    };
}

/** Returns WebAssembly JSPI primitives or throws `PdfRangeJspiUnavailableError`. */
export function requireWasmJspiApi(): IWasmJspiApi {
    const api = readWasmJspiApi();
    if (api === null) {
        throw new PdfRangeJspiUnavailableError();
    }
    return api;
}

/** Whether `error` is a WebAssembly trap, including across realms. */
export function isWasmRuntimeError(error: unknown): boolean {
    return (
        (typeof WebAssembly !== 'undefined' &&
            typeof WebAssembly.RuntimeError === 'function' &&
            error instanceof WebAssembly.RuntimeError) ||
        (error instanceof Error && error.name === 'RuntimeError')
    );
}

/**
 * Returns a bounded view into the current WASM linear-memory buffer.
 * Do not retain the returned view across any WASM call or suspension point,
 * because memory growth detaches the previous ArrayBuffer.
 */
export function getCheckedWasmMemoryView(
    memory: WebAssembly.Memory,
    pointer: number,
    byteLength: number,
    label: string,
): Uint8Array<ArrayBufferLike> {
    if (!Number.isInteger(pointer) || pointer < WASM_I32_MIN || pointer > WASM_I32_MAX) {
        throw new RangeError(`${label} returned an invalid pointer`);
    }
    if (!Number.isSafeInteger(byteLength) || byteLength <= 0 || byteLength > WASM_U32_MAX) {
        throw new RangeError(`${label} returned an invalid byte length`);
    }
    const unsignedPointer = pointer >>> 0;
    const end = unsignedPointer + byteLength;
    if (unsignedPointer === 0 || end > WASM_U32_MAX + 1 || end > memory.buffer.byteLength) {
        throw new RangeError(`${label} returned a memory span outside linear memory`);
    }
    return new Uint8Array(memory.buffer, unsignedPointer, byteLength);
}

/** Fills `[pointer, pointer + len)` in WASM linear memory using Web Crypto in bounded 64 KiB chunks. */
export function fillCheckedWasmCryptoRandom(memory: () => WebAssembly.Memory, pointer: number, len: number): number {
    if (len === 0) {
        return 0;
    }
    if (!Number.isInteger(len) || len < 0) {
        return -1;
    }
    try {
        const mem = memory();
        if (!(mem instanceof WebAssembly.Memory)) {
            return -1;
        }
        const target = getCheckedWasmMemoryView(mem, pointer, len, 'evb_host_random_fill');
        if (target.buffer instanceof ArrayBuffer) {
            for (let offset = 0; offset < target.byteLength; offset += MAX_CRYPTO_RANDOM_CHUNK_BYTES) {
                const chunkLen = Math.min(MAX_CRYPTO_RANDOM_CHUNK_BYTES, target.byteLength - offset);
                crypto.getRandomValues(new Uint8Array(target.buffer, target.byteOffset + offset, chunkLen));
            }
        } else {
            const scratch = new Uint8Array(Math.min(MAX_CRYPTO_RANDOM_CHUNK_BYTES, target.byteLength));
            for (let offset = 0; offset < target.byteLength; offset += scratch.byteLength) {
                const chunkLen = Math.min(scratch.byteLength, target.byteLength - offset);
                const view = chunkLen === scratch.byteLength ? scratch : scratch.subarray(0, chunkLen);
                crypto.getRandomValues(view);
                target.set(view, offset);
            }
        }
        return 0;
    } catch {
        return -1;
    }
}

/** Whether `memory` grew past `highWaterBytes`. */
export function exceedsWasmMemoryHighWater(memory: WebAssembly.Memory, highWaterBytes = DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES): boolean {
    return memory.buffer.byteLength > highWaterBytes;
}

/** Compiles a `TWasmBinarySource` (module, bytes, ArrayBuffer, or URL/fetch string) into a `WebAssembly.Module`. */
export async function compileWasmBinary(source: TWasmBinarySource, signal?: AbortSignal): Promise<WebAssembly.Module> {
    signal?.throwIfAborted();
    if (source instanceof WebAssembly.Module) {
        return source;
    }
    if (source instanceof Uint8Array) {
        const buffer =
            source.buffer instanceof ArrayBuffer
                ? source.byteOffset === 0 && source.byteLength === source.buffer.byteLength
                    ? source.buffer
                    : source.buffer.slice(source.byteOffset, source.byteOffset + source.byteLength)
                : source.slice().buffer;
        return awaitWithAbort(WebAssembly.compile(buffer), signal);
    }
    if (source instanceof ArrayBuffer) {
        return awaitWithAbort(WebAssembly.compile(source), signal);
    }
    const url = source instanceof URL ? source.href : source;
    if (typeof fetch !== 'function') {
        throw new PdfEngineError('io', `Cannot fetch WASM binary "${url}": fetch is unavailable in this runtime`);
    }
    const response = await fetch(url, signal === undefined ? undefined : { signal });
    if (!response.ok) {
        throw new PdfEngineError('io', `Failed to load WASM binary "${url}": HTTP ${String(response.status)}`);
    }
    if (typeof WebAssembly.compileStreaming === 'function') {
        try {
            return await awaitWithAbort(WebAssembly.compileStreaming(response.clone()), signal);
        } catch (error) {
            if (signal?.aborted) {
                throw error;
            }
            // Fall back to arrayBuffer compilation when MIME type is not application/wasm.
        }
    }
    const bytes = await awaitWithAbort(response.arrayBuffer(), signal);
    return awaitWithAbort(WebAssembly.compile(bytes), signal);
}

type TWasmFunction = (...args: number[]) => number;

function readExportFunction(exports: WebAssembly.Exports, name: string, arity: number): TWasmFunction | string {
    const value = exports[name];
    if (typeof value !== 'function') {
        return `WASM export ${name} must be a function`;
    }
    if (value.length !== arity) {
        return `WASM export ${name} has arity ${String(value.length)}, expected ${String(arity)}`;
    }
    return value as TWasmFunction;
}

function checkAbiVersion(exports: WebAssembly.Exports, name: string, expected: number): string | null {
    const readVersion = readExportFunction(exports, name, 0);
    if (typeof readVersion === 'string') {
        return readVersion;
    }
    try {
        const version = readVersion();
        return version === expected ? null : `WASM export ${name} returned ABI version ${String(version)}, expected ${String(expected)}`;
    } catch (error) {
        return `WASM export ${name} failed to report its ABI version: ${getErrorMessage(error)}`;
    }
}

function tryAdmitPrefix(
    exports: WebAssembly.Exports,
    memory: WebAssembly.Memory,
    prefix: string,
    runExport: string,
): { readonly ok: true; readonly tool: IWasmToolExports } | { readonly ok: false; readonly reason: string } {
    const alloc = readExportFunction(exports, `${prefix}_alloc`, 1);
    if (typeof alloc === 'string') {
        return { ok: false, reason: alloc };
    }
    const free = readExportFunction(exports, `${prefix}_free`, 2);
    if (typeof free === 'string') {
        return { ok: false, reason: free };
    }
    const run = readExportFunction(exports, `${prefix}_${runExport}`, 2);
    if (typeof run === 'string') {
        return { ok: false, reason: run };
    }
    const outputPtr = readExportFunction(exports, `${prefix}_output_ptr`, 0);
    if (typeof outputPtr === 'string') {
        return { ok: false, reason: outputPtr };
    }
    const outputLen = readExportFunction(exports, `${prefix}_output_len`, 0);
    if (typeof outputLen === 'string') {
        return { ok: false, reason: outputLen };
    }
    const errorPtr = readExportFunction(exports, `${prefix}_error_ptr`, 0);
    if (typeof errorPtr === 'string') {
        return { ok: false, reason: errorPtr };
    }
    const errorLen = readExportFunction(exports, `${prefix}_error_len`, 0);
    if (typeof errorLen === 'string') {
        return { ok: false, reason: errorLen };
    }
    return {
        ok: true,
        tool: {
            memory,
            prefix,
            alloc,
            free(pointer: number, byteLength: number) {
                free(pointer, byteLength);
            },
            run,
            outputPtr,
            outputLen,
            errorPtr,
            errorLen,
        },
    };
}

/** Validates and adapts a WASM instance's exports to the bounded request ABI. */
export function admitWasmTool(
    exports: WebAssembly.Exports,
    abi: IWasmToolAbi,
): { readonly ok: true; readonly tool: IWasmToolExports } | { readonly ok: false; readonly reason: string } {
    const { memory } = exports;
    if (!(memory instanceof WebAssembly.Memory)) {
        return { ok: false, reason: 'WASM export memory must be a WebAssembly.Memory' };
    }
    const allocationError = checkAbiVersion(exports, 'evb_wasm_request_allocation_abi_version', WASM_REQUEST_ALLOCATION_ABI_VERSION);
    if (allocationError !== null) {
        return { ok: false, reason: allocationError };
    }
    if (abi.abiVersion !== undefined) {
        const hostError = checkAbiVersion(exports, abi.abiVersion.export, abi.abiVersion.version);
        if (hostError !== null) {
            return { ok: false, reason: hostError };
        }
    }
    const candidates = abi.prefixes ?? (abi.prefix !== undefined ? [abi.prefix] : []);
    if (candidates.length === 0) {
        return { ok: false, reason: 'WASM tool ABI must declare at least one export prefix' };
    }
    let lastReason = 'Incompatible WASM tool exports';
    for (const prefix of candidates) {
        const result = tryAdmitPrefix(exports, memory, prefix, abi.runExport);
        if (result.ok) {
            return result;
        }
        lastReason = result.reason;
    }
    return { ok: false, reason: lastReason };
}

/** Synchronously instantiates a compiled `WebAssembly.Module` and admits its exports. */
export function instantiateWasmTool(module: WebAssembly.Module, abi: IWasmToolAbi, imports?: WebAssembly.Imports): IWasmToolExports | null {
    const instance = new WebAssembly.Instance(module, imports);
    const admitted = admitWasmTool(instance.exports, abi);
    return admitted.ok ? admitted.tool : null;
}

/** Asynchronously instantiates a compiled `WebAssembly.Module` and admits its exports. */
export async function instantiateWasmToolAsync(
    module: WebAssembly.Module,
    abi: IWasmToolAbi,
    imports?: WebAssembly.Imports,
): Promise<IWasmToolExports | null> {
    const instance = await WebAssembly.instantiate(module, imports);
    const admitted = admitWasmTool(instance.exports, abi);
    return admitted.ok ? admitted.tool : null;
}

function makeFailure(code: TPdfEngineErrorCode, message: string): TWasmCallResult {
    return {
        status: 'failed',
        error: { code, message },
    };
}

function readToolError(tool: IWasmToolExports, label: string, resultCode: number): IPdfEngineErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0 ? null : new TextDecoder().decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, label).slice());
    return (
        decodePdfEngineErrorEnvelope(encoded, { allowBareJsonString: true }) ?? {
            code: 'native-failure',
            message: encoded ?? `${label} failed with result code ${String(resultCode)}`,
        }
    );
}

function readToolResult(tool: IWasmToolExports, limits: IWasmCallLimits, resultCode: number): TWasmCallResult {
    if (resultCode === WASM_ENGINE_FAULT) {
        return makeFailure('panic', `${limits.label} stopped: engine fault`);
    }
    if (resultCode !== 0) {
        return {
            status: 'failed',
            error: readToolError(tool, limits.label, resultCode),
        };
    }
    const outputLength = tool.outputLen();
    if (outputLength === 0 && limits.maxOutputBytes === 0) {
        return { status: 'succeeded', output: new Uint8Array(0) };
    }
    if (outputLength === 0 || outputLength > limits.maxOutputBytes) {
        return makeFailure(
            outputLength > limits.maxOutputBytes ? 'too-large' : 'invalid-request',
            `${limits.label} returned an invalid output envelope`,
        );
    }
    return {
        status: 'succeeded',
        output: getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, limits.label).slice(),
    };
}

/**
 * Allocates `byteLength` bytes in `tool`'s linear memory, writes the request
 * directly via `writeInto`, runs the tool synchronously, copies the result out,
 * and frees the request allocation on normal return. Traps propagate so the
 * caller can discard the poisoned instance.
 */
export function callWasmToolWithWriter(
    tool: IWasmToolExports,
    limits: IWasmCallLimits,
    byteLength: number,
    writeInto: TWasmRequestWriter,
    options?: IWasmCallOptions,
): TWasmCallResult {
    const { label } = limits;
    const scrub = options?.scrubRange;
    if (!Number.isSafeInteger(byteLength) || byteLength <= 0 || byteLength > limits.maxRequestBytes) {
        return makeFailure('too-large', `${label} request exceeds the admission ceiling`);
    }
    const pointer = tool.alloc(byteLength);
    if (pointer === 0) {
        return makeFailure('too-large', `${label} could not allocate request memory`);
    }
    let skipFree = false;
    let engineFault = false;
    try {
        writeInto(getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`));
        const resultCode = tool.run(pointer, byteLength);
        options?.afterRun?.();
        if (resultCode === WASM_ENGINE_FAULT) {
            engineFault = true;
            return makeFailure('panic', `${label} stopped: engine fault`);
        }
        return readToolResult(tool, limits, resultCode);
    } catch (error) {
        skipFree = isWasmRuntimeError(error);
        throw error;
    } finally {
        try {
            if (scrub && scrub.length > 0 && !skipFree && !engineFault) {
                getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`).fill(
                    0,
                    scrub.offset,
                    scrub.offset + scrub.length,
                );
            }
        } finally {
            if (!skipFree && !engineFault) {
                tool.free(pointer, byteLength);
            }
        }
    }
}

/** Copies `request` into linear memory and executes one synchronous tool call. */
export function callWasmTool(
    tool: IWasmToolExports,
    limits: IWasmCallLimits,
    request: Uint8Array,
    options?: IWasmCallOptions,
): TWasmCallResult {
    return callWasmToolWithWriter(
        tool,
        limits,
        request.byteLength,
        (target) => {
            target.set(request);
        },
        options,
    );
}

const promisingRunCache = new WeakMap<IWasmToolExports, (pointer: number, byteLength: number) => Promise<number>>();

function getPromisingRun(tool: IWasmToolExports, jspi: IWasmJspiApi): (pointer: number, byteLength: number) => Promise<number> {
    let promisingRun = promisingRunCache.get(tool);
    if (promisingRun === undefined) {
        promisingRun = jspi.promising(tool.run);
        promisingRunCache.set(tool, promisingRun);
    }
    return promisingRun;
}

/**
 * Asynchronous JSPI variant of `callWasmToolWithWriter` using
 * `WebAssembly.promising(tool.run)`.
 */
export async function callWasmToolJspiWithWriter(
    tool: IWasmToolExports,
    jspi: IWasmJspiApi,
    limits: IWasmCallLimits,
    byteLength: number,
    writeInto: TWasmRequestWriter,
    options?: IWasmCallOptions,
): Promise<TWasmCallResult> {
    const { label } = limits;
    const scrub = options?.scrubRange;
    if (!Number.isSafeInteger(byteLength) || byteLength <= 0 || byteLength > limits.maxRequestBytes) {
        return makeFailure('too-large', `${label} request exceeds the admission ceiling`);
    }
    const pointer = tool.alloc(byteLength);
    if (pointer === 0) {
        return makeFailure('too-large', `${label} could not allocate request memory`);
    }
    const promisingRun = getPromisingRun(tool, jspi);
    let skipFree = false;
    let engineFault = false;
    try {
        writeInto(getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`));
        const resultCode = await promisingRun(pointer, byteLength);
        options?.afterRun?.();
        if (resultCode === WASM_ENGINE_FAULT) {
            engineFault = true;
            return makeFailure('panic', `${label} stopped: engine fault`);
        }
        return readToolResult(tool, limits, resultCode);
    } catch (error) {
        skipFree = isWasmRuntimeError(error);
        throw error;
    } finally {
        try {
            if (scrub && scrub.length > 0 && !skipFree && !engineFault) {
                getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`).fill(
                    0,
                    scrub.offset,
                    scrub.offset + scrub.length,
                );
            }
        } finally {
            if (!skipFree && !engineFault) {
                tool.free(pointer, byteLength);
            }
        }
    }
}

/** Copies `request` into linear memory and executes one JSPI-promising tool call. */
export function callWasmToolJspi(
    tool: IWasmToolExports,
    jspi: IWasmJspiApi,
    limits: IWasmCallLimits,
    request: Uint8Array,
    options?: IWasmCallOptions,
): Promise<TWasmCallResult> {
    return callWasmToolJspiWithWriter(
        tool,
        jspi,
        limits,
        request.byteLength,
        (target) => {
            target.set(request);
        },
        options,
    );
}
