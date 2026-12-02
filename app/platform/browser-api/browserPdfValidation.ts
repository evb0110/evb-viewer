import {isBrowserFullReadTooLargeError} from '@app/platform/browser/browserDocumentReadError';
import {getErrorMessage} from '@app/utils/error';
import {BrowserLogger} from '@app/utils/browserLogger';
import {DocumentOpenRefusalError} from '@contracts/documentOpenErrors';
import type {IPdfConformanceAnalysisOptions, IPdfConformanceProfile, IPdfValidationResult} from '@contracts/pdfConformance';
import type {IPdfPathValidationOptions} from '@contracts/pdfValidationPathArgs';
import {isAbortError} from '@contracts/isAbortError';
import {BROWSER_QPDF_MAX_INPUT_BYTES} from '@contracts/browserQpdfEngine';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {
    createPdfConformanceProfile,
    scanPdfMarkerEvidence,
    PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES,
    PDF_CONFORMANCE_MARKER_SCAN_OVERLAP_BYTES,
} from '@pdf-core/pdfConformanceHelpers';
import {
    extractQpdfWarnings,
    isQpdfSuccessExitCode,
    parseQpdfPageCount,
    resolveQpdfValidationTimeoutMs,
    QPDF_STRUCTURAL_VALIDATE_TIMEOUT_MS,
    QPDF_VALIDATE_MAX_TIMEOUT_MS,
} from '@pdf-core/qpdfCommands';
import {loadBrowserPdfjsDocument} from '@app/platform/browser-api/loadBrowserPdfjsDocument';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {
    BrowserQpdfEngineTimeoutError,
    isBrowserQpdfEngineUnavailableError,
    runBrowserQpdfCommand,
} from '@app/platform/browser-api/browserQpdfEngineClient';
import {buildBrowserByteLimitError} from '@app/platform/browser-api/browserPlatformHelpers';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';

const COMPATIBILITY_WARNING = `qpdf validation is unavailable above the ${Math.round(BROWSER_QPDF_MAX_INPUT_BYTES / (1024 * 1024))} MiB browser input limit; only browser loadability was checked.`;

// Slices of 16 of the shared scanner's overlapping windows, each starting where
// one of its windows starts, so the scan reads exactly the windows desktop's
// whole-file scan reads, one slice in memory at a time.
const MARKER_SCAN_SLICE_STRIDE = 16 * (PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES - PDF_CONFORMANCE_MARKER_SCAN_OVERLAP_BYTES);

async function scanPdfMarkerEvidenceInSlices(source: Blob) {
    let evidence = scanPdfMarkerEvidence(new Uint8Array());
    for (
        let offset = 0;
        offset === 0 || offset + PDF_CONFORMANCE_MARKER_SCAN_OVERLAP_BYTES < source.size;
        offset += MARKER_SCAN_SLICE_STRIDE
    ) {
        const slice = source.slice(offset, offset + MARKER_SCAN_SLICE_STRIDE + PDF_CONFORMANCE_MARKER_SCAN_OVERLAP_BYTES);
        const found = scanPdfMarkerEvidence(new Uint8Array(await slice.arrayBuffer()));
        evidence = {
            isEncrypted: evidence.isEncrypted || found.isEncrypted,
            pdfaLevel: evidence.pdfaLevel ?? found.pdfaLevel,
        };
    }
    return evidence;
}

/**
 * The engine reads the document's objects by range in a worker; no whole PDF
 * enters its memory, which this thread's fallback would read it into.
 */
function readPdfStructuralFacts(source: Blob, signal?: AbortSignal) {
    return runBrowserPageOpsWorkerRequest(
        'conformance',
        {source},
        {
            dedicated: true,
            requireWorker: true,
            timeoutMs: QPDF_VALIDATE_MAX_TIMEOUT_MS,
            ...(signal ? {signal} : {}),
        },
    );
}

/** Strict facts: failure must never authorize a rewrite or a timeout fallback. */
export async function analyzeBrowserPdfConformanceData(
    data: Uint8Array,
    options: IPdfConformanceAnalysisOptions & {signal?: AbortSignal} = {},
): Promise<IPdfConformanceProfile> {
    const facts = await readPdfStructuralFacts(new Blob([data as BlobPart]), options.signal);
    return createPdfConformanceProfile(facts, options.purpose === 'save-restrictions' ? undefined : scanPdfMarkerEvidence(data));
}

/**
 * Desktop's analysis of a stored document: its structure from the engine and,
 * for the full profile, marker evidence from every byte, both read from its
 * file by range. A document whose structure cannot be read, or that changed
 * meanwhile, has no profile; facts it does not have must not authorize a
 * rewrite.
 */
export async function analyzeBrowserPdfConformance(
    path: string,
    options: IPdfConformanceAnalysisOptions = {},
): Promise<IPdfConformanceProfile> {
    const {blob: source, token, byteRevision, instance} = await browserDocumentStore.readableRevision(path);
    const markerEvidence = options.purpose === 'save-restrictions' ? undefined : await scanPdfMarkerEvidenceInSlices(source);
    const facts = await readPdfStructuralFacts(source);
    await browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
        strict: true,
        expectedInstance: instance,
        ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
    });
    return createPdfConformanceProfile(facts, markerEvidence);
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
            ...(signal ? {signal} : {}),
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
                await readPdfStructuralFacts(new Blob([(await readFallbackInput()) as BlobPart]), signal);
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
 * Above the whole-input engine ceiling only browser loadability is checked, preserving range-based viewing and
 * unchanged-ref saves: PDF.js reads `source`, one revision's Blob, by range, so no larger document enters memory
 * and the bytes checked are the bytes a caller publishes.
 */
export async function validateBrowserPdfLoadability(
    source: Blob,
    purpose?: IPdfPathValidationOptions['purpose'],
): Promise<IPdfValidationResult> {
    try {
        await yieldToBrowser();
        const pdfDocument = await loadBrowserPdfjsDocument(source);
        const {numPages} = pdfDocument;
        await pdfDocument.loadingTask.destroy().catch((error: unknown) => {
            BrowserLogger.warn('pdf-validation', 'PDF.js teardown failed after a successful load', error);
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
    // The engine's worker, or PDF.js above its ceiling, reads the document's file by range; the window never holds
    // it whole. Every check reads the same revision, the one `token` names, and a result for a revision the document
    // no longer has is not its result.
    const {blob: source, token, byteRevision, instance} = await browserDocumentStore.readableRevision(path);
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
        ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
    });
    return result;
}
