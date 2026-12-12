import {admitNativeWasmTool, type INativeWasmStandardExports, type INativeWasmToolAbi} from '@contracts/admitNativeWasmTool';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope} from '@contracts/nativeErrors';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';

/**
 * The bounded request ABI an EVB native WASM tool exports under its own
 * prefix: one live request allocation, one run export, and the last result
 * or error envelope. The Rust side is `evb_native_support::wasm_request_allocation`.
 */
export interface INativeWasmTool extends INativeWasmStandardExports {
    /** Releases the module's retained `LAST_OUTPUT` buffer immediately after copying output out. */
    clearOutput?: () => void;
    /** Ends what the instance runs besides itself, such as its threads. */
    dispose?: () => void;
    /** Why one of its threads died, after a run returned the engine fault. */
    readFault?: () => Promise<string | null>;
}

export type {INativeWasmToolAbi};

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

export type TNativeWasmRequestWriter = (target: Uint8Array) => void;

export interface INativeWasmRequestWriter {
    readonly byteLength: number;
    readonly writeInto: TNativeWasmRequestWriter;
}

export type TNativeWasmRequestInput = Uint8Array | INativeWasmRequestWriter;

export type TNativeWasmOutputConsumer<TOutput> = (view: Uint8Array) => TOutput;

export type TNativeWasmConsumedCallResult<TOutput> =
    | {
          status: 'succeeded';
          output: TOutput;
      }
    | {
          status: 'failed';
          error: INativeErrorEnvelope;
      };

export type TNativeWasmCallResult = TNativeWasmConsumedCallResult<Uint8Array<ArrayBuffer>>;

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
    const admitted = admitNativeWasmTool(exports, descriptor);
    if (!admitted.ok) {
        return null;
    }
    const clearOutputExport = exports[`${descriptor.prefix}_clear_output`];
    if (typeof clearOutputExport === 'function' && clearOutputExport.length === 0) {
        return {
            ...admitted.tool,
            clearOutput: clearOutputExport as () => void,
        };
    }
    return admitted.tool;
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

function failure(code: INativeErrorEnvelope['code'], message: string): {status: 'failed'; error: INativeErrorEnvelope} {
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

function readResult<TOutput>(
    tool: INativeWasmTool,
    {label, maxOutputBytes}: INativeWasmCallLimits,
    resultCode: number,
    consumeOutput: TNativeWasmOutputConsumer<TOutput>,
): TNativeWasmConsumedCallResult<TOutput> {
    if (resultCode !== 0) {
        return {
            status: 'failed',
            error: readError(tool, label, resultCode),
        };
    }
    const outputLength = tool.outputLen();
    // Stateful commands such as open and close acknowledge success with no payload.
    if (outputLength === 0 && maxOutputBytes === 0) {
        return {status: 'succeeded', output: consumeOutput(new Uint8Array(0))};
    }
    if (outputLength === 0 || outputLength > maxOutputBytes) {
        if (outputLength > 0) {
            tool.clearOutput?.();
        }
        return failure(outputLength > maxOutputBytes ? 'too-large' : 'invalid-request', `${label} returned an invalid output envelope`);
    }
    try {
        const view = getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, label);
        return {
            status: 'succeeded',
            output: consumeOutput(view),
        };
    } finally {
        tool.clearOutput?.();
    }
}

const copyOutputBytes: TNativeWasmOutputConsumer<Uint8Array<ArrayBuffer>> = (view) =>
    // A fresh, offset-zero ArrayBuffer copy, even when the module runs on shared memory.
    view.byteLength === 0 ? new Uint8Array(0) : view.slice();

interface INativeWasmRequestPayload {
    readonly byteLength: number;
    writeInto(target: Uint8Array): void;
    scrubSource?: (offset: number, length: number) => void;
}

function byteRequestPayload(request: Uint8Array): INativeWasmRequestPayload {
    return {
        byteLength: request.byteLength,
        writeInto(target) {
            target.set(request);
        },
        scrubSource(offset, length) {
            request.fill(0, offset, offset + length);
        },
    };
}

function invokeNativeWasmTool<TOutput>(
    tool: INativeWasmTool,
    descriptor: INativeWasmCallLimits,
    payload: INativeWasmRequestPayload,
    options: ICallNativeWasmToolOptions | undefined,
    consumeOutput: TNativeWasmOutputConsumer<TOutput>,
    recovery?: INativeWasmCallRecovery,
): TNativeWasmConsumedCallResult<TOutput> {
    const {label} = descriptor;
    const {byteLength} = payload;
    const scrub = options?.scrubRange;
    const scrubRequest = () => {
        if (scrub && scrub.length > 0) {
            payload.scrubSource?.(scrub.offset, scrub.length);
        }
    };
    if (!Number.isSafeInteger(byteLength) || byteLength <= 0 || byteLength > descriptor.maxRequestBytes) {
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
        payload.writeInto(getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${label} allocation`));
        const resultCode = tool.run(pointer, byteLength);
        runReturned = true;
        options?.afterRun?.();
        if (resultCode === NATIVE_WASM_ENGINE_FAULT) {
            engineFault = true;
            return failure('panic', `${label} stopped: one of its threads failed`);
        }
        return readResult(tool, descriptor, resultCode, consumeOutput);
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
    return invokeNativeWasmTool(tool, descriptor, byteRequestPayload(request), options, copyOutputBytes);
}

/**
 * Allocates `byteLength` bytes in the tool's linear memory, invokes `writeInto`
 * directly on the checked memory view, runs the tool and copies the result out.
 * Shares the exact same admission, trap, scrub, and free lifecycle as
 * `callNativeWasmTool` without allocating an intermediate JS request buffer.
 */
export function callNativeWasmToolWithWriter(
    tool: INativeWasmTool,
    descriptor: INativeWasmCallLimits,
    byteLength: number,
    writeInto: TNativeWasmRequestWriter,
    options?: ICallNativeWasmToolOptions,
): TNativeWasmCallResult {
    return invokeNativeWasmTool(tool, descriptor, {byteLength, writeInto}, options, copyOutputBytes);
}

/**
 * Like `callNativeWasmToolWithWriter`, but passes the checked WASM linear memory
 * output view directly to `consumeOutput` before clearing `LAST_OUTPUT` and
 * freeing the request, eliminating intermediate full-buffer copies.
 */
export function callNativeWasmToolWithWriterAndConsumer<TOutput>(
    tool: INativeWasmTool,
    descriptor: INativeWasmCallLimits,
    byteLength: number,
    writeInto: TNativeWasmRequestWriter,
    consumeOutput: TNativeWasmOutputConsumer<TOutput>,
    options?: ICallNativeWasmToolOptions,
): TNativeWasmConsumedCallResult<TOutput> {
    return invokeNativeWasmTool(tool, descriptor, {byteLength, writeInto}, options, consumeOutput);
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
    return invokeNativeWasmTool(tool, descriptor, byteRequestPayload(request), undefined, copyOutputBytes, recovery);
}
