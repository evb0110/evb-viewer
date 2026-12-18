import { createAbortError } from '@contracts/isAbortError';
import { getErrorMessage } from '@electron/utils/error';
import { normalizeImageExportFileName } from '@pdf-core/imageExportFileName';
import { BrowserWindow, dialog, screen, type IpcMainInvokeEvent, type WebContents } from 'electron';
import { extname } from 'path';
import { getAutomationSaveDialogPath } from '@electron/utils/dialogDefaultPaths';
import { allowExportPath, requireOpenPath } from '@electron/file-access/openPathCapabilities';
import { getAdmittedDjvuViewingSource, isAllowedDjvuViewingPath } from '@electron/features/djvu/public';
import {
    getWorkingCopyBackingEntry,
    isPinnedDocumentRevisionRef,
    runWithWorkingCopyReadBacking,
} from '@electron/file-access/documentStore';
import {
    exportPdfAsMultiPageTiff,
    exportPdfPagesAsImages,
    IMAGE_EXPORT_ROLLBACK_ERROR_NAME,
} from '@electron/features/image-export/main/export';
import { te } from '@electron/te';
import { isErrnoException } from '@contracts/runtimeGuards';
import {
    IMAGE_EXPORT_PLATFORM_FEATURE,
    assertCaptureImageBudget,
    readCapturePngSize,
    type IImageExportProgress,
    type TImageExportProgressFormat,
} from '@contracts/imageExportPlatformFeature';
import type { TFeatureMainBindings } from '@contracts/platformFeature';
import { clamp } from 'es-toolkit/math';
import { createLogger } from '@electron/utils/createLogger';
import { normalizeOptionalIpcRequestId } from '@electron/utils/ipcLimits';
import { createRequestId, parseRequestId } from '@contracts/shared';
import type { SetOptional } from 'type-fest';
import { createMainJobRegistry, type IMainJobRunContext } from '@electron/operation-lifecycle/createMainJobRegistry';
import { onSenderLifetimeEnd } from '@electron/utils/onSenderLifetimeEnd';
import type { ISerializableErrorEnvelope } from '@contracts/serializableError';

const logger = createLogger('image-export');
type TImageExportFailureReason =
    'errors.export.permissionDenied' | 'errors.export.fileBusy' | 'errors.export.diskFull' | 'errors.export.writeFailed';
const IMAGE_EXPORT_FAILURE_REASONS: Partial<Record<string, TImageExportFailureReason>> = {
    EACCES: 'errors.export.permissionDenied',
    EPERM: 'errors.export.permissionDenied',
    EROFS: 'errors.export.permissionDenied',
    EBUSY: 'errors.export.fileBusy',
    ENOSPC: 'errors.export.diskFull',
    EDQUOT: 'errors.export.diskFull',
};

// Every error under `error`, depth first: itself, what an aggregate wraps, and its cause.
function* walkErrors(error: unknown): Generator {
    yield error;
    if (error instanceof AggregateError) {
        for (const inner of error.errors) {
            yield* walkErrors(inner);
        }
    }
    if (error instanceof Error && error.cause !== undefined) {
        yield* walkErrors(error.cause);
    }
}

// What a person reads (C4): why the export failed, in their language, and what
// became of files it replaced. A filesystem error's own text names hidden
// temporary files, so it goes to the log only.
function describeImageExportFailure(cause: unknown) {
    const errors = [...walkErrors(cause)];
    logger.warn('Image export failed', { errors: errors.map((error) => getErrorMessage(error)) });
    const primary = errors.find((error) => !(error instanceof AggregateError));
    const fsCode = [...walkErrors(primary)].flatMap((error) => (isErrnoException(error) && error.syscall ? [String(error.code)] : []))[0];
    const reason =
        fsCode === undefined ? getErrorMessage(primary) : te(IMAGE_EXPORT_FAILURE_REASONS[fsCode] ?? 'errors.export.writeFailed');
    const outcome = errors.find((error) => error instanceof Error && error.name === IMAGE_EXPORT_ROLLBACK_ERROR_NAME);
    return outcome instanceof Error ? `${reason} ${outcome.message}` : reason;
}

type TImageExportProgressPayload = SetOptional<Omit<IImageExportProgress, 'format' | 'requestId'>, 'percent'>;
interface IImageExportResult {
    success: boolean;
    canceled?: boolean;
    outputPath?: string;
    outputPaths?: string[];
}
type TImageExportError = ISerializableErrorEnvelope<'canceled' | 'failed' | 'duplicate-job-id' | 'not-found-or-unauthorized'>;
type TImageExportJobContext = IMainJobRunContext<IImageExportProgress, IImageExportResult, TImageExportError>;
interface IImageExportOperationContext {
    sender: WebContents;
    senderId: number;
    parentWindow: BrowserWindow | null;
}
const imageExportReplay = IMAGE_EXPORT_PLATFORM_FEATURE.events.onProgress.subscription.replay;
const imageExportJobs = createMainJobRegistry<IImageExportProgress, IImageExportResult, TImageExportError>({
    retention: {
        eventReplayTtlMs: imageExportReplay.terminalRetentionMs,
        terminalRecordTtlMs: imageExportReplay.terminalRetentionMs,
    },
    progress: {
        channel: IMAGE_EXPORT_PLATFORM_FEATURE.eventChannels.onProgress,
        intervalMs: imageExportReplay.intervalMs,
        getEventKey: (progress) => imageExportReplay.key(progress) || null,
    },
    toError: (cause, kind) => ({
        code: kind === 'canceled' ? 'canceled' : kind,
        message:
            kind === 'failed'
                ? describeImageExportFailure(cause ?? 'Image export failed')
                : getErrorMessage(cause ?? 'Image export failed'),
    }),
    terminalProgress: {
        completed: (latest) => ({
            ...latest,
            percent: 100,
            status: 'success',
        }),
        canceled: (latest, error) => ({
            ...latest,
            status: 'canceled',
            error: error.message,
        }),
        failed: (latest, error) => ({
            ...latest,
            status: 'failed',
            error: error.message,
        }),
    },
});

/**
 * A PDF this window may export: its document's working copy, or a revision of it the window pinned. A pin names
 * immutable bytes, so the destination picker and the render read the revision the renderer chose.
 */
export function validatePdfWorkingCopyRef(path: unknown, senderWebContentsId: number) {
    if (!path || typeof path !== 'string' || path.trim() === '') {
        throw new Error('Invalid working copy path');
    }
    const normalizedPath = path.trim();
    if (extname(normalizedPath).toLowerCase() !== '.pdf') {
        throw new Error('Working file must be a PDF');
    }
    if (
        !getWorkingCopyBackingEntry(normalizedPath, senderWebContentsId) &&
        !isPinnedDocumentRevisionRef(normalizedPath, senderWebContentsId)
    ) {
        throw new Error('Path is not a managed working copy');
    }
    return normalizedPath;
}

function validateDjvuSourcePath(path: unknown, senderWebContentsId: number) {
    if (!path || typeof path !== 'string' || path.trim() === '') {
        throw new Error('Invalid DjVu working copy path');
    }
    const normalizedPath = path.trim();
    if (!/\.djvu?$/iu.test(normalizedPath)) {
        throw new Error('Working file must be a DjVu document');
    }
    if (getWorkingCopyBackingEntry(normalizedPath, senderWebContentsId)) {
        return normalizedPath;
    }
    const openPath = requireOpenPath(normalizedPath, senderWebContentsId);
    if (!isAllowedDjvuViewingPath(openPath, senderWebContentsId)) {
        throw new Error('DjVu viewing path is not active');
    }
    return openPath;
}

function prepareImageExportSource(workingCopyPath: string, senderWebContentsId: number, sourceKind: 'pdf' | 'djvu') {
    const normalizedWorkingCopyPath =
        sourceKind === 'pdf'
            ? validatePdfWorkingCopyRef(workingCopyPath, senderWebContentsId)
            : validateDjvuSourcePath(workingCopyPath, senderWebContentsId);
    type TReadOperation<T> = (physicalReadPath: string, assertOriginalUnchanged: () => Promise<void>) => Promise<T>;
    // A PDF ref is a working copy or a pin, which the document store reads; a DjVu may be an open file of its own.
    const readsStoredDocument = sourceKind === 'pdf' || getWorkingCopyBackingEntry(normalizedWorkingCopyPath, senderWebContentsId);
    const readSource = readsStoredDocument
        ? <T>(operation: TReadOperation<T>) =>
              runWithWorkingCopyReadBacking(normalizedWorkingCopyPath, operation, { ownerWebContentsId: senderWebContentsId })
        : async <T>(operation: TReadOperation<T>) => {
              const assertOriginalUnchanged = async () => {
                  requireOpenPath(normalizedWorkingCopyPath, senderWebContentsId);
                  if (!(await getAdmittedDjvuViewingSource(normalizedWorkingCopyPath, senderWebContentsId))) {
                      throw new Error('DjVu viewing path is not active');
                  }
              };
              await assertOriginalUnchanged();
              const result = await operation(normalizedWorkingCopyPath, assertOriginalUnchanged);
              await assertOriginalUnchanged();
              return result;
          };
    return readSource;
}

function buildSuggestedName(pageNumbers: number[] | undefined, format: TImageExportProgressFormat) {
    const extension = format === 'images' ? 'jpg' : 'tiff';
    if (!pageNumbers || pageNumbers.length === 0) {
        return format === 'images' ? 'document-page.jpg' : 'document.tiff';
    }
    if (pageNumbers.length === 1) {
        return `document-page-${String(pageNumbers[0]).padStart(3, '0')}.${extension}`;
    }
    return format === 'images' ? 'document-pages.jpg' : 'document-pages.tiff';
}

function normalizeExportRequestId(requestId: unknown) {
    return parseRequestId(normalizeOptionalIpcRequestId(requestId)) ?? createRequestId('image-export');
}

/** Cancels the export `requestId` names, only when `sender` started it. */
export function cancelImageExport(sender: WebContents, requestId: string) {
    const jobId = parseRequestId(normalizeOptionalIpcRequestId(requestId));
    return { canceled: jobId !== null && imageExportJobs.cancel(jobId, { sender }, 'Image export canceled') };
}

async function runImageExportJob(
    context: IImageExportOperationContext,
    workingCopyPath: string,
    requestId: string | undefined,
    format: TImageExportProgressFormat,
    run: (
        job: TImageExportJobContext,
        reportProgress: (progress: TImageExportProgressPayload) => void,
        beginCommit: () => void,
    ) => Promise<IImageExportResult>,
) {
    const normalizedRequestId = normalizeExportRequestId(requestId);
    let senderLifetimeEnded = false;
    const stopSenderLifetimeWatch = onSenderLifetimeEnd(
        context.sender,
        () => {
            senderLifetimeEnded = true;
        },
        { navigation: true },
    );
    try {
        const initialProgress: IImageExportProgress = {
            requestId: normalizedRequestId,
            format,
            phase: format === 'images' ? 'rendering' : 'combining',
            processed: 0,
            total: 0,
            percent: 0,
            status: 'running',
        };
        let latestProgress = initialProgress;
        let commitStarted = false;
        const handle = imageExportJobs.start({
            jobId: normalizedRequestId,
            owner: { sender: context.sender },
            operation: {
                kind: 'critical-write',
                workingCopyPath,
                cancelOnWorkingCopyClose: true,
            },
            initialProgress,
            ownerLifecycle: {
                destroyed: 'cancel',
                renderProcessGone: 'cancel',
                mainFrameNavigation: 'cancel',
            },
            onCancel: (reason) => {
                logger.warn('Canceled image export operation', { jobId: handle.jobId, reason });
            },
            run: async (job) =>
                run(
                    job,
                    (progress) => {
                        const total = Math.max(1, Math.trunc(progress.total));
                        const processed = clamp(Math.trunc(progress.processed), 0, total);
                        latestProgress = {
                            requestId: normalizedRequestId,
                            format,
                            phase: commitStarted ? 'committing' : progress.phase,
                            processed,
                            total,
                            percent: clamp(progress.percent ?? (processed / total) * 100, 0, 100),
                            status: 'running',
                        };
                        job.publish(latestProgress);
                    },
                    () => {
                        job.signal.throwIfAborted();
                        commitStarted = true;
                        latestProgress = {
                            ...latestProgress,
                            phase: 'committing',
                            status: 'running',
                        };
                        job.markCommitStarted(latestProgress);
                        job.publish(latestProgress);
                    },
                ),
        });
        const terminal = await handle.terminal;
        await handle.settled;
        if (terminal.status === 'completed') {
            const firstOutputPath = terminal.result.outputPath ?? terminal.result.outputPaths?.[0];
            if (!senderLifetimeEnded && terminal.result.success && firstOutputPath) {
                allowExportPath(firstOutputPath, context.sender);
            }
            return terminal.result;
        }
        if (terminal.status === 'canceled') {
            return {
                success: false,
                canceled: true,
            };
        }
        throw new Error(terminal.error.message);
    } finally {
        stopSenderLifetimeWatch();
    }
}

async function showImageExportDialog(
    parentWindow: BrowserWindow | null,
    defaultName: string,
    format: TImageExportProgressFormat,
): Promise<Pick<Electron.SaveDialogReturnValue, 'canceled' | 'filePath'>> {
    const automationTargetPath = getAutomationSaveDialogPath();
    if (automationTargetPath) {
        return {
            canceled: false,
            filePath: automationTargetPath,
        };
    }
    const tiffFilter = {
        name: te('dialogs.tiffImages'),
        extensions: ['tif', 'tiff'],
    };
    const dialogOptions = {
        title: te(format === 'images' ? 'dialogs.exportImages' : 'dialogs.exportMultiPageTiff'),
        defaultPath: normalizeImageExportFileName(defaultName, format === 'images' ? 'jpeg' : 'tiff'),
        filters:
            format === 'images'
                ? [
                      {
                          name: te('dialogs.jpegImages'),
                          extensions: ['jpg', 'jpeg'],
                      },
                      {
                          name: te('dialogs.pngImages'),
                          extensions: ['png'],
                      },
                      tiffFilter,
                  ]
                : [tiffFilter],
    };

    return parentWindow ? dialog.showSaveDialog(parentWindow, dialogOptions) : dialog.showSaveDialog(dialogOptions);
}

function handleExport(
    context: IImageExportOperationContext,
    workingCopyPath: string,
    format: TImageExportProgressFormat,
    pageNumbers?: number[],
    requestId?: string,
    sourceKind: 'pdf' | 'djvu' = 'pdf',
) {
    return runImageExportJob(context, workingCopyPath, requestId, format, async (job, reportProgress, beginCommit) => {
        const readSource = prepareImageExportSource(workingCopyPath, context.senderId, sourceKind);
        const result = await showImageExportDialog(context.parentWindow, buildSuggestedName(pageNumbers, format), format);
        if (result.canceled || !result.filePath || job.signal.aborted) {
            job.terminal.cancel(createAbortError('Image export canceled'));
            return { success: false, canceled: true };
        }
        const multi = format === 'multipage-tiff';
        const target = result.filePath;
        const run = multi ? exportPdfAsMultiPageTiff : exportPdfPagesAsImages;
        const outputPaths = await readSource((source, assertOriginalUnchanged) =>
            run(source, target, {
                sourceKind,
                ...(pageNumbers ? { pageNumbers } : {}),
                signal: job.signal,
                scratch: job.scratch,
                onProgress: reportProgress,
                beforePublish: async () => {
                    await assertOriginalUnchanged();
                    beginCommit();
                },
            }),
        );
        const exported = { success: true, outputPaths, ...(multi ? { outputPath: outputPaths[0]! } : {}) };
        job.handoff(exported);
        return exported;
    });
}

export function handlePdfExportImages(
    context: IImageExportOperationContext,
    path: string,
    pages?: number[],
    requestId?: string,
    source?: 'pdf' | 'djvu',
) {
    return handleExport(context, path, 'images', pages, requestId, source);
}

export function handlePdfExportMultiPageTiff(
    context: IImageExportOperationContext,
    path: string,
    pages?: number[],
    requestId?: string,
    source?: 'pdf' | 'djvu',
) {
    return handleExport(context, path, 'multipage-tiff', pages, requestId, source);
}

function createImageExportOperationContext(context: { sender: WebContents; senderId: number }): IImageExportOperationContext {
    return {
        ...context,
        parentWindow: BrowserWindow.fromWebContents(context.sender),
    };
}

export const imageExportMainBindings = {
    captureCurrentView: async ({ sender }, region) => {
        const window = BrowserWindow.fromWebContents(sender);
        if (!window || sender.isDestroyed()) {
            throw new Error('Capture view is unavailable');
        }
        const zoom = sender.getZoomFactor();
        const [width, height] = window.getContentSize();
        const scale = screen.getDisplayMatching(window.getBounds()).scaleFactor * zoom;
        if (
            zoom !== 1 ||
            width !== region.viewportWidth ||
            height !== region.viewportHeight ||
            Math.abs(scale - region.pixelRatio) > 0.01
        ) {
            throw new Error('Capture viewport changed');
        }
        assertCaptureImageBudget(Math.ceil(region.width * scale), Math.ceil(region.height * scale));
        const image = await sender.capturePage(
            {
                x: region.x,
                y: region.y,
                width: region.width,
                height: region.height,
            },
            { stayHidden: true },
        );
        if (
            image.isEmpty() ||
            sender.isDestroyed() ||
            sender.getZoomFactor() !== zoom ||
            window.getContentSize()[0] !== width ||
            window.getContentSize()[1] !== height
        ) {
            throw new Error('Capture view changed');
        }
        assertCaptureImageBudget(image.getSize().width, image.getSize().height);
        const bytes = new Uint8Array(image.toPNG());
        const size = readCapturePngSize(bytes);
        if (Math.abs(size.width - region.width * scale) > 1 || Math.abs(size.height - region.height * scale) > 1) {
            throw new Error('Capture density changed');
        }
        return bytes;
    },
    exportImages: (context, ...args) => handlePdfExportImages(createImageExportOperationContext(context), ...args),
    exportMultiPageTiff: (context, ...args) => handlePdfExportMultiPageTiff(createImageExportOperationContext(context), ...args),
    cancelExport: ({ sender }, requestId) => cancelImageExport(sender, requestId),
    subscribeProgress: ({ sender }) => imageExportJobs.subscribeOwner({ sender }),
} satisfies TFeatureMainBindings<typeof IMAGE_EXPORT_PLATFORM_FEATURE, IpcMainInvokeEvent>;
