import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import type {IOcrPdfPageRequest, TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {extractPdfAppendedPageTextBoxes, probePdfOcrPageBatches, type IPdfOcrProbeBatch} from '@electron/features/search/public';
import {
    openPdfPageTextVisibilitySession,
    type IPdfPageTextVisibilitySession,
    type TOcrPdfTextVisibilityAnalysis,
} from '@electron/pdf/inspectPdfPageTextVisibility';
import {groupContiguousPages} from '@electron/pdf/pdfTextPageBatching';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {iterateOcrPageRanges} from '@ocr-core/ocrPageSelection';
import {classifyOcrPageText, shouldOcrClassifiedPage} from '@ocr-core/pageTextClassifier';
import {selectOcrPagesByExistingText} from '@ocr-core/selectOcrPagesByExistingText';

const TEXT_PROBE_TIMEOUT_MS = 2 * 60 * 1000;
const TEXT_PROBE_MAX_OUTPUT_BYTES = 64 * 1024 * 1024;
const TEXT_PROBE_MAX_BATCH_PAGES = 256;

function buildProbeBatches(pageNumbers: readonly number[]): {orderedPages: number[]; batches: IPdfOcrProbeBatch[]} {
    const orderedPages = Array.from(new Set(pageNumbers)).sort((left, right) => left - right);
    const batches: IPdfOcrProbeBatch[] = [];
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
    const probeResults = await probePdfOcrPageBatches({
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

const VISIBILITY_MAX_BATCH_PAGES = 256;

async function inspectVisibilityWithSession(
    session: IPdfPageTextVisibilitySession,
    pageNumbers: readonly number[],
    signal: AbortSignal,
): Promise<TOcrPdfTextVisibilityAnalysis> {
    const uniquePages = [...new Set(pageNumbers)];
    if (uniquePages.length <= VISIBILITY_MAX_BATCH_PAGES) {
        return session.inspectPages(uniquePages, signal);
    }
    const visibility = new Map<number, import('@contracts/pdfOcrTextVisibility').IPdfOcrPageTextVisibility>();
    let firstDegraded: Extract<TOcrPdfTextVisibilityAnalysis, {status: 'degraded'}> | null = null;
    for (let offset = 0; offset < uniquePages.length; offset += VISIBILITY_MAX_BATCH_PAGES) {
        const batchPages = uniquePages.slice(offset, offset + VISIBILITY_MAX_BATCH_PAGES);
        const batch = await session.inspectPages(batchPages, signal);
        for (const [pageNumber, pageVisibility] of batch.visibility) {
            visibility.set(pageNumber, pageVisibility);
        }
        if (batch.status === 'degraded') {
            firstDegraded ??= batch;
            if (batch.reason === 'document-unreadable' || batch.reason === 'native-tool-unavailable') {
                break;
            }
        }
    }
    if (firstDegraded !== null) {
        return {
            status: 'degraded',
            reason: firstDegraded.reason,
            message: firstDegraded.message,
            visibility,
        };
    }
    return {
        status: 'available',
        visibility,
    };
}

async function extractPaintedTextBoxesForHybridBatch(input: {
    sourcePdfPath: string;
    freshPageNumbers: readonly number[];
    repeatPageNumbers: readonly number[];
    visibilitySession: IPdfPageTextVisibilitySession;
    log: TWorkerLog;
    signal: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    if (input.freshPageNumbers.length === 0 && input.repeatPageNumbers.length === 0) {
        return new Map();
    }
    let increment: Uint8Array | null = null;
    if (input.repeatPageNumbers.length > 0) {
        increment = await input.visibilitySession.readEvbOcrStripIncrement(input.repeatPageNumbers, input.signal);
    }
    const hasStripIncrement = increment !== null && increment.byteLength > 0;
    // The strip increment modifies only `repeatPageNumbers`, leaving `freshPageNumbers`
    // identical so both sets can be probed in a single document open.
    const pagesToProbe = hasStripIncrement ? [...input.freshPageNumbers, ...input.repeatPageNumbers] : [...input.freshPageNumbers];
    if (pagesToProbe.length === 0) {
        return new Map();
    }
    try {
        return await extractPdfAppendedPageTextBoxes({
            pdfPath: input.sourcePdfPath,
            increment: hasStripIncrement ? increment! : new Uint8Array(0),
            pageNumbers: pagesToProbe,
            timeoutMs: TEXT_PROBE_TIMEOUT_MS,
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
    const visibilitySession = openPdfPageTextVisibilitySession({
        pdfPath: input.sourcePdfPath,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
    });
    try {
        const visibilityAnalysis = await inspectVisibilityWithSession(visibilitySession, requestedPageNumbers, input.signal);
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
        // have no EVB layer and probe the original PDF, while repeat hybrid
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
        const rawPaintedBoxes = await extractPaintedTextBoxesForHybridBatch({
            sourcePdfPath: input.sourcePdfPath,
            freshPageNumbers: freshHybridPageNumbers,
            repeatPageNumbers: repeatHybridPageNumbers,
            visibilitySession,
            log: input.log,
            signal: input.signal,
        });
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
    } finally {
        await visibilitySession.close();
    }
}
