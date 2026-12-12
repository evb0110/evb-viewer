import { basename, extname } from 'path';
import type { IPdfOptimizeOptions, IPdfOptimizeProgress, IDocumentMutationRevisionOptions } from '@contracts/electronApiDocuments';
import { DOCUMENT_MENU_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import {
    assertQueuedWorkingCopyMutationPreconditions,
    ensureWorkingCopyDirectory,
    getWorkingCopyOriginalPath,
    normalizeExpectedDocumentRevisionToken,
    requireDocumentFile,
    requireOpenDocument,
} from '@electron/file-access/documentStore';
import { enqueueWorkingCopyMutation } from '@electron/file-access/workingCopyMutationQueue';
import { quarantineWorkingCopy } from '@electron/file-access/workingCopyQuarantine';
import {
    captureProtectedSignedOriginalIdentity,
    getProtectedSignedOriginal,
    isSameProtectedSignedOriginalPath,
} from '@electron/features/documents/main/signedOriginalProtection';
import { allowExportPath, allowOpenPath } from '@electron/file-access/openPathCapabilities';
import { isReservedTempPath } from '@electron/utils/pathValidator';
import { addRecentFile } from '@electron/recentFiles';
import { updateRecentFilesMenu } from '@electron/menu';
import { te } from '@electron/te';
import { createIpcProgressPump } from '@electron/utils/createIpcProgressPump';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { normalizeOptionalIpcRequestId } from '@electron/utils/ipcLimits';
import { createRequestId, parseRequestId, type TRequestId } from '@contracts/shared';
import { createLogger } from '@electron/utils/createLogger';
import { showSaveDialogWithExtension } from '@electron/features/documents/main/documentDialogCommon';
import { normalizePdfOptimizeOptions, optimizePdfToFile } from '@electron/features/documents/main/pdfOptimization';
import type { IDocumentsDialogContext, IDocumentsWebContentsContext } from '@electron/features/documents/documentsContexts';

const logger = createLogger('documents-pdfOptimization');

export function getSuggestedOptimizeName(workingPath: string, senderWebContentsId: number) {
    const originalPath = getWorkingCopyOriginalPath(workingPath, senderWebContentsId)?.originalPath;
    const sourceName = originalPath ? basename(originalPath) : basename(workingPath);
    const extension = extname(sourceName).toLowerCase() || '.pdf';
    const stem = basename(sourceName, extname(sourceName));
    return `${stem}-optimized${extension === '.pdf' ? extension : '.pdf'}`;
}

/** Sends a run's progress to the window that started it. */
export function createOptimizeProgressReporter(context: IDocumentsWebContentsContext, requestId: TRequestId) {
    const pump = createIpcProgressPump<IPdfOptimizeProgress>({
        channel: DOCUMENT_MENU_PLATFORM_FEATURE.eventChannels.onPdfOptimizeProgress,
        getTarget: () => context.sender,
        getKey: (payload) => payload.requestId,
        isTerminal: (payload) => payload.phase === 'complete',
        onError: (error) => {
            logger.debug('Failed to send PDF optimize progress', { error: getErrorMessage(error) });
        },
    });

    return (progress: IPdfOptimizeProgress) => {
        if (progress.requestId === requestId) {
            pump.enqueue(progress);
        }
    };
}

export async function handleOptimizePdfAsCopy(
    context: IDocumentsDialogContext,
    workingPath: string,
    rawOptions: IPdfOptimizeOptions,
    rawRequestId?: string,
    revisionOptions?: IDocumentMutationRevisionOptions,
) {
    const normalizedWorkingPath = typeof workingPath === 'string' ? workingPath.trim() : '';
    if (!normalizedWorkingPath) {
        throw new Error('Invalid file path');
    }
    const options = normalizePdfOptimizeOptions(rawOptions);
    const requestId = parseRequestId(normalizeOptionalIpcRequestId(rawRequestId)) ?? createRequestId('pdf-optimize');
    const expectedDocumentRevisionToken = normalizeExpectedDocumentRevisionToken(revisionOptions);

    if (!(await ensureWorkingCopyDirectory(normalizedWorkingPath, context.senderId))) {
        throw new Error('Working copy path is not managed');
    }

    const targetPath = await showSaveDialogWithExtension(context, {
        title: te('dialogs.saveOptimizedPdfAs'),
        defaultPath: getSuggestedOptimizeName(normalizedWorkingPath, context.senderId),
        filterName: te('dialogs.pdfFiles'),
        extension: 'pdf',
    });
    if (!targetPath) {
        return {
            outcome: 'cancelled' as const,
            path: null,
            validation: null,
            preset: options.preset,
            originalBytes: null,
            optimizedBytes: null,
            optimizedPages: null,
            pageCount: null,
        };
    }
    if (isReservedTempPath(targetPath)) {
        throw new Error('Invalid file path: cannot save into reserved application directory');
    }
    const assertTargetNotOriginal = async (entry: ReturnType<typeof requireOpenDocument>) => {
        const destination = entry.doc.state().destination;
        const identity =
            getProtectedSignedOriginal(entry) ??
            (destination ? await captureProtectedSignedOriginalIdentity(destination, entry.admission) : null);
        if (identity && (await isSameProtectedSignedOriginalPath(targetPath, identity))) {
            throw new Error('Cannot overwrite the original PDF with an optimized copy; choose a different file location.');
        }
    };
    await assertTargetNotOriginal(requireOpenDocument(normalizedWorkingPath, context.senderId));

    const result = await enqueueWorkingCopyMutation(normalizedWorkingPath, async (operation) => {
        await assertQueuedWorkingCopyMutationPreconditions(normalizedWorkingPath, expectedDocumentRevisionToken);
        if (!(await ensureWorkingCopyDirectory(normalizedWorkingPath, context.senderId))) {
            throw new Error('Working copy path is not managed');
        }
        const currentEntry = requireOpenDocument(normalizedWorkingPath, context.senderId);
        // Re-check inside the mutation queue in case a queued Save As changed the destination.
        await assertTargetNotOriginal(currentEntry);

        const source = await requireDocumentFile(currentEntry);
        try {
            return await optimizePdfToFile(source, targetPath, options, {
                requestId,
                signal: operation.signal,
                cancelGroup: operation.cancelGroup,
                onProgress: createOptimizeProgressReporter(context, requestId),
            });
        } catch (error) {
            const detail = getUnprovenNativeTerminationDetail(error);
            if (detail !== undefined) {
                quarantineWorkingCopy(source, detail);
            }
            throw error;
        }
    });

    if (result.path) {
        allowOpenPath(result.path, context.sender);
        allowExportPath(result.path, context.sender);
        await addRecentFile(result.path);
        updateRecentFilesMenu();

        context.parentWindow?.setRepresentedFilename(result.path);
    }

    return result;
}
