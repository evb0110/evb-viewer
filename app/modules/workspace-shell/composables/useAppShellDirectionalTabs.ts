import { assertNever } from '@contracts/assertNever';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { useFailureToast } from '@app/composables/useFailureToast';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { ComputedRef, InjectionKey, Ref } from 'vue';
import { isEqual } from 'es-toolkit/predicate';
import type { TDocumentRef } from '@contracts/documentRef';
import { parseTabId } from '@contracts/windowTabs';
import type { IEditorPaneState, TPaneDirection } from '@contracts/editorPanes';
import type { ITab } from '@app/types/tabs';
import type {
    ITabContextAvailability,
    TDirectionalCommandAvailability,
    TDirectionalTabContextCommand,
    TTabContextCommand,
} from '@app/types/tabContextMenu';
import { hasElectronAPI } from '@app/utils/platform';
import { isBrowserDocumentRef } from '@app/utils/documentRef';
import { getDocumentPickerCapability, getDocumentWindowCapability } from '@app/utils/platformDocuments';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { TChangeWorkspaceLayout } from '@app/modules/workspace-shell/composables/workspaceLayoutChange';

export type TPaneAction =
    | { kind: 'join' | 'maximize' }
    | { kind: 'view' | 'file' | 'whiteboard'; direction: TPaneDirection }
    | { kind: 'move'; tabId: string; direction?: TPaneDirection; index?: number };

export const paneActionKey: InjectionKey<(paneId: string, action: TPaneAction) => Promise<void>> = Symbol('pane-action');

interface IUseAppShellDirectionalTabsOptions {
    handleOpenInNewTab: (target: TDocumentRef | TOpenFileResult, paneId: string) => Promise<boolean>;
    toggleMaximizedPane: () => void;
    stagedTabIds: Readonly<Ref<readonly string[]>>;

    activePaneId: Ref<string | null>;
    panes: Ref<IEditorPaneState[]>;
    tabs: Ref<ITab[]>;
    documentSessionsByTabId: Ref<Record<string, IWorkspaceDocumentController>>;
    isTabTransitionBusy: ComputedRef<boolean>;
    getPaneById: (paneId: string | null | undefined) => IEditorPaneState | null;
    getPaneByTabId: (tabId: string) => IEditorPaneState | null;
    splitPane: (sourcePaneId: string, direction: TPaneDirection) => string | null;
    moveTabToPane: (tabId: string, targetPaneId: string, activate?: boolean, targetIndex?: number | null) => boolean;
    createTab: (options: { paneId?: string | null; activate?: boolean }) => ITab;
    activatePane: (paneId: string) => void;
    activateTab: (paneId: string, tabId: string) => void;
    /** Shows the source tab's document in the target tab too; false when it cannot be linked. */
    linkDocumentView: (sourceTabId: string, targetTabId: string) => boolean;
    isSingletonPlaceholderCloseBlocked: (paneId: string, tabId: string) => boolean;
    isTabStartBusy?: (tabId: string) => boolean;
    enqueueTabTransition: <T>(task: () => Promise<T>) => Promise<T | undefined>;
    changeWorkspaceLayout: TChangeWorkspaceLayout;
    moveTabToNewWindow: (tabId: string) => Promise<void>;
    moveTabToWindow: (windowId: number, tabId: string) => Promise<void>;
    handleCloseTab: (paneId: string, tabId: string) => Promise<void>;
}

type TStaticTabContextCommand = Exclude<TTabContextCommand, TDirectionalTabContextCommand>;
type TStaticTabContextCommandWithoutTargetWindow = Exclude<TStaticTabContextCommand, { kind: 'move-to-window' }>;

function createDirectionalAvailability(value: boolean): TDirectionalCommandAvailability {
    return {
        left: value,
        right: value,
        up: value,
        down: value,
    };
}

export const useAppShellDirectionalTabs = (options: IUseAppShellDirectionalTabsOptions) => {
    const {
        activePaneId,
        panes,
        tabs,
        isTabTransitionBusy,
        getPaneById,
        getPaneByTabId,
        splitPane,
        moveTabToPane,
        createTab,
        activatePane,
        activateTab,
        isSingletonPlaceholderCloseBlocked,
        enqueueTabTransition,
        moveTabToNewWindow,
        moveTabToWindow,
        handleCloseTab,
    } = options;

    const { t } = useTypedI18n();
    const { presentFailureToast } = useFailureToast();
    const canTransferTabsAcrossWindows = computed(() => hasElectronAPI());

    function buildTabContextAvailabilityForPane(pane: IEditorPaneState, transitionsBusy: boolean): ITabContextAvailability {
        const activeTabIdForPane = pane.activeTabId;
        const hasActiveTab = Boolean(activeTabIdForPane);
        const startBusy = activeTabIdForPane ? options.isTabStartBusy?.(activeTabIdForPane) === true : false;
        const closeBlocked = activeTabIdForPane ? isSingletonPlaceholderCloseBlocked(pane.paneId, activeTabIdForPane) : false;
        return {
            split: createDirectionalAvailability(hasActiveTab && !transitionsBusy),
            splitEmpty: createDirectionalAvailability(!transitionsBusy),
            canClose: hasActiveTab && !transitionsBusy && !closeBlocked,
            canCreate: true,
            canMoveToNewWindow: canTransferTabsAcrossWindows.value && tabs.value.length > 1 && !transitionsBusy && !startBusy,
            canMoveToWindow: canTransferTabsAcrossWindows.value && !transitionsBusy && !startBusy,
        };
    }

    const tabContextAvailabilityByPane = computed<Record<string, ITabContextAvailability>>((previous) => {
        const result: Record<string, ITabContextAvailability> = {};
        const transitionsBusy = isTabTransitionBusy.value;
        let unchanged = previous !== undefined && Object.keys(previous).length === panes.value.length;

        for (const pane of panes.value) {
            const availability = buildTabContextAvailabilityForPane(pane, transitionsBusy);
            const previousAvailability = previous?.[pane.paneId];
            result[pane.paneId] = previousAvailability && isEqual(previousAvailability, availability) ? previousAvailability : availability;
            unchanged &&= result[pane.paneId] === previousAvailability;
        }

        return unchanged && previous ? previous : result;
    });

    // Split Right/Down shows the active tab's PDF in the new pane as a second
    // view of the same document, also while that PDF is still opening; New
    // Pane and anything that is not a PDF open an empty pane. The split ends
    // once the views it resized and the new pane's view are placed.
    function splitEditorInto(direction: TPaneDirection, linkSourceDocument: boolean, paneId = activePaneId.value) {
        return options.changeWorkspaceLayout(async (fence) => {
            await fence();
            await enqueueTabTransition(() => {
                const sourcePane = getPaneById(paneId);
                if (!sourcePane) {
                    return Promise.resolve();
                }
                const newPaneId = splitPane(sourcePane.paneId, direction);
                if (!newPaneId) {
                    return Promise.resolve();
                }

                const newTab = createTab({
                    paneId: newPaneId,
                    activate: true,
                });
                if (linkSourceDocument && sourcePane.activeTabId) {
                    options.linkDocumentView(sourcePane.activeTabId, newTab.id);
                }
                activatePane(newPaneId);
                return Promise.resolve();
            });
        });
    }

    const splitEditor = (direction: TPaneDirection) => splitEditorInto(direction, true);
    const splitEditorEmpty = (direction: TPaneDirection) => splitEditorInto(direction, false);

    function moveTab(targetId: string, action: Extract<TPaneAction, { kind: 'move' }>) {
        const { tabId, direction, index } = action;
        return options.changeWorkspaceLayout(async (fence) => {
            await enqueueTabTransition(async () => {
                if (options.isTabStartBusy?.(tabId)) {
                    return;
                }
                await options.documentSessionsByTabId.value[tabId]?.prepareTransfer(() => undefined);
                await fence();
                const source = getPaneByTabId(tabId);
                if (!source || !getPaneById(targetId) || options.isTabStartBusy?.(tabId) || options.stagedTabIds.value.includes(tabId)) {
                    return;
                }
                const destination = direction ? splitPane(targetId, direction) : targetId;
                if (destination) {
                    moveTabToPane(tabId, destination, true, index);
                }
            });
        });
    }

    // Keep the selected view of each shared document. Close redundant views
    // through normal tab lifecycle so a dirty document never loses its owner.
    async function joinPanes(paneId: string) {
        const selected = getPaneById(paneId)?.activeTabId;
        if (!selected || options.stagedTabIds.value.length) {
            return;
        }
        const seen = new Set<IWorkspaceDocumentController>();
        const ids = panes.value.flatMap((pane) => pane.tabIds);
        const ordered = [selected, ...ids.filter((id) => id !== selected)];
        if (ids.some((id) => options.isTabStartBusy?.(id))) {
            return;
        }
        for (const id of ordered) {
            const session = options.documentSessionsByTabId.value[id];
            if (!session) {
                continue;
            }
            const pane = getPaneByTabId(id);
            if (pane && seen.has(session) && session.views.value.size > 1) {
                await handleCloseTab(pane.paneId, id);
            }
            seen.add(session);
        }
        await options.changeWorkspaceLayout(async (fence) => {
            await enqueueTabTransition(async () => {
                const incoming = panes.value.filter((pane) => pane.paneId !== paneId).flatMap((pane) => pane.tabIds);
                for (const id of incoming) {
                    await options.documentSessionsByTabId.value[id]?.prepareTransfer(() => undefined);
                }
                await fence();
                if (!getPaneById(paneId) || options.stagedTabIds.value.length || incoming.some((id) => options.isTabStartBusy?.(id))) {
                    return;
                }
                for (const id of incoming) {
                    moveTabToPane(id, paneId, false);
                }
                activateTab(paneId, selected);
            });
        });
    }

    async function performPaneAction(paneId: string, action: TPaneAction) {
        if (!getPaneById(paneId) || isTabTransitionBusy.value) {
            return;
        }
        try {
            switch (action.kind) {
                case 'maximize':
                    activatePane(paneId);
                    options.toggleMaximizedPane();
                    return;
                case 'join':
                    return await joinPanes(paneId);
                case 'move':
                    return await moveTab(paneId, action);
                case 'view':
                    return await splitEditorInto(action.direction, true, paneId);
                case 'file':
                case 'whiteboard': {
                    // Pick first. Cancelling a native picker leaves the layout alone.
                    const target =
                        action.kind === 'file'
                            ? await getDocumentPickerCapability().openDocumentDialog()
                            : await getDocumentWindowCapability().createWhiteboard();
                    if (!target) {
                        return;
                    }
                    await options.changeWorkspaceLayout(async (fence) => {
                        await fence();
                        const id = await enqueueTabTransition(async () => splitPane(paneId, action.direction));
                        if (id) {
                            await options.handleOpenInNewTab(target, id);
                        }
                    });
                    return;
                }
                default:
                    assertNever(action);
            }
        } catch (error) {
            presentFailureToast({
                ...captureFailureForPresentation({
                    code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                    local: { source: 'workspace', message: 'Pane action failed', cause: error },
                }),
                title: t('tabs.paneActionFailed'),
            });
        }
    }

    async function closeOtherTabs(paneId: string, tabId: string) {
        const pane = getPaneById(paneId);
        if (!pane) {
            return;
        }
        const targetIds = pane.tabIds.filter((id) => id !== tabId);
        for (const id of targetIds) {
            await handleCloseTab(paneId, id);
        }
    }

    async function closeTabsToRight(paneId: string, tabId: string) {
        const pane = getPaneById(paneId);
        if (!pane) {
            return;
        }
        const parsedTabId = parseTabId(tabId);
        if (parsedTabId === null) {
            return;
        }
        const index = pane.tabIds.indexOf(parsedTabId);
        if (index < 0) {
            return;
        }
        const targetIds = pane.tabIds.slice(index + 1);
        for (const id of targetIds) {
            await handleCloseTab(paneId, id);
        }
    }

    function getTabFilePath(tabId: string): TDocumentRef | null {
        const path = options.documentSessionsByTabId.value[tabId]?.snapshot.value.identity.originalPath ?? null;
        return typeof path === 'string' && path.trim().length > 0 && !isBrowserDocumentRef(path) ? path : null;
    }

    async function runTabPathAction(tabId: string, action: 'reveal-in-folder' | 'copy-path') {
        const path = getTabFilePath(tabId);
        if (path === null) {
            return;
        }
        try {
            if (action === 'copy-path') {
                await globalThis.navigator.clipboard.writeText(path);
            } else if (!(await getDocumentWindowCapability().showItemInFolder(path))) {
                throw new Error('File manager did not reveal the file');
            }
        } catch (error) {
            BrowserLogger.warn('workspace', 'Tab action failed', { action, error });
            presentFailureToast({
                ...captureFailureForPresentation({
                    code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                    local: { source: 'workspace', message: `Tab ${action} failed`, cause: error },
                }),
                title: t(action === 'copy-path' ? 'assistant.copyFailed' : 'errors.workspace.revealInFolderFailed'),
            });
        }
    }

    function isDirectionalContextCommand(command: TTabContextCommand): command is TDirectionalTabContextCommand {
        return 'direction' in command;
    }

    function getStaticContextCommandRunner(paneId: string, tabId: string, command: TStaticTabContextCommand) {
        if (command.kind === 'move-to-window') {
            return () =>
                options.isTabStartBusy?.(tabId)
                    ? Promise.resolve()
                    : enqueueTabTransition(() => moveTabToWindow(command.targetWindowId, tabId));
        }

        const handlers = {
            'new-tab': () => {
                createTab({
                    paneId,
                    activate: true,
                });
                return Promise.resolve();
            },
            'close-tab': () => handleCloseTab(paneId, tabId),
            'close-others': () => closeOtherTabs(paneId, tabId),
            'close-right': () => closeTabsToRight(paneId, tabId),
            'reveal-in-folder': () => runTabPathAction(tabId, 'reveal-in-folder'),
            'copy-path': () => runTabPathAction(tabId, 'copy-path'),
            'move-to-new-window': () =>
                options.isTabStartBusy?.(tabId) ? Promise.resolve() : enqueueTabTransition(() => moveTabToNewWindow(tabId)),
        } satisfies Record<TStaticTabContextCommandWithoutTargetWindow['kind'], () => Promise<void>>;

        return handlers[command.kind];
    }

    async function runDirectionalContextCommand(command: TDirectionalTabContextCommand) {
        const handlers = {
            split: splitEditor,
            'split-empty': splitEditorEmpty,
        } satisfies Record<TDirectionalTabContextCommand['kind'], (direction: TPaneDirection) => Promise<void>>;

        await handlers[command.kind](command.direction);
    }

    async function handleTabContextCommand(paneId: string, tabId: string, command: TTabContextCommand) {
        const pane = getPaneById(paneId);
        if (!pane) {
            return;
        }

        activatePane(paneId);
        activateTab(paneId, tabId);
        await runTabContextCommand(paneId, tabId, command);
    }

    async function runTabContextCommand(paneId: string, tabId: string, command: TTabContextCommand) {
        if (isDirectionalContextCommand(command)) {
            await runDirectionalContextCommand(command);
            return;
        }

        await getStaticContextCommandRunner(paneId, tabId, command)();
    }

    function cleanup() {
        // Stable lifecycle hook retained for the shell binding.
    }

    return {
        tabContextAvailabilityByPane,
        splitEditor,
        splitEditorEmpty,
        handleTabContextCommand,
        performPaneAction,
        cleanup,
    };
};
