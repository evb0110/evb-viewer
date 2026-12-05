// The file-backed image combiner (`evb-pdf-image-combine-host.wasm`) as a browser worker runs it: the engine
// reads each input Blob by bounded range through `FileReaderSync` and writes the PDF into an origin private file
// system file through its `FileSystemSyncAccessHandle`, so neither the inputs nor the output are ever held whole
// and neither is bounded by one wasm32 request. Desktop runs the same module over file descriptors
// (`packages/node-runtime/pdfImageCombineHostWasmRunner.ts`).
import {BrowserWasmIdentityError, type TObserveWasmIdentity} from '@app/platform/browser/wasmEngineIdentity';
import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {exifOrientationRotationDegrees, readBrowserJpegOrientationByRange} from '@app/platform/browser-api/browserRasterImageMetadata';
import {getBrowserFileExtension} from '@app/platform/browser-api/browserPlatformHelpers';
import {createNativeWasmToolLoader, type INativeWasmTool} from '@app/platform/browser/nativeWasmTool';
import {opfsFileHandle} from '@app/platform/browser/opfsFileHandle';
import {getErrorMessage} from '@app/utils/error';
import type {IBrowserPdfCombineFileInput, TBrowserPdfCombineImageFilesResult} from '@contracts/browserPdfCombineWorker';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import type {INativeErrorEnvelope} from '@contracts/nativeErrors';
import {
    PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
    PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS,
    PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL,
    PDF_IMAGE_COMBINE_HOST_STATUS,
} from '@contracts/pdfImageCombineHostAbi';
import {SerializableError} from '@contracts/serializableError';

export const PDF_IMAGE_COMBINE_HOST_WASM_PATH = browserWasmPath('evb-pdf-image-combine-host.wasm');

const {
    io: HOST_ERR_IO,
    tooLarge: HOST_ERR_TOO_LARGE,
    invalidRequest: HOST_ERR_INVALID_REQUEST,
    cancelled: HOST_ERR_CANCELLED,
} = PDF_IMAGE_COMBINE_HOST_STATUS;
const LIMITS = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS;
// The engine reads an input whole into its own memory; one read call copies at most this much through JavaScript.
const MAX_INPUT_READ_BYTES = 8 * 1024 * 1024;
const INPUT_READ_BLOCK_BYTES = 256 * 1024;
const INPUT_READ_CACHE_BLOCKS = 8;
const ZERO_FILL_CHUNK_BYTES = 1024 * 1024;
// The request is a JSON plan naming inputs by index, and the response a JSON receipt.
const MAX_REQUEST_BYTES = 16 * 1024 * 1024;
const MAX_RESPONSE_BYTES = 64 * 1024 * 1024;

/** The output file as the engine writes it: a `FileSystemSyncAccessHandle`. */
export interface IImageCombineHostSink {
    write(buffer: Uint8Array, options: {at: number}): number;
    truncate(size: number): void;
    getSize(): number;
}

/** What one engine call reads and writes. */
export interface IImageCombineHostSession {
    sources: readonly Blob[];
    reader: {readAsArrayBuffer(blob: Blob): ArrayBuffer};
    /** Absent for calls that write nothing, such as a range read. */
    sink?: IImageCombineHostSink;
    /** Inputs larger than this are refused at open; null leaves only the engine's own limits. */
    maxInputBytes?: number | null;
    onProgress?: (processed: number, total: number) => void;
    isCancelled?: () => boolean;
}

interface IInputReadBlock {
    blob: Blob;
    offset: number;
    bytes: Uint8Array;
}

interface IActiveCall {
    session: IImageCombineHostSession;
    handles: Map<number, Blob>;
    readCache: IInputReadBlock[];
    nextHandle: number;
    lastError: string;
    /** The output's first failure. Once set, every later write is refused, so nothing is written past a gap. */
    sinkError: unknown;
}

let active: IActiveCall | null = null;

function fail(call: IActiveCall, status: number, message: string) {
    call.lastError = message;
    return status;
}

function isCancelled(call: IActiveCall) {
    return call.session.isCancelled?.() === true;
}

function isValidRange(offset: number, length: number) {
    return (
        Number.isSafeInteger(offset) && Number.isSafeInteger(length) && offset >= 0 && length >= 0 && Number.isSafeInteger(offset + length)
    );
}

/** The store refused bytes: a full store (Chromium) or one that kept fewer of them (Firefox). */
function storageFullError(message: string) {
    return new DOMException(`The browser's storage is full: ${message}`, 'QuotaExceededError');
}

export function isStorageFullError(error: unknown) {
    return error instanceof DOMException && error.name === 'QuotaExceededError';
}

/**
 * The engine's `evb_host` imports over the call running now. Every failure answers a negative status with its
 * message kept for `evb_host_last_error`; none throws into the engine.
 */
export function createImageCombineHostImports(memory: () => WebAssembly.Memory): WebAssembly.Imports {
    const textEncoder = new TextEncoder();
    const sinkFailure = (call: IActiveCall, error: unknown, action: string) => {
        call.sinkError ??= error;
        return fail(call, HOST_ERR_IO, `${action} failed: ${getErrorMessage(error)}`);
    };
    const writeSink = (sink: IImageCombineHostSink, bytes: Uint8Array, at: number) => {
        const written = sink.write(bytes, {at});
        if (written !== bytes.byteLength) {
            throw storageFullError(`it stored ${written} of ${bytes.byteLength} bytes`);
        }
    };
    return {
        evb_host: {
            evb_host_input_open(sourceIndex: number): number {
                const call = active;
                if (!call) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                if (isCancelled(call)) {
                    return fail(call, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                const blob = call.session.sources[sourceIndex];
                if (blob === undefined) {
                    return fail(call, HOST_ERR_INVALID_REQUEST, `Out-of-range host source index: ${sourceIndex}`);
                }
                if (call.handles.size >= LIMITS.maxOpenInputs) {
                    return fail(call, HOST_ERR_TOO_LARGE, `Open inputs reached the ${LIMITS.maxOpenInputs}-input host ceiling`);
                }
                const maxInputBytes = call.session.maxInputBytes === undefined ? LIMITS.maxInputBytes : call.session.maxInputBytes;
                if (maxInputBytes !== null && blob.size > maxInputBytes) {
                    return fail(call, HOST_ERR_TOO_LARGE, `Input ${sourceIndex} is too large to combine safely: ${blob.size} bytes`);
                }
                const handle = call.nextHandle;
                call.nextHandle += 1;
                call.handles.set(handle, blob);
                return handle;
            },

            evb_host_input_len(handle: number): number {
                const blob = active?.handles.get(handle);
                return blob === undefined ? -1 : blob.size;
            },

            evb_host_input_read(handle: number, offset: number, pointer: number, length: number): number {
                const call = active;
                if (!call) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                if (isCancelled(call)) {
                    return fail(call, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                const blob = call.handles.get(handle);
                if (blob === undefined) {
                    return fail(call, HOST_ERR_INVALID_REQUEST, `Invalid host input handle: ${handle}`);
                }
                const requested = length >>> 0;
                if (!isValidRange(offset, requested)) {
                    return fail(call, HOST_ERR_INVALID_REQUEST, `Invalid host input read range: offset=${offset}, len=${requested}`);
                }
                // A short read is a read: the engine asks again for the rest.
                const count = Math.min(requested, Math.max(0, blob.size - offset), MAX_INPUT_READ_BYTES);
                if (count === 0) {
                    return 0;
                }
                try {
                    const destination = getCheckedWasmMemoryView(memory(), pointer, count, 'evb_host_input_read');
                    // Blobs are immutable snapshots. Reopening one within this call can reuse its blocks.
                    const cache = call.readCache;
                    for (let copied = 0; copied < count;) {
                        const at = offset + copied;
                        const withinBlock = at % INPUT_READ_BLOCK_BYTES;
                        const blockOffset = at - withinBlock;
                        const index = cache.findIndex((block) => block.blob === blob && block.offset === blockOffset);
                        let block: IInputReadBlock;
                        if (index >= 0) {
                            block = cache.splice(index, 1)[0]!;
                        } else {
                            if (cache.length === INPUT_READ_CACHE_BLOCKS) {
                                cache.pop();
                            }
                            const size = Math.min(INPUT_READ_BLOCK_BYTES, blob.size - blockOffset);
                            const bytes = call.session.reader.readAsArrayBuffer(blob.slice(blockOffset, blockOffset + size));
                            if (bytes.byteLength !== size) {
                                return fail(
                                    call,
                                    HOST_ERR_IO,
                                    `Input ${handle} ended at ${blockOffset + bytes.byteLength} bytes, not ${blob.size}`,
                                );
                            }
                            block = {blob, offset: blockOffset, bytes: new Uint8Array(bytes)};
                        }
                        cache.unshift(block);
                        const take = Math.min(count - copied, block.bytes.byteLength - withinBlock);
                        destination.set(block.bytes.subarray(withinBlock, withinBlock + take), copied);
                        copied += take;
                    }
                    return count;
                } catch (error) {
                    return fail(call, HOST_ERR_IO, `Reading input ${handle} failed: ${getErrorMessage(error)}`);
                }
            },

            evb_host_input_close(handle: number): number {
                active?.handles.delete(handle);
                return 0;
            },

            evb_host_sink_write(offset: number, pointer: number, length: number): number {
                const call = active;
                const sink = call?.session.sink;
                if (!call || !sink) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                if (isCancelled(call)) {
                    return fail(call, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                const count = length >>> 0;
                if (!isValidRange(offset, count)) {
                    return fail(call, HOST_ERR_TOO_LARGE, `Invalid host sink write range: offset=${offset}, len=${count}`);
                }
                if (call.sinkError !== null) {
                    return fail(call, HOST_ERR_IO, `Writing the combined PDF already failed: ${getErrorMessage(call.sinkError)}`);
                }
                if (count === 0) {
                    return 0;
                }
                try {
                    writeSink(sink, getCheckedWasmMemoryView(memory(), pointer, count, 'evb_host_sink_write'), offset);
                    return 0;
                } catch (error) {
                    return sinkFailure(call, error, 'Writing the combined PDF');
                }
            },

            evb_host_sink_zero_fill(offset: number, length: number): number {
                const call = active;
                const sink = call?.session.sink;
                if (!call || !sink) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                if (isCancelled(call)) {
                    return fail(call, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                if (!isValidRange(offset, length)) {
                    return fail(
                        call,
                        HOST_ERR_TOO_LARGE,
                        `Host sink zero fill exceeds the safe integer range: offset=${offset}, len=${length}`,
                    );
                }
                if (call.sinkError !== null) {
                    return fail(call, HOST_ERR_IO, `Writing the combined PDF already failed: ${getErrorMessage(call.sinkError)}`);
                }
                if (length === 0) {
                    return 0;
                }
                try {
                    const end = offset + length;
                    const size = sink.getSize();
                    // The store extends a file with zeros without writing them; zeros inside it are written.
                    if (end > size) {
                        sink.truncate(end);
                        if (sink.getSize() !== end) {
                            throw storageFullError(`the file grew to ${sink.getSize()} of ${end} bytes`);
                        }
                    }
                    const zeros = new Uint8Array(Math.min(ZERO_FILL_CHUNK_BYTES, Math.max(0, Math.min(size, end) - offset)));
                    for (let at = offset; at < Math.min(size, end); at += zeros.byteLength) {
                        writeSink(sink, zeros.subarray(0, Math.min(zeros.byteLength, Math.min(size, end) - at)), at);
                    }
                    return 0;
                } catch (error) {
                    return sinkFailure(call, error, 'Extending the combined PDF');
                }
            },

            evb_host_progress(processed: number, total: number): number {
                const call = active;
                if (!call) {
                    return HOST_ERR_INVALID_REQUEST;
                }
                if (isCancelled(call)) {
                    return fail(call, HOST_ERR_CANCELLED, 'PDF image combine was cancelled');
                }
                // The engine passes u32 counts, which arrive signed.
                const done = processed >>> 0;
                const of = total >>> 0;
                if (done !== PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL && of > 0) {
                    call.session.onProgress?.(Math.min(done, of), of);
                }
                return 0;
            },

            evb_host_last_error(pointer: number, maxLength: number): number {
                const call = active;
                const capacity = maxLength >>> 0;
                if (!call || capacity === 0 || call.lastError.length === 0) {
                    return 0;
                }
                const encoded = textEncoder.encode(call.lastError).subarray(0, capacity);
                getCheckedWasmMemoryView(memory(), pointer, encoded.byteLength, 'evb_host_last_error').set(encoded);
                return encoded.byteLength;
            },
        },
    };
}

const imageCombineHostWasm = createNativeWasmToolLoader({
    path: PDF_IMAGE_COMBINE_HOST_WASM_PATH,
    prefix: 'evb_pdf_image_combine',
    runExport: 'build_pdf_host',
    label: 'browser file-backed image combine',
    maxRequestBytes: MAX_REQUEST_BYTES,
    maxOutputBytes: MAX_RESPONSE_BYTES,
    imports: createImageCombineHostImports,
    abiVersion: {export: 'evb_pdf_image_combine_host_abi_version', version: PDF_IMAGE_COMBINE_HOST_ABI_VERSION},
    trapErrorCode: 'too-large',
});

let memoryObservation = imageCombineHostWasm.beginRequest();

export function readImageCombineHostMemorySample() {
    const sample = imageCombineHostWasm.readMemorySample(memoryObservation, 'image-combine');
    memoryObservation = imageCombineHostWasm.beginRequest();
    return sample;
}

export const loadImageCombineHostWasm = (observeIdentity?: TObserveWasmIdentity) => imageCombineHostWasm.load(undefined, observeIdentity);

export type TImageCombineHostCallResult =
    | {status: 'succeeded'; output: Uint8Array}
    | {status: 'failed'; error: INativeErrorEnvelope}
    /** The output refused bytes; what the engine reports after that is its consequence. */
    | {status: 'sink-failed'; error: unknown};

/** Runs one JSON request on `tool` over `session`. The call's input handles end with it. */
export function callImageCombineHost(
    tool: INativeWasmTool,
    request: unknown,
    session: IImageCombineHostSession,
): TImageCombineHostCallResult {
    if (active !== null) {
        throw new Error('The file-backed image combine engine is already running a call');
    }
    const call: IActiveCall = {
        session,
        handles: new Map(),
        readCache: [],
        nextHandle: 1,
        lastError: '',
        sinkError: null,
    };
    active = call;
    let result;
    try {
        result = imageCombineHostWasm.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), undefined, memoryObservation);
    } finally {
        active = null;
        call.handles.clear();
        call.readCache.length = 0;
    }
    if (call.sinkError !== null) {
        return {status: 'sink-failed', error: call.sinkError};
    }
    return result.status === 'succeeded' ? {status: 'succeeded', output: result.output} : result;
}

export interface IImageCombineHostPdfItem {
    fileName: string;
    rotationDegrees: number;
}

/**
 * A `build-pdf` request with desktop's file-backed admission: per-input and per-page limits, no page cap and no
 * output cap. `sparseFiller` is the engine's test hook that writes a zero gap after a page.
 */
export function buildImageCombineHostPdfRequest(
    items: readonly IImageCombineHostPdfItem[],
    options: {sparseFiller?: {afterPageSpecs: number; byteLength: number}} = {},
) {
    return {
        operation: {
            kind: 'build-pdf',
            maxPages: 0xffff_ffff,
            maxPixels: LIMITS.maxImagePixels,
            maxBilevelPixels: LIMITS.maxBilevelPixels,
            maxOutputBytes: Number.MAX_SAFE_INTEGER,
            allowLargeOutput: true,
            maxInputBytes: LIMITS.maxInputBytes,
            maxTiffFrames: LIMITS.maxTiffFrames,
            maxOpenInputFds: LIMITS.maxOpenInputs,
            maxInFlightBytes: LIMITS.maxInFlightBytes,
            maxExclusivePageBytes: LIMITS.maxExclusivePageBytes,
            ...(options.sparseFiller ? {sparseFiller: options.sparseFiller} : {}),
            mode: {
                kind: 'images',
                items: items.map((item, sourceIndex) => ({sourceIndex, fileName: item.fileName, rotationDegrees: item.rotationDegrees})),
            },
        },
    };
}

interface IHostBuildPdfResponse {
    pageCount: number;
    bytesWritten: number;
}

function parseBuildPdfResponse(output: Uint8Array): IHostBuildPdfResponse {
    const parsed: unknown = JSON.parse(new TextDecoder().decode(output));
    const pageCount = Reflect.get(Object(parsed), 'pageCount');
    const bytesWritten = Reflect.get(Object(parsed), 'bytesWritten');
    if (!Number.isSafeInteger(pageCount) || pageCount < 1 || !Number.isSafeInteger(bytesWritten) || bytesWritten < 1) {
        throw new SerializableError({code: 'invalid-request', message: 'The file-backed image combine returned an invalid receipt'});
    }
    return {pageCount, bytesWritten};
}

/** Each input's page transform: a JPEG's EXIF orientation, read by range as desktop reads it; others stay upright. */
function readRotations(inputs: readonly IBrowserPdfCombineFileInput[], reader: IImageCombineHostSession['reader']) {
    return inputs.map(({fileName, blob}) => {
        const extension = getBrowserFileExtension(fileName);
        if (extension !== '.jpg' && extension !== '.jpeg') {
            return 0;
        }
        const orientation = readBrowserJpegOrientationByRange(
            blob.size,
            (at, length) => new Uint8Array(reader.readAsArrayBuffer(blob.slice(at, at + length))),
        );
        return exifOrientationRotationDegrees(orientation);
    });
}

function unavailable(reason: string): TBrowserPdfCombineImageFilesResult {
    return {status: 'unavailable', reason};
}

export interface ICombineImageFilesOptions {
    observeIdentity?: TObserveWasmIdentity | undefined;
    onProgress?: (processed: number, total: number) => void;
    /** Test hook: see `buildImageCombineHostPdfRequest`. */
    sparseFiller?: {afterPageSpecs: number; byteLength: number};
}

/**
 * Combines `inputs` into a PDF written into the store file at `output`, which this call holds exclusively until it
 * returns. On failure the worker attempts to empty and close its output. The store reacquires the handle
 * before publishing or discarding the scratch file, including when the worker is terminated mid-call.
 * A browser that cannot run this answers `unavailable`.
 */
export async function combineImageFilesIntoStoreFile(
    inputs: readonly IBrowserPdfCombineFileInput[],
    output: string,
    options: ICombineImageFilesOptions = {},
): Promise<TBrowserPdfCombineImageFilesResult> {
    const {FileReaderSync: SyncReader} = globalThis as {FileReaderSync?: new () => IImageCombineHostSession['reader']};
    if (SyncReader === undefined) {
        return unavailable('This browser cannot read files synchronously in a worker');
    }
    if (typeof navigator === 'undefined' || typeof navigator.storage?.getDirectory !== 'function') {
        return unavailable('This browser has no origin private file system');
    }
    let tool: INativeWasmTool;
    try {
        tool = await loadImageCombineHostWasm(options.observeIdentity);
    } catch (error) {
        if (error instanceof BrowserWasmIdentityError) {
            throw error;
        }
        return unavailable(`The file-backed image combine engine could not be loaded: ${getErrorMessage(error)}`);
    }
    const fileHandle = await opfsFileHandle(output, true);
    if (typeof fileHandle.createSyncAccessHandle !== 'function') {
        return unavailable('This browser cannot write store files synchronously');
    }
    const reader = new SyncReader();
    const rotations = readRotations(inputs, reader);
    const handle = await fileHandle.createSyncAccessHandle();
    let written = false;
    try {
        handle.truncate(0);
        const request = buildImageCombineHostPdfRequest(
            inputs.map((input, index) => ({fileName: input.fileName, rotationDegrees: rotations[index]!})),
            options.sparseFiller ? {sparseFiller: options.sparseFiller} : {},
        );
        const called = callImageCombineHost(tool, request, {
            sources: inputs.map((input) => input.blob),
            reader,
            sink: handle,
            ...(options.onProgress ? {onProgress: options.onProgress} : {}),
        });
        if (called.status === 'sink-failed') {
            if (isStorageFullError(called.error)) {
                return {status: 'storage-full'};
            }
            throw new SerializableError({code: 'io', message: `Writing the combined PDF failed: ${getErrorMessage(called.error)}`});
        }
        if (called.status === 'failed') {
            throw new SerializableError(called.error);
        }
        const receipt = parseBuildPdfResponse(called.output);
        handle.flush();
        const outputLength = handle.getSize();
        if (outputLength !== receipt.bytesWritten) {
            throw new SerializableError({
                code: 'io',
                message: `The combined PDF holds ${outputLength} bytes, not the ${receipt.bytesWritten} the engine wrote`,
            });
        }
        written = true;
        return {
            status: 'written',
            outputLength,
            pageCount: receipt.pageCount,
            wasmMemoryBytes: tool.memory.buffer.byteLength,
        };
    } catch (error) {
        if (isStorageFullError(error)) {
            return {status: 'storage-full'};
        }
        throw error;
    } finally {
        if (!written) {
            try {
                handle.truncate(0);
                handle.flush();
            } catch {
                // The file is closed below either way; its owner discards an unfinished output.
            }
        }
        handle.close();
    }
}
