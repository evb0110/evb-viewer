import { isBrowserFullReadTooLargeError } from '@app/platform/browser/browserDocumentReadError';
import { getErrorMessage } from '@app/utils/error';
import { BrowserLogger } from '@app/utils/browserLogger';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import type { IPdfConformanceAnalysisOptions, IPdfConformanceProfile, IPdfValidationResult } from '@contracts/pdfConformance';
import type { IPdfPathValidationOptions } from '@contracts/pdfValidationPathArgs';
import { isAbortError } from '@contracts/isAbortError';
import { BROWSER_QPDF_MAX_INPUT_BYTES } from '@contracts/browserQpdfEngine';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { createPdfConformanceProfile } from '@pdf-core/pdfConformanceHelpers';
import {
    extractQpdfWarnings,
    isQpdfSuccessExitCode,
    parseQpdfPageCount,
    resolveQpdfValidationTimeoutMs,
    QPDF_STRUCTURAL_VALIDATE_TIMEOUT_MS,
    QPDF_VALIDATE_MAX_TIMEOUT_MS,
} from '@pdf-core/qpdfCommands';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {
    BrowserQpdfEngineTimeoutError,
    isBrowserQpdfEngineUnavailableError,
    runBrowserQpdfCommand,
} from '@app/platform/browser-api/browserQpdfEngineClient';
import { buildBrowserByteLimitError } from '@app/platform/browser-api/browserPlatformHelpers';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';

const COMPATIBILITY_WARNING = `qpdf validation is unavailable above the ${Math.round(BROWSER_QPDF_MAX_INPUT_BYTES / (1024 * 1024))} MiB browser input limit; only browser loadability was checked.`;

/**
 * The engine reads the document's objects and catalog `/Metadata` by range in
 * a worker; no whole PDF enters its memory.
 */
function readPdfStructuralFacts(source: Blob, signal?: AbortSignal) {
    return runBrowserPageOpsWorkerRequest(
        'conformance',
        { source },
        {
            dedicated: true,
            requireWorker: true,
            timeoutMs: QPDF_VALIDATE_MAX_TIMEOUT_MS,
            ...(signal ? { signal } : {}),
        },
    );
}

/** Strict facts, read from bytes or by range from a Blob: failure must never authorize a rewrite or a timeout fallback. */
export async function analyzeBrowserPdfConformanceData(
    data: Uint8Array | Blob,
    options: IPdfConformanceAnalysisOptions & { signal?: AbortSignal } = {},
): Promise<IPdfConformanceProfile> {
    const facts = await readPdfStructuralFacts(data instanceof Blob ? data : new Blob([data as BlobPart]), options.signal);
    return createPdfConformanceProfile(facts);
}

/**
 * Desktop's analysis of a stored document: authoritative structure and catalog
 * `/Metadata` XMP read from its file by range. A document whose structure
 * cannot be read, or that changed meanwhile, has no profile; facts it does not
 * have must not authorize a rewrite.
 */
export async function analyzeBrowserPdfConformance(
    path: string,
    _options: IPdfConformanceAnalysisOptions = {},
): Promise<IPdfConformanceProfile> {
    const { blob: source, token, byteRevision, instance } = await browserDocumentStore.readableRevision(path);
    const facts = await readPdfStructuralFacts(source);
    await browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
        strict: true,
        expectedInstance: instance,
        ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
    });
    return createPdfConformanceProfile(facts);
}

function validationResult(isValid: boolean, errors: string[] = [], warnings: string[] = []): IPdfValidationResult {
    return {
        isValid,
        tool: 'qpdf',
        errors,
        warnings,
    };
}

async function validateQpdfInput(
    size: number,
    readInput: () => Promise<Uint8Array | Blob>,
    fileName: string,
    purpose?: IPdfPathValidationOptions['purpose'],
    readFallbackInput = readInput,
    signal?: AbortSignal,
): Promise<IPdfValidationResult> {
    if (size === 0) {
        return validationResult(false, ['PDF validation failed: empty document data']);
    }
    const fullCheck = purpose === undefined;
    const timeoutMs = fullCheck ? resolveQpdfValidationTimeoutMs(size) : QPDF_STRUCTURAL_VALIDATE_TIMEOUT_MS;
    const label = fullCheck ? 'qpdf(validate-pdf)' : purpose === 'opening' ? 'qpdf(validate-pdf-opening)' : 'qpdf(validate-pdf-structure)';
    // Callback replacement keeps names containing $& literal. Never change argv.
    const display = (text: string) => text.replace(/\/work\/(?:input|output)\.pdf/gu, () => fileName);
    try {
        const result = await runBrowserQpdfCommand(fullCheck ? 'check' : 'page-count', await readInput(), {
            timeoutMs,
            ...(signal ? { signal } : {}),
        });
        if (!isQpdfSuccessExitCode(result.exitCode)) {
            // Desktop chooses raw stderr || stdout before trimming, including whitespace-only stderr.
            const detail = display(result.stderr || result.stdout).trim() || 'No process output was captured.';
            return validationResult(false, [
                `${label} failed with exit code ${result.exitCode}. ${detail.length > 1_200 ? `${detail.slice(0, 1_197)}...` : detail}`,
            ]);
        }
        if (!fullCheck) {
            const pageCount = parseQpdfPageCount(result.stdout);
            if (pageCount === 0) {
                if (purpose === 'opening') {
                    throw new DocumentOpenRefusalError('no-pages', 'This PDF has no pages');
                }
                return validationResult(false, ['PDF has no pages']);
            }
            if (pageCount === null) {
                return validationResult(false, ['PDF structural validation returned an invalid page count']);
            }
        }
        return validationResult(
            true,
            [],
            [...(fullCheck ? extractQpdfWarnings(display(result.stdout)) : []), ...extractQpdfWarnings(display(result.stderr))],
        );
    } catch (error) {
        if (
            error instanceof DocumentOpenRefusalError ||
            isAbortError(error) ||
            isBrowserQpdfEngineUnavailableError(error) ||
            isBrowserFullReadTooLargeError(error)
        ) {
            throw error;
        }
        const message =
            error instanceof BrowserQpdfEngineTimeoutError
                ? `${label} timed out after ${error.timeoutMs}ms`
                : display(getErrorMessage(error));
        if (fullCheck && error instanceof BrowserQpdfEngineTimeoutError) {
            try {
                const fallbackInput = await readFallbackInput();
                await readPdfStructuralFacts(fallbackInput instanceof Blob ? fallbackInput : new Blob([fallbackInput as BlobPart]), signal);
                return validationResult(
                    true,
                    [],
                    [`qpdf validation timed out after ${timeoutMs}ms; fallback PDF structure validation succeeded.`],
                );
            } catch (fallbackError) {
                if (isAbortError(fallbackError)) {
                    throw fallbackError;
                }
                return validationResult(false, [
                    `${message}; fallback PDF structure validation failed: ${display(getErrorMessage(fallbackError))}`,
                ]);
            }
        }
        return validationResult(false, [message]);
    }
}

/** Full check of borrowed bytes: qpdf must never detach the caller's data. */
export async function validateBrowserPdfData(
    data: Uint8Array,
    options: {
        fileName?: string;
        signal?: AbortSignal;
    } = {},
): Promise<IPdfValidationResult> {
    if (data.byteLength > BROWSER_QPDF_MAX_INPUT_BYTES) {
        throw buildBrowserByteLimitError('PDF validation', BROWSER_QPDF_MAX_INPUT_BYTES, 'inputs');
    }
    return validateQpdfInput(
        data.byteLength,
        () => Promise.resolve(data.slice()),
        options.fileName ?? 'document.pdf',
        undefined,
        () => Promise.resolve(data),
        options.signal,
    );
}

/**
 * Desktop's full check of a PDF file: qpdf reads `source`, one revision's Blob, by range in its worker, so a
 * document of any size is checked without a copy of it in memory.
 */
export function validateBrowserPdfFile(
    source: Blob,
    options: {
        fileName?: string;
        signal?: AbortSignal;
    } = {},
): Promise<IPdfValidationResult> {
    const read = () => Promise.resolve(source);
    return validateQpdfInput(source.size, read, options.fileName ?? 'document.pdf', undefined, read, options.signal);
}

/**
 * Above the whole-input engine ceiling only browser loadability is checked, preserving range-based viewing and
 * unchanged-ref saves. The viewer reads `source`, one revision's Blob, by range, so no larger document enters memory
 * and the bytes checked are the bytes a caller publishes.
 */
export async function validateBrowserPdfLoadability(
    source: Blob,
    purpose?: IPdfPathValidationOptions['purpose'],
): Promise<IPdfValidationResult> {
    try {
        await yieldToBrowser();
        const pdfDocument = await loadBrowserPdfDocument(source);
        const { numPages } = pdfDocument;
        await pdfDocument.loadingTask.destroy().catch((error: unknown) => {
            BrowserLogger.warn('pdf-validation', 'PDF reader teardown failed after a successful load', error);
        });
        if (numPages === 0) {
            if (purpose === 'opening') {
                throw new DocumentOpenRefusalError('no-pages', 'This PDF has no pages');
            }
            return validationResult(false, ['PDF has no pages']);
        }
        return {
            isValid: true,
            tool: 'browser',
            errors: [],
            warnings: [COMPATIBILITY_WARNING],
        };
    } catch (error) {
        if (error instanceof DocumentOpenRefusalError || isAbortError(error)) {
            throw error;
        }
        return {
            isValid: false,
            tool: 'browser',
            errors: [getErrorMessage(error)],
            warnings: [],
        };
    }
}

export async function validateBrowserPdfPath(path: string, options?: IPdfPathValidationOptions): Promise<IPdfValidationResult> {
    // The validation worker, or the viewer above its ceiling, reads the document's file by range; the window never holds
    // it whole. Every check reads the same revision, the one `token` names, and a result for a revision the document
    // no longer has is not its result.
    const { blob: source, token, byteRevision, instance } = await browserDocumentStore.readableRevision(path);
    const result =
        source.size <= BROWSER_QPDF_MAX_INPUT_BYTES
            ? await validateQpdfInput(
                  source.size,
                  () => Promise.resolve(source),
                  (await browserDocumentStore.requireEntry(path)).fileName,
                  options?.purpose,
              )
            : await validateBrowserPdfLoadability(source, options?.purpose);
    await browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
        strict: true,
        expectedInstance: instance,
        ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
    });
    return result;
}
