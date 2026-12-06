import {parentPort, workerData} from 'worker_threads';
import {isRecord} from '@contracts/runtimeGuards';
import {getErrorMessage} from '@electron/utils/error';
import {createWorkerTaskErrorFrame} from '@electron/utils/workerTask';
import {
    extractPdfjsPageTexts,
    probePdfjsOcrPageBatchInWorker,
    type TExtractPdfjsPageTextPurpose,
} from '@electron/features/search/pdfjsPageTexts';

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

function resolveWorkerPurpose(value: unknown, visiblePageOnly: boolean): TExtractPdfjsPageTextPurpose {
    if (value === 'catalog' || value === 'visible-search') {
        return value;
    }
    if (value !== undefined) {
        throw new Error(`Unsupported PDF text worker purpose: ${String(value)}`);
    }
    return visiblePageOnly ? 'visible-search' : 'catalog';
}

async function run() {
    if (!parentPort || !isRecord(workerData) || typeof workerData.pdfPath !== 'string') {
        throw new Error('Invalid PDF text worker payload');
    }
    const port = parentPort;
    // The main process resolves the PDF.js snapshot once and passes it here, so
    // this bundle never guesses an asset location from cwd or its own path.
    const pdfjsAssetRoot = workerData.pdfjsAssetRoot;
    if (typeof pdfjsAssetRoot !== 'string' || pdfjsAssetRoot.length === 0) {
        throw new Error('PDF text worker payload has no pdfjsAssetRoot');
    }
    try {
        if (workerData.op === 'probe-ocr-batch') {
            const firstPage = positiveInteger(workerData.firstPage);
            const lastPage = positiveInteger(workerData.lastPage);
            const maxOutputBytes = positiveInteger(workerData.maxOutputBytes);
            if (firstPage === undefined || lastPage === undefined || lastPage < firstPage || maxOutputBytes === undefined) {
                throw new Error('Invalid OCR text probe worker payload');
            }
            const data = await probePdfjsOcrPageBatchInWorker({
                pdfPath: workerData.pdfPath,
                pdfjsAssetRoot,
                firstPage,
                lastPage,
                maxOutputBytes,
            });
            port.postMessage({
                type: 'result',
                ok: true,
                data,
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
        const extractResult = await extractPdfjsPageTexts(
            workerData.pdfPath,
            {
                ...(firstPage === undefined ? {} : {firstPage}),
                ...(lastPage === undefined ? {} : {lastPage}),
            },
            (page) =>
                port.postMessage({
                    type: 'page',
                    page,
                }),
            undefined,
            {
                visiblePageOnly: purpose === 'visible-search',
                purpose,
                ...(pageNumbers === undefined ? {} : {pageNumbers}),
                maxPageBytes,
                maxBatchBytes,
                pdfjsAssetRoot,
            },
        );
        port.postMessage({
            type: 'result',
            ok: true,
            ...(extractResult.batchLimitReached
                ? {
                      data: {
                          batchLimitReached: true,
                          ...(extractResult.nextPage === undefined ? {} : {nextPage: extractResult.nextPage}),
                      },
                  }
                : {}),
        });
    } catch (error) {
        port.postMessage({
            type: 'result',
            ok: false,
            error: getErrorMessage(error),
            errorFrame: createWorkerTaskErrorFrame(error, {source: 'search:pdf-text-worker'}),
        });
    }
}

await run();
