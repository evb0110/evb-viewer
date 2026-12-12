import { readFile } from 'node:fs/promises';
import { parentPort, workerData } from 'worker_threads';
import { isRecord } from '@contracts/runtimeGuards';
import { getErrorMessage } from '@electron/utils/error';
import { createWorkerTaskErrorFrame } from '@electron/utils/workerTask';
import {
    extractPdfAppendedPageTextBoxes,
    extractPdfPageTexts,
    probePdfOcrPageBatchInWorker,
    type TExtractPdfPageTextPurpose,
} from '@electron/features/search/pdfTextExtraction';
import {
    createPdfTextBatchWriter,
    PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES,
    writePdfTextAppendedBoxesBatch,
    type TPdfTextOcrProbeBatchRecord,
} from '@electron/features/search/pdfTextWorkerProtocol';

const DEFAULT_WORKER_MAX_PAGE_BYTES = 4 * 1024 * 1024;
const DEFAULT_WORKER_MAX_BATCH_BYTES = 32 * 1024 * 1024;

function optionalPage(value: unknown) {
    return typeof value === 'number' && Number.isInteger(value) && value >= 1 ? value : undefined;
}

function positiveInteger(value: unknown) {
    return typeof value === 'number' && Number.isInteger(value) && value >= 1 ? value : undefined;
}

function optionalPageNumbers(value: unknown): number[] | undefined {
    if (!Array.isArray(value)) {
        return undefined;
    }
    const pages: number[] = [];
    for (const entry of value) {
        const pageNumber = positiveInteger(entry);
        if (pageNumber === undefined) {
            throw new Error('Invalid pageNumbers entry in PDF text worker payload');
        }
        pages.push(pageNumber);
    }
    return pages;
}

function resolveWorkerPurpose(value: unknown, visiblePageOnly: boolean): TExtractPdfPageTextPurpose {
    if (value === 'catalog' || value === 'visible-search') {
        return value;
    }
    if (value !== undefined) {
        throw new Error(`Unsupported PDF text worker purpose: ${String(value)}`);
    }
    return visiblePageOnly ? 'visible-search' : 'catalog';
}

function optionalNonEmptyString(value: unknown): string | undefined {
    return typeof value === 'string' && value.length > 0 ? value : undefined;
}

async function run() {
    if (!parentPort || !isRecord(workerData) || typeof workerData.pdfPath !== 'string') {
        throw new Error('Invalid PDF text worker payload');
    }
    const port = parentPort;
    const pageOpsWasmPath = optionalNonEmptyString(workerData.pageOpsWasmPath);
    const pageOpsWasmIdentity = optionalNonEmptyString(workerData.pageOpsWasmIdentity);
    const pageOpsWasmSha256 = optionalNonEmptyString(workerData.pageOpsWasmSha256);
    const wasmOptions = {
        ...(pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath }),
        ...(pageOpsWasmIdentity === undefined ? {} : { pageOpsWasmIdentity }),
        ...(pageOpsWasmSha256 === undefined ? {} : { pageOpsWasmSha256 }),
    };
    const outputPath = workerData.outputPath;
    if (typeof outputPath !== 'string' || outputPath.length === 0) {
        throw new Error('PDF text worker payload has no outputPath');
    }
    try {
        if (workerData.op === 'probe-ocr-batch') {
            const firstPage = positiveInteger(workerData.firstPage);
            const lastPage = positiveInteger(workerData.lastPage);
            const maxOutputBytes = positiveInteger(workerData.maxOutputBytes);
            if (firstPage === undefined || lastPage === undefined || lastPage < firstPage || maxOutputBytes === undefined) {
                throw new Error('Invalid OCR text probe worker payload');
            }
            const maxResultBytes = positiveInteger(workerData.maxResultBytes) ?? maxOutputBytes * 2 + PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES;
            const data = await probePdfOcrPageBatchInWorker({
                pdfPath: workerData.pdfPath,
                ...wasmOptions,
                firstPage,
                lastPage,
                maxOutputBytes,
            });
            const writer = createPdfTextBatchWriter(outputPath, maxResultBytes);
            try {
                for (const [pageNumber, result] of data.entries) {
                    const record: TPdfTextOcrProbeBatchRecord = {
                        kind: 'entry',
                        pageNumber,
                        result,
                    };
                    writer.writeRecord(record);
                }
                for (const message of data.warnings) {
                    const record: TPdfTextOcrProbeBatchRecord = {
                        kind: 'warning',
                        message,
                    };
                    writer.writeRecord(record);
                }
                const witness = writer.closeAndWitness();
                port.postMessage({
                    type: 'result',
                    ok: true,
                    data: {
                        resultPath: witness.resultPath,
                        resultBytes: witness.resultBytes,
                        resultIdentity: witness.resultIdentity,
                        entryCount: data.entries.length,
                        warningCount: data.warnings.length,
                    },
                });
            } catch (writeError) {
                writer.abortAndCleanup();
                throw writeError;
            }
            return;
        }
        if (workerData.op === 'extract-appended-text-boxes') {
            const pageNumbers = optionalPageNumbers(workerData.pageNumbers);
            if (!pageNumbers || pageNumbers.length === 0) {
                throw new Error('Invalid appended text-box worker payload');
            }
            const incrementPath =
                typeof workerData.incrementPath === 'string' && workerData.incrementPath.length > 0 ? workerData.incrementPath : undefined;
            const maxResultBytes = positiveInteger(workerData.maxResultBytes) ?? DEFAULT_WORKER_MAX_BATCH_BYTES;
            const increment = incrementPath === undefined ? new Uint8Array(0) : await readFile(incrementPath);
            const { witness, nextPage } = await writePdfTextAppendedBoxesBatch(outputPath, maxResultBytes, async (onPage) => {
                await extractPdfAppendedPageTextBoxes({
                    pdfPath: workerData.pdfPath,
                    ...wasmOptions,
                    increment,
                    pageNumbers,
                    onPage,
                });
            });
            port.postMessage({
                type: 'result',
                ok: true,
                data: {
                    resultPath: witness.resultPath,
                    resultBytes: witness.resultBytes,
                    resultIdentity: witness.resultIdentity,
                    pageCount: witness.recordCount,
                    ...(nextPage === undefined ? {} : { nextPage }),
                },
            });
            return;
        }
        const firstPage = optionalPage(workerData.firstPage);
        const lastPage = optionalPage(workerData.lastPage);
        const pageNumbers = optionalPageNumbers(workerData.pageNumbers);
        const visiblePageOnly = workerData.visiblePageOnly === true;
        const purpose = resolveWorkerPurpose(workerData.purpose, visiblePageOnly);
        const maxPageBytes = positiveInteger(workerData.maxPageBytes) ?? DEFAULT_WORKER_MAX_PAGE_BYTES;
        const maxBatchBytes = positiveInteger(workerData.maxBatchBytes) ?? Math.max(DEFAULT_WORKER_MAX_BATCH_BYTES, maxPageBytes);
        const maxTotalTextBytes =
            typeof workerData.maxTotalTextBytes === 'number' &&
            Number.isInteger(workerData.maxTotalTextBytes) &&
            workerData.maxTotalTextBytes >= 0
                ? workerData.maxTotalTextBytes
                : undefined;
        const maxResultBytes =
            positiveInteger(workerData.maxResultBytes) ?? Math.max(maxBatchBytes, maxPageBytes) * 2 + PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES;
        const writer = createPdfTextBatchWriter(outputPath, maxResultBytes);
        try {
            const extractResult = await extractPdfPageTexts(
                workerData.pdfPath,
                {
                    ...(firstPage === undefined ? {} : { firstPage }),
                    ...(lastPage === undefined ? {} : { lastPage }),
                },
                (page) => {
                    writer.writeRecord(page);
                    port.postMessage({
                        type: 'progress',
                        pageNumber: page.pageNumber,
                        bytesWritten: writer.getBytesWritten(),
                    });
                },
                undefined,
                {
                    visiblePageOnly: purpose === 'visible-search',
                    purpose,
                    ...(pageNumbers === undefined ? {} : { pageNumbers }),
                    maxPageBytes,
                    maxBatchBytes,
                    ...(maxTotalTextBytes === undefined ? {} : { maxTotalTextBytes }),
                    ...wasmOptions,
                },
            );
            const witness = writer.closeAndWitness();
            port.postMessage({
                type: 'result',
                ok: true,
                data: {
                    resultPath: witness.resultPath,
                    resultBytes: witness.resultBytes,
                    resultIdentity: witness.resultIdentity,
                    recordCount: witness.recordCount,
                    batchLimitReached: extractResult.batchLimitReached,
                    ...(extractResult.nextPage === undefined ? {} : { nextPage: extractResult.nextPage }),
                },
            });
        } catch (extractError) {
            writer.abortAndCleanup();
            throw extractError;
        }
    } catch (error) {
        port.postMessage({
            type: 'result',
            ok: false,
            error: getErrorMessage(error),
            errorFrame: createWorkerTaskErrorFrame(error, { source: 'search:pdf-text-worker' }),
        });
    }
}

await run();
