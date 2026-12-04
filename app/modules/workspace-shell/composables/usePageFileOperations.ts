import type {ComputedRef, Ref} from 'vue';
import type {IAnnotationNoteWindowViewModel} from '@app/types/annotationNoteWindow';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TOpenFileResult} from '@contracts/electronApiDocuments';
import type {IWorkspaceExpose} from '@app/types/workspaceExpose';
import type {TPdfSource} from '@app/types/pdfUi';
import type {IRecentFile} from '@contracts/shared';
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import {until} from '@vueuse/core';
import type {IDocumentOperationOwnership, TRunWithDocumentOperationLease} from '@app/types/documentOperationKind';
import {BrowserLogger} from '@app/utils/browserLogger';
import {useFailureToast} from '@app/composables/useFailureToast';
import {dirtyTabCloseConfirmationKey} from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import type {TDirtyTabCloseConfirmation} from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import {getErrorMessage} from '@app/utils/error';
import {getDocumentPickerCapability} from '@app/utils/platformDocuments';
import {onDocumentPickerSelection} from '@app/utils/documentPickerSelection';
import {didOpenDocument} from '@app/types/documentOpenOutcome';
import type {TDocumentOpenOutcome} from '@app/types/documentOpenOutcome';
import type {IWorkspaceOpenRequest} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type {IPdfPageShapeRead} from '@app/modules/workspace-shell/composables/document-session/resolvePdfOpeningGeometry';
import {describeDocumentTarget, describeOpenResult} from '@app/modules/workspace-shell/document-sessions/describeDocumentTarget';
import {describeRefusedDocumentOpen} from '@app/modules/workspace-shell/composables/document-session/classifyDocumentOpenError';

const RECENT_OPEN_LOG_SECTION = 'recent-open';

type TPageFileOpenOutcome =
    | TDocumentOpenOutcome
    | {
          status: 'blocked';
          reason: 'persistence-gate';
      }
    | {
          status: 'opened-in-new-tab';
          result: TOpenFileResult;
      };

function didCompletePageFileOpen(outcome: TPageFileOpenOutcome) {
    return outcome.status === 'opened' || outcome.status === 'opened-in-new-tab';
}

export interface IPageFileOperationsDeps {
    tabId?: string | undefined;
    requestDirtyTabCloseConfirmation?: TDirtyTabCloseConfirmation;
    pdfSrc: Ref<TPdfSource | null>;
    hasDocument: Ref<boolean>;
    isAnySaving: Ref<boolean>;
    isHistoryBusy: Ref<boolean>;
    isExportingDocx: Ref<boolean>;
    isAnyAnnotationNoteSaving: Ref<boolean>;
    isDocumentOperationInProgress?: Ref<boolean> | ComputedRef<boolean>;
    hasSaveFailure?: Ref<boolean> | ComputedRef<boolean>;
    annotationNoteWindows: Ref<IAnnotationNoteWindowViewModel[]>;
    hasPendingUnsavedChanges: ComputedRef<boolean>;
    annotationDirty: Ref<boolean>;
    isDirty: Ref<boolean>;
    recoveryDirtyBaseline?: Ref<boolean>;
    pageLabelsDirty: Ref<boolean>;
    bookmarksDirty: Ref<boolean>;
    persistAllAnnotationNotes: () => Promise<boolean>;
    /** Saves inside the lease turn its holder owns. */
    handleSave: (holder: IDocumentOperationOwnership) => Promise<unknown>;
    runWithDocumentOperationLease: TRunWithDocumentOperationLease;
    pickFileToOpen: () => Promise<TOpenFileResult | null>;
    openFile: (preSelected?: TOpenFileResult) => Promise<TDocumentOpenOutcome>;
    openFileDirect: (path: TDocumentRef) => Promise<TDocumentOpenOutcome>;
    openFileDirectBatch: (paths: TDocumentRef[]) => Promise<TDocumentOpenOutcome>;
    closeFile: () => void | Promise<void>;
    closeAllDropdowns: () => void;
    emitOpenInNewTab: (pathOrResult: TDocumentRef | TOpenFileResult) => void;
    /** Runs one open as the tab controller's transaction, which ends when the viewer presents it. */
    runDocumentOpen: (request: IWorkspaceOpenRequest, run: () => Promise<TDocumentOpenOutcome>) => Promise<boolean>;
    /** Claims an open early once the OS file picker returns so browser import shows opening progress immediately. */
    claimPendingDocumentOpen?: (request: IWorkspaceOpenRequest) => string | null;
    /** Releases an early picker claim when preparation cancels or fails before handoff. */
    cancelPendingDocumentOpen?: (transactionId: string) => void;
}

export const usePageFileOperations = (deps: IPageFileOperationsDeps) => {
    const {
        pdfSrc,
        requestDirtyTabCloseConfirmation: requestDirtyTabCloseConfirmationFromDeps,
        hasDocument,
        isAnySaving,
        isHistoryBusy,
        isExportingDocx,
        isAnyAnnotationNoteSaving,
        isDocumentOperationInProgress,
        hasSaveFailure,
        annotationNoteWindows,
        hasPendingUnsavedChanges,
        annotationDirty,
        isDirty,
        recoveryDirtyBaseline,
        pageLabelsDirty,
        bookmarksDirty,
        persistAllAnnotationNotes,
        handleSave,
        pickFileToOpen,
        openFile,
        openFileDirect,
        openFileDirectBatch,
        closeFile,
        closeAllDropdowns,
        emitOpenInNewTab,
        runDocumentOpen,
        claimPendingDocumentOpen,
        cancelPendingDocumentOpen,
        runWithDocumentOperationLease,
    } = deps;
    const toast = useToast();
    const {t} = useTypedI18n();
    const {presentFailureToast} = useFailureToast();
    const requestDirtyTabCloseConfirmation =
        requestDirtyTabCloseConfirmationFromDeps ?? (getCurrentInstance() ? inject(dirtyTabCloseConfirmationKey, null) : null);
    const lastOpenOutcome = ref<TPageFileOpenOutcome | null>(null);
    const pendingDirectOpenRequests = new Map<TDocumentRef, Promise<TPageFileOpenOutcome>>();

    function recordOpenOutcome(outcome: TPageFileOpenOutcome) {
        lastOpenOutcome.value = outcome;
        return outcome;
    }

    // The transaction starts in the command's own call so page commands that
    // follow it queue behind the open instead of reaching an empty viewer.
    async function trackOpen(request: IWorkspaceOpenRequest, open: () => Promise<TPageFileOpenOutcome>): Promise<TPageFileOpenOutcome> {
        const result: {outcome: TPageFileOpenOutcome} = {outcome: {status: 'cancelled'}};
        const presented = await runDocumentOpen(request, async () => {
            result.outcome = await open();
            return result.outcome.status === 'opened' ? result.outcome : {status: 'cancelled'};
        });
        return presented || result.outcome.status !== 'opened' ? result.outcome : recordOpenOutcome({status: 'cancelled'});
    }

    // Tells the user why a switch waits; the lease turn it waits for removes it.
    function notifySwitchWaits() {
        const busyToast = hasBusyOperation()
            ? toast.add({
                  color: 'info',
                  title: t('notifications.documentBusyTitle'),
                  description: t('notifications.switchingAfterPageProcessing'),
              })
            : null;
        return () => busyToast && toast.remove(busyToast.id);
    }

    function getBusyState() {
        return {
            isAnySaving: isAnySaving.value,
            isHistoryBusy: isHistoryBusy.value,
            isExportingDocx: isExportingDocx.value,
            isAnyAnnotationNoteSaving: isAnyAnnotationNoteSaving.value,
            isDocumentOperationInProgress: isDocumentOperationInProgress?.value ?? false,
        };
    }

    function hasBusyOperation() {
        return Object.values(getBusyState()).some(Boolean);
    }

    function hasPendingPersistenceChanges() {
        return hasPendingUnsavedChanges.value;
    }

    function logPersistenceGateStart() {
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Ensuring document is persisted before switch', {
            busyState: getBusyState(),
            annotationNoteWindows: annotationNoteWindows.value.length,
            annotationDirty: annotationDirty.value,
            isDirty: isDirty.value,
            pageLabelsDirty: pageLabelsDirty.value,
            bookmarksDirty: bookmarksDirty.value,
        });
    }

    function logPendingChangesAfterSave() {
        BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Switch blocked: pending changes remain after save attempt', {
            annotationDirty: annotationDirty.value,
            isDirty: isDirty.value,
            pageLabelsDirty: pageLabelsDirty.value,
            bookmarksDirty: bookmarksDirty.value,
        });
    }

    function notifySaveFailure(receipt?: FailureReceipt) {
        if (hasSaveFailure?.value) {
            return;
        }

        const failure =
            receipt ??
            BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Persistence gate could not complete the save',
                {},
                {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
            );
        presentFailureToast({
            failure,
            title: t('errors.file.save'),
            description: t('errors.save.notCompleted'),
        });
    }

    async function persistOpenAnnotationNotes() {
        if (annotationNoteWindows.value.length === 0) {
            return true;
        }

        const savedAllNotes = await persistAllAnnotationNotes();
        if (!savedAllNotes) {
            BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Switch blocked: failed to persist annotation note windows');
            notifySaveFailure();
        }
        return savedAllNotes;
    }

    async function savePendingChangesBeforeSwitch(holder: IDocumentOperationOwnership) {
        if (!hasPendingPersistenceChanges()) {
            BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Switch allowed: no pending changes');
            return true;
        }

        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Pending changes detected, triggering save before switch');
        try {
            const saveResult = await handleSave(holder);
            const canProceed = saveResult !== false && !hasPendingPersistenceChanges();
            if (!canProceed) {
                logPendingChangesAfterSave();
                notifySaveFailure();
            }
            return canProceed;
        } catch (saveError) {
            const failure = BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Switch blocked: save before switch threw',
                {error: getErrorMessage(saveError)},
                {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
            );
            notifySaveFailure(failure);
            return false;
        }
    }

    async function resolveDirtySwitchDecision() {
        const {tabId} = deps;
        if (!hasPendingPersistenceChanges()) {
            return 'clean' as const;
        }

        if (!tabId || !requestDirtyTabCloseConfirmation) {
            const failure = BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Switch blocked: dirty-document decision is unavailable',
                {tabId: tabId ?? null},
                {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
            );
            notifySaveFailure(failure);
            return 'cancel' as const;
        }

        try {
            return await requestDirtyTabCloseConfirmation(tabId);
        } catch (decisionError) {
            const failure = BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Switch blocked: dirty-document decision failed',
                {
                    error: getErrorMessage(decisionError),
                    tabId,
                },
                {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
            );
            notifySaveFailure(failure);
            return 'cancel' as const;
        }
    }

    async function ensureCurrentDocumentPersistedBeforeSwitch() {
        if (!pdfSrc.value) {
            BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Switch allowed: no current document loaded');
            return true;
        }

        logPersistenceGateStart();
        const clearSwitchWait = notifySwitchWaits();
        try {
            // The decision and its Save are one turn of the document's lease.
            return await runWithDocumentOperationLease('close', async (ownership) => {
                clearSwitchWait();
                const decision = await resolveDirtySwitchDecision();
                return decision === 'save'
                    ? (await persistOpenAnnotationNotes()) && (await savePendingChangesBeforeSwitch(ownership))
                    : decision !== 'cancel';
            });
        } catch (persistError) {
            const failure = BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Switch blocked: persistence gate threw unexpectedly',
                {error: getErrorMessage(persistError)},
                {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
            );
            notifySaveFailure(failure);
            return false;
        } finally {
            clearSwitchWait();
        }
    }

    async function runPickerWithPersistenceDetailed(
        pick: () => Promise<TOpenFileResult | null>,
        options: {openGeneratedInNewTab: boolean},
    ) {
        const canProceed = await ensureCurrentDocumentPersistedBeforeSwitch();
        if (!canProceed) {
            return recordOpenOutcome({
                status: 'blocked',
                reason: 'persistence-gate',
            });
        }

        let result: TOpenFileResult | null;
        let claimedTransactionId: string | null = null;
        const stopObservingSelection = claimPendingDocumentOpen
            ? onDocumentPickerSelection(({fileName}) => {
                  claimedTransactionId = claimPendingDocumentOpen({
                      kind: 'open',
                      target: fileName
                          ? {
                                originalPath: null,
                                fileName,
                                isDjvu: /\.djvu?$/iu.test(fileName),
                            }
                          : null,
                  });
              })
            : null;
        try {
            result = await pick();
        } catch (error) {
            if (claimedTransactionId !== null) {
                cancelPendingDocumentOpen?.(claimedTransactionId);
            }
            // Main refused the chosen file before handing it over. Whatever
            // the tab shows stays; the refusal names the file and says why.
            const refusal = describeRefusedDocumentOpen(error, t);
            presentFailureToast({
                failure: refusal.failure,
                title: t('errors.file.open'),
                description: refusal.fileName ? `${refusal.fileName}: ${refusal.message}` : refusal.message,
            });
            return recordOpenOutcome({
                status: 'failed',
                error: refusal.message,
            });
        } finally {
            stopObservingSelection?.();
        }
        if (!result) {
            if (claimedTransactionId !== null) {
                cancelPendingDocumentOpen?.(claimedTransactionId);
            }
            return recordOpenOutcome({status: 'cancelled'});
        }

        if (options.openGeneratedInNewTab && result.kind === 'pdf' && result.isGenerated && hasDocument.value) {
            if (claimedTransactionId !== null) {
                cancelPendingDocumentOpen?.(claimedTransactionId);
            }
            emitOpenInNewTab(result);
            closeAllDropdowns();
            return recordOpenOutcome({
                status: 'opened-in-new-tab',
                result,
            });
        }

        return trackOpen(describeOpenResult(result), () => runOpenOutcomeDetailed(() => openFile(result)));
    }

    async function runPickerWithPersistence(pick: () => Promise<TOpenFileResult | null>, options: {openGeneratedInNewTab: boolean}) {
        return didCompletePageFileOpen(await runPickerWithPersistenceDetailed(pick, options));
    }

    async function handleOpenFileFromUiDetailed() {
        return runPickerWithPersistenceDetailed(pickFileToOpen, {openGeneratedInNewTab: true});
    }

    async function handleOpenFileFromUi() {
        return didCompletePageFileOpen(await handleOpenFileFromUiDetailed());
    }

    async function pickCombineFiles() {
        return getDocumentPickerCapability().openCombineDialog();
    }

    async function handleCombineImages() {
        return runPickerWithPersistence(pickCombineFiles, {openGeneratedInNewTab: true});
    }

    async function handleCombineImagesDetailed() {
        return runPickerWithPersistenceDetailed(pickCombineFiles, {openGeneratedInNewTab: true});
    }

    async function runOpenFileDirectWithPersistDetailed(path: TDocumentRef) {
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'handleOpenFileDirectWithPersist called', {
            path,
            hadDocumentBeforeOpen: Boolean(pdfSrc.value),
            busyState: getBusyState(),
        });

        const canProceed = await ensureCurrentDocumentPersistedBeforeSwitch();
        if (!canProceed) {
            BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Open path aborted by persistence gate', {path});
            return recordOpenOutcome({
                status: 'blocked',
                reason: 'persistence-gate',
            });
        }
        const outcome = await openFileDirect(path);
        const opened = didOpenDocument(outcome);
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'openFileDirect resolved', {
            path,
            status: outcome.status,
            hasDocumentAfterDirectOpen: Boolean(pdfSrc.value),
        });

        if (!opened) {
            BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Open path finished without an active document', {
                path,
                status: outcome.status,
                error: outcome.status === 'failed' ? outcome.error : undefined,
            });
            return recordOpenOutcome(outcome);
        }
        closeAllDropdowns();
        return recordOpenOutcome(outcome);
    }

    async function handleOpenFileDirectWithPersist(path: TDocumentRef, pageShape?: IPdfPageShapeRead | null) {
        return didCompletePageFileOpen(await handleOpenFileDirectWithPersistDetailed(path, pageShape));
    }

    function handleOpenFileDirectWithPersistDetailed(path: TDocumentRef, pageShape?: IPdfPageShapeRead | null) {
        const pending = pendingDirectOpenRequests.get(path);
        if (pending) {
            return pending;
        }

        const request = trackOpen(
            {
                kind: 'open',
                target: describeDocumentTarget(path),
                ...(pageShape === undefined ? {} : {pageShape}),
            },
            () => runOpenFileDirectWithPersistDetailed(path),
        );
        pendingDirectOpenRequests.set(path, request);
        void request.then(
            () => {
                if (pendingDirectOpenRequests.get(path) === request) {
                    pendingDirectOpenRequests.delete(path);
                }
            },
            () => {
                if (pendingDirectOpenRequests.get(path) === request) {
                    pendingDirectOpenRequests.delete(path);
                }
            },
        );
        return request;
    }

    async function runOpenOutcomeDetailed(open: () => Promise<TDocumentOpenOutcome>) {
        const outcome = await open();
        if (outcome.status === 'opened' && outcome.result.kind === 'pdf' && outcome.result.recoveryDirtyBaseline === true) {
            if (recoveryDirtyBaseline) {
                recoveryDirtyBaseline.value = true;
            }
            isDirty.value = true;
        }
        const opened = didOpenDocument(outcome);
        if (opened) {
            closeAllDropdowns();
        }
        return recordOpenOutcome(outcome);
    }

    function handleOpenFileWithResultDetailed(result: TOpenFileResult) {
        return trackOpen(describeOpenResult(result), async () => {
            const canProceed = await ensureCurrentDocumentPersistedBeforeSwitch();
            if (!canProceed) {
                return recordOpenOutcome({
                    status: 'blocked',
                    reason: 'persistence-gate',
                });
            }
            return runOpenOutcomeDetailed(() => openFile(result));
        });
    }

    async function handleOpenFileWithResult(result: TOpenFileResult) {
        return didCompletePageFileOpen(await handleOpenFileWithResultDetailed(result));
    }

    function handleOpenFileDirectBatchWithPersistDetailed(paths: TDocumentRef[]) {
        return trackOpen(
            {
                kind: 'open',
                target: null,
            },
            async () => {
                const canProceed = await ensureCurrentDocumentPersistedBeforeSwitch();
                if (!canProceed) {
                    return recordOpenOutcome({
                        status: 'blocked',
                        reason: 'persistence-gate',
                    });
                }
                return runOpenOutcomeDetailed(() => openFileDirectBatch(paths));
            },
        );
    }

    async function handleOpenFileDirectBatchWithPersist(paths: TDocumentRef[]) {
        return didCompletePageFileOpen(await handleOpenFileDirectBatchWithPersistDetailed(paths));
    }

    // Closes in the caller's lease turn, or in a turn of its own.
    async function handleCloseFileFromUi(
        options: NonNullable<Parameters<IWorkspaceExpose['handleCloseFileFromUi']>[0]> = {},
    ): Promise<boolean> {
        const {ownership} = options;
        if (!ownership) {
            return runWithDocumentOperationLease('close', (held) =>
                handleCloseFileFromUi({
                    ...options,
                    ownership: held,
                }),
            );
        }
        // A note window's save writes outside the lease.
        await until(isAnyAnnotationNoteSaving).toBe(false);
        if (options.persist) {
            try {
                if (!(await persistOpenAnnotationNotes()) || !(await savePendingChangesBeforeSwitch(ownership))) {
                    return false;
                }
            } catch (persistError) {
                const failure = BrowserLogger.error(
                    RECENT_OPEN_LOG_SECTION,
                    'Close blocked: persistence before close threw',
                    {error: getErrorMessage(persistError)},
                    {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
                );
                notifySaveFailure(failure);
                return false;
            }
        }

        await options.onCloseCommit?.();
        await closeFile();
        closeAllDropdowns();
        return true;
    }

    async function openRecentFileDetailed(file: IRecentFile) {
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'openRecentFile invoked', {path: file.originalPath});

        return handleOpenFileDirectWithPersistDetailed(file.originalPath);
    }

    async function openRecentFile(file: IRecentFile) {
        return didCompletePageFileOpen(await openRecentFileDetailed(file));
    }

    return {
        lastOpenOutcome,
        handleOpenFileFromUiDetailed,
        handleOpenFileFromUi,
        handleCombineImagesDetailed,
        handleCombineImages,
        handleOpenFileDirectWithPersistDetailed,
        handleOpenFileDirectWithPersist,
        handleOpenFileDirectBatchWithPersistDetailed,
        handleOpenFileDirectBatchWithPersist,
        handleOpenFileWithResultDetailed,
        handleOpenFileWithResult,
        handleCloseFileFromUi,
        openRecentFileDetailed,
        openRecentFile,
    };
};
