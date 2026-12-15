import type { Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import { parseDocumentInstanceId } from '@contracts/documentInstanceId';
import type { IWorkspaceCheckpoint, IWorkspaceCheckpointTab } from '@contracts/workspaceCheckpoint';
import type { IWorkspaceExpose, IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { IWorkspaceDocumentViewSeed } from '@app/modules/workspace-shell/document-sessions/createWorkspaceDocumentView';
import { createTabViewSessionState } from '@app/modules/workspace-shell/tabs/createTabViewSessionState';
import { reportStartupFirstView } from '@app/modules/workspace-shell/composables/useWorkspaceStartupReadiness';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { TWorkspaceDocumentSessions } from '@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions';
import { getWorkspaceViewerAdapterForDocumentType } from '@app/modules/workspace-shell/viewers/workspaceViewerAdapters';
import type {
    TWorkspaceViewerDocumentType,
    IWorkspaceViewerAdapter,
} from '@app/modules/workspace-shell/viewers/workspaceViewerAdapterTypes';

interface IRestoreWorkspaceCheckpointOptions {
    activeTabId: Readonly<Ref<string | null>>;
    documentSessions: Pick<TWorkspaceDocumentSessions, 'assignDocument' | 'getSession' | 'getView' | 'linkView'>;
    restoreGraph: (checkpoint: IWorkspaceCheckpoint) => void;
    activateTab: (tabId: string) => void;
    /** Live check for whether a tab is currently active/visible in its pane. */
    isTabShown?: (tabId: string) => boolean;
    /**
     * Restore checkpoint tabs sequentially (active tab first) instead of concurrently
     * via `Promise.all`, used on constrained (`<= 4 GiB`) hosts to avoid startup spikes.
     */
    sequential?: boolean;
    /**
     * Invoked once the primary/active tab restore settles (or immediately when no
     * primary tab requires restoration), allowing the shell to signal readiness
     * independently of remaining background tabs.
     */
    onPrimaryTabSettled?: () => void;
}

const PDF_DOCUMENT_TYPE = 'pdf' satisfies TWorkspaceViewerDocumentType;

export function getRegisteredPdfOpenKind(
    adapter: Pick<IWorkspaceViewerAdapter, 'documentTypes' | 'capabilities'> = getWorkspaceViewerAdapterForDocumentType('pdf'),
) {
    const kind = adapter.documentTypes.find((documentType) => documentType === PDF_DOCUMENT_TYPE);
    return adapter.capabilities.pdfDocument ? (kind ?? null) : null;
}

// Unsaved work reopens from its working copy. A hard restart loses the main
// process's working-copy registry, so the open re-registers it.
function getRecoveryTarget(tab: IWorkspaceCheckpointTab): TOpenFileResult | null {
    const pdfKind = getRegisteredPdfOpenKind();
    return tab.isDirty && tab.workingCopyRef && tab.sourceRef && pdfKind
        ? {
              kind: pdfKind,
              workingPath: tab.workingCopyRef,
              originalPath: tab.sourceRef,
              recoveryDirtyBaseline: true,
              ...(tab.wasEncrypted === undefined ? {} : { wasEncrypted: tab.wasEncrypted }),
              ...(tab.requiresSaveAsOnFirstSave ? { requiresSaveAsOnFirstSave: true as const } : {}),
              ...(tab.keptOriginalPath ? { keptOriginalPath: tab.keptOriginalPath } : {}),
          }
        : null;
}

// Recovery carries annotations that were never written to the file, so it may
// only be replayed onto the exact bytes it was captured from. A working copy
// that moved, was rewritten, or belongs to a different document instance makes
// the payload unattributable rather than merely stale.
async function applyAnnotationRecovery(
    checkpointTab: IWorkspaceCheckpointTab,
    workspace: IWorkspaceExpose,
    session: IWorkspaceDocumentController,
) {
    if (checkpointTab.annotationRecoveryInvalid) {
        return false;
    }
    const recovery = checkpointTab.annotationRecovery;
    if (!recovery) {
        return true;
    }
    const state = workspace.getAutomationStateSnapshot();
    if (
        state.workingCopyPath !== recovery.workingCopyRef ||
        state.documentIdentity?.token !== recovery.workingByteRevision ||
        session.snapshot.value.identity.documentInstanceId !== recovery.documentInstanceId
    ) {
        return false;
    }
    if (recovery.payload !== undefined) {
        await workspace.restoreCanonicalAnnotationRecovery?.(recovery.payload);
    }
    return true;
}

function matchesCheckpointDocument(tab: IWorkspaceCheckpointTab, session: IWorkspaceDocumentController): boolean {
    const { identity } = session.snapshot.value;
    if (identity.isDjvu !== tab.isDjvu) {
        return false;
    }
    if (tab.sourceRef !== null) {
        return identity.originalPath === tab.sourceRef;
    }
    return tab.workingCopyRef === null || identity.workingCopyPath === tab.workingCopyRef || identity.documentRef === tab.workingCopyRef;
}

async function restoreTab(checkpointTab: IWorkspaceCheckpointTab, session: IWorkspaceDocumentController, shown: boolean) {
    if (!matchesCheckpointDocument(checkpointTab, session)) {
        return false;
    }
    const recoveryTarget = getRecoveryTarget(checkpointTab);
    // A tab that is not shown opens its document when it is, at the place it
    // was checkpointed at. Shown tabs and tabs with unsaved work (kept
    // mounted) open now.
    if (!shown && !recoveryTarget) {
        const view = session.getView(checkpointTab.tabId);
        view?.restoreView(createCheckpointViewSeed(checkpointTab, view.toolbarSnapshot.value));
        return true;
    }
    const workspace = (await session.getView(checkpointTab.tabId)?.whenMounted()) ?? null;
    if (!workspace || !matchesCheckpointDocument(checkpointTab, session)) {
        return false;
    }
    // Nothing replaces the stored drafts before they are applied; drafts that are not applied stay as stored.
    const settleDrafts =
        checkpointTab.annotationRecovery?.payload === undefined && !checkpointTab.annotationRecoveryInvalid
            ? undefined
            : workspace.holdDocumentDrafts?.();
    let recoveryApplied = false;
    try {
        if (recoveryTarget && !(await workspace.handleOpenFileWithResult(recoveryTarget))) {
            return false;
        }
        // Only the shown tab waits for its pixels; a hidden one paints when selected.
        if (shown) {
            await workspace.waitForDocumentOpenSettled();
        }
        if (session.snapshot.value.phase !== 'presented' || !matchesCheckpointDocument(checkpointTab, session)) {
            return false;
        }
        recoveryApplied = await applyAnnotationRecovery(checkpointTab, workspace, session);
        workspace.restoreViewState(checkpointTab);
        // The tab itself opened and keeps its view. Only an unattributable
        // recovery is withheld; reporting it keeps the checkpoint as evidence.
        return recoveryApplied;
    } finally {
        settleDrafts?.(recoveryApplied);
    }
}

// A view of a restored document starts from its own checkpointed place, so a
// view that is hidden now opens there when it is first shown.
function createCheckpointViewSeed(
    checkpointTab: IWorkspaceCheckpointTab,
    documentToolbar: IWorkspaceToolbarSnapshot,
): IWorkspaceDocumentViewSeed {
    const toolbarSnapshot: IWorkspaceToolbarSnapshot = {
        ...documentToolbar,
        ...(checkpointTab.currentPage !== null ? { currentPage: checkpointTab.currentPage } : {}),
        ...(checkpointTab.zoomMode !== null ? { zoomMode: checkpointTab.zoomMode } : {}),
        ...(checkpointTab.zoom !== null ? { zoom: checkpointTab.zoom } : {}),
        ...(checkpointTab.continuousScroll != null ? { continuousScroll: checkpointTab.continuousScroll } : {}),
        ...(checkpointTab.viewMode != null ? { viewMode: checkpointTab.viewMode } : {}),
        ...(checkpointTab.viewRotation != null ? { viewRotation: checkpointTab.viewRotation } : {}),
    };
    return {
        toolbarSnapshot,
        viewState: createTabViewSessionState(toolbarSnapshot),
    };
}

// A second view of a restored document takes its own place once it shows.
async function restoreLinkedTab(
    checkpointTab: IWorkspaceCheckpointTab,
    options: Pick<IRestoreWorkspaceCheckpointOptions, 'documentSessions'>,
    shown: boolean,
) {
    const view = options.documentSessions.getView(checkpointTab.tabId);
    if (!shown) {
        view?.restoreView(createCheckpointViewSeed(checkpointTab, view.toolbarSnapshot.value));
        return true;
    }
    const workspace = (await view?.whenMounted()) ?? null;
    if (!workspace) {
        return false;
    }
    await workspace.waitForDocumentOpenSettled();
    workspace.restoreViewState(checkpointTab);
    return true;
}

/**
 * Rebuilds the saved tabs and panes. Every tab gets its document at once, so
 * titles and dirty dots show before anything loads; unsaved work reopens from
 * its working copy, and the others open when their tab is shown. Returns the
 * paths whose state could not be restored.
 */
export async function restoreWorkspaceCheckpoint(checkpoint: IWorkspaceCheckpoint, options: IRestoreWorkspaceCheckpointOptions) {
    options.restoreGraph(checkpoint);
    // Tabs that viewed one PDF come back as views of one document again: a
    // later view names the first, and older checkpoints share its working
    // copy. Only the first of them restores the document.
    const linkedToTabId = new Map<string, string>();
    const firstTabByWorkingCopy = new Map<TDocumentRef, string>();
    const firstTabIds = new Set<string>();
    const tabById = new Map<string, IWorkspaceCheckpointTab>(checkpoint.tabs.map((tab) => [tab.tabId, tab] as const));
    for (const tab of checkpoint.tabs) {
        const named = tab.linkedToTabId && firstTabIds.has(tab.linkedToTabId) ? tab.linkedToTabId : undefined;
        const firstTabId = tab.isDjvu
            ? undefined
            : (named ?? (tab.workingCopyRef ? firstTabByWorkingCopy.get(tab.workingCopyRef) : undefined));
        if (firstTabId) {
            linkedToTabId.set(tab.tabId, firstTabId);
            continue;
        }
        firstTabIds.add(tab.tabId);
        if (tab.workingCopyRef && !tab.isDjvu) {
            firstTabByWorkingCopy.set(tab.workingCopyRef, tab.tabId);
        }
        options.documentSessions.assignDocument(tab.tabId, {
            fileName: tab.fileName,
            originalPath: tab.sourceRef,
            isDjvu: tab.isDjvu,
            isDirty: tab.isDirty,
            documentInstanceId: parseDocumentInstanceId(tab.annotationRecovery?.documentInstanceId),
            recoveryWorkingCopyPath: tab.isDirty ? tab.workingCopyRef : null,
            ...(options.sequential ? { deferAutoRestore: true } : {}),
        });
    }
    const graphActiveTabId = options.activeTabId.value;
    const restoredByTabId = new Map<string, Promise<boolean>>();
    const isTabCurrentlyShown = (tabId: string) =>
        options.isTabShown ? options.isTabShown(tabId) : checkpoint.panes.some((pane) => pane.activeTabId === tabId);
    const restoreSingleTab = (tab: IWorkspaceCheckpointTab) => {
        const shown = isTabCurrentlyShown(tab.tabId);
        const firstTabId = linkedToTabId.get(tab.tabId);
        const restored = (async () => {
            if (firstTabId) {
                const sourceRestored = (await restoredByTabId.get(firstTabId)) === true;
                const sourceTab = tabById.get(firstTabId);
                const sourceSession = options.documentSessions.getSession(firstTabId);
                const sourceMatches =
                    sourceTab !== undefined && sourceSession !== null && matchesCheckpointDocument(sourceTab, sourceSession);
                const documentToolbar =
                    sourceRestored && sourceMatches ? options.documentSessions.getView(firstTabId)?.toolbarSnapshot.value : undefined;
                return (
                    documentToolbar !== undefined &&
                    options.documentSessions.linkView(firstTabId, tab.tabId, createCheckpointViewSeed(tab, documentToolbar)) &&
                    (await restoreLinkedTab(tab, options, isTabCurrentlyShown(tab.tabId)))
                );
            }
            const session = options.documentSessions.getSession(tab.tabId);
            if (session === null || !matchesCheckpointDocument(tab, session)) {
                return false;
            }
            session.releaseDeferredRestore?.();
            // Use live pane selection so switching away from a clean tab never
            // stalls waiting for it to remount, while selecting a formerly
            // hidden deferred tab awaits the open released synchronously.
            const activeNow = isTabCurrentlyShown(tab.tabId) || session.snapshot.value.activeTransaction !== null;
            return await restoreTab(tab, session, activeNow);
        })().catch(() => false);
        restoredByTabId.set(tab.tabId, restored);
        // The window's shown tab ends the startup overlay once its view presents.
        if (shown && tab.tabId === checkpoint.activeTabId) {
            void reportStartupFirstView(restored);
        }
        return restored;
    };

    let resultsByTabId: Map<string, boolean>;
    if (options.sequential) {
        const orderedTabs: IWorkspaceCheckpointTab[] = [];
        const addedTabIds = new Set<string>();
        const pushTab = (tab: IWorkspaceCheckpointTab | undefined) => {
            if (!tab || addedTabIds.has(tab.tabId)) {
                return;
            }
            const linkedFirstId = linkedToTabId.get(tab.tabId);
            if (linkedFirstId && !addedTabIds.has(linkedFirstId)) {
                const primarySource = checkpoint.tabs.find((candidate) => candidate.tabId === linkedFirstId);
                if (primarySource) {
                    addedTabIds.add(primarySource.tabId);
                    orderedTabs.push(primarySource);
                }
            }
            addedTabIds.add(tab.tabId);
            orderedTabs.push(tab);
        };
        const primaryTab =
            (checkpoint.activeTabId ? checkpoint.tabs.find((candidate) => candidate.tabId === checkpoint.activeTabId) : undefined) ??
            checkpoint.tabs.find((candidate) => checkpoint.panes.some((pane) => pane.activeTabId === candidate.tabId));
        pushTab(primaryTab);
        for (const tab of checkpoint.tabs) {
            pushTab(tab);
        }

        let primarySettledNotified = false;
        const notifyPrimarySettled = () => {
            if (primarySettledNotified) {
                return;
            }
            primarySettledNotified = true;
            options.onPrimaryTabSettled?.();
        };
        if (!primaryTab) {
            notifyPrimarySettled();
        }

        resultsByTabId = new Map();
        try {
            for (const tab of orderedTabs) {
                const restored = await restoreSingleTab(tab);
                resultsByTabId.set(tab.tabId, restored);
                if (primaryTab && tab.tabId === primaryTab.tabId) {
                    notifyPrimarySettled();
                }
            }
        } finally {
            for (const tab of orderedTabs) {
                options.documentSessions.getSession(tab.tabId)?.releaseDeferredRestore?.();
            }
        }
        notifyPrimarySettled();
    } else {
        const results = await Promise.all(checkpoint.tabs.map((tab) => restoreSingleTab(tab)));
        resultsByTabId = new Map(checkpoint.tabs.map((tab, index) => [tab.tabId, results[index] === true]));
        options.onPrimaryTabSettled?.();
    }

    const failedPaths = checkpoint.tabs.flatMap((tab): TDocumentRef[] => {
        const failedPath = tab.sourceRef ?? tab.workingCopyRef;
        return !resultsByTabId.get(tab.tabId) && failedPath ? [failedPath] : [];
    });
    // Tabs are clickable while their documents reopen. A tab the user chose in
    // that window outranks the checkpoint's choice.
    if (checkpoint.activeTabId && options.activeTabId.value === graphActiveTabId) {
        options.activateTab(checkpoint.activeTabId);
    }
    return failedPaths;
}
