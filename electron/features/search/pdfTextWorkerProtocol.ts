import {closeSync, lstatSync, openSync, unlinkSync, writeSync} from 'node:fs';
import {lstat, open, type FileHandle} from 'node:fs/promises';
import type {IPageText} from '@electron/features/search/pageText';
import {DesktopEngineHostProtocolError} from '@electron/utils/desktopEngineHostProtocol';
import {isSameFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import type {TPdfjsPageTextResult} from '@pdf-core/pdfjsPageText';
import * as v from 'valibot';

export const PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES = 1024 * 1024;
const MAX_WRITE_CHUNK_BYTES = 4 * 1024 * 1024;
const MAX_READ_CHUNK_BYTES = 1024 * 1024;

const positiveSafeInt = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const nonNegativeSafeInt = v.pipe(v.number(), v.safeInteger(), v.minValue(0));

const strictFileIdentitySchema = v.object({
    dev: v.string(),
    ino: v.string(),
    size: v.string(),
    mtimeNs: v.string(),
});

export const PDF_TEXT_WORKER_PROGRESS_MESSAGE_SCHEMA = v.object({
    type: v.literal('progress'),
    pageNumber: positiveSafeInt,
});

export const PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA = v.object({
    resultPath: v.pipe(v.string(), v.minLength(1)),
    resultBytes: nonNegativeSafeInt,
    resultIdentity: strictFileIdentitySchema,
    recordCount: nonNegativeSafeInt,
    batchLimitReached: v.boolean(),
    nextPage: v.optional(positiveSafeInt),
});

export type IPdfTextWorkerExtractResult = v.InferOutput<typeof PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA>;

export const PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA = v.object({
    resultPath: v.pipe(v.string(), v.minLength(1)),
    resultBytes: nonNegativeSafeInt,
    resultIdentity: strictFileIdentitySchema,
    entryCount: nonNegativeSafeInt,
    warningCount: nonNegativeSafeInt,
});

export type IPdfTextWorkerOcrProbeResult = v.InferOutput<typeof PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA>;

const PDF_TEXT_BATCH_PAGE_RECORD_SCHEMA = v.object({
    pageNumber: positiveSafeInt,
    text: v.string(),
    overBudget: v.optional(v.literal(true)),
});

const PDF_TEXT_OCR_PROBE_BATCH_RECORD_SCHEMA = v.variant('kind', [
    v.object({
        kind: v.literal('entry'),
        pageNumber: positiveSafeInt,
        result: v.union([
            v.object({
                status: v.literal('available'),
                text: v.string(),
            }),
            v.object({
                status: v.literal('unavailable'),
                reason: v.union([
                    v.literal('extraction-failed'),
                    v.literal('unsupported-actual-text'),
                    v.literal('output-budget-exceeded'),
                ]),
                message: v.string(),
            }),
        ]),
    }),
    v.object({
        kind: v.literal('warning'),
        message: v.string(),
    }),
]);

export type TPdfTextOcrProbeBatchRecord = v.InferOutput<typeof PDF_TEXT_OCR_PROBE_BATCH_RECORD_SCHEMA>;

export interface IPdfTextBatchWitness {
    readonly resultPath: string;
    readonly resultBytes: number;
    readonly resultIdentity: IFileIdentity;
    readonly recordCount: number;
}

function writeBufferSyncAt(fd: number, bytes: Uint8Array, startPosition: number): number {
    let filePosition = startPosition;
    let offset = 0;
    while (offset < bytes.byteLength) {
        const chunkLength = Math.min(MAX_WRITE_CHUNK_BYTES, bytes.byteLength - offset);
        const written = writeSync(fd, bytes, offset, chunkLength, filePosition);
        if (written <= 0) {
            throw new Error('Failed to write PDF text batch record: zero bytes written');
        }
        offset += written;
        filePosition += written;
    }
    return filePosition;
}

/**
 * Incrementally writes length-prefixed UTF-8 JSON records to a main-owned
 * batch file, bounding total serialized bytes and capturing the post-close
 * file identity witness before returning the terminal IPC summary.
 */
export function createPdfTextBatchWriter(outputPath: string, maxBytes: number) {
    let fd: number | null = openSync(outputPath, 'w', 0o600);
    let bytesWritten = 0;
    let recordCount = 0;
    const lengthHeader = Buffer.allocUnsafe(4);

    return {
        writeRecord(record: unknown) {
            if (fd === null) {
                throw new Error('PDF text batch writer is already closed');
            }
            const payload = Buffer.from(JSON.stringify(record), 'utf8');
            const needed = 4 + payload.byteLength;
            if (bytesWritten + needed > maxBytes) {
                throw new RangeError(`PDF text batch output (${bytesWritten + needed} bytes) exceeds the ${maxBytes}-byte limit`);
            }
            lengthHeader.writeUInt32LE(payload.byteLength, 0);
            bytesWritten = writeBufferSyncAt(fd, lengthHeader, bytesWritten);
            bytesWritten = writeBufferSyncAt(fd, payload, bytesWritten);
            recordCount += 1;
        },
        closeAndWitness(): IPdfTextBatchWitness {
            if (fd !== null) {
                const activeFd = fd;
                fd = null;
                closeSync(activeFd);
            }
            const fileStat = lstatSync(outputPath, {bigint: true});
            return {
                resultPath: outputPath,
                resultBytes: bytesWritten,
                resultIdentity: {
                    dev: fileStat.dev.toString(),
                    ino: fileStat.ino.toString(),
                    size: fileStat.size.toString(),
                    mtimeNs: fileStat.mtimeNs.toString(),
                },
                recordCount,
            };
        },
        abortAndCleanup() {
            if (fd !== null) {
                const activeFd = fd;
                fd = null;
                try {
                    closeSync(activeFd);
                } catch {
                    // Best-effort close on worker failure.
                }
            }
            try {
                unlinkSync(outputPath);
            } catch {
                // File may not exist or already be removed.
            }
        },
    };
}

async function readExactRange(handle: FileHandle, target: Buffer, position: number): Promise<number> {
    let offset = 0;
    while (offset < target.byteLength) {
        const toRead = Math.min(MAX_READ_CHUNK_BYTES, target.byteLength - offset);
        const {bytesRead} = await handle.read(target, offset, toRead, position + offset);
        if (bytesRead <= 0) {
            return offset;
        }
        offset += bytesRead;
    }
    return offset;
}

async function readAuthorizedBatchRecords(
    expectedPath: string,
    maxResultBytes: number,
    claimedPath: string,
    claimedBytes: number,
    claimedIdentity: IFileIdentity,
    expectedRecordCount: number,
    onRecord: (parsed: unknown) => void,
): Promise<void> {
    if (claimedPath !== expectedPath) {
        throw new DesktopEngineHostProtocolError('search', 'PDF text worker returned an unauthorized result path');
    }
    if (!Number.isSafeInteger(claimedBytes) || claimedBytes < 0 || claimedBytes > maxResultBytes) {
        throw new DesktopEngineHostProtocolError(
            'search',
            `PDF text worker returned an out-of-bounds result length (${claimedBytes} > ${maxResultBytes})`,
        );
    }

    let handle: FileHandle | null = null;
    try {
        const entryStat = await lstat(expectedPath, {bigint: true});
        if (entryStat.isSymbolicLink() || !entryStat.isFile()) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch result path is not a regular file');
        }
        handle = await open(expectedPath, 'r');
        const fdStat = await handle.stat({bigint: true});
        if (!fdStat.isFile()) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch result handle is not a regular file');
        }
        const actualIdentity: IFileIdentity = {
            dev: fdStat.dev.toString(),
            ino: fdStat.ino.toString(),
            size: fdStat.size.toString(),
            mtimeNs: fdStat.mtimeNs.toString(),
        };
        if (!isSameFileIdentity(actualIdentity, claimedIdentity) || fdStat.size !== BigInt(claimedBytes)) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch result witness mismatch');
        }
        if (fdStat.size > BigInt(maxResultBytes)) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch result exceeds authorized byte bound');
        }

        let position = 0;
        let seenRecords = 0;
        const header = Buffer.allocUnsafe(4);
        while (position < claimedBytes) {
            if (position + 4 > claimedBytes) {
                throw new DesktopEngineHostProtocolError('search', 'Truncated PDF text batch record header');
            }
            const headerRead = await readExactRange(handle, header, position);
            if (headerRead < 4) {
                throw new DesktopEngineHostProtocolError('search', 'Truncated PDF text batch record header');
            }
            position += 4;
            const payloadLength = header.readUInt32LE(0);
            if (payloadLength > claimedBytes - position) {
                throw new DesktopEngineHostProtocolError('search', 'PDF text batch record length exceeds claimed file size');
            }
            const payload = Buffer.allocUnsafe(payloadLength);
            const payloadRead = await readExactRange(handle, payload, position);
            if (payloadRead < payloadLength) {
                throw new DesktopEngineHostProtocolError('search', 'Truncated PDF text batch record payload');
            }
            position += payloadLength;
            seenRecords += 1;
            let parsedJson: unknown;
            try {
                parsedJson = JSON.parse(payload.toString('utf8')) as unknown;
            } catch {
                throw new DesktopEngineHostProtocolError('search', 'Malformed JSON in PDF text batch record');
            }
            onRecord(parsedJson);
        }
        if (seenRecords !== expectedRecordCount) {
            throw new DesktopEngineHostProtocolError(
                'search',
                `PDF text batch record count mismatch (expected ${expectedRecordCount}, saw ${seenRecords})`,
            );
        }
    } finally {
        await handle?.close().catch(() => undefined);
    }
}

export async function readAuthorizedPdfTextExtractBatch(
    expectedPath: string,
    maxResultBytes: number,
    result: IPdfTextWorkerExtractResult,
    bounds: {
        lastPageNumber: number;
        sliceFirstPage: number;
        sliceLastPage: number;
        sliceAllowedPages: ReadonlySet<number> | null;
        sliceExpectedCount: number;
    },
): Promise<{pages: Array<IPageText | undefined>; lastPageNumber: number; sawOverBudget: boolean}> {
    if (result.recordCount > bounds.sliceExpectedCount) {
        throw new DesktopEngineHostProtocolError(
            'search',
            `PDF text batch record count (${result.recordCount}) exceeds slice limit (${bounds.sliceExpectedCount})`,
        );
    }
    const pages: Array<IPageText | undefined> = [];
    let batchLastPage = bounds.lastPageNumber;
    let sawOverBudget = false;

    await readAuthorizedBatchRecords(
        expectedPath,
        maxResultBytes,
        result.resultPath,
        result.resultBytes,
        result.resultIdentity,
        result.recordCount,
        (rawRecord) => {
            const parsed = v.safeParse(PDF_TEXT_BATCH_PAGE_RECORD_SCHEMA, rawRecord, {abortEarly: true});
            if (!parsed.success) {
                throw new DesktopEngineHostProtocolError('search', 'PDF text batch contained an invalid page record');
            }
            const page = parsed.output;
            const inBounds =
                page.pageNumber > batchLastPage &&
                page.pageNumber >= bounds.sliceFirstPage &&
                page.pageNumber <= bounds.sliceLastPage &&
                (bounds.sliceAllowedPages === null || bounds.sliceAllowedPages.has(page.pageNumber));
            if (!inBounds) {
                throw new DesktopEngineHostProtocolError('search', `PDF text batch page ${page.pageNumber} is out of bounds`);
            }
            batchLastPage = page.pageNumber;
            if (page.overBudget === true) {
                sawOverBudget = true;
            }
            pages.push({
                pageNumber: page.pageNumber,
                text: page.text,
                ...(page.overBudget === true ? {overBudget: true as const} : {}),
            });
        },
    );

    return {
        pages,
        lastPageNumber: batchLastPage,
        sawOverBudget,
    };
}

export async function readAuthorizedPdfTextOcrProbeBatch(
    expectedPath: string,
    maxResultBytes: number,
    result: IPdfTextWorkerOcrProbeResult,
    bounds: {
        firstPage: number;
        lastPage: number;
    },
): Promise<{entries: Array<[number, TPdfjsPageTextResult]>; warnings: string[]}> {
    const maxPages = Math.max(0, bounds.lastPage - bounds.firstPage + 1);
    if (result.entryCount > maxPages) {
        throw new DesktopEngineHostProtocolError(
            'search',
            `PDF OCR probe entry count (${result.entryCount}) exceeds batch page count (${maxPages})`,
        );
    }
    const entries: Array<[number, TPdfjsPageTextResult]> = [];
    const warnings: string[] = [];

    await readAuthorizedBatchRecords(
        expectedPath,
        maxResultBytes,
        result.resultPath,
        result.resultBytes,
        result.resultIdentity,
        result.entryCount + result.warningCount,
        (rawRecord) => {
            const parsed = v.safeParse(PDF_TEXT_OCR_PROBE_BATCH_RECORD_SCHEMA, rawRecord, {abortEarly: true});
            if (!parsed.success) {
                throw new DesktopEngineHostProtocolError('search', 'PDF OCR probe batch contained an invalid record');
            }
            if (parsed.output.kind === 'warning') {
                warnings.push(parsed.output.message);
                return;
            }
            const {pageNumber, result: pageResult} = parsed.output;
            if (pageNumber < bounds.firstPage || pageNumber > bounds.lastPage) {
                throw new DesktopEngineHostProtocolError('search', `PDF OCR probe page ${pageNumber} is out of bounds`);
            }
            entries.push([pageNumber, pageResult]);
        },
    );

    if (entries.length !== result.entryCount || warnings.length !== result.warningCount) {
        throw new DesktopEngineHostProtocolError('search', 'PDF OCR probe batch record breakdown mismatch');
    }

    return {entries, warnings};
}
