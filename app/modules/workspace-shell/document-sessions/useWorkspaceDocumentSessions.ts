import type { Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { ITab } from '@app/types/tabs';
import { useFailureToast } from '@app/composables/useFailureToast';
import { isBrowserDocumentRef } from '@app/utils/documentRef';
import { getDocumentWorkingCopyCapability } from '@app/utils/platformDocuments';
import type { IWorkspaceDocumentViewSeed } from '@app/modules/workspace-shell/document-sessions/createWorkspaceDocumentView';
import {
    createWorkspaceDocumentController,
    identityHasDocument,
    snapshotOccupiesTab,
    type IWorkspaceDocumentController,
    type TWorkspaceDocumentAssignment,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { IWorkspaceRecordedFailure } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentSnapshot';
import { createTabViewSessionState } from '@app/modules/workspace-shell/tabs/createTabViewSessionState';

/**
 * The document controller of every tab, created with the tab. A split can
 * link a second tab to a PDF, so several tabs view one controller; it is
 * disposed when the last tab viewing it goes. Each tab reads and writes its
 * own view record on it.
 */
export const useWorkspaceDocumentSessions = (options: { activeTabId: Ref<string | null>; tabs: Ref<ITab[]> }) => {
    const sessionsByTabId = shallowRef(new Map<string, IWorkspaceDocumentController>());
    const pendingAssignments = new Map<string, TWorkspaceDocumentAssignment>();
    const retainedDjvuSources = new Map<TDocumentRef, number>();
    const { t } = useTypedI18n();
    const { presentFailureToast, presentNoticeToast } = useFailureToast();

    // Every tab's failed open is told here, once, whether the tab then shows
    // Start, keeps its document or is removed. A failure without a receipt is
    // an expected outcome, such as a file that is not a PDF.
    function reportFailure(recorded: IWorkspaceRecordedFailure) {
        const title = recorded.title ?? t('errors.file.open');
        const description =
            recorded.fileName && !recorded.message.includes(recorded.fileName)
                ? `${recorded.fileName}: ${recorded.message}`
                : recorded.message;
        if (recorded.failure) {
            presentFailureToast({
                failure: recorded.failure,
                title,
                description,
                ...(recorded.technicalDetails ? { technicalDetails: recorded.technicalDetails } : {}),
                ...(recorded.actions ? { actions: recorded.actions } : {}),
            });
            return;
        }
        presentNoticeToast({
            tone: 'warning',
            title,
            description,
        });
    }

    function hasDjvuSourceHolder(path: TDocumentRef) {
        if ((retainedDjvuSources.get(path) ?? 0) > 0) {
            return true;
        }
        for (const session of new Set(sessionsByTabId.value.values())) {
            const { identity, activeTransaction } = session.snapshot.value;
            if (
                (identity.isDjvu && identity.originalPath === path) ||
                (activeTransaction?.target?.isDjvu && activeTransaction.target.originalPath === path)
            ) {
                return true;
            }
        }
        for (const pending of pendingAssignments.values()) {
            if (pending.isDjvu && pending.originalPath === path) {
                return true;
            }
        }
        return false;
    }

    function releaseUnusedBrowserDjvuSource(path: TDocumentRef) {
        if (!isBrowserDocumentRef(path) || hasDjvuSourceHolder(path)) {
            return;
        }
        try {
            void getDocumentWorkingCopyCapability()
                .cleanupFile(path)
                .catch(() => undefined);
        } catch {
            // Standalone unit tests may exercise sessions without a platform bridge.
        }
    }

    /** Keeps a browser DjVu source pinned across an async view detach handoff until claimed or abandoned. */
    function retainDjvuSource(path: TDocumentRef) {
        retainedDjvuSources.set(path, (retainedDjvuSources.get(path) ?? 0) + 1);
        let released = false;
        return () => {
            if (released) {
                return;
            }
            released = true;
            const remaining = (retainedDjvuSources.get(path) ?? 1) - 1;
            if (remaining > 0) {
                retainedDjvuSources.set(path, remaining);
            } else {
                retainedDjvuSources.delete(path);
                releaseUnusedBrowserDjvuSource(path);
            }
        };
    }

    function createController(tabId: string, assignment?: TWorkspaceDocumentAssignment) {
        return createWorkspaceDocumentController({
            tabId,
            assignment,
            reportFailure,
            onDjvuSourceReleased: releaseUnusedBrowserDjvuSource,
        });
    }

    function lookupSession(tabId: string | null | undefined) {
        return tabId ? (sessionsByTabId.value.get(tabId) ?? null) : null;
    }

    function getSession(tabId: string | null | undefined) {
        return lookupSession(tabId);
    }

    /** Assigns a document to a tab that may not exist yet in the pane graph. */
    function assignDocument(tabId: string, assignment: TWorkspaceDocumentAssignment) {
        const session = sessionsByTabId.value.get(tabId);
        if (session) {
            session.assign(assignment);
            return;
        }
        const previous = pendingAssignments.get(tabId);
        pendingAssignments.set(tabId, assignment);
        if (previous?.isDjvu && previous.originalPath && previous.originalPath !== assignment.originalPath) {
            releaseUnusedBrowserDjvuSource(previous.originalPath);
        }
    }

    function replaceSession(tabId: string, next: IWorkspaceDocumentController) {
        const current = sessionsByTabId.value.get(tabId);
        const pending = pendingAssignments.get(tabId);
        pendingAssignments.delete(tabId);
        sessionsByTabId.value.set(tabId, next);
        if (current && current !== next && current.removeView(tabId) === 0) {
            current.dispose();
        }
        if (pending?.isDjvu && pending.originalPath) {
            releaseUnusedBrowserDjvuSource(pending.originalPath);
        }
        triggerRef(sessionsByTabId);
    }

    /**
     * Shows the source tab's PDF in the target tab too: a second view of one
     * document that starts where the source view is (behavior contract T4),
     * or where `seed` says, as a restored view does. The target must not
     * hold a document of its own.
     */
    function linkView(sourceTabId: string, targetTabId: string, seed?: IWorkspaceDocumentViewSeed) {
        const source = sessionsByTabId.value.get(sourceTabId);
        const current = sessionsByTabId.value.get(targetTabId);
        const snapshot = source?.snapshot.value;
        // A PDF still opening links too; the view presents it when the open does.
        const opening = snapshot?.phase === 'opening' ? (snapshot.activeTransaction?.target ?? null) : null;
        const isPdf =
            snapshot?.phase === 'presented'
                ? !snapshot.identity.isDjvu && identityHasDocument(snapshot.identity)
                : Boolean(opening?.originalPath && !opening.isDjvu);
        if (
            !source ||
            !snapshot ||
            source === current ||
            !isPdf ||
            (current && (snapshotOccupiesTab(current.snapshot.value) || current.views.value.size > 1))
        ) {
            return false;
        }
        const sourceView = source.getView(sourceTabId);
        // The reader's place and panels, not a scan-cleanup surface.
        source.addView(
            targetTabId,
            seed ??
                (sourceView
                    ? {
                          toolbarSnapshot: sourceView.toolbarSnapshot.value,
                          viewState: createTabViewSessionState(sourceView.toolbarSnapshot.value),
                          readingAnchor: opening ? null : sourceView.captureReadingAnchor(),
                      }
                    : undefined),
        );
        replaceSession(targetTabId, source);
        return true;
    }

    /** Gives a tab that shares its document an empty document of its own. */
    function detachView(tabId: string) {
        if ((sessionsByTabId.value.get(tabId)?.views.value.size ?? 0) < 2) {
            return false;
        }
        replaceSession(tabId, createController(tabId));
        return true;
    }

    function syncTabSessions(tabs: readonly ITab[]) {
        const liveTabIds = new Set(tabs.map((tab) => tab.id));
        let changed = false;
        for (const tab of tabs) {
            if (!sessionsByTabId.value.has(tab.id)) {
                const session = createController(tab.id, pendingAssignments.get(tab.id));
                pendingAssignments.delete(tab.id);
                sessionsByTabId.value.set(tab.id, session);
                changed = true;
            }
        }
        for (const [tabId, session] of [...sessionsByTabId.value]) {
            if (!liveTabIds.has(tabId)) {
                const pending = pendingAssignments.get(tabId);
                sessionsByTabId.value.delete(tabId);
                pendingAssignments.delete(tabId);
                if (session.removeView(tabId) === 0) {
                    session.dispose();
                }
                if (pending?.isDjvu && pending.originalPath) {
                    releaseUnusedBrowserDjvuSource(pending.originalPath);
                }
                changed = true;
            }
        }
        if (changed) {
            triggerRef(sessionsByTabId);
        }
    }

    watch(
        () => options.tabs.value.map((tab) => tab.id),
        () => {
            syncTabSessions(options.tabs.value);
        },
        {
            immediate: true,
            flush: 'sync',
        },
    );

    function getView(tabId: string | null | undefined) {
        return tabId ? (lookupSession(tabId)?.getView(tabId) ?? null) : null;
    }

    const documentSessionsByTabId = computed(() => Object.fromEntries(sessionsByTabId.value));
    const documentViewsByTabId = computed(() =>
        Object.fromEntries(
            [...sessionsByTabId.value].flatMap(([tabId, session]) => {
                const view = session.views.value.get(tabId);
                return view ? [[tabId, view] as const] : [];
            }),
        ),
    );
    const workspaceRefs = computed(
        () =>
            new Map(
                Object.entries(documentViewsByTabId.value).flatMap(([tabId, view]) =>
                    view.mountedWorkspace.value ? [[tabId, view.mountedWorkspace.value] as const] : [],
                ),
            ),
    );
    const activeDocumentSession = computed(() => lookupSession(options.activeTabId.value));
    const activeDocumentView = computed(() => {
        const tabId = options.activeTabId.value;
        return tabId ? (activeDocumentSession.value?.getView(tabId) ?? null) : null;
    });
    const activeWorkspace = computed(() => activeDocumentView.value?.mountedWorkspace.value ?? null);

    return {
        activeDocumentSession,
        activeDocumentView,
        activeWorkspace,
        assignDocument,
        documentSessionsByTabId,
        documentViewsByTabId,
        getSession,
        getView,
        linkView,
        detachView,
        retainDjvuSource,
        workspaceRefs,
    };
};

export type TWorkspaceDocumentSessions = ReturnType<typeof useWorkspaceDocumentSessions>;
