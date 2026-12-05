import {getCheckedWasmMemoryView, WASM_REQUEST_ALLOCATION_ABI_VERSION} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope} from '@contracts/nativeErrors';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';

/**
 * The bounded request ABI an EVB native WASM tool exports under its own
 * prefix: one live request allocation, one run export, and the last result
 * or error envelope. The Rust side is `evb_native_support::wasm_request_allocation`.
 */
export interface INativeWasmTool {
    memory: WebAssembly.Memory;
    alloc(byteLength: number): number;
    free(pointer: number, byteLength: number): void;
    run(pointer: number, byteLength: number): number;
    outputPtr(): number;
    outputLen(): number;
    errorPtr(): number;
    errorLen(): number;
    /** Ends what the instance runs besides itself, such as its threads. */
    dispose?: () => void;
    /** Why one of its threads died, after a run returned the engine fault. */
    readFault?: () => Promise<string | null>;
}

/** Where a tool's exports live: `${prefix}_alloc`, `${prefix}_${runExport}` and the rest. */
export interface INativeWasmToolAbi {
    prefix: string;
    runExport: string;
    /** An export the module must answer with `version`, naming the host import ABI it was built for. */
    abiVersion?: {export: string; version: number};
}

/** Names the tool in failure messages and bounds what one call may pass in and out. */
export interface INativeWasmCallLimits {
    label: string;
    maxRequestBytes: number;
    maxOutputBytes: number;
}

/**
 * A host's policy for an instance it owns outright. `onRunError` must throw:
 * the instance's state is unknown, so the request is not freed.
 */
export interface INativeWasmCallRecovery {
    onAllocationFailure(): void;
    onRunError(error: unknown): never;
    onFreeError(): void;
}

export interface ICallNativeWasmToolOptions {
    /** Invoked right after `tool.run` returns normally, before reading output/error (e.g. rethrow host import error). */
    afterRun?: () => void;
    /** Byte slice in the request buffer (and its WASM copy) to zero out before freeing. */
    scrubRange?: {
        offset: number;
        length: number;
    };
    /** Propagate non-RuntimeError throws (such as host QuotaExceededError from `afterRun`) instead of wrapping as invalid-request. */
    rethrowNonTrapErrors?: boolean;
    /** Keep the instance cached even past the high-water mark (e.g. while a cached Document is open; caller releases on close). */
    skipHighWaterRelease?: boolean;
}

/**
 * `run`'s result when a thread of a threaded build trapped. The instance may
 * hold locks no thread will release: drop it without calling into it again,
 * not even to free the request.
 */
export const NATIVE_WASM_ENGINE_FAULT = -2;

export type TNativeWasmCallResult =
    | {
          status: 'succeeded';
          output: Uint8Array<ArrayBuffer>;
      }
    | {
          status: 'failed';
          error: INativeErrorEnvelope;
      };

function isWasmFunction(value: WebAssembly.ExportValue | undefined): value is (...args: number[]) => number {
    return typeof value === 'function';
}

/** Whether `error` is a WASM trap, including one thrown from another realm's engine. */
export function isWasmRuntimeError(error: unknown): boolean {
    return (
        (typeof WebAssembly !== 'undefined' &&
            typeof WebAssembly.RuntimeError === 'function' &&
            error instanceof WebAssembly.RuntimeError) ||
        (error instanceof Error && error.name === 'RuntimeError')
    );
}

/** The tool's exports, or null when the module is not this tool's ABI. */
export function readNativeWasmTool(exports: WebAssembly.Exports, descriptor: INativeWasmToolAbi): INativeWasmTool | null {
    const {prefix} = descriptor;
    const memory = exports.memory;
    const allocationAbiVersion = exports.evb_wasm_request_allocation_abi_version;
    if (descriptor.abiVersion) {
        const hostAbiVersion = exports[descriptor.abiVersion.export];
        if (!isWasmFunction(hostAbiVersion) || hostAbiVersion() !== descriptor.abiVersion.version) {
            return null;
        }
    }
    const functions = [
        exports[`${prefix}_alloc`],
        exports[`${prefix}_free`],
        exports[`${prefix}_${descriptor.runExport}`],
        exports[`${prefix}_output_ptr`],
        exports[`${prefix}_output_len`],
        exports[`${prefix}_error_ptr`],
        exports[`${prefix}_error_len`],
    ];
    if (
        !(memory instanceof WebAssembly.Memory) ||
        !isWasmFunction(allocationAbiVersion) ||
        allocationAbiVersion() !== WASM_REQUEST_ALLOCATION_ABI_VERSION ||
        !functions.every(isWasmFunction)
    ) {
        return null;
    }
    const [alloc, free, run, outputPtr, outputLen, errorPtr, errorLen] = functions as Array<(...args: number[]) => number>;
    return {
        memory,
        alloc: alloc!,
        free: free!,
        run: run!,
        outputPtr: outputPtr!,
        outputLen: outputLen!,
        errorPtr: errorPtr!,
        errorLen: errorLen!,
    };
}

/** Instantiates a compiled module as the tool, or null when it is not this tool's ABI. Constructor errors propagate. */
export function instantiateNativeWasmTool(
    module: WebAssembly.Module,
    descriptor: INativeWasmToolAbi,
    imports?: WebAssembly.Imports,
): INativeWasmTool | null {
    return readNativeWasmTool(new WebAssembly.Instance(module, imports).exports, descriptor);
}

/** Whether `memory` grew past `highWaterBytes`, so its owner should start a fresh instance. */
export function exceedsNativeWasmHighWater(memory: WebAssembly.Memory, highWaterBytes: number): boolean {
    return memory.buffer.byteLength > highWaterBytes;
}

function failure(code: INativeErrorEnvelope['code'], message: string): TNativeWasmCallResult {
    return {
        status: 'failed',
        error: {
            code,
            message,
        },
    };
}

function readError(tool: INativeWasmTool, label: string, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    // TextDecoder rejects a view of shared memory, which a threaded build runs on; decode a copy.
    const encoded =
        length === 0 ? null : new TextDecoder().decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, label).slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, {allowBareJsonString: true}) ?? {
            code: 'native-failure',
            message: encoded ?? `${label} failed with result code ${resultCode}`,
        }
    );
}

function readResult(tool: INativeWasmTool, {label, maxOutputBytes}: INativeWasmCallLimits, resultCode: number): TNativeWasmCallResult {
    if (resultCode !== 0) {
        return {
            status: 'failed',
            error: readError(tool, label, resultCode),
        };
    }
    const outputLength = tool.outputLen();
    if (outputLength === 0 || outputLength > maxOutputBytes) {
        return failure(outputLength > maxOutputBytes ? 'too-large' : 'invalid-request', `${label} returned an invalid output envelope`);
    }
    // A fresh, offset-zero ArrayBuffer copy, even when the module runs on shared memory.
    return {
        status: 'succeeded',
        output: getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, label).slice(),
    };
}

function invokeNativeWasmTool(
    tool: INativeWasmTool,
    descriptor: INativeWasmCallLimits,
    request: Uint8Array,
    options: ICallNativeWasmToolOptions | undefined,
    recovery?: INativeWasmCallRecovery,
): TNativeWasmCallResult {
    const {label} = descriptor;
    const byteLength = request.byteLength;
    const scrub = options?.scrubRange;
    const scrubRequest = () => {
        if (scrub && scrub.length > 0) {
            request.fill(0, scrub.offset, scrub.offset + scrub.length);
        }
    };
    if (byteLength === 0 || byteLength > descriptor.maxRequestBytes) {
        scrubRequest();
        return failure('too-large', `${label} request exceeds the admission ceiling`);
    }
    const pointer = tool.alloc(byteLength);
    if (pointer === 0) {
        scrubRequest();
        recovery?.onAllocationFailure();
        return failure('too-large', `${label} could not allocate request memory`);
    }
    let runReturned = false;
    let skipFree = false;
    let engineFault = false;
    try {
        getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`).set(request);
        const resultCode = tool.run(pointer, byteLength);
        runReturned = true;
        options?.afterRun?.();
        if (resultCode === NATIVE_WASM_ENGINE_FAULT) {
            engineFault = true;
            return failure('panic', `${label} stopped: one of its threads failed`);
        }
        return readResult(tool, descriptor, resultCode);
    } catch (error) {
        if (recovery === undefined) {
            skipFree = isWasmRuntimeError(error);
        } else if (!runReturned) {
            skipFree = true;
            recovery.onRunError(error);
        }
        throw error;
    } finally {
        scrubRequest();
        try {
            if (scrub && scrub.length > 0 && !engineFault) {
                getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`).fill(
                    0,
                    scrub.offset,
                    scrub.offset + scrub.length,
                );
            }
        } finally {
            if (!skipFree && !engineFault) {
                if (recovery === undefined) {
                    tool.free(pointer, byteLength);
                } else {
                    try {
                        tool.free(pointer, byteLength);
                    } catch {
                        recovery.onFreeError();
                    }
                }
            }
        }
    }
}

/**
 * Copies one request into the tool's live allocation, runs it and copies the
 * result out. Every pointer and length the module returns is checked against
 * its current linear memory before it is read. A trap propagates: the
 * instance's state is then unknown, and the caller must discard it. The
 * request is freed only after a run that returned normally; an engine fault
 * returns 'panic', and the caller must discard that instance too.
 */
export function callNativeWasmTool(
    tool: INativeWasmTool,
    descriptor: INativeWasmCallLimits,
    request: Uint8Array,
    options?: ICallNativeWasmToolOptions,
): TNativeWasmCallResult {
    return invokeNativeWasmTool(tool, descriptor, request, options);
}

/**
 * Runs one request on an instance the host owns outright. Failures before
 * `run` returns go to `recovery.onRunError` and the request is not freed; a
 * returned run always attempts to free, and a thrown free goes to
 * `recovery.onFreeError` without losing the call's outcome.
 */
export function callNativeWasmToolWithRecovery(
    tool: INativeWasmTool,
    descriptor: INativeWasmCallLimits,
    request: Uint8Array,
    recovery: INativeWasmCallRecovery,
): TNativeWasmCallResult {
    return invokeNativeWasmTool(tool, descriptor, request, undefined, recovery);
}
