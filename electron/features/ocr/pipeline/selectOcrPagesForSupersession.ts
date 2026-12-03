import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {IOcrPdfPageRequest, TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {probePdfjsOcrPageBatches, type IPdfjsOcrProbeBatch} from '@electron/features/search/public';
import {inspectPdfPageTextVisibility} from '@electron/pdf/inspectPdfPageTextVisibility';
import {groupContiguousPages} from '@electron/pdf/pdfTextPageBatching';
import {iterateOcrPageRanges} from '@ocr-core/ocrPageSelection';
import {selectOcrPagesByExistingText} from '@ocr-core/selectOcrPagesByExistingText';

const TEXT_PROBE_TIMEOUT_MS = 2 * 60 * 1000;
const TEXT_PROBE_MAX_OUTPUT_BYTES = 64 * 1024 * 1024;
const TEXT_PROBE_MAX_BATCH_PAGES = 256;

function buildProbeBatches(pageNumbers: readonly number[]): {orderedPages: number[]; batches: IPdfjsOcrProbeBatch[]} {
    const orderedPages = Array.from(new Set(pageNumbers)).sort((left, right) => left - right);
    const batches: IPdfjsOcrProbeBatch[] = [];
    for (const range of groupContiguousPages(orderedPages)) {
        const rangeLength = range.lastPage - range.firstPage + 1;
        for (const pageBatch of iterateOcrPageRanges(rangeLength, TEXT_PROBE_MAX_BATCH_PAGES)) {
            batches.push({
                firstPage: range.firstPage + pageBatch.firstPage - 1,
                lastPage: range.firstPage + pageBatch.lastPage - 1,
            });
        }
    }
    return {orderedPages, batches};
}

async function extractPageTextForClassification(input: {
    sourcePdfPath: string;
    pageNumbers: readonly number[];
    log: TWorkerLog;
    signal: AbortSignal;
}) {
    const warnings: string[] = [];
    const {orderedPages, batches} = buildProbeBatches(input.pageNumbers);
    const probeResults = await probePdfjsOcrPageBatches({
        pdfPath: input.sourcePdfPath,
        batches,
        timeoutMs: TEXT_PROBE_TIMEOUT_MS,
        maxOutputBytes: TEXT_PROBE_MAX_OUTPUT_BYTES,
        signal: input.signal,
        onWarning: (message) => {
            input.log('warn', message);
            warnings.push(message);
        },
    });

    const texts = new Map<number, string>();
    for (const pageNumber of orderedPages) {
        const result = probeResults.get(pageNumber);
        if (result?.status === 'available') {
            texts.set(pageNumber, result.text);
        }
    }

    return {
        texts,
        warnings,
    };
}

export async function selectOcrPagesForSupersession(input: {
    sourcePdfPath: string;
    pages: readonly IOcrPdfPageRequest[];
    supersessionPolicy: TOcrTextSupersessionPolicy;
    pdfPageOpsBinary?: string;
    tempDir: string;
    log: TWorkerLog;
    signal: AbortSignal;
}) {
    const warnings: string[] = [];
    const requestedPageNumbers = input.pages.map((page) => page.pageNumber);
    const visibilityAnalysis = await inspectPdfPageTextVisibility({
        pdfPath: input.sourcePdfPath,
        pageNumbers: requestedPageNumbers,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        tempDir: input.tempDir,
        signal: input.signal,
    });
    if (visibilityAnalysis.status === 'degraded') {
        input.log('warn', visibilityAnalysis.message);
        warnings.push(visibilityAnalysis.message);
    }
    const textProbe = await extractPageTextForClassification({
        sourcePdfPath: input.sourcePdfPath,
        pageNumbers: requestedPageNumbers,
        log: input.log,
        signal: input.signal,
    });
    warnings.push(...textProbe.warnings);

    const selection = selectOcrPagesByExistingText({
        pages: input.pages,
        supersessionPolicy: input.supersessionPolicy,
        visibility: visibilityAnalysis.visibility,
        texts: textProbe.texts,
        log: input.log,
    });
    return {
        pages: selection.pages,
        warnings: [...warnings, ...selection.warnings],
        diagnostics: selection.diagnostics,
    };
}
