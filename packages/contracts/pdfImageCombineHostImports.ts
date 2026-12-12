import { getCheckedWasmMemoryView } from '@contracts/getCheckedWasmMemoryView';
import { getErrorMessage } from '@contracts/getErrorMessage';
import type { PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES } from '@contracts/pdfImageCombineHostAbi';
import { PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL, PDF_IMAGE_COMBINE_HOST_STATUS } from '@contracts/pdfImageCombineHostAbi';

/**
 * The `evb_host` imports of `evb-pdf-image-combine-host.wasm`, which desktop runs over file descriptors and the
 * browser over Blobs and a store file. The binder owns one engine call at a time: its input handles, its last
 * error and its output's first failure. Every failure answers a negative status with its message kept for
 * `evb_host_last_error`; none throws into the engine.
 *
 * Offsets arrive as f64 and must be safe integers, so files past 4 GiB need no `memory64`. Guest spans are
 * checked against linear memory before any copy, and nothing needs shared memory.
 */

type TImageCombineHostStatus = keyof typeof PDF_IMAGE_COMBINE_HOST_STATUS;

/** A refusal the host answers with `status` instead of the I/O status a thrown error gets. */
export class ImageCombineHostRefusal extends Error {
    readonly status: TImageCombineHostStatus;

    constructor(status: TImageCombineHostStatus, message: string) {
        super(message);
        this.name = 'ImageCombineHostRefusal';
        this.status = status;
    }
}

/** One opened input. A short read is a read: the engine asks again for the rest. */
export interface IImageCombineHostInput {
    readonly byteLength: number;
    /** Copies the input from `offset` into `into`, answering how many bytes it copied. */
    read(into: Uint8Array, offset: number): number;
    close(): void;
}

export interface IImageCombineHostInputs {
    /** Source indices the request may name. */
    count: number;
    /** Inputs open at once. */
    maxOpen: number;
    /** Throws `ImageCombineHostRefusal` to answer a status other than I/O. */
    open(sourceIndex: number): IImageCombineHostInput;
}

/** The output file. Each method throws when the file refuses bytes. */
export interface IImageCombineHostSink {
    write(bytes: Uint8Array, offset: number): void;
    zeroFill(offset: number, length: number): void;
}

/** What one engine call reads and writes. A call without `inputs` refuses every open, and one without `sink` every write. */
export interface IImageCombineHostCall {
    inputs?: IImageCombineHostInputs | undefined;
    sink?: IImageCombineHostSink | undefined;
    isCancelled?: (() => boolean) | undefined;
    onProgress?: ((processed: number, total: number) => void) | undefined;
    /** Runs on each import that may follow engine allocation, so the host can sample linear memory. */
    observe?: (() => void) | undefined;
}

/** Exactly the imports the host ABI names, so a missing or extra import fails to compile. */
export interface IImageCombineHostImports extends WebAssembly.Imports {
    evb_host: Record<(typeof PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES)[number], (...args: number[]) => number>;
}

export interface IImageCombineHostRun<T> {
    value: T;
    /** The output's first failure. What the engine reports after it is its consequence. */
    sinkFailure: { error: unknown } | null;
}

export interface IImageCombineHostBinder {
    readonly imports: IImageCombineHostImports;
    /** Runs `engineCall` with `call` as the engine's host over `memory`. The call's inputs close when it returns. */
    run<T>(memory: WebAssembly.Memory, call: IImageCombineHostCall, engineCall: () => T): IImageCombineHostRun<T>;
}

interface IActiveCall {
    memory: WebAssembly.Memory;
    call: IImageCombineHostCall;
    handles: Map<number, IImageCombineHostInput>;
    nextHandle: number;
    lastError: string;
    sinkFailure: { error: unknown } | null;
}

const { io, tooLarge, invalidRequest, cancelled } = PDF_IMAGE_COMBINE_HOST_STATUS;
const CANCELLED_MESSAGE = 'PDF image combine was cancelled';

function isValidRange(offset: number, length: number) {
    return (
        Number.isSafeInteger(offset) && Number.isSafeInteger(length) && offset >= 0 && length >= 0 && Number.isSafeInteger(offset + length)
    );
}

function closeQuietly(input: IImageCombineHostInput) {
    try {
        input.close();
    } catch {
        // The call is over; its owner reports the engine's result.
    }
}

export function createImageCombineHostBinder(): IImageCombineHostBinder {
    const textEncoder = new TextEncoder();
    let active: IActiveCall | null = null;

    const fail = (state: IActiveCall, status: number, message: string) => {
        state.lastError = message;
        return status;
    };
    /** The active call after the checks every import that touches I/O runs, or the status to answer. */
    const enter = (): IActiveCall | number => {
        const state = active;
        if (!state) {
            return invalidRequest;
        }
        state.call.observe?.();
        return state.call.isCancelled?.() === true ? fail(state, cancelled, CANCELLED_MESSAGE) : state;
    };
    /** Writes to the output once its range is checked; the first failure refuses every later write. */
    const toSink = (
        offset: number,
        length: number,
        description: string,
        action: (sink: IImageCombineHostSink, memory: WebAssembly.Memory) => void,
    ) => {
        const state = enter();
        if (typeof state === 'number') {
            return state;
        }
        const { sink } = state.call;
        if (!sink) {
            return fail(state, invalidRequest, 'This engine call writes no output');
        }
        if (!isValidRange(offset, length)) {
            return fail(state, tooLarge, `Invalid host ${description} range: offset=${offset}, len=${length}`);
        }
        if (state.sinkFailure) {
            return fail(state, io, `Writing the output already failed: ${getErrorMessage(state.sinkFailure.error)}`);
        }
        if (length === 0) {
            return 0;
        }
        try {
            action(sink, state.memory);
            return 0;
        } catch (error) {
            state.sinkFailure = { error };
            return fail(state, io, getErrorMessage(error));
        }
    };

    const imports: IImageCombineHostImports = {
        evb_host: {
            evb_host_input_open(sourceIndex) {
                const state = enter();
                if (typeof state === 'number') {
                    return state;
                }
                const { inputs } = state.call;
                if (!inputs) {
                    return fail(state, invalidRequest, 'This engine call reads no inputs');
                }
                if (!Number.isInteger(sourceIndex) || sourceIndex < 0 || sourceIndex >= inputs.count) {
                    return fail(state, invalidRequest, `Out-of-range host source index: ${sourceIndex}`);
                }
                if (state.handles.size >= inputs.maxOpen) {
                    return fail(state, tooLarge, `Open inputs reached the ${inputs.maxOpen}-input host ceiling`);
                }
                try {
                    const handle = state.nextHandle;
                    state.handles.set(handle, inputs.open(sourceIndex));
                    state.nextHandle += 1;
                    return handle;
                } catch (error) {
                    return error instanceof ImageCombineHostRefusal
                        ? fail(state, PDF_IMAGE_COMBINE_HOST_STATUS[error.status], error.message)
                        : fail(state, io, getErrorMessage(error));
                }
            },

            evb_host_input_len(handle) {
                const state = active;
                const input = state?.handles.get(handle);
                if (state && !input) {
                    state.lastError = `Invalid host input handle: ${handle}`;
                }
                return input?.byteLength ?? -1;
            },

            evb_host_input_read(handle, offset, pointer, length) {
                const state = enter();
                if (typeof state === 'number') {
                    return state;
                }
                const input = state.handles.get(handle);
                if (!input) {
                    return fail(state, invalidRequest, `Invalid host input handle: ${handle}`);
                }
                // `usize` arrives signed.
                const requested = length >>> 0;
                if (!isValidRange(offset, requested)) {
                    return fail(state, invalidRequest, `Invalid host input read range: offset=${offset}, len=${requested}`);
                }
                if (requested === 0) {
                    return 0;
                }
                try {
                    return input.read(getCheckedWasmMemoryView(state.memory, pointer, requested, 'evb_host_input_read'), offset);
                } catch (error) {
                    return fail(state, io, getErrorMessage(error));
                }
            },

            evb_host_input_close(handle) {
                const state = active;
                if (!state) {
                    return invalidRequest;
                }
                const input = state.handles.get(handle);
                if (!input) {
                    return 0;
                }
                state.handles.delete(handle);
                try {
                    input.close();
                    return 0;
                } catch (error) {
                    return fail(state, io, getErrorMessage(error));
                }
            },

            evb_host_sink_write(offset, pointer, length) {
                const count = length >>> 0;
                return toSink(offset, count, 'sink write', (sink, memory) =>
                    sink.write(getCheckedWasmMemoryView(memory, pointer, count, 'evb_host_sink_write'), offset),
                );
            },

            evb_host_sink_zero_fill(offset, length) {
                return toSink(offset, length, 'sink zero fill', (sink) => sink.zeroFill(offset, length));
            },

            evb_host_progress(processed, total) {
                const state = enter();
                if (typeof state === 'number') {
                    return state;
                }
                // The engine passes u32 counts, which arrive signed.
                const done = processed >>> 0;
                const of = total >>> 0;
                if (done !== PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL && of > 0) {
                    state.call.onProgress?.(Math.min(done, of), of);
                }
                // A progress handler may wait, as a debug delay does.
                return state.call.isCancelled?.() === true ? fail(state, cancelled, CANCELLED_MESSAGE) : 0;
            },

            evb_host_last_error(pointer, maxLength) {
                const state = active;
                const capacity = maxLength >>> 0;
                if (!state || capacity === 0 || state.lastError.length === 0) {
                    return 0;
                }
                const encoded = textEncoder.encode(state.lastError).subarray(0, capacity);
                getCheckedWasmMemoryView(state.memory, pointer, encoded.byteLength, 'evb_host_last_error').set(encoded);
                return encoded.byteLength;
            },
        },
    };

    return {
        imports,
        run(memory, call, engineCall) {
            if (active !== null) {
                throw new Error('The file-backed image combine engine is already running a call');
            }
            const state: IActiveCall = { memory, call, handles: new Map(), nextHandle: 1, lastError: '', sinkFailure: null };
            active = state;
            try {
                return { value: engineCall(), sinkFailure: state.sinkFailure };
            } finally {
                active = null;
                for (const input of state.handles.values()) {
                    closeQuietly(input);
                }
                state.handles.clear();
            }
        },
    };
}
