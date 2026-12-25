import { encodePdfPasswordBytes } from '@electron/file-access/workingCopyDecryption';
import { dialog } from 'electron';
import * as v from 'valibot';
import { stat } from 'fs/promises';
import { basename, isAbsolute } from 'path';
import type { ICreatePdfFromInputPathsProgress } from '@electron/image/pdfConversion';
import { PDF_COMBINE_SUPPORTED_IMAGE_EXTENSIONS } from '@pdf-core/documentOpenFileTypes';
import { allowOpenPath, logRejectedOpenPath, requireOpenPath, type TOpenPath } from '@electron/file-access/openPathCapabilities';
import { getRecentFiles } from '@electron/recentFiles';
import { te } from '@electron/te';
import { createLogger } from '@electron/utils/createLogger';
import type { TOpenBatchProgressOperation, TOpenDocumentDirectBatchProgress, TOpenFileResult } from '@contracts/electronApiDocuments';
import type { TRequestId } from '@contracts/shared';
import { createAbortError, isAbortError } from '@contracts/isAbortError';
import { parseRequestId } from '@contracts/shared';
import { DOCUMENT_OPEN_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import { DOCUMENT_DIRECT_OPEN_REQUEST_SCHEMA } from '@contracts/documentsPlatformFeatureSchemas';
import { getErrorMessage } from '@electron/utils/error';
import { normalizeOptionalIpcRequestId } from '@electron/utils/ipcLimits';
import { createIpcProgressPump } from '@electron/utils/createIpcProgressPump';
import { getDocumentsDialogDefaultPath } from '@electron/utils/dialogDefaultPaths';
import { isReservedTempPath } from '@electron/utils/pathValidator';
import { openInputPaths } from '@electron/features/documents/main/openInputPaths.service';
import { errorWithDetails, showOpenDocumentDialogForContext } from '@electron/features/documents/main/documentDialogCommon';
import { PdfDecryptTooLargeError } from '@electron/file-access/workingCopyDecryption';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { encodeSerializableErrorEnvelope, findSerializableErrorEnvelope } from '@contracts/serializableError';
import { NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { parseCombineInputFailure } from '@contracts/pdfCombineErrors';
import type { IDocumentsDialogContext, IDocumentsWebContentsContext } from '@electron/features/documents/documentsContexts';
import { MAX_COMBINE_INPUT_PATHS, MAX_OPEN_INPUT_PATHS } from '@electron/features/documents/public/assertOpenInputPathCount';
import { runtimeConfig } from '@electron/runtimeConfig';

const logger = createLogger('documents-dialogs');
const E2E_OPEN_IMAGE_PATH_ENV = 'EVB_E2E_OPEN_IMAGE_PATH';
/**
 * The direct batch open requests this main process can still cancel, keyed by
 * sender and request id. Every request that carries an id is registered, not
 * just a forced combine: a renderer that bounds its own handoff needs the
 * single-PDF open to be cancellable too, and cancellation must never reach a
 * request another window started.
 */
const activeDirectBatchRequests = new Map<string, AbortController>();

// An expected refusal (a file that changed, is damaged, is gone or is too
// large) is told by the renderer, so it is a warning here, not an error report.
function createDocumentOpenError(error: unknown, failureMessage: string) {
    if (isAbortError(error)) {
        logger.debug('Document open canceled', { failureMessage, error: getErrorMessage(error) });
        return error instanceof Error ? error : createAbortError(getErrorMessage(error));
    }
    const refused = error instanceof DocumentOpenRefusalError || error instanceof PdfDecryptTooLargeError;
    if (refused) {
        logger.warn('Document open refused', { failureMessage, error: getErrorMessage(error) });
    } else {
        logger.error(
            'Document open failed',
            {
                code: 'MAIN_DOCUMENT_OPEN_FAILED',
                cause: error,
            },
            { failureMessage, error: getErrorMessage(error) },
        );
    }
    if (error instanceof PdfDecryptTooLargeError) {
        return new Error(
            encodeSerializableErrorEnvelope({
                code: 'too-large',
                message: getErrorMessage(error),
            }),
        );
    }
    if (error instanceof DocumentOpenRefusalError) {
        // The renderer localizes the code and names the chosen file. The
        // refusal's own message can hold tool output and working-copy paths,
        // so it stays in the main log.
        return new Error(
            encodeSerializableErrorEnvelope({
                code: error.code,
                message: error.code,
                ...(error.fileName === undefined ? {} : { fileName: error.fileName }),
            }),
        );
    }
    const native = findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA);
    if (native && parseCombineInputFailure(native.message)) {
        return new Error(encodeSerializableErrorEnvelope({ code: native.code, message: native.message }));
    }
    return errorWithDetails(te('errors.file.open'), error);
}

function getDirectBatchRequestKey(senderId: number, requestId: string) {
    return `${senderId}:${requestId}`;
}

export function handleCancelOpenDocumentDirectBatch(context: IDocumentsWebContentsContext, requestId: string) {
    const normalizedRequestId = normalizeOptionalIpcRequestId(requestId);
    if (!normalizedRequestId) {
        return false;
    }
    const controller = activeDirectBatchRequests.get(getDirectBatchRequestKey(context.sender.id, normalizedRequestId));
    if (!controller) {
        return false;
    }
    controller.abort(new DOMException('Document open was canceled.', 'AbortError'));
    return true;
}

function createOpenBatchProgressReporter(sender: Electron.WebContents, requestId: TRequestId, operation: TOpenBatchProgressOperation) {
    const pump = createIpcProgressPump<TOpenDocumentDirectBatchProgress>({
        channel: DOCUMENT_OPEN_PLATFORM_FEATURE.eventChannels.onOpenDocumentDirectBatchProgress,
        getTarget: () => sender,
        getKey: (payload) => payload.requestId,
        isTerminal: (payload) => payload.processed >= payload.total,
        onError: (error) => {
            logger.debug('Failed to send open-batch progress update', { error: String(error) });
        },
    });
    return (progress: ICreatePdfFromInputPathsProgress) => {
        pump.enqueue({
            operation,
            requestId,
            ...progress,
        });
    };
}

async function allowRecentFileOpenPath(filePath: string, owner: Electron.WebContents) {
    if (!(await getRecentFiles()).some((file) => file.originalPath === filePath)) {
        return null;
    }
    // A Recent file that no longer resolves is gone, which the renderer names; it is not a refusal.
    return (
        allowOpenPath(filePath, owner) ??
        Promise.reject(
            createDocumentOpenError(
                new DocumentOpenRefusalError('not-found', 'not-found', { fileName: basename(filePath) }),
                'Recent file is gone',
            ),
        )
    );
}

async function openDocumentsFromDialog(
    context: IDocumentsDialogContext,
    options: {
        title: string;
        extensions: string[];
        failureMessage: string;
    },
): Promise<TOpenFileResult | null> {
    const { failureMessage, ...dialogOptions } = options;
    const result = await showOpenDocumentDialogForContext(context, dialogOptions);
    if (result.canceled || result.filePaths.length === 0) {
        return null;
    }

    try {
        return await openInputPaths(result.filePaths, {}, context.sender);
    } catch (err) {
        throw createDocumentOpenError(err, failureMessage);
    }
}

export async function handleOpenPdfDirect(
    context: IDocumentsWebContentsContext,
    filePath: unknown,
    request?: unknown,
): Promise<TOpenFileResult | null> {
    if (typeof filePath !== 'string' || filePath.length === 0) {
        logger.warn('openDocumentDirect received empty path');
        return null;
    }
    const parsedRequest = request === undefined ? null : v.safeParse(DOCUMENT_DIRECT_OPEN_REQUEST_SCHEMA, request);
    if (parsedRequest && !parsedRequest.success) {
        throw new Error(te('errors.file.invalid'));
    }
    const { password, recordRecent } = parsedRequest?.output ?? {};

    let normalizedPath: TOpenPath;
    try {
        normalizedPath = requireOpenPath(filePath, context.sender);
    } catch {
        const recentOpenPath = await allowRecentFileOpenPath(filePath, context.sender);
        if (!recentOpenPath) {
            logRejectedOpenPath(filePath);
            throw new Error(te('errors.file.invalid'));
        }
        normalizedPath = recentOpenPath;
    }

    logger.info('openDocumentDirect request', { path: normalizedPath });
    // The validated password becomes bytes once here; every consumer is done with them when the open settles.
    const passwordBytes = password === undefined ? undefined : encodePdfPasswordBytes(password);
    try {
        const result = await openInputPaths(
            [normalizedPath],
            {
                ...(passwordBytes === undefined ? {} : { passwordBytes }),
                ...(recordRecent === false ? { recordRecent: false } : {}),
            },
            context.sender,
        );
        logger.info('openDocumentDirect result', { path: normalizedPath, kind: result?.kind ?? 'null' });
        return result;
    } catch (err) {
        throw createDocumentOpenError(err, 'Failed to create working copy');
    } finally {
        passwordBytes?.fill(0);
    }
}

export async function handleOpenPdfDirectBatch(
    context: IDocumentsWebContentsContext,
    filePaths: unknown,
    requestId?: string,
    batchOptions?: { forceCombine?: boolean; matchImagePageWidths?: boolean },
): Promise<TOpenFileResult | null> {
    if (!Array.isArray(filePaths) || filePaths.length === 0) {
        return null;
    }
    const maxBatchPaths = batchOptions?.forceCombine === true ? MAX_COMBINE_INPUT_PATHS : MAX_OPEN_INPUT_PATHS;
    if (filePaths.length > maxBatchPaths) {
        throw new Error(`Open batch exceeds maximum size (${maxBatchPaths})`);
    }

    try {
        const normalizedPaths = filePaths
            .filter((path) => typeof path === 'string' && path.length > 0)
            .map((path) => requireOpenPath(path, context.sender));

        const normalizedRequestId = parseRequestId(normalizeOptionalIpcRequestId(requestId));
        const abortController = normalizedRequestId === null ? null : new AbortController();
        const requestKey = normalizedRequestId === null ? null : getDirectBatchRequestKey(context.sender.id, normalizedRequestId);
        if (requestKey && abortController) {
            activeDirectBatchRequests.get(requestKey)?.abort(createAbortError('Superseded document open request'));
            activeDirectBatchRequests.set(requestKey, abortController);
        }
        const options = normalizedRequestId
            ? { onCombineProgress: createOpenBatchProgressReporter(context.sender, normalizedRequestId, 'document-open') }
            : {};
        try {
            return await openInputPaths(
                normalizedPaths,
                {
                    ...options,
                    forceCombine: batchOptions?.forceCombine === true,
                    ...(batchOptions?.matchImagePageWidths === true ? { matchImagePageWidths: true } : {}),
                    ...(abortController ? { signal: abortController.signal } : {}),
                },
                context.sender,
            );
        } finally {
            if (requestKey && activeDirectBatchRequests.get(requestKey) === abortController) {
                activeDirectBatchRequests.delete(requestKey);
            }
        }
    } catch (err) {
        throw createDocumentOpenError(err, 'Failed to create working copy from batch');
    }
}

export async function handleOpenPdfDialog(context: IDocumentsDialogContext): Promise<TOpenFileResult | null> {
    return openDocumentsFromDialog(context, {
        title: te('dialogs.openDocument'),
        extensions: ['pdf', 'djvu', 'djv', ...PDF_COMBINE_SUPPORTED_IMAGE_EXTENSIONS.map((ext) => ext.slice(1))],
        failureMessage: 'Failed to create working copy',
    });
}

export async function handleOpenCombineDialog(context: IDocumentsDialogContext): Promise<TOpenFileResult | null> {
    return openDocumentsFromDialog(context, {
        title: te('dialogs.combineFiles'),
        extensions: ['pdf', ...PDF_COMBINE_SUPPORTED_IMAGE_EXTENSIONS.map((ext) => ext.slice(1))],
        failureMessage: 'Failed to combine files',
    });
}

export async function handleOpenImageDialog(context: IDocumentsDialogContext) {
    const e2eImagePath = runtimeConfig.test.e2eOpenImagePath;
    if (e2eImagePath) {
        if (!isAbsolute(e2eImagePath)) {
            throw new Error(E2E_OPEN_IMAGE_PATH_ENV + ' must be an absolute path');
        }
        const imageStat = await stat(e2eImagePath).catch(() => null);
        if (!imageStat?.isFile() || isReservedTempPath(e2eImagePath)) {
            throw new Error(E2E_OPEN_IMAGE_PATH_ENV + ' must point to an image file');
        }
        allowOpenPath(e2eImagePath, context.sender);
        return e2eImagePath;
    }

    const dialogOptions = {
        title: te('dialogs.openImage'),
        defaultPath: getDocumentsDialogDefaultPath(),
        filters: [
            {
                name: te('dialogs.imagesFilter'),
                extensions: ['apng', 'avif', 'bmp', 'gif', 'jpeg', 'jpg', 'png', 'svg', 'svgz', 'webp', 'ico'],
            },
        ],
        properties: ['openFile'],
    } satisfies Electron.OpenDialogOptions;
    const result = context.parentWindow
        ? await dialog.showOpenDialog(context.parentWindow, dialogOptions)
        : await dialog.showOpenDialog(dialogOptions);

    if (result.canceled || result.filePaths.length === 0) {
        return null;
    }

    const imagePath = result.filePaths[0] ?? null;
    if (imagePath) {
        if (isReservedTempPath(imagePath)) {
            throw new Error(te('errors.file.invalid'));
        }
        allowOpenPath(imagePath, context.sender);
    }
    return imagePath;
}
