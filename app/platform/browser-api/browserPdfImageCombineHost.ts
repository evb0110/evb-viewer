// The image combiner (`evb-pdf-image-combine-host.wasm`) as a browser worker runs it. Its file-backed entry
// reads each input Blob by bounded range through `FileReaderSync` and writes the PDF into an origin private file
// system file through its `FileSystemSyncAccessHandle`, so neither the inputs nor the output are ever held whole
// and neither is bounded by one wasm32 request. Its in-memory entry builds a PDF from one request that carries
// the inputs, for small jobs and browsers without that store. Desktop runs the same module over file descriptors
// (`packages/node-runtime/pdfImageCombineHostWasmRunner.ts`).
import { BrowserWasmIdentityError, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { PDF_IMAGE_COMBINE_HOST_WASM_PATH } from '@app/platform/browser/browserToolWasmPaths';
import { exifOrientationRotationDegrees, readRasterImageMetadataByRange } from '@pdf-core/rasterImageMetadata';
import { getBrowserFileExtension } from '@app/platform/browser-api/browserPlatformHelpers';
import { createNativeWasmToolLoader, type INativeWasmTool } from '@app/platform/browser/nativeWasmTool';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { getErrorMessage } from '@app/utils/error';
import {
    BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES,
    type IBrowserPdfCombineFileInput,
    type TBrowserPdfCombineImageFilesResult,
} from '@contracts/browserPdfCombineWorker';
import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import {
    parseHostBuildPdfResponseJson,
    PDF_IMAGE_COMBINE_HOST_ABI_VERSION,
    PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS,
} from '@contracts/pdfImageCombineHostAbi';
import {
    createImageCombineHostBinder,
    ImageCombineHostRefusal,
    type IImageCombineHostInputs,
    type IImageCombineHostSink,
} from '@contracts/pdfImageCombineHostImports';
import type { HostCombineRequest } from '@contracts/pdfImageCombineHostWire.generated';
import { SerializableError } from '@contracts/serializableError';

export { PDF_IMAGE_COMBINE_HOST_WASM_PATH };

const LIMITS = PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS;
// The engine reads an input whole into its own memory; one read call copies at most this much through JavaScript.
const MAX_INPUT_READ_BYTES = 8 * 1024 * 1024;
const INPUT_READ_BLOCK_BYTES = 256 * 1024;
const INPUT_READ_CACHE_BLOCKS = 8;
const ZERO_FILL_CHUNK_BYTES = 1024 * 1024;
// The request is a JSON plan naming inputs by index, and the response a JSON receipt.
const MAX_REQUEST_BYTES = 16 * 1024 * 1024;
const MAX_RESPONSE_BYTES = 64 * 1024 * 1024;
const IN_MEMORY_ENTRY = 'in-memory';

/** The output file as the engine writes it: a `FileSystemSyncAccessHandle`. */
export interface IImageCombineHostStoreSink {
    write(buffer: Uint8Array, options: { at: number }): number;
    truncate(size: number): void;
    getSize(): number;
}

/** What one engine call reads and writes. */
export interface IImageCombineHostSession {
    sources: readonly Blob[];
    reader: { readAsArrayBuffer(blob: Blob): ArrayBuffer };
    /** Absent for calls that write nothing, such as a range read. */
    sink?: IImageCombineHostStoreSink;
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

/** The store refused bytes: a full store (Chromium) or one that kept fewer of them (Firefox). */
function storageFullError(message: string) {
    return new DOMException(`The browser's storage is full: ${message}`, 'QuotaExceededError');
}

export function isStorageFullError(error: unknown) {
    return error instanceof DOMException && error.name === 'QuotaExceededError';
}

/** Each Blob read through bounded blocks. Blobs are immutable snapshots, so reopening one within a call reuses its blocks. */
function blobHostInputs(session: IImageCombineHostSession): IImageCombineHostInputs {
    const cache: IInputReadBlock[] = [];
    const maxInputBytes = session.maxInputBytes === undefined ? LIMITS.maxInputBytes : session.maxInputBytes;
    return {
        count: session.sources.length,
        maxOpen: LIMITS.maxOpenInputs,
        open(sourceIndex) {
            const blob = session.sources[sourceIndex]!;
            if (maxInputBytes !== null && blob.size > maxInputBytes) {
                throw new ImageCombineHostRefusal('tooLarge', `Input ${sourceIndex} is too large to combine safely: ${blob.size} bytes`);
            }
            const readBlock = (blockOffset: number) => {
                const index = cache.findIndex((block) => block.blob === blob && block.offset === blockOffset);
                if (index >= 0) {
                    return cache.splice(index, 1)[0]!;
                }
                if (cache.length === INPUT_READ_CACHE_BLOCKS) {
                    cache.pop();
                }
                const size = Math.min(INPUT_READ_BLOCK_BYTES, blob.size - blockOffset);
                const bytes = session.reader.readAsArrayBuffer(blob.slice(blockOffset, blockOffset + size));
                if (bytes.byteLength !== size) {
                    throw new Error(`Input ${sourceIndex} ended at ${blockOffset + bytes.byteLength} bytes, not ${blob.size}`);
                }
                return { blob, offset: blockOffset, bytes: new Uint8Array(bytes) };
            };
            return {
                byteLength: blob.size,
                read(into, offset) {
                    // The engine reads an input whole into its own memory; one read copies at most a bounded span.
                    const count = Math.min(into.byteLength, Math.max(0, blob.size - offset), MAX_INPUT_READ_BYTES);
                    for (let copied = 0; copied < count;) {
                        const at = offset + copied;
                        const withinBlock = at % INPUT_READ_BLOCK_BYTES;
                        const block = readBlock(at - withinBlock);
                        cache.unshift(block);
                        const take = Math.min(count - copied, block.bytes.byteLength - withinBlock);
                        into.set(block.bytes.subarray(withinBlock, withinBlock + take), copied);
                        copied += take;
                    }
                    return count;
                },
                close() {},
            };
        },
    };
}

/** The store file as the engine writes it: every byte stored, and a gap past its end a truncation. */
function storeHostSink(sink: IImageCombineHostStoreSink): IImageCombineHostSink {
    const write = (bytes: Uint8Array, at: number) => {
        const written = sink.write(bytes, { at });
        if (written !== bytes.byteLength) {
            throw storageFullError(`it stored ${written} of ${bytes.byteLength} bytes`);
        }
    };
    return {
        write,
        zeroFill(offset, length) {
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
                write(zeros.subarray(0, Math.min(zeros.byteLength, Math.min(size, end) - at)), at);
            }
        },
    };
}

const host = createImageCombineHostBinder();

/** The engine's `evb_host` imports, bound to whichever call `callImageCombineHost` runs. */
export const imageCombineHostImports = host.imports;

const imageCombineHostWasm = createNativeWasmToolLoader({
    path: PDF_IMAGE_COMBINE_HOST_WASM_PATH,
    prefix: 'evb_pdf_image_combine',
    runExport: 'build_pdf_host',
    label: 'browser file-backed image combine',
    maxRequestBytes: MAX_REQUEST_BYTES,
    maxOutputBytes: MAX_RESPONSE_BYTES,
    imports: () => host.imports,
    abiVersion: { export: 'evb_pdf_image_combine_host_abi_version', version: PDF_IMAGE_COMBINE_HOST_ABI_VERSION },
    trapErrorCode: 'too-large',
    entries: {
        [IN_MEMORY_ENTRY]: {
            runExport: 'build_pdf',
            label: 'browser image combine',
            maxRequestBytes: BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES,
            maxOutputBytes: 0xffff_ffff,
        },
    },
});

let memoryObservation = imageCombineHostWasm.beginRequest();

export function readImageCombineHostMemorySample() {
    const sample = imageCombineHostWasm.readMemorySample(memoryObservation, 'image-combine');
    memoryObservation = imageCombineHostWasm.beginRequest();
    return sample;
}

export const loadImageCombineHostWasm = (observeIdentity?: TObserveWasmIdentity) => imageCombineHostWasm.load(undefined, observeIdentity);

/**
 * Runs one in-memory `build_pdf` request (the `EPIC` frame `tryCombineImageInputsWithWasm` writes) on `tool`. The
 * request carries the inputs and the result the PDF, so no host call is bound: the in-memory engine calls no
 * `evb_host` import, and each would answer `invalid-request`.
 */
export function callImageCombineInMemory(tool: INativeWasmTool, request: Uint8Array) {
    return imageCombineHostWasm.callLoaded(tool, request, { entry: IN_MEMORY_ENTRY }, memoryObservation);
}

export type TImageCombineHostCallResult =
    | { status: 'succeeded'; output: Uint8Array }
    | { status: 'failed'; error: INativeErrorEnvelope }
    /** The output refused bytes; what the engine reports after that is its consequence. */
    | { status: 'sink-failed'; error: unknown };

/** Runs one JSON request on `tool` over `session`. The call's input handles end with it. */
export function callImageCombineHost(
    tool: INativeWasmTool,
    request: HostCombineRequest,
    session: IImageCombineHostSession,
): TImageCombineHostCallResult {
    const { value: result, sinkFailure } = host.run(
        tool.memory,
        {
            inputs: blobHostInputs(session),
            sink: session.sink && storeHostSink(session.sink),
            isCancelled: session.isCancelled,
            onProgress: session.onProgress,
        },
        () => imageCombineHostWasm.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), undefined, memoryObservation),
    );
    if (sinkFailure) {
        return { status: 'sink-failed', error: sinkFailure.error };
    }
    return result.status === 'succeeded' ? { status: 'succeeded', output: result.output } : result;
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
    options: { sparseFiller?: { afterPageSpecs: number; byteLength: number }; imagePageWidthPoints?: number } = {},
): HostCombineRequest {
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
            ...(options.imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints: options.imagePageWidthPoints }),
            ...(options.sparseFiller ? { sparseFiller: options.sparseFiller } : {}),
            mode: {
                kind: 'images',
                items: items.map((item, sourceIndex) => ({ sourceIndex, fileName: item.fileName, rotationDegrees: item.rotationDegrees })),
            },
        },
    };
}

function parseBuildPdfResponse(output: Uint8Array) {
    let receipt;
    try {
        receipt = parseHostBuildPdfResponseJson(new TextDecoder().decode(output));
    } catch {
        receipt = null;
    }
    if (!receipt || receipt.pageCount < 1 || receipt.bytesWritten < 1) {
        throw new SerializableError({ code: 'invalid-request', message: 'The file-backed image combine returned an invalid receipt' });
    }
    return receipt;
}

/** Each input's page transform: a JPEG's EXIF orientation, read by range as desktop reads it; others stay upright. */
function readRotations(inputs: readonly IBrowserPdfCombineFileInput[], reader: IImageCombineHostSession['reader']) {
    return inputs.map(({ fileName, blob }) => {
        const extension = getBrowserFileExtension(fileName);
        if (extension !== '.jpg' && extension !== '.jpeg') {
            return 0;
        }
        const metadata = readRasterImageMetadataByRange(
            blob.size,
            (at, length) => new Uint8Array(reader.readAsArrayBuffer(blob.slice(at, at + length))),
        );
        return exifOrientationRotationDegrees(metadata?.orientation ?? 1);
    });
}

function unavailable(reason: string): TBrowserPdfCombineImageFilesResult {
    return { status: 'unavailable', reason };
}

export interface ICombineImageFilesOptions {
    observeIdentity?: TObserveWasmIdentity | undefined;
    onProgress?: (processed: number, total: number) => void;
    imagePageWidthPoints?: number;
    /** Test hook: see `buildImageCombineHostPdfRequest`. */
    sparseFiller?: { afterPageSpecs: number; byteLength: number };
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
    const { FileReaderSync: SyncReader } = globalThis as { FileReaderSync?: new () => IImageCombineHostSession['reader'] };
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
            inputs.map((input, index) => ({ fileName: input.fileName, rotationDegrees: rotations[index]! })),
            {
                ...(options.sparseFiller ? { sparseFiller: options.sparseFiller } : {}),
                ...(options.imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints: options.imagePageWidthPoints }),
            },
        );
        const called = callImageCombineHost(tool, request, {
            sources: inputs.map((input) => input.blob),
            reader,
            sink: handle,
            ...(options.onProgress ? { onProgress: options.onProgress } : {}),
        });
        if (called.status === 'sink-failed') {
            if (isStorageFullError(called.error)) {
                return { status: 'storage-full' };
            }
            throw new SerializableError({ code: 'io', message: `Writing the combined PDF failed: ${getErrorMessage(called.error)}` });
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
            return { status: 'storage-full' };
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
