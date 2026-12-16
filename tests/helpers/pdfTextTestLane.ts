import { EventEmitter } from 'node:events';
import { readFile } from 'node:fs/promises';
import { setPdfTextLaneFactoryForTests, type TPdfTextLaneFactory } from '@electron/features/search/pdfPageTexts';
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
import type { IDesktopEngineLane } from '@electron/utils/desktopEngineHostClient';
import { getErrorMessage } from '@electron/utils/error';
import { createWorkerTaskErrorFrame } from '@electron/utils/workerTask';

const DEFAULT_WORKER_MAX_PAGE_BYTES = 4 * 1024 * 1024;
const DEFAULT_WORKER_MAX_BATCH_BYTES = 32 * 1024 * 1024;

function optionalPage(value: unknown): number | undefined {
    return typeof value === 'number' && Number.isInteger(value) && value >= 1 ? value : undefined;
}

function optionalPageNumbers(value: unknown): number[] | undefined {
    if (!Array.isArray(value)) {
        return undefined;
    }
    const pages: number[] = [];
    for (const entry of value) {
        const pageNumber = optionalPage(entry);
        if (pageNumber === undefined) {
            throw new Error('Invalid pageNumbers entry in PDF text test lane payload');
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

export function createInProcessPdfTextLaneFactory(): TPdfTextLaneFactory {
    let nextLaneId = 1;
    return (start, options): IDesktopEngineLane => {
        const laneId = nextLaneId++;
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;

        const finishExit = (code: number) => {
            if (exited) {
                return;
            }
            exited = true;
            exitDeferred.resolve(code);
            emitter.emit('exit', code);
        };

        const lane: IDesktopEngineLane = {
            id: laneId,
            family: 'page-ops',
            kind: start.kind,
            ready: Promise.resolve({}),
            failure: undefined,
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage() {},
            cancel() {},
            async terminate() {
                finishExit(0);
                return exitDeferred.promise;
            },
            on(event, listener) {
                emitter.on(event, listener);
                return lane;
            },
            once(event, listener) {
                emitter.once(event, listener);
                return lane;
            },
            off(event, listener) {
                emitter.off(event, listener);
                return lane;
            },
            removeAllListeners(event) {
                emitter.removeAllListeners(event);
                return lane;
            },
        };

        const wd = (start.workerData ?? {}) as Record<string, unknown>;
        queueMicrotask(() => {
            void (async () => {
                if (exited || options?.signal?.aborted) {
                    return;
                }
                try {
                    const pdfPath = wd.pdfPath;
                    const outputPath = wd.outputPath;
                    if (typeof pdfPath !== 'string' || typeof outputPath !== 'string' || outputPath.length === 0) {
                        throw new Error('Invalid PDF text test lane payload');
                    }
                    const pageOpsWasmPath = optionalNonEmptyString(wd.pageOpsWasmPath);
                    const pageOpsWasmIdentity = optionalNonEmptyString(wd.pageOpsWasmIdentity);
                    const pageOpsWasmSha256 = optionalNonEmptyString(wd.pageOpsWasmSha256);
                    const wasmOptions = {
                        ...(pageOpsWasmPath === undefined ? {} : { pageOpsWasmPath }),
                        ...(pageOpsWasmIdentity === undefined ? {} : { pageOpsWasmIdentity }),
                        ...(pageOpsWasmSha256 === undefined ? {} : { pageOpsWasmSha256 }),
                    };

                    if (wd.op === 'probe-ocr-batch') {
                        const firstPage = optionalPage(wd.firstPage);
                        const lastPage = optionalPage(wd.lastPage);
                        const maxOutputBytes = optionalPage(wd.maxOutputBytes);
                        if (firstPage === undefined || lastPage === undefined || lastPage < firstPage || maxOutputBytes === undefined) {
                            throw new Error('Invalid OCR text probe test lane payload');
                        }
                        const maxResultBytes =
                            optionalPage(wd.maxResultBytes) ?? maxOutputBytes * 2 + PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES;
                        const data = await probePdfOcrPageBatchInWorker({
                            pdfPath,
                            ...wasmOptions,
                            firstPage,
                            lastPage,
                            maxOutputBytes,
                            ...(options?.signal === undefined ? {} : { signal: options.signal }),
                        });
                        if (exited || options?.signal?.aborted) {
                            return;
                        }
                        const writer = createPdfTextBatchWriter(outputPath, maxResultBytes);
                        try {
                            for (const [pageNumber, result] of data.entries) {
                                const record: TPdfTextOcrProbeBatchRecord = { kind: 'entry', pageNumber, result };
                                writer.writeRecord(record);
                            }
                            for (const message of data.warnings) {
                                const record: TPdfTextOcrProbeBatchRecord = { kind: 'warning', message };
                                writer.writeRecord(record);
                            }
                            const witness = writer.closeAndWitness();
                            emitter.emit(
                                'message',
                                {
                                    type: 'result',
                                    ok: true,
                                    data: {
                                        resultPath: witness.resultPath,
                                        resultBytes: witness.resultBytes,
                                        resultIdentity: witness.resultIdentity,
                                        entryCount: data.entries.length,
                                        warningCount: data.warnings.length,
                                    },
                                },
                                {},
                            );
                        } catch (writeError) {
                            writer.abortAndCleanup();
                            throw writeError;
                        }
                        return;
                    }

                    if (wd.op === 'extract-appended-text-boxes') {
                        const pageNumbers = optionalPageNumbers(wd.pageNumbers);
                        if (!pageNumbers || pageNumbers.length === 0) {
                            throw new Error('Invalid appended text-box test lane payload');
                        }
                        const incrementPath = optionalNonEmptyString(wd.incrementPath);
                        const maxResultBytes = optionalPage(wd.maxResultBytes) ?? DEFAULT_WORKER_MAX_BATCH_BYTES;
                        const increment = incrementPath === undefined ? new Uint8Array(0) : await readFile(incrementPath);
                        if (exited || options?.signal?.aborted) {
                            return;
                        }
                        const { witness, nextPage } = await writePdfTextAppendedBoxesBatch(outputPath, maxResultBytes, async (onPage) => {
                            await extractPdfAppendedPageTextBoxes({
                                pdfPath,
                                ...wasmOptions,
                                increment,
                                pageNumbers,
                                onPage,
                                ...(options?.signal === undefined ? {} : { signal: options.signal }),
                            });
                        });
                        if (exited || options?.signal?.aborted) {
                            return;
                        }
                        emitter.emit(
                            'message',
                            {
                                type: 'result',
                                ok: true,
                                data: {
                                    resultPath: witness.resultPath,
                                    resultBytes: witness.resultBytes,
                                    resultIdentity: witness.resultIdentity,
                                    pageCount: witness.recordCount,
                                    ...(nextPage === undefined ? {} : { nextPage }),
                                },
                            },
                            {},
                        );
                        return;
                    }

                    const firstPage = optionalPage(wd.firstPage);
                    const lastPage = optionalPage(wd.lastPage);
                    const pageNumbers = optionalPageNumbers(wd.pageNumbers);
                    const visiblePageOnly = wd.visiblePageOnly === true;
                    const purpose = resolveWorkerPurpose(wd.purpose, visiblePageOnly);
                    const maxPageBytes = optionalPage(wd.maxPageBytes) ?? DEFAULT_WORKER_MAX_PAGE_BYTES;
                    const maxBatchBytes = optionalPage(wd.maxBatchBytes) ?? Math.max(DEFAULT_WORKER_MAX_BATCH_BYTES, maxPageBytes);
                    const maxTotalTextBytes =
                        typeof wd.maxTotalTextBytes === 'number' && Number.isInteger(wd.maxTotalTextBytes) && wd.maxTotalTextBytes >= 0
                            ? wd.maxTotalTextBytes
                            : undefined;
                    const maxResultBytes =
                        optionalPage(wd.maxResultBytes) ??
                        Math.max(maxBatchBytes, maxPageBytes) * 2 + PDF_TEXT_BATCH_FRAMING_OVERHEAD_BYTES;
                    const writer = createPdfTextBatchWriter(outputPath, maxResultBytes);
                    try {
                        const extractResult = await extractPdfPageTexts(
                            pdfPath,
                            {
                                ...(firstPage === undefined ? {} : { firstPage }),
                                ...(lastPage === undefined ? {} : { lastPage }),
                            },
                            (page) => {
                                if (exited || options?.signal?.aborted) {
                                    return;
                                }
                                writer.writeRecord(page);
                                emitter.emit(
                                    'message',
                                    { type: 'progress', pageNumber: page.pageNumber, bytesWritten: writer.getBytesWritten() },
                                    {},
                                );
                            },
                            options?.signal,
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
                        if (exited || options?.signal?.aborted) {
                            writer.abortAndCleanup();
                            return;
                        }
                        const witness = writer.closeAndWitness();
                        emitter.emit(
                            'message',
                            {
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
                            },
                            {},
                        );
                    } catch (extractError) {
                        writer.abortAndCleanup();
                        throw extractError;
                    }
                } catch (error) {
                    if (exited) {
                        return;
                    }
                    emitter.emit(
                        'message',
                        {
                            type: 'result',
                            ok: false,
                            error: getErrorMessage(error),
                            errorFrame: createWorkerTaskErrorFrame(error, { source: 'search:pdf-text-worker' }),
                        },
                        {},
                    );
                }
            })();
        });

        return lane;
    };
}

/**
 * Installs an in-process Node test lane for `pdf-text` extraction and OCR probe
 * batches when `electron.utilityProcess` is absent.
 */
export function installPdfTextTestLane(): () => void {
    setPdfTextLaneFactoryForTests(createInProcessPdfTextLaneFactory());
    return () => {
        setPdfTextLaneFactoryForTests(null);
    };
}
