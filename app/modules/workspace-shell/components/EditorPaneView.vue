<template>
    <div
        class="editor-pane"
        :class="{
            'is-active': pane.paneId === activePaneId,
            'has-multiple-panes': paneCount > 1,
            'is-in-place': inPlace,
        }"
        :data-editor-pane-id="pane.paneId"
        @pointerdown="emit('activate-pane', pane.paneId)"
    >
        <TabBar
            v-if="!zenMode"
            :tabs="tabBarTabs"
            :pane-id="pane.paneId"
            :active-tab-id="pane.activeTabId"
            :context-availability="tabContextAvailability"
            :pane-presentation="tabBarPanePresentation"
            @activate="emit('activate-tab', pane.paneId, $event)"
            @close="emit('close-tab', pane.paneId, $event)"
            @new-tab="emit('new-tab', pane.paneId)"
            @reorder="handleReorderTab"
            @tab-context-command="(tabId, command) => emit('tab-context-command', pane.paneId, tabId, command)"
        />
        <div class="editor-pane-content">
            <!-- A tab that starts or stops sharing a document remounts for its new one. -->
            <DocumentWorkspaceTab
                v-for="{ tab, session } in mountedTabs"
                :key="`${tab.id}:${session.snapshot.value.sessionId}`"
                v-show="tab.id === pane.activeTabId || tab.id === stagedTabId"
                :class="{
                    'is-staged-tab': tab.id === stagedTabId,
                    'is-over-staged-tab': stagedTabId !== null && tab.id === pane.activeTabId,
                }"
                :inert="tab.id === stagedTabId"
                :tab-id="tab.id"
                :document-session="session"
                :is-active="pane.paneId === activePaneId && tab.id === pane.activeTabId"
                :is-render-active="
                    isShellActive &&
                    (!zenMode || tab.id === zenActiveTabId || tab.id === stagedTabId) &&
                    (tab.id === pane.activeTabId || tab.id === stagedTabId)
                "
                :is-tab-transition-busy="isTabTransitionBusy"
                :is-workspace-layout-resizing="isWorkspaceLayoutResizing"
                :start-section="startPresentationByTabId[tab.id]?.section ?? 'recent'"
                :settings-presentation="startPresentationByTabId[tab.id]?.settings"
                @update:start-section="emit('update-tab-start-section', tab.id, $event)"
                @save-settings-presentation="emit('save-tab-settings-presentation', tab.id, $event)"
                @update:start-busy="emit('update-tab-start-busy', tab.id, $event)"
                @open-in-new-tab="emit('open-in-new-tab', $event, pane.paneId)"
                @request-close-tab="emit('request-close-tab', pane.paneId, tab.id)"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import type { TDocumentRef } from '@contracts/documentRef';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import type { IEditorPaneState } from '@contracts/editorPanes';
import type { ITab, TTabView } from '@app/types/tabs';
import type { ITabContextAvailability, TTabContextCommand } from '@app/types/tabContextMenu';
import type { ISettingsPresentation, IStartPresentation, TStartSection } from '@app/types/startSection';
import type { ITabLifecycleState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import {
    describeTabDocument,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import DocumentWorkspaceTab from '@app/modules/workspace-shell/components/DocumentWorkspaceTab.vue';
import TabBar from '@app/modules/workspace-shell/components/layout/TabBar.vue';
import { documentViewStagedKey } from '@app/modules/workspace-shell/documentViewContext';
import { useDocumentContextRegistry } from '@app/modules/workspace-shell/documentContext';
import { documentViewActivatePaneKey, hasRunningDocumentActivity } from '@app/modules/workspace-shell/documentActivity';

const {
    activePaneId,
    assistantBusyTabIds,
    documentSessionsByTabId,
    inPlace = false,
    isShellActive = true,
    pane,
    paneCount,
    startBusyTabIds,
    startPresentationByTabId,
    tabLifecycleById,
    tabs,
    zenActiveTabId,
    zenMode,
} = defineProps<{
    pane: IEditorPaneState;
    paneCount: number;
    inPlace?: boolean | undefined;
    tabs: ITab[];
    activePaneId: string | null;
    isShellActive?: boolean | undefined;
    isTabTransitionBusy: boolean;
    tabContextAvailability: ITabContextAvailability | null;
    startPresentationByTabId: Record<string, IStartPresentation>;
    startBusyTabIds?: ReadonlySet<string> | undefined;
    assistantBusyTabIds?: ReadonlySet<string> | undefined;
    tabLifecycleById: Record<string, ITabLifecycleState>;
    documentSessionsByTabId: Record<string, IWorkspaceDocumentController>;
    zenMode: boolean;
    zenActiveTabId: string | null;
    isWorkspaceLayoutResizing: boolean;
}>();

const emit = defineEmits<{
    'activate-pane': [paneId: string];
    'activate-tab': [paneId: string, tabId: string];
    'close-tab': [paneId: string, tabId: string];
    'new-tab': [paneId: string];
    'reorder-tab': [paneId: string, fromIndex: number, toIndex: number];
    'tab-context-command': [paneId: string, tabId: string, command: TTabContextCommand];
    'update-tab-start-section': [tabId: string, section: TStartSection];
    'save-tab-settings-presentation': [tabId: string, settings: ISettingsPresentation];
    'update-tab-start-busy': [tabId: string, busy: boolean];
    'open-in-new-tab': [result: TDocumentRef | TOpenFileResult, paneId: string];
    'request-close-tab': [paneId: string, tabId: string];
}>();

const tabById = computed(() => new Map(tabs.map((tab) => [tab.id, tab])));
const documentContexts = useDocumentContextRegistry();
// A hot tab its pane does not show is staged: laid out at the pane's size and
// painting behind the shown tab, out of the tab bar and inert to input and
// assistive technology, until its open presents and the pane shows it.
const stagedTabId = computed(
    () => pane.tabIds.find((tabId) => tabId !== pane.activeTabId && tabLifecycleById[tabId]?.temperature === 'hot') ?? null,
);
provide(documentViewStagedKey, (tabId) => tabId === stagedTabId.value);
provide(documentViewActivatePaneKey, () => emit('activate-pane', pane.paneId));
const visibleTabs = computed<TTabView[]>(() =>
    pane.tabIds.flatMap((tabId) => {
        const tab = tabById.value.get(tabId);
        const session = documentSessionsByTabId[tabId];
        if (
            !tab ||
            !session ||
            (zenMode &&
                zenActiveTabId !== tab.id &&
                stagedTabId.value !== tab.id &&
                !startBusyTabIds?.has(tab.id) &&
                !assistantBusyTabIds?.has(tab.id) &&
                session.getView?.(tab.id)?.isMountHeld.value !== true)
        ) {
            return [];
        }
        return [
            {
                ...describeTabDocument(session.snapshot.value),
                startSection: startPresentationByTabId[tab.id]?.section ?? 'recent',
                id: tab.id,
                // Linked views share the document, so each of its tabs shows its jobs.
                // A tab also shows busy while its own assistant turn or mounted view work is running.
                isBusy:
                    hasRunningDocumentActivity(documentContexts.get(session)?.documentActivity.value ?? []) ||
                    assistantBusyTabIds?.has(tab.id) === true ||
                    session.getView?.(tab.id)?.isMountHeld.value === true,
            },
        ];
    }),
);

const tabBarTabs = computed(() => visibleTabs.value.filter((tab) => tab.id !== stagedTabId.value));

const tabBarPanePresentation = computed<'single' | 'split-active' | 'split-inactive'>(() => {
    if (paneCount <= 1) {
        return 'single';
    }
    return pane.paneId === activePaneId ? 'split-active' : 'split-inactive';
});

function handleReorderTab(fromIndex: number, toIndex: number) {
    const fromTabId = tabBarTabs.value[fromIndex]?.id;
    const paneFromIndex = fromTabId ? pane.tabIds.findIndex((id) => id === fromTabId) : -1;
    const toTabId = tabBarTabs.value[toIndex]?.id;
    const paneToIndex =
        toIndex === tabBarTabs.value.length ? pane.tabIds.length : toTabId ? pane.tabIds.findIndex((id) => id === toTabId) : -1;
    if (paneFromIndex !== -1 && paneToIndex !== -1) {
        emit('reorder-tab', pane.paneId, paneFromIndex, paneToIndex);
    }
}

const mountedTabs = computed(() =>
    visibleTabs.value.flatMap((tab) => {
        const session = documentSessionsByTabId[tab.id];
        if (!session || !shouldMountHost(tab.id)) {
            return [];
        }
        return [{ tab, session }];
    }),
);

function shouldMountHost(tabId: string) {
    return tabLifecycleById[tabId]?.shouldMountHost !== false;
}
</script>

<style scoped>
.editor-pane {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
    box-sizing: border-box;
    border: 0;
    background: var(--app-window-bg);
}

.editor-pane.has-multiple-panes {
    position: relative;
}

/* A pane rendered in place, before its slot exists, covers the host as the
   single slot of the initial layout will. */
.editor-pane.is-in-place {
    position: absolute;
    inset: 0;
}

.editor-pane-content {
    position: relative;
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
    box-sizing: border-box;

    /* Start and a mounted workspace paint over this. A tab whose workspace is
       still loading for an open shows the empty viewer it is about to become. */
    background: var(--app-document-viewer-bg);
}

/* Drag previews belong to the content box; they never intercept a drop. */
.editor-pane-content[data-split-preview]::after {
    content: '';
    position: absolute;
    inset: 0;
    z-index: var(--app-z-local-overlay);
    background: color-mix(in oklab, var(--app-primary) 14%, transparent);
    border: calc(2 * var(--app-hairline-height)) solid var(--app-primary);
    border-radius: var(--app-radius-md);
    pointer-events: none;
}

.editor-pane-content[data-split-preview='left']::after {
    right: 50%;
}

.editor-pane-content[data-split-preview='right']::after {
    left: 50%;
}

.editor-pane-content[data-split-preview='up']::after {
    bottom: 50%;
}

.editor-pane-content[data-split-preview='down']::after {
    top: 50%;
}

.editor-pane-content > * {
    flex: 1;
    width: 100%;
    min-width: 0;
    min-height: 0;
}

/* The shown tab paints opaquely over the tab staged behind it, which keeps
   the pane's full size without taking its place in the flex row. */
.editor-pane-content > .is-over-staged-tab {
    position: relative;
    z-index: var(--app-z-local-raised);
}

.editor-pane-content > .is-staged-tab {
    position: absolute;
    inset: 0;
    z-index: var(--app-z-local-base);
}
</style>
