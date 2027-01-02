import { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';
import { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS } from '@contracts/browserPageOpsWorker';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { isAbortError } from '@contracts/isAbortError';
import { PDF_APPEND_ADMISSION_SCHEMA } from '@contracts/pdfAppendAdmission';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { isBrowserEngineUnavailableError } from '@app/utils/browserOpenErrors';
import { getBrowserEngineErrorCode, runBrowserPdfOperation } from './browserPdfOperation';
import { runBrowserEngine } from './runBrowserEngine';
import * as v from 'valibot';

async function readAppendAdmission(source: Blob) {
    const { report } = await runBrowserPdfOperation({ operation: 'appendAdmission', afterPage: 0 }, [source]);
    return v.parse(PDF_APPEND_ADMISSION_SCHEMA, report.data, { abortEarly: true });
}

export function handleNormalizeBrowserAppendBaseError(error: unknown, fileName: string): null {
    if (isBrowserEngineUnavailableError(error) || getBrowserEngineErrorCode(error) === 'timeout') {
        BrowserLogger.warn('working-copy', 'The PDF engine is unavailable; opening without append admission', {
            error: getErrorMessage(error),
        });
        return null;
    }
    if (isAbortError(error)) {
        throw error;
    }
    if (error instanceof DocumentOpenRefusalError) {
        throw new DocumentOpenRefusalError(error.code, error.message, { cause: error, fileName });
    }
    throw new DocumentOpenRefusalError('invalid-pdf', `PDF rewrite failed: ${getErrorMessage(error)}`, { cause: error, fileName });
}

export interface INormalizeBrowserPdfAppendBaseResult {
    readonly output: Blob | null;
    readonly pagesMissing: boolean;
    readonly conformanceRepaired: Blob | null;
}

/** An xref rebuild can reveal page tree damage. Recheck each repair before committing anything. */
export async function normalizeBrowserPdfAppendBase(source: Blob): Promise<INormalizeBrowserPdfAppendBaseResult> {
    const originalSource = source;
    let admission = await readAppendAdmission(source);
    if (admission.verdict !== 'repairable') {
        return { output: null, pagesMissing: false, conformanceRepaired: null };
    }
    if (admission.repairKind === 'xref') {
        const { output } = await runBrowserEngine({ kind: 'pdf-structure', options: { kind: 'rewrite' } }, [source]);
        if (!output?.size) {
            throw new Error('Missing rewritten PDF');
        }
        source = output;
        admission = await readAppendAdmission(source);
    }
    if (admission.verdict === 'repairable' && admission.repairKind === 'page-tree') {
        let repaired: Blob | null;
        try {
            repaired = (await runBrowserPdfOperation({ operation: 'repairPageTreeFile' }, [source])).output;
        } catch (error) {
            if (getBrowserEngineErrorCode(error) === 'no-pages') {
                throw new DocumentOpenRefusalError('no-pages', getErrorMessage(error));
            }
            throw error;
        }
        if (repaired) {
            source = repaired;
        }
        admission = await readAppendAdmission(source);
        if (admission.verdict === 'limited') {
            throw new Error(admission.reason);
        }
    }
    if (admission.verdict === 'repairable') {
        throw new Error('The rewritten PDF still cannot take an edit');
    }
    // Only after the first repair produced an openable copy, check via conformance-repair whether pages may be missing.
    let pagesMissing = false;
    let conformanceRepaired: Blob | null = null;
    try {
        const conformanceRepair = await runBrowserEngine({ kind: 'pdf-structure', options: { kind: 'conformance-repair' } }, [
            originalSource,
        ]);
        pagesMissing = conformanceRepair.report.pagesMissing === true;
        conformanceRepaired = conformanceRepair.output?.size ? conformanceRepair.output : null;
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        BrowserLogger.warn('working-copy', 'Could not verify whether PDF repair dropped pages; protecting original', {
            error: getErrorMessage(error),
        });
        pagesMissing = true;
    }
    return { output: source, pagesMissing, conformanceRepaired };
}

function isNonRecoverableConformanceError(error: unknown) {
    if (isBrowserEngineUnavailableError(error)) {
        return true;
    }
    const code = getBrowserEngineErrorCode(error);
    return code === 'too-large' || code === 'native-unavailable' || code === 'io' || code === 'timeout';
}

async function readBrowserPdfStructuralSignature(source: Blob, options: { signal?: AbortSignal }) {
    const { report } = await runBrowserPdfOperation(
        { operation: 'conformance', afterPage: 0 },
        [source],
        options.signal ? { signal: options.signal } : undefined,
    );
    const facts = v.parse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.conformance, report.data, { abortEarly: true });
    return facts.isSigned;
}

/**
 * Structural pre-rewrite signature probe matching desktop's
 * `analyzePdfConformancePath(..., {markerEvidence: 'structural-only'})`:
 * reads structural `isSigned`, retries once on `conformance-repair` output when
 * xref damage prevents direct indexing, and fails closed (`true`) when the probe
 * is inconclusive so a signed original is never overwritten in place.
 */
export async function probeBrowserPdfSignedOrInconclusive(
    input: Uint8Array | Blob,
    options: { signal?: AbortSignal; repairedFallback?: Blob | null } = {},
): Promise<boolean> {
    options.signal?.throwIfAborted();
    const source = input instanceof Blob ? input : new Blob([input as Uint8Array<ArrayBuffer>]);
    if (source.size === 0) {
        return true;
    }
    try {
        return await readBrowserPdfStructuralSignature(source, options);
    } catch (error) {
        if (options.signal?.aborted || isAbortError(error)) {
            throw error;
        }
        if (isNonRecoverableConformanceError(error) || source.size > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
            return true;
        }
    }
    try {
        const repairedOutput =
            options.repairedFallback && options.repairedFallback.size > 0
                ? options.repairedFallback
                : (await runBrowserEngine({ kind: 'pdf-structure', options: { kind: 'conformance-repair' } }, [source], options)).output;
        if (repairedOutput === null || repairedOutput.size === 0) {
            return true;
        }
        return await readBrowserPdfStructuralSignature(repairedOutput, options);
    } catch (error) {
        if (options.signal?.aborted || isAbortError(error)) {
            throw error;
        }
        return true;
    }
}
