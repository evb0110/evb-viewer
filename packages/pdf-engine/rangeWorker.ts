import * as v from 'valibot';
import {
    PdfEngineError,
    assertNever,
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
    type IAsyncRangeBlockReader,
    type ISyncBlobReaderLike,
    type ISyncByteSource,
} from './rangeBlockCache';
import {
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    isMatchingPdfViewerDataResult,
    type TPdfPageTileRequest,
    type TPdfViewerQuery,
} from './schemas';
import { openPdfPageTileSession, type IPdfPageTileSession } from './tileSession';
import type { TWasmBinarySource } from './types';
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
    requireWasmJspiApi,
    type IWasmJspiApi,
    type IWasmToolAbi,
    type IWasmToolExports,
    type TWasmCallResult,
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
    type IReaderFileRequest,
} from './wire';
import {
    parsePdfEngineWorkerMainToWorkerMessage,
    type TPdfEngineWorkerMainToWorkerMessage,
    type TPdfEngineWorkerToMainMessage,
} from './workerProtocol';

const READER_TOOL_ABI: IWasmToolAbi = {
    prefixes: ['evb_pdf_reader', 'evb_pdf_page_ops'],
    runExport: 'run',
};
const VIEWER_SLICE_MAX_RESPONSE_BYTES = PDF_VIEWER_SLICE_MAX_BYTES + PDF_READER_WIRE.bytesHeader.bytes;
const SLICE_RETAIN_BYTES = 16 * 1024 * 1024;
const INLINE_SLICE_OPTIONS_KEY_MAX_BYTES = 64 * 1024;
const DEFAULT_PAGE_SESSION_IDLE_MS = 30_000;
const DEFAULT_HIGH_WATER_PAGE_SESSION_IDLE_MS = 5_000;

export type TPdfEngineWorkerPostReply = (message: TPdfEngineWorkerToMainMessage, transfer?: Transferable[]) => void;

export interface IPdfEngineWorkerControllerOptions {
    readonly pageSessionIdleTimeoutMs?: number | undefined;
    readonly highWaterPageSessionIdleTimeoutMs?: number | undefined;
}

type TPreparedSliceOptionsKey =
    | { readonly kind: 'bytes'; readonly bytes: Uint8Array }
    | { readonly kind: 'digest'; readonly byteLength: number; readonly sha256: Uint8Array };

interface IPreparedPageSession {
    readonly pageNumber: number;
    readonly optionsKey: TPreparedSliceOptionsKey;
    readonly session: IPdfPageTileSession;
}

interface IPendingRangeRequest {
    readonly rangeId: number;
    readonly expectedLength: number;
    readonly resolve: (bytes: Uint8Array) => void;
    readonly reject: (error: Error) => void;
}

type TActiveSource =
    | { readonly kind: 'sync'; readonly sessionId: number; readonly source: ISyncByteSource }
    | { readonly kind: 'range'; readonly sessionId: number; readonly reader: IAsyncRangeBlockReader };

type TPrepareSessionResult =
    | { readonly status: 'ready'; readonly entry: IPreparedPageSession }
    | { readonly status: 'aborted' }
    | { readonly status: 'expired' }
    | { readonly status: 'failed'; readonly error: Error; readonly code: TPdfEngineErrorCode };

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

function sliceOptionsKeysEqual(left: TPreparedSliceOptionsKey, right: TPreparedSliceOptionsKey): boolean {
    if (left.kind !== right.kind) {
        return false;
    }
    if (left.kind === 'bytes' && right.kind === 'bytes') {
        return bytesEqual(left.bytes, right.bytes);
    }
    if (left.kind === 'digest' && right.kind === 'digest') {
        return left.byteLength === right.byteLength && bytesEqual(left.sha256, right.sha256);
    }
    return false;
}

function createSliceOptionsKey(tail: Uint8Array): TPreparedSliceOptionsKey | Promise<TPreparedSliceOptionsKey> {
    if (tail.byteLength <= INLINE_SLICE_OPTIONS_KEY_MAX_BYTES) {
        return { kind: 'bytes', bytes: tail };
    }
    if (typeof crypto !== 'undefined' && typeof crypto.subtle?.digest === 'function') {
        return crypto.subtle.digest('SHA-256', toTransferableUint8Array(tail)).then((buffer) => ({
            kind: 'digest',
            byteLength: tail.byteLength,
            sha256: new Uint8Array(buffer),
        }));
    }
    return { kind: 'bytes', bytes: tail };
}

function extractInvalidRequestMeta(raw: unknown): { readonly type: 'query' | 'tile'; readonly id: number } | null {
    if (typeof raw !== 'object' || raw === null) {
        return null;
    }
    const type = Reflect.get(raw, 'type');
    const id = Reflect.get(raw, 'id');
    if ((type === 'query' || type === 'tile') && typeof id === 'number' && Number.isSafeInteger(id) && id >= 1) {
        return { type, id };
    }
    return null;
}

/**
 * Dedicated Worker controller supporting all three PDF input tiers:
 * - `init-bytes`: synchronous in-memory `Uint8Array`
 * - `init-blob`: synchronous `FileReaderSync` over `Blob.slice` (no JSPI needed)
 * - `init-range`: asynchronous range reads via WebAssembly JSPI
 *
 * Uses monotonic per-document session IDs (`RT-02`), explicitly closes Rust
 * viewer sessions when switching/disposing documents, and resets the WASM
 * instance on any trap.
 */
export function createPdfEngineWorkerController(postReply: TPdfEngineWorkerPostReply, options?: IPdfEngineWorkerControllerOptions) {
    const pageSessionIdleTimeoutMs = options?.pageSessionIdleTimeoutMs ?? DEFAULT_PAGE_SESSION_IDLE_MS;
    const highWaterPageSessionIdleTimeoutMs = options?.highWaterPageSessionIdleTimeoutMs ?? DEFAULT_HIGH_WATER_PAGE_SESSION_IDLE_MS;

    let disposed = false;
    let nextSessionId = 1;
    let nextRangeId = 1;
    let highWaterBytes = DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES;
    let readerModule: WebAssembly.Module | null = null;
    let tileModule: WebAssembly.Module | null = null;
    let syncTool: IWasmToolExports | null = null;
    let jspiTool: IWasmToolExports | null = null;
    let jspiApi: IWasmJspiApi | null = null;
    let activeSource: TActiveSource | null = null;
    let activePassword: string | undefined = undefined;
    let activeHostError: unknown = undefined;
    let pendingRange: IPendingRangeRequest | null = null;
    let activeOperationId: number | null = null;
    const cancelledIds = new Set<number>();
    let queueTail: Promise<void> = Promise.resolve();
    let sessionEpoch = 0;
    let preparedPageSession: IPreparedPageSession | null = null;
    let pageSessionIdleTimer: ReturnType<typeof setTimeout> | null = null;

    function allocateSessionId(): number {
        const id = nextSessionId;
        nextSessionId = nextSessionId >= 0xffff_ffff ? 1 : nextSessionId + 1;
        return id;
    }

    function clearPageSessionIdleTimer(): void {
        if (pageSessionIdleTimer !== null) {
            clearTimeout(pageSessionIdleTimer);
            pageSessionIdleTimer = null;
        }
    }

    function disposePreparedPageSession(): void {
        clearPageSessionIdleTimer();
        sessionEpoch += 1;
        const current = preparedPageSession;
        preparedPageSession = null;
        if (current !== null) {
            current.session.close();
        }
    }

    function armPageSessionIdleTimer(entry: IPreparedPageSession): void {
        clearPageSessionIdleTimer();
        if (disposed || preparedPageSession !== entry || entry.session.closed) {
            return;
        }
        const memory = entry.session.memory;
        const highWater = memory !== null && exceedsWasmMemoryHighWater(memory, highWaterBytes);
        const delayMs = highWater ? highWaterPageSessionIdleTimeoutMs : pageSessionIdleTimeoutMs;
        if (delayMs === 0) {
            disposePreparedPageSession();
            return;
        }
        if (!Number.isFinite(delayMs) || delayMs < 0) {
            return;
        }
        const timer = setTimeout(() => {
            pageSessionIdleTimer = null;
            if (preparedPageSession === entry) {
                disposePreparedPageSession();
            }
        }, delayMs);
        if (typeof timer === 'object' && timer !== null && 'unref' in timer && typeof timer.unref === 'function') {
            timer.unref();
        }
        pageSessionIdleTimer = timer;
    }

    function requestRangeFromParent(offset: number, length: number): Promise<Uint8Array> {
        if (disposed) {
            return Promise.reject(createAbortError('PDF engine worker was disposed'));
        }
        if (pendingRange !== null) {
            return Promise.reject(new Error('Concurrent range request is forbidden'));
        }
        const rangeId = nextRangeId;
        nextRangeId += 1;
        return new Promise<Uint8Array>((resolve, reject) => {
            pendingRange = {
                rangeId,
                expectedLength: length,
                resolve,
                reject,
            };
            postReply({
                type: 'range-request',
                rangeId,
                offset,
                length,
            });
        });
    }

    function recordReadOnlyViolation(message: string): number {
        activeHostError ??= new PdfEngineError('invalid-request', message);
        return -1;
    }

    function createSyncHostImports(getMemory: () => WebAssembly.Memory): WebAssembly.Imports {
        return {
            evb_host: {
                evb_host_source_len: (sourceIndex: number) =>
                    sourceIndex === 0 && activeSource?.kind === 'sync' ? activeSource.source.size : -1,
                evb_host_source_read: (sourceIndex: number, offset: number, pointer: number, len: number) => {
                    if (sourceIndex !== 0 || activeSource?.kind !== 'sync') {
                        activeHostError ??= new PdfEngineError('invalid-request', 'Invalid PDF source index');
                        return -1;
                    }
                    const byteLength = len >>> 0;
                    if (byteLength === 0) {
                        return 0;
                    }
                    try {
                        const target = getCheckedWasmMemoryView(getMemory(), pointer, byteLength, 'PDF worker sync read');
                        activeSource.source.read(target, offset);
                        return 0;
                    } catch (error) {
                        activeHostError ??= error;
                        return -1;
                    }
                },
                evb_host_source_copy: () => recordReadOnlyViolation('A PDF reader copies nothing'),
                evb_host_sink_write: () => recordReadOnlyViolation('A PDF reader writes nothing'),
                evb_host_sink_read: () => recordReadOnlyViolation('A PDF reader reads no sink'),
                evb_host_random_fill: (pointer: number, len: number) => fillCheckedWasmCryptoRandom(getMemory, pointer, len),
            },
        };
    }

    function createJspiHostImports(getMemory: () => WebAssembly.Memory, jspi: IWasmJspiApi): WebAssembly.Imports {
        const readImport = new jspi.Suspending(
            async (sourceIndex: number, offset: number, pointer: number, len: number): Promise<number> => {
                if (activeOperationId !== null && cancelledIds.has(activeOperationId)) {
                    activeHostError ??= createAbortError();
                    return -1;
                }
                if (sourceIndex !== 0 || activeSource?.kind !== 'range') {
                    activeHostError ??= new PdfEngineError('invalid-request', 'Invalid PDF range source index');
                    return -1;
                }
                const reader = activeSource.reader;
                const byteLength = len >>> 0;
                if (byteLength === 0) {
                    return 0;
                }
                try {
                    getCheckedWasmMemoryView(getMemory(), pointer, byteLength, 'PDF worker range read');
                    await reader.read(offset, byteLength, (chunk, destOffset) => {
                        // Re-acquire linear memory after each suspension point.
                        getCheckedWasmMemoryView(getMemory(), pointer, byteLength, 'PDF worker range read')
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

        return {
            evb_host: {
                evb_host_source_len: (sourceIndex: number) =>
                    sourceIndex === 0 && activeSource?.kind === 'range' ? activeSource.reader.size : -1,
                evb_host_source_read: readImport as WebAssembly.ImportValue,
                evb_host_source_copy: () => recordReadOnlyViolation('A range PDF read copies nothing'),
                evb_host_sink_write: () => recordReadOnlyViolation('A range PDF read writes nothing'),
                evb_host_sink_read: () => recordReadOnlyViolation('A range PDF read reads no sink'),
                evb_host_random_fill: (pointer: number, len: number) => fillCheckedWasmCryptoRandom(getMemory, pointer, len),
            },
        };
    }

    function ensureSyncTool(): IWasmToolExports {
        if (syncTool !== null) {
            return syncTool;
        }
        if (readerModule === null) {
            throw new PdfEngineError('invalid-request', 'PDF reader WASM module is not initialized');
        }
        let memory: WebAssembly.Memory | null = null;
        const tool = instantiateWasmTool(
            readerModule,
            READER_TOOL_ABI,
            createSyncHostImports(() => {
                if (memory === null) {
                    throw new Error('WASM memory is not initialized');
                }
                return memory;
            }),
        );
        if (tool === null) {
            throw new PdfEngineError('native-failure', 'Incompatible PDF reader WASM module');
        }
        memory = tool.memory;
        syncTool = tool;
        return tool;
    }

    function ensureJspiTool(): { readonly tool: IWasmToolExports; readonly jspi: IWasmJspiApi } {
        const jspi = (jspiApi ??= requireWasmJspiApi());
        if (jspiTool !== null) {
            return { tool: jspiTool, jspi };
        }
        if (readerModule === null) {
            throw new PdfEngineError('invalid-request', 'PDF reader WASM module is not initialized');
        }
        let memory: WebAssembly.Memory | null = null;
        const tool = instantiateWasmTool(
            readerModule,
            READER_TOOL_ABI,
            createJspiHostImports(() => {
                if (memory === null) {
                    throw new Error('WASM memory is not initialized');
                }
                return memory;
            }, jspi),
        );
        if (tool === null) {
            throw new PdfEngineError('native-failure', 'Incompatible PDF reader WASM module');
        }
        memory = tool.memory;
        jspiTool = tool;
        return { tool, jspi };
    }

    async function closeCurrentRustSession(): Promise<void> {
        const current = activeSource;
        if (current === null) {
            return;
        }
        const closeFrame = buildCloseViewerSessionFrame(current.sessionId);
        const limits = {
            label: 'PDF reader',
            maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
            maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
        };
        if (current.kind === 'sync' && syncTool !== null) {
            try {
                callWasmTool(syncTool, limits, closeFrame);
            } catch {
                syncTool = null;
            }
        } else if (current.kind === 'range' && jspiTool !== null && jspiApi !== null) {
            try {
                await callWasmToolJspi(jspiTool, jspiApi, limits, closeFrame);
            } catch {
                jspiTool = null;
            }
        }
    }

    async function runReaderFileRequest(
        request: IReaderFileRequest,
        requestOptions?: { readonly scrubPayload?: boolean | undefined },
    ): Promise<TWasmCallResult> {
        const source = activeSource;
        if (source === null) {
            return {
                status: 'failed',
                error: { code: 'invalid-request', message: 'PDF engine worker is not initialized' },
            };
        }
        const frame = buildReaderFileRequestFrame({
            ...request,
            sessionId: source.sessionId,
        });
        const scrubPayload = requestOptions?.scrubPayload === true;
        const payloadBytes = request.payload?.byteLength ?? 0;
        const scrubRange = scrubPayload && payloadBytes > 0 ? { offset: frame.byteLength - payloadBytes, length: payloadBytes } : undefined;
        const limits = {
            label: 'PDF reader',
            maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
            maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
        };
        activeHostError = undefined;
        if (source.kind === 'sync') {
            const tool = ensureSyncTool();
            try {
                const result = callWasmTool(tool, limits, frame, {
                    ...(scrubRange === undefined ? {} : { scrubRange }),
                    afterRun: () => {
                        if (activeHostError !== undefined) {
                            throw activeHostError;
                        }
                    },
                });
                if (
                    exceedsWasmMemoryHighWater(tool.memory, highWaterBytes) ||
                    (request.operation === PDF_READER_WIRE.operationReadViewerSlice && tool.memory.buffer.byteLength > SLICE_RETAIN_BYTES)
                ) {
                    syncTool = null;
                }
                return result;
            } catch (error) {
                if (isWasmRuntimeError(error)) {
                    syncTool = null;
                    return {
                        status: 'failed',
                        error: { code: 'too-large', message: `PDF reader ran out of memory: ${getErrorMessage(error)}` },
                    };
                }
                throw error;
            } finally {
                if (scrubPayload) {
                    frame.fill(0);
                }
                activeHostError = undefined;
            }
        }
        const { tool, jspi } = ensureJspiTool();
        try {
            const result = await callWasmToolJspi(tool, jspi, limits, frame, {
                ...(scrubRange === undefined ? {} : { scrubRange }),
                afterRun: () => {
                    if (activeHostError !== undefined) {
                        throw activeHostError;
                    }
                },
            });
            if (
                exceedsWasmMemoryHighWater(tool.memory, highWaterBytes) ||
                (request.operation === PDF_READER_WIRE.operationReadViewerSlice && tool.memory.buffer.byteLength > SLICE_RETAIN_BYTES)
            ) {
                jspiTool = null;
            }
            return result;
        } catch (error) {
            if (isWasmRuntimeError(error)) {
                jspiTool = null;
                return {
                    status: 'failed',
                    error: { code: 'too-large', message: `PDF reader ran out of memory: ${getErrorMessage(error)}` },
                };
            }
            throw error;
        } finally {
            if (scrubPayload) {
                frame.fill(0);
            }
            activeHostError = undefined;
        }
    }

    function postOperationFailure(
        type: 'query-result' | 'tile-result',
        id: number,
        error: unknown,
        explicitCode?: TPdfEngineErrorCode,
    ): void {
        const aborted = isAbortError(error);
        const code = explicitCode ?? (error instanceof PdfEngineError ? error.code : undefined);
        postReply({
            type,
            id,
            ok: false,
            error: getErrorMessage(error) || 'PDF engine worker operation failed',
            ...(code === undefined ? {} : { code }),
            ...(aborted ? { aborted: true } : {}),
        });
    }

    async function handleQuery(id: number, query: TPdfViewerQuery): Promise<void> {
        if (disposed) {
            return;
        }
        if (activeSource === null) {
            postOperationFailure('query-result', id, new PdfEngineError('invalid-request', 'PDF engine worker is not initialized'));
            return;
        }
        try {
            const scrubPayload = activePassword !== undefined;
            const payload = encodePdfViewerQueryPayload(query, activePassword);
            let result: TWasmCallResult;
            try {
                result = await runReaderFileRequest(
                    {
                        operation: PDF_READER_WIRE.operationReadViewerData,
                        sourceCount: 1,
                        payload,
                    },
                    scrubPayload ? { scrubPayload: true } : undefined,
                );
            } finally {
                if (scrubPayload) {
                    payload.fill(0);
                }
            }
            if (disposed) {
                return;
            }
            if (cancelledIds.has(id)) {
                postOperationFailure('query-result', id, createAbortError());
                return;
            }
            if (result.status === 'failed') {
                postOperationFailure('query-result', id, createPdfEngineErrorFromEnvelope(result.error), result.error.code);
                return;
            }
            const json = parseViewerDataJsonFrame(result.output);
            if (!json.ok) {
                postOperationFailure('query-result', id, new PdfEngineError('invalid-request', 'PDF reader returned malformed output'));
                return;
            }
            const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, json.value, { abortEarly: true });
            if (!parsed.success || !isMatchingPdfViewerDataResult(query, parsed.output)) {
                postOperationFailure('query-result', id, new PdfEngineError('invalid-request', 'PDF reader returned malformed output'));
                return;
            }
            postReply({
                type: 'query-result',
                id,
                ok: true,
                data: parsed.output,
            });
        } catch (error) {
            if (!disposed) {
                postOperationFailure('query-result', id, error);
            }
        }
    }

    async function preparePageSession(
        id: number,
        pageNumber: number,
        tail: Uint8Array,
        optionsKey: TPreparedSliceOptionsKey,
        scrubPayload: boolean,
    ): Promise<TPrepareSessionResult> {
        disposePreparedPageSession();
        const loadEpoch = sessionEpoch;

        let result: TWasmCallResult;
        try {
            result = await runReaderFileRequest(
                {
                    operation: PDF_READER_WIRE.operationReadViewerSlice,
                    sourceCount: 1,
                    pages: [pageNumber],
                    payload: tail,
                },
                scrubPayload ? { scrubPayload: true } : undefined,
            );
        } catch (error) {
            if (disposed) {
                return { status: 'expired' };
            }
            throw error;
        } finally {
            if (scrubPayload) {
                tail.fill(0);
            }
        }
        if (cancelledIds.has(id)) {
            return { status: 'aborted' };
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            return { status: 'expired' };
        }
        if (result.status === 'failed') {
            return { status: 'failed', error: createPdfEngineErrorFromEnvelope(result.error), code: result.error.code };
        }
        if (result.output.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
            return {
                status: 'failed',
                error: new PdfEngineError('too-large', 'Viewer slice response exceeded size limit'),
                code: 'too-large',
            };
        }
        let slice: Uint8Array;
        try {
            slice = decodePdfViewerSliceResponse(result.output);
        } catch (error) {
            const code = error instanceof PdfEngineError ? error.code : 'invalid-request';
            return { status: 'failed', error: error instanceof Error ? error : new PdfEngineError(code, getErrorMessage(error)), code };
        }
        if (tileModule === null) {
            return {
                status: 'failed',
                error: new PdfEngineError('invalid-request', 'PDF tile WASM module is not initialized'),
                code: 'invalid-request',
            };
        }
        let session: IPdfPageTileSession;
        try {
            session = openPdfPageTileSession(tileModule, slice);
        } catch (error) {
            const code: TPdfEngineErrorCode =
                error instanceof PdfEngineError ? error.code : isWasmRuntimeError(error) ? 'too-large' : 'native-failure';
            return {
                status: 'failed',
                error: new PdfEngineError(code, `Page tile rendering failed: ${getErrorMessage(error)}`, { cause: error }),
                code,
            };
        }
        if (cancelledIds.has(id)) {
            session.close();
            return { status: 'aborted' };
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            session.close();
            return { status: 'expired' };
        }
        const entry: IPreparedPageSession = {
            pageNumber,
            optionsKey,
            session,
        };
        preparedPageSession = entry;
        return { status: 'ready', entry };
    }

    async function handleTile(id: number, request: TPdfPageTileRequest): Promise<void> {
        if (disposed) {
            return;
        }
        if (activeSource === null) {
            postOperationFailure('tile-result', id, new PdfEngineError('invalid-request', 'PDF engine worker is not initialized'));
            return;
        }
        try {
            const cacheTail = encodePdfViewerSliceOptions(request);
            const maybeKey = createSliceOptionsKey(cacheTail);
            const optionsKey = maybeKey instanceof Promise ? await maybeKey : maybeKey;
            if (disposed) {
                return;
            }
            if (cancelledIds.has(id)) {
                postOperationFailure('tile-result', id, createAbortError());
                return;
            }

            let entry = preparedPageSession;
            if (
                entry !== null &&
                !entry.session.closed &&
                entry.pageNumber === request.pageNumber &&
                sliceOptionsKeysEqual(entry.optionsKey, optionsKey)
            ) {
                clearPageSessionIdleTimer();
            } else {
                const scrubPayload = activePassword !== undefined;
                const requestTail = scrubPayload ? encodePdfViewerSliceOptions(request, activePassword) : cacheTail;
                const prepared = await preparePageSession(id, request.pageNumber, requestTail, optionsKey, scrubPayload);
                if (prepared.status === 'expired' || disposed) {
                    if (!disposed) {
                        postOperationFailure('tile-result', id, createAbortError('Page tile load expired'));
                    }
                    return;
                }
                if (prepared.status === 'aborted') {
                    postOperationFailure('tile-result', id, createAbortError());
                    return;
                }
                if (prepared.status === 'failed') {
                    postOperationFailure('tile-result', id, prepared.error, prepared.code);
                    return;
                }
                entry = prepared.entry;
            }

            let pixels: Uint8Array<ArrayBuffer>;
            try {
                pixels = entry.session.render(request);
            } catch (error) {
                disposePreparedPageSession();
                const code: TPdfEngineErrorCode =
                    error instanceof PdfEngineError ? error.code : isWasmRuntimeError(error) ? 'too-large' : 'native-failure';
                postOperationFailure(
                    'tile-result',
                    id,
                    new PdfEngineError(code, `Page tile rendering failed: ${getErrorMessage(error)}`, { cause: error }),
                    code,
                );
                return;
            }

            const expectedBytes = request.width * request.height * 4;
            if (!(pixels instanceof Uint8Array) || pixels.byteLength !== expectedBytes) {
                disposePreparedPageSession();
                postOperationFailure(
                    'tile-result',
                    id,
                    new PdfEngineError('invalid-request', 'Page tile renderer returned malformed output'),
                );
                return;
            }
            const transferable = toTransferableUint8Array(pixels);
            const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels: transferable }, { abortEarly: true });
            if (!parsedResult.success || parsedResult.output.pixels === null) {
                disposePreparedPageSession();
                postOperationFailure(
                    'tile-result',
                    id,
                    new PdfEngineError('invalid-request', 'Page tile renderer returned malformed output'),
                );
                return;
            }
            armPageSessionIdleTimer(entry);
            postReply(
                {
                    type: 'tile-result',
                    id,
                    ok: true,
                    pixels: transferable,
                },
                [transferable.buffer],
            );
        } catch (error) {
            if (!disposed) {
                postOperationFailure('tile-result', id, error);
            }
        }
    }

    async function loadModules(readerSource: TWasmBinarySource, tileSource: TWasmBinarySource, customHighWater?: number): Promise<void> {
        highWaterBytes = customHighWater ?? DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES;
        const [compiledReader, compiledTile] = await Promise.all([compileWasmBinary(readerSource), compileWasmBinary(tileSource)]);
        if (readerModule !== compiledReader) {
            syncTool = null;
            jspiTool = null;
        }
        readerModule = compiledReader;
        tileModule = compiledTile;
    }

    async function resetActiveSource(): Promise<void> {
        disposePreparedPageSession();
        await closeCurrentRustSession();
        if (activeSource?.kind === 'sync') {
            activeSource.source.close?.();
        } else if (activeSource?.kind === 'range') {
            activeSource.reader.clear();
        }
        activeSource = null;
        activePassword = undefined;
    }

    async function processQueuedMessage(
        message: Exclude<TPdfEngineWorkerMainToWorkerMessage, { type: 'range-result' | 'cancel' | 'dispose' }>,
    ): Promise<void> {
        if (disposed) {
            return;
        }
        switch (message.type) {
            case 'init-range': {
                await resetActiveSource();
                await loadModules(message.readerWasm, message.tileWasm, message.wasmHighWaterBytes);
                activePassword = message.password;
                activeSource = {
                    kind: 'range',
                    sessionId: allocateSessionId(),
                    reader: createAsyncRangeBlockReader({
                        totalLength: message.length,
                        maxRangeBytes: message.maxRangeBytes,
                        fetchRange: requestRangeFromParent,
                    }),
                };
                return;
            }
            case 'init-blob': {
                await resetActiveSource();
                await loadModules(message.readerWasm, message.tileWasm, message.wasmHighWaterBytes);
                const FileReaderSyncCtor = readFileReaderSyncConstructor();
                const source: ISyncByteSource =
                    FileReaderSyncCtor !== null
                        ? createSyncBlobSource(message.blob, new FileReaderSyncCtor())
                        : createBytesSyncSource(new Uint8Array(await message.blob.arrayBuffer()));
                activePassword = message.password;
                activeSource = {
                    kind: 'sync',
                    sessionId: allocateSessionId(),
                    source,
                };
                return;
            }
            case 'init-bytes': {
                await resetActiveSource();
                await loadModules(message.readerWasm, message.tileWasm, message.wasmHighWaterBytes);
                activePassword = message.password;
                activeSource = {
                    kind: 'sync',
                    sessionId: allocateSessionId(),
                    source: createBytesSyncSource(message.data),
                };
                return;
            }
            case 'cleanup': {
                if (message.pageNumber === undefined || preparedPageSession?.pageNumber === message.pageNumber) {
                    disposePreparedPageSession();
                }
                if (message.pageNumber === undefined) {
                    if (activeSource?.kind === 'sync') {
                        activeSource.source.clearCache?.();
                    } else if (activeSource?.kind === 'range') {
                        activeSource.reader.clear();
                    }
                    await closeCurrentRustSession();
                }
                postReply({ type: 'cleanup-result', id: message.id, ok: true });
                return;
            }
            case 'query': {
                if (cancelledIds.delete(message.id)) {
                    postOperationFailure('query-result', message.id, createAbortError());
                    return;
                }
                activeOperationId = message.id;
                try {
                    await handleQuery(message.id, message.query);
                } finally {
                    activeOperationId = null;
                    cancelledIds.delete(message.id);
                }
                return;
            }
            case 'tile': {
                if (cancelledIds.delete(message.id)) {
                    postOperationFailure('tile-result', message.id, createAbortError());
                    return;
                }
                activeOperationId = message.id;
                try {
                    await handleTile(message.id, message.request);
                } finally {
                    activeOperationId = null;
                    cancelledIds.delete(message.id);
                }
                return;
            }
            default:
                assertNever(message);
        }
    }

    function dispose(): void {
        if (disposed) {
            return;
        }
        disposed = true;
        disposePreparedPageSession();
        const pending = pendingRange;
        pendingRange = null;
        if (pending !== null) {
            pending.reject(createAbortError('PDF engine worker was disposed'));
        }
        const current = activeSource;
        if (current?.kind === 'sync' && syncTool !== null) {
            try {
                callWasmTool(
                    syncTool,
                    {
                        label: 'PDF reader',
                        maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
                        maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
                    },
                    buildCloseViewerSessionFrame(current.sessionId),
                );
            } catch {
                // Dropping the instance releases linear memory even if close fails.
            }
            current.source.close?.();
        } else if (current?.kind === 'range') {
            current.reader.clear();
        }
        activeSource = null;
        activePassword = undefined;
        syncTool = null;
        jspiTool = null;
        readerModule = null;
        tileModule = null;
    }

    function handleRangeResult(message: Extract<TPdfEngineWorkerMainToWorkerMessage, { type: 'range-result' }>): void {
        const current = pendingRange;
        if (current === null) {
            return;
        }
        pendingRange = null;
        if (current.rangeId !== message.rangeId) {
            current.reject(new Error('Mismatched PDF range response'));
            return;
        }
        if (!message.ok) {
            current.reject(message.aborted ? createAbortError(message.error) : new PdfEngineError('io', message.error));
            return;
        }
        if (message.data.byteLength !== current.expectedLength) {
            current.reject(new PdfEngineError('corrupt-xref', 'The document ended before its cross-reference said'));
            return;
        }
        current.resolve(message.data);
    }

    return {
        handleMessage(raw: unknown): Promise<void> {
            if (disposed) {
                return Promise.resolve();
            }
            const parsed = parsePdfEngineWorkerMainToWorkerMessage(raw);
            if (parsed === null) {
                const invalidMeta = extractInvalidRequestMeta(raw);
                if (invalidMeta !== null) {
                    postOperationFailure(
                        invalidMeta.type === 'query' ? 'query-result' : 'tile-result',
                        invalidMeta.id,
                        new PdfEngineError('invalid-request', 'Invalid PDF engine worker message'),
                        'invalid-request',
                    );
                }
                return Promise.resolve();
            }
            if (parsed.type === 'range-result') {
                handleRangeResult(parsed);
                return Promise.resolve();
            }
            if (parsed.type === 'cancel') {
                cancelledIds.add(parsed.id);
                return Promise.resolve();
            }
            if (parsed.type === 'dispose') {
                dispose();
                return Promise.resolve();
            }
            const next = queueTail.then(() => processQueuedMessage(parsed));
            queueTail = next.catch(() => undefined);
            return next;
        },
        dispose,
    };
}

// Auto-bind only when executed directly inside a dedicated Web Worker global scope.
function bindDedicatedWorkerScope(): void {
    const workerGlobalScopeCtor: unknown = Reflect.get(globalThis, 'WorkerGlobalScope');
    if (
        typeof self === 'undefined' ||
        typeof workerGlobalScopeCtor !== 'function' ||
        !(self instanceof (workerGlobalScopeCtor as new () => object))
    ) {
        return;
    }
    const postMessageFn: unknown = Reflect.get(self, 'postMessage');
    const addEventListenerFn: unknown = Reflect.get(self, 'addEventListener');
    if (typeof postMessageFn !== 'function' || typeof addEventListenerFn !== 'function') {
        return;
    }
    const postToParent = postMessageFn.bind(self) as (message: unknown, transfer?: Transferable[]) => void;
    const addListener = addEventListenerFn.bind(self) as (type: 'message', listener: (event: MessageEvent<unknown>) => void) => void;
    const controller = createPdfEngineWorkerController((message, transfer) => {
        if (transfer && transfer.length > 0) {
            postToParent(message, transfer);
        } else {
            postToParent(message);
        }
    });
    addListener('message', (event) => {
        void controller.handleMessage(event.data);
    });
}

bindDedicatedWorkerScope();
