import '@app/platform/legacyBrowserBuiltins';
import { loadPdfTileWasm } from '@app/platform/browser-api/loadPdfTileWasm';
import { createAsyncRangeBlockReader, type IAsyncRangeBlockReader } from '@app/platform/browser-api/rangePdfBlockCache';
import {
    createRangePdfAbortError,
    isAbortLikeError,
    parseRangePdfMainToWorkerMessage,
    requireWasmJspiApi,
    type IWasmJspiApi,
    type TRangePdfMainToWorkerMessage,
    type TRangePdfWorkerToMainMessage,
} from '@app/platform/browser-api/rangePdfProtocol';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { exceedsWasmMemoryHighWater, handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import { createNativeWasmToolLoader, type INativeWasmTool } from '@app/platform/browser/nativeWasmTool';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { getErrorMessage } from '@app/utils/error';
import { readEngineEvent } from '@contracts/engine';
import type { PdfOptions, Request as TEngineRequest } from '@contracts/engine.generated';
import {
    NATIVE_ERROR_CODES,
    NATIVE_ERROR_ENVELOPE_SCHEMA,
    type INativeErrorEnvelope,
    type TNativeErrorCode,
} from '@contracts/nativeErrors';
import { PDF_PAGE_IMAGE_RESULT_SCHEMA, PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest } from '@contracts/pdfPageImage';
import { isMatchingPdfViewerDataResult, PDF_VIEWER_DATA_SCHEMA, type TPdfViewerQuery } from '@contracts/pdfViewerData';
import { isOneOf } from '@contracts/runtimeGuards';
import { decodeSerializableErrorEnvelope } from '@contracts/serializableError';
import {
    PDF_READER_WIRE,
    buildReaderFileRequestFrame,
    decodePdfViewerSliceResponse,
    encodePdfViewerSliceOptions,
    fillCheckedWasmCryptoRandom,
    getCheckedWasmMemoryView,
    isWasmRuntimeError,
    openPdfPageTileSession,
    parseViewerDataJsonFrame,
    type IPdfPageTileSession,
    type IReaderFileRequest,
} from 'evb-pdf-rs';
import * as v from 'valibot';

const PDF_READER_WASM_PATH = browserWasmPath('evb-pdf-reader.wasm');
const ENGINE_WASM_PATH = browserWasmPath('evb-engine.wasm');
const READER_TOOL_LABEL = 'range PDF reader';
const ENGINE_TOOL_LABEL = 'range PDF engine';
const SLICE_RETAIN_BYTES = 48 * 1024 * 1024;
const VIEWER_SLICE_MAX_RESPONSE_BYTES = PDF_VIEWER_SLICE_MAX_BYTES + PDF_READER_WIRE.bytesHeader.bytes;
const ENGINE_MAX_REQUEST_BYTES = 64 * 1024 * 1024;
const ENGINE_MAX_OUTPUT_BYTES = 128 * 1024 * 1024;
const INLINE_SLICE_OPTIONS_KEY_MAX_BYTES = 64 * 1024;
const DEFAULT_PAGE_SESSION_IDLE_MS = 30_000;
const DEFAULT_HIGH_WATER_PAGE_SESSION_IDLE_MS = 5_000;

type TRangePdfWorkerPostReply = (message: TRangePdfWorkerToMainMessage, transfer?: Transferable[]) => void;

type TJspiCallResult = { status: 'succeeded'; output: Uint8Array<ArrayBuffer> } | { status: 'failed'; error: INativeErrorEnvelope };

type TEngineOperationResult =
    { status: 'succeeded'; data: unknown; output: Uint8Array<ArrayBuffer> | null } | { status: 'failed'; error: INativeErrorEnvelope };

type TPreparedSliceOptionsKey =
    | { readonly kind: 'bytes'; readonly bytes: Uint8Array }
    | { readonly kind: 'digest'; readonly byteLength: number; readonly sha256: Uint8Array };

interface IPreparedPageSession {
    readonly pageNumber: number;
    readonly optionsKey: TPreparedSliceOptionsKey;
    readonly session: IPdfPageTileSession;
}

type TPrepareSessionResult =
    | { readonly status: 'ready'; readonly entry: IPreparedPageSession }
    | { readonly status: 'aborted' }
    | { readonly status: 'expired' }
    | { readonly status: 'failed'; readonly error: Error; readonly code: TNativeErrorCode };

export interface IRangePdfWorkerControllerOptions {
    readonly pageSessionIdleTimeoutMs?: number | undefined;
    readonly highWaterPageSessionIdleTimeoutMs?: number | undefined;
}

export interface IRangePdfPageSessionStats {
    readonly active: boolean;
    readonly pageNumber: number | null;
    readonly linearMemoryBytes: number;
    readonly readerLinearMemoryBytes: number;
    readonly opens: number;
    readonly hits: number;
    readonly misses: number;
    readonly disposes: number;
    readonly expiredLoads: number;
}

interface IPendingRangeRequest {
    readonly rangeId: number;
    readonly expectedLength: number;
    readonly resolve: (bytes: Uint8Array) => void;
    readonly reject: (error: Error) => void;
}

interface IEngineScratchFile {
    chunks: Uint8Array[];
    byteLength: number;
}

interface IEngineScratchState {
    readonly handles: Map<string, number>;
    readonly files: Map<number, IEngineScratchFile>;
    nextHandle: number;
    sliceTooLarge: boolean;
}

function readToolErrorEnvelope(tool: INativeWasmTool, label: string, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0 ? null : new TextDecoder().decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, label).slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, { allowBareJsonString: true }) ?? {
            code: 'native-failure',
            message: encoded ?? `${label} failed with result code ${resultCode}`,
        }
    );
}

function extractInvalidRequestMeta(raw: unknown): { type: 'query' | 'tile'; id: number } | null {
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

function requiresSharedEngineQuery(query: TPdfViewerQuery): boolean {
    return query.kind === 'labelRanges' || query.kind === 'sourceDpi' || query.kind === 'stampSize';
}

function requiresSharedEngineSlice(request: TPdfPageTileRequest): boolean {
    return request.edits !== undefined || request.stamp !== undefined;
}

function buildEngineViewerSlicePayload(request: TPdfPageTileRequest) {
    return {
        intent: request.intent,
        box: request.box,
        layerPolicy: request.layerPolicy,
        layerIntent: request.layerIntent,
        hiddenAnnotationIds: request.hiddenAnnotationIds,
        annotationId: request.annotationId,
        stamp: request.stamp,
        edits: request.edits,
    };
}

function readScratchFileRange(file: IEngineScratchFile, offset: number, target: Uint8Array): boolean {
    const length = target.byteLength;
    if (!Number.isSafeInteger(offset) || offset < 0 || offset + length > file.byteLength) {
        return false;
    }
    let cursor = 0;
    let remaining = length;
    let destOffset = 0;
    for (const chunk of file.chunks) {
        const chunkEnd = cursor + chunk.byteLength;
        if (offset < chunkEnd && remaining > 0) {
            const start = Math.max(0, offset - cursor);
            const count = Math.min(remaining, chunk.byteLength - start);
            target.set(chunk.subarray(start, start + count), destOffset);
            destOffset += count;
            remaining -= count;
            if (remaining === 0) {
                return true;
            }
        }
        cursor = chunkEnd;
    }
    return remaining === 0;
}

function concatScratchFile(file: IEngineScratchFile): Uint8Array<ArrayBuffer> {
    const combined = new Uint8Array(file.byteLength);
    let offset = 0;
    for (const chunk of file.chunks) {
        combined.set(chunk, offset);
        offset += chunk.byteLength;
    }
    return combined;
}

function toNativeErrorCode(code: string): TNativeErrorCode {
    return isOneOf(NATIVE_ERROR_CODES, code) ? code : 'native-failure';
}

/**
 * Dedicated worker controller for range-backed JSPI PDF reading and tile rendering.
 *
 * Uses `WebAssembly.Suspending` on `evb_host_source_read` and `WebAssembly.promising`
 * on `evb_pdf_reader_run` (D9 `evb-pdf-reader.wasm` + `evb-pdf-tile.wasm`), lazily
 * routing EVB-specific extensions (`labelRanges`, `sourceDpi`, `stampSize`, `stamp`,
 * and `edits`) through `evb-engine.wasm` `pdf-operation` over the same JSPI range cache.
 */
export function createRangePdfWorkerController(postReply: TRangePdfWorkerPostReply, options?: IRangePdfWorkerControllerOptions) {
    const pageSessionIdleTimeoutMs = options?.pageSessionIdleTimeoutMs ?? DEFAULT_PAGE_SESSION_IDLE_MS;
    const highWaterPageSessionIdleTimeoutMs = options?.highWaterPageSessionIdleTimeoutMs ?? DEFAULT_HIGH_WATER_PAGE_SESSION_IDLE_MS;
    const textDecoder = new TextDecoder();
    const textEncoder = new TextEncoder();
    let disposed = false;
    let blockReader: IAsyncRangeBlockReader | null = null;
    let pendingRange: IPendingRangeRequest | null = null;
    let nextRangeId = 1;
    let activeSessionId = 1;
    let activeHostError: unknown = undefined;
    let activeOperationId: number | null = null;
    let activeEngineScratch: IEngineScratchState | null = null;
    const cancelledIds = new Set<number>();
    let queueTail: Promise<void> = Promise.resolve();
    let jspiApi: IWasmJspiApi | null = null;
    let readerLoader: ReturnType<typeof createNativeWasmToolLoader> | null = null;
    let engineLoader: ReturnType<typeof createNativeWasmToolLoader> | null = null;
    const promisingRuns = new WeakMap<INativeWasmTool, (ptr: number, len: number) => Promise<number>>();
    let sessionEpoch = 0;
    let preparedPageSession: IPreparedPageSession | null = null;
    let pageSessionIdleTimer: ReturnType<typeof setTimeout> | null = null;
    let sessionOpens = 0;
    let sessionHits = 0;
    let sessionMisses = 0;
    let sessionDisposes = 0;
    let sessionExpiredLoads = 0;

    function clearPageSessionIdleTimer() {
        if (pageSessionIdleTimer !== null) {
            clearTimeout(pageSessionIdleTimer);
            pageSessionIdleTimer = null;
        }
    }

    function disposePreparedPageSession() {
        clearPageSessionIdleTimer();
        sessionEpoch += 1;
        const current = preparedPageSession;
        preparedPageSession = null;
        if (current !== null) {
            sessionDisposes += 1;
            current.session.close();
        }
    }

    function armPageSessionIdleTimer(entry: IPreparedPageSession) {
        clearPageSessionIdleTimer();
        if (disposed || preparedPageSession !== entry || entry.session.closed) {
            return;
        }
        const memory = entry.session.memory;
        const highWater = memory !== null && exceedsWasmMemoryHighWater(memory);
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
            return Promise.reject(createRangePdfAbortError('Range PDF worker was disposed'));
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

    async function readSourceIntoWasmMemory(
        memory: () => WebAssembly.Memory,
        offset: number,
        pointer: number,
        byteLength: number,
        label: string,
    ): Promise<number> {
        if (activeOperationId !== null && cancelledIds.has(activeOperationId)) {
            activeHostError ??= createRangePdfAbortError();
            return -1;
        }
        const reader = blockReader;
        if (reader === null) {
            activeHostError ??= new Error('Invalid PDF range source index');
            return -1;
        }
        if (byteLength === 0) {
            return 0;
        }
        try {
            // Validate the destination slice before suspending so invalid WASM pointers fail early.
            getCheckedWasmMemoryView(memory(), pointer, byteLength, label);
            await reader.read(offset, byteLength, (chunk, destOffset) => {
                // Re-acquire linear memory after each suspension point.
                getCheckedWasmMemoryView(memory(), pointer, byteLength, label)
                    .subarray(destOffset, destOffset + chunk.byteLength)
                    .set(chunk);
            });
            return 0;
        } catch (error) {
            activeHostError ??= error;
            return -1;
        }
    }

    function createReaderJspiHostImports(memory: () => WebAssembly.Memory, jspi: IWasmJspiApi): WebAssembly.Imports {
        const readImport = new jspi.Suspending(async (source: number, offset: number, pointer: number, len: number): Promise<number> => {
            if (source !== 0) {
                activeHostError ??= new Error('Invalid PDF range source index');
                return -1;
            }
            return readSourceIntoWasmMemory(memory, offset, pointer, len >>> 0, 'range PDF source read');
        });

        return {
            evb_host: {
                evb_host_source_len: (source: number) => (source === 0 && blockReader !== null ? blockReader.size : -1),
                evb_host_source_read: readImport as WebAssembly.ImportValue,
            },
        };
    }

    function createEngineJspiHostImports(memory: () => WebAssembly.Memory, jspi: IWasmJspiApi): WebAssembly.Imports {
        const readName = (pointer: number, len: number) =>
            textDecoder.decode(getCheckedWasmMemoryView(memory(), pointer, len >>> 0, 'range PDF engine path').slice());
        const readImport = new jspi.Suspending(async (index: number, offset: number, pointer: number, len: number): Promise<number> => {
            const byteLength = len >>> 0;
            if (index === 0) {
                return readSourceIntoWasmMemory(memory, offset, pointer, byteLength, 'range PDF engine source read');
            }
            if (activeOperationId !== null && cancelledIds.has(activeOperationId)) {
                activeHostError ??= createRangePdfAbortError();
                return -1;
            }
            const file = activeEngineScratch?.files.get(index);
            if (!file) {
                return -1;
            }
            try {
                const target = getCheckedWasmMemoryView(memory(), pointer, byteLength, 'range PDF engine scratch read');
                return readScratchFileRange(file, offset, target) ? 0 : -1;
            } catch (error) {
                activeHostError ??= error;
                return -1;
            }
        });

        return {
            env: {
                evb_now_ms: () => performance.now(),
            },
            evb_host: {
                evb_host_source_len: (index: number) => {
                    if (index === 0) {
                        return blockReader !== null ? blockReader.size : -1;
                    }
                    return activeEngineScratch?.files.get(index)?.byteLength ?? -1;
                },
                evb_host_source_read: readImport as WebAssembly.ImportValue,
                evb_host_open: (pointer: number, len: number, create: number) => {
                    const scratch = activeEngineScratch;
                    if (!scratch || create === 2) {
                        return -1;
                    }
                    try {
                        const path = readName(pointer, len);
                        if (create === 0) {
                            return scratch.handles.get(path) ?? -1;
                        }
                        const handle = scratch.handles.get(path) ?? scratch.nextHandle++;
                        scratch.handles.set(path, handle);
                        scratch.files.set(handle, { chunks: [], byteLength: 0 });
                        return handle;
                    } catch (error) {
                        activeHostError ??= error;
                        return -1;
                    }
                },
                evb_host_write: (index: number, pointer: number, len: number) => {
                    const scratch = activeEngineScratch;
                    const file = scratch?.files.get(index);
                    if (!scratch || !file) {
                        return -1;
                    }
                    const byteLength = len >>> 0;
                    if (file.byteLength + byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
                        scratch.sliceTooLarge = true;
                        return -1;
                    }
                    try {
                        const chunk = getCheckedWasmMemoryView(memory(), pointer, byteLength, 'range PDF engine scratch write').slice();
                        file.chunks.push(chunk);
                        file.byteLength += chunk.byteLength;
                        return 0;
                    } catch (error) {
                        activeHostError ??= error;
                        return -1;
                    }
                },
                evb_host_move: (fromPtr: number, fromLen: number, toPtr: number, toLen: number) => {
                    const scratch = activeEngineScratch;
                    if (!scratch) {
                        return -1;
                    }
                    try {
                        const from = readName(fromPtr, fromLen);
                        const handle = scratch.handles.get(from);
                        scratch.handles.delete(from);
                        if (toLen >>> 0 === 0) {
                            if (handle !== undefined) {
                                scratch.files.delete(handle);
                            }
                            return 0;
                        }
                        if (handle === undefined) {
                            return -1;
                        }
                        const dest = readName(toPtr, toLen);
                        const previous = scratch.handles.get(dest);
                        if (previous !== undefined) {
                            scratch.files.delete(previous);
                        }
                        scratch.handles.set(dest, handle);
                        return 0;
                    } catch (error) {
                        activeHostError ??= error;
                        return -1;
                    }
                },
                evb_host_progress: () => undefined,
                evb_host_random_fill: (pointer: number, len: number) => fillCheckedWasmCryptoRandom(memory, pointer, len),
            },
        };
    }

    function ensureReaderRuntime() {
        const jspi = (jspiApi ??= requireWasmJspiApi());
        readerLoader ??= createNativeWasmToolLoader({
            path: PDF_READER_WASM_PATH,
            prefix: 'evb_pdf_reader',
            runExport: 'run',
            label: READER_TOOL_LABEL,
            maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
            maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
            imports: (memory) => createReaderJspiHostImports(memory, jspi),
            trapErrorCode: 'too-large',
        });
        return { jspi, loader: readerLoader };
    }

    function ensureEngineRuntime() {
        const jspi = (jspiApi ??= requireWasmJspiApi());
        engineLoader ??= createNativeWasmToolLoader({
            path: ENGINE_WASM_PATH,
            prefix: 'evb_engine',
            runExport: 'run',
            label: ENGINE_TOOL_LABEL,
            maxRequestBytes: ENGINE_MAX_REQUEST_BYTES,
            maxOutputBytes: ENGINE_MAX_OUTPUT_BYTES,
            imports: (memory) => createEngineJspiHostImports(memory, jspi),
            trapErrorCode: 'too-large',
        });
        return { jspi, loader: engineLoader };
    }

    function getPromisingRun(tool: INativeWasmTool, jspi: IWasmJspiApi) {
        let promisingRun = promisingRuns.get(tool);
        if (promisingRun === undefined) {
            promisingRun = jspi.promising(tool.run);
            promisingRuns.set(tool, promisingRun);
        }
        return promisingRun;
    }

    async function runJspiToolCall(
        loader: ReturnType<typeof createNativeWasmToolLoader>,
        jspi: IWasmJspiApi,
        request: Uint8Array,
        limits: {
            readonly label: string;
            readonly maxRequestBytes: number;
            readonly maxOutputBytes: number;
            readonly retainBytes?: number;
        },
    ): Promise<TJspiCallResult> {
        let tool: INativeWasmTool;
        try {
            tool = await loader.load();
        } catch (error) {
            return {
                status: 'failed',
                error: {
                    code: error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
                    message: `The ${limits.label} could not be loaded: ${getErrorMessage(error)}`,
                },
            };
        }

        const { byteLength } = request;
        if (!Number.isSafeInteger(byteLength) || byteLength <= 0 || byteLength > limits.maxRequestBytes) {
            return {
                status: 'failed',
                error: { code: 'too-large', message: `${limits.label} request exceeds the admission ceiling` },
            };
        }

        const pointer = tool.alloc(byteLength);
        if (pointer === 0) {
            return {
                status: 'failed',
                error: { code: 'too-large', message: `${limits.label} could not allocate request memory` },
            };
        }

        const promisingRun = getPromisingRun(tool, jspi);
        activeHostError = undefined;
        let skipFree = false;
        try {
            getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${limits.label} allocation`).set(request);
            const resultCode = await promisingRun(pointer, byteLength);
            if (activeHostError !== undefined) {
                throw activeHostError;
            }
            if (resultCode !== 0) {
                return {
                    status: 'failed',
                    error: readToolErrorEnvelope(tool, limits.label, resultCode),
                };
            }
            const outputLength = tool.outputLen();
            if (outputLength === 0 || outputLength > limits.maxOutputBytes) {
                return {
                    status: 'failed',
                    error: {
                        code: outputLength > limits.maxOutputBytes ? 'too-large' : 'invalid-request',
                        message: `${limits.label} returned an invalid output envelope`,
                    },
                };
            }
            return {
                status: 'succeeded',
                output: getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, limits.label).slice(),
            };
        } catch (error) {
            if (isWasmRuntimeError(error)) {
                skipFree = true;
                loader.discard(tool);
                return {
                    status: 'failed',
                    error: {
                        code: 'too-large',
                        message: `The ${limits.label} ran out of memory: ${getErrorMessage(error)}`,
                    },
                };
            }
            throw error;
        } finally {
            activeHostError = undefined;
            if (!skipFree) {
                try {
                    tool.free(pointer, byteLength);
                } catch {
                    loader.discard(tool);
                }
                if (
                    exceedsWasmMemoryHighWater(tool.memory) ||
                    (limits.retainBytes !== undefined && tool.memory.buffer.byteLength > limits.retainBytes)
                ) {
                    loader.discard(tool);
                }
            }
        }
    }

    function runReaderFileRequest(request: Omit<IReaderFileRequest, 'sessionId'>): Promise<TJspiCallResult> {
        const { jspi, loader } = ensureReaderRuntime();
        const frame = buildReaderFileRequestFrame({
            ...request,
            sessionId: activeSessionId,
        });
        return runJspiToolCall(loader, jspi, frame, {
            label: READER_TOOL_LABEL,
            maxRequestBytes: PDF_READER_WIRE.maxBufferBytes,
            maxOutputBytes: PDF_READER_WIRE.maxBufferBytes,
            ...(request.operation === PDF_READER_WIRE.operationReadViewerSlice ? { retainBytes: SLICE_RETAIN_BYTES } : {}),
        });
    }

    async function runEnginePdfOperation(operationOptions: PdfOptions): Promise<TEngineOperationResult> {
        const { jspi, loader } = ensureEngineRuntime();
        const scratch: IEngineScratchState = {
            handles: new Map(),
            files: new Map(),
            nextHandle: 1,
            sliceTooLarge: false,
        };
        activeEngineScratch = scratch;
        try {
            const engineRequest: TEngineRequest = {
                inputs: ['0'],
                scratch: 'range',
                job: { kind: 'pdf-operation', options: operationOptions },
                cores: 1,
            };
            const call = await runJspiToolCall(loader, jspi, textEncoder.encode(JSON.stringify(engineRequest)), {
                label: ENGINE_TOOL_LABEL,
                maxRequestBytes: ENGINE_MAX_REQUEST_BYTES,
                maxOutputBytes: ENGINE_MAX_OUTPUT_BYTES,
                ...(operationOptions.operation === 'readViewerSlice' ? { retainBytes: SLICE_RETAIN_BYTES } : {}),
            });
            if (scratch.sliceTooLarge) {
                return {
                    status: 'failed',
                    error: { code: 'too-large', message: 'Viewer slice exceeded size limit' },
                };
            }
            if (call.status === 'failed') {
                return call;
            }
            const event = readEngineEvent(textDecoder.decode(call.output));
            if (event.type === 'error') {
                return {
                    status: 'failed',
                    error: {
                        code: toNativeErrorCode(event.code),
                        message: event.message,
                    },
                };
            }
            if (event.type !== 'result' || event.result.kind !== 'pdf-operation') {
                return {
                    status: 'failed',
                    error: { code: 'invalid-request', message: `${ENGINE_TOOL_LABEL} returned malformed output` },
                };
            }
            let outputBytes: Uint8Array<ArrayBuffer> | null = null;
            if (event.result.output !== null) {
                const handle = scratch.handles.get(event.result.output);
                const file = handle === undefined ? undefined : scratch.files.get(handle);
                if (!file) {
                    return {
                        status: 'failed',
                        error: { code: 'invalid-request', message: `${ENGINE_TOOL_LABEL} did not produce its output file` },
                    };
                }
                outputBytes = concatScratchFile(file);
            }
            return {
                status: 'succeeded',
                data: event.result.report.data,
                output: outputBytes,
            };
        } finally {
            activeEngineScratch = null;
        }
    }

    function postOperationFailure(type: 'query-result' | 'tile-result', id: number, error: unknown, code?: TNativeErrorCode) {
        const aborted = isAbortLikeError(error);
        postReply({
            type,
            id,
            ok: false,
            error: getErrorMessage(error) || 'Range PDF worker operation failed',
            ...(code === undefined ? {} : { code }),
            ...(aborted ? { aborted: true } : {}),
        });
    }

    async function handleQuery(id: number, query: TPdfViewerQuery) {
        if (disposed) {
            return;
        }
        if (blockReader === null) {
            postOperationFailure('query-result', id, new Error('Range PDF worker is not initialized'), 'invalid-request');
            return;
        }
        try {
            let rawValue: unknown;
            if (requiresSharedEngineQuery(query)) {
                const result = await runEnginePdfOperation({
                    operation: 'readViewerData',
                    afterPage: 0,
                    payload: query,
                });
                if (disposed) {
                    return;
                }
                if (cancelledIds.has(id)) {
                    postOperationFailure('query-result', id, createRangePdfAbortError());
                    return;
                }
                if (result.status === 'failed') {
                    postOperationFailure('query-result', id, new Error(result.error.message), result.error.code);
                    return;
                }
                rawValue = result.data;
            } else {
                const result = await runReaderFileRequest({
                    operation: PDF_READER_WIRE.operationReadViewerData,
                    sourceCount: 1,
                    payload: textEncoder.encode(JSON.stringify(query)),
                });
                if (disposed) {
                    return;
                }
                if (cancelledIds.has(id)) {
                    postOperationFailure('query-result', id, createRangePdfAbortError());
                    return;
                }
                if (result.status === 'failed') {
                    postOperationFailure('query-result', id, new Error(result.error.message), result.error.code);
                    return;
                }
                const json = parseViewerDataJsonFrame(result.output);
                if (!json.ok) {
                    postOperationFailure('query-result', id, new Error('PDF reader WASM returned malformed output'), 'invalid-request');
                    return;
                }
                rawValue = json.value;
            }

            const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, rawValue, { abortEarly: true });
            if (!parsed.success || !isMatchingPdfViewerDataResult(query, parsed.output)) {
                postOperationFailure('query-result', id, new Error('PDF reader WASM returned malformed output'), 'invalid-request');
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

    async function readPageSlice(
        id: number,
        loadEpoch: number,
        request: TPdfPageTileRequest,
        tail: Uint8Array,
    ): Promise<
        | { readonly status: 'ready'; readonly slice: Uint8Array }
        | { readonly status: 'aborted' }
        | { readonly status: 'expired' }
        | { readonly status: 'failed'; readonly error: Error; readonly code: TNativeErrorCode }
    > {
        if (requiresSharedEngineSlice(request)) {
            let result: TEngineOperationResult;
            try {
                result = await runEnginePdfOperation({
                    operation: 'readViewerSlice',
                    pages: [request.pageNumber],
                    afterPage: 0,
                    payload: buildEngineViewerSlicePayload(request),
                });
            } catch (error) {
                if (disposed || loadEpoch !== sessionEpoch || cancelledIds.has(id)) {
                    sessionExpiredLoads += 1;
                    if (disposed) {
                        return { status: 'expired' };
                    }
                }
                throw error;
            }
            if (cancelledIds.has(id)) {
                sessionExpiredLoads += 1;
                return { status: 'aborted' };
            }
            if (disposed || loadEpoch !== sessionEpoch) {
                sessionExpiredLoads += 1;
                return { status: 'expired' };
            }
            if (result.status === 'failed') {
                return { status: 'failed', error: new Error(result.error.message), code: result.error.code };
            }
            if (!result.output || result.output.byteLength === 0) {
                return { status: 'failed', error: new Error('PDF engine returned malformed slice output'), code: 'invalid-request' };
            }
            if (result.output.byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
                return { status: 'failed', error: new Error('Viewer slice exceeded size limit'), code: 'too-large' };
            }
            return { status: 'ready', slice: result.output };
        }

        let result: TJspiCallResult;
        try {
            result = await runReaderFileRequest({
                operation: PDF_READER_WIRE.operationReadViewerSlice,
                sourceCount: 1,
                pages: [request.pageNumber],
                payload: tail,
            });
        } catch (error) {
            if (disposed || loadEpoch !== sessionEpoch || cancelledIds.has(id)) {
                sessionExpiredLoads += 1;
                if (disposed) {
                    return { status: 'expired' };
                }
            }
            throw error;
        }
        if (cancelledIds.has(id)) {
            sessionExpiredLoads += 1;
            return { status: 'aborted' };
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            sessionExpiredLoads += 1;
            return { status: 'expired' };
        }
        if (result.status === 'failed') {
            return { status: 'failed', error: new Error(result.error.message), code: result.error.code };
        }
        if (result.output.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
            return { status: 'failed', error: new Error('Viewer slice response exceeded size limit'), code: 'too-large' };
        }
        let slice: Uint8Array;
        try {
            slice = decodePdfViewerSliceResponse(result.output);
        } catch {
            return { status: 'failed', error: new Error('PDF reader WASM returned malformed output'), code: 'invalid-request' };
        }
        if (slice.byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
            return { status: 'failed', error: new Error('Viewer slice exceeded size limit'), code: 'too-large' };
        }
        return { status: 'ready', slice };
    }

    async function preparePageSession(
        id: number,
        request: TPdfPageTileRequest,
        tail: Uint8Array,
        optionsKey: TPreparedSliceOptionsKey,
    ): Promise<TPrepareSessionResult> {
        // Release any previous page session before reading or allocating the next page slice.
        disposePreparedPageSession();
        const loadEpoch = sessionEpoch;

        const sliceResult = await readPageSlice(id, loadEpoch, request, tail);
        if (sliceResult.status !== 'ready') {
            return sliceResult;
        }
        const { slice } = sliceResult;

        let tileModule: WebAssembly.Module;
        try {
            tileModule = await loadPdfTileWasm();
        } catch (error) {
            return {
                status: 'failed',
                error: new Error(`The browser PDF tile renderer could not be loaded: ${getErrorMessage(error)}`, { cause: error }),
                code: error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
            };
        }
        if (cancelledIds.has(id)) {
            sessionExpiredLoads += 1;
            return { status: 'aborted' };
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            sessionExpiredLoads += 1;
            return { status: 'expired' };
        }

        let session: IPdfPageTileSession;
        try {
            session = openPdfPageTileSession(tileModule, slice);
        } catch (error) {
            return {
                status: 'failed',
                error: new Error(`Page tile rendering failed: ${getErrorMessage(error)}`, { cause: error }),
                code: isWasmRuntimeError(error) ? 'too-large' : 'native-failure',
            };
        }

        if (cancelledIds.has(id)) {
            sessionExpiredLoads += 1;
            session.close();
            return { status: 'aborted' };
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            sessionExpiredLoads += 1;
            session.close();
            return { status: 'expired' };
        }

        const entry: IPreparedPageSession = {
            pageNumber: request.pageNumber,
            optionsKey,
            session,
        };
        preparedPageSession = entry;
        sessionOpens += 1;
        // Local `slice` falls out of scope here; only the open Rust WASM session is retained.
        return { status: 'ready', entry };
    }

    async function handleTile(id: number, request: TPdfPageTileRequest) {
        if (disposed) {
            return;
        }
        if (blockReader === null) {
            postOperationFailure('tile-result', id, new Error('Range PDF worker is not initialized'), 'invalid-request');
            return;
        }
        try {
            let tail: Uint8Array;
            try {
                tail = encodePdfViewerSliceOptions(request);
            } catch (error) {
                postOperationFailure('tile-result', id, error, 'invalid-request');
                return;
            }
            const maybeKey = createSliceOptionsKey(tail);
            const optionsKey = maybeKey instanceof Promise ? await maybeKey : maybeKey;
            if (disposed) {
                return;
            }
            if (cancelledIds.has(id)) {
                postOperationFailure('tile-result', id, createRangePdfAbortError());
                return;
            }

            let entry = preparedPageSession;
            if (
                entry !== null &&
                !entry.session.closed &&
                entry.pageNumber === request.pageNumber &&
                sliceOptionsKeysEqual(entry.optionsKey, optionsKey)
            ) {
                sessionHits += 1;
                clearPageSessionIdleTimer();
            } else {
                sessionMisses += 1;
                const prepared = await preparePageSession(id, request, tail, optionsKey);
                if (prepared.status === 'expired' || disposed) {
                    if (!disposed) {
                        postOperationFailure('tile-result', id, createRangePdfAbortError('Page tile load expired'));
                    }
                    return;
                }
                if (prepared.status === 'aborted') {
                    postOperationFailure('tile-result', id, createRangePdfAbortError());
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
                postOperationFailure(
                    'tile-result',
                    id,
                    new Error(`Page tile rendering failed: ${getErrorMessage(error)}`, { cause: error }),
                    isWasmRuntimeError(error) ? 'too-large' : 'native-failure',
                );
                return;
            }

            const expectedBytes = request.width * request.height * 4;
            if (!(pixels instanceof Uint8Array) || pixels.byteLength !== expectedBytes) {
                disposePreparedPageSession();
                postOperationFailure('tile-result', id, new Error('Page tile renderer returned malformed output'), 'invalid-request');
                return;
            }
            const transferable = toTransferableUint8Array(pixels);
            const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels: transferable }, { abortEarly: true });
            if (!parsedResult.success || parsedResult.output.pixels === null) {
                disposePreparedPageSession();
                postOperationFailure('tile-result', id, new Error('Page tile renderer returned malformed output'), 'invalid-request');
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

    async function processQueuedMessage(message: Exclude<TRangePdfMainToWorkerMessage, { type: 'range-result' | 'cancel' }>) {
        if (disposed) {
            return;
        }
        if (message.type === 'init') {
            // A new reader replaces the entire document, even when the length is unchanged.
            readerLoader?.discard();
            engineLoader?.discard();
            activeSessionId = activeSessionId >= PDF_READER_WIRE.maxU32 ? 1 : activeSessionId + 1;
            disposePreparedPageSession();
            blockReader?.clear();
            blockReader = createAsyncRangeBlockReader({
                totalLength: message.length,
                maxRangeBytes: message.maxRangeBytes,
                fetchRange: requestRangeFromParent,
            });
            return;
        }
        if (message.type === 'cleanup') {
            if (message.pageNumber === undefined || preparedPageSession?.pageNumber === message.pageNumber) {
                disposePreparedPageSession();
            }
            if (message.pageNumber === undefined) {
                blockReader?.clear();
                readerLoader?.discard();
                engineLoader?.discard();
            }
            postReply({ type: 'cleanup-result', id: message.id, ok: true });
            return;
        }
        if (cancelledIds.delete(message.id)) {
            postOperationFailure(message.type === 'query' ? 'query-result' : 'tile-result', message.id, createRangePdfAbortError());
            return;
        }
        activeOperationId = message.id;
        try {
            if (message.type === 'query') {
                await handleQuery(message.id, message.query);
            } else {
                await handleTile(message.id, message.request);
            }
        } finally {
            activeOperationId = null;
            cancelledIds.delete(message.id);
        }
    }

    function dispose() {
        if (disposed) {
            return;
        }
        disposed = true;
        disposePreparedPageSession();
        const pending = pendingRange;
        pendingRange = null;
        if (pending !== null) {
            pending.reject(createRangePdfAbortError('Range PDF worker was disposed'));
        }
        blockReader?.clear();
        blockReader = null;
        activeEngineScratch = null;
        readerLoader?.discard();
        readerLoader = null;
        engineLoader?.discard();
        engineLoader = null;
    }

    function handleRangeResult(message: Extract<TRangePdfMainToWorkerMessage, { type: 'range-result' }>) {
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
            current.reject(message.aborted ? createRangePdfAbortError(message.error) : new Error(message.error));
            return;
        }
        if (message.data.byteLength !== current.expectedLength) {
            current.reject(new Error('The document ended before its cross-reference said'));
            return;
        }
        current.resolve(message.data);
    }

    return {
        handleMessage(raw: unknown): Promise<void> {
            if (disposed) {
                return Promise.resolve();
            }
            if (handlePrecompiledWasmModuleMessage(raw)) {
                return Promise.resolve();
            }
            const message = parseRangePdfMainToWorkerMessage(raw);
            if (message === null) {
                const invalidMeta = extractInvalidRequestMeta(raw);
                if (invalidMeta !== null) {
                    postOperationFailure(
                        invalidMeta.type === 'query' ? 'query-result' : 'tile-result',
                        invalidMeta.id,
                        new Error('Invalid range PDF worker request'),
                        'invalid-request',
                    );
                }
                return Promise.resolve();
            }
            if (message.type === 'range-result') {
                handleRangeResult(message);
                return Promise.resolve();
            }
            if (message.type === 'cancel') {
                cancelledIds.add(message.id);
                return Promise.resolve();
            }
            queueTail = queueTail.then(() => processQueuedMessage(message));
            return queueTail;
        },
        getCacheStats() {
            return blockReader?.stats() ?? null;
        },
        getPageSessionStats(): IRangePdfPageSessionStats {
            const current = preparedPageSession;
            return {
                active: current !== null && !current.session.closed,
                pageNumber: current !== null && !current.session.closed ? current.pageNumber : null,
                linearMemoryBytes: current?.session.memory?.buffer.byteLength ?? 0,
                readerLinearMemoryBytes: readerLoader?.beginRequest().peakLinearBytes ?? 0,
                opens: sessionOpens,
                hits: sessionHits,
                misses: sessionMisses,
                disposes: sessionDisposes,
                expiredLoads: sessionExpiredLoads,
            };
        },
        dispose,
    };
}

const isDedicatedWorkerGlobal =
    typeof self !== 'undefined' && typeof Reflect.get(self, 'window') === 'undefined' && typeof self.postMessage === 'function';

if (isDedicatedWorkerGlobal) {
    const controller = createRangePdfWorkerController((message, transfer) => {
        if (transfer && transfer.length > 0) {
            self.postMessage(message, { transfer });
        } else {
            self.postMessage(message);
        }
    });
    self.addEventListener('message', (event: MessageEvent<unknown>) => {
        void controller.handleMessage(event.data);
    });
}
