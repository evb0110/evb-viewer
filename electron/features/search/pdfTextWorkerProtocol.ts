import { closeSync, lstatSync, openSync, unlinkSync, writeSync } from 'node:fs';
import { lstat, open, type FileHandle } from 'node:fs/promises';
import type { TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import { isErrnoException } from '@contracts/runtimeGuards';
import type { IPageText } from '@electron/features/search/pageText';
import { DesktopEngineHostProtocolError } from '@electron/utils/desktopEngineHostProtocol';
import { isSameFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import type { TPdfPageTextResult } from '@pdf-core/pdfPageText';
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
    bytesWritten: v.optional(nonNegativeSafeInt),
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

export const PDF_TEXT_WORKER_APPENDED_BOXES_RESULT_SCHEMA = v.object({
    resultPath: v.pipe(v.string(), v.minLength(1)),
    resultBytes: nonNegativeSafeInt,
    resultIdentity: strictFileIdentitySchema,
    pageCount: nonNegativeSafeInt,
    nextPage: v.optional(positiveSafeInt),
});

export type IPdfTextWorkerAppendedBoxesResult = v.InferOutput<typeof PDF_TEXT_WORKER_APPENDED_BOXES_RESULT_SCHEMA>;

const finiteNumber = v.pipe(v.number(), v.finite());

const PDF_TEXT_APPENDED_BOXES_BATCH_RECORD_SCHEMA = v.object({
    pageNumber: positiveSafeInt,
    boxes: v.array(v.tuple([finiteNumber, finiteNumber, finiteNumber, finiteNumber])),
});

export type TPdfTextAppendedBoxesBatchRecord = v.InferOutput<typeof PDF_TEXT_APPENDED_BOXES_BATCH_RECORD_SCHEMA>;

const PDF_TEXT_BATCH_PAGE_RECORD_SCHEMA = v.object({
    pageNumber: positiveSafeInt,
    text: v.string(),
    overBudget: v.optional(v.literal(true)),
    textUnavailable: v.optional(v.literal(true)),
    incompleteText: v.optional(v.literal(true)),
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
                    v.literal('unsupported-text'),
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

    const writePayload = (payload: Buffer) => {
        lengthHeader.writeUInt32LE(payload.byteLength, 0);
        bytesWritten = writeBufferSyncAt(fd!, lengthHeader, bytesWritten);
        bytesWritten = writeBufferSyncAt(fd!, payload, bytesWritten);
        recordCount += 1;
    };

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
            writePayload(payload);
        },
        tryWriteRecord(record: unknown): boolean {
            if (fd === null) {
                throw new Error('PDF text batch writer is already closed');
            }
            const payload = Buffer.from(JSON.stringify(record), 'utf8');
            if (bytesWritten + 4 + payload.byteLength > maxBytes) {
                return false;
            }
            writePayload(payload);
            return true;
        },
        getBytesWritten(): number {
            return bytesWritten;
        },
        closeAndWitness(): IPdfTextBatchWitness {
            if (fd !== null) {
                const activeFd = fd;
                fd = null;
                closeSync(activeFd);
            }
            const fileStat = lstatSync(outputPath, { bigint: true });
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
        const { bytesRead } = await handle.read(target, offset, toRead, position + offset);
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
        const entryStat = await lstat(expectedPath, { bigint: true });
        if (entryStat.isSymbolicLink() || !entryStat.isFile()) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch result path is not a regular file');
        }
        handle = await open(expectedPath, 'r');
        const fdStat = await handle.stat({ bigint: true });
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

export interface IAuthorizedPdfTextExtractBounds {
    readonly lastPageNumber: number;
    readonly sliceFirstPage: number;
    readonly sliceLastPage: number;
    readonly sliceAllowedPages: ReadonlySet<number> | null;
    readonly sliceExpectedCount: number;
    readonly maxPageBytes?: number | undefined;
    readonly maxTotalTextBytes?: number | undefined;
}

export interface IAuthorizedPdfTextExtractFinishResult {
    readonly remainingPages: IPageText[];
    readonly lastPageNumber: number;
    readonly sawOverBudget: boolean;
    readonly recordCount: number;
    readonly totalTextBytes: number;
}

export interface IAuthorizedPdfTextExtractReader {
    readUpTo(targetBytes: number): Promise<IPageText[]>;
    finish(result: IPdfTextWorkerExtractResult): Promise<IAuthorizedPdfTextExtractFinishResult>;
    close(): Promise<void>;
}

/**
 * Incrementally reads validated length-prefixed page records from a main-owned
 * batch file as the worker posts `bytesWritten` progress frames, then verifies
 * the terminal file identity witness and drains any remaining records in
 * `finish(result)`.
 */
export function createAuthorizedPdfTextExtractReader(
    expectedPath: string,
    maxResultBytes: number,
    bounds: IAuthorizedPdfTextExtractBounds,
): IAuthorizedPdfTextExtractReader {
    let handle: FileHandle | null = null;
    let openedIdentity: { readonly dev: string; readonly ino: string } | null = null;
    let position = 0;
    let highestTargetBytes = 0;
    let seenRecords = 0;
    let emittedTextBytes = 0;
    let batchLastPage = bounds.lastPageNumber;
    let sawOverBudget = false;
    let deferredOverBudgetPage: IPageText | null = null;
    let closed = false;
    const header = Buffer.allocUnsafe(4);

    const close = async () => {
        closed = true;
        const active = handle;
        handle = null;
        if (active !== null) {
            await active.close().catch(() => undefined);
        }
    };

    const ensureOpened = async (): Promise<FileHandle | null> => {
        if (handle !== null) {
            return handle;
        }
        let entryStat;
        try {
            entryStat = await lstat(expectedPath, { bigint: true });
        } catch (error) {
            if (isErrnoException(error) && error.code === 'ENOENT') {
                return null;
            }
            throw error;
        }
        if (entryStat.isSymbolicLink() || !entryStat.isFile()) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch result path is not a regular file');
        }
        let opened: FileHandle;
        try {
            opened = await open(expectedPath, 'r');
        } catch (error) {
            if (isErrnoException(error) && error.code === 'ENOENT') {
                return null;
            }
            throw error;
        }
        try {
            const fdStat = await opened.stat({ bigint: true });
            if (!fdStat.isFile()) {
                throw new DesktopEngineHostProtocolError('search', 'PDF text batch result handle is not a regular file');
            }
            if (fdStat.dev !== entryStat.dev || fdStat.ino !== entryStat.ino) {
                throw new DesktopEngineHostProtocolError('search', 'PDF text batch result witness mismatch');
            }
            openedIdentity = {
                dev: fdStat.dev.toString(),
                ino: fdStat.ino.toString(),
            };
            handle = opened;
            return opened;
        } catch (error) {
            await opened.close().catch(() => undefined);
            throw error;
        }
    };

    const decodePageRecord = (rawRecord: unknown): IPageText => {
        const parsed = v.safeParse(PDF_TEXT_BATCH_PAGE_RECORD_SCHEMA, rawRecord, { abortEarly: true });
        if (!parsed.success) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch contained an invalid page record');
        }
        const page = parsed.output;
        if (
            (page.textUnavailable && (page.text !== '' || page.overBudget)) ||
            (page.incompleteText && (!page.text.trim() || page.overBudget))
        ) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch contained contradictory page status');
        }
        if (sawOverBudget) {
            throw new DesktopEngineHostProtocolError('search', 'PDF text batch contained records after overBudget marker');
        }
        const inBounds =
            page.pageNumber > batchLastPage &&
            page.pageNumber >= bounds.sliceFirstPage &&
            page.pageNumber <= bounds.sliceLastPage &&
            (bounds.sliceAllowedPages === null || bounds.sliceAllowedPages.has(page.pageNumber));
        if (!inBounds) {
            throw new DesktopEngineHostProtocolError('search', `PDF text batch page ${page.pageNumber} is out of bounds`);
        }
        if (page.overBudget !== true) {
            const textBytes = Buffer.byteLength(page.text, 'utf8');
            if (bounds.maxPageBytes !== undefined && textBytes > bounds.maxPageBytes) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    `PDF text batch page ${page.pageNumber} exceeded authorized maxPageBytes (${textBytes} > ${bounds.maxPageBytes})`,
                );
            }
            emittedTextBytes += textBytes;
            if (bounds.maxTotalTextBytes !== undefined && emittedTextBytes > bounds.maxTotalTextBytes) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    `PDF text batch exceeded authorized maxTotalTextBytes (${emittedTextBytes} > ${bounds.maxTotalTextBytes})`,
                );
            }
        }
        seenRecords += 1;
        if (Number.isFinite(bounds.sliceExpectedCount) && seenRecords > bounds.sliceExpectedCount) {
            throw new DesktopEngineHostProtocolError(
                'search',
                `PDF text batch record count (${seenRecords}) exceeds slice limit (${bounds.sliceExpectedCount})`,
            );
        }
        batchLastPage = page.pageNumber;
        if (page.overBudget === true) {
            sawOverBudget = true;
        }
        return {
            pageNumber: page.pageNumber,
            text: page.text,
            ...(page.overBudget === true ? { overBudget: true as const } : {}),
            ...(page.textUnavailable === true ? { textUnavailable: true as const } : {}),
            ...(page.incompleteText === true ? { incompleteText: true as const } : {}),
        };
    };

    const readRecordsUpTo = async (activeHandle: FileHandle, limitBytes: number, allowIncomplete: boolean): Promise<IPageText[]> => {
        const pages: IPageText[] = [];
        while (position < limitBytes) {
            if (position + 4 > limitBytes) {
                if (allowIncomplete) {
                    break;
                }
                throw new DesktopEngineHostProtocolError('search', 'Truncated PDF text batch record header');
            }
            const headerRead = await readExactRange(activeHandle, header, position);
            if (headerRead < 4) {
                if (allowIncomplete) {
                    break;
                }
                throw new DesktopEngineHostProtocolError('search', 'Truncated PDF text batch record header');
            }
            const payloadLength = header.readUInt32LE(0);
            if (payloadLength > limitBytes - (position + 4)) {
                if (allowIncomplete) {
                    if (position + 4 + payloadLength > maxResultBytes) {
                        throw new DesktopEngineHostProtocolError('search', 'PDF text batch record length exceeds authorized byte bound');
                    }
                    break;
                }
                throw new DesktopEngineHostProtocolError('search', 'PDF text batch record length exceeds claimed file size');
            }
            const payload = Buffer.allocUnsafe(payloadLength);
            const payloadRead = await readExactRange(activeHandle, payload, position + 4);
            if (payloadRead < payloadLength) {
                if (allowIncomplete) {
                    break;
                }
                throw new DesktopEngineHostProtocolError('search', 'Truncated PDF text batch record payload');
            }
            position += 4 + payloadLength;
            let parsedJson: unknown;
            try {
                parsedJson = JSON.parse(payload.toString('utf8')) as unknown;
            } catch {
                throw new DesktopEngineHostProtocolError('search', 'Malformed JSON in PDF text batch record');
            }
            pages.push(decodePageRecord(parsedJson));
        }
        return pages;
    };

    return {
        async readUpTo(targetBytes: number): Promise<IPageText[]> {
            if (closed) {
                return [];
            }
            if (!Number.isSafeInteger(targetBytes) || targetBytes < 0 || targetBytes > maxResultBytes) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    `PDF text worker reported an out-of-bounds progress byte count (${targetBytes} > ${maxResultBytes})`,
                );
            }
            if (targetBytes < highestTargetBytes) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    `PDF text worker reported a decreasing progress byte count (${targetBytes} < ${highestTargetBytes})`,
                );
            }
            highestTargetBytes = targetBytes;
            if (targetBytes <= position) {
                return [];
            }
            const activeHandle = await ensureOpened();
            if (activeHandle === null || closed) {
                return [];
            }
            const records = await readRecordsUpTo(activeHandle, targetBytes, true);
            // Hold terminal `overBudget` markers until `finish()` verifies the batch witness
            // so a consumer budget stop can never commit an unwitnessed truncated index.
            const livePages: IPageText[] = [];
            for (const page of records) {
                if (page.overBudget === true) {
                    deferredOverBudgetPage = page;
                } else {
                    livePages.push(page);
                }
            }
            return livePages;
        },
        async finish(result: IPdfTextWorkerExtractResult): Promise<IAuthorizedPdfTextExtractFinishResult> {
            if (result.resultPath !== expectedPath) {
                throw new DesktopEngineHostProtocolError('search', 'PDF text worker returned an unauthorized result path');
            }
            if (!Number.isSafeInteger(result.resultBytes) || result.resultBytes < 0 || result.resultBytes > maxResultBytes) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    `PDF text worker returned an out-of-bounds result length (${result.resultBytes} > ${maxResultBytes})`,
                );
            }
            const minRequiredBytes = Math.max(position, highestTargetBytes);
            if (result.resultBytes < minRequiredBytes) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    'PDF text worker returned a result length smaller than reported bytes written',
                );
            }
            if (Number.isFinite(bounds.sliceExpectedCount) && result.recordCount > bounds.sliceExpectedCount) {
                throw new DesktopEngineHostProtocolError(
                    'search',
                    `PDF text batch record count (${result.recordCount}) exceeds slice limit (${bounds.sliceExpectedCount})`,
                );
            }
            try {
                const entryStat = await lstat(expectedPath, { bigint: true });
                if (entryStat.isSymbolicLink() || !entryStat.isFile()) {
                    throw new DesktopEngineHostProtocolError('search', 'PDF text batch result path is not a regular file');
                }
                if (handle === null) {
                    handle = await open(expectedPath, 'r');
                }
                const fdStat = await handle.stat({ bigint: true });
                if (!fdStat.isFile()) {
                    throw new DesktopEngineHostProtocolError('search', 'PDF text batch result handle is not a regular file');
                }
                const actualDev = fdStat.dev.toString();
                const actualIno = fdStat.ino.toString();
                if (fdStat.dev !== entryStat.dev || fdStat.ino !== entryStat.ino) {
                    throw new DesktopEngineHostProtocolError('search', 'PDF text batch result witness mismatch');
                }
                if (openedIdentity !== null && (actualDev !== openedIdentity.dev || actualIno !== openedIdentity.ino)) {
                    throw new DesktopEngineHostProtocolError('search', 'PDF text batch result witness mismatch');
                }
                const actualIdentity: IFileIdentity = {
                    dev: actualDev,
                    ino: actualIno,
                    size: fdStat.size.toString(),
                    mtimeNs: fdStat.mtimeNs.toString(),
                };
                if (!isSameFileIdentity(actualIdentity, result.resultIdentity) || fdStat.size !== BigInt(result.resultBytes)) {
                    throw new DesktopEngineHostProtocolError('search', 'PDF text batch result witness mismatch');
                }
                if (fdStat.size > BigInt(maxResultBytes)) {
                    throw new DesktopEngineHostProtocolError('search', 'PDF text batch result exceeds authorized byte bound');
                }
                const trailingPages = await readRecordsUpTo(handle, result.resultBytes, false);
                if (seenRecords !== result.recordCount) {
                    throw new DesktopEngineHostProtocolError(
                        'search',
                        `PDF text batch record count mismatch (expected ${result.recordCount}, saw ${seenRecords})`,
                    );
                }
                const remainingPages = deferredOverBudgetPage !== null ? [deferredOverBudgetPage, ...trailingPages] : trailingPages;
                deferredOverBudgetPage = null;
                return {
                    remainingPages,
                    lastPageNumber: batchLastPage,
                    sawOverBudget,
                    recordCount: seenRecords,
                    totalTextBytes: emittedTextBytes,
                };
            } finally {
                await close();
            }
        },
        close,
    };
}

export async function readAuthorizedPdfTextExtractBatch(
    expectedPath: string,
    maxResultBytes: number,
    result: IPdfTextWorkerExtractResult,
    bounds: IAuthorizedPdfTextExtractBounds,
): Promise<{ pages: Array<IPageText | undefined>; lastPageNumber: number; sawOverBudget: boolean }> {
    const reader = createAuthorizedPdfTextExtractReader(expectedPath, maxResultBytes, bounds);
    try {
        const finished = await reader.finish(result);
        return {
            pages: finished.remainingPages,
            lastPageNumber: finished.lastPageNumber,
            sawOverBudget: finished.sawOverBudget,
        };
    } finally {
        await reader.close();
    }
}

export async function readAuthorizedPdfTextOcrProbeBatch(
    expectedPath: string,
    maxResultBytes: number,
    result: IPdfTextWorkerOcrProbeResult,
    bounds: {
        firstPage: number;
        lastPage: number;
    },
): Promise<{ entries: Array<[number, TPdfPageTextResult]>; warnings: string[] }> {
    const maxPages = Math.max(0, bounds.lastPage - bounds.firstPage + 1);
    if (result.entryCount > maxPages) {
        throw new DesktopEngineHostProtocolError(
            'search',
            `PDF OCR probe entry count (${result.entryCount}) exceeds batch page count (${maxPages})`,
        );
    }
    const entries: Array<[number, TPdfPageTextResult]> = [];
    const warnings: string[] = [];

    await readAuthorizedBatchRecords(
        expectedPath,
        maxResultBytes,
        result.resultPath,
        result.resultBytes,
        result.resultIdentity,
        result.entryCount + result.warningCount,
        (rawRecord) => {
            const parsed = v.safeParse(PDF_TEXT_OCR_PROBE_BATCH_RECORD_SCHEMA, rawRecord, { abortEarly: true });
            if (!parsed.success) {
                throw new DesktopEngineHostProtocolError('search', 'PDF OCR probe batch contained an invalid record');
            }
            if (parsed.output.kind === 'warning') {
                warnings.push(parsed.output.message);
                return;
            }
            const { pageNumber, result: pageResult } = parsed.output;
            if (pageNumber < bounds.firstPage || pageNumber > bounds.lastPage) {
                throw new DesktopEngineHostProtocolError('search', `PDF OCR probe page ${pageNumber} is out of bounds`);
            }
            entries.push([pageNumber, pageResult]);
        },
    );

    if (entries.length !== result.entryCount || warnings.length !== result.warningCount) {
        throw new DesktopEngineHostProtocolError('search', 'PDF OCR probe batch record breakdown mismatch');
    }

    return { entries, warnings };
}

export async function readAuthorizedPdfTextAppendedBoxesBatch(
    expectedPath: string,
    maxResultBytes: number,
    result: IPdfTextWorkerAppendedBoxesResult,
    allowedPages: ReadonlySet<number>,
): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    if (result.pageCount > allowedPages.size) {
        throw new DesktopEngineHostProtocolError(
            'search',
            `PDF appended text-box page count (${result.pageCount}) exceeds requested page count (${allowedPages.size})`,
        );
    }
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    await readAuthorizedBatchRecords(
        expectedPath,
        maxResultBytes,
        result.resultPath,
        result.resultBytes,
        result.resultIdentity,
        result.pageCount,
        (rawRecord) => {
            const parsed = v.safeParse(PDF_TEXT_APPENDED_BOXES_BATCH_RECORD_SCHEMA, rawRecord, { abortEarly: true });
            if (!parsed.success) {
                throw new DesktopEngineHostProtocolError('search', 'PDF appended text-box batch contained an invalid record');
            }
            const { pageNumber, boxes } = parsed.output;
            if (!allowedPages.has(pageNumber) || boxesByPage.has(pageNumber)) {
                throw new DesktopEngineHostProtocolError('search', `PDF appended text-box page ${pageNumber} is unexpected or duplicate`);
            }
            boxesByPage.set(pageNumber, boxes);
        },
    );
    if (boxesByPage.size !== result.pageCount) {
        throw new DesktopEngineHostProtocolError('search', 'PDF appended text-box batch record count mismatch');
    }
    return boxesByPage;
}

/**
 * Streams appended-page text-box records into a bounded batch file, stopping
 * with `nextPage` once the byte cap is reached after at least one written
 * record (or skipping only a single oversized page).
 */
export async function writePdfTextAppendedBoxesBatch(
    outputPath: string,
    maxResultBytes: number,
    extract: (onPage: (pageNumber: number, boxes: TPdfOcrNormalizedBox[]) => boolean) => Promise<void>,
): Promise<{ witness: IPdfTextBatchWitness; nextPage?: number }> {
    const writer = createPdfTextBatchWriter(outputPath, maxResultBytes);
    let nextPage: number | undefined;
    try {
        await extract((pageNumber, boxes) => {
            const record: TPdfTextAppendedBoxesBatchRecord = { pageNumber, boxes };
            if (writer.tryWriteRecord(record)) {
                return true;
            }
            if (writer.getBytesWritten() > 0) {
                nextPage = pageNumber;
                return false;
            }
            return true;
        });
        const witness = writer.closeAndWitness();
        return {
            witness,
            ...(nextPage === undefined ? {} : { nextPage }),
        };
    } catch (writeError) {
        writer.abortAndCleanup();
        throw writeError;
    }
}
