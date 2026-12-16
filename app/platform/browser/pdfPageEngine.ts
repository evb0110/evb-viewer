// The page engine as a host runs it: one WebAssembly instance per thread, and the files it lends the engine
// through its host imports. The storage worker runs it on the store files it holds; browser-api runs it for
// page-structure edits and reads, and adds the requests that carry their document in a buffer.
import { BrowserWasmIdentityError, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { getErrorMessage } from '@app/utils/error';
import { BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    MAX_U32,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    U32_BYTES,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
    type IBrowserPageOpsWorkerResultMap,
    type IOcrTextLayerInstructions,
} from '@contracts/browserPageOpsWorker';
import { PDF_PRINT_LAYOUT_REPORT_SCHEMA } from '@contracts/documentsPlatformFeatureSchemas';
import { SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA } from '@contracts/browserPageOpsWriters';
import {
    createNativeWasmToolLoader,
    type ICallNativeWasmToolOptions,
    type INativeWasmRequestObserver,
    type INativeWasmTool,
} from '@app/platform/browser/nativeWasmTool';
import { fillCheckedWasmCryptoRandom } from '@contracts/getCheckedWasmMemoryView';
import type { TNativeErrorCode } from '@contracts/nativeErrors';
import { splitPdfNativeMutationSetIntoBoundedChunks } from '@pdf-core/nativePdfMutationPolicy';
import type { IPdfNativeMutationSet } from '@contracts/electronApiDocuments';
import type { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';
import * as v from 'valibot';

export type IPdfPageOpsWasmExports = INativeWasmTool;

const wasmIdentityBindingsSchema = v.array(
    v.object({
        annotationId: v.string(),
        pdfRef: v.string(),
    }),
);
export const PDF_PAGE_OPS_WASM_PATH = browserWasmPath('evb-pdf-page-ops.wasm');

export function createWasmFailure(code: TNativeErrorCode, message: string): IBrowserPageOpsWasmFailure {
    return {
        status: 'failed',
        error: {
            code,
            message,
        },
    };
}

/** Stream data the engine leaves to the host: `length` bytes of source `source` at `from`, to the sink at `at`. */
export interface IPageStructureCopy {
    source: number;
    from: number;
    length: number;
    at: number;
}

/** The files of the page-structure edit running now, which the engine reaches through its host imports. */
export interface IPageStructureFiles {
    /** `read` fills `into` from `at` or throws. */
    sources: readonly { size: number; read(into: Uint8Array, at: number): void }[];
    /** The output file; `write` stores all of `bytes` or throws. */
    sink: { write(bytes: Uint8Array, at: number): void; read(into: Uint8Array, at: number): void };
    /** Makes the copies the engine asked for, between its write and its verification. */
    copy(copies: readonly IPageStructureCopy[]): Promise<void>;
}

let openFiles: { files: IPageStructureFiles; copies: IPageStructureCopy[]; error: unknown } | null = null;

/** The current request's engine observer. A page-ops worker runs one request at a time; elsewhere it stays unset. */
let requestObserver: INativeWasmRequestObserver | undefined;
const requestTelemetry = () => requestObserver?.telemetry ?? null;

/** The engine's `evb_host` imports over `openFiles`. A host failure answers -1 and is kept for the caller. */
export function createPageOpsHostImports(memory: () => WebAssembly.Memory) {
    const view = (p: number, len: number) => new Uint8Array(memory().buffer, p >>> 0, len >>> 0);
    const call = (run: (open: NonNullable<typeof openFiles>) => void) => {
        const open = openFiles;
        if (!open) {
            return -1;
        }
        try {
            run(open);
            return 0;
        } catch (error) {
            open.error ??= error;
            return -1;
        }
    };
    /** Logical reads count once per admitted import; a range read only counts its bytes when it delivered them. */
    const readRange = (source: number, at: number, len: number, run: (open: NonNullable<typeof openFiles>) => void) => {
        const result = call(run);
        if (result === 0) {
            requestTelemetry()?.hostReadRange(source, at, len >>> 0);
        } else {
            requestTelemetry()?.hostRead(0);
        }
        return result;
    };
    const write = (len: number, run: (open: NonNullable<typeof openFiles>) => void) => {
        const result = call(run);
        requestTelemetry()?.hostWrite(result === 0 ? len >>> 0 : 0);
        return result;
    };
    return {
        evb_host: {
            evb_host_source_len: (s: number) => openFiles?.files.sources[s]?.size ?? -1,
            evb_host_source_read: (s: number, at: number, p: number, len: number) =>
                readRange(s, at, len, ({ files }) => files.sources[s]!.read(view(p, len), at)),
            // The copy runs later through `files.copy`; it is one logical read and write of its length.
            evb_host_source_copy: (source: number, from: number, length: number, at: number) => {
                const result = call(({ copies }) => copies.push({ source, from, length, at }));
                const copied = result === 0 && length > 0 ? length : 0;
                requestTelemetry()?.hostRead(copied);
                requestTelemetry()?.hostWrite(copied);
                return result;
            },
            evb_host_sink_write: (at: number, p: number, len: number) => write(len, ({ files }) => files.sink.write(view(p, len), at)),
            // The sink is its own descriptor, distinct from every source index.
            evb_host_sink_read: (at: number, p: number, len: number) =>
                readRange(-1, at, len, ({ files }) => files.sink.read(view(p, len), at)),
            evb_host_random_fill: (p: number, len: number) => fillCheckedWasmCryptoRandom(memory, p, len),
        },
    };
}

// Release oversized slice builders before opening the rendering instance.
// Small tools stay warm for subsequent page metadata and text queries.
export const PAGE_OPS_SLICE_RETAIN_BYTES = 48 * 1024 * 1024;

const pageOpsWasm = createNativeWasmToolLoader({
    path: PDF_PAGE_OPS_WASM_PATH,
    prefix: 'evb_pdf_page_ops',
    runExport: 'run',
    label: 'browser page tool',
    maxRequestBytes: BROWSER_PAGE_OPS_MAX_REQUEST_BYTES,
    maxOutputBytes: BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES,
    imports: createPageOpsHostImports,
    trapErrorCode: 'too-large',
});

/**
 * Lets the next request load a fresh engine: a trap leaves `tool` unusable. An engine that already stopped
 * being this thread's, such as one a request held past its retirement, leaves its replacement alone.
 */
export const discardPdfPageOpsWasm = pageOpsWasm.discard;
export const loadPdfPageOpsWasm = (observeIdentity?: TObserveWasmIdentity) => pageOpsWasm.load(requestObserver, observeIdentity);
export const callPdfPageOpsWasm = (tool: INativeWasmTool, request: Uint8Array, options?: ICallNativeWasmToolOptions) =>
    pageOpsWasm.callLoaded(tool, request, options, requestObserver);

/** Routes the engine's compile, trap and host I/O into `telemetry` until `endPdfPageOpsRequestTelemetry`. */
export function beginPdfPageOpsRequestTelemetry(telemetry: WasmJobCollector) {
    requestObserver = pageOpsWasm.beginRequest(telemetry);
}

export function endPdfPageOpsRequestTelemetry() {
    requestObserver = undefined;
}

/** Physical I/O under the engine's host files (Blob slices, store access handles) for the current request. */
export function countPdfPageOpsPhysicalRead(bytes: number) {
    requestTelemetry()?.physicalRead(bytes);
}

export function countPdfPageOpsPhysicalWrite(bytes: number) {
    requestTelemetry()?.physicalWrite(bytes);
}

export function createWasmLoadFailure(error: unknown) {
    if (error instanceof BrowserWasmIdentityError) {
        throw error;
    }
    return createWasmFailure(
        error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
        `The browser page tool could not be loaded: ${getErrorMessage(error)}`,
    );
}

export function writeMagic(request: Uint8Array, offset: number) {
    request.set(new TextEncoder().encode(REQUEST_MAGIC), offset);
}

export function toWasmU32(value: number) {
    if (!Number.isInteger(value) || value < 0 || value > MAX_U32) {
        throw new Error('Invalid page-op WASM integer field');
    }

    return value;
}

export function writeU32(view: DataView, offset: number, value: number) {
    view.setUint32(offset, value, true);
    return offset + U32_BYTES;
}

export type TPageStructureEdit = IBrowserPageOpsWorkerRequestMap['pageStructure']['edit'];

const PAGE_STRUCTURE_OPERATIONS = {
    delete: OPERATION_CODES.deletePages,
    extract: OPERATION_CODES.extractPages,
    reorder: OPERATION_CODES.reorderPages,
    insert: OPERATION_CODES.insertPages,
    merge: OPERATION_CODES.mergePages,
    verify: OPERATION_CODES.verifyWritten,
} as const;

/** The engine keeps one written edit until it is verified, so edits in one thread run one at a time. */
let pageStructureTail: Promise<unknown> = Promise.resolve();

/** Runs `task` over `files` after the file requests before it in this thread. */
export async function withOpenFiles<T>(files: IPageStructureFiles, task: (open: NonNullable<typeof openFiles>) => Promise<T>) {
    const previous = pageStructureTail;
    let done = () => {};
    pageStructureTail = new Promise<void>((resolve) => {
        done = resolve;
    });
    await previous;
    const open = { files, copies: [] as IPageStructureCopy[], error: undefined as unknown };
    openFiles = open;
    try {
        return await task(open);
    } finally {
        openFiles = null;
        done();
    }
}

// One viewer source per worker instance. Rust retains up to 2 MiB of ranges, 8 MiB of
// decoded object streams and its bounded xref indexes inside the existing WASM high-water limit.
export const VIEWER_SOURCE_SESSION = 1;

export interface IFileRequest {
    viewerSourceId?: number | undefined;
    operation: number;
    sourceCount: number;
    afterPage?: number;
    pages?: readonly number[];
    /** What follows the page list: a save's JSON mutations, OCR instructions or a visibility flag. */
    payload?: Uint8Array;
}

export function buildFileRequestFrame(file: IFileRequest) {
    const pages = file.pages ?? [];
    const payload = file.payload ?? new Uint8Array();
    const request = new Uint8Array(FILE_REQUEST_HEADER.bytes + pages.length * U32_BYTES + payload.byteLength);
    const view = new DataView(request.buffer);
    writeMagic(request, FILE_REQUEST_HEADER.magic);
    writeU32(view, FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES);
    writeU32(view, FILE_REQUEST_HEADER.operation, file.operation);
    writeU32(view, FILE_REQUEST_HEADER.sourceCount, file.sourceCount);
    writeU32(view, FILE_REQUEST_HEADER.afterPage, toWasmU32(file.afterPage ?? 0));
    let offset = writeU32(view, FILE_REQUEST_HEADER.pageCount, pages.length);
    for (const page of pages) {
        offset = writeU32(view, offset, toWasmU32(page));
    }
    request.set(payload, offset);
    return request;
}

// The engine checks only length. Close its sole viewer slot before binding a
// different Blob, without evicting unrelated scan-cleanup sessions on the tool.
const viewerSources = new WeakMap<IPdfPageOpsWasmExports, number>();

export function runFileRequest(tool: IPdfPageOpsWasmExports, file: IFileRequest, options?: { skipHighWaterRelease?: boolean }) {
    if (file.viewerSourceId !== undefined) {
        const previous = viewerSources.get(tool);
        if (previous !== undefined && previous !== file.viewerSourceId) {
            const closed = callPdfPageOpsWasm(
                tool,
                buildFileRequestFrame({
                    operation: OPERATION_CODES.readViewerData,
                    sourceCount: 0,
                    afterPage: VIEWER_SOURCE_SESSION,
                    payload: new TextEncoder().encode('close'),
                }),
            );
            if (closed.status === 'failed') {
                return closed;
            }
        }
        viewerSources.set(tool, file.viewerSourceId);
        file = { ...file, afterPage: VIEWER_SOURCE_SESSION };
    }
    const result = callPdfPageOpsWasm(tool, buildFileRequestFrame(file), {
        afterRun: () => {
            if (openFiles?.error !== undefined) {
                throw openFiles.error;
            }
        },
        rethrowNonTrapErrors: true,
        ...(options?.skipHighWaterRelease ? { skipHighWaterRelease: true } : {}),
    });
    return result.status === 'succeeded' ? result.output : result;
}

/** A WRITTEN_HEADER answer: what the engine wrote, and a save's identity bindings or report JSON after it. */
function readWritten(output: Uint8Array | IBrowserPageOpsWasmFailure) {
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    const written = new DataView(output.buffer, output.byteOffset, output.byteLength);
    if (output.byteLength < WRITTEN_HEADER.bytes || written.getUint32(WRITTEN_HEADER.kind, true) !== RESPONSE_WRITTEN) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    return {
        pageCount: written.getUint32(WRITTEN_HEADER.pageCount, true),
        length: written.getFloat64(WRITTEN_HEADER.length, true),
        tail: output.subarray(WRITTEN_HEADER.bytes),
    };
}

/**
 * Runs a page-structure edit over `files` in this thread's engine. The engine reads its sources' objects by
 * range and writes the output, leaving stream data for `files.copy` to copy; then it verifies what was
 * written. Its memory holds the documents' objects and never their bytes. A host failure, such as a full
 * store, is thrown as itself.
 */
export async function runPageStructureEdit(
    edit: TPageStructureEdit,
    files: IPageStructureFiles,
    observeIdentity?: TObserveWasmIdentity,
): Promise<{ pageCount: number; length: number } | IBrowserPageOpsWasmFailure> {
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    return withOpenFiles(files, async (open) => {
        const written = readWritten(
            runFileRequest(exports, {
                operation: PAGE_STRUCTURE_OPERATIONS[edit.kind],
                sourceCount: files.sources.length,
                ...(edit.kind === 'insert' ? { afterPage: edit.afterPage } : {}),
                ...('pages' in edit ? { pages: edit.pages } : {}),
            }),
        );
        if (isBrowserPageOpsWasmFailure(written)) {
            return written;
        }
        await files.copy(open.copies);
        const verified = readWritten(runFileRequest(exports, { operation: PAGE_STRUCTURE_OPERATIONS.verify, sourceCount: 0 }));
        return isBrowserPageOpsWasmFailure(verified) ? verified : { pageCount: verified.pageCount, length: verified.length };
    });
}

/** A file the engine reads and appends to synchronously: a store file's access handle, or bytes in memory. */
export interface IPdfAppendFile {
    /** Copies the file's bytes from `at` into `into`; returns how many there were. */
    read(into: Uint8Array, at: number): number;
    /** Stores all of `bytes` at `at` or throws. */
    write(bytes: Uint8Array, at: number): void;
}

/** `IPdfAppendFile.read` over bytes in memory. */
export function readBytesAt(bytes: Uint8Array, into: Uint8Array, at: number) {
    const part = bytes.subarray(at, at + into.byteLength);
    into.set(part);
    return part.byteLength;
}

/** Native edits to append as revisions. */
export interface IPdfAppendRequest {
    mutations: IPdfNativeMutationSet;
    modifiedAt: string;
    /** The bytes of `mutations.originalAppearanceSource`, whose original appearances its text boxes restore. */
    appearanceSource?: Blob;
}

/** A searchable text layer to append, from the structured page layers its instructions name by index. */
export interface IOcrTextLayerAppendRequest {
    instructions: IOcrTextLayerInstructions;
    /** Each page's serialized structured layer, at the index its instruction names. */
    pageLayers: Uint8Array[];
}

export interface IPdfAppendResult {
    pageCount: number;
    /** The file's length with the appended revisions. */
    length: number;
    identityBindings: v.InferOutput<typeof wasmIdentityBindingsSchema>;
    /** SHA-256 of the appended bytes. */
    sha256: string;
}

const SYNC_SOURCE_BLOCK_BYTES = 64 * 1024;
const SYNC_SOURCE_CACHED_BLOCKS = 16;
const VIEWER_SYNC_SOURCE_BLOCK_BYTES = 256 * 1024;
const VIEWER_SYNC_SOURCE_CACHED_BLOCKS = 32;
const SYNC_SOURCE_UNCACHED_READ_BYTES = 512 * 1024;

interface ISyncBlobReader {
    readAsArrayBuffer(blob: Blob): ArrayBuffer;
}

interface IBoundedBlockBacking {
    readBlock(at: number, length: number): Uint8Array;
    readDirect(into: Uint8Array, at: number): void;
}

/**
 * Synchronous range reader backed by a bounded LRU block cache so repeated
 * small xref and page-tree reads do not issue one host syscall per parse while
 * never loading large PDFs into JS heap.
 */
function createBoundedBlockReader(
    size: number,
    backing: IBoundedBlockBacking,
    blockBytes = SYNC_SOURCE_BLOCK_BYTES,
    maxCachedBlocks = SYNC_SOURCE_CACHED_BLOCKS,
) {
    const blocks = new Map<number, Uint8Array>();
    /** `demandStart`/`demandEnd` bound what the read asked of this block; the rest of a fill is read-ahead. */
    const readBlock = (index: number, demandStart: number, demandEnd: number) => {
        let bytes = blocks.get(index);
        if (bytes) {
            blocks.delete(index);
        } else {
            const start = index * blockBytes;
            const length = Math.min(size, start + blockBytes) - start;
            bytes = backing.readBlock(start, length);
            if (bytes.byteLength !== length) {
                throw new Error('The document ended before its cross-reference said');
            }
            requestTelemetry()?.readAhead(length - Math.max(0, Math.min(length, demandEnd) - demandStart));
            if (blocks.size >= maxCachedBlocks) {
                blocks.delete(blocks.keys().next().value!);
            }
        }
        blocks.set(index, bytes);
        return bytes;
    };
    return {
        size,
        read(into: Uint8Array, at: number) {
            const length = into.byteLength;
            if (length === 0) {
                return;
            }
            if (!Number.isSafeInteger(at) || at < 0 || at + length > size) {
                throw new Error('The document ended before its cross-reference said');
            }
            if (length > SYNC_SOURCE_UNCACHED_READ_BYTES) {
                backing.readDirect(into, at);
                return;
            }
            let done = 0;
            while (done < length) {
                const offset = at + done;
                const from = offset % blockBytes;
                const block = readBlock(Math.floor(offset / blockBytes), from, from + length - done);
                const count = Math.min(length - done, block.byteLength - from);
                if (count <= 0) {
                    throw new Error('The document ended before its cross-reference said');
                }
                into.set(block.subarray(from, from + count), done);
                done += count;
            }
        },
    };
}

const SYNC_SOURCE_DIRECT_SLICE_BYTES = 1024 * 1024;

/**
 * Synchronous range reader over a Blob in a worker, backed by a bounded 1 MiB
 * LRU block cache (16 × 64 KiB) so repeated xref and page-tree reads do not
 * issue one slice IPC per call while keeping one-shot reads bounded to 64 KiB.
 */
export function createSyncBlobSource(blob: Blob, reader: ISyncBlobReader) {
    return createMutableSyncBlobSource(blob, reader).source;
}

function createMutableSyncBlobSource(
    initialBlob: Blob,
    reader: ISyncBlobReader,
    blockBytes = SYNC_SOURCE_BLOCK_BYTES,
    maxCachedBlocks = SYNC_SOURCE_CACHED_BLOCKS,
) {
    let activeBlob = initialBlob;
    const readRange = (at: number, length: number) => {
        let raw: ArrayBuffer | null = null;
        try {
            raw = reader.readAsArrayBuffer(activeBlob.slice(at, at + length));
        } finally {
            countPdfPageOpsPhysicalRead(raw?.byteLength ?? 0);
        }
        if (raw.byteLength !== length) {
            throw new Error('The document ended before its cross-reference said');
        }
        return new Uint8Array(raw);
    };
    const source = createBoundedBlockReader(
        initialBlob.size,
        {
            readBlock: readRange,
            readDirect(into, at) {
                for (let done = 0; done < into.byteLength; done += SYNC_SOURCE_DIRECT_SLICE_BYTES) {
                    const count = Math.min(SYNC_SOURCE_DIRECT_SLICE_BYTES, into.byteLength - done);
                    into.set(readRange(at + done, count), done);
                }
            },
        },
        blockBytes,
        maxCachedBlocks,
    );
    return {
        source,
        setBlob(nextBlob: Blob) {
            activeBlob = nextBlob;
        },
    };
}

let cachedViewerSyncBlobSource:
    | {
          readonly viewerSourceId: number;
          readonly size: number;
          readonly readerCtor: new () => ISyncBlobReader;
          readonly setBlob: (nextBlob: Blob) => void;
          readonly source: ReturnType<typeof createBoundedBlockReader>;
      }
    | undefined;

export function clearViewerSyncBlobSourceCache() {
    cachedViewerSyncBlobSource = undefined;
}

/**
 * Reuses one bounded 8 MiB block cache (32 × 256 KiB) across consecutive viewer
 * reads of the same immutable Blob (`viewerSourceId`) on this worker.
 * Structured clone gives each message a new Blob wrapper, so `setBlob` swaps in
 * the active handle while preserving already-read blocks.
 */
export function getViewerSyncBlobSource(blob: Blob, viewerSourceId?: number) {
    const { FileReaderSync } = globalThis as { FileReaderSync?: new () => ISyncBlobReader };
    if (!FileReaderSync) {
        return null;
    }
    if (viewerSourceId === undefined) {
        return createSyncBlobSource(blob, new FileReaderSync());
    }
    const existing = cachedViewerSyncBlobSource;
    if (
        existing !== undefined &&
        existing.viewerSourceId === viewerSourceId &&
        existing.size === blob.size &&
        existing.readerCtor === FileReaderSync
    ) {
        existing.setBlob(blob);
        return existing.source;
    }
    const created = createMutableSyncBlobSource(
        blob,
        new FileReaderSync(),
        VIEWER_SYNC_SOURCE_BLOCK_BYTES,
        VIEWER_SYNC_SOURCE_CACHED_BLOCKS,
    );
    cachedViewerSyncBlobSource = {
        viewerSourceId,
        size: blob.size,
        readerCtor: FileReaderSync,
        setBlob: created.setBlob,
        source: created.source,
    };
    return created.source;
}

/** A Blob read by range: synchronous slices in a worker, its bytes in a window, which has no synchronous reader. */
export async function blobSource(blob: Blob, viewerSourceId?: number) {
    const syncSource = getViewerSyncBlobSource(blob, viewerSourceId);
    if (syncSource !== null) {
        return syncSource;
    }
    const bytes = new Uint8Array(await blob.arrayBuffer());
    return { size: bytes.byteLength, read: (into: Uint8Array, at: number) => into.set(bytes.subarray(at, at + into.byteLength)) };
}

/** Bytes in hand read as a source. */
function bytesSource(bytes: Uint8Array) {
    return { size: bytes.byteLength, read: (into: Uint8Array, at: number) => into.set(bytes.subarray(at, at + into.byteLength)) };
}

/**
 * Appends the revisions `request` makes to the PDF of `base` bytes at the start of `file`, writing only past
 * them: one revision per bounded chunk of a mutation set, each read over the one before, or one searchable
 * text layer. The engine reads the document's objects by range and holds no copy of it. The caller owns what
 * lies past `base` afterwards, on success and failure alike.
 */
export async function appendPdfMutations(
    file: IPdfAppendFile,
    base: number,
    request: IPdfAppendRequest | IOcrTextLayerAppendRequest,
): Promise<IPdfAppendResult | IBrowserPageOpsWasmFailure> {
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm();
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    const readExact = (into: Uint8Array, at: number) => {
        if (!Number.isSafeInteger(at) || at < 0 || file.read(into, at) !== into.byteLength) {
            throw new Error('The document ended before its cross-reference said');
        }
    };
    // The committed prefix below `base` never changes during an append; serve small reads
    // from the bounded block cache while routing writes, appended reads and verification live.
    const prefix = createBoundedBlockReader(base, {
        readBlock(at, length) {
            const bytes = new Uint8Array(length);
            readExact(bytes, at);
            return bytes;
        },
        readDirect: readExact,
    });
    const readDocument = (into: Uint8Array, at: number) => {
        if (Number.isSafeInteger(at) && at >= 0 && at + into.byteLength <= base) {
            prefix.read(into, at);
            return;
        }
        readExact(into, at);
    };
    const document = { size: base, read: readDocument };
    // Every revision lands past the document it edits.
    const sink = {
        read: readExact,
        write(bytes: Uint8Array, at: number) {
            if (at < base) {
                throw new Error('An append cannot write over its document');
            }
            file.write(bytes, at);
        },
    };
    const identityBindings: IPdfAppendResult['identityBindings'] = [];
    let pageCount = 0;
    const append = (sources: IPageStructureFiles['sources'], operation: number, payload: unknown) =>
        withOpenFiles(
            {
                sources: [document, ...sources],
                sink,
                copy: () => Promise.reject(new Error('An appended revision copies no stream')),
            },
            async () =>
                readWritten(
                    runFileRequest(exports, {
                        operation,
                        sourceCount: sources.length + 1,
                        payload: new TextEncoder().encode(JSON.stringify(payload)),
                    }),
                ),
        );
    if ('instructions' in request) {
        const written = await append(request.pageLayers.map(bytesSource), OPERATION_CODES.ocrTextLayer, request.instructions);
        if (isBrowserPageOpsWasmFailure(written)) {
            return written;
        }
        if (written.length <= base) {
            return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
        }
        pageCount = written.pageCount;
        document.size = written.length;
    } else {
        const appearanceSource = request.appearanceSource ? await blobSource(request.appearanceSource) : null;
        for (const { originalAppearanceSource, ...mutations } of splitPdfNativeMutationSetIntoBoundedChunks(request.mutations)) {
            // Only a chunk that restores original appearances reads their document.
            if (originalAppearanceSource !== undefined && !appearanceSource) {
                return createWasmFailure('invalid-request', 'Original appearance restore requires its document');
            }
            const written = await append(
                originalAppearanceSource !== undefined && appearanceSource ? [appearanceSource] : [],
                OPERATION_CODES.saveMutations,
                { mutations, modifiedAt: request.modifiedAt },
            );
            if (isBrowserPageOpsWasmFailure(written)) {
                return written;
            }
            let bindings: unknown;
            try {
                bindings = JSON.parse(new TextDecoder().decode(written.tail));
            } catch {
                bindings = null;
            }
            const parsed = v.safeParse(wasmIdentityBindingsSchema, bindings, { abortEarly: true });
            // A chunk that writes no object leaves the document as it was: a successful no-op.
            if (!parsed.success || written.length < document.size) {
                return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
            }
            identityBindings.push(...parsed.output);
            pageCount = written.pageCount;
            document.size = written.length;
        }
    }
    const appended = new Uint8Array(document.size - base);
    readExact(appended, base);
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', appended));
    return {
        pageCount,
        length: document.size,
        identityBindings,
        sha256: Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join(''),
    };
}

/** `data` with the revisions `request` appends, for a PDF already in memory. */
export async function appendPdfMutationsToBytes(data: Uint8Array, request: IPdfAppendRequest) {
    let buffer = data.slice();
    let length = data.byteLength;
    const result = await appendPdfMutations(
        {
            read: (into, at) => readBytesAt(buffer.subarray(0, length), into, at),
            write(bytes, at) {
                if (at + bytes.byteLength > buffer.byteLength) {
                    const grown = new Uint8Array(Math.max(at + bytes.byteLength, buffer.byteLength * 2));
                    grown.set(buffer.subarray(0, length));
                    buffer = grown;
                }
                buffer.set(bytes, at);
                length = Math.max(length, at + bytes.byteLength);
            },
        },
        data.byteLength,
        request,
    );
    return isBrowserPageOpsWasmFailure(result) ? result : { ...result, data: buffer.slice(0, result.length) };
}

const READ_ONLY_NO_SINK = {
    write: () => {
        throw new Error('A scan-cleanup inspection writes nothing');
    },
    read: () => {
        throw new Error('A scan-cleanup inspection writes nothing');
    },
};

export interface IInspectScanCleanupPdfFileRequest {
    source?: Blob;
    pages?: readonly number[];
    pageRange?: {
        firstPage: number;
        lastPage: number;
    };
    sessionId?: number;
    closeSession?: number;
}

/**
 * Range-backed I1 scan-cleanup inspection over a Blob (sync range slices in a
 * worker, never buffering the full PDF in JS or WASM linear memory).
 */
export async function inspectScanCleanupPdfFile(
    request: IInspectScanCleanupPdfFileRequest,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['inspectScanCleanupPdf']> {
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    if (request.closeSession !== undefined) {
        const closeSessionId = request.closeSession;
        const output = await withOpenFiles(
            {
                sources: [],
                sink: READ_ONLY_NO_SINK,
                copy: () => Promise.reject(new Error('A scan-cleanup inspection copies nothing')),
            },
            async () =>
                runFileRequest(exports, {
                    operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                    sourceCount: 0,
                    afterPage: closeSessionId,
                    payload: new TextEncoder().encode('close'),
                }),
        );
        return isBrowserPageOpsWasmFailure(output) ? output : { pageCount: 0, pages: [] };
    }
    if (request.source === undefined) {
        return createWasmFailure('invalid-request', 'inspectScanCleanupPdfFile requires a source Blob');
    }
    const { FileReaderSync } = globalThis as { FileReaderSync?: new () => ISyncBlobReader };
    if (!FileReaderSync) {
        return createWasmFailure('invalid-request', 'Range-backed scan cleanup inspection requires FileReaderSync inside a worker');
    }
    const source = createSyncBlobSource(request.source, new FileReaderSync());
    const payload =
        request.pageRange === undefined
            ? undefined
            : new TextEncoder().encode(`range:${String(request.pageRange.firstPage)}:${String(request.pageRange.lastPage)}`);
    const output = await withOpenFiles(
        {
            sources: [source],
            sink: READ_ONLY_NO_SINK,
            copy: () => Promise.reject(new Error('A scan-cleanup inspection copies nothing')),
        },
        async () =>
            runFileRequest(exports, {
                operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                sourceCount: 1,
                ...(request.sessionId === undefined ? {} : { afterPage: request.sessionId }),
                ...(request.pages !== undefined && request.pages.length > 0 ? { pages: request.pages } : {}),
                ...(payload === undefined ? {} : { payload }),
            }),
    );
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    if (output.byteLength < BYTES_HEADER.bytes) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const kind = view.getUint32(BYTES_HEADER.kind, true);
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (kind !== RESPONSE_JSON || dataLength !== output.byteLength - BYTES_HEADER.bytes) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    let decoded: unknown;
    try {
        decoded = JSON.parse(new TextDecoder().decode(output.slice(BYTES_HEADER.bytes)));
    } catch {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed JSON');
    }
    const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.inspectScanCleanupPdf, decoded, { abortEarly: true });
    return parsed.success ? parsed.output : createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
}

export type TPageStructureSink = IPageStructureFiles['sink'] & {
    /** Makes the output durable; returns its bytes when it has no file. */
    finish(length: number): Uint8Array | undefined;
    close(): void;
};

/** The output of a document the browser keeps in memory, returned as bytes. */
export function createMemorySink(initialBytes = 1 << 20): TPageStructureSink {
    let buffer: Uint8Array<ArrayBuffer> = new Uint8Array(initialBytes);
    let length = 0;
    return {
        write(bytes, at) {
            const end = at + bytes.byteLength;
            if (end > buffer.byteLength) {
                const grown = new Uint8Array(Math.max(end, Math.max(4096, buffer.byteLength * 2)));
                grown.set(buffer.subarray(0, length));
                buffer = grown;
            }
            buffer.set(bytes, at);
            length = Math.max(length, end);
        },
        read(into, at) {
            if (at < 0 || at + into.byteLength > length) {
                throw new Error('The written output ended early');
            }
            into.set(buffer.subarray(at, at + into.byteLength));
        },
        finish(written) {
            const source = buffer;
            buffer = new Uint8Array(0);
            const clamped = Math.min(written, source.byteLength);
            if (clamped === source.byteLength) {
                return source;
            }
            if (typeof source.buffer.transfer === 'function') {
                return new Uint8Array(source.buffer.transfer(clamped));
            }
            return source.slice(0, clamped);
        },
        close() {
            buffer = new Uint8Array(0);
        },
    };
}

const SINGLE_AUTO_PRINT_OPTIONS = new TextEncoder().encode('single auto');

/**
 * Runs Rust host-file print appearance synthesis (operation 40, empty page list)
 * over `source` by range, capturing only the appended incremental suffix without
 * copying or rewriting the base document.
 */
export async function runPrintAppearances(
    source: Blob,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['printAppearances']> {
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    const sourceSize = source.size;
    const memorySink = createMemorySink(0);
    let suffixLength = 0;
    try {
        const files: IPageStructureFiles = {
            sources: [await blobSource(source)],
            sink: {
                write(bytes, at) {
                    const offset = at - sourceSize;
                    if (!Number.isSafeInteger(at) || offset < 0) {
                        throw new Error('Print appearance pass wrote before the end of its source');
                    }
                    memorySink.write(bytes, offset);
                    suffixLength = Math.max(suffixLength, offset + bytes.byteLength);
                },
                read(into, at) {
                    const offset = at - sourceSize;
                    if (!Number.isSafeInteger(at) || offset < 0 || offset + into.byteLength > suffixLength) {
                        throw new Error('Print appearance pass read outside its appended revision');
                    }
                    memorySink.read(into, offset);
                },
            },
            copy: () => Promise.reject(new Error('Print appearance pass copies nothing')),
        };
        const written = await withOpenFiles(files, async () =>
            readWritten(
                runFileRequest(exports, {
                    operation: OPERATION_CODES.printLayoutFile,
                    sourceCount: 1,
                    pages: [],
                    payload: SINGLE_AUTO_PRINT_OPTIONS,
                }),
            ),
        );
        if (isBrowserPageOpsWasmFailure(written)) {
            return written;
        }
        if (
            !Number.isSafeInteger(written.pageCount) ||
            written.pageCount < 1 ||
            !Number.isSafeInteger(written.length) ||
            written.length < 0
        ) {
            return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
        }
        const unchanged = written.length === 0;
        if (unchanged ? suffixLength !== 0 : suffixLength === 0 || written.length !== sourceSize + suffixLength) {
            return createWasmFailure('invalid-request', 'Print appearance output length did not match written bytes');
        }
        let reportJson: unknown;
        try {
            reportJson = JSON.parse(new TextDecoder().decode(written.tail));
        } catch {
            return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
        }
        const parsedReport = v.safeParse(PDF_PRINT_LAYOUT_REPORT_SCHEMA, reportJson, { abortEarly: true });
        if (!parsedReport.success) {
            return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
        }
        return {
            data: unchanged ? new Uint8Array(0) : (memorySink.finish(suffixLength) ?? new Uint8Array(0)),
            pageCount: written.pageCount,
            report: parsedReport.output,
        };
    } finally {
        memorySink.close();
    }
}

/** A memory sink that refuses to grow past `maxBytes`: the fallback output when the store has no file to write. */
export function createBoundedMemorySink(maxBytes: number, output = 'The laid-out print document'): TPageStructureSink {
    const sink = createMemorySink(0);
    return {
        ...sink,
        write(bytes, at) {
            if (at + bytes.byteLength > maxBytes) {
                throw new RangeError(`${output} exceeds the in-memory output ceiling of ${String(maxBytes)} bytes`);
            }
            sink.write(bytes, at);
        },
    };
}

/** A pass that appends one revision to its document: desktop's `recompress-images` and `replace-page-images`. */
export interface IAppendedRevisionFileRequest {
    operation: typeof OPERATION_CODES.recompressImagesFile | typeof OPERATION_CODES.replacePageImagesFile;
    source: Blob;
    /** The further sources the instructions name by index, after the document. */
    attachments?: readonly Blob[];
    instructions: unknown;
}

/**
 * Runs a host-file pass that appends one revision to `request.source`. The engine reads the document and its
 * attachments by range and writes the revision past the document's end; it lands in `sink` from its start, so
 * JS holds neither the document nor the revision unless `sink` is memory. The engine still builds the revision
 * in its own memory, as desktop's does. `length` is the revision's, 0 when the pass changed nothing.
 */
export async function runAppendedRevisionFile(
    request: IAppendedRevisionFileRequest,
    sink: TPageStructureSink,
    observeIdentity?: TObserveWasmIdentity,
): Promise<{ pageCount: number; length: number; report: unknown } | IBrowserPageOpsWasmFailure> {
    const { FileReaderSync } = globalThis as { FileReaderSync?: new () => ISyncBlobReader };
    if (!FileReaderSync) {
        return createWasmFailure('invalid-request', 'Range-backed page passes require FileReaderSync inside a worker');
    }
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    const reader = new FileReaderSync();
    const base = request.source.size;
    let revisionLength = 0;
    const files: IPageStructureFiles = {
        sources: [request.source, ...(request.attachments ?? [])].map((blob) => createSyncBlobSource(blob, reader)),
        sink: {
            write(bytes, at) {
                const offset = at - base;
                if (!Number.isSafeInteger(offset) || offset < 0) {
                    throw new Error('A page pass wrote before the end of its document');
                }
                sink.write(bytes, offset);
                revisionLength = Math.max(revisionLength, offset + bytes.byteLength);
            },
            read(into, at) {
                const offset = at - base;
                if (!Number.isSafeInteger(offset) || offset < 0 || offset + into.byteLength > revisionLength) {
                    throw new Error('A page pass read outside its appended revision');
                }
                sink.read(into, offset);
            },
        },
        copy: () => Promise.reject(new Error('An appended revision copies no stream')),
    };
    let written: ReturnType<typeof readWritten>;
    try {
        written = await withOpenFiles(files, async () =>
            readWritten(
                runFileRequest(exports, {
                    operation: request.operation,
                    sourceCount: files.sources.length,
                    payload: new TextEncoder().encode(JSON.stringify(request.instructions)),
                }),
            ),
        );
    } catch (error) {
        if (error instanceof RangeError) {
            return createWasmFailure('too-large', error.message);
        }
        throw error;
    }
    if (isBrowserPageOpsWasmFailure(written)) {
        return written;
    }
    if (written.pageCount < 1 || written.length !== base + revisionLength) {
        return createWasmFailure('invalid-request', 'The appended revision did not match the bytes the engine wrote');
    }
    try {
        return {
            pageCount: written.pageCount,
            length: revisionLength,
            report: JSON.parse(new TextDecoder().decode(written.tail)) as unknown,
        };
    } catch {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
}

export type TPrintLayoutFileRequest = Omit<IBrowserPageOpsWorkerRequestMap['printLayoutFile'], 'output'>;

/**
 * Composes print sheets with host-file operation 40: the engine reads `request.source` by range and writes the
 * laid-out document to `sink` from its start, so JS holds neither the source nor the output (unless `sink` is
 * in memory). `pageNumbers` are 1-based source pages; none lays out every page. The engine still parses the
 * source inside its own memory, up to the print-layout ceiling `print_layout.rs` enforces. Single sheets in
 * automatic orientation over every page are the appearance pass, `runPrintAppearances`.
 */
export async function runPrintLayoutFile(
    request: TPrintLayoutFileRequest,
    sink: TPageStructureSink,
    observeIdentity?: TObserveWasmIdentity,
): Promise<
    { pageCount: number; length: number; report: v.InferOutput<typeof PDF_PRINT_LAYOUT_REPORT_SCHEMA> } | IBrowserPageOpsWasmFailure
> {
    if (request.pageNumbers.length === 0 && request.viewMode === 'single' && request.orientation === 'auto') {
        return createWasmFailure('invalid-request', 'Original-size printing of every page is the print appearance pass');
    }
    const { FileReaderSync } = globalThis as { FileReaderSync?: new () => ISyncBlobReader };
    if (!FileReaderSync) {
        return createWasmFailure('invalid-request', 'Range-backed print layout requires FileReaderSync inside a worker');
    }
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    let writtenLength = 0;
    const files: IPageStructureFiles = {
        sources: [createSyncBlobSource(request.source, new FileReaderSync())],
        sink: {
            write(bytes, at) {
                sink.write(bytes, at);
                writtenLength = Math.max(writtenLength, at + bytes.byteLength);
            },
            read: (into, at) => sink.read(into, at),
        },
        copy: () => Promise.reject(new Error('Print layout copies no stream')),
    };
    let written: ReturnType<typeof readWritten>;
    try {
        written = await withOpenFiles(files, async () =>
            readWritten(
                runFileRequest(exports, {
                    operation: OPERATION_CODES.printLayoutFile,
                    sourceCount: 1,
                    pages: request.pageNumbers,
                    payload: new TextEncoder().encode(`${request.viewMode} ${request.orientation}`),
                }),
            ),
        );
    } catch (error) {
        if (error instanceof RangeError) {
            return createWasmFailure('too-large', error.message);
        }
        throw error;
    }
    if (isBrowserPageOpsWasmFailure(written)) {
        return written;
    }
    if (written.pageCount < 1 || written.length <= 0 || written.length !== writtenLength) {
        return createWasmFailure('invalid-request', 'Print layout output length did not match written bytes');
    }
    let reportJson: unknown;
    try {
        reportJson = JSON.parse(new TextDecoder().decode(written.tail));
    } catch {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    const report = v.safeParse(PDF_PRINT_LAYOUT_REPORT_SCHEMA, reportJson, { abortEarly: true });
    if (!report.success) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    return { pageCount: written.pageCount, length: written.length, report: report.output };
}

const PAGE_OPS_FILE_COPY_CHUNK_BYTES = 1024 * 1024;
const PAGE_OPS_FILE_COPY_YIELD_BYTES = 16 * 1024 * 1024;

type TScanCleanupPageOpsFileOperation = typeof OPERATION_CODES.splitPagesFile | typeof OPERATION_CODES.overlayTextFile;

export interface IScanCleanupPageOpsFileResult {
    pageCount: number;
    /** The output's length, `appendedTo` included. */
    length: number;
    /** 0 for a whole new document; otherwise the length of source 0, which the output starts with and `sink` does not hold. */
    appendedTo: number;
    report: v.InferOutput<typeof SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA>;
}

/**
 * Runs Scan Cleanup's file-backed split (operation 38, `sources` = [document]) or overlay (operation 39,
 * `sources` = [target, text source]) with `instructions`, reading every source by range. Below its load
 * budget the engine writes a whole new document to `sink` from its start. Above it the engine appends
 * incremental revisions to source 0, writing from source 0's length, as desktop's lazy append base sees:
 * the first write decides which. An appended output is source 0 followed by what `sink` holds, so source 0
 * is never copied into `sink`, and a revision never lands in an empty sink as a document of its own. The
 * stream ranges the engine leaves to the host are copied into `sink` once it returns.
 */
export async function runScanCleanupPageOpsFile(
    operation: TScanCleanupPageOpsFileOperation,
    sources: readonly Blob[],
    instructions: unknown,
    sink: TPageStructureSink,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IScanCleanupPageOpsFileResult | IBrowserPageOpsWasmFailure> {
    const { FileReaderSync } = globalThis as { FileReaderSync?: new () => ISyncBlobReader };
    if (!FileReaderSync) {
        return createWasmFailure('invalid-request', 'Range-backed scan cleanup page operations require FileReaderSync inside a worker');
    }
    let exports: IPdfPageOpsWasmExports;
    try {
        exports = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    const reader = new FileReaderSync();
    const rangeSources = sources.map((blob) => createSyncBlobSource(blob, reader));
    const baseLength = sources[0]!.size;
    // `appendedTo` is decided by the engine's first write: 0 for a whole new document, else source 0's length.
    const state: { appendedTo: number | null; sinkLength: number } = { appendedTo: null, sinkLength: 0 };
    const output: IPageStructureFiles['sink'] = {
        write(bytes, at) {
            state.appendedTo ??= baseLength > 0 && at >= baseLength ? baseLength : 0;
            const offset = at - state.appendedTo;
            if (!Number.isSafeInteger(at) || offset < 0) {
                throw new Error('The page operation wrote into the document it appends to');
            }
            if (bytes.byteLength > 0) {
                sink.write(bytes, offset);
                state.sinkLength = Math.max(state.sinkLength, offset + bytes.byteLength);
            }
        },
        read(into, at) {
            const { appendedTo } = state;
            if (appendedTo === null || !Number.isSafeInteger(at) || at < 0) {
                throw new Error('The page operation read output it had not written');
            }
            const fromBase = Math.max(0, Math.min(into.byteLength, appendedTo - at));
            if (fromBase > 0) {
                rangeSources[0]!.read(into.subarray(0, fromBase), at);
            }
            if (fromBase < into.byteLength) {
                const offset = at + fromBase - appendedTo;
                if (offset + into.byteLength - fromBase > state.sinkLength) {
                    throw new Error('The page operation read past the output it wrote');
                }
                sink.read(into.subarray(fromBase), offset);
            }
        },
    };
    const files: IPageStructureFiles = {
        sources: rangeSources,
        sink: output,
        async copy(copies) {
            let copiedSinceYield = 0;
            for (const { source, from, length, at } of copies) {
                const blob = sources[source];
                if (blob === undefined) {
                    throw new Error('The page operation copied from a source it was not given');
                }
                for (let done = 0; done < length; done += PAGE_OPS_FILE_COPY_CHUNK_BYTES) {
                    const count = Math.min(length - done, PAGE_OPS_FILE_COPY_CHUNK_BYTES);
                    const bytes = new Uint8Array(reader.readAsArrayBuffer(blob.slice(from + done, from + done + count)));
                    if (bytes.byteLength !== count) {
                        throw new Error('The document ended before its cross-reference said');
                    }
                    output.write(bytes, at + done);
                    copiedSinceYield += count;
                    if (copiedSinceYield >= PAGE_OPS_FILE_COPY_YIELD_BYTES) {
                        copiedSinceYield = 0;
                        await new Promise<void>((resolve) => setTimeout(resolve, 0));
                    }
                }
            }
        },
    };
    let written: ReturnType<typeof readWritten>;
    try {
        written = await withOpenFiles(files, async (open) => {
            const result = readWritten(
                runFileRequest(exports, {
                    operation,
                    sourceCount: sources.length,
                    payload: new TextEncoder().encode(JSON.stringify(instructions)),
                }),
            );
            if (!isBrowserPageOpsWasmFailure(result)) {
                await files.copy(open.copies);
            }
            return result;
        });
    } catch (error) {
        if (error instanceof RangeError) {
            return createWasmFailure('too-large', error.message);
        }
        throw error;
    }
    if (isBrowserPageOpsWasmFailure(written)) {
        return written;
    }
    const { appendedTo, sinkLength } = state;
    if (appendedTo === null || written.pageCount < 1 || written.length <= 0 || written.length !== appendedTo + sinkLength) {
        return createWasmFailure('invalid-request', 'The page operation output length did not match the bytes it wrote');
    }
    let reportJson: unknown = {};
    if (written.tail.byteLength > 0) {
        try {
            reportJson = JSON.parse(new TextDecoder().decode(written.tail));
        } catch {
            return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
        }
    }
    const report = v.safeParse(SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA, reportJson, { abortEarly: true });
    if (!report.success) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    return { pageCount: written.pageCount, length: written.length, appendedTo, report: report.output };
}
