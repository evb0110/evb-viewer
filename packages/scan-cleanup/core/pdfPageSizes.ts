import { createReadStream } from 'fs';
import { stat } from 'fs/promises';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import { isRecord } from '@contracts/runtimeGuards';
import type { IPdfPageSize, IPdfPageSizeChunk, TPdfPageSizeDominantImageAnalysis } from '@evb/scan-cleanup/core/types';

export type { IPdfPageSize, IPdfPageSizeChunk, TPdfPageSizeDominantImageAnalysis } from '@evb/scan-cleanup/core/types';

/** The most page records one bounded page-size read returns. */
export const PDF_PAGE_SIZE_STORE_MAX_READ_PAGES = 1_024;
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
 * Page geometry access for document-scale callers. Callers own the returned
 * range array and should keep it to the window they are processing.
 * `pageCount` becomes available after the first read.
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

function decodeFinite(value: unknown) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function invalidPageNumbering(reason: string) {
    return new Error(`evb-pdf-page-ops returned invalid page numbering: ${reason}`);
}

function decodeOptionalPdfBox(page: Record<string, unknown>, prefix: 'media' | 'crop') {
    const xPoints = decodeFinite(page[`${prefix}XPoints`]);
    const yPoints = decodeFinite(page[`${prefix}YPoints`]);
    const widthPoints = decodeFinite(page[`${prefix}WidthPoints`]);
    const heightPoints = decodeFinite(page[`${prefix}HeightPoints`]);
    if (xPoints === null || yPoints === null || widthPoints === null || heightPoints === null || widthPoints <= 0 || heightPoints <= 0) {
        return undefined;
    }
    return {
        [`${prefix}XPoints`]: xPoints,
        [`${prefix}YPoints`]: yPoints,
        [`${prefix}WidthPoints`]: widthPoints,
        [`${prefix}HeightPoints`]: heightPoints,
    } as const;
}

function decodePageSizeRecord(page: unknown, pageCount: number, recordLabel: string): IPdfPageSize {
    if (!isRecord(page)) {
        throw new Error(`evb-pdf-page-ops returned no geometry for ${recordLabel}`);
    }
    const widthInches = decodeFinite(page.widthInches);
    const heightInches = decodeFinite(page.heightInches);
    const widthPoints = decodeFinite(page.widthPoints) ?? (widthInches === null ? null : widthInches * 72);
    const heightPoints = decodeFinite(page.heightPoints) ?? (heightInches === null ? null : heightInches * 72);
    const pageNumber = decodeFinite(page.pageNumber);
    if (pageNumber === null || !Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > pageCount) {
        throw invalidPageNumbering(`invalid page number for ${recordLabel}`);
    }
    if (widthPoints === null || heightPoints === null || widthPoints <= 0 || heightPoints <= 0) {
        throw new Error(`evb-pdf-page-ops returned invalid geometry for page ${String(pageNumber)}`);
    }
    const rawPopplerRotation = page.popplerRotation;
    let popplerRotation: 0 | 90 | 180 | 270 | null | undefined;
    if (rawPopplerRotation === null) {
        popplerRotation = null;
    } else if (rawPopplerRotation !== undefined) {
        const decodedPopplerRotation = decodeFinite(rawPopplerRotation);
        if (
            decodedPopplerRotation !== 0 &&
            decodedPopplerRotation !== 90 &&
            decodedPopplerRotation !== 180 &&
            decodedPopplerRotation !== 270
        ) {
            throw new Error(`evb-pdf-page-ops returned invalid popplerRotation for page ${String(pageNumber)}`);
        }
        popplerRotation = decodedPopplerRotation;
    }
    const rawUserUnit = page.userUnit;
    let userUnit: number | undefined;
    if (rawUserUnit !== undefined) {
        const decodedUserUnit = decodeFinite(rawUserUnit);
        if (decodedUserUnit === null || decodedUserUnit <= 0) {
            throw new Error(`evb-pdf-page-ops returned invalid UserUnit for page ${String(pageNumber)}`);
        }
        userUnit = decodedUserUnit;
    }
    const dominantImageWidthPx = decodeFinite(page.dominantImageWidthPx);
    const dominantImageHeightPx = decodeFinite(page.dominantImageHeightPx);
    const dominantImageWidthPoints = decodeFinite(page.dominantImageWidthPoints);
    const dominantImageHeightPoints = decodeFinite(page.dominantImageHeightPoints);
    const hasDominantImage =
        dominantImageWidthPx !== null &&
        dominantImageHeightPx !== null &&
        dominantImageWidthPoints !== null &&
        dominantImageHeightPoints !== null &&
        Number.isSafeInteger(dominantImageWidthPx) &&
        Number.isSafeInteger(dominantImageHeightPx) &&
        dominantImageWidthPx > 0 &&
        dominantImageHeightPx > 0 &&
        dominantImageWidthPoints > 0 &&
        dominantImageHeightPoints > 0;
    const media = decodeOptionalPdfBox(page, 'media');
    const crop = decodeOptionalPdfBox(page, 'crop');
    const renderBox = page.renderBox === 'cropbox' || page.renderBox === 'mediabox' ? page.renderBox : undefined;
    return {
        pageNumber,
        xPoints: decodeFinite(page.xPoints) ?? 0,
        yPoints: decodeFinite(page.yPoints) ?? 0,
        widthPoints,
        heightPoints,
        rotation: decodeFinite(page.rotation) ?? 0,
        ...(popplerRotation === undefined ? {} : { popplerRotation }),
        ...(userUnit === undefined ? {} : { userUnit }),
        ...(media ?? {}),
        ...(crop ?? {}),
        ...(renderBox === undefined ? {} : { renderBox }),
        ...(typeof page.allImagesPageAligned === 'boolean' ? { allImagesPageAligned: page.allImagesPageAligned } : {}),
        ...(hasDominantImage
            ? {
                  dominantImageWidthPx,
                  dominantImageHeightPx,
                  dominantImageWidthPoints,
                  dominantImageHeightPoints,
              }
            : {}),
    } satisfies IPdfPageSize;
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
        throw new Error(`evb-pdf-page-ops returned invalid ${label} JSON: ${getErrorMessage(error)}`, { cause: error });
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
 * the stream, and closing it on `return()` makes a cancelled job stop reading
 * the sidecar without waiting for the whole document.
 */
export async function* readPdfPageSizeSidecarChunks(sidecarPath: string, signal?: AbortSignal): AsyncGenerator<IPdfPageSizeChunk> {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new Error('Page-size read aborted');
    }
    const stream = createReadStream(sidecarPath, { highWaterMark: PDF_PAGE_SIZE_SIDECAR_READ_WINDOW_BYTES });
    const onAbort = () => {
        stream.destroy(signal?.reason instanceof Error ? signal.reason : new Error('Page-size read aborted'));
    };
    signal?.addEventListener('abort', onAbort, { once: true });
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

export type TPdfPageSizeChunkReader = () => AsyncGenerator<IPdfPageSizeChunk>;

/** Reads the identity of the file a page-size source parses, or `null` when it cannot be read. */
export type TPdfPageSizeSourceIdentityReader = () => Promise<string | null>;

/** Identify a source PDF by `dev:ino:size:mtimeNs:ctimeNs`, so a replaced or rewritten file is parsed again. */
export async function readPdfPageSizeSourceIdentity(pdfPath: string) {
    try {
        const stats = await stat(pdfPath, { bigint: true });
        return [stats.dev, stats.ino, stats.size, stats.mtimeNs, stats.ctimeNs].join(':');
    } catch {
        return null;
    }
}

interface IPdfPageSizeSnapshot {
    sourceIdentity: string | null;
    pageCount: number;
    dominantImageAnalysis: TPdfPageSizeDominantImageAnalysis;
    chunks: readonly IPdfPageSizeChunk[];
    /** `pages[pageNumber - 1]` for every page the source returned. */
    pages: readonly IPdfPageSize[];
}

interface IPdfPageSizeSnapshotParse {
    sourceIdentity: string | null;
    promise: Promise<IPdfPageSizeSnapshot>;
}

function mergeDominantImageAnalysis(
    current: TPdfPageSizeDominantImageAnalysis | undefined,
    chunkAnalysis: TPdfPageSizeDominantImageAnalysis,
): TPdfPageSizeDominantImageAnalysis {
    if (current === undefined || current === 'unknown') {
        return chunkAnalysis;
    }
    if (chunkAnalysis !== 'unknown' && chunkAnalysis !== current) {
        throw new Error('Page-size source changed its dominant-image analysis status between chunks');
    }
    return current;
}

/**
 * The single owner of one source's parsed page geometry, shared by a store and
 * its forks. It parses the source once per source identity, keeps the parsed
 * pages until the last handle closes, and parses again when the source file's
 * identity changes. Concurrent cold reads join one parse.
 */
class PdfPageSizeSnapshotOwner {
    private snapshot: IPdfPageSizeSnapshot | null = null;
    private parse: IPdfPageSizeSnapshotParse | null = null;
    private readonly activeReaders = new Set<AsyncGenerator<IPdfPageSizeChunk>>();
    private handles = 1;

    private readonly createReader: TPdfPageSizeChunkReader;
    private readonly readSourceIdentity: TPdfPageSizeSourceIdentityReader | undefined;

    public constructor(createReader: TPdfPageSizeChunkReader, readSourceIdentity: TPdfPageSizeSourceIdentityReader | undefined) {
        this.createReader = createReader;
        this.readSourceIdentity = readSourceIdentity;
    }

    public get current() {
        return this.snapshot;
    }

    public retain() {
        this.handles += 1;
    }

    public async release() {
        this.handles -= 1;
        if (this.handles > 0) {
            return;
        }
        this.snapshot = null;
        this.parse = null;
        const readers = [...this.activeReaders];
        this.activeReaders.clear();
        await Promise.all(readers.map((reader) => reader.return(undefined)));
    }

    public async read(): Promise<IPdfPageSizeSnapshot> {
        const sourceIdentity = this.readSourceIdentity === undefined ? null : await this.readSourceIdentity();
        for (let joinedFailedParse = false; ;) {
            if (this.handles <= 0) {
                throw new Error('Page-size store is closed');
            }
            if (this.snapshot !== null && this.snapshot.sourceIdentity === sourceIdentity) {
                return this.snapshot;
            }
            let parse = this.parse;
            const started = parse === null || parse.sourceIdentity !== sourceIdentity;
            if (parse === null || started) {
                parse = { sourceIdentity, promise: this.parseSource(sourceIdentity) };
                this.parse = parse;
            }
            try {
                const snapshot = await parse.promise;
                if (this.parse === parse) {
                    this.parse = null;
                    this.snapshot = snapshot;
                }
                return snapshot;
            } catch (error) {
                if (this.parse === parse) {
                    this.parse = null;
                }
                // A caller that joined another caller's parse retries once with
                // its own, so one caller's cancellation does not fail the others.
                // Unproven native termination is never retried (K1).
                if (started || joinedFailedParse || getUnprovenNativeTerminationDetail(error) !== undefined) {
                    throw error;
                }
                joinedFailedParse = true;
            }
        }
    }

    private async parseSource(sourceIdentity: string | null): Promise<IPdfPageSizeSnapshot> {
        const reader = this.createReader();
        this.activeReaders.add(reader);
        try {
            const chunks: IPdfPageSizeChunk[] = [];
            const pages: IPdfPageSize[] = [];
            let pageCount: number | null = null;
            let dominantImageAnalysis: TPdfPageSizeDominantImageAnalysis | undefined;
            for (;;) {
                const result = await reader.next();
                if (result.done) {
                    break;
                }
                const chunk = result.value;
                if (chunk.chunkIndex !== chunks.length) {
                    throw new Error(`Page-size source returned chunk ${String(chunk.chunkIndex)} after ${String(chunks.length)}`);
                }
                if (pageCount === null) {
                    pageCount = chunk.pageCount;
                } else if (chunk.pageCount !== pageCount) {
                    throw new Error('Page-size source changed its page count between chunks');
                }
                const declaredPageCount = chunk.declaredPageCount ?? chunk.pageCount;
                const reachablePageCount = chunk.reachablePageCount ?? chunk.pageCount;
                if (declaredPageCount !== chunk.pageCount || reachablePageCount !== chunk.pageCount) {
                    throw invalidPageNumbering(
                        `page-size source declared ${String(declaredPageCount)} pages and reached ${String(reachablePageCount)} pages, but reported ${String(chunk.pageCount)}`,
                    );
                }
                dominantImageAnalysis = mergeDominantImageAnalysis(dominantImageAnalysis, chunk.dominantImageAnalysis ?? 'unknown');
                if (chunk.pages.length === 0 || chunk.firstPageNumber !== pages.length + 1) {
                    throw new Error('Page-size source returned an empty or invalid chunk');
                }
                for (const page of chunk.pages) {
                    if (page.pageNumber !== pages.length + 1) {
                        throw new Error(`Page-size source returned no geometry for page ${String(pages.length + 1)}`);
                    }
                    pages.push(page);
                }
                chunks.push(chunk);
            }
            if (pageCount === null || dominantImageAnalysis === undefined) {
                throw new Error('Page-size source returned no chunks');
            }
            return { sourceIdentity, pageCount, dominantImageAnalysis, chunks, pages };
        } finally {
            if (this.activeReaders.delete(reader)) {
                await reader.return(undefined);
            }
        }
    }
}

/**
 * A page geometry view over one parsed snapshot of its source. Forks share the
 * snapshot, so a document's store and its forks run the native parse once.
 */
export class PdfPageSizeStore implements IPdfPageSizeStore {
    private readonly owner: PdfPageSizeSnapshotOwner;
    private closed = false;

    public constructor(source: TPdfPageSizeChunkReader | PdfPageSizeSnapshotOwner, readSourceIdentity?: TPdfPageSizeSourceIdentityReader) {
        this.owner = typeof source === 'function' ? new PdfPageSizeSnapshotOwner(source, readSourceIdentity) : source;
    }

    public get pageCount() {
        return this.owner.current?.pageCount ?? null;
    }

    public get dominantImageAnalysis() {
        return this.owner.current?.dominantImageAnalysis;
    }

    public fork() {
        this.assertOpen();
        this.owner.retain();
        return new PdfPageSizeStore(this.owner);
    }

    private assertOpen() {
        if (this.closed) {
            throw new Error('Page-size store is closed');
        }
    }

    private async readSnapshot() {
        this.assertOpen();
        const snapshot = await this.owner.read();
        this.assertOpen();
        return snapshot;
    }

    public async getPage(pageNumber: number) {
        if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
            throw new RangeError('Page-size scalar read requires a positive safe page number');
        }
        const page = (await this.readSnapshot()).pages[pageNumber - 1];
        if (page === undefined) {
            throw new RangeError(`Page-size source has no geometry for page ${String(pageNumber)}`);
        }
        return page;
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
        const { pages } = await this.readSnapshot();
        if (lastPageNumberExclusive - 1 > pages.length) {
            throw new RangeError(`Page-size source has no geometry for page ${String(Math.max(firstPageNumber, pages.length + 1))}`);
        }
        return pages.slice(firstPageNumber - 1, lastPageNumberExclusive - 1);
    }

    /** Visit each source chunk in order. */
    public async forEachChunk(onChunk: (chunk: IPdfPageSizeChunk) => Promise<void> | void) {
        for (const chunk of (await this.readSnapshot()).chunks) {
            this.assertOpen();
            await onChunk(chunk);
        }
    }

    public async close() {
        if (this.closed) {
            return;
        }
        this.closed = true;
        await this.owner.release();
    }
}
