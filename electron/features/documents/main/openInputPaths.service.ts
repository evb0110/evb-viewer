import type { WebContents } from 'electron';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { withForegroundDocumentOpen } from '@electron/bootstrap/startupWorkProfile';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { stat } from 'fs/promises';
import { basename, join } from 'path';
import {
    buildCombinedPdfOutputPath,
    createPdfFileFromInputPaths,
    type ICreatePdfFromInputPathsProgress,
    isDjvuPath,
    isPdfPath,
    isSupportedOpenPath,
} from '@electron/image/pdfConversion';
import { createDocumentFromFile, openFileAsDocument } from '@electron/features/documents/main/documentWorkingCopyHandlers';
import { PdfDecryptAttemptError } from '@electron/file-access/workingCopyDecryption';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { cleanupWorkingCopy, type IOpenDocument } from '@electron/file-access/documentStore';
import { allowOpenPaths, requireOpenPath } from '@electron/file-access/openPathCapabilities';
import { te } from '@electron/te';
import { createLogger } from '@electron/utils/createLogger';
import { addRecentInputs } from '@electron/features/documents/main/addRecentInputs.service';
import { getErrorMessage } from '@electron/utils/error';
import { normalizeExistingPath } from '@electron/utils/normalizeExistingPath';
import { isReservedTempPath } from '@electron/utils/pathValidator';
import { MAX_DOCUMENT_ALLOCATION_BYTES, type TOpenFileResult } from '@contracts/electronApiDocuments';
import { PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS } from '@contracts/pdfCombineOutputPolicy';
import { requireDocumentRef } from '@contracts/documentRef';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { abortErrorFromSignal } from '@electron/utils/abort';
import { mainJobBroker, type IJobResourceVector } from '@electron/resources/jobBroker';
import { assertOpenInputPathCount, MAX_COMBINE_INPUT_PATHS } from '@electron/features/documents/public/assertOpenInputPathCount';
import { isScanCleanupGeneratedOutputPath, touchScanCleanupGeneratedOutput } from '@electron/features/scan-cleanup/public/generatedOutputs';
import { findKeptOriginal } from '@electron/file-access/keptOriginalNotices';
import {
    adoptPreflightOpeningGeometry,
    cancelOpeningPageGeometry,
    registerNativePdfSenderCleanup,
    startOpeningPageGeometry,
} from '@electron/features/documents/main/openingPageGeometryOwner';
import { PAGE_OPS_WASM_RESOURCES } from '@electron/native-tools/pdfPageOpsWorkerClient';

const PDF_OPEN_ADMISSION_TIMEOUT_MS = 15_000;

const logger = createLogger('documents-open-service');

interface IOpenInputPathsOptions {
    onCombineProgress?: (progress: ICreatePdfFromInputPathsProgress) => void;
    signal?: AbortSignal;
    forceCombine?: boolean;
    matchImagePageWidths?: boolean;
    /** The password's UTF-8 bytes; the IPC handler that made them zeros them after this open settles. */
    passwordBytes?: Uint8Array;
    /** False when a session restore reopens a held tab: Recent Files keeps its last real open. */
    recordRecent?: boolean;
}

function getOwnerWebContentsId(owner: WebContents) {
    return owner.id;
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

function createOpenInputPathsAbortLifecycle(owner: WebContents, operationPath: string, externalSignal?: AbortSignal) {
    const mainOperation = registerMainOperation({
        kind: 'abortable-work',
        ownerWebContentsId: getOwnerWebContentsId(owner),
        workingCopyPath: operationPath,
    });
    const stopSenderLifetime = registerNativePdfSenderCleanup(
        owner,
        mainOperation.abort,
        'Renderer navigation canceled open input paths operation',
    );
    return {
        signal: AbortSignal.any([mainOperation.signal, ...(externalSignal ? [externalSignal] : [])]),
        cleanup: () => {
            stopSenderLifetime();
            mainOperation.complete();
        },
    };
}

function probeInputFileSize(filePath: string) {
    return stat(filePath).then(
        (fileStat) => fileStat.size,
        () => 0,
    );
}

function createPdfNativeWriteResources(inputBytes: number): IJobResourceVector {
    return {
        cpuTokens: 1,
        estimatedResidentBytes: Math.min(
            256 * 1024 * 1024,
            Math.max(PAGE_OPS_WASM_RESOURCES.estimatedResidentBytes, Math.ceil(inputBytes / 2)),
        ),
        nativeProcesses: 1,
        ioWeight: 4,
    };
}

export function openInputPaths(paths: string[], options: IOpenInputPathsOptions, owner: WebContents): Promise<TOpenFileResult | null> {
    const rawPaths = paths.filter((path) => typeof path === 'string' && path.length > 0);
    const ownerWebContentsId = getOwnerWebContentsId(owner);
    return withForegroundDocumentOpen(() => openInputPathsTracked(paths, options, owner), {
        senderId: ownerWebContentsId,
        paths: rawPaths,
    });
}

async function openInputPathsTracked(
    paths: string[],
    options: IOpenInputPathsOptions,
    owner: WebContents,
): Promise<TOpenFileResult | null> {
    const rawPaths = paths.filter((path) => typeof path === 'string' && path.length > 0);
    if (rawPaths.length === 0) {
        return null;
    }
    assertOpenInputPathCount(rawPaths, options.forceCombine ? MAX_COMBINE_INPUT_PATHS : undefined);

    const normalizedPaths: string[] = [];
    for (const rawPath of rawPaths) {
        const normalized = normalizeExistingPath(rawPath);
        if (normalized === null) {
            throw new Error(te('errors.file.invalid'));
        }
        normalizedPaths.push(normalized);
    }

    if (
        paths.some((path) => typeof path === 'string' && path.length > 0 && isReservedTempPath(path)) ||
        normalizedPaths.some((path) => !isSupportedOpenPath(path) || isReservedTempPath(path))
    ) {
        throw new Error(te('errors.file.invalid'));
    }

    allowOpenPaths(normalizedPaths, owner);

    const djvuPaths = normalizedPaths.filter((path) => isDjvuPath(path));
    if (!options.forceCombine && normalizedPaths.length === 1 && djvuPaths.length === 1) {
        const djvuPath = djvuPaths[0]!;
        const trustedDjvuPath = requireOpenPath(djvuPath, owner);
        if (options.recordRecent !== false) {
            persistRecentInputsAfterOpen([djvuPath], owner);
        }
        return {
            kind: 'djvu',
            workingPath: '',
            originalPath: requireDocumentRef(trustedDjvuPath),
        };
    }

    if (!options.forceCombine && normalizedPaths.length === 1 && isPdfPath(normalizedPaths[0]!)) {
        return openSinglePdfInputPath(normalizedPaths[0]!, options, owner);
    }

    return openCombinedInputPaths(normalizedPaths, options, owner);
}

async function openSinglePdfInputPath(originalPath: string, options: IOpenInputPathsOptions, owner: WebContents): Promise<TOpenFileResult> {
    const startedAt = performance.now();
    const isGenerated = isScanCleanupGeneratedOutputPath(originalPath);
    const ownerWebContentsId = getOwnerWebContentsId(owner);
    const lifecycle = createOpenInputPathsAbortLifecycle(owner, originalPath, options.signal);
    const { signal } = lifecycle;
    let openLease: Awaited<ReturnType<typeof mainJobBroker.acquire>> | null = null;
    const admitNative = async (kind: string, resources: IJobResourceVector) => {
        openLease?.release();
        openLease = null;
        const timeoutController = new AbortController();
        const timeoutTimer = setTimeout(() => {
            timeoutController.abort(new Error(`PDF open admission for ${kind} timed out after ${PDF_OPEN_ADMISSION_TIMEOUT_MS}ms`));
        }, PDF_OPEN_ADMISSION_TIMEOUT_MS);
        timeoutTimer.unref?.();
        try {
            openLease = await mainJobBroker.acquire({
                ownerId: `pdf-open:${ownerWebContentsId ?? 'main'}`,
                kind,
                priority: 'foreground',
                perOwnerLimit: 1,
                memoryAdmissionTimeoutMs: null,
                signal: AbortSignal.any([signal, timeoutController.signal]),
                resources,
            });
        } finally {
            clearTimeout(timeoutTimer);
        }
    };
    // A canceled copy must finish before this owner disposes of it.
    let unclaimedPath: string | null = null;
    let openedEntry: IOpenDocument | null = null;
    try {
        throwIfAborted(signal);
        const inputBytes = await probeInputFileSize(originalPath);
        const admissionTimeoutSignal = AbortSignal.timeout(PDF_OPEN_ADMISSION_TIMEOUT_MS);
        openLease = await mainJobBroker.acquire({
            ownerId: `pdf-open:${ownerWebContentsId ?? 'main'}`,
            kind: 'pdf-working-copy',
            priority: 'foreground',
            admissionClass: 'interactive',
            perOwnerLimit: 1,
            memoryAdmissionTimeoutMs: null,
            signal: AbortSignal.any([signal, admissionTimeoutSignal]),
            resources: {
                cpuTokens: 0,
                estimatedResidentBytes: Math.min(64 * 1024 * 1024, Math.max(4 * 1024 * 1024, inputBytes / 64)),
                nativeProcesses: 0,
                ioWeight: 1,
            },
        });
        throwIfAborted(signal);
        try {
            const trustedOriginalPath = requireOpenPath(originalPath, owner);
            const opened = await openFileAsDocument(trustedOriginalPath, ownerWebContentsId, {
                passwordBytes: options.passwordBytes,
                signal,
                admitRewrite: () => admitNative('pdf-open-rewrite', createPdfNativeWriteResources(inputBytes)),
            });
            const { entry } = opened;
            openedEntry = entry;
            unclaimedPath = entry.ref;
            openLease?.release();
            openLease = null;
            throwIfAborted(signal);
            const adoptedPreflight = await adoptPreflightOpeningGeometry(entry, originalPath, ownerWebContentsId);
            throwIfAborted(signal);
            if (!adoptedPreflight && inputBytes > MAX_DOCUMENT_ALLOCATION_BYTES) {
                startOpeningPageGeometry(entry, {
                    sender: typeof owner === 'object' ? owner : undefined,
                    senderId: ownerWebContentsId,
                });
            }
            if (isGenerated) {
                // Opening a generated output renews its retention window.
                await touchScanCleanupGeneratedOutput(originalPath);
            } else if (options.recordRecent !== false) {
                persistRecentInputsAfterOpen([originalPath], owner);
            }
            throwIfAborted(signal);
            logger.debug('PDF input source-critical timings', {
                recentPersistence: 'background',
                totalMs: Math.round((performance.now() - startedAt) * 10) / 10,
            });
            const keptOriginalPath = isGenerated ? undefined : await findKeptOriginal(originalPath);
            throwIfAborted(signal);
            const result: TOpenFileResult = {
                kind: 'pdf',
                workingPath: requireDocumentRef(entry.ref),
                originalPath: requireDocumentRef(originalPath),
                ...(isGenerated ? { isGenerated: true } : {}),
                ...(opened.requiresSaveAsOnFirstSave ? { requiresSaveAsOnFirstSave: true as const } : {}),
                ...(opened.wasEncrypted ? { wasEncrypted: true as const } : {}),
                ...(keptOriginalPath ? { keptOriginalPath: requireDocumentRef(keptOriginalPath) } : {}),
            };
            unclaimedPath = null;
            return result;
        } catch (error) {
            if (error instanceof PdfDecryptAttemptError) {
                return {
                    kind: error.outcome === 'needs-password' ? 'pdf-needs-password' : 'pdf-unsupported-encryption',
                    originalPath: requireDocumentRef(originalPath),
                };
            }
            // Refusals name the selected source.
            throw error instanceof DocumentOpenRefusalError
                ? new DocumentOpenRefusalError(error.code, error.message, {
                      cause: error.cause,
                      fileName: basename(originalPath),
                  })
                : error;
        }
    } finally {
        openLease?.release();
        lifecycle.cleanup();
        if (unclaimedPath) {
            if (openedEntry) {
                await cancelOpeningPageGeometry(openedEntry, 'PDF open canceled before working copy was claimed').catch((error) => {
                    logger.warn('Failed to cancel unclaimed opening geometry job', { error: getErrorMessage(error) });
                });
            }
            await cleanupWorkingCopy(unclaimedPath, ownerWebContentsId).catch((error) => {
                logger.warn('Failed to clean unclaimed PDF copy', { error: getErrorMessage(error) });
            });
        }
    }
}

async function openCombinedInputPaths(
    normalizedPaths: string[],
    options: IOpenInputPathsOptions,
    owner: WebContents,
): Promise<TOpenFileResult> {
    const outputPath = buildCombinedPdfOutputPath(normalizedPaths);
    const workingPath = await usingManagedScratchScope('pdfExport-scope-', getAppTempDir(), async (tempDir) => {
        let lifecycle: ReturnType<typeof createOpenInputPathsAbortLifecycle> | null = null;
        try {
            lifecycle = createOpenInputPathsAbortLifecycle(owner, outputPath, options.signal);
            const { signal } = lifecycle;
            const combinedInputBytes = (await Promise.all(normalizedPaths.map(probeInputFileSize))).reduce(
                (total, size) => total + size,
                0,
            );
            return await mainJobBroker.run(
                {
                    ownerId: `pdf-combine:${getOwnerWebContentsId(owner) ?? 'main'}`,
                    kind: 'pdf-combine',
                    priority: 'user',
                    perOwnerLimit: 1,
                    memoryAdmissionTimeoutMs: null,
                    signal,
                    resources: createPdfNativeWriteResources(combinedInputBytes),
                },
                async (brokerRun) => {
                    const tempOutputPath = join(tempDir, basename(outputPath));
                    const imagePageWidthPoints =
                        options.forceCombine === true && options.matchImagePageWidths === true
                            ? PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS
                            : undefined;
                    throwIfAborted(signal);
                    await createPdfFileFromInputPaths(normalizedPaths, tempOutputPath, {
                        ...(options.onCombineProgress ? { onProgress: options.onCombineProgress } : {}),
                        ...(imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints }),
                        brokerRun,
                        signal,
                    });
                    throwIfAborted(signal);
                    logger.info('Created combined PDF for input batch', { outputPath });
                    allowOpenPaths([tempOutputPath], owner);
                    const trustedTempOutputPath = requireOpenPath(tempOutputPath, owner);
                    return (await createDocumentFromFile(trustedTempOutputPath, outputPath, getOwnerWebContentsId(owner))).ref;
                },
            );
        } finally {
            lifecycle?.cleanup();
        }
    });

    return {
        kind: 'pdf',
        workingPath: requireDocumentRef(workingPath),
        originalPath: requireDocumentRef(outputPath),
        isGenerated: true,
    };
}

function persistRecentInputsAfterOpen(paths: string[], owner: WebContents) {
    void addRecentInputs(paths, owner).catch((error) => {
        logger.warn('Failed to persist opened input in Recent Files', { error: getErrorMessage(error) });
    });
}
