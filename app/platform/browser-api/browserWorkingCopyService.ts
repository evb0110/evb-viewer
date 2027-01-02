import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IDocumentDirectOpenRequest, TOpenFileResult } from '@contracts/electronApiDocuments';
import { normalizeNonEmptyStringPaths } from '@contracts/shared';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { inheritBrowserProtectedOriginal } from '@app/platform/browser/browserProtectedOriginal';
import {
    ensurePdfExtension,
    isDjvuFileName,
    isPdfFileName,
    isSupportedBrowserOpenFileName,
} from '@app/platform/browser-api/browserFileName';
import { emitBatchOpenProgress, type IBrowserBatchOpenProgressOptions } from '@app/platform/browser-api/documentsMenuCapability';
import { decryptBrowserWorkingCopy } from '@app/platform/browser-api/browserWorkingCopyDecrypt';
import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';

export { decryptBrowserWorkingCopy } from '@app/platform/browser-api/browserWorkingCopyDecrypt';

async function touchRecentFileForOpen(ref: TDocumentRef, request: IDocumentDirectOpenRequest) {
    if (request.recordRecent === false) {
        return;
    }
    await browserDocumentStore.touchRecentFile(ref);
}

/**
 * The open's structural rewrite for a revision of an open working copy the page engine could not read, made without
 * asking the append admission; its edit then runs once more. Whether a new revision holds the rewrite.
 */
export async function repairBrowserWorkingCopy(workingPath: string, signal?: AbortSignal) {
    // One revision's file, read in the engine's worker, with the token that names it; the write below
    // refuses once the document changed, even by an edit undone again or a staged foreign revision.
    const { blob, token, byteRevision, instance } = await browserDocumentStore.readableRevision(workingPath);
    if (blob.size === 0 || blob.size > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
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
        ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
    });
    return true;
}

/** The open's structural rewrite, which rebuilds damage a PDF already had. */
export async function repairBrowserPdfBytes(input: Blob, signal?: AbortSignal) {
    return (await runBrowserEngine({ kind: 'pdf-structure', options: { kind: 'rewrite' } }, [input], { signal })).output;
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
    sourceWorkingPath?: TDocumentRef;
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
              ...(options.sourceRef ? { sourceRef: options.sourceRef } : {}),
          });
    try {
        assertBrowserWorkingCopyDecrypted(await decryptBrowserWorkingCopy(workingPath, options.password));
        await inheritBrowserProtectedOriginal(workingPath, options.sourceWorkingPath);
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
        // A finished result found again after a restart is known only by its unsaved bytes.
        const sourceState = sourceEntry?.kind === 'source' ? sourceEntry.doc?.state() : undefined;
        const isUnsavedResult = sourceState?.dirty === true && sourceState.destination === null;
        const isGenerated = isUnsavedResult || (sourceEntry?.kind === 'output' && !sourceEntry.saveHandle);
        // A picked file opens with its present bytes: the working copy's baseline is their witness.
        // A transient generated output has never been saved to disk, so its working copy starts unsaved and recoverable.
        const workingPath = await browserDocumentStore.cloneAsWorkingCopy(
            sourcePath,
            undefined,
            undefined,
            undefined,
            isGenerated ? { unsaved: true } : undefined,
        );
        let published = false;
        try {
            const decryption = await decryptBrowserWorkingCopy(workingPath, request.password, { fileName: firstFileName });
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
            if (isGenerated) {
                await browserDocumentStore.handOver(sourcePath);
            } else {
                await touchRecentFileForOpen(sourcePath, request);
            }
            browserDocumentStore.unload(sourcePath);
            emitBatchOpenProgress(progressOptions, 1, 1, startedAt);
            published = true;
            return {
                kind: 'pdf',
                workingPath,
                originalPath: sourcePath,
                ...(isGenerated ? { isGenerated: true as const } : {}),
                ...(decryption.requiresSaveAsOnFirstSave ? { requiresSaveAsOnFirstSave: true as const } : {}),
                ...(decryption.pagesMissing ? { pagesMissing: true as const } : {}),
                ...(decryption.wasEncrypted ? { wasEncrypted: true as const } : {}),
            } satisfies TOpenFileResult;
        } finally {
            if (!published) {
                await browserDocumentStore.remove(workingPath).catch(() => undefined);
            }
        }
    }

    const unsupportedPath = normalizedPaths.find((path) => !isSupportedBrowserOpenFileName(getBrowserDocumentFileName(path)));
    if (unsupportedPath) {
        const unsupportedFileName = getBrowserDocumentFileName(unsupportedPath);
        throw new DocumentOpenRefusalError('unsupported-file-type', `Unsupported file type: ${unsupportedFileName}`, {
            fileName: unsupportedFileName,
        });
    }

    const { createCombinedPdfFromPaths } = await import('@app/platform/browser-api/createCombinedPdfFromPaths');
    const isSingleImage = normalizedPaths.length === 1;
    const singleSource = isSingleImage ? await browserDocumentStore.ensureEntry(firstPath).catch(() => null) : null;
    const keepUnsaved = !isSingleImage || singleSource?.doc?.state().dirty === true;
    const generatedName = isSingleImage
        ? ensurePdfExtension(firstFileName.replace(/\.[^.]+$/u, ''))
        : ensurePdfExtension(`combined-${Date.now()}`);
    const originalPath = await createCombinedPdfFromPaths(normalizedPaths, progressOptions, {
        fileName: generatedName,
        kind: 'source',
        retention: 'durable',
        ...(keepUnsaved ? {} : { unsaved: false }),
    });
    const workingPath = await browserDocumentStore.cloneAsWorkingCopy(
        originalPath,
        undefined,
        undefined,
        undefined,
        keepUnsaved ? { unsaved: true } : undefined,
    );
    if (keepUnsaved) {
        await browserDocumentStore.handOver(originalPath);
    }
    await touchRecentFileForOpen(originalPath, request);
    browserDocumentStore.unload(originalPath);
    for (const inputPath of normalizedPaths) {
        const inputName = getBrowserDocumentFileName(inputPath);
        if (!isPdfFileName(inputName) && !isDjvuFileName(inputName)) {
            await browserDocumentStore.handOver(inputPath);
        }
        browserDocumentStore.unload(inputPath);
    }

    return {
        kind: 'pdf',
        workingPath,
        originalPath,
        ...(keepUnsaved ? { isGenerated: true } : { requiresSaveAsOnFirstSave: true as const }),
    } satisfies TOpenFileResult;
}
