<template>
    <div
        ref="hostRef"
        class="editor-panes-host"
    >
        <div
            ref="parkingTarget"
            class="editor-pane-parking"
            aria-hidden="true"
        />
        <EditorPanesGrid
            v-if="layout"
            :node="layout"
            :solo-mode="zenMode || maximizedPaneId !== null"
            :active-pane-id="activePaneId"
            :solo-pane-id="zenMode ? zenActivePaneId : maximizedPaneId"
            @set-pane-slot="handlePaneSlot"
            @update-split-ratio="handleUpdateSplitRatio"
            @update-layout-resizing="emit('update-layout-resizing', $event)"
        />
        <DocumentSessionHost
            v-for="documentController in hostedDocumentControllers"
            :key="documentController.snapshot.value.sessionId"
            :document-controller="documentController"
        />
        <!-- Until the grid has mounted its slots (the prerendered HTML and the
        hydrating render) a pane renders in place over the host, so the first
        paint already shows the tab bar and Start. Mounting moves the same pane
        into its slot without remounting it. -->
        <Teleport
            v-for="host in paneHosts"
            :key="host.pane.paneId"
            :to="host.to"
            :disabled="host.disabled"
        >
            <EditorPaneView
                :key="host.pane.paneId"
                :pane="host.pane"
                :pane-count="panes.length"
                :in-place="host.disabled"
                :tabs="tabs"
                :active-pane-id="activePaneId"
                :is-shell-active="isShellActive"
                :is-tab-transition-busy="isTabTransitionBusy"
                :tab-context-availability="host.tabContextAvailability"
                :start-presentation-by-tab-id="startPresentationByTabId"
                :start-busy-tab-ids="startBusyTabIds"
                :assistant-busy-tab-ids="assistantBusyTabIds"
                :tab-lifecycle-by-id="tabLifecycleById"
                :document-sessions-by-tab-id="documentSessionsByTabId"
                :zen-mode="zenMode"
                :zen-active-tab-id="zenActiveTabId"
                :is-workspace-layout-resizing="isWorkspaceLayoutResizing ?? false"
                @activate-pane="handleActivatePane"
                @activate-tab="handleActivateTab"
                @close-tab="handleCloseTab"
                @new-tab="handleNewTab"
                @reorder-tab="handleReorderTab"
                @move-tab-direction="handleMoveTabDirection"
                @tab-context-command="handleTabContextCommand"
                @update-tab-start-section="handleUpdateTabStartSection"
                @save-tab-settings-presentation="(tabId, settings) => emit('save-tab-settings-presentation', tabId, settings)"
                @update-tab-start-busy="handleUpdateTabStartBusy"
                @open-in-new-tab="handleOpenInNewTab"
                @request-close-tab="handleRequestCloseTab"
            />
        </Teleport>
    </div>
</template>

<script setup lang="ts">
import type { TDocumentRef } from '@contracts/documentRef';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import EditorPanesGrid from '@app/modules/workspace-shell/components/EditorPanesGrid.vue';
import EditorPaneView from '@app/modules/workspace-shell/components/EditorPaneView.vue';
import DocumentSessionHost from '@app/modules/workspace-shell/components/DocumentSessionHost.vue';
import { provideDocumentContextRegistry } from '@app/modules/workspace-shell/documentContext';
import { handleDocumentWorkspaceCrash } from '@app/modules/workspace-shell/checkpoint/handleDocumentWorkspaceCrash';
import { getErrorMessage } from '@app/utils/error';
import type { IEditorPaneState, TEditorLayoutNode } from '@contracts/editorPanes';
import { parsePaneId } from '@contracts/editorPanes';
import { parseTabId } from '@contracts/windowTabs';
import type { ITabContextAvailability, TTabContextCommand } from '@app/types/tabContextMenu';
import type { ITab } from '@app/types/tabs';
import type { ISettingsPresentation, IStartPresentation, TStartSection } from '@app/types/startSection';
import type { ITabLifecycleState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import { resolveHostedDocumentControllers } from '@app/modules/workspace-shell/tabs/resolveTabLifecycleStates';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { placeDocumentThumbnailRailsWithin } from '@app/modules/document-viewer/public/thumbnails';
import {
    clearDocumentViewportPaneRelocationScrollFence,
    fenceDocumentViewportPaneRelocationScroll,
} from '@app/modules/document-viewer/public/viewportWritePort';

defineOptions({ name: 'EditorPanesHost' });

const {
    activePaneId,
    assistantBusyTabIds,
    documentSessionsByTabId,
    isShellActive = true,
    isTabTransitionBusy,
    isWorkspaceLayoutResizing = false,
    layout,
    panes,
    startBusyTabIds,
    startPresentationByTabId,
    tabContextAvailabilityByPane,
    tabLifecycleById,
    tabs,
    zenActiveTabId,
    zenMode,
    maximizedPaneId = null,
} = defineProps<{
    layout: TEditorLayoutNode | null;
    panes: IEditorPaneState[];
    tabs: ITab[];
    activePaneId: string | null;
    isShellActive?: boolean | undefined;
    isTabTransitionBusy: boolean;
    tabContextAvailabilityByPane: Record<string, ITabContextAvailability>;
    startPresentationByTabId: Record<string, IStartPresentation>;
    startBusyTabIds?: ReadonlySet<string> | undefined;
    assistantBusyTabIds?: ReadonlySet<string> | undefined;
    tabLifecycleById: Record<string, ITabLifecycleState>;
    documentSessionsByTabId: Record<string, IWorkspaceDocumentController>;
    zenMode: boolean;
    zenActiveTabId: string | null;
    /** The pane shown alone while the others stay laid out behind it. */
    maximizedPaneId?: string | null | undefined;
    isWorkspaceLayoutResizing?: boolean | undefined;
}>();

const documentContexts = provideDocumentContextRegistry();
// A document is hosted while any tab that views it keeps a mounted workspace,
// and while it converts, owns an operation, or has live jobs or pending results:
// that work belongs to the document, independent of viewer presentation eviction.
const hostedDocumentControllers = computed(() =>
    resolveHostedDocumentControllers({
        documentSessionsByTabId,
        tabLifecycleById,
        documentContexts,
    }),
);
// A document that fails in its host fails for every view of it; the tabs
// then show why, as they do for a workspace crash.
onErrorCaptured((error, instance, info) => {
    const documentController = (instance as { documentController?: IWorkspaceDocumentController } | null)?.documentController;
    if (instance?.$options.name !== 'DocumentSessionHost' || !documentController) {
        return;
    }
    documentController.markFailed({
        message: getErrorMessage(error),
        failure: handleDocumentWorkspaceCrash(error, 'DocumentSessionHost', info, {
            tabId: [...documentController.views.value.keys()].join(',') || documentController.snapshot.value.sessionId,
        }),
    });
    return false;
});
const parkingTarget = useTemplateRef<HTMLElement>('parkingTarget');
const hostRef = useTemplateRef<HTMLElement>('hostRef');
const paneSlotTargets = shallowReactive(new Map<string, HTMLElement>());
const paneHosts = computed(() =>
    panes.map((pane) => {
        const slotTarget = paneSlotTargets.get(pane.paneId) ?? parkingTarget.value;
        return {
            pane,
            to: slotTarget ?? 'body',
            disabled: !slotTarget,
            tabContextAvailability: tabContextAvailabilityByPane[pane.paneId] ?? null,
        };
    }),
);
const zenActivePaneId = computed(() => {
    const tabId = parseTabId(zenActiveTabId);
    return tabId === null ? null : (panes.find((pane) => pane.tabIds.includes(tabId))?.paneId ?? null);
});

const emit = defineEmits<{
    'activate-pane': [paneId: string];
    'activate-tab': [paneId: string, tabId: string];
    'close-tab': [paneId: string, tabId: string];
    'new-tab': [paneId: string];
    'reorder-tab': [paneId: string, fromIndex: number, toIndex: number];
    'move-tab-direction': [paneId: string, tabId: string, direction: 'left' | 'right', targetIndex?: number | null];
    'tab-context-command': [paneId: string, tabId: string, command: TTabContextCommand];
    'update-tab-start-section': [tabId: string, section: TStartSection];
    'save-tab-settings-presentation': [tabId: string, settings: ISettingsPresentation];
    'update-tab-start-busy': [tabId: string, busy: boolean];
    'open-in-new-tab': [result: TDocumentRef | TOpenFileResult, paneId?: string];
    'request-close-tab': [paneId: string, tabId: string];
    'update-split-ratio': [splitId: string, ratio: number];
    'update-layout-resizing': [value: boolean];
}>();

function handleActivatePane(paneId: string) {
    emit('activate-pane', paneId);
}

function handleActivateTab(paneId: string, tabId: string) {
    emit('activate-tab', paneId, tabId);
}

function handleCloseTab(paneId: string, tabId: string) {
    emit('close-tab', paneId, tabId);
}

function handleNewTab(paneId: string) {
    emit('new-tab', paneId);
}

function handleReorderTab(paneId: string, fromIndex: number, toIndex: number) {
    emit('reorder-tab', paneId, fromIndex, toIndex);
}

function handleMoveTabDirection(paneId: string, tabId: string, direction: 'left' | 'right', targetIndex?: number | null) {
    emit('move-tab-direction', paneId, tabId, direction, targetIndex);
}

function handleTabContextCommand(paneId: string, tabId: string, command: TTabContextCommand) {
    emit('tab-context-command', paneId, tabId, command);
}

function handleUpdateTabStartSection(tabId: string, section: TStartSection) {
    emit('update-tab-start-section', tabId, section);
}

function handleUpdateTabStartBusy(tabId: string, busy: boolean) {
    emit('update-tab-start-busy', tabId, busy);
}

function handleOpenInNewTab(result: TDocumentRef | TOpenFileResult, paneId?: string) {
    emit('open-in-new-tab', result, paneId);
}

function handleRequestCloseTab(paneId: string, tabId: string) {
    emit('request-close-tab', paneId, tabId);
}

function handleUpdateSplitRatio(splitId: string, ratio: number) {
    emit('update-split-ratio', splitId, ratio);
}

function handlePaneSlot(paneId: string, element: HTMLElement | null) {
    // Adding or removing a slot can move persistent panes. After Teleport's
    // patch, let each connected rail place its own semantic anchor again.
    void nextTick(() => hostRef.value && placeDocumentThumbnailRailsWithin(hostRef.value));
    if (element) {
        const pane = Array.from(hostRef.value?.querySelectorAll<HTMLElement>('[data-editor-pane-id]') ?? []).find(
            (candidate) => candidate.dataset.editorPaneId === paneId,
        );
        if (pane) {
            fenceDocumentViewportPaneRelocationScroll(pane);
            requestAnimationFrame(() => clearDocumentViewportPaneRelocationScrollFence(pane));
        }
        paneSlotTargets.set(paneId, element);
        return;
    }
    const current = paneSlotTargets.get(paneId);
    const parsedPaneId = parsePaneId(paneId);
    const paneIsLive = parsedPaneId !== null && panes.some((pane) => pane.paneId === parsedPaneId);
    if (paneIsLive && current && !current.isConnected) {
        // Keep the detached target until its replacement registers in the
        // same layout transition. Teleport then moves the persistent pane
        // without ever unmounting its document workspace.
        return;
    }
    paneSlotTargets.delete(paneId);
}
</script>

<style scoped>
.editor-panes-host {
    flex: 1;
    min-width: 0;
    min-height: 0;
    position: relative;
}

.editor-pane-parking {
    position: fixed;
    width: var(--app-divider-width);
    height: var(--app-hairline-height);
    overflow: hidden;
    visibility: hidden;
    pointer-events: none;
}
</style>
