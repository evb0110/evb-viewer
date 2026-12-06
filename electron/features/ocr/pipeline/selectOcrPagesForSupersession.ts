import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import type {IOcrPdfPageRequest, TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {extractPdfjsAppendedPageTextBoxes, probePdfjsOcrPageBatches, type IPdfjsOcrProbeBatch} from '@electron/features/search/public';
import {getBundledPdfjsSnapshot} from '@electron/pdf/pdfjsAssets';
import {inspectPdfPageTextVisibility, readEvbOcrStripIncrement} from '@electron/pdf/inspectPdfPageTextVisibility';
import {groupContiguousPages} from '@electron/pdf/pdfTextPageBatching';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {iterateOcrPageRanges} from '@ocr-core/ocrPageSelection';
import {classifyOcrPageText, shouldOcrClassifiedPage} from '@ocr-core/pageTextClassifier';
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

async function extractPaintedTextBoxesForHybridPages(input: {
    sourcePdfPath: string;
    pageNumbers: readonly number[];
    log: TWorkerLog;
    signal: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    if (input.pageNumbers.length === 0) {
        return new Map();
    }
    try {
        return await extractPdfjsAppendedPageTextBoxes({
            pdfPath: input.sourcePdfPath,
            pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
            increment: new Uint8Array(0),
            pageNumbers: input.pageNumbers,
            signal: input.signal,
        });
    } catch (err) {
        if (isAbortError(err) || input.signal.aborted) {
            throw err;
        }
        input.log('warn', `Painted-text box probe failed for hybrid pages: ${getErrorMessage(err)}`);
        return new Map();
    }
}

/**
 * Probes painted text boxes for repeat hybrid pages (`evbOcrLayer && paintedText`)
 * by overlaying a tiny stripped incremental revision onto `sourcePdfPath` via
 * Search's zero-copy PDF.js range transport, so prior EVB and foreign hidden
 * text are omitted before boxes are extracted.
 */
async function extractPaintedTextBoxesForRepeatHybridPages(input: {
    sourcePdfPath: string;
    pageNumbers: readonly number[];
    pdfPageOpsBinary: string | undefined;
    log: TWorkerLog;
    signal: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    if (input.pageNumbers.length === 0) {
        return new Map();
    }
    const increment = await readEvbOcrStripIncrement({
        pdfPath: input.sourcePdfPath,
        pageNumbers: input.pageNumbers,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        signal: input.signal,
    });
    if (increment === null || increment.byteLength === 0) {
        return new Map();
    }
    try {
        return await extractPdfjsAppendedPageTextBoxes({
            pdfPath: input.sourcePdfPath,
            pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
            increment,
            pageNumbers: input.pageNumbers,
            signal: input.signal,
        });
    } catch (err) {
        if (isAbortError(err) || input.signal.aborted) {
            throw err;
        }
        input.log('warn', `Stripped painted-text box probe failed for repeat hybrid pages: ${getErrorMessage(err)}`);
        return new Map();
    }
}

export async function selectOcrPagesForSupersession(input: {
    sourcePdfPath: string;
    pages: readonly IOcrPdfPageRequest[];
    supersessionPolicy: TOcrTextSupersessionPolicy;
    pdfPageOpsBinary?: string;
    log: TWorkerLog;
    signal: AbortSignal;
}) {
    const warnings: string[] = [];
    const requestedPageNumbers = input.pages.map((page) => page.pageNumber);
    const visibilityAnalysis = await inspectPdfPageTextVisibility({
        pdfPath: input.sourcePdfPath,
        pageNumbers: requestedPageNumbers,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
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

    // Candidate hybrid pages need painted-text suppression boxes: fresh pages
    // have no EVB layer and probe directly via PDF.js, while repeat hybrid
    // pages probe an EVB-stripped view so prior EVB text cannot hide
    // overlapping painted folios. Failed probes stay absent and fail closed.
    const freshHybridPageNumbers: number[] = [];
    const repeatHybridPageNumbers: number[] = [];
    for (const page of input.pages) {
        const pageVisibility = visibilityAnalysis.visibility.get(page.pageNumber);
        const extractedText = textProbe.texts.get(page.pageNumber);
        if (extractedText === undefined || pageVisibility?.paintedText !== true || pageVisibility.unsupported !== null) {
            continue;
        }
        const classification = classifyOcrPageText({
            extractedText,
            visibility: pageVisibility,
            languages: [...page.languages],
        });
        if (!shouldOcrClassifiedPage(classification, input.supersessionPolicy)) {
            continue;
        }
        if (pageVisibility.evbOcrLayer) {
            repeatHybridPageNumbers.push(page.pageNumber);
        } else {
            freshHybridPageNumbers.push(page.pageNumber);
        }
    }
    const rawPaintedBoxes = await extractPaintedTextBoxesForHybridPages({
        sourcePdfPath: input.sourcePdfPath,
        pageNumbers: freshHybridPageNumbers,
        log: input.log,
        signal: input.signal,
    });
    const repeatPaintedBoxes = await extractPaintedTextBoxesForRepeatHybridPages({
        sourcePdfPath: input.sourcePdfPath,
        pageNumbers: repeatHybridPageNumbers,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        log: input.log,
        signal: input.signal,
    });
    for (const [pageNumber, boxes] of repeatPaintedBoxes) {
        rawPaintedBoxes.set(pageNumber, boxes);
    }
    const selection = selectOcrPagesByExistingText({
        pages: input.pages,
        supersessionPolicy: input.supersessionPolicy,
        visibility: visibilityAnalysis.visibility,
        texts: textProbe.texts,
        textBoxes: rawPaintedBoxes,
        log: input.log,
    });
    return {
        pages: selection.pages,
        warnings: [...warnings, ...selection.warnings],
        diagnostics: selection.diagnostics,
    };
}
