import type { ComputedRef, Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import { partition } from 'es-toolkit';
import { isWhiteboardDocument } from '@pdf-core/whiteboard';
import type { IWindowCloseRequest, ISystemCapability, TWindowCloseDecision } from '@contracts/systemPlatformFeature';
import { useScopedConditionWait } from '@app/modules/workspace-shell/composables/useScopedConditionWait';
import {
    getDocumentWorkspace,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { rememberReadingView } from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import { useOptionalDocumentContextRegistry } from '@app/modules/workspace-shell/documentContext';
import {
    createBlockingCloseToastOptions,
    describeBlockingActivity,
    hasBlockingExportActivity,
    syncBlockingCloseToast,
    type IDocumentActivityHolder,
} from '@app/modules/workspace-shell/documentActivity';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getSystemCapability } from '@app/utils/getSystemCapability';

type TReadableRef<T> = ComputedRef<T> | Ref<T>;

interface IUseNativeWindowCloseHandshakeOptions {
    documentSessionsByTabId: TReadableRef<Record<string, IWorkspaceDocumentController>>;
    documentContexts?: ReadonlyMap<IWorkspaceDocumentController, IDocumentActivityHolder> | undefined;
    requestDirtyCloseConfirmation: () => Promise<TWindowCloseDecision>;
    flushSettings?: () => Promise<boolean>;
    systemCapability?: Pick<ISystemCapability, 'onWindowCloseRequest'>;
}

export const useNativeWindowCloseHandshake = (options: IUseNativeWindowCloseHandshakeOptions) => {
    const { t } = useTypedI18n();
    const toast = useToast();
    const documentContexts = options.documentContexts ?? useOptionalDocumentContextRegistry();
    const systemCapability = options.systemCapability ?? getSystemCapability();
    const { trackCleanup, waitForCondition } = useScopedConditionWait();
    let closeRequestInFlight = false;

    // One entry per document: tabs that show the same document share it.
    function getDocuments() {
        return [...new Set(Object.values(options.documentSessionsByTabId.value))];
    }

    function getDocumentActivity(session: IWorkspaceDocumentController) {
        return documentContexts?.get(session)?.documentActivity.value ?? [];
    }

    function isDocumentBusy(session: IWorkspaceDocumentController) {
        return session.operationLease.isBusy.value || hasBlockingExportActivity(getDocumentActivity(session));
    }

    function findBlockingDocumentActivity() {
        const busySession = getDocuments().find((session) => isDocumentBusy(session));
        return busySession ? describeBlockingActivity(busySession, getDocumentActivity(busySession), t) : null;
    }

    async function waitForDocumentsToSettle() {
        if (getDocuments().every((session) => !isDocumentBusy(session))) {
            return true;
        }
        const busyToast = toast.add(createBlockingCloseToastOptions(findBlockingDocumentActivity(), t));
        const stopSync = trackCleanup(syncBlockingCloseToast(toast, busyToast.id, findBlockingDocumentActivity, t));
        try {
            return await waitForCondition(() => getDocuments().every((session) => !isDocumentBusy(session)));
        } finally {
            stopSync();
            toast.remove(busyToast.id);
        }
    }

    // A close that goes ahead first remembers where each document was left,
    // after any save has published its new source, one tab at a time in the
    // order the window holds them: of two tabs that show one file, as linked
    // views or opened on their own, the later one's place is the one kept.
    async function closeWith(decision: 'save' | 'discard'): Promise<TWindowCloseDecision> {
        // A Save's lease ends a few turns after its released adoption.
        if (!(await waitForDocumentsToSettle())) {
            return 'cancel';
        }
        for (const [tabId, session] of Object.entries(options.documentSessionsByTabId.value)) {
            await rememberReadingView(session, tabId);
        }
        return getDocuments().some((session) => isDocumentBusy(session) || (decision === 'save' && session.snapshot.value.dirty))
            ? 'cancel'
            : decision;
    }

    // Dirty tabs are save-protected, so their workspaces stay mounted. Save
    // resolves after publication, reload and draft settlement; work newer than
    // its frontier keeps the document dirty, which `closeWith` refuses.
    async function saveTab(session: IWorkspaceDocumentController) {
        return (await getDocumentWorkspace(session)?.handleSave()) === true;
    }

    async function handleWindowClose(_request: IWindowCloseRequest): Promise<TWindowCloseDecision> {
        if (closeRequestInFlight) {
            return 'cancel';
        }

        closeRequestInFlight = true;
        // While the window decides, each document's running jobs end, so no reader holds the decision. One that had a
        // job ended gets its revision published again before the decision returns, since main may keep the window (#1598).
        const ends = getDocuments().map((session) => session.releaseJobs());
        try {
            // A cleared source still owns its provisional transfer until commit
            // or restoration. Read the live registry as departing tabs leave it.
            if (!(await waitForDocumentsToSettle())) {
                return 'cancel';
            }
            if (options.flushSettings && !(await options.flushSettings())) {
                return 'cancel';
            }
            // Whiteboards keep their strokes without asking; the question
            // covers only the other documents.
            const [dirtyWhiteboards, dirtyTabs] = partition(
                getDocuments().filter((session) => session.snapshot.value.dirty),
                (session) => isWhiteboardDocument(session.snapshot.value.identity),
            );
            for (const session of dirtyWhiteboards) {
                if (!(await saveTab(session))) {
                    return 'cancel';
                }
            }
            if (dirtyTabs.length === 0) {
                return await closeWith('save');
            }

            const decision = await options.requestDirtyCloseConfirmation();
            if (decision !== 'save') {
                return decision === 'discard' ? await closeWith(decision) : decision;
            }

            for (const session of dirtyTabs) {
                if (!(await saveTab(session))) {
                    return 'cancel';
                }
            }

            if (options.flushSettings && !(await options.flushSettings())) {
                return 'cancel';
            }

            return await closeWith('save');
        } catch (error) {
            BrowserLogger.error('workspace', 'Native window close save failed', { error }, { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' });
            return 'cancel';
        } finally {
            ends.forEach((end) => end(true));
            closeRequestInFlight = false;
        }
    }

    const subscribe = systemCapability.onWindowCloseRequest;
    if (!subscribe) {
        return;
    }

    const unsubscribe = subscribe(handleWindowClose);
    tryOnScopeDispose(unsubscribe);
    return unsubscribe;
};
