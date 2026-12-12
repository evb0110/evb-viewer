import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';

import {createReadStream} from 'fs';
import {randomUUID} from 'crypto';
import {rm} from 'fs/promises';
import {join} from 'path';
import {isRecord} from '@contracts/runtimeGuards';
import {getErrorMessage} from '@contracts/getErrorMessage';
import type {
    IPdfPageSize,
    IPdfPageSizeChunk,
    IReadPdfPageSizesOptions,
    TPdfPageSizeDominantImageAnalysis,
} from '@evb/scan-cleanup/core/types';
import {
    decodePdfPageSizeFinite as decodeFinite,
    decodePdfPageSizeRecord as decodePageSizeRecord,
    invalidPdfPageNumbering as invalidPageNumbering,
    PDF_PAGE_SIZE_STORE_MAX_READ_PAGES,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';

export {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/createArrayBackedPdfPageSizeStore';
export {
    PDF_PAGE_SIZE_STORE_MAX_READ_PAGES,
    toCropBoxPageSize,
    toMediaBoxPageSize,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';

export type {
    IPdfPageSize,
    IPdfPageSizeChunk,
    IReadPdfPageSizesOptions,
    IScanCleanupPageRasterSource,
    TPdfPageSizeDominantImageAnalysis,
} from '@evb/scan-cleanup/core/types';

const PAGE_SIZES_TIMEOUT_MS = 60 * 1000;
export const PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES = 4 * 1024 * 1024;
const PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES = PDF_PAGE_SIZE_SIDECAR_MAX_CHUNK_BYTES;
export const PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES = 512 * 1024;
const PDF_PAGE_SIZE_SIDECAR_MIN_CHUNK_BYTES = 64;
export const PDF_PAGE_SIZE_SIDECAR_FORMAT = 'evb-pdf-page-sizes';
export const PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION = 1;
const MAX_U64 = 0xffffffffffffffffn;

export interface IPdfPageSizeSidecarHeader {
    format: typeof PDF_PAGE_SIZE_SIDECAR_FORMAT;
    schemaVersion: typeof PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION;
    /** The root `/Pages /Count` declaration, normalized for old sidecars. */
    declaredPageCount: number;
    /** The reachable leaf count validated before the sidecar was published. */
    reachablePageCount: number;
    pageCount: number;
    chunkBytes: number;
    /** Header capability, with `unknown` for pre-status sidecars. */
    dominantImageAnalysis: TPdfPageSizeDominantImageAnalysis;
}

/**
 * Bounded page geometry access for document-scale callers. Implementations
 * keep only their current chunk and may reopen the source when a scalar read
 * moves backwards. Callers own the returned range array and should keep it to
 * the window they are processing. `pageCount` becomes available after the
 * first chunk has been read.
 */
export interface IPdfPageSizeStore {
    readonly pageCount: number | null;
    /** Header capability, when the source provides it. */
    readonly dominantImageAnalysis?: TPdfPageSizeDominantImageAnalysis | undefined;
    /** Create an independent cursor over the same bounded source, when supported. */
    readonly fork?: () => IPdfPageSizeStore;
    getPage(pageNumber: number): Promise<IPdfPageSize>;
    readRange(firstPageNumber: number, lastPageNumberExclusive: number): Promise<IPdfPageSize[]>;
    forEachChunk(onChunk: (chunk: IPdfPageSizeChunk) => Promise<void> | void): Promise<void>;
    close(): Promise<void>;
}

function checkedU64Add(left: bigint, right: number, label: string) {
    const next = left + BigInt(right);
    if (next > MAX_U64) {
        throw new RangeError(`${label} exceeds the checked u64 range`);
    }
    return next;
}

function safeU64Number(value: bigint, label: string) {
    if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
        throw new RangeError(`${label} exceeds the JavaScript safe integer range`);
    }
    return Number(value);
}

function decodeDominantImageAnalysis(value: unknown): TPdfPageSizeDominantImageAnalysis {
    if (value === undefined) {
        return 'unknown';
    }
    if (value === 'performed' || value === 'unavailable' || value === 'skipped' || value === 'unknown') {
        return value;
    }
    throw new Error('evb-pdf-page-ops returned an invalid dominant-image analysis status');
}

function decodeOptionalSidecarPageCount(value: unknown, fallback: number, fieldName: 'declaredPageCount' | 'reachablePageCount') {
    if (value === undefined) {
        return fallback;
    }
    const pageCount = decodeFinite(value);
    if (pageCount === null || !Number.isSafeInteger(pageCount) || pageCount < 1) {
        throw new Error(`evb-pdf-page-ops returned an invalid ${fieldName}`);
    }
    return pageCount;
}

export function parsePdfPageSizeSidecarHeader(payload: unknown): IPdfPageSizeSidecarHeader {
    if (
        !isRecord(payload) ||
        payload.format !== PDF_PAGE_SIZE_SIDECAR_FORMAT ||
        payload.schemaVersion !== PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION
    ) {
        throw new Error('evb-pdf-page-ops returned an unsupported page-size sidecar header');
    }
    const pageCount = decodeFinite(payload.pageCount);
    const chunkBytes = decodeFinite(payload.chunkBytes);
    const dominantImageAnalysis = decodeDominantImageAnalysis(payload.dominantImageAnalysis);
    if (
        pageCount === null ||
        !Number.isSafeInteger(pageCount) ||
        pageCount < 1 ||
        chunkBytes === null ||
        !Number.isSafeInteger(chunkBytes) ||
        chunkBytes < PDF_PAGE_SIZE_SIDECAR_MIN_CHUNK_BYTES ||
        chunkBytes > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES
    ) {
        throw new Error('evb-pdf-page-ops returned invalid page-size sidecar bounds');
    }
    const declaredPageCount = decodeOptionalSidecarPageCount(payload.declaredPageCount, pageCount, 'declaredPageCount');
    const reachablePageCount = decodeOptionalSidecarPageCount(payload.reachablePageCount, pageCount, 'reachablePageCount');
    if (declaredPageCount !== pageCount || reachablePageCount !== pageCount) {
        throw invalidPageNumbering(
            `page-size sidecar declared ${String(declaredPageCount)} pages and reached ${String(reachablePageCount)} pages, but its pageCount is ${String(pageCount)}`,
        );
    }
    return {
        format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
        schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
        pageCount,
        declaredPageCount,
        reachablePageCount,
        chunkBytes,
        dominantImageAnalysis,
    };
}

function parseJsonLine(line: Buffer, label: string) {
    const withoutNewline = line[line.length - 1] === 0x0a ? line.subarray(0, line.length - 1) : line;
    const withoutCarriageReturn =
        withoutNewline[withoutNewline.length - 1] === 0x0d ? withoutNewline.subarray(0, withoutNewline.length - 1) : withoutNewline;
    try {
        return JSON.parse(withoutCarriageReturn.toString('utf8')) as unknown;
    } catch (error) {
        throw new Error(`evb-pdf-page-ops returned invalid ${label} JSON: ${getErrorMessage(error)}`, {cause: error});
    }
}

function parsePdfPageSizeSidecarChunk(
    payload: unknown,
    header: IPdfPageSizeSidecarHeader,
    expectedChunkIndex: number,
    expectedPageNumber: number,
    offset: bigint,
    byteLength: number,
): IPdfPageSizeChunk {
    if (!isRecord(payload) || !Array.isArray(payload.pages)) {
        throw new Error('evb-pdf-page-ops returned an invalid page-size sidecar chunk');
    }
    const chunkIndex = decodeFinite(payload.chunkIndex);
    const firstPageNumber = decodeFinite(payload.firstPageNumber);
    if (
        chunkIndex === null ||
        !Number.isSafeInteger(chunkIndex) ||
        chunkIndex !== expectedChunkIndex ||
        firstPageNumber === null ||
        !Number.isSafeInteger(firstPageNumber) ||
        firstPageNumber !== expectedPageNumber ||
        payload.pages.length === 0 ||
        byteLength > header.chunkBytes
    ) {
        throw invalidPageNumbering(`invalid page-size sidecar chunk ${String(expectedChunkIndex)}`);
    }

    const pages: IPdfPageSize[] = [];
    for (const [index, page] of payload.pages.entries()) {
        const pageSize = decodePageSizeRecord(page, header.pageCount, `sidecar chunk ${String(chunkIndex)} record ${String(index + 1)}`);
        const expectedPage = expectedPageNumber + index;
        if (pageSize.pageNumber !== expectedPage) {
            throw invalidPageNumbering(
                `sidecar chunk ${String(chunkIndex)} expected page ${String(expectedPage)}, received page ${String(pageSize.pageNumber)}`,
            );
        }
        pages.push(pageSize);
    }

    return {
        pageCount: header.pageCount,
        declaredPageCount: header.declaredPageCount,
        reachablePageCount: header.reachablePageCount,
        chunkIndex,
        firstPageNumber,
        offset: safeU64Number(offset, 'page-size sidecar offset'),
        byteLength,
        dominantImageAnalysis: header.dominantImageAnalysis,
        pages,
    };
}

/**
 * Read the JSONL sidecar one bounded line/chunk at a time. The generator owns
 * the stream, and closing it on `return()` makes a cancelled OCR or scan job
 * stop reading the sidecar without waiting for the whole document.
 */
export async function* readPdfPageSizeSidecarChunks(sidecarPath: string, signal?: AbortSignal): AsyncGenerator<IPdfPageSizeChunk> {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
    }
    const stream = createReadStream(sidecarPath, {highWaterMark: PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES});
    const onAbort = () => {
        stream.destroy(signal?.reason instanceof Error ? signal.reason : new Error('Page-size read aborted'));
    };
    signal?.addEventListener('abort', onAbort, {once: true});
    let pending: Buffer = Buffer.alloc(0);
    let offset = 0n;
    let header: IPdfPageSizeSidecarHeader | null = null;
    let expectedChunkIndex = 0;
    let expectedPageNumber = 1;
    let sawHeader = false;
    try {
        for await (const rawChunk of stream) {
            if (signal?.aborted) {
                throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
            }
            const chunk = Buffer.from(rawChunk as Uint8Array);
            if (chunk.length > PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES) {
                throw new RangeError('Page-size sidecar read window exceeded its bound');
            }
            pending = pending.length === 0 ? chunk : Buffer.concat([pending, chunk]);
            let newlineIndex = pending.indexOf(0x0a);
            while (newlineIndex >= 0) {
                if (signal?.aborted) {
                    throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
                }
                const line = pending.subarray(0, newlineIndex + 1);
                pending = pending.subarray(newlineIndex + 1);
                if (line.length > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES) {
                    throw new RangeError('Page-size sidecar line exceeds the 4 MiB bound');
                }
                const lineOffset = offset;
                offset = checkedU64Add(offset, line.length, 'page-size sidecar offset');
                const payload = parseJsonLine(line, sawHeader ? 'page-size sidecar chunk' : 'page-size sidecar header');
                if (!sawHeader) {
                    header = parsePdfPageSizeSidecarHeader(payload);
                    sawHeader = true;
                } else {
                    const currentHeader = header;
                    if (currentHeader === null) {
                        throw new Error('evb-pdf-page-ops page-size sidecar header is missing');
                    }
                    const pageChunk = parsePdfPageSizeSidecarChunk(
                        payload,
                        currentHeader,
                        expectedChunkIndex,
                        expectedPageNumber,
                        lineOffset,
                        line.length,
                    );
                    expectedChunkIndex += 1;
                    expectedPageNumber += pageChunk.pages.length;
                    yield pageChunk;
                }
                newlineIndex = pending.indexOf(0x0a);
            }
            if (newlineIndex < 0 && pending.length > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES) {
                throw new RangeError('Page-size sidecar line exceeds the 4 MiB bound');
            }
        }
        if (pending.length !== 0) {
            throw new Error('evb-pdf-page-ops page-size sidecar ended with an unterminated line');
        }
        if (header === null || !sawHeader) {
            throw new Error('evb-pdf-page-ops page-size sidecar returned no header');
        }
        if (expectedPageNumber - 1 !== header.pageCount) {
            throw invalidPageNumbering(
                `page-size sidecar declared ${String(header.pageCount)} pages but returned ${String(expectedPageNumber - 1)}`,
            );
        }
    } finally {
        signal?.removeEventListener('abort', onAbort);
        stream.destroy();
    }
}

/**
 * Stream page geometry from the native page-ops sidecar. Only the current
 * bounded chunk is held in memory, so callers that need selected pages can
 * discard the rest without building a document-sized array.
 */
export async function* readPdfPageSizeChunks(pdfPath: string, options: IReadPdfPageSizesOptions): AsyncGenerator<IPdfPageSizeChunk> {
    const outputPath = join(options.tempDir, `page-sizes-${String(process.pid)}-${randomUUID()}.jsonl`);
    let failure: unknown;
    try {
        await options.runPageOps(
            options.pdfPageOpsBinary,
            {kind: 'pageSizes', inputPath: pdfPath, outputPath, ...(options.nativeMetadataOnly ? {metadataOnly: true} : {})},
            {
                timeoutMs: PAGE_SIZES_TIMEOUT_MS,
                commandLabel: 'evb-pdf-page-ops(page-sizes)',
                ...(options.signal ? {signal: options.signal} : {}),
                ...(options.cancelGroup ? {cancelGroup: options.cancelGroup} : {}),
            },
        );
        if (options.signal?.aborted) {
            throw options.signal.reason instanceof Error ? options.signal.reason : new Error('Page-size read aborted');
        }
        yield* readPdfPageSizeSidecarChunks(outputPath, options.signal);
    } catch (error) {
        failure = error;
        throw error;
    } finally {
        if (getUnprovenNativeTerminationDetail(failure) === undefined) {
            await rm(outputPath, {force: true}).catch(() => undefined);
        }
    }
}

interface IPdfPageSizeSidecarChunkIndexEntry {
    chunkIndex: number;
    firstPageNumber: number;
    pageCountInChunk: number;
    byteOffset: number;
    byteLength: number;
}

interface IPreparedPdfPageSizeSidecar {
    outputPath: string;
    header: IPdfPageSizeSidecarHeader;
    firstChunkByteOffset: number;
}

async function readPdfPageSizeSidecarHeader(
    sidecarPath: string,
    signal?: AbortSignal,
): Promise<{header: IPdfPageSizeSidecarHeader; firstChunkByteOffset: number}> {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
    }
    const stream = createReadStream(sidecarPath, {highWaterMark: PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES});
    const onAbort = () => {
        stream.destroy(signal?.reason instanceof Error ? signal.reason : new Error('Page-size read aborted'));
    };
    signal?.addEventListener('abort', onAbort, {once: true});
    let pending: Buffer = Buffer.alloc(0);
    try {
        for await (const rawChunk of stream) {
            if (signal?.aborted) {
                throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
            }
            const chunk = Buffer.from(rawChunk as Uint8Array);
            if (chunk.length > PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES) {
                throw new RangeError('Page-size sidecar read window exceeded its bound');
            }
            pending = pending.length === 0 ? chunk : Buffer.concat([pending, chunk]);
            const newlineIndex = pending.indexOf(0x0a);
            if (newlineIndex >= 0) {
                const line = pending.subarray(0, newlineIndex + 1);
                if (line.length > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES) {
                    throw new RangeError('Page-size sidecar line exceeds the 4 MiB bound');
                }
                const payload = parseJsonLine(line, 'page-size sidecar header');
                return {
                    header: parsePdfPageSizeSidecarHeader(payload),
                    firstChunkByteOffset: line.length,
                };
            }
            if (pending.length > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES) {
                throw new RangeError('Page-size sidecar line exceeds the 4 MiB bound');
            }
        }
        if (pending.length !== 0) {
            throw new Error('evb-pdf-page-ops page-size sidecar ended with an unterminated line');
        }
        throw new Error('evb-pdf-page-ops page-size sidecar returned no header');
    } finally {
        signal?.removeEventListener('abort', onAbort);
        stream.destroy();
    }
}

async function* readPdfPageSizeSidecarChunksFromOffset(
    sidecarPath: string,
    header: IPdfPageSizeSidecarHeader,
    startByteOffset: number,
    initialChunkIndex: number,
    initialPageNumber: number,
    signal?: AbortSignal,
): AsyncGenerator<IPdfPageSizeChunk> {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
    }
    const stream = createReadStream(sidecarPath, {
        start: startByteOffset,
        highWaterMark: PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES,
    });
    const onAbort = () => {
        stream.destroy(signal?.reason instanceof Error ? signal.reason : new Error('Page-size read aborted'));
    };
    signal?.addEventListener('abort', onAbort, {once: true});
    let pending: Buffer = Buffer.alloc(0);
    let offset = BigInt(startByteOffset);
    let expectedChunkIndex = initialChunkIndex;
    let expectedPageNumber = initialPageNumber;
    try {
        for await (const rawChunk of stream) {
            if (signal?.aborted) {
                throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
            }
            const chunk = Buffer.from(rawChunk as Uint8Array);
            if (chunk.length > PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES) {
                throw new RangeError('Page-size sidecar read window exceeded its bound');
            }
            pending = pending.length === 0 ? chunk : Buffer.concat([pending, chunk]);
            let newlineIndex = pending.indexOf(0x0a);
            while (newlineIndex >= 0) {
                if (signal?.aborted) {
                    throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
                }
                const line = pending.subarray(0, newlineIndex + 1);
                pending = pending.subarray(newlineIndex + 1);
                if (line.length > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES) {
                    throw new RangeError('Page-size sidecar line exceeds the 4 MiB bound');
                }
                const lineOffset = offset;
                offset = checkedU64Add(offset, line.length, 'page-size sidecar offset');
                const payload = parseJsonLine(line, 'page-size sidecar chunk');
                const pageChunk = parsePdfPageSizeSidecarChunk(
                    payload,
                    header,
                    expectedChunkIndex,
                    expectedPageNumber,
                    lineOffset,
                    line.length,
                );
                expectedChunkIndex += 1;
                expectedPageNumber += pageChunk.pages.length;
                yield pageChunk;
                newlineIndex = pending.indexOf(0x0a);
            }
            if (newlineIndex < 0 && pending.length > PDF_PAGE_SIZE_SIDECAR_MAX_LINE_BYTES) {
                throw new RangeError('Page-size sidecar line exceeds the 4 MiB bound');
            }
        }
        if (pending.length !== 0) {
            throw new Error('evb-pdf-page-ops page-size sidecar ended with an unterminated line');
        }
        if (expectedPageNumber - 1 !== header.pageCount) {
            throw invalidPageNumbering(
                `page-size sidecar declared ${String(header.pageCount)} pages but returned ${String(expectedPageNumber - 1)}`,
            );
        }
    } finally {
        signal?.removeEventListener('abort', onAbort);
        stream.destroy();
    }
}

/**
 * Owns a single lazily generated JSONL page-size sidecar shared across a
 * `PdfPageSizeStore` and any `fork()` handles. Records each visited chunk's
 * byte offset so subsequent `readRange()` / `getPage()` calls seek in O(1)
 * without re-running WASM or re-reading earlier pages.
 */
class RetainedPdfPageSizeSidecar {
    private refCount = 1;
    private prepared: IPreparedPdfPageSizeSidecar | null = null;
    private preparePromise: Promise<IPreparedPdfPageSizeSidecar> | null = null;
    private pendingOutputPath: string | null = null;
    private quarantined = false;
    private readonly chunkIndex: IPdfPageSizeSidecarChunkIndexEntry[] = [];

    public constructor(
        private readonly pdfPath: string,
        private readonly options: IReadPdfPageSizesOptions,
    ) {}

    public retain() {
        if (this.refCount <= 0) {
            throw new Error('Page-size store is closed');
        }
        this.refCount += 1;
    }

    public async release() {
        if (this.refCount <= 0) {
            return;
        }
        this.refCount -= 1;
        if (this.refCount > 0) {
            return;
        }
        if (this.preparePromise !== null) {
            await this.preparePromise.catch(() => undefined);
        }
        const pathToRemove = this.prepared?.outputPath ?? this.pendingOutputPath;
        this.prepared = null;
        this.pendingOutputPath = null;
        this.chunkIndex.length = 0;
        if (pathToRemove !== null && !this.quarantined) {
            await rm(pathToRemove, {force: true}).catch(() => undefined);
        }
    }

    private findIndexedChunk(pageNumber: number): IPdfPageSizeSidecarChunkIndexEntry | null {
        let low = 0;
        let high = this.chunkIndex.length - 1;
        while (low <= high) {
            const mid = (low + high) >>> 1;
            const entry = this.chunkIndex[mid]!;
            if (pageNumber < entry.firstPageNumber) {
                high = mid - 1;
            } else if (pageNumber >= entry.firstPageNumber + entry.pageCountInChunk) {
                low = mid + 1;
            } else {
                return entry;
            }
        }
        return null;
    }

    public hasIndexedChunkFor(pageNumber: number): boolean {
        return this.findIndexedChunk(pageNumber) !== null;
    }

    private ensurePrepared(): Promise<IPreparedPdfPageSizeSidecar> {
        if (this.prepared !== null) {
            return Promise.resolve(this.prepared);
        }
        if (this.preparePromise !== null) {
            return this.preparePromise;
        }
        const outputPath = join(this.options.tempDir, `page-sizes-${String(process.pid)}-${randomUUID()}.jsonl`);
        this.pendingOutputPath = outputPath;
        const promise = (async () => {
            let failure: unknown;
            try {
                await this.options.runPageOps(
                    this.options.pdfPageOpsBinary,
                    {
                        kind: 'pageSizes',
                        inputPath: this.pdfPath,
                        outputPath,
                        ...(this.options.nativeMetadataOnly ? {metadataOnly: true} : {}),
                    },
                    {
                        timeoutMs: PAGE_SIZES_TIMEOUT_MS,
                        commandLabel: 'evb-pdf-page-ops(page-sizes)',
                        ...(this.options.signal ? {signal: this.options.signal} : {}),
                        ...(this.options.cancelGroup ? {cancelGroup: this.options.cancelGroup} : {}),
                    },
                );
                if (this.options.signal?.aborted) {
                    throw this.options.signal.reason instanceof Error ? this.options.signal.reason : new Error('Page-size read aborted');
                }
                const {header, firstChunkByteOffset} = await readPdfPageSizeSidecarHeader(outputPath, this.options.signal);
                const ready: IPreparedPdfPageSizeSidecar = {outputPath, header, firstChunkByteOffset};
                if (this.refCount <= 0) {
                    if (!this.quarantined) {
                        await rm(outputPath, {force: true}).catch(() => undefined);
                    }
                    this.pendingOutputPath = null;
                    throw new Error('Page-size store is closed');
                }
                this.prepared = ready;
                this.pendingOutputPath = null;
                return ready;
            } catch (error) {
                failure = error;
                if (getUnprovenNativeTerminationDetail(failure) !== undefined) {
                    this.quarantined = true;
                } else {
                    await rm(outputPath, {force: true}).catch(() => undefined);
                }
                if (this.pendingOutputPath === outputPath) {
                    this.pendingOutputPath = null;
                }
                this.preparePromise = null;
                throw error;
            }
        })();
        this.preparePromise = promise;
        return promise;
    }

    public async *streamChunksFrom(startPageNumber: number): AsyncGenerator<IPdfPageSizeChunk> {
        const prepared = await this.ensurePrepared();
        if (this.refCount <= 0) {
            throw new Error('Page-size store is closed');
        }
        if (startPageNumber > prepared.header.pageCount) {
            return;
        }
        let startByteOffset = prepared.firstChunkByteOffset;
        let initialChunkIndex = 0;
        let initialPageNumber = 1;
        if (startPageNumber > 1) {
            const indexed = this.findIndexedChunk(startPageNumber);
            if (indexed !== null) {
                startByteOffset = indexed.byteOffset;
                initialChunkIndex = indexed.chunkIndex;
                initialPageNumber = indexed.firstPageNumber;
            } else if (this.chunkIndex.length > 0) {
                const last = this.chunkIndex[this.chunkIndex.length - 1]!;
                startByteOffset = last.byteOffset + last.byteLength;
                initialChunkIndex = last.chunkIndex + 1;
                initialPageNumber = last.firstPageNumber + last.pageCountInChunk;
            }
        }
        for await (const chunk of readPdfPageSizeSidecarChunksFromOffset(
            prepared.outputPath,
            prepared.header,
            startByteOffset,
            initialChunkIndex,
            initialPageNumber,
            this.options.signal,
        )) {
            if (chunk.chunkIndex === this.chunkIndex.length) {
                this.chunkIndex.push({
                    chunkIndex: chunk.chunkIndex,
                    firstPageNumber: chunk.firstPageNumber,
                    pageCountInChunk: chunk.pages.length,
                    byteOffset: chunk.offset,
                    byteLength: chunk.byteLength,
                });
            }
            yield chunk;
        }
    }
}

export type TPdfPageSizeChunkReader = () => AsyncGenerator<IPdfPageSizeChunk>;

interface IPdfPageSizeReaderCursor {
    currentChunk: IPdfPageSizeChunk | null;
    nextChunkIndex: number | null;
}

/**
 * A forward-scanning page geometry view with one bounded chunk in memory.
 * Scalar reads are serialized on this store's cursor, so callers can issue
 * concurrent sparse requests without corrupting one another. Use `fork` when
 * two long-lived consumers should advance independently.
 */
export class PdfPageSizeStore implements IPdfPageSizeStore {
    private readonly createReader: TPdfPageSizeChunkReader;
    private readonly retainedSidecar: RetainedPdfPageSizeSidecar | null;
    private readonly activeReaders = new Set<AsyncGenerator<IPdfPageSizeChunk>>();
    private pageReader: AsyncGenerator<IPdfPageSizeChunk> | null = null;
    private pageCursor: IPdfPageSizeReaderCursor = {
        currentChunk: null,
        nextChunkIndex: 0,
    };
    private pageReadTail = Promise.resolve();
    private closed = false;
    private _pageCount: number | null = null;
    private _dominantImageAnalysis: TPdfPageSizeDominantImageAnalysis | undefined;

    public constructor(createReader: TPdfPageSizeChunkReader, retainedSidecar: RetainedPdfPageSizeSidecar | null = null) {
        this.createReader = createReader;
        this.retainedSidecar = retainedSidecar;
    }

    public get pageCount() {
        return this._pageCount;
    }

    public get dominantImageAnalysis() {
        return this._dominantImageAnalysis;
    }

    public fork() {
        if (this.closed) {
            throw new Error('Page-size store is closed');
        }
        if (this.retainedSidecar !== null) {
            this.retainedSidecar.retain();
            return new PdfPageSizeStore(this.createReader, this.retainedSidecar);
        }
        return new PdfPageSizeStore(this.createReader);
    }

    private openReader(startPageNumber = 1) {
        if (this.closed) {
            throw new Error('Page-size store is closed');
        }
        const reader = this.retainedSidecar !== null ? this.retainedSidecar.streamChunksFrom(startPageNumber) : this.createReader();
        this.activeReaders.add(reader);
        return reader;
    }

    private async closeReader(reader: AsyncGenerator<IPdfPageSizeChunk>) {
        if (this.activeReaders.delete(reader)) {
            await reader.return(undefined);
        }
    }

    private async resetPageReader() {
        const reader = this.pageReader;
        this.pageReader = null;
        this.pageCursor = {
            currentChunk: null,
            nextChunkIndex: 0,
        };
        if (reader !== null) {
            await this.closeReader(reader);
        }
    }

    private ensurePageReader(startPageNumber: number) {
        if (this.pageReader === null) {
            const seekStart = this.retainedSidecar !== null ? startPageNumber : 1;
            this.pageReader = this.openReader(seekStart);
            this.pageCursor = {
                currentChunk: null,
                nextChunkIndex: seekStart > 1 ? null : 0,
            };
        }
        return this.pageReader;
    }

    private validateChunk(chunk: IPdfPageSizeChunk, expectedChunkIndex: number | null) {
        if (expectedChunkIndex !== null && chunk.chunkIndex !== expectedChunkIndex) {
            throw new Error(`Page-size source returned chunk ${String(chunk.chunkIndex)} after ${String(expectedChunkIndex)}`);
        }
        if (this._pageCount === null) {
            this._pageCount = chunk.pageCount;
        } else if (chunk.pageCount !== this._pageCount) {
            throw new Error('Page-size source changed its page count between chunks');
        }
        const declaredPageCount = chunk.declaredPageCount ?? chunk.pageCount;
        const reachablePageCount = chunk.reachablePageCount ?? chunk.pageCount;
        if (declaredPageCount !== chunk.pageCount || reachablePageCount !== chunk.pageCount) {
            throw invalidPageNumbering(
                `page-size source declared ${String(declaredPageCount)} pages and reached ${String(reachablePageCount)} pages, but reported ${String(chunk.pageCount)}`,
            );
        }
        const chunkAnalysis = chunk.dominantImageAnalysis ?? 'unknown';
        if (this._dominantImageAnalysis === undefined) {
            this._dominantImageAnalysis = chunkAnalysis;
        } else if (
            this._dominantImageAnalysis !== chunkAnalysis &&
            this._dominantImageAnalysis !== 'unknown' &&
            chunkAnalysis !== 'unknown'
        ) {
            throw new Error('Page-size source changed its dominant-image analysis status between chunks');
        } else if (this._dominantImageAnalysis === 'unknown') {
            this._dominantImageAnalysis = chunkAnalysis;
        }
        if (chunk.pages.length === 0 || chunk.firstPageNumber < 1) {
            throw new Error('Page-size source returned an empty or invalid chunk');
        }
    }

    private async readPageFromReader(
        reader: AsyncGenerator<IPdfPageSizeChunk>,
        pageNumber: number,
        cursor: IPdfPageSizeReaderCursor = {
            currentChunk: null,
            nextChunkIndex: 0,
        },
    ) {
        while (cursor.currentChunk === null || pageNumber >= cursor.currentChunk.firstPageNumber + cursor.currentChunk.pages.length) {
            const result = await reader.next();
            if (result.done) {
                if (this._pageCount === null && this.retainedSidecar === null) {
                    throw new Error('Page-size source returned no chunks');
                }
                throw new RangeError(`Page-size source has no geometry for page ${String(pageNumber)}`);
            }
            const chunk = result.value;
            this.validateChunk(chunk, cursor.nextChunkIndex);
            cursor.nextChunkIndex = chunk.chunkIndex + 1;
            cursor.currentChunk = chunk;
        }
        const page = cursor.currentChunk.pages[pageNumber - cursor.currentChunk.firstPageNumber];
        if (page === undefined || page.pageNumber !== pageNumber) {
            throw new Error(`Page-size source returned no geometry for page ${String(pageNumber)}`);
        }
        return page;
    }

    private async forEachChunkFromReader(
        reader: AsyncGenerator<IPdfPageSizeChunk>,
        onChunk: (chunk: IPdfPageSizeChunk) => Promise<void> | void,
    ) {
        let nextChunkIndex = 0;
        for (;;) {
            const result = await reader.next();
            if (result.done) {
                if (this._pageCount === null) {
                    throw new Error('Page-size source returned no chunks');
                }
                return;
            }
            const chunk = result.value;
            this.validateChunk(chunk, nextChunkIndex);
            nextChunkIndex += 1;
            await onChunk(chunk);
        }
    }

    public getPage(pageNumber: number) {
        const read = this.pageReadTail.then(async () => {
            if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
                throw new RangeError('Page-size scalar read requires a positive safe page number');
            }
            if (this.closed) {
                throw new Error('Page-size store is closed');
            }
            if (
                this.pageCursor.currentChunk !== null &&
                (pageNumber < this.pageCursor.currentChunk.firstPageNumber ||
                    (this.retainedSidecar !== null &&
                        pageNumber >= this.pageCursor.currentChunk.firstPageNumber + this.pageCursor.currentChunk.pages.length * 2 &&
                        this.retainedSidecar.hasIndexedChunkFor(pageNumber)))
            ) {
                await this.resetPageReader();
            }
            const activeReader = this.ensurePageReader(pageNumber);
            try {
                return await this.readPageFromReader(activeReader, pageNumber, this.pageCursor);
            } catch (error) {
                await this.resetPageReader();
                throw error;
            }
        });
        this.pageReadTail = read.then(
            () => undefined,
            () => undefined,
        );
        return read;
    }

    /** Read [firstPageNumber, lastPageNumberExclusive) into a bounded caller-owned range. */
    public async readRange(firstPageNumber: number, lastPageNumberExclusive: number) {
        if (
            !Number.isSafeInteger(firstPageNumber) ||
            !Number.isSafeInteger(lastPageNumberExclusive) ||
            firstPageNumber < 1 ||
            lastPageNumberExclusive < firstPageNumber ||
            lastPageNumberExclusive - firstPageNumber > PDF_PAGE_SIZE_STORE_MAX_READ_PAGES
        ) {
            throw new RangeError(`Page-size range read is invalid or exceeds the ${String(PDF_PAGE_SIZE_STORE_MAX_READ_PAGES)}-page bound`);
        }
        if (firstPageNumber === lastPageNumberExclusive) {
            return [] as IPdfPageSize[];
        }
        const seekStart = this.retainedSidecar !== null ? firstPageNumber : 1;
        const reader = this.openReader(seekStart);
        try {
            const pages: IPdfPageSize[] = [];
            const cursor: IPdfPageSizeReaderCursor = {
                currentChunk: null,
                nextChunkIndex: seekStart > 1 ? null : 0,
            };
            for (let pageNumber = firstPageNumber; pageNumber < lastPageNumberExclusive; pageNumber += 1) {
                pages.push(await this.readPageFromReader(reader, pageNumber, cursor));
            }
            return pages;
        } finally {
            await this.closeReader(reader);
        }
    }

    /** Visit each bounded chunk in source order. */
    public async forEachChunk(onChunk: (chunk: IPdfPageSizeChunk) => Promise<void> | void) {
        const reader = this.openReader(1);
        try {
            await this.forEachChunkFromReader(reader, onChunk);
        } finally {
            await this.closeReader(reader);
        }
    }

    public async close() {
        if (this.closed) {
            return;
        }
        this.closed = true;
        const readers = [...this.activeReaders];
        this.activeReaders.clear();
        await Promise.all(readers.map((reader) => reader.return(undefined)));
        await this.pageReadTail;
        this.pageReader = null;
        this.pageCursor = {
            currentChunk: null,
            nextChunkIndex: 0,
        };
        if (this.retainedSidecar !== null) {
            await this.retainedSidecar.release();
        }
    }
}

export function createPdfPageSizeStore(pdfPath: string, options: IReadPdfPageSizesOptions) {
    const retainedSidecar = new RetainedPdfPageSizeSidecar(pdfPath, options);
    return new PdfPageSizeStore(() => retainedSidecar.streamChunksFrom(1), retainedSidecar);
}
