import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import type {TOcrTextSupersessionPolicy} from '@contracts/electronApiOcr';
import type {IPdfOcrPageTextVisibility, TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import type {IOcrPdfPageRequest, TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {extractPdfjsAppendedPageTextBoxes} from '@electron/features/search/public';
import {iterateOcrPageRanges} from '@ocr-core/ocrPageSelection';
import {classifyOcrPageText, shouldOcrClassifiedPage} from '@ocr-core/pageTextClassifier';
import {parsePdftotextBboxPages} from '@ocr-core/paintedTextBoxes';
import {OCR_TEXT_PROBE_UNAVAILABLE, selectOcrPagesByExistingText} from '@ocr-core/selectOcrPagesByExistingText';
import {inspectPdfPageTextVisibility, readEvbOcrStripIncrement} from '@electron/pdf/inspectPdfPageTextVisibility';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {groupContiguousPages, splitPdfTextOutput} from '@electron/pdf/pdfTextPageBatching';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';

const TEXT_PROBE_TIMEOUT_MS = 2 * 60 * 1000;
const TEXT_PROBE_MAX_STDOUT_BYTES = 64 * 1024 * 1024;
const TEXT_PROBE_MAX_BATCH_PAGES = 256;

async function extractPageTextForClassification(input: {
    sourcePdfPath: string;
    pageNumbers: readonly number[];
    pdftotextBinary: string | undefined;
    log: TWorkerLog;
    signal: AbortSignal;
}) {
    const texts = new Map<number, string>();
    const warnings: string[] = [];
    // Probe failures fail closed so OCR cannot be appended beside text that
    // the worker was unable to inspect.
    const failClosed = (firstPage: number, lastPage: number, reason: string) => {
        for (let pageNumber = firstPage; pageNumber <= lastPage; pageNumber += 1) {
            texts.set(pageNumber, OCR_TEXT_PROBE_UNAVAILABLE);
        }
        const message = `Existing-text probe failed for pages ${firstPage}-${lastPage}; they were left untouched: ${reason}`;
        input.log('warn', message);
        warnings.push(message);
    };

    const orderedPages = Array.from(new Set(input.pageNumbers)).sort((left, right) => left - right);
    for (const range of groupContiguousPages(orderedPages)) {
        const rangeLength = range.lastPage - range.firstPage + 1;
        for (const pageBatch of iterateOcrPageRanges(rangeLength, TEXT_PROBE_MAX_BATCH_PAGES)) {
            const firstPage = range.firstPage + pageBatch.firstPage - 1;
            const lastPage = range.firstPage + pageBatch.lastPage - 1;
            if (input.pdftotextBinary === undefined) {
                failClosed(firstPage, lastPage, 'pdftotext is unavailable');
                continue;
            }

            const batchLength = lastPage - firstPage + 1;
            try {
                const probe = await runNativeToolCommand(
                    input.pdftotextBinary,
                    ['-f', String(firstPage), '-l', String(lastPage), input.sourcePdfPath, '-'],
                    {
                        commandLabel: 'pdftotext(ocr-supersession-probe)',
                        timeoutMs: TEXT_PROBE_TIMEOUT_MS,
                        maxStdoutBytes: TEXT_PROBE_MAX_STDOUT_BYTES,
                        rejectOnStdoutTruncation: true,
                        signal: input.signal,
                    },
                );
                const rangeTexts = splitPdfTextOutput(probe.stdout, batchLength);
                for (let index = 0; index < batchLength; index += 1) {
                    texts.set(firstPage + index, rangeTexts[index] ?? '');
                }
            } catch (err) {
                if (isAbortError(err) || getUnprovenNativeTerminationDetail(err) !== undefined) {
                    throw err;
                }
                failClosed(firstPage, lastPage, getErrorMessage(err));
            }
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
    visibility: ReadonlyMap<number, IPdfOcrPageTextVisibility>;
    pdftotextBinary: string | undefined;
    log: TWorkerLog;
    signal: AbortSignal;
}) {
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    if (input.pageNumbers.length === 0 || input.pdftotextBinary === undefined) {
        return boxesByPage;
    }
    const orderedPages = Array.from(new Set(input.pageNumbers)).sort((left, right) => left - right);
    for (const range of groupContiguousPages(orderedPages)) {
        const rangeLength = range.lastPage - range.firstPage + 1;
        for (const pageBatch of iterateOcrPageRanges(rangeLength, TEXT_PROBE_MAX_BATCH_PAGES)) {
            const firstPage = range.firstPage + pageBatch.firstPage - 1;
            const lastPage = range.firstPage + pageBatch.lastPage - 1;
            const batchLength = lastPage - firstPage + 1;
            try {
                const probe = await runNativeToolCommand(
                    input.pdftotextBinary,
                    ['-cropbox', '-bbox', '-f', String(firstPage), '-l', String(lastPage), input.sourcePdfPath, '-'],
                    {
                        commandLabel: 'pdftotext(ocr-painted-bbox-probe)',
                        timeoutMs: TEXT_PROBE_TIMEOUT_MS,
                        maxStdoutBytes: TEXT_PROBE_MAX_STDOUT_BYTES,
                        rejectOnStdoutTruncation: true,
                        signal: input.signal,
                    },
                );
                const pageRotations = Array.from(
                    {length: batchLength},
                    (_, index) => input.visibility.get(firstPage + index)?.rotation ?? 0,
                );
                const pageBoxes = parsePdftotextBboxPages(probe.stdout, batchLength, pageRotations);
                for (let index = 0; index < batchLength; index += 1) {
                    boxesByPage.set(firstPage + index, pageBoxes[index] ?? []);
                }
            } catch (err) {
                if (isAbortError(err) || getUnprovenNativeTerminationDetail(err) !== undefined) {
                    throw err;
                }
                input.log('warn', `Painted-text box probe failed for pages ${firstPage}-${lastPage}: ${getErrorMessage(err)}`);
            }
        }
    }
    return boxesByPage;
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
    tempDir: string;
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
        tempDir: input.tempDir,
        signal: input.signal,
    });
    if (increment === null || increment.byteLength === 0) {
        return new Map();
    }
    try {
        return await extractPdfjsAppendedPageTextBoxes({
            pdfPath: input.sourcePdfPath,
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
    pdftotextBinary?: string;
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
        pdftotextBinary: input.pdftotextBinary,
        log: input.log,
        signal: input.signal,
    });
    warnings.push(...textProbe.warnings);

    // Candidate hybrid pages need painted-text suppression boxes: fresh pages
    // have no EVB layer and probe directly via `pdftotext -cropbox -bbox`, while
    // repeat hybrid pages probe an EVB-stripped view so prior EVB text cannot
    // hide overlapping painted folios. Failed probes stay absent and fail closed.
    const freshHybridPageNumbers: number[] = [];
    const repeatHybridPageNumbers: number[] = [];
    for (const page of input.pages) {
        const pageVisibility = visibilityAnalysis.visibility.get(page.pageNumber);
        const extractedText = textProbe.texts.get(page.pageNumber) ?? OCR_TEXT_PROBE_UNAVAILABLE;
        if (extractedText === OCR_TEXT_PROBE_UNAVAILABLE || pageVisibility?.paintedText !== true || pageVisibility.unsupported !== null) {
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
        visibility: visibilityAnalysis.visibility,
        pdftotextBinary: input.pdftotextBinary,
        log: input.log,
        signal: input.signal,
    });
    const repeatPaintedBoxes = await extractPaintedTextBoxesForRepeatHybridPages({
        sourcePdfPath: input.sourcePdfPath,
        pageNumbers: repeatHybridPageNumbers,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        tempDir: input.tempDir,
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
