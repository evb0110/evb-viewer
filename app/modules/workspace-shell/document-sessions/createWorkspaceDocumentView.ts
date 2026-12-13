import type { Ref, ShallowRef } from 'vue';
import type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
import { isEqual } from 'es-toolkit/predicate';
import { createDefaultWorkspaceToolbarSnapshot, type IWorkspaceExpose, type IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { ITabViewSessionState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import { createTabViewSessionState } from '@app/modules/workspace-shell/tabs/createTabViewSessionState';
import {
    createEmptyViewNavigationHistoryState,
    type IViewNavigationHistoryState,
} from '@app/modules/workspace-shell/composables/useViewNavigationHistory';

/** The document's edit state: whatever view shows the document shows it alike. */
export type TDocumentEditState = Pick<
    IWorkspaceToolbarSnapshot,
    'canSave' | 'canUndo' | 'canRedo' | 'isMutationLocked' | 'isSaving' | 'isSavingAs' | 'isAnySaving' | 'isHistoryBusy'
>;

/**
 * One tab's view of a document: what its workspace shows (toolbar projection,
 * page, zoom and panels) and the workspace mounted for it. The document
 * controller owns the views; a tab reads and writes only its own.
 */
export interface IWorkspaceDocumentView {
    readonly tabId: string;
    /**
     * The mounted workspace's toolbar; an unmounted view shows the copy it
     * retained, with the document's current edit state.
     */
    readonly toolbarSnapshot: Readonly<Ref<IWorkspaceToolbarSnapshot>>;
    readonly viewState: Readonly<ShallowRef<ITabViewSessionState>>;
    readonly readingAnchor: Readonly<ShallowRef<IPdfSemanticAnchor | null>>;
    readonly navigationHistory: ShallowRef<IViewNavigationHistoryState>;
    readonly mountedWorkspace: Readonly<ShallowRef<IWorkspaceExpose | null>>;
    /** Whether a mounted surface in this view holds it against cold-tab eviction. */
    readonly isMountHeld: Readonly<Ref<boolean>>;
    /** Acquires a mount hold until the returned disposer runs (or the view retires). */
    holdMounted(reason?: string): () => void;
    /** Sets the toolbar an unmounted view shows: a checkpoint's or a remapped page's. */
    publishToolbarSnapshot(snapshot: IWorkspaceToolbarSnapshot): void;
    applyViewState(state: ITabViewSessionState, anchor?: IPdfSemanticAnchor | null): void;
    /**
     * Sets the place a checkpoint kept for this view before it is first
     * shown; its first source then opens there instead of at the defaults.
     */
    restoreView(seed: IWorkspaceDocumentViewSeed): void;
    /** Whether the view's place came from a checkpoint. */
    readonly restored: boolean;
    /** Retains this view's current place before its presentation is replaced. */
    captureReadingAnchor(): IPdfSemanticAnchor | null;
    /** The mounted workspace, or null once the document has failed or the view was removed. */
    whenMounted(): Promise<IWorkspaceExpose | null>;
}

export interface IWorkspaceDocumentViewSeed {
    toolbarSnapshot: IWorkspaceToolbarSnapshot;
    viewState: ITabViewSessionState;
    readingAnchor?: IPdfSemanticAnchor | null;
}

/** The controller's handle on a view: mounting and settling its waiters. */
export interface IWorkspaceDocumentViewRecord extends IWorkspaceDocumentView {
    mount(workspace: IWorkspaceExpose): void;
    /** Clears the mount if it is this workspace; reports whether it was. */
    unmount(workspace: IWorkspaceExpose): boolean;
    settleMountWaiters(workspace: IWorkspaceExpose | null): void;
    /** Ends the view: it drops its workspace, answers every waiter with null and takes no new mount. */
    retire(): void;
}

export function createWorkspaceDocumentView(
    tabId: string,
    options: {
        /** A failed document resolves mount waiters with null instead of waiting. */
        isDocumentFailed: () => boolean;
        /** The loaded document's edit state, which the view shows over its own toolbar. */
        editState: Readonly<Ref<TDocumentEditState | null>>;
        /** A view of a document another view already shows starts from that view. */
        seed?: IWorkspaceDocumentViewSeed | undefined;
    },
): IWorkspaceDocumentViewRecord {
    const retainedToolbarSnapshot = shallowRef(options.seed?.toolbarSnapshot ?? createDefaultWorkspaceToolbarSnapshot());
    const mountedWorkspace = shallowRef<IWorkspaceExpose | null>(null);
    const toolbarSnapshot = computed<IWorkspaceToolbarSnapshot>((previous) => {
        const own = mountedWorkspace.value?.getToolbarSnapshot() ?? retainedToolbarSnapshot.value;
        const editState = options.editState.value;
        const next = editState ? { ...own, ...editState } : own;
        return previous && isEqual(previous, next) ? previous : next;
    });
    const viewState = shallowRef(options.seed?.viewState ?? createTabViewSessionState(toolbarSnapshot.value));
    const readingAnchor = shallowRef<IPdfSemanticAnchor | null>(options.seed?.readingAnchor ?? null);
    const navigationHistory = shallowRef<IViewNavigationHistoryState>(createEmptyViewNavigationHistoryState());
    const mountHolds = shallowRef<ReadonlySet<symbol>>(new Set());
    const isMountHeld = computed(() => mountHolds.value.size > 0);
    const mountWaiters = new Set<(workspace: IWorkspaceExpose | null) => void>();
    let retired = false;
    let restored = false;

    function holdMounted(reason = 'view-work') {
        if (retired) {
            return () => undefined;
        }
        const token = Symbol(reason);
        const next = new Set(mountHolds.value);
        next.add(token);
        mountHolds.value = next;
        let released = false;
        return () => {
            if (released || !mountHolds.value.has(token)) {
                return;
            }
            released = true;
            const remaining = new Set(mountHolds.value);
            remaining.delete(token);
            mountHolds.value = remaining;
        };
    }

    function captureReadingAnchor() {
        if (mountedWorkspace.value) {
            readingAnchor.value = mountedWorkspace.value.captureReadingAnchor?.() ?? null;
        }
        return readingAnchor.value;
    }

    function publishToolbarSnapshot(next: IWorkspaceToolbarSnapshot) {
        retainedToolbarSnapshot.value = next;
    }

    function applyViewState(state: ITabViewSessionState, anchor?: IPdfSemanticAnchor | null) {
        if (anchor !== undefined) {
            readingAnchor.value = anchor;
        }
        if (!isEqual(viewState.value, state)) {
            viewState.value = state;
        }
    }

    function settleMountWaiters(workspace: IWorkspaceExpose | null) {
        for (const resolve of mountWaiters) {
            resolve(workspace);
        }
        mountWaiters.clear();
    }

    return {
        tabId,
        toolbarSnapshot,
        viewState,
        readingAnchor,
        navigationHistory,
        captureReadingAnchor,
        mountedWorkspace,
        isMountHeld,
        holdMounted,
        publishToolbarSnapshot,
        applyViewState,
        restoreView(seed) {
            publishToolbarSnapshot(seed.toolbarSnapshot);
            applyViewState(seed.viewState);
            restored = true;
        },
        get restored() {
            return restored;
        },
        whenMounted() {
            if (mountedWorkspace.value) {
                return Promise.resolve(mountedWorkspace.value);
            }
            if (retired || options.isDocumentFailed()) {
                return Promise.resolve(null);
            }
            return new Promise<IWorkspaceExpose | null>((resolve) => {
                mountWaiters.add(resolve);
            });
        },
        mount(workspace) {
            if (retired) {
                return;
            }
            mountedWorkspace.value = workspace;
            settleMountWaiters(workspace);
        },
        unmount(workspace) {
            if (mountedWorkspace.value !== workspace) {
                return false;
            }
            captureReadingAnchor();
            // Taken while the workspace is still readable; the view shows it until its next mount.
            retainedToolbarSnapshot.value = toolbarSnapshot.value;
            mountedWorkspace.value = null;
            return true;
        },
        settleMountWaiters,
        retire() {
            retired = true;
            mountHolds.value = new Set();
            readingAnchor.value = null;
            navigationHistory.value = createEmptyViewNavigationHistoryState();
            mountedWorkspace.value = null;
            settleMountWaiters(null);
        },
    };
}
