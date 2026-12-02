import {parseDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import type {IDocumentDirectOpenRequest, TOpenFileResult} from '@contracts/electronApiDocuments';
import {normalizeNonEmptyStringPaths} from '@contracts/shared';
import {browserDocumentStore, getBrowserDocumentFileName} from '@app/platform/browserDocumentStore';
import {ensurePdfExtension, isDjvuFileName, isPdfFileName} from '@app/platform/browser-api/browserFileName';
import {emitBatchOpenProgress, type IBrowserBatchOpenProgressOptions} from '@app/platform/browser-api/createCombinedPdfFromPaths';
import {isPdfDecryptPassword, PDF_DECRYPT_PASSWORD_MAX_BYTES} from '@contracts/pdfDecryptSchemas';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {MAX_DOCUMENT_ALLOCATION_BYTES} from '@contracts/electronApiDocuments';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {buildBrowserByteLimitError} from '@app/platform/browser-api/browserPlatformHelpers';
import {
    handleNormalizeBrowserAppendBaseError,
    normalizeBrowserPdfAppendBase,
    probeBrowserPdfSignedOrInconclusive,
    runBrowserQpdfCommand,
} from '@app/platform/browser-api/browserQpdfEngineClient';
import {BROWSER_QPDF_MAX_INPUT_BYTES} from '@contracts/browserQpdfEngine';
import {BrowserLogger} from '@app/utils/browserLogger';

async function touchRecentFileForOpen(ref: TDocumentRef, request: IDocumentDirectOpenRequest) {
    if (request.recordRecent === false) {
        return;
    }
    await browserDocumentStore.touchRecentFile(ref);
}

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

/** Unlocks the working copy with `password` when encrypted and commits any rewrite. */
export async function decryptBrowserWorkingCopy(workingPath: string, password?: string, open?: {fileName?: string}) {
    if (password !== undefined && !isPdfDecryptPassword(password)) {
        throw new Error(`PDF password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
    }
    const {blob: initialBlob, token} = await browserDocumentStore.readableRevision(workingPath);
    const decrypt = (source: Blob) => runBrowserPageOpsWorkerRequest('decrypt', {source, password: password ?? ''}, {dedicated: true});
    let res = await decrypt(initialBlob);
    let normalized: Blob | null = null;
    if (isBrowserPageOpsWasmFailure(res)) {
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

/**
 * The open's qpdf rewrite for a revision of an open working copy the page engine could not read, made without
 * asking the append admission; its edit then runs once more. Whether a new revision holds the rewrite.
 */
export async function repairBrowserWorkingCopy(workingPath: string, signal?: AbortSignal) {
    // One revision's file, read by range in the engine's worker, with the token that names it; the write below
    // refuses once the document changed, even by an edit undone again or a staged foreign revision.
    const {blob, token, byteRevision, instance} = await browserDocumentStore.readableRevision(workingPath);
    if (blob.size === 0 || blob.size > BROWSER_QPDF_MAX_INPUT_BYTES) {
        return false;
    }
    const output = await repairBrowserPdfBytes(blob, signal);
    if (output === null) {
        return false;
    }
    await browserDocumentStore.write(workingPath, output, {
        expectedDocumentRevisionToken: token,
        strictRevisionToken: true,
        expectedInstance: instance,
        ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
    });
    return true;
}

/** The open's qpdf rewrite, which rebuilds damage a PDF already had. */
export async function repairBrowserPdfBytes(input: Uint8Array | Blob, signal?: AbortSignal) {
    return (await runBrowserQpdfCommand('rewrite', input, signal ? {signal} : {})).output;
}

type TBrowserWorkingCopyDecryptionResult = Awaited<ReturnType<typeof decryptBrowserWorkingCopy>>;

export function assertBrowserWorkingCopyDecrypted(result: TBrowserWorkingCopyDecryptionResult) {
    if (result.outcome === 'needs-password') {
        throw new Error('PDF decryption requires a password');
    }
    if (result.outcome === 'unsupported') {
        throw new Error('PDF encryption handler is unsupported');
    }
}

export async function createBrowserWorkingCopyFromBytes(options: {
    fileName: string;
    data: Uint8Array | Blob;
    mimeType?: string;
    sourceRef?: TDocumentRef;
    password?: string;
}) {
    // The state of a document whose source is a picked file keeps saving to that file.
    const source = options.sourceRef ? await browserDocumentStore.ensureEntry(options.sourceRef).catch(() => null) : null;
    const workingPath = source?.saveHandle
        ? await browserDocumentStore.cloneAsWorkingCopy(source.ref, options.fileName, undefined, options.data)
        : await browserDocumentStore.createStoredDocument(options.fileName, options.data, {
              mimeType: options.mimeType ?? 'application/pdf',
              saveKind: 'pdf',
              kind: 'working',
              ...(options.sourceRef ? {sourceRef: options.sourceRef} : {}),
          });
    try {
        assertBrowserWorkingCopyDecrypted(await decryptBrowserWorkingCopy(workingPath, options.password));
        return workingPath;
    } catch (error) {
        await browserDocumentStore.remove(workingPath).catch(() => undefined);
        throw error;
    }
}

export async function openDocumentPaths(
    paths: string[],
    progressOptions?: IBrowserBatchOpenProgressOptions,
    request: IDocumentDirectOpenRequest = {},
) {
    const startedAt = Date.now();
    const normalizedPaths = normalizeNonEmptyStringPaths(paths).map((path) => {
        const parsed = parseDocumentRef(path);
        if (parsed === null) {
            throw new TypeError('Browser document paths must be document references');
        }
        return parsed;
    });

    if (normalizedPaths.length === 0) {
        return null;
    }

    const firstPath = normalizedPaths[0];
    if (!firstPath) {
        return null;
    }
    const firstFileName = getBrowserDocumentFileName(firstPath);
    const djvuPaths = normalizedPaths.filter((path) => isDjvuFileName(getBrowserDocumentFileName(path)));

    if (djvuPaths.length > 0) {
        if (normalizedPaths.length === 1 && djvuPaths.length === 1) {
            await touchRecentFileForOpen(firstPath, request);
            emitBatchOpenProgress(progressOptions, 1, 1, startedAt);
            return {
                kind: 'djvu',
                workingPath: '',
                originalPath: firstPath,
            } satisfies TOpenFileResult;
        }
    }

    if (normalizedPaths.length === 1 && isPdfFileName(firstFileName)) {
        const sourcePath = firstPath;
        const sourceEntry = await browserDocumentStore.ensureEntry(sourcePath).catch(() => null);
        // An output already written to a user-picked file handle is durable on disk and opens clean,
        // whereas a transient in-memory/OPFS output (e.g. Scan Cleanup) still needs Save As.
        const isGenerated = sourceEntry?.kind === 'output' && !sourceEntry.saveHandle;
        // A picked file opens with its present bytes: the working copy's baseline is their witness.
        const workingPath = await browserDocumentStore.cloneAsWorkingCopy(sourcePath);
        let published = false;
        try {
            const decryption = await decryptBrowserWorkingCopy(workingPath, request.password, {fileName: firstFileName});
            if (decryption.outcome === 'needs-password') {
                if (!isGenerated) {
                    await touchRecentFileForOpen(sourcePath, request);
                }
                return {
                    kind: 'pdf-needs-password',
                    originalPath: sourcePath,
                } satisfies TOpenFileResult;
            }
            if (decryption.outcome === 'unsupported') {
                return {
                    kind: 'pdf-unsupported-encryption',
                    originalPath: sourcePath,
                } satisfies TOpenFileResult;
            }
            if (!isGenerated) {
                await touchRecentFileForOpen(sourcePath, request);
            }
            browserDocumentStore.unload(sourcePath);
            emitBatchOpenProgress(progressOptions, 1, 1, startedAt);
            published = true;
            return {
                kind: 'pdf',
                workingPath,
                originalPath: sourcePath,
                ...(isGenerated ? {isGenerated: true as const} : {}),
                ...(decryption.requiresSaveAsOnFirstSave ? {requiresSaveAsOnFirstSave: true as const} : {}),
                ...(decryption.wasEncrypted ? {wasEncrypted: true as const} : {}),
            } satisfies TOpenFileResult;
        } finally {
            if (!published) {
                await browserDocumentStore.remove(workingPath).catch(() => undefined);
            }
        }
    }

    const {createCombinedPdfFromPaths} = await import('@app/platform/browser-api/createCombinedPdfFromPaths');
    const generatedName =
        normalizedPaths.length === 1
            ? ensurePdfExtension(firstFileName.replace(/\.[^.]+$/u, ''))
            : ensurePdfExtension(`combined-${Date.now()}`);
    const originalPath = await createCombinedPdfFromPaths(normalizedPaths, progressOptions, {
        fileName: generatedName,
        kind: 'source',
        retention: 'durable',
    });
    const workingPath = await browserDocumentStore.cloneAsWorkingCopy(originalPath);
    await touchRecentFileForOpen(originalPath, request);
    browserDocumentStore.unload(originalPath);

    return {
        kind: 'pdf',
        workingPath,
        originalPath,
        isGenerated: true,
    } satisfies TOpenFileResult;
}
