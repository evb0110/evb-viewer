import { useTypedI18n } from '@app/composables/useTypedI18n';
import type { ComputedRef, Ref } from 'vue';
import { installScanCleanupRunCoordinator, pruneScanCleanupOutputs } from '@app/modules/scan-cleanup/public/runtime';
import { useScopedConditionWait } from '@app/modules/workspace-shell/composables/useScopedConditionWait';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {
    findDocumentTabId,
    resolveScanCleanupOwnerTabId,
    createScanCleanupOutputSaveAs,
} from '@app/modules/workspace-shell/composables/scanCleanupOutputTab';
import { getDocumentOpenCapability, getDocumentWorkingCopyCapability } from '@app/utils/platformDocuments';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import { createRequestId } from '@contracts/shared';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { getDocumentRefBaseName } from '@app/utils/documentRef';
import type { TTranslateFn } from '@i18n-app';
import type { ITabViewSessionState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import type { ITabPlacement } from '@app/types/tabs';

export function resolveScanCleanupEntryViewState(viewState: ITabViewSessionState): ITabViewSessionState {
    if (viewState.surfaceMode === 'scan-cleanup') {
        return viewState;
    }
    const { scanCleanup: _scanCleanup, ...freshViewState } = viewState;
    return {
        ...freshViewState,
        surfaceMode: 'scan-cleanup',
    };
}

export async function recoverScanCleanupWorkspaceForDocument(
    documentRef: string,
    documentSessionsByTabId: Readonly<Record<string, IWorkspaceDocumentController>>,
    activateTab: (tabId: string) => void,
    ownerId?: string | null,
) {
    const tabId = resolveScanCleanupOwnerTabId(documentRef, documentSessionsByTabId, ownerId);
    const session = tabId ? documentSessionsByTabId[tabId] : undefined;
    if (!tabId || !session) {
        return false;
    }
    // A hidden cleanup tab is recoverable but not visibly open. Preserve its
    // cleanup session when it already owns the surface; otherwise enter with a
    // fresh selection, then make that tab visible for persisted error details.
    const view = session.getView(tabId);
    view?.applyViewState(resolveScanCleanupEntryViewState(view.viewState.value));
    activateTab(tabId);
    await nextTick();
    return true;
}

const ABANDONED_OPEN = Symbol('scan-cleanup-generated-open-abandoned');

/**
 * A working copy the main process created for an open nobody ended up claiming
 * belongs to no document session, so nothing else will ever release it. Only
 * the copy is discarded; the generated output it was copied from is the run's
 * product and stays on disk for the retention sweep to age out.
 */
function discardUnclaimedGeneratedOpen(result: TOpenFileResult | null) {
    if (result?.kind !== 'pdf' || !result.workingPath) {
        return;
    }
    void getDocumentWorkingCopyCapability()
        .cleanupFile(result.workingPath)
        .catch(() => undefined);
}

export function isWorkingCopyOwnedByAnyTab(
    workingPath: string,
    documentSessionsByTabId: Readonly<Record<string, IWorkspaceDocumentController>>,
) {
    return Object.values(documentSessionsByTabId).some((session) => {
        const identity = session.snapshot.value.identity;
        return (
            session.file?.value.workingCopyPath === workingPath ||
            identity.workingCopyPath === workingPath ||
            identity.documentRef === workingPath
        );
    });
}

function isGeneratedDocumentOpenInTab(
    documentRef: string,
    documentSessionsByTabId: Readonly<Record<string, IWorkspaceDocumentController>>,
) {
    const tabId = findDocumentTabId(documentRef, documentSessionsByTabId);
    if (!tabId) {
        return false;
    }
    const snapshot = documentSessionsByTabId[tabId]?.snapshot.value;
    return snapshot !== undefined && snapshot.phase === 'presented' && snapshot.failure === null;
}

export async function openScanCleanupGeneratedPdf(
    documentRef: TDocumentRef,
    signal: AbortSignal,
    handleOpenInNewTab: (result: TOpenFileResult, paneId?: string, placement?: ITabPlacement) => Promise<boolean>,
    isDocumentOpen?: (documentRef: TDocumentRef) => boolean,
    isWorkingCopyOwned?: (workingPath: TDocumentRef) => boolean,
    // Whether the pane and tab in front when this began are still in front.
    isForegroundKept: () => boolean = () => true,
) {
    const documentOpen = getDocumentOpenCapability();
    const requestId = createRequestId('scan-cleanup-open');
    const cancelOpen = () => {
        void documentOpen.cancelOpenDocumentDirectBatch?.(requestId).catch(() => undefined);
    };
    if (signal.aborted) {
        return false;
    }
    signal.addEventListener('abort', cancelOpen, { once: true });
    // Both listeners are detached on every exit, including a synchronous throw
    // from the open call: the signal outlives this open, so anything left
    // attached to it accumulates for the rest of the handoff.
    let abandonOpenHandler: (() => void) | null = null;
    try {
        const open = documentOpen.openDocumentDirectBatch([documentRef], requestId);
        // Main-process cancellation is optional and a copy already in flight
        // cannot be interrupted, so the abort is also raced locally. The open
        // promise is still consumed either way, both to avoid an unhandled
        // rejection and to release a working copy that arrives with no tab left
        // to claim it.
        const abandoned = new Promise<typeof ABANDONED_OPEN>((resolve) => {
            abandonOpenHandler = () => resolve(ABANDONED_OPEN);
            signal.addEventListener('abort', abandonOpenHandler, { once: true });
        });
        const settled = await Promise.race([
            open.then(
                (result) => ({ result }),
                (error: unknown) => ({ error }),
            ),
            abandoned,
        ]);
        if (settled === ABANDONED_OPEN) {
            void open.then(discardUnclaimedGeneratedOpen, () => undefined);
            return false;
        }
        if ('error' in settled) {
            throw settled.error;
        }
        if (signal.aborted.valueOf()) {
            discardUnclaimedGeneratedOpen(settled.result);
            return false;
        }
        if (settled.result?.kind !== 'pdf') {
            return false;
        }
        // Scan cleanup outputs are always generated documents: marking the open
        // result keeps visual-settle handoff and Save As semantics consistent
        // across desktop and browser even when the open layer omitted the flag.
        const generatedResult: TOpenFileResult =
            settled.result.isGenerated === true
                ? settled.result
                : {
                      ...settled.result,
                      isGenerated: true,
                  };
        // The output's tab is staged behind the cleanup page, which keeps
        // showing its result until the output's first page is painted; the
        // tab is shown then, unless the reader moved to another tab or pane
        // since the run's output began opening, and stays behind if the open
        // fails.
        const presented = Promise.withResolvers<boolean>();
        // A failed open can keep its working copy for Retry and Save As, which
        // leaves the output in a tab without this open having shown it. The
        // output counts as shown only when it was open before, or when the
        // handoff's deadline cut off an open that had already shown it.
        const openBefore = isDocumentOpen?.(documentRef) === true;
        let opened = false;
        try {
            opened = await handleOpenInNewTab(generatedResult, undefined, {
                activate: presented.promise,
                signal,
            });
        } finally {
            presented.resolve(opened && isForegroundKept());
        }
        if (opened || openBefore || (signal.aborted && isDocumentOpen?.(documentRef) === true)) {
            return true;
        }
        const workingCopyOwned =
            isWorkingCopyOwned !== undefined &&
            generatedResult.workingPath !== undefined &&
            isWorkingCopyOwned(generatedResult.workingPath);
        if (!workingCopyOwned && (isWorkingCopyOwned !== undefined || signal.aborted)) {
            discardUnclaimedGeneratedOpen(generatedResult);
        }
        return false;
    } finally {
        signal.removeEventListener('abort', cancelOpen);
        if (abandonOpenHandler) {
            signal.removeEventListener('abort', abandonOpenHandler);
        }
    }
}

export const useScanCleanupRunCoordinator = (
    _activeWorkspace: ComputedRef<IWorkspaceExpose | null>,
    handleOpenInNewTab: (target: TDocumentRef | TOpenFileResult, paneId?: string, placement?: ITabPlacement) => Promise<boolean>,
    isStartupOpenClaimPending: Ref<boolean>,
    t: TTranslateFn,
    documentSessionsByTabId: ComputedRef<Record<string, IWorkspaceDocumentController>>,
    activateTab: (tabId: string) => void,
    persistCheckpointNow: () => Promise<void>,
    captureForeground: () => () => boolean,
) => {
    const toast = useToast();
    const { locale } = useTypedI18n();
    const { waitForCondition } = useScopedConditionWait();
    const cleanup = installScanCleanupRunCoordinator({
        // An output reopened after a reload may be back in its tab from the
        // workspace checkpoint already; that tab is the output. A replayed
        // output keeps the reader's tab in front: it is placed behind it and
        // opens when its tab is shown, reopened once its tab is checkpointed.
        openGeneratedPdf: async (path, signal, foreground) => {
            const ready = await waitForCondition(() => !isStartupOpenClaimPending.value, { signal });
            const documentRef = parseDocumentRef(path);
            if (!ready || signal.aborted || documentRef === null) {
                return false;
            }
            const tabId = findDocumentTabId(path, documentSessionsByTabId.value);
            if (foreground && tabId) {
                activateTab(tabId);
                return true;
            }
            return foreground
                ? openScanCleanupGeneratedPdf(
                      documentRef,
                      signal,
                      handleOpenInNewTab,
                      (ref) => isGeneratedDocumentOpenInTab(ref, documentSessionsByTabId.value),
                      (workingPath) => isWorkingCopyOwnedByAnyTab(workingPath, documentSessionsByTabId.value),
                      captureForeground(),
                  )
                : (tabId !== null ||
                      (await handleOpenInNewTab(documentRef, undefined, {
                          activate: false,
                          signal,
                      }))) &&
                      persistCheckpointNow().then(
                          () => true,
                          () => false,
                      );
        },
        createCompletedOutputSaveAs: (outputPath) =>
            createScanCleanupOutputSaveAs(outputPath, documentSessionsByTabId, activateTab, toast, t),
        hasScanCleanupOwner: (documentRef, ownerId) =>
            resolveScanCleanupOwnerTabId(documentRef, documentSessionsByTabId.value, ownerId) !== null,
        openScanCleanupForDocument: (documentRef, ownerId) =>
            recoverScanCleanupWorkspaceForDocument(documentRef, documentSessionsByTabId.value, activateTab, ownerId),
        describeDocument: (documentRef, ownerId) => {
            const tabId =
                resolveScanCleanupOwnerTabId(documentRef, documentSessionsByTabId.value, ownerId) ??
                findDocumentTabId(documentRef, documentSessionsByTabId.value);
            const identity = tabId ? documentSessionsByTabId.value[tabId]?.snapshot.value.identity : undefined;
            return identity ? (identity.fileName ?? getDocumentRefBaseName(identity.originalPath)) : null;
        },
        t,
        locale: () => locale.value,
        toast,
    });

    onUnmounted(cleanup);
    watch(
        isStartupOpenClaimPending,
        (pending) => {
            if (!pending) {
                void pruneScanCleanupOutputs().catch(() => undefined);
            }
        },
        { immediate: true },
    );
};
