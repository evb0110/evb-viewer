import { trackWebEvent } from '@app/utils/trackWebEvent';
import type { TTranslateFn } from '@i18n-app';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { getFailureReceipt, type IExpectedOutcome } from '@contracts/diagnostics/failureReceipt';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IDocumentDirectOpenRequest, IDocumentsOpenCapability, TOpenFileResult } from '@contracts/electronApiDocuments';
import type { TDocumentOpenOutcome } from '@app/types/documentOpenOutcome';
import type { IPdfRasterDisplayProfileOpenOptions } from '@app/types/pdfRasterDisplayProfile';
import { consumeRegisteredPdfRasterDisplayProfile } from '@app/types/pdfRasterDisplayProfile';
import type { TPdfSource } from '@app/types/pdfUi';
import { createRequestId } from '@contracts/shared';
import { parseEpochMs } from '@contracts/timestamps';
import { isRecord } from '@contracts/runtimeGuards';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import type { IDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import type { IPdfLoadedState } from '@app/modules/workspace-shell/composables/document-session/createDocumentHistory';
import type { IPdfConformanceDeferralOptions } from '@app/modules/workspace-shell/composables/document-session/createDocumentConformance';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useFailureToast } from '@app/composables/useFailureToast';
import { logPdfRenderTrace } from '@app/utils/pdfRenderTrace';
import { createOpaqueTraceSourceId } from '@contracts/pdfDiagnostics';
import { waitForVisualFrames } from '@app/utils/asyncHelpers';
import { readDocumentBytes } from '@app/utils/documentBytes';
import { getErrorMessage } from '@app/utils/error';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { resolveOpenPathSecondaryPerformancePolicy } from '@app/utils/resolveOpenPathSecondaryPerformancePolicy';
import {
    getDocumentFilesCapability,
    getDocumentOpenCapability,
    getDocumentPdfCapability,
    getDocumentPickerCapability,
} from '@app/utils/platformDocuments';
import {
    validatePdfRevision,
    type IPdfValidationSourceRevision,
} from '@app/modules/workspace-shell/composables/document-session/pdfValidationRevisionCache';
import {
    isDjvuOpenResult,
    isPdfOpenResult,
    openPdfAfterPasswordPrompt as runPasswordPromptFlow,
} from '@app/modules/workspace-shell/composables/document-session/openPdfAfterPasswordPrompt';
import {
    isPdfPasswordFailureResult,
    type TPdfPasswordFailureResult,
} from '@app/modules/workspace-shell/composables/document-session/isPdfPasswordFailureResult';
import {
    classifyDocumentOpenError,
    isDocumentOpenNotFound,
} from '@app/modules/workspace-shell/composables/document-session/classifyDocumentOpenError';
import { useDocumentPasswordPrompt } from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';
import {
    isDocumentOpenWorkingCopyRetained,
    releaseDocumentOpenWorkingCopyRetention,
    retainDocumentOpenWorkingCopyForRetry,
} from '@app/modules/workspace-shell/document-sessions/retainDocumentOpenWorkingCopyForRetry';

type TOpenedFileResult = Extract<TOpenFileResult, { kind: 'pdf' | 'djvu' }>;
export interface IDocumentDirectOpenOptions extends IPdfRasterDisplayProfileOpenOptions {
    /** False when a session restore reopens a tab it held: Recent Files keeps the reader's last open. */
    recordRecent?: boolean;
}

function readDirectOpenRequest(options: IDocumentDirectOpenOptions, password?: string): IDocumentDirectOpenRequest | undefined {
    const request: IDocumentDirectOpenRequest = {
        ...(password === undefined ? {} : { password }),
        ...(options.recordRecent === false ? { recordRecent: false } : {}),
    };
    return Object.keys(request).length > 0 ? request : undefined;
}

function openDocumentDirectWith(
    capability: Pick<IDocumentsOpenCapability, 'openDocumentDirect'>,
    path: TDocumentRef,
    request: IDocumentDirectOpenRequest | undefined,
) {
    return request === undefined ? capability.openDocumentDirect(path) : capability.openDocumentDirect(path, request);
}

export interface ICreateDocumentOpenFlowDeps {
    cleanupAbandonedWorkingCopy: (path: TDocumentRef) => Promise<void>;
    clearPdfConformanceProfile: () => void;
    cleanupPreviousWorkingCopy: (path: TDocumentRef, nextPath: TDocumentRef) => Promise<void>;
    deferPdfConformanceProfile: (path: TDocumentRef, options?: IPdfConformanceDeferralOptions) => void;
    resetCommandSink: () => void;
    /** The controller's open transaction this file open runs under: a newer claim or a close ends it. */
    readOpenTransactionId: () => string | null;
    /** Empties the views of the document a new one replaces, before its source is published. */
    resetDocumentPresentation: () => void;
    resetHistory: (options?: { isCurrent?: (() => boolean) | undefined }) => Promise<boolean>;
    setOpeningLabel: (label: string | null) => void;
    syncDirtyFromHistory: () => void;
    t: TTranslateFn;
}

const RECENT_OPEN_LOG_SECTION = 'recent-open';

export function createDocumentOpenFlow(state: IDocumentSessionState, deps: ICreateDocumentOpenFlowDeps) {
    const { maxInMemoryPdfBytes } = resolveOpenPathSecondaryPerformancePolicy(getPerformanceProfile());
    const { requestPassword, cancelPasswordPrompt, closePasswordPrompt } = useDocumentPasswordPrompt();
    const { presentNoticeToast } = useFailureToast();
    function assertPdfHasBytes(size: number) {
        if (!(size > 0)) {
            throw new DocumentOpenRefusalError('empty-pdf', 'The PDF file is empty (0 bytes)');
        }
    }

    function toPdfBlob(snapshot: Uint8Array) {
        const ownedSnapshot =
            snapshot.buffer instanceof ArrayBuffer && snapshot.byteOffset === 0 && snapshot.byteLength === snapshot.buffer.byteLength
                ? (snapshot as Uint8Array<ArrayBuffer>)
                : snapshot.byteOffset === 0 && snapshot.byteLength === snapshot.buffer.byteLength
                  ? new Uint8Array(snapshot)
                  : snapshot.slice();
        return new Blob([ownedSnapshot], { type: 'application/pdf' });
    }

    function getLoadedPdfFileSize(nextState: IPdfLoadedState) {
        if (nextState.pdfData) {
            return nextState.pdfData.byteLength;
        }
        const source = nextState.pdfSrc;
        if (source && typeof source === 'object' && 'kind' in source && source.kind === 'path') {
            return source.size;
        }
        return null;
    }

    async function pickFileToOpen() {
        return getDocumentPickerCapability().openDocumentDialog();
    }

    function trackOpenedDocument(result: TOpenedFileResult, openMethod: 'picker' | 'preselected' | 'direct' | 'batch') {
        trackWebEvent('document_opened', {
            documentKind: result.kind,
            openMethod,
        });
    }

    function prepareDjvuOpen(
        result: Extract<TOpenFileResult, { kind: 'djvu' }>,
        openMethod: 'picker' | 'preselected' | 'direct' | 'batch',
    ): TDocumentOpenOutcome {
        state.pendingDjvu.value = result.originalPath;
        BrowserLogger.info(RECENT_OPEN_LOG_SECTION, 'DjVu open prepared', { path: result.originalPath });
        trackOpenedDocument(result, openMethod);
        return {
            status: 'prepared',
            result,
        };
    }
    function publishBatchOpeningLabel(processed: number, total: number) {
        const normalizedTotal = Math.max(0, total);
        deps.setOpeningLabel(
            normalizedTotal > 0
                ? deps.t('tabs.preparingBatch', {
                      processed: Math.min(Math.max(processed, 0), normalizedTotal),
                      total: normalizedTotal,
                  })
                : null,
        );
    }

    function resetOpenState() {
        state.error.value = null;
        state.failurePresentation.value = null;
        state.pendingDjvu.value = null;
        deps.setOpeningLabel(null);
    }

    let unvalidatedPublishedWorkingPath: TDocumentRef | null = null;

    function rollbackUnvalidatedPublishedTab(targetPath: TDocumentRef) {
        if (unvalidatedPublishedWorkingPath === targetPath) {
            unvalidatedPublishedWorkingPath = null;
        }
        if (state.workingCopyPath.value === targetPath || state.documentRevisionInfo.value?.documentRef === targetPath) {
            state.documentRevisionInfo.value = null;
            state.commitFile({ originalPath: null, workingCopyPath: null, revisionInfo: null, isDjvu: false }, null);
            state.openedWorkingCopyPath.value = null;
            state.pdfData.value = null;
            state.pdfSrc.value = null;
            state.pdfReloadSrc.value = null;
            deps.resetDocumentPresentation();
        }
    }

    function beginOpenRequest() {
        cancelPasswordPrompt();
        if (unvalidatedPublishedWorkingPath !== null) {
            rollbackUnvalidatedPublishedTab(unvalidatedPublishedWorkingPath);
        }
        return deps.readOpenTransactionId();
    }

    function recordOpenFailure(message: string, error: unknown, data?: unknown) {
        const receipt = BrowserLogger.error(
            RECENT_OPEN_LOG_SECTION,
            'Document open failed',
            data ?? error,
            getFailureReceipt(error) ?? { code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED' },
        );
        state.error.value = message;
        state.failurePresentation.value = {
            failure: receipt,
            title: deps.t('errors.file.open'),
            description: message,
        };
        return receipt;
    }

    function recordHandledOpenAbsence(message: string, data?: unknown) {
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Document open returned no document', data);
        BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Document open returned no document', {
            kind: 'expected',
            code: 'handled-absence',
        } satisfies IExpectedOutcome);
        state.error.value = message;
        state.failurePresentation.value = null;
    }

    function isCurrentOpenRequest(requestId: string | null) {
        return deps.readOpenTransactionId() === requestId;
    }

    async function cleanupAbandonedPdfWorkingCopy(result: TOpenFileResult, reason: string) {
        if (!isPdfOpenResult(result) || state.isActiveWorkingCopy(result.workingPath) || isDocumentOpenWorkingCopyRetained(result)) {
            return;
        }

        try {
            await deps.cleanupAbandonedWorkingCopy(result.workingPath);
        } catch (cleanupError) {
            BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Failed to cleanup abandoned PDF working copy', {
                path: result.workingPath,
                reason,
                error: cleanupError,
            });
        }
    }

    async function settleStaleOpenResult(result: TOpenFileResult, reason: string): Promise<TDocumentOpenOutcome> {
        await cleanupAbandonedPdfWorkingCopy(result, reason);
        return {
            status: 'stale',
            result,
        };
    }

    function handleCaughtOpenError(
        openRequestId: string | null,
        error: unknown,
        path: TDocumentRef | null,
        onCurrentFailure?: (message: string) => void,
    ): TDocumentOpenOutcome {
        const message = classifyDocumentOpenError(error, path, deps.t);
        if (isCurrentOpenRequest(openRequestId)) {
            onCurrentFailure?.(message);
        }
        return {
            status: 'failed',
            error: message,
            ...(isDocumentOpenNotFound(error) ? { missing: true } : {}),
        };
    }

    function reportUnsupportedEncryption() {
        const message = deps.t('errors.file.unsupportedEncryption');
        state.error.value = message;
        return {
            status: 'failed',
            error: message,
        } satisfies TDocumentOpenOutcome;
    }

    async function openFile(preSelected?: TOpenFileResult) {
        const openRequestId = beginOpenRequest();
        resetOpenState();
        try {
            const result = preSelected ?? (await pickFileToOpen());
            if (!isCurrentOpenRequest(openRequestId)) {
                return result
                    ? settleStaleOpenResult(result, 'stale-picker-result')
                    : ({ status: 'cancelled' } satisfies TDocumentOpenOutcome);
            }
            if (!result) {
                return { status: 'cancelled' } satisfies TDocumentOpenOutcome;
            }
            if (isPdfPasswordFailureResult(result)) {
                return await openPdfWithPasswordPrompt(openRequestId, result, preSelected ? 'preselected' : 'picker');
            }
            if (isDjvuOpenResult(result)) {
                return prepareDjvuOpen(result, preSelected ? 'preselected' : 'picker');
            }
            return await finishPdfOpenResult(openRequestId, result, preSelected ? 'preselected' : 'picker');
        } catch (e) {
            return handleCaughtOpenError(openRequestId, e, preSelected?.originalPath ?? null, (message) => {
                recordOpenFailure(message, e, {
                    path: preSelected?.originalPath ?? null,
                    error: e,
                });
            });
        }
    }

    async function finishPdfOpenResult(
        openRequestId: string | null,
        result: Extract<TOpenFileResult, { kind: 'pdf' }>,
        openMethod: 'picker' | 'preselected' | 'direct' | 'batch',
        options: IPdfRasterDisplayProfileOpenOptions = {},
    ) {
        if (result.keptOriginalPath) {
            // A save kept a file beside the PDF; every open says so until the person dismisses it, as one notice per PDF.
            const originalPath = result.originalPath;
            presentNoticeToast({
                id: `kept-original:${originalPath}`,
                tone: 'warning',
                title: deps.t('errors.file.recoveryKeptOriginalTitle'),
                description: deps.t('errors.file.recoveryKeptOriginal', { path: result.keptOriginalPath }),
                duration: Number.POSITIVE_INFINITY,
                progress: false,
                onDismiss: () =>
                    void getDocumentOpenCapability()
                        .forgetKeptOriginal?.(originalPath)
                        .catch((error: unknown) => {
                            if (isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError')) {
                                return;
                            }
                            BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Could not dismiss a kept-original notice', {
                                originalPath,
                                error: getErrorMessage(error),
                            });
                        }),
            });
        }
        if (result.recoveryDirtyBaseline === true) {
            // A failed first read must leave the checkpoint-owned bytes for a
            // later retry. The main cleanup boundary also enforces this, but
            // avoiding the renderer cleanup request keeps the ownership
            // intent explicit at the open transaction boundary.
            retainDocumentOpenWorkingCopyForRetry(result);
        }
        const registeredRasterDisplayProfile = consumeRegisteredPdfRasterDisplayProfile(result.originalPath, result.workingPath);
        const rasterDisplayProfile = options.rasterDisplayProfile ?? registeredRasterDisplayProfile;
        const usesOriginalBacking =
            !result.isGenerated && !result.recoveryDirtyBaseline && !result.wasEncrypted && !result.requiresSaveAsOnFirstSave;
        const job = await loadPdfFromPath(result.workingPath, {
            originalPath: result.originalPath,
            markDirty: result.isGenerated === true || result.recoveryDirtyBaseline === true,
            recoveryDirtyBaseline: result.recoveryDirtyBaseline === true,
            openRequestId,
            validationBackingPath: usesOriginalBacking ? result.originalPath : result.workingPath,
        }).catch(async (error: unknown) => {
            await cleanupAbandonedPdfWorkingCopy(result, 'failed-pdf-load');
            throw error;
        });
        if (!job || !isCurrentOpenRequest(openRequestId) || state.workingCopyPath.value !== result.workingPath) {
            return settleStaleOpenResult(result, 'stale-pdf-load');
        }
        state.wasEncrypted.value = result.recoveryDirtyBaseline ? result.wasEncrypted : result.wasEncrypted === true;
        trackOpenedDocument(result, openMethod);
        if (!isCurrentOpenRequest(openRequestId) || state.workingCopyPath.value !== result.workingPath) {
            return settleStaleOpenResult(result, 'stale-pdf-track');
        }
        if (result.recoveryDirtyBaseline === true) {
            // Opening a retained working copy must finish dirty even if a
            // path-backed projection adopted a clean history entry meanwhile.
            state.recoveryDirtyBaseline.value = true;
            state.isDirty.value = true;
        }
        state.requiresSaveAsOnFirstSave.value = result.isGenerated === true || result.requiresSaveAsOnFirstSave === true;
        state.pdfRasterDisplayProfile.value = rasterDisplayProfile;
        releaseDocumentOpenWorkingCopyRetention(result);
        return {
            status: 'opened',
            result,
            presentation: job.finished,
        } satisfies TDocumentOpenOutcome;
    }

    function openPdfWithPasswordPrompt(
        openRequestId: string | null,
        initialFailure: TPdfPasswordFailureResult,
        openMethod: 'picker' | 'preselected' | 'direct' | 'batch',
        options: IDocumentDirectOpenOptions = {},
    ) {
        return runPasswordPromptFlow(openRequestId, initialFailure, openMethod, options, {
            requestPassword,
            closePasswordPrompt,
            isCurrentOpenRequest,
            openDocumentDirect: (path, password) =>
                openDocumentDirectWith(getDocumentOpenCapability(), path, readDirectOpenRequest(options, password)),
            cleanupAbandonedPdfWorkingCopy,
            setError: (message) => {
                state.error.value = message;
            },
            reportUnsupportedEncryption,
            trackOpenedDocument,
            setPendingDjvuPath: (path) => {
                state.pendingDjvu.value = path;
            },
            finishPdfOpenResult,
            t: deps.t,
        });
    }

    async function openFileDirect(path: TDocumentRef, options: IDocumentDirectOpenOptions = {}) {
        const openRequestId = beginOpenRequest();
        const requestSourceId = createOpaqueTraceSourceId(path);
        resetOpenState();
        logPdfRenderTrace('pdf-open-direct-start', {
            openRequestId,
            sourceId: requestSourceId,
            wallTimeMs: Date.now(),
            performanceTimeOrigin: typeof performance === 'undefined' ? null : performance.timeOrigin,
        });
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'openFileDirect started', { path });
        try {
            const openCapabilityStartedAt = performance.now();
            logPdfRenderTrace('pdf-open-capability-start', {
                openRequestId,
                sourceId: requestSourceId,
            });
            const result = await openDocumentDirectWith(getDocumentOpenCapability(), path, readDirectOpenRequest(options));
            const workingSourceId = result && isPdfOpenResult(result) ? createOpaqueTraceSourceId(result.workingPath) : null;
            logPdfRenderTrace('pdf-open-capability-end', {
                openRequestId,
                sourceId: requestSourceId,
                elapsedMs: performance.now() - openCapabilityStartedAt,
                resultKind: result?.kind ?? null,
                workingSourceId,
            });
            if (!isCurrentOpenRequest(openRequestId)) {
                logPdfRenderTrace('pdf-open-direct-end', {
                    openRequestId,
                    sourceId: requestSourceId,
                    status: 'stale',
                    workingSourceId,
                });
                return result
                    ? settleStaleOpenResult(result, 'stale-direct-result')
                    : ({
                          status: 'failed',
                          error: deps.t('errors.file.invalid'),
                      } satisfies TDocumentOpenOutcome);
            }
            if (!result) {
                const message = deps.t('errors.file.invalid');
                recordHandledOpenAbsence(message, {
                    path,
                    reason: 'null-open-result',
                });
                logPdfRenderTrace('pdf-open-direct-end', {
                    openRequestId,
                    sourceId: requestSourceId,
                    status: 'failed',
                    workingSourceId: null,
                });
                return {
                    status: 'failed',
                    error: message,
                } satisfies TDocumentOpenOutcome;
            }
            if (isPdfPasswordFailureResult(result)) {
                return await openPdfWithPasswordPrompt(openRequestId, result, 'direct', options);
            }

            BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'openDocumentDirect returned result', {
                path,
                kind: result.kind,
                isGenerated: isPdfOpenResult(result) ? Boolean(result.isGenerated) : undefined,
                workingPath: isPdfOpenResult(result) ? result.workingPath : undefined,
            });

            if (isDjvuOpenResult(result)) {
                return prepareDjvuOpen(result, 'direct');
            }
            BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Loading PDF from working path', {
                path,
                workingPath: result.workingPath,
            });
            const outcome = await finishPdfOpenResult(openRequestId, result, 'direct', options);
            if (outcome.status === 'stale') {
                BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'openFileDirect skipped stale load result', {
                    path,
                    workingPath: result.workingPath,
                });
                logPdfRenderTrace('pdf-open-direct-end', {
                    openRequestId,
                    sourceId: requestSourceId,
                    status: 'stale',
                    workingSourceId,
                });
                return outcome;
            }
            BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'openFileDirect completed', {
                path,
                workingPath: result.workingPath,
                originalPath: result.originalPath,
                requiresSaveAsOnFirstSave: state.requiresSaveAsOnFirstSave.value,
            });
            logPdfRenderTrace('pdf-open-direct-end', {
                openRequestId,
                sourceId: requestSourceId,
                status: outcome.status,
                workingSourceId,
            });
            return outcome;
        } catch (e) {
            return handleCaughtOpenError(openRequestId, e, path, (message) => {
                recordOpenFailure(message, e, {
                    path,
                    error: e,
                });
                logPdfRenderTrace('pdf-open-direct-end', {
                    openRequestId,
                    sourceId: requestSourceId,
                    status: 'failed',
                });
            });
        }
    }

    async function openFileDirectBatch(paths: TDocumentRef[]) {
        const openRequestId = beginOpenRequest();
        resetOpenState();
        try {
            const documentOpen = getDocumentOpenCapability();
            const normalizedPaths = paths
                .filter((path) => path.trim().length > 0)
                .map((path) => parseDocumentRef(path))
                .filter((path) => path !== null);

            if (normalizedPaths.length === 0) {
                const message = deps.t('errors.file.invalid');
                if (isCurrentOpenRequest(openRequestId)) {
                    state.error.value = message;
                }
                return {
                    status: 'failed',
                    error: message,
                } satisfies TDocumentOpenOutcome;
            }

            const requestId = createRequestId('document-open');
            publishBatchOpeningLabel(0, normalizedPaths.length);

            const stopProgress = documentOpen.onOpenDocumentDirectBatchProgress((progress) => {
                if (progress.operation !== 'document-open' || progress.requestId !== requestId || !isCurrentOpenRequest(openRequestId)) {
                    return;
                }

                publishBatchOpeningLabel(progress.processed, progress.total);
            });

            let result: TOpenFileResult | null = null;
            try {
                result = await documentOpen.openDocumentDirectBatch(normalizedPaths, requestId);
            } finally {
                stopProgress();
            }

            if (!isCurrentOpenRequest(openRequestId)) {
                return result
                    ? settleStaleOpenResult(result, 'stale-batch-result')
                    : ({
                          status: 'failed',
                          error: deps.t('errors.file.invalid'),
                      } satisfies TDocumentOpenOutcome);
            }
            deps.setOpeningLabel(null);
            if (!result) {
                const message = deps.t('errors.file.invalid');
                recordHandledOpenAbsence(message, { reason: 'null-batch-open-result' });
                return {
                    status: 'failed',
                    error: message,
                } satisfies TDocumentOpenOutcome;
            }
            if (isPdfPasswordFailureResult(result)) {
                return await openPdfWithPasswordPrompt(openRequestId, result, 'batch');
            }
            if (isDjvuOpenResult(result)) {
                return prepareDjvuOpen(result, 'batch');
            }
            return await finishPdfOpenResult(openRequestId, result, 'batch');
        } catch (e) {
            return handleCaughtOpenError(openRequestId, e, paths.length === 1 ? (paths[0] ?? null) : null, (message) => {
                deps.setOpeningLabel(null);
                recordOpenFailure(message, e);
            });
        }
    }

    /** Publishes the loaded PDF as the document's source and returns its source job; null when the load is no longer current. */
    async function publishLoadedPdfState(
        path: TDocumentRef,
        nextState: IPdfLoadedState,
        options?: {
            originalPath?: TDocumentRef;
            markDirty?: boolean;
            recoveryDirtyBaseline?: boolean;
            preserveHistory?: boolean;
            previousPath?: TDocumentRef | null;
            beforeSourceCommit?: (revision: TDocumentRevisionToken | null) => Promise<(() => void) | undefined>;
            isCurrent?: (() => boolean) | undefined;
        },
    ) {
        if (options?.isCurrent?.() === false) {
            return null;
        }

        const didRefreshRevision = await refreshDocumentRevisionToken(path, options?.isCurrent);
        if (!didRefreshRevision) {
            return null;
        }

        if (!options?.preserveHistory) {
            deps.resetCommandSink();
        }

        const commitRevisionSwap = await options?.beforeSourceCommit?.(state.documentRevisionToken.value);
        if (options?.isCurrent?.() === false) {
            return null;
        }
        if (commitRevisionSwap) {
            commitRevisionSwap();
        }

        // A replacement can paint while history and old-copy cleanup still wait. Publish its identity with its
        // source, before either can yield; only the open's own commit, current as just checked, starts a new document.
        if (!options?.preserveHistory) {
            // A checkpoint in this interval must not inherit the previous file's protection.
            state.wasEncrypted.value = undefined;
        }
        state.commitFile(
            {
                ...(options?.originalPath ? { originalPath: options.originalPath } : {}),
                workingCopyPath: path,
                isDjvu: false,
            },
            options?.preserveHistory ? null : deps.readOpenTransactionId(),
        );
        if (!options?.preserveHistory) {
            state.openedWorkingCopyPath.value = path;
        }
        if (!options?.preserveHistory && state.pdfSrc.value) {
            deps.resetDocumentPresentation();
        }
        state.pdfData.value = nextState.pdfData;
        const job = state.publishPdfSource(nextState.pdfSrc, options?.preserveHistory ? 'reload' : 'open');
        if (!options?.preserveHistory) {
            state.recoveryDirtyBaseline.value = options?.recoveryDirtyBaseline === true;
        }
        deps.clearPdfConformanceProfile();

        if (!options?.preserveHistory) {
            if (!(await deps.resetHistory({ isCurrent: options?.isCurrent })) || options?.isCurrent?.() === false) {
                return null;
            }
            deps.syncDirtyFromHistory();
        }

        if (options?.isCurrent?.() === false) {
            return null;
        }

        if (typeof options?.markDirty === 'boolean') {
            state.isDirty.value = options.markDirty;
        }

        if (options?.previousPath && options.previousPath !== path && options.isCurrent?.() !== false) {
            await deps.cleanupPreviousWorkingCopy(options.previousPath, path);
            if (options.isCurrent?.() === false) {
                return null;
            }
        }

        deps.deferPdfConformanceProfile(path, { fileSize: getLoadedPdfFileSize(nextState) });
        return job;
    }

    async function refreshDocumentRevisionToken(path: TDocumentRef, isCurrent?: (() => boolean) | undefined) {
        if (isCurrent?.() === false) {
            return false;
        }

        const revision = await getDocumentFilesCapability()
            .getDocumentRevision(path)
            .catch((error: unknown) => {
                if (isCurrent?.() === false) {
                    return null;
                }
                BrowserLogger.warn('pdf-file', 'Failed to resolve document revision', {
                    path,
                    error,
                });
                return null;
            });
        if (isCurrent?.() === false) {
            return false;
        }
        state.documentRevisionInfo.value = revision;
        return true;
    }

    async function readPdfStateFromPath(path: TDocumentRef, traceContext?: { openRequestId: string | null }): Promise<IPdfLoadedState> {
        const sourceId = createOpaqueTraceSourceId(path);
        const statStartedAt = performance.now();
        logPdfRenderTrace('pdf-open-source-stat-start', {
            sourceId,
            ...traceContext,
        });
        const { size } = await getDocumentFilesCapability().statFile(path);
        logPdfRenderTrace('pdf-open-source-stat-end', {
            sourceId,
            ...traceContext,
            size,
            elapsedMs: performance.now() - statStartedAt,
        });
        assertPdfHasBytes(size);

        // Desktop viewer queries use the native engine and the working copy's
        // revision. A Blob would send even a tiny PDF to the web-only engine.
        if (state.isElectron.value || size > maxInMemoryPdfBytes) {
            logPdfRenderTrace('pdf-open-source-ready', {
                sourceId,
                ...traceContext,
                sourceKind: 'path',
                declaredSize: size,
                directBinaryPayloadLimit: maxInMemoryPdfBytes,
            });
            return {
                pdfData: null,
                pdfSrc: {
                    kind: 'path' as const,
                    path,
                    size,
                },
            };
        }

        const readStartedAt = performance.now();
        logPdfRenderTrace('pdf-open-source-read-start', {
            sourceId,
            ...traceContext,
            declaredSize: size,
        });
        const data = await readDocumentBytes(path, {
            knownSize: size,
            maxBytes: maxInMemoryPdfBytes,
        });
        const blobSource = toPdfBlob(data) as TPdfSource;
        const blobSourceId = createOpaqueTraceSourceId(blobSource);
        logPdfRenderTrace('pdf-open-source-read-end', {
            sourceId,
            blobSourceId,
            ...traceContext,
            sourceKind: 'data',
            declaredSize: size,
            bytesRead: data.byteLength,
            elapsedMs: performance.now() - readStartedAt,
        });
        return {
            pdfData: data,
            pdfSrc: blobSource,
        };
    }

    async function resolveValidationSourceRevision(
        workingPath: TDocumentRef,
        backingPath: TDocumentRef,
        revisionBeforeRead: Awaited<ReturnType<ReturnType<typeof getDocumentFilesCapability>['getDocumentRevision']>> | null,
    ): Promise<IPdfValidationSourceRevision | null> {
        if (!revisionBeforeRead) {
            return null;
        }
        const documentFiles = getDocumentFilesCapability();
        const [revisionAfterRead, backing] = await Promise.all([
            documentFiles.getDocumentRevision(workingPath).catch(() => null),
            documentFiles
                .statFile(backingPath)
                .then((stat) => ({ path: backingPath, stat }))
                .catch(() =>
                    backingPath === workingPath
                        ? null
                        : documentFiles
                              .statFile(workingPath)
                              .then((stat) => ({ path: workingPath, stat }))
                              .catch(() => null),
                ),
        ]);
        if (
            !revisionAfterRead ||
            !backing ||
            revisionAfterRead.authority !== revisionBeforeRead.authority ||
            revisionAfterRead.documentRef !== revisionBeforeRead.documentRef ||
            revisionAfterRead.token !== revisionBeforeRead.token ||
            revisionAfterRead.contentRevision !== revisionBeforeRead.contentRevision
        ) {
            return null;
        }
        const modifiedAt = parseEpochMs(backing.stat.modifiedAt);
        if (modifiedAt === null || !Number.isSafeInteger(backing.stat.size) || backing.stat.size < 0) {
            return null;
        }
        return {
            documentInstance: `${revisionAfterRead.authority}:${revisionAfterRead.documentRef}:${revisionAfterRead.token}`,
            backingIdentity: `${backing.path}:${backing.stat.size}:${modifiedAt}`,
            byteRevision: `${revisionAfterRead.contentRevision}:${revisionAfterRead.token}`,
        };
    }

    async function loadPdfFromPath(
        path: TDocumentRef,
        opts: {
            originalPath?: TDocumentRef;
            markDirty?: boolean;
            recoveryDirtyBaseline?: boolean;
            openRequestId: string | null;
            validationBackingPath?: TDocumentRef;
        },
    ) {
        const sourceId = createOpaqueTraceSourceId(path);
        const traceContext = { openRequestId: opts.openRequestId };
        const isCurrent = () => isCurrentOpenRequest(opts.openRequestId);
        // Yield one visual frame so upstream loading indicators (e.g. the
        // workspace host spinner) can paint before the potentially heavy file
        // read blocks the renderer thread during IPC deserialization.
        const visualYieldStartedAt = performance.now();
        logPdfRenderTrace('pdf-open-visual-yield-start', {
            sourceId,
            ...traceContext,
        });
        await waitForVisualFrames();
        logPdfRenderTrace('pdf-open-visual-yield-end', {
            sourceId,
            ...traceContext,
            elapsedMs: performance.now() - visualYieldStartedAt,
        });
        if (!isCurrent()) {
            return null;
        }

        // Verify and read file BEFORE committing any reactive state.
        // This prevents an inconsistent UI where the tab shows metadata
        // (filename, dirty dot) but the content area shows the empty state
        // because pdfSrc remained unset after a failed read.
        // Only the file state is needed for rendering; conformance analysis
        // (used only for save restrictions) is deferred so it does not block
        // the initial display of the document.
        const revisionBeforeRead = opts.validationBackingPath
            ? await getDocumentFilesCapability()
                  .getDocumentRevision(path)
                  .catch(() => null)
            : null;
        const nextState = await readPdfStateFromPath(path, traceContext);
        const committedSourceId = createOpaqueTraceSourceId(nextState.pdfSrc);

        if (!isCurrent()) {
            BrowserLogger.debug('pdf-file', 'Skipped stale PDF load result', {
                path,
                ...traceContext,
                currentOpenRequestId: deps.readOpenTransactionId(),
            });
            return null;
        }

        // The open capability only stages a working copy. Keep the currently
        // displayed document intact until a real PDF parser accepts that copy.
        // This is intentionally before the outgoing document's reset and
        // any working-copy/history ownership changes, which also means a slow
        // validation is time the user spends looking at the previous document
        // under the new document's title.
        const validateStartedAt = performance.now();
        logPdfRenderTrace('pdf-open-validate-start', {
            sourceId,
            ...traceContext,
        });
        const validationRevision = opts.validationBackingPath
            ? await resolveValidationSourceRevision(path, opts.validationBackingPath, revisionBeforeRead)
            : null;
        if (!isCurrent()) {
            BrowserLogger.debug('pdf-file', 'Skipped stale PDF load before validation', {
                path,
                ...traceContext,
                currentOpenRequestId: deps.readOpenTransactionId(),
            });
            return null;
        }
        // On a large document open into an empty tab there is no active
        // validated document to preserve, so launch opening validation concurrently with
        // publishLoadedPdfState so document initialization overlaps the single shared
        // native opening geometry walk while commitPdfLoadedOpeningPageGeometry keeps
        // the first-presentation fence intact.
        const hasValidatedActiveDocument =
            (state.workingCopyPath.value !== null && state.workingCopyPath.value !== unvalidatedPublishedWorkingPath) ||
            (state.pdfSrc.value !== null && unvalidatedPublishedWorkingPath === null);
        const overlapValidationWithPageLoad = !hasValidatedActiveDocument && (getLoadedPdfFileSize(nextState) ?? 0) > maxInMemoryPdfBytes;
        const validationPromise = validatePdfRevision(
            validationRevision,
            () => getDocumentPdfCapability().validatePdfPath(path, { purpose: 'opening' }),
            'opening',
        );
        const assertValidationAccepted = (validationResult: Awaited<typeof validationPromise>) => {
            const { validation, cacheResult } = validationResult;
            logPdfRenderTrace('pdf-open-validate-end', {
                sourceId,
                ...traceContext,
                isValid: validation.isValid,
                cacheResult,
                elapsedMs: performance.now() - validateStartedAt,
            });
            if (!isCurrent()) {
                return false;
            }
            if (!validation.isValid) {
                BrowserLogger.warn('pdf-file', 'Rejected invalid staged PDF', {
                    path,
                    ...traceContext,
                    validationErrors: validation.errors,
                });
                throw new DocumentOpenRefusalError('invalid-pdf', `Staged PDF failed ${validation.tool} validation`);
            }
            return true;
        };

        if (overlapValidationWithPageLoad) {
            const settledValidation = validationPromise.then(
                (value) => ({ ok: true as const, value }),
                (error: unknown) => ({ ok: false as const, error }),
            );
            const commitStartedAt = performance.now();
            logPdfRenderTrace('pdf-open-state-commit-start', {
                sourceId: committedSourceId ?? sourceId,
                ...traceContext,
                sourceKind: 'path',
                revision: revisionBeforeRead?.token ?? null,
            });
            unvalidatedPublishedWorkingPath = path;
            let job: Awaited<ReturnType<typeof publishLoadedPdfState>>;
            try {
                job = await publishLoadedPdfState(path, nextState, {
                    ...(opts.originalPath ? { originalPath: opts.originalPath } : {}),
                    isCurrent,
                    markDirty: !!opts.markDirty,
                    recoveryDirtyBaseline: opts.recoveryDirtyBaseline === true,
                    previousPath: state.workingCopyPath.value,
                });
            } catch (error) {
                rollbackUnvalidatedPublishedTab(path);
                throw error;
            }
            logPdfRenderTrace('pdf-open-state-commit-end', {
                sourceId: committedSourceId ?? sourceId,
                ...traceContext,
                didCommit: job !== null,
                revision: state.documentRevisionInfo.value?.token ?? revisionBeforeRead?.token ?? null,
                elapsedMs: performance.now() - commitStartedAt,
            });
            const validationOutcome = await settledValidation;
            if (!isCurrent()) {
                rollbackUnvalidatedPublishedTab(path);
                return null;
            }
            if (!validationOutcome.ok) {
                rollbackUnvalidatedPublishedTab(path);
                throw validationOutcome.error;
            }
            try {
                if (!assertValidationAccepted(validationOutcome.value)) {
                    rollbackUnvalidatedPublishedTab(path);
                    return null;
                }
            } catch (error) {
                rollbackUnvalidatedPublishedTab(path);
                throw error;
            }
            if (unvalidatedPublishedWorkingPath === path) {
                unvalidatedPublishedWorkingPath = null;
            }
            return job;
        }

        if (!assertValidationAccepted(await validationPromise)) {
            return null;
        }
        // Keep the previous working copy until the new file is fully validated and loaded.
        // This avoids dropping recoverable state when opening the next file fails midway.
        const commitStartedAt = performance.now();
        logPdfRenderTrace('pdf-open-state-commit-start', {
            sourceId: committedSourceId ?? sourceId,
            ...traceContext,
            sourceKind: nextState.pdfData ? 'data' : 'path',
            revision: revisionBeforeRead?.token ?? null,
        });
        const job = await publishLoadedPdfState(path, nextState, {
            ...(opts.originalPath ? { originalPath: opts.originalPath } : {}),
            isCurrent,
            markDirty: !!opts.markDirty,
            recoveryDirtyBaseline: opts.recoveryDirtyBaseline === true,
            previousPath: state.workingCopyPath.value,
        });
        logPdfRenderTrace('pdf-open-state-commit-end', {
            sourceId: committedSourceId ?? sourceId,
            ...traceContext,
            didCommit: job !== null,
            revision: state.documentRevisionInfo.value?.token ?? revisionBeforeRead?.token ?? null,
            elapsedMs: performance.now() - commitStartedAt,
        });
        return job;
    }

    return {
        applyLoadedPdfState: async (...args: Parameters<typeof publishLoadedPdfState>) => (await publishLoadedPdfState(...args)) !== null,
        loadPdfFromPath,
        openFile,
        openFileDirect,
        openFileDirectBatch,
        pickFileToOpen,
        readPdfStateFromPath,
        refreshDocumentRevisionToken,
        toPdfBlob,
    };
}
