import { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';
import { isBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { isAbortError } from '@contracts/isAbortError';
import { SerializableError } from '@contracts/serializableError';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { isBrowserEngineUnavailableError } from '@app/utils/browserOpenErrors';
import { BrowserPageOpsWorkerUnavailableError, runBrowserPageOpsWorkerRequest } from './browserPageOpsWorkerClient';
import { runBrowserEngine } from './runBrowserEngine';

async function readAppendAdmission(source: Blob) {
    const result = await runBrowserPageOpsWorkerRequest('appendAdmission', { source }, { requireWorker: true });
    if (isBrowserPageOpsWasmFailure(result)) {
        throw new SerializableError(result.error);
    }
    return result;
}

export function handleNormalizeBrowserAppendBaseError(error: unknown, fileName: string): null {
    if (isBrowserEngineUnavailableError(error) || (error instanceof SerializableError && error.code === 'timeout')) {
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

/** An xref rebuild can reveal page tree damage. Recheck each repair before committing anything. */
export async function normalizeBrowserPdfAppendBase(source: Blob) {
    let admission = await readAppendAdmission(source);
    if (admission.verdict !== 'repairable') {
        return { output: null };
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
        const result = await runBrowserPageOpsWorkerRequest('repairPageTree', { source }, { requireWorker: true });
        if (isBrowserPageOpsWasmFailure(result)) {
            if (result.error.code === 'no-pages') {
                throw new DocumentOpenRefusalError('no-pages', result.error.message);
            }
            throw new SerializableError(result.error);
        }
        source = new Blob([source, result.data as BlobPart], { type: 'application/pdf' });
        admission = await readAppendAdmission(source);
        if (admission.verdict === 'limited') {
            throw new Error(admission.reason);
        }
    }
    if (admission.verdict === 'repairable') {
        throw new Error('The rewritten PDF still cannot take an edit');
    }
    return { output: source };
}

function isNonRecoverableConformanceError(error: unknown) {
    if (error instanceof BrowserPageOpsWorkerUnavailableError) {
        return true;
    }
    const code = error instanceof SerializableError ? error.code : undefined;
    return code === 'too-large' || code === 'native-unavailable' || code === 'io' || code === 'timeout';
}

async function readBrowserPdfStructuralSignature(source: Blob, options: { signal?: AbortSignal }) {
    const facts = await runBrowserPageOpsWorkerRequest(
        'conformance',
        { source },
        {
            dedicated: true,
            requireWorker: true,
            ...(options.signal ? { signal: options.signal } : {}),
        },
    );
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
    options: { signal?: AbortSignal } = {},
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
        const repaired = await runBrowserEngine({ kind: 'pdf-structure', options: { kind: 'conformance-repair' } }, [source], options);
        if (repaired.output === null || repaired.output.size === 0) {
            return true;
        }
        return await readBrowserPdfStructuralSignature(repaired.output, options);
    } catch (error) {
        if (options.signal?.aborted || isAbortError(error)) {
            throw error;
        }
        return true;
    }
}
