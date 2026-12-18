/**
 * One desktop OCR job: prepare the requested languages' models (including
 * sublanguages and eligible optional early-print models) from the desktop
 * store, run the shared Rust `evb-engine` `ocr` job over `[sourcePdfPath,
 * ...modelPaths]`, and return the staged searchable PDF result or outcome.
 */

import { randomUUID } from 'node:crypto';
import { mkdir, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { assertNever } from '@contracts/assertNever';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { IOcrSearchablePdfOptions, TOcrProgressPhase } from '@contracts/electronApiOcr';
import { createAbortError } from '@contracts/isAbortError';
import {
    buildEngineOcrOptions,
    filterValidOcrModelCodes,
    getFirstOcrSelectionPage,
    getOcrPageSelectionCount,
    parseValidOcrSha256,
    toOcrDiagnostics,
} from '@contracts/ocrJob';
import { isAvailableOcrLanguageCode, withOcrModelSublanguages, type TOcrModelCode } from '@contracts/ocrLanguages';
import { getLastOcrSelectionPage } from '@contracts/ocrRequestValidation';
import { withDesktopEngine, type runDesktopEngine } from '@electron/engine';
import type { IOcrPipelinePaths, TOcrJobResult, TOcrPdfPageSelection, TWorkerLog } from '@electron/features/ocr/pipeline/types';
import { isAbortError } from '@electron/utils/abort';
import { withResumableEngineScratch } from '@electron/utils/engineCheckpoints';
import { getErrorMessage } from '@electron/utils/error';
import { hashFileSha256 } from '@electron/utils/hashFileSha256';

interface IOcrJobProgress {
    currentPage: number;
    processedCount: number;
    totalPages: number;
    phase?: TOcrProgressPhase;
    phaseProgress?: number;
    activePages?: number[];
}

export interface IOcrJob {
    jobId: string;
    sourcePdfPath: string;
    documentRevision: IDocumentRevisionInfo;
    pages: TOcrPdfPageSelection;
    options: IOcrSearchablePdfOptions;
    paths: IOcrPipelinePaths;
    signal: AbortSignal;
    publish: (progress: IOcrJobProgress) => void;
    log: TWorkerLog;
    /** Installs the required languages' models (and sublanguages) into `paths.tessdataPath`. */
    prepareLanguageModels: (languages: readonly string[], signal: AbortSignal) => Promise<void>;
    /** Best-effort install for eligible optional early-print models into `paths.tessdataPath`. */
    prepareEarlyPrintModels: (codes: readonly TOcrModelCode[], signal: AbortSignal) => Promise<void>;
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw signal.reason instanceof Error ? signal.reason : createAbortError('OCR job aborted');
    }
}

export async function runOcrJob(job: IOcrJob): Promise<TOcrJobResult> {
    throwIfAborted(job.signal);
    return withDesktopEngine((run) => recognize(job, run));
}

async function recognize(job: IOcrJob, run: typeof runDesktopEngine): Promise<TOcrJobResult> {
    const { sourcePdfPath, documentRevision, pages, options, paths, signal, publish, log } = job;
    let requestedPageCount = getOcrPageSelectionCount(pages);
    const firstPage = getFirstOcrSelectionPage(pages);
    const lastPage = getLastOcrSelectionPage(pages);

    const preflightOptions = buildEngineOcrOptions(pages, options, [], { selectOnly: true });
    const preflight = await run<'ocr'>({ kind: 'ocr', options: preflightOptions }, [sourcePdfPath], { signal });
    throwIfAborted(signal);

    const preflightDiagnostics = toOcrDiagnostics(preflight.report.diagnostics);
    const preflightOmittedReport = preflight.report.omittedCount > 0 ? { omittedCount: preflight.report.omittedCount } : {};
    const preflightDiagnosticsReport = preflightDiagnostics.length > 0 ? { diagnostics: preflightDiagnostics } : {};
    if (preflight.report.outcome === 'no-pages-to-process') {
        return {
            success: false,
            outcome: 'no-pages-to-process',
            errors: [...preflight.report.errors],
            ...preflightDiagnosticsReport,
            ...preflightOmittedReport,
        };
    }
    if (preflight.report.outcome === 'no-text-recognized') {
        return {
            success: false,
            errors: [...preflight.report.errors],
            ...preflightDiagnosticsReport,
            ...preflightOmittedReport,
        };
    }
    if (preflight.report.outcome === 'failed') {
        return {
            success: false,
            errors: preflight.report.errors.length > 0 ? [...preflight.report.errors] : ['No page was recognized'],
            ...preflightDiagnosticsReport,
            ...preflightOmittedReport,
        };
    }
    if (preflight.report.requestedPages > 0) {
        requestedPageCount = preflight.report.requestedPages;
    }

    const requiredModels = withOcrModelSublanguages(filterValidOcrModelCodes(preflight.report.neededModels));
    const requiredModelSet = new Set<TOcrModelCode>(requiredModels);
    const requiredLanguages = requiredModels.filter(isAvailableOcrLanguageCode);
    const optionalModels = filterValidOcrModelCodes(preflight.report.optionalModels).filter((code) => !requiredModelSet.has(code));

    if (requiredLanguages.length > 0) {
        publish({
            currentPage: firstPage,
            processedCount: 0,
            totalPages: requestedPageCount,
            phase: 'model-prep',
        });
        await job.prepareLanguageModels(requiredLanguages, signal);
        throwIfAborted(signal);
    }

    const readyOptionalModels: TOcrModelCode[] = [];
    if (optionalModels.length > 0) {
        const preparedOptional = await Promise.all(
            optionalModels.map(async (code) => {
                try {
                    await job.prepareEarlyPrintModels([code], signal);
                    return code;
                } catch (error) {
                    if (signal.aborted || isAbortError(error)) {
                        throw error;
                    }
                    log('warn', 'Optional early-print OCR model unavailable; continuing without it', {
                        code,
                        error: getErrorMessage(error),
                    });
                    return null;
                }
            }),
        );
        throwIfAborted(signal);
        for (const code of preparedOptional) {
            if (code !== null) {
                readyOptionalModels.push(code);
            }
        }
    }

    const models: TOcrModelCode[] = [...requiredModels, ...readyOptionalModels];
    const inputs = [sourcePdfPath, ...models.map((code) => join(paths.tessdataPath, `${code}.traineddata`))];
    const engineOptions = buildEngineOcrOptions(pages, options, models);
    // `documentFileWriteHandlers` requires staged OCR result files to start with `ocr-` or `searchable-`.
    const outputPath = join(paths.tempDir, `ocr-${randomUUID()}.pdf`);
    let keepOutput = false;

    try {
        await mkdir(paths.tempDir, { recursive: true });
        throwIfAborted(signal);
        publish({
            currentPage: firstPage,
            processedCount: 0,
            totalPages: requestedPageCount,
            phase: 'processing',
        });
        const engineJob = { kind: 'ocr' as const, options: engineOptions };
        const { output, report } = await withResumableEngineScratch(
            engineJob,
            inputs,
            async (scratch) => {
                const engineResult = await run<'ocr'>(engineJob, inputs, {
                    outputPath,
                    scratch,
                    signal,
                    onProgress: (completed, total) => {
                        const effectiveTotal = total > 0 ? total : requestedPageCount;
                        const processedCount = Math.min(Math.max(0, completed), effectiveTotal);
                        publish({
                            currentPage: processedCount,
                            processedCount,
                            totalPages: effectiveTotal,
                            phase: 'processing',
                            ...(effectiveTotal > 0 ? { phaseProgress: Math.round((processedCount / effectiveTotal) * 100) } : {}),
                        });
                    },
                });
                throwIfAborted(signal);
                return engineResult;
            },
            { baseDir: paths.tempDir, signal },
        );

        const diagnostics = toOcrDiagnostics(report.diagnostics);
        const omittedReport = report.omittedCount > 0 ? { omittedCount: report.omittedCount } : {};
        const diagnosticsReport = diagnostics.length > 0 ? { diagnostics } : {};

        switch (report.outcome) {
            case 'written': {
                if (!output) {
                    throw new Error('OCR engine did not stage a searchable PDF');
                }
                const resultSha256 = parseValidOcrSha256(report.resultSha256) ?? (await hashFileSha256(output, signal));
                throwIfAborted(signal);
                keepOutput = true;
                publish({
                    currentPage: lastPage,
                    processedCount: requestedPageCount,
                    totalPages: requestedPageCount,
                    phase: 'indexing',
                    phaseProgress: 100,
                });
                return {
                    success: true,
                    pdfPath: output,
                    sourceDocumentRevisionToken: documentRevision.token,
                    resultSha256,
                    requiresCleanupAck: true,
                    errors: [...report.errors],
                    ...diagnosticsReport,
                    ...omittedReport,
                };
            }
            case 'no-pages-to-process':
                return {
                    success: false,
                    outcome: 'no-pages-to-process',
                    errors: [],
                    ...diagnosticsReport,
                    ...omittedReport,
                };
            case 'no-text-recognized':
                return {
                    success: false,
                    errors: [...report.errors],
                    ...diagnosticsReport,
                    ...omittedReport,
                };
            case 'failed':
                return {
                    success: false,
                    errors: report.errors.length > 0 ? [...report.errors] : ['No page was recognized'],
                    ...diagnosticsReport,
                    ...omittedReport,
                };
            case 'selected':
                throw new Error('OCR engine returned selection-only outcome');
            default:
                return assertNever(report.outcome);
        }
    } finally {
        if (!keepOutput) {
            await rm(outputPath, { force: true }).catch(() => undefined);
        }
    }
}
