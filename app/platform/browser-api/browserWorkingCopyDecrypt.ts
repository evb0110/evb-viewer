import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {isAbortError} from '@contracts/isAbortError';
import {isPdfDecryptPassword, PDF_DECRYPT_PASSWORD_MAX_BYTES} from '@contracts/pdfDecryptSchemas';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {MAX_DOCUMENT_ALLOCATION_BYTES} from '@contracts/electronApiDocuments';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {buildBrowserByteLimitError} from '@app/platform/browser-api/browserPlatformHelpers';
import {
    handleNormalizeBrowserAppendBaseError,
    normalizeBrowserPdfAppendBase,
    probeBrowserPdfSignedOrInconclusive,
} from '@app/platform/browser-api/browserQpdfEngineClient';
import {BROWSER_QPDF_MAX_INPUT_BYTES} from '@contracts/browserQpdfEngine';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getErrorMessage} from '@app/utils/error';

function mapDecryptFailure(code: string, message: string) {
    if (code === 'needs-password') {
        return {outcome: 'needs-password', wasEncrypted: true} as const;
    }
    if (code === 'unsupported-filter' || code === 'encrypted') {
        return {outcome: 'unsupported', wasEncrypted: true} as const;
    }
    if (code === 'too-large') {
        throw buildBrowserByteLimitError(
            'Unlocking an encrypted PDF',
            MAX_DOCUMENT_ALLOCATION_BYTES,
            'files',
            '. Open it in the desktop app.',
        );
    }
    throw new Error(message);
}

async function normalizeAppendBase(input: Uint8Array | Blob, fileName: string) {
    const size = input instanceof Blob ? input.size : input.byteLength;
    if (size === 0 || size > BROWSER_QPDF_MAX_INPUT_BYTES) {
        return null;
    }
    try {
        const {output} = await normalizeBrowserPdfAppendBase(input instanceof Uint8Array ? input.slice() : input);
        if (output) {
            BrowserLogger.warn('working-copy', 'Rewrote a PDF whose base cannot take an edit');
        }
        return output;
    } catch (error) {
        return handleNormalizeBrowserAppendBaseError(error, fileName);
    }
}

/** Unlocks the working copy with `password` when encrypted and commits any rewrite. */
export async function decryptBrowserWorkingCopy(workingPath: string, password?: string, open?: {fileName?: string}) {
    if (password !== undefined && !isPdfDecryptPassword(password)) {
        throw new Error(`PDF password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
    }
    const {blob: initialBlob, token} = await browserDocumentStore.readableRevision(workingPath);
    const decrypt = (source: Blob) => runBrowserPageOpsWorkerRequest('decrypt', {source, password: password ?? ''}, {dedicated: true});
    let res;
    try {
        res = await decrypt(initialBlob);
    } catch (error) {
        if (open !== undefined && password === undefined && !isAbortError(error)) {
            BrowserLogger.warn('working-copy', 'The page-ops engine is unavailable; the PDF opens without append admission', {
                error: getErrorMessage(error),
            });
            return {outcome: 'plain', wasEncrypted: false} as const;
        }
        throw error;
    }
    let normalized: Blob | null = null;
    if (isBrowserPageOpsWasmFailure(res)) {
        if ((res.error.code === 'io' || res.error.code === 'timeout') && open !== undefined && password === undefined) {
            BrowserLogger.warn('working-copy', 'The page-ops engine is unavailable; the PDF opens without append admission', {
                error: res.error.message,
            });
            return {outcome: 'plain', wasEncrypted: false} as const;
        }
        if (res.error.code !== 'corrupt-xref' || open?.fileName === undefined) {
            return mapDecryptFailure(res.error.code, res.error.message);
        }
        normalized = await normalizeAppendBase(initialBlob, open.fileName);
        if (normalized === null) {
            throw new Error(res.error.message);
        }
        res = await decrypt(normalized);
        if (isBrowserPageOpsWasmFailure(res)) {
            return mapDecryptFailure(res.error.code, res.error.message);
        }
    }
    const unlocked = res.outcome === 'rewritten' ? new Uint8Array(res.data) : null;
    if (unlocked !== null) {
        normalized = open?.fileName === undefined ? null : await normalizeAppendBase(unlocked, open.fileName);
    } else if (normalized === null && open?.fileName !== undefined) {
        normalized = await normalizeAppendBase(initialBlob, open.fileName);
    }
    const bytes = normalized ?? unlocked;
    const requiresSaveAsOnFirstSave =
        open?.fileName !== undefined && bytes !== null ? await probeBrowserPdfSignedOrInconclusive(unlocked ?? initialBlob) : false;
    if (bytes) {
        await browserDocumentStore.write(workingPath, bytes, {expectedDocumentRevisionToken: token, opened: open !== undefined});
    }
    return {
        outcome: res.wasEncrypted ? 'decrypted' : 'plain',
        wasEncrypted: res.wasEncrypted,
        ...(requiresSaveAsOnFirstSave ? {requiresSaveAsOnFirstSave: true as const} : {}),
    } as const;
}
