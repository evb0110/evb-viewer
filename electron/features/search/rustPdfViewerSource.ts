import {closeSync, fstatSync, openSync, readSync, statSync, type BigIntStats} from 'node:fs';
import * as v from 'valibot';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
} from '@contracts/browserPageOpsWasm.generated';
import {
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
    type TPdfViewerData,
    type TPdfViewerQuery,
} from '@contracts/pdfViewerData';
import {abortErrorFromSignal} from '@electron/utils/abort';
import type {IAppendExtentChain} from '@node-runtime/pdfAppendExtents';
import {assertPdfViewerDataMatchesQuery, PdfPageOpsNativeError, resolvePdfPageOpsWasmPath} from '@node-runtime/pdfPageOpsHost';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsRequest,
    loadPdfPageOpsWasmModule,
    type IHostIoContext,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import {readExpectedDesktopWasmSha256} from '@node-runtime/verifiedWasmLoader';
import {UnsupportedPdfPageTextError, type IPdfPageTextOptions, type IPdfPageTextSource} from '@pdf-core/pdfPageText';

const DEFAULT_RUST_VIEWER_HIGH_WATER_BYTES = 64 * 1024 * 1024;
const PDF_VIEWER_DATA_MAX_OUTPUT_BYTES = PDF_VIEWER_DATA_MAX_JSON_BYTES + BYTES_HEADER.bytes;
const PDF_PAGE_OPS_STAGED_ARTIFACT_ID = 'pdf-page-ops';
export const PDF_SOURCE_CHANGED_ERROR_MESSAGE = 'PDF source changed during text extraction';

const textEncoder = new TextEncoder();
const utf8FatalDecoder = new TextDecoder('utf-8', {fatal: true});
const requestMagicBytes = textEncoder.encode(REQUEST_MAGIC);

export type TRustPdfViewerCompatibilityReason = 'unsupported-document' | 'unsupported-page-geometry' | 'unsupported-structure';

export class RustPdfViewerCompatibilityError extends Error {
    readonly reason: TRustPdfViewerCompatibilityReason;
    readonly pageNumber?: number;

    constructor(reason: TRustPdfViewerCompatibilityReason, message: string, pageNumber?: number) {
        super(message);
        this.name = 'RustPdfViewerCompatibilityError';
        this.reason = reason;
        if (pageNumber !== undefined) {
            this.pageNumber = pageNumber;
        }
    }
}

export interface IRustPdfPageViewport {
    readonly width: number;
    readonly height: number;
    readonly transform: readonly [number, number, number, number, number, number];
}

export type TRustPdfViewerTextContent = Extract<TPdfViewerData, {kind: 'text'}>['content'];

export interface IRustPdfViewerPage extends IPdfPageTextSource {
    readonly pageNumber: number;
    readonly view: readonly [number, number, number, number];
    readonly rotate: 0 | 90 | 180 | 270;
    readonly userUnit: number;
    readonly hasAnnotations: boolean;
    readonly hasStructure: boolean;
    getViewport(params: {scale: number; rotation?: number}): IRustPdfPageViewport;
    getTextContent(options?: IPdfPageTextOptions): Promise<TRustPdfViewerTextContent>;
    getStructTree(): Promise<unknown>;
    cleanup(): void;
}

export interface IRustPdfViewerTextPage extends IPdfPageTextSource {
    readonly pageNumber: number;
    getTextContent(options?: IPdfPageTextOptions): Promise<TRustPdfViewerTextContent>;
    getStructTree(): Promise<unknown>;
    cleanup(): void;
}

export interface IRustPdfViewerDocument {
    readonly numPages: number;
    readonly hasLabels: boolean;
    readonly hasDestinations: boolean;
    getPage(pageNumber: number): Promise<IRustPdfViewerPage>;
    /** Lightweight text-only page handle that skips `Query::Page` when `page.view` is unused (e.g. `catalog`, `ocr-probe`). */
    getTextPage?(pageNumber: number): Promise<IRustPdfViewerTextPage>;
    cleanup(): Promise<void>;
    destroy(): Promise<void>;
    memoryBytes(): number;
}

export interface IOpenRustPdfViewerDocumentOptions {
    pdfPath: string;
    increment?: Uint8Array | undefined;
    wasmPath?: string | undefined;
    expectedWasmIdentity?: string | undefined;
    expectedWasmSha256?: string | undefined;
    wasmModule?: WebAssembly.Module | undefined;
    highWaterBytes?: number | undefined;
    signal?: AbortSignal | undefined;
}

interface ISourceFileWitness {
    readonly dev: bigint;
    readonly ino: bigint;
    readonly size: bigint;
    readonly mtimeNs: bigint;
    readonly ctimeNs: bigint;
}

function throwIfAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

function normalizeZero(value: number): number {
    return value === 0 ? 0 : value;
}

function resolveQuarterRotation(rotation: number): 0 | 90 | 180 | 270 {
    const normalized = ((rotation % 360) + 360) % 360;
    if (normalized === 0 || normalized === 90 || normalized === 180 || normalized === 270) {
        return normalized;
    }
    throw new Error(`PDF page viewport rotation must be a multiple of 90 degrees (received ${String(rotation)})`);
}

function computeLinearMatrix(quarterRotation: 0 | 90 | 180 | 270, totalScale: number): readonly [number, number, number, number] {
    switch (quarterRotation) {
        case 0:
            return [totalScale, 0, 0, -totalScale];
        case 90:
            return [0, totalScale, totalScale, 0];
        case 180:
            return [-totalScale, 0, 0, totalScale];
        case 270:
            return [0, -totalScale, -totalScale, 0];
    }
}

export function computeRustPdfPageViewport(
    view: readonly [number, number, number, number],
    rotation: 0 | 90 | 180 | 270,
    userUnit: number,
    scale: number,
): IRustPdfPageViewport {
    const [x0, y0, x1, y1] = view;
    const quarterRotation = resolveQuarterRotation(rotation);
    const totalScale = scale * userUnit;
    const pageWidth = x1 - x0;
    const pageHeight = y1 - y0;
    const swapsAxes = quarterRotation === 90 || quarterRotation === 270;
    const width = normalizeZero((swapsAxes ? pageHeight : pageWidth) * totalScale);
    const height = normalizeZero((swapsAxes ? pageWidth : pageHeight) * totalScale);
    const [a, b, c, d] = computeLinearMatrix(quarterRotation, totalScale);
    const corner0X = a * x0 + c * y0;
    const corner0Y = b * x0 + d * y0;
    const corner1X = a * x1 + c * y1;
    const corner1Y = b * x1 + d * y1;
    const e = normalizeZero(-Math.min(corner0X, corner1X));
    const f = normalizeZero(-Math.min(corner0Y, corner1Y));
    return {
        width,
        height,
        transform: [normalizeZero(a), normalizeZero(b), normalizeZero(c), normalizeZero(d), e, f],
    };
}

function witnessFromStat(st: BigIntStats): ISourceFileWitness {
    return {
        dev: st.dev,
        ino: st.ino,
        size: st.size,
        mtimeNs: st.mtimeNs,
        ctimeNs: st.ctimeNs,
    };
}

function sameSourceWitness(left: ISourceFileWitness, right: ISourceFileWitness): boolean {
    return (
        left.dev === right.dev &&
        left.ino === right.ino &&
        left.size === right.size &&
        left.mtimeNs === right.mtimeNs &&
        left.ctimeNs === right.ctimeNs
    );
}

function assertSourcePathWitness(pdfPath: string, expected: ISourceFileWitness): void {
    let current: BigIntStats;
    try {
        current = statSync(pdfPath, {bigint: true});
    } catch {
        throw new Error(PDF_SOURCE_CHANGED_ERROR_MESSAGE);
    }
    if (!current.isFile() || !sameSourceWitness(witnessFromStat(current), expected)) {
        throw new Error(PDF_SOURCE_CHANGED_ERROR_MESSAGE);
    }
}

function encodeViewerDataFileRequest(query: TPdfViewerQuery): Uint8Array {
    const tail = textEncoder.encode(JSON.stringify(query));
    const totalBytes = FILE_REQUEST_HEADER.bytes + tail.byteLength;
    const buffer = new Uint8Array(totalBytes);
    const view = new DataView(buffer.buffer);
    buffer.set(requestMagicBytes, FILE_REQUEST_HEADER.magic);
    view.setUint32(FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES, true);
    view.setUint32(FILE_REQUEST_HEADER.operation, OPERATION_CODES.readViewerData, true);
    view.setUint32(FILE_REQUEST_HEADER.sourceCount, 1, true);
    view.setUint32(FILE_REQUEST_HEADER.afterPage, 0, true);
    view.setUint32(FILE_REQUEST_HEADER.pageCount, 0, true);
    if (tail.byteLength > 0) {
        buffer.set(tail, FILE_REQUEST_HEADER.bytes);
    }
    return buffer;
}

function decodeViewerDataResponse(rawResponse: Uint8Array, query: TPdfViewerQuery): TPdfViewerData {
    if (rawResponse.byteLength < BYTES_HEADER.bytes) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned a truncated read-viewer-data response');
    }
    if (rawResponse.byteLength > PDF_VIEWER_DATA_MAX_OUTPUT_BYTES) {
        throw new PdfPageOpsNativeError(
            'too-large',
            `evb-pdf-page-ops read-viewer-data response exceeded ${PDF_VIEWER_DATA_MAX_OUTPUT_BYTES} bytes`,
        );
    }
    const headerView = new DataView(rawResponse.buffer, rawResponse.byteOffset, rawResponse.byteLength);
    const kind = headerView.getUint32(BYTES_HEADER.kind, true);
    const dataLength = headerView.getUint32(BYTES_HEADER.dataLength, true);
    if (kind !== RESPONSE_JSON || BYTES_HEADER.bytes + dataLength !== rawResponse.byteLength) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an unexpected read-viewer-data response kind');
    }
    if (dataLength > PDF_VIEWER_DATA_MAX_JSON_BYTES) {
        throw new PdfPageOpsNativeError(
            'too-large',
            `evb-pdf-page-ops read-viewer-data response exceeded ${PDF_VIEWER_DATA_MAX_JSON_BYTES} bytes`,
        );
    }
    const jsonBytes = rawResponse.subarray(BYTES_HEADER.bytes, BYTES_HEADER.bytes + dataLength);
    let parsedJson: unknown;
    try {
        parsedJson = JSON.parse(utf8FatalDecoder.decode(jsonBytes)) as unknown;
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `evb-pdf-page-ops returned invalid read-viewer-data JSON: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    const validated = v.safeParse(PDF_VIEWER_DATA_SCHEMA, parsedJson, {abortEarly: true});
    if (!validated.success) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an invalid read-viewer-data report');
    }
    return assertPdfViewerDataMatchesQuery(query, validated.output);
}

interface IZeroCopyAppendedSource {
    readonly fd: number;
    readonly witness: ISourceFileWitness;
    readonly dev: bigint;
    readonly ino: bigint;
    readonly chain: IAppendExtentChain;
    assertUnchanged(): void;
    close(): void;
}

/**
 * Exposes `pdfPath` followed by `increment` as one range-readable logical file
 * through `IAppendExtentChain` without copying `pdfPath` into memory or disk.
 */
function openZeroCopyAppendedSource(pdfPath: string, increment: Uint8Array): IZeroCopyAppendedSource {
    let fd: number;
    try {
        fd = openSync(pdfPath, 'r');
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'io',
            `Failed to open PDF source "${pdfPath}": ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    let st: BigIntStats;
    try {
        st = fstatSync(fd, {bigint: true});
        if (!st.isFile()) {
            throw new PdfPageOpsNativeError('invalid-request', `PDF source is not a regular file: ${pdfPath}`);
        }
    } catch (error) {
        try {
            closeSync(fd);
        } catch {
            // Best-effort close on failed stat.
        }
        throw error;
    }
    const fileSize = Number(st.size);
    const totalLength = fileSize + increment.byteLength;
    if (!Number.isSafeInteger(fileSize) || !Number.isSafeInteger(totalLength)) {
        closeSync(fd);
        throw new PdfPageOpsNativeError('too-large', `Appended PDF source length exceeds safe integer bounds: ${pdfPath}`);
    }
    const witness = witnessFromStat(st);
    let closed = false;

    const assertUnchanged = () => {
        if (closed) {
            throw new PdfPageOpsNativeError('io', 'Appended PDF source is closed');
        }
        assertSourcePathWitness(pdfPath, witness);
        const fdStat = fstatSync(fd, {bigint: true});
        if (!fdStat.isFile() || !sameSourceWitness(witnessFromStat(fdStat), witness)) {
            throw new Error(PDF_SOURCE_CHANGED_ERROR_MESSAGE);
        }
    };

    const close = () => {
        if (closed) {
            return;
        }
        closed = true;
        try {
            closeSync(fd);
        } catch {
            // Best-effort close.
        }
    };

    const chain: IAppendExtentChain = {
        length: totalLength,
        segmentCount: increment.byteLength > 0 ? 2 : 1,
        basePath: pdfPath,
        baseFd: fd,
        counters: null,
        read(target, offset, wanted, position) {
            if (closed) {
                throw new PdfPageOpsNativeError('io', 'Appended PDF source is closed');
            }
            if (
                !Number.isSafeInteger(position) ||
                position < 0 ||
                !Number.isSafeInteger(wanted) ||
                wanted < 0 ||
                !Number.isSafeInteger(position + wanted)
            ) {
                throw new PdfPageOpsNativeError('io', 'Invalid appended PDF range request');
            }
            const end = Math.min(totalLength, position + wanted);
            if (end <= position) {
                return 0;
            }
            let written = 0;
            if (position < fileSize) {
                const fileBytes = Math.min(fileSize, end) - position;
                let fileDone = 0;
                while (fileDone < fileBytes) {
                    const bytesRead = readSync(fd, target, offset + fileDone, fileBytes - fileDone, position + fileDone);
                    if (bytesRead <= 0) {
                        throw new PdfPageOpsNativeError('io', 'Appended PDF base file ended before its witnessed length');
                    }
                    fileDone += bytesRead;
                }
                written = fileDone;
            }
            if (end > fileSize) {
                const incStart = Math.max(0, position - fileSize);
                const incEnd = end - fileSize;
                target.set(increment.subarray(incStart, incEnd), offset + written);
                written += incEnd - incStart;
            }
            return written;
        },
        assertUnchanged,
        close,
    };

    return {
        fd,
        witness,
        dev: st.dev,
        ino: st.ino,
        chain,
        assertUnchanged,
        close,
    };
}

function normalizeTextQueryOptions(options: IPdfPageTextOptions | undefined) {
    return {
        ...(options?.omitUnmappedText === undefined ? {} : {omitUnmappedText: options.omitUnmappedText}),
        ...(options?.includeMarkedContent === undefined ? {} : {includeMarkedContent: options.includeMarkedContent}),
        ...(options?.disableNormalization === undefined ? {} : {disableNormalization: options.disableNormalization}),
        ...(options?.textBox === undefined ? {} : {textBox: options.textBox}),
        ...(options?.applyActualText === undefined ? {} : {applyActualText: options.applyActualText}),
        ...(options?.includeAnnotationText === undefined ? {} : {includeAnnotationText: options.includeAnnotationText}),
    };
}

export function resolveRustPageOpsWasmPath(explicitPath?: string): string {
    const resolved = explicitPath ?? resolvePdfPageOpsWasmPath();
    if (!resolved) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops.wasm was not found');
    }
    return resolved;
}

export async function loadVerifiedRustPageOpsWasmModule(
    options: {
        wasmPath?: string | undefined;
        expectedIdentity?: string | undefined;
        expectedSha256?: string | undefined;
        wasmModule?: WebAssembly.Module | undefined;
    } = {},
): Promise<WebAssembly.Module> {
    if (options.wasmModule !== undefined) {
        return options.wasmModule;
    }
    const filePath = resolveRustPageOpsWasmPath(options.wasmPath);
    const expectedSha256 = readExpectedDesktopWasmSha256('page-ops', {
        explicit: options.expectedSha256,
        stagedArtifactId: PDF_PAGE_OPS_STAGED_ARTIFACT_ID,
    });
    return loadPdfPageOpsWasmModule(filePath, options.expectedIdentity, expectedSha256);
}

function runAppendedReadViewerData(
    runner: IPdfPageOpsWasmRunner,
    appended: IZeroCopyAppendedSource,
    pdfPath: string,
    query: TPdfViewerQuery,
): TPdfViewerData {
    const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, query, {abortEarly: true});
    if (!parsedQuery.success) {
        throw new PdfPageOpsNativeError('invalid-request', 'Invalid read-viewer-data query');
    }
    appended.assertUnchanged();
    const io: IHostIoContext = {
        sources: [
            {
                fd: appended.fd,
                chain: appended.chain,
                len: appended.chain.length,
                dev: appended.dev,
                ino: appended.ino,
                path: pdfPath,
            },
        ],
        extraOpenOrder: [],
        sink: null,
        memory: null,
    };
    try {
        const rawResponse = runner.runFileRequest(encodeViewerDataFileRequest(parsedQuery.output), io, {
            maxOutputBytes: PDF_VIEWER_DATA_MAX_OUTPUT_BYTES,
        });
        appended.assertUnchanged();
        return decodeViewerDataResponse(rawResponse, parsedQuery.output);
    } finally {
        runner.maybeRecycle();
    }
}

/**
 * Opens one range-backed PDF document directly inside the current Node worker
 * through verified `evb-pdf-page-ops.wasm` op54 (`readViewerData`) queries.
 */
export async function openRustPdfViewerDocument(options: IOpenRustPdfViewerDocumentOptions): Promise<IRustPdfViewerDocument> {
    throwIfAborted(options.signal);
    const wasmModule = await loadVerifiedRustPageOpsWasmModule({
        wasmPath: options.wasmPath,
        expectedIdentity: options.expectedWasmIdentity,
        expectedSha256: options.expectedWasmSha256,
        wasmModule: options.wasmModule,
    });
    throwIfAborted(options.signal);

    const runner = createPdfPageOpsWasmRunner(wasmModule, {
        highWaterBytes: options.highWaterBytes ?? DEFAULT_RUST_VIEWER_HIGH_WATER_BYTES,
    });
    const increment = options.increment;
    const hasIncrement = increment !== undefined && increment.byteLength > 0;
    let appended: IZeroCopyAppendedSource | null = null;
    let plainWitness: ISourceFileWitness | null = null;
    let destroyed = false;

    const closeResources = () => {
        if (destroyed) {
            return;
        }
        destroyed = true;
        runner.dispose();
        appended?.close();
        appended = null;
    };

    try {
        if (hasIncrement) {
            appended = openZeroCopyAppendedSource(options.pdfPath, increment);
        } else {
            try {
                const st = statSync(options.pdfPath, {bigint: true});
                if (st.isFile()) {
                    plainWitness = witnessFromStat(st);
                }
            } catch {
                // Let `executeDesktopPageOpsRequest` surface the canonical open/stat error.
            }
        }

        const runQuery = (query: TPdfViewerQuery): TPdfViewerData => {
            throwIfAborted(options.signal);
            if (destroyed) {
                throw new Error('Rust PDF viewer document is already destroyed');
            }
            if (appended !== null) {
                return runAppendedReadViewerData(runner, appended, options.pdfPath, query);
            }
            if (plainWitness !== null) {
                assertSourcePathWitness(options.pdfPath, plainWitness);
            }
            const result = executeDesktopPageOpsRequest(
                runner,
                {
                    kind: 'readViewerData',
                    inputPath: options.pdfPath,
                    query,
                },
                {maxResponseBytes: PDF_VIEWER_DATA_MAX_JSON_BYTES},
            );
            if (plainWitness !== null) {
                assertSourcePathWitness(options.pdfPath, plainWitness);
            }
            return result;
        };

        const docResult = runQuery({kind: 'document'});
        if (docResult.kind !== 'document') {
            throw new RustPdfViewerCompatibilityError(
                'unsupported-document',
                'Rust viewer document query returned unsupported for this PDF',
            );
        }

        const numPages = docResult.pageCount;

        return {
            numPages,
            hasLabels: docResult.hasLabels,
            hasDestinations: docResult.hasDestinations,
            async getPage(pageNumber: number): Promise<IRustPdfViewerPage> {
                throwIfAborted(options.signal);
                if (!Number.isInteger(pageNumber) || pageNumber < 1 || pageNumber > numPages) {
                    throw new RangeError(`Requested page ${pageNumber} is outside document page count ${numPages}`);
                }
                const pageResult = runQuery({kind: 'page', pageNumber});
                if (pageResult.kind !== 'page') {
                    throw new RustPdfViewerCompatibilityError(
                        'unsupported-page-geometry',
                        `Rust viewer page geometry query returned unsupported for page ${pageNumber}`,
                        pageNumber,
                    );
                }
                const {view, rotation, userUnit, hasAnnotations, hasStructure} = pageResult;
                return {
                    pageNumber,
                    view,
                    rotate: rotation,
                    userUnit,
                    hasAnnotations,
                    hasStructure,
                    getViewport({scale, rotation: overrideRotation}) {
                        const effectiveRotation = overrideRotation === undefined ? rotation : resolveQuarterRotation(overrideRotation);
                        return computeRustPdfPageViewport(view, effectiveRotation, userUnit, scale);
                    },
                    async getTextContent(textOptions?: IPdfPageTextOptions): Promise<TRustPdfViewerTextContent> {
                        throwIfAborted(options.signal);
                        const normalizedOptions = normalizeTextQueryOptions(textOptions);
                        const textResult = runQuery({
                            kind: 'text',
                            pageNumber,
                            options: normalizedOptions,
                        });
                        if (textResult.kind === 'unsupported') {
                            throw new UnsupportedPdfPageTextError(pageNumber);
                        }
                        if (textResult.kind !== 'text') {
                            throw new Error('Unexpected PDF text response');
                        }
                        return textResult.content;
                    },
                    async getStructTree(): Promise<unknown> {
                        throwIfAborted(options.signal);
                        if (!hasStructure) {
                            return null;
                        }
                        const structResult = runQuery({kind: 'structure', pageNumber});
                        if (structResult.kind !== 'structure') {
                            throw new RustPdfViewerCompatibilityError(
                                'unsupported-structure',
                                `Rust viewer structure query returned unsupported for page ${pageNumber}`,
                                pageNumber,
                            );
                        }
                        return structResult.tree;
                    },
                    cleanup() {
                        if (!destroyed) {
                            runner.maybeRecycle();
                        }
                    },
                };
            },
            async getTextPage(pageNumber: number): Promise<IRustPdfViewerTextPage> {
                throwIfAborted(options.signal);
                if (!Number.isInteger(pageNumber) || pageNumber < 1 || pageNumber > numPages) {
                    throw new RangeError(`Requested page ${pageNumber} is outside document page count ${numPages}`);
                }
                return {
                    pageNumber,
                    async getTextContent(textOptions?: IPdfPageTextOptions): Promise<TRustPdfViewerTextContent> {
                        throwIfAborted(options.signal);
                        const normalizedOptions = normalizeTextQueryOptions(textOptions);
                        const textResult = runQuery({
                            kind: 'text',
                            pageNumber,
                            options: normalizedOptions,
                        });
                        if (textResult.kind === 'unsupported') {
                            throw new UnsupportedPdfPageTextError(pageNumber);
                        }
                        if (textResult.kind !== 'text') {
                            throw new Error('Unexpected PDF text response');
                        }
                        return textResult.content;
                    },
                    async getStructTree(): Promise<unknown> {
                        throwIfAborted(options.signal);
                        const structResult = runQuery({kind: 'structure', pageNumber});
                        return structResult.kind === 'structure' ? structResult.tree : null;
                    },
                    cleanup() {
                        if (!destroyed) {
                            runner.maybeRecycle();
                        }
                    },
                };
            },
            async cleanup() {
                if (!destroyed) {
                    runner.dispose();
                }
            },
            async destroy() {
                closeResources();
            },
            memoryBytes() {
                return destroyed ? 0 : runner.memoryBytes();
            },
        };
    } catch (error) {
        closeResources();
        throw error;
    }
}
