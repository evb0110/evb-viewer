import type { Ref } from 'vue';
import { requireTabId, type TTabId } from '@contracts/windowTabs';
import { requirePaneId, type IEditorPaneState, type TEditorLayoutNode } from '@contracts/editorPanes';
import { parseDocumentRef } from '@contracts/documentRef';
import type { IWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import { createEpochMs } from '@contracts/timestamps';
import type { ITab } from '@app/types/tabs';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import type { IWorkspaceDocumentRefs } from '@app/types/workspaceDocumentRecovery';
import {
    describeTabDocument,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

interface IBuildWorkspaceCheckpointOptions {
    panes: Ref<IEditorPaneState[]>;
    tabs: Ref<ITab[]>;
    layout: Ref<TEditorLayoutNode | null>;
    activePaneId: Ref<string | null>;
    activeTabId: Ref<string | null>;
    documentSessionsByTabId: Ref<Record<string, IWorkspaceDocumentController>>;
    getPaneByTabId(tabId: string): IEditorPaneState | null;
}

export class WorkspaceCheckpointCaptureError extends Error {
    public readonly code = 'WORKSPACE_CHECKPOINT_CAPTURE_FAILED' as const;
    public readonly tabId: string;
    public override readonly cause: unknown;

    public constructor(tabId: string, cause: unknown) {
        super(`Workspace checkpoint could not capture document state for tab ${tabId}`);
        this.name = 'WorkspaceCheckpointCaptureError';
        this.tabId = tabId;
        this.cause = cause;
    }
}

function cloneEditorLayoutNode(node: TEditorLayoutNode | null): TEditorLayoutNode | null {
    if (!node) {
        return null;
    }

    if (node.type === 'leaf') {
        return {
            type: 'leaf',
            paneId: node.paneId,
        };
    }

    return {
        type: 'split',
        id: node.id,
        orientation: node.orientation,
        ratio: node.ratio,
        first: cloneEditorLayoutNode(node.first) ?? node.first,
        second: cloneEditorLayoutNode(node.second) ?? node.second,
    };
}

// Only the refs: the automation snapshot would diff every annotation of every
// mounted document on each tab switch to answer this.
function readWorkspaceDocumentRefs(workspace: IWorkspaceExpose, tabId: string) {
    try {
        return workspace.getWorkspaceDocumentRefs();
    } catch (error) {
        throw new WorkspaceCheckpointCaptureError(tabId, error);
    }
}

// The views of a document share one context, so any view with a mounted
// workspace speaks for the document; this tab's own view comes first.
function findDocumentWorkspace(session: IWorkspaceDocumentController, tabId: string) {
    const ownWorkspace = session.getView(tabId)?.mountedWorkspace.value ?? null;
    if (ownWorkspace) {
        return ownWorkspace;
    }
    for (const view of session.views.value.values()) {
        if (view.mountedWorkspace.value) {
            return view.mountedWorkspace.value;
        }
    }
    return null;
}

/** The window's tabs, panes and views. A document's unsaved work is its drafts, which its own edits commit. */
export function buildWorkspaceCheckpoint(options: IBuildWorkspaceCheckpointOptions) {
    const firstTabByDocument = new Map<IWorkspaceDocumentController, TTabId>();

    return {
        version: 1,
        capturedAt: createEpochMs(),
        activePaneId: options.activePaneId.value === null ? null : requirePaneId(options.activePaneId.value),
        activeTabId: options.activeTabId.value === null ? null : requireTabId(options.activeTabId.value),
        layout: cloneEditorLayoutNode(options.layout.value),
        panes: options.panes.value.map((pane) => ({
            paneId: requirePaneId(pane.paneId),
            tabIds: pane.tabIds.map((tabId) => requireTabId(tabId)),
            activeTabId: pane.activeTabId === null ? null : requireTabId(pane.activeTabId),
        })),
        tabs: options.tabs.value.flatMap((tab) => {
            const session = options.documentSessionsByTabId.value[tab.id];
            if (!session) {
                return [];
            }
            const tabId = requireTabId(tab.id);
            const pane = options.getPaneByTabId(tab.id);
            const paneId = pane ? requirePaneId(pane.paneId) : null;
            const tabMeta = describeTabDocument(session.snapshot.value);
            const originalPath = parseDocumentRef(tabMeta.originalPath);
            const view = session.getView(tabId) ?? null;
            const workspace = findDocumentWorkspace(session, tabId);
            const documentRefs: IWorkspaceDocumentRefs = workspace
                ? readWorkspaceDocumentRefs(workspace, tabId)
                : {
                      sourceRef: session.snapshot.value.identity.originalPath ?? null,
                      workingCopyRef: session.snapshot.value.identity.workingCopyPath ?? null,
                      requiresSaveAsOnFirstSave: false,
                  };
            // The first tab of a document opens it at restore; the later ones link to it.
            const linkedToTabId = firstTabByDocument.get(session);
            if (!linkedToTabId) {
                firstTabByDocument.set(session, tabId);
            }
            const toolbar = view?.toolbarSnapshot.value ?? null;
            const reader = toolbar && (toolbar.hasPdf || view?.restored) ? toolbar : null;
            return [
                {
                    tabId,
                    paneId,
                    fileName: tabMeta.fileName,
                    sourceRef: documentRefs.sourceRef ?? originalPath ?? null,
                    workingCopyRef: documentRefs.workingCopyRef,
                    ...(linkedToTabId ? { linkedToTabId } : {}),
                    requiresSaveAsOnFirstSave: documentRefs.requiresSaveAsOnFirstSave,
                    ...(documentRefs.wasEncrypted === undefined ? {} : { wasEncrypted: documentRefs.wasEncrypted }),
                    isDirty: tabMeta.isDirty,
                    isDjvu: tabMeta.isDjvu || (toolbar?.isDjvuMode ?? false),
                    currentPage: reader?.currentPage ?? null,
                    zoom: reader?.zoom ?? null,
                    zoomMode: reader?.zoomMode ?? null,
                    continuousScroll: reader?.continuousScroll ?? null,
                    viewMode: reader?.viewMode ?? null,
                    viewRotation: reader?.viewRotation ?? null,
                    // A cleanup surface is not restorable without its file-backed
                    // page mapping. Keep the checkpoint on the reader surface;
                    // completed outputs are recovered through the main journal.
                },
            ];
        }),
    } satisfies IWorkspaceCheckpoint;
}
