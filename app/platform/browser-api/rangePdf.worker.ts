import {loadPdfTileWasm} from '@app/platform/browser-api/loadPdfTileWasm';
import {createAsyncRangeBlockReader, type IAsyncRangeBlockReader} from '@app/platform/browser-api/rangePdfBlockCache';
import {
    createRangePdfAbortError,
    isAbortLikeError,
    parseRangePdfMainToWorkerMessage,
    requireWasmJspiApi,
    type IWasmJspiApi,
    type TRangePdfMainToWorkerMessage,
    type TRangePdfWorkerToMainMessage,
} from '@app/platform/browser-api/rangePdfProtocol';
import {exceedsWasmMemoryHighWater, handlePrecompiledWasmModuleMessage} from '@app/platform/browser/loadWasmWithDeadline';
import {createNativeWasmToolLoader, type INativeWasmTool} from '@app/platform/browser/nativeWasmTool';
import {PDF_PAGE_OPS_WASM_PATH, toWasmU32, writeMagic, writeU32, type IFileRequest} from '@app/platform/browser/pdfPageEngine';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {getErrorMessage} from '@app/utils/error';
import {BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, BROWSER_PAGE_OPS_MAX_REQUEST_BYTES} from '@contracts/browserPageOpsLimits';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    U32_BYTES,
} from '@contracts/browserPageOpsWasm.generated';
import {fillCheckedWasmCryptoRandom, getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope, type TNativeErrorCode} from '@contracts/nativeErrors';
import {PDF_PAGE_IMAGE_RESULT_SCHEMA, PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest} from '@contracts/pdfPageImage';
import {
    isMatchingPdfViewerDataResult,
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    type TPdfViewerQuery,
} from '@contracts/pdfViewerData';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';
import {
    decodePdfViewerSliceResponse,
    encodePdfViewerSliceOptions,
    openPdfPageTileSession,
    type IPdfPageTileSession,
} from '@wasm-runtime/pdfPageTile';
import * as v from 'valibot';

const VIEWER_SLICE_MAX_RESPONSE_BYTES = PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes;
const TOOL_LABEL = 'range PDF page tool';
const INLINE_SLICE_OPTIONS_KEY_MAX_BYTES = 64 * 1024;
// Release oversized slice builders before opening the rendering instance.
// Small tools stay warm for subsequent page metadata and text queries.
const PAGE_OPS_SLICE_RETAIN_BYTES = 16 * 1024 * 1024;
const DEFAULT_PAGE_SESSION_IDLE_MS = 30_000;
const DEFAULT_HIGH_WATER_PAGE_SESSION_IDLE_MS = 5_000;

type TRangePdfWorkerPostReply = (message: TRangePdfWorkerToMainMessage, transfer?: Transferable[]) => void;

type TJspiCallResult = {status: 'succeeded'; output: Uint8Array<ArrayBuffer>} | {status: 'failed'; error: INativeErrorEnvelope};

type TPreparedSliceOptionsKey =
    | {readonly kind: 'bytes'; readonly bytes: Uint8Array}
    | {readonly kind: 'digest'; readonly byteLength: number; readonly sha256: Uint8Array};

interface IPreparedPageSession {
    readonly pageNumber: number;
    readonly optionsKey: TPreparedSliceOptionsKey;
    readonly session: IPdfPageTileSession;
}

type TPrepareSessionResult =
    | {readonly status: 'ready'; readonly entry: IPreparedPageSession}
    | {readonly status: 'aborted'}
    | {readonly status: 'expired'}
    | {readonly status: 'failed'; readonly error: Error; readonly code: TNativeErrorCode};

export interface IRangePdfWorkerControllerOptions {
    readonly pageSessionIdleTimeoutMs?: number | undefined;
    readonly highWaterPageSessionIdleTimeoutMs?: number | undefined;
}

export interface IRangePdfPageSessionStats {
    readonly active: boolean;
    readonly pageNumber: number | null;
    readonly linearMemoryBytes: number;
    readonly pageOpsLinearMemoryBytes: number;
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

function isWasmTrapError(error: unknown): boolean {
    return (
        (typeof WebAssembly !== 'undefined' &&
            typeof WebAssembly.RuntimeError === 'function' &&
            error instanceof WebAssembly.RuntimeError) ||
        (error instanceof Error && error.name === 'RuntimeError')
    );
}

function buildFileRequestFrame(file: IFileRequest): Uint8Array<ArrayBuffer> {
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

function readToolErrorEnvelope(tool: INativeWasmTool, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0 ? null : new TextDecoder().decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, TOOL_LABEL).slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, {allowBareJsonString: true}) ?? {
            code: 'native-failure',
            message: encoded ?? `${TOOL_LABEL} failed with result code ${resultCode}`,
        }
    );
}

function parseViewerDataJsonFrame(output: Uint8Array): {ok: true; value: unknown} | {ok: false} {
    if (output.byteLength < BYTES_HEADER.bytes) {
        return {ok: false};
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    if (view.getUint32(BYTES_HEADER.kind, true) !== RESPONSE_JSON) {
        return {ok: false};
    }
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (dataLength !== output.byteLength - BYTES_HEADER.bytes || dataLength > PDF_VIEWER_DATA_MAX_JSON_BYTES) {
        return {ok: false};
    }
    try {
        return {ok: true, value: JSON.parse(new TextDecoder().decode(output.subarray(BYTES_HEADER.bytes))) as unknown};
    } catch {
        return {ok: false};
    }
}

function extractInvalidRequestMeta(raw: unknown): {type: 'query' | 'tile'; id: number} | null {
    if (typeof raw !== 'object' || raw === null) {
        return null;
    }
    const type = Reflect.get(raw, 'type');
    const id = Reflect.get(raw, 'id');
    if ((type === 'query' || type === 'tile') && typeof id === 'number' && Number.isSafeInteger(id) && id >= 1) {
        return {type, id};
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
        return {kind: 'bytes', bytes: tail};
    }
    if (typeof crypto !== 'undefined' && typeof crypto.subtle?.digest === 'function') {
        return crypto.subtle.digest('SHA-256', toTransferableUint8Array(tail)).then((buffer) => ({
            kind: 'digest',
            byteLength: tail.byteLength,
            sha256: new Uint8Array(buffer),
        }));
    }
    return {kind: 'bytes', bytes: tail};
}

/**
 * Dedicated worker controller for range-backed JSPI PDF reading and tile rendering.
 *
 * Uses `WebAssembly.Suspending` on `evb_host_source_read` and `WebAssembly.promising`
 * on `evb_pdf_page_ops_run` so `evb-pdf-page-ops.wasm` suspends cleanly while awaiting
 * asynchronous range reads from the parent thread without blocking the UI or reading
 * the document whole.
 */
export function createRangePdfWorkerController(postReply: TRangePdfWorkerPostReply, options?: IRangePdfWorkerControllerOptions) {
    const pageSessionIdleTimeoutMs = options?.pageSessionIdleTimeoutMs ?? DEFAULT_PAGE_SESSION_IDLE_MS;
    const highWaterPageSessionIdleTimeoutMs = options?.highWaterPageSessionIdleTimeoutMs ?? DEFAULT_HIGH_WATER_PAGE_SESSION_IDLE_MS;
    let disposed = false;
    let blockReader: IAsyncRangeBlockReader | null = null;
    let pendingRange: IPendingRangeRequest | null = null;
    let nextRangeId = 1;
    let activeHostError: unknown = undefined;
    let activeOperationId: number | null = null;
    const cancelledIds = new Set<number>();
    let queueTail: Promise<void> = Promise.resolve();
    let jspiApi: IWasmJspiApi | null = null;
    let pageOpsLoader: ReturnType<typeof createNativeWasmToolLoader> | null = null;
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

    function recordReadOnlyViolation(message: string): number {
        activeHostError ??= new Error(message);
        return -1;
    }

    function createJspiHostImports(memory: () => WebAssembly.Memory, jspi: IWasmJspiApi): WebAssembly.Imports {
        const readImport = new jspi.Suspending(async (source: number, offset: number, pointer: number, len: number): Promise<number> => {
            if (activeOperationId !== null && cancelledIds.has(activeOperationId)) {
                activeHostError ??= createRangePdfAbortError();
                return -1;
            }
            const reader = blockReader;
            if (reader === null || source !== 0) {
                activeHostError ??= new Error('Invalid PDF range source index');
                return -1;
            }
            const byteLength = len >>> 0;
            if (byteLength === 0) {
                return 0;
            }
            try {
                // Validate the destination slice before suspending so invalid WASM pointers fail early.
                getCheckedWasmMemoryView(memory(), pointer, byteLength, 'range PDF source read');
                await reader.read(offset, byteLength, (chunk, destOffset) => {
                    // Re-acquire linear memory after each suspension point.
                    getCheckedWasmMemoryView(memory(), pointer, byteLength, 'range PDF source read')
                        .subarray(destOffset, destOffset + chunk.byteLength)
                        .set(chunk);
                });
                return 0;
            } catch (error) {
                activeHostError ??= error;
                return -1;
            }
        });

        return {
            evb_host: {
                evb_host_source_len: (source: number) => (source === 0 && blockReader !== null ? blockReader.size : -1),
                evb_host_source_read: readImport as WebAssembly.ImportValue,
                evb_host_source_copy: () => recordReadOnlyViolation('A range PDF read copies nothing'),
                evb_host_sink_write: () => recordReadOnlyViolation('A range PDF read writes nothing'),
                evb_host_sink_read: () => recordReadOnlyViolation('A range PDF read reads no sink'),
                evb_host_random_fill: (pointer: number, len: number) => fillCheckedWasmCryptoRandom(memory, pointer, len),
            },
        };
    }

    function ensureJspiRuntime() {
        const jspi = (jspiApi ??= requireWasmJspiApi());
        pageOpsLoader ??= createNativeWasmToolLoader({
            path: PDF_PAGE_OPS_WASM_PATH,
            prefix: 'evb_pdf_page_ops',
            runExport: 'run',
            label: TOOL_LABEL,
            maxRequestBytes: BROWSER_PAGE_OPS_MAX_REQUEST_BYTES,
            maxOutputBytes: BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES,
            imports: (memory) => createJspiHostImports(memory, jspi),
            trapErrorCode: 'too-large',
        });
        return {jspi, loader: pageOpsLoader};
    }

    function getPromisingRun(tool: INativeWasmTool, jspi: IWasmJspiApi) {
        let promisingRun = promisingRuns.get(tool);
        if (promisingRun === undefined) {
            promisingRun = jspi.promising(tool.run);
            promisingRuns.set(tool, promisingRun);
        }
        return promisingRun;
    }

    async function runPageOpsFileRequest(file: IFileRequest): Promise<TJspiCallResult> {
        const {jspi, loader} = ensureJspiRuntime();
        let tool: INativeWasmTool;
        try {
            tool = await loader.load();
        } catch (error) {
            return {
                status: 'failed',
                error: {
                    code: error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
                    message: `The ${TOOL_LABEL} could not be loaded: ${getErrorMessage(error)}`,
                },
            };
        }

        const request = buildFileRequestFrame(file);
        const {byteLength} = request;
        if (!Number.isSafeInteger(byteLength) || byteLength <= 0 || byteLength > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
            return {
                status: 'failed',
                error: {code: 'too-large', message: `${TOOL_LABEL} request exceeds the admission ceiling`},
            };
        }

        const pointer = tool.alloc(byteLength);
        if (pointer === 0) {
            return {
                status: 'failed',
                error: {code: 'too-large', message: `${TOOL_LABEL} could not allocate request memory`},
            };
        }

        const promisingRun = getPromisingRun(tool, jspi);
        activeHostError = undefined;
        let skipFree = false;
        try {
            getCheckedWasmMemoryView(tool.memory, pointer, byteLength, `${TOOL_LABEL} allocation`).set(request);
            const resultCode = await promisingRun(pointer, byteLength);
            if (activeHostError !== undefined) {
                throw activeHostError;
            }
            if (resultCode !== 0) {
                return {
                    status: 'failed',
                    error: readToolErrorEnvelope(tool, resultCode),
                };
            }
            const outputLength = tool.outputLen();
            if (outputLength === 0 || outputLength > BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES) {
                return {
                    status: 'failed',
                    error: {
                        code: outputLength > BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES ? 'too-large' : 'invalid-request',
                        message: `${TOOL_LABEL} returned an invalid output envelope`,
                    },
                };
            }
            return {
                status: 'succeeded',
                output: getCheckedWasmMemoryView(tool.memory, tool.outputPtr(), outputLength, TOOL_LABEL).slice(),
            };
        } catch (error) {
            if (isWasmTrapError(error)) {
                skipFree = true;
                loader.discard(tool);
                return {
                    status: 'failed',
                    error: {
                        code: 'too-large',
                        message: `The ${TOOL_LABEL} ran out of memory: ${getErrorMessage(error)}`,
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
                    (file.operation === OPERATION_CODES.readViewerSlice && tool.memory.buffer.byteLength > PAGE_OPS_SLICE_RETAIN_BYTES)
                ) {
                    loader.discard(tool);
                }
            }
        }
    }

    function postOperationFailure(type: 'query-result' | 'tile-result', id: number, error: unknown, code?: TNativeErrorCode) {
        const aborted = isAbortLikeError(error);
        postReply({
            type,
            id,
            ok: false,
            error: getErrorMessage(error) || 'Range PDF worker operation failed',
            ...(code === undefined ? {} : {code}),
            ...(aborted ? {aborted: true} : {}),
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
            const result = await runPageOpsFileRequest({
                operation: OPERATION_CODES.readViewerData,
                sourceCount: 1,
                payload: new TextEncoder().encode(JSON.stringify(query)),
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
                postOperationFailure('query-result', id, new Error('Page operation WASM returned malformed output'), 'invalid-request');
                return;
            }
            const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, json.value, {abortEarly: true});
            if (!parsed.success || !isMatchingPdfViewerDataResult(query, parsed.output)) {
                postOperationFailure('query-result', id, new Error('Page operation WASM returned malformed output'), 'invalid-request');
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
    ): Promise<TPrepareSessionResult> {
        // Release any previous page session before reading or allocating the next page slice.
        disposePreparedPageSession();
        const loadEpoch = sessionEpoch;

        let result: TJspiCallResult;
        try {
            result = await runPageOpsFileRequest({
                operation: OPERATION_CODES.readViewerSlice,
                sourceCount: 1,
                afterPage: 0,
                pages: [pageNumber],
                payload: tail,
            });
        } catch (error) {
            if (disposed || loadEpoch !== sessionEpoch || cancelledIds.has(id)) {
                sessionExpiredLoads += 1;
                if (disposed) {
                    return {status: 'expired'};
                }
            }
            throw error;
        }
        if (cancelledIds.has(id)) {
            sessionExpiredLoads += 1;
            return {status: 'aborted'};
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            sessionExpiredLoads += 1;
            return {status: 'expired'};
        }
        if (result.status === 'failed') {
            return {status: 'failed', error: new Error(result.error.message), code: result.error.code};
        }
        if (result.output.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
            return {status: 'failed', error: new Error('Viewer slice response exceeded size limit'), code: 'too-large'};
        }
        let slice: Uint8Array;
        try {
            slice = decodePdfViewerSliceResponse(result.output);
        } catch {
            return {status: 'failed', error: new Error('Page operation WASM returned malformed output'), code: 'invalid-request'};
        }
        if (slice.byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
            return {status: 'failed', error: new Error('Viewer slice exceeded size limit'), code: 'too-large'};
        }

        let tileModule: WebAssembly.Module;
        try {
            tileModule = await loadPdfTileWasm();
        } catch (error) {
            return {
                status: 'failed',
                error: new Error(`The browser PDF tile renderer could not be loaded: ${getErrorMessage(error)}`, {cause: error}),
                code: error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
            };
        }
        if (cancelledIds.has(id)) {
            sessionExpiredLoads += 1;
            return {status: 'aborted'};
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            sessionExpiredLoads += 1;
            return {status: 'expired'};
        }

        let session: IPdfPageTileSession;
        try {
            session = openPdfPageTileSession(tileModule, slice);
        } catch (error) {
            return {
                status: 'failed',
                error: new Error(`Page tile rendering failed: ${getErrorMessage(error)}`, {cause: error}),
                code: isWasmTrapError(error) ? 'too-large' : 'native-failure',
            };
        }

        if (cancelledIds.has(id)) {
            sessionExpiredLoads += 1;
            session.close();
            return {status: 'aborted'};
        }
        if (disposed || loadEpoch !== sessionEpoch) {
            sessionExpiredLoads += 1;
            session.close();
            return {status: 'expired'};
        }

        const entry: IPreparedPageSession = {
            pageNumber,
            optionsKey,
            session,
        };
        preparedPageSession = entry;
        sessionOpens += 1;
        // Local `result.output` and `slice` fall out of scope here; only the open Rust WASM session is retained.
        return {status: 'ready', entry};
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
                const prepared = await preparePageSession(id, request.pageNumber, tail, optionsKey);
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
                    new Error(`Page tile rendering failed: ${getErrorMessage(error)}`, {cause: error}),
                    isWasmTrapError(error) ? 'too-large' : 'native-failure',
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
            const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, {pixels: transferable}, {abortEarly: true});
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

    async function processQueuedMessage(message: Exclude<TRangePdfMainToWorkerMessage, {type: 'range-result' | 'cancel'}>) {
        if (disposed) {
            return;
        }
        if (message.type === 'init') {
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
                pageOpsLoader?.discard();
            }
            postReply({type: 'cleanup-result', id: message.id, ok: true});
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
        pageOpsLoader?.discard();
        pageOpsLoader = null;
    }

    function handleRangeResult(message: Extract<TRangePdfMainToWorkerMessage, {type: 'range-result'}>) {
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
                pageOpsLinearMemoryBytes: pageOpsLoader?.beginRequest().peakLinearBytes ?? 0,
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
    typeof self !== 'undefined' &&
    typeof (self as unknown as {window?: unknown}).window === 'undefined' &&
    typeof self.postMessage === 'function';

if (isDedicatedWorkerGlobal) {
    const controller = createRangePdfWorkerController((message, transfer) => {
        if (transfer && transfer.length > 0) {
            self.postMessage(message, {transfer});
        } else {
            self.postMessage(message);
        }
    });
    self.addEventListener('message', (event: MessageEvent<unknown>) => {
        void controller.handleMessage(event.data);
    });
}
