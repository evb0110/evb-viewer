import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import {
    getBrowserProtectedSignedOriginal,
    isBrowserProtectedIncompleteOriginal,
    isBrowserProtectedSignedOriginal,
    registerBrowserProtectedSignedOriginal,
} from '@app/platform/browser/browserSignedOriginalProtection';
import { containsPdfEncryptMarker } from '@pdf-core';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { isAbortError } from '@contracts/isAbortError';
import { isPdfDecryptPassword, PDF_DECRYPT_PASSWORD_MAX_BYTES } from '@contracts/pdfDecryptSchemas';
import { PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION } from '@contracts/pdfPageOpsWire.generated';
import { MAX_DOCUMENT_ALLOCATION_BYTES } from '@contracts/electronApiDocuments';
import { getBrowserEngineErrorCode, runBrowserPdfOperation } from '@app/platform/browser-api/browserPdfOperation';
import { buildBrowserByteLimitError } from '@app/platform/browser-api/browserPlatformHelpers';
import {
    handleNormalizeBrowserAppendBaseError,
    normalizeBrowserPdfAppendBase,
    probeBrowserPdfSignedOrInconclusive,
} from '@app/platform/browser-api/browserPdfAppendBase';
import { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import * as v from 'valibot';

export { getBrowserProtectedSignedOriginal, isBrowserProtectedIncompleteOriginal, isBrowserProtectedSignedOriginal };

const ENCRYPT_MARKER_SCAN_CHUNK_BYTES = 256 * 1024;
const ENCRYPT_MARKER_SCAN_OVERLAP_BYTES = 16;

const DECRYPT_REPORT_SCHEMA = v.union([
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('opened'),
        wasEncrypted: v.literal(false),
        revision: v.null(),
    }),
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('rewritten'),
        wasEncrypted: v.literal(true),
        revision: v.nullable(v.pipe(v.number(), v.safeInteger())),
    }),
]);

async function hasPdfEncryptMarkerInBlob(blob: Blob): Promise<boolean> {
    const size = blob.size;
    if (size === 0) {
        return false;
    }
    const step = ENCRYPT_MARKER_SCAN_CHUNK_BYTES - ENCRYPT_MARKER_SCAN_OVERLAP_BYTES;
    for (let offset = 0; offset < size; offset += step) {
        const end = Math.min(size, offset + ENCRYPT_MARKER_SCAN_CHUNK_BYTES);
        const chunk = new Uint8Array(await blob.slice(offset, end).arrayBuffer());
        if (containsPdfEncryptMarker(chunk)) {
            return true;
        }
        if (end >= size) {
            break;
        }
    }
    return false;
}

function mapDecryptFailure(code: string | undefined, message: string) {
    if (code === 'needs-password') {
        return { outcome: 'needs-password', wasEncrypted: true } as const;
    }
    if (code === 'unsupported-filter' || code === 'encrypted') {
        return { outcome: 'unsupported', wasEncrypted: true } as const;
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

const EMPTY_NORMALIZE_APPEND_BASE_RESULT = {
    output: null,
    pagesMissing: false,
    conformanceRepaired: null,
} as const;

async function normalizeAppendBase(input: Blob, fileName: string) {
    if (input.size === 0 || input.size > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
        return EMPTY_NORMALIZE_APPEND_BASE_RESULT;
    }
    try {
        const result = await normalizeBrowserPdfAppendBase(input);
        if (result.output) {
            BrowserLogger.warn('working-copy', 'Rewrote a PDF whose base cannot take an edit');
        }
        return {
            output: result.output,
            pagesMissing: result.pagesMissing === true,
            conformanceRepaired: result.conformanceRepaired ?? null,
        };
    } catch (error) {
        handleNormalizeBrowserAppendBaseError(error, fileName);
        return EMPTY_NORMALIZE_APPEND_BASE_RESULT;
    }
}

async function runDecryptOperation(source: Blob, password?: string) {
    const { output, report } = await runBrowserPdfOperation(
        {
            operation: 'decryptFile',
            ...(password && password.length > 0 ? { payload: password } : {}),
        },
        [source],
    );
    const parsed = v.parse(DECRYPT_REPORT_SCHEMA, report.data, { abortEarly: true });
    if (parsed.outcome === 'rewritten' && !output) {
        throw Object.assign(new Error('Document engine returned malformed decrypt output'), { code: 'invalid-request' });
    }
    return { ...parsed, output };
}

/** Unlocks the working copy with `password` when encrypted and commits any rewrite. */
export async function decryptBrowserWorkingCopy(workingPath: string, password?: string, open?: { fileName?: string }) {
    if (password !== undefined && !isPdfDecryptPassword(password)) {
        throw new Error(`PDF password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
    }
    const { blob: initialBlob, token } = await browserDocumentStore.readableRevision(workingPath);
    if (open !== undefined && initialBlob.size === 0) {
        throw new DocumentOpenRefusalError('empty-pdf', 'The PDF file is empty (0 bytes)', {
            ...(open.fileName === undefined ? {} : { fileName: open.fileName }),
        });
    }

    let res: Awaited<ReturnType<typeof runDecryptOperation>>;
    let normalized: Blob | null = null;
    let pagesMissing = false;
    let conformanceRepaired: Blob | null = null;
    try {
        res = await runDecryptOperation(initialBlob, password);
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        const code = getBrowserEngineErrorCode(error);
        const message = getErrorMessage(error);
        if (code === undefined) {
            if (open !== undefined && password === undefined) {
                BrowserLogger.warn('working-copy', 'The page-ops engine is unavailable; the PDF opens without append admission', {
                    error: message,
                });
                return { outcome: 'plain', wasEncrypted: false } as const;
            }
            throw error;
        }
        if ((code === 'io' || code === 'timeout') && open !== undefined && password === undefined) {
            BrowserLogger.warn('working-copy', 'The page-ops engine is unavailable; the PDF opens without append admission', {
                error: message,
            });
            return { outcome: 'plain', wasEncrypted: false } as const;
        }
        if (
            code === 'too-large' &&
            open !== undefined &&
            password === undefined &&
            initialBlob.size <= MAX_DOCUMENT_ALLOCATION_BYTES &&
            !message.toLowerCase().includes('encrypted pdf')
        ) {
            let maybeEncrypted = true;
            try {
                maybeEncrypted = await hasPdfEncryptMarkerInBlob(initialBlob);
            } catch {
                maybeEncrypted = true;
            }
            if (maybeEncrypted) {
                return { outcome: 'unsupported', wasEncrypted: true } as const;
            }
            BrowserLogger.warn('working-copy', 'The page-ops decrypt probe hit a structural limit; opening without append admission', {
                error: message,
            });
            return { outcome: 'plain', wasEncrypted: false } as const;
        }
        if (code !== 'corrupt-xref' || open?.fileName === undefined) {
            return mapDecryptFailure(code, message);
        }
        const initialNormalized = await normalizeAppendBase(initialBlob, open.fileName);
        if (initialNormalized.output === null) {
            throw new Error(message, { cause: error });
        }
        normalized = initialNormalized.output;
        pagesMissing = initialNormalized.pagesMissing;
        conformanceRepaired = initialNormalized.conformanceRepaired;
        try {
            res = await runDecryptOperation(normalized, password);
        } catch (retryError) {
            if (isAbortError(retryError)) {
                throw retryError;
            }
            return mapDecryptFailure(getBrowserEngineErrorCode(retryError), getErrorMessage(retryError));
        }
    }

    const unlocked = res.outcome === 'rewritten' ? res.output : null;
    if (unlocked !== null) {
        const unlockedNormalized = open?.fileName === undefined ? null : await normalizeAppendBase(unlocked, open.fileName);
        normalized = unlockedNormalized?.output ?? null;
        pagesMissing = pagesMissing || unlockedNormalized?.pagesMissing === true;
        conformanceRepaired = unlockedNormalized?.conformanceRepaired ?? null;
    } else if (normalized === null && open?.fileName !== undefined) {
        const initialNormalized = await normalizeAppendBase(initialBlob, open.fileName);
        normalized = initialNormalized.output;
        pagesMissing = initialNormalized.pagesMissing;
        conformanceRepaired = initialNormalized.conformanceRepaired;
    }
    const bytes = normalized ?? unlocked;
    const isSigned =
        open?.fileName !== undefined && bytes !== null
            ? await probeBrowserPdfSignedOrInconclusive(
                  unlocked ?? initialBlob,
                  conformanceRepaired ? { repairedFallback: conformanceRepaired } : undefined,
              )
            : false;
    const requiresSaveAsOnFirstSave = isSigned || pagesMissing;
    if (bytes) {
        await browserDocumentStore.write(workingPath, bytes, { expectedDocumentRevisionToken: token, opened: open !== undefined });
    }
    if (requiresSaveAsOnFirstSave) {
        await registerBrowserProtectedSignedOriginal(workingPath, {
            signed: isSigned,
            incomplete: pagesMissing,
        });
    }
    return {
        outcome: res.wasEncrypted ? 'decrypted' : 'plain',
        wasEncrypted: res.wasEncrypted,
        ...(requiresSaveAsOnFirstSave ? { requiresSaveAsOnFirstSave: true as const } : {}),
        ...(pagesMissing ? { pagesMissing: true as const } : {}),
    } as const;
}
