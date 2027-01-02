import { isBrowserFullReadTooLargeError } from '@app/platform/browser/browserDocumentReadError';
import { getErrorMessage } from '@app/utils/error';
import { BrowserLogger } from '@app/utils/browserLogger';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import type { IPdfConformanceAnalysisOptions, IPdfConformanceProfile, IPdfValidationResult } from '@contracts/pdfConformance';
import type { TProtectedOriginalReason } from '@contracts/documentsPlatformFeatureSchemas';
import type { IPdfPathValidationOptions } from '@contracts/pdfValidationPathArgs';
import { isAbortError } from '@contracts/isAbortError';
import { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';
import { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS } from '@contracts/browserPageOpsWorker';
import { getBrowserProtectedOriginal, protectBrowserOriginal } from '@app/platform/browser/browserProtectedOriginal';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { createPdfConformanceProfile } from '@pdf-core/pdfConformanceHelpers';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { isStaleFileBlobError, openBrowserPdfRevision } from '@app/platform/browser-api/browserPdfRevision';
import { runBrowserPdfOperation } from './browserPdfOperation';
import { runBrowserEngine } from './runBrowserEngine';
import { isBrowserEngineUnavailableError } from '@app/utils/browserOpenErrors';
import { buildBrowserByteLimitError } from '@app/platform/browser-api/browserPlatformHelpers';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import * as v from 'valibot';

const COMPATIBILITY_WARNING = `Structural validation is unavailable above the ${Math.round(BROWSER_PAGE_OPS_MAX_REQUEST_BYTES / (1024 * 1024))} MiB browser input limit; only browser loadability was checked.`;

/**
 * The engine reads the document's objects and catalog `/Metadata` by range in
 * a worker; no whole PDF enters its memory.
 */
async function readPdfStructuralFacts(source: Blob, signal?: AbortSignal) {
    const { report } = await runBrowserPdfOperation({ operation: 'conformance', afterPage: 0 }, [source], signal ? { signal } : undefined);
    return v.parse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.conformance, report.data, { abortEarly: true });
}

/** Strict facts, read from bytes or by range from a Blob: failure must never authorize a rewrite. */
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
    const revision = await openBrowserPdfRevision(path);
    const facts = await revision.withBlob((source) => readPdfStructuralFacts(source));
    await revision.assertCurrent();
    return createPdfConformanceProfile(facts);
}

/** Single owner of "must plain Save write a copy instead of the original?". */
export async function resolveBrowserOriginalProtection(path: string): Promise<TProtectedOriginalReason | null> {
    const existing = getBrowserProtectedOriginal(path);
    if (existing !== null) {
        return existing.reason;
    }
    if (!(await analyzeBrowserPdfConformance(path, { purpose: 'save-restrictions' })).isSigned) {
        return null;
    }
    await protectBrowserOriginal(path, 'signed-original');
    return 'signed-original';
}

function validationResult(isValid: boolean, errors: string[] = [], warnings: string[] = []): IPdfValidationResult {
    return {
        isValid,
        tool: 'native',
        errors,
        warnings,
    };
}

async function validateInput(
    source: Blob,
    fileName: string,
    purpose?: IPdfPathValidationOptions['purpose'],
    signal?: AbortSignal,
): Promise<IPdfValidationResult> {
    if (!source.size) {
        return validationResult(false, ['PDF validation failed: empty document data']);
    }
    const display = (text: string) => text.replace(/\/work\/(?:input|output)\.pdf/gu, () => fileName);
    try {
        const { report } = await runBrowserEngine(
            { kind: 'pdf-structure', options: { kind: purpose === undefined ? 'check' : 'page-count' } },
            [source],
            { signal },
        );
        if (report.pageCount === 0) {
            if (purpose === 'opening') {
                throw new DocumentOpenRefusalError('no-pages', 'This PDF has no pages');
            }
            return validationResult(false, ['PDF has no pages']);
        }
        return validationResult(true, [], report.warnings.map(display));
    } catch (error) {
        signal?.throwIfAborted();
        if (
            error instanceof DocumentOpenRefusalError ||
            isAbortError(error) ||
            isStaleFileBlobError(error) ||
            isBrowserEngineUnavailableError(error) ||
            isBrowserFullReadTooLargeError(error)
        ) {
            throw error;
        }
        return validationResult(false, [display(getErrorMessage(error))]);
    }
}

export async function validateBrowserPdfData(
    data: Uint8Array,
    options: {
        fileName?: string;
        signal?: AbortSignal;
    } = {},
): Promise<IPdfValidationResult> {
    if (data.byteLength > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
        throw buildBrowserByteLimitError('PDF validation', BROWSER_PAGE_OPS_MAX_REQUEST_BYTES, 'inputs');
    }
    return validateBrowserPdfFile(new Blob([data as BlobPart]), options);
}

export function validateBrowserPdfFile(
    source: Blob,
    options: {
        fileName?: string;
        signal?: AbortSignal;
    } = {},
): Promise<IPdfValidationResult> {
    return validateInput(source, options.fileName ?? 'document.pdf', undefined, options.signal);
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
        if (error instanceof DocumentOpenRefusalError || isAbortError(error) || isStaleFileBlobError(error)) {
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
    // The validation worker, or the viewer above its ceiling, reads the document's file; the window never holds
    // it whole. Every check reads the same revision, the one `token` names, and a result for a revision the document
    // no longer has is not its result.
    const revision = await openBrowserPdfRevision(path);
    const fileName = revision.size <= BROWSER_PAGE_OPS_MAX_REQUEST_BYTES ? (await browserDocumentStore.requireEntry(path)).fileName : '';
    const result = await revision.withBlob((source) =>
        source.size <= BROWSER_PAGE_OPS_MAX_REQUEST_BYTES
            ? validateInput(source, fileName, options?.purpose)
            : validateBrowserPdfLoadability(source, options?.purpose),
    );
    await revision.assertCurrent();
    return result;
}
