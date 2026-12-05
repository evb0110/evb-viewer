import {getErrorMessage} from '@app/utils/error';
import {encodeOcrTextVisibilityTail} from '@contracts/pdfOcrTextVisibility';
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
    RESPONSE_REPORTED_INCREMENT,
    RESPONSE_REPORTED_PDF,
    RESPONSE_REPORTED_RASTER,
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
import {resolvePdfjsPageCropStatus, type IPdfjsRectBox, type TPdfjsPageCropStatus} from '@pdf-core/pdfjsPageText';
import {exceedsWasmMemoryHighWater} from '@app/platform/browser/loadWasmWithDeadline';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {
    blobSource,
    callPdfPageOpsWasm,
    createWasmFailure,
    createWasmLoadFailure,
    loadPdfPageOpsWasm,
    releasePdfPageOpsWasmAboveHighWater,
    runFileRequest,
    toWasmU32,
    withOpenFiles,
    writeMagic,
    writeU32,
    type IPageStructureFiles,
    type IPdfPageOpsWasmExports,
} from '@app/platform/browser/pdfPageEngine';
import {runBrowserDecryptFileWasm} from '@app/platform/browser-api/runBrowserDecryptFileWasm';
import * as v from 'valibot';
export {isBrowserPageOpsWasmFailure, type IBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';

// Host-file writers read and write files through the engine's host imports, not a request buffer.
type IBrowserPageOpsWasmRequestMap = Omit<IBrowserPageOpsWorkerRequestMap, 'pageStructure' | 'printAppearances'>;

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
    | 'appendAdmission'
    | 'parseAnnotations'
    | 'readCatalog'
    | 'conformance'
    | 'ocrTextVisibility'
    | 'classifyPageImages'
    | 'inspectPdfOptimize'
    | 'sha256SourceFile';
/** Requests that carry their document in the request buffer. */
type TByteRequestType = Exclude<TBrowserPageOpsWasmRequestType, TFileReadType | 'repairPageTree' | 'decrypt' | 'readPageCropStatuses'>;

type TBrowserPageOpsWasmRequest = {
    [K in TByteRequestType]: {
        type: K;
        payload: IBrowserPageOpsWasmRequestMap[K];
    };
}[TByteRequestType];

interface ICachedDocumentSlot {
    key: string;
    handle: number;
    tool: IPdfPageOpsWasmExports;
}

// One parsed PDF Document kept warm in this thread's page-ops WASM instance,
// keyed by document ref + revision so sequential page rasters avoid copying
// and re-parsing the entire PDF.
let cachedDocument: ICachedDocumentSlot | null = null;
let nextCachedDocumentHandle = 1;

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

/**
 * Closes any parsed PDF `Document` cached in this thread's WASM instance whose
 * key matches `keyPrefix` (or any cached document when `keyPrefix` is omitted),
 * and releases the WASM instance if its memory grew past the high-water mark.
 */
export function evictCachedBrowserPageOpsDocument(keyPrefix?: string) {
    const slot = cachedDocument;
    if (!slot) {
        return;
    }
    if (keyPrefix !== undefined && !slot.key.startsWith(keyPrefix)) {
        return;
    }
    cachedDocument = null;
    if (exceedsWasmMemoryHighWater(slot.tool.memory)) {
        releasePdfPageOpsWasmAboveHighWater(slot.tool);
        return;
    }
    try {
        const frame = buildStandardFrame({
            operation: OPERATION_CODES.closeDocument,
            pageNumber: slot.handle,
        });
        callPdfPageOpsWasm(slot.tool, frame);
    } catch {
        // Instance may already have been discarded after a trap.
    } finally {
        releasePdfPageOpsWasmAboveHighWater(slot.tool);
    }
}

/**
 * Evicts any cached parsed document held by `tool` and discards the WASM
 * instance once its linear memory crossed the high-water threshold, after
 * the caller has copied its output out of WASM memory.
 */
function evictIfAboveHighWater(tool: IPdfPageOpsWasmExports) {
    if (!exceedsWasmMemoryHighWater(tool.memory)) {
        return;
    }
    if (cachedDocument?.tool === tool) {
        cachedDocument = null;
    }
    releasePdfPageOpsWasmAboveHighWater(tool);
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
        case 'recompressImages':
            return buildInstructedWasmRequest(OPERATION_CODES[request.type], {
                data: request.payload.data,
                instructions: request.payload.instructions,
                attachments: [],
            });
        case 'renderScanCleanupRaster':
            return buildInstructedWasmRequest(OPERATION_CODES.renderScanCleanupRaster, {
                data: request.payload.data ?? new Uint8Array(),
                instructions: request.payload.request,
                attachments: [],
            });
        case 'overlayText':
            return buildInstructedWasmRequest(OPERATION_CODES.overlayText, {
                data: request.payload.data,
                instructions: request.payload.instructions,
                attachments: [request.payload.sourceData],
            });
        case 'replacePageImages':
            return buildInstructedWasmRequest(OPERATION_CODES.replacePageImages, {
                data: request.payload.data,
                instructions: request.payload.instructions,
                attachments: request.payload.replacementPdfs,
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

function readJsonResult(output: Uint8Array) {
    if (output.byteLength < BYTES_HEADER.bytes) {
        return null;
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (dataLength !== output.byteLength - BYTES_HEADER.bytes) {
        return null;
    }
    try {
        return JSON.parse(new TextDecoder().decode(output.slice(BYTES_HEADER.bytes))) as unknown;
    } catch {
        return null;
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
    recompressImages: RESPONSE_REPORTED_INCREMENT,
    replacePageImages: RESPONSE_REPORTED_INCREMENT,
    renderScanCleanupRaster: RESPONSE_REPORTED_RASTER,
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
        const parsed =
            kind === RESPONSE_JSON
                ? v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], readJsonResult(output), {abortEarly: true})
                : null;
        return parsed?.success && !isBrowserPageOpsWasmFailure(parsed.output) ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
    }

    if (isReportedWriterType(type)) {
        return parseReportedOutput(type, output) as IBrowserPageOpsWasmResultMap[K] | null;
    }

    if (type === 'readCatalog' || type === 'conformance') {
        if (kind !== RESPONSE_JSON) {
            return null;
        }
        const value: unknown = readJsonResult(output);
        if (type === 'readCatalog') {
            const parsed = v.safeParse(wasmCatalogResultSchema, value, {abortEarly: true});
            return parsed.success ? (parsed.output as IBrowserPageOpsWasmResultMap[K]) : null;
        }
        const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.conformance, value, {abortEarly: true});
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

    const called = callPdfPageOpsWasm(tool, builtRequest, {
        // Preserve an active cached Document instance while unrelated requests run.
        ...(cachedDocument?.tool === tool ? {skipHighWaterRelease: true} : {}),
    });
    if (called.status === 'failed') {
        if (cachedDocument?.tool === tool && called.error.code === 'too-large') {
            evictCachedBrowserPageOpsDocument();
        } else {
            evictIfAboveHighWater(tool);
        }
        return called;
    }

    const parsed =
        parseWasmOutput(type, called.output) ?? createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    evictIfAboveHighWater(tool);
    return parsed;
}

async function runCachedScanCleanupRaster(
    initialTool: IPdfPageOpsWasmExports,
    payload: IBrowserPageOpsWasmRequestMap['renderScanCleanupRaster'],
): Promise<IBrowserPageOpsWasmResultMap['renderScanCleanupRaster'] | IBrowserPageOpsWasmFailure> {
    let tool = initialTool;
    const cacheKey = payload.cacheKey;
    if (cacheKey === undefined) {
        const data = payload.data ?? new Uint8Array(await payload.source!.arrayBuffer());
        return runWasmRequest(tool, 'renderScanCleanupRaster', {
            ...payload,
            data,
        });
    }

    const requestJson = new TextEncoder().encode(JSON.stringify(payload.request));
    const renderWithHandle = (activeTool: IPdfPageOpsWasmExports, handle: number) => {
        const frame = buildStandardFrame({
            operation: OPERATION_CODES.renderScanCleanupRasterCached,
            pageNumber: handle,
            insertionData: requestJson,
        });
        return callPdfPageOpsWasm(activeTool, frame, {skipHighWaterRelease: true});
    };

    if (cachedDocument !== null && cachedDocument.key === cacheKey && cachedDocument.tool === tool) {
        const hit = renderWithHandle(tool, cachedDocument.handle);
        if (hit.status === 'succeeded') {
            const parsed =
                parseWasmOutput('renderScanCleanupRaster', hit.output) ??
                createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
            evictIfAboveHighWater(tool);
            return parsed;
        }
        if (hit.error.code !== 'invalid-request' || !hit.error.message.includes('Cached PDF document handle is not open')) {
            if (hit.error.code === 'too-large') {
                evictCachedBrowserPageOpsDocument();
            } else {
                evictIfAboveHighWater(tool);
            }
            return hit;
        }
        cachedDocument = null;
    }

    // Evict any prior document before loading the instance for the new revision
    // so a retired above-high-water instance is never reused to open document B.
    if (cachedDocument !== null) {
        evictCachedBrowserPageOpsDocument();
        try {
            tool = await loadPdfPageOpsWasm();
        } catch (error) {
            return createWasmLoadFailure(error);
        }
    }

    const bytes = payload.data ?? new Uint8Array(await payload.source!.arrayBuffer());
    const handle = nextCachedDocumentHandle;
    nextCachedDocumentHandle = nextCachedDocumentHandle >= 0xffff_ffff ? 1 : nextCachedDocumentHandle + 1;
    const openFrame = buildStandardFrame({
        operation: OPERATION_CODES.openDocument,
        pageNumber: handle,
        data: bytes,
    });
    const opened = callPdfPageOpsWasm(tool, openFrame, {skipHighWaterRelease: true});
    if (opened.status === 'failed') {
        releasePdfPageOpsWasmAboveHighWater(tool);
        return opened;
    }
    cachedDocument = {
        key: cacheKey,
        handle,
        tool,
    };

    const rendered = renderWithHandle(tool, handle);
    if (rendered.status === 'failed') {
        if (rendered.error.code === 'too-large') {
            evictCachedBrowserPageOpsDocument();
        } else {
            evictIfAboveHighWater(tool);
        }
        return rendered;
    }
    const parsed =
        parseWasmOutput('renderScanCleanupRaster', rendered.output) ??
        createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    evictIfAboveHighWater(tool);
    return parsed;
}

const rejectReadSink = () => {
    throw new Error('A read writes nothing');
};
const NO_SINK = {write: rejectReadSink, read: rejectReadSink};

/** A read of one document the engine takes by range from `payload.source`, answered as the byte request was. */
async function runFileRead<K extends TFileReadType>(tool: IPdfPageOpsWasmExports, type: K, payload: IBrowserPageOpsWasmRequestMap[K]) {
    const files: IPageStructureFiles = {
        sources: [await blobSource(payload.source)],
        sink: NO_SINK,
        copy: () => Promise.reject(new Error('A read copies nothing')),
    };
    try {
        const tail = encodeOcrTextVisibilityTail(payload);
        const output = await withOpenFiles(files, async () =>
            runFileRequest(
                tool,
                {
                    operation: OPERATION_CODES[type],
                    sourceCount: 1,
                    ...('pages' in payload ? {pages: payload.pages} : {}),
                    ...('pageNumber' in payload ? {pages: [payload.pageNumber]} : {}),
                    ...(tail ? {payload: tail} : {}),
                },
                cachedDocument?.tool === tool ? {skipHighWaterRelease: true} : undefined,
            ),
        );
        if (isBrowserPageOpsWasmFailure(output)) {
            return output;
        }
        return parseWasmOutput(type, output) ?? createWasmFailure('invalid-request', 'Page operation WASM returned malformed output');
    } finally {
        evictIfAboveHighWater(tool);
    }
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
    try {
        const output = await withOpenFiles(files, async () =>
            runFileRequest(
                tool,
                {
                    operation: OPERATION_CODES.repairPageTreeFile,
                    sourceCount: 1,
                },
                cachedDocument?.tool === tool ? {skipHighWaterRelease: true} : undefined,
            ),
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
    } finally {
        evictIfAboveHighWater(tool);
    }
}

function decodeSidecarBox(record: Record<string, unknown>, prefix: 'media' | 'crop'): IPdfjsRectBox | null | undefined {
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
    const statuses = new Map<number, TPdfjsPageCropStatus>();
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
            const cropStatus: TPdfjsPageCropStatus =
                cropBox === undefined ? 'unknown' : resolvePdfjsPageCropStatus(mediaBox ?? null, cropBox);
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
            runFileRequest(
                tool,
                {
                    operation: OPERATION_CODES.readPageSizesSidecar,
                    sourceCount: 1,
                    afterPage: 1,
                },
                cachedDocument?.tool === tool ? {skipHighWaterRelease: true} : undefined,
            ),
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
    } finally {
        evictIfAboveHighWater(tool);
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
): Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure> {
    let tool: IPdfPageOpsWasmExports;
    try {
        tool = await loadPdfPageOpsWasm();
    } catch (error) {
        return createWasmLoadFailure(error);
    }
    await beforeRun?.();

    if (
        type === 'getPageGeometry' ||
        type === 'readPageSizes' ||
        type === 'appendAdmission' ||
        type === 'parseAnnotations' ||
        type === 'readCatalog' ||
        type === 'conformance' ||
        type === 'ocrTextVisibility' ||
        type === 'classifyPageImages' ||
        type === 'inspectPdfOptimize' ||
        type === 'sha256SourceFile'
    ) {
        return runFileRead(tool, type as TFileReadType, payload as IBrowserPageOpsWasmRequestMap[TFileReadType]) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'readPageCropStatuses') {
        return runReadPageCropStatuses(tool, payload as IBrowserPageOpsWasmRequestMap['readPageCropStatuses']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'decrypt') {
        return runBrowserDecryptFileWasm(
            tool,
            payload as IBrowserPageOpsWasmRequestMap['decrypt'],
            cachedDocument?.tool === tool,
            evictIfAboveHighWater,
        ) as Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure>;
    }
    if (type === 'repairPageTree') {
        return runRepairPageTree(tool, payload as IBrowserPageOpsWasmRequestMap['repairPageTree']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    if (type === 'renderScanCleanupRaster') {
        return runCachedScanCleanupRaster(tool, payload as IBrowserPageOpsWasmRequestMap['renderScanCleanupRaster']) as Promise<
            IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure
        >;
    }
    return runWasmRequest(tool, type as TByteRequestType, payload as IBrowserPageOpsWasmRequestMap[TByteRequestType]) as
        IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure;
}
