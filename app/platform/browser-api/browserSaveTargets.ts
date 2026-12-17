import { getManagedDocuments, pdfCopyName } from '@app/utils/managedDocuments';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { isAbortError } from '@contracts/isAbortError';
import { contentOf, contentWitness, sameWitness } from '@document-store/contentWitness';
import { type IPendingPublish, SavePublicationError } from '@document-store/documentDirectory';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import { isRecord } from '@contracts/runtimeGuards';
import { readBrowserStoreStagedArtifact } from '@app/platform/browser/browserStagedArtifact';
import type { IDocumentMutationRevisionOptions, IPdfSaveAsOptions, TDocumentSaveResult } from '@contracts/electronApiDocuments';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { BrowserDocumentSourceChangedError } from '@app/platform/browser/browserDocumentRepository';
import { browserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import {
    destinationFileName,
    downloadDestination,
    fileFact,
    handleDestination,
    handleKeyOf,
    resolveFileHandle,
    runBrowserPublishLock,
    snapshotBlob,
    storeFileHandle,
} from '@app/platform/browser/browserPublication';
import { buildPdfSaveTypes } from '@app/platform/browser-api/browserFileAccepts';
import { ensurePdfExtension } from '@app/platform/browser-api/browserFileName';
import {
    BrowserFileWriteOutcomeError,
    downloadBrowserBytes,
    ensureFileHandleWritePermission,
    pickSaveTarget,
    writeBytesToHandle,
} from '@app/platform/browser-api/browserFilePickerAdapter';
import { BROWSER_QPDF_MAX_INPUT_BYTES } from '@contracts/browserQpdfEngine';
import { getPdfLosslessOptimizationSkipReason, PDF_LOSSLESS_OPTIMIZE_MIN_BYTES } from '@pdf-core/pdfConformanceHelpers';
import { isQpdfSuccessExitCode, QPDF_LOSSLESS_REWRITE_TIMEOUT_MS, shouldKeepPdfOptimizationCandidate } from '@pdf-core/qpdfCommands';
import { runBrowserQpdfCommand } from '@app/platform/browser-api/browserQpdfEngineClient';
import { sha256PdfSourceFile } from '@app/platform/browser-api/browserPageOpsCore';
import { repairBrowserPdfBytes } from '@app/platform/browser-api/browserWorkingCopyService';
import { getBrowserProtectedSignedOriginal } from '@app/platform/browser-api/browserWorkingCopyDecrypt';
import { isStaleFileBlobError } from '@app/platform/browser-api/browserPdfRevision';
import {
    analyzeBrowserPdfConformanceData,
    validateBrowserPdfData,
    validateBrowserPdfFile,
    validateBrowserPdfLoadability,
} from '@app/platform/browser-api/browserPdfValidation';
import { getErrorMessage } from '@app/utils/error';
import { BrowserLogger } from '@app/utils/browserLogger';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import { copyScanCleanupDocumentPreferences } from '@app/utils/browserScanCleanupPreferences';

const BROWSER_SIGNED_ORIGINAL_OVERWRITE_ERROR = 'Cannot overwrite the signed original PDF; choose a different file location.';

async function isSameBrowserFileHandle(left: FileSystemFileHandle, right: FileSystemFileHandle): Promise<boolean> {
    if (left === right) {
        return true;
    }
    if (typeof left.isSameEntry === 'function') {
        try {
            return await left.isSameEntry(right);
        } catch {
            // Fall through to symmetric check.
        }
    }
    if (typeof right.isSameEntry === 'function') {
        try {
            return await right.isSameEntry(left);
        } catch {
            return false;
        }
    }
    return false;
}

async function collectBrowserProtectedOriginalHandles(workingCopyPath: TDocumentRef): Promise<FileSystemFileHandle[]> {
    const protectedOriginal = getBrowserProtectedSignedOriginal(workingCopyPath);
    const entry = await browserDocumentStore.ensureEntry(workingCopyPath).catch(() => null);
    const handles: FileSystemFileHandle[] = [];
    const pushHandle = (candidate: FileSystemFileHandle | null | undefined) => {
        if (candidate && !handles.includes(candidate)) {
            handles.push(candidate);
        }
    };
    pushHandle(protectedOriginal?.handle);
    if (protectedOriginal?.handleKey) {
        pushHandle(await resolveFileHandle(protectedOriginal.handleKey).catch(() => null));
    }
    pushHandle(entry?.saveHandle);
    const destinationKey = handleKeyOf(entry?.doc?.state().destination ?? null);
    if (destinationKey !== null) {
        pushHandle(await resolveFileHandle(destinationKey).catch(() => null));
    }
    const sourceRef = protectedOriginal?.sourceRef ?? entry?.sourceRef ?? null;
    if (sourceRef) {
        const sourceEntry = await browserDocumentStore.ensureEntry(sourceRef).catch(() => null);
        pushHandle(sourceEntry?.saveHandle);
        const sourceDestinationKey = handleKeyOf(sourceEntry?.doc?.state().destination ?? null);
        if (sourceDestinationKey !== null) {
            pushHandle(await resolveFileHandle(sourceDestinationKey).catch(() => null));
        }
    }
    return handles;
}

async function assertBrowserSaveTargetNotProtectedSignedOriginal(
    workingCopyPath: TDocumentRef,
    targetHandle: FileSystemFileHandle | null | undefined,
    forbidOverwriteOriginal: boolean,
): Promise<void> {
    const protectedOriginal = getBrowserProtectedSignedOriginal(workingCopyPath);
    if (!targetHandle || (!protectedOriginal && !forbidOverwriteOriginal)) {
        return;
    }
    const originalHandles = await collectBrowserProtectedOriginalHandles(workingCopyPath);
    for (const candidate of originalHandles) {
        if (await isSameBrowserFileHandle(targetHandle, candidate)) {
            throw new Error(
                protectedOriginal
                    ? BROWSER_SIGNED_ORIGINAL_OVERWRITE_ERROR
                    : 'Cannot overwrite the original PDF with a copy; choose a different file location.',
            );
        }
    }
}

function warnRecentWriteFailure(documentRef: TDocumentRef, error: unknown) {
    if (isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError')) {
        return;
    }
    BrowserLogger.warn('browser-save', 'Could not write Recent Files after saving', {
        key: BROWSER_RECENT_FILES_STORAGE_KEY,
        documentRef,
        error: getErrorMessage(error),
    });
}

type TBrowserSourceSaveOutcome =
    | { canceled: true; pickerAbort?: unknown }
    | {
          canceled: false;
          documentRevision: IDocumentRevisionInfo | undefined;
          refreshError?: unknown;
          pendingPublish?: IPendingPublish | undefined;
      };

async function saveWorkingBytesToSourceWithOutcome(
    workingCopyPath: TDocumentRef,
    revisionOptions?: IDocumentMutationRevisionOptions,
    commitLease?: string,
): Promise<TBrowserSourceSaveOutcome> {
    const entry = await browserDocumentStore.requireEntry(workingCopyPath);
    const destination = entry.doc?.state().destination ?? null;
    const sourceRef = entry.sourceRef ?? null;
    const key = handleKeyOf(destination);
    const handle = key === null ? null : await resolveFileHandle(key);
    let saveAs: string | undefined;
    let picked: FileSystemFileHandle | null = null;
    const externalHost = getExternalDocuments();
    if (handle) {
        await assertBrowserSaveTargetNotProtectedSignedOriginal(workingCopyPath, handle, false);
        await ensureFileHandleWritePermission(handle);
    } else if (externalHost?.newDirectDestination && !externalHost.isWritableDestination?.(destination)) {
        // First Save on Android writes once to Downloads/EVB Viewer/; later Saves update that file in place.
        saveAs = externalHost.newDirectDestination(ensurePdfExtension(entry.saveName));
    } else if (externalHost?.exportPdf && (!destination || destinationFileName(destination))) {
        // Legacy fallback when direct Downloads publication is unavailable.
        saveAs = downloadDestination(pdfCopyName(ensurePdfExtension(entry.saveName), workingCopyPath));
    } else if (destination === null || !entry.doc?.state().baseline) {
        const target = await pickSaveTarget({ suggestedName: ensurePdfExtension(entry.saveName), pickerTypes: buildPdfSaveTypes() });
        if (target.canceled) {
            return { canceled: true };
        }
        picked = target.handle;
        if (picked) {
            await assertBrowserSaveTargetNotProtectedSignedOriginal(workingCopyPath, picked, false);
            await ensureFileHandleWritePermission(picked);
            const pickedKey = browserDocumentRefId(sourceRef ?? workingCopyPath);
            await storeFileHandle(pickedKey, picked);
            saveAs = handleDestination(pickedKey);
        } else {
            saveAs = downloadDestination(ensurePdfExtension(target.fileName));
        }
    }
    let result;
    try {
        result = await browserDocumentStore.save(workingCopyPath, revisionOptions?.expectedDocumentRevisionToken, {
            ...(commitLease === undefined ? {} : { commit: commitLease }),
            ...(saveAs ? { saveAs } : {}),
        });
    } catch (error) {
        if (error instanceof SavePublicationError && error.externalWriteCommitted === false && isAbortError(error.cause)) {
            return { canceled: true, pickerAbort: error.cause };
        }
        throw error;
    }
    if (result.status === 'conflict') {
        throw new BrowserDocumentSourceChangedError(sourceRef ?? workingCopyPath);
    }
    if (result.status === 'needs-save-as') {
        throw new Error('The document has no file to save to; use Save As.');
    }
    if (result.status !== 'saved') {
        throw new Error('The document changed while it was being saved');
    }

    let refreshError: unknown = result.acknowledgmentError;
    const recordRefreshFailure = (step: string, error: unknown) => {
        refreshError ??= error;
        BrowserLogger.warn('browser-save', 'Post-publication step failed after the file was saved', {
            step,
            workingCopyPath,
            error: getErrorMessage(error),
        });
    };
    if (result.acknowledgmentError !== undefined) {
        BrowserLogger.warn('browser-save', 'Manifest acknowledgement failed after the file was saved', {
            workingCopyPath,
            hasPendingPublish: result.pendingPublish !== undefined,
            error: getErrorMessage(result.acknowledgmentError),
        });
    }
    // A picked file takes the source's place, so Recent Files and the next open find it. Without one, the
    // stored copy Recent Files reopens takes the downloaded bytes.
    if (picked && sourceRef) {
        const previousRetention = (await browserDocumentStore.ensureEntry(sourceRef).catch(() => null))?.retention;
        try {
            await browserDocumentStore.setRetention(sourceRef, 'durable');
            await browserDocumentStore.replaceWithHandleBackedDocument(sourceRef, {
                fileSize: 0,
                saveHandle: picked,
                saveName: picked.name,
            });
        } catch (error) {
            if (previousRetention && previousRetention !== 'durable') {
                await browserDocumentStore.setRetention(sourceRef, previousRetention).catch(() => undefined);
            }
            recordRefreshFailure('handle adoption', error);
        }
    }
    const publishedDestination = entry.doc?.state().destination ?? saveAs ?? null;
    const isManagedSource = Boolean(sourceRef && getManagedDocuments()?.manages(sourceRef));
    const isExternalWritable = Boolean(externalHost?.isWritableDestination?.(publishedDestination) && !isManagedSource);
    const shouldRefreshRecentSource = Boolean(sourceRef && (!externalHost?.exportPdf || isExternalWritable));
    const source = shouldRefreshRecentSource ? await browserDocumentStore.ensureEntry(sourceRef!).catch(() => null) : null;
    if (source?.doc && !source.saveHandle && (publishedDestination?.startsWith('download:') || isExternalWritable)) {
        await browserDocumentStore
            .replaceContent(source.ref, workingCopyPath, isExternalWritable ? (publishedDestination ?? undefined) : undefined)
            .catch((error: unknown) => recordRefreshFailure('recent copy refresh', error));
    }
    if (sourceRef && shouldRefreshRecentSource) {
        await browserDocumentStore.touchRecentFile(sourceRef).catch((error: unknown) => warnRecentWriteFailure(sourceRef, error));
    }
    if (source?.doc) {
        browserDocumentStore.unload(source.ref);
    }
    let documentRevision: IDocumentRevisionInfo | undefined;
    try {
        documentRevision = await browserDocumentStore.getDocumentRevision(workingCopyPath);
    } catch (error) {
        recordRefreshFailure('revision refresh', error);
    }
    return {
        canceled: false,
        documentRevision,
        ...(refreshError === undefined ? {} : { refreshError }),
        ...(result.pendingPublish === undefined ? {} : { pendingPublish: result.pendingPublish }),
    };
}

/**
 * Save: commit the edit appended to the working copy under `commitLease`, check its file against the
 * baseline, publish. A document without a file it can check (dropped in, generated, only downloaded) picks
 * one first, the way Save As does, and keeps working on it. Write permission is asked for before the save
 * starts, so no prompt waits inside it. Returns `false` when the picker is cancelled.
 */
export async function saveWorkingBytesToSource(
    workingCopyPath: TDocumentRef,
    revisionOptions?: IDocumentMutationRevisionOptions,
    commitLease?: string,
) {
    const outcome = await saveWorkingBytesToSourceWithOutcome(workingCopyPath, revisionOptions, commitLease);
    if (outcome.canceled) {
        // Legacy native-edit and byte-save callers interpret a false result
        // as invalid output. Preserve a dismissed SAF picker's AbortError.
        if (outcome.pickerAbort !== undefined) {
            throw outcome.pickerAbort;
        }
        return false;
    }
    if (!outcome.documentRevision) {
        throw new SavePublicationError(outcome.refreshError ?? new Error('Document revision unavailable after save'), {
            externalWriteCommitted: true,
            pendingPublish: outcome.pendingPublish,
        });
    }
    return outcome.documentRevision;
}

export async function saveWorkingBytesToSourceStructured(
    workingCopyPath: TDocumentRef,
    revisionOptions?: IDocumentMutationRevisionOptions,
): Promise<TDocumentSaveResult> {
    try {
        const outcome = await saveWorkingBytesToSourceWithOutcome(workingCopyPath, revisionOptions);
        if (outcome.canceled) {
            return { validation: null, ok: false, reason: 'user-canceled', externalWriteCommitted: false };
        }
        return {
            validation: null,
            ok: true,
            externalWriteCommitted: true,
            workingCopyRefreshed: outcome.refreshError === undefined,
            ...(outcome.documentRevision ? { documentRevision: outcome.documentRevision } : {}),
            ...(outcome.refreshError === undefined
                ? {}
                : {
                      warning: {
                          reason: 'refresh-failed' as const,
                          message: getErrorMessage(outcome.refreshError),
                      },
                  }),
        };
    } catch (error) {
        const externalWriteCommitted =
            error instanceof SavePublicationError || error instanceof BrowserFileWriteOutcomeError ? error.externalWriteCommitted : false;
        return {
            ok: false,
            message: getErrorMessage(error),
            validation: null,
            reason:
                error instanceof BrowserDocumentSourceChangedError
                    ? 'original-changed'
                    : externalWriteCommitted === true
                      ? 'refresh-failed'
                      : 'write-failed',
            externalWriteCommitted,
        };
    }
}

/**
 * Desktop's structural finish: a qpdf lossless rewrite, kept only when it is
 * a nonempty, strictly smaller copy that passes its own full check. Returns
 * null to publish `input` unchanged; qpdf works on a copy, so `input` stays
 * intact. Any other failure falls back to `input`. Abort always throws.
 * Callers decide eligibility before calling.
 */
export async function finishBrowserPdfCandidate(
    input: Uint8Array | Blob,
    options: {
        fileName: string;
        signal?: AbortSignal;
    },
): Promise<Uint8Array | null> {
    const { signal } = options;
    const inputSize = input instanceof Blob ? input.size : input.byteLength;
    try {
        signal?.throwIfAborted();
        const result = await runBrowserQpdfCommand('lossless-rewrite', input instanceof Blob ? input : input.slice(), {
            timeoutMs: QPDF_LOSSLESS_REWRITE_TIMEOUT_MS,
            priority: 'batch',
            ...(signal ? { signal } : {}),
        });
        signal?.throwIfAborted();
        const candidate = result.output;
        // The cheap size gate runs before the candidate's full check.
        if (!isQpdfSuccessExitCode(result.exitCode) || !candidate?.byteLength || candidate.byteLength >= inputSize) {
            return null;
        }
        const validation = await validateBrowserPdfData(candidate, options);
        signal?.throwIfAborted();
        return shouldKeepPdfOptimizationCandidate(inputSize, candidate.byteLength, validation) ? candidate : null;
    } catch (error) {
        signal?.throwIfAborted();
        if (isAbortError(error)) {
            throw error;
        }
        return null;
    }
}

/** Ordinary Save As skips optional optimization unless strict analysis proves the PDF eligible. */
async function isEligibleForSaveAsOptimization(source: Uint8Array | Blob, signal?: AbortSignal) {
    try {
        return getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformanceData(source, signal ? { signal } : {})) === null;
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        return false;
    }
}

/**
 * A frontier an operation already finished and validated, with the target
 * picked during the request's user gesture. Save As publishes it as it is.
 */
export interface IBrowserFinalizedPublication {
    kind: 'finalized';
    target: Awaited<ReturnType<typeof pickSaveTarget>>;
    /** The source captured with the operation's input, never reread here. */
    sourceRef: string;
    /** Cancels until the external write commits; bookkeeping then finishes. */
    signal: AbortSignal;
}

function isQuotaExceededError(error: unknown): boolean {
    if (error instanceof Error) {
        return error.name === 'QuotaExceededError';
    }
    return isRecord(error) && error.name === 'QuotaExceededError';
}

async function computeBlobContentWitness(blob: Blob): Promise<string> {
    return contentWitness(blob.size, async (offset, length) => new Uint8Array(await blob.slice(offset, offset + length).arrayBuffer()));
}

async function fileMatchesExpectedWitness(file: File, expectedWitness: string | null): Promise<boolean> {
    if (!expectedWitness) {
        return false;
    }
    const metaFact = fileFact(file);
    if (!sameWitness(metaFact, expectedWitness)) {
        return false;
    }
    if (!contentOf(expectedWitness)) {
        return true;
    }
    const currentContent = await computeBlobContentWitness(file);
    return sameWitness(`${metaFact} ${currentContent}`, expectedWitness);
}

async function ensureReadableBlobForSameHandleOverwrite(
    blob: Blob,
    handle: FileSystemFileHandle,
    expectedWitness: string | null,
    sourceRef: string,
): Promise<Blob> {
    try {
        await blob.slice(0, Math.min(1, blob.size)).arrayBuffer();
        return blob;
    } catch (error) {
        if (!isStaleFileBlobError(error)) {
            throw error;
        }
        const refreshed = await handle.getFile();
        const witness = expectedWitness ?? (blob instanceof File ? fileFact(blob) : null);
        if (!(await fileMatchesExpectedWitness(refreshed, witness))) {
            throw new BrowserDocumentSourceChangedError(sourceRef);
        }
        return refreshed;
    }
}

/**
 * Save As: publishes the working copy, or the staged output that is its next state, to a picked file or a
 * download, and returns the saved file's ref. The shell opens a new working copy of that file and closes
 * this one, so this working copy is left as it is.
 */
export async function savePdfAsFromWorkingCopy(
    workingCopyPath: TDocumentRef,
    saveOptions?: IPdfSaveAsOptions,
    revisionOptions?: IDocumentMutationRevisionOptions,
    publication?: IBrowserFinalizedPublication,
): Promise<TDocumentRef | null> {
    const stagedOutput = saveOptions?.stagedOutput;
    if (stagedOutput && !revisionOptions?.expectedDocumentRevisionToken) {
        throw new Error('Browser staged Save As requires a revision-checked target');
    }
    // A native edit is appended to the working copy itself and published from there, uncommitted.
    const appended = stagedOutput?.path === workingCopyPath ? stagedOutput : undefined;
    if (publication && !stagedOutput) {
        throw new Error('Browser finalized Save As requires a staged output');
    }
    const signal = publication?.signal;
    const expected = { token: revisionOptions?.expectedDocumentRevisionToken };
    const revisionCheckOptions = appended ? { allowStagedBase: true } : { allowStagedBase: false };
    await browserDocumentStore.assertDocumentRevisionCurrent(workingCopyPath, expected.token, revisionCheckOptions);
    const saveTarget = await browserDocumentStore.getSaveTarget(workingCopyPath);
    const previousSourceRef = publication?.sourceRef ?? (await browserDocumentStore.getSourceRef(workingCopyPath));
    const saveResult =
        publication?.target ??
        (await pickSaveTarget({
            suggestedName: ensurePdfExtension(saveTarget.saveName),
            pickerTypes: buildPdfSaveTypes(),
        }));
    if (saveResult.canceled) {
        return null;
    }
    if (saveResult.handle) {
        await assertBrowserSaveTargetNotProtectedSignedOriginal(
            workingCopyPath,
            saveResult.handle,
            saveOptions?.forbidOverwriteOriginal === true,
        );
        await ensureFileHandleWritePermission(saveResult.handle, signal);
    }
    signal?.throwIfAborted();
    // A finalized output is published as the Blob it is, so its size is unbounded; one this Save As checks
    // keeps the whole-input ceiling.
    const staged =
        stagedOutput && !appended
            ? await readBrowserStoreStagedArtifact(browserDocumentStore, stagedOutput, {
                  ...(publication ? {} : { maxBytes: BROWSER_QPDF_MAX_INPUT_BYTES }),
                  sha256: async (blob) => (await sha256PdfSourceFile(blob, signal ? { signal } : {})).sha256,
              })
            : null;
    const appendedContent = appended ? await browserDocumentStore.appendedContent(workingCopyPath, appended.leaseId) : null;
    signal?.throwIfAborted();
    let fileName = saveResult.handle?.name ?? ensurePdfExtension(saveResult.fileName);
    // The working copy's own bytes are one revision's Blob, that of the revision checked above, read once: the
    // checks below read it, and it is what is published, never the working copy as it is by then. Retaining its
    // `instance` and refusing staged bases (`allowStagedBase: false`) ensures neither release+reopen nor a
    // concurrent foreign `stageAppend` can pass the pre-publish check, while an edit+undo back to the same
    // immutable store revision still publishes the already-checked bytes.
    const workingCopyRevision = staged || appendedContent ? null : await browserDocumentStore.readableRevision(workingCopyPath, expected);
    const workingEntry = workingCopyRevision ? await browserDocumentStore.requireEntry(workingCopyPath) : null;
    const workingDestinationKey =
        workingEntry && !workingEntry.doc?.state().current ? handleKeyOf(workingEntry.doc?.state().destination ?? null) : null;
    const backingHandle =
        workingEntry && !workingEntry.doc?.state().current
            ? (workingEntry.saveHandle ?? (workingDestinationKey === null ? null : await resolveFileHandle(workingDestinationKey)))
            : null;
    const overwritesBackingHandle = Boolean(
        saveResult.handle &&
        backingHandle &&
        (saveResult.handle === backingHandle || (await saveResult.handle.isSameEntry?.(backingHandle).catch(() => false))),
    );
    let input: Blob = staged ? staged.blob : (appendedContent ?? workingCopyRevision!.blob);
    let expectedSameHandleWitness =
        overwritesBackingHandle && saveResult.handle
            ? (workingEntry?.doc?.state().baseline ?? (input instanceof File ? fileFact(input) : null))
            : null;
    if (overwritesBackingHandle && saveResult.handle) {
        input = await ensureReadableBlobForSameHandleOverwrite(input, saveResult.handle, expectedSameHandleWitness, previousSourceRef);
        // Freshly opened handle-backed documents may record only size + mtime in their
        // baseline; bind a streaming content-v2 witness from the captured input bytes so
        // the pre-publish conflict check catches same-size/same-mtime external edits.
        if (expectedSameHandleWitness && !contentOf(expectedSameHandleWitness)) {
            expectedSameHandleWitness = `${expectedSameHandleWitness} ${await computeBlobContentWitness(input)}`;
        }
    }
    const publishRevisionToken = workingCopyRevision ? workingCopyRevision.token : expected.token;
    const publishRevisionCheckOptions = workingCopyRevision
        ? { allowStagedBase: false, expectedInstance: workingCopyRevision.instance }
        : revisionCheckOptions;
    let published: Uint8Array | Blob = input;
    const canRefreshWorkingCopyBlob = Boolean(workingCopyRevision && !overwritesBackingHandle);
    const refreshWorkingCopyBlob = async (): Promise<Blob> => {
        if (!workingCopyRevision || overwritesBackingHandle) {
            throw new DOMException('Working copy blob cannot be refreshed', 'NotReadableError');
        }
        await browserDocumentStore.assertDocumentRevisionCurrent(workingCopyPath, workingCopyRevision.token, publishRevisionCheckOptions);
        const refreshed = await browserDocumentStore.readableRevision(workingCopyPath, { token: workingCopyRevision.token });
        if (
            refreshed.instance !== workingCopyRevision.instance ||
            (workingCopyRevision.byteRevision !== undefined && refreshed.byteRevision !== workingCopyRevision.byteRevision) ||
            refreshed.blob.size !== workingCopyRevision.blob.size
        ) {
            await browserDocumentStore.assertDocumentRevisionCurrent(
                workingCopyPath,
                workingCopyRevision.token,
                publishRevisionCheckOptions,
            );
            throw new Error('Browser PDF revision changed during Save As');
        }
        const wasInput = published === input;
        input = refreshed.blob;
        if (wasInput) {
            published = refreshed.blob;
        }
        return refreshed.blob;
    };
    const withFreshWorkingCopyBlob = async <T>(run: (blob: Blob) => Promise<T>): Promise<T> => {
        const initial = input;
        try {
            return await run(initial);
        } catch (error) {
            if (signal?.aborted || !canRefreshWorkingCopyBlob || !isStaleFileBlobError(error)) {
                throw error;
            }
            const refreshed = initial === input ? await refreshWorkingCopyBlob() : input;
            signal?.throwIfAborted();
            return run(refreshed);
        }
    };
    if (!publication) {
        const size = input.size;
        const withinQpdfLimit = size <= BROWSER_QPDF_MAX_INPUT_BYTES;
        // Validate by range in the qpdf worker below the cutoff without materializing full-file
        // buffers; a larger native edit was checked by the engine that appended it, and a larger
        // working copy is checked by the viewer reader.
        let validation = withinQpdfLimit
            ? await withFreshWorkingCopyBlob((blob) =>
                  validateBrowserPdfFile(blob, { fileName: saveTarget.saveName, ...(signal ? { signal } : {}) }),
              )
            : !appendedContent
              ? await withFreshWorkingCopyBlob((blob) => validateBrowserPdfLoadability(blob))
              : null;
        // Damage the file already had is repaired once, by the qpdf rewrite a page edit's recovery uses.
        const repaired =
            withinQpdfLimit && validation?.isValid === false
                ? await withFreshWorkingCopyBlob((blob) => repairBrowserPdfBytes(blob, signal)).catch(() => null)
                : null;
        let optimizationSource: Uint8Array | Blob | null = withinQpdfLimit ? input : null;
        if (repaired) {
            optimizationSource = repaired;
            published = repaired;
            validation = await validateBrowserPdfData(repaired, { fileName: saveTarget.saveName, ...(signal ? { signal } : {}) });
        }
        if (validation && !validation.isValid) {
            throw new Error('Working copy is not a valid PDF');
        }
        const candidate =
            optimizationSource &&
            (saveOptions?.optimizeLossless === true || size >= PDF_LOSSLESS_OPTIMIZE_MIN_BYTES) &&
            (await isEligibleForSaveAsOptimization(optimizationSource, signal))
                ? await finishBrowserPdfCandidate(optimizationSource, { fileName, ...(signal ? { signal } : {}) })
                : null;
        published = candidate ?? published;
    }
    signal?.throwIfAborted();
    // The picker and the checks above take time; an edit made meanwhile is not in this frontier.
    let stagedSelfCopyRef: TDocumentRef | null = null;
    let savedDestination: string | undefined;
    try {
        if (saveResult.handle) {
            // Unmodified self-overwrites still hold the target OS file's Blob; stage it into a
            // durable OPFS transient copy before opening createWritable() on that same OS file.
            // When OPFS is unavailable or full, fall back directly to a single owned Uint8Array
            // instead of holding both a memory-store buffer and a Blob simultaneously.
            if (overwritesBackingHandle && published instanceof Blob) {
                try {
                    stagedSelfCopyRef = await browserDocumentStore.createStoredDocument(fileName, published, {
                        mimeType: 'application/pdf',
                        saveKind: 'pdf',
                        kind: 'output',
                        retention: 'transient',
                        memoryFallback: false,
                    });
                    signal?.throwIfAborted();
                    published = await browserDocumentStore.readableBlob(stagedSelfCopyRef);
                } catch (error) {
                    if (!isQuotaExceededError(error)) {
                        throw error;
                    }
                    signal?.throwIfAborted();
                    published = new Uint8Array(await published.arrayBuffer());
                }
            }
            // The picked file may be one another document saves to; its write waits for that Save's check and hash. An
            // edit that lands while it waits is not in this frontier either.
            const { handle } = saveResult;
            const writesOriginalInputBlob = published === input && canRefreshWorkingCopyBlob;
            await runBrowserPublishLock(async () => {
                await browserDocumentStore.assertDocumentRevisionCurrent(
                    workingCopyPath,
                    publishRevisionToken,
                    publishRevisionCheckOptions,
                );
                if (overwritesBackingHandle) {
                    const currentFile = await handle.getFile();
                    if (!(await fileMatchesExpectedWitness(currentFile, expectedSameHandleWitness))) {
                        throw new BrowserDocumentSourceChangedError(previousSourceRef);
                    }
                }
                if (writesOriginalInputBlob) {
                    try {
                        await writeBytesToHandle(handle, published, signal);
                    } catch (error) {
                        if (signal?.aborted || error instanceof BrowserFileWriteOutcomeError || !isStaleFileBlobError(error)) {
                            throw error;
                        }
                        const refreshed = await refreshWorkingCopyBlob();
                        signal?.throwIfAborted();
                        await writeBytesToHandle(handle, refreshed, signal);
                    }
                } else {
                    await writeBytesToHandle(handle, published, signal);
                }
            }, signal);
        } else {
            // The browser reads a download after it is dispatched, and a staged candidate's store file is removed once
            // the saved copy is adopted, so the download takes its own copy.
            const download =
                published instanceof Blob
                    ? published === input && canRefreshWorkingCopyBlob
                        ? await withFreshWorkingCopyBlob((blob) => snapshotBlob(blob, 'application/pdf'))
                        : await snapshotBlob(published, 'application/pdf')
                    : published;
            signal?.throwIfAborted();
            await browserDocumentStore.assertDocumentRevisionCurrent(workingCopyPath, publishRevisionToken, publishRevisionCheckOptions);
            // A host can present its own Save a copy picker at publication time,
            // or save directly to a user-visible app folder on first Save.
            try {
                const host = getExternalDocuments();
                if (host?.saveDirectPdf && saveOptions?.preferDirectCopy === true && !publication) {
                    const currentEntry = workingEntry ?? (await browserDocumentStore.ensureEntry(workingCopyPath).catch(() => null));
                    const currentDestination = currentEntry?.doc?.state().destination ?? null;
                    const directName =
                        saveOptions.forbidOverwriteOriginal && host.isWritableDestination?.(currentDestination)
                            ? pdfCopyName(fileName, workingCopyPath)
                            : fileName;
                    const blob = download instanceof Blob ? download : new Blob([new Uint8Array(download)], { type: 'application/pdf' });
                    const saved = await host.saveDirectPdf(directName, blob, signal);
                    fileName = saved.name;
                    savedDestination = saved.destination;
                } else if (host?.exportPdf) {
                    const name = publication ? fileName : pdfCopyName(fileName, workingCopyPath);
                    const blob = download instanceof Blob ? download : new Blob([new Uint8Array(download)], { type: 'application/pdf' });
                    fileName = (await host.exportPdf(name, blob, signal, parseDocumentRef(previousSourceRef) ?? undefined)) ?? name;
                } else {
                    await downloadBrowserBytes(download, fileName, 'application/pdf', signal);
                }
            } catch (error) {
                if (!signal?.aborted && isAbortError(error)) {
                    return null;
                }
                throw error;
            }
        }
    } finally {
        if (stagedSelfCopyRef) {
            await browserDocumentStore.remove(stagedSelfCopyRef).catch(() => undefined);
        }
    }
    // The file is published. A picked file is opened through its handle; a downloaded one keeps a stored copy
    // for Recent Files.
    let sourceRef: TDocumentRef;
    try {
        sourceRef = await browserDocumentStore.createStoredDocument(fileName, published, {
            mimeType: 'application/pdf',
            saveKind: 'pdf',
            kind: 'source',
            saveHandle: saveResult.handle,
            ...(saveResult.handle ? { storageMode: 'handle' as const } : {}),
            ...(savedDestination ? { destination: savedDestination } : {}),
        });
    } catch (error) {
        const adoptionError = new Error(
            `Saved copy "${fileName}" was written, but browser document adoption failed: ${getErrorMessage(error)}`,
            { cause: error },
        );
        throw new BrowserFileWriteOutcomeError(adoptionError, true);
    }
    // The browser keys Scan Cleanup settings by document, so the saved file takes them before the workspace
    // adopts it. A refused copy leaves the saved file at the defaults; the save still stands.
    try {
        await copyScanCleanupDocumentPreferences([previousSourceRef, workingCopyPath], sourceRef);
    } catch (error) {
        BrowserLogger.warn('browser-save', 'Scan Cleanup settings were not copied to the saved file', error);
    }
    await browserDocumentStore.touchRecentFile(sourceRef).catch((error: unknown) => warnRecentWriteFailure(sourceRef, error));
    return sourceRef;
}
