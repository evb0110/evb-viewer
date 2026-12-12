import { randomUUID } from 'node:crypto';
import { rm } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { DamagedDocumentError, SavePublicationError, type TSaveResult } from '@document-store/documentDirectory';
import { copyNewWorkingFile } from '@document-store/nodeStorePort';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import type { IDocumentMutationRevisionOptions, TDocumentSaveResult } from '@contracts/electronApiDocuments';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import { getErrorMessage } from '@electron/utils/error';
import {
    assertQueuedWorkingCopyMutationPreconditions,
    getDocumentRevisionInfo,
    normalizeExpectedDocumentRevisionToken,
    requireDocumentFile,
    requireOpenDocument,
    saveOpenDocument,
    type IOpenDocument,
} from '@electron/file-access/documentStore';
import { explainWriteRefusal } from '@electron/file-access/explainWriteRefusal';
import { validatePdfFile, validatePdfFileForSave } from '@electron/features/documents/main/pdfConformance';
import { enqueueWorkingCopyMutation } from '@electron/file-access/workingCopyMutationQueue';
import { rewritePdfWithQpdf } from '@electron/pdf/pdfAppendBase';
import { createLogger } from '@electron/utils/createLogger';
import { optimizeLargePdfForOrdinarySave, optimizePdfForSave } from '@electron/features/documents/main/pdfSaveAsOptimization';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';

const logger = createLogger('working-copy-save');

function requireSenderId(context: IDocumentsSenderIdContext): number {
    if (typeof context.senderId !== 'number') {
        throw new Error('Missing sender identity');
    }
    return context.senderId;
}

function createOriginalChangedValidationResult(): IPdfValidationResult {
    return {
        isValid: false,
        tool: 'qpdf',
        errors: ['Original file changed on disk; save skipped to avoid overwriting external edits'],
        warnings: [],
    };
}

/**
 * The renderer's view of a Save. A save that found the PDF changed elsewhere after displacing it published the
 * document and kept those bytes beside the PDF: it is reported as refused, naming that file, as T3 asks.
 */
export function toDocumentSaveResult(
    entry: IOpenDocument,
    result: TSaveResult,
    validation: IPdfValidationResult | null,
): TDocumentSaveResult {
    switch (result.status) {
        case 'saved':
            if (result.acknowledgmentError !== undefined) {
                logger.warn('Working-copy save published with an unacknowledged manifest', {
                    channel: 'file:saveStructured',
                    phase: 'acknowledge',
                    externalWriteCommitted: true,
                    hasPendingPublish: result.pendingPublish !== undefined,
                    error: getErrorMessage(result.acknowledgmentError),
                });
            }
            return result.keptOriginal === undefined
                ? {
                      ok: true,
                      externalWriteCommitted: true,
                      workingCopyRefreshed: result.acknowledgmentError === undefined,
                      documentRevision: getDocumentRevisionInfo(entry),
                      validation,
                      ...(result.acknowledgmentError === undefined
                          ? {}
                          : {
                                warning: {
                                    reason: 'refresh-failed' as const,
                                    message: getErrorMessage(result.acknowledgmentError),
                                },
                            }),
                  }
                : {
                      ok: false,
                      reason: 'original-changed',
                      keptFilePath: result.keptOriginal,
                      externalWriteCommitted: true,
                      validation,
                  };
        case 'conflict':
            if (result.acknowledgmentError !== undefined) {
                logger.warn('Working-copy save conflict left pending publish for recovery', {
                    channel: 'file:saveStructured',
                    phase: 'acknowledge-conflict',
                    keptFilePath: result.keptOriginal ?? null,
                    hasPendingPublish: result.pendingPublish !== undefined,
                    error: getErrorMessage(result.acknowledgmentError),
                });
            }
            return {
                ok: false,
                reason: 'original-changed',
                ...(result.keptOriginal === undefined ? {} : { keptFilePath: result.keptOriginal }),
                externalWriteCommitted: false,
                validation: null,
            };
        case 'stale-revision':
            return { ok: false, reason: 'stale', externalWriteCommitted: false, validation: null };
        case 'needs-save-as':
            return {
                ok: false,
                reason: 'unsupported',
                message: 'This document has no file to save to; use Save As',
                externalWriteCommitted: false,
                validation: null,
            };
    }
}

/** A temporary file beside the document's revisions, so committing it clones it. */
function documentTempPath(entry: IOpenDocument, label: string) {
    return join(dirname(entry.ref), `.${label}-${randomUUID()}.pdf`);
}

/**
 * Prepares new bytes with a native tool from the current ones, validates them, and saves them: the commit makes
 * them the working copy's revision before anything is published.
 */
async function saveRewritten(
    entry: IOpenDocument,
    token: ReturnType<typeof normalizeExpectedDocumentRevisionToken>,
    rewrite: (currentPath: string, outputPath: string) => Promise<IPdfValidationResult | null>,
) {
    const tempPath = documentTempPath(entry, 'save');
    try {
        const optimized = await rewrite(await requireDocumentFile(entry), tempPath);
        const validation = optimized ?? (await validatePdfFile(tempPath));
        if (!validation.isValid) {
            return validation;
        }
        const saved = await saveOpenDocument(entry, token, { commit: { kind: 'move', file: tempPath } });
        if (saved.status === 'saved' && saved.acknowledgmentError !== undefined) {
            logger.warn('Rewritten working-copy save published with an unacknowledged manifest', {
                phase: 'acknowledge',
                externalWriteCommitted: true,
                hasPendingPublish: saved.pendingPublish !== undefined,
                error: getErrorMessage(saved.acknowledgmentError),
            });
        }
        return saved.status === 'saved' && saved.keptOriginal === undefined ? validation : createOriginalChangedValidationResult();
    } finally {
        await rm(tempPath, { force: true }).catch(() => undefined);
    }
}

async function runNativePdfSaveMutation(
    context: IDocumentsSenderIdContext,
    workingPath: string,
    options: IDocumentMutationRevisionOptions | undefined,
    rewrite: (currentPath: string, outputPath: string) => Promise<IPdfValidationResult | null>,
    failureMessage: string,
): Promise<IPdfValidationResult> {
    const entry = requireOpenDocument(typeof workingPath === 'string' ? workingPath.trim() : '', requireSenderId(context));
    const token = normalizeExpectedDocumentRevisionToken(options);
    try {
        return await enqueueWorkingCopyMutation(entry.ref, async () => {
            await assertQueuedWorkingCopyMutationPreconditions(entry.ref, token);
            return saveRewritten(entry, token, rewrite);
        });
    } catch (err) {
        const rootError = err instanceof SavePublicationError ? err.cause : err;
        const explainedMessage = `${failureMessage}: ${getErrorMessage(await explainWriteRefusal(rootError, entry.originalPath ?? ''))}`;
        if (err instanceof SavePublicationError && err.externalWriteCommitted !== false) {
            throw new Error(
                encodeSerializableErrorEnvelope({
                    code: 'save-publication-outcome',
                    message: explainedMessage,
                    details: { externalWriteCommitted: err.externalWriteCommitted },
                }),
                { cause: err },
            );
        }
        throw new Error(explainedMessage, { cause: err });
    }
}

/** Save: the working copy's bytes, validated, replace the PDF after the check. Nothing new is committed first. */
export async function handleFileSaveStructured(
    context: IDocumentsSenderIdContext,
    workingPath: string,
    options?: IDocumentMutationRevisionOptions,
): Promise<TDocumentSaveResult> {
    const senderId = requireSenderId(context);
    const entry = requireOpenDocument(typeof workingPath === 'string' ? workingPath.trim() : '', senderId);
    const token = normalizeExpectedDocumentRevisionToken(options);
    try {
        return await enqueueWorkingCopyMutation(entry.ref, async () => {
            await assertQueuedWorkingCopyMutationPreconditions(entry.ref, token);
            const { current, dirty } = entry.doc.state();
            const validation = current && dirty ? await validatePdfFileForSave(await requireDocumentFile(entry)) : null;
            if (validation && !validation.isValid) {
                logger.warn('Structured working-copy save rejected', {
                    channel: 'file:saveStructured',
                    phase: 'validate-before-publish',
                    error: validation.errors[0] ?? null,
                });
                return { ok: false, reason: 'validation-failed', externalWriteCommitted: false, validation };
            }
            return toDocumentSaveResult(entry, await saveOpenDocument(entry, token), validation);
        });
    } catch (err) {
        const rootError = err instanceof SavePublicationError ? err.cause : err;
        const error = await explainWriteRefusal(rootError, entry.originalPath ?? '');
        const externalWriteCommitted = err instanceof SavePublicationError ? err.externalWriteCommitted : false;
        logger.warn('Structured working-copy save failed', {
            channel: 'file:saveStructured',
            phase: 'publish',
            externalWriteCommitted,
            error: getErrorMessage(error),
        });
        return {
            ok: false,
            reason:
                rootError instanceof DamagedDocumentError
                    ? 'working-copy-missing'
                    : externalWriteCommitted === true
                      ? 'refresh-failed'
                      : 'write-failed',
            message: getErrorMessage(error),
            externalWriteCommitted,
            validation: null,
        };
    }
}

export async function handleRepairPdfSave(
    context: IDocumentsSenderIdContext,
    workingPath: string,
    options?: IDocumentMutationRevisionOptions,
): Promise<IPdfValidationResult> {
    return runNativePdfSaveMutation(
        context,
        workingPath,
        options,
        async (currentPath, outputPath) => {
            await rewritePdfWithQpdf(currentPath, outputPath);
            return optimizeLargePdfForOrdinarySave(outputPath);
        },
        'Failed to repair and save',
    );
}

export async function handleOptimizePdfForInteraction(
    context: IDocumentsSenderIdContext,
    workingPath: string,
    options?: IDocumentMutationRevisionOptions,
): Promise<IPdfValidationResult> {
    return runNativePdfSaveMutation(
        context,
        workingPath,
        options,
        async (currentPath, outputPath) => {
            await copyNewWorkingFile(currentPath, outputPath);
            return optimizePdfForSave(outputPath, {
                force: true,
                label: 'qpdf(optimize-current-pdf)',
            });
        },
        'Failed to optimize PDF',
    );
}
