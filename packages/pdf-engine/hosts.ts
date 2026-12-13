import * as v from 'valibot';
import { openPdfEngineDocument } from './document';
import {
    PdfEngineError,
    PdfRangeJspiUnavailableError,
    awaitWithAbort,
    createAbortError,
    createPdfEngineErrorFromEnvelope,
    getErrorMessage,
    isAbortError,
    type TPdfEngineErrorCode,
} from './errors';
import {
    createAsyncRangeBlockReader,
    createBytesSyncSource,
    createSyncBlobSource,
    type ISyncBlobReaderLike,
    type ISyncByteSource,
} from './rangeBlockCache';
import {
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_PAGE_TILE_REQUEST_SCHEMA,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    isMatchingPdfViewerDataResult,
    type TPdfPageImageResult,
    type TPdfPageTileRequest,
    type TPdfViewerData,
    type TPdfViewerQuery,
} from './schemas';
import { openPdfPageTileSession, type IPdfPageTileSession } from './tileSession';
import type { IPdfDocument, IPdfRangeSource, IPdfWorkerLike, TOpenPdfDocumentOptions, TWasmBinarySource } from './types';
import {
    DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES,
    callWasmTool,
    callWasmToolJspi,
    compileWasmBinary,
    exceedsWasmMemoryHighWater,
    fillCheckedWasmCryptoRandom,
    getCheckedWasmMemoryView,
    instantiateWasmTool,
    isWasmRuntimeError,
    readWasmJspiApi,
    requireWasmJspiApi,
    type IWasmJspiApi,
    type IWasmToolAbi,
    type IWasmToolExports,
} from './wasmTool';
import {
    PDF_READER_WIRE,
    buildCloseViewerSessionFrame,
    buildReaderFileRequestFrame,
    decodePdfViewerSliceResponse,
    encodePdfViewerQueryPayload,
    encodePdfViewerSliceOptions,
    parseViewerDataJsonFrame,
    toTransferableUint8Array,
} from './wire';
import {
    parsePdfEngineWorkerToMainMessage,
    type TPdfEngineWorkerMainToWorkerMessage,
    type TPdfEngineWorkerToMainMessage,
} from './workerProtocol';

const READER_TOOL_ABI: IWasmToolAbi = {
    prefixes: ['evb_pdf_reader', 'evb_pdf_page_ops'],
    runExport: 'run',
};
const VIEWER_SLICE_MAX_RESPONSE_BYTES = PDF_VIEWER_SLICE_MAX_BYTES + PDF_READER_WIRE.bytesHeader.bytes;
const SLICE_RETAIN_BYTES = 16 * 1024 * 1024;
const DEFAULT_MAX_RANGE_BYTES = 1024 * 1024;
const DEFAULT_MAX_MATERIALIZE_BYTES = 64 * 1024 * 1024;

let monotonicViewerSourceId = 1;

/**
 * Allocates a monotonic non-zero u32 session ID (`RT-02`). Ensures two
 * different same-length PDFs never collide inside the Rust viewer session cache.
 */
export function allocateViewerSourceId(): number {
    const id = monotonicViewerSourceId;
    monotonicViewerSourceId = monotonicViewerSourceId >= 0xffff_ffff ? 1 : monotonicViewerSourceId + 1;
    return id;
}

function readFileReaderSyncConstructor(): (new () => ISyncBlobReaderLike) | null {
    const ctor: unknown = Reflect.get(globalThis, 'FileReaderSync');
    if (typeof ctor !== 'function') {
        return null;
    }
    return ctor as new () => ISyncBlobReaderLike;
}

function bytesEqual(left: Uint8Array, right: Uint8Array): boolean {
    if (left.byteLength !== right.byteLength) {
        return false;
    }
    for (let index = 0; index < left.byteLength; index += 1) {
        if (left[index] !== right[index]) {
            return false;
        }
    }
    return true;
}

interface ICachedTileSession {
    readonly pageNumber: number;
    readonly optionsTail: Uint8Array;
    readonly session: IPdfPageTileSession;
}

export interface ISyncPdfHostOptions {
    readonly readerModule: WebAssembly.Module;
    readonly tileModule: WebAssembly.Module;
    readonly password?: string | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly wasmHighWaterBytes?: number | undefined;
    /** Optional reusable reader runner shared across multiple documents (`RT-02` isolation). */
    readonly sharedRunner?: ISyncPdfReaderRunner | undefined;
}

/**
 * Reusable synchronous WASM reader instance pool. Safely multiplexes sequential
 * or concurrent documents over a single linear-memory reader instance by keying
 * each document with a unique monotonic `viewerSourceId`, closing prior sessions
 * explicitly on switch/dispose, and discarding the instance on any WASM trap.
 */
export interface ISyncPdfReaderRunner {
    readonly readerModule: WebAssembly.Module;
    readonly tileModule: WebAssembly.Module;
    runFileRequest(
        source: ISyncByteSource,
        sessionId: number,
        operation: number,
        pages: readonly number[],
        payload: Uint8Array,
        options?: { readonly scrubPayload?: boolean | undefined },
    ): Uint8Array<ArrayBuffer>;
    closeSession(sessionId: number): void;
    discard(): void;
}

export function createSyncPdfReaderRunner(
    readerModule: WebAssembly.Module,
    tileModule: WebAssembly.Module,
    options?: { readonly wasmHighWaterBytes?: number | undefined },
): ISyncPdfReaderRunner {
    const highWaterBytes = options?.wasmHighWaterBytes ?? DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES;
    let tool: IWasmToolExports | null = null;
    let boundSource: ISyncByteSource | null = null;
    let activeHostError: unknown = undefined;
    const activeSessionByTool = new WeakMap<IWasmToolExports, number>();

    function recordReadOnlyViolation(message: string): number {
        activeHostError ??= new PdfEngineError('invalid-request', message);
        return -1;
    }

    function ensureTool(): IWasmToolExports {
        if (tool !== null) {
            return tool;
        }
        let memory: WebAssembly.Memory | null = null;
        const created = instantiateWasmTool(readerModule, READER_TOOL_ABI, {
            evb_host: {
                evb_host_source_len: (sourceIndex: number) => (sourceIndex === 0 && boundSource !== null ? boundSource.size : -1),
                evb_host_source_read: (sourceIndex: number, offset: number, pointer: number, len: number) => {
                    if (sourceIndex !== 0 || boundSource === null) {
                        activeHostError ??= new PdfEngineError('invalid-request', 'Invalid PDF source index');
                        return -1;
                    }
                    const byteLength = len >>> 0;
                    if (byteLength === 0) {
                        return 0;
                    }
                    try {
                        if (memory === null) {
                            throw new Error('WASM memory is not initialized');
                        }
                        const target = getCheckedWasmMemoryView(memory, pointer, byteLength, 'PDF reader source read');
                        boundSource.read(target, offset);
                        return 0;
                    } catch (error) {
                        activeHostError ??= error;
                        return -1;
                    }
                },
                evb_host_source_copy: () => recordReadOnlyViolation('A PDF reader copies nothing'),
                evb_host_sink_write: () => recordReadOnlyViolation('A PDF reader writes nothing'),
                evb_host_sink_read: () => recordReadOnlyViolation('A PDF reader reads no sink'),
                evb_host_random_fill: (pointer: number, len: number) =>
                    fillCheckedWasmCryptoRandom(
                        () => {
                            if (memory === null) {
                                throw new Error('WASM memory is not initialized');
                            }
                            return memory;
                        },
                        pointer,
                        len,
                    ),
            },
        });
        if (created === null) {
            throw new PdfEngineError('native-failure', 'Incompatible PDF reader WASM module');
        }
        memory = created.memory;
        tool = created;
        return created;
    }

    const callLimits = {
        label: 'PDF reader',
        maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
        maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
    };

    function closeSessionOnTool(currentTool: IWasmToolExports, sessionId: number): void {
        try {
            callWasmTool(currentTool, callLimits, buildCloseViewerSessionFrame(sessionId));
        } catch {
            if (tool === currentTool) {
                tool = null;
            }
        }
    }

    return {
        readerModule,
        tileModule,
        runFileRequest(source, sessionId, operation, pages, payload, requestOptions) {
            const currentTool = ensureTool();
            const previousSessionId = activeSessionByTool.get(currentTool);
            if (previousSessionId !== undefined && previousSessionId !== sessionId) {
                closeSessionOnTool(currentTool, previousSessionId);
            }
            const activeTool = ensureTool();
            activeSessionByTool.set(activeTool, sessionId);
            const frame = buildReaderFileRequestFrame({
                operation,
                sourceCount: 1,
                sessionId,
                pages,
                payload,
            });
            const scrubPayload = requestOptions?.scrubPayload === true;
            const scrubRange =
                scrubPayload && payload.byteLength > 0
                    ? { offset: frame.byteLength - payload.byteLength, length: payload.byteLength }
                    : undefined;
            boundSource = source;
            activeHostError = undefined;
            try {
                const result = callWasmTool(activeTool, callLimits, frame, {
                    ...(scrubRange === undefined ? {} : { scrubRange }),
                    afterRun: () => {
                        if (activeHostError !== undefined) {
                            throw activeHostError;
                        }
                    },
                });
                if (
                    exceedsWasmMemoryHighWater(activeTool.memory, highWaterBytes) ||
                    (operation === PDF_READER_WIRE.operationReadViewerSlice && activeTool.memory.buffer.byteLength > SLICE_RETAIN_BYTES)
                ) {
                    closeSessionOnTool(activeTool, sessionId);
                    if (tool === activeTool) {
                        tool = null;
                    }
                }
                if (result.status === 'failed') {
                    throw createPdfEngineErrorFromEnvelope(result.error);
                }
                return result.output;
            } catch (error) {
                if (isWasmRuntimeError(error)) {
                    if (tool === activeTool) {
                        tool = null;
                    }
                    throw new PdfEngineError('too-large', `PDF reader trapped: ${getErrorMessage(error)}`, { cause: error });
                }
                throw error;
            } finally {
                if (scrubPayload) {
                    frame.fill(0);
                }
                boundSource = null;
                activeHostError = undefined;
            }
        },
        closeSession(sessionId) {
            if (tool === null) {
                return;
            }
            const currentTool = tool;
            if (activeSessionByTool.get(currentTool) === sessionId) {
                activeSessionByTool.delete(currentTool);
            }
            closeSessionOnTool(currentTool, sessionId);
        },
        discard() {
            tool = null;
        },
    };
}

/**
 * Opens an `IPdfDocument` over any synchronous byte/positional source (in-memory
 * `Uint8Array`, `FileReaderSync` Blob source, or Node `fs.readSync` file source).
 */
export async function openSyncPdfDocument(source: ISyncByteSource, options: ISyncPdfHostOptions): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();
    const controller = new AbortController();
    const onParentAbort = () => controller.abort(options.signal?.reason);
    if (options.signal !== undefined) {
        options.signal.addEventListener('abort', onParentAbort, { once: true });
    }

    const ownsRunner = options.sharedRunner === undefined;
    const runner =
        options.sharedRunner ??
        createSyncPdfReaderRunner(options.readerModule, options.tileModule, {
            wasmHighWaterBytes: options.wasmHighWaterBytes,
        });
    const sessionId = allocateViewerSourceId();
    let tileSession: ICachedTileSession | null = null;
    let closed = false;

    function closeTileSession(): void {
        const current = tileSession;
        tileSession = null;
        current?.session.close();
    }

    function teardown(): void {
        if (closed) {
            return;
        }
        closed = true;
        if (options.signal !== undefined) {
            options.signal.removeEventListener('abort', onParentAbort);
        }
        closeTileSession();
        runner.closeSession(sessionId);
        if (ownsRunner) {
            runner.discard();
        }
        source.close?.();
    }

    const { password } = options;

    function read(query: TPdfViewerQuery): Promise<TPdfViewerData> {
        try {
            controller.signal.throwIfAborted();
            const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, query, { abortEarly: true });
            if (!parsedQuery.success) {
                throw new RangeError('Invalid PDF viewer query');
            }
            const payload = encodePdfViewerQueryPayload(parsedQuery.output, password);
            let output: Uint8Array<ArrayBuffer>;
            try {
                output = runner.runFileRequest(
                    source,
                    sessionId,
                    PDF_READER_WIRE.operationReadViewerData,
                    [],
                    payload,
                    password === undefined ? undefined : { scrubPayload: true },
                );
            } finally {
                if (password !== undefined) {
                    payload.fill(0);
                }
            }
            const json = parseViewerDataJsonFrame(output);
            if (!json.ok) {
                throw new PdfEngineError('invalid-request', 'PDF reader returned malformed output');
            }
            const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, json.value, { abortEarly: true });
            if (!parsed.success || !isMatchingPdfViewerDataResult(parsedQuery.output, parsed.output)) {
                throw new PdfEngineError('invalid-request', 'PDF reader returned malformed output');
            }
            return Promise.resolve(parsed.output);
        } catch (error) {
            return Promise.reject(error);
        }
    }

    function readTile(request: TPdfPageTileRequest, tileSignal: AbortSignal): Promise<TPdfPageImageResult> {
        try {
            controller.signal.throwIfAborted();
            tileSignal.throwIfAborted();
            const parsedRequest = v.safeParse(PDF_PAGE_TILE_REQUEST_SCHEMA, request, { abortEarly: true });
            if (!parsedRequest.success) {
                throw new RangeError('Invalid PDF page tile request');
            }
            const validated = parsedRequest.output;
            const cacheTail = encodePdfViewerSliceOptions(validated);
            let sessionEntry = tileSession;
            if (
                sessionEntry === null ||
                sessionEntry.session.closed ||
                sessionEntry.pageNumber !== validated.pageNumber ||
                !bytesEqual(sessionEntry.optionsTail, cacheTail)
            ) {
                closeTileSession();
                const requestTail = password === undefined ? cacheTail : encodePdfViewerSliceOptions(validated, password);
                let output: Uint8Array<ArrayBuffer>;
                try {
                    output = runner.runFileRequest(
                        source,
                        sessionId,
                        PDF_READER_WIRE.operationReadViewerSlice,
                        [validated.pageNumber],
                        requestTail,
                        password === undefined ? undefined : { scrubPayload: true },
                    );
                } finally {
                    if (password !== undefined) {
                        requestTail.fill(0);
                    }
                }
                if (output.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
                    throw new PdfEngineError('too-large', 'Viewer slice response exceeded size limit');
                }
                const slice = decodePdfViewerSliceResponse(output);
                const opened = openPdfPageTileSession(options.tileModule, slice);
                sessionEntry = {
                    pageNumber: validated.pageNumber,
                    optionsTail: cacheTail,
                    session: opened,
                };
                tileSession = sessionEntry;
            }
            let pixels: Uint8Array<ArrayBuffer>;
            try {
                pixels = sessionEntry.session.render(validated);
            } catch (error) {
                closeTileSession();
                throw error;
            }
            const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels }, { abortEarly: true });
            if (!parsedResult.success || parsedResult.output.pixels === null) {
                closeTileSession();
                throw new PdfEngineError('native-failure', 'Page tile renderer returned malformed output');
            }
            return Promise.resolve(parsedResult.output);
        } catch (error) {
            return Promise.reject(error);
        }
    }

    try {
        return await openPdfEngineDocument({
            controller,
            read,
            readTile,
            onPageCleanup(pageNumber) {
                if (tileSession?.pageNumber === pageNumber) {
                    closeTileSession();
                }
            },
            onCleanup() {
                closeTileSession();
                source.clearCache?.();
                runner.closeSession(sessionId);
            },
            onDestroy() {
                teardown();
            },
        });
    } catch (error) {
        teardown();
        throw error;
    }
}

export interface IJspiRangeHostOptions {
    readonly readerModule: WebAssembly.Module;
    readonly tileModule: WebAssembly.Module;
    readonly password?: string | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly wasmHighWaterBytes?: number | undefined;
}

/**
 * In-thread asynchronous range host using WebAssembly JSPI
 * (`WebAssembly.Suspending` on `evb_host_source_read` and
 * `WebAssembly.promising` on `evb_pdf_page_ops_run`).
 */
export async function openJspiRangePdfDocument(range: IPdfRangeSource, options: IJspiRangeHostOptions): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();
    if (!Number.isSafeInteger(range.length) || range.length < 1) {
        throw new RangeError('PDF range length must be a positive safe integer');
    }
    if (typeof range.readRange !== 'function') {
        throw new TypeError('PDF range.readRange must be a function');
    }
    const maxRangeBytes = range.maxRangeBytes ?? DEFAULT_MAX_RANGE_BYTES;
    if (!Number.isSafeInteger(maxRangeBytes) || maxRangeBytes < 1) {
        throw new RangeError('PDF maxRangeBytes must be a positive safe integer');
    }
    const jspi: IWasmJspiApi = requireWasmJspiApi();
    const highWaterBytes = options.wasmHighWaterBytes ?? DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES;

    const controller = new AbortController();
    const onParentAbort = () => controller.abort(options.signal?.reason);
    if (options.signal !== undefined) {
        options.signal.addEventListener('abort', onParentAbort, { once: true });
    }

    const sessionId = allocateViewerSourceId();
    let activeCallSignal: AbortSignal = controller.signal;
    let activeHostError: unknown = undefined;
    let tool: IWasmToolExports | null = null;
    let tileSession: ICachedTileSession | null = null;
    let queueTail: Promise<void> = Promise.resolve();
    let closed = false;

    const blockReader = createAsyncRangeBlockReader({
        totalLength: range.length,
        maxRangeBytes,
        fetchRange: (offset, length) => range.readRange(offset, length, activeCallSignal),
    });

    function closeTileSession(): void {
        const current = tileSession;
        tileSession = null;
        current?.session.close();
    }

    function recordReadOnlyViolation(message: string): number {
        activeHostError ??= new PdfEngineError('invalid-request', message);
        return -1;
    }

    function ensureTool(): IWasmToolExports {
        if (tool !== null) {
            return tool;
        }
        let memory: WebAssembly.Memory | null = null;
        const readImport = new jspi.Suspending(
            async (sourceIndex: number, offset: number, pointer: number, len: number): Promise<number> => {
                if (activeCallSignal.aborted) {
                    activeHostError ??= createAbortError(activeCallSignal.reason);
                    return -1;
                }
                if (sourceIndex !== 0) {
                    activeHostError ??= new PdfEngineError('invalid-request', 'Invalid PDF range source index');
                    return -1;
                }
                const byteLength = len >>> 0;
                if (byteLength === 0) {
                    return 0;
                }
                try {
                    if (memory === null) {
                        throw new Error('WASM memory is not initialized');
                    }
                    getCheckedWasmMemoryView(memory, pointer, byteLength, 'JSPI range read');
                    await blockReader.read(offset, byteLength, (chunk, destOffset) => {
                        if (memory === null) {
                            throw new Error('WASM memory is not initialized');
                        }
                        getCheckedWasmMemoryView(memory, pointer, byteLength, 'JSPI range read')
                            .subarray(destOffset, destOffset + chunk.byteLength)
                            .set(chunk);
                    });
                    return 0;
                } catch (error) {
                    activeHostError ??= error;
                    return -1;
                }
            },
        );

        const created = instantiateWasmTool(options.readerModule, READER_TOOL_ABI, {
            evb_host: {
                evb_host_source_len: (sourceIndex: number) => (sourceIndex === 0 ? blockReader.size : -1),
                evb_host_source_read: readImport as WebAssembly.ImportValue,
                evb_host_source_copy: () => recordReadOnlyViolation('A range PDF read copies nothing'),
                evb_host_sink_write: () => recordReadOnlyViolation('A range PDF read writes nothing'),
                evb_host_sink_read: () => recordReadOnlyViolation('A range PDF read reads no sink'),
                evb_host_random_fill: (pointer: number, len: number) =>
                    fillCheckedWasmCryptoRandom(
                        () => {
                            if (memory === null) {
                                throw new Error('WASM memory is not initialized');
                            }
                            return memory;
                        },
                        pointer,
                        len,
                    ),
            },
        });
        if (created === null) {
            throw new PdfEngineError('native-failure', 'Incompatible PDF reader WASM module');
        }
        memory = created.memory;
        tool = created;
        return created;
    }

    const callLimits = {
        label: 'PDF JSPI reader',
        maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
        maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
    };

    function serialize<T>(task: () => Promise<T>): Promise<T> {
        const next = queueTail.then(task);
        queueTail = next.then(
            () => undefined,
            () => undefined,
        );
        return next;
    }

    async function closeRustSession(): Promise<void> {
        const currentTool = tool;
        if (currentTool === null) {
            return;
        }
        try {
            await callWasmToolJspi(currentTool, jspi, callLimits, buildCloseViewerSessionFrame(sessionId));
        } catch {
            if (tool === currentTool) {
                tool = null;
            }
        }
    }

    const { password } = options;

    async function runFileRequest(
        operation: number,
        pages: readonly number[],
        payload: Uint8Array,
        callSignal: AbortSignal,
        scrubPayload = false,
    ): Promise<Uint8Array<ArrayBuffer>> {
        callSignal.throwIfAborted();
        const activeTool = ensureTool();
        const frame = buildReaderFileRequestFrame({
            operation,
            sourceCount: 1,
            sessionId,
            pages,
            payload,
        });
        const scrubRange =
            scrubPayload && payload.byteLength > 0
                ? { offset: frame.byteLength - payload.byteLength, length: payload.byteLength }
                : undefined;
        activeCallSignal = callSignal;
        activeHostError = undefined;
        try {
            const result = await callWasmToolJspi(activeTool, jspi, callLimits, frame, {
                ...(scrubRange === undefined ? {} : { scrubRange }),
                afterRun: () => {
                    if (activeHostError !== undefined) {
                        throw activeHostError;
                    }
                },
            });
            if (
                exceedsWasmMemoryHighWater(activeTool.memory, highWaterBytes) ||
                (operation === PDF_READER_WIRE.operationReadViewerSlice && activeTool.memory.buffer.byteLength > SLICE_RETAIN_BYTES)
            ) {
                await closeRustSession();
                if (tool === activeTool) {
                    tool = null;
                }
            }
            if (result.status === 'failed') {
                throw createPdfEngineErrorFromEnvelope(result.error);
            }
            return result.output;
        } catch (error) {
            if (isWasmRuntimeError(error)) {
                if (tool === activeTool) {
                    tool = null;
                }
                throw new PdfEngineError('too-large', `PDF reader trapped: ${getErrorMessage(error)}`, { cause: error });
            }
            throw error;
        } finally {
            if (scrubPayload) {
                frame.fill(0);
            }
            activeCallSignal = controller.signal;
            activeHostError = undefined;
        }
    }

    async function teardown(): Promise<void> {
        if (closed) {
            return;
        }
        closed = true;
        if (options.signal !== undefined) {
            options.signal.removeEventListener('abort', onParentAbort);
        }
        closeTileSession();
        blockReader.clear();
        await serialize(async () => {
            await closeRustSession();
            tool = null;
        });
    }

    function read(query: TPdfViewerQuery): Promise<TPdfViewerData> {
        const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, query, { abortEarly: true });
        if (!parsedQuery.success) {
            return Promise.reject(new RangeError('Invalid PDF viewer query'));
        }
        return serialize(async () => {
            controller.signal.throwIfAborted();
            const payload = encodePdfViewerQueryPayload(parsedQuery.output, password);
            let output: Uint8Array<ArrayBuffer>;
            try {
                output = await runFileRequest(
                    PDF_READER_WIRE.operationReadViewerData,
                    [],
                    payload,
                    controller.signal,
                    password !== undefined,
                );
            } finally {
                if (password !== undefined) {
                    payload.fill(0);
                }
            }
            const json = parseViewerDataJsonFrame(output);
            if (!json.ok) {
                throw new PdfEngineError('invalid-request', 'PDF reader returned malformed output');
            }
            const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, json.value, { abortEarly: true });
            if (!parsed.success || !isMatchingPdfViewerDataResult(parsedQuery.output, parsed.output)) {
                throw new PdfEngineError('invalid-request', 'PDF reader returned malformed output');
            }
            return parsed.output;
        });
    }

    function readTile(request: TPdfPageTileRequest, tileSignal: AbortSignal): Promise<TPdfPageImageResult> {
        const parsedRequest = v.safeParse(PDF_PAGE_TILE_REQUEST_SCHEMA, request, { abortEarly: true });
        if (!parsedRequest.success) {
            return Promise.reject(new RangeError('Invalid PDF page tile request'));
        }
        const validated = parsedRequest.output;
        return serialize(async () => {
            const mergedSignal = AbortSignal.any([controller.signal, tileSignal]);
            mergedSignal.throwIfAborted();
            const cacheTail = encodePdfViewerSliceOptions(validated);
            let sessionEntry = tileSession;
            if (
                sessionEntry === null ||
                sessionEntry.session.closed ||
                sessionEntry.pageNumber !== validated.pageNumber ||
                !bytesEqual(sessionEntry.optionsTail, cacheTail)
            ) {
                closeTileSession();
                const requestTail = password === undefined ? cacheTail : encodePdfViewerSliceOptions(validated, password);
                let output: Uint8Array<ArrayBuffer>;
                try {
                    output = await runFileRequest(
                        PDF_READER_WIRE.operationReadViewerSlice,
                        [validated.pageNumber],
                        requestTail,
                        mergedSignal,
                        password !== undefined,
                    );
                } finally {
                    if (password !== undefined) {
                        requestTail.fill(0);
                    }
                }
                mergedSignal.throwIfAborted();
                if (output.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
                    throw new PdfEngineError('too-large', 'Viewer slice response exceeded size limit');
                }
                const slice = decodePdfViewerSliceResponse(output);
                const opened = openPdfPageTileSession(options.tileModule, slice);
                sessionEntry = {
                    pageNumber: validated.pageNumber,
                    optionsTail: cacheTail,
                    session: opened,
                };
                tileSession = sessionEntry;
            }
            let pixels: Uint8Array<ArrayBuffer>;
            try {
                pixels = sessionEntry.session.render(validated);
            } catch (error) {
                closeTileSession();
                throw error;
            }
            const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels }, { abortEarly: true });
            if (!parsedResult.success || parsedResult.output.pixels === null) {
                closeTileSession();
                throw new PdfEngineError('native-failure', 'Page tile renderer returned malformed output');
            }
            return parsedResult.output;
        });
    }

    try {
        return await openPdfEngineDocument({
            controller,
            read,
            readTile,
            onPageCleanup(pageNumber) {
                if (tileSession?.pageNumber === pageNumber) {
                    closeTileSession();
                }
            },
            async onCleanup() {
                await serialize(async () => {
                    closeTileSession();
                    blockReader.clear();
                    await closeRustSession();
                });
            },
            onDestroy() {
                return teardown();
            },
        });
    } catch (error) {
        await teardown();
        throw error;
    }
}

type TWorkerQueuedOp =
    | {
          readonly kind: 'query';
          readonly id: number;
          readonly query: TPdfViewerQuery;
          readonly resolve: (value: TPdfViewerData) => void;
          readonly reject: (error: Error) => void;
          cancelled: boolean;
      }
    | {
          readonly kind: 'tile';
          readonly id: number;
          readonly request: TPdfPageTileRequest;
          readonly signal: AbortSignal;
          readonly onAbort: () => void;
          readonly resolve: (value: TPdfPageImageResult) => void;
          readonly reject: (error: Error) => void;
          cancelled: boolean;
      }
    | {
          readonly kind: 'cleanup';
          readonly id: number;
          readonly pageNumber?: number | undefined;
          readonly resolve: () => void;
          readonly reject: (error: Error) => void;
          cancelled: boolean;
      };

interface IWorkerActiveRangeFlight {
    readonly rangeId: number;
    readonly opId: number;
    readonly controller: AbortController;
}

function createWorkerError(message: string, code: TPdfEngineErrorCode | undefined, aborted: boolean | undefined): Error {
    if (aborted) {
        return createAbortError(message);
    }
    return code === undefined ? new PdfEngineError('native-failure', message) : new PdfEngineError(code, message);
}

interface IOpenWorkerDocumentOptions {
    readonly worker: IPdfWorkerLike;
    readonly initMessage: Extract<TPdfEngineWorkerMainToWorkerMessage, { type: 'init-range' | 'init-blob' | 'init-bytes' }>;
    readonly initTransfer?: Transferable[] | undefined;
    readonly range?: IPdfRangeSource | undefined;
    readonly maxRangeBytes?: number | undefined;
    readonly signal?: AbortSignal | undefined;
}

async function openWorkerPdfDocument(options: IOpenWorkerDocumentOptions): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();
    const { worker } = options;
    const controller = new AbortController();
    const { signal: lifetimeSignal } = controller;
    let terminated = false;
    let nextOperationId = 1;
    let activeOp: TWorkerQueuedOp | null = null;
    let activeRange: IWorkerActiveRangeFlight | null = null;
    const pendingQueue: TWorkerQueuedOp[] = [];

    function postToWorker(message: TPdfEngineWorkerMainToWorkerMessage, transfer?: Transferable[]): void {
        if (terminated) {
            return;
        }
        if (transfer && transfer.length > 0) {
            worker.postMessage(message, transfer);
        } else {
            worker.postMessage(message);
        }
    }

    function detachTileAbort(op: TWorkerQueuedOp): void {
        if (op.kind === 'tile') {
            op.signal.removeEventListener('abort', op.onAbort);
        }
    }

    function teardown(reason?: unknown): void {
        if (terminated) {
            return;
        }
        terminated = true;
        const abortError = createAbortError(reason);

        options.signal?.removeEventListener('abort', onParentAbort);
        lifetimeSignal.removeEventListener('abort', onLifetimeAbort);
        worker.removeEventListener('message', onWorkerMessage);
        worker.removeEventListener('error', onWorkerError);
        worker.removeEventListener('messageerror', onWorkerMessageError);

        if (!lifetimeSignal.aborted) {
            controller.abort(abortError);
        }

        const inflightRange = activeRange;
        activeRange = null;
        if (inflightRange !== null && !inflightRange.controller.signal.aborted) {
            inflightRange.controller.abort(abortError);
        }

        const current = activeOp;
        activeOp = null;
        if (current !== null) {
            detachTileAbort(current);
            if (!current.cancelled) {
                current.cancelled = true;
                current.reject(abortError);
            }
        }

        while (pendingQueue.length > 0) {
            const queued = pendingQueue.shift();
            if (queued === undefined) {
                break;
            }
            detachTileAbort(queued);
            if (!queued.cancelled) {
                queued.cancelled = true;
                queued.reject(abortError);
            }
        }

        try {
            worker.postMessage({ type: 'dispose' } satisfies TPdfEngineWorkerMainToWorkerMessage);
        } catch {
            // Worker may already be closed.
        }
        try {
            worker.terminate();
        } catch {
            // Worker may already be terminated.
        }
    }

    function onParentAbort(): void {
        teardown(options.signal?.reason);
    }

    function onLifetimeAbort(): void {
        teardown(lifetimeSignal.reason);
    }

    function pumpQueue(): void {
        if (terminated || activeOp !== null) {
            return;
        }
        while (pendingQueue.length > 0) {
            const next = pendingQueue.shift();
            if (next === undefined) {
                return;
            }
            if (next.cancelled) {
                detachTileAbort(next);
                continue;
            }
            activeOp = next;
            try {
                if (next.kind === 'query') {
                    postToWorker({ type: 'query', id: next.id, query: next.query });
                } else if (next.kind === 'tile') {
                    postToWorker({ type: 'tile', id: next.id, request: next.request });
                } else {
                    postToWorker({
                        type: 'cleanup',
                        id: next.id,
                        ...(next.pageNumber === undefined ? {} : { pageNumber: next.pageNumber }),
                    });
                }
            } catch (error) {
                teardown(error instanceof Error ? error : new PdfEngineError('io', getErrorMessage(error), { cause: error }));
            }
            return;
        }
    }

    async function handleRangeRequest(message: Extract<TPdfEngineWorkerToMainMessage, { type: 'range-request' }>): Promise<void> {
        if (terminated) {
            return;
        }
        const range = options.range;
        const maxRangeBytes = options.maxRangeBytes ?? DEFAULT_MAX_RANGE_BYTES;
        if (
            range === undefined ||
            activeOp === null ||
            activeRange !== null ||
            message.length > maxRangeBytes ||
            message.offset + message.length > range.length
        ) {
            teardown(new PdfEngineError('invalid-request', 'PDF worker sent an invalid or concurrent range request'));
            return;
        }

        const rangeController = new AbortController();
        const flight: IWorkerActiveRangeFlight = {
            rangeId: message.rangeId,
            opId: activeOp.id,
            controller: rangeController,
        };
        activeRange = flight;

        if (activeOp.cancelled) {
            activeRange = null;
            postToWorker({
                type: 'range-result',
                rangeId: message.rangeId,
                ok: false,
                aborted: true,
                error: 'The operation was canceled',
            });
            return;
        }

        try {
            const bytes = await range.readRange(message.offset, message.length, rangeController.signal);
            if (activeRange === flight) {
                activeRange = null;
            }
            if (terminated) {
                return;
            }
            if (rangeController.signal.aborted) {
                postToWorker({
                    type: 'range-result',
                    rangeId: message.rangeId,
                    ok: false,
                    aborted: true,
                    error: getErrorMessage(rangeController.signal.reason) || 'The operation was canceled',
                });
                return;
            }
            if (!(bytes instanceof Uint8Array) || bytes.byteLength !== message.length) {
                postToWorker({
                    type: 'range-result',
                    rangeId: message.rangeId,
                    ok: false,
                    aborted: false,
                    error: 'Range reader returned unexpected byte length',
                });
                return;
            }
            const transferable = toTransferableUint8Array(bytes);
            postToWorker(
                {
                    type: 'range-result',
                    rangeId: message.rangeId,
                    ok: true,
                    data: transferable,
                },
                [transferable.buffer],
            );
        } catch (error) {
            if (activeRange === flight) {
                activeRange = null;
            }
            if (terminated) {
                return;
            }
            const aborted = rangeController.signal.aborted || isAbortError(error);
            postToWorker({
                type: 'range-result',
                rangeId: message.rangeId,
                ok: false,
                aborted,
                error: getErrorMessage(error) || 'Range read failed',
            });
        }
    }

    function onWorkerMessage(event: MessageEvent<unknown>): void {
        if (terminated) {
            return;
        }
        const message = parsePdfEngineWorkerToMainMessage(event.data);
        if (message === null) {
            teardown(new PdfEngineError('invalid-request', 'PDF worker sent an invalid protocol message'));
            return;
        }
        if (message.type === 'range-request') {
            void handleRangeRequest(message);
            return;
        }
        if (message.type === 'query-result') {
            if (activeOp === null || activeOp.kind !== 'query' || activeOp.id !== message.id) {
                teardown(new PdfEngineError('invalid-request', 'PDF worker sent an unexpected query reply'));
                return;
            }
            const op = activeOp;
            activeOp = null;
            if (!op.cancelled) {
                if (!message.ok) {
                    op.reject(createWorkerError(message.error, message.code, message.aborted));
                } else if (!isMatchingPdfViewerDataResult(op.query, message.data)) {
                    op.reject(new PdfEngineError('invalid-request', 'PDF worker returned mismatched viewer data'));
                } else {
                    op.resolve(message.data);
                }
            }
            pumpQueue();
            return;
        }
        if (message.type === 'tile-result') {
            if (activeOp === null || activeOp.kind !== 'tile' || activeOp.id !== message.id) {
                teardown(new PdfEngineError('invalid-request', 'PDF worker sent an unexpected tile reply'));
                return;
            }
            const op = activeOp;
            activeOp = null;
            detachTileAbort(op);
            if (!op.cancelled) {
                if (!message.ok) {
                    op.reject(createWorkerError(message.error, message.code, message.aborted));
                } else if (message.pixels.byteLength !== op.request.width * op.request.height * 4) {
                    op.reject(new PdfEngineError('native-failure', 'PDF worker returned incomplete tile pixels'));
                } else {
                    op.resolve({ pixels: message.pixels });
                }
            }
            pumpQueue();
            return;
        }
        if (activeOp === null || activeOp.kind !== 'cleanup' || activeOp.id !== message.id) {
            teardown(new PdfEngineError('invalid-request', 'PDF worker sent an unexpected cleanup reply'));
            return;
        }
        const op = activeOp;
        activeOp = null;
        if (!op.cancelled) {
            op.resolve();
        }
        pumpQueue();
    }

    function onWorkerError(event: ErrorEvent): void {
        teardown(new PdfEngineError('native-failure', event.message || 'PDF engine worker failed'));
    }

    function onWorkerMessageError(): void {
        teardown(new PdfEngineError('invalid-request', 'PDF engine worker message deserialization failed'));
    }

    options.signal?.addEventListener('abort', onParentAbort, { once: true });
    lifetimeSignal.addEventListener('abort', onLifetimeAbort, { once: true });
    worker.addEventListener('message', onWorkerMessage);
    worker.addEventListener('error', onWorkerError);
    worker.addEventListener('messageerror', onWorkerMessageError);

    function read(query: TPdfViewerQuery): Promise<TPdfViewerData> {
        if (terminated || lifetimeSignal.aborted) {
            return Promise.reject(createAbortError(lifetimeSignal.reason));
        }
        const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, query, { abortEarly: true });
        if (!parsedQuery.success) {
            return Promise.reject(new RangeError('Invalid PDF viewer query'));
        }
        const id = nextOperationId;
        nextOperationId += 1;
        return new Promise<TPdfViewerData>((resolve, reject) => {
            pendingQueue.push({
                kind: 'query',
                id,
                query: parsedQuery.output,
                resolve,
                reject,
                cancelled: false,
            });
            pumpQueue();
        });
    }

    function readTile(request: TPdfPageTileRequest, tileSignal: AbortSignal): Promise<TPdfPageImageResult> {
        if (terminated || lifetimeSignal.aborted) {
            return Promise.reject(createAbortError(lifetimeSignal.reason));
        }
        if (tileSignal.aborted) {
            return Promise.reject(createAbortError(tileSignal.reason));
        }
        const parsedRequest = v.safeParse(PDF_PAGE_TILE_REQUEST_SCHEMA, request, { abortEarly: true });
        if (!parsedRequest.success) {
            return Promise.reject(new RangeError('Invalid PDF page tile request'));
        }
        const id = nextOperationId;
        nextOperationId += 1;
        return new Promise<TPdfPageImageResult>((resolve, reject) => {
            const op: Extract<TWorkerQueuedOp, { kind: 'tile' }> = {
                kind: 'tile',
                id,
                request: parsedRequest.output,
                signal: tileSignal,
                onAbort: () => {
                    if (op.cancelled) {
                        return;
                    }
                    op.cancelled = true;
                    detachTileAbort(op);
                    const abortError = createAbortError(tileSignal.reason);
                    const queuedIndex = pendingQueue.indexOf(op);
                    if (queuedIndex !== -1) {
                        pendingQueue.splice(queuedIndex, 1);
                    } else if (activeOp === op) {
                        postToWorker({ type: 'cancel', id: op.id });
                        if (activeRange !== null && activeRange.opId === op.id && !activeRange.controller.signal.aborted) {
                            activeRange.controller.abort(abortError);
                        }
                    }
                    reject(abortError);
                },
                resolve,
                reject,
                cancelled: false,
            };
            tileSignal.addEventListener('abort', op.onAbort, { once: true });
            pendingQueue.push(op);
            pumpQueue();
        });
    }

    function runCleanup(pageNumber?: number): Promise<void> {
        if (terminated || lifetimeSignal.aborted) {
            return Promise.resolve();
        }
        const id = nextOperationId;
        nextOperationId += 1;
        return new Promise<void>((resolve, reject) => {
            pendingQueue.push({
                kind: 'cleanup',
                id,
                ...(pageNumber === undefined ? {} : { pageNumber }),
                resolve,
                reject,
                cancelled: false,
            });
            pumpQueue();
        });
    }

    try {
        postToWorker(options.initMessage, options.initTransfer);
        return await openPdfEngineDocument({
            controller,
            read,
            readTile,
            onPageCleanup(pageNumber) {
                void runCleanup(pageNumber).catch(() => undefined);
            },
            async onCleanup() {
                if (!terminated && !lifetimeSignal.aborted) {
                    await runCleanup().catch(() => undefined);
                }
            },
            onDestroy() {
                teardown();
            },
        });
    } catch (error) {
        teardown(error);
        throw error;
    }
}

async function materializeRangeBounded(range: IPdfRangeSource, signal: AbortSignal | undefined): Promise<Uint8Array> {
    const maxMaterializeBytes = range.maxMaterializeBytes ?? DEFAULT_MAX_MATERIALIZE_BYTES;
    if (!Number.isSafeInteger(range.length) || range.length < 1) {
        throw new RangeError('PDF range length must be a positive safe integer');
    }
    if (!Number.isSafeInteger(maxMaterializeBytes) || maxMaterializeBytes < 1) {
        throw new RangeError('PDF maxMaterializeBytes must be a positive safe integer');
    }
    if (range.length > maxMaterializeBytes) {
        throw new PdfEngineError(
            'too-large',
            `PDF length (${String(range.length)} bytes) exceeds bounded materialization ceiling (${String(maxMaterializeBytes)} bytes)`,
        );
    }
    const maxRangeBytes = range.maxRangeBytes ?? DEFAULT_MAX_RANGE_BYTES;
    if (!Number.isSafeInteger(maxRangeBytes) || maxRangeBytes < 1) {
        throw new RangeError('PDF maxRangeBytes must be a positive safe integer');
    }
    const effectiveSignal = signal ?? new AbortController().signal;
    const output = new Uint8Array(range.length);
    for (let offset = 0; offset < range.length; offset += maxRangeBytes) {
        effectiveSignal.throwIfAborted();
        const chunkLength = Math.min(maxRangeBytes, range.length - offset);
        const chunk = await awaitWithAbort(range.readRange(offset, chunkLength, effectiveSignal), effectiveSignal);
        if (!(chunk instanceof Uint8Array) || chunk.byteLength !== chunkLength) {
            throw new PdfEngineError('corrupt-xref', 'The document ended before its cross-reference said');
        }
        output.set(chunk, offset);
    }
    return output;
}

function createWorkerFromOptions(options: {
    readonly workerFactory?: (() => IPdfWorkerLike) | undefined;
    readonly workerUrl?: string | URL | undefined;
}): IPdfWorkerLike | null {
    if (options.workerFactory !== undefined) {
        return options.workerFactory();
    }
    if (options.workerUrl !== undefined && typeof Worker === 'function') {
        return new Worker(options.workerUrl, { type: 'module' });
    }
    return null;
}

async function resolveWasmModules(
    readerWasm: TWasmBinarySource,
    tileWasm: TWasmBinarySource,
    signal: AbortSignal | undefined,
): Promise<{ readonly readerModule: WebAssembly.Module; readonly tileModule: WebAssembly.Module }> {
    const [readerModule, tileModule] = await Promise.all([compileWasmBinary(readerWasm, signal), compileWasmBinary(tileWasm, signal)]);
    return { readerModule, tileModule };
}

/**
 * High-level framework-agnostic entry point for opening a PDF document across
 * all three transport tiers:
 * 1. `data: Uint8Array` -> universal synchronous byte host (no JSPI, no Worker required)
 * 2. `blob: Blob` -> Worker `FileReaderSync` host when a worker or `FileReaderSync` is
 *    available (no JSPI needed), falling back to `blob.arrayBuffer()` otherwise
 * 3. `range: IPdfRangeSource` -> WebAssembly JSPI async range host (in-thread or via
 *    `workerFactory`/`workerUrl`), throwing `PdfRangeJspiUnavailableError` when JSPI is
 *    absent unless `range.allowMaterializeFallback: true` is opted into.
 */
export async function openDocument(options: TOpenPdfDocumentOptions): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();

    if (options.data !== undefined) {
        const worker = createWorkerFromOptions(options);
        if (worker !== null) {
            const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
            const transferable = toTransferableUint8Array(options.data);
            return openWorkerPdfDocument({
                worker,
                initMessage: {
                    type: 'init-bytes',
                    data: transferable,
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                    ...(options.password === undefined ? {} : { password: options.password }),
                    ...(options.wasmHighWaterBytes === undefined ? {} : { wasmHighWaterBytes: options.wasmHighWaterBytes }),
                },
                initTransfer: [transferable.buffer],
                signal: options.signal,
            });
        }
        const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
        return openSyncPdfDocument(createBytesSyncSource(options.data), {
            readerModule,
            tileModule,
            password: options.password,
            signal: options.signal,
            wasmHighWaterBytes: options.wasmHighWaterBytes,
        });
    }

    if (options.blob !== undefined) {
        const worker = createWorkerFromOptions(options);
        if (worker !== null) {
            const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
            return openWorkerPdfDocument({
                worker,
                initMessage: {
                    type: 'init-blob',
                    blob: options.blob,
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                    ...(options.password === undefined ? {} : { password: options.password }),
                    ...(options.wasmHighWaterBytes === undefined ? {} : { wasmHighWaterBytes: options.wasmHighWaterBytes }),
                },
                signal: options.signal,
            });
        }
        const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
        const FileReaderSyncCtor = readFileReaderSyncConstructor();
        const source: ISyncByteSource =
            FileReaderSyncCtor !== null
                ? createSyncBlobSource(options.blob, new FileReaderSyncCtor())
                : createBytesSyncSource(new Uint8Array(await awaitWithAbort(options.blob.arrayBuffer(), options.signal)));
        return openSyncPdfDocument(source, {
            readerModule,
            tileModule,
            password: options.password,
            signal: options.signal,
            wasmHighWaterBytes: options.wasmHighWaterBytes,
        });
    }

    const { range } = options;
    const jspi = readWasmJspiApi();
    if (jspi === null) {
        if (range.allowMaterializeFallback !== true) {
            throw new PdfRangeJspiUnavailableError();
        }
        const materialized = await materializeRangeBounded(range, options.signal);
        const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
        return openSyncPdfDocument(createBytesSyncSource(materialized), {
            readerModule,
            tileModule,
            password: options.password,
            signal: options.signal,
            wasmHighWaterBytes: options.wasmHighWaterBytes,
        });
    }

    const maxRangeBytes = range.maxRangeBytes ?? DEFAULT_MAX_RANGE_BYTES;
    const worker = createWorkerFromOptions(options);
    if (worker !== null) {
        const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
        return openWorkerPdfDocument({
            worker,
            initMessage: {
                type: 'init-range',
                length: range.length,
                maxRangeBytes,
                readerWasm: readerModule,
                tileWasm: tileModule,
                ...(options.password === undefined ? {} : { password: options.password }),
                ...(options.wasmHighWaterBytes === undefined ? {} : { wasmHighWaterBytes: options.wasmHighWaterBytes }),
            },
            range,
            maxRangeBytes,
            signal: options.signal,
        });
    }

    const { readerModule, tileModule } = await resolveWasmModules(options.readerWasm, options.tileWasm, options.signal);
    return openJspiRangePdfDocument(range, {
        readerModule,
        tileModule,
        password: options.password,
        signal: options.signal,
        wasmHighWaterBytes: options.wasmHighWaterBytes,
    });
}
