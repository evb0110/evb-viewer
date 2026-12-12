import {type TObserveWasmIdentity} from '@app/platform/browser/wasmEngineIdentity';
import {getErrorMessage} from '@app/utils/error';
import {encodeOcrTextVisibilityTail} from '@contracts/pdfOcrTextVisibility';
import {
    PDF_PAGE_IMAGE_REPORT_SCHEMA,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
import {
    isMatchingPdfViewerDataResult,
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
} from '@contracts/pdfViewerData';
import {
    BYTES_HEADER,
    INSTRUCTED_REQUEST_HEADER,
    REPORTED_HEADER,
    TEXT_BOX_APPEARANCE_HEADER,
    RESPONSE_TEXT_BOX_APPEARANCE,
    OPERATION_CODES,
    REQUEST_HEADER,
    REQUEST_VERSION,
    REQUEST_VERSION_INSTRUCTED,
    RESPONSE_ANNOTATION_PARSE,
    RESPONSE_JSON,
    RESPONSE_REPORTED_PDF,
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
} from '@contracts/browserPageOpsWorker';
import {decodeBrowserPdfCatalog} from '@contracts/browserPdfCatalog';
import {isRecord} from '@contracts/runtimeGuards';
import {resolvePdfPageCropStatus, type IPdfRectBox, type TPdfPageCropStatus} from '@pdf-core/pdfPageText';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {
    blobSource,
    callPdfPageOpsWasm,
    createSyncBlobSource,
    createWasmFailure,
    createWasmLoadFailure,
    discardPdfPageOpsWasm,
    PAGE_OPS_SLICE_RETAIN_BYTES,
    loadPdfPageOpsWasm,
    runFileRequest,
    runFileRequestWithConsumer,
    toWasmU32,
    withOpenFiles,
    writeMagic,
    writeU32,
    type IPageStructureFiles,
    type IPdfPageOpsWasmExports,
} from '@app/platform/browser/pdfPageEngine';
import {exceedsWasmMemoryHighWater} from '@app/platform/browser/loadWasmWithDeadline';
import * as tileWasmLoader from '@app/platform/browser-api/loadPdfTileWasm';
import {runBrowserDecryptFileWasm} from '@app/platform/browser-api/runBrowserDecryptFileWasm';
import {isWasmRuntimeError} from '@wasm-runtime/nativeWasmTool';
import {
    decodePdfViewerSliceResponse,
    encodePdfViewerSliceOptions,
    openPdfPageTileSession,
    openPdfPageTileSessionFromReader,
    renderPdfPageTile,
    type IPdfPageTileSession,
} from '@wasm-runtime/pdfPageTile';
import * as v from 'valibot';
export {isBrowserPageOpsWasmFailure, type IBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';

/** Host-file writers read and write files through the engine's host imports, not a request buffer: only a worker runs them. */
export type THostFileWriterType =
    | 'pageStructure'
    | 'printAppearances'
    | 'printLayoutFile'
    | 'splitPagesFile'
    | 'overlayTextFile'
    | 'recompressImages'
    | 'replacePageImages';
type IBrowserPageOpsWasmRequestMap = Omit<IBrowserPageOpsWorkerRequestMap, THostFileWriterType>;

const wasmCatalogResultSchema = v.pipe(
    v.unknown(),
    // The shared decoder enforces recursive bookmark depth and aggregate item budgets.
    v.transform((value) => decodeBrowserPdfCatalog(value)),
    v.check((value) => value !== null),
    v.transform((value) => value as NonNullable<typeof value>),
);

type IBrowserPageOpsWasmResultMap = {
    [K in keyof IBrowserPageOpsWasmRequestMap]: Exclude<IBrowserPageOpsWorkerResultMap[K], IBrowserPageOpsWasmFailure>;
};

type TBrowserPageOpsWasmRequestType = keyof IBrowserPageOpsWasmRequestMap;

/** Requests that take their document as a Blob through file framing. */
type TFileReadType =
    | 'getPageGeometry'
    | 'readPageSizes'
    | 'readPageDisplayList'
    | 'appendAdmission'
    | 'parseAnnotations'
    | 'readCatalog'
    | 'conformance'
    | 'ocrTextVisibility'
    | 'classifyPageImages'
    | 'inspectPdfOptimize'
    | 'sha256SourceFile';
/** Requests that carry their document in the request buffer. */
type TByteRequestType = Exclude<
    TBrowserPageOpsWasmRequestType,
    | TFileReadType
    | 'repairPageTree'
    | 'decrypt'
    | 'readPageCropStatuses'
    | 'renderScanCleanupRaster'
    | 'extractMrcLayer'
    | 'extractMrcDecoded'
    | 'decodePageImage'
    | 'readViewerData'
>;

type TBrowserPageOpsWasmRequest = {
    [K in TByteRequestType]: {
        type: K;
        payload: IBrowserPageOpsWasmRequestMap[K];
    };
}[TByteRequestType];

function buildStandardFrame(options: {
    operation: number;
    pages?: readonly number[];
    pageNumber?: number;
    data?: Uint8Array;
    insertionData?: Uint8Array;
}) {
    const pages = (options.pages ?? []).map(toWasmU32);
    const pageNumber = toWasmU32(options.pageNumber ?? 0);
    const data = options.data ?? new Uint8Array();
    const insertionData = options.insertionData ?? new Uint8Array();
    const headerBytes = REQUEST_HEADER.bytes;
    const dataLength = toWasmU32(data.byteLength);
    const insertionDataLength = toWasmU32(insertionData.byteLength);
    const output: Uint8Array<ArrayBuffer> = new Uint8Array(headerBytes + pages.length * U32_BYTES + dataLength + insertionDataLength);
    const view = new DataView(output.buffer);
    writeMagic(output, REQUEST_HEADER.magic);
    writeU32(view, REQUEST_HEADER.version, REQUEST_VERSION);
    writeU32(view, REQUEST_HEADER.operation, options.operation);
    writeU32(view, REQUEST_HEADER.pageCount, pages.length);
    writeU32(view, REQUEST_HEADER.pageNumber, pageNumber);
    writeU32(view, REQUEST_HEADER.angle, 0);
    view.setFloat64(REQUEST_HEADER.top, 0, true);
    view.setFloat64(REQUEST_HEADER.bottom, 0, true);
    view.setFloat64(REQUEST_HEADER.left, 0, true);
    view.setFloat64(REQUEST_HEADER.right, 0, true);
    writeU32(view, REQUEST_HEADER.dataLength, dataLength);
    writeU32(view, REQUEST_HEADER.insertionDataLength, insertionDataLength);
    writeU32(view, REQUEST_HEADER.passwordLength, 0);
    let offset: number = headerBytes;
    for (const page of pages) {
        offset = writeU32(view, offset, page);
    }
    output.set(data, offset);
    offset += dataLength;
    output.set(insertionData, offset);
    return output;
}

interface IInstructedWasmRequest {
    data: Uint8Array;
    instructions: unknown;
    attachments: Uint8Array[];
}

/** The document, its JSON instructions, then each attached PDF with its length. */
function buildInstructedWasmRequest(operation: number, payload: IInstructedWasmRequest) {
    const instructions = new TextEncoder().encode(JSON.stringify(payload.instructions));
    const attachmentLengths = payload.attachments.map((attachment) => toWasmU32(attachment.byteLength));
    const output: Uint8Array<ArrayBuffer> = new Uint8Array(
        attachmentLengths.reduce(
            (total, length) => total + U32_BYTES + length,
            INSTRUCTED_REQUEST_HEADER.bytes + payload.data.byteLength + instructions.byteLength,
        ),
    );
    const view = new DataView(output.buffer);
    writeMagic(output, INSTRUCTED_REQUEST_HEADER.magic);
    writeU32(view, INSTRUCTED_REQUEST_HEADER.version, REQUEST_VERSION_INSTRUCTED);
    writeU32(view, INSTRUCTED_REQUEST_HEADER.operation, operation);
    writeU32(view, INSTRUCTED_REQUEST_HEADER.dataLength, toWasmU32(payload.data.byteLength));
    writeU32(view, INSTRUCTED_REQUEST_HEADER.instructionsLength, toWasmU32(instructions.byteLength));
    writeU32(view, INSTRUCTED_REQUEST_HEADER.attachmentCount, toWasmU32(payload.attachments.length));
    let offset: number = INSTRUCTED_REQUEST_HEADER.bytes;
    output.set(payload.data, offset);
    offset += payload.data.byteLength;
    output.set(instructions, offset);
    offset += instructions.byteLength;
    for (const [index, attachment] of payload.attachments.entries()) {
        offset = writeU32(view, offset, attachmentLengths[index]!);
        output.set(attachment, offset);
        offset += attachment.byteLength;
    }
    return output;
}

function buildWasmRequest(request: TBrowserPageOpsWasmRequest): Uint8Array<ArrayBuffer> {
    switch (request.type) {
        case 'splitPages':
            return buildInstructedWasmRequest(OPERATION_CODES.splitPages, {
                data: request.payload.data,
                instructions: request.payload.instructions,
                attachments: [],
            });
        case 'overlayText':
            return buildInstructedWasmRequest(OPERATION_CODES.overlayText, {
                data: request.payload.data,
                instructions: request.payload.instructions,
                attachments: [request.payload.sourceData],
            });
        case 'textBoxAppearance':
            return buildStandardFrame({
                operation: OPERATION_CODES.textBoxAppearance,
                insertionData: new TextEncoder().encode(JSON.stringify(request.payload)),
            });
        case 'printLayout':
            return buildStandardFrame({
                operation: OPERATION_CODES.printLayout,
                pages: request.payload.pageNumbers,
                data: request.payload.data,
                insertionData: new TextEncoder().encode(`${request.payload.viewMode} ${request.payload.orientation}`),
            });
        case 'inspectScanCleanupPdf':
            return buildStandardFrame({
                operation: OPERATION_CODES.inspectScanCleanupPdf,
                pages: request.payload.pages,
                data: request.payload.data,
            });
    }
}

function readJsonResult(output: Uint8Array, maxBytes?: number): {ok: true; value: unknown} | {ok: false} {
    if (output.byteLength < BYTES_HEADER.bytes) {
        return {ok: false};
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (dataLength !== output.byteLength - BYTES_HEADER.bytes || (maxBytes !== undefined && dataLength > maxBytes)) {
        return {ok: false};
    }
    try {
        return {ok: true, value: JSON.parse(new TextDecoder().decode(output.subarray(BYTES_HEADER.bytes))) as unknown};
    } catch {
        return {ok: false};
    }
}

/** A REPORTED_HEADER frame: its bytes and the JSON report after them. */
function readReportedResult(output: Uint8Array, expectedKind: number) {
    if (output.byteLength < REPORTED_HEADER.bytes) {
        return null;
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const dataLength = view.getUint32(REPORTED_HEADER.dataLength, true);
    const reportLength = view.getUint32(REPORTED_HEADER.reportLength, true);
    const reportOffset = REPORTED_HEADER.bytes + dataLength;
    if (view.getUint32(REPORTED_HEADER.kind, true) !== expectedKind || reportOffset + reportLength !== output.byteLength) {
        return null;
    }
    try {
        return {
            data: toTransferableUint8Array(output.slice(REPORTED_HEADER.bytes, reportOffset)),
            pageCount: view.getUint32(REPORTED_HEADER.pageCount, true),
            report: JSON.parse(new TextDecoder().decode(output.subarray(reportOffset))) as unknown,
        };
    } catch {
        return null;
    }
}

const REPORTED_RESPONSE_KINDS = {
    printLayout: RESPONSE_REPORTED_PDF,
    splitPages: RESPONSE_REPORTED_PDF,
    overlayText: RESPONSE_REPORTED_PDF,
} as const;
type TReportedWriterType = keyof typeof REPORTED_RESPONSE_KINDS;

function isReportedWriterType(type: TBrowserPageOpsWasmRequestType): type is TReportedWriterType {
    return Object.hasOwn(REPORTED_RESPONSE_KINDS, type);
}

function parseReportedOutput(type: TReportedWriterType, output: Uint8Array) {
    const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], readReportedResult(output, REPORTED_RESPONSE_KINDS[type]), {
        abortEarly: true,
    });
    return parsed.success && !isBrowserPageOpsWasmFailure(parsed.output) ? parsed.output : null;
}

function parseWasmOutput<K extends TBrowserPageOpsWasmRequestType>(type: K, output: Uint8Array): IBrowserPageOpsWasmResultMap[K] | null {
    if (output.byteLength < U32_BYTES) {
        return null;
    }

    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const kind = view.getUint32(BYTES_HEADER.kind, true);
    if (type === 'textBoxAppearance') {
        if (kind !== RESPONSE_TEXT_BOX_APPEARANCE || output.byteLength < TEXT_BOX_APPEARANCE_HEADER.bytes) {
            return null;
        }
        const dataLength = view.getUint32(TEXT_BOX_APPEARANCE_HEADER.dataLength, true);
        const metadataLength = view.getUint32(TEXT_BOX_APPEARANCE_HEADER.metadataLength, true);
        const offset = TEXT_BOX_APPEARANCE_HEADER.bytes;
        if (offset + dataLength + metadataLength !== output.byteLength) {
            return null;
        }
        try {
            const parsed = v.safeParse(
                BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.textBoxAppearance,
                {
                    ...JSON.parse(new TextDecoder().decode(output.subarray(offset + dataLength))),
                    data: toTransferableUint8Array(output.slice(offset, offset + dataLength)),
                },
                {abortEarly: true},
            );
            return parsed.success ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
        } catch {
            return null;
        }
    }
    if (type === 'parseAnnotations') {
        if (kind !== RESPONSE_ANNOTATION_PARSE || output.byteLength < BYTES_HEADER.bytes) {
            return null;
        }
        const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
        if (dataLength !== output.byteLength - BYTES_HEADER.bytes) {
            return null;
        }
        const parsed = v.safeParse(
            BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.parseAnnotations,
            {data: toTransferableUint8Array(output.slice(BYTES_HEADER.bytes))},
            {abortEarly: true},
        );
        return parsed.success ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
    }

    if (
        type === 'getPageGeometry' ||
        type === 'readPageSizes' ||
        type === 'appendAdmission' ||
        type === 'ocrTextVisibility' ||
        type === 'classifyPageImages' ||
        type === 'inspectPdfOptimize' ||
        type === 'sha256SourceFile' ||
        type === 'inspectScanCleanupPdf'
    ) {
        const json = kind === RESPONSE_JSON ? readJsonResult(output) : null;
        const parsed = json?.ok ? v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], json.value, {abortEarly: true}) : null;
        return parsed?.success && !isBrowserPageOpsWasmFailure(parsed.output) ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
    }

    if (type === 'readPageDisplayList') {
        if (kind !== RESPONSE_JSON) {
            return null;
        }
        const json = readJsonResult(output);
        if (!json.ok) {
            return null;
        }
        const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, {commands: json.value}, {abortEarly: true});
        return parsed.success && !isBrowserPageOpsWasmFailure(parsed.output) ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
    }

    if (isReportedWriterType(type)) {
        return parseReportedOutput(type, output) as IBrowserPageOpsWasmResultMap[K] | null;
    }

    if (type === 'readCatalog' || type === 'conformance') {
        if (kind !== RESPONSE_JSON) {
            return null;
        }
        const json = readJsonResult(output);
        if (!json.ok) {
            return null;
        }
        if (type === 'readCatalog') {
            const parsed = v.safeParse(wasmCatalogResultSchema, json.value, {abortEarly: true});
            return parsed.success ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
        }
        const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.conformance, json.value, {abortEarly: true});
        return parsed.success ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
    }

    return null;
}

function runWasmRequest<K extends TByteRequestType>(
    tool: IPdfPageOpsWasmExports,
    type: K,
    payload: IBrowserPageOpsWasmRequestMap[K],
): IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure {
    let builtRequest: ReturnType<typeof buildWasmRequest>;
    try {
        builtRequest = buildWasmRequest({
            type,
            payload,
        } as TBrowserPageOpsWasmRequest);
    } catch (error) {
        return createWasmFailure('invalid-request', error instanceof Error ? getErrorMessage(error) : 'Page operation WASM request failed');
    }

    const called = callPdfPageOpsWasm(tool, builtRequest);
    if (called.status === 'failed') {
        return called;
    }
    return parseWasmOutput(type, called.output) ?? createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
}

/** The longest header a P6 PPM of an engine-sized page has: `P6\n<width> <height>\n255\n`. */
const P6_HEADER_MAX_BYTES = 32;
const LAYER_SINK_INITIAL_BYTES = 1 << 20;
const LAYER_COPY_CHUNK_BYTES = 1 << 20;
/** A decoded MRC layer is at most its pixels' samples plus its file's framing; PNG adds little past that. */
const MRC_DECODED_SINK_SLACK_BYTES = 1 << 20;
const MRC_DECODED_SINK_BYTES_PER_PIXEL = 4;

export interface IBrowserPageOpsExecutionOptions {
    tileRenderId?: number | undefined;
    sourceKey?: string | undefined;
    ocrVisibilitySessionId?: number | undefined;
}

const CLOSE_SESSION_BYTES = new TextEncoder().encode('close');
const PERSISTENT_BLOCK_CACHE_MAX_SOURCES = 2;
const PERSISTENT_BLOCK_CACHE_TOTAL_BLOCKS = 64; // 64 * 64 KiB = 4 MiB total cap
const persistentBlockCaches = new Map<string, Map<number, Uint8Array>>();

interface ISyncFileReaderConstructor {
    new (): {readAsArrayBuffer(blob: Blob): ArrayBuffer};
}
let cachedFileReaderCtor: ISyncFileReaderConstructor | null = null;
let cachedFileReaderInstance: {readAsArrayBuffer(blob: Blob): ArrayBuffer} | null = null;

function getSharedFileReaderSync(): {readAsArrayBuffer(blob: Blob): ArrayBuffer} | null {
    const {FileReaderSync} = globalThis as {FileReaderSync?: ISyncFileReaderConstructor};
    if (!FileReaderSync) {
        return null;
    }
    if (cachedFileReaderCtor !== FileReaderSync || cachedFileReaderInstance === null) {
        cachedFileReaderCtor = FileReaderSync;
        cachedFileReaderInstance = new FileReaderSync();
    }
    return cachedFileReaderInstance;
}

function getPersistentBlockCache(sourceKey: string, blobSize: number): {blocks: Map<number, Uint8Array>; maxBlocks: number} {
    const key = `${sourceKey}:${String(blobSize)}`;
    let blocks = persistentBlockCaches.get(key);
    if (blocks) {
        persistentBlockCaches.delete(key);
        persistentBlockCaches.set(key, blocks);
    } else {
        if (persistentBlockCaches.size >= PERSISTENT_BLOCK_CACHE_MAX_SOURCES) {
            const oldestKey = persistentBlockCaches.keys().next().value;
            if (oldestKey !== undefined) {
                persistentBlockCaches.delete(oldestKey);
            }
        }
        blocks = new Map<number, Uint8Array>();
        persistentBlockCaches.set(key, blocks);
    }
    const maxBlocks = Math.max(1, Math.floor(PERSISTENT_BLOCK_CACHE_TOTAL_BLOCKS / persistentBlockCaches.size));
    // Trim excess blocks when sharing budget across two active sources.
    for (const cache of persistentBlockCaches.values()) {
        while (cache.size > maxBlocks) {
            const oldest = cache.keys().next().value;
            if (oldest === undefined) {
                break;
            }
            cache.delete(oldest);
        }
    }
    return {blocks, maxBlocks};
}

function createWorkerSyncBlobSource(source: Blob, sourceKey?: string) {
    const reader = getSharedFileReaderSync();
    if (!reader) {
        return null;
    }
    if (!sourceKey) {
        return createSyncBlobSource(source, reader);
    }
    const {blocks, maxBlocks} = getPersistentBlockCache(sourceKey, source.size);
    return createSyncBlobSource(source, reader, blocks, maxBlocks);
}

const MAX_VIEWER_SOURCE_SESSIONS = 4;
let nextViewerSourceSessionId = 1;
const viewerSourceSessions = new Map<string, {sessionId: number; tool: IPdfPageOpsWasmExports}>();
const viewerSessionUnsupportedTools = new WeakSet<IPdfPageOpsWasmExports>();

function isUnsupportedViewerSessionError(result: unknown): boolean {
    if (!isBrowserPageOpsWasmFailure(result)) {
        return false;
    }
    const message = result.error.message;
    return (
        message.includes('A read takes one source and no other input') ||
        message.includes('decode-page-image takes one source and a JSON request')
    );
}

function markViewerSessionUnsupported(tool: IPdfPageOpsWasmExports) {
    viewerSessionUnsupportedTools.add(tool);
    for (const [key, entry] of viewerSourceSessions) {
        if (entry.tool === tool) {
            viewerSourceSessions.delete(key);
        }
    }
}

function closeViewerSourceSessionBestEffort(tool: IPdfPageOpsWasmExports, sessionId: number) {
    if (sessionId <= 0 || viewerSessionUnsupportedTools.has(tool)) {
        return;
    }
    try {
        runFileRequest(tool, {
            operation: OPERATION_CODES.readViewerData,
            sourceCount: 0,
            afterPage: sessionId,
            payload: CLOSE_SESSION_BYTES,
        });
    } catch {
        // Closing a cached viewer source session is best-effort.
    }
}

function acquireViewerSourceSessionId(tool: IPdfPageOpsWasmExports, sourceKey: string | undefined, byteLength: number): number {
    if (!sourceKey || viewerSessionUnsupportedTools.has(tool)) {
        return 0;
    }
    const key = `${sourceKey}:${String(byteLength)}`;
    const existing = viewerSourceSessions.get(key);
    if (existing !== undefined) {
        if (existing.tool === tool) {
            viewerSourceSessions.delete(key);
            viewerSourceSessions.set(key, existing);
            return existing.sessionId;
        }
        viewerSourceSessions.delete(key);
    }
    while (viewerSourceSessions.size >= MAX_VIEWER_SOURCE_SESSIONS) {
        const oldestKey = viewerSourceSessions.keys().next().value;
        if (oldestKey === undefined) {
            break;
        }
        const oldest = viewerSourceSessions.get(oldestKey)!;
        viewerSourceSessions.delete(oldestKey);
        closeViewerSourceSessionBestEffort(oldest.tool, oldest.sessionId);
    }
    const sessionId = nextViewerSourceSessionId;
    nextViewerSourceSessionId += 1;
    viewerSourceSessions.set(key, {sessionId, tool});
    return sessionId;
}

/** Closes one cached Rust `OcrTextVisibilitySession` on this worker's page-ops engine. */
export async function closeOcrVisibilitySession(sessionId: number): Promise<void> {
    if (!Number.isSafeInteger(sessionId) || sessionId < 1) {
        return;
    }
    let tool: IPdfPageOpsWasmExports;
    try {
        tool = await loadPdfPageOpsWasm();
    } catch {
        return;
    }
    const files: IPageStructureFiles = {
        sources: [],
        sink: NO_SINK,
        copy: () => Promise.reject(new Error('A read copies nothing')),
    };
    try {
        await withOpenFiles(files, async () =>
            runFileRequest(tool, {
                operation: OPERATION_CODES.ocrTextVisibility,
                sourceCount: 0,
                afterPage: sessionId,
                payload: CLOSE_SESSION_BYTES,
            }),
        );
    } catch {
        // Best-effort cleanup.
    }
}

interface IBoundedSinkFileRequest {
    operation: number;
    source: Blob;
    sourceKey?: string | undefined;
    sessionId?: number | undefined;
    viewerSession?: boolean | undefined;
    tail: Uint8Array;
    /** The most the engine may write; a request whose file would be larger fails instead. */
    maxBytes: number;
    label: string;
}

/**
 * Runs one host-file request that reads `source` by bounded `FileReaderSync` ranges and writes one file to a
 * sink no larger than `maxBytes`, so the document never enters this thread or the engine whole. The engine
 * answers WRITTEN_HEADER, one page when it wrote the file and none when it declined, and its JSON report.
 * `sessionId` reuses the source its inspection session parsed; the engine recognizes a session by the
 * source's length alone, so its caller pins each ID to one revision and never reuses it.
 */
async function runBoundedSinkFileRequest(
    tool: IPdfPageOpsWasmExports,
    request: IBoundedSinkFileRequest,
): Promise<{data: Uint8Array<ArrayBuffer>; report: unknown} | IBrowserPageOpsWasmFailure> {
    const reader = getSharedFileReaderSync();
    if (!reader) {
        return createWasmFailure('invalid-request', `A range-backed ${request.label} requires FileReaderSync inside a worker`);
    }
    const {maxBytes} = request;
    let written: Uint8Array<ArrayBuffer> = new Uint8Array(0);
    let writtenLength = 0;
    const write = (bytes: Uint8Array, at: number) => {
        if (!Number.isSafeInteger(at) || at < 0) {
            throw new Error(`The ${request.label} wrote to an invalid offset`);
        }
        const end = at + bytes.byteLength;
        if (end > maxBytes) {
            throw new Error(`The ${request.label} exceeds its budget`);
        }
        if (end > written.byteLength) {
            const target = written.byteLength === 0 ? LAYER_SINK_INITIAL_BYTES : written.byteLength * 2;
            const grown = new Uint8Array(Math.min(maxBytes, Math.max(end, target)));
            grown.set(written.subarray(0, writtenLength));
            written = grown;
        }
        written.set(bytes, at);
        writtenLength = Math.max(writtenLength, end);
    };
    const syncSource = createWorkerSyncBlobSource(request.source, request.sourceKey) ?? createSyncBlobSource(request.source, reader);
    const files: IPageStructureFiles = {
        sources: [syncSource],
        sink: {
            write,
            read() {
                throw new Error(`A ${request.label} reads nothing back`);
            },
        },
        // A raw layer is a verified stream range the engine leaves for the host to copy.
        copy: async (copies) => {
            for (const {from, length, at} of copies) {
                for (let done = 0; done < length; done += LAYER_COPY_CHUNK_BYTES) {
                    const chunkLength = Math.min(length - done, LAYER_COPY_CHUNK_BYTES);
                    const bytes = new Uint8Array(reader.readAsArrayBuffer(request.source.slice(from + done, from + done + chunkLength)));
                    if (bytes.byteLength !== chunkLength) {
                        throw new Error('The document ended before its cross-reference said');
                    }
                    write(bytes, at + done);
                }
            }
        },
    };
    const effectiveSessionId =
        request.sessionId !== undefined
            ? request.sessionId
            : request.viewerSession
              ? acquireViewerSourceSessionId(tool, request.sourceKey, request.source.size)
              : 0;
    const output = await withOpenFiles(files, async (open) => {
        let answered = runFileRequest(tool, {
            operation: request.operation,
            sourceCount: 1,
            ...(effectiveSessionId > 0 ? {afterPage: effectiveSessionId} : {}),
            payload: request.tail,
        });
        if (request.viewerSession && effectiveSessionId > 0 && isUnsupportedViewerSessionError(answered)) {
            markViewerSessionUnsupported(tool);
            writtenLength = 0;
            open.copies.length = 0;
            answered = runFileRequest(tool, {
                operation: request.operation,
                sourceCount: 1,
                payload: request.tail,
            });
        }
        if (!isBrowserPageOpsWasmFailure(answered)) {
            await files.copy(open.copies);
        }
        return answered;
    });
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    const malformed = () => createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    if (output.byteLength < WRITTEN_HEADER.bytes) {
        return malformed();
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const pageCount = view.getUint32(WRITTEN_HEADER.pageCount, true);
    if (
        view.getUint32(WRITTEN_HEADER.kind, true) !== RESPONSE_WRITTEN ||
        view.getFloat64(WRITTEN_HEADER.length, true) !== writtenLength ||
        pageCount !== (writtenLength > 0 ? 1 : 0)
    ) {
        return malformed();
    }
    let report: unknown;
    try {
        report = JSON.parse(new TextDecoder().decode(output.subarray(WRITTEN_HEADER.bytes)));
    } catch {
        return malformed();
    }
    // Trims the sink to what was written without a second copy where the browser can.
    const data =
        writtenLength === written.byteLength
            ? written
            : typeof written.buffer.transfer === 'function'
              ? new Uint8Array(written.buffer.transfer(writtenLength))
              : written.slice(0, writtenLength);
    return {data, report};
}

/** Holds a bounded-sink answer to its wire schema, which ties the bytes to the report. */
function parseBoundedSinkResult<K extends 'renderScanCleanupRaster' | 'extractMrcLayer' | 'extractMrcDecoded'>(
    type: K,
    result: {data: Uint8Array<ArrayBuffer>; report: unknown} | IBrowserPageOpsWasmFailure,
): IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure {
    if (isBrowserPageOpsWasmFailure(result)) {
        return result;
    }
    const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], result, {abortEarly: true});
    return parsed.success && !isBrowserPageOpsWasmFailure(parsed.output)
        ? (parsed.output as IBrowserPageOpsWasmResultMap[K])
        : createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
}

/**
 * Renders one page's scan raster with `renderScanCleanupRasterFile` (op 48), streaming the P6 PPM it paints
 * into a sink no larger than the request's pixel budget. The wire schema holds the bytes to the report: a P6
 * header naming its size, then exactly its rows.
 */
async function runScanCleanupRasterFile(tool: IPdfPageOpsWasmExports, payload: IBrowserPageOpsWasmRequestMap['renderScanCleanupRaster']) {
    return parseBoundedSinkResult(
        'renderScanCleanupRaster',
        await runBoundedSinkFileRequest(tool, {
            operation: OPERATION_CODES.renderScanCleanupRasterFile,
            source: payload.source,
            sessionId: payload.sessionId,
            tail: new TextEncoder().encode(JSON.stringify(payload.request)),
            maxBytes: P6_HEADER_MAX_BYTES + payload.request.maxPixels * 3,
            label: 'scan cleanup page raster',
        }),
    );
}

/**
 * Copies one raw MRC layer stream with `extractMrcLayerFile` (op 47, I2) after the engine validated its
 * descriptor against the source. The sink holds exactly the expected stream length; a mask whose JBIG2 stage
 * names `/JBIG2Globals` is declined (`jbig2-globals`) with no byte written, so it is never detached.
 */
async function runExtractMrcLayerFile(tool: IPdfPageOpsWasmExports, payload: IBrowserPageOpsWasmRequestMap['extractMrcLayer']) {
    return parseBoundedSinkResult(
        'extractMrcLayer',
        await runBoundedSinkFileRequest(tool, {
            operation: OPERATION_CODES.extractMrcLayerFile,
            source: payload.source,
            tail: new TextEncoder().encode(JSON.stringify(payload.request)),
            maxBytes: payload.request.expectedStreamLength,
            label: 'MRC layer stream',
        }),
    );
}

/**
 * Decodes one layer of a page's MRC selection with `extractMrcDecodedFile` (op 49, I3), which validates the
 * three-plane selection against the same revision's I1 inventory first. The sink holds the layer's pixels and
 * file framing; a larger layer fails instead of growing past them.
 */
async function runExtractMrcDecodedFile(tool: IPdfPageOpsWasmExports, payload: IBrowserPageOpsWasmRequestMap['extractMrcDecoded']) {
    return parseBoundedSinkResult(
        'extractMrcDecoded',
        await runBoundedSinkFileRequest(tool, {
            operation: OPERATION_CODES.extractMrcDecodedFile,
            source: payload.source,
            sessionId: payload.sessionId,
            tail: new TextEncoder().encode(JSON.stringify(payload.request)),
            maxBytes: MRC_DECODED_SINK_SLACK_BYTES + payload.request.maxPixels * MRC_DECODED_SINK_BYTES_PER_PIXEL,
            label: 'decoded MRC layer',
        }),
    );
}

const VIEWER_SLICE_MAX_RESPONSE_BYTES = PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes;
const MAX_TILE_SESSIONS = 4;
const MAX_TILE_SESSIONS_MEMORY_BYTES = 96 * 1024 * 1024;
const TILE_SESSION_IDLE_MS = 30_000;
const TILE_SESSION_HIGH_WATER_IDLE_MS = 5_000;
const INLINE_SLICE_OPTIONS_KEY_MAX_BYTES = 64 * 1024;

interface ICachedTileSession {
    readonly key: string;
    readonly renderId?: number | undefined;
    readonly session: IPdfPageTileSession;
}

const tileSessionLru = new Map<string, ICachedTileSession>();
const releasedRenderIds = new Set<number>();
let tileSessionIdleTimer: ReturnType<typeof setTimeout> | null = null;
let tileSessionEpoch = 0;

function clearTileSessionIdleTimer() {
    if (tileSessionIdleTimer !== null) {
        clearTimeout(tileSessionIdleTimer);
        tileSessionIdleTimer = null;
    }
}

function totalTileSessionsMemoryBytes(): number {
    let total = 0;
    for (const entry of tileSessionLru.values()) {
        total += entry.session.memory?.buffer.byteLength ?? 0;
    }
    return total;
}

function removeTileSession(key: string) {
    const entry = tileSessionLru.get(key);
    if (!entry) {
        return;
    }
    tileSessionLru.delete(key);
    entry.session.close();
    if (tileSessionLru.size === 0) {
        clearTileSessionIdleTimer();
    }
}

function evictTileSessionsToBudget(keepKey?: string) {
    while (tileSessionLru.size > MAX_TILE_SESSIONS || totalTileSessionsMemoryBytes() > MAX_TILE_SESSIONS_MEMORY_BYTES) {
        let evicted = false;
        for (const key of tileSessionLru.keys()) {
            if (key === keepKey) {
                continue;
            }
            removeTileSession(key);
            evicted = true;
            break;
        }
        if (!evicted) {
            break;
        }
    }
}

function peekPrecompiledTileWasm(): WebAssembly.Module | null {
    try {
        if ('peekPdfTileWasm' in tileWasmLoader && typeof tileWasmLoader.peekPdfTileWasm === 'function') {
            return tileWasmLoader.peekPdfTileWasm();
        }
    } catch {
        // Partial mocks may only provide `loadPdfTileWasm`.
    }
    return null;
}

function armTileSessionIdleTimer() {
    clearTileSessionIdleTimer();
    if (tileSessionLru.size === 0) {
        return;
    }
    let hasHighWater = false;
    for (const entry of tileSessionLru.values()) {
        const memory = entry.session.memory;
        if (memory != null && exceedsWasmMemoryHighWater(memory)) {
            hasHighWater = true;
            break;
        }
    }
    const delayMs = hasHighWater ? TILE_SESSION_HIGH_WATER_IDLE_MS : TILE_SESSION_IDLE_MS;
    const timer = setTimeout(() => {
        tileSessionIdleTimer = null;
        releaseTileRender();
    }, delayMs);
    if (typeof timer === 'object' && timer !== null && 'unref' in timer && typeof timer.unref === 'function') {
        timer.unref();
    }
    tileSessionIdleTimer = timer;
}

function installTileSession(entry: ICachedTileSession) {
    const existing = tileSessionLru.get(entry.key);
    if (existing) {
        tileSessionLru.delete(entry.key);
        existing.session.close();
    }
    tileSessionLru.set(entry.key, entry);
    evictTileSessionsToBudget(entry.key);
    armTileSessionIdleTimer();
}

export function releaseTileRender(id?: number) {
    if (id === undefined) {
        tileSessionEpoch += 1;
        clearTileSessionIdleTimer();
        for (const entry of tileSessionLru.values()) {
            entry.session.close();
        }
        tileSessionLru.clear();
        return;
    }
    releasedRenderIds.add(id);
    if (releasedRenderIds.size > 64) {
        const oldest = releasedRenderIds.values().next().value;
        if (oldest !== undefined) {
            releasedRenderIds.delete(oldest);
        }
    }
    for (const [key, entry] of tileSessionLru) {
        if (entry.renderId === id) {
            removeTileSession(key);
        }
    }
}

async function computeSliceOptionsCacheKey(tail: Uint8Array): Promise<string> {
    if (tail.byteLength <= INLINE_SLICE_OPTIONS_KEY_MAX_BYTES) {
        return new TextDecoder().decode(tail);
    }
    if (typeof crypto !== 'undefined' && typeof crypto.subtle?.digest === 'function') {
        const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', toTransferableUint8Array(tail)));
        return `sha256:${String(tail.byteLength)}:${Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join('')}`;
    }
    return new TextDecoder().decode(tail);
}

/**
 * Renders one PDF page tile by reading its single-page slice with `readViewerSlice` (op 55)
 * over positional Blob ranges and no sink, then lazily loading `evb-pdf-tile.wasm` to paint
 * straight-alpha RGBA8 pixels. When `evb-pdf-tile.wasm` is already compiled and a reusable
 * session is requested, copies the slice directly from `evb-pdf-page-ops` linear memory into
 * `evb-pdf-tile` linear memory without an intermediate JS buffer.
 */
async function runRenderPageTileFile(
    tool: IPdfPageOpsWasmExports,
    source: Blob,
    request: TPdfPageTileRequest,
    tail: Uint8Array,
    cacheTarget?: {
        readonly key: string;
        readonly renderId?: number | undefined;
        readonly sourceKey?: string | undefined;
        readonly epoch: number;
    },
): Promise<IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure> {
    const syncSource = createWorkerSyncBlobSource(source, cacheTarget?.sourceKey);
    if (!syncSource) {
        return createWasmFailure('invalid-request', 'A range-backed page tile render requires FileReaderSync inside a worker');
    }
    const files: IPageStructureFiles = {
        sources: [syncSource],
        sink: NO_SINK,
        copy: () => Promise.reject(new Error('A read copies nothing')),
    };
    const viewerSessionId = acquireViewerSourceSessionId(tool, cacheTarget?.sourceKey, source.size);
    const buildSliceRequest = (afterPage: number) => ({
        operation: OPERATION_CODES.readViewerSlice,
        sourceCount: 1,
        afterPage,
        pages: [request.pageNumber],
        payload: tail,
    });

    // Fast path: when tile WASM is already compiled and we are opening a cached LRU session
    // (sourceKey present), stream the slice straight from page-ops linear memory into tile WASM.
    const precompiledTileModule = cacheTarget?.sourceKey !== undefined ? peekPrecompiledTileWasm() : null;
    if (precompiledTileModule !== null && cacheTarget !== undefined) {
        type TDirectSliceOutcome =
            | {readonly status: 'session'; readonly session: IPdfPageTileSession}
            | {readonly status: 'error'; readonly failure: IBrowserPageOpsWasmFailure};

        const openFromOutputView = (outputView: Uint8Array): TDirectSliceOutcome => {
            if (outputView.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
                return {status: 'error', failure: createWasmFailure('too-large', 'Viewer slice response exceeded size limit')};
            }
            let sliceView: Uint8Array;
            try {
                sliceView = decodePdfViewerSliceResponse(outputView);
            } catch {
                return {status: 'error', failure: createWasmFailure('invalid-request', 'Page operation WASM returned malformed output')};
            }
            if (sliceView.byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
                return {status: 'error', failure: createWasmFailure('too-large', 'Viewer slice exceeded size limit')};
            }
            try {
                const session = openPdfPageTileSessionFromReader(precompiledTileModule, sliceView.byteLength, (target) =>
                    target.set(sliceView),
                );
                return {status: 'session', session};
            } catch (error) {
                return {
                    status: 'error',
                    failure: createWasmFailure(
                        isWasmRuntimeError(error) ? 'too-large' : 'native-failure',
                        `Page tile rendering failed: ${getErrorMessage(error)}`,
                    ),
                };
            }
        };

        const directResult = await withOpenFiles(files, async () => {
            let called = runFileRequestWithConsumer(tool, buildSliceRequest(viewerSessionId), openFromOutputView);
            if (viewerSessionId > 0 && isUnsupportedViewerSessionError(called)) {
                markViewerSessionUnsupported(tool);
                called = runFileRequestWithConsumer(tool, buildSliceRequest(0), openFromOutputView);
            }
            return called;
        });
        if (tool.memory.buffer.byteLength > PAGE_OPS_SLICE_RETAIN_BYTES) {
            discardPdfPageOpsWasm(tool);
        }
        if (isBrowserPageOpsWasmFailure(directResult)) {
            return directResult;
        }
        const directOutcome = directResult.output;
        if (directOutcome.status === 'error') {
            return directOutcome.failure;
        }
        const {session} = directOutcome;
        const shouldRetain =
            cacheTarget.epoch === tileSessionEpoch && (cacheTarget.renderId === undefined || !releasedRenderIds.has(cacheTarget.renderId));
        if (!shouldRetain) {
            try {
                return paintRegion(request, () => session.render(request));
            } finally {
                session.close();
            }
        }
        const painted = paintRegion(request, () => session.render(request));
        if (isBrowserPageOpsWasmFailure(painted)) {
            session.close();
            return painted;
        }
        installTileSession({
            key: cacheTarget.key,
            renderId: cacheTarget.renderId,
            session,
        });
        return painted;
    }

    const output = await withOpenFiles(files, async () => {
        let called = runFileRequest(tool, buildSliceRequest(viewerSessionId));
        if (viewerSessionId > 0 && isUnsupportedViewerSessionError(called)) {
            markViewerSessionUnsupported(tool);
            called = runFileRequest(tool, buildSliceRequest(0));
        }
        return called;
    });
    if (tool.memory.buffer.byteLength > PAGE_OPS_SLICE_RETAIN_BYTES) {
        discardPdfPageOpsWasm(tool);
    }
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    if (output.byteLength > VIEWER_SLICE_MAX_RESPONSE_BYTES) {
        return createWasmFailure('too-large', 'Viewer slice response exceeded size limit');
    }
    let slice: Uint8Array;
    try {
        slice = decodePdfViewerSliceResponse(output);
    } catch {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    if (slice.byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
        return createWasmFailure('too-large', 'Viewer slice exceeded size limit');
    }
    let tileModule: WebAssembly.Module;
    try {
        tileModule = await tileWasmLoader.loadPdfTileWasm();
    } catch (error) {
        return createWasmFailure(
            error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
            `The browser PDF tile renderer could not be loaded: ${getErrorMessage(error)}`,
        );
    }
    const shouldRetain =
        cacheTarget !== undefined &&
        cacheTarget.epoch === tileSessionEpoch &&
        (cacheTarget.renderId === undefined || !releasedRenderIds.has(cacheTarget.renderId));
    if (!shouldRetain) {
        return paintRegion(request, () => renderPdfPageTile(tileModule, slice, request));
    }
    let session: IPdfPageTileSession | null = null;
    const painted = paintRegion(request, () => {
        session = openPdfPageTileSession(tileModule, slice);
        return session.render(request);
    });
    if (isBrowserPageOpsWasmFailure(painted)) {
        (session as IPdfPageTileSession | null)?.close();
        return painted;
    }
    if (session !== null) {
        installTileSession({
            key: cacheTarget.key,
            renderId: cacheTarget.renderId,
            session,
        });
    }
    return painted;
}

function paintRegion(request: TPdfPageTileRequest, paint: () => Uint8Array<ArrayBuffer>) {
    let pixels: Uint8Array<ArrayBuffer>;
    try {
        pixels = paint();
    } catch (error) {
        return createWasmFailure(
            isWasmRuntimeError(error) ? 'too-large' : 'native-failure',
            `Page tile rendering failed: ${getErrorMessage(error)}`,
        );
    }
    const expectedBytes = request.width * request.height * 4;
    if (!(pixels instanceof Uint8Array) || pixels.byteLength !== expectedBytes) {
        return createWasmFailure('invalid-request', 'Page tile renderer returned malformed output');
    }
    const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, {pixels: toTransferableUint8Array(pixels)}, {abortEarly: true});
    return parsedResult.success
        ? parsedResult.output
        : createWasmFailure('invalid-request', 'Page tile renderer returned malformed output');
}

/**
 * Decodes one page `/Image` XObject with `decodePageImageFile` (op 53), streaming straight-alpha RGBA8 pixels
 * into a sink bounded to the request's exact `width * height * 4` byte budget, or renders a page tile via
 * `readViewerSlice` (op 55) and `evb-pdf-tile.wasm`.
 */
async function runDecodePageImageFile(
    payload: IBrowserPageOpsWasmRequestMap['decodePageImage'],
    beforeRun?: () => Promise<void>,
    observeIdentity?: TObserveWasmIdentity,
    executionOptions?: IBrowserPageOpsExecutionOptions,
): Promise<IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure> {
    const parsedRequest = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, payload.request, {abortEarly: true});
    if (!parsedRequest.success) {
        return createWasmFailure('invalid-request', 'Invalid decodePageImage request');
    }
    const request = parsedRequest.output;
    const renderId = executionOptions?.tileRenderId;
    const sourceKey = executionOptions?.sourceKey;
    if (renderId !== undefined) {
        releasedRenderIds.delete(renderId);
    }

    if (!('resource' in request)) {
        let tail: Uint8Array;
        try {
            tail = encodePdfViewerSliceOptions(request);
        } catch (error) {
            return createWasmFailure('invalid-request', error instanceof Error ? getErrorMessage(error) : 'Invalid page tile request');
        }
        const cacheKey =
            sourceKey !== undefined
                ? `${sourceKey}:${String(payload.source.size)}:${String(request.pageNumber)}:${await computeSliceOptionsCacheKey(tail)}`
                : renderId !== undefined
                  ? `render:${String(renderId)}`
                  : undefined;

        if (cacheKey !== undefined && !beforeRun && !observeIdentity) {
            const cached = tileSessionLru.get(cacheKey);
            if (cached && !cached.session.closed) {
                // Touch LRU
                tileSessionLru.delete(cacheKey);
                tileSessionLru.set(cacheKey, cached);
                clearTileSessionIdleTimer();
                const result = paintRegion(request, () => cached.session.render(request));
                if (isBrowserPageOpsWasmFailure(result)) {
                    removeTileSession(cacheKey);
                } else {
                    armTileSessionIdleTimer();
                }
                return result;
            }
        }

        const loadEpoch = tileSessionEpoch;
        let tool: IPdfPageOpsWasmExports;
        try {
            tool = await loadPdfPageOpsWasm(observeIdentity);
        } catch (error) {
            return createWasmLoadFailure(error);
        }
        await beforeRun?.();
        return runRenderPageTileFile(
            tool,
            payload.source,
            request,
            tail,
            cacheKey === undefined ? undefined : {key: cacheKey, renderId, sourceKey, epoch: loadEpoch},
        );
    }

    let tool: IPdfPageOpsWasmExports;
    try {
        tool = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    await beforeRun?.();
    const {pageNumber, resource, width, height} = request;
    const maxPixels = width * height;
    const expectedBytes = maxPixels * 4;
    const result = await runBoundedSinkFileRequest(tool, {
        operation: OPERATION_CODES.decodePageImageFile,
        source: payload.source,
        sourceKey,
        viewerSession: sourceKey !== undefined,
        tail: new TextEncoder().encode(JSON.stringify({pageNumber, resource, maxPixels})),
        maxBytes: expectedBytes,
        label: 'decoded page image',
    });
    if (isBrowserPageOpsWasmFailure(result)) {
        return result;
    }
    const malformed = () => createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    const parsedReport = v.safeParse(PDF_PAGE_IMAGE_REPORT_SCHEMA, result.report, {abortEarly: true});
    if (!parsedReport.success) {
        return malformed();
    }
    const report = parsedReport.output;
    if (report.status === 'unsupported') {
        return result.data.byteLength === 0 ? {pixels: null} : malformed();
    }
    if (
        report.width !== width ||
        report.height !== height ||
        report.byteLength !== expectedBytes ||
        result.data.byteLength !== expectedBytes
    ) {
        return malformed();
    }
    const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, {pixels: result.data}, {abortEarly: true});
    return parsedResult.success ? parsedResult.output : malformed();
}

const rejectReadSink = () => {
    throw new Error('A read writes nothing');
};
const NO_SINK = {write: rejectReadSink, read: rejectReadSink};

/**
 * Reads one viewer metadata or text query with `readViewerData` (op 54), reading `payload.source` by bounded
 * `FileReaderSync` ranges and bounding the JSON reply to `PDF_VIEWER_DATA_MAX_JSON_BYTES`.
 */
async function runReadViewerData(
    tool: IPdfPageOpsWasmExports,
    payload: IBrowserPageOpsWasmRequestMap['readViewerData'],
    sourceKey?: string,
): Promise<IBrowserPageOpsWasmResultMap['readViewerData'] | IBrowserPageOpsWasmFailure> {
    const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, payload.query, {abortEarly: true});
    if (!parsedQuery.success) {
        return createWasmFailure('invalid-request', 'Invalid readViewerData query');
    }
    const syncSource = createWorkerSyncBlobSource(payload.source, sourceKey);
    if (!syncSource) {
        return createWasmFailure('invalid-request', 'A range-backed viewer data read requires FileReaderSync inside a worker');
    }
    const files: IPageStructureFiles = {
        sources: [syncSource],
        sink: NO_SINK,
        copy: () => Promise.reject(new Error('A read copies nothing')),
    };
    const encodedQuery = new TextEncoder().encode(JSON.stringify(parsedQuery.output));
    const viewerSessionId = acquireViewerSourceSessionId(tool, sourceKey, payload.source.size);
    const output = await withOpenFiles(files, async () => {
        let called = runFileRequest(tool, {
            operation: OPERATION_CODES.readViewerData,
            sourceCount: 1,
            ...(viewerSessionId > 0 ? {afterPage: viewerSessionId} : {}),
            payload: encodedQuery,
        });
        if (viewerSessionId > 0 && isUnsupportedViewerSessionError(called)) {
            markViewerSessionUnsupported(tool);
            called = runFileRequest(tool, {
                operation: OPERATION_CODES.readViewerData,
                sourceCount: 1,
                payload: encodedQuery,
            });
        }
        return called;
    });
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    const malformed = () => createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    if (output.byteLength < BYTES_HEADER.bytes) {
        return malformed();
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    if (view.getUint32(BYTES_HEADER.kind, true) !== RESPONSE_JSON) {
        return malformed();
    }
    const json = readJsonResult(output, PDF_VIEWER_DATA_MAX_JSON_BYTES);
    if (!json.ok) {
        return malformed();
    }
    const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, json.value, {abortEarly: true});
    if (!parsed.success || !isMatchingPdfViewerDataResult(parsedQuery.output, parsed.output)) {
        return malformed();
    }
    return parsed.output;
}

/** A read of one document the engine takes by range from `payload.source`, answered as the byte request was. */
async function runFileRead<K extends TFileReadType>(
    tool: IPdfPageOpsWasmExports,
    type: K,
    payload: IBrowserPageOpsWasmRequestMap[K],
    executionOptions?: IBrowserPageOpsExecutionOptions,
) {
    const syncSource = createWorkerSyncBlobSource(payload.source, executionOptions?.sourceKey);
    const files: IPageStructureFiles = {
        sources: [syncSource ?? (await blobSource(payload.source))],
        sink: NO_SINK,
        copy: () => Promise.reject(new Error('A read copies nothing')),
    };
    const tail = type === 'ocrTextVisibility' ? encodeOcrTextVisibilityTail(payload) : undefined;
    const isViewerDisplayList = type === 'readPageDisplayList';
    const sessionId =
        type === 'ocrTextVisibility' && executionOptions?.ocrVisibilitySessionId !== undefined
            ? executionOptions.ocrVisibilitySessionId
            : isViewerDisplayList
              ? acquireViewerSourceSessionId(tool, executionOptions?.sourceKey, payload.source.size)
              : 0;
    const output = await withOpenFiles(files, async () => {
        let called = runFileRequest(tool, {
            operation: OPERATION_CODES[type],
            sourceCount: 1,
            ...(sessionId > 0 ? {afterPage: sessionId} : {}),
            ...('pages' in payload ? {pages: payload.pages} : {}),
            ...('pageNumber' in payload ? {pages: [payload.pageNumber]} : {}),
            ...(tail ? {payload: tail} : {}),
        });
        if (isViewerDisplayList && sessionId > 0 && isUnsupportedViewerSessionError(called)) {
            markViewerSessionUnsupported(tool);
            called = runFileRequest(tool, {
                operation: OPERATION_CODES[type],
                sourceCount: 1,
                ...('pages' in payload ? {pages: payload.pages} : {}),
                ...('pageNumber' in payload ? {pages: [payload.pageNumber]} : {}),
                ...(tail ? {payload: tail} : {}),
            });
        }
        return called;
    });
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    return parseWasmOutput(type, output) ?? createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
}

/** Repairs eligible page-tree defects on `payload.source`, capturing only the appended incremental tail. */
async function runRepairPageTree(
    tool: IPdfPageOpsWasmExports,
    payload: IBrowserPageOpsWasmRequestMap['repairPageTree'],
): Promise<IBrowserPageOpsWasmResultMap['repairPageTree'] | IBrowserPageOpsWasmFailure> {
    const sourceLen = payload.source.size;
    let tail = new Uint8Array(0);
    let tailLen = 0;
    const files: IPageStructureFiles = {
        sources: [await blobSource(payload.source)],
        sink: {
            write: (bytes, at) => {
                const rel = at - sourceLen;
                if (rel < 0) {
                    throw new Error('Page-tree repair wrote before the end of its source');
                }
                const end = rel + bytes.byteLength;
                if (end > tail.byteLength) {
                    const grown = new Uint8Array(Math.max(end, Math.max(4096, tail.byteLength * 2)));
                    grown.set(tail.subarray(0, tailLen), 0);
                    tail = grown;
                }
                tail.set(bytes, rel);
                tailLen = Math.max(tailLen, end);
            },
            read: (into, offset) => {
                const rel = offset - sourceLen;
                if (rel < 0 || rel + into.byteLength > tailLen) {
                    throw new Error('Page-tree repair read outside its appended revision');
                }
                into.set(tail.subarray(rel, rel + into.byteLength));
            },
        },
        copy: () => Promise.reject(new Error('Page-tree repair copies nothing')),
    };
    const output = await withOpenFiles(files, async () =>
        runFileRequest(tool, {
            operation: OPERATION_CODES.repairPageTreeFile,
            sourceCount: 1,
        }),
    );
    if (isBrowserPageOpsWasmFailure(output)) {
        return output;
    }
    if (output.byteLength !== WRITTEN_HEADER.bytes) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const kind = view.getUint32(WRITTEN_HEADER.kind, true);
    const pageCount = view.getUint32(WRITTEN_HEADER.pageCount, true);
    const writtenLength = view.getFloat64(WRITTEN_HEADER.length, true);
    if (kind !== RESPONSE_WRITTEN || pageCount < 1 || !Number.isFinite(writtenLength)) {
        return createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    }
    if (tailLen > 0 && writtenLength !== sourceLen + tailLen) {
        return createWasmFailure('invalid-request', 'Page-tree repair output length did not match written bytes');
    }
    return {
        data: toTransferableUint8Array(tail.slice(0, tailLen)),
        pageCount,
    };
}

function decodeSidecarBox(record: Record<string, unknown>, prefix: 'media' | 'crop'): IPdfRectBox | null | undefined {
    const x = record[`${prefix}XPoints`];
    const y = record[`${prefix}YPoints`];
    const width = record[`${prefix}WidthPoints`];
    const height = record[`${prefix}HeightPoints`];
    if (
        (x === undefined || x === null) &&
        (y === undefined || y === null) &&
        (width === undefined || width === null) &&
        (height === undefined || height === null)
    ) {
        return null;
    }
    if (
        typeof x === 'number' &&
        Number.isFinite(x) &&
        typeof y === 'number' &&
        Number.isFinite(y) &&
        typeof width === 'number' &&
        Number.isFinite(width) &&
        typeof height === 'number' &&
        Number.isFinite(height)
    ) {
        return {x, y, width, height};
    }
    return undefined;
}

/**
 * Classifies effective crop status for a window of pages in one range-backed
 * metadata-only pass over `payload.source`, discarding each bounded JSONL
 * sidecar chunk immediately after extracting requested pages.
 */
async function runReadPageCropStatuses(
    tool: IPdfPageOpsWasmExports,
    payload: IBrowserPageOpsWasmRequestMap['readPageCropStatuses'],
): Promise<IBrowserPageOpsWasmResultMap['readPageCropStatuses'] | IBrowserPageOpsWasmFailure> {
    const requested = new Set(payload.pages);
    const statuses = new Map<number, TPdfPageCropStatus>();
    const decoder = new TextDecoder();
    let pendingLine = '';
    let sawHeader = false;
    const processLine = (rawLine: string) => {
        const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
        if (line.length === 0) {
            return;
        }
        if (!sawHeader) {
            sawHeader = true;
            return;
        }
        const parsed: unknown = JSON.parse(line);
        if (!isRecord(parsed) || !Array.isArray(parsed.pages)) {
            return;
        }
        for (const entry of parsed.pages) {
            if (!isRecord(entry) || typeof entry.pageNumber !== 'number' || !requested.has(entry.pageNumber)) {
                continue;
            }
            const mediaBox = decodeSidecarBox(entry, 'media');
            const cropBox = decodeSidecarBox(entry, 'crop');
            const cropStatus: TPdfPageCropStatus = cropBox === undefined ? 'unknown' : resolvePdfPageCropStatus(mediaBox ?? null, cropBox);
            statuses.set(entry.pageNumber, cropStatus);
        }
    };
    const files: IPageStructureFiles = {
        sources: [await blobSource(payload.source)],
        sink: {
            write: (bytes) => {
                pendingLine += decoder.decode(bytes, {stream: true});
                for (let newline = pendingLine.indexOf('\n'); newline >= 0; newline = pendingLine.indexOf('\n')) {
                    processLine(pendingLine.slice(0, newline));
                    pendingLine = pendingLine.slice(newline + 1);
                }
            },
            read: () => {
                throw new Error('Page crop status read reads nothing');
            },
        },
        copy: () => Promise.reject(new Error('Page crop status read copies nothing')),
    };
    try {
        const output = await withOpenFiles(files, async () =>
            runFileRequest(tool, {
                operation: OPERATION_CODES.readPageSizesSidecar,
                sourceCount: 1,
                afterPage: 1,
            }),
        );
        if (isBrowserPageOpsWasmFailure(output)) {
            return output;
        }
        pendingLine += decoder.decode();
        if (pendingLine.length > 0) {
            processLine(pendingLine);
            pendingLine = '';
        }
        return {
            pages: payload.pages.map((pageNumber) => ({
                pageNumber,
                cropStatus: statuses.get(pageNumber) ?? 'unknown',
            })),
        };
    } catch (error) {
        return createWasmFailure('invalid-request', getErrorMessage(error));
    }
}

/**
 * Runs a page operation in this thread's engine. `beforeRun` is awaited once
 * the module has loaded and before any input enters the engine; a caller
 * whose request has ended throws there, and the engine is not entered.
 */
export async function tryRunBrowserPageOpsWithWasm<K extends TBrowserPageOpsWasmRequestType>(
    type: K,
    payload: IBrowserPageOpsWasmRequestMap[K],
    beforeRun?: () => Promise<void>,
    observeIdentity?: TObserveWasmIdentity,
    tileRenderOrOptions?: number | IBrowserPageOpsExecutionOptions,
): Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure> {
    const executionOptions: IBrowserPageOpsExecutionOptions | undefined =
        typeof tileRenderOrOptions === 'number' ? {tileRenderId: tileRenderOrOptions} : tileRenderOrOptions;
    if (type === 'decodePageImage') {
        return runDecodePageImageFile(
            payload as IBrowserPageOpsWasmRequestMap['decodePageImage'],
            beforeRun,
            observeIdentity,
            executionOptions,
        ) as Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure>;
    }
    let tool: IPdfPageOpsWasmExports;
    try {
        tool = await loadPdfPageOpsWasm(observeIdentity);
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    await beforeRun?.();

    if (
        type === 'getPageGeometry' ||
        type === 'readPageSizes' ||
        type === 'readPageDisplayList' ||
        type === 'appendAdmission' ||
        type === 'parseAnnotations' ||
        type === 'readCatalog' ||
        type === 'conformance' ||
        type === 'ocrTextVisibility' ||
        type === 'classifyPageImages' ||
        type === 'inspectPdfOptimize' ||
        type === 'sha256SourceFile'
    ) {
        return runFileRead(
            tool,
            type as TFileReadType,
            payload as IBrowserPageOpsWasmRequestMap[TFileReadType],
            executionOptions,
        ) as Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure>;
    }
    if (type === 'readPageCropStatuses') {
        return runReadPageCropStatuses(tool, payload as IBrowserPageOpsWasmRequestMap['readPageCropStatuses']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'decrypt') {
        return runBrowserDecryptFileWasm(tool, payload as IBrowserPageOpsWasmRequestMap['decrypt']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'repairPageTree') {
        return runRepairPageTree(tool, payload as IBrowserPageOpsWasmRequestMap['repairPageTree']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'renderScanCleanupRaster') {
        return runScanCleanupRasterFile(tool, payload as IBrowserPageOpsWasmRequestMap['renderScanCleanupRaster']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'extractMrcLayer') {
        return runExtractMrcLayerFile(tool, payload as IBrowserPageOpsWasmRequestMap['extractMrcLayer']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'extractMrcDecoded') {
        return runExtractMrcDecodedFile(tool, payload as IBrowserPageOpsWasmRequestMap['extractMrcDecoded']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'readViewerData') {
        return runReadViewerData(tool, payload as IBrowserPageOpsWasmRequestMap['readViewerData'], executionOptions?.sourceKey) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    return runWasmRequest(tool, type as TByteRequestType, payload as IBrowserPageOpsWasmRequestMap[TByteRequestType]) as
        IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure;
}
