import type { ComputedRef, Ref } from 'vue';
import type { IAnnotationNoteWindowViewModel } from '@app/types/annotationNoteWindow';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import type { TPdfSource } from '@app/types/pdfUi';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { useScopedConditionWait } from '@app/modules/workspace-shell/composables/useScopedConditionWait';
import type { IDocumentOperationOwnership, TRunWithDocumentOperationLease } from '@app/types/documentOperationKind';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useFailureToast } from '@app/composables/useFailureToast';
import { dirtyTabCloseConfirmationKey } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import type { TDirtyTabCloseConfirmation } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import { getErrorMessage } from '@app/utils/error';
import { getDocumentPickerCapability } from '@app/utils/platformDocuments';
import { onDocumentPickerSelection } from '@app/utils/documentPickerSelection';
import { didOpenDocument } from '@app/types/documentOpenOutcome';
import type { TDocumentOpenOutcome } from '@app/types/documentOpenOutcome';
import type { IWorkspaceOpenRequest } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { describeDocumentTarget, describeOpenResult } from '@app/modules/workspace-shell/document-sessions/describeDocumentTarget';
import { describeRefusedDocumentOpen } from '@app/modules/workspace-shell/composables/document-session/classifyDocumentOpenError';
import { hasBlockingCloseActivity, type IDocumentActivity } from '@app/modules/workspace-shell/documentActivity';

const RECENT_OPEN_LOG_SECTION = 'recent-open';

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
    documentActivity?: Readonly<Ref<readonly IDocumentActivity[]>>;
    hasSaveFailure?: Ref<boolean> | ComputedRef<boolean>;
    annotationNoteWindows: Ref<IAnnotationNoteWindowViewModel[]>;
    hasPendingUnsavedChanges: ComputedRef<boolean>;
    annotationDirty: Ref<boolean>;
    isDirty: Ref<boolean>;
    recoveryDirtyBaseline?: Ref<boolean>;
    pageLabelsDirty: Ref<boolean>;
    bookmarksDirty: Ref<boolean>;
    openingPageDirty?: Ref<boolean>;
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
        openingPageDirty,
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
    const { t } = useTypedI18n();
    const { presentFailureToast } = useFailureToast();
    const { waitForCondition } = useScopedConditionWait();
    const requestDirtyTabCloseConfirmation =
        requestDirtyTabCloseConfirmationFromDeps ?? (getCurrentInstance() ? inject(dirtyTabCloseConfirmationKey, null) : null);
    const pendingDirectOpenRequests = new Map<TDocumentRef, Promise<boolean>>();

    const hasBlockingActivity = () => hasBlockingCloseActivity(deps.documentActivity?.value ?? []);

    // Tells the user why a switch waits; the lease turn it waits for removes it.
    function notifySwitchWaits() {
        const blocking = deps.documentActivity?.value.find((item) => !item.settled) ?? null;
        const cancel = blocking?.cancel;
        const busyToast = hasBusyOperation()
            ? toast.add({
                  color: 'info',
                  title: blocking?.label ?? t('notifications.documentBusyTitle'),
                  description: t('notifications.switchingAfterPageProcessing'),
                  ...(cancel
                      ? {
                            actions: [
                                {
                                    label: t('notifications.cancelBlockingActivity', { activity: blocking.label }),
                                    color: 'neutral',
                                    variant: 'outline',
                                    onClick: cancel,
                                },
                            ],
                        }
                      : {}),
              })
            : null;
        let cleared = false;
        return () => {
            if (!cleared && busyToast) {
                cleared = true;
                toast.remove(busyToast.id);
            }
        };
    }

    function getBusyState() {
        return {
            isAnySaving: isAnySaving.value,
            isHistoryBusy: isHistoryBusy.value,
            isExportingDocx: isExportingDocx.value,
            isAnyAnnotationNoteSaving: isAnyAnnotationNoteSaving.value,
            isDocumentOperationInProgress: isDocumentOperationInProgress?.value ?? false,
            hasBlockingActivity: hasBlockingActivity(),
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
            openingPageDirty: openingPageDirty?.value ?? false,
        });
    }

    function logPendingChangesAfterSave() {
        BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Switch blocked: pending changes remain after save attempt', {
            annotationDirty: annotationDirty.value,
            isDirty: isDirty.value,
            pageLabelsDirty: pageLabelsDirty.value,
            bookmarksDirty: bookmarksDirty.value,
            openingPageDirty: openingPageDirty?.value ?? false,
        });
    }

    function notifySaveFailure(receipt?: IFailureReceipt) {
        if (hasSaveFailure?.value) {
            return;
        }

        const failure =
            receipt ??
            BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Persistence gate could not complete the save',
                {},
                { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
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
                { error: getErrorMessage(saveError) },
                { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
            );
            notifySaveFailure(failure);
            return false;
        }
    }

    async function resolveDirtySwitchDecision() {
        const { tabId } = deps;
        if (!hasPendingPersistenceChanges()) {
            return 'clean' as const;
        }

        if (!tabId || !requestDirtyTabCloseConfirmation) {
            const failure = BrowserLogger.error(
                RECENT_OPEN_LOG_SECTION,
                'Switch blocked: dirty-document decision is unavailable',
                { tabId: tabId ?? null },
                { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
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
                { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
            );
            notifySaveFailure(failure);
            return 'cancel' as const;
        }
    }

    async function ensureCurrentDocumentPersistedBeforeSwitch() {
        if (!pdfSrc.value && !hasBlockingActivity()) {
            BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'Switch allowed: no current document loaded');
            return true;
        }

        logPersistenceGateStart();
        const clearSwitchWait = notifySwitchWaits();
        try {
            if (hasBlockingActivity() && !(await waitForCondition(() => !hasBlockingActivity()))) {
                return false;
            }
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
                { error: getErrorMessage(persistError) },
                { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
            );
            notifySaveFailure(failure);
            return false;
        } finally {
            clearSwitchWait();
        }
    }

    async function runPickerWithPersistence(pick: () => Promise<TOpenFileResult | null>): Promise<boolean> {
        const canProceed = await ensureCurrentDocumentPersistedBeforeSwitch();
        if (!canProceed) {
            return false;
        }

        let result: TOpenFileResult | null;
        let claimedTransactionId: string | null = null;
        const stopObservingSelection = claimPendingDocumentOpen
            ? onDocumentPickerSelection(({ fileName }) => {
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
            return false;
        } finally {
            stopObservingSelection?.();
        }
        if (!result) {
            if (claimedTransactionId !== null) {
                cancelPendingDocumentOpen?.(claimedTransactionId);
            }
            return false;
        }

        if (result.kind === 'pdf' && result.isGenerated && hasDocument.value) {
            if (claimedTransactionId !== null) {
                cancelPendingDocumentOpen?.(claimedTransactionId);
            }
            emitOpenInNewTab(result);
            closeAllDropdowns();
            return true;
        }

        return runDocumentOpen(describeOpenResult(result), () => runOpenOutcome(() => openFile(result)));
    }

    function handleOpenFileFromUi() {
        return runPickerWithPersistence(pickFileToOpen);
    }

    function handleCombineImages() {
        return runPickerWithPersistence(() => getDocumentPickerCapability().openCombineDialog());
    }

    async function runOpenFileDirectWithPersist(path: TDocumentRef): Promise<TDocumentOpenOutcome> {
        BrowserLogger.debug(RECENT_OPEN_LOG_SECTION, 'handleOpenFileDirectWithPersist called', {
            path,
            hadDocumentBeforeOpen: Boolean(pdfSrc.value),
            busyState: getBusyState(),
        });

        const canProceed = await ensureCurrentDocumentPersistedBeforeSwitch();
        if (!canProceed) {
            BrowserLogger.warn(RECENT_OPEN_LOG_SECTION, 'Open path aborted by persistence gate', { path });
            return { status: 'cancelled' };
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
            return outcome;
        }
        closeAllDropdowns();
        return outcome;
    }

    function handleOpenFileDirectWithPersist(path: TDocumentRef) {
        const pending = pendingDirectOpenRequests.get(path);
        if (pending) {
            return pending;
        }

        const request = runDocumentOpen(
            {
                kind: 'open',
                target: describeDocumentTarget(path),
            },
            () => runOpenFileDirectWithPersist(path),
        );
        pendingDirectOpenRequests.set(path, request);
        const clearPending = () => {
            if (pendingDirectOpenRequests.get(path) === request) {
                pendingDirectOpenRequests.delete(path);
            }
        };
        void request.then(clearPending, clearPending);
        return request;
    }

    async function runOpenOutcome(open: () => Promise<TDocumentOpenOutcome>) {
        const outcome = await open();
        if (outcome.status === 'opened' && outcome.result.kind === 'pdf' && outcome.result.recoveryDirtyBaseline === true) {
            if (recoveryDirtyBaseline) {
                recoveryDirtyBaseline.value = true;
            }
            isDirty.value = true;
        }
        if (didOpenDocument(outcome)) {
            closeAllDropdowns();
        }
        return outcome;
    }

    function trackOpenWithPersistenceGate(request: IWorkspaceOpenRequest, open: () => Promise<TDocumentOpenOutcome>) {
        // Claim the tab before awaiting persistence so later page commands queue behind the open.
        return runDocumentOpen(request, async () => {
            if (!(await ensureCurrentDocumentPersistedBeforeSwitch())) {
                return { status: 'cancelled' };
            }
            return runOpenOutcome(open);
        });
    }

    function handleOpenFileWithResult(result: TOpenFileResult) {
        return trackOpenWithPersistenceGate(describeOpenResult(result), () => openFile(result));
    }

    function handleOpenFileDirectBatchWithPersist(paths: TDocumentRef[]) {
        return trackOpenWithPersistenceGate(
            {
                kind: 'open',
                target: null,
            },
            () => openFileDirectBatch(paths),
        );
    }

    // Closes in the caller's lease turn, or in a turn of its own.
    async function handleCloseFileFromUi(
        options: NonNullable<Parameters<IWorkspaceExpose['handleCloseFileFromUi']>[0]> = {},
    ): Promise<boolean> {
        const { ownership } = options;
        if (!ownership) {
            return runWithDocumentOperationLease('close', (held) =>
                handleCloseFileFromUi({
                    ...options,
                    ownership: held,
                }),
            );
        }
        // A note window's save writes outside the lease.
        if (!(await waitForCondition(() => !isAnyAnnotationNoteSaving.value))) {
            return false;
        }
        if (options.persist) {
            try {
                if (!(await persistOpenAnnotationNotes()) || !(await savePendingChangesBeforeSwitch(ownership))) {
                    return false;
                }
            } catch (persistError) {
                const failure = BrowserLogger.error(
                    RECENT_OPEN_LOG_SECTION,
                    'Close blocked: persistence before close threw',
                    { error: getErrorMessage(persistError) },
                    { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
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

    return {
        handleOpenFileFromUi,
        handleCombineImages,
        handleOpenFileDirectWithPersist,
        handleOpenFileDirectBatchWithPersist,
        handleOpenFileWithResult,
        handleCloseFileFromUi,
    };
};
